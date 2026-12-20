use serde_json::Value;
use std::env;
use std::fs::{self, File, Permissions};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    log: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if thread::panicking()
            && let Ok(log) = fs::read_to_string(&self.log)
        {
            eprintln!("sshd log:\n{log}");
        }
    }
}

fn start_server(root: &str, address: SocketAddr) -> Server {
    let sshd = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .chain([PathBuf::from("/usr/sbin")])
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("sshd"))
        .find(|path| path.is_file())
        .expect("install openssh-server on the isolated Linux test machine");
    let log = Path::new(root).join("sshd.log");
    let child = Command::new(sshd)
        .args(["-D", "-e", "-f", &format!("{root}/sshd_config")])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/bin")
        .stderr(File::create(&log).unwrap())
        .spawn()
        .expect("start isolated sshd");
    let mut server = Server { child, log };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = server.child.try_wait().unwrap() {
            panic!("isolated sshd exited early: {status}");
        }
        if TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
            return server;
        }
        assert!(Instant::now() < deadline, "isolated sshd did not listen");
        thread::sleep(Duration::from_millis(20));
    }
}

fn id(flag: &str) -> String {
    let output = Command::new("id").arg(flag).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn write_private(path: &str, contents: impl AsRef<[u8]>) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
}

fn configure_ssh(root: &str, home: &str, user: &str, port: u16) {
    for name in ["client", "host"] {
        let output = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(format!("{root}/{name}"))
            .output()
            .unwrap();
        assert!(output.status.success(), "ssh-keygen: {output:?}");
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(format!("{home}/.ssh"))
        .unwrap();
    write_private(
        &format!("{home}/.ssh/authorized_keys"),
        fs::read(format!("{root}/client.pub")).unwrap(),
    );
    let wrapper = format!("{root}/remote-shell");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
export HOME='{home}' TMPDIR='{home}'
cd "$HOME" || exit 1
exec /bin/sh -c "$SSH_ORIGINAL_COMMAND"
"#
        ),
    )
    .unwrap();
    fs::set_permissions(wrapper, Permissions::from_mode(0o700)).unwrap();
    write_private(
        &format!("{root}/sshd_config"),
        format!(
            "Port {port}
ListenAddress 127.0.0.1
HostKey {root}/host
PidFile {root}/sshd.pid
AuthorizedKeysFile {home}/.ssh/authorized_keys
StrictModes yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PubkeyAuthentication yes
PermitRootLogin prohibit-password
UsePAM no
AllowUsers {user}
DisableForwarding yes
PermitUserRC no
ForceCommand {root}/remote-shell
"
        ),
    );
    let host_key = fs::read_to_string(format!("{root}/host.pub")).unwrap();
    write_private(
        &format!("{root}/known_hosts"),
        format!("[127.0.0.1]:{port} {host_key}"),
    );
    write_private(
        &format!("{root}/ssh_config"),
        format!(
            "Host fixture
 HostName 127.0.0.1
 Port {port}
 User {user}
 IdentityFile {root}/client
 IdentitiesOnly yes
 IdentityAgent none
 GlobalKnownHostsFile /dev/null
 UserKnownHostsFile {root}/known_hosts
 UpdateHostKeys no
"
        ),
    );
}

fn ok(reply: &Value) -> bool {
    reply["error"].is_null() && (reply["status"] == "running" || reply["exit_code"] == 0)
}

fn cli(root: &str, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_vpsctl"))
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PATH", "/usr/bin:/bin")
        .arg("--ssh-config")
        .arg(format!("{root}/ssh_config"))
        .args(["--timeout", "10s"])
        .args(args)
        .output()
        .unwrap();
    let reply: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{args:?}: {err}: {output:?}"));
    let expected = if ok(&reply) { 0 } else { 1 };
    assert_eq!(output.status.code(), Some(expected), "{args:?}: {reply}");
    reply
}

fn completed(root: &str, args: &[&str]) -> Value {
    let reply = cli(root, args);
    assert_eq!(reply["status"], "completed", "{args:?}: {reply}");
    assert_eq!(reply["exit_code"], 0, "{args:?}: {reply}");
    assert!(reply["error"].is_null(), "{args:?}: {reply}");
    reply
}

