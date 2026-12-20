mod edit;
mod scan;
mod storage;

pub use storage::{Lock, atomic_file, lock, regular_or_missing, safe_dir};

use crate::{App, Args, Reply};
use serde_json::json;
use std::env;
use std::io;
use std::path::{Path, PathBuf};

fn home() -> io::Result<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("$HOME is not defined"))
}

fn config_path(app: &App) -> io::Result<PathBuf> {
    if app.config.is_empty() {
        Ok(home()?.join(".ssh/config"))
    } else {
        storage::absolute(Path::new(&app.config))
    }
}

fn config_error(error: io::Error) -> Reply {
    Reply::failure("CONFIG_ERROR", error)
}

pub fn run(app: &App, op: &str, args: &Args) -> Reply {
    match op {
        "list" | "find" => {
            let mut inventory = match config_path(app).and_then(|path| scan::read(&path)) {
                Ok(inventory) => inventory,
                Err(error) => return config_error(error),
            };
            if op == "find" {
                let query = args.get("query").to_lowercase();
                inventory.entries.retain(|entry| {
                    format!("{} {}", entry.alias, entry.labels.join(" "))
                        .to_lowercase()
                        .contains(&query)
                });
            }
            Reply::success(json!(inventory.entries))
        }
        "show" => resolved(app, args.get("host"), args.flag("raw")),
        "add" | "update" | "delete" => config_path(app)
            .and_then(|path| edit::apply(&path, op, args))
            .unwrap_or_else(config_error),
        _ => Reply::failure("INVALID_ARGUMENT", "unknown host operation"),
    }
}

pub fn resolved_config_path(app: &App) -> io::Result<PathBuf> {
    config_path(app)
}

pub fn alias_defined(app: &App, host: &str) -> Result<bool, String> {
    let path = config_path(app).map_err(|err| err.to_string())?;
    let inventory = scan::read(&path).map_err(|err| err.to_string())?;
    Ok(inventory
        .entries
        .iter()
        .any(|entry| entry.alias.eq_ignore_ascii_case(host)))
}

pub fn has_match_stanza(app: &App) -> Result<bool, String> {
    let path = config_path(app).map_err(|err| err.to_string())?;
    let inventory = scan::read(&path).map_err(|err| err.to_string())?;
    Ok(inventory.has_match)
}

pub fn preflight_edit(app: &App, op: &str, args: &Args) -> serde_json::Value {
    match config_path(app) {
        Ok(path) => edit::preflight(&path, op, args),
        Err(error) => json!({
            "checks": {"editable": false},
            "issues": [{"code": "CONFIG_ERROR", "field": "ssh-config", "message": error.to_string()}],
        }),
    }
}

fn parse_resolved_fields(stdout: &str) -> serde_json::Value {
    let mut hostname = None;
    let mut user = None;
    let mut port = None;
    let mut proxyjump = None;
    let mut identitiesonly = None;
    let mut forwardagent = None;
    let mut identityfiles: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let value = value.trim();
        match key.to_ascii_lowercase().as_str() {
            "hostname" if hostname.is_none() => hostname = Some(value.to_owned()),
            "user" if user.is_none() => user = Some(value.to_owned()),
            "port" if port.is_none() => port = value.parse::<u16>().ok(),
            "proxyjump" if proxyjump.is_none() => proxyjump = Some(value.to_owned()),
            "identitiesonly" if identitiesonly.is_none() => identitiesonly = Some(value.to_owned()),
            "forwardagent" if forwardagent.is_none() => forwardagent = Some(value.to_owned()),
            "identityfile" => identityfiles.push(value.to_owned()),
            _ => {}
        }
    }
    let mut resolved = serde_json::Map::new();
    if let Some(value) = hostname {
        resolved.insert("hostname".into(), json!(value));
    }
    if let Some(value) = user {
        resolved.insert("user".into(), json!(value));
    }
    if let Some(value) = port {
        resolved.insert("port".into(), json!(value));
    }
    if let Some(value) = proxyjump {
        resolved.insert("proxyjump".into(), json!(value));
    }
    if let Some(value) = identitiesonly {
        resolved.insert("identitiesonly".into(), json!(value));
    }
    if let Some(value) = forwardagent {
        resolved.insert("forwardagent".into(), json!(value));
    }
    if !identityfiles.is_empty() {
        resolved.insert("identityfile".into(), json!(identityfiles));
    }
    serde_json::Value::Object(resolved)
}

