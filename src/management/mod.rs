mod tunnel;

pub use tunnel::{preflight_tunnel, tunnel};

use crate::{App, Args, Reply, Status, hosts, quote, token};
use base64::{Engine, alphabet, engine::general_purpose};
use serde_json::json;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, PathBuf};
use tempfile::TempPath;

fn absolute(path: &str) -> io::Result<String> {
    let mut result = PathBuf::new();
    for part in std::path::absolute(path)?.components() {
        if part == Component::ParentDir {
            result.pop();
        } else {
            result.push(part);
        }
    }
    result
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("invalid path"))
}

fn snapshot(prefix: &str, contents: &str) -> io::Result<TempPath> {
    let mut file = tempfile::Builder::new().prefix(prefix).tempfile()?;
    file.write_all(contents.as_bytes())?;
    let path = file.into_temp_path();
    if path.to_str().is_none() {
        return Err(io::Error::other("invalid temporary path"));
    }
    Ok(path)
}

pub fn key(app: &App, op: &str, args: &Args) -> Reply {
    let host = args.get("host");
    match op {
        "add" => add(app, host, args.get("public-key")),
        "verify" => verify(app, host, args.get("identity")),
        "rollback" => change(app, host, args.get("backup"), None),
        _ => Reply::failure("INVALID_ARGUMENT", "unknown key operation"),
    }
}

fn add(app: &App, host: &str, public: &str) -> Reply {
    let mut data = Vec::new();
    if let Err(error) =
        fs::File::open(public).and_then(|file| file.take(65537).read_to_end(&mut data))
    {
        return Reply::failure("KEY_ERROR", error);
    }
    let text = String::from_utf8_lossy(&data);
    let line = text.trim();
    if data.len() > 65536 || line.contains(['\r', '\n', '\0']) {
        return Reply::failure(
            "INVALID_ARGUMENT",
            "public key must contain exactly one key line",
        );
    }
    let mut fields = line.split_whitespace();
    let kind = fields.next().unwrap_or_default();
    let material = fields.next().unwrap_or_default();
    if material.is_empty()
        || !["ssh-", "ecdsa-", "sk-"]
            .iter()
            .any(|prefix| kind.starts_with(prefix))
    {
        return Reply::failure(
            "INVALID_ARGUMENT",
            "expected an OpenSSH public key without authorized_keys options",
        );
    }
    let encoding = general_purpose::GeneralPurpose::new(
        &alphabet::STANDARD,
        general_purpose::PAD.with_decode_allow_trailing_bits(true),
    );
    if encoding.decode(material).is_err() {
        return Reply::failure("INVALID_ARGUMENT", "invalid public key encoding");
    }
    let key = match snapshot("vpsctl-public-key-", &format!("{kind} {material}\n")) {
        Ok(path) => path,
        Err(error) => return Reply::failure("KEY_ERROR", error),
    };
    let validation = app.local(
        "ssh-keygen",
        &["-l".into(), "-f".into(), key.display().to_string()],
    );
    if !validation.ok() {
        return validation;
    }
    match token() {
        Ok(backup) => change(app, host, &backup, Some((kind, material))),
        Err(error) => Reply::failure("LOCAL_IO", error),
    }
}

fn change(app: &App, host: &str, backup: &str, key: Option<(&str, &str)>) -> Reply {
    let (action, kind, material) = match key {
        Some((kind, material)) => ("add", kind, material),
        None => ("rollback", "", ""),
    };
    let script = format!(
        "action={action}\nbackup=.vpsctl-key-backups/{}\nkind={}\nmaterial={}\n{}",
        quote(backup),
        quote(kind),
        quote(material),
        include_str!("key.sh")
    );
    let mut reply = app.script(host, &script);
    if let (Status::Completed, Some(exit @ 1..)) = (&reply.status, reply.exit_code) {
        let code = match exit {
            41 => "UNSAFE_STORAGE",
            42 => "LOCKED",
            43 => "BACKUP_NOT_FOUND",
            44 => "ALREADY_EXISTS",
            _ => "KEY_ERROR",
        };
        let detail = reply.stderr.trim();
        let message = if detail.is_empty() {
            format!("remote key {action} failed")
        } else {
            detail.to_owned()
        };
        reply.set_error(Status::Failed, code, message);
        reply.exit_code = None;
    }
    let preconnect_failure = reply.error.as_ref().is_some_and(|err| {
        matches!(
            err.code,
            "HOST_KEY_REJECTED" | "AUTH_FAILED" | "CONNECT_FAILED"
        )
    });
    if reply.ok() {
        let mut data = json!({"host": host, "backup": backup, "action": action});
        if key.is_some() {
            data["changed"] = json!(reply.stdout.trim() == "added");
        } else {
            data["restored"] = json!(true);
        }
        reply.data = data;
    } else if key.is_some() && !preconnect_failure {
        reply.data = json!({"host": host, "backup": backup, "action": action});
    }
    reply
}

fn verify(app: &App, host: &str, identity: &str) -> Reply {
    let path = match absolute(identity) {
        Ok(path) if hosts::simple_value(&path) => path,
        _ => return Reply::failure("INVALID_ARGUMENT", "invalid identity path"),
    };
    match fs::metadata(&path) {
        Ok(info) if info.is_file() => {}
        Ok(_) => return Reply::failure("KEY_ERROR", "identity must be a regular file"),
        Err(error) => return Reply::failure("KEY_ERROR", error),
    }
    let resolved = hosts::resolved(app, host, true);
    if !resolved.ok() {
        return resolved;
    }
    if resolved.truncated {
        return Reply::failure(
            "OUTPUT_LIMIT",
            "resolved SSH configuration exceeded output limit",
        );
    }
    let mut config = format!("Host *\n    IdentityFile \"{path}\"\n    CertificateFile none\n");
    for line in resolved.stdout.lines() {
        let mut fields = line.split_whitespace();
        let Some(name) = fields.next() else { continue };
        match name.to_ascii_lowercase().as_str() {
            "identityfile" | "certificatefile" => continue,
            "proxyjump" if fields.next().is_some_and(|jump| jump != "none") => {
                return Reply::failure(
                    "UNSUPPORTED_CONFIG",
                    "isolated key verification cannot safely flatten ProxyJump configuration; normal exec and transfers still support ProxyJump",
                );
            }
            _ => {}
        }
        config.push_str(line);
        config.push('\n');
    }
    let file = match snapshot("vpsctl-verify-config-", &config) {
        Ok(file) => file,
        Err(error) => return Reply::failure("KEY_ERROR", error),
    };
    let mut isolated = app.clone();
    isolated.config = file.display().to_string();
    let mut options = Vec::new();
    for option in [
        "IdentitiesOnly=yes",
        "ControlMaster=no",
        "ControlPath=none",
        "ControlPersist=no",
        "AddKeysToAgent=no",
    ] {
        options.extend(["-o".to_owned(), option.to_owned()]);
    }
    options.extend(isolated.ssh_options());
    options.extend([host.to_owned(), "true".to_owned()]);
    let mut reply = app.ssh_direct(&options);
    if reply.ok() {
        reply.data =
            json!({"host": host, "identity": path, "verified": "fresh public-key authentication"});
    } else if reply.error.is_none() {
        reply.set_error(
            Status::Failed,
            "KEY_VERIFY_FAILED",
            "isolated key verification failed",
        );
        reply.exit_code = None;
    }
    reply
}
