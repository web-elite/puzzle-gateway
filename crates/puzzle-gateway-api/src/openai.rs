//! OpenAI-compatible wire protocol.
//!
//! Served endpoints:
//! * `POST /v1/chat/completions` (streaming and non-streaming)
//! * `GET  /v1/models`
//! * `POST /v1/responses` (non-streaming shim over the Chat Completions engine)
//!
//! Anything the gateway cannot honestly emulate returns an explicit
//! `unsupported_capability` error instead of a fabricated success.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::time::{Duration, Instant};

use axum::extract::{Extension, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use futures::StreamExt;
use puzzle_core::canonical::{
    ChatRequest, ChatResponse, ContentPart, Message, Role, StreamEvent, ToolCall, ToolChoice,
    ToolDef, Usage,
};
use puzzle_core::domain::RequestLogEntry;
use puzzle_core::{Error, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::auth::AuthContext;
use crate::service::AppState;
use crate::{ApiError, ApiResult};

// ---------------------------------------------------------------------------
// request parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ChatBody {
    pub model: String,
    #[serde(default)]
    pub messages: Vec<MessageIn>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub tools: Vec<ToolIn>,
    #[serde(default)]
    pub tool_choice: Option<Value>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub top_p: Option<f64>,
    #[serde(default, alias = "max_completion_tokens")]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub stop: Option<StopIn>,
    #[serde(default)]
    pub response_format: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum StopIn {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Deserialize)]
pub struct MessageIn {
    pub role: String,
    #[serde(default)]
    pub content: Option<ContentIn>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallIn>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reasoning_content: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ContentIn {
    Text(String),
    Parts(Vec<PartIn>),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PartIn {
    Text { text: String },
    InputText { text: String },
    OutputText { text: String },
    ImageUrl { image_url: ImageUrlIn },
    InputImage { image_url: UrlOrObject },
}

#[derive(Debug, Deserialize)]
pub struct ImageUrlIn {
    pub url: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum UrlOrObject {
    Url(String),
    Object { url: String },
}

#[derive(Debug, Deserialize)]
pub struct ToolCallIn {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub function: Option<FunctionCallIn>,
}

#[derive(Debug, Deserialize)]
pub struct FunctionCallIn {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct ToolIn {
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub function: Option<FunctionDefIn>,
}

#[derive(Debug, Deserialize)]
pub struct FunctionDefIn {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub parameters: Option<Value>,
}

impl MessageIn {
    pub fn into_message(self) -> Result<Message> {
        let role = match self.role.as_str() {
            "system" | "developer" => Role::System,
            "user" => Role::User,
            "assistant" => Role::Assistant,
            "tool" | "function" => Role::Tool,
            other => {
                return Err(Error::InvalidRequest(format!(
                    "unsupported message role '{other}'"
                )))
            }
        };
        let content = match self.content {
            Some(ContentIn::Text(text)) => vec![ContentPart::text(text)],
            Some(ContentIn::Parts(parts)) => parts
                .into_iter()
                .map(|part| match part {
                    PartIn::Text { text }
                    | PartIn::InputText { text }
                    | PartIn::OutputText { text } => ContentPart::text(text),
                    PartIn::ImageUrl { image_url } => ContentPart::Image {
                        url: image_url.url,
                        detail: image_url.detail,
                    },
                    PartIn::InputImage { image_url } => ContentPart::Image {
                        url: match image_url {
                            UrlOrObject::Url(url) => url,
                            UrlOrObject::Object { url } => url,
                        },
                        detail: None,
                    },
                })
                .collect(),
            None => Vec::new(),
        };

        let tool_calls = self
            .tool_calls
            .into_iter()
            .map(|call| {
                let function = call.function.unwrap_or(FunctionCallIn {
                    name: None,
                    arguments: None,
                });
                ToolCall {
                    id: call
                        .id
                        .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4().simple())),
                    name: function.name.unwrap_or_default(),
                    arguments: match function.arguments {
                        Some(Value::String(raw)) => raw,
                        Some(other) => other.to_string(),
                        None => "{}".to_string(),
                    },
                }
            })
            .collect();

        Ok(Message {
            role,
            content,
            tool_calls,
            tool_call_id: self.tool_call_id,
            name: self.name,
            reasoning: self.reasoning_content,
        })
    }
}

impl ChatBody {
    pub fn into_request(self) -> Result<ChatRequest> {
        if self.messages.is_empty() {
            return Err(Error::InvalidRequest(
                "'messages' must contain at least one message".into(),
            ));
        }
        let messages = self
            .messages
            .into_iter()
            .map(MessageIn::into_message)
            .collect::<Result<Vec<_>>>()?;

        let tools = self
            .tools
            .into_iter()
            .map(|tool| {
                let kind = tool.kind.as_deref().unwrap_or("function");
                if kind != "function" {
                    return Err(Error::Unsupported(format!(
                        "tool type '{kind}' cannot be forwarded to an OpenAI-compatible upstream"
                    )));
                }
                let function = tool.function.ok_or_else(|| {
                    Error::InvalidRequest("a tool entry has no 'function' object".into())
                })?;
                Ok(ToolDef {
                    name: function.name,
                    description: function.description,
                    parameters: function
                        .parameters
                        .unwrap_or_else(|| json!({ "type": "object" })),
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let tool_choice = match self.tool_choice {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => Some(match value.as_str() {
                "auto" => ToolChoice::Auto,
                "none" => ToolChoice::None,
                "required" | "any" => ToolChoice::Required,
                other => {
                    return Err(Error::InvalidRequest(format!(
                        "unsupported tool_choice '{other}'"
                    )))
                }
            }),
            Some(Value::Object(object)) => {
                let name = object
                    .get("function")
                    .and_then(|function| function.get("name"))
                    .and_then(|name| name.as_str())
                    .or_else(|| object.get("name").and_then(|name| name.as_str()));
                match name {
                    Some(name) => Some(ToolChoice::Function(name.to_string())),
                    None => {
                        return Err(Error::InvalidRequest(
                            "tool_choice object has no function name".into(),
                        ))
                    }
                }
            }
            Some(_) => return Err(Error::InvalidRequest("invalid tool_choice value".into())),
        };

        let stop = match self.stop {
            None => Vec::new(),
            Some(StopIn::One(value)) => vec![value],
            Some(StopIn::Many(values)) => values,
        };

        Ok(ChatRequest {
            model: self.model,
            messages,
            tools,
            tool_choice,
            temperature: self.temperature,
            top_p: self.top_p,
            max_tokens: self.max_tokens,
            stop,
            stream: self.stream,
            response_format: self.response_format,
            extra: self.extra,
        })
    }
}

// ---------------------------------------------------------------------------
// response rendering
// ---------------------------------------------------------------------------

fn message_json(message: &Message) -> Value {
    let mut object = Map::new();
    object.insert("role".into(), json!("assistant"));
    let text = message.text();
    if text.is_empty() {
        object.insert("content".into(), Value::Null);
    } else {
        object.insert("content".into(), json!(text));
    }
    if !message.tool_calls.is_empty() {
        object.insert(
            "tool_calls".into(),
            Value::Array(
                message
                    .tool_calls
                    .iter()
                    .map(|call| {
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": {"name": call.name, "arguments": call.arguments}
                        })
                    })
                    .collect(),
            ),
        );
    }
    if let Some(reasoning) = &message.reasoning {
        object.insert("reasoning_content".into(), json!(reasoning));
    }
    Value::Object(object)
}

pub fn response_json(response: &ChatResponse, requested_model: &str) -> Value {
    let choices: Vec<Value> = response
        .choices
        .iter()
        .map(|choice| {
            json!({
                "index": choice.index,
                "message": message_json(&choice.message),
                "finish_reason": choice.finish_reason,
            })
        })
        .collect();

    let mut payload = json!({
        "id": response.id,
        "object": "chat.completion",
        "created": Utc::now().timestamp(),
        "model": requested_model,
        "choices": choices,
    });
    if let Some(usage) = response.usage {
        payload["usage"] = json!({
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens,
        });
    }
    payload
}

fn chunk_json(
    id: &str,
    model: &str,
    created: i64,
    delta: Value,
    finish_reason: Option<&str>,
    usage: Option<Usage>,
) -> Value {
    let usage = match usage {
        Some(usage) => json!({
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens,
        }),
        None => Value::Null,
    };
    json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason,
        }],
        "usage": usage,
    })
}

fn sse_json(payload: Value) -> Event {
    Event::default().data(payload.to_string())
}

fn tool_delta_json(index: u32, id: Option<&str>, name: Option<&str>, arguments: &str) -> Value {
    let mut function = Map::new();
    if let Some(name) = name {
        function.insert("name".into(), json!(name));
    }
    function.insert("arguments".into(), json!(arguments));

    let mut call = Map::new();
    call.insert("index".into(), json!(index));
    if let Some(id) = id {
        call.insert("id".into(), json!(id));
        call.insert("type".into(), json!("function"));
    }
    call.insert("function".into(), Value::Object(function));

    json!({ "tool_calls": [Value::Object(call)] })
}

// ---------------------------------------------------------------------------
// handlers
// ---------------------------------------------------------------------------

pub async fn chat_completions(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let body: ChatBody = serde_json::from_value(body).map_err(|error| {
        ApiError(Error::InvalidRequest(format!(
            "invalid request body: {error}"
        )))
    })?;
    let requested_model = body.model.clone();
    let wants_stream = body.stream;
    let request = body.into_request().map_err(ApiError)?;
    state.check_limits(&ctx.key).map_err(ApiError)?;

    if wants_stream {
        return stream_chat(state, ctx, request, requested_model).await;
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
            let mut response =
                Json(response_json(&completed.response, &requested_model)).into_response();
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
            Err(ApiError(error))
        }
    }
}

