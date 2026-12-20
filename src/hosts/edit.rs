use super::{Lock, atomic_file, lock, regular_or_missing, safe_dir, simple_value, words};
use crate::{Args, Reply, token, valid_host};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

const FIELDS: [(&str, &str); 5] = [
    ("hostname", "hostname"),
    ("user", "user"),
    ("identity", "identityfile"),
    ("port", "port"),
    ("jump", "proxyjump"),
];

type Fields = HashMap<String, String>;

fn requested_fields(args: &Args) -> Option<Fields> {
    let mut fields = Fields::new();
    for (option, key) in FIELDS {
        let value = args.get(option);
        if value.is_empty() {
            continue;
        }
        if !simple_value(value) {
            return None;
        }
        let value = match option {
            "hostname" | "user" if !valid_host(value) || value.contains('@') => return None,
            "jump" if !value.split(',').all(valid_host) => return None,
            "port" => value.parse::<u16>().ok()?.to_string(),
            _ => value.to_owned(),
        };
        fields.insert(key.into(), value);
    }
    Some(fields)
}

#[derive(Default)]
struct Layout {
    insert: usize,
    target: Option<std::ops::Range<usize>>,
    label_ranges: Vec<std::ops::Range<usize>>,
    comments: String,
    fields: Fields,
}

fn inspect(text: &str, alias: &str, adding: bool) -> Result<Layout, String> {
    let mut layout = Layout::default();
    let mut offset = 0;
    let mut global = true;
    let mut active = false;
    let mut pending_labels: Vec<std::ops::Range<usize>> = Vec::new();
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if !active && line.trim().starts_with("# vpsctl-labels:") {
            pending_labels.push(start..offset);
            continue;
        }
        let tokens = words(line)?;
        let Some((key, values)) = tokens.split_first() else {
            if active {
                layout.comments.push_str(line);
            }
            continue;
        };
        let directive = key.to_ascii_lowercase();
        match directive.as_str() {
            "include" | "match" => {
                return Err("editing configs containing Include or Match is not supported; edit them manually".into());
            }
            "host" => {
                global = false;
                if active && let Some(range) = &mut layout.target {
                    range.end = start;
                }
                active = values.iter().any(|name| name.eq_ignore_ascii_case(alias));
                if active {
                    if values.len() != 1 {
                        return Err("target alias shares a Host block".into());
                    }
                    if layout.target.is_some() {
                        return Err("duplicate Host blocks".into());
                    }
                    layout.target = Some(start..text.len());
                    layout.label_ranges = std::mem::take(&mut pending_labels);
                } else {
                    pending_labels.clear();
                }
            }
            _ if global => layout.insert = offset,
            _ if active => {
                if !FIELDS.iter().any(|(_, name)| *name == directive) {
                    return Err(format!("target block contains unsupported directive {key}"));
                }
                if !adding {
                    if values.len() != 1
                        || !simple_value(&values[0])
                        || line.contains('#')
                        || layout.fields.contains_key(&directive)
                    {
                        return Err("ambiguous target directive".into());
                    }
                    layout.fields.insert(directive, values[0].clone());
                }
            }
            _ => {}
        }
    }
    Ok(layout)
}

fn strip_ranges(prefix: &str, ranges: &[std::ops::Range<usize>]) -> String {
    if ranges.is_empty() {
        return prefix.to_owned();
    }
    let mut out = String::with_capacity(prefix.len());
    let mut cursor = 0;
    for range in ranges {
        if range.start >= cursor && range.end <= prefix.len() {
            out.push_str(&prefix[cursor..range.start]);
            cursor = range.end;
        }
    }
    out.push_str(&prefix[cursor..]);
    out
}

