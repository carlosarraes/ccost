use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::{ReadCtx, Source, expand_tilde, parse_lines, project_name_from_cwd, walk_jsonl};
use crate::config::Config;
use crate::dedup::{ClaudeKey, Dedup, Insert};
use crate::types::{Agent, TokenCounts, UsageRecord, Warnings};

pub struct Claude {
    pub dirs: Vec<PathBuf>,
}

/// `$CLAUDE_CONFIG_DIR` (comma-separated) or `~/.claude` + `~/.config/claude`,
/// keeping only directories that contain `projects/`. Config paths override both.
pub fn data_dirs(cfg: &Config) -> Vec<PathBuf> {
    let candidates: Vec<PathBuf> = if let Some(paths) = &cfg.sources.paths.claude {
        paths.iter().map(|p| expand_tilde(p)).collect()
    } else if let Ok(env) = std::env::var("CLAUDE_CONFIG_DIR") {
        env.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(expand_tilde)
            .collect()
    } else {
        let home = dirs::home_dir().unwrap_or_default();
        vec![home.join(".claude"), home.join(".config").join("claude")]
    };
    candidates
        .into_iter()
        .map(|p| {
            if p.file_name().is_some_and(|n| n == "projects") {
                p
            } else {
                p.join("projects")
            }
        })
        .filter(|p| p.is_dir())
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    timestamp: Option<String>,
    version: Option<String>,
    session_id: Option<String>,
    request_id: Option<String>,
    cwd: Option<String>,
    #[serde(default)]
    is_sidechain: bool,
    #[serde(rename = "costUSD")]
    cost_usd: Option<f64>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    model: Option<String>,
    usage: Option<Usage>,
}

#[derive(Deserialize, Default)]
struct Usage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_creation: Option<CacheCreation>,
}

#[derive(Deserialize, Default)]
struct CacheCreation {
    #[serde(default)]
    ephemeral_1h_input_tokens: u64,
}

impl Source for Claude {
    fn tool(&self) -> &str {
        "claude"
    }

    fn read(&self, ctx: &mut ReadCtx) -> Vec<UsageRecord> {
        let mut out = Vec::new();
        for dir in &self.dirs {
            for file in walk_jsonl(dir) {
                if ctx.is_stale(&file) {
                    continue;
                }
                let Ok(content) = fs::read_to_string(&file) else {
                    continue;
                };
                read_file(&content, &file, dir, ctx.dedup, ctx.warn, &mut out);
            }
        }
        out
    }
}

fn read_file(
    content: &str,
    file: &Path,
    root: &Path,
    dedup: &mut Dedup,
    warn: &mut Warnings,
    out: &mut Vec<UsageRecord>,
) {
    let fallback_project = file
        .strip_prefix(root)
        .ok()
        .and_then(|rel| rel.components().next())
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".to_string());
    let mut project: Option<String> = None;

    for (_, line) in parse_lines::<Line>(content, r#""usage":{"#, warn) {
        if project.is_none() {
            project = line.cwd.as_deref().and_then(project_name_from_cwd);
        }
        let Some(msg) = line.message else { continue };
        let Some(usage) = msg.usage else { continue };
        if !is_valid(&line.version, &line.session_id, &line.request_id, &msg.id) {
            continue;
        }
        let Some(ts) = line.timestamp.as_deref().and_then(parse_ts) else {
            continue;
        };
        let tokens = TokenCounts {
            input: usage.input_tokens,
            output: usage.output_tokens,
            cache_write: usage.cache_creation_input_tokens,
            cache_read: usage.cache_read_input_tokens,
        };
        let record = UsageRecord {
            agent: Agent::Claude,
            tool: "claude".into(),
            project: project.clone().unwrap_or_else(|| fallback_project.clone()),
            model: msg.model.filter(|m| m != "<synthetic>"),
            timestamp: ts,
            tokens,
            cache_write_1h: usage
                .cache_creation
                .map_or(0, |c| c.ephemeral_1h_input_tokens),
            embedded_cost: line.cost_usd,
        };
        match msg.id.as_deref() {
            None => out.push(record),
            Some(id) => {
                let key = ClaudeKey {
                    message_id: id,
                    request_id: line.request_id.as_deref(),
                    is_sidechain: line.is_sidechain,
                    total_tokens: tokens.total(),
                };
                match dedup.claude_insert(key, out.len()) {
                    Insert::New => out.push(record),
                    Insert::Replace(i) => out[i] = record,
                    Insert::Skip => {}
                }
            }
        }
    }
}

