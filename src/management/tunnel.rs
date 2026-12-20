use super::absolute;
use crate::{App, Args, Reply, Status, hosts, token, valid_host, valid_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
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
    #[serde(skip_serializing_if = "String::is_empty")]
    socket: String,
}

fn state_dir_path() -> io::Result<PathBuf> {
    let home = env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::other("$HOME is not defined"))?;
    Ok(PathBuf::from(home).join(".ssh/vpsctl-tunnels"))
}

fn directory() -> io::Result<PathBuf> {
    let dir = state_dir_path()?;
    hosts::safe_dir(&dir)?;
    if fs::metadata(&dir)?.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "tunnel directory must have mode 0700: {}",
            dir.display()
        )));
    }
    Ok(dir)
}

fn runtime_socket_dir(dir: &Path, create: bool) -> io::Result<PathBuf> {
    let uid = fs::metadata(dir)
        .or_else(|_| {
            env::var_os("HOME")
                .ok_or_else(|| io::Error::other("$HOME is not defined"))
                .and_then(fs::metadata)
        })
        .map(|meta| meta.uid())
        .unwrap_or(0);
    let mut candidates = Vec::new();
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        candidates.push(PathBuf::from(runtime).join("vpsctl-t"));
    }
    let tmp = fs::canonicalize("/tmp").unwrap_or_else(|_| env::temp_dir());
    candidates.push(tmp.join(format!("vpsctl-t-{uid}")));
    for candidate in candidates {
        if candidate.as_os_str().len() + 20 > 100 {
            continue;
        }
        if create {
            hosts::safe_dir(&candidate)?;
            let meta = fs::metadata(&candidate)?;
            if meta.uid() != uid || meta.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::other(format!(
                    "unsafe tunnel runtime directory: {}",
                    candidate.display()
                )));
            }
        }
        return Ok(candidate);
    }
    Err(io::Error::other(
        "SSH control socket path exceeds portable limit of 100 bytes",
    ))
}

fn choose_socket(dir: &Path, id: &str, create_runtime: bool) -> io::Result<(PathBuf, bool)> {
    let default = dir.join(format!("{id}.sock"));
    if default.as_os_str().len() <= 100 {
        return Ok((default, false));
    }
    let runtime = runtime_socket_dir(dir, create_runtime)?;
    let short = runtime.join(format!("{}.s", &id[..16]));
    if short.as_os_str().len() > 100 {
        return Err(io::Error::other(
            "SSH control socket path exceeds portable limit of 100 bytes",
        ));
    }
    Ok((short, true))
}

