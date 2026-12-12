use crate::{App, Args, Reply, Status, quote, token};
use base64::{
    Engine as _, alphabet,
    engine::{GeneralPurpose, GeneralPurposeConfig},
};
use serde_json::json;

const STORAGE: &str = include_str!("storage.sh");
const IDENTITY: &str = include_str!("identity.sh");
const WORKER: &str = concat!(include_str!("identity.sh"), "\n", include_str!("worker.sh"));
const QUERY: &str = include_str!("query.sh");
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
);

fn remote(app: &App, host: &str, id: &str, body: &str, max_output: usize) -> Reply {
    let mut protocol = app.clone();
    protocol.max_output = max_output;
    let script = format!("{STORAGE}\ndir=$root/{}\n{body}", quote(id));
    let mut reply = protocol.script(host, &script);
    reply.data = json!({"host": host, "job_id": id});
    if let (Status::Completed, Some(exit @ 1..)) = (&reply.status, reply.exit_code) {
        let code = match exit {
            44 => "JOB_NOT_FOUND",
            45 => "INVALID_CURSOR",
            46 => "UNSAFE_STORAGE",
            47 => "DEPENDENCY_MISSING",
            _ => "JOB_ERROR",
        };
        reply.set_error(Status::Failed, code, reply.stderr.trim().to_owned());
    }
    reply
}

pub fn start(app: &App, host: &str, script: &str) -> Reply {
    let id = match token() {
        Ok(id) => id,
        Err(error) => return Reply::failure("LOCAL_IO", error),
    };
    let body = format!(
        include_str!("launch.sh"),
        script = quote(&BASE64.encode(script)),
        worker = quote(&BASE64.encode(WORKER)),
    );
    let mut reply = remote(app, host, &id, &body, 4096);
    if reply.ok() && reply.stdout == "started\n" {
        reply.status = Status::Running;
        reply.exit_code = None;
        reply.stdout.clear();
        reply.data["state"] = json!("running");
    } else if reply.ok() || reply.exit_code == Some(48) {
        reply.exit_code = None;
        reply.set_error(
            Status::Unknown,
            "OUTCOME_UNKNOWN",
            "launch not acknowledged; reconcile this job ID before retrying",
        );
    }
    reply
}

pub fn run(app: &App, op: &str, args: &Args) -> Reply {
    let host = args.get("host");
    let id = args.get("id");
    let cursor = args.get("cursor").parse::<i64>().unwrap_or(0);
    let mut limit = args.get("limit").parse::<usize>().unwrap_or(64 << 10);
    if op == "output" && app.max_output > 0 {
        limit = limit.min(app.max_output);
    }
    let body = format!(
        "{IDENTITY}\naction={}\ncursor={cursor}\nlimit={limit}\n{QUERY}",
        quote(op)
    );
    let mut reply = remote(app, host, id, &body, limit * 2 + 4096);
    if !reply.ok() {
        return reply;
    }
    let parsed = if reply.truncated {
        None
    } else if op == "status" {
        read_status(&mut reply)
    } else {
        read_output(&mut reply, cursor, limit)
    };
    if parsed.is_none() {
        reply.exit_code = None;
        reply.set_error(
            Status::Unknown,
            "JOB_PROTOCOL_ERROR",
            "invalid or incomplete job response",
        );
    }
    reply
}

fn read_status(reply: &mut Reply) -> Option<()> {
    let mut fields = reply.stdout.split_whitespace();
    let state = match (fields.next()?, fields.next(), fields.next()) {
        ("completed", Some(code), None) => {
            let code = code
                .parse::<i32>()
                .ok()
                .filter(|code| (0..=255).contains(code))?;
            reply.status = Status::Completed;
            reply.exit_code = Some(code);
            "completed"
        }
        ("running", None, None) => {
            reply.status = Status::Running;
            reply.exit_code = None;
            "running"
        }
        ("unknown", None, None) => {
            reply.exit_code = None;
            reply.set_error(
                Status::Unknown,
                "OUTCOME_UNKNOWN",
                "worker is absent or unacknowledged without a completion record; do not blindly retry",
            );
            "unknown"
        }
        _ => return None,
    };
    reply.data["state"] = json!(state);
    reply.stdout.clear();
    Some(())
}

fn read_output(reply: &mut Reply, cursor: i64, limit: usize) -> Option<()> {
    let (header, encoded) = reply.stdout.split_once('\n')?;
    let mut fields = header.split_whitespace();
    let size = fields.next()?.parse::<i64>().ok()?;
    let count = fields.next()?.parse::<i64>().ok()?;
    let next = cursor.checked_add(count)?;
    let length = usize::try_from(count).ok()?;
    if fields.next().is_some() || length > limit || next > size || (count == 0 && cursor < size) {
        return None;
    }
    let chunk = BASE64.decode(encoded.replace(['\r', '\n'], "")).ok()?;
    if chunk.len() != length {
        return None;
    }
    reply.stdout = display_text(&chunk);
    reply.truncated = next < size;
    reply.data["cursor"] = json!(cursor);
    reply.data["next_cursor"] = json!(next);
    reply.data["size"] = json!(size);
    reply.data["output_base64"] = BASE64.encode(chunk).into();
    Some(())
}

fn display_text(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        if !chunk.invalid().is_empty() && (text.is_empty() || !chunk.valid().is_empty()) {
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }
    text
}
