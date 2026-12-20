use crate::{App, Reply, Status, files, hosts, jobs, management, quote, valid_host, valid_id};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::parser::ValueSource;
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

pub struct Args<'a>(&'a ArgMatches);

impl Args<'_> {
    pub fn get(&self, key: &str) -> &str {
        self.0
            .try_get_one::<String>(key)
            .ok()
            .flatten()
            .map_or("", String::as_str)
    }

    pub fn flag(&self, key: &str) -> bool {
        self.0
            .try_get_one::<bool>(key)
            .ok()
            .flatten()
            .copied()
            .unwrap_or(false)
    }
}

fn duration(value: &str) -> Result<Duration, String> {
    if value == "0" {
        return Ok(Duration::ZERO);
    }
    humantime::parse_duration(value)
        .map_err(|_| "expected a nonnegative duration, e.g. 30s, 5m or 0".into())
}

fn valid_alias(value: &str) -> bool {
    valid_host(value) && !value.contains(['@', ':', '%', '[', ']'])
}

fn constraint(name: &str) -> &'static str {
    match name {
        "host" | "source-host" | "destination-host" => "SSH host alias",
        "hosts" => "1..256 unique comma-separated SSH targets",
        "alias" => "single literal SSH alias",
        "hostname" | "user" => "literal SSH configuration value",
        "jump" => "comma-separated jump hosts",
        "remote-host" => "DNS name or IPv4",
        "id" | "job-id" | "backup" => "32 lowercase hexadecimal characters",
        "remote" | "source-path" | "destination-path" => "absolute non-root remote path",
        "cwd" => "absolute remote directory",
        "port" | "local-port" | "remote-port" => "1..65535",
        "parallel" => "1..64 workers",
        "cursor" => "nonnegative byte offset",
        "limit" => "1..1048576 bytes",
        "max-output" => "1..67108864 bytes per stream",
        "timeout" => "local wait duration; 60s default, 0 unlimited, e.g. 30s or 5m",
        "command" => "one POSIX sh script, up to 8 MiB",
        "query" => "alias or label substring",
        _ => "local path",
    }
}

fn checked(name: &'static str, required: bool) -> Arg {
    let help = constraint(name);
    Arg::new(name)
        .required(required)
        .help(help)
        .value_parser(move |value: &str| {
            let in_range = |min, max| {
                value
                    .parse::<u64>()
                    .is_ok_and(|number| (min..=max).contains(&number))
            };
            let valid = !value.is_empty()
                && match name {
                    "host" | "source-host" | "destination-host" => valid_host(value),
                    "hosts" => {
                        let mut seen = HashSet::new();
                        value
                            .split(',')
                            .all(|host| valid_host(host) && seen.insert(host) && seen.len() <= 256)
                    }
                    "alias" | "remote-host" => valid_alias(value),
                    "hostname" | "user" => valid_host(value) && !value.contains(['@', '%']),
                    "jump" => value
                        .split(',')
                        .all(|hop| valid_host(hop) && !hop.contains('%')),
                    "identity" => hosts::simple_value(value),
                    "id" | "job-id" | "backup" => valid_id(value),
                    "remote" | "source-path" | "destination-path" => {
                        value.starts_with('/')
                            && !value.trim_matches('/').is_empty()
                            && !value.chars().any(char::is_control)
                    }
                    "cwd" => value.starts_with('/') && !value.chars().any(char::is_control),
                    "port" | "local-port" | "remote-port" => in_range(1, 65535),
                    "parallel" => in_range(1, 64),
                    "cursor" => in_range(0, i64::MAX as u64),
                    "limit" => in_range(1, 1 << 20),
                    "max-output" => in_range(1, 64 << 20),
                    "timeout" => duration(value).is_ok(),
                    "command" => value.len() <= 8 << 20,
                    _ => !value.chars().any(char::is_control),
                };
            if valid {
                Ok(value.to_owned())
            } else {
                Err(help)
            }
        })
}

fn job_list_limit() -> Arg {
    let help = "1..500 jobs";
    Arg::new("limit")
        .long("limit")
        .default_value("50")
        .help(help)
        .value_parser(move |value: &str| {
            if value
                .parse::<u64>()
                .is_ok_and(|number| (1..=500).contains(&number))
            {
                Ok(value.to_owned())
            } else {
                Err(help)
            }
        })
}

fn option(name: &'static str, required: bool) -> Arg {
    checked(name, required).long(name)
}

fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .action(ArgAction::SetTrue)
        .help(help)
}

