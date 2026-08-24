use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{ReadCtx, Source, expand_tilde, parse_lines_if, project_name_from_cwd, walk_jsonl};
use crate::config::Config;
use crate::dedup::Dedup;
use crate::sources::claude::parse_ts;
use crate::types::{Agent, TokenCounts, UsageRecord, Warnings};

/// A Pi-format session store. The default store is named `pi`; extra stores (e.g. `omp`)
/// come from `[sources.stores]` and are labelled by their name.
pub struct PiStore {
    pub name: String,
    pub dir: PathBuf,
}

/// Default store (config path, `$PI_AGENT_DIR`, or `~/.pi/agent/sessions`) plus configured
/// named stores whose directory exists.
pub fn stores(cfg: &Config) -> Vec<PiStore> {
    let mut out = Vec::new();
    if cfg.sources.pi {
        let dir = cfg
            .sources
            .paths
            .pi
            .as_deref()
            .map(expand_tilde)
            .or_else(|| std::env::var("PI_AGENT_DIR").ok().map(PathBuf::from))
            .or_else(|| dirs::home_dir().map(|h| h.join(".pi").join("agent").join("sessions")));
        if let Some(dir) = dir.filter(|d| d.is_dir()) {
            out.push(PiStore {
                name: "pi".into(),
                dir,
            });
        }
    }
    let mut named: Vec<_> = cfg.sources.stores.iter().collect();
    named.sort();
    for (name, path) in named {
        let dir = expand_tilde(path);
        if dir.is_dir() {
            out.push(PiStore {
                name: name.clone(),
                dir,
            });
        }
    }
    out
}

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    cwd: Option<String>,
    timestamp: Option<String>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    role: Option<String>,
    model: Option<String>,
    usage: Option<Usage>,
}

#[derive(Deserialize, Default)]
struct Usage {
    #[serde(default)]
    input: f64,
    #[serde(default)]
    output: f64,
    #[serde(default, rename = "cacheRead")]
    cache_read: f64,
    #[serde(default, rename = "cacheWrite")]
    cache_write: f64,
    #[serde(default, rename = "totalTokens")]
    total_tokens: f64,
    #[serde(default)]
    cost: serde_json::Value,
}

impl Source for PiStore {
    fn tool(&self) -> &str {
        &self.name
    }

    fn read(&self, ctx: &mut ReadCtx) -> Vec<UsageRecord> {
        let mut out = Vec::new();
        for file in walk_jsonl(&self.dir) {
            if ctx.is_stale(&file) {
                continue;
            }
            let Ok(content) = fs::read_to_string(&file) else {
                continue;
            };
            read_file(
                &content, &file, &self.dir, &self.name, ctx.dedup, ctx.warn, &mut out,
            );
        }
        out
    }
}

fn read_file(
    content: &str,
    file: &Path,
    root: &Path,
    store: &str,
    dedup: &mut Dedup,
    warn: &mut Warnings,
    out: &mut Vec<UsageRecord>,
) {
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown");
    let mut session_id = stem.split_once('_').map_or(stem, |(_, id)| id).to_string();
    let mut project = file
        .strip_prefix(root)
        .ok()
        .and_then(|rel| rel.components().next())
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".into());

    for (_, line) in parse_lines_if::<Line>(content, is_relevant, warn) {
        match line.kind.as_deref() {
            Some("session") => {
                if let Some(id) = line.id {
                    session_id = id;
                }
                if let Some(name) = line.cwd.as_deref().and_then(project_name_from_cwd) {
                    project = name;
                }
            }
            // Subagent worker transcripts carry `recordType` instead of `type`; treat a
            // missing `type` as a message, like ccusage.
            Some("message") | None => {
                let Some(msg) = line.message else { continue };
                if msg.role.as_deref() != Some("assistant") {
                    continue;
                }
                let Some(u) = msg.usage else { continue };
                let mut tokens = TokenCounts {
                    input: u.input as u64,
                    output: u.output as u64,
                    cache_write: u.cache_write as u64,
                    cache_read: u.cache_read as u64,
                };
                if tokens.total() == 0 {
                    if u.total_tokens <= 0.0 {
                        continue;
                    }
                    tokens.input = u.total_tokens as u64;
                }
                let Some(ts_text) = line.timestamp else {
                    continue;
                };
                let Some(ts) = parse_ts(&ts_text) else {
                    continue;
                };
                let embedded_cost = u.cost.get("total").and_then(serde_json::Value::as_f64);
                let model = msg.model.filter(|m| !m.is_empty());
                let key = format!(
                    "{store}:{project}:{session_id}:{ts_text}:{}:{}:{}:{}:{}:{}",
                    model.as_deref().unwrap_or(""),
                    tokens.input,
                    tokens.output,
                    tokens.cache_write,
                    tokens.cache_read,
                    embedded_cost.unwrap_or(0.0)
                );
                if !dedup.insert(key) {
                    continue;
                }
                out.push(UsageRecord {
                    agent: Agent::Pi,
                    tool: store.to_string(),
                    project: project.clone(),
                    model,
                    timestamp: ts,
                    tokens,
                    cache_write_1h: 0,
                    embedded_cost,
                });
            }
            _ => {}
        }
    }
}

