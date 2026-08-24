use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{ReadCtx, Source, expand_tilde, parse_lines_if, project_name_from_cwd, walk_jsonl};
use crate::config::Config;
use crate::dedup::Dedup;
use crate::sources::claude::parse_ts;
use crate::types::{Agent, TokenCounts, UsageRecord, Warnings};

const FALLBACK_MODEL: &str = "gpt-5";

pub struct Codex {
    pub home: PathBuf,
}

/// Config path, else `$CODEX_HOME`, else `~/.codex`; only if `sessions/` exists.
pub fn home_dir(cfg: &Config) -> Option<PathBuf> {
    let home = cfg
        .sources
        .paths
        .codex
        .as_deref()
        .map(expand_tilde)
        .or_else(|| std::env::var("CODEX_HOME").ok().map(PathBuf::from))
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))?;
    home.join("sessions").is_dir().then_some(home)
}

#[derive(Deserialize)]
struct Line {
    timestamp: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    payload: Option<Payload>,
}

#[derive(Deserialize, Default)]
struct Payload {
    #[serde(rename = "type")]
    kind: Option<String>,
    cwd: Option<String>,
    forked_from_id: Option<String>,
    timestamp: Option<String>,
    model: Option<String>,
    info: Option<Info>,
    trigger_turn: Option<bool>,
}

#[derive(Deserialize)]
struct Info {
    total_token_usage: Option<Usage>,
    last_token_usage: Option<Usage>,
}

#[derive(Deserialize, Default, Clone, Copy)]
struct Usage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cached_input_tokens: u64,
    #[serde(default)]
    cache_write_input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

impl Usage {
    fn delta_from(self, prev: Usage) -> Usage {
        Usage {
            input_tokens: self.input_tokens.saturating_sub(prev.input_tokens),
            cached_input_tokens: self
                .cached_input_tokens
                .saturating_sub(prev.cached_input_tokens),
            cache_write_input_tokens: self
                .cache_write_input_tokens
                .saturating_sub(prev.cache_write_input_tokens),
            output_tokens: self.output_tokens.saturating_sub(prev.output_tokens),
        }
    }

    fn tokens(self) -> TokenCounts {
        TokenCounts {
            input: self.input_tokens.saturating_sub(self.cached_input_tokens),
            output: self.output_tokens,
            cache_write: self.cache_write_input_tokens,
            cache_read: self.cached_input_tokens,
        }
    }
}

impl Source for Codex {
    fn tool(&self) -> &str {
        "codex"
    }

    fn read(&self, ctx: &mut ReadCtx) -> Vec<UsageRecord> {
        // Same relative path in both dirs → the active `sessions/` copy wins.
        let mut files: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
        for sub in ["archived_sessions", "sessions"] {
            let root = self.home.join(sub);
            for f in walk_jsonl(&root) {
                if f.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("rollout-"))
                {
                    let rel = f.strip_prefix(&root).unwrap_or(&f).to_path_buf();
                    files.insert(rel, f);
                }
            }
        }
        let mut out = Vec::new();
        let mut fallback_files = 0usize;
        for file in files.values() {
            if ctx.is_stale(file) {
                continue;
            }
            let Ok(content) = fs::read_to_string(file) else {
                continue;
            };
            fallback_files += read_file(&content, file, ctx.dedup, ctx.warn, &mut out) as usize;
        }
        if fallback_files > 0 {
            ctx.warn.note(format!(
                "codex: {fallback_files} rollouts carry no model; assumed {FALLBACK_MODEL}"
            ));
        }
        out
    }
}

