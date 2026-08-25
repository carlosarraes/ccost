use colored::Colorize;
use tabled::{
    Table, Tabled,
    settings::{
        Alignment, Style,
        object::{Columns, Rows},
    },
};

use super::{Output, View};
use crate::aggregate::{Report, Row};
use crate::privacy::maybe_hide_project_name;
use crate::timeframe::iso;
use crate::types::TokenCounts;

const COMPACT_THRESHOLD: usize = 100;

#[derive(Tabled)]
struct Line {
    #[tabled(rename = "Host")]
    host: String,
    #[tabled(rename = "Date")]
    date: String,
    #[tabled(rename = "Agent")]
    agent: String,
    #[tabled(rename = "Project")]
    project: String,
    #[tabled(rename = "Models")]
    models: String,
    #[tabled(rename = "Input")]
    input: String,
    #[tabled(rename = "Output")]
    output: String,
    #[tabled(rename = "Cache Create")]
    cache_write: String,
    #[tabled(rename = "Cache Read")]
    cache_read: String,
    #[tabled(rename = "Total Tokens")]
    total: String,
    #[tabled(rename = "Cost (USD)")]
    cost: String,
}

pub fn render(report: &Report, view: View, out: &Output) -> String {
    let mut rows = report.fold(view == View::Daily, out.by_project);
    // Keep the totals row meaningful when hosts are shown: sort hosts first.
    rows.sort_by(|a, b| a.key.cmp(&b.key));
    if rows.is_empty() {
        return format!("No usage found for {}.", describe_range(report));
    }
    let compact = !out.json && super::stdout_is_tty() && terminal_width() < COMPACT_THRESHOLD;
    let show_host = report.hosts().len() > 1;
    let show_cache_write = rows.iter().any(|r| r.tokens.cache_write > 0);
    let mut lines: Vec<Line> = Vec::new();
    for r in &rows {
        lines.push(line(r, view, out, false));
        if out.breakdown {
            let mut models: Vec<(&String, &crate::aggregate::Bucket)> = r.models.iter().collect();
            models.sort_by(|a, b| b.1.cost.total_cmp(&a.1.cost));
            for (m, b) in models {
                lines.push(Line {
                    host: String::new(),
                    date: String::new(),
                    agent: String::new(),
                    project: String::new(),
                    models: paint(format!("  └─ {}", short_model(m)), out.color, |s| {
                        s.dimmed().to_string()
                    }),
                    ..tokens_cells(b.tokens, b.cost, out, out.color, |s| s.dimmed().to_string())
                });
            }
        }
    }
    let group_breaks: Vec<usize> = if show_host {
        rows.windows(2)
            .enumerate()
            .filter(|(_, w)| w[0].key.host != w[1].key.host)
            .map(|(i, _)| i + 1)
            .collect()
    } else {
        Vec::new()
    };
    let total_label = paint("Total".into(), out.color, |s| s.yellow().to_string());
    lines.push(Line {
        host: if show_host {
            total_label.clone()
        } else {
            String::new()
        },
        date: if view == View::Daily && !show_host {
            total_label.clone()
        } else {
            String::new()
        },
        agent: if view != View::Daily && !show_host {
            total_label
        } else {
            String::new()
        },
        project: String::new(),
        models: String::new(),
        ..tokens_cells(
            report.totals.tokens,
            report.totals.cost,
            out,
            out.color,
            |s| s.yellow().to_string(),
        )
    });
    let mut table = Table::new(lines);
    table.with(Style::blank());
    // Column indexes: 0 Host, 1 Date, 2 Agent, 3 Project, 4 Models, 5 Input, 6 Output,
    // 7 Cache Create, 8 Cache Read, 9 Total, 10 Cost. Drop from the right so indexes stay valid.
    let mut drop = Vec::new();
    if compact {
        drop.extend([9usize, 8, 7]);
    } else if !show_cache_write {
        drop.push(7);
    }
    if !out.by_project {
        drop.push(3);
    }
    if view != View::Daily {
        drop.push(1);
    }
    if !show_host {
        drop.push(0);
    }
    drop.sort_unstable_by(|a, b| b.cmp(a));
    let text_columns = 5 - drop.iter().filter(|&&c| c < 5).count();
    for c in drop {
        table.with(tabled::settings::Disable::column(Columns::single(c)));
    }
    // Alignment is applied after column removal: text columns left, numbers right.
    table.modify(Rows::new(1..), Alignment::right());
    table.modify(Columns::new(0..text_columns), Alignment::left());
    if out.color {
        table.modify(Rows::first(), tabled::settings::Color::BOLD);
    }
    let rendered = table.to_string();
    let mut text = insert_rules(&rendered, &group_breaks, out.breakdown);
    if compact {
        text.push_str("\n(compact: widen the terminal to see cache and total-token columns)");
    }
    text
}

fn line(r: &Row, view: View, out: &Output, dim: bool) -> Line {
    Line {
        host: r.key.host.clone(),
        date: if view == View::Daily {
            out.date_format.format_compact_day(r.key.date)
        } else {
            String::new()
        },
        agent: r.key.agent.clone(),
        project: maybe_hide_project_name(&r.key.project, out.hidden),
        models: models_cell(r),
        ..tokens_cells(r.tokens, r.cost, out, dim, |s| s.dimmed().to_string())
    }
}

