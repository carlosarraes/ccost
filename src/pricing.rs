use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::types::{TokenCounts, UsageRecord, Warnings};

const LITELLM_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

/// USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_write: f64,
    #[serde(default)]
    pub cache_read: f64,
}

impl Rates {
    pub const fn new(input: f64, output: f64, cache_write: f64, cache_read: f64) -> Self {
        Self {
            input,
            output,
            cache_write,
            cache_read,
        }
    }

    /// Fill missing cache rates the way ccusage does: write = input × 1.25, read = input × 0.10.
    fn with_cache_defaults(
        input: f64,
        output: f64,
        cache_write: Option<f64>,
        cache_read: Option<f64>,
    ) -> Self {
        Self {
            input,
            output,
            cache_write: cache_write.unwrap_or(input * 1.25),
            cache_read: cache_read.unwrap_or(input * 0.10),
        }
    }

    pub fn cost(&self, t: TokenCounts) -> f64 {
        const M: f64 = 1_000_000.0;
        t.input as f64 / M * self.input
            + t.output as f64 / M * self.output
            + t.cache_write as f64 / M * self.cache_write
            + t.cache_read as f64 / M * self.cache_read
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    Override,
    Exact,
    Fuzzy(String),
    Fallback,
}

/// 1-hour cache writes are not published anywhere; ccusage prices them at input × 2.
const CACHE_WRITE_1H_INPUT_MULTIPLIER: f64 = 2.0;

/// Rates used when a model is unknown everywhere (Sonnet-class pricing).
pub const FALLBACK: Rates = Rates::new(3.0, 15.0, 3.75, 0.30);

fn static_table() -> Vec<(&'static str, Rates)> {
    vec![
        ("claude-opus-4", Rates::new(15.0, 75.0, 18.75, 1.50)),
        ("claude-opus-4-1", Rates::new(15.0, 75.0, 18.75, 1.50)),
        ("claude-sonnet-4", Rates::new(3.0, 15.0, 3.75, 0.30)),
        ("claude-sonnet-4-5", Rates::new(3.0, 15.0, 3.75, 0.30)),
        ("claude-haiku-4-5", Rates::new(1.0, 5.0, 1.25, 0.10)),
        ("claude-3-5-haiku", Rates::new(0.8, 4.0, 1.0, 0.08)),
        ("gpt-5", Rates::new(1.25, 10.0, 1.25, 0.125)),
        ("gpt-5-codex", Rates::new(1.25, 10.0, 1.25, 0.125)),
        ("gpt-5-mini", Rates::new(0.25, 2.0, 0.25, 0.025)),
    ]
}

pub struct PricingTable {
    entries: HashMap<String, Rates>,
    overrides: HashMap<String, Rates>,
    memo: RefCell<HashMap<String, (Rates, Match)>>,
    pub source: &'static str,
}

impl Default for PricingTable {
    fn default() -> Self {
        Self::from_entries(
            static_table()
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
            "static",
        )
    }
}

impl PricingTable {
    fn from_entries(entries: HashMap<String, Rates>, source: &'static str) -> Self {
        Self {
            entries,
            overrides: HashMap::new(),
            memo: RefCell::new(HashMap::new()),
            source,
        }
    }

    /// Static table, then LiteLLM (cache within TTL, else fetch unless `offline`), then overrides.
    pub fn load(cfg: &Config, offline: bool, warn: &mut Warnings) -> Self {
        let mut table = Self::default();
        if cfg.pricing.live && !offline {
            match litellm_json(cfg, warn) {
                Some((json, source)) => {
                    table.entries.extend(parse_litellm(&json));
                    table.source = source;
                }
                None => warn.note("live pricing unavailable, using static table"),
            }
        } else if let Some(json) = read_cache_if_fresh(u64::MAX) {
            table.entries.extend(parse_litellm(&json));
            table.source = "cache";
        }
        table.overrides = cfg.pricing.overrides.clone();
        table
    }

    #[cfg(test)]
    pub fn with_overrides(mut self, overrides: HashMap<String, Rates>) -> Self {
        self.overrides = overrides;
        self
    }

    /// `display` is the table label (e.g. `[omp] gpt-5`); overrides may target it or the raw model.
    pub fn lookup(&self, model: &str, display: &str) -> (Rates, Match) {
        if let Some(hit) = self.memo.borrow().get(display) {
            return hit.clone();
        }
        let hit = self
            .overrides
            .get(display)
            .or_else(|| self.overrides.get(model))
            .map(|r| (*r, Match::Override))
            .or_else(|| self.entries.get(model).map(|r| (*r, Match::Exact)))
            .or_else(|| self.fuzzy(model).map(|(k, r)| (r, Match::Fuzzy(k))))
            .unwrap_or((FALLBACK, Match::Fallback));
        self.memo
            .borrow_mut()
            .insert(display.to_string(), hit.clone());
        hit
    }

