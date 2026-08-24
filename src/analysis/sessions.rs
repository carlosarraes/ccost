use crate::analysis::conversations::ConversationInsight;
use crate::output::OutputFormat;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize)]
pub struct SessionInsight {
    pub session_id: String,
    pub project_name: String,
    pub conversation_count: u64,
    pub total_cost: f64,
    pub total_messages: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_creation_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub average_efficiency: f32,
    pub model_usage: HashMap<String, SessionModelUsage>,
    pub start_time: DateTime<Utc>,
    pub end_time: DateTime<Utc>,
    pub duration_minutes: f64,
    pub conversations: Vec<ConversationInsight>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionModelUsage {
    pub model_name: String,
    pub conversation_count: u64,
    pub message_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: f64,
    pub cost_percentage: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInsightList(pub Vec<SessionInsight>);

impl OutputFormat for SessionInsightList {
    fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.0)
    }

    fn to_table_with_currency_and_color(
        &self,
        currency: &str,
        decimal_places: u8,
        colored: bool,
    ) -> String {
        if self.0.is_empty() {
            return "No session insights found.".to_string();
        }

        use crate::output::table::{TableType, apply_table_style_with_color, format_number};
        use tabled::{Table, Tabled};

        #[derive(Tabled)]
        struct SessionRow {
            #[tabled(rename = "Session ID")]
            session_id: String,
            #[tabled(rename = "Project")]
            project: String,
            #[tabled(rename = "Conversations")]
            conversations: String,
            #[tabled(rename = "Messages")]
            messages: String,
            #[tabled(rename = "Total Cost")]
            total_cost: String,
            #[tabled(rename = "Avg Efficiency")]
            efficiency: String,
            #[tabled(rename = "Models")]
            models: String,
            #[tabled(rename = "Duration")]
            duration: String,
        }

        let rows: Vec<SessionRow> = self
            .0
            .iter()
            .map(|insight| {
                let session_id = if insight.session_id.len() > 12 {
                    format!("{}...", &insight.session_id[..12])
                } else {
                    insight.session_id.clone()
                };

                let models: Vec<String> = insight.model_usage.keys().cloned().collect();
                let models_str = if models.len() > 2 {
                    format!("{}, {} (+{})", models[0], models[1], models.len() - 2)
                } else {
                    models.join(", ")
                };

                let duration_str = if insight.duration_minutes > 60.0 {
                    format!("{:.1}h", insight.duration_minutes / 60.0)
                } else {
                    format!("{:.1}m", insight.duration_minutes)
                };

                SessionRow {
                    session_id,
                    project: insight.project_name.clone(),
                    conversations: format_number(insight.conversation_count),
                    messages: format_number(insight.total_messages),
                    total_cost: crate::models::currency::format_currency(
                        insight.total_cost,
                        currency,
                        decimal_places,
                    ),
                    efficiency: format!("{:.1}%", insight.average_efficiency),
                    models: models_str,
                    duration: duration_str,
                }
            })
            .collect();

        apply_table_style_with_color(Table::new(rows), colored, TableType::Conversations)
    }
}

pub struct SessionAnalyzer;

impl SessionAnalyzer {
    pub fn new() -> Self {
        Self
    }

    pub fn analyze_sessions(
        &self,
        conversations: Vec<ConversationInsight>,
    ) -> Result<Vec<SessionInsight>> {
        let mut sessions: HashMap<String, Vec<ConversationInsight>> = HashMap::new();

        // Group conversations by session (project + conversation prefix)
        for conversation in conversations {
            let session_id =
                self.extract_session_id(&conversation.conversation_id, &conversation.project_name);
            sessions.entry(session_id).or_default().push(conversation);
        }

        let mut session_insights = Vec::new();

        for (session_id, conversations) in sessions {
            if conversations.is_empty() {
                continue;
            }

            let session_insight = self.create_session_insight(session_id, conversations)?;
            session_insights.push(session_insight);
        }

        // Sort by start time
        session_insights.sort_by(|a, b| a.start_time.cmp(&b.start_time));

        Ok(session_insights)
    }