fn operation(name: &'static str, effect: &'static str, positional: &[&'static str]) -> Command {
    Command::new(name)
        .about(effect)
        .args(positional.iter().map(|name| checked(name, true)))
}

fn scripted(command: Command) -> Command {
    command
        .arg(checked("command", false))
        .arg(option("script-file", false))
        .arg(flag("stdin", "read script from standard input"))
        .group(
            ArgGroup::new("script")
                .args(["command", "script-file", "stdin"])
                .required(true),
        )
}

fn definition() -> Command {
    let edit = |op| {
        operation(op, "write_local_config", &[])
            .arg(option("alias", true))
            .arg(option("hostname", op == "add"))
            .args(["user", "identity", "port", "jump"].map(|name| option(name, false)))
    };
    let overwrite = flag("overwrite", "allow destination replacement");
    let copy = |command: Command| {
        command
            .arg(overwrite.clone())
            .arg(flag("recursive", "copy directory contents via rsync"))
            .arg(flag("resume", "use rsync partial-file recovery"))
    };
    Command::new("vpsctl")
        .disable_help_subcommand(true)
        .arg(option("ssh-config", false).global(true))
        .arg(option("timeout", false).global(true).default_value("60s"))
        .arg(
            option("max-output", false)
                .global(true)
                .default_value("65536"),
        )
        .arg(
            flag(
                "dry-run",
                "validate arguments and local read-only preflight checks without writing or connecting",
            )
            .global(true),
        )
        .arg(flag("version", "report the installed CLI version"))
        .subcommand(Command::new("version").about("read_local"))
        .subcommands(
            ["schema", "help"].map(|name| {
                Command::new(name)
                    .about("read_local")
                    .hide(name == "help")
                    .arg(Arg::new("path").num_args(1..=2))
            }),
        )
        .subcommand(
            Command::new("host")
                .about("manage_local_config")
                .subcommand_required(true)
                .subcommand(operation("list", "read_local", &[]))
                .subcommand(operation("find", "read_local", &["query"]))
                .subcommand(
                    operation("show", "resolve_local_config", &["host"])
                        .arg(flag("raw", "include full raw ssh -G output in stdout")),
                )
                .subcommand(edit("add"))
                .subcommand(
                    edit("update").group(
                        ArgGroup::new("fields")
                            .args(["hostname", "identity", "port", "jump", "user"])
                            .multiple(true)
                            .required(true),
                    ),
                )
                .subcommand(
                    operation("delete", "write_local_config", &[]).arg(option("alias", true)),
                ),
        )
        .subcommand(
            scripted(operation("exec", "execute_remote", &["host"]))
                .arg(option("cwd", false))
                .arg(flag("detach", "persist script and log on host"))
                .arg(option("job-id", false).requires("detach")),
        )
        .subcommand(
            scripted(operation("cluster", "execute_remote_batch", &[]))
                .arg(option("hosts", true))
                .arg(option("parallel", false).default_value("4"))
                .arg(option("cwd", false)),
        )
        .subcommand(
            Command::new("job")
                .about("query_remote_job")
                .subcommand_required(true)
                .subcommand(operation("list", "read_remote_jobs", &["host"]).arg(job_list_limit()))
                .subcommand(operation("status", "query_remote_job", &["host", "id"]))
                .subcommand(
                    operation("output", "read_remote_log", &["host", "id"])
                        .arg(option("cursor", false).default_value("0"))
                        .arg(option("limit", false).default_value("65536"))
                        .arg(flag(
                            "raw",
                            "force output_base64 for valid UTF-8 (binary output auto-includes it)",
                        )),
                ),
        )
        .subcommand(copy(operation(
            "upload",
            "write_remote_file",
            &["host", "local", "remote"],
        )))
        .subcommand(copy(operation(
            "download",
            "write_local_file",
            &["host", "remote", "local"],
        )))
        .subcommand(
            operation(
                "transfer",
                "write_remote_file",
                &[
                    "source-host",
                    "source-path",
                    "destination-host",
                    "destination-path",
                ],
            )
            .arg(overwrite),
        )
        .subcommand(
            Command::new("key")
                .about("manage_remote_keys")
                .subcommand_required(true)
                .subcommand(
                    operation("add", "write_remote_keys", &["host"])
                        .arg(option("public-key", true)),
                )
                .subcommand(
                    operation("verify", "authenticate", &["host"]).arg(option("identity", true)),
                )
                .subcommand(
                    operation("rollback", "replace_remote_keys", &["host"])
                        .arg(option("backup", true)),
                ),
        )
        .subcommand(
            Command::new("tunnel")
                .about("manage_local_tunnel")
                .subcommand_required(true)
                .subcommand(operation("list", "read_local", &[]))
                .subcommand(operation("start", "open_loopback_tunnel", &["host"]).args(
                    ["local-port", "remote-host", "remote-port"].map(|name| option(name, true)),
                ))
                .subcommand(
                    operation("status", "check_local_tunnel", &["host"]).arg(option("id", true)),
                )
                .subcommand(
                    operation("stop", "close_local_tunnel", &["host"]).arg(option("id", true)),
                ),
        )
}

fn summary(path: &str) -> &'static str {
    match path {
        "version" => "report the installed CLI version",
        "schema" | "help" => "inspect machine-readable command definitions (alias: --help, help)",
        "host" => "list, search, resolve or edit local SSH host aliases",
        "host list" => "list literal SSH host aliases from local config and static Includes",
        "host find" => "search SSH host aliases and # vpsctl-labels comments",
        "host show" => "resolve effective local SSH settings via ssh -G without connecting",
        "host add" => "add a simple Host block to local SSH config with private backup",
        "host update" => "update fields on a simple Host block with private backup",
        "host delete" => "remove a simple Host block and its preceding vpsctl-labels",
        "exec" => "run a POSIX sh script on one host (foreground or --detach background job)",
        "cluster" => "run one POSIX sh script across an explicit host list with per-host results",
        "job" => "list, inspect status or paginate output of detached remote jobs",
        "job list" => "list detached jobs stored on a remote host sorted by newest first",
        "job status" => "query detached job state and job_exit_code without failing the query",
        "job output" => "paginate detached job log bytes with cursor and has_more",
        "upload" => "transfer a local file (SHA-256 atomic) or directory (rsync) to a remote host",
        "download" => "transfer a remote file (SHA-256 atomic) or directory (rsync) locally",
        "transfer" => "stream one file between two hosts with SHA-256 verification via local relay",
        "key" => "add, verify or roll back remote SSH authorized_keys entries",
        "key add" => "append an OpenSSH public key with atomic remote backup",
        "key verify" => "verify fresh public-key login with one isolated local private key",
        "key rollback" => "replace remote authorized_keys from an explicit backup ID",
        "tunnel" => "list, start, check or stop local loopback SSH port forwards",
        "tunnel list" => "list locally recorded tunnels without live probing",
        "tunnel start" => "start an isolated loopback-only SSH port forward",
        "tunnel status" => "check whether a recorded tunnel control master is active",
        "tunnel stop" => "close a recorded tunnel control master and remove its state",
        _ => "",
    }
}

