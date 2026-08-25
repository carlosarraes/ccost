use std::borrow::Cow;
use std::collections::BTreeMap;

use chrono::{Local, Utc};
use serde::{Deserialize, Serialize};

use super::Output;
use crate::aggregate::{Bucket, Report, Row, RowKey};
use crate::privacy::maybe_hide_project_name;
use crate::timeframe::{DateRange, compact, iso, parse_date};
use crate::types::{TokenCounts, Warnings};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Doc<'a> {
    schema_version: u32,
    host: &'a str,
    timezone: String,
    generated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    until: Option<String>,
    rows: Vec<JsonRow<'a>>,
    totals: Totals,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocIn {
    schema_version: u32,
    rows: Vec<JsonRow<'static>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonRow<'a> {
    host: Cow<'a, str>,
    agent: Cow<'a, str>,
    date: String,
    project: String,
    #[serde(flatten)]
    totals: Totals,
    models_used: Vec<Cow<'a, str>>,
    model_breakdowns: Vec<Breakdown<'a>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Breakdown<'a> {
    model_name: Cow<'a, str>,
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_tokens: u64,
    cache_read_tokens: u64,
    cost: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_tokens: u64,
    cache_read_tokens: u64,
    total_tokens: u64,
    total_cost: f64,
}

impl Totals {
    fn from_bucket(t: TokenCounts, cost: f64) -> Self {
        Self {
            input_tokens: t.input,
            output_tokens: t.output,
            cache_creation_tokens: t.cache_write,
            cache_read_tokens: t.cache_read,
            total_tokens: t.total(),
            total_cost: round(cost),
        }
    }

    fn tokens(&self) -> TokenCounts {
        TokenCounts {
            input: self.input_tokens,
            output: self.output_tokens,
            cache_write: self.cache_creation_tokens,
            cache_read: self.cache_read_tokens,
        }
    }
}

fn round(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn json_row<'a>(r: &'a Row, hidden: bool, default_host: &'a str) -> JsonRow<'a> {
    JsonRow {
        host: Cow::Borrowed(if r.key.host.is_empty() {
            default_host
        } else {
            &r.key.host
        }),
        agent: Cow::Borrowed(&r.key.agent),
        date: iso(r.key.date),
        project: maybe_hide_project_name(&r.key.project, hidden),
        totals: Totals::from_bucket(r.tokens, r.cost),
        models_used: r.model_names().into_iter().map(Cow::Borrowed).collect(),
        model_breakdowns: r
            .models
            .iter()
            .map(|(m, b): (&'a String, &'a Bucket)| Breakdown {
                model_name: Cow::Borrowed(m),
                input_tokens: b.tokens.input,
                output_tokens: b.tokens.output,
                cache_creation_tokens: b.tokens.cache_write,
                cache_read_tokens: b.tokens.cache_read,
                cost: round(b.cost),
            })
            .collect(),
    }
}

pub fn render(report: &Report, out: &Output, warn: &Warnings) -> String {
    let host = hostname();
    let doc = Doc {
        schema_version: SCHEMA_VERSION,
        host: &host,
        timezone: Local::now().format("%:z").to_string(),
        generated_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        since: report.range.since.map(iso),
        until: report.range.until.map(iso),
        rows: report
            .rows
            .iter()
            .map(|r| json_row(r, out.hidden, &host))
            .collect(),
        totals: Totals::from_bucket(report.totals.tokens, report.totals.cost),
        warnings: warn.lines(),
    };
    serde_json::to_string_pretty(&doc).expect("report serializes")
}

/// Parse a `ccost --json` document (e.g. produced on another host) back into a report.
pub fn parse(text: &str) -> anyhow::Result<Report> {
    let doc: DocIn = serde_json::from_str(text)?;
    if doc.schema_version != SCHEMA_VERSION {
        anyhow::bail!("unsupported schemaVersion {}", doc.schema_version);
    }
    let rows = doc
        .rows
        .into_iter()
        .map(|r| {
            let date = compact(parse_date(&r.date)?);
            let models: BTreeMap<String, Bucket> = r
                .model_breakdowns
                .into_iter()
                .map(|b| {
                    let tokens = TokenCounts {
                        input: b.input_tokens,
                        output: b.output_tokens,
                        cache_write: b.cache_creation_tokens,
                        cache_read: b.cache_read_tokens,
                    };
                    (
                        b.model_name.into_owned(),
                        Bucket {
                            tokens,
                            cost: b.cost,
                        },
                    )
                })
                .collect();
            Ok(Row {
                key: RowKey {
                    host: r.host.into_owned(),
                    agent: r.agent.into_owned(),
                    date,
                    project: r.project,
                },
                tokens: r.totals.tokens(),
                cost: r.totals.total_cost,
                models,
            })
        })
        .collect::<anyhow::Result<Vec<Row>>>()?;
    let mut report = Report {
        range: DateRange::default(),
        rows,
        totals: Bucket::default(),
    };
    report.recompute_totals();
    Ok(report)
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most `buf.len()` bytes into the buffer we own.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc == 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        if let Ok(name) = std::str::from_utf8(&buf[..end]) {
            let name = name.split('.').next().unwrap_or(name);
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregate::{Filters, build};
    use crate::pricing::PricingTable;
    use crate::types::{Agent, UsageRecord};
    use chrono::TimeZone;

    #[test]
    fn json_round_trips_through_parse_and_merges_by_host() {
        let rec = UsageRecord {
            agent: Agent::Claude,
            tool: "claude".into(),
            project: "p".into(),
            model: Some("claude-opus-5".into()),
            timestamp: Utc.with_ymd_and_hms(2026, 8, 24, 12, 0, 0).unwrap(),
            tokens: TokenCounts {
                input: 10,
                output: 5,
                cache_write: 1,
                cache_read: 2,
            },
            cache_write_1h: 0,
            embedded_cost: Some(1.5),
        };
        let mut warn = Warnings::default();
        let mut local = build(
            &[rec],
            &Filters::default(),
            &PricingTable::default(),
            &mut warn,
        );
        local.set_host("a");
        let out = Output {
            json: true,
            color: false,
            verbose: false,
            breakdown: false,
            by_project: false,
            hidden: false,
            date_format: crate::date_format::DateFormatter::new("yyyy-mm-dd").unwrap(),
            decimal_places: 2,
        };
        let text = render(&local, &out, &warn);
        let mut remote = parse(&text).unwrap();
        assert_eq!(remote.rows.len(), 1);
        assert_eq!(remote.rows[0].key.host, "a");
        assert_eq!(remote.rows[0].models["claude-opus-5"].tokens.input, 10);
        assert!((remote.totals.cost - 1.5).abs() < 1e-9);
        remote.set_host("b");
        local.merge(remote);
        assert_eq!(local.rows.len(), 2);
        assert_eq!(local.totals.tokens.input, 20);
        assert_eq!(local.hosts(), vec!["a", "b"]);
    }

    #[test]
    fn rejects_other_schema_versions() {
        assert!(parse(r#"{"schemaVersion":2,"rows":[]}"#).is_err());
    }
}