fn check_transfers(root: &str, home: &str) {
    let source = format!("{root}/source");
    let dest = format!("{home}/payload");
    let download = format!("{root}/download");
    let cross = format!("{home}/cross");
    let payload = b"payload\x00\xff\n".repeat(32768);
    write_private(&source, &payload);
    let rejected = cli(root, &["upload", "fixture", &source, home]);
    assert!(!ok(&rejected), "directory accepted: {rejected}");
    completed(root, &["upload", "fixture", &source, &dest]);
    completed(
        root,
        &["--max-output", "1", "download", "fixture", &dest, &download],
    );
    assert!(
        fs::read(download).unwrap() == payload,
        "download bytes differ"
    );
    completed(
        root,
        &[
            "--max-output",
            "1",
            "transfer",
            "fixture",
            &dest,
            "fixture",
            &cross,
        ],
    );
    assert!(fs::read(cross).unwrap() == payload, "transfer bytes differ");
}

fn check_job(root: &str) {
    let script = "printf 'start\\n'; sleep 1; printf 'finish\\n'; exit 23";
    let job = cli(root, &["exec", "fixture", "--detach", script]);
    assert_eq!(job["status"], "running", "{job}");
    assert!(job["error"].is_null(), "{job}");
    let job_id = job["data"]["job_id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = completed(root, &["job", "status", "fixture", job_id]);
        if status["data"]["state"] == "failed" {
            assert_eq!(status["data"]["job_exit_code"], 23, "{status}");
            break;
        }
        assert_eq!(status["data"]["state"], "running", "{status}");
        assert!(Instant::now() < deadline, "job timed out: {status}");
        thread::sleep(Duration::from_millis(50));
    }
    let first = completed(root, &["job", "output", "fixture", job_id, "--limit", "6"]);
    assert_eq!(first["stdout"], "start\n", "{first}");
    assert_eq!(first["truncated"], false, "{first}");
    assert_eq!(first["data"]["has_more"], true, "{first}");
    let second = completed(root, &["job", "output", "fixture", job_id, "--cursor", "6"]);
    assert_eq!(second["stdout"], "finish\n", "{second}");
    assert_eq!(second["data"]["has_more"], false, "{second}");
}

#[test]
#[ignore = "requires VPSCTL_INTEGRATION=1, isolated Linux, root and sshd"]
fn ssh_integration() {
    if env::var("VPSCTL_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipping: set VPSCTL_INTEGRATION=1 on isolated Linux with root and sshd");
        return;
    }
    assert_eq!(env::consts::OS, "linux", "requires isolated Linux");
    assert_eq!(id("-u"), "0", "requires root to launch sshd");
    let temp = tempfile::Builder::new()
        .prefix("vpsctl-sshd-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in("/root")
        .unwrap();
    let root = temp.path().to_str().unwrap();
    let home = format!("{root}/remote");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let port = address.port();
    configure_ssh(root, &home, &id("-un"), port);
    drop(listener);
    let _server = start_server(root, address);

    let script = "printf 'hello'; printf 'warn' >&2; exit 255";
    let reply = cli(root, &["exec", "fixture", script]);
    assert_eq!(reply["status"], "completed", "{reply}");
    assert_eq!(reply["exit_code"], 255, "{reply}");
    assert!(reply["error"].is_null(), "{reply}");
    assert_eq!(reply["stdout"], "hello", "{reply}");
    assert_eq!(reply["stderr"], "warn", "{reply}");
    let script = "cat >/dev/null\nread value || :\nprintf 'input-isolated\\n'";
    let reply = completed(root, &["exec", "fixture", script]);
    assert_eq!(reply["stdout"], "input-isolated\n", "{reply}");

    check_transfers(root, &home);
    check_job(root);

    let wrong_key = fs::read_to_string(format!("{root}/client.pub")).unwrap();
    write_private(
        &format!("{root}/known_hosts"),
        format!("[127.0.0.1]:{port} {wrong_key}"),
    );
    let reply = cli(root, &["exec", "fixture", "true"]);
    assert_eq!(reply["error"]["code"], "HOST_KEY_REJECTED", "{reply}");
}