fn leaf_meta(path: &str) -> Option<Value> {
    let meta = match path {
        "host list" => json!({
            "returns": ["alias", "source", "labels"],
            "errors": ["CONFIG_ERROR"],
            "example": "vpsctl host list"
        }),
        "host find" => json!({
            "returns": ["alias", "source", "labels"],
            "errors": ["CONFIG_ERROR", "INVALID_ARGUMENT"],
            "example": "vpsctl host find web"
        }),
        "host show" => json!({
            "returns": ["host", "defined_in_config", "ssh_config", "resolved"],
            "errors": ["UNSAFE_CONFIG", "CONFIG_ERROR", "COMMAND_FAILED"],
            "notes": ["Refuses configs containing Match stanzas because ssh -G may run Match exec. Returns structured data.resolved by default; pass --raw for full ssh -G stdout."],
            "example": "vpsctl host show web-01"
        }),
        "host add" | "host update" | "host delete" => json!({
            "returns": ["alias", "config", "backup", "action"],
            "errors": ["ALREADY_EXISTS", "NOT_FOUND", "UNSAFE_CONFIG", "LOCKED", "CONFIG_ERROR"],
            "notes": ["Supports simple configs only; refuses Include, Match, symlinks and unsupported directives."],
            "example": match path {
                "host add" => "vpsctl --dry-run host add --alias web-01 --hostname 192.0.2.10",
                "host update" => "vpsctl --dry-run host update --alias web-01 --port 2222",
                _ => "vpsctl --dry-run host delete --alias web-01",
            }
        }),
        "exec" => json!({
            "returns": ["host", "job_id (when --detach)", "state (when --detach)"],
            "errors": ["HOST_KEY_REJECTED", "AUTH_FAILED", "CONNECT_FAILED", "OUTCOME_UNKNOWN", "JOB_ALREADY_EXISTS"],
            "notes": ["Runs POSIX sh with stdin=/dev/null. Use --detach (Linux /proc, setsid, nohup, base64) for long jobs; pass --job-id to make submission recoverable across crashes."],
            "example": "vpsctl --dry-run exec web-01 'uptime'"
        }),
        "cluster" => json!({
            "returns": ["summary.total", "summary.succeeded", "summary.failed", "summary.unknown", "results[].host", "results[].result"],
            "errors": ["BATCH_FAILED", "INVALID_ARGUMENT"],
            "notes": ["Caps aggregate stdout/stderr across all hosts at 8 MiB. Never replay the entire batch on BATCH_FAILED."],
            "example": "vpsctl --dry-run cluster --hosts web-01,web-02 --parallel 2 'uptime'"
        }),
        "job list" => json!({
            "returns": ["host", "jobs[].job_id", "jobs[].state", "jobs[].job_exit_code", "jobs[].log_bytes", "total", "has_more"],
            "errors": ["UNSAFE_STORAGE", "HOST_KEY_REJECTED", "AUTH_FAILED", "CONNECT_FAILED", "OUTCOME_UNKNOWN"],
            "notes": ["Requires Linux remote with GNU stat and /proc."],
            "example": "vpsctl job list web-01 --limit 20"
        }),
        "job status" => json!({
            "returns": ["host", "job_id", "state", "job_exit_code"],
            "errors": ["JOB_NOT_FOUND", "UNSAFE_STORAGE", "JOB_PROTOCOL_ERROR", "OUTCOME_UNKNOWN"],
            "notes": ["CLI exits 0 when status is cleanly read, even when data.state is failed or running."],
            "example": "vpsctl --dry-run job status web-01 0123456789abcdef0123456789abcdef"
        }),
        "job output" => json!({
            "returns": ["host", "job_id", "cursor", "next_cursor", "size", "has_more", "output_base64 (binary or --raw)"],
            "errors": ["JOB_NOT_FOUND", "INVALID_CURSOR", "UNSAFE_STORAGE", "JOB_PROTOCOL_ERROR"],
            "notes": ["Pagination uses data.has_more, not truncated. Binary chunks auto-include output_base64; omit --raw for UTF-8 text."],
            "example": "vpsctl --dry-run job output web-01 0123456789abcdef0123456789abcdef --cursor 0 --limit 65536"
        }),
        "upload" | "download" => json!({
            "returns": ["host", "path", "bytes", "sha256", "atomic", "overwrite", "committed"],
            "errors": if path == "upload" {
                json!(["DESTINATION_EXISTS", "NONREGULAR_TARGET", "CHECKSUM_MISMATCH", "SIZE_MISMATCH", "TRANSFER_FAILED"])
            } else {
                json!(["REMOTE_NOT_FOUND", "NONREGULAR_SOURCE", "DESTINATION_EXISTS", "NONREGULAR_TARGET", "CHECKSUM_MISMATCH", "TRANSFER_FAILED"])
            },
            "notes": ["Single-file mode is SHA-256 verified and atomic (0600). --recursive/--resume requires rsync 3+ on both ends and is not atomic."],
            "example": if path == "upload" {
                "vpsctl --dry-run upload web-01 ./release.tar.gz /tmp/release.tar.gz"
            } else {
                "vpsctl --dry-run download web-01 /var/log/app.log ./app.log"
            }
        }),
        "transfer" => json!({
            "returns": ["source_host", "destination_host", "path", "bytes", "sha256", "mode", "atomic", "overwrite", "committed"],
            "errors": ["REMOTE_NOT_FOUND", "NONREGULAR_SOURCE", "DESTINATION_EXISTS", "NONREGULAR_TARGET", "CHECKSUM_MISMATCH", "TRANSFER_SOURCE_FAILED", "TRANSFER_FAILED"],
            "notes": ["Streams through the local host without storing a local copy."],
            "example": "vpsctl --dry-run transfer web-01 /tmp/a.tar web-02 /tmp/a.tar"
        }),
        "key add" | "key verify" | "key rollback" => json!({
            "returns": match path {
                "key add" => json!(["host", "backup", "action", "changed"]),
                "key verify" => json!(["host", "identity", "verified"]),
                _ => json!(["host", "backup", "action", "restored"]),
            },
            "errors": match path {
                "key add" => json!(["LOCKED", "UNSAFE_STORAGE", "ALREADY_EXISTS", "KEY_ERROR", "HOST_KEY_REJECTED", "AUTH_FAILED"]),
                "key verify" => json!(["UNSUPPORTED_CONFIG", "UNSAFE_CONFIG", "AUTH_FAILED", "HOST_KEY_REJECTED", "CONNECT_FAILED"]),
                _ => json!(["BACKUP_NOT_FOUND", "LOCKED", "UNSAFE_STORAGE", "HOST_KEY_REJECTED", "AUTH_FAILED"]),
            },
            "notes": match path {
                "key verify" => json!(["Refuses Match and ProxyJump configs; uses isolated single-key authentication."]),
                "key rollback" => json!(["Replaces the entire remote authorized_keys file from the specified backup ID."]),
                _ => json!(["Requires local ssh-keygen and remote awk; creates atomic remote backup first."]),
            },
            "example": match path {
                "key add" => "vpsctl --dry-run key add web-01 --public-key ~/.ssh/id_ed25519.pub",
                "key verify" => "vpsctl --dry-run key verify web-01 --identity ~/.ssh/id_ed25519",
                _ => "vpsctl --dry-run key rollback web-01 --backup 0123456789abcdef0123456789abcdef",
            }
        }),
        "tunnel list" | "tunnel start" | "tunnel status" | "tunnel stop" => json!({
            "returns": match path {
                "tunnel list" => json!(["tunnels", "live_checked"]),
                "tunnel status" => json!(["id", "host", "local_port", "remote_host", "remote_port", "active", "pid"]),
                _ => json!(["id", "host", "local_port", "remote_host", "remote_port"]),
            },
            "errors": match path {
                "tunnel list" => json!(["STATE_ERROR"]),
                "tunnel start" => json!(["LOCKED", "STATE_ERROR", "HOST_KEY_REJECTED", "AUTH_FAILED", "CONNECT_FAILED", "TUNNEL_FORWARD_FAILED", "OUTCOME_UNKNOWN"]),
                "tunnel status" => json!(["NOT_FOUND", "LOCKED", "STATE_ERROR", "OUTCOME_UNKNOWN"]),
                _ => json!(["NOT_FOUND", "LOCKED", "STATE_ERROR", "TUNNEL_STOP_FAILED", "OUTCOME_UNKNOWN"]),
            },
            "notes": ["Binds 127.0.0.1 only. Failed forward startup stops the control master and removes local state when cleanup succeeds (data.cleaned_up)."],
            "example": match path {
                "tunnel list" => "vpsctl tunnel list",
                "tunnel start" => "vpsctl --dry-run tunnel start db-01 --local-port 15432 --remote-host 127.0.0.1 --remote-port 5432",
                "tunnel status" => "vpsctl --dry-run tunnel status db-01 --id 0123456789abcdef0123456789abcdef",
                _ => "vpsctl --dry-run tunnel stop db-01 --id 0123456789abcdef0123456789abcdef",
            }
        }),
        _ => return None,
    };
    Some(meta)
}