    fn fuzzy(&self, model: &str) -> Option<(String, Rates)> {
        let normalized = normalize(model);
        self.entries
            .iter()
            .filter(|(k, _)| key_matches(k, model, &normalized))
            .max_by(|(a, _), (b, _)| a.len().cmp(&b.len()).then_with(|| b.cmp(a)))
            .map(|(k, r)| (k.clone(), *r))
    }

    /// The single owner of "what does this record cost".
    pub fn cost(&self, r: &UsageRecord, display: &str, warn: &mut Warnings) -> f64 {
        if let Some(c) = r.embedded_cost {
            return c;
        }
        let Some(model) = r.model.as_deref() else {
            return 0.0;
        };
        let (rates, m) = self.lookup(model, display);
        if m == Match::Fallback {
            warn.unknown_models.insert(display.to_string());
        }
        let one_hour = r.cache_write_1h.min(r.tokens.cache_write);
        let five_minute = TokenCounts {
            cache_write: r.tokens.cache_write - one_hour,
            ..r.tokens
        };
        rates.cost(five_minute)
            + one_hour as f64 / 1_000_000.0 * rates.input * CACHE_WRITE_1H_INPUT_MULTIPLIER
    }
}

fn normalize(s: &str) -> String {
    s.replace(['.', '@'], "-")
}

/// ccusage's `pricing_key_matches`: `k` occurs in `v` (either direction, raw or normalized)
/// on token boundaries, and a digit-terminated key is not followed by a version suffix
/// unless that suffix is exactly an 8-digit date.
fn key_matches(candidate: &str, model: &str, normalized_model: &str) -> bool {
    let nc = normalize(candidate);
    contains_key(model, candidate)
        || contains_key(candidate, model)
        || contains_key(normalized_model, &nc)
        || contains_key(&nc, normalized_model)
}

fn contains_key(v: &str, k: &str) -> bool {
    if k.is_empty() || v.len() < k.len() {
        return false;
    }
    let vb = v.as_bytes();
    let kb = k.as_bytes();
    let mut start = 0;
    while let Some(pos) = v[start..].find(k) {
        let i = start + pos;
        let end = i + k.len();
        let before_ok = i == 0 || !vb[i - 1].is_ascii_alphanumeric();
        let after = &vb[end..];
        let after_ok = after.is_empty() || !after[0].is_ascii_alphanumeric();
        if before_ok && after_ok && !bad_version_suffix(kb, after) {
            return true;
        }
        start = i + 1;
    }
    false
}

fn bad_version_suffix(k: &[u8], after: &[u8]) -> bool {
    if !k.last().is_some_and(u8::is_ascii_digit)
        || after.len() < 2
        || !matches!(after[0], b'-' | b'.')
    {
        return false;
    }
    let digits = after[1..].iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    let rest = &after[1 + digits..];
    let is_date = digits == 8 && (rest.is_empty() || !rest[0].is_ascii_alphanumeric());
    !is_date
}

#[derive(Deserialize)]
struct LiteLlmEntry {
    input_cost_per_token: Option<f64>,
    output_cost_per_token: Option<f64>,
    cache_creation_input_token_cost: Option<f64>,
    cache_read_input_token_cost: Option<f64>,
}

/// Keep entries with both input and output prices; strip provider prefixes (`anthropic/x` → `x`);
/// first writer wins for a stripped key.
pub fn parse_litellm(json: &str) -> HashMap<String, Rates> {
    let Ok(raw) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(json) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (key, value) in raw {
        if key == "sample_spec" || key.starts_with('_') {
            continue;
        }
        let Ok(e) = serde_json::from_value::<LiteLlmEntry>(value) else {
            continue;
        };
        let (Some(i), Some(o)) = (e.input_cost_per_token, e.output_cost_per_token) else {
            continue;
        };
        let m = 1_000_000.0;
        let rates = Rates::with_cache_defaults(
            i * m,
            o * m,
            e.cache_creation_input_token_cost.map(|c| c * m),
            e.cache_read_input_token_cost.map(|c| c * m),
        );
        let name = key.rsplit('/').next().unwrap_or(&key).to_string();
        out.entry(name).or_insert(rates);
    }
    out
}

fn cache_path() -> Option<PathBuf> {
    dirs::cache_dir().map(|d| d.join("ccost").join("litellm.json"))
}

fn read_cache_if_fresh(max_age_secs: u64) -> Option<String> {
    let path = cache_path()?;
    let age = fs::metadata(&path).ok()?.modified().ok()?.elapsed().ok()?;
    (age.as_secs() <= max_age_secs)
        .then(|| fs::read_to_string(&path).ok())
        .flatten()
}

fn litellm_json(cfg: &Config, warn: &mut Warnings) -> Option<(String, &'static str)> {
    if let Some(json) = read_cache_if_fresh(cfg.pricing.cache_ttl_hours * 3600) {
        return Some((json, "cache"));
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .ok()?;
    match client
        .get(LITELLM_URL)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.text())
    {
        Ok(body) => {
            if let Some(path) = cache_path() {
                let _ = path.parent().map(fs::create_dir_all);
                let _ = fs::write(&path, &body);
            }
            Some((body, "litellm"))
        }
        Err(e) => {
            warn.note(format!("litellm fetch failed: {e}"));
            // A stale cache still beats the static table.
            read_cache_if_fresh(u64::MAX).map(|j| (j, "cache"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(keys: &[&str]) -> PricingTable {
        PricingTable::from_entries(
            keys.iter()
                .map(|k| (k.to_string(), Rates::new(1.0, 2.0, 3.0, 4.0)))
                .collect(),
            "test",
        )
    }

    fn matched(t: &PricingTable, model: &str) -> Match {
        t.lookup(model, model).1
    }

    #[test]
    fn exact_beats_fuzzy_and_longest_fuzzy_wins() {
        let t = table(&["gpt-5", "gpt-5-codex", "claude-opus-5"]);
        assert_eq!(matched(&t, "gpt-5"), Match::Exact);
        assert_eq!(matched(&t, "gpt-5-codex"), Match::Exact);
        assert_eq!(
            matched(&t, "claude-opus-5-20260101"),
            Match::Fuzzy("claude-opus-5".into())
        );
        assert_eq!(
            matched(&t, "anthropic/claude-opus-5"),
            Match::Fuzzy("claude-opus-5".into())
        );
        assert_eq!(
            matched(&t, "gpt-5-codex-preview"),
            Match::Fuzzy("gpt-5-codex".into())
        );
    }

    #[test]
    fn version_suffix_does_not_match_base_model() {
        let t = table(&["gpt-5", "claude-opus-4"]);
        assert_eq!(matched(&t, "gpt-5.1"), Match::Fallback);
        assert_eq!(matched(&t, "claude-opus-4-9"), Match::Fallback);
        assert_eq!(matched(&t, "claude-opus-4.8-20260528"), Match::Fallback);
        assert_eq!(
            matched(&t, "claude-opus-4-20250514"),
            Match::Fuzzy("claude-opus-4".into())
        );
        assert_eq!(matched(&t, "gpt-50"), Match::Fallback);
    }

    #[test]
    fn overrides_win_and_display_key_is_checked_first() {
        let mut o = HashMap::new();
        o.insert("[omp] gpt-5".to_string(), Rates::new(0.0, 0.0, 0.0, 0.0));
        let t = table(&["gpt-5"]).with_overrides(o);
        assert_eq!(t.lookup("gpt-5", "[omp] gpt-5").0.output, 0.0);
        assert_eq!(t.lookup("gpt-5", "gpt-5").0.output, 2.0);
    }

    #[test]
    fn cost_owner_prefers_embedded_and_warns_once_for_unknown() {
        let t = table(&[]);
        let mut warn = Warnings::default();
        let mut r = UsageRecord {
            agent: crate::types::Agent::Codex,
            tool: "codex".into(),
            project: "p".into(),
            model: Some("mystery".into()),
            timestamp: Utc::now(),
            tokens: TokenCounts {
                input: 1_000_000,
                output: 0,
                cache_write: 0,
                cache_read: 0,
            },
            cache_write_1h: 0,
            embedded_cost: None,
        };
        assert_eq!(t.cost(&r, "mystery", &mut warn), FALLBACK.input);
        t.cost(&r, "mystery", &mut warn);
        assert_eq!(warn.unknown_models.len(), 1);
        r.embedded_cost = Some(0.5);
        assert_eq!(t.cost(&r, "mystery", &mut warn), 0.5);
        r.model = None;
        r.embedded_cost = None;
        assert_eq!(t.cost(&r, "", &mut warn), 0.0);
    }

    #[test]
    fn one_hour_cache_writes_cost_twice_the_input_rate() {
        let t = table(&["m"]); // input 1.0, cache_write 3.0 per Mtok
        let mut warn = Warnings::default();
        let r = UsageRecord {
            agent: crate::types::Agent::Claude,
            tool: "claude".into(),
            project: "p".into(),
            model: Some("m".into()),
            timestamp: Utc::now(),
            tokens: TokenCounts {
                input: 0,
                output: 0,
                cache_write: 2_000_000,
                cache_read: 0,
            },
            cache_write_1h: 1_000_000,
            embedded_cost: None,
        };
        // 1M at 5m rate (3.0) + 1M at input×2 (2.0)
        assert!((t.cost(&r, "m", &mut warn) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn litellm_parse_strips_prefix_and_defaults_cache_rates() {
        let json = r#"{"sample_spec":{},"anthropic/claude-x":{"input_cost_per_token":0.000003,"output_cost_per_token":0.000015},"claude-x":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000001},"nocost":{"max_tokens":1}}"#;
        let m = parse_litellm(json);
        let r = m["claude-x"];
        assert_eq!(r.input, 3.0);
        assert!((r.cache_write - 3.75).abs() < 1e-9 && (r.cache_read - 0.3).abs() < 1e-9);
        assert!(!m.contains_key("nocost"));
    }

    use chrono::Utc;
}