async fn stream_chat(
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

    let id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());
    let created = Utc::now().timestamp();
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
        let mut role_sent = false;
        let mut usage: Option<Usage> = None;
        let mut finish: Option<String> = None;
        let mut failure_code: Option<String> = None;

        while let Some(item) = upstream.next().await {
            match item {
                Ok(StreamEvent::Delta { text }) => {
                    if !role_sent {
                        role_sent = true;
                        yield Ok::<Event, Infallible>(sse_json(chunk_json(
                            &id, &model, created,
                            json!({"role": "assistant", "content": ""}),
                            None, None,
                        )));
                    }
                    yield Ok::<Event, Infallible>(sse_json(chunk_json(
                        &id, &model, created, json!({ "content": text }), None, None,
                    )));
                }
                Ok(StreamEvent::ReasoningDelta { text }) => {
                    if !role_sent {
                        role_sent = true;
                        yield Ok::<Event, Infallible>(sse_json(chunk_json(
                            &id, &model, created,
                            json!({"role": "assistant", "content": ""}),
                            None, None,
                        )));
                    }
                    yield Ok::<Event, Infallible>(sse_json(chunk_json(
                        &id, &model, created, json!({ "reasoning_content": text }), None, None,
                    )));
                }
                Ok(StreamEvent::ToolCallDelta { index, id: call_id, name, arguments }) => {
                    if !role_sent {
                        role_sent = true;
                        yield Ok::<Event, Infallible>(sse_json(chunk_json(
                            &id, &model, created,
                            json!({"role": "assistant", "content": ""}),
                            None, None,
                        )));
                    }
                    yield Ok::<Event, Infallible>(sse_json(chunk_json(
                        &id, &model, created,
                        tool_delta_json(index, call_id.as_deref(), name.as_deref(), &arguments),
                        None, None,
                    )));
                }
                Ok(StreamEvent::Usage(value)) => usage = Some(value),
                Ok(StreamEvent::Finish { reason }) => finish = Some(reason),
                Ok(StreamEvent::Failure { message, code }) => {
                    failure_code = Some(code.clone());
                    yield Ok::<Event, Infallible>(sse_json(json!({
                        "error": {"message": message, "type": "upstream_error", "code": code}
                    })));
                    break;
                }
                Err(error) => {
                    failure_code = Some(error.code());
                    yield Ok::<Event, Infallible>(sse_json(
                        serde_json::to_value(error.envelope()).unwrap_or(Value::Null)
                    ));
                    break;
                }
            }
        }

        if failure_code.is_none() {
            yield Ok::<Event, Infallible>(sse_json(chunk_json(
                &id, &model, created, json!({}), finish.as_deref(), usage,
            )));
            yield Ok::<Event, Infallible>(Event::default().data("[DONE]"));
        }

        let mut entry = RequestLogEntry::new(&user_id, &model);
        entry.api_key_id = Some(key_id);
        entry.provider_id = Some(provider_id);
        entry.account_id = Some(account_id);
        entry.model_id = Some(model_id);
        entry.status = if failure_code.is_some() { 502 } else { 200 };
        entry.error_code = failure_code;
        entry.duration_ms = started.elapsed().as_millis() as i64;
        entry.retries = retries;
        entry.streamed = true;
        entry.routing_reason = Some(reason);
        if let Some(usage) = usage {
            entry.prompt_tokens = Some(usage.prompt_tokens as i64);
            entry.completion_tokens = Some(usage.completion_tokens as i64);
        }
        state.record(entry).await;
    };

    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    crate::no_store(&mut response);
    Ok(response)
}