fn is_relevant(line: &str) -> bool {
    line.contains("\"type\":\"session\"")
        || (line.contains("\"usage\"") && line.contains("\"assistant\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(files: &[(&str, &str)], store: &str) -> Vec<UsageRecord> {
        let mut dedup = Dedup::default();
        let mut warn = Warnings::default();
        let mut out = Vec::new();
        for (name, content) in files {
            let file = PathBuf::from(format!("/store/--home-u-projs-x--/{name}"));
            read_file(
                content,
                &file,
                Path::new("/store"),
                store,
                &mut dedup,
                &mut warn,
                &mut out,
            );
        }
        out
    }

    const SESSION: &str = r#"{"type":"session","version":3,"id":"01a0","timestamp":"2026-08-24T12:54:55.087Z","cwd":"/home/u/projs/cactory"}"#;
    const TITLE: &str = r#"{"type":"title","v":1,"title":""}"#;
    fn msg(ts: &str, input: u64, cost: f64) -> String {
        format!(
            r#"{{"type":"message","id":"d2","timestamp":"{ts}","message":{{"role":"assistant","provider":"anthropic","model":"claude-sonnet-5","usage":{{"input":{input},"output":19,"cacheRead":128,"cacheWrite":0,"reasoning":0,"totalTokens":{},"cost":{{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":{cost}}}}}}}}}"#,
            input + 147
        )
    }

    #[test]
    fn reads_usage_after_a_title_line_and_takes_embedded_cost() {
        let content = [TITLE, SESSION, &msg("2026-08-24T12:55:00Z", 23543, 0.0199)].join("\n");
        let out = run(&[("2026-08-24T12-54-55-087Z_01a0.jsonl", &content)], "omp");
        assert_eq!(out.len(), 1);
        let r = &out[0];
        assert_eq!(r.tool, "omp");
        assert_eq!(r.project, "cactory");
        assert_eq!(r.model.as_deref(), Some("claude-sonnet-5"));
        assert_eq!(
            r.tokens,
            TokenCounts {
                input: 23543,
                output: 19,
                cache_write: 0,
                cache_read: 128
            }
        );
        assert_eq!(r.embedded_cost, Some(0.0199));
    }

    #[test]
    fn forked_session_replays_are_deduped() {
        let line = msg("2026-08-24T12:55:00Z", 100, 0.1);
        let parent = [SESSION, &line].join("\n");
        let fork = [r#"{"type":"session","version":3,"id":"01b0","cwd":"/home/u/projs/cactory","parentSession":"x"}"#, &line, &msg("2026-08-24T12:56:00Z", 5, 0.01)].join("\n");
        let out = run(&[("a_01a0.jsonl", &parent), ("b_01b0.jsonl", &fork)], "pi");
        assert_eq!(
            out.len(),
            3,
            "ccusage parity: keys include the session id, so forks are not collapsed across files"
        );
        let same_file_dup = [SESSION, &line, &line].join("\n");
        assert_eq!(run(&[("a_01a0.jsonl", &same_file_dup)], "pi").len(), 1);
    }

    #[test]
    fn total_tokens_fallback_and_non_object_cost() {
        let content = [SESSION, r#"{"type":"message","timestamp":"2026-08-24T12:55:00Z","message":{"role":"assistant","model":"gpt-5","usage":{"totalTokens":333,"cost":0}}}"#, r#"{"type":"message","timestamp":"2026-08-24T12:55:01Z","message":{"role":"user","usage":{"input":9}}}"#].join("\n");
        let out = run(&[("a_s.jsonl", &content)], "pi");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].tokens.input, 333);
        assert_eq!(out[0].embedded_cost, None);
    }

    #[test]
    fn worker_transcripts_without_type_key_are_read() {
        let line = r#"{"version":1,"recordType":"message","timestamp":"2026-08-24T15:19:15.680Z","cwd":"/home/u/projs/locus","message":{"role":"assistant","model":"gpt-5","usage":{"input":98811,"output":102,"cacheRead":0,"cacheWrite":0,"cost":0.0198846}}}"#;
        let out = run(
            &[("subagent-artifacts/x_worker_transcript.jsonl", line)],
            "pi",
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].tokens.input, 98811);
        assert_eq!(out[0].embedded_cost, None, "non-object cost is ignored");
    }

    #[test]
    fn falls_back_to_directory_slug_without_session_line() {
        let out = run(&[("a_s.jsonl", &msg("2026-08-24T12:55:00Z", 1, 0.0))], "pi");
        assert_eq!(out[0].project, "--home-u-projs-x--");
    }
}