/// Returns whether the file needed the fallback model.
fn read_file(
    content: &str,
    file: &Path,
    dedup: &mut Dedup,
    warn: &mut Warnings,
    out: &mut Vec<UsageRecord>,
) -> bool {
    let lines = parse_lines_if::<Line>(content, is_relevant, warn);
    // A forked/subagent rollout first replays its parent's history (stamped with the fork
    // time). The child's own turn begins at the first `inter_agent_communication*` event with
    // `trigger_turn == true`; everything before it is inherited and must not be counted.
    let child_start = lines
        .iter()
        .position(|(_, l)| {
            l.kind
                .as_deref()
                .is_some_and(|k| k.starts_with("inter_agent_communication"))
                && l.payload.as_ref().and_then(|p| p.trigger_turn) == Some(true)
        })
        .map(|i| lines[i].0);
    let rel = file.to_string_lossy();
    let file_stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();
    let mut project = file_stem;
    let mut model: Option<String> = None;
    let mut used_fallback = false;
    let mut prev_total = Usage::default();
    let mut forked = false;
    let mut session_start: Option<chrono::DateTime<chrono::Utc>> = None;
    let mut seen_meta = false;

    for (line_no, line) in lines {
        let Some(p) = line.payload else { continue };
        match line.kind.as_deref() {
            // Resumed rollouts re-record ancestor session_meta lines; only the first is ours.
            Some("session_meta") if !seen_meta => {
                seen_meta = true;
                forked = p.forked_from_id.is_some();
                session_start = p.timestamp.as_deref().and_then(parse_ts);
                if let Some(name) = p.cwd.as_deref().and_then(project_name_from_cwd) {
                    project = name;
                }
            }
            Some("turn_context") => {
                if p.model.is_some() {
                    model = p.model;
                }
            }
            Some("event_msg") => match p.kind.as_deref() {
                Some("token_count") => {
                    let Some(info) = p.info else { continue };
                    let delta = match (info.last_token_usage, info.total_token_usage) {
                        (Some(last), total) => {
                            prev_total = total.unwrap_or(prev_total);
                            last
                        }
                        (None, Some(total)) => {
                            let d = total.delta_from(prev_total);
                            prev_total = total;
                            d
                        }
                        (None, None) => continue,
                    };
                    if child_start.is_some_and(|start| line_no < start) {
                        continue;
                    }
                    let tokens = delta.tokens();
                    if tokens.total() == 0 {
                        continue;
                    }
                    let Some(ts) = line.timestamp.as_deref().and_then(parse_ts) else {
                        continue;
                    };
                    // Fork without a marker: the replay burst is stamped at the fork instant.
                    if forked
                        && child_start.is_none()
                        && session_start.is_some_and(|s| (ts - s).num_seconds().abs() <= 1)
                    {
                        continue;
                    }
                    used_fallback |= model.is_none();
                    if !dedup.insert(format!("codex:{rel}:{line_no}")) {
                        continue;
                    }
                    out.push(UsageRecord {
                        agent: Agent::Codex,
                        tool: "codex".into(),
                        project: project.clone(),
                        model: Some(model.clone().unwrap_or_else(|| FALLBACK_MODEL.into())),
                        timestamp: ts,
                        tokens,
                        embedded_cost: None,
                    });
                }
                _ => {}
            },
            _ => {}
        }
    }
    used_fallback
}

const NEEDLES: [&str; 5] = [
    "\"session_meta\"",
    "\"turn_context\"",
    "\"token_count\"",
    "\"task_started\"",
    "inter_agent_communication",
];

