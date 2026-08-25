pub mod aggregate;
pub mod cli;
pub mod config;
pub mod date_format;
pub mod dedup;
pub mod output;
pub mod pricing;
pub mod privacy;
pub mod sources;
pub mod ssh;
pub mod timeframe;
pub mod types;

use anyhow::{Result, bail};
use chrono::Local;
use clap::Parser;

use aggregate::Filters;
use cli::{Cli, Command, ConfigAction};
use config::Config;
use output::{Output, View};
use pricing::PricingTable;
use timeframe::Timeframe;
use types::Warnings;

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    let cfg = Config::load()?;

    if let Some(Command::Config { action }) = &cli.command {
        return run_config(action, cli.json);
    }

    let (timeframe, view) = resolve_command(&cli)?;
    let out = Output {
        json: cli.json,
        color: output::use_color(
            if cli.no_color {
                Some(false)
            } else if cli.color {
                Some(true)
            } else {
                None
            },
            cfg.output.colored,
            cli.json,
            output::stdout_is_tty(),
        ),
        verbose: cli.verbose,
        breakdown: cli.breakdown || cfg.output.breakdown,
        by_project: !cli.project.is_empty(),
        hidden: cli.hidden,
        date_format: date_format::DateFormatter::new(&cfg.output.date_format)?,
        decimal_places: cfg.output.decimal_places,
    };

    let range = timeframe::resolve(&timeframe, Local::now().date_naive());
    let mut warn = Warnings::default();
    let mut dedup = dedup::Dedup::default();
    let mut records = Vec::new();
    {
        let mut ctx = sources::ReadCtx {
            dedup: &mut dedup,
            warn: &mut warn,
            min_mtime: min_mtime(range.since),
        };
        for source in sources::discover_sources(&cfg, ctx.warn) {
            records.extend(source.read(&mut ctx));
        }
    }
    let pricing = PricingTable::load(&cfg, cli.offline, &mut warn);
    let filters = Filters {
        range,
        projects: cli.project.clone(),
        model: cli.model.clone(),
        agents: cli.agent.clone(),
    };
    let mut report = aggregate::build(&records, &filters, &pricing, &mut warn);
    if let Some(hosts) = &cli.ssh {
        let hosts: Vec<String> = hosts.iter().filter(|h| !h.is_empty()).cloned().collect();
        let hosts = if hosts.is_empty() {
            ssh::config_hosts(&cfg.ssh)?
        } else {
            hosts
        };
        let local = output::json::hostname();
        let remote: Vec<String> = hosts.into_iter().filter(|h| *h != local).collect();
        report.set_host(&local);
        let results = ssh::fetch_reports(&remote, &remote_args(&cli, range));
        ssh::merge_into(&mut report, results, &mut warn);
    }
    out.emit(&report, view, pricing.source, &warn);
    Ok(())
}

/// Arguments for the remote `ccost --json` run: the resolved date range plus filters.
fn remote_args(cli: &Cli, range: timeframe::DateRange) -> Vec<String> {
    let mut args = Vec::new();
    if range.since.is_none() && range.until.is_none() {
        args.push("all".to_string());
    }
    if let Some(s) = range.since {
        args.push(format!("--since={}", timeframe::iso(s)));
    }
    if let Some(u) = range.until {
        args.push(format!("--until={}", timeframe::iso(u)));
    }
    if !cli.project.is_empty() {
        args.push(format!("--project={}", cli.project.join(",")));
    }
    if let Some(m) = &cli.model {
        args.push(format!("--model={m}"));
    }
    if !cli.agent.is_empty() {
        args.push(format!("--agent={}", cli.agent.join(",")));
    }
    if cli.offline {
        args.push("--offline".into());
    }
    args
}

/// Start of the `since` day in local time, minus a day of slack for clock skew.
fn min_mtime(since: Option<u32>) -> Option<std::time::SystemTime> {
    let day = since?;
    let date = chrono::NaiveDate::from_ymd_opt((day / 10_000) as i32, day / 100 % 100, day % 100)?;
    let start = date
        .and_hms_opt(0, 0, 0)?
        .and_local_timezone(Local)
        .single()?
        - chrono::Days::new(1);
    Some(std::time::SystemTime::from(start))
}

fn resolve_command(cli: &Cli) -> Result<(Timeframe, View)> {
    let explicit = cli.since.is_some() || cli.until.is_some();
    let range = || -> Result<Timeframe> {
        Ok(Timeframe::Range {
            since: cli
                .since
                .as_deref()
                .map(timeframe::parse_date)
                .transpose()?,
            until: cli
                .until
                .as_deref()
                .map(timeframe::parse_date)
                .transpose()?,
        })
    };
    let named = |tf: Timeframe, name: &str| -> Result<Timeframe> {
        if explicit {
            bail!("`{name}` cannot be combined with --since/--until");
        }
        Ok(tf)
    };
    Ok(match &cli.command {
        None => (
            if explicit {
                range()?
            } else {
                Timeframe::ThisMonth
            },
            View::Summary,
        ),
        Some(Command::Today) => (named(Timeframe::Today, "today")?, View::Summary),
        Some(Command::Yesterday) => (named(Timeframe::Yesterday, "yesterday")?, View::Summary),
        Some(Command::ThisWeek) => (named(Timeframe::ThisWeek, "this-week")?, View::Summary),
        Some(Command::ThisMonth) => (named(Timeframe::ThisMonth, "this-month")?, View::Summary),
        Some(Command::All) => (named(Timeframe::All, "all")?, View::Summary),
        Some(Command::Daily(d)) => (
            if explicit {
                range()?
            } else {
                Timeframe::Last(d.last.max(1))
            },
            View::Daily,
        ),
        Some(Command::Config { .. }) => unreachable!("handled before"),
    })
}

fn run_config(action: &ConfigAction, json: bool) -> Result<()> {
    match action {
        ConfigAction::Show => {
            let cfg = Config::load()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            } else {
                println!(
                    "# {}\n{}",
                    Config::path()?.display(),
                    toml::to_string_pretty(&cfg)?
                );
            }
        }
        ConfigAction::Init => {
            let path = Config::default().save()?;
            println!("wrote {}", path.display());
        }
        ConfigAction::Set { key, value } => {
            let mut cfg = Config::load()?;
            cfg.set_value(key, value)?;
            cfg.save()?;
            println!("{key} = {value}");
        }
    }
    Ok(())
}
