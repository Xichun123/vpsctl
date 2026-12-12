use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join("ssh");
        fs::write(
            &ssh,
            r#"#!/bin/sh
printf '%s\n' "$@" >> "$HOME/calls"
for arg do
    if [ "$last" = -E ]; then diagnostic=$arg; fi
    host=$last
    last=$arg
done
case "$host" in
    auth) echo 'Permission denied (publickey).' >> "$diagnostic"; exit 255;;
    changed) echo 'Host key verification failed.' >> "$diagnostic"; exit 255;;
    refused) echo 'Connection refused' >> "$diagnostic"; exit 255;;
    missing) exit 0;;
    lingering) cat >/dev/null; printf partial; sleep 2 & exit 255;;
    drop) echo 'Permission denied (publickey).' >&2; exit 255;;
    short) head -c 19 | /bin/sh -c "$last"; exit $?;;
    corrupt) case "$last" in 'cat -- '*) printf 'wrong bytes'; exit 0;; esac;;
esac
exec /bin/sh -c "$last"
"#,
        )
        .unwrap();
        fs::set_permissions(ssh, fs::Permissions::from_mode(0o700)).unwrap();
        if cfg!(target_os = "macos") {
            let sha = dir.path().join("sha256sum");
            fs::write(&sha, "#!/bin/sh\nexec /usr/bin/shasum -a 256\n").unwrap();
            fs::set_permissions(sha, fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self(dir)
    }

    fn invoke(&self, args: &[&str], input: &[u8]) -> Value {
        let home = self.0.path();
        let mut process = Command::new(env!("CARGO_BIN_EXE_vpsctl"))
            .args(args)
            .current_dir(home)
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("PATH", format!("{}:/usr/bin:/bin:/sbin", home.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        process.stdin.take().unwrap().write_all(input).unwrap();
        let output = process.wait_with_output().unwrap();
        assert!(
            output.stderr.is_empty(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        for field in [
            "status",
            "exit_code",
            "error",
            "stdout",
            "stderr",
            "truncated",
        ] {
            assert!(reply.get(field).is_some());
        }
        let ok =
            reply["error"].is_null() && (reply["exit_code"] == 0 || reply["status"] == "running");
        assert_eq!(
            output.status.code(),
            Some(i32::from(!ok)),
            "{args:?}: {reply}"
        );
        reply
    }

    fn run(&self, args: &[&str]) -> Value {
        self.invoke(args, &[])
    }
}

#[test]
fn schema_and_help_share_the_parser() {
    let fixture = Fixture::new();
    let schema = fixture.run(&["schema", "exec"]);
    let invalid = fixture.run(&["exec", "fixture", "--stdin", "secret"]);
    assert_eq!(invalid["next"]["argv"], json!(["schema", "exec"]));
    assert_eq!(schema, fixture.run(&["exec", "--help"]));
    assert_eq!(
        schema["data"]["exactly_one"],
        json!(["command", "script-file", "stdin"])
    );
    assert_eq!(
        fixture.run(&["job", "output", "--help"])["data"]["command"],
        "job output"
    );
    assert_eq!(
        fixture.run(&["schema", "cluster"])["data"]["effect"],
        "execute_remote_batch"
    );
    assert!(fixture.run(&["--version"])["data"]["version"].is_string());
    assert_eq!(
        fixture.run(&["schema", "invalid"])["error"]["code"],
        "INVALID_ARGUMENT"
    );
}

#[test]
fn rsync_is_explicit_and_private_and_reports_partial_failure() {
    let fixture = Fixture::new();
    let root = fixture.0.path();
    let executable = root.join("rsync");
    fs::write(
        &executable,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > args\n[ ! -f fail ]\n",
    )
    .unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(root.join("folder")).unwrap();
    let result = fixture.run(&["upload", "web", "folder", "/remote folder", "--recursive"]);
    assert_eq!(result["data"]["atomic"], false);
    assert_eq!(result["exit_code"], 0);
    let arguments = fs::read_to_string(root.join("args")).unwrap();
    for expected in [
        "--ignore-existing",
        "--recursive",
        "--partial",
        "--protect-args",
        "--chmod=Fu=rw,Fgo=,Du=rwx,Dgo=",
        "web:/remote folder/",
    ] {
        assert!(
            arguments.lines().any(|line| line == expected),
            "missing {expected}"
        );
    }
    assert!(arguments.contains("StrictHostKeyChecking=yes"));
    fs::write(root.join("fail"), "").unwrap();
    let failure = fixture.run(&[
        "download",
        "web",
        "/remote",
        "local",
        "--resume",
        "--overwrite",
    ]);
    assert_eq!(failure["error"]["code"], "TRANSFER_FAILED");
    assert_eq!(failure["next"]["retry_automatically"], false);
    assert!(
        !fs::read_to_string(root.join("args"))
            .unwrap()
            .contains("--ignore-existing")
    );
}

#[test]
fn dry_run_has_no_external_effects_or_script_echo() {
    let fixture = Fixture::new();
    let before = fs::read_dir(fixture.0.path()).unwrap().count();
    for args in [
        &[
            "host",
            "add",
            "--alias",
            "web",
            "--hostname",
            "example.invalid",
        ][..],
        &["host", "show", "web"],
        &["exec", "web", "--stdin"],
        &["exec", "web", "--detach", "touch secret"],
        &["cluster", "--hosts", "web,db", "--script-file", "missing"],
        &["tunnel", "list"],
        &["upload", "web", "missing", "/file", "--overwrite"],
        &["key", "add", "web", "--public-key", "missing"],
        &["job", "status", "web", "0123456789abcdef0123456789abcdef"],
    ] {
        let result = fixture.run(&[&["--dry-run"][..], args].concat());
        assert_eq!(result["data"]["executed"], false, "{args:?}: {result}");
        assert!(!result.to_string().contains("secret"));
    }
    assert_eq!(fs::read_dir(fixture.0.path()).unwrap().count(), before);
}

#[test]
fn invalid_requests_fail_before_ssh_in_both_modes() {
    let fixture = Fixture::new();
    for args in [
        &["--timeout", "invalid", "exec", "web", "true"][..],
        &["--max-output", "0", "exec", "web", "true"],
        &["exec", "web", "--stdin", "secret"],
        &["exec", "web", "secret", "extra"],
        &["exec", "--", "-oBad", "true"],
        &["exec", "web", "--cwd", "relative", "true"],
        &["cluster", "--hosts", "host,host", "secret"],
        &["cluster", "--hosts", "host", "--parallel", "65", "secret"],
        &["download", "web", "relative", "dest"],
        &["upload", "web", "source", "/"],
        &["transfer", "web", "/a", "web", "/a"],
        &["host", "update", "--alias", "web"],
    ] {
        for flags in [&[][..], &["--dry-run"]] {
            let result = fixture.run(&[flags, args].concat());
            assert_eq!(
                result["error"]["code"], "INVALID_ARGUMENT",
                "{args:?}: {result}"
            );
            assert_eq!(result["next"]["action"], "check_schema");
            assert!(!result.to_string().contains("secret"));
        }
    }
    assert!(!fixture.0.path().join("calls").exists());
}

#[test]
fn transport_and_remote_exit_codes_are_distinct() {
    let fixture = Fixture::new();
    let result = fixture.run(&[
        "--ssh-config",
        "config file",
        "exec",
        "local",
        "printf ok; printf warning >&2; exit 255",
    ]);
    assert_eq!(result["status"], "completed");
    assert_eq!(result["exit_code"], 255);
    assert_eq!(result["stdout"], "ok");
    assert_eq!(result["stderr"], "warning");
    let calls = fs::read_to_string(fixture.0.path().join("calls")).unwrap();
    for required in [
        "config file",
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "PasswordAuthentication=no",
        "KbdInteractiveAuthentication=no",
        "ForwardAgent=no",
        "PermitLocalCommand=no",
    ] {
        assert!(calls.lines().any(|arg| arg == required), "{required}");
    }
    for (host, code) in [
        ("auth", "AUTH_FAILED"),
        ("changed", "HOST_KEY_REJECTED"),
        ("refused", "CONNECT_FAILED"),
        ("missing", "OUTCOME_UNKNOWN"),
        ("drop", "OUTCOME_UNKNOWN"),
    ] {
        let reply = fixture.run(&["exec", host, "true"]);
        assert_eq!(reply["error"]["code"], code, "{reply}");
        assert!(reply["exit_code"].is_null());
        assert_eq!(reply["next"]["retry_automatically"], false);
    }
}

#[test]
fn bounded_capture_and_cancellation() {
    let fixture = Fixture::new();
    for (text, truncated) in [("abc", false), ("abcdef", true)] {
        let reply = fixture.run(&[
            "--max-output",
            "3",
            "exec",
            "local",
            &format!("printf {text}; printf {text} >&2"),
        ]);
        assert_eq!(reply["truncated"], truncated);
        assert_eq!(reply["stdout"], "abc");
        assert_eq!(reply["stderr"], "abc");
    }
    let start = Instant::now();
    let reply = fixture.run(&["--timeout", "80ms", "exec", "local", "sleep 10"]);
    assert_eq!(reply["status"], "unknown");
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn inherited_pipes_cannot_extend_local_timeout() {
    let fixture = Fixture::new();
    let start = Instant::now();
    let reply = fixture.run(&["--timeout", "100ms", "exec", "lingering", "true"]);
    assert_eq!(reply["status"], "unknown");
    assert_eq!(reply["stdout"], "partial");
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn scripts_are_complete_before_execution_and_isolated_from_stdin() {
    let fixture = Fixture::new();
    let script = format!(
        "cat >/dev/null\nread value || :\ncat <<'DATA'\n$literal 'quoted'\nDATA\n{}printf done",
        "# padding\n".repeat(32768)
    );
    let result = fixture.invoke(&["exec", "local", "--stdin"], script.as_bytes());
    assert_eq!(result["stdout"], "$literal 'quoted'\ndone");
    let result = fixture.run(&["exec", "short", "touch unsafe\n       printf done"]);
    assert_ne!(result["exit_code"], 0);
    assert!(!fixture.0.path().join("unsafe").exists());
    fs::write(fixture.0.path().join("script"), "printf done").unwrap();
    assert_eq!(
        fixture.run(&["exec", "local", "--script-file", "script", "--cwd", "/"])["stdout"],
        "done"
    );
    assert_eq!(
        fixture.invoke(&["exec", "local", "--stdin"], b"echo\0bad")["error"]["code"],
        "INVALID_ARGUMENT"
    );
}

#[test]
fn batch_is_ordered_and_reports_partial_results() {
    let fixture = Fixture::new();
    let result = fixture.invoke(
        &[
            "cluster",
            "--hosts",
            "first,auth,drop,last",
            "--parallel",
            "2",
            "--stdin",
        ],
        b"printf ok",
    );
    assert_eq!(result["error"]["code"], "BATCH_FAILED");
    assert_eq!(result["next"]["action"], "inspect_each_host");
    for (index, host) in ["first", "auth", "drop", "last"].iter().enumerate() {
        assert_eq!(result["data"][index]["host"], *host);
    }
    assert_eq!(result["data"][0]["result"]["stdout"], "ok");
    assert_eq!(result["data"][1]["result"]["error"]["code"], "AUTH_FAILED");
    assert_eq!(result["data"][2]["result"]["status"], "unknown");
    assert_eq!(result["data"][3]["result"]["stdout"], "ok");
}

#[test]
fn download_checksums_a_partial_final_block() {
    let fixture = Fixture::new();
    let source = fixture.0.path().join("source");
    fs::write(&source, vec![b'a'; 1_000_000]).unwrap();
    let result = fixture.run(&["download", "local", source.to_str().unwrap(), "destination"]);
    assert_eq!(result["exit_code"], 0, "{result}");
    assert_eq!(result["data"]["bytes"], 1_000_000);
    assert_eq!(
        result["data"]["sha256"],
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn download_verifies_bytes_and_protects_existing_destination() {
    let fixture = Fixture::new();
    let home = fixture.0.path();
    let source = home.join("source ' $file");
    let path = source.to_str().unwrap();
    let payload = b"hello\x00world\n";
    fs::write(&source, payload).unwrap();
    let result = fixture.run(&[
        "--max-output",
        "1",
        "download",
        "local",
        path,
        "destination",
    ]);
    assert_eq!(result["exit_code"], 0, "{result}");
    let dest = home.join("destination");
    assert_eq!(fs::read(&dest).unwrap(), payload);
    assert_eq!(dest.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let result = fixture.run(&["download", "local", path, "destination"]);
    assert_eq!(result["error"]["code"], "DESTINATION_EXISTS");
    let result = fixture.run(&["download", "corrupt", path, "destination", "--overwrite"]);
    assert_eq!(result["error"]["code"], "CHECKSUM_MISMATCH");
    assert_eq!(fs::read(dest).unwrap(), payload);
    let directory = home.join("directory");
    fs::create_dir(&directory).unwrap();
    let target = directory.to_str().unwrap();
    for args in [
        &["upload", "local", path, target, "--overwrite"][..],
        &["transfer", "local", path, "other", target],
    ] {
        let rejected = fixture.run(args);
        assert_ne!(rejected["exit_code"], 0, "{rejected}");
        assert!(
            rejected["stderr"]
                .as_str()
                .unwrap()
                .contains("nonregular destination")
        );
    }
    assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
}

#[test]
#[cfg(target_os = "linux")]
fn verified_upload_and_cross_host_stream() {
    let fixture = Fixture::new();
    let home = fixture.0.path();
    let dest = home.join("destination ' name");
    let other = home.join("other");
    let path = dest.to_str().unwrap();
    fs::write(home.join("local"), "first").unwrap();
    let upload = ["upload", "fixture", "local", path];
    assert_eq!(fixture.run(&upload)["exit_code"], 0);
    let payload = vec![0xab; 1024 * 1024];
    fs::write(home.join("local"), &payload).unwrap();
    assert_ne!(fixture.run(&upload)["exit_code"], 0);
    assert_eq!(fs::read(&dest).unwrap(), b"first");
    assert_eq!(
        fixture.run(&[&upload[..], &["--overwrite"]].concat())["exit_code"],
        0
    );
    let result = fixture.run(&[
        "--max-output",
        "1",
        "transfer",
        "fixture",
        path,
        "other",
        other.to_str().unwrap(),
    ]);
    assert_eq!(result["exit_code"], 0, "{result}");
    assert_eq!(fs::read(other).unwrap(), payload);
}
