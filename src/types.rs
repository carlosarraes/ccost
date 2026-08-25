use std::collections::BTreeSet;
use std::ops::AddAssign;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Reader family. `omp` is a Pi-format store, so it is `Agent::Pi` with `tool = "omp"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Codex,
    Pi,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub cache_read: u64,
}

impl TokenCounts {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_write + self.cache_read
    }
}

impl AddAssign for TokenCounts {
    fn add_assign(&mut self, o: Self) {
        self.input += o.input;
        self.output += o.output;
        self.cache_write += o.cache_write;
        self.cache_read += o.cache_read;
    }
}

/// One billable API response, normalized across sources.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageRecord {
    pub agent: Agent,
    /// Display/grouping label: "claude", "codex", "pi", or a Pi store name such as "omp".
    pub tool: String,
    pub project: String,
    /// Raw model id used for pricing; `None` for Claude `<synthetic>` (tokens still count).
    pub model: Option<String>,
    pub timestamp: DateTime<Utc>,
    pub tokens: TokenCounts,
    /// Part of `tokens.cache_write` written with a 1-hour TTL (Claude only); priced higher.
    pub cache_write_1h: u64,
    /// Cost the tool itself recorded (Claude `costUSD`, Pi `usage.cost.total`).
    pub embedded_cost: Option<f64>,
}

#[derive(Debug, Default)]
pub struct Warnings {
    pub skipped_lines: u64,
    pub unknown_models: BTreeSet<String>,
    /// Diagnostics shown only in verbose mode.
    pub messages: Vec<String>,
    /// Problems that change the result (e.g. a host that could not be included); always shown.
    pub failures: Vec<String>,
}

impl Warnings {
    pub fn note(&mut self, msg: impl Into<String>) {
        self.messages.push(msg.into());
    }

    pub fn fail(&mut self, msg: impl Into<String>) {
        self.failures.push(msg.into());
    }

    pub fn is_empty(&self) -> bool {
        self.skipped_lines == 0
            && self.unknown_models.is_empty()
            && self.messages.is_empty()
            && self.failures.is_empty()
    }

    /// Lines that must be shown even without `--verbose`.
    pub fn important_lines(&self) -> Vec<String> {
        let mut out = self.failures.clone();
        if !self.unknown_models.is_empty() {
            let models: Vec<&str> = self.unknown_models.iter().map(String::as_str).collect();
            out.push(format!(
                "no pricing for {} (priced at fallback rates): {}",
                if models.len() == 1 { "model" } else { "models" },
                models.join(", ")
            ));
        }
        out
    }

    /// Human-readable lines, used for stderr and the JSON `warnings` array.
    pub fn lines(&self) -> Vec<String> {
        let mut out = self.failures.clone();
        out.extend(self.messages.iter().cloned());
        if self.skipped_lines > 0 {
            out.push(format!(
                "{} unreadable JSONL lines skipped",
                self.skipped_lines
            ));
        }
        if !self.unknown_models.is_empty() {
            let models: Vec<&str> = self.unknown_models.iter().map(String::as_str).collect();
            out.push(format!(
                "no pricing for {} (priced at fallback rates): {}",
                if models.len() == 1 { "model" } else { "models" },
                models.join(", ")
            ));
        }
        out
    }
}
