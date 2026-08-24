// ccost: Claude Cost Tracking Tool
//
// No additional analysis imports needed in main.rs
use clap::Parser;
use config::Config;

// Module declarations
mod analysis;
mod cli;
mod commands;
mod config;
mod core;
mod models;
mod output;
mod parser;
mod utils;

// Import CLI types and commands
use cli::args::{Cli, Commands};
use commands::config::handle_config_action;
use commands::cycles::CyclesCommand;
use commands::daily::handle_daily_command;
use commands::projects::handle_projects_command;
use commands::sessions::SessionsCommand;
use commands::this_month::handle_this_month_command;
use commands::this_week::handle_this_week_command;
use commands::today::handle_today_command;
use commands::usage::handle_usage_command;
use commands::watch::WatchCommand;
use commands::yesterday::handle_yesterday_command;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Load configuration
    let config = match Config::load() {
        Ok(config) => config,
        Err(e) => {
            eprintln!("Error: Failed to load configuration: {e}");
            std::process::exit(1);
        }
    };

    // Determine final currency (CLI override takes precedence)
    let target_currency = cli
        .currency
        .as_ref()
        .unwrap_or(&config.currency.default_currency);

    // Determine final colored setting (CLI override takes precedence)
    let colored = cli.colored || config.output.colored;

    match cli.command {
        Some(Commands::Today { project }) => {
            handle_today_command(
                project,
                cli.since.clone(),
                cli.until.clone(),
                cli.model.clone(),
                target_currency,
                config.output.decimal_places,
                cli.json,
                cli.verbose,
                colored,
                cli.hidden,
                &config.timezone.timezone,
                config.timezone.daily_cutoff_hour,
                &config.output.date_format,
            )
            .await?;
        }
        Some(Commands::Yesterday { project }) => {
            handle_yesterday_command(
                project,
                cli.since.clone(),
                cli.until.clone(),
                cli.model.clone(),
                target_currency,
                config.output.decimal_places,
                cli.json,
                cli.verbose,
                colored,
                cli.hidden,
                &config.timezone.timezone,
                config.timezone.daily_cutoff_hour,
                &config.output.date_format,
            )
            .await?;
        }
        Some(Commands::ThisWeek { project }) => {
            handle_this_week_command(
                project,
                cli.since.clone(),
                cli.until.clone(),
                cli.model.clone(),
                target_currency,
                config.output.decimal_places,
                cli.json,
                cli.verbose,
                colored,
                cli.hidden,
                &config.timezone.timezone,
                config.timezone.daily_cutoff_hour,
                &config.output.date_format,
            )
            .await?;
        }
        Some(Commands::ThisMonth { project }) => {
            handle_this_month_command(
                project,
                cli.since.clone(),
                cli.until.clone(),
                cli.model.clone(),
                target_currency,
                config.output.decimal_places,
                cli.json,
                cli.verbose,
                colored,
                cli.hidden,
                &config.timezone.timezone,
                config.timezone.daily_cutoff_hour,
                &config.output.date_format,
            )
            .await?;
        }
        Some(Commands::Daily { project, days }) => {
            handle_daily_command(
                days,
                project,
                cli.since.clone(),
                cli.until.clone(),
                cli.model.clone(),
                target_currency,
                config.output.decimal_places,
                cli.json,
                cli.verbose,
                colored,
                cli.hidden,
                &config.timezone.timezone,
                config.timezone.daily_cutoff_hour,
                &config.output.date_format,
            )
            .await?;
        }
        Some(Commands::Projects { projects }) => {
            handle_projects_command(
                projects,
                target_currency,
                config.output.decimal_places,
                cli.json,
                cli.verbose,
                colored,
                cli.hidden,
            )
            .await?;
        }
        Some(Commands::Sessions { project }) => {
            let since = cli.since.clone().and_then(|s| {
                chrono::DateTime::parse_from_rfc3339(&format!("{}T00:00:00Z", s))
                    .map(|dt| dt.with_timezone(&chrono::Utc))
                    .ok()
            });
            let until = cli.until.clone().and_then(|s| {
                chrono::DateTime::parse_from_rfc3339(&format!("{}T23:59:59Z", s))
                    .map(|dt| dt.with_timezone(&chrono::Utc))
                    .ok()
            });

            let mut config_with_overrides = config.clone();
            config_with_overrides.currency.default_currency = target_currency.clone();
            config_with_overrides.output.colored = colored;
            if cli.json {
                config_with_overrides.output.format = "json".to_string();
            }

            let sessions_command = SessionsCommand::new(project, since, until);
            let result = sessions_command.execute(&config_with_overrides).await?;
            println!("{}", result);
        }
        Some(Commands::Cycles {
            project,
            active,
            past,
            projections: _,
        }) => {
            let since = cli.since.clone().and_then(|s| {
                chrono::DateTime::parse_from_rfc3339(&format!("{}T00:00:00Z", s))
                    .map(|dt| dt.with_timezone(&chrono::Utc))
                    .ok()
            });
            let until = cli.until.clone().and_then(|s| {
                chrono::DateTime::parse_from_rfc3339(&format!("{}T23:59:59Z", s))
                    .map(|dt| dt.with_timezone(&chrono::Utc))
                    .ok()
            });

            let mut config_with_overrides = config.clone();
            config_with_overrides.currency.default_currency = target_currency.clone();
            config_with_overrides.output.colored = colored;
            if cli.json {
                config_with_overrides.output.format = "json".to_string();
            }

            let cycles_command = CyclesCommand::new(project, since, until, active, past);
            let result = cycles_command.execute(&config_with_overrides).await?;
            println!("{}", result);
        }
        Some(Commands::Watch {
            project,
            interval,
            once,
        }) => {
            let mut config_with_overrides = config.clone();
            config_with_overrides.currency.default_currency = target_currency.clone();
            config_with_overrides.output.colored = colored;

            let watch_command = WatchCommand::new(project, interval, once);
            watch_command.execute(&config_with_overrides).await?;
        }
        Some(Commands::Config { action }) => {
            handle_config_action(action, cli.json);
        }
        None => {
            // Default behavior: show overall usage summary
            handle_usage_command(
                None,
                cli.model.clone(),
                cli.since.clone(),
                cli.until.clone(),
                cli.model.clone(),
                target_currency,
                config.output.decimal_places,
                cli.json,
                cli.verbose,
                colored,
                cli.hidden,
                &config.timezone.timezone,
                config.timezone.daily_cutoff_hour,
                &config.output.date_format,
            )
            .await?;
        }
    }
    Ok(())
}