/// Mirrors ccusage `is_valid_usage_entry`: reject empty-string ids and non-semver versions.
fn is_valid(
    version: &Option<String>,
    session: &Option<String>,
    request: &Option<String>,
    msg_id: &Option<String>,
) -> bool {
    if [session, request, msg_id]
        .iter()
        .any(|v| v.as_deref() == Some(""))
    {
        return false;
    }
    version.as_deref().is_none_or(is_semver_prefix)
}

fn is_semver_prefix(v: &str) -> bool {
    let mut parts = v.split('.');
    let num =
        |p: Option<&str>| p.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    num(parts.next())
        && num(parts.next())
        && parts
            .next()
            .is_some_and(|s| s.bytes().next().is_some_and(|b| b.is_ascii_digit()))
}

pub fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(files: &[&str]) -> Vec<UsageRecord> {
        let mut dedup = Dedup::default();
        let mut warn = Warnings::default();
        let mut out = Vec::new();
        for (i, content) in files.iter().enumerate() {
            let file = PathBuf::from(format!("/root/proj-{i}/s.jsonl"));
            read_file(
                content,
                &file,
                Path::new("/root"),
                &mut dedup,
                &mut warn,
                &mut out,
            );
        }
        out
    }

    fn line(msg_id: &str, req: &str, side: bool, input: u64) -> String {
        format!(
            r#"{{"timestamp":"2026-08-24T10:00:00Z","sessionId":"s1","requestId":"{req}","cwd":"/home/u/projs/demo","isSidechain":{side},"version":"2.0.1","message":{{"id":"{msg_id}","model":"claude-opus-5","usage":{{"input_tokens":{input},"output_tokens":5,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}}}}"#
        )
    }

    #[test]
    fn dedups_across_files_and_derives_project_from_cwd() {
        let a = line("m1", "r1", false, 10);
        let b = format!(
            "{}\n{}",
            line("m1", "r1", false, 10),
            line("m2", "r2", false, 20)
        );
        let out = run(&[&a, &b]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].project, "demo");
        assert_eq!(out[1].tokens.input, 20);
    }

    #[test]
    fn sidechain_replay_keeps_parent() {
        let side = line("m1", "r-side", true, 500);
        let parent = line("m1", "r-parent", false, 10);
        let out = run(&[&side, &parent]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].tokens.input, 10);
    }

    #[test]
    fn synthetic_model_counts_tokens_without_model() {
        let l = line("m1", "r1", false, 7).replace("claude-opus-5", "<synthetic>");
        let out = run(&[&l]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].model, None);
        assert_eq!(out[0].tokens.input, 7);
    }

    #[test]
    fn rejects_non_semver_version_and_empty_ids() {
        let bad_version = line("m1", "r1", false, 1).replace("\"2.0.1\"", "\"fixture\"");
        let empty_req = line("m2", "", false, 1);
        assert!(run(&[&bad_version, &empty_req]).is_empty());
        assert!(
            is_semver_prefix("2.0.1") && is_semver_prefix("1.2.3-beta") && !is_semver_prefix("2.0")
        );
    }

    #[test]
    fn reads_one_hour_cache_creation_split() {
        let l = line("m1", "r1", false, 1).replace(
            r#""cache_creation_input_tokens":0"#,
            r#""cache_creation_input_tokens":300,"cache_creation":{"ephemeral_5m_input_tokens":100,"ephemeral_1h_input_tokens":200}"#,
        );
        let out = run(&[&l]);
        assert_eq!(out[0].tokens.cache_write, 300);
        assert_eq!(out[0].cache_write_1h, 200);
    }

    #[test]
    fn skips_lines_without_usage_and_falls_back_to_dir_name() {
        let content = r#"{"type":"user","timestamp":"2026-08-24T10:00:00Z","message":{"role":"user","content":"hi"}}
{"timestamp":"2026-08-24T10:00:00Z","message":{"id":"m9","model":"claude-opus-5","usage":{"input_tokens":1,"output_tokens":1}}}"#;
        let out = run(&[content]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].project, "proj-0");
        assert_eq!(out[0].embedded_cost, None);
    }
}
