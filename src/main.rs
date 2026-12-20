mod cli;
mod files;
mod hosts;
mod jobs;
mod management;
mod runner;

use cli::Args;
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;

#[derive(Clone)]
struct App {
    config: String,
    timeout: Duration,
    max_output: usize,
    canceled: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Completed,
    Running,
    Failed,
    Unknown,
}

#[derive(Serialize)]
struct Problem {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
}

#[derive(Serialize)]
struct Reply {
    status: Status,
    exit_code: Option<i32>,
    error: Option<Problem>,
    truncated: bool,
    #[serde(skip_serializing_if = "Value::is_null")]
    next: Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    data: Value,
    stdout: String,
    stderr: String,
}

impl Reply {
    fn success(data: Value) -> Self {
        Self {
            status: Status::Completed,
            exit_code: Some(0),
            error: None,
            truncated: false,
            next: Value::Null,
            data,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    fn set_error(&mut self, status: Status, code: &'static str, message: impl ToString) {
        self.status = status;
        self.error = Some(Problem {
            code,
            message: message.to_string(),
            field: None,
        });
    }

    fn set_error_field(
        &mut self,
        status: Status,
        code: &'static str,
        field: impl Into<String>,
        message: impl ToString,
    ) {
        self.status = status;
        self.error = Some(Problem {
            code,
            message: message.to_string(),
            field: Some(field.into()),
        });
    }

    fn failure(code: &'static str, message: impl ToString) -> Self {
        let mut reply = Self::success(Value::Null);
        reply.set_error(Status::Failed, code, message);
        reply.exit_code = None;
        reply
    }

    fn invalid(message: impl ToString) -> Self {
        Self::failure("INVALID_ARGUMENT", message)
    }

    fn invalid_field(field: impl Into<String>, message: impl ToString) -> Self {
        let mut reply = Self::success(Value::Null);
        reply.set_error_field(Status::Failed, "INVALID_ARGUMENT", field, message);
        reply.exit_code = None;
        reply
    }

    fn ok(&self) -> bool {
        self.error.is_none() && (self.status == Status::Running || self.exit_code == Some(0))
    }
}

fn valid_host(host: &str) -> bool {
    host.starts_with(|first: char| first.is_ascii_alphanumeric() || first == '_')
        && host
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_.:@%+-[]".contains(character))
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn token() -> io::Result<String> {
    let mut random = [0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(format!("{:032x}", u128::from_ne_bytes(random)))
}

fn run() -> Reply {
    let canceled = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        if let Err(error) = signal_hook::flag::register(signal, canceled.clone()) {
            return Reply::failure("LOCAL_IO", error);
        }
    }
    cli::run(canceled)
}

fn main() -> ExitCode {
    let mut reply = run();
    if reply.next.is_null() && !reply.ok() {
        let action = match reply.error.as_ref().map(|error| error.code) {
            Some("INVALID_ARGUMENT") => "check_schema",
            Some("BATCH_FAILED") => "inspect_each_host",
            _ if reply.status == Status::Unknown => "reconcile",
            _ => "inspect_failure",
        };
        reply.next = json!({"action":action,"retry_automatically":false});
    }
    let mut output = io::stdout().lock();
    if serde_json::to_writer(&mut output, &reply).is_err()
        || writeln!(output).is_err()
        || !reply.ok()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