fn arguments(command: &Command, include_global: bool) -> Vec<Value> {
    command
        .get_arguments()
        .filter(|arg| arg.get_id() != "help" && (include_global || !arg.is_global_set()))
        .map(|arg| {
            let kind = if arg.is_positional() {
                "positional"
            } else if arg.get_action().takes_values() {
                "option"
            } else {
                "flag"
            };
            let mut entry = json!({
                "name": arg.get_id().as_str(),
                "required": arg.is_required_set(),
                "kind": kind,
                "description": arg.get_help().map(ToString::to_string)
            });
            if let Some(default) = arg.get_default_values().first() {
                entry["default"] = json!(default.to_string_lossy());
            }
            entry
        })
        .collect()
}

fn format_usage(path: &str, command: &Command) -> String {
    let base = if path.is_empty() {
        "vpsctl".to_owned()
    } else {
        format!("vpsctl {path}")
    };
    let subcommands: Vec<_> = command
        .get_subcommands()
        .filter(|child| !child.is_hide_set())
        .map(|child| child.get_name())
        .collect();
    if !subcommands.is_empty() {
        if path.is_empty() {
            return "vpsctl [GLOBAL OPTIONS] COMMAND [ACTION] ... (--help and schema are identical; details: vpsctl schema COMMAND [ACTION])".to_owned();
        }
        return format!("{base} <{}>", subcommands.join("|"));
    }

    let mut grouped = HashSet::new();
    let required_groups: Vec<_> = command
        .get_groups()
        .filter(|group| group.is_required_set())
        .collect();
    for group in &required_groups {
        for arg in group.get_args() {
            grouped.insert(arg.as_str());
        }
    }

    let mut parts = vec![base];
    let args: Vec<_> = command
        .get_arguments()
        .filter(|arg| arg.get_id() != "help" && !arg.is_global_set())
        .collect();

    for arg in &args {
        let id = arg.get_id().as_str();
        if grouped.contains(id) || !arg.is_positional() {
            continue;
        }
        if arg.is_required_set() {
            parts.push(format!("<{id}>"));
        } else {
            parts.push(format!("[<{id}>]"));
        }
    }

    for arg in &args {
        let id = arg.get_id().as_str();
        if grouped.contains(id) || arg.is_positional() || !arg.is_required_set() {
            continue;
        }
        if arg.get_action().takes_values() {
            parts.push(format!("--{id} <{id}>"));
        } else {
            parts.push(format!("--{id}"));
        }
    }

    for group in &required_groups {
        let choices: Vec<_> = group
            .get_args()
            .filter_map(|id| args.iter().find(|arg| arg.get_id() == id))
            .map(|arg| {
                let id = arg.get_id().as_str();
                if arg.is_positional() {
                    format!("<{id}>")
                } else if arg.get_action().takes_values() && group.get_id() != "fields" {
                    format!("--{id} <{id}>")
                } else {
                    format!("--{id}")
                }
            })
            .collect();
        if !choices.is_empty() {
            let suffix = if group.get_id() == "fields" { "+" } else { "" };
            parts.push(format!("({}){suffix}", choices.join("|")));
        }
    }

    for arg in &args {
        let id = arg.get_id().as_str();
        if grouped.contains(id) || arg.is_positional() || arg.is_required_set() {
            continue;
        }
        if arg.get_action().takes_values() {
            if let Some(default) = arg.get_default_values().first() {
                parts.push(format!("[--{id} {}]", default.to_string_lossy()));
            } else {
                parts.push(format!("[--{id} <{id}>]"));
            }
        } else {
            parts.push(format!("[--{id}]"));
        }
    }

    parts.join(" ")
}

fn describe(command: &Command, path: &[&str]) -> Reply {
    let mut selected = command;
    for part in path {
        let Some(subcommand) = selected.find_subcommand(part) else {
            return Reply::invalid_field("path", "unknown command path; run vpsctl schema");
        };
        selected = subcommand;
    }
    let joined = path.join(" ");
    let mut data = json!({
        "command": joined,
        "effect": selected.get_about().map(ToString::to_string),
        "usage": format_usage(&joined, selected),
    });
    let text = summary(&joined);
    if !text.is_empty() {
        data["summary"] = json!(text);
    }
    let children: Vec<_> = selected
        .get_subcommands()
        .filter(|child| !child.is_hide_set())
        .map(|child| {
            let child_path = if joined.is_empty() {
                child.get_name().to_owned()
            } else {
                format!("{joined} {}", child.get_name())
            };
            json!({
                "name": child.get_name(),
                "effect": child.get_about().map(ToString::to_string),
                "usage": format_usage(&child_path, child),
                "summary": summary(&child_path),
            })
        })
        .collect();
    if !children.is_empty() {
        data["commands"] = json!(children);
    }
    if path.is_empty() {
        data["global_options"] = json!(arguments(command, true));
    } else {
        data["arguments"] = json!(arguments(selected, false));
    }
    for group in selected
        .get_groups()
        .filter(|group| group.is_required_set())
    {
        let rule = if group.get_id() == "fields" {
            "at_least_one"
        } else {
            "exactly_one"
        };
        data[rule] = json!(group.get_args().map(|arg| arg.as_str()).collect::<Vec<_>>());
    }
    if let Some(meta) = leaf_meta(&joined)
        && let Some(map) = meta.as_object()
    {
        for (key, value) in map {
            data[key] = value.clone();
        }
    }
    if path.is_empty() {
        data["example"] = json!("vpsctl host list");
        data["policy"] = json!(
            "JSON only on stdout; stderr silent. Verify host keys first. Job status exit 0 means the query succeeded; inspect data.state and data.job_exit_code. Never replay uncertain writes; inspect next."
        );
    }
    Reply::success(data)
}

