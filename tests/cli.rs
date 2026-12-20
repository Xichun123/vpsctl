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
    password) echo 'Permission denied (password).' >> "$diagnostic"; exit 255;;
    changed) echo 'Host key verification failed.' >> "$diagnostic"; exit 255;;
    refused) echo 'Connection refused' >> "$diagnostic"; exit 255;;
    timedout) echo 'Operation timed out' >> "$diagnostic"; exit 255;;
    missing) exit 0;;
    lingering) cat >/dev/null; printf partial; sleep 2 & exit 255;;
    drop) echo 'Permission denied (publickey).' >&2; exit 255;;
    short) head -c 19 | /bin/sh -c "$last"; exit $?;;
    corrupt) case "$last" in 'cat -- '*) printf 'wrong bytes'; exit 0;; esac;;
    srcfail) case "$last" in 'cat -- '*) echo 'source read denied' >&2; exit 1;; esac;;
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
        let raw = std::str::from_utf8(&output.stdout).unwrap();
        assert!(
            raw.starts_with("{\"status\":"),
            "status must be first top-level field: {raw}"
        );
        let status_pos = raw.find("\"status\":").unwrap();
        let error_pos = raw.find("\"error\":").unwrap();
        let stdout_pos = raw.rfind("\"stdout\":").unwrap();
        let stderr_pos = raw.rfind("\"stderr\":").unwrap();
        assert!(
            status_pos < error_pos && error_pos < stdout_pos && stdout_pos < stderr_pos,
            "top-level control fields must precede stdout/stderr: {raw}"
        );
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
    let root = fixture.run(&["schema"]);
    let commands = root["data"]["commands"].as_array().unwrap();
    assert!(commands.iter().any(|item| item["name"] == "host"
        && item["effect"].is_string()
        && item["usage"] == "vpsctl host <list|find|show|add|update|delete>"
        && item["summary"].is_string()));
    assert!(
        !commands
            .iter()
            .any(|item| item["name"] == "list" || item["name"] == "find" || item["name"] == "help")
    );
    assert_eq!(root["data"]["example"], "vpsctl host list");
    assert!(
        root["data"]["usage"]
            .as_str()
            .unwrap()
            .contains("--help and schema are identical")
    );
    let globals = root["data"]["global_options"].as_array().unwrap();
    assert!(
        globals
            .iter()
            .any(|arg| arg["name"] == "timeout" && arg["default"] == "60s")
    );
    assert!(
        globals
            .iter()
            .any(|arg| arg["name"] == "max-output" && arg["default"] == "65536")
    );

    let schema = fixture.run(&["schema", "exec"]);
    assert!(schema["data"].get("global_options").is_none());
    assert!(
        schema["data"]["usage"]
            .as_str()
            .unwrap()
            .starts_with("vpsctl exec <host> (<command>|--script-file <script-file>|--stdin)")
    );
    assert_eq!(schema, fixture.run(&["help", "exec"]));
    let invalid = fixture.run(&["exec", "fixture", "--stdin", "secret"]);
    assert_eq!(invalid["next"]["argv"], json!(["schema", "exec"]));
    assert_eq!(schema, fixture.run(&["exec", "--help"]));
    assert_eq!(
        schema["data"]["exactly_one"],
        json!(["command", "script-file", "stdin"])
    );
    assert!(schema["data"]["returns"].is_array());
    assert!(schema["data"]["errors"].is_array());
    assert!(schema["data"]["example"].is_string());

    let job_group = fixture.run(&["schema", "job"]);
    assert!(job_group["data"].get("global_options").is_none());
    let job_cmds = job_group["data"]["commands"].as_array().unwrap();
    assert!(job_cmds.iter().any(|item| item["name"] == "output"
        && item["usage"] == "vpsctl job output <host> <id> [--cursor 0] [--limit 65536] [--raw]"));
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
    assert_eq!(
        fixture.run(&["--version", "exec", "local", "true"])["error"]["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        fixture.run(&["--dry-run", "schema", "exec"])["error"]["code"],
        "INVALID_ARGUMENT"
    );
    let post_global = fixture.run(&["exec", "local", "--max-output", "3", "printf abcdef"]);
    assert_eq!(post_global["stdout"], "abc");
    assert_eq!(post_global["truncated"], true);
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
    let root = fixture.0.path();
    fs::write(root.join("ok.sh"), "printf ok").unwrap();
    fs::write(root.join("payload.bin"), "abc").unwrap();
    fs::write(root.join("key.pub"), "ssh-ed25519 YWJj\n").unwrap();
    let before = fs::read_dir(root).unwrap().count();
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
        &["cluster", "--hosts", "web,db", "--script-file", "ok.sh"],
        &["tunnel", "list"],
        &["upload", "web", "payload.bin", "/file", "--overwrite"],
        &["key", "add", "web", "--public-key", "key.pub"],
        &["job", "status", "web", "0123456789abcdef0123456789abcdef"],
    ] {
        let result = fixture.run(&[&["--dry-run"][..], args].concat());
        assert_eq!(result["status"], "completed", "{args:?}: {result}");
        assert_eq!(result["data"]["executed"], false, "{args:?}: {result}");
        assert_eq!(result["data"]["preflight_ok"], true, "{args:?}: {result}");
        assert!(
            result["data"]["ssh_config"]
                .as_str()
                .unwrap()
                .ends_with(".ssh/config"),
            "{args:?}: {result}"
        );
        assert!(result["data"]["not_checked"].is_array());
        assert!(!result.to_string().contains("secret"));
    }
    for args in [
        &["cluster", "--hosts", "web,db", "--script-file", "missing"][..],
        &["upload", "web", "missing", "/file"],
        &["download", "web", "/remote", "payload.bin"],
        &["key", "add", "web", "--public-key", "missing"],
        &["host", "delete", "--alias", "nonexistent"],
    ] {
        let result = fixture.run(&[&["--dry-run"][..], args].concat());
        assert_eq!(
            result["error"]["code"], "PREFLIGHT_FAILED",
            "{args:?}: {result}"
        );
        assert_eq!(result["data"]["dry_run"], true, "{args:?}: {result}");
        assert_eq!(result["data"]["executed"], false, "{args:?}: {result}");
        assert_eq!(result["data"]["preflight_ok"], false, "{args:?}: {result}");
        assert!(!result["data"]["issues"].as_array().unwrap().is_empty());
    }
    assert_eq!(fs::read_dir(root).unwrap().count(), before);
}

