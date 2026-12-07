//! OpenAI-compatible adapter.
//!
//! Speaks the documented Chat Completions schema to any provider that
//! implements it. The two upstreams named in the product brief — Z.ai
//! (`https://api.z.ai/api/paas/v4`) and NVIDIA NIM
//! (`https://integrate.api.nvidia.com/v1`) — work through this adapter with no
//! provider-specific code, because both document that base URL plus
//! `Authorization: Bearer <key>` and `POST /chat/completions`.
//!
//! Capability policy
//! -----------------
//! * `streaming` and `tools` are part of the Chat Completions contract, so the
//!   adapter declares them.
//! * `images` and `reasoning` are only declared when the model's catalogue entry
//!   says so. A provider that publishes no capability metadata therefore never
//!   claims vision or reasoning support.

use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use futures::StreamExt;
use puzzle_core::canonical::{
    ChatRequest, ChatResponse, Choice, ContentPart, Message, Role, StreamEvent, ToolCall, Usage,
};
use puzzle_core::domain::{Account, Capabilities, ProviderConfig, QuotaSnapshot};
use puzzle_core::{Error, Result};
use serde_json::{json, Map, Value};

use crate::{
    normalize_http_error, usage_from_json, validate_base_url, AccountValidation, DiscoveredModel,
    EventStream, Provider, ResolvedCredential,
};

pub struct OpenAiCompatibleProvider {
    config: ProviderConfig,
    client: reqwest::Client,
    base: reqwest::Url,
}

impl OpenAiCompatibleProvider {
    pub fn new(config: ProviderConfig, timeout: Duration, allow_private: bool) -> Result<Self> {
        let base = validate_base_url(&config.base_url, allow_private)?;
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("puzzle-gateway/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| Error::Internal(format!("cannot build HTTP client: {e}")))?;
        Ok(Self {
            config,
            client,
            base,
        })
    }

    pub(crate) fn endpoint(&self, path: &str) -> Result<reqwest::Url> {
        let mut base = self.base.clone();
        if !base.path().ends_with('/') {
            let path_now = base.path().to_string();
            base.set_path(&format!("{path_now}/"));
        }
        base.join(path.trim_start_matches('/'))
            .map_err(|e| Error::Internal(format!("cannot build upstream URL: {e}")))
    }

    fn agent_base(&self) -> String {
        format!("{}/", self.config.base_url.trim_end_matches('/'))
    }
}

#[async_trait]
impl Provider for OpenAiCompatibleProvider {
    fn slug(&self) -> &str {
        &self.config.slug
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    async fn validate(
        &self,
        credential: &ResolvedCredential,
        _account: &Account,
    ) -> Result<AccountValidation> {
        let url = self.endpoint("models")?;
        let response = self
            .client
            .get(url)
            .bearer_auth(credential.bearer())
            .send()
            .await
            .map_err(|e| Error::Upstream {
                provider: self.config.slug.clone(),
                status: None,
                code: "connection_failed".into(),
                message: e.to_string(),
                retryable: true,
            })?;

        if response.status().is_success() {
            return Ok(AccountValidation::ok());
        }
        let status = response.status().as_u16();
        let error = normalize_http_error(&self.config.slug, response).await;
        Ok(AccountValidation {
            ok: false,
            external_id: None,
            plan: None,
            expires_at: None,
            message: Some(match status {
                401 | 403 => format!("provider rejected the credentials (HTTP {status})"),
                _ => error.to_string(),
            }),
        })
    }

    async fn list_models(
        &self,
        credential: &ResolvedCredential,
        _account: &Account,
    ) -> Result<Vec<DiscoveredModel>> {
        let url = self.endpoint("models")?;
        let response = self
            .client
            .get(url)
            .bearer_auth(credential.bearer())
            .send()
            .await
            .map_err(|e| Error::Upstream {
                provider: self.config.slug.clone(),
                status: None,
                code: "connection_failed".into(),
                message: e.to_string(),
                retryable: true,
            })?;

        if !response.status().is_success() {
            return Err(normalize_http_error(&self.config.slug, response).await);
        }
        let body: Value = response.json().await.map_err(|e| Error::Upstream {
            provider: self.config.slug.clone(),
            status: None,
            code: "invalid_catalogue".into(),
            message: format!("model catalogue was not valid JSON: {e}"),
            retryable: false,
        })?;

        let entries = body
            .get("data")
            .and_then(|d| d.as_array())
            .or_else(|| body.get("models").and_then(|d| d.as_array()))
            .cloned()
            .unwrap_or_default();

        let mut models = Vec::with_capacity(entries.len());
        for entry in entries {
            let Some(id) = entry
                .get("id")
                .and_then(|v| v.as_str())
                .or_else(|| entry.get("name").and_then(|v| v.as_str()))
            else {
                continue;
            };
            let display_name = entry
                .get("display_name")
                .and_then(|v| v.as_str())
                .unwrap_or(id)
                .to_string();

            // Capability metadata is read when published; otherwise only the
            // schema-level capabilities are claimed.
            let declared = entry.get("capabilities");
            let declares = |name: &str| {
                declared
                    .and_then(|c| c.get(name))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            };
            let capabilities = Capabilities {
                streaming: true,
                tools: true,
                images: declares("vision") || declares("images") || declares("multimodal"),
                reasoning: declares("reasoning") || declares("thinking"),
            };

            models.push(DiscoveredModel {
                upstream_id: id.to_string(),
                display_name,
                context_window: entry
                    .get("context_length")
                    .or_else(|| entry.get("context_window"))
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32),
                max_output_tokens: entry
                    .get("max_output_tokens")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32),
                input_per_mtok: entry.get("input_price_per_mtok").and_then(|v| v.as_f64()),
                output_per_mtok: entry.get("output_price_per_mtok").and_then(|v| v.as_f64()),
                free_tier: entry.get("free").and_then(|v| v.as_bool()),
                capabilities,
            });
        }