fn known_arg_ids<'a>(root: &'a Command, selected: &'a Command) -> HashSet<&'a str> {
    root.get_arguments()
        .chain(selected.get_arguments())
        .map(|arg| arg.get_id().as_str())
        .filter(|id| *id != "help")
        .collect()
}

fn arg_help(root: &Command, selected: &Command, id: &str) -> String {
    selected
        .get_arguments()
        .chain(root.get_arguments())
        .find(|arg| arg.get_id().as_str() == id)
        .and_then(|arg| arg.get_help().map(ToString::to_string))
        .unwrap_or_else(|| constraint(id).to_owned())
}

fn extract_known_fields(raw: &str, known: &HashSet<&str>) -> Vec<String> {
    let mut found = Vec::new();
    for token in
        raw.split(|ch: char| ch.is_whitespace() || matches!(ch, '|' | ',' | '=' | '(' | ')'))
    {
        let candidate = token
            .trim_start_matches('-')
            .trim_start_matches('<')
            .trim_end_matches("...")
            .trim_end_matches('>');
        if let Some(&id) = known.get(candidate)
            && !found.iter().any(|existing| existing == id)
        {
            found.push(id.to_owned());
        }
    }
    found
}

fn clap_failure(
    root: &Command,
    selected: &Command,
    error: &clap::Error,
    path: &[&str],
    argv: &[std::ffi::OsString],
) -> Reply {
    let known = known_arg_ids(root, selected);
    let mut invalid_fields = Vec::new();
    let mut prior_fields = Vec::new();
    for (kind, value) in error.context() {
        let collect = |target: &mut Vec<String>| match value {
            ContextValue::String(text) => {
                for field in extract_known_fields(text, &known) {
                    if !target.contains(&field) {
                        target.push(field);
                    }
                }
            }
            ContextValue::Strings(list) => {
                for text in list {
                    for field in extract_known_fields(text, &known) {
                        if !target.contains(&field) {
                            target.push(field);
                        }
                    }
                }
            }
            _ => {}
        };
        match kind {
            ContextKind::InvalidArg => collect(&mut invalid_fields),
            ContextKind::PriorArg => collect(&mut prior_fields),
            _ => {}
        }
    }
    let joined = path.join(" ");
    let usage = format_usage(&joined, selected);
    let has_json_flag = argv
        .iter()
        .skip(1)
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--json");
    let mut reply = match error.kind() {
        ErrorKind::ValueValidation | ErrorKind::InvalidValue => {
            if let Some(field) = invalid_fields.first() {
                Reply::invalid_field(
                    field,
                    format!(
                        "invalid value for {field}: expected {}",
                        arg_help(root, selected, field)
                    ),
                )
            } else {
                Reply::invalid("invalid argument value")
            }
        }
        ErrorKind::MissingRequiredArgument => {
            if let Some(first) = invalid_fields.first() {
                Reply::invalid_field(
                    first,
                    format!(
                        "missing required argument: {}; usage: {usage}",
                        invalid_fields.join(", ")
                    ),
                )
            } else {
                Reply::invalid(format!("required argument missing; usage: {usage}"))
            }
        }
        ErrorKind::ArgumentConflict => {
            let mut all = invalid_fields;
            for field in prior_fields {
                if !all.contains(&field) {
                    all.push(field);
                }
            }
            if let Some(first) = all.first() {
                let message = if all.len() >= 2 {
                    format!("conflicting arguments: {}", all.join(" vs "))
                } else {
                    format!("conflicting or duplicate argument: {first}")
                };
                Reply::invalid_field(first, message)
            } else {
                Reply::invalid("conflicting or duplicate arguments")
            }
        }
        ErrorKind::MissingSubcommand | ErrorKind::InvalidSubcommand => {
            let valid: Vec<_> = selected
                .get_subcommands()
                .filter(|child| !child.is_hide_set())
                .map(|child| child.get_name())
                .collect();
            if valid.is_empty() {
                Reply::invalid("missing or invalid subcommand")
            } else {
                Reply::invalid(format!(
                    "missing or invalid subcommand; valid subcommands: {}",
                    valid.join(", ")
                ))
            }
        }
        ErrorKind::UnknownArgument => {
            if has_json_flag {
                Reply::invalid(format!(
                    "unknown argument --json; vpsctl always outputs JSON on stdout — omit --json; usage: {usage}"
                ))
            } else if matches!(selected.get_name(), "exec" | "cluster") {
                Reply::invalid(format!(
                    "unknown or unexpected argument; pass one POSIX sh script string, --script-file, or --stdin; usage: {usage}"
                ))
            } else {
                Reply::invalid(format!("unknown or unexpected argument; usage: {usage}"))
            }
        }
        _ => Reply::invalid("invalid argument value or count"),
    };
    let mut schema_argv = vec!["schema".to_owned()];
    schema_argv.extend(path.iter().map(|part| (*part).to_owned()));
    reply.next = json!({
        "action": "check_schema",
        "argv": schema_argv,
        "retry_automatically": false
    });
    reply
}

fn push_issue(
    issues: &mut Vec<Value>,
    code: &str,
    field: Option<&str>,
    message: impl Into<String>,
) {
    let mut entry = json!({"code": code, "message": message.into()});
    if let Some(field) = field {
        entry["field"] = json!(field);
    }
    issues.push(entry);
}