#[test]
fn invalid_requests_fail_before_ssh_in_both_modes() {
    let fixture = Fixture::new();
    for (args, expected_field) in [
        (
            &["--timeout", "invalid", "exec", "web", "true"][..],
            Some("timeout"),
        ),
        (
            &["--max-output", "0", "exec", "web", "true"],
            Some("max-output"),
        ),
        (&["exec", "web", "--stdin", "secret"], None),
        (&["exec", "web", "secret", "extra"], None),
        (&["exec", "--", "-oBad", "true"], Some("host")),
        (&["exec", "web", "--cwd", "relative", "true"], Some("cwd")),
        (
            &[
                "exec",
                "web",
                "--job-id",
                "0123456789abcdef0123456789abcdef",
                "true",
            ],
            Some("detach"),
        ),
        (
            &["cluster", "--hosts", "host,host", "secret"],
            Some("hosts"),
        ),
        (
            &["cluster", "--hosts", "host", "--parallel", "65", "secret"],
            Some("parallel"),
        ),
        (&["download", "web", "relative", "dest"], Some("remote")),
        (&["upload", "web", "source", "/"], Some("remote")),
        (
            &["transfer", "web", "/a", "web", "/a"],
            Some("destination-path"),
        ),
        (&["host", "update", "--alias", "web"], None),
    ] {
        for flags in [&[][..], &["--dry-run"]] {
            let result = fixture.run(&[flags, args].concat());
            assert_eq!(
                result["error"]["code"], "INVALID_ARGUMENT",
                "{args:?}: {result}"
            );
            if let Some(field) = expected_field {
                assert_eq!(result["error"]["field"], field, "{args:?}: {result}");
            }
            assert_eq!(result["next"]["action"], "check_schema");
            assert!(!result.to_string().contains("secret"));
        }
    }
    let empty_stdin = fixture.invoke(&["exec", "web", "--stdin"], b"");
    assert_eq!(empty_stdin["error"]["code"], "INVALID_ARGUMENT");
    assert_eq!(empty_stdin["error"]["field"], "stdin");
    assert_eq!(empty_stdin["next"]["argv"], json!(["schema", "exec"]));

    let bad_sub = fixture.run(&["host", "resolve", "edge-01"]);
    assert_eq!(bad_sub["error"]["code"], "INVALID_ARGUMENT");
    let bad_sub_msg = bad_sub["error"]["message"].as_str().unwrap();
    assert!(
        bad_sub_msg.contains("valid subcommands: list, find, show, add, update, delete"),
        "{bad_sub}"
    );
    assert!(!bad_sub.to_string().contains("edge-01"));

    let json_flag = fixture.run(&["host", "list", "--json"]);
    assert_eq!(json_flag["error"]["code"], "INVALID_ARGUMENT");
    assert!(
        json_flag["error"]["message"]
            .as_str()
            .unwrap()
            .contains("always outputs JSON"),
        "{json_flag}"
    );

    let extra_exec = fixture.run(&["exec", "web", "--", "sh", "-c", "secret"]);
    assert_eq!(extra_exec["error"]["code"], "INVALID_ARGUMENT");
    let extra_msg = extra_exec["error"]["message"].as_str().unwrap();
    assert!(
        extra_msg.contains("POSIX sh script string") && extra_msg.contains("usage: vpsctl exec"),
        "{extra_exec}"
    );
    assert!(!extra_exec.to_string().contains("secret"));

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
        ("password", "AUTH_FAILED"),
        ("changed", "HOST_KEY_REJECTED"),
        ("refused", "CONNECT_FAILED"),
        ("timedout", "CONNECT_FAILED"),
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
            "--cwd",
            "/",
            "--stdin",
        ],
        b"printf ok",
    );
    assert_eq!(result["error"]["code"], "BATCH_FAILED");
    assert_eq!(result["next"]["action"], "inspect_each_host");
    assert_eq!(
        result["data"]["summary"],
        json!({"total": 4, "succeeded": 2, "failed": 1, "unknown": 1})
    );
    let results = &result["data"]["results"];
    for (index, host) in ["first", "auth", "drop", "last"].iter().enumerate() {
        assert_eq!(results[index]["host"], *host);
    }
    assert_eq!(results[0]["result"]["stdout"], "ok");
    assert_eq!(results[1]["result"]["error"]["code"], "AUTH_FAILED");
    assert_eq!(results[2]["result"]["status"], "unknown");
    assert_eq!(results[3]["result"]["stdout"], "ok");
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
        assert_eq!(rejected["status"], "failed", "{rejected}");
        assert_eq!(rejected["error"]["code"], "NONREGULAR_TARGET", "{rejected}");
        assert!(rejected["exit_code"].is_null());
        assert_eq!(rejected["data"]["committed"], false);
        assert!(
            rejected["stderr"]
                .as_str()
                .unwrap()
                .contains("nonregular destination")
        );
    }
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
    let existing = home.join("existing");
    fs::write(&existing, "keep").unwrap();
    let rejected = fixture.run(&["upload", "local", path, existing.to_str().unwrap()]);
    assert_eq!(rejected["status"], "failed", "{rejected}");
    assert_eq!(
        rejected["error"]["code"], "DESTINATION_EXISTS",
        "{rejected}"
    );
    assert_eq!(rejected["data"]["committed"], false);
    assert_eq!(fs::read(&existing).unwrap(), b"keep");
    let missing_src = fixture.run(&[
        "download",
        "local",
        home.join("does-not-exist").to_str().unwrap(),
        "never-downloaded",
    ]);
    assert_eq!(missing_src["status"], "failed", "{missing_src}");
    assert_eq!(
        missing_src["error"]["code"], "REMOTE_NOT_FOUND",
        "{missing_src}"
    );
    assert!(missing_src["exit_code"].is_null());

    let dir_src = fixture.run(&["download", "local", target, "never-downloaded"]);
    assert_eq!(dir_src["status"], "failed", "{dir_src}");
    assert_eq!(dir_src["error"]["code"], "NONREGULAR_SOURCE", "{dir_src}");
    assert!(dir_src["exit_code"].is_null());

    let src_fail = fixture.run(&[
        "transfer",
        "srcfail",
        path,
        "local",
        home.join("never-created").to_str().unwrap(),
    ]);
    assert_eq!(src_fail["status"], "failed", "{src_fail}");
    assert_eq!(src_fail["error"]["code"], "SIZE_MISMATCH", "{src_fail}");
    assert!(
        src_fail["stderr"]
            .as_str()
            .unwrap()
            .contains("source read denied"),
        "{src_fail}"
    );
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
    let existing = fixture.run(&upload);
    assert_eq!(existing["status"], "failed", "{existing}");
    assert_eq!(
        existing["error"]["code"], "DESTINATION_EXISTS",
        "{existing}"
    );
    assert_eq!(existing["data"]["committed"], false);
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
