use crate::analysis::conversations::ConversationInsight;
use crate::analysis::sessions::{SessionAnalyzer, SessionInsightList};
use crate::analysis::usage::{CostCalculationMode, UsageFilter, UsageTracker};
use crate::commands::timeframe_utils::TimeframeContext;
use crate::config::Config;
use crate::models::PricingManager;
use crate::output::OutputFormat;
use crate::parser::jsonl::UsageData;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

pub struct SessionsCommand {
    pub project: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
}

impl SessionsCommand {
    pub fn new(
        project: Option<String>,
        since: Option<DateTime<Utc>>,
        until: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            project,
            since,
            until,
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

        // Group data by conversations first
        let conversations = self
            .group_by_conversations(enhanced_data, &mut context.pricing_manager)
            .await?;

        if conversations.is_empty() {
            return Ok("No conversations found for the specified criteria.".to_string());
        }

        // Analyze sessions
        let session_analyzer = SessionAnalyzer::new();
        let sessions = session_analyzer.analyze_sessions(conversations)?;

        if sessions.is_empty() {
            return Ok("No sessions found for the specified criteria.".to_string());
        }

        // Format output
        let session_list = SessionInsightList(sessions);

        if config.output.format == "json" {
            session_list
                .to_json()
                .map_err(|e| anyhow::anyhow!("JSON serialization failed: {}", e))
        } else {
            Ok(session_list.to_table_with_currency_and_color(
                &config.currency.default_currency,
                config.output.decimal_places,
                config.output.colored,
            ))
        }
    }

    async fn group_by_conversations(
        &self,
        enhanced_data: Vec<(UsageData, String)>,
        pricing_manager: &mut PricingManager,
    ) -> Result<Vec<ConversationInsight>> {
        let mut conversations: HashMap<String, Vec<UsageData>> = HashMap::new();

        // Group messages by conversation
        for (message, project_name) in enhanced_data {
            let conversation_key = format!(
                "{}:{}",
                project_name,
                message.session_id.clone().unwrap_or_else(|| message
                    .uuid
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()))
            );
            conversations
                .entry(conversation_key)
                .or_default()
                .push(message);
        }

        let mut conversation_insights = Vec::new();
        let usage_tracker = UsageTracker::new(CostCalculationMode::Auto);

        for (conversation_key, messages) in conversations {
            if messages.is_empty() {
                continue;
            }

            let parts: Vec<&str> = conversation_key.split(':').collect();
            let project_name = parts[0].to_string();
            let conversation_id = parts.get(1).unwrap_or(&"unknown").to_string();

            let insight = self
                .create_conversation_insight(
                    conversation_id,
                    project_name,
                    messages,
                    &usage_tracker,
                    pricing_manager,
                )
                .await?;

            conversation_insights.push(insight);
        }

        // Sort by start time
        conversation_insights.sort_by(|a, b| a.start_time.cmp(&b.start_time));

        Ok(conversation_insights)
    }

    async fn create_conversation_insight(
        &self,
        conversation_id: String,
        project_name: String,
        messages: Vec<UsageData>,
        usage_tracker: &UsageTracker,
        pricing_manager: &mut PricingManager,
    ) -> Result<ConversationInsight> {
        let message_count = messages.len() as u64;

        // Calculate time bounds
        let timestamps: Vec<DateTime<Utc>> = messages
            .iter()
            .filter_map(|m| m.timestamp.as_ref())
            .filter_map(|ts| usage_tracker.parse_timestamp(ts).ok())
            .collect();

        let start_time = timestamps.iter().min().cloned().unwrap_or_else(Utc::now);
        let end_time = timestamps.iter().max().cloned().unwrap_or_else(Utc::now);
        let duration_minutes = (end_time - start_time).num_minutes() as f64;

        // Aggregate metrics
        let mut total_cost = 0.0;
        let mut total_input_tokens = 0u64;
        let mut total_output_tokens = 0u64;
        let mut total_cache_creation_tokens = 0u64;
        let mut total_cache_read_tokens = 0u64;
        let mut model_usage = HashMap::new();

        for message in &messages {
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

                // Calculate cost
                let (cost, _) = usage_tracker
                    .calculate_enhanced_cost(usage, &model_name, pricing_manager)
                    .await?;
                total_cost += cost;

                // Update model usage
                let model_entry = model_usage.entry(model_name.clone()).or_insert_with(|| {
                    crate::analysis::conversations::ConversationModelUsage {
                        model_name: model_name.clone(),
                        message_count: 0,
                        input_tokens: 0,
                        output_tokens: 0,
                        cache_creation_tokens: 0,
                        cache_read_tokens: 0,
                        cost_usd: 0.0,
                        cost_percentage: 0.0,
                    }
                });

                model_entry.message_count += 1;
                model_entry.input_tokens += input_tokens;
                model_entry.output_tokens += output_tokens;
                model_entry.cache_creation_tokens += cache_creation_tokens;
                model_entry.cache_read_tokens += cache_read_tokens;
                model_entry.cost_usd += cost;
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

        // Calculate efficiency metrics
        let total_tokens = total_input_tokens + total_output_tokens;
        let cost_per_message = if message_count > 0 {
            total_cost / message_count as f64
        } else {
            0.0
        };
        let cost_per_token = if total_tokens > 0 {
            total_cost / total_tokens as f64
        } else {
            0.0
        };

        // Calculate cache hit rate
        let total_cache_tokens = total_cache_creation_tokens + total_cache_read_tokens;
        let cache_hit_rate = if total_cache_tokens > 0 {
            (total_cache_read_tokens as f32 / total_cache_tokens as f32) * 100.0
        } else {
            0.0
        };

        // Simple efficiency score based on cost per token and cache utilization
        let efficiency_score = if total_tokens > 0 {
            let base_efficiency = (1.0 / (cost_per_token * 1000.0)).min(100.0) as f32;
            let cache_bonus = cache_hit_rate * 0.1; // 10% bonus for cache usage
            (base_efficiency + cache_bonus).min(100.0)
        } else {
            0.0
        };

        Ok(ConversationInsight {
            conversation_id,
            project_name,
            total_cost,
            message_count,
            total_input_tokens,
            total_output_tokens,
            total_cache_creation_tokens,
            total_cache_read_tokens,
            efficiency_score,
            cost_per_message,
            cost_per_token,
            model_usage,
            start_time,
            end_time,
            duration_minutes,
            cache_hit_rate,
        })
    }
}