fn check_local_file(
    path: &str,
    field: &str,
    expect_dir: Option<bool>,
    issues: &mut Vec<Value>,
) -> Value {
    match fs::metadata(path) {
        Ok(info) => {
            let is_dir = info.is_dir();
            let is_file = info.is_file();
            match expect_dir {
                Some(true) if !is_dir => push_issue(
                    issues,
                    "INVALID_ARGUMENT",
                    Some(field),
                    format!("{field} must be a directory when --recursive is set"),
                ),
                Some(false) if !is_file => push_issue(
                    issues,
                    "INVALID_ARGUMENT",
                    Some(field),
                    format!("{field} must be a regular file"),
                ),
                None if !is_file && !is_dir => push_issue(
                    issues,
                    "INVALID_ARGUMENT",
                    Some(field),
                    format!("{field} must be a regular file or directory"),
                ),
                _ => {}
            }
            json!({"exists": true, "is_file": is_file, "is_dir": is_dir})
        }
        Err(_) => {
            push_issue(
                issues,
                "LOCAL_NOT_FOUND",
                Some(field),
                format!("{field} does not exist locally"),
            );
            json!({"exists": false})
        }
    }
}

fn preview(app: &App, selected: &Command, name: &str, op: &str, args: &Args) -> Reply {
    let path = if name == op {
        name.to_owned()
    } else {
        format!("{name} {op}")
    };
    let mut parameters = json!({});
    for arg in selected.get_arguments() {
        let key = arg.get_id().as_str();
        if key == "help" || arg.is_global_set() {
            continue;
        }
        if !arg.get_action().takes_values() {
            parameters[key] = json!(args.flag(key));
        } else if !args.get(key).is_empty() {
            parameters[key] = if key == "command" {
                json!({"bytes": args.get(key).len()})
            } else {
                json!(args.get(key))
            };
        }
    }

    let resolved_cfg = hosts::resolved_config_path(app).ok();
    let cfg_display = resolved_cfg
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| app.config.clone());
    let cfg_exists = resolved_cfg.as_ref().is_some_and(|path| path.exists());

    let mut checks = json!({
        "ssh_config_exists": cfg_exists,
    });
    let mut issues: Vec<Value> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut not_checked: Vec<&'static str> = Vec::new();

    let mut check_host_alias = |label: &str, host: &str| match hosts::alias_defined(app, host) {
        Ok(defined) => {
            checks[label] = json!(defined);
            if !defined {
                warnings.push(format!(
                    "host '{host}' is not a literal alias in ssh_config; OpenSSH will use default resolution"
                ));
            }
        }
        Err(error) => {
            checks[label] = json!(false);
            warnings.push(format!("could not inspect ssh_config: {error}"));
        }
    };

    match (name, op) {
        ("host", "add" | "update" | "delete") => {
            let preflight = hosts::preflight_edit(app, op, args);
            checks["host_edit"] = preflight["checks"].clone();
            if let Some(list) = preflight["issues"].as_array() {
                issues.extend(list.iter().cloned());
            }
            not_checked.extend(["remote_connectivity", "remote_host_key"]);
        }
        ("host", "show") => {
            check_host_alias("host_in_config", args.get("host"));
            if let Ok(has_match) = hosts::has_match_stanza(app) {
                checks["has_match"] = json!(has_match);
                if has_match {
                    push_issue(
                        &mut issues,
                        "UNSAFE_CONFIG",
                        Some("ssh-config"),
                        "host show refuses Match stanzas",
                    );
                }
            }
            not_checked.extend(["remote_connectivity", "ssh_g_execution"]);
        }
        ("host", "list" | "find") => {
            not_checked.push("remote_connectivity");
        }
        ("exec", _) => {
            check_host_alias("host_in_config", args.get("host"));
            if !args.get("script-file").is_empty() {
                checks["script_file"] = check_local_file(
                    args.get("script-file"),
                    "script-file",
                    Some(false),
                    &mut issues,
                );
            } else if args.flag("stdin") {
                not_checked.push("stdin_content");
            }
            not_checked.extend(["remote_connectivity", "remote_permissions", "script_effect"]);
        }
        ("cluster", _) => {
            let mut map = json!({});
            for host in args.get("hosts").split(',') {
                match hosts::alias_defined(app, host) {
                    Ok(defined) => {
                        map[host] = json!(defined);
                        if !defined {
                            warnings.push(format!(
                                "host '{host}' is not a literal alias in ssh_config"
                            ));
                        }
                    }
                    Err(error) => {
                        map[host] = json!(false);
                        warnings.push(format!("could not inspect ssh_config: {error}"));
                    }
                }
            }
            checks["hosts_in_config"] = map;
            if !args.get("script-file").is_empty() {
                checks["script_file"] = check_local_file(
                    args.get("script-file"),
                    "script-file",
                    Some(false),
                    &mut issues,
                );
            } else if args.flag("stdin") {
                not_checked.push("stdin_content");
            }
            not_checked.extend(["remote_connectivity", "remote_permissions", "script_effect"]);
        }
        ("job", _) => {
            check_host_alias("host_in_config", args.get("host"));
            not_checked.extend(["remote_connectivity", "remote_job_state"]);
        }
        ("upload", _) => {
            check_host_alias("host_in_config", args.get("host"));
            let expect_dir = if args.flag("recursive") {
                Some(true)
            } else {
                Some(false)
            };
            checks["local_source"] =
                check_local_file(args.get("local"), "local", expect_dir, &mut issues);
            not_checked.extend([
                "remote_connectivity",
                "remote_destination",
                "remote_permissions",
            ]);
        }
        ("download", _) => {
            check_host_alias("host_in_config", args.get("host"));
            let local = Path::new(args.get("local"));
            let overwrite = args.flag("overwrite");
            let recursive = args.flag("recursive");
            let parent_ok = std::path::absolute(local)
                .ok()
                .and_then(|abs| abs.parent().map(|parent| parent.is_dir()))
                .unwrap_or(false);
            let dest_meta = fs::symlink_metadata(local);
            let exists = dest_meta.is_ok();
            checks["local_destination"] = json!({
                "exists": exists,
                "parent_exists": parent_ok,
                "overwrite": overwrite,
            });
            if !parent_ok {
                push_issue(
                    &mut issues,
                    "LOCAL_NOT_FOUND",
                    Some("local"),
                    "local destination parent directory does not exist",
                );
            }
            if !recursive && !args.flag("resume") {
                match dest_meta {
                    Ok(_) if !overwrite => push_issue(
                        &mut issues,
                        "DESTINATION_EXISTS",
                        Some("local"),
                        "local destination exists; pass --overwrite to replace it",
                    ),
                    Ok(info) if !info.is_file() => push_issue(
                        &mut issues,
                        "NONREGULAR_TARGET",
                        Some("local"),
                        "local destination must be a regular file",
                    ),
                    _ => {}
                }
            }
            not_checked.extend(["remote_connectivity", "remote_source"]);
        }
        ("transfer", _) => {
            check_host_alias("source_host_in_config", args.get("source-host"));
            check_host_alias("destination_host_in_config", args.get("destination-host"));
            not_checked.extend(["remote_connectivity", "remote_source", "remote_destination"]);
        }
        ("key", "add") => {
            check_host_alias("host_in_config", args.get("host"));
            checks["public_key"] = check_local_file(
                args.get("public-key"),
                "public-key",
                Some(false),
                &mut issues,
            );
            not_checked.extend(["remote_connectivity", "remote_authorized_keys"]);
        }
        ("key", "verify") => {
            check_host_alias("host_in_config", args.get("host"));
            checks["identity"] =
                check_local_file(args.get("identity"), "identity", Some(false), &mut issues);
            if let Ok(has_match) = hosts::has_match_stanza(app) {
                checks["has_match"] = json!(has_match);
                if has_match {
                    push_issue(
                        &mut issues,
                        "UNSAFE_CONFIG",
                        Some("ssh-config"),
                        "key verify refuses Match stanzas",
                    );
                }
            }
            not_checked.extend(["remote_connectivity", "remote_authentication"]);
        }
        ("key", "rollback") => {
            check_host_alias("host_in_config", args.get("host"));
            not_checked.extend(["remote_connectivity", "remote_backup_exists"]);
        }
        ("tunnel", _) => {
            if op != "list" {
                check_host_alias("host_in_config", args.get("host"));
            }
            let (tunnel_checks, tunnel_issues, tunnel_warnings) =
                management::preflight_tunnel(op, args);
            checks["tunnel"] = tunnel_checks;
            issues.extend(tunnel_issues);
            warnings.extend(tunnel_warnings);
            not_checked.extend(["remote_connectivity", "live_tunnel_probe"]);
        }
        _ => {}
    }

    let mut data = json!({
        "dry_run": true,
        "executed": false,
        "validated": "arguments_and_local_preflight",
        "preflight_ok": issues.is_empty(),
        "command": path,
        "effect": selected.get_about().map(ToString::to_string),
        "ssh_config": cfg_display,
        "parameters": parameters,
        "checks": checks,
        "not_checked": not_checked,
    });
    if !warnings.is_empty() {
        data["warnings"] = json!(warnings);
    }
    if !issues.is_empty() {
        data["issues"] = json!(issues);
        let first_msg = data["issues"][0]["message"]
            .as_str()
            .unwrap_or("local preflight check failed")
            .to_owned();
        let first_field = data["issues"][0]["field"].as_str().map(str::to_owned);
        let mut reply = Reply::success(data);
        reply.exit_code = None;
        if let Some(field) = first_field {
            reply.set_error_field(Status::Failed, "PREFLIGHT_FAILED", field, first_msg);
        } else {
            reply.set_error(Status::Failed, "PREFLIGHT_FAILED", first_msg);
        }
        return reply;
    }
    Reply::success(data)
}