fn is_relevant(line: &str) -> bool {
    NEEDLES.iter().any(|n| line.contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(content: &str) -> Vec<UsageRecord> {
        let mut out = Vec::new();
        read_file(
            content,
            Path::new("/x/rollout-1.jsonl"),
            &mut Dedup::default(),
            &mut Warnings::default(),
            &mut out,
        );
        out
    }

    const META: &str = r#"{"timestamp":"2026-08-19T15:06:20.190Z","type":"session_meta","payload":{"session_id":"s1","cwd":"/home/u/zapsign/api","model_provider":"openai"}}"#;
    const CTX: &str = r#"{"timestamp":"2026-08-19T15:06:20.703Z","type":"turn_context","payload":{"turn_id":"t1","cwd":"/home/u/zapsign/api","model":"gpt-5.6-sol"}}"#;
    fn tc(
        ts: &str,
        input: u64,
        cached: u64,
        output: u64,
        total: Option<(u64, u64, u64)>,
    ) -> String {
        let last = format!(
            r#""last_token_usage":{{"input_tokens":{input},"cached_input_tokens":{cached},"cache_write_input_tokens":0,"output_tokens":{output},"reasoning_output_tokens":1,"total_tokens":0}}"#
        );
        let total = total
            .map(|(i, c, o)| format!(r#","total_token_usage":{{"input_tokens":{i},"cached_input_tokens":{c},"cache_write_input_tokens":0,"output_tokens":{o}}}"#))
            .unwrap_or_default();
        format!(
            r#"{{"timestamp":"{ts}","type":"event_msg","payload":{{"type":"token_count","info":{{{last}{total}}},"rate_limits":null}}}}"#
        )
    }
    const TASK: &str = r#"{"timestamp":"2026-08-19T15:06:21Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#;

    #[test]
    fn maps_last_token_usage_and_model_from_turn_context() {
        let content = [
            META,
            CTX,
            TASK,
            &tc("2026-08-19T15:06:28Z", 25178, 19200, 254, None),
        ]
        .join("\n");
        let out = run(&content);
        assert_eq!(out.len(), 1);
        let r = &out[0];
        assert_eq!(r.project, "api");
        assert_eq!(r.model.as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(
            r.tokens,
            TokenCounts {
                input: 5978,
                output: 254,
                cache_write: 0,
                cache_read: 19200
            }
        );
    }

    #[test]
    fn cumulative_only_rollouts_are_diffed() {
        let a = r#"{"timestamp":"2026-08-19T15:06:28Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":10}}}}"#;
        let b = r#"{"timestamp":"2026-08-19T15:06:29Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":250,"cached_input_tokens":100,"output_tokens":15}}}}"#;
        let out = run(&[META, CTX, a, b].join("\n"));
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[1].tokens,
            TokenCounts {
                input: 50,
                output: 5,
                cache_write: 0,
                cache_read: 100
            }
        );
    }

    #[test]
    fn subagent_replay_before_trigger_turn_marker_is_skipped() {
        let marker = r#"{"timestamp":"2026-08-19T15:06:20Z","type":"inter_agent_communication_metadata","payload":{"trigger_turn":true}}"#;
        let replayed = tc("2026-08-19T15:06:20Z", 10, 0, 1, None);
        let own = tc("2026-08-19T15:06:30Z", 20, 0, 2, None);
        let out = run(&[META, CTX, &replayed, TASK, marker, &own].join("\n"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].tokens.input, 20);

        let marker_false = marker.replace("true", "false");
        let out = run(&[META, CTX, &replayed, TASK, &marker_false, &own].join("\n"));
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn fork_without_marker_drops_the_replay_burst_at_fork_time() {
        let meta = r#"{"timestamp":"2026-08-19T15:06:20.190Z","type":"session_meta","payload":{"id":"child","session_id":"parent","forked_from_id":"parent","timestamp":"2026-08-19T15:06:20.100Z","cwd":"/home/u/x"}}"#;
        let replay = tc("2026-08-19T15:06:20.500Z", 10, 0, 1, None);
        let own = tc("2026-08-19T15:06:25Z", 20, 0, 2, None);
        let out = run(&[meta, CTX, &replay, &replay, TASK, &own].join("\n"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].tokens.input, 20);
    }

    #[test]
    fn missing_model_falls_back_and_zero_deltas_are_dropped() {
        let out = run(&[
            META,
            TASK,
            &tc("2026-08-19T15:06:28Z", 0, 0, 0, None),
            &tc("2026-08-19T15:06:29Z", 3, 0, 1, None),
        ]
        .join("\n"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].model.as_deref(), Some(FALLBACK_MODEL));
    }
}