        if models.is_empty() {
            tracing::warn!(
                provider = %self.config.slug,
                "model catalogue returned no usable entries"
            );
        }
        Ok(models)
    }

    async fn quota(
        &self,
        _credential: &ResolvedCredential,
        account: &Account,
    ) -> Result<QuotaSnapshot> {
        // The OpenAI Chat Completions schema has no quota endpoint. Rather than
        // guessing from rate-limit headers, report unavailability explicitly.
        Ok(QuotaSnapshot::unavailable(
            &account.id,
            &format!(
                "{}: no quota API in the OpenAI-compatible schema",
                self.agent_base()
            ),
        ))
    }

    async fn chat(
        &self,
        credential: &ResolvedCredential,
        _account: &Account,
        request: &ChatRequest,
        upstream_model: &str,
    ) -> Result<ChatResponse> {
        let url = self.endpoint("chat/completions")?;
        let body = build_body(request, upstream_model, false);
        let response = self
            .client
            .post(url)
            .bearer_auth(credential.bearer())
            .json(&body)
            .send()
            .await
            .map_err(|e| Error::Upstream {
                provider: self.config.slug.clone(),
                status: None,
                code: "connection_failed".into(),
                message: e.to_string(),
                retryable: true,
            })?;

        if !response.status().is_success() {
            return Err(normalize_http_error(&self.config.slug, response).await);
        }

        let payload: Value = response.json().await.map_err(|e| Error::Upstream {
            provider: self.config.slug.clone(),
            status: None,
            code: "invalid_response".into(),
            message: format!("upstream response was not valid JSON: {e}"),
            retryable: false,
        })?;

        Ok(response_from_payload(&payload, upstream_model))
    }