fn schema_next(path: &[&str]) -> Value {
    let mut argv = vec!["schema".to_owned()];
    argv.extend(path.iter().map(|part| (*part).to_owned()));
    json!({"action": "check_schema", "argv": argv, "retry_automatically": false})
}

pub fn run(canceled: Arc<AtomicBool>) -> Reply {
    let command = definition();
    let argv: Vec<_> = std::env::args_os().collect();
    let matches = match command.clone().try_get_matches_from(&argv) {
        Ok(matches) => matches,
        Err(error) => {
            let mut path = Vec::new();
            let mut current = &command;
            let mut words = argv.iter().skip(1).filter_map(|word| word.to_str());
            while let Some(word) = words.next() {
                if word == "--" {
                    break;
                }
                if matches!(word, "--ssh-config" | "--max-output" | "--timeout") {
                    words.next();
                    continue;
                }
                if word.starts_with('-') {
                    continue;
                }
                if let Some(child) = current.find_subcommand(word) {
                    current = child;
                    path.push(child.get_name());
                } else {
                    break;
                }
            }
            if error.kind() == ErrorKind::DisplayHelp {
                return describe(&command, &path);
            }
            return clap_failure(&command, current, &error, &path, &argv);
        }
    };

    let explicit_global = |key: &str| matches.value_source(key) == Some(ValueSource::CommandLine);
    let version_flag = matches.get_flag("version");
    let version_sub = matches.subcommand_name() == Some("version");
    if version_flag || version_sub {
        if (version_flag && matches.subcommand_name().is_some())
            || matches.get_flag("dry-run")
            || explicit_global("ssh-config")
            || explicit_global("timeout")
            || explicit_global("max-output")
        {
            let mut reply = Reply::invalid_field(
                "version",
                "version cannot be combined with other commands or options",
            );
            reply.next = schema_next(&[]);
            return reply;
        }
        return Reply::success(
            json!({"version": option_env!("VPSCTL_RELEASE").unwrap_or(env!("CARGO_PKG_VERSION"))}),
        );
    }

    let Some((name, branch)) = matches.subcommand() else {
        if matches.get_flag("dry-run") {
            let mut reply = Reply::invalid_field("dry-run", "--dry-run requires a command");
            reply.next = schema_next(&[]);
            return reply;
        }
        return describe(&command, &[]);
    };

    if matches!(name, "schema" | "help") {
        if matches.get_flag("dry-run") {
            let mut reply =
                Reply::invalid_field("dry-run", "--dry-run cannot be used with schema or help");
            reply.next = schema_next(&[]);
            return reply;
        }
        let path: Vec<_> = branch
            .get_many::<String>("path")
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        return describe(&command, &path);
    }

    let (op, leaf) = branch.subcommand().unwrap_or((name, branch));
    let cmd_path: Vec<&str> = if name == op {
        vec![name]
    } else {
        vec![name, op]
    };
    let args = Args(leaf);
    if name == "transfer"
        && args.get("source-host") == args.get("destination-host")
        && args.get("source-path") == args.get("destination-path")
    {
        let mut reply =
            Reply::invalid_field("destination-path", "source and destination must differ");
        reply.next = schema_next(&cmd_path);
        return reply;
    }

    let global = Args(&matches);
    let app = App {
        config: global.get("ssh-config").to_owned(),
        max_output: global.get("max-output").parse().unwrap(),
        timeout: duration(global.get("timeout")).unwrap(),
        canceled,
    };

    if matches.get_flag("dry-run") {
        let selected = command.find_subcommand(name).unwrap();
        let selected = selected.find_subcommand(op).unwrap_or(selected);
        return preview(&app, selected, name, op, &args);
    }

    let timeout_explicit = explicit_global("timeout").then(|| global.get("timeout"));
    let mut reply = match name {
        "host" => hosts::run(&app, op, &args),
        "exec" | "cluster" => execute(&app, name, &args),
        "job" => jobs::run(&app, op, &args),
        "key" => management::key(&app, op, &args),
        "tunnel" => management::tunnel(&app, op, &args, timeout_explicit),
        "upload" | "download" | "transfer" => files::run(&app, name, &args),
        _ => return Reply::invalid("unknown command"),
    };

    if reply.next.is_null()
        && reply
            .error
            .as_ref()
            .is_some_and(|err| err.code == "INVALID_ARGUMENT")
    {
        reply.next = schema_next(&cmd_path);
    }

    if matches!(name, "job" | "exec")
        && let Some(id) = reply.data["job_id"].as_str()
    {
        let mut query = Vec::new();
        for key in ["ssh-config", "timeout", "max-output"] {
            if explicit_global(key) {
                query.push(format!("--{key}={}", global.get(key)));
            }
        }
        let host = args.get("host");
        if name == "exec" {
            let duplicate = reply
                .error
                .as_ref()
                .is_some_and(|err| err.code == "JOB_ALREADY_EXISTS");
            if matches!(reply.status, Status::Running | Status::Unknown) || duplicate {
                query.extend(["job", "status", host, id].map(String::from));
                reply.next = json!({
                    "action": "check_job",
                    "argv": query,
                    "retry_automatically": false
                });
            }
        } else if op == "status" {
            match reply.data["state"].as_str() {
                Some("running") => {
                    query.extend(["job", "status", host, id].map(String::from));
                    reply.next = json!({
                        "action": "check_job",
                        "argv": query,
                        "retry_automatically": false
                    });
                }
                Some("failed") => {
                    query.extend(["job", "output", host, id, "--cursor", "0"].map(String::from));
                    reply.next = json!({
                        "action": "inspect_failure",
                        "argv": query,
                        "retry_automatically": false
                    });
                }
                Some("unknown") => {
                    reply.next = json!({
                        "action": "reconcile",
                        "retry_automatically": false
                    });
                }
                None if reply.status == Status::Unknown => {
                    query.extend(["job", "status", host, id].map(String::from));
                    reply.next = json!({
                        "action": "check_job",
                        "argv": query,
                        "retry_automatically": false
                    });
                }
                _ => {}
            }
        } else if op == "output" {
            if reply.ok() && reply.data["has_more"] == json!(true) {
                query.extend(["job", "output", host, id, "--cursor"].map(String::from));
                query.extend([
                    reply.data["next_cursor"].to_string(),
                    "--limit".to_owned(),
                    args.get("limit").to_owned(),
                ]);
                if args.flag("raw") {
                    query.push("--raw".to_owned());
                }
                reply.next = json!({"action": "read_more", "argv": query});
            } else if reply.status == Status::Unknown {
                query.extend(["job", "status", host, id].map(String::from));
                reply.next = json!({
                    "action": "check_job",
                    "argv": query,
                    "retry_automatically": false
                });
            }
        }
    }
    reply
}

