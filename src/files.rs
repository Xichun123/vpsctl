use crate::{App, Args, Reply, Status, quote};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use tempfile::NamedTempFile;

pub fn run(app: &App, direction: &str, args: &Args) -> Reply {
    let overwrite = args.flag("overwrite");
    if direction == "transfer" {
        return transfer(app, args, overwrite);
    }
    let local = match std::path::absolute(args.get("local")) {
        Ok(path) => path,
        Err(error) => return Reply::failure("LOCAL_IO", error),
    };
    let host = args.get("host");
    let remote = args.get("remote");
    let result = if args.flag("recursive") || args.flag("resume") {
        rsync(app, direction, args, &local)
    } else if direction == "upload" {
        upload(app, host, &local, remote, overwrite)
    } else {
        download(app, host, &local, remote, overwrite)
    };
    result.unwrap_or_else(|error| Reply::failure("LOCAL_IO", error))
}

fn digest(file: &mut File) -> io::Result<(String, u64)> {
    file.rewind()?;
    let mut sha = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        sha.update(&buffer[..count]);
        size += count as u64;
    }
    file.rewind()?;
    let mut checksum = String::with_capacity(64);
    for byte in sha.finalize() {
        write!(checksum, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok((checksum, size))
}

fn receive(path: &str, sha: &str, size: u64, overwrite: bool) -> String {
    let exists_guard = if overwrite {
        ""
    } else {
        r#"[ ! -e "$target" ] || { echo 'destination already exists; use --overwrite to replace' >&2; exit 44; }
"#
    };
    let commit = if overwrite {
        r#"mv -fT -- "$tmp" "$target""#
    } else {
        r#"ln -T -- "$tmp" "$target" || { [ -e "$target" ] && exit 44; exit 1; }"#
    };
    let script = format!(
        r#"set -eu
umask 077
target={}
[ ! -L "$target" ] && {{ [ ! -e "$target" ] || [ -f "$target" ]; }} || {{ echo 'nonregular destination rejected' >&2; exit 41; }}
{exists_guard}tmp=$(mktemp -- "${{target}}.vpsctl.XXXXXXXX")
trap 'rm -f -- "$tmp"' EXIT
trap 'exit 130' HUP INT TERM
cat > "$tmp"
[ "$(wc -c < "$tmp")" -eq {size} ] || {{ echo 'size mismatch' >&2; exit 42; }}
actual=$(sha256sum < "$tmp")
[ "${{actual%% *}}" = '{sha}' ] || {{ echo 'checksum mismatch' >&2; exit 43; }}
{commit}"#,
        quote(path)
    );
    format!("sh -c {}", quote(&script))
}

fn classify_receive_failure(reply: &mut Reply) {
    if let (Status::Completed, Some(code @ 1..)) = (&reply.status, reply.exit_code) {
        let (err_code, msg) = match code {
            41 => ("NONREGULAR_TARGET", "destination must be a regular file"),
            42 => (
                "SIZE_MISMATCH",
                "transferred byte count did not match source; destination not replaced",
            ),
            43 => (
                "CHECKSUM_MISMATCH",
                "checksum mismatch; destination not replaced",
            ),
            44 => (
                "DESTINATION_EXISTS",
                "use --overwrite to replace destination",
            ),
            _ => ("TRANSFER_FAILED", "remote file transfer failed"),
        };
        reply.set_error(Status::Failed, err_code, msg);
        reply.exit_code = None;
    }
}

fn upload(app: &App, host: &str, local: &Path, remote: &str, overwrite: bool) -> io::Result<Reply> {
    if !local.metadata()?.is_file() {
        return Ok(Reply::invalid_field("local", "expected a regular file"));
    }
    let mut source = File::open(local)?;
    let (sha, size) = digest(&mut source)?;
    let mut result = app.stream(
        host,
        &receive(remote, &sha, size, overwrite),
        source.into(),
        Stdio::piped(),
    );
    classify_receive_failure(&mut result);
    result.data = json!({
        "host": host,
        "path": remote,
        "bytes": size,
        "sha256": sha,
        "atomic": true,
        "overwrite": overwrite,
        "committed": result.ok(),
    });
    Ok(result)
}

fn probe(app: &App, host: &str, path: &str) -> Result<(String, u64), Box<Reply>> {
    let mut protocol = app.clone();
    protocol.max_output = 4096;
    let path = quote(path);
    let script = format!(
        "set -eu\nif [ ! -e {path} ] && [ ! -L {path} ]; then echo 'remote source not found' >&2; exit 44; fi\nif [ -L {path} ] || [ ! -f {path} ]; then echo 'nonregular remote source rejected' >&2; exit 41; fi\nsha256sum < {path}\nwc -c < {path}\n"
    );
    let mut reply = protocol.script(host, &script);
    if !reply.ok() {
        if let (Status::Completed, Some(code @ 1..)) = (&reply.status, reply.exit_code) {
            let (err_code, msg) = match code {
                41 => ("NONREGULAR_SOURCE", "remote source must be a regular file"),
                44 => ("REMOTE_NOT_FOUND", "remote source file does not exist"),
                _ => ("TRANSFER_FAILED", "failed to inspect remote source file"),
            };
            reply.set_error(Status::Failed, err_code, msg);
            reply.exit_code = None;
        }
        return Err(Box::new(reply));
    }
    let fields: Vec<_> = reply.stdout.split_whitespace().collect();
    if !reply.truncated
        && let [sha, "-", bytes] = fields.as_slice()
        && sha.len() == 64
        && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        && let Ok(size) = bytes.parse::<u64>()
    {
        return Ok((sha.to_ascii_lowercase(), size));
    }
    Err(Box::new(Reply::failure(
        "PROTOCOL_ERROR",
        "invalid source checksum or size",
    )))
}

fn download(
    app: &App,
    host: &str,
    local: &Path,
    remote: &str,
    overwrite: bool,
) -> io::Result<Reply> {
    match fs::symlink_metadata(local) {
        Ok(_) if !overwrite => {
            return Ok(Reply::failure(
                "DESTINATION_EXISTS",
                "use --overwrite to replace destination",
            ));
        }
        Ok(info) if !info.is_file() => {
            return Ok(Reply::failure(
                "NONREGULAR_TARGET",
                "local destination must be a regular file",
            ));
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => (),
    }
    let expected = match probe(app, host, remote) {
        Ok(expected) => expected,
        Err(reply) => return Ok(*reply),
    };
    let Some(parent) = local.parent() else {
        return Ok(Reply::invalid("expected a local file"));
    };
    let mut staged = NamedTempFile::new_in(parent)?;
    let mut reply = app.stream(
        host,
        &format!("cat -- {}", quote(remote)),
        Stdio::null(),
        staged.as_file().try_clone()?.into(),
    );
    if !reply.ok() {
        if let (Status::Completed, Some(1..)) = (&reply.status, reply.exit_code) {
            reply.set_error(
                Status::Failed,
                "TRANSFER_FAILED",
                "failed to read remote source file",
            );
            reply.exit_code = None;
        }
        return Ok(reply);
    }
    if digest(staged.as_file_mut())? != expected {
        return Ok(Reply::failure(
            "CHECKSUM_MISMATCH",
            "source changed or transfer corrupted; destination not replaced",
        ));
    }
    staged.as_file().sync_all()?;
    if overwrite {
        staged.persist(local)?;
    } else {
        staged.persist_noclobber(local)?;
    }
    Ok(Reply::success(
        json!({"host":host,"path":local,"bytes":expected.1,"sha256":expected.0,"atomic":true,"overwrite":overwrite,"committed":true}),
    ))
}

fn transfer(app: &App, args: &Args, overwrite: bool) -> Reply {
    let source = args.get("source-host");
    let destination = args.get("destination-host");
    let from = args.get("source-path");
    let to = args.get("destination-path");
    let (sha, size) = match probe(app, source, from) {
        Ok(expected) => expected,
        Err(reply) => return *reply,
    };
    let (reader, writer) = match io::pipe() {
        Ok(pipe) => pipe,
        Err(error) => return Reply::failure("LOCAL_IO", error),
    };
    let (sent, mut result) = std::thread::scope(|scope| {
        let sender = scope.spawn(move || {
            app.stream(
                source,
                &format!("cat -- {}", quote(from)),
                Stdio::null(),
                writer.into(),
            )
        });
        let result = app.stream(
            destination,
            &receive(to, &sha, size, overwrite),
            reader.into(),
            Stdio::piped(),
        );
        if !result.ok() {
            app.canceled.store(true, Ordering::Relaxed);
        }
        (sender.join().unwrap(), result)
    });
    classify_receive_failure(&mut result);
    result.data = json!({
        "source_host": source,
        "destination_host": destination,
        "path": to,
        "bytes": size,
        "sha256": sha,
        "mode": "stream",
        "atomic": true,
        "overwrite": overwrite,
        "committed": result.ok(),
    });
    if !sent.ok() && result.ok() {
        result.set_error(
            Status::Unknown,
            "TRANSFER_SOURCE_FAILED",
            "source stream failed; inspect destination before retrying",
        );
        result.exit_code = None;
        result.stderr = sent.stderr;
        result.truncated |= sent.truncated;
        result.data["committed"] = serde_json::Value::Null;
    } else if !sent.ok() {
        if !sent.stderr.is_empty() {
            let prefix = format!("source: {}\n", sent.stderr.trim_end());
            result.stderr = format!("{prefix}{}", result.stderr);
        }
        if let Some(err) = sent.error {
            result.data["source_error"] = json!(err);
        }
        result.truncated |= sent.truncated;
    }
    result
}

fn rsync(app: &App, direction: &str, args: &Args, path: &Path) -> io::Result<Reply> {
    let host = args.get("host");
    let recursive = args.flag("recursive");
    let overwrite = args.flag("overwrite");
    if direction == "upload" && path.metadata()?.is_dir() != recursive {
        return Ok(Reply::invalid(
            "directory uploads require --recursive; file uploads must omit it",
        ));
    }
    let mut local = path.to_string_lossy().into_owned();
    let mut remote = args.get("remote").to_owned();
    let mut options = [
        "--times",
        "--perms",
        "--partial",
        "--delay-updates",
        "--protect-args",
        "--safe-links",
        "--no-specials",
        "--no-devices",
        "--chmod=Fu=rw,Fgo=,Du=rwx,Dgo=",
        "-e",
    ]
    .map(String::from)
    .to_vec();
    let ssh = app
        .ssh_options()
        .iter()
        .map(|arg| format!("'{}'", arg.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(" ");
    options.push(format!("ssh {ssh}"));
    if recursive {
        options.push("--recursive".into());
        local = format!("{}/", local.trim_end_matches('/'));
        remote = format!("{}/", remote.trim_end_matches('/'));
    }
    if !overwrite {
        options.push("--ignore-existing".into());
    }
    options.push("--".into());
    let endpoint = format!("{host}:{remote}");
    if direction == "upload" {
        options.extend([local.clone(), endpoint]);
    } else {
        options.extend([endpoint, local.clone()]);
    }
    let mut reply = app.local("rsync", &options);
    reply.data = json!({"host":host,"local_path":local,"remote_path":remote,"atomic":false,"resume":true,"existing_files":if overwrite {"updated"} else {"skipped"}});
    if !reply.ok() && reply.exit_code.is_some() {
        reply.set_error(
            Status::Failed,
            "TRANSFER_FAILED",
            "rsync failed; some files may have changed; requires rsync 3+ at both ends",
        );
        reply.exit_code = None;
    }
    Ok(reply)
}