fn parse_master_pid(text: &str) -> Option<u32> {
    let (_, after) = text.split_once("pid=")?;
    let digits: String = after.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    digits.parse().ok()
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

fn start(app: &App, record: &Record, socket: &str) -> (Reply, Option<bool>) {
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
    let master = app.ssh_direct(&options);
    if !master.ok() {
        return (master, None);
    }
    let mut forward = control(app, record, socket, "forward");
    if forward.ok() {
        return (forward, None);
    }
    let cleanup = control(app, record, socket, "exit");
    let cleaned = cleanup.ok();
    if forward.status == Status::Failed {
        let message = if cleaned {
            "port forward failed; control master stopped and local state removed"
        } else {
            "port forward failed; cleanup incomplete — check tunnel status"
        };
        forward.set_error(Status::Failed, "TUNNEL_FORWARD_FAILED", message);
        forward.exit_code = None;
    }
    (forward, Some(cleaned))
}

fn check_tunnel_next(host: &str, id: &str, timeout_explicit: Option<&str>) -> Value {
    let mut argv = Vec::new();
    if let Some(timeout) = timeout_explicit {
        argv.push(format!("--timeout={timeout}"));
    }
    argv.extend(["tunnel", "status", host, "--id", id].map(String::from));
    json!({
        "action": "check_tunnel",
        "argv": argv,
        "retry_automatically": false,
    })
}

pub fn preflight_tunnel(op: &str, args: &Args) -> (Value, Vec<Value>, Vec<String>) {
    let mut issues = Vec::new();
    let warnings = Vec::new();
    let Ok(dir) = state_dir_path() else {
        issues.push(json!({"code": "STATE_ERROR", "message": "$HOME is not defined"}));
        return (json!({"dir_exists": false}), issues, warnings);
    };
    let dir_exists = dir.is_dir();
    match op {
        "list" => (json!({"dir_exists": dir_exists}), issues, warnings),
        "start" => {
            let sample = "0".repeat(32);
            match choose_socket(&dir, &sample, false) {
                Ok((_, fallback)) => (
                    json!({
                        "dir_exists": dir_exists,
                        "socket_path_ok": true,
                        "uses_runtime_socket_dir": fallback,
                    }),
                    issues,
                    warnings,
                ),
                Err(error) => {
                    issues.push(json!({"code": "STATE_ERROR", "message": error.to_string()}));
                    (
                        json!({"dir_exists": dir_exists, "socket_path_ok": false}),
                        issues,
                        warnings,
                    )
                }
            }
        }
        "status" | "stop" => {
            let id = args.get("id");
            let host = args.get("host");
            let state = dir.join(format!("{id}.json"));
            match read(&state) {
                Ok(record) if record.host == host => (
                    json!({"state_exists": true, "host_matches": true}),
                    issues,
                    warnings,
                ),
                Ok(_) => {
                    issues.push(json!({
                        "code": "INVALID_ARGUMENT",
                        "field": "id",
                        "message": "tunnel ID belongs to a different host",
                    }));
                    (
                        json!({"state_exists": true, "host_matches": false}),
                        issues,
                        warnings,
                    )
                }
                Err(error) => {
                    issues.push(json!({
                        "code": "NOT_FOUND",
                        "field": "id",
                        "message": error.to_string(),
                    }));
                    (json!({"state_exists": false}), issues, warnings)
                }
            }
        }
        _ => (json!({}), issues, warnings),
    }
}

pub fn tunnel(app: &App, op: &str, args: &Args, timeout_explicit: Option<&str>) -> Reply {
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
    let (record, socket_path) = if op == "start" {
        let (chosen_socket, used_fallback) = match choose_socket(&dir, &id, true) {
            Ok(chosen) => chosen,
            Err(error) => return Reply::failure("STATE_ERROR", error),
        };
        let Some(socket_str) = chosen_socket.to_str() else {
            return Reply::failure("STATE_ERROR", "invalid SSH control socket path");
        };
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
            id: id.clone(),
            host: host.to_owned(),
            local_port,
            remote_host: args.get("remote-host").to_owned(),
            remote_port,
            config,
            socket: if used_fallback {
                socket_str.to_owned()
            } else {
                String::new()
            },
        };
        let data = match serde_json::to_vec(&record) {
            Ok(data) => data,
            Err(error) => return Reply::failure("STATE_ERROR", error),
        };
        if let Err(error) = hosts::atomic_file(&state, &data) {
            return Reply::failure("STATE_ERROR", error);
        }
        (record, socket_str.to_owned())
    } else {
        let record = match read(&state) {
            Ok(record) if record.host == host => record,
            Ok(_) => {
                return Reply::invalid_field("id", "tunnel ID belongs to a different host");
            }
            Err(error) => return Reply::failure("NOT_FOUND", error),
        };
        let socket_str = if !record.socket.is_empty() {
            record.socket.clone()
        } else {
            let default = dir.join(format!("{id}.sock"));
            let Some(path) = default.to_str() else {
                return Reply::failure("STATE_ERROR", "invalid SSH control socket path");
            };
            path.to_owned()
        };
        (record, socket_str)
    };

    match op {
        "start" => {
            let (mut reply, cleaned_up) = start(app, &record, &socket_path);
            let mut data = json!(record);
            if !reply.ok() {
                if cleaned_up == Some(true)
                    || (cleaned_up.is_none() && reply.status != Status::Unknown)
                {
                    let _ = fs::remove_file(&state);
                    data["cleaned_up"] = json!(true);
                } else {
                    data["cleaned_up"] = json!(false);
                    reply.next = check_tunnel_next(host, &record.id, timeout_explicit);
                }
            }
            reply.data = data;
            reply
        }
        "stop" => {
            let mut reply = control(app, &record, &socket_path, "exit");
            if reply.ok()
                && let Err(error) = fs::remove_file(&state)
            {
                return Reply::failure("STATE_ERROR", error);
            }
            if !reply.ok() {
                if reply.status == Status::Failed
                    && reply
                        .error
                        .as_ref()
                        .is_some_and(|err| err.code == "COMMAND_FAILED")
                {
                    reply.set_error(
                        Status::Failed,
                        "TUNNEL_STOP_FAILED",
                        "failed to close tunnel control master; check tunnel status",
                    );
                    reply.exit_code = None;
                }
                reply.next = check_tunnel_next(host, &record.id, timeout_explicit);
            }
            reply.data = json!(record);
            reply
        }
        _ => {
            let mut reply = control(app, &record, &socket_path, "check");
            let mut data = json!(record);
            if reply.ok() {
                data["active"] = json!(true);
                if let Some(pid) =
                    parse_master_pid(&reply.stderr).or_else(|| parse_master_pid(&reply.stdout))
                {
                    data["pid"] = json!(pid);
                }
            } else if reply.status != Status::Unknown {
                reply.status = Status::Completed;
                reply.exit_code = Some(0);
                reply.error = None;
                data["active"] = json!(false);
            }
            reply.data = data;
            reply
        }
    }
}
