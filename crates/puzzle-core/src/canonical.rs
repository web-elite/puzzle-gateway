//! Canonical (provider-neutral) chat protocol.
//!
//! OpenAI and Anthropic wire formats are parsed into these types by
//! `puzzle-gateway-api`, translated to a provider's own schema by the adapter,
//! and translated back on the way out. Keeping one internal representation is
//! what makes protocol conversion and multi-provider routing possible without
//! duplicating business logic.

use serde::{Deserialize, Serialize};

use crate::domain::CapabilityNeed;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    Image { url: String, detail: Option<String> },
}

impl ContentPart {
    pub fn text(value: impl Into<String>) -> Self {
        ContentPart::Text { text: value.into() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON-encoded arguments exactly as produced by the model.
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentPart>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Chain-of-thought emitted by reasoning models, when the provider returns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
}

impl Message {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentPart::text(text)],
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
            reasoning: None,
        }
    }

    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: Option<String>,
    /// JSON Schema for the argument object.
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    Auto,
    None,
    Required,
    Function(String),
}

/// The single request shape every adapter receives.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Model as requested by the client: an internal id (`zai/glm-5.3`) or a chain alias.
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<String>,
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<serde_json::Value>,
    /// Unrecognised client fields, passed through to the upstream when it speaks
    /// the same protocol. This avoids silently dropping features.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl ChatRequest {
    pub fn capability_need(&self) -> CapabilityNeed {
        CapabilityNeed {
            streaming: self.stream,
            tools: !self.tools.is_empty(),
            images: self.messages.iter().any(|m| {
                m.content
                    .iter()
                    .any(|p| matches!(p, ContentPart::Image { .. }))
            }),
            reasoning: self
                .messages
                .iter()
                .any(|m| m.reasoning.as_deref().is_some_and(|r| !r.is_empty())),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
    pub reasoning_tokens: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Choice {
    pub index: u32,
    pub message: Message,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub id: String,
    pub model: String,
    pub choices: Vec<Choice>,
    pub usage: Option<Usage>,
}

/// Incremental events. Adapters emit these; the API layer renders them as
/// OpenAI `chat.completion.chunk` or Anthropic SSE events.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// Visible assistant text.
    Delta {
        text: String,
    },
    /// Reasoning/thinking text, kept separate so clients can render it apart.
    ReasoningDelta {
        text: String,
    },
    /// A tool call being assembled; `arguments` is a partial JSON fragment.
    ToolCallDelta {
        index: u32,
        id: Option<String>,
        name: Option<String>,
        arguments: String,
    },
    Usage(Usage),
    Finish {
        reason: String,
    },
    /// Upstream error encountered mid-stream. The API layer forwards it as an
    /// SSE error event; it never pretends the stream completed.
    Failure {
        message: String,
        code: String,
    },
}

impl StreamEvent {
    /// True once output has already reached the client. After this point the
    /// gateway must not retry, because a retry would duplicate text.
    pub fn is_client_visible(&self) -> bool {
        matches!(
            self,
            StreamEvent::Delta { .. }
                | StreamEvent::ReasoningDelta { .. }
                | StreamEvent::ToolCallDelta { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_need_detects_tools_and_images() {
        let req = ChatRequest {
            model: "x".into(),
            messages: vec![Message {
                role: Role::User,
                content: vec![
                    ContentPart::text("look"),
                    ContentPart::Image {
                        url: "https://example.test/a.png".into(),
                        detail: None,
                    },
                ],
                tool_calls: vec![],
                tool_call_id: None,
                name: None,
                reasoning: None,
            }],
            tools: vec![ToolDef {
                name: "read_file".into(),
                description: None,
                parameters: serde_json::json!({"type": "object"}),
            }],
            tool_choice: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            stop: vec![],
            stream: true,
            response_format: None,
            extra: Default::default(),
        };
        let need = req.capability_need();
        assert!(need.tools && need.images && need.streaming && !need.reasoning);
    }
}