pub async fn list_models(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let snapshot = state.snapshot(&ctx.key.user_id).await.map_err(ApiError)?;
    let mut seen = BTreeSet::new();
    let mut data = Vec::new();

    for candidate in &snapshot.candidates {
        if !seen.insert(candidate.model_id.clone()) {
            continue;
        }
        data.push(json!({
            "id": candidate.model_id,
            "object": "model",
            "created": 0,
            "owned_by": candidate.provider_slug,
            "capabilities": {
                "streaming": candidate.capabilities.streaming,
                "tools": candidate.capabilities.tools,
                "images": candidate.capabilities.images,
                "reasoning": candidate.capabilities.reasoning,
            }
        }));
    }

    for chain in &snapshot.chains {
        if !seen.insert(chain.alias.clone()) {
            continue;
        }
        data.push(json!({
            "id": chain.alias,
            "object": "model",
            "created": 0,
            "owned_by": "puzzle-router",
            "routing": {"steps": chain.steps}
        }));
    }

    Ok(Json(json!({ "object": "list", "data": data })))
}

#[derive(Debug, Deserialize)]
struct ResponsesBody {
    pub model: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
}

pub async fn responses(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let body: ResponsesBody = serde_json::from_value(body).map_err(|error| {
        ApiError(Error::InvalidRequest(format!(
            "invalid request body: {error}"
        )))
    })?;

    if body.stream {
        return Err(ApiError(Error::Unsupported(
            "streaming for /v1/responses is not implemented; use /v1/chat/completions with \
             stream=true, or send stream=false"
                .into(),
        )));
    }

    let requested_model = body.model.clone();
    let messages = input_messages(&body.input).map_err(ApiError)?;
    let mut messages_with_instructions = Vec::new();
    if let Some(instructions) = body.instructions {
        messages_with_instructions.push(Message {
            role: Role::System,
            content: vec![ContentPart::text(instructions)],
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
            reasoning: None,
        });
    }
    messages_with_instructions.extend(messages);

    let request = ChatRequest {
        model: body.model,
        messages: messages_with_instructions,
        tools: Vec::new(),
        tool_choice: None,
        temperature: body.temperature,
        top_p: None,
        max_tokens: body.max_output_tokens,
        stop: Vec::new(),
        stream: false,
        response_format: None,
        extra: Map::new(),
    };

    state.check_limits(&ctx.key).map_err(ApiError)?;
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

            let message = completed
                .response
                .choices
                .first()
                .map(|choice| &choice.message);
            let text = message.map(Message::text).unwrap_or_default();
            let mut output = Vec::new();
            if !text.is_empty() {
                output.push(json!({
                    "type": "message",
                    "id": format!("msg_{}", uuid::Uuid::new_v4().simple()),
                    "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": text, "annotations": []}]
                }));
            }
            if let Some(message) = message {
                for call in &message.tool_calls {
                    output.push(json!({
                        "type": "function_call",
                        "id": format!("fc_{}", uuid::Uuid::new_v4().simple()),
                        "call_id": call.id,
                        "name": call.name,
                        "arguments": call.arguments,
                        "status": "completed"
                    }));
                }
            }
            let usage = completed.response.usage.unwrap_or_default();
            let payload = json!({
                "id": format!("resp_{}", uuid::Uuid::new_v4().simple()),
                "object": "response",
                "created_at": Utc::now().timestamp(),
                "status": "completed",
                "model": requested_model,
                "output": output,
                "usage": {
                    "input_tokens": usage.prompt_tokens,
                    "output_tokens": usage.completion_tokens,
                    "total_tokens": usage.total_tokens,
                }
            });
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
            Err(ApiError(error))
        }
    }
}

fn input_messages(input: &Value) -> Result<Vec<Message>> {
    match input {
        Value::String(text) => Ok(vec![Message::user_text(text.clone())]),
        Value::Array(items) => {
            if items.is_empty() {
                return Err(Error::InvalidRequest("'input' must not be empty".into()));
            }
            let mut messages = Vec::new();
            for item in items {
                let message: MessageIn = serde_json::from_value(item.clone()).map_err(|error| {
                    Error::InvalidRequest(format!("invalid input item: {error}"))
                })?;
                messages.push(message.into_message()?);
            }
            Ok(messages)
        }
        Value::Null => Err(Error::InvalidRequest(
            "'input' is required for /v1/responses".into(),
        )),
        _ => Err(Error::InvalidRequest(
            "'input' must be a string or an array of messages".into(),
        )),
    }
}
