use chrono::{Local, Utc};
use serde::Serialize;

use super::Output;
use crate::aggregate::{Bucket, Report, Row};
use crate::privacy::maybe_hide_project_name;
use crate::timeframe::iso;
use crate::types::{TokenCounts, Warnings};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Doc<'a> {
    schema_version: u32,
    host: String,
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonRow<'a> {
    agent: &'a str,
    date: String,
    project: String,
    #[serde(flatten)]
    totals: Totals,
    models_used: Vec<&'a str>,
    model_breakdowns: Vec<Breakdown<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Breakdown<'a> {
    model_name: &'a str,
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_tokens: u64,
    cache_read_tokens: u64,
    cost: f64,
}

#[derive(Serialize)]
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
}

fn round(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn json_row<'a>(r: &'a Row, hidden: bool) -> JsonRow<'a> {
    JsonRow {
        agent: &r.key.agent,
        date: iso(r.key.date),
        project: maybe_hide_project_name(&r.key.project, hidden),
        totals: Totals::from_bucket(r.tokens, r.cost),
        models_used: r.model_names(),
        model_breakdowns: r
            .models
            .iter()
            .map(|(m, b): (&'a String, &'a Bucket)| Breakdown {
                model_name: m,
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
    let doc = Doc {
        schema_version: SCHEMA_VERSION,
        host: hostname(),
        timezone: Local::now().format("%:z").to_string(),
        generated_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        since: report.range.since.map(iso),
        until: report.range.until.map(iso),
        rows: report
            .rows
            .iter()
            .map(|r| json_row(r, out.hidden))
            .collect(),
        totals: Totals::from_bucket(report.totals.tokens, report.totals.cost),
        warnings: warn.lines(),
    };
    serde_json::to_string_pretty(&doc).expect("report serializes")
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "unknown".into())
}
