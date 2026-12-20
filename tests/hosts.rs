use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

struct Home {
    _temp: TempDir,
    root: PathBuf,
    config: PathBuf,
}

impl Home {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        Self {
            config: root.join(".ssh/config"),
            root,
            _temp: temp,
        }
    }

    fn write(&self, content: &str) {
        fs::create_dir_all(self.config.parent().unwrap()).unwrap();
        fs::write(&self.config, content).unwrap();
    }

    fn read(&self) -> String {
        fs::read_to_string(&self.config).unwrap()
    }

    fn invoke(&self, args: &[&str], error: Option<&str>) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_vpsctl"))
            .env_clear()
            .env("HOME", &self.root)
            .env("PATH", &self.root)
            .current_dir(&self.root)
            .args(args)
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("{args:?}: {err}: {output:?}"));
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        assert_eq!(
            output.status.code(),
            Some(i32::from(error.is_some())),
            "{args:?}: {reply}"
        );
        if let Some(code) = error {
            assert_eq!(reply["status"], "failed", "{args:?}: {reply}");
            assert_eq!(reply["error"]["code"], code, "{args:?}: {reply}");
            assert!(reply["exit_code"].is_null());
        } else {
            assert_eq!(reply["status"], "completed", "{args:?}: {reply}");
            assert_eq!(reply["exit_code"], 0);
            assert!(reply["error"].is_null());
        }
        reply
    }

    fn ok(&self, args: &[&str]) -> Value {
        self.invoke(args, None)["data"].take()
    }

    fn reject(&self, args: &[&str], code: &str) {
        self.invoke(args, Some(code));
    }

    fn ssh_script(&self, script: &str) {
        let ssh = self.root.join("ssh");
        fs::write(&ssh, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(ssh, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn offline_inventory_filters_literals_and_follows_includes_once() {
    let home = Home::new();
    assert_eq!(home.ok(&["host", "list"]), json!([]));
    home.write("# password: NEVER_EMIT_THIS\n# vpsctl-labels: production eu\nHost = prod *.wild !excluded bad%h\n HostName 192.0.2.1\nInclude parts/*.conf ~/.ssh/parts/a.conf\nMatch exec \"touch never\"\n Host conditional\n");
    let parts = home.root.join(".ssh/parts");
    fs::create_dir(&parts).unwrap();
    let first = parts.join("a.conf");
    let second = parts.join("b.conf");
    fs::write(&second, "Host beta\n").unwrap();
    fs::write(&first, "Host 'include-alias' alpha\nInclude ./config\n").unwrap();
    let reply = home.invoke(&["host", "list"], None);
    assert!(!reply.to_string().contains("NEVER_EMIT_THIS"));
    let prod = json!({"alias":"prod", "source":home.config, "labels":["production","eu"]});
    assert_eq!(
        reply["data"],
        json!([
            prod, {"alias":"include-alias", "source":first}, {"alias":"alpha", "source":first},
            {"alias":"beta", "source":second}, {"alias":"conditional", "source":home.config}
        ])
    );
    assert_eq!(home.ok(&["host", "find", "PRODUCTION"]), json!([prod]));
    assert_eq!(
        home.ok(&["host", "find", "ALPHA"]),
        json!([reply["data"][2]])
    );
    assert_eq!(home.ok(&["host", "find", "NEVER_EMIT_THIS"]), json!([]));
    home.reject(&["host", "show", "prod"], "UNSAFE_CONFIG");
}

#[test]
fn show_uses_only_explicit_inspected_config_or_dev_null() {
    let home = Home::new();
    home.ssh_script("printf '%s\\n' \"$@\"");
    for (args, path) in [
        (
            &["host", "show", "target", "--raw"][..],
            Path::new("/dev/null"),
        ),
        (
            &[
                "--ssh-config",
                ".ssh/config",
                "host",
                "show",
                "target",
                "--raw",
            ][..],
            home.config.as_path(),
        ),
    ] {
        if path == home.config {
            home.write("Host target\n HostName 192.0.2.1\n");
        }
        let reply = home.invoke(args, None);
        let options: Vec<_> = reply["stdout"].as_str().unwrap().lines().collect();
        assert_eq!(&options[..3], &["-G", "-F", path.to_str().unwrap()]);
        assert!(options.contains(&"BatchMode=yes"));
        assert_eq!(options.last(), Some(&"target"));
    }
}

#[test]
fn show_resolves_with_local_ssh_without_connecting() {
    if !Path::new("/usr/bin/ssh").exists() {
        return;
    }
    let home = Home::new();
    home.write("Host target\n HostName 192.0.2.1\n User alice\n Port 2222\n");
    home.ssh_script(
        r#"[ "$1" = -G ] && [ "$2" = -F ] && [ "$3" = "$HOME/.ssh/config" ] || exit 23
exec /usr/bin/ssh "$@""#,
    );
    let reply = home.invoke(&["--timeout", "5s", "host", "show", "target"], None);
    assert_eq!(
        reply["stdout"], "",
        "compact host show omits raw ssh -G stdout"
    );
    assert_eq!(reply["data"]["defined_in_config"], true);
    assert_eq!(reply["data"]["resolved"]["hostname"], "192.0.2.1");
    assert_eq!(reply["data"]["resolved"]["user"], "alice");
    assert_eq!(reply["data"]["resolved"]["port"], 2222);

    let raw = home.invoke(
        &["--timeout", "5s", "host", "show", "target", "--raw"],
        None,
    );
    let output = raw["stdout"].as_str().unwrap();
    for expected in ["hostname 192.0.2.1", "user alice", "port 2222"] {
        assert!(output.lines().any(|line| line == expected), "{output}");
    }
    assert_eq!(raw["data"]["resolved"]["hostname"], "192.0.2.1");

    let missing = home.invoke(&["--timeout", "5s", "host", "show", "unknown-host"], None);
    assert_eq!(missing["data"]["defined_in_config"], false);
}

#[test]
fn delete_removes_preceding_labels_without_reattaching_to_next_host() {
    let home = Home::new();
    home.write(
        "# vpsctl-labels: production critical\nHost prod-01\n    HostName 192.0.2.10\n\nHost dev-01\n    HostName 192.0.2.20\n",
    );
    assert_eq!(
        home.ok(&["host", "find", "production"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    home.ok(&["host", "delete", "--alias", "prod-01"]);
    assert_eq!(home.ok(&["host", "find", "production"]), json!([]));
    assert_eq!(
        home.ok(&["host", "list"]),
        json!([{"alias": "dev-01", "source": home.config}])
    );

    home.write(
        "# vpsctl-labels: production\nHost prod-01\n    HostName 192.0.2.10\n\n# vpsctl-labels: staging\nHost dev-01\n    HostName 192.0.2.20\n",
    );
    home.ok(&["host", "delete", "--alias", "prod-01"]);
    assert_eq!(home.ok(&["host", "find", "production"]), json!([]));
    assert_eq!(
        home.ok(&["host", "find", "staging"]),
        json!([{"alias": "dev-01", "source": home.config, "labels": ["staging"]}])
    );
}

#[test]
#[cfg(target_os = "macos")]
fn safe_dir_allows_system_tmp_symlink_on_macos() {
    let home = Home::new();
    let dir = tempfile::Builder::new()
        .prefix("vpsctl-macos-tmp-")
        .tempdir_in("/tmp")
        .unwrap();
    let symlinked_cfg = Path::new("/tmp")
        .join(dir.path().file_name().unwrap())
        .join("ssh_config");
    let cfg_str = symlinked_cfg.to_str().unwrap();
    home.ok(&[
        "--ssh-config",
        cfg_str,
        "host",
        "add",
        "--alias",
        "mac-box",
        "--hostname",
        "192.0.2.50",
    ]);
    home.ok(&[
        "--ssh-config",
        cfg_str,
        "host",
        "delete",
        "--alias",
        "mac-box",
    ]);
}

#[test]
fn scan_counts_unique_files_including_root() {
    let home = Home::new();
    home.write("Include part-* part-1\n");
    for index in 1..1024 {
        fs::write(home.root.join(format!(".ssh/part-{index}")), "").unwrap();
    }
    assert_eq!(home.ok(&["host", "list"]), json!([]));
    fs::write(home.root.join(".ssh/part-1024"), "").unwrap();
    home.reject(&["host", "list"], "CONFIG_ERROR");
}

#[test]
fn scan_rejects_dynamic_malformed_oversize_and_deep_configs() {
    let home = Home::new();
    for invalid in [
        "Include %h",
        "Include ${HOME}/config",
        "Include ~other/file",
        "Include [bad",
        "Host 'unfinished",
    ] {
        home.write(invalid);
        home.reject(&["host", "list"], "CONFIG_ERROR");
        home.reject(&["host", "show", "target"], "CONFIG_ERROR");
    }
    home.write(&"#".repeat((4 << 20) + 1));
    home.reject(&["host", "list"], "CONFIG_ERROR");
    home.write("Include file1\n");
    for index in 1..=16 {
        fs::write(
            home.root.join(format!(".ssh/file{index}")),
            format!("Include file{}\n", index + 1),
        )
        .unwrap();
    }
    assert_eq!(home.ok(&["host", "list"]), json!([]));
    fs::write(home.root.join(".ssh/file17"), "Host too-deep").unwrap();
    home.reject(&["host", "list"], "CONFIG_ERROR");
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn edits_preserve_global_options_comments_labels_and_private_backups() {
    let home = Home::new();
    let prefix = "# global\nServerAliveInterval 20\n";
    let other =
        "# vpsctl-labels: existing\nHost other\n    HostName old.example\n# keep secret locally\n";
    let original = format!("{prefix}{other}");
    home.write(&original);
    let added = home.ok(&[
        "host",
        "add",
        "--alias",
        "new",
        "--hostname",
        "new.example",
        "--user",
        "alice",
        "--port",
        "2222",
        "--identity",
        "/tmp/key name",
        "--jump",
        "user@hop:22,other",
    ]);
    assert_eq!(added["config"], json!(home.config));
    assert_eq!(added["alias"], "new");
    assert_eq!(added["action"], "add");
    let backup = Path::new(added["backup"].as_str().unwrap());
    assert!(
        backup
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("config.vpsctl-backup-")
    );
    assert_eq!(fs::read_to_string(backup).unwrap(), original);
    assert_eq!(mode(backup), 0o600);
    assert_eq!(mode(&home.config), 0o600);
    let expected = format!(
        "{prefix}Host new\n    hostname \"new.example\"\n    user \"alice\"\n    identityfile \"/tmp/key name\"\n    port \"2222\"\n    proxyjump \"user@hop:22,other\"\n\n{other}"
    );
    assert_eq!(home.read(), expected);
    home.reject(
        &["host", "add", "--alias", "NEW", "--hostname", "x"],
        "ALREADY_EXISTS",
    );
    let updated = home.ok(&["host", "update", "--alias", "new", "--user", "bob"]);
    assert_ne!(added["backup"], updated["backup"]);
    assert_eq!(
        fs::read_to_string(updated["backup"].as_str().unwrap()).unwrap(),
        expected
    );
    assert_eq!(home.read(), expected.replace("alice", "bob"));
    home.ok(&["host", "delete", "--alias", "NEW"]);
    assert_eq!(home.read(), format!("{prefix}\n{other}"));
    home.reject(&["host", "delete", "--alias", "new"], "NOT_FOUND");
    let lock = home.root.join(".ssh/config.vpsctl-lock");
    fs::write(&lock, "existing").unwrap();
    home.reject(
        &["host", "add", "--alias", "locked", "--hostname", "x"],
        "LOCKED",
    );
    assert_eq!(fs::read_to_string(lock).unwrap(), "existing");
    assert_eq!(home.read(), format!("{prefix}\n{other}"));
}

#[test]
fn new_config_creates_private_directory_and_empty_backup() {
    let home = Home::new();
    let result = home.ok(&[
        "host",
        "add",
        "--alias",
        "target",
        "--hostname",
        "192.0.2.1",
    ]);
    assert_eq!(mode(home.config.parent().unwrap()), 0o700);
    assert_eq!(home.read(), "Host target\n    hostname \"192.0.2.1\"\n\n");
    assert!(
        fs::read(result["backup"].as_str().unwrap())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rejected_edits_never_modify_or_back_up_config() {
    let home = Home::new();
    for text in [
        "Include *.conf\nHost target\n HostName a\n",
        "Host target other\n HostName a\n",
        "Host target\n ProxyCommand secret\n",
        "Host target\n HostName a\nHost TARGET\n HostName b\n",
        "Match all\nHost target\n",
        "Host target\n User alice\n User bob\n",
        "Host target\n User alice # inline\n",
        "Host target\n IdentityFile a b\n",
        "Host target\n User 'incomplete\n",
    ] {
        home.write(text);
        for args in [
            &["host", "update", "--alias", "target", "--user", "bob"][..],
            &["host", "delete", "--alias", "target"][..],
        ] {
            home.reject(args, "UNSAFE_CONFIG");
            assert_eq!(home.read(), text);
        }
    }
    let original = "Host target\n HostName a\n";
    home.write(original);
    for (flag, value) in [
        ("--hostname", "x\nProxyCommand evil"),
        ("--user", "user@host"),
        ("--identity", "a\"b"),
        ("--identity", "$HOME"),
        ("--identity", "key#name"),
        ("--identity", ""),
        ("--jump", "valid,%h"),
        ("--jump", "host,"),
        ("--port", "0"),
        ("--port", "65536"),
    ] {
        home.reject(
            &["host", "update", "--alias", "target", flag, value],
            "INVALID_ARGUMENT",
        );
        assert_eq!(home.read(), original);
    }
    home.reject(
        &["host", "delete", "--alias", "target", "--user", "bob"],
        "INVALID_ARGUMENT",
    );
    assert_eq!(
        fs::read_dir(home.config.parent().unwrap()).unwrap().count(),
        1
    );
}

#[test]
fn refuses_file_and_directory_symlinks() {
    let home = Home::new();
    let target = home.root.join("untouched");
    fs::write(&target, "original").unwrap();
    let dir = home.config.parent().unwrap();
    fs::create_dir(dir).unwrap();
    symlink(&target, &home.config).unwrap();
    let add = ["host", "add", "--alias", "new", "--hostname", "x"];
    home.reject(&add, "CONFIG_ERROR");
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");
    assert!(home.config.is_symlink());
    fs::remove_file(&home.config).unwrap();
    fs::remove_dir(dir).unwrap();
    symlink(&home.root, dir).unwrap();
    home.reject(&add, "CONFIG_ERROR");
    assert!(!home.root.join("config").exists());
}

fn ssh_field(home: &Home, field: &str) -> String {
    let output = Command::new("/usr/bin/ssh")
        .env_clear()
        .env("HOME", &home.root)
        .args(["-G", "-F"])
        .arg(&home.config)
        .arg("target")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{field} ")))
        .unwrap()
        .to_owned()
}

#[test]
fn identity_escaping_matches_system_ssh_before_and_after_edit() {
    if !Path::new("/usr/bin/ssh").exists() {
        return;
    }
    let home = Home::new();
    for (input, expected, safe) in [
        (r"/tmp/key\name", r"/tmp/key\name", false),
        (r"/tmp/key\\name", r"/tmp/key\name", false),
        (r#""/tmp/key\name""#, r"/tmp/key\name", false),
        (r"'/tmp/key\name'", r"/tmp/key\name", false),
        (r"/tmp/key\ name", "/tmp/key name", true),
        (r#""/tmp/key\ name""#, r"/tmp/key\ name", false),
        (r"'/tmp/key\ name'", r"/tmp/key\ name", false),
        (r"/tmp/key\#name", r"/tmp/key\#name", false),
        (r"/tmp/key#name", "/tmp/key#name", false),
        (r##""/tmp/key"#name"##, "/tmp/key#name", false),
        (r#"/tmp/key\"name"#, r#"/tmp/key"name"#, false),
        (r#""/tmp/key\'name""#, "/tmp/key'name", true),
        (r#"'/tmp/key\"name'"#, r#"/tmp/key"name"#, false),
        (r"/tmp/key\=name", r"/tmp/key\=name", false),
        (r"/tmp/key\", r"/tmp/key\", false),
    ] {
        let original =
            format!("Host target\n HostName 192.0.2.1\n User alice\n IdentityFile {input}\n");
        home.write(&original);
        assert_eq!(ssh_field(&home, "identityfile"), expected, "{input}");
        let update = ["host", "update", "--alias", "target", "--user", "bob"];
        if safe {
            home.ok(&update);
            assert_eq!(ssh_field(&home, "user"), "bob");
        } else {
            home.reject(&update, "UNSAFE_CONFIG");
            assert_eq!(home.read(), original);
        }
        assert_eq!(ssh_field(&home, "identityfile"), expected, "{input}");
    }
}

#[test]
fn special_character_includes_cannot_hide_match() {
    let home = Home::new();
    let marker = home.root.join("ssh-ran");
    home.ssh_script(": > \"$HOME/ssh-ran\"");
    for (pattern, filename) in [
        ("include#fragment", "include#fragment"),
        (r"include\name", "includename"),
        (r"include\\name", "includename"),
        (r"include\\\\name", r"include\name"),
        (r"include\ name", "include name"),
    ] {
        let included = home.root.join(filename);
        fs::write(&included, "Host target\n User included-user\n").unwrap();
        home.write(&format!(
            "Include {}\nHost target\n HostName 192.0.2.1\n",
            home.root.join(pattern).display()
        ));
        if Path::new("/usr/bin/ssh").exists() {
            assert_eq!(ssh_field(&home, "user"), "included-user", "{pattern}");
        }
        fs::write(
            &included,
            "Host target\nMatch exec \"touch ssh-ran\"\n User nobody\n",
        )
        .unwrap();
        assert_eq!(
            home.ok(&["host", "list"]),
            json!([
                {"alias":"target", "source":included}, {"alias":"target", "source":home.config}
            ])
        );
        home.reject(&["host", "show", "target"], "UNSAFE_CONFIG");
        assert!(!marker.exists());
    }
}
