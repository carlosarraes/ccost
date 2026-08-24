use crate::parser::jsonl::UsageData;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub enum DetectedPlan {
    Pro,    // ~7,000 tokens per cycle
    Max5,   // ~35,000 tokens per cycle
    Max20,  // ~140,000 tokens per cycle
    Custom, // Custom limit based on usage patterns
}

impl DetectedPlan {
    pub fn name(&self) -> &str {
        match self {
            DetectedPlan::Pro => "pro",
            DetectedPlan::Max5 => "max5",
            DetectedPlan::Max20 => "max20",
            DetectedPlan::Custom => "custom",
        }
    }

    pub fn description(&self) -> &str {
        match self {
            DetectedPlan::Pro => "Light usage, testing",
            DetectedPlan::Max5 => "Regular development",
            DetectedPlan::Max20 => "Heavy usage, large projects",
            DetectedPlan::Custom => "Custom limit based on usage",
        }
    }

    pub fn token_limit(&self) -> u64 {
        match self {
            DetectedPlan::Pro => 7_000,
            DetectedPlan::Max5 => 35_000,
            DetectedPlan::Max20 => 140_000,
            DetectedPlan::Custom => 0, // Will be calculated dynamically
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub enum CycleEntry {
    Active(CycleInsight),
    Inactive(InactiveGap),
}

#[derive(Debug, Clone, Serialize)]
pub struct InactiveGap {
    pub start_time: DateTime<Utc>,
    pub end_time: DateTime<Utc>,
    pub duration_hours: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CycleInsight {
    pub cycle_id: String,
    pub project_name: String,
    pub cycle_start: DateTime<Utc>,
    pub cycle_end: DateTime<Utc>,
    pub is_active: bool,
    pub message_count: u64,
    pub total_cost: f64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_creation_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub model_usage: HashMap<String, CycleModelUsage>,
    pub burn_rate_tokens_per_hour: f64,
    pub burn_rate_cost_per_hour: f64,
    pub projected_cycle_cost: Option<f64>,
    pub time_remaining_minutes: Option<i64>,
    pub utilization_percentage: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CycleModelUsage {
    pub model_name: String,
    pub message_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: f64,
    pub cost_percentage: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CycleInsightList(pub Vec<CycleEntry>);

// Note: CycleInsightList is no longer used - replaced with separate table implementations

pub struct CycleAnalyzer {
    cycle_duration_hours: i64,
}

impl CycleAnalyzer {
    pub fn new() -> Self {
        Self {
            cycle_duration_hours: 5, // Claude's 5-hour billing cycles
        }
    }

    pub fn detect_plan(&self, cycles: &[CycleEntry], config_plan: &str) -> (DetectedPlan, u64) {
        // Get ALL cycles to understand usage patterns
        let all_cycles: Vec<&CycleInsight> = cycles
            .iter()
            .filter_map(|entry| match entry {
                CycleEntry::Active(insight) => Some(insight),
                CycleEntry::Inactive(_) => None, // Don't include gaps
            })
            .collect();

        // Use config plan first, only auto-detect if "auto" is specified
        let detected_plan = match config_plan {
            "pro" => DetectedPlan::Pro,
            "max5" => DetectedPlan::Max5,
            "max20" => DetectedPlan::Max20,
            "auto" => {
                // Only do auto-detection if explicitly requested in config
                if all_cycles.is_empty() {
                    return (DetectedPlan::Max5, DetectedPlan::Max5.token_limit());
                }

                // Get token usage for meaningful cycles (filter out very small ones)
                let mut token_usages: Vec<u64> = all_cycles
                    .iter()
                    .map(|cycle| cycle.total_input_tokens + cycle.total_output_tokens)
                    .filter(|&tokens| tokens > 100) // Filter out very small cycles
                    .collect();

                if token_usages.is_empty() {
                    return (DetectedPlan::Max5, DetectedPlan::Max5.token_limit());
                }

                token_usages.sort();
                let max_tokens = *token_usages.last().unwrap();

                // Conservative auto-detection based on actual usage
                if max_tokens > 140_000 {
                    DetectedPlan::Custom
                } else if max_tokens > 35_000 {
                    DetectedPlan::Max20
                } else if max_tokens > 7_000 {
                    DetectedPlan::Max5
                } else {
                    DetectedPlan::Pro
                }
            }
            _ => {
                // Invalid plan in config, default to max5
                DetectedPlan::Max5
            }
        };

        // Calculate token limit
        let token_limit = match detected_plan {
            DetectedPlan::Custom => {
                // For custom (only from auto-detection), calculate from max usage
                if all_cycles.is_empty() {
                    35_000 // Fallback to max5 limit
                } else {
                    let token_usages: Vec<u64> = all_cycles
                        .iter()
                        .map(|cycle| cycle.total_input_tokens + cycle.total_output_tokens)
                        .filter(|&tokens| tokens > 100)
                        .collect();

                    if let Some(&max_tokens) = token_usages.iter().max() {
                        (max_tokens as f64 * 1.2) as u64 // 20% buffer
                    } else {
                        35_000 // Fallback
                    }
                }
            }
            _ => detected_plan.token_limit(),
        };

        (detected_plan, token_limit)
    }

    pub async fn analyze_cycles(
        &self,
        enhanced_data: Vec<(UsageData, String)>,
        pricing_manager: &mut crate::models::PricingManager,
    ) -> Result<Vec<CycleEntry>> {
        if enhanced_data.is_empty() {
            return Ok(Vec::new());
        }

        // Group messages by project first
        let mut project_messages: HashMap<String, Vec<UsageData>> = HashMap::new();

        for (message, project_name) in enhanced_data {
            project_messages
                .entry(project_name)
                .or_default()
                .push(message);
        }

        let mut all_cycles = Vec::new();

        // Analyze cycles for each project
        for (project_name, messages) in project_messages {
            let mut project_cycles = self
                .identify_cycles_for_project(project_name, messages, pricing_manager)
                .await?;
            all_cycles.append(&mut project_cycles);
        }

        // Sort by cycle start time
        all_cycles.sort_by(|a, b| a.cycle_start.cmp(&b.cycle_start));

        // Now insert inactive gaps between cycles
        let mut entries_with_gaps = Vec::new();
        let gap_threshold = Duration::hours(1); // Show gaps longer than 1 hour

        for (i, cycle) in all_cycles.iter().enumerate() {
            // Add the cycle itself
            entries_with_gaps.push(CycleEntry::Active(cycle.clone()));

            // Check if there's a gap to the next cycle
            if i < all_cycles.len() - 1 {
                let next_cycle = &all_cycles[i + 1];
                let gap_duration = next_cycle.cycle_start - cycle.cycle_end;

                if gap_duration > gap_threshold {
                    let gap = InactiveGap {
                        start_time: cycle.cycle_end,
                        end_time: next_cycle.cycle_start,
                        duration_hours: gap_duration.num_hours() as f64,
                    };
                    entries_with_gaps.push(CycleEntry::Inactive(gap));
                }
            }
        }

        Ok(entries_with_gaps)
    }

    async fn identify_cycles_for_project(
        &self,
        project_name: String,
        messages: Vec<UsageData>,
        pricing_manager: &mut crate::models::PricingManager,
    ) -> Result<Vec<CycleInsight>> {
        if messages.is_empty() {
            return Ok(Vec::new());
        }

        // Parse and sort messages by timestamp
        let mut timestamped_messages: Vec<(DateTime<Utc>, UsageData)> = Vec::new();

        for message in messages {
            if let Some(timestamp_str) = &message.timestamp {
                if let Ok(timestamp) = self.parse_timestamp(timestamp_str) {
                    timestamped_messages.push((timestamp, message));
                }
            }
        }

        if timestamped_messages.is_empty() {
            return Ok(Vec::new());
        }

        timestamped_messages.sort_by(|a, b| a.0.cmp(&b.0));

        // Identify cycle boundaries
        let cycles = self
            .group_messages_into_cycles(project_name, timestamped_messages, pricing_manager)
            .await?;

        Ok(cycles)
    }

    async fn group_messages_into_cycles(
        &self,
        project_name: String,
        timestamped_messages: Vec<(DateTime<Utc>, UsageData)>,
        pricing_manager: &mut crate::models::PricingManager,
    ) -> Result<Vec<CycleInsight>> {
        if timestamped_messages.is_empty() {
            return Ok(Vec::new());
        }

        let mut cycles = Vec::new();
        let mut current_cycle_messages: Vec<(DateTime<Utc>, UsageData)> = Vec::new();
        let mut cycle_start: Option<DateTime<Utc>> = None;

        let cycle_duration = Duration::hours(self.cycle_duration_hours);
        let now = Utc::now();

        for (timestamp, message) in timestamped_messages {
            // Determine if this message starts a new cycle
            let should_start_new_cycle = if let Some(start) = cycle_start {
                // Check if we've exceeded the cycle duration or if there's a significant gap
                timestamp > start + cycle_duration
                    || self.has_significant_gap(&current_cycle_messages, timestamp)
            } else {
                true // First message always starts a cycle
            };

            if should_start_new_cycle && !current_cycle_messages.is_empty() {
                // Finalize the current cycle
                let cycle = self
                    .create_cycle_insight(
                        &project_name,
                        current_cycle_messages,
                        cycle_start.unwrap(),
                        now,
                        pricing_manager,
                    )
                    .await?;
                cycles.push(cycle);
                current_cycle_messages = Vec::new();
            }

            // Start new cycle or continue current one
            if cycle_start.is_none() || should_start_new_cycle {
                cycle_start = Some(timestamp);
            }

            current_cycle_messages.push((timestamp, message));
        }

        // Handle the last cycle
        if !current_cycle_messages.is_empty() && cycle_start.is_some() {
            let cycle = self
                .create_cycle_insight(
                    &project_name,
                    current_cycle_messages,
                    cycle_start.unwrap(),
                    now,
                    pricing_manager,
                )
                .await?;
            cycles.push(cycle);
        }

        Ok(cycles)
    }

    fn has_significant_gap(
        &self,
        current_messages: &[(DateTime<Utc>, UsageData)],
        new_timestamp: DateTime<Utc>,
    ) -> bool {
        if let Some((last_timestamp, _)) = current_messages.last() {
            // Consider a gap significant if it's more than 2 hours
            new_timestamp > *last_timestamp + Duration::hours(2)
        } else {
            false
        }
    }

    async fn create_cycle_insight(
        &self,
        project_name: &str,
        messages: Vec<(DateTime<Utc>, UsageData)>,
        cycle_start: DateTime<Utc>,
        now: DateTime<Utc>,
        pricing_manager: &mut crate::models::PricingManager,
    ) -> Result<CycleInsight> {
        if messages.is_empty() {
            return Err(anyhow::anyhow!(
                "Cannot create cycle insight from empty messages"
            ));
        }

        let last_message_time = messages.last().unwrap().0;
        let cycle_duration = Duration::hours(self.cycle_duration_hours);
        let theoretical_cycle_end = cycle_start + cycle_duration;

        // Determine if cycle is active (within 5 hours of start and has recent activity)
        let is_active =
            now <= theoretical_cycle_end && (now - last_message_time) <= Duration::minutes(30); // Consider active if last message within 30 minutes

        let cycle_end = if is_active { now } else { last_message_time };

        let cycle_id = format!("{}_{}", project_name, cycle_start.format("%Y%m%d_%H%M%S"));

        // Aggregate metrics
        let message_count = messages.len() as u64;
        let mut total_cost = 0.0;
        let mut total_input_tokens = 0u64;
        let mut total_output_tokens = 0u64;
        let mut total_cache_creation_tokens = 0u64;
        let mut total_cache_read_tokens = 0u64;
        let mut model_usage: HashMap<String, CycleModelUsage> = HashMap::new();

        for (_, message) in &messages {
            if let Some(usage) = &message.usage {
                let model_name = message
                    .message
                    .as_ref()
                    .and_then(|m| m.model.clone())
                    .unwrap_or_else(|| "unknown".to_string());

                let input_tokens = usage.input_tokens.unwrap_or(0);
                let output_tokens = usage.output_tokens.unwrap_or(0);
                let cache_creation_tokens = usage.cache_creation_input_tokens.unwrap_or(0);
                let cache_read_tokens = usage.cache_read_input_tokens.unwrap_or(0);

                total_input_tokens += input_tokens;
                total_output_tokens += output_tokens;
                total_cache_creation_tokens += cache_creation_tokens;
                total_cache_read_tokens += cache_read_tokens;

                // Use embedded cost if available, otherwise calculate
                let message_cost = if let Some(embedded_cost) = message.cost_usd {
                    embedded_cost
                } else {
                    // Calculate cost using pricing manager
                    let (cost, _) = pricing_manager
                        .calculate_enhanced_cost(
                            &model_name,
                            input_tokens,
                            output_tokens,
                            cache_creation_tokens,
                            cache_read_tokens,
                        )
                        .await;
                    cost
                };
                total_cost += message_cost;

                // Update model usage
                let model_entry =
                    model_usage
                        .entry(model_name.clone())
                        .or_insert_with(|| CycleModelUsage {
                            model_name: model_name.clone(),
                            message_count: 0,
                            input_tokens: 0,
                            output_tokens: 0,
                            cache_creation_tokens: 0,
                            cache_read_tokens: 0,
                            cost_usd: 0.0,
                            cost_percentage: 0.0,
                        });

                model_entry.message_count += 1;
                model_entry.input_tokens += input_tokens;
                model_entry.output_tokens += output_tokens;
                model_entry.cache_creation_tokens += cache_creation_tokens;
                model_entry.cache_read_tokens += cache_read_tokens;
                model_entry.cost_usd += message_cost;
            }
        }

        // Calculate cost percentages
        for model in model_usage.values_mut() {
            model.cost_percentage = if total_cost > 0.0 {
                (model.cost_usd / total_cost * 100.0) as f32
            } else {
                0.0
            };
        }

        // Calculate burn rates
        let elapsed_hours = (cycle_end - cycle_start).num_minutes() as f64 / 60.0;
        let elapsed_hours = elapsed_hours.max(0.01); // Prevent division by zero

        let total_tokens = total_input_tokens + total_output_tokens;
        let burn_rate_tokens_per_hour = total_tokens as f64 / elapsed_hours;
        let burn_rate_cost_per_hour = total_cost / elapsed_hours;

        // Calculate projections for active cycles
        let (projected_cycle_cost, time_remaining_minutes) = if is_active {
            let remaining_minutes = (theoretical_cycle_end - now).num_minutes();
            let projected_cost = if elapsed_hours > 0.0 {
                total_cost + (burn_rate_cost_per_hour * (remaining_minutes as f64 / 60.0))
            } else {
                total_cost
            };
            (Some(projected_cost), Some(remaining_minutes))
        } else {
            (None, None)
        };

        // Calculate utilization (how much of the 5-hour window was actually used)
        let max_cycle_duration_minutes = cycle_duration.num_minutes() as f64;
        let actual_duration_minutes = (cycle_end - cycle_start).num_minutes() as f64;
        let utilization_percentage =
            (actual_duration_minutes / max_cycle_duration_minutes * 100.0).min(100.0) as f32;

        Ok(CycleInsight {
            cycle_id,
            project_name: project_name.to_string(),
            cycle_start,
            cycle_end,
            is_active,
            message_count,
            total_cost,
            total_input_tokens,
            total_output_tokens,
            total_cache_creation_tokens,
            total_cache_read_tokens,
            model_usage,
            burn_rate_tokens_per_hour,
            burn_rate_cost_per_hour,
            projected_cycle_cost,
            time_remaining_minutes,
            utilization_percentage,
        })
    }

    fn parse_timestamp(&self, timestamp: &str) -> Result<DateTime<Utc>> {
        use chrono::DateTime;

        // Try to parse as RFC 3339 (ISO 8601)
        DateTime::parse_from_rfc3339(timestamp)
            .map(|dt| dt.with_timezone(&Utc))
            .or_else(|_| {
                // Try to parse as RFC 2822
                DateTime::parse_from_rfc2822(timestamp).map(|dt| dt.with_timezone(&Utc))
            })
            .or_else(|_| {
                // Try to parse with different format
                DateTime::parse_from_str(timestamp, "%Y-%m-%dT%H:%M:%S%.f%z")
                    .map(|dt| dt.with_timezone(&Utc))
            })
            .map_err(|e| anyhow::anyhow!("Failed to parse timestamp {}: {}", timestamp, e))
    }
}
