use crate::analysis::cycles::{CycleAnalyzer, CycleEntry, CycleInsight};
use crate::analysis::usage::UsageFilter;
use crate::commands::timeframe_utils::TimeframeContext;
use crate::config::Config;
use crate::output::table::{ActiveCycleRow, OutputFormat, PastCycleRow, format_number};
use crate::parser::jsonl::UsageData;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use colored::Colorize;

pub struct CyclesCommand {
    pub project: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub active_only: bool,
    pub past_only: bool,
}

impl CyclesCommand {
    pub fn new(
        project: Option<String>,
        since: Option<DateTime<Utc>>,
        until: Option<DateTime<Utc>>,
        active_only: bool,
        past_only: bool,
    ) -> Self {
        Self {
            project,
            since,
            until,
            active_only,
            past_only,
        }
    }

    pub async fn execute(&self, config: &Config) -> Result<String> {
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
            since: self.since,
            until: self.until,
        };

        // Process all files and get enhanced data
        let enhanced_usage_data = context
            .process_jsonl_files(filter.project_name.clone(), false, false, false)
            .context("Failed to process usage files")?;

        // Convert to (UsageData, String) tuples
        let enhanced_data: Vec<(UsageData, String)> = enhanced_usage_data
            .into_iter()
            .map(|eud| (eud.usage_data, eud.project_name))
            .collect();

        if enhanced_data.is_empty() {
            return Ok("No usage data found for the specified criteria.".to_string());
        }

        // Analyze cycles
        let cycle_analyzer = CycleAnalyzer::new();
        let cycles = cycle_analyzer
            .analyze_cycles(enhanced_data, &mut context.pricing_manager)
            .await?;

        if cycles.is_empty() {
            return Ok("No cycles found for the specified criteria.".to_string());
        }