    fn extract_session_id(&self, conversation_id: &str, project_name: &str) -> String {
        // Extract session identifier from conversation ID
        // Conversation IDs typically follow patterns like: session_prefix_timestamp
        // We'll use the first part before any timestamp-like suffix
        let parts: Vec<&str> = conversation_id.split('_').collect();

        if parts.len() >= 2 {
            // Try to identify timestamp-like suffixes and exclude them
            let mut session_parts = Vec::new();
            for part in parts {
                // Skip parts that look like timestamps (all digits, length > 8)
                if part.len() > 8 && part.chars().all(|c| c.is_ascii_digit()) {
                    break;
                }
                session_parts.push(part);
            }

            if !session_parts.is_empty() {
                format!("{}:{}", project_name, session_parts.join("_"))
            } else {
                format!("{}:{}", project_name, conversation_id)
            }
        } else {
            format!("{}:{}", project_name, conversation_id)
        }
    }

    fn create_session_insight(
        &self,
        session_id: String,
        conversations: Vec<ConversationInsight>,
    ) -> Result<SessionInsight> {
        let project_name = conversations[0].project_name.clone();
        let conversation_count = conversations.len() as u64;

        // Aggregate metrics
        let total_cost: f64 = conversations.iter().map(|c| c.total_cost).sum();
        let total_messages: u64 = conversations.iter().map(|c| c.message_count).sum();
        let total_input_tokens: u64 = conversations.iter().map(|c| c.total_input_tokens).sum();
        let total_output_tokens: u64 = conversations.iter().map(|c| c.total_output_tokens).sum();
        let total_cache_creation_tokens: u64 = conversations
            .iter()
            .map(|c| c.total_cache_creation_tokens)
            .sum();
        let total_cache_read_tokens: u64 = conversations
            .iter()
            .map(|c| c.total_cache_read_tokens)
            .sum();

        // Calculate average efficiency
        let average_efficiency = conversations
            .iter()
            .map(|c| c.efficiency_score)
            .sum::<f32>()
            / conversations.len() as f32;

        // Find time bounds
        let start_time = conversations.iter().map(|c| c.start_time).min().unwrap();
        let end_time = conversations.iter().map(|c| c.end_time).max().unwrap();
        let duration_minutes = (end_time - start_time).num_minutes() as f64;

        // Aggregate model usage
        let mut model_usage: HashMap<String, SessionModelUsage> = HashMap::new();

        for conversation in &conversations {
            for (model_name, conv_model_usage) in &conversation.model_usage {
                let session_model_usage =
                    model_usage
                        .entry(model_name.clone())
                        .or_insert_with(|| SessionModelUsage {
                            model_name: model_name.clone(),
                            conversation_count: 0,
                            message_count: 0,
                            input_tokens: 0,
                            output_tokens: 0,
                            cache_creation_tokens: 0,
                            cache_read_tokens: 0,
                            cost_usd: 0.0,
                            cost_percentage: 0.0,
                        });

                session_model_usage.conversation_count += 1;
                session_model_usage.message_count += conv_model_usage.message_count;
                session_model_usage.input_tokens += conv_model_usage.input_tokens;
                session_model_usage.output_tokens += conv_model_usage.output_tokens;
                session_model_usage.cache_creation_tokens += conv_model_usage.cache_creation_tokens;
                session_model_usage.cache_read_tokens += conv_model_usage.cache_read_tokens;
                session_model_usage.cost_usd += conv_model_usage.cost_usd;
            }
        }

        // Calculate cost percentages
        for model_usage in model_usage.values_mut() {
            model_usage.cost_percentage = if total_cost > 0.0 {
                (model_usage.cost_usd / total_cost * 100.0) as f32
            } else {
                0.0
            };
        }

        Ok(SessionInsight {
            session_id,
            project_name,
            conversation_count,
            total_cost,
            total_messages,
            total_input_tokens,
            total_output_tokens,
            total_cache_creation_tokens,
            total_cache_read_tokens,
            average_efficiency,
            model_usage,
            start_time,
            end_time,
            duration_minutes,
            conversations,
        })
    }
}
