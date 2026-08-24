pub mod claude;
pub mod codex;
pub mod pi;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::de::DeserializeOwned;

use crate::config::Config;
use crate::dedup::Dedup;
use crate::types::{UsageRecord, Warnings};

pub struct ReadCtx<'a> {
    pub dedup: &'a mut Dedup,
    pub warn: &'a mut Warnings,
    /// Files last modified before this instant cannot hold records inside the requested
    /// range (logs are append-only), so readers skip them.
    pub min_mtime: Option<SystemTime>,
}

impl ReadCtx<'_> {
    pub fn is_stale(&self, path: &Path) -> bool {
        match self.min_mtime {
            Some(min) => fs::metadata(path)
                .and_then(|m| m.modified())
                .is_ok_and(|m| m < min),
            None => false,
        }
    }
}

pub trait Source {
    fn tool(&self) -> &str;
    fn read(&self, ctx: &mut ReadCtx) -> Vec<UsageRecord>;
}

/// Sources whose data directory exists; missing ones are skipped (noted in verbose mode).
pub fn discover_sources(cfg: &Config, warn: &mut Warnings) -> Vec<Box<dyn Source>> {
    let mut out: Vec<Box<dyn Source>> = Vec::new();
    if cfg.sources.claude {
        let dirs = claude::data_dirs(cfg);
        if dirs.is_empty() {
            warn.note("claude: no data directory found");
        } else {
            out.push(Box::new(claude::Claude { dirs }));
        }
    }
    if cfg.sources.codex {
        match codex::home_dir(cfg) {
            Some(home) => out.push(Box::new(codex::Codex { home })),
            None => warn.note("codex: no sessions directory found"),
        }
    }
    for store in pi::stores(cfg) {
        out.push(Box::new(store));
    }
    out
}

pub fn expand_tilde(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(p)),
        None => PathBuf::from(p),
    }
}

/// All `*.jsonl` files under `dir`, recursively, in deterministic (sorted) order.
pub fn walk_jsonl(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Project name from a working directory: last path component, except that
/// `<anything>/.config/<name>` yields `<name>`.
pub fn project_name_from_cwd(cwd: &str) -> Option<String> {
    let path = Path::new(cwd.trim_end_matches('/'));
    let name = path.file_name()?.to_str()?;
    if name.is_empty() {
        return None;
    }
    Some(name.to_string())
}

/// Parse JSONL lines into `T`. Lines lacking `needle` are skipped before JSON parsing
/// (cheap prefilter); lines that fail to parse are counted in `warn.skipped_lines`.
pub fn parse_lines<T: DeserializeOwned>(
    content: &str,
    needle: &str,
    warn: &mut Warnings,
) -> Vec<(usize, T)> {
    parse_lines_if(content, |line| line.contains(needle), warn)
}

pub fn parse_lines_if<T: DeserializeOwned>(
    content: &str,
    keep: impl Fn(&str) -> bool,
    warn: &mut Warnings,
) -> Vec<(usize, T)> {
    content
        .lines()
        .enumerate()
        .filter(|(_, line)| keep(line))
        .filter_map(|(i, line)| match serde_json::from_str::<T>(line) {
            Ok(v) => Some((i + 1, v)),
            Err(_) => {
                warn.skipped_lines += 1;
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_name_rules() {
        assert_eq!(
            project_name_from_cwd("/home/u/projs/ccost").as_deref(),
            Some("ccost")
        );
        assert_eq!(
            project_name_from_cwd("/home/u/projs/ccost/").as_deref(),
            Some("ccost")
        );
        assert_eq!(
            project_name_from_cwd("/home/u/.config/nvim").as_deref(),
            Some("nvim")
        );
        assert_eq!(project_name_from_cwd("/"), None);
    }
}