        // Generate output based on flags
        if self.active_only {
            self.render_active_cycles_only(&cycles, config).await
        } else if self.past_only {
            self.render_past_cycles_only(&cycles, config).await
        } else {
            self.render_all_cycles(&cycles, config).await
        }
    }

    async fn render_active_cycles_only(
        &self,
        cycles: &[CycleEntry],
        config: &Config,
    ) -> Result<String> {
        use crate::analysis::cycles::{CycleAnalyzer, CycleEntry};

        // Filter to only active cycles
        let active_cycles: Vec<&CycleInsight> = cycles
            .iter()
            .filter_map(|entry| match entry {
                CycleEntry::Active(insight) => {
                    let elapsed_minutes = (chrono::Utc::now() - insight.cycle_start).num_minutes();
                    if insight.is_active || elapsed_minutes < 10 {
                        Some(insight)
                    } else {
                        None
                    }
                }
                _ => None,
            })
            .collect();

        if active_cycles.is_empty() {
            return Ok("No active cycles found.".to_string());
        }

        let mut output = String::new();

        if config.output.colored {
            output.push_str(&"🔥 Active Cycles\n".bold().to_string());
        } else {
            output.push_str("Active Cycles\n");
        }

        // Convert to table rows
        let rows: Vec<ActiveCycleRow> = active_cycles
            .iter()
            .map(|cycle| self.create_active_cycle_row(cycle, config))
            .collect();

        // Generate table
        output.push_str(&rows.to_table_with_currency_and_color(
            &config.currency.default_currency,
            config.output.decimal_places,
            config.output.colored,
        ));

        // Add plan summary
        let analyzer = CycleAnalyzer::new();
        let (detected_plan, token_limit) = analyzer.detect_plan(cycles, &config.subscription.plan);

        let total_active_tokens: u64 = active_cycles
            .iter()
            .map(|cycle| cycle.total_input_tokens + cycle.total_output_tokens)
            .sum();

        let usage_percentage = (total_active_tokens as f64 / token_limit as f64 * 100.0).min(100.0);
        let remaining_tokens = token_limit.saturating_sub(total_active_tokens);

        output.push_str("\n");

        if config.output.colored {
            output.push_str(&format!(
                "📊 Detected Plan: {} ({}) - {} tokens/cycle\n",
                detected_plan.name().to_uppercase(),
                detected_plan.description(),
                format_number(token_limit)
            ));

            let status_color = if usage_percentage > 90.0 {
                "\x1b[91m" // Red
            } else if usage_percentage > 75.0 {
                "\x1b[93m" // Yellow  
            } else {
                "\x1b[92m" // Green
            };

            output.push_str(&format!(
                "Current Usage: {}{:.1}%\x1b[0m ({} / {} tokens)\n",
                status_color,
                usage_percentage,
                format_number(total_active_tokens),
                format_number(token_limit)
            ));

            if remaining_tokens > 0 {
                output.push_str(&format!(
                    "Remaining: {} tokens ({:.1}% available)\n",
                    format_number(remaining_tokens),
                    100.0 - usage_percentage
                ));
            }
        } else {
            output.push_str(&format!(
                "Detected Plan: {} ({}) - {} tokens/cycle\n",
                detected_plan.name().to_uppercase(),
                detected_plan.description(),
                format_number(token_limit)
            ));

            output.push_str(&format!(
                "Current Usage: {:.1}% ({} / {} tokens)\n",
                usage_percentage,
                format_number(total_active_tokens),
                format_number(token_limit)
            ));

            if remaining_tokens > 0 {
                output.push_str(&format!(
                    "Remaining: {} tokens ({:.1}% available)\n",
                    format_number(remaining_tokens),
                    100.0 - usage_percentage
                ));
            }
        }

        Ok(output)
    }

    async fn render_past_cycles_only(
        &self,
        cycles: &[CycleEntry],
        config: &Config,
    ) -> Result<String> {
        use crate::analysis::cycles::{CycleAnalyzer, CycleEntry};

        // Separate active cycles and inactive gaps
        let (active_cycles, gaps): (Vec<&CycleEntry>, Vec<&CycleEntry>) = cycles
            .iter()
            .partition(|entry| matches!(entry, CycleEntry::Active(_)));

        // Filter to only past cycles (not currently active) and remove empty cycles
        let past_active_cycles: Vec<&CycleEntry> = active_cycles
            .into_iter()
            .filter(|entry| match entry {
                CycleEntry::Active(insight) => {
                    let elapsed_minutes = (chrono::Utc::now() - insight.cycle_start).num_minutes();
                    let is_past = !(insight.is_active || elapsed_minutes < 10);
                    let has_data = {
                        let total_tokens = insight.total_input_tokens + insight.total_output_tokens;
                        // Only include if it has actual tokens (meaningful activity)
                        total_tokens > 0
                    };
                    is_past && has_data
                }
                _ => false,
            })
            .collect();

        if past_active_cycles.is_empty() && gaps.is_empty() {
            return Ok("No past cycles found.".to_string());
        }

        let mut output = String::new();

        if config.output.colored {
            output.push_str(&"📜 Past Cycles\n".bold().to_string());
        } else {
            output.push_str("Past Cycles\n");
        }

        // Display regular past cycles if we have any
        if !past_active_cycles.is_empty() {
            // Limit to recent entries to improve readability (last 30 active entries)
            let display_cycles: Vec<&CycleEntry> = if past_active_cycles.len() > 30 {
                past_active_cycles
                    .iter()
                    .rev()
                    .take(30)
                    .rev()
                    .cloned()
                    .collect()
            } else {
                past_active_cycles.iter().cloned().collect()
            };

            // Convert to table rows
            let rows: Vec<PastCycleRow> = display_cycles
                .iter()
                .map(|cycle| self.create_past_cycle_row(cycle, config))
                .collect();

            // Generate table
            output.push_str(&rows.to_table_with_currency_and_color(
                &config.currency.default_currency,
                config.output.decimal_places,
                config.output.colored,
            ));

            // Add gaps summary if we have any
            if !gaps.is_empty() {
                output.push_str("\n");
                if config.output.colored {
                    output.push_str(&"⏸️ Inactive Periods\n".dimmed().to_string());
                } else {
                    output.push_str("Inactive Periods\n");
                }

                // Show last 10 gaps as simple list
                let recent_gaps: Vec<&CycleEntry> = if gaps.len() > 10 {
                    gaps.iter().rev().take(10).rev().cloned().collect()
                } else {
                    gaps.iter().cloned().collect()
                };

                for gap_entry in recent_gaps {
                    if let CycleEntry::Inactive(gap) = gap_entry {
                        let gap_text = format!(
                            "{} - {} ({}h gap)",
                            gap.start_time.format("%m/%d %I:%M %p"),
                            gap.end_time.format("%m/%d %I:%M %p"),
                            gap.duration_hours as i64
                        );
                        if config.output.colored {
                            output.push_str(&format!("  {}\n", gap_text.dimmed()));
                        } else {
                            output.push_str(&format!("  {}\n", gap_text));
                        }
                    }
                }
            }
        } else if !gaps.is_empty() {
            // Only gaps, no active cycles
            if config.output.colored {
                output.push_str(&"⏸️ Only inactive periods found\n".dimmed().to_string());
            } else {
                output.push_str("Only inactive periods found\n");
            }
        }

        // Add plan summary
        let analyzer = CycleAnalyzer::new();
        let (detected_plan, token_limit) = analyzer.detect_plan(cycles, &config.subscription.plan);

        output.push_str("\n");
        output.push_str(&format!(
            "Detected Plan: {} ({}) - {} tokens/cycle\n",
            detected_plan.name().to_uppercase(),
            detected_plan.description(),
            format_number(token_limit)
        ));

        Ok(output)
    }

    async fn render_all_cycles(&self, cycles: &[CycleEntry], config: &Config) -> Result<String> {
        use crate::analysis::cycles::{CycleAnalyzer, CycleEntry};

        // Create a chronological timeline by combining and sorting all entries
        let mut timeline: Vec<(DateTime<Utc>, &CycleEntry)> = Vec::new();

        for entry in cycles {
            match entry {
                CycleEntry::Active(insight) => {
                    timeline.push((insight.cycle_start, entry));
                }
                CycleEntry::Inactive(gap) => {
                    timeline.push((gap.start_time, entry));
                }
            }
        }

        // Sort by timestamp
        timeline.sort_by(|a, b| a.0.cmp(&b.0));

        // Filter timeline to recent entries and separate active from past
        let mut active_cycles = Vec::new();
        let mut past_entries = Vec::new();

        for (_, entry) in timeline {
            match entry {
                CycleEntry::Active(insight) => {
                    let elapsed_minutes = (chrono::Utc::now() - insight.cycle_start).num_minutes();
                    let is_active = insight.is_active || elapsed_minutes < 10;
                    let has_data = (insight.total_input_tokens + insight.total_output_tokens) > 0;

                    if is_active && has_data {
                        active_cycles.push(entry);
                    } else if !is_active && has_data {
                        past_entries.push(entry);
                    }
                }
                CycleEntry::Inactive(_) => {
                    past_entries.push(entry);
                }
            }
        }

        let mut output = String::new();

        // Header
        if !active_cycles.is_empty() {
            output.push_str(&format!(
                "📊 Claude Code Billing Cycles - {} Active Session{}\n\n",
                active_cycles.len(),
                if active_cycles.len() == 1 { "" } else { "s" }
            ));
        } else {
            output.push_str("📊 Claude Code Billing Cycles\n\n");
        }

        // Show recent timeline (last 15 entries)
        let recent_entries: Vec<&CycleEntry> = if past_entries.len() > 15 {
            past_entries.iter().rev().take(15).rev().cloned().collect()
        } else {
            past_entries.iter().cloned().collect()
        };

        if !recent_entries.is_empty() {
            for entry in recent_entries {
                output.push_str(&self.render_cycle_block(entry, config, false));
            }
        }

        // Show active cycles
        for entry in &active_cycles {
            output.push_str(&self.render_cycle_block(entry, config, true));
        }

        // Add plan summary
        let analyzer = CycleAnalyzer::new();
        let (detected_plan, token_limit) = analyzer.detect_plan(cycles, &config.subscription.plan);

        if !active_cycles.is_empty() {
            let total_active_tokens: u64 = active_cycles
                .iter()
                .filter_map(|entry| match entry {
                    CycleEntry::Active(insight) => {
                        Some(insight.total_input_tokens + insight.total_output_tokens)
                    }
                    _ => None,
                })
                .sum();

            let usage_percentage =
                (total_active_tokens as f64 / token_limit as f64 * 100.0).min(100.0);
            let remaining_tokens = token_limit.saturating_sub(total_active_tokens);

            output.push_str(&self.render_plan_summary(
                &detected_plan,
                token_limit,
                Some((total_active_tokens, usage_percentage, remaining_tokens)),
                config,
            ));
        } else {
            output.push_str(&self.render_plan_summary(&detected_plan, token_limit, None, config));
        }

        Ok(output)
    }

    fn render_cycle_block(&self, entry: &CycleEntry, config: &Config, is_active: bool) -> String {
        match entry {
            CycleEntry::Active(insight) => {
                self.render_active_cycle_block(insight, config, is_active)
            }
            CycleEntry::Inactive(gap) => self.render_gap_block(gap, config),
        }
    }

    fn render_active_cycle_block(
        &self,
        insight: &CycleInsight,
        config: &Config,
        is_active: bool,
    ) -> String {
        let mut output = String::new();

        // Separator line styling
        let (separator_char, separator_color, reset) = if config.output.colored {
            if is_active {
                ("━", "\x1b[92m", "\x1b[0m") // Green for active
            } else {
                ("─", "\x1b[90m", "\x1b[0m") // Gray for past
            }
        } else {
            if is_active {
                ("=", "", "")
            } else {
                ("-", "", "")
            }
        };

        // Header line
        let start_time = insight.cycle_start.format("%m/%d %I:%M %p").to_string();
        let status = if is_active {
            let elapsed = (chrono::Utc::now() - insight.cycle_start).num_minutes();
            if elapsed > 60 {
                format!("ACTIVE ({}h {}m)", elapsed / 60, elapsed % 60)
            } else {
                format!("ACTIVE ({}m)", elapsed)
            }
        } else {
            let duration = (insight.cycle_end - insight.cycle_start).num_minutes();
            if duration > 60 {
                format!("{}h {}m", duration / 60, duration % 60)
            } else {
                format!("{}m", duration)
            }
        };

        let header_content = if is_active && config.output.colored {
            format!(
                "\x1b[93m{}\x1b[0m • \x1b[92m\x1b[1m{}\x1b[0m",
                start_time, status
            )
        } else {
            format!("{} • {}", start_time, status)
        };

        output.push_str(&format!("{}\n", header_content));

        // Models line
        let models = self.format_models_for_cycle(&insight.model_usage, config.output.colored);
        let models_content = format!("Models: {}", models);
        output.push_str(&format!("{}\n", models_content));

        // Tokens and cost line
        let total_tokens = insight.total_input_tokens + insight.total_output_tokens;
        let tokens_str = format_number(total_tokens);
        let cost_str = crate::models::currency::format_currency(
            insight.total_cost,
            &config.currency.default_currency,
            config.output.decimal_places,
        );

        let metrics_content = if is_active && insight.projected_cycle_cost.is_some() {
            let projected_cost = insight.projected_cycle_cost.unwrap();
            let projected_cost_str = crate::models::currency::format_currency(
                projected_cost,
                &config.currency.default_currency,
                config.output.decimal_places,
            );
            if let Some(time_remaining) = insight.time_remaining_minutes {
                let elapsed_minutes = (chrono::Utc::now() - insight.cycle_start).num_minutes();
                if time_remaining > 0 && elapsed_minutes > 0 {
                    let tokens_per_minute = total_tokens as f64 / elapsed_minutes as f64;
                    let projected_tokens =
                        total_tokens as f64 + (tokens_per_minute * time_remaining as f64);
                    format!(
                        "{} → {} tokens • {} → {}",
                        tokens_str,
                        format_number(projected_tokens as u64),
                        cost_str,
                        projected_cost_str
                    )
                } else {
                    format!("{} tokens • {}", tokens_str, cost_str)
                }
            } else {
                format!("{} tokens • {}", tokens_str, cost_str)
            }
        } else {
            format!("{} tokens • {}", tokens_str, cost_str)
        };

        output.push_str(&format!("{}\n", metrics_content));

        // Bottom separator line
        output.push_str(&format!(
            "{}{}{}\n",
            separator_color,
            separator_char.repeat(60),
            reset
        ));

        output
    }

    fn render_gap_block(
        &self,
        gap: &crate::analysis::cycles::InactiveGap,
        config: &Config,
    ) -> String {
        let gap_text = format!(
            "⏸️ {} - {} ({}h inactive)",
            gap.start_time.format("%m/%d %I:%M %p"),
            gap.end_time.format("%m/%d %I:%M %p"),
            gap.duration_hours as i64
        );

        if config.output.colored {
            format!("{}\n", gap_text.dimmed())
        } else {
            format!("{}\n", gap_text)
        }
    }

    fn render_plan_summary(
        &self,
        detected_plan: &crate::analysis::cycles::DetectedPlan,
        token_limit: u64,
        active_info: Option<(u64, f64, u64)>, // (active_tokens, usage_percentage, remaining_tokens)
        config: &Config,
    ) -> String {
        let mut output = String::new();

        output.push_str("\n");

        if config.output.colored {
            output.push_str(&format!(
                "📊 Plan: \x1b[1m{}\x1b[0m ({}) • {} tokens/cycle\n",
                detected_plan.name().to_uppercase(),
                detected_plan.description(),
                format_number(token_limit)
            ));

            if let Some((active_tokens, usage_percentage, remaining_tokens)) = active_info {
                let status_color = if usage_percentage > 90.0 {
                    "\x1b[91m" // Red
                } else if usage_percentage > 75.0 {
                    "\x1b[93m" // Yellow  
                } else {
                    "\x1b[92m" // Green
                };

                output.push_str(&format!(
                    "Usage: {}{:.1}%\x1b[0m ({} / {} tokens) • Remaining: {} tokens\n",
                    status_color,
                    usage_percentage,
                    format_number(active_tokens),
                    format_number(token_limit),
                    format_number(remaining_tokens)
                ));
            }
        } else {
            output.push_str(&format!(
                "Plan: {} ({}) • {} tokens/cycle\n",
                detected_plan.name().to_uppercase(),
                detected_plan.description(),
                format_number(token_limit)
            ));

            if let Some((active_tokens, usage_percentage, remaining_tokens)) = active_info {
                output.push_str(&format!(
                    "Usage: {:.1}% ({} / {} tokens) • Remaining: {} tokens\n",
                    usage_percentage,
                    format_number(active_tokens),
                    format_number(token_limit),
                    format_number(remaining_tokens)
                ));
            }
        }

        output
    }

    fn format_models_for_cycle(
        &self,
        model_usage: &std::collections::HashMap<String, crate::analysis::cycles::CycleModelUsage>,
        colored: bool,
    ) -> String {
        let mut model_keys: Vec<String> = model_usage.keys().cloned().collect();
        model_keys.sort();

        if model_keys.is_empty() {
            "-".to_string()
        } else if model_keys.len() == 1 {
            let name = &model_keys[0];
            if colored {
                if name.contains("opus") {
                    format!("\x1b[93m{}\x1b[0m", name) // Bright yellow for Opus
                } else if name.contains("sonnet") {
                    format!("\x1b[96m{}\x1b[0m", name) // Bright cyan for Sonnet
                } else {
                    name.clone()
                }
            } else {
                name.clone()
            }
        } else {
            let primary_model = &model_keys[0];
            let display_name = if colored {
                if primary_model.contains("opus") {
                    format!("\x1b[93m{}\x1b[0m", primary_model)
                } else if primary_model.contains("sonnet") {
                    format!("\x1b[96m{}\x1b[0m", primary_model)
                } else {
                    primary_model.clone()
                }
            } else {
                primary_model.clone()
            };
            format!("{} (+{})", display_name, model_keys.len() - 1)
        }
    }

    fn create_active_cycle_row(&self, cycle: &CycleInsight, config: &Config) -> ActiveCycleRow {
        let started = cycle.cycle_start.format("%m/%d %I:%M %p").to_string();

        let elapsed_minutes = (chrono::Utc::now() - cycle.cycle_start).num_minutes();
        let status = if config.output.colored {
            format!(
                "ACTIVE ({})",
                if elapsed_minutes > 60 {
                    format!("{}h {}m", elapsed_minutes / 60, elapsed_minutes % 60)
                } else {
                    format!("{}m", elapsed_minutes)
                }
            )
            .green()
            .bold()
            .to_string()
        } else {
            format!(
                "ACTIVE ({})",
                if elapsed_minutes > 60 {
                    format!("{}h {}m", elapsed_minutes / 60, elapsed_minutes % 60)
                } else {
                    format!("{}m", elapsed_minutes)
                }
            )
        };

        let models = self.format_models_for_cycle(&cycle.model_usage, config.output.colored);

        let total_tokens = cycle.total_input_tokens + cycle.total_output_tokens;
        let tokens_projection = if let Some(time_remaining) = cycle.time_remaining_minutes {
            if time_remaining > 0 && elapsed_minutes > 0 {
                let tokens_per_minute = total_tokens as f64 / elapsed_minutes as f64;
                let projected_tokens =
                    total_tokens as f64 + (tokens_per_minute * time_remaining as f64);
                format!(
                    "{} → {}",
                    format_number(total_tokens),
                    format_number(projected_tokens as u64)
                )
            } else {
                format!("{} (complete)", format_number(total_tokens))
            }
        } else {
            format!("{} (on track)", format_number(total_tokens))
        };

        let cost_projection = if let Some(projected_cost) = cycle.projected_cycle_cost {
            format!(
                "{} → {}",
                crate::models::currency::format_currency(
                    cycle.total_cost,
                    &config.currency.default_currency,
                    config.output.decimal_places
                ),
                crate::models::currency::format_currency(
                    projected_cost,
                    &config.currency.default_currency,
                    config.output.decimal_places
                )
            )
        } else {
            format!(
                "{} (on track)",
                crate::models::currency::format_currency(
                    cycle.total_cost,
                    &config.currency.default_currency,
                    config.output.decimal_places
                )
            )
        };

        ActiveCycleRow {
            started,
            status,
            models,
            tokens_projection,
            cost_projection,
        }
    }

    fn create_past_cycle_row(&self, entry: &CycleEntry, config: &Config) -> PastCycleRow {
        match entry {
            CycleEntry::Active(insight) => {
                let date = insight.cycle_start.format("%m/%d %I:%M %p").to_string();

                let duration = {
                    let duration_mins = (insight.cycle_end - insight.cycle_start).num_minutes();
                    if duration_mins > 60 {
                        format!("{}h {}m", duration_mins / 60, duration_mins % 60)
                    } else {
                        format!("{}m", duration_mins)
                    }
                };

                let models = if insight.model_usage.is_empty() {
                    "-".to_string()
                } else {
                    self.format_models_for_cycle(&insight.model_usage, config.output.colored)
                };

                let total_tokens = insight.total_input_tokens + insight.total_output_tokens;
                let tokens = if total_tokens == 0 {
                    "-".to_string()
                } else {
                    format_number(total_tokens)
                };

                let cost = if insight.total_cost == 0.0 {
                    "-".to_string()
                } else {
                    crate::models::currency::format_currency(
                        insight.total_cost,
                        &config.currency.default_currency,
                        config.output.decimal_places,
                    )
                };

                PastCycleRow {
                    date,
                    duration,
                    models,
                    tokens,
                    cost,
                }
            }
            CycleEntry::Inactive(gap) => {
                let date = format!(
                    "{} - {}",
                    gap.start_time.format("%m/%d %I:%M %p"),
                    gap.end_time.format("%m/%d %I:%M %p")
                );
                let (date_str, duration, models, tokens, cost) = if config.output.colored {
                    (
                        date.dimmed().to_string(),
                        format!("{}h (gap)", gap.duration_hours as i64)
                            .dimmed()
                            .to_string(),
                        "-".dimmed().to_string(),
                        "-".dimmed().to_string(),
                        "-".dimmed().to_string(),
                    )
                } else {
                    (
                        date,
                        format!("{}h (gap)", gap.duration_hours as i64),
                        "-".to_string(),
                        "-".to_string(),
                        "-".to_string(),
                    )
                };

                PastCycleRow {
                    date: date_str,
                    duration,
                    models,
                    tokens,
                    cost,
                }
            }
        }
    }
}
