use super::absolute;
use crate::{App, Args, Reply, hosts, token, valid_host, valid_id};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Record {
    id: String,
    host: String,
    local_port: i64,
    remote_host: String,
    remote_port: i64,
    config: String,
}

fn directory() -> io::Result<PathBuf> {
    let home = env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::other("$HOME is not defined"))?;
    let dir = PathBuf::from(home).join(".ssh/vpsctl-tunnels");
    hosts::safe_dir(&dir)?;
    if fs::metadata(&dir)?.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "tunnel directory must have mode 0700: {}",
            dir.display()
        )));
    }
    Ok(dir)
}

fn read(path: &Path) -> io::Result<Record> {
    hosts::regular_or_missing(path)?;
    let record: Record = serde_json::from_slice(&fs::read(path)?)?;
    if !valid_id(&record.id)
        || path.file_stem() != Some(record.id.as_ref())
        || !valid_host(&record.host)
    {
        return Err(io::Error::other("invalid tunnel state"));
    }
    Ok(record)
}

fn list(dir: &Path) -> io::Result<Vec<Record>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().ends_with(b".json") {
            paths.push(entry.path());
        }
    }
    paths.sort();
    paths.iter().map(|path| read(path)).collect()
}

fn control(app: &App, record: &Record, socket: &str, operation: &str) -> Reply {
    let mut options =
        Vec::from(["-F", "/dev/null", "-S", socket, "-O", operation].map(String::from));
    options.extend(["-o", "BatchMode=yes"].map(String::from));
    if operation == "forward" {
        options.extend(["-o", "ExitOnForwardFailure=yes"].map(String::from));
        options.extend(["-o", "GatewayPorts=no", "-L"].map(String::from));
        options.push(format!(
            "127.0.0.1:{}:{}:{}",
            record.local_port, record.remote_host, record.remote_port
        ));
    }
    options.push(record.host.clone());
    app.local("ssh", &options)
}

fn start(app: &App, record: &Record, socket: &str) -> Reply {
    let mut configured = app.clone();
    configured.config.clone_from(&record.config);
    let mut options = Vec::from(["-M", "-S", socket, "-f", "-N"].map(String::from));
    for option in [
        "ControlMaster=yes",
        "ControlPersist=no",
        "ExitOnForwardFailure=yes",
        "GatewayPorts=no",
    ] {
        options.extend(["-o".to_owned(), option.to_owned()]);
    }
    options.extend(configured.ssh_options());
    options.push(record.host.clone());
    let master = app.local("ssh", &options);
    if !master.ok() {
        return master;
    }
    control(app, record, socket, "forward")
}

pub fn tunnel(app: &App, op: &str, args: &Args) -> Reply {
    let dir = match directory() {
        Ok(dir) => dir,
        Err(error) => return Reply::failure("STATE_ERROR", error),
    };
    if op == "list" {
        return match list(&dir) {
            Ok(records) => Reply::success(json!({"tunnels": records, "live_checked": false})),
            Err(error) => Reply::failure("STATE_ERROR", error),
        };
    }
    let host = args.get("host");
    let id = match op {
        "start" => match token() {
            Ok(id) => id,
            Err(error) => return Reply::failure("LOCAL_IO", error),
        },
        "status" | "stop" => args.get("id").to_owned(),
        _ => return Reply::failure("INVALID_ARGUMENT", "unknown tunnel operation"),
    };
    let _lock = match hosts::lock(&dir.join(format!("{id}.lock"))) {
        Ok(lock) => lock,
        Err(error) => return Reply::failure("LOCKED", error),
    };
    let state = dir.join(format!("{id}.json"));
    let socket = dir.join(format!("{id}.sock"));
    if socket.as_os_str().len() > 100 {
        return Reply::failure(
            "STATE_ERROR",
            "SSH control socket path exceeds portable limit of 100 bytes; use a shorter home directory",
        );
    }
    let Some(socket) = socket.to_str() else {
        return Reply::failure("STATE_ERROR", "invalid SSH control socket path");
    };
    let record = if op == "start" {
        let config = if app.config.is_empty() {
            String::new()
        } else {
            match absolute(&app.config) {
                Ok(path) => path,
                Err(error) => return Reply::failure("CONFIG_ERROR", error),
            }
        };
        let (Ok(local_port), Ok(remote_port)) = (
            args.get("local-port").parse(),
            args.get("remote-port").parse(),
        ) else {
            return Reply::failure("INVALID_ARGUMENT", "invalid tunnel port");
        };
        let record = Record {
            id,
            host: host.to_owned(),
            local_port,
            remote_host: args.get("remote-host").to_owned(),
            remote_port,
            config,
        };
        let data = match serde_json::to_vec(&record) {
            Ok(data) => data,
            Err(error) => return Reply::failure("STATE_ERROR", error),
        };
        if let Err(error) = hosts::atomic_file(&state, &data) {
            return Reply::failure("STATE_ERROR", error);
        }
        record
    } else {
        match read(&state) {
            Ok(record) if record.host == host => record,
            Ok(_) => {
                return Reply::failure("INVALID_ARGUMENT", "tunnel ID belongs to a different host");
            }
            Err(error) => return Reply::failure("NOT_FOUND", error),
        }
    };
    let mut reply = match op {
        "start" => start(app, &record, socket),
        "stop" => control(app, &record, socket, "exit"),
        _ => control(app, &record, socket, "check"),
    };
    if op == "stop"
        && reply.ok()
        && let Err(error) = fs::remove_file(state)
    {
        return Reply::failure("STATE_ERROR", error);
    }
    if !reply.ok() && matches!(op, "start" | "stop") {
        reply.next = json!({
            "action":"check_tunnel",
            "argv":["tunnel", "status", host, "--id", record.id],
            "retry_automatically":false
        });
    }
    reply.data = json!(record);
    reply
}
