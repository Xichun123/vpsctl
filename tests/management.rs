use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ADD: &[&str] = &["key", "add", "host", "--public-key", "key.pub"];
const AUTH: &str = ".ssh/authorized_keys";
const START: &[&str] = &[
    "tunnel",
    "start",
    "host",
    "--local-port",
    "8080",
    "--remote-host",
    "db.internal",
    "--remote-port",
    "5432",
];

struct Home(TempDir);

impl Home {
    fn new() -> Self {
        let home = Self(tempfile::tempdir_in(fs::canonicalize("/tmp").unwrap()).unwrap());
        fs::create_dir(home.path("bin")).unwrap();
        fs::create_dir(home.path(".ssh")).unwrap();
        home.binary("ssh", "exit 99");
        home.binary("ssh-keygen", "exit 99");
        home
    }

    fn keys() -> Self {
        let home = Self::new();
        home.write("key.pub", "ssh-ed25519 YWJj comment not deployed\n");
        home.binary(
            "ssh-keygen",
            r#"printf '%s\n' "$@" > "$HOME/keygen-args"
cat "$3" > "$HOME/keygen-input""#,
        );
        home.binary(
            "ssh",
            "for arg do last=$arg; done\nexec /bin/sh -c \"$last\"",
        );
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    fn binary(&self, name: &str, body: &str) {
        let file = self.path("bin").join(name);
        fs::write(&file, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn run(&self, args: &[&str], success: bool) -> Value {
        let home = self.0.path();
        let output = Command::new(env!("CARGO_BIN_EXE_vpsctl"))
            .current_dir(home)
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("PATH", format!("{}/bin:/usr/bin:/bin", home.display()))
            .args(args)
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{args:?}: {error}: {output:?}"));
        assert_eq!(output.status.success(), success, "{args:?}: {reply}");
        if success {
            assert!(reply["error"].is_null(), "{reply}");
            assert_eq!(reply["exit_code"], 0, "{reply}");
        }
        reply
    }

    fn ok(&self, args: &[&str]) -> Value {
        self.run(args, true)
    }

    fn fail(&self, args: &[&str]) -> Value {
        self.run(args, false)
    }
}

fn checked_id(value: &Value) -> &str {
    let id = value.as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert!(
        id.bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    );
    id
}

#[test]
fn key_add_dedup_rollback_through_fake_ssh() {
    let home = Home::keys();
    let initial = "ssh-ed25519 ZGVm comment YWJj\n";
    home.write(AUTH, initial);
    let add = home.ok(ADD);
    let id = checked_id(&add["data"]["backup"]);
    assert_eq!(add["data"]["changed"], true);
    let args = home.read("keygen-args");
    let snapshot = args.strip_prefix("-l\n-f\n").unwrap().trim_end();
    assert_ne!(Path::new(snapshot), home.path("key.pub"));
    assert!(!Path::new(snapshot).exists());
    assert_eq!(home.read("keygen-input"), "ssh-ed25519 YWJj\n");
    let installed = format!("{initial}\nssh-ed25519 YWJj\n");
    assert_eq!(home.read(AUTH), installed);
    let duplicate = home.ok(&["key", "add", "--public-key", "key.pub", "host"]);
    assert_eq!(duplicate["data"]["changed"], false);
    assert_eq!(home.read(AUTH), installed);
    let rolled = home.ok(&["key", "rollback", "host", "--backup", id]);
    assert_eq!(rolled["data"]["restored"], true);
    assert_eq!(home.read(AUTH), initial);
    let restricted = "command=\"echo hello world\",no-pty ssh-ed25519 YWJj old comment\n";
    home.write(AUTH, restricted);
    let kept = home.ok(ADD);
    assert_eq!(kept["data"]["changed"], false);
    assert_eq!(home.read(AUTH), restricted);
}

#[test]
fn key_partial_backup_cannot_rollback() {
    let home = Home::keys();
    home.binary(
        "cp",
        r#"if [ "$1" = .vpsctl-key-lock/authorized_keys ]; then
  printf 'PARTIAL' > "$2"
  echo 'injected ENOSPC during backup' >&2
  exit 1
fi
exec /bin/cp "$@""#,
    );
    let initial = "ssh-ed25519 ZGVm existing-working-key\n";
    home.write(AUTH, initial);
    let add = home.fail(ADD);
    assert!(add["stderr"].as_str().unwrap().contains("injected ENOSPC"));
    assert_eq!(home.read(AUTH), initial);
    let id = checked_id(&add["data"]["backup"]);
    fs::remove_file(home.path("bin/cp")).unwrap();
    let rollback = home.fail(&["key", "rollback", "host", "--backup", id]);
    assert_eq!(rollback["status"], "failed");
    assert_eq!(rollback["error"]["code"], "BACKUP_NOT_FOUND");
    assert!(
        rollback["stderr"]
            .as_str()
            .unwrap()
            .contains("explicit backup does not exist or is unsafe")
    );
    assert_eq!(home.read(AUTH), initial);
    for path in [
        home.path(".ssh/.vpsctl-key-backups").join(id),
        home.path(".ssh/.vpsctl-key-lock"),
    ] {
        assert_eq!(
            fs::symlink_metadata(path).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }
}

#[test]
fn key_remote_symlinks_lock_and_validation() {
    let home = Home::keys();
    home.write("valuable", "keep");
    symlink(home.path("valuable"), home.path(AUTH)).unwrap();
    let sym = home.fail(ADD);
    assert_eq!(sym["error"]["code"], "UNSAFE_STORAGE");
    assert_eq!(home.read("valuable"), "keep");
    fs::remove_file(home.path(AUTH)).unwrap();
    let lock = home.path(".ssh/.vpsctl-key-lock");
    fs::create_dir(&lock).unwrap();
    let locked = home.fail(ADD);
    assert_eq!(locked["error"]["code"], "LOCKED");
    fs::remove_dir(lock).unwrap();
    let unsafe_id = home.fail(&["key", "rollback", "host", "--backup", "../../valuable"]);
    assert_eq!(unsafe_id["error"]["code"], "INVALID_ARGUMENT");
    home.binary("ssh-keygen", "exit 1");
    assert_eq!(home.fail(ADD)["error"]["code"], "COMMAND_FAILED");
    assert!(!home.path(AUTH).exists());
}

#[test]
fn key_verify_pins_identity_and_fresh_connection() {
    let home = Home::new();
    home.write(
        ".ssh/config",
        "Host host\n HostName 192.0.2.1\n IdentityFile wrong\n",
    );
    home.write("selected", "fake private key");
    home.binary(
        "ssh",
        r#"previous=''
for arg do
 if [ "$arg" = '-G' ]; then
  printf 'host host\nhostname 192.0.2.1\nuser alice\nidentityfile wrong\nidentityfile another\ncertificatefile wrong-cert\ncontrolpath /wrong/socket\n'
  exit 0
 fi
 if [ "$previous" = '-F' ]; then cfg=$arg; fi
 previous=$arg
done
printf '%s\n' "$@" > "$HOME/verify-args"
cat "$cfg" > "$HOME/verify-config""#,
    );
    let reply = home.ok(&[
        "--ssh-config",
        ".ssh/config",
        "key",
        "verify",
        "host",
        "--identity",
        "selected",
    ]);
    let identity = home.path("selected");
    assert_eq!(reply["data"]["identity"], json!(identity));
    let args = home.read("verify-args");
    for expected in [
        "IdentitiesOnly=yes",
        "ControlPath=none",
        "ControlMaster=no",
        "ControlPersist=no",
        "AddKeysToAgent=no",
        "BatchMode=yes",
        "PasswordAuthentication=no",
        "StrictHostKeyChecking=yes",
    ] {
        assert!(
            args.lines().any(|line| line == expected),
            "{expected}: {args}"
        );
    }
    assert!(args.ends_with("host\ntrue\n"));
    let text = home.read("verify-config");
    assert!(!text.contains("wrong-cert") && !text.contains("identityfile"));
    assert!(text.contains(&format!("IdentityFile \"{}\"", identity.display())));
    assert!(text.contains("CertificateFile none"));
    assert!(text.contains("hostname 192.0.2.1"));
}

#[test]
fn key_verify_rejects_flattened_jump() {
    let home = Home::new();
    home.write(
        "config",
        "Host target\n HostName target.internal\n ProxyJump jump\n",
    );
    home.write("key", "fixture");
    home.binary(
        "ssh",
        r#"for arg do
 if [ "$arg" = -G ]; then printf 'host target\nhostname target.internal\nproxyjump jump\n'; exit 0; fi
done
exit 99"#,
    );
    let reply = home.fail(&[
        "--ssh-config",
        "config",
        "key",
        "verify",
        "target",
        "--identity",
        "key",
    ]);
    assert_eq!(reply["error"]["code"], "UNSUPPORTED_CONFIG");
}

#[test]
fn key_verify_classifies_auth_and_host_key_errors() {
    let home = Home::new();
    home.write(".ssh/config", "Host host\n HostName 192.0.2.1\n");
    home.write("selected", "fake private key");
    for (msg, expected) in [
        ("Permission denied (publickey).", "AUTH_FAILED"),
        ("Host key verification failed.", "HOST_KEY_REJECTED"),
        ("Connection refused", "CONNECT_FAILED"),
    ] {
        home.binary(
            "ssh",
            &format!(
                r#"diag=''
prev=''
for arg do
 if [ "$arg" = -G ]; then printf 'host host\nhostname 192.0.2.1\n'; exit 0; fi
 if [ "$prev" = -E ]; then diag=$arg; fi
 prev=$arg
done
echo '{msg}' >> "$diag"
exit 255"#
            ),
        );
        let reply = home.fail(&[
            "--ssh-config",
            ".ssh/config",
            "key",
            "verify",
            "host",
            "--identity",
            "selected",
        ]);
        assert_eq!(reply["error"]["code"], expected, "{reply}");
    }
}

#[test]
fn key_uncertain_write_keeps_recovery_id() {
    let home = Home::keys();
    home.binary("ssh", "exit 255");
    let reply = home.fail(ADD);
    assert_eq!(reply["status"], "unknown");
    checked_id(&reply["data"]["backup"]);
}

#[test]
fn no_python_runtime_dependency() {
    for file in ["pyproject.toml", "MANIFEST.in", "src/vpsctl/cli.py"] {
        assert!(
            !Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(file)
                .try_exists()
                .unwrap(),
            "{file}"
        );
    }
}

#[test]
fn tunnel_absent_default_config_with_offline_parser() {
    let home = Home::new();
    home.binary(
        "ssh",
        r#"for arg do
 if [ "$arg" = '-O' ]; then exit 0; fi
done
printf '%s\n' "$@" > "$HOME/tunnel-master-args"
if [ -x /usr/bin/ssh ]; then
  # strip -E <log> when probing offline with ssh -G
  args=''
  skip=0
  for arg do
    if [ "$skip" = 1 ]; then skip=0; continue; fi
    if [ "$arg" = -E ]; then skip=1; continue; fi
    args="$args $arg"
  done
  exec /usr/bin/ssh -G -F /dev/null $args
fi"#,
    );
    let reply = home.ok(&[
        "tunnel",
        "start",
        "user@192.0.2.1",
        "--local-port",
        "8080",
        "--remote-host",
        "127.0.0.1",
        "--remote-port",
        "80",
    ]);
    assert!(
        !home
            .read("tunnel-master-args")
            .lines()
            .any(|arg| arg == "-F")
    );
    let id = checked_id(&reply["data"]["id"]);
    let state = home.read(&format!(".ssh/vpsctl-tunnels/{id}.json"));
    assert_eq!(
        serde_json::from_str::<Value>(&state).unwrap(),
        reply["data"]
    );
    assert_eq!(reply["data"]["config"], "");
    assert!(!home.path(".ssh/config").exists());
}

#[test]
fn tunnel_known_sockets_and_loopback_only() {
    let home = Home::new();
    home.write(
        ".ssh/config",
        "Host host\n LocalForward 0.0.0.0:9999 elsewhere:9999\n",
    );
    home.binary(
        "ssh",
        r#"printf '%s\n' BEGIN "$@" END >> "$HOME/tunnel-args""#,
    );
    let reply = home.ok(&[&["--ssh-config", ".ssh/config"][..], START].concat());
    let id = checked_id(&reply["data"]["id"]);
    let state = format!(".ssh/vpsctl-tunnels/{id}.json");
    let config = home.path(".ssh/config");
    assert_eq!(reply["data"]["config"], json!(config));
    assert_eq!(
        serde_json::from_str::<Value>(&home.read(&state)).unwrap(),
        reply["data"]
    );
    let log = home.read("tunnel-args");
    assert!(log.contains(&format!("-F\n{}\n", config.display())));
    for expected in [
        "ClearAllForwardings=yes",
        "ExitOnForwardFailure=yes",
        "127.0.0.1:8080:db.internal:5432",
        "PasswordAuthentication=no",
        "StrictHostKeyChecking=yes",
        "BatchMode=yes",
        "GatewayPorts=no",
        "forward",
        "/dev/null",
    ] {
        assert!(log.lines().any(|arg| arg == expected), "{expected}: {log}");
    }
    assert!(!log.contains("ClearAllForwardings=no"));
    home.fail(&["tunnel", "status", "other", "--id", id]);
    home.fail(&["tunnel", "status", "host", "--id", "../../other"]);
    assert_eq!(home.read("tunnel-args"), log);
    home.ok(&["tunnel", "status", "host", "--id", id]);
    let list = home.ok(&["tunnel", "list"]);
    assert_eq!(
        list["data"],
        json!({"tunnels": [reply["data"]], "live_checked": false})
    );
    home.ok(&["tunnel", "stop", "host", "--id", id]);
    assert!(!home.path(&state).exists());
    let calls = home.read("tunnel-args");
    for operation in ["check", "exit"] {
        assert!(calls.contains(&format!("{id}.sock\n-O\n{operation}\n")));
    }
}

#[test]
fn tunnel_cleans_up_orphaned_master_on_failed_forward() {
    let home = Home::new();
    home.binary(
        "ssh",
        r#"op=''
prev=''
for arg do
 if [ "$prev" = -O ]; then op=$arg; fi
 prev=$arg
done
printf '%s\n' "${op:-master}" >> "$HOME/ops"
if [ "$op" = forward ]; then
 echo 'Port forwarding failed' >&2
 exit 255
fi
exit 0"#,
    );
    let failure = home.fail(START);
    assert_eq!(
        failure["error"]["code"], "TUNNEL_FORWARD_FAILED",
        "{failure}"
    );
    assert!(failure["exit_code"].is_null(), "{failure}");
    assert_eq!(failure["data"]["cleaned_up"], true, "{failure}");
    assert_eq!(failure["next"]["action"], "inspect_failure", "{failure}");
    assert_eq!(home.read("ops"), "master\nforward\nexit\n");
    let list = home.ok(&["tunnel", "list"]);
    assert_eq!(list["data"]["tunnels"], json!([]));
}

#[test]
fn tunnel_start_classifies_ssh_auth_failure_and_cleans_state() {
    let home = Home::new();
    home.binary(
        "ssh",
        r#"diag=''
prev=''
for arg do
 if [ "$prev" = -E ]; then diag=$arg; fi
 prev=$arg
done
echo 'Permission denied (publickey).' >> "$diag"
exit 255"#,
    );
    let reply = home.fail(START);
    assert_eq!(reply["error"]["code"], "AUTH_FAILED", "{reply}");
    assert_eq!(reply["data"]["cleaned_up"], true, "{reply}");
    assert_eq!(home.ok(&["tunnel", "list"])["data"]["tunnels"], json!([]));
}

#[test]
fn tunnel_keeps_state_when_cleanup_or_stop_fails_and_reports_inactive_status() {
    let home = Home::new();
    home.binary(
        "ssh",
        r#"op=''
prev=''
for arg do
 if [ "$prev" = -O ]; then op=$arg; fi
 prev=$arg
done
if [ -z "$op" ]; then exit 0; fi
if [ "$op" = check ]; then
 echo 'Control socket connect: No such file or directory' >&2
 exit 255
fi
exit 1"#,
    );
    let failure = home.fail(&[&["--timeout", "12s"][..], START].concat());
    let id = checked_id(&failure["data"]["id"]);
    assert_eq!(
        failure["error"]["code"], "TUNNEL_FORWARD_FAILED",
        "{failure}"
    );
    assert_eq!(failure["data"]["cleaned_up"], false, "{failure}");
    assert_eq!(failure["next"]["action"], "check_tunnel");
    assert_eq!(
        failure["next"]["argv"],
        json!(["--timeout=12s", "tunnel", "status", "host", "--id", id])
    );
    let status = home.ok(&["tunnel", "status", "host", "--id", id]);
    assert_eq!(status["data"]["active"], false, "{status}");
    let stop = home.fail(&["--timeout", "12s", "tunnel", "stop", "host", "--id", id]);
    assert_eq!(stop["error"]["code"], "TUNNEL_STOP_FAILED", "{stop}");
    assert_eq!(stop["data"]["id"], id);
    assert_eq!(
        stop["next"]["argv"],
        json!(["--timeout=12s", "tunnel", "status", "host", "--id", id])
    );
    let list = home.ok(&["tunnel", "list"]);
    assert_eq!(list["data"]["tunnels"][0]["id"], id);
}

#[test]
fn tunnel_long_home_uses_short_runtime_socket_and_parses_active_pid() {
    let outer = tempfile::tempdir_in(fs::canonicalize("/tmp").unwrap()).unwrap();
    let long_home = outer
        .path()
        .join("a-very-long-home-directory-exceeding-fifty-characters-easily");
    fs::create_dir_all(long_home.join(".ssh")).unwrap();
    fs::create_dir_all(long_home.join("bin")).unwrap();
    let ssh = long_home.join("bin/ssh");
    fs::write(
        &ssh,
        r#"#!/bin/sh
op=''
prev=''
for arg do
 if [ "$prev" = -O ]; then op=$arg; fi
 prev=$arg
done
if [ "$op" = check ]; then
 echo 'Master running (pid=4242)' >&2
fi
exit 0
"#,
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let run = |args: &[&str]| -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_vpsctl"))
            .current_dir(&long_home)
            .env_clear()
            .env("HOME", &long_home)
            .env("TMPDIR", outer.path())
            .env("PATH", format!("{}/bin:/usr/bin:/bin", long_home.display()))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let started = run(START);
    let id = checked_id(&started["data"]["id"]);
    let sock = started["data"]["socket"].as_str().unwrap();
    assert!(!sock.is_empty() && sock.len() <= 100, "{started}");
    let status = run(&["tunnel", "status", "host", "--id", id]);
    assert_eq!(status["data"]["active"], true, "{status}");
    assert_eq!(status["data"]["pid"], 4242, "{status}");
    run(&["tunnel", "stop", "host", "--id", id]);
}

#[test]
fn management_local_output_and_timeout() {
    let home = Home::new();
    home.binary("ssh", "printf 'abcdefghijklmnop'");
    let reply = home.ok(&[&["--max-output", "4"][..], START].concat());
    assert_eq!(reply["truncated"], true);
    assert_eq!(reply["stdout"], "abcd");
    let id = checked_id(&reply["data"]["id"]);
    home.binary("ssh", "exec sleep 5");
    let timeout = home.fail(&["--timeout", "100ms", "tunnel", "status", "host", "--id", id]);
    assert_eq!(timeout["error"]["code"], "OUTCOME_UNKNOWN");
    assert_eq!(timeout["status"], "unknown");
}

#[test]
fn resolved_config_round_trips_with_offline_parser() {
    if !Path::new("/usr/bin/ssh").is_file() {
        return;
    }
    let home = Home::new();
    home.write(
        ".ssh/config",
        "Host host\n HostName 192.0.2.1\n User nobody\n",
    );
    home.write("key", "fixture");
    home.binary(
        "ssh",
        r#"previous=''
for arg do
 if [ "$previous" = '-F' ]; then cfg=$arg; fi
 previous=$arg
done
exec /usr/bin/ssh -G -F "$cfg" host"#,
    );
    let reply = home.ok(&[
        "--ssh-config",
        ".ssh/config",
        "key",
        "verify",
        "host",
        "--identity",
        "key",
    ]);
    assert!(
        reply["stdout"]
            .as_str()
            .unwrap()
            .contains("hostname 192.0.2.1")
    );
}