pub fn resolved(app: &App, host: &str, raw: bool) -> Reply {
    let path = match config_path(app) {
        Ok(path) => path,
        Err(error) => return config_error(error),
    };
    let inventory = match scan::read(&path) {
        Ok(inventory) => inventory,
        Err(error) => return config_error(error),
    };
    if inventory.has_match {
        return Reply::failure(
            "UNSAFE_CONFIG",
            "show and key verify refuse Match stanzas; ssh -G may execute Match exec",
        );
    }
    let defined_in_config = inventory
        .entries
        .iter()
        .any(|entry| entry.alias.eq_ignore_ascii_case(host));
    let config = if inventory.missing && app.config.is_empty() {
        "/dev/null".to_owned()
    } else {
        path.to_string_lossy().into_owned()
    };
    let mut options = app.clone();
    options.config.clear();
    let mut args = vec!["-G".into(), "-F".into(), config.clone()];
    args.extend(options.ssh_options());
    args.push(host.into());
    let mut reply = app.local("ssh", &args);
    if reply.ok() {
        let fields = parse_resolved_fields(&reply.stdout);
        reply.data = json!({
            "host": host,
            "defined_in_config": defined_in_config,
            "ssh_config": config,
            "resolved": fields,
        });
        if !raw {
            reply.stdout.clear();
        }
    }
    reply
}

pub fn simple_value(value: &str) -> bool {
    !value.is_empty() && !value.contains(['\r', '\n', '\0', '"', '\\', '#', '%', '$'])
}

fn words(line: &str) -> Result<Vec<String>, &'static str> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(next) = chars.next_if(|next| {
                matches!(next, '\\' | '"' | '\'') || (quote.is_none() && *next == ' ')
            })
        {
            word.push(next);
            started = true;
        } else if let Some(delimiter) = quote {
            if ch == delimiter {
                quote = None;
            } else {
                word.push(ch);
            }
        } else if matches!(ch, '"' | '\'') {
            quote = Some(ch);
            started = true;
        } else if ch == '#' && !started {
            break;
        } else if matches!(ch, ' ' | '\t' | '\r' | '\n')
            || (ch == '=' && (words.is_empty() || (words.len() == 1 && !started)))
        {
            if started {
                words.push(std::mem::take(&mut word));
                started = false;
            }
        } else {
            word.push(ch);
            started = true;
        }
    }
    if quote.is_some() {
        return Err("unsupported unterminated SSH config quoting");
    }
    if started {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::words;

    #[test]
    fn comment_boundaries_and_quoted_values() {
        assert!(words("  # comment").unwrap().is_empty());
        for line in [
            "Include /tmp/include#fragment # comment",
            "Include \"/tmp/include#fragment\"",
        ] {
            assert_eq!(words(line).unwrap(), ["Include", "/tmp/include#fragment"]);
        }
        assert_eq!(
            words("IdentityFile \"\"#fragment").unwrap(),
            ["IdentityFile", "#fragment"]
        );
        assert_eq!(
            words("Include /tmp/one /tmp/two#fragment # comment").unwrap(),
            ["Include", "/tmp/one", "/tmp/two#fragment"]
        );
        for line in ["HostName=x", "HostName = x", "HostName \"x\" # comment"] {
            assert_eq!(words(line).unwrap(), ["HostName", "x"]);
        }
    }
}
