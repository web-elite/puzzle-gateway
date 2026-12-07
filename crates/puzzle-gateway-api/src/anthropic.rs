//! Anthropic Messages-compatible protocol.
//!
//! `POST /v1/messages` accepts the documented Anthropic request shape and
//! returns either a `message` object or the documented SSE event sequence
//! (`message_start`, `content_block_*`, `message_delta`, `message_stop`).
//!
//! Deviation, documented in `docs/API.md`: token usage is only known when the
//! upstream finishes, so `message_start` reports `input_tokens: 0` and the real
//! counts arrive in `message_delta`.

use std::convert::Infallible;
use std::time::{Duration, Instant};

use axum::extract::{Extension, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::StreamExt;
use puzzle_core::canonical::{
    ChatRequest, ContentPart, Message, Role, StreamEvent, ToolCall, ToolChoice, ToolDef, Usage,
};
use puzzle_core::domain::RequestLogEntry;
use puzzle_core::{Error, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::auth::AuthContext;
use crate::service::AppState;
use crate::{ApiError, ApiResult};

#[derive(Debug, Deserialize)]
pub struct MessagesBody {
    pub model: String,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub messages: Vec<AnthMessage>,
    #[serde(default)]
    pub system: Option<Value>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub tools: Vec<AnthTool>,
    #[serde(default)]
    pub tool_choice: Option<Value>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub top_p: Option<f64>,
    #[serde(default)]
    pub stop_sequences: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct AnthMessage {
    pub role: String,
    #[serde(default)]
    pub content: Value,
}

#[derive(Debug, Deserialize)]
pub struct AnthTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input_schema: Option<Value>,
}

// ---------------------------------------------------------------------------
// request conversion
// ---------------------------------------------------------------------------

fn system_parts(system: &Value) -> Result<Vec<ContentPart>> {
    match system {
        Value::String(text) => Ok(vec![ContentPart::text(text.clone())]),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| {
                let kind = block.get("type").and_then(Value::as_str).unwrap_or("text");
                if kind != "text" {
                    return Err(Error::Unsupported(format!(
                        "system block type '{kind}' is not supported"
                    )));
                }
                Ok(ContentPart::text(
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                ))
            })
            .collect(),
        _ => Err(Error::InvalidRequest(
            "'system' must be a string or an array of text blocks".into(),
        )),
    }
}

fn image_url(block: &Value) -> Result<String> {
    let source = block
        .get("source")
        .ok_or_else(|| Error::InvalidRequest("image block has no 'source'".into()))?;
    match source.get("type").and_then(Value::as_str).unwrap_or("") {
        "url" => source
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Error::InvalidRequest("image url source has no 'url'".into())),
        "base64" => {
            let media = source
                .get("media_type")
                .and_then(Value::as_str)
                .unwrap_or("image/png");
            let data = source
                .get("data")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::InvalidRequest("image base64 source has no 'data'".into()))?;
            Ok(format!("data:{media};base64,{data}"))
        }
        other => Err(Error::Unsupported(format!(
            "image source type '{other}' is not supported"
        ))),
    }
}

fn convert_message(message: &AnthMessage) -> Result<Vec<Message>> {
    let role = match message.role.as_str() {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        other => {
            return Err(Error::InvalidRequest(format!(
                "unsupported message role '{other}'"
            )))
        }
    };

    let blocks: Vec<Value> = match &message.content {
        Value::String(text) => vec![json!({"type": "text", "text": text})],
        Value::Array(blocks) => blocks.clone(),
        Value::Null => Vec::new(),
        _ => {
            return Err(Error::InvalidRequest(
                "message 'content' must be a string or an array of blocks".into(),
            ))
        }
    };

    let mut parts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut tool_results: Vec<(String, String)> = Vec::new();

    for block in blocks {
        match block.get("type").and_then(Value::as_str).unwrap_or("text") {
            "text" => parts.push(ContentPart::text(
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )),
            "image" => parts.push(ContentPart::Image {
                url: image_url(&block)?,
                detail: None,
            }),
            "tool_use" => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::InvalidRequest("tool_use block has no 'id'".into()))?;
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::InvalidRequest("tool_use block has no 'name'".into()))?;
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                tool_calls.push(ToolCall {
                    id: id.to_string(),
                    name: name.to_string(),
                    arguments: input.to_string(),
                });
            }
            "tool_result" => {
                let id = block
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        Error::InvalidRequest("tool_result block has no 'tool_use_id'".into())
                    })?;
                let text = match block.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Array(items)) => items
                        .iter()
                        .filter_map(|item| item.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                tool_results.push((id.to_string(), text));
            }
            other => {
                return Err(Error::Unsupported(format!(
                    "anthropic content block '{other}' is not supported"
                )))
            }
        }
    }

    let mut out = Vec::new();
    for (id, text) in tool_results {
        out.push(Message {
            role: Role::Tool,
            content: vec![ContentPart::text(text)],
            tool_calls: Vec::new(),
            tool_call_id: Some(id),
            name: None,
            reasoning: None,
        });
    }
    if !parts.is_empty() || !tool_calls.is_empty() {
        out.push(Message {
            role,
            content: parts,
            tool_calls,
            tool_call_id: None,
            name: None,
            reasoning: None,
        });
    }
    if out.is_empty() {
        return Err(Error::InvalidRequest("message has no content".into()));
    }
    Ok(out)
}