    async fn chat_stream(
        &self,
        credential: &ResolvedCredential,
        _account: &Account,
        request: &ChatRequest,
        upstream_model: &str,
    ) -> Result<EventStream> {
        let url = self.endpoint("chat/completions")?;
        let body = build_body(request, upstream_model, true);
        let response = self
            .client
            .post(url)
            .bearer_auth(credential.bearer())
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .json(&body)
            .send()
            .await
            .map_err(|e| Error::Upstream {
                provider: self.config.slug.clone(),
                status: None,
                code: "connection_failed".into(),
                message: e.to_string(),
                retryable: true,
            })?;

        if !response.status().is_success() {
            return Err(normalize_http_error(&self.config.slug, response).await);
        }

        let provider_slug = self.config.slug.clone();
        let mut byte_stream = response.bytes_stream();

        // SSE framing: events are separated by a blank line; we process one
        // line at a time and keep a partial line in the buffer.
        let stream = async_stream::stream! {
            let mut buffer = String::new();
            let mut done = false;
            while !done {
                let chunk = byte_stream.next().await;
                let Some(chunk) = chunk else { break };
                match chunk {
                    Err(e) => {
                        yield Err(Error::Upstream {
                            provider: provider_slug.clone(),
                            status: None,
                            code: "stream_interrupted".into(),
                            message: e.to_string(),
                            retryable: false,
                        });
                        return;
                    }
                    Ok(bytes) => {
                        buffer.push_str(&String::from_utf8_lossy(&bytes));
                        while let Some(newline) = buffer.find('\n') {
                            let line: String = buffer.drain(..=newline).collect();
                            let line = line.trim_end_matches(['\r', '\n']).trim();
                            if line.is_empty() {
                                continue;
                            }
                            let Some(data) = line.strip_prefix("data:") else {
                                // `event:` / `id:` / `: keep-alive` lines carry no payload.
                                continue;
                            };
                            let data = data.trim();
                            if data == "[DONE]" {
                                done = true;
                                break;
                            }
                            match serde_json::from_str::<Value>(data) {
                                Ok(value) => {
                                    for event in events_from_chunk(&value) {
                                        yield Ok(event);
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        provider = %provider_slug,
                                        error = %e,
                                        "skipping unparsable SSE payload"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        };

        Ok(Box::pin(stream))
    }
}

/// Translates the canonical request into the OpenAI wire format. Fields the
/// gateway does not model are forwarded from `request.extra` so features are not
/// silently dropped.
fn build_body(request: &ChatRequest, upstream_model: &str, stream: bool) -> Value {
    let messages: Vec<Value> = request
        .messages
        .iter()
        .map(|message| {
            let mut object = Map::new();
            object.insert("role".into(), json!(message.role.as_str()));

            let only_text = message
                .content
                .iter()
                .all(|p| matches!(p, ContentPart::Text { .. }));
            if only_text {
                object.insert("content".into(), json!(message.text()));
            } else {
                let parts: Vec<Value> = message
                    .content
                    .iter()
                    .map(|part| match part {
                        ContentPart::Text { text } => json!({"type": "text", "text": text}),
                        ContentPart::Image { url, detail } => {
                            let mut image = json!({ "url": url });
                            if let Some(detail) = detail {
                                image["detail"] = json!(detail);
                            }
                            json!({"type": "image_url", "image_url": image})
                        }
                    })
                    .collect();
                object.insert("content".into(), json!(parts));
            }

            if !message.tool_calls.is_empty() {
                let calls: Vec<Value> = message
                    .tool_calls
                    .iter()
                    .map(|call| {
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": {"name": call.name, "arguments": call.arguments}
                        })
                    })
                    .collect();
                object.insert("tool_calls".into(), json!(calls));
            }
            if let Some(id) = &message.tool_call_id {
                object.insert("tool_call_id".into(), json!(id));
            }
            if let Some(name) = &message.name {
                object.insert("name".into(), json!(name));
            }
            Value::Object(object)
        })
        .collect();

    let mut body = Value::Object(request.extra.clone());
    body["model"] = json!(upstream_model);
    body["messages"] = json!(messages);
    body["stream"] = json!(stream);

    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = json!(tools);
        if let Some(choice) = &request.tool_choice {
            body["tool_choice"] = match choice {
                puzzle_core::canonical::ToolChoice::Auto => json!("auto"),
                puzzle_core::canonical::ToolChoice::None => json!("none"),
                puzzle_core::canonical::ToolChoice::Required => json!("required"),
                puzzle_core::canonical::ToolChoice::Function(name) => {
                    json!({"type": "function", "function": {"name": name}})
                }
            };
        }
    }
    if let Some(temperature) = request.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(top_p) = request.top_p {
        body["top_p"] = json!(top_p);
    }
    if let Some(max_tokens) = request.max_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    if !request.stop.is_empty() {
        body["stop"] = json!(request.stop);
    }
    if let Some(format) = &request.response_format {
        body["response_format"] = format.clone();
    }
    if stream {
        // Ask for a final usage chunk so token accounting is exact.
        body["stream_options"] = json!({"include_usage": true});
    }
    body
}

fn response_from_payload(payload: &Value, upstream_model: &str) -> ChatResponse {
    let id = payload
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("chatcmpl-unknown")
        .to_string();
    let model = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(upstream_model)
        .to_string();

    let choices = payload
        .get("choices")
        .and_then(|v| v.as_array())
        .map(|entries| {
            entries
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    let message = entry.get("message").cloned().unwrap_or(Value::Null);
                    Choice {
                        index: index as u32,
                        message: message_from_payload(&message),
                        finish_reason: entry
                            .get("finish_reason")
                            .and_then(|v| v.as_str())
                            .map(|v| v.to_string()),
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    ChatResponse {
        id,
        model,
        choices,
        usage: usage_from_json(payload),
    }
}

fn message_from_payload(message: &Value) -> Message {
    let mut parts = Vec::new();
    match message.get("content") {
        Some(Value::String(text)) => parts.push(ContentPart::text(text.clone())),
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                    parts.push(ContentPart::text(text.to_string()));
                }
            }
        }
        _ => {}
    }

    let tool_calls = message
        .get("tool_calls")
        .and_then(|v| v.as_array())
        .map(|calls| {
            calls
                .iter()
                .map(|call| ToolCall {
                    id: call
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    name: call
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    arguments: call
                        .get("function")
                        .and_then(|f| f.get("arguments"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("{}")
                        .to_string(),
                })
                .collect()
        })
        .unwrap_or_default();

    Message {
        role: Role::Assistant,
        content: parts,
        tool_calls,
        tool_call_id: None,
        name: None,
        reasoning: message
            .get("reasoning_content")
            .or_else(|| message.get("reasoning"))
            .and_then(|v| v.as_str())
            .map(|v| v.to_string()),
    }
}

/// Extracts stream events from one SSE payload.
fn events_from_chunk(value: &Value) -> Vec<StreamEvent> {
    let mut events = Vec::new();

    if let Some(choices) = value.get("choices").and_then(|v| v.as_array()) {
        for choice in choices {
            if let Some(delta) = choice.get("delta") {
                if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        events.push(StreamEvent::Delta {
                            text: text.to_string(),
                        });
                    }
                }
                if let Some(reasoning) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(|v| v.as_str())
                {
                    if !reasoning.is_empty() {
                        events.push(StreamEvent::ReasoningDelta {
                            text: reasoning.to_string(),
                        });
                    }
                }
                if let Some(calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                    for call in calls {
                        events.push(StreamEvent::ToolCallDelta {
                            index: call.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                            id: call
                                .get("id")
                                .and_then(|v| v.as_str())
                                .map(|v| v.to_string()),
                            name: call
                                .get("function")
                                .and_then(|f| f.get("name"))
                                .and_then(|v| v.as_str())
                                .map(|v| v.to_string()),
                            arguments: call
                                .get("function")
                                .and_then(|f| f.get("arguments"))
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string(),
                        });
                    }
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                events.push(StreamEvent::Finish {
                    reason: reason.to_string(),
                });
            }
        }
    }

    if let Some(usage) = usage_from_json(value) {
        events.push(StreamEvent::Usage(usage));
    }
    events
}

#[allow(dead_code)]
fn _unused_utc() -> chrono::DateTime<chrono::Utc> {
    Utc::now()
}

#[allow(dead_code)]
fn _unused_usage(_: Usage) {}

#[cfg(test)]
mod tests {
    use super::*;
    use puzzle_core::canonical::{ToolChoice, ToolDef};

    fn provider_config() -> ProviderConfig {
        ProviderConfig::new(
            "zai",
            "Z.ai",
            puzzle_core::domain::ProviderKind::OpenAiCompatible,
            "https://api.z.ai/api/paas/v4",
        )
    }

    #[test]
    fn endpoints_append_relative_paths_to_a_base_with_a_path() {
        let provider =
            OpenAiCompatibleProvider::new(provider_config(), Duration::from_secs(5), false)
                .unwrap();
        assert_eq!(
            provider.endpoint("chat/completions").unwrap().as_str(),
            "https://api.z.ai/api/paas/v4/chat/completions"
        );
        assert_eq!(
            provider.endpoint("models").unwrap().as_str(),
            "https://api.z.ai/api/paas/v4/models"
        );
    }

    #[test]
    fn canonical_request_maps_to_openai_wire_format() {
        let request = ChatRequest {
            model: "zai/glm-5.3".into(),
            messages: vec![
                Message::user_text("hi"),
                Message {
                    role: Role::Assistant,
                    content: vec![],
                    tool_calls: vec![ToolCall {
                        id: "call_1".into(),
                        name: "read_file".into(),
                        arguments: "{\"path\":\"a\"}".into(),
                    }],
                    tool_call_id: None,
                    name: None,
                    reasoning: None,
                },
            ],
            tools: vec![ToolDef {
                name: "read_file".into(),
                description: Some("read a file".into()),
                parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            }],
            tool_choice: Some(ToolChoice::Auto),
            temperature: Some(0.2),
            top_p: None,
            max_tokens: Some(512),
            stop: vec![],
            stream: true,
            response_format: None,
            extra: Map::new(),
        };

        let body = build_body(&request, "glm-5.3", true);
        assert_eq!(body["model"], "glm-5.3");
        assert_eq!(body["messages"][0]["content"], "hi");
        assert_eq!(
            body["messages"][1]["tool_calls"][0]["function"]["name"],
            "read_file"
        );
        assert_eq!(body["tools"][0]["function"]["name"], "read_file");
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["temperature"], 0.2);
    }

    #[test]
    fn stream_chunks_produce_text_tool_and_usage_events() {
        let delta = json!({
            "choices": [{
                "delta": {
                    "content": "Hel",
                    "reasoning_content": "thinking",
                    "tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "f", "arguments": "{\"a\""}}]
                },
                "finish_reason": null
            }]
        });
        let events = events_from_chunk(&delta);
        assert!(matches!(&events[0], StreamEvent::Delta { text } if text == "Hel"));
        assert!(matches!(&events[1], StreamEvent::ReasoningDelta { text } if text == "thinking"));
        assert!(
            matches!(&events[2], StreamEvent::ToolCallDelta { name: Some(name), .. } if name == "f")
        );

        let final_chunk = json!({
            "choices": [{"delta": {}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 7, "total_tokens": 12}
        });
        let events = events_from_chunk(&final_chunk);
        assert!(events
            .iter()
            .any(|e| matches!(e, StreamEvent::Finish { .. })));
        assert!(events
            .iter()
            .any(|e| matches!(e, StreamEvent::Usage(u) if u.total_tokens == 12)));
    }

    #[test]
    fn non_stream_response_parses_content_tools_and_usage() {
        let payload = json!({
            "id": "chatcmpl-1",
            "model": "glm-5.3",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "done",
                    "tool_calls": [{"id": "c1", "function": {"name": "f", "arguments": "{}"}}]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3}
        });
        let response = response_from_payload(&payload, "glm-5.3");
        assert_eq!(response.choices[0].message.text(), "done");
        assert_eq!(response.choices[0].message.tool_calls[0].name, "f");
        assert_eq!(
            response.choices[0].finish_reason.as_deref(),
            Some("tool_calls")
        );
        assert_eq!(response.usage.unwrap().total_tokens, 3);
    }
}
