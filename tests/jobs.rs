#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use tempfile::TempDir;

const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const START: &[&str] = &["exec", "local", "--detach", "exit 0"];
const LIST: &[&str] = &["job", "list", "local"];
const STATUS: &[&str] = &["job", "status", "local", ID];
const OUTPUT: &[&str] = &["job", "output", "local", ID];
const SIMULATE: &str = r#"size=$(wc -c)
for last do :; done
printf '%-*s' "$((size))" '. "$HOME/response"' | /bin/sh -c "$last""#;

struct Home(TempDir);

impl Home {
    fn new(ssh: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let executable = bin.join("ssh");
        fs::write(
            &executable,
            format!("#!/bin/sh\nexport PATH=/usr/bin:/bin\nprintf . >> \"$HOME/calls\"\n{ssh}\n"),
        )
        .unwrap();
        fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(home.path().join("input"), "must not be delivered to job\n").unwrap();
        Self(home)
    }

    fn run(&self, args: &[&str]) -> Value {
        self.run_with_limit(args, "1024")
    }

    fn run_with_limit(&self, args: &[&str], limit: &str) -> Value {
        let home = self.0.path();
        let output = Command::new(env!("CARGO_BIN_EXE_vpsctl"))
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("PATH", home.join("bin"))
            .current_dir(home)
            .stdin(fs::File::open(home.join("input")).unwrap())
            .args(["--timeout", "5s", "--max-output", limit])
            .args(args)
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{args:?}: {error}: {output:?}"));
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        let ok =
            reply["error"].is_null() && (reply["status"] == "running" || reply["exit_code"] == 0);
        assert_eq!(
            output.status.code(),
            Some(i32::from(!ok)),
            "{args:?}: {reply}"
        );
        reply
    }

    fn respond(&self, args: &[&str], text: &str) -> Value {
        fs::write(self.0.path().join("payload"), text).unwrap();
        fs::write(self.0.path().join("response"), "cat \"$HOME/payload\"\n").unwrap();
        self.run_with_limit(args, "3")
    }
}

fn job_id(reply: &Value) -> &str {
    let data = &reply["data"];
    assert_eq!(data["host"], "local", "{reply}");
    let id = data["job_id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert!(
        id.bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    );
    id
}

fn assert_check_job(reply: &Value, max_output: usize) {
    let id = job_id(reply);
    assert_eq!(reply["next"]["action"], "check_job", "{reply}");
    assert_eq!(reply["next"]["retry_automatically"], false);
    assert_eq!(
        reply["next"]["argv"],
        json!([
            "--timeout=5s",
            format!("--max-output={max_output}"),
            "job",
            "status",
            "local",
            id
        ])
    );
}

fn assert_read_more(reply: &Value, cursor: &str, limit: &str) {
    assert_eq!(reply["next"]["action"], "read_more", "{reply}");
    assert_eq!(
        reply["next"]["argv"],
        json!([
            "--timeout=5s",
            "--max-output=3",
            "job",
            "output",
            "local",
            ID,
            "--cursor",
            cursor,
            "--limit",
            limit
        ])
    );
}