impl MessagesBody {
    fn into_request(self) -> Result<ChatRequest> {
        if self.messages.is_empty() {
            return Err(Error::InvalidRequest(
                "'messages' must contain at least one message".into(),
            ));
        }
        let mut messages = Vec::new();
        if let Some(system) = &self.system {
            if let Some(system) = system.as_str() {
                if !system.is_empty() {
                    messages.push(Message {
                        role: Role::System,
                        content: vec![ContentPart::text(system)],
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        name: None,
                        reasoning: None,
                    });
                }
            } else {
                let parts = system_parts(system)?;
                if !parts.is_empty() {
                    messages.push(Message {
                        role: Role::System,
                        content: parts,
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        name: None,
                        reasoning: None,
                    });
                }
            }
        }
        for message in &self.messages {
            messages.extend(convert_message(message)?);
        }

        let tools = self
            .tools
            .into_iter()
            .map(|tool| ToolDef {
                name: tool.name,
                description: tool.description,
                parameters: tool
                    .input_schema
                    .unwrap_or_else(|| json!({"type": "object"})),
            })
            .collect();

        let tool_choice = match self.tool_choice {
            None | Some(Value::Null) => None,
            Some(value) => match value.get("type").and_then(Value::as_str) {
                Some("auto") => Some(ToolChoice::Auto),
                Some("any") => Some(ToolChoice::Required),
                Some("none") => Some(ToolChoice::None),
                Some("tool") => value
                    .get("name")
                    .and_then(Value::as_str)
                    .map(|name| ToolChoice::Function(name.to_string())),
                other => {
                    return Err(Error::InvalidRequest(format!(
                        "unsupported tool_choice type {other:?}"
                    )))
                }
            },
        };

        Ok(ChatRequest {
            model: self.model,
            messages,
            tools,
            tool_choice,
            temperature: self.temperature,
            top_p: self.top_p,
            max_tokens: self.max_tokens,
            stop: self.stop_sequences,
            stream: self.stream,
            response_format: None,
            extra: Map::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// response conversion
// ---------------------------------------------------------------------------

fn stop_reason(finish: Option<&str>) -> &'static str {
    match finish {
        Some("length") => "max_tokens",
        Some("tool_calls") | Some("function_call") => "tool_use",
        Some("content_filter") => "refusal",
        Some("stop") | None => "end_turn",
        Some(_) => "end_turn",
    }
}

fn message_json(
    response: &puzzle_core::canonical::ChatResponse,
    requested_model: &str,
) -> Result<Value> {
    let mut content = Vec::new();
    if let Some(message) = response.choices.first().map(|choice| &choice.message) {
        let text = message.text();
        if !text.is_empty() {
            content.push(json!({"type": "text", "text": text}));
        }
        for call in &message.tool_calls {
            let input: Value =
                serde_json::from_str(&call.arguments).map_err(|_| Error::Upstream {
                    provider: "gateway".into(),
                    status: None,
                    code: "invalid_tool_arguments".into(),
                    message: format!(
                        "the model returned tool arguments that are not valid JSON for '{}'",
                        call.name
                    ),
                    retryable: false,
                })?;
            content.push(json!({
                "type": "tool_use",
                "id": call.id,
                "name": call.name,
                "input": input,
            }));
        }
    }
    let usage = response.usage.unwrap_or_default();
    Ok(json!({
        "id": format!("msg_{}", response.id),
        "type": "message",
        "role": "assistant",
        "model": requested_model,
        "content": content,
        "stop_reason": stop_reason(response.choices.first().and_then(|c| c.finish_reason.as_deref())),
        "stop_sequence": null,
        "usage": {"input_tokens": usage.prompt_tokens, "output_tokens": usage.completion_tokens},
    }))
}

fn event(name: &str, payload: Value) -> Event {
    Event::default().event(name).data(payload.to_string())
}

// ---------------------------------------------------------------------------
// handlers
// ---------------------------------------------------------------------------

pub async fn messages(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let body: MessagesBody = serde_json::from_value(body).map_err(|error| {
        ApiError(Error::InvalidRequest(format!(
            "invalid request body: {error}"
        )))
    })?;
    let requested_model = body.model.clone();
    let wants_stream = body.stream;
    let request = body.into_request().map_err(ApiError)?;
    state.check_limits(&ctx.key).map_err(ApiError)?;

    if wants_stream {
        return stream_messages(state, ctx, request, requested_model).await;
    }

    let started = Instant::now();
    match state.chat(&ctx.key.user_id, &request).await {
        Ok(completed) => {
            let elapsed = started.elapsed().as_millis() as i64;
            state
                .record_completed(
                    &ctx.key.user_id,
                    &ctx.key.id,
                    &requested_model,
                    &completed,
                    elapsed,
                )
                .await;
            let payload = message_json(&completed.response, &requested_model).map_err(ApiError)?;
            let mut response = Json(payload).into_response();
            crate::no_store(&mut response);
            Ok(response)
        }
        Err(error) => {
            let elapsed = started.elapsed().as_millis() as i64;
            state
                .record_failure(
                    &ctx.key.user_id,
                    &ctx.key.id,
                    &requested_model,
                    &error,
                    elapsed,
                    false,
                )
                .await;
            Err(ApiError(anthropic_error(error)))
        }
    }
}

/// Anthropic clients expect `{"type":"error","error":{...}}`.
fn anthropic_error(error: Error) -> Error {
    match error {
        Error::Unauthorized => Error::Unauthorized,
        other => Error::Upstream {
            provider: "gateway".into(),
            status: Some(other.status_code()),
            code: other.code(),
            message: other.to_string(),
            retryable: other.retryable(),
        },
    }
}

async fn stream_messages(
    state: AppState,
    ctx: AuthContext,
    request: ChatRequest,
    requested_model: String,
) -> ApiResult<Response> {
    let started = Instant::now();
    let open = match state
        .open_stream(&ctx.key.user_id, &request, Some(&ctx.key.id))
        .await
    {
        Ok(open) => open,
        Err(error) => {
            let elapsed = started.elapsed().as_millis() as i64;
            state
                .record_failure(
                    &ctx.key.user_id,
                    &ctx.key.id,
                    &requested_model,
                    &error,
                    elapsed,
                    true,
                )
                .await;
            return Err(ApiError(error));
        }
    };

    let message_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
    let model = requested_model.clone();
    let user_id = ctx.key.user_id.clone();
    let key_id = ctx.key.id.clone();
    let model_id = open.model_id.clone();
    let provider_id = open.provider_id.clone();
    let account_id = open.account_id.clone();
    let reason = open.reason.clone();
    let retries = open.retries;
    let mut upstream = open.stream;

    let stream = async_stream::stream! {
        let mut next_index: u32 = 0;
        let mut open_block: Option<(u32, &'static str)> = None;
        let mut tool_blocks: Vec<(u32, u32, String)> = Vec::new();
        let mut usage = Usage::default();
        let mut failure: Option<String> = None;
        let mut finish: Option<String> = None;

        yield Ok::<Event, Infallible>(event("message_start", json!({
            "type": "message_start",
            "message": {
                "id": message_id,
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {"input_tokens": 0, "output_tokens": 0}
            }
        })));

        while let Some(item) = upstream.next().await {
            match item {
                Ok(StreamEvent::Delta { text }) => {
                    if open_block.map(|(_, kind)| kind) != Some("text") {
                        if let Some((index, _)) = open_block.take() {
                            yield Ok::<Event, Infallible>(event("content_block_stop", json!({
                                "type": "content_block_stop", "index": index
                            })));
                        }
                        let index = next_index;
                        next_index += 1;
                        open_block = Some((index, "text"));
                        yield Ok::<Event, Infallible>(event("content_block_start", json!({
                            "type": "content_block_start",
                            "index": index,
                            "content_block": {"type": "text", "text": ""}
                        })));
                    }
                    let index = open_block.map(|(index, _)| index).unwrap_or(0);
                    yield Ok::<Event, Infallible>(event("content_block_delta", json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": {"type": "text_delta", "text": text}
                    })));
                }
                Ok(StreamEvent::ReasoningDelta { text }) => {
                    if open_block.map(|(_, kind)| kind) != Some("thinking") {
                        if let Some((index, _)) = open_block.take() {
                            yield Ok::<Event, Infallible>(event("content_block_stop", json!({
                                "type": "content_block_stop", "index": index
                            })));
                        }
                        let index = next_index;
                        next_index += 1;
                        open_block = Some((index, "thinking"));
                        yield Ok::<Event, Infallible>(event("content_block_start", json!({
                            "type": "content_block_start",
                            "index": index,
                            "content_block": {"type": "thinking", "thinking": "", "signature": ""}
                        })));
                    }
                    let index = open_block.map(|(index, _)| index).unwrap_or(0);
                    yield Ok::<Event, Infallible>(event("content_block_delta", json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": {"type": "thinking_delta", "thinking": text}
                    })));
                }
                Ok(StreamEvent::ToolCallDelta { index, id: call_id, name, arguments }) => {
                    let existing = tool_blocks
                        .iter()
                        .find(|(upstream_index, _, _)| *upstream_index == index)
                        .map(|(_, anthropic_index, _)| *anthropic_index);

                    let anthropic_index = match existing {
                        Some(anthropic_index) => anthropic_index,
                        None => {
                            let (Some(call_id), Some(name)) = (call_id.clone(), name.clone()) else {
                                failure =
                                    Some("upstream started a tool call without an id or name".into());
                                break;
                            };
                            if let Some((block_index, _)) = open_block.take() {
                                yield Ok::<Event, Infallible>(event("content_block_stop", json!({
                                    "type": "content_block_stop", "index": block_index
                                })));
                            }
                            let anthropic_index = next_index;
                            next_index += 1;
                            tool_blocks.push((index, anthropic_index, call_id.clone()));
                            open_block = None;
                            yield Ok::<Event, Infallible>(event("content_block_start", json!({
                                "type": "content_block_start",
                                "index": anthropic_index,
                                "content_block": {"type": "tool_use", "id": call_id, "name": name, "input": {}}
                            })));
                            anthropic_index
                        }
                    };

                    yield Ok::<Event, Infallible>(event("content_block_delta", json!({
                        "type": "content_block_delta",
                        "index": anthropic_index,
                        "delta": {"type": "input_json_delta", "partial_json": arguments}
                    })));
                }
                Ok(StreamEvent::Usage(value)) => usage = value,
                Ok(StreamEvent::Finish { reason }) => finish = Some(reason),
                Ok(StreamEvent::Failure { message, code }) => {
                    failure = Some(format!("{code}: {message}"));
                    break;
                }
                Err(error) => {
                    failure = Some(error.to_string());
                    break;
                }
            }
        }

        if failure.is_none() {
            if let Some((index, _)) = open_block.take() {
                yield Ok::<Event, Infallible>(event("content_block_stop", json!({
                    "type": "content_block_stop", "index": index
                })));
            }
            for (_, index, _) in &tool_blocks {
                yield Ok::<Event, Infallible>(event("content_block_stop", json!({
                    "type": "content_block_stop", "index": index
                })));
            }
            yield Ok::<Event, Infallible>(event("message_delta", json!({
                "type": "message_delta",
                "delta": {"stop_reason": stop_reason(finish.as_deref()), "stop_sequence": null},
                "usage": {
                    "input_tokens": usage.prompt_tokens,
                    "output_tokens": usage.completion_tokens,
                    "total_tokens": usage.total_tokens
                }
            })));
            yield Ok::<Event, Infallible>(event("message_stop", json!({"type": "message_stop"})));
        }

        let mut entry = RequestLogEntry::new(&user_id, &model);
        entry.api_key_id = Some(key_id);
        entry.provider_id = Some(provider_id);
        entry.account_id = Some(account_id);
        entry.model_id = Some(model_id);
        entry.status = if failure.is_some() { 502 } else { 200 };
        entry.error_code = failure;
        entry.duration_ms = started.elapsed().as_millis() as i64;
        entry.retries = retries;
        entry.streamed = true;
        entry.routing_reason = Some(reason);
        entry.prompt_tokens = Some(usage.prompt_tokens as i64);
        entry.completion_tokens = Some(usage.completion_tokens as i64);
        state.record(entry).await;
    };

    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    crate::no_store(&mut response);
    Ok(response)
}
