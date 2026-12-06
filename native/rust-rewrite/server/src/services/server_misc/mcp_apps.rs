//! The four `mcpApps.*` requests. An MCP app lives in an orchestration turn
//! item: `resolveMcpAppRequest` in apps/server/src/mcpApps/McpAppRequests.ts
//! looks the item up, and a turn item it cannot find is `not-an-app`.
//!
//! This lane keeps no orchestration turns, so every request resolves to that
//! same refusal. The payloads are still decoded strictly, so a malformed one
//! is told apart from an app that is simply not there.

use serde_json::{Value, json};

use super::wire;

pub struct Target {
    pub thread_id: String,
}

fn target(payload: &Value) -> Result<Target, String> {
    let fields = wire::object(payload, "payload")?;
    let thread_id = wire::id(fields.get("threadId"), "threadId")?;
    wire::id(fields.get("itemId"), "itemId")?;
    Ok(Target { thread_id })
}

pub fn decode_call_tool(payload: &Value) -> Result<Target, String> {
    let target = target(payload)?;
    let fields = wire::object(payload, "payload")?;
    wire::trimmed_non_empty(fields.get("name"), "name")?;
    match fields.get("arguments") {
        Some(Value::Object(_)) => Ok(target),
        _ => Err("arguments must be an object".to_owned()),
    }
}

pub fn decode_tool_info(payload: &Value) -> Result<Target, String> {
    let target = target(payload)?;
    let fields = wire::object(payload, "payload")?;
    wire::trimmed_non_empty(fields.get("name"), "name")?;
    Ok(target)
}

pub fn decode_read_resource(payload: &Value) -> Result<Target, String> {
    let target = target(payload)?;
    let fields = wire::object(payload, "payload")?;
    wire::trimmed_non_empty(fields.get("uri"), "uri")?;
    Ok(target)
}

pub fn decode_update_model_context(payload: &Value) -> Result<Target, String> {
    let target = target(payload)?;
    let fields = wire::object(payload, "payload")?;
    wire::id(fields.get("conversationThreadId"), "conversationThreadId")?;
    if let Some(content) = fields.get("content").filter(|value| !value.is_null())
        && !content.is_array()
    {
        return Err("content must be an array".to_owned());
    }
    if let Some(structured) = fields
        .get("structuredContent")
        .filter(|value| !value.is_null())
        && !structured.is_object()
    {
        return Err("structuredContent must be an object".to_owned());
    }
    Ok(target)
}

/// `McpAppRequestError`. `not-an-app` is the reason the original gives for a
/// turn item that holds no app.
pub fn not_an_app(target: &Target) -> Value {
    json!({
        "_tag": "McpAppRequestError",
        "threadId": target.thread_id,
        "reason": "not-an-app",
    })
}