#[test]
fn shell_syntax() {
    let home = Home::new("exec /bin/sh -n");
    let script = "printf '%s' \"quotes ' $()\"\n";
    for args in [
        &["exec", "local", "--detach", script][..],
        LIST,
        STATUS,
        OUTPUT,
    ] {
        let reply = home.run(args);
        assert_eq!(reply["stderr"], "", "{reply}");
        assert_eq!(reply["error"]["code"], "OUTCOME_UNKNOWN", "{reply}");
    }
    let worker = concat!(
        include_str!("../src/jobs/identity.sh"),
        "\n",
        include_str!("../src/jobs/worker.sh")
    );
    let result = Command::new("/bin/sh")
        .args(["-n", "-c", worker])
        .env_clear()
        .env("HOME", home.0.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn response_parsing() {
    let home = Home::new(SIMULATE);
    for (text, top_status, cli_exit, state, job_exit) in [
        ("completed 0\n", "completed", Some(0), "completed", Some(0)),
        ("completed 23\n", "completed", Some(0), "failed", Some(23)),
        ("completed 255\n", "completed", Some(0), "failed", Some(255)),
        ("running\n", "completed", Some(0), "running", None),
        ("unknown\n", "unknown", None, "unknown", None),
    ] {
        let reply = home.respond(STATUS, text);
        assert_eq!(job_id(&reply), ID);
        assert_eq!(reply["status"], top_status, "{reply}");
        assert_eq!(reply["exit_code"], json!(cli_exit), "{reply}");
        assert_eq!(reply["data"]["state"], state, "{reply}");
        assert_eq!(reply["data"]["job_exit_code"], json!(job_exit), "{reply}");
        assert_eq!(reply["stdout"], "");
        assert_eq!(reply["truncated"], false);
        match state {
            "completed" => {
                assert!(reply["error"].is_null());
                assert!(reply["next"].is_null());
            }
            "failed" => {
                assert!(reply["error"].is_null());
                assert_eq!(reply["next"]["action"], "inspect_failure");
                assert_eq!(
                    reply["next"]["argv"],
                    json!([
                        "--timeout=5s",
                        "--max-output=3",
                        "job",
                        "output",
                        "local",
                        ID,
                        "--cursor",
                        "0"
                    ])
                );
            }
            "running" => {
                assert!(reply["error"].is_null());
                assert_check_job(&reply, 3);
            }
            "unknown" => {
                assert_eq!(reply["error"]["code"], "OUTCOME_UNKNOWN");
                assert_eq!(reply["next"]["action"], "reconcile");
            }
            _ => unreachable!(),
        }
    }
    for (text, stdout, encoded, size, next, has_more, binary) in [
        ("8 3\nYWJj\n", "abc", None, 8, 3, true, false),
        ("3 3\nYW\r\nJj\n", "abc", None, 3, 3, false, false),
        ("3 3\n//8A\n", "\u{fffd}\0", Some("//8A"), 3, 3, false, true),
        ("0 0\n", "", None, 0, 0, false, false),
    ] {
        let reply = home.respond(OUTPUT, text);
        assert_eq!(reply["status"], "completed", "{reply}");
        assert_eq!(reply["exit_code"], 0);
        assert!(reply["error"].is_null());
        assert_eq!(reply["stdout"], stdout);
        assert_eq!(reply["truncated"], false);
        if has_more {
            assert_read_more(&reply, "3", "65536");
        } else {
            assert!(reply["next"].is_null());
        }
        let mut expected = json!({
            "host": "local",
            "job_id": ID,
            "cursor": 0,
            "next_cursor": next,
            "size": size,
            "has_more": has_more,
        });
        if let Some(b64) = encoded {
            expected["output_base64"] = json!(b64);
        }
        if binary {
            expected["binary"] = json!(true);
        }
        assert_eq!(reply["data"], expected, "{reply}");
    }
    let raw = home.respond(&["job", "output", "local", ID, "--raw"], "8 3\nYWJj\n");
    assert_eq!(raw["data"]["output_base64"], "YWJj");
    assert_eq!(raw["data"]["has_more"], true);
    assert_eq!(raw["truncated"], false);
    assert_eq!(
        raw["next"]["argv"].as_array().unwrap().last(),
        Some(&json!("--raw"))
    );
}

#[test]
fn job_list_parses_and_sorts_newest_first() {
    let home = Home::new(SIMULATE);
    let b_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let c_id = "cccccccccccccccccccccccccccccccc";
    let payload =
        format!("{ID} completed 0 12 100\n{b_id} failed 23 45 300\n{c_id} running - 9 200\n");
    let reply = home.respond(&["job", "list", "local", "--limit", "2"], &payload);
    assert_eq!(reply["status"], "completed", "{reply}");
    assert_eq!(reply["exit_code"], 0);
    assert_eq!(reply["data"]["total"], 3);
    assert_eq!(reply["data"]["has_more"], true);
    assert_eq!(
        reply["data"]["jobs"],
        json!([
            {"job_id": b_id, "state": "failed", "job_exit_code": 23, "log_bytes": 45, "updated_at": 300},
            {"job_id": c_id, "state": "running", "job_exit_code": null, "log_bytes": 9, "updated_at": 200},
        ])
    );
    let bad = home.respond(LIST, "not-an-id running - 0 100\n");
    assert_eq!(bad["error"]["code"], "JOB_PROTOCOL_ERROR", "{bad}");
}

#[test]
fn output_must_advance_until_end_of_log() {
    let home = Home::new(SIMULATE);
    let args = &[
        "job", "output", "local", ID, "--cursor", "3", "--limit", "2",
    ];
    let page = home.respond(args, "8 2\nZGU=\n");
    assert_eq!(page["data"]["next_cursor"], 5);
    assert_read_more(&page, "5", "2");
    let eof = home.respond(args, "3 0\n");
    assert!(eof["error"].is_null() && eof["next"].is_null(), "{eof}");
    assert_eq!(eof["data"]["next_cursor"], 3);
    let stalled = home.respond(args, "8 0\n");
    assert_eq!(stalled["error"]["code"], "JOB_PROTOCOL_ERROR", "{stalled}");
    assert_eq!(stalled["status"], "unknown");
    assert!(stalled["exit_code"].is_null());
    assert_check_job(&stalled, 3);
}

#[test]
fn malformed_or_incomplete_responses_are_unknown() {
    let home = Home::new(SIMULATE);
    for (args, text) in [
        (STATUS, "completed -1\n"),
        (STATUS, "completed 256\n"),
        (STATUS, "completed 0 1\n"),
        (STATUS, "running 1\n"),
        (STATUS, ""),
        (OUTPUT, "garbage"),
        (OUTPUT, "8 3\nYQ==\n"),
        (OUTPUT, "2 3\nYWJj"),
        (OUTPUT, "8 4\nYWJjZA=="),
        (OUTPUT, "-1 0\n"),
        (OUTPUT, "8 -1\n"),
        (OUTPUT, "8 1\n***="),
        (OUTPUT, "8 0 more\n"),
    ] {
        let reply = home.respond(args, text);
        assert_eq!(
            reply["error"]["code"], "JOB_PROTOCOL_ERROR",
            "{text:?}: {reply}"
        );
        assert_eq!(reply["status"], "unknown");
        assert!(reply["exit_code"].is_null());
    }
    let reply = home.respond(OUTPUT, &format!("0 0\n{}", "\n".repeat(5000)));
    assert_eq!(reply["truncated"], true);
    assert_eq!(reply["error"]["code"], "JOB_PROTOCOL_ERROR");
}

#[test]
fn launch_acknowledgement_and_remote_errors() {
    let home = Home::new(SIMULATE);
    let started = home.respond(START, "started\n");
    assert_check_job(&started, 3);
    assert_eq!(started["status"], "running");
    assert_eq!(started["data"]["state"], "running");
    assert!(started["exit_code"].is_null() && started["error"].is_null());
    assert_eq!(started["stdout"], "");
    let unconfirmed = home.respond(START, "started");
    assert_check_job(&unconfirmed, 3);
    assert_eq!(unconfirmed["status"], "unknown");
    assert_eq!(unconfirmed["error"]["code"], "OUTCOME_UNKNOWN");
    let preset = home.respond(
        &["exec", "local", "--detach", "--job-id", ID, "exit 0"],
        "started\n",
    );
    assert_eq!(job_id(&preset), ID);
    assert_eq!(preset["status"], "running");
    for (exit, code) in [
        (44, "JOB_NOT_FOUND"),
        (45, "INVALID_CURSOR"),
        (46, "UNSAFE_STORAGE"),
        (47, "DEPENDENCY_MISSING"),
        (48, "OUTCOME_UNKNOWN"),
        (49, "JOB_ALREADY_EXISTS"),
        (50, "JOB_ERROR"),
    ] {
        fs::write(
            home.0.path().join("response"),
            format!("echo ' reason ' >&2; exit {exit}\n"),
        )
        .unwrap();
        let reply = home.run(START);
        job_id(&reply);
        assert_eq!(reply["error"]["code"], code, "{reply}");
        if exit == 48 {
            assert_eq!(reply["status"], "unknown");
            assert!(reply["exit_code"].is_null());
        } else {
            assert_eq!(reply["status"], "failed");
            assert_eq!(reply["exit_code"], exit);
            assert_eq!(reply["error"]["message"], "reason");
            if exit == 49 {
                assert_check_job(&reply, 1024);
            }
        }
    }
}

#[test]
fn validation_and_uncertain_launch() {
    let home = Home::new("exit 255");
    fs::write(home.0.path().join("bad-script"), b"bad\0script").unwrap();
    for args in [
        &["job"][..],
        &["job", "cancel"],
        &["job", "status", "local", "../escape"],
        &["job", "output", "local", ID, "--cursor", "1;id"],
        &["job", "output", "local", ID, "--cursor", "-1"],
        &["job", "output", "local", ID, "--limit", "1048577"],
        &["job", "output", "local", ID, "--limit", "0"],
        &["job", "output", "local", ID, "--limit", "1", "--limit", "2"],
        &["job", "status", "local", ID, "--cursor", "0"],
        &["exec", "local", "--detach", "--script-file", "bad-script"],
    ] {
        let reply = home.run(args);
        assert_eq!(
            reply["error"]["code"], "INVALID_ARGUMENT",
            "{args:?}: {reply}"
        );
    }
    assert!(!home.0.path().join("calls").exists());
    let reply = home.run(START);
    assert_check_job(&reply, 1024);
    assert_eq!(reply["status"], "unknown", "{reply}");
    assert_eq!(reply["error"]["code"], "OUTCOME_UNKNOWN");
    assert!(reply["exit_code"].is_null());
    assert_eq!(fs::read(home.0.path().join("calls")).unwrap(), b".");
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::{Duration, Instant};

    const LOCAL: &str = "for last do :; done\nexec /bin/sh -c \"$last\"";
    const JOBS: &str = ".local/state/vpsctl/jobs";

    #[test]
    fn detached_lifecycle() {
        let home = Home::new(LOCAL);
        let script = r#"printf 'abc'; printf 'def' >&2; printf '\377\000'
if read -r value; then exit 99; fi
: > "$HOME/logged"
while [ -d "$HOME" ] && [ ! -f "$HOME/release" ]; do sleep 0.05; done
exit 23
"#;
        let started = home.run(&["exec", "local", "--detach", script]);
        assert_eq!(started["status"], "running", "{started}");
        assert!(started["error"].is_null());
        let id = job_id(&started);
        let root = home.0.path();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !root.join("logged").exists() {
            assert!(
                Instant::now() < deadline,
                "worker never finished writing its log"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let status = home.run(&["job", "status", "local", id]);
        assert_eq!(status["status"], "completed", "{status}");
        assert_eq!(status["exit_code"], 0, "{status}");
        assert_eq!(status["data"]["state"], "running", "{status}");
        assert!(status["data"]["job_exit_code"].is_null());
        let listed = home.run(&["job", "list", "local"]);
        assert_eq!(listed["data"]["jobs"][0]["job_id"], id, "{listed}");
        assert_eq!(listed["data"]["jobs"][0]["state"], "running", "{listed}");
        let first = home.run(&["job", "output", "local", id, "--limit", "3"]);
        assert!(first["error"].is_null(), "{first}");
        assert_eq!(first["stdout"], "abc");
        assert_eq!(first["truncated"], false);
        assert_eq!(first["data"]["has_more"], true);
        assert!(first["data"].get("output_base64").is_none());
        assert_eq!(first["data"]["next_cursor"], 3);
        let second = home.run(&["job", "output", "--cursor=3", "--limit=8", "local", id]);
        assert!(second["error"].is_null(), "{second}");
        assert_eq!(second["truncated"], false);
        assert_eq!(second["data"]["has_more"], false);
        assert_eq!(second["stdout"], "def\u{fffd}\0");
        assert_eq!(second["data"]["output_base64"], "ZGVm/wA=");
        assert_eq!(second["data"]["binary"], true);
        assert_eq!(second["data"]["next_cursor"], 8);
        let empty = home.run(&["job", "output", "local", id, "--cursor", "8"]);
        assert!(empty["error"].is_null(), "{empty}");
        assert_eq!(empty["stdout"], "");
        assert_eq!(empty["truncated"], false);
        assert_eq!(empty["data"]["has_more"], false);
        assert_eq!(empty["data"]["next_cursor"], 8);
        let past = home.run(&["job", "output", "local", id, "--cursor", "9"]);
        assert_eq!(past["error"]["code"], "INVALID_CURSOR", "{past}");

        fs::write(root.join("release"), b"").unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let status = home.run(&["job", "status", "local", id]);
            if status["data"]["state"] == "failed" {
                assert_eq!(status["status"], "completed", "{status}");
                assert_eq!(status["exit_code"], 0, "{status}");
                assert_eq!(status["data"]["job_exit_code"], 23, "{status}");
                assert!(status["error"].is_null());
                break;
            }
            assert!(
                Instant::now() < deadline,
                "completion not recorded: {status}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let dir = root.join(JOBS).join(id);
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn unknown_and_storage() {
        let home = Home::new(LOCAL);
        let missing = home.run(STATUS);
        assert_eq!(missing["error"]["code"], "JOB_NOT_FOUND", "{missing}");
        let jobs = home.0.path().join(JOBS);
        let dir = jobs.join(ID);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        for record in [None, Some("1 stale-boot-id 0\n")] {
            if let Some(text) = record {
                fs::write(dir.join("ready"), text).unwrap();
            }
            let status = home.run(STATUS);
            assert_eq!(status["status"], "unknown", "{status}");
            assert!(status["exit_code"].is_null());
            assert_eq!(status["error"]["code"], "OUTCOME_UNKNOWN");
        }
        fs::write(dir.join("exit"), "256\n").unwrap();
        assert_eq!(home.run(STATUS)["error"]["code"], "UNSAFE_STORAGE");
        fs::write(dir.join("exit"), "0\n").unwrap();
        let completed = home.run(STATUS);
        assert_eq!(completed["status"], "completed", "{completed}");
        assert_eq!(completed["exit_code"], 0);
        assert!(completed["error"].is_null());
        symlink(home.0.path().join("outside"), dir.join("log")).unwrap();
        assert_eq!(home.run(OUTPUT)["error"]["code"], "UNSAFE_STORAGE");
        let other = "b".repeat(32);
        symlink(&dir, jobs.join(&other)).unwrap();
        let linked = home.run(&["job", "status", "local", &other]);
        assert_eq!(linked["error"]["code"], "UNSAFE_STORAGE");
    }

    #[test]
    fn reject_symlink_root() {
        let home = Home::new(LOCAL);
        let root = home.0.path();
        fs::create_dir(root.join("outside")).unwrap();
        symlink(root.join("outside"), root.join(".local")).unwrap();
        let reply = home.run(START);
        job_id(&reply);
        assert_eq!(reply["error"]["code"], "UNSAFE_STORAGE", "{reply}");
    }
}
