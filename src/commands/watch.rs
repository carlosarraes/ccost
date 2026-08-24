use crate::analysis::cycles::{CycleAnalyzer, CycleEntry, CycleInsight};
use crate::analysis::usage::UsageFilter;
use crate::commands::timeframe_utils::TimeframeContext;
use crate::config::Config;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use crossterm::{
    cursor, execute,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{self, Clear, ClearType},
};
use std::io::{Write, stdout};
use std::time::{Duration, Instant};
use tokio::signal;

pub struct WatchCommand {
    pub project: Option<String>,
    pub interval: u64,
    pub once: bool,
}

impl WatchCommand {
    pub fn new(project: Option<String>, interval: u64, once: bool) -> Self {
        Self {
            project,
            interval,
            once,
        }
    }

    pub async fn execute(&self, config: &Config) -> Result<()> {
        if self.once {
            // For single-shot mode, don't need raw mode or terminal control
            self.render_dashboard_once(config).await?;
        } else {
            // Enable raw mode for terminal control only for interactive mode
            if terminal::enable_raw_mode().is_err() {
                // Fallback for non-interactive environments
                eprintln!("Warning: Cannot enable raw mode. Running in fallback mode.");
                return self.render_dashboard_once(config).await;
            }

            // Ensure we clean up on exit
            let _cleanup = CleanupGuard;
            self.run_dashboard_loop(config).await?;
        }

        Ok(())
    }

    async fn render_dashboard_once(&self, config: &Config) -> Result<()> {
        let dashboard_data = self.fetch_dashboard_data(config).await?;
        self.render_dashboard_simple(&dashboard_data, config)?;
        Ok(())
    }