fn execute(app: &App, name: &str, args: &Args) -> Reply {
    let read = |source: &mut dyn Read| {
        let mut data = String::new();
        source.take((8 << 20) + 1).read_to_string(&mut data)?;
        Ok::<_, io::Error>(data)
    };
    let (field, input) = if args.flag("stdin") {
        ("stdin", read(&mut io::stdin().lock()))
    } else if !args.get("script-file").is_empty() {
        (
            "script-file",
            std::fs::File::open(args.get("script-file")).and_then(|mut file| read(&mut file)),
        )
    } else {
        ("command", Ok(args.get("command").to_owned()))
    };
    let mut script = match input {
        Ok(text) if !text.is_empty() && text.len() <= 8 << 20 && !text.contains('\0') => text,
        Ok(_) => {
            return Reply::invalid_field(
                field,
                "expected a nonempty script up to 8 MiB without NUL",
            );
        }
        Err(error) => return Reply::invalid_field(field, error),
    };
    if !args.get("cwd").is_empty() {
        script = format!("cd {} || exit $?\n{script}", quote(args.get("cwd")));
    }
    if name == "cluster" {
        return cluster(app, args, &script);
    }
    if args.flag("detach") {
        let requested_id = (!args.get("job-id").is_empty()).then(|| args.get("job-id"));
        jobs::start(app, args.get("host"), &script, requested_id)
    } else {
        app.script(args.get("host"), &script)
    }
}

fn cluster(app: &App, args: &Args, script: &str) -> Reply {
    let hosts: Vec<_> = args.get("hosts").split(',').collect();
    let parallel: usize = args.get("parallel").parse().unwrap();
    let mut worker = app.clone();
    worker.max_output = worker.max_output.min((8 << 20) / (2 * hosts.len()));
    let cursor = AtomicUsize::new(0);
    let mut results = Vec::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..parallel.min(hosts.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut items = Vec::new();
                    loop {
                        let index = cursor.fetch_add(1, Ordering::Relaxed);
                        let Some(host) = hosts.get(index) else { break };
                        items.push((index, worker.script(host, script)));
                    }
                    items
                })
            })
            .collect();
        for handle in handles {
            results.extend(handle.join().unwrap());
        }
    });
    results.sort_unstable_by_key(|(index, _)| *index);
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut unknown = 0usize;
    for (_, result) in &results {
        if result.ok() {
            succeeded += 1;
        } else if result.status == Status::Unknown {
            unknown += 1;
        } else {
            failed += 1;
        }
    }
    let mut reply = if failed > 0 || unknown > 0 {
        Reply::failure(
            "BATCH_FAILED",
            "inspect individual results; never replay the entire batch",
        )
    } else {
        Reply::success(Value::Null)
    };
    reply.truncated = results.iter().any(|(_, result)| result.truncated);
    let entries: Vec<Value> = results
        .into_iter()
        .map(|(index, result)| json!({"host": hosts[index], "result": result}))
        .collect();
    reply.data = json!({
        "summary": {
            "total": hosts.len(),
            "succeeded": succeeded,
            "failed": failed,
            "unknown": unknown,
        },
        "results": entries,
    });
    reply
}
