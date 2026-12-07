//! Deterministic offline provider.
//!
//! Purpose: exercise routing, streaming, logging and the dashboard without
//! spending real quota. It is *only* registered when the operator sets
//! `PUZZLE_ENABLE_MOCK_PROVIDER=true`, it is labelled `mock` in the UI, and it
//! reports quota as unavailable instead of fabricating numbers.

use async_trait::async_trait;
use futures::stream;
use puzzle_core::canonical::{
    ChatRequest, ChatResponse, Choice, Message, Role, StreamEvent, Usage,
};
use puzzle_core::domain::{Account, Capabilities, ProviderConfig, ProviderKind, QuotaSnapshot};
use puzzle_core::{Error, Result};

use crate::{AccountValidation, DiscoveredModel, EventStream, Provider, ResolvedCredential};

pub const MOCK_SLUG: &str = "mock";

pub struct MockProvider {
    config: ProviderConfig,
}

impl MockProvider {
    pub fn new() -> Self {
        let mut config = ProviderConfig::new(
            MOCK_SLUG,
            "Mock Provider (offline, testing only)",
            ProviderKind::Mock,
            "mock://local",
        );
        config.builtin = true;
        Self { config }
    }

    fn models(&self) -> Vec<DiscoveredModel> {
        vec![
            DiscoveredModel {
                upstream_id: "echo-1".into(),
                display_name: "Mock Echo 1".into(),
                context_window: Some(8_192),
                max_output_tokens: Some(1_024),
                input_per_mtok: Some(0.0),
                output_per_mtok: Some(0.0),
                free_tier: Some(true),
                capabilities: Capabilities {
                    streaming: true,
                    tools: true,
                    images: false,
                    reasoning: false,
                },
            },
            DiscoveredModel {
                upstream_id: "reasoner-1".into(),
                display_name: "Mock Reasoner 1".into(),
                context_window: Some(32_768),
                max_output_tokens: Some(4_096),
                input_per_mtok: Some(0.0),
                output_per_mtok: Some(0.0),
                free_tier: Some(true),
                capabilities: Capabilities {
                    streaming: true,
                    tools: false,
                    images: false,
                    reasoning: true,
                },
            },
        ]
    }

    fn render(&self, request: &ChatRequest, upstream_model: &str) -> Message {
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| m.text())
            .unwrap_or_default();
        let text = format!("[mock:{upstream_model}] echo: {last_user}");
        Message {
            role: Role::Assistant,
            content: vec![puzzle_core::canonical::ContentPart::text(text)],
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
            reasoning: None,
        }
    }
}

impl Default for MockProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Provider for MockProvider {
    fn slug(&self) -> &str {
        MOCK_SLUG
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    async fn validate(
        &self,
        _credential: &ResolvedCredential,
        _account: &Account,
    ) -> Result<AccountValidation> {
        Ok(AccountValidation {
            ok: true,
            external_id: Some("mock-account".into()),
            plan: Some("mock".into()),
            expires_at: None,
            message: Some("offline mock provider; no upstream was contacted".into()),
        })
    }

    async fn list_models(
        &self,
        _credential: &ResolvedCredential,
        _account: &Account,
    ) -> Result<Vec<DiscoveredModel>> {
        Ok(self.models())
    }

    async fn quota(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
    ) -> Result<QuotaSnapshot> {
        let _ = credential;
        Ok(QuotaSnapshot::unavailable(
            &account.id,
            "mock provider reports no quota",
        ))
    }

    async fn chat(
        &self,
        _credential: &ResolvedCredential,
        _account: &Account,
        request: &ChatRequest,
        upstream_model: &str,
    ) -> Result<ChatResponse> {
        if request.messages.is_empty() {
            return Err(Error::InvalidRequest("messages must not be empty".into()));
        }
        let message = self.render(request, upstream_model);
        let prompt_tokens = request
            .messages
            .iter()
            .map(|m| m.text().len() as u32 / 4 + 1)
            .sum();
        let completion_tokens = message.text().len() as u32 / 4 + 1;
        Ok(ChatResponse {
            id: format!("chatcmpl-mock-{}", uuid_like()),
            model: upstream_model.to_string(),
            choices: vec![Choice {
                index: 0,
                message,
                finish_reason: Some("stop".into()),
            }],
            usage: Some(Usage {
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens + completion_tokens,
                reasoning_tokens: 0,
            }),
        })
    }

    async fn chat_stream(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
        request: &ChatRequest,
        upstream_model: &str,
    ) -> Result<EventStream> {
        let response = self
            .chat(credential, account, request, upstream_model)
            .await?;
        let text = response.choices[0].message.text();
        let usage = response.usage.unwrap_or_default();

        let mut events: Vec<Result<StreamEvent>> = Vec::new();
        for word in text.split_inclusive(' ') {
            events.push(Ok(StreamEvent::Delta {
                text: word.to_string(),
            }));
        }
        events.push(Ok(StreamEvent::Usage(usage)));
        events.push(Ok(StreamEvent::Finish {
            reason: "stop".into(),
        }));
        Ok(Box::pin(stream::iter(events)))
    }
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{nanos:x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    fn account() -> Account {
        Account::new("user-1", "provider-1", "mock", 1)
    }

    #[tokio::test]
    async fn streams_generated_text_and_usage() {
        let provider = MockProvider::new();
        let credential = ResolvedCredential::api_key("unused");
        let request = ChatRequest {
            model: "mock/echo-1".into(),
            messages: vec![Message::user_text("hello gateway")],
            tools: vec![],
            tool_choice: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            stop: vec![],
            stream: true,
            response_format: None,
            extra: Default::default(),
        };

        let mut events = provider
            .chat_stream(&credential, &account(), &request, "echo-1")
            .await
            .unwrap();

        let mut text = String::new();
        let mut saw_finish = false;
        while let Some(event) = events.next().await {
            match event.unwrap() {
                StreamEvent::Delta { text: chunk } => text.push_str(&chunk),
                StreamEvent::Finish { .. } => saw_finish = true,
                _ => {}
            }
        }
        assert!(text.contains("hello gateway"));
        assert!(saw_finish);
    }

    #[tokio::test]
    async fn quota_is_reported_unavailable_not_invented() {
        let provider = MockProvider::new();
        let quota = provider
            .quota(&ResolvedCredential::api_key("unused"), &account())
            .await
            .unwrap();
        assert!(!quota.available);
        assert_eq!(quota.remaining, None);
    }
}
