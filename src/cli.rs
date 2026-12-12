use crate::{App, Reply, Status, files, hosts, jobs, management, quote, valid_host, valid_id};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command, error::ErrorKind};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{self, Read};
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
        .map_err(|_| "expected a nonnegative duration, e.g. 30s or 5m".into())
}

fn valid_alias(value: &str) -> bool {
    valid_host(value) && !value.contains(['@', ':', '%', '[', ']'])
}

fn checked(name: &'static str, required: bool) -> Arg {
    let constraint = match name {
        "host" | "source-host" | "destination-host" => "SSH host alias",
        "hosts" => "1..256 unique comma-separated SSH targets",
        "alias" => "single literal SSH alias",
        "hostname" | "user" => "literal SSH configuration value",
        "jump" => "comma-separated jump hosts",
        "remote-host" => "DNS name or IPv4",
        "id" | "backup" => "32 lowercase hexadecimal characters",
        "remote" | "source-path" | "destination-path" => "absolute non-root remote path",
        "cwd" => "absolute remote directory",
        "port" | "local-port" | "remote-port" => "1..65535",
        "parallel" => "1..64 workers",
        "cursor" => "nonnegative byte offset",
        "limit" => "1..1048576 bytes",
        "max-output" => "1..67108864 bytes per stream",
        "timeout" => "local wait duration; 0 (unlimited), 30s, 5m",
        "command" => "one POSIX sh script, up to 8 MiB",
        "query" => "alias or label substring",
        _ => "local path",
    };
    Arg::new(name)
        .required(required)
        .help(constraint)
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
                    "id" | "backup" => valid_id(value),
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
                Err(constraint)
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
        .arg(option("ssh-config", false))
        .arg(option("timeout", false).default_value("0"))
        .arg(option("max-output", false).default_value("1048576"))
        .arg(flag(
            "dry-run",
            "validate arguments only; no files, stdin or connections",
        ))
        .arg(flag("version", "report the installed CLI version"))
        .subcommand(Command::new("version"))
        .subcommands(
            ["schema", "help"].map(|name| Command::new(name).arg(Arg::new("path").num_args(1..=2))),
        )
        .subcommand(operation("list", "read_local", &[]))
        .subcommand(operation("find", "read_local", &["query"]))
        .subcommand(
            Command::new("host")
                .subcommand_required(true)
                .subcommand(operation("list", "read_local", &[]))
                .subcommand(operation("find", "read_local", &["query"]))
                .subcommand(operation("show", "resolve_local_config", &["host"]))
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
                .arg(flag("detach", "persist script and log on host")),
        )
        .subcommand(
            scripted(operation("cluster", "execute_remote_batch", &[]))
                .arg(option("hosts", true))
                .arg(option("parallel", false).default_value("4")),
        )
        .subcommand(
            Command::new("job")
                .subcommand_required(true)
                .subcommand(operation("status", "query_remote_job", &["host", "id"]))
                .subcommand(
                    operation("output", "read_remote_log", &["host", "id"])
                        .arg(option("cursor", false).default_value("0"))
                        .arg(option("limit", false).default_value("65536")),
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

fn arguments(command: &Command) -> Vec<Value> {
    command
        .get_arguments()
        .filter(|arg| arg.get_id() != "help")
        .map(|arg| {
            let kind = if arg.is_positional() {
                "positional"
            } else if arg.get_action().takes_values() {
                "option"
            } else {
                "flag"
            };
            let mut entry = json!({
                "name": arg.get_id().as_str(), "required": arg.is_required_set(),
                "kind": kind, "description": arg.get_help().map(ToString::to_string)
            });
            if let Some(default) = arg.get_default_values().first() {
                entry["default"] = json!(default.to_string_lossy());
            }
            entry
        })
        .collect()
}

fn describe(command: &Command, path: &[&str]) -> Reply {
    let mut selected = command;
    for part in path {
        let Some(subcommand) = selected.find_subcommand(part) else {
            return Reply::invalid("unknown command path; use vpsctl schema");
        };
        selected = subcommand;
    }
    let mut data =
        json!({"command":path.join(" "), "effect":selected.get_about().map(ToString::to_string)});
    let children: Vec<_> = selected.get_subcommands().map(Command::get_name).collect();
    if !children.is_empty() {
        data["commands"] = json!(children);
    }
    data["global_before_command"] = json!(arguments(command));
    if !path.is_empty() {
        data["arguments"] = json!(arguments(selected));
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
    if path.is_empty() {
        data["usage"] = json!("vpsctl [OPTIONS] COMMAND ...; vpsctl schema [COMMAND [ACTION]]");
        data["policy"] = json!(
            "JSON only. Verify host keys first. Running is not completion. Never replay uncertain writes; inspect next.action."
        );
    }
    Reply::success(data)
}

fn preview(selected: &Command, name: &str, args: &Args) -> Reply {
    let mut parameters = json!({});
    for arg in selected.get_arguments() {
        let key = arg.get_id().as_str();
        if key == "help" {
            continue;
        }
        if !arg.get_action().takes_values() {
            parameters[key] = json!(args.flag(key));
        } else if !args.get(key).is_empty() {
            parameters[key] = if key == "command" {
                json!({"bytes":args.get(key).len()})
            } else {
                json!(args.get(key))
            };
        }
    }
    Reply::success(
        json!({"dry_run":true,"executed":false,"validated":"arguments_only", "command":name,
        "effect":selected.get_about().map(ToString::to_string),"parameters":parameters}),
    )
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
                if path.is_empty() && matches!(word, "--ssh-config" | "--max-output" | "--timeout")
                {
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
            let reason = match error.kind() {
                ErrorKind::ArgumentConflict => "conflicting or duplicate arguments",
                ErrorKind::MissingRequiredArgument => "required argument missing",
                ErrorKind::MissingSubcommand | ErrorKind::InvalidSubcommand => {
                    "missing or invalid subcommand"
                }
                ErrorKind::UnknownArgument => "unknown argument or misplaced global option",
                _ => "invalid argument value or count",
            };
            let mut reply = Reply::invalid(reason);
            path.insert(0, "schema");
            reply.next = json!({"action":"check_schema","argv":path,"retry_automatically":false});
            return reply;
        }
    };
    if matches.get_flag("version") || matches.subcommand_name() == Some("version") {
        return Reply::success(
            json!({"version":option_env!("VPSCTL_RELEASE").unwrap_or(env!("CARGO_PKG_VERSION"))}),
        );
    }
    let Some((name, branch)) = matches.subcommand() else {
        return describe(&command, &[]);
    };
    if matches!(name, "schema" | "help") {
        let path: Vec<_> = branch
            .get_many::<String>("path")
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        return describe(&command, &path);
    }
    let (op, leaf) = branch.subcommand().unwrap_or((name, branch));
    let args = Args(leaf);
    if name == "transfer"
        && args.get("source-host") == args.get("destination-host")
        && args.get("source-path") == args.get("destination-path")
    {
        return Reply::invalid("source and destination must differ");
    }
    let global = Args(&matches);
    if matches.get_flag("dry-run") {
        let selected = command.find_subcommand(name).unwrap();
        let selected = selected.find_subcommand(op).unwrap_or(selected);
        let path = if name == op {
            name.to_owned()
        } else {
            format!("{name} {op}")
        };
        let mut reply = preview(selected, &path, &args);
        reply.data["ssh_config"] = json!(global.get("ssh-config"));
        return reply;
    }
    let app = App {
        config: global.get("ssh-config").to_owned(),
        max_output: global.get("max-output").parse().unwrap(),
        timeout: duration(global.get("timeout")).unwrap(),
        canceled,
    };
    let mut reply = match name {
        "host" | "list" | "find" => hosts::run(&app, op, &args),
        "exec" | "cluster" => execute(&app, name, &args),
        "job" => jobs::run(&app, op, &args),
        "key" => management::key(&app, op, &args),
        "tunnel" => management::tunnel(&app, op, &args),
        "upload" | "download" | "transfer" => files::run(&app, name, &args),
        _ => return Reply::invalid("unknown command"),
    };
    if matches!(name, "job" | "exec")
        && let Some(id) = reply.data["job_id"].as_str()
    {
        let mut query = Vec::new();
        for key in ["ssh-config", "timeout", "max-output"] {
            if matches.value_source(key) == Some(clap::parser::ValueSource::CommandLine) {
                query.push(format!("--{key}={}", global.get(key)));
            }
        }
        let host = args.get("host");
        if matches!(reply.status, Status::Running | Status::Unknown) {
            query.extend(["job", "status", host, id].map(String::from));
            reply.next = json!({"action":"check_job","argv":query,"retry_automatically":false});
        } else if op == "output" && reply.ok() && reply.truncated {
            query.extend(["job", "output", host, id, "--cursor"].map(String::from));
            query.extend([
                reply.data["next_cursor"].to_string(),
                "--limit".to_owned(),
                args.get("limit").to_owned(),
            ]);
            reply.next = json!({"action":"read_more","argv":query});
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
    let input = if args.flag("stdin") {
        read(&mut io::stdin().lock())
    } else if !args.get("script-file").is_empty() {
        std::fs::File::open(args.get("script-file")).and_then(|mut file| read(&mut file))
    } else {
        Ok(args.get("command").to_owned())
    };
    let mut script = match input {
        Ok(text) if !text.is_empty() && text.len() <= 8 << 20 && !text.contains('\0') => text,
        Ok(_) => return Reply::invalid("expected a nonempty script up to 8 MiB without NUL"),
        Err(error) => return Reply::invalid(error),
    };
    if name == "cluster" {
        return cluster(app, args, &script);
    }
    if !args.get("cwd").is_empty() {
        script = format!("cd {} || exit $?\n{script}", quote(args.get("cwd")));
    }
    if args.flag("detach") {
        jobs::start(app, args.get("host"), &script)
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
    let mut reply = Reply::success(Value::Null);
    if results.iter().any(|(_, result)| !result.ok()) {
        reply = Reply::failure(
            "BATCH_FAILED",
            "inspect individual results; never replay the entire batch",
        );
    }
    reply.truncated = results.iter().any(|(_, result)| result.truncated);
    reply.data = Value::Array(
        results
            .into_iter()
            .map(|(index, result)| json!({"host":hosts[index],"result":result}))
            .collect(),
    );
    reply
}
