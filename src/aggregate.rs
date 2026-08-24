use std::collections::BTreeMap;

use serde::Serialize;

use crate::pricing::PricingTable;
use crate::timeframe::{DateRange, local_day};
use crate::types::{TokenCounts, UsageRecord, Warnings};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct RowKey {
    /// Machine the usage came from; empty until a host is assigned.
    pub host: String,
    pub agent: String,
    /// Compact local `YYYYMMDD`.
    pub date: u32,
    pub project: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Bucket {
    pub tokens: TokenCounts,
    pub cost: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    pub key: RowKey,
    pub tokens: TokenCounts,
    pub cost: f64,
    /// Keyed by display model (`[omp] gpt-5`). Synthetic tokens are in `tokens` only.
    pub models: BTreeMap<String, Bucket>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub range: DateRange,
    /// Sorted by (agent, date, project).
    pub rows: Vec<Row>,
    pub totals: Bucket,
}

#[derive(Debug, Clone, Default)]
pub struct Filters {
    pub range: DateRange,
    pub projects: Vec<String>,
    pub model: Option<String>,
    pub agents: Vec<String>,
}

pub fn display_model(r: &UsageRecord) -> Option<String> {
    let m = r.model.as_deref()?;
    Some(if r.tool == "pi" || r.agent != crate::types::Agent::Pi {
        m.to_string()
    } else {
        format!("[{}] {m}", r.tool)
    })
}

pub fn build(
    records: &[UsageRecord],
    f: &Filters,
    pricing: &PricingTable,
    warn: &mut Warnings,
) -> Report {
    let mut rows: BTreeMap<RowKey, Row> = BTreeMap::new();
    let lower = |v: &[String]| v.iter().map(|s| s.to_lowercase()).collect::<Vec<_>>();
    let (projects, agents) = (lower(&f.projects), lower(&f.agents));
    let model_filter = f.model.as_deref().map(str::to_lowercase);

    for r in records {
        let day = local_day(r.timestamp);
        if (r.tokens.total() == 0 && r.embedded_cost.is_none())
            || !f.range.contains(day)
            || (!agents.is_empty() && !agents.contains(&r.tool.to_lowercase()))
            || (!projects.is_empty() && !projects.contains(&r.project.to_lowercase()))
        {
            continue;
        }
        let display = display_model(r);
        if let Some(mf) = &model_filter
            && !display
                .as_deref()
                .is_some_and(|d| d.to_lowercase().contains(mf))
        {
            continue;
        }
        let cost = pricing.cost(r, display.as_deref().unwrap_or(""), warn);
        let key = RowKey {
            host: String::new(),
            agent: r.tool.clone(),
            date: day,
            project: r.project.clone(),
        };
        let row = rows.entry(key.clone()).or_insert_with(|| Row {
            key,
            tokens: TokenCounts::default(),
            cost: 0.0,
            models: BTreeMap::new(),
        });
        row.tokens += r.tokens;
        row.cost += cost;
        if let Some(d) = display {
            let b = row.models.entry(d).or_default();
            b.tokens += r.tokens;
            b.cost += cost;
        }
    }
    let mut report = Report {
        range: f.range,
        rows: rows.into_values().collect(),
        totals: Bucket::default(),
    };
    report.recompute_totals();
    report
}

impl Report {
    pub fn recompute_totals(&mut self) {
        let mut t = Bucket::default();
        for r in &self.rows {
            t.tokens += r.tokens;
            t.cost += r.cost;
        }
        self.totals = t;
    }

    /// Add another host's rows into this report (future `--ssh`). Rows with equal keys merge.
    pub fn merge(&mut self, other: Report) {
        let mut map: BTreeMap<RowKey, Row> =
            self.rows.drain(..).map(|r| (r.key.clone(), r)).collect();
        for r in other.rows {
            match map.get_mut(&r.key) {
                Some(existing) => existing.absorb(r),
                None => {
                    map.insert(r.key.clone(), r);
                }
            }
        }
        self.rows = map.into_values().collect();
        self.recompute_totals();
    }

    pub fn set_host(&mut self, host: &str) {
        for r in &mut self.rows {
            r.key.host = host.to_string();
        }
    }

    pub fn hosts(&self) -> Vec<&str> {
        let mut hosts: Vec<&str> = self.rows.iter().map(|r| r.key.host.as_str()).collect();
        hosts.sort_unstable();
        hosts.dedup();
        hosts
    }

    /// Collapse rows onto a coarser key (drop date and/or project), preserving order.
    pub fn fold(&self, keep_date: bool, keep_project: bool) -> Vec<Row> {
        let mut map: BTreeMap<RowKey, Row> = BTreeMap::new();
        for r in &self.rows {
            let key = RowKey {
                host: r.key.host.clone(),
                agent: r.key.agent.clone(),
                date: if keep_date { r.key.date } else { 0 },
                project: if keep_project {
                    r.key.project.clone()
                } else {
                    String::new()
                },
            };
            match map.get_mut(&key) {
                Some(e) => e.absorb(r.clone()),
                None => {
                    let mut row = r.clone();
                    row.key = key.clone();
                    map.insert(key, row);
                }
            }
        }
        map.into_values().collect()
    }
}

impl Row {
    fn absorb(&mut self, other: Row) {
        self.tokens += other.tokens;
        self.cost += other.cost;
        for (m, b) in other.models {
            let e = self.models.entry(m).or_default();
            e.tokens += b.tokens;
            e.cost += b.cost;
        }
    }

    pub fn model_names(&self) -> Vec<&str> {
        self.models.keys().map(String::as_str).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Agent;
    use chrono::{TimeZone, Utc};

    fn rec(
        tool: &str,
        project: &str,
        model: Option<&str>,
        input: u64,
        cost: Option<f64>,
    ) -> UsageRecord {
        UsageRecord {
            agent: if tool == "codex" {
                Agent::Codex
            } else if tool == "claude" {
                Agent::Claude
            } else {
                Agent::Pi
            },
            tool: tool.into(),
            project: project.into(),
            model: model.map(String::from),
            timestamp: Utc.with_ymd_and_hms(2026, 8, 24, 12, 0, 0).unwrap(),
            tokens: TokenCounts {
                input,
                output: 0,
                cache_write: 0,
                cache_read: 0,
            },
            cache_write_1h: 0,
            embedded_cost: cost,
        }
    }

    #[test]
    fn rows_group_by_agent_date_project_and_synthetic_stays_out_of_breakdown() {
        let recs = vec![
            rec("claude", "a", Some("claude-opus-5"), 10, Some(1.0)),
            rec("claude", "a", None, 5, Some(0.5)),
            rec("omp", "a", Some("gpt-5"), 1, Some(0.1)),
        ];
        let mut warn = Warnings::default();
        let rep = build(
            &recs,
            &Filters::default(),
            &PricingTable::default(),
            &mut warn,
        );
        assert_eq!(rep.rows.len(), 2);
        let claude = &rep.rows[0];
        assert_eq!(claude.tokens.input, 15);
        assert_eq!(claude.models.len(), 1);
        assert_eq!(claude.models["claude-opus-5"].tokens.input, 10);
        assert_eq!(rep.rows[1].model_names(), vec!["[omp] gpt-5"]);
        assert!((rep.totals.cost - 1.6).abs() < 1e-9);
        let breakdown_sum: u64 = claude.models.values().map(|b| b.tokens.input).sum();
        assert_eq!(breakdown_sum + 5, claude.tokens.input);
    }

    #[test]
    fn filters_apply() {
        let recs = vec![
            rec("claude", "a", Some("x"), 1, Some(0.0)),
            rec("codex", "b", Some("y"), 1, Some(0.0)),
        ];
        let mut warn = Warnings::default();
        let f = Filters {
            projects: vec!["B".into()],
            ..Default::default()
        };
        assert_eq!(
            build(&recs, &f, &PricingTable::default(), &mut warn)
                .rows
                .len(),
            1
        );
        let f = Filters {
            agents: vec!["claude".into()],
            ..Default::default()
        };
        assert_eq!(
            build(&recs, &f, &PricingTable::default(), &mut warn).rows[0]
                .key
                .agent,
            "claude"
        );
        let f = Filters {
            model: Some("Y".into()),
            ..Default::default()
        };
        assert_eq!(
            build(&recs, &f, &PricingTable::default(), &mut warn).rows[0]
                .key
                .agent,
            "codex"
        );
        let f = Filters {
            range: DateRange {
                since: Some(20990101),
                until: None,
            },
            ..Default::default()
        };
        assert!(
            build(&recs, &f, &PricingTable::default(), &mut warn)
                .rows
                .is_empty()
        );
    }

    #[test]
    fn merge_and_fold_keep_totals_consistent() {
        let mut warn = Warnings::default();
        let a = build(
            &[rec("claude", "a", Some("m"), 1, Some(1.0))],
            &Filters::default(),
            &PricingTable::default(),
            &mut warn,
        );
        let b = build(
            &[
                rec("claude", "a", Some("m"), 2, Some(2.0)),
                rec("codex", "c", Some("n"), 4, Some(4.0)),
            ],
            &Filters::default(),
            &PricingTable::default(),
            &mut warn,
        );
        let mut merged = a.clone();
        merged.merge(b);
        assert_eq!(merged.rows.len(), 2);
        assert_eq!(merged.totals.tokens.input, 7);
        let folded = merged.fold(false, false);
        assert_eq!(folded.len(), 2);
        assert_eq!(folded[0].tokens.input, 3);
    }
}
