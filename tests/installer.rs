#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::env::consts::{ARCH, OS};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink as make_symlink};
use std::path::Path;
use std::process::Command;

const PAYLOAD: &str = "#!/bin/sh\nprintf 'release binary\\n'\n";
const PAYLOAD_SHA256: &str = "35319e69c57024e93d310c52c3e7d2c109bb30a1e44b5082bbe5729c9e7ca623";
const RELEASES: &str = "https://github.com/Xichun123/vpsctl/releases";
const CURL: &str = r#"#!/bin/sh
set -eu
out=''
while [ "$#" -gt 0 ]; do
    case "$1" in
        --output) shift; out=$1 ;;
        *) url=$1 ;;
    esac
    shift
done
printf '%s\n' "$url" >> "$HOME/requests"
case "$url" in
    "$RELEASES/latest") printf '%s/tag/v0.4.0/' "$RELEASES" ;;
    "$RELEASES/download/v0.4.0/checksums.txt") cp "$HOME/checksums" "$out" ;;
    "$RELEASES/download/v0.4.0/$ASSET")
        [ "$SCENARIO" != download_failed ] || exit 22
        cp "$HOME/payload" "$out" ;;
    *) echo "unexpected URL: $url" >&2; exit 99 ;;
esac
"#;

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn check_install(scenario: &str) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let bin = home.join("bin");
    fs::create_dir(&bin).unwrap();
    for tool in [
        "awk",
        "chmod",
        "cp",
        "mkdir",
        "mktemp",
        "mv",
        "rm",
        "sha256sum",
        "shasum",
        "uname",
    ] {
        if tool == "uname" && scenario == "unsupported" {
            executable(&bin.join(tool), "#!/bin/sh\necho unsupported\n");
        } else if let Some(path) = ["/usr/bin", "/bin"]
            .map(|dir| Path::new(dir).join(tool))
            .into_iter()
            .find(|path| path.is_file())
        {
            make_symlink(path, bin.join(tool)).unwrap();
        }
    }
    executable(&bin.join("curl"), CURL);

    let dest = home.join("install dir");
    fs::create_dir(&dest).unwrap();
    let target = dest.join("vpsctl");
    let fixture = home.join("payload");
    fs::write(&fixture, PAYLOAD).unwrap();
    match scenario {
        "directory" => fs::create_dir(&target).unwrap(),
        "symlink" => make_symlink(&fixture, &target).unwrap(),
        _ => fs::write(&target, "old CLI").unwrap(),
    }
    let os = if OS == "macos" { "darwin" } else { OS };
    let arch = match ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => panic!("unsupported installer architecture: {other}"),
    };
    let asset = format!("vpsctl_{os}_{arch}");
    let checksum = format!("{PAYLOAD_SHA256}  {asset}\n");
    let sums = match scenario {
        "corrupt" => format!("{}  {asset}\n", "0".repeat(64)),
        "missing" => String::new(),
        "duplicate" => checksum.repeat(2),
        _ => checksum,
    };
    fs::write(home.join("checksums"), sums).unwrap();

    let mut install = Command::new("/bin/bash");
    install
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/install.sh"))
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("PATH", bin)
        .env("VPSCTL_INSTALL_DIR", &dest)
        .env("RELEASES", RELEASES)
        .env("ASSET", &asset)
        .env("SCENARIO", scenario);
    if scenario == "pinned" {
        install.arg("v0.4.0");
    } else if scenario == "invalid_version" {
        install.arg("../../evil");
    }
    let output = install.output().unwrap();
    let success = matches!(scenario, "latest" | "pinned");
    assert_eq!(output.status.success(), success, "{output:?}");
    let mut requests = String::new();
    if !matches!(scenario, "invalid_version" | "unsupported") {
        if scenario != "pinned" {
            requests.push_str(&format!("{RELEASES}/latest\n"));
        }
        let release = format!("{RELEASES}/download/v0.4.0");
        requests.push_str(&format!("{release}/{asset}\n"));
        if scenario != "download_failed" {
            requests.push_str(&format!("{release}/checksums.txt\n"));
        }
    }
    let log = home.join("requests");
    if requests.is_empty() {
        assert!(!log.try_exists().unwrap());
    } else {
        assert_eq!(fs::read_to_string(log).unwrap(), requests, "{output:?}");
    }
    match scenario {
        "latest" | "pinned" => {
            assert_eq!(fs::read_to_string(&target).unwrap(), PAYLOAD);
            let mode = fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        "directory" => assert!(fs::read_dir(target).unwrap().next().is_none()),
        "symlink" => {
            assert_eq!(fs::read_link(target).unwrap(), fixture);
            assert_eq!(fs::read_to_string(fixture).unwrap(), PAYLOAD);
        }
        _ => assert_eq!(fs::read_to_string(target).unwrap(), "old CLI"),
    }
    for entry in fs::read_dir(dest).unwrap() {
        assert_eq!(entry.unwrap().file_name(), "vpsctl");
    }
    for name in [".agents", ".pi", ".zshrc", ".bashrc"] {
        let err = fs::symlink_metadata(home.join(name)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }
}

macro_rules! installer_tests {
    ($($scenario:ident),+ $(,)?) => {
        $(#[test]
        fn $scenario() {
            check_install(stringify!($scenario));
        })+
    };
}

installer_tests!(
    latest,
    pinned,
    corrupt,
    missing,
    duplicate,
    download_failed,
    directory,
    symlink,
    invalid_version,
    unsupported,
);