    async fn run_dashboard_loop(&self, config: &Config) -> Result<()> {
        let mut last_update = Instant::now();
        let refresh_duration = Duration::from_secs(self.interval);

        // Initial clear and render
        let dashboard_data = self.fetch_dashboard_data(config).await?;
        let mut out = stdout();
        execute!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
        self.render_dashboard_content(&dashboard_data, config, &mut out)?;
        out.flush()?;

        loop {
            // Use shorter poll timeout for better SSH compatibility
            let poll_timeout = Duration::from_millis(50);

            // Check for Ctrl+C signal with select!
            tokio::select! {
                _ = signal::ctrl_c() => {
                    break;
                }
                _ = tokio::time::sleep(Duration::from_millis(1)) => {
                    // Continue with normal loop
                }
            }

            // Check for keyboard input and terminal events
            if crossterm::event::poll(poll_timeout)? {
                match crossterm::event::read()? {
                    crossterm::event::Event::Key(key) => {
                        match key.code {
                            crossterm::event::KeyCode::Char('q')
                            | crossterm::event::KeyCode::Esc
                            | crossterm::event::KeyCode::Char('c') => {
                                break;
                            }
                            crossterm::event::KeyCode::Char('r') => {
                                // Force refresh
                                last_update = Instant::now() - refresh_duration;
                            }
                            _ => {}
                        }
                    }
                    crossterm::event::Event::Resize(_, _) => {
                        // Force refresh on terminal resize
                        last_update = Instant::now() - refresh_duration;
                    }
                    _ => {}
                }
            }

            // Check if it's time to refresh - use more precise timing for SSH
            let elapsed = last_update.elapsed();
            if elapsed >= refresh_duration {
                let dashboard_data = self.fetch_dashboard_data(config).await?;
                // Clear screen and redraw from top
                let mut out = stdout();
                execute!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
                self.render_dashboard_content(&dashboard_data, config, &mut out)?;
                out.flush()?;
                last_update = Instant::now();
            }

            // Shorter sleep for better responsiveness over SSH
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        Ok(())
    }

    async fn fetch_dashboard_data(&self, config: &Config) -> Result<DashboardData> {
        let mut context = TimeframeContext::new(
            &config.timezone.timezone,
            config.timezone.daily_cutoff_hour,
            &config.output.date_format,
        )
        .await?;

        // Create usage filter
        let filter = UsageFilter {
            project_name: self.project.clone(),
            model_name: None,
            since: None,
            until: None,
        };

        // Process all files and get enhanced data
        let enhanced_usage_data = context
            .process_jsonl_files(filter.project_name.clone(), false, false, false)
            .context("Failed to process usage files")?;

        // Convert to (UsageData, String) tuples
        let enhanced_data: Vec<(crate::parser::jsonl::UsageData, String)> = enhanced_usage_data
            .into_iter()
            .map(|eud| (eud.usage_data, eud.project_name))
            .collect();

        if enhanced_data.is_empty() {
            return Ok(DashboardData {
                active_cycles: Vec::new(),
                plan_name: config.subscription.plan.clone(),
                token_limit: 35_000,
                total_active_tokens: 0,
                total_active_cost: 0.0,
                projected_total_cost: 0.0,
                usage_percentage: 0.0,
                remaining_tokens: 35_000,
                last_updated: Utc::now(),
            });
        }

        // Analyze cycles
        let cycle_analyzer = CycleAnalyzer::new();
        let cycles = cycle_analyzer
            .analyze_cycles(enhanced_data, &mut context.pricing_manager)
            .await?;

        // Filter to only active cycles
        let active_cycles: Vec<&CycleInsight> = cycles
            .iter()
            .filter_map(|entry| match entry {
                CycleEntry::Active(insight) => {
                    let elapsed_minutes = (Utc::now() - insight.cycle_start).num_minutes();
                    if insight.is_active || elapsed_minutes < 10 {
                        Some(insight)
                    } else {
                        None
                    }
                }
                _ => None,
            })
            .collect();

        // Get plan information
        let (detected_plan, token_limit) =
            cycle_analyzer.detect_plan(&cycles, &config.subscription.plan);

        // Calculate totals
        let total_active_tokens: u64 = active_cycles
            .iter()
            .map(|cycle| cycle.total_input_tokens + cycle.total_output_tokens)
            .sum();

        let total_active_cost: f64 = active_cycles.iter().map(|cycle| cycle.total_cost).sum();

        let projected_total_cost: f64 = active_cycles
            .iter()
            .map(|cycle| cycle.projected_cycle_cost.unwrap_or(cycle.total_cost))
            .sum();

        let usage_percentage = (total_active_tokens as f64 / token_limit as f64 * 100.0).min(100.0);
        let remaining_tokens = token_limit.saturating_sub(total_active_tokens);

        Ok(DashboardData {
            active_cycles: active_cycles.into_iter().cloned().collect(),
            plan_name: detected_plan.name().to_string(),
            token_limit,
            total_active_tokens,
            total_active_cost,
            projected_total_cost,
            usage_percentage,
            remaining_tokens,
            last_updated: Utc::now(),
        })
    }

    fn render_dashboard_simple(&self, data: &DashboardData, config: &Config) -> Result<()> {
        // Simple rendering without terminal control - just print to stdout
        self.print_header(data, config);

        if !data.active_cycles.is_empty() {
            self.print_active_sessions(data, config);
        } else {
            println!("│ No active sessions found                                     │");
        }

        self.print_plan_overview(data, config);
        Ok(())
    }

    fn render_dashboard_content(
        &self,
        data: &DashboardData,
        config: &Config,
        stdout: &mut std::io::Stdout,
    ) -> Result<()> {
        // Dashboard header
        self.render_header(data, config, stdout)?;

        // Active sessions section
        if !data.active_cycles.is_empty() {
            self.render_active_sessions(data, config, stdout)?;
        } else {
            self.render_no_active_sessions(config, stdout)?;
        }

        // Plan overview section
        self.render_plan_overview(data, config, stdout)?;

        // Footer
        if !self.once {
            self.render_footer(config, stdout)?;
        }

        Ok(())
    }

    fn render_header(
        &self,
        data: &DashboardData,
        config: &Config,
        stdout: &mut std::io::Stdout,
    ) -> Result<()> {
        let updated_time = data.last_updated.format("%I:%M:%S %p");

        if config.output.colored {
            execute!(
                stdout,
                SetForegroundColor(Color::Cyan),
                Print("🔥 Claude Usage Dashboard\n"),
                ResetColor
            )?;

            execute!(
                stdout,
                Print("Plan: "),
                SetForegroundColor(Color::Yellow),
                Print(data.plan_name.to_uppercase()),
                ResetColor,
                Print(" • Active Sessions: "),
                SetForegroundColor(Color::Green),
                Print(data.active_cycles.len()),
                ResetColor,
                Print(" • Updated: "),
                SetForegroundColor(Color::White),
                Print(format!("{}\n", updated_time)),
                ResetColor,
            )?;
        } else {
            execute!(
                stdout,
                Print("Claude Usage Dashboard\n"),
                Print(format!(
                    "Plan: {} • Active Sessions: {} • Updated: {}\n",
                    data.plan_name.to_uppercase(),
                    data.active_cycles.len(),
                    updated_time
                )),
            )?;
        }

        execute!(stdout, Print("\n"))?; // Extra line for spacing
        Ok(())
    }

    fn render_active_sessions(
        &self,
        data: &DashboardData,
        config: &Config,
        stdout: &mut std::io::Stdout,
    ) -> Result<()> {
        for (i, cycle) in data.active_cycles.iter().enumerate() {
            self.render_session_block(cycle, i + 1, data.token_limit, config, stdout)?;
        }

        Ok(())
    }

    fn render_session_block(
        &self,
        cycle: &CycleInsight,
        _session_num: usize,
        token_limit: u64,
        config: &Config,
        stdout: &mut std::io::Stdout,
    ) -> Result<()> {
        let start_time = cycle.cycle_start.format("%m/%d %I:%M %p");
        let elapsed = (Utc::now() - cycle.cycle_start).num_minutes();
        let status = if elapsed > 60 {
            format!("ACTIVE ({}h {}m)", elapsed / 60, elapsed % 60)
        } else {
            format!("ACTIVE ({}m)", elapsed)
        };

        let models = if cycle.model_usage.is_empty() {
            "No models".to_string()
        } else {
            cycle.model_usage.keys().next().unwrap().clone()
        };

        let current_tokens = cycle.total_input_tokens + cycle.total_output_tokens;
        let projected_tokens = if let Some(time_remaining) = cycle.time_remaining_minutes {
            if time_remaining > 0 && elapsed > 0 {
                let tokens_per_minute = current_tokens as f64 / elapsed as f64;
                let projected = current_tokens as f64 + (tokens_per_minute * time_remaining as f64);
                Some(projected as u64)
            } else {
                None
            }
        } else {
            None
        };

        let current_cost = cycle.total_cost;
        let projected_cost = cycle.projected_cycle_cost.unwrap_or(current_cost);

        let usage_percentage = (current_tokens as f64 / token_limit as f64 * 100.0).min(100.0);

        // Header line with time and status
        if config.output.colored {
            execute!(
                stdout,
                SetForegroundColor(Color::Yellow),
                Print(format!("{}", start_time)),
                ResetColor,
                Print(" • "),
                SetForegroundColor(Color::Green),
                Print(format!("{}", status)),
                ResetColor,
                Print("\n"),
            )?;
        } else {
            execute!(stdout, Print(format!("{} • {}\n", start_time, status)),)?;
        }

        // Models line
        if config.output.colored {
            execute!(
                stdout,
                Print("Models: "),
                SetForegroundColor(Color::Cyan),
                Print(format!("{}\n", models)),
                ResetColor,
            )?;
        } else {
            execute!(stdout, Print(format!("Models: {}\n", models)),)?;
        }

        // Tokens and cost line
        let tokens_display = if let Some(proj_tokens) = projected_tokens {
            format!(
                "{} → {} tokens",
                self.format_number(current_tokens),
                self.format_number(proj_tokens)
            )
        } else {
            format!("{} tokens", self.format_number(current_tokens))
        };

        let cost_display = format!("${:.2} → ${:.2}", current_cost, projected_cost);
        execute!(
            stdout,
            Print(format!("{} • {}\n", tokens_display, cost_display)),
        )?;

        // Progress bar without borders
        let progress_bar = self.create_simple_progress_bar(usage_percentage, 50);
        execute!(
            stdout,
            Print(format!("{} {:.1}%\n", progress_bar, usage_percentage)),
        )?;

        // Separator line for next session
        if config.output.colored {
            execute!(
                stdout,
                SetForegroundColor(Color::Green),
                Print("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n"),
                ResetColor,
            )?;
        } else {
            execute!(
                stdout,
                Print("────────────────────────────────────────────────────────\n"),
            )?;
        }
        Ok(())
    }

    fn render_no_active_sessions(
        &self,
        config: &Config,
        stdout: &mut std::io::Stdout,
    ) -> Result<()> {
        if config.output.colored {
            execute!(
                stdout,
                SetForegroundColor(Color::DarkGrey),
                Print("No active sessions found\n"),
                ResetColor,
            )?;
        } else {
            execute!(stdout, Print("No active sessions found\n"),)?;
        }
        Ok(())
    }

    fn render_plan_overview(
        &self,
        data: &DashboardData,
        config: &Config,
        stdout: &mut std::io::Stdout,
    ) -> Result<()> {
        execute!(stdout, Print("\n"))?; // Extra spacing

        if config.output.colored {
            execute!(
                stdout,
                SetForegroundColor(Color::Cyan),
                Print("📊 Plan Overview\n"),
                ResetColor,
            )?;
        } else {
            execute!(stdout, Print("Plan Overview\n"))?;
        }

        let total_display = format!(
            "Total Active: {} / {} tokens ({:.1}%)",
            self.format_number(data.total_active_tokens),
            self.format_number(data.token_limit),
            data.usage_percentage
        );

        let remaining_display = format!(
            "Remaining: {} tokens • Cost: ${:.2} → ${:.2}",
            self.format_number(data.remaining_tokens),
            data.total_active_cost,
            data.projected_total_cost
        );

        execute!(
            stdout,
            Print(format!("{}\n", total_display)),
            Print(format!("{}\n", remaining_display)),
        )?;

        // Overall progress bar without borders
        let overall_progress = self.create_simple_progress_bar(data.usage_percentage, 60);
        execute!(
            stdout,
            Print(format!(
                "{} {:.1}%\n",
                overall_progress, data.usage_percentage
            )),
        )?;

        Ok(())
    }

    fn render_footer(&self, config: &Config, stdout: &mut std::io::Stdout) -> Result<()> {
        execute!(stdout, Print("\n"))?; // Extra spacing

        if config.output.colored {
            execute!(
                stdout,
                SetForegroundColor(Color::DarkGrey),
                Print("Press 'q'/Ctrl+C to quit, 'r' to refresh now\n"),
                ResetColor
            )?;
        } else {
            execute!(
                stdout,
                Print("Press 'q'/Ctrl+C to quit, 'r' to refresh now\n")
            )?;
        }
        Ok(())
    }

    fn format_number(&self, num: u64) -> String {
        if num >= 1_000_000 {
            format!("{:.1}M", num as f64 / 1_000_000.0)
        } else if num >= 1_000 {
            format!("{:.1}K", num as f64 / 1_000.0)
        } else {
            num.to_string()
        }
    }

    fn print_header(&self, data: &DashboardData, config: &Config) {
        let updated_time = data.last_updated.format("%I:%M:%S %p");

        if config.output.colored {
            use colored::*;
            colored::control::set_override(true); // Force colors even when piped
            println!("{}", "🔥 Claude Usage Dashboard".cyan());
            println!(
                "Plan: {} • Active Sessions: {} • Updated: {}",
                data.plan_name.to_uppercase().yellow(),
                data.active_cycles.len().to_string().green(),
                updated_time.to_string().white()
            );
        } else {
            println!("🔥 Claude Usage Dashboard");
            println!(
                "Plan: {} • Active Sessions: {} • Updated: {}",
                data.plan_name.to_uppercase(),
                data.active_cycles.len(),
                updated_time
            );
        }
        println!(); // Extra line for spacing
    }

    fn print_active_sessions(&self, data: &DashboardData, config: &Config) {
        for (i, cycle) in data.active_cycles.iter().enumerate() {
            self.print_session_block(cycle, i + 1, data.token_limit, config);
        }
    }

    fn print_session_block(
        &self,
        cycle: &CycleInsight,
        _session_num: usize,
        token_limit: u64,
        config: &Config,
    ) {
        let start_time = cycle.cycle_start.format("%m/%d %I:%M %p");
        let elapsed = (Utc::now() - cycle.cycle_start).num_minutes();
        let status = if elapsed > 60 {
            format!("ACTIVE ({}h {}m)", elapsed / 60, elapsed % 60)
        } else {
            format!("ACTIVE ({}m)", elapsed)
        };

        let models = if cycle.model_usage.is_empty() {
            "claude-sonnet-4-20250514".to_string()
        } else {
            cycle.model_usage.keys().next().unwrap().clone()
        };

        let current_tokens = cycle.total_input_tokens + cycle.total_output_tokens;
        let projected_tokens = if let Some(time_remaining) = cycle.time_remaining_minutes {
            if time_remaining > 0 && elapsed > 0 {
                let tokens_per_minute = current_tokens as f64 / elapsed as f64;
                let projected = current_tokens as f64 + (tokens_per_minute * time_remaining as f64);
                Some(projected as u64)
            } else {
                None
            }
        } else {
            None
        };

        let current_cost = cycle.total_cost;
        let projected_cost = cycle.projected_cycle_cost.unwrap_or(current_cost);
        let usage_percentage = (current_tokens as f64 / token_limit as f64 * 100.0).min(100.0);

        if config.output.colored {
            use colored::*;
            colored::control::set_override(true); // Force colors even when piped
            println!("{} • {}", start_time.to_string().yellow(), status.green());
            println!("Models: {}", models.cyan());
        } else {
            println!("{} • {}", start_time, status);
            println!("Models: {}", models);
        }

        let tokens_display = if let Some(proj_tokens) = projected_tokens {
            format!(
                "{} → {} tokens",
                self.format_number(current_tokens),
                self.format_number(proj_tokens)
            )
        } else {
            format!("{} tokens", self.format_number(current_tokens))
        };

        let cost_display = format!("${:.2} → ${:.2}", current_cost, projected_cost);
        println!("{} • {}", tokens_display, cost_display);

        let progress_bar =
            self.create_colored_progress_bar(usage_percentage, 50, config.output.colored);
        println!("{} {:.1}%", progress_bar, usage_percentage);

        if config.output.colored {
            use colored::*;
            colored::control::set_override(true); // Force colors even when piped
            println!(
                "{}",
                "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".green()
            );
        } else {
            println!("────────────────────────────────────────────────────────");
        }
    }

    fn print_plan_overview(&self, data: &DashboardData, config: &Config) {
        println!();

        if config.output.colored {
            use colored::*;
            colored::control::set_override(true); // Force colors even when piped
            println!("{}", "📊 Plan Overview".cyan());
        } else {
            println!("📊 Plan Overview");
        }

        let total_display = format!(
            "Total Active: {} / {} tokens ({:.1}%)",
            self.format_number(data.total_active_tokens),
            self.format_number(data.token_limit),
            data.usage_percentage
        );

        let remaining_display = format!(
            "Remaining: {} tokens • Cost: ${:.2} → ${:.2}",
            self.format_number(data.remaining_tokens),
            data.total_active_cost,
            data.projected_total_cost
        );

        println!("{}", total_display);
        println!("{}", remaining_display);

        let overall_progress =
            self.create_colored_progress_bar(data.usage_percentage, 60, config.output.colored);
        println!("{} {:.1}%", overall_progress, data.usage_percentage);
    }

    fn create_simple_progress_bar(&self, percentage: f64, width: usize) -> String {
        let filled_width = ((percentage / 100.0) * width as f64) as usize;
        let filled = "█".repeat(filled_width);
        let empty = "░".repeat(width - filled_width);
        format!("{}{}", filled, empty)
    }

    fn create_colored_progress_bar(&self, percentage: f64, width: usize, colored: bool) -> String {
        let filled_width = ((percentage / 100.0) * width as f64) as usize;
        let filled = "█".repeat(filled_width);
        let empty = "░".repeat(width - filled_width);

        if colored {
            use colored::*;
            colored::control::set_override(true); // Force colors even when piped
            let colored_filled = if percentage > 90.0 {
                filled.red()
            } else if percentage > 75.0 {
                filled.yellow()
            } else {
                filled.green()
            };
            format!("{}{}", colored_filled, empty)
        } else {
            format!("{}{}", filled, empty)
        }
    }
}

#[derive(Debug, Clone)]
pub struct DashboardData {
    pub active_cycles: Vec<CycleInsight>,
    pub plan_name: String,
    pub token_limit: u64,
    pub total_active_tokens: u64,
    pub total_active_cost: f64,
    pub projected_total_cost: f64,
    pub usage_percentage: f64,
    pub remaining_tokens: u64,
    pub last_updated: DateTime<Utc>,
}

// Cleanup guard to ensure terminal is restored
struct CleanupGuard;

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(stdout(), cursor::Show);
    }
}