fn tokens_cells(
    t: TokenCounts,
    cost: f64,
    out: &Output,
    styled: bool,
    style: fn(&str) -> String,
) -> Line {
    let cell = |v: u64| paint(format_number(v), styled, style);
    Line {
        host: String::new(),
        date: String::new(),
        agent: String::new(),
        project: String::new(),
        models: String::new(),
        input: cell(t.input),
        output: cell(t.output),
        cache_write: cell(t.cache_write),
        cache_read: cell(t.cache_read),
        total: cell(t.total()),
        cost: paint(format_cost(cost, out.decimal_places), styled, style),
    }
}

fn paint(s: String, on: bool, style: fn(&str) -> String) -> String {
    if on { style(&s) } else { s }
}

/// Header rule after the first line, a rule before the totals line, and a thin rule between
/// host groups (`group_breaks` are data-row indexes; only used without breakdown sub-rows,
/// whose extra lines would shift them).
fn insert_rules(rendered: &str, group_breaks: &[usize], breakdown: bool) -> String {
    let lines: Vec<&str> = rendered.lines().collect();
    if lines.len() < 2 {
        return rendered.to_string();
    }
    let width = display_width(lines[0]);
    let rule = "─".repeat(width);
    let thin = "┄".repeat(width);
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        if i == 1 || i == lines.len() - 1 {
            out.push_str(&rule);
            out.push('\n');
        } else if !breakdown && i > 1 && group_breaks.contains(&(i - 1)) {
            out.push_str(&thin);
            out.push('\n');
        }
        out.push_str(l);
        if i + 1 < lines.len() {
            out.push('\n');
        }
    }
    out
}

fn display_width(s: &str) -> usize {
    let mut w = 0;
    let mut in_escape = false;
    for c in s.chars() {
        match (in_escape, c) {
            (true, 'm') => in_escape = false,
            (true, _) => {}
            (false, '\u{1b}') => in_escape = true,
            (false, _) => w += 1,
        }
    }
    w
}

fn describe_range(report: &Report) -> String {
    match (report.range.since, report.range.until) {
        (None, None) => "all time".into(),
        (Some(s), Some(u)) if s == u => iso(s),
        (s, u) => format!(
            "{} → {}",
            s.map(iso).unwrap_or_else(|| "…".into()),
            u.map(iso).unwrap_or_else(|| "…".into())
        ),
    }
}

const MAX_MODELS_SHOWN: usize = 3;

/// Up to four models by descending cost, then `+N more`.
fn models_cell(r: &Row) -> String {
    let mut models: Vec<(&String, &crate::aggregate::Bucket)> = r.models.iter().collect();
    models.sort_by(|a, b| b.1.cost.total_cmp(&a.1.cost).then_with(|| a.0.cmp(b.0)));
    let mut names: Vec<String> = models
        .iter()
        .take(MAX_MODELS_SHOWN)
        .map(|(m, _)| short_model(m))
        .collect();
    if models.len() > MAX_MODELS_SHOWN {
        names.push(format!("+{} more", models.len() - MAX_MODELS_SHOWN));
    }
    names.join(", ")
}

/// Display name for the Models cell: drop a `[store] ` prefix (the Agent column already says
/// it), any `provider/` prefix, a leading `claude-`, and a trailing `-YYYYMMDD`.
pub fn short_model(m: &str) -> String {
    let name = match m.find("] ") {
        Some(i) if m.starts_with('[') => &m[i + 2..],
        _ => m,
    };
    let name = name.rsplit('/').next().unwrap_or(name);
    let name = name.strip_prefix("claude-").unwrap_or(name);
    let name = match name.rsplit_once('-') {
        Some((head, tail)) if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => name,
    };
    name.to_string()
}

pub fn format_number(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn format_cost(v: f64, decimals: u8) -> String {
    let s = format!("{v:.prec$}", prec = decimals as usize);
    let (int, frac) = s.split_once('.').map_or((s.as_str(), ""), |(i, f)| (i, f));
    let grouped = format_number(int.parse().unwrap_or(0));
    if frac.is_empty() {
        format!("${grouped}")
    } else {
        format!("${grouped}.{frac}")
    }
}

fn terminal_width() -> usize {
    if let Some(w) = std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()) {
        return w;
    }
    // SAFETY: TIOCGWINSZ only writes into the provided winsize struct.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
            return ws.ws_col as usize;
        }
    }
    120
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_model_rules() {
        assert_eq!(short_model("claude-opus-5-20260101"), "opus-5");
        assert_eq!(short_model("claude-sonnet-4-5"), "sonnet-4-5");
        assert_eq!(short_model("[omp] claude-sonnet-5"), "sonnet-5");
        assert_eq!(
            short_model("deepseek/deepseek-v4-flash-0731"),
            "deepseek-v4-flash-0731"
        );
        assert_eq!(short_model("gpt-5-codex"), "gpt-5-codex");
    }

    #[test]
    fn number_and_cost_formatting() {
        assert_eq!(format_number(0), "0");
        assert_eq!(format_number(999), "999");
        assert_eq!(format_number(1234567), "1,234,567");
        assert_eq!(format_cost(12.345, 2), "$12.35");
        assert_eq!(format_cost(15869.72, 2), "$15,869.72");
        assert_eq!(format_cost(1.0, 0), "$1");
    }

    #[test]
    fn display_width_ignores_ansi() {
        assert_eq!(display_width("\u{1b}[33mabc\u{1b}[0m"), 3);
    }
}