pub(super) fn preflight(path: &Path, op: &str, args: &Args) -> serde_json::Value {
    let alias = args.get("alias");
    let lock_path = path.with_added_extension("vpsctl-lock");
    let locked = lock_path.exists();
    let mut issues = Vec::new();
    let mut push = |code: &str, field: Option<&str>, message: String| {
        let mut entry = json!({"code": code, "message": message});
        if let Some(field) = field {
            entry["field"] = json!(field);
        }
        issues.push(entry);
    };
    if locked {
        push(
            "LOCKED",
            Some("ssh-config"),
            format!("lock file exists: {}", lock_path.display()),
        );
    }
    if let Err(error) = regular_or_missing(path) {
        push("CONFIG_ERROR", Some("ssh-config"), error.to_string());
    }
    let (exists, original) = match fs::read_to_string(path) {
        Ok(text) => (true, text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (false, String::new()),
        Err(error) => {
            push("CONFIG_ERROR", Some("ssh-config"), error.to_string());
            (false, String::new())
        }
    };
    let mut alias_exists = false;
    let mut editable = true;
    match inspect(&original, alias, op == "add") {
        Ok(layout) => {
            alias_exists = layout.target.is_some();
            if op == "add" && alias_exists {
                push(
                    "ALREADY_EXISTS",
                    Some("alias"),
                    "alias already exists".into(),
                );
            } else if op != "add" && !alias_exists {
                push(
                    "NOT_FOUND",
                    Some("alias"),
                    "alias not found in writable config".into(),
                );
            }
        }
        Err(error) => {
            editable = false;
            push("UNSAFE_CONFIG", Some("ssh-config"), error);
        }
    }
    json!({
        "checks": {
            "config": path,
            "config_exists": exists,
            "alias_exists": alias_exists,
            "editable": editable,
            "locked": locked,
        },
        "issues": issues,
    })
}

pub(super) fn apply(path: &Path, op: &str, args: &Args) -> io::Result<Reply> {
    let alias = args.get("alias");
    let Some(fields) = requested_fields(args) else {
        return Ok(Reply::failure(
            "INVALID_ARGUMENT",
            "invalid SSH field value",
        ));
    };
    if op == "delete" && !fields.is_empty() {
        return Ok(Reply::failure(
            "INVALID_ARGUMENT",
            "host delete accepts only --alias",
        ));
    }
    safe_dir(
        path.parent()
            .ok_or_else(|| io::Error::other("missing config directory"))?,
    )?;
    let _guard: Lock = match lock(&path.with_added_extension("vpsctl-lock")) {
        Ok(guard) => guard,
        Err(error) => return Ok(Reply::failure("LOCKED", error)),
    };
    regular_or_missing(path)?;
    let original = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut layout = match inspect(&original, alias, op == "add") {
        Ok(layout) => layout,
        Err(error) => return Ok(Reply::failure("UNSAFE_CONFIG", error)),
    };
    let range = match (op, layout.target) {
        ("add", Some(_)) => return Ok(Reply::failure("ALREADY_EXISTS", "alias already exists")),
        ("add", None) => layout.insert..layout.insert,
        (_, None) => {
            return Ok(Reply::failure(
                "NOT_FOUND",
                "alias not found in writable config",
            ));
        }
        (_, Some(range)) => range,
    };
    let mut result = if op == "delete" {
        strip_ranges(&original[..range.start], &layout.label_ranges)
    } else {
        original[..range.start].to_owned()
    };
    if op != "delete" {
        if !result.is_empty() && !result.ends_with('\n') {
            result.push('\n');
        }
        result.push_str(&format!("Host {alias}\n"));
        layout.fields.extend(fields);
        for (_, key) in FIELDS {
            if let Some(value) = layout.fields.get(key) {
                result.push_str(&format!("    {key} \"{value}\"\n"));
            }
        }
        if op == "add" {
            result.push('\n');
        }
    }
    result.push_str(&layout.comments);
    result.push_str(&original[range.end..]);
    let backup = path.with_added_extension(format!("vpsctl-backup-{}", token()?));
    atomic_file(&backup, original.as_bytes())?;
    atomic_file(path, result.as_bytes())?;
    Ok(Reply::success(
        json!({"alias":alias, "config":path, "backup":backup, "action":op}),
    ))
}
