use super::{home, storage, words};
use crate::valid_host;
use serde::Serialize;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const MAX_CONFIG: u64 = 4 << 20;

#[derive(Serialize)]
pub(super) struct Entry {
    pub alias: String,
    source: PathBuf,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

#[derive(Default)]
pub(super) struct Inventory {
    pub entries: Vec<Entry>,
    pub has_match: bool,
    pub missing: bool,
    seen: HashSet<PathBuf>,
}

pub(super) fn read(path: &Path) -> io::Result<Inventory> {
    let mut inventory = Inventory::default();
    inventory.walk(path, 0, &home()?)?;
    Ok(inventory)
}

impl Inventory {
    fn walk(&mut self, path: &Path, depth: usize, home: &Path) -> io::Result<()> {
        if depth > 16 {
            return Err(io::Error::other("SSH Include nesting exceeds 16"));
        }
        let path = storage::absolute(path)?;
        if !self.seen.insert(path.clone()) {
            return Ok(());
        }
        if self.seen.len() > 1024 {
            return Err(io::Error::other("too many SSH Include files"));
        }
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if depth == 0 && error.kind() == io::ErrorKind::NotFound => {
                self.missing = true;
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let mut content = String::new();
        file.take(MAX_CONFIG + 1).read_to_string(&mut content)?;
        if content.len() as u64 > MAX_CONFIG {
            return Err(io::Error::other("SSH config too large"));
        }
        let mut labels = Vec::new();
        for line in content.lines() {
            if let Some(values) = line.trim().strip_prefix("# vpsctl-labels:") {
                labels = values.split_whitespace().map(str::to_owned).collect();
                continue;
            }
            let tokens = words(line)
                .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
            let Some((key, values)) = tokens.split_first() else {
                continue;
            };
            match key.to_ascii_lowercase().as_str() {
                "match" => self.has_match = true,
                "host" => {
                    for alias in values {
                        if valid_host(alias) && !alias.contains(['*', '?', '!', '%']) {
                            self.entries.push(Entry {
                                alias: alias.clone(),
                                source: path.clone(),
                                labels: labels.clone(),
                            });
                        }
                    }
                    labels.clear();
                }
                "include" => {
                    for pattern in values {
                        let pattern = include_pattern(pattern, home, &path)?;
                        for file in glob::glob(&pattern).map_err(io::Error::other)? {
                            self.walk(&file.map_err(io::Error::other)?, depth + 1, home)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn include_pattern(pattern: &str, home: &Path, source: &Path) -> io::Result<String> {
    if pattern.contains(['%', '$', '{', '}']) {
        return Err(io::Error::other(format!(
            "unsupported dynamic Include in {}",
            source.display()
        )));
    }
    let path = if let Some(relative) = pattern.strip_prefix("~/") {
        home.join(relative)
    } else if pattern.starts_with('~') {
        return Err(io::Error::other(format!(
            "unsupported user Include in {}",
            source.display()
        )));
    } else {
        home.join(".ssh").join(pattern)
    };
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::other("invalid SSH Include path"))?;
    let mut result = String::new();
    let mut chars = path.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let literal = chars
                    .next()
                    .ok_or_else(|| io::Error::other("invalid SSH Include escape"))?;
                result.push_str(&glob::Pattern::escape(&literal.to_string()));
            }
            '*' => {
                result.push('*');
                while chars.next_if_eq(&'*').is_some() {}
            }
            '[' if chars.next_if_eq(&'^').is_some() => result.push_str("[!"),
            _ => result.push(ch),
        }
    }
    Ok(result)
}
