use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::time::Duration;
#[cfg(not(test))]
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
#[cfg(test)]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::api::ApiClient;
use crate::attachments::{
    ensure_mcp_upload_allowed, initialize_mcp_file_policy, mcp_file_uploads_enabled,
    upload_item_attachment, AttachmentUpload,
};
use crate::config::Config;
use crate::i18n::{tr, tr_args};
use crate::internal_links::{LinkPreview, LinkPreviewActionKind, LinkPreviewResolver};
use crate::models::{parse_health_goal_parts, ItemAttributeFilter, ListItem, ShoppingList};
use crate::note::{ensure_task_list, normalize_list_type, safe_update_payload};
use crate::telemetry;

#[path = "mcp_lifecycle.rs"]
mod mcp_lifecycle;
use mcp_lifecycle::{apply_tool_annotations, insert_optional_i64, validate_tool_arguments};

const PROTOCOL_VERSION: &str = "2025-11-25";
const OPTIONAL_PREVIEW_BUDGET: Duration = Duration::from_millis(1_500);

fn empty_json_object() -> Value {
    Value::Object(Map::new())
}

#[derive(Clone, Copy)]
enum MessageFraming {
    ContentLength,
    JsonLine,
}

struct IncomingMessage {
    value: Value,
    framing: MessageFraming,
}

/// Run the MCP server over standard input and output.
#[cfg(not(test))]
pub(crate) async fn run_stdio() -> Result<(), String> {
    initialize_mcp_file_policy();
    let mut stdin = io::stdin();
    let mut stdout = io::stdout();
    run_with_io(&mut stdin, &mut stdout).await
}

#[cfg(test)]
pub(crate) async fn run_stdio() -> Result<(), String> {
    initialize_mcp_file_policy();
    let mut stdin = tokio::io::empty();
    let mut stdout = Vec::new();
    run_with_io(&mut stdin, &mut stdout).await
}

async fn run_with_io<R, W>(stdin: &mut R, stdout: &mut W) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = Vec::new();

    while let Some(message) = read_message(stdin, &mut buffer).await? {
        if let Some(response) = handle_message(message.value).await {
            write_message(stdout, &response, message.framing).await?;
        }
    }

    Ok(())
}

async fn handle_message(message: Value) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");

    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }

    let span = telemetry::TraceSpan::child("mcp.request", "mcp.request");
    span.set_tag("operation", mcp_method_trace_name(method));

    let id = id.unwrap_or(Value::Null);
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {
                "tools": {}
            },
            "serverInfo": {
                "name": "kramli-cli",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "ping" => Ok(empty_json_object()),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => handle_tool_call(message.get("params").unwrap_or(&Value::Null)).await,
        _ => {
            span.set_status(false);
            span.finish();
            return Some(error_response(id, -32601, &tr("mcp-method-not-found")));
        }
    };

    span.set_status(result.is_ok());
    span.finish();
    match result {
        Ok(value) => Some(json!({"jsonrpc": "2.0", "id": id, "result": value})),
        Err(message) => Some(error_response(id, -32603, &message)),
    }
}

async fn dispatch_named_tool(
    api: &ApiClient,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    if let Some(result) = crate::calendar::dispatch_calendar_tool(api, name, args).await {
        return result;
    }
    if let Some(result) = crate::time_tracking::dispatch_time_tool(api, name, args).await {
        return result;
    }
    if let Some(result) = dispatch_workspace_tool(api, name, args).await {
        return result;
    }
    match name {
        "list_items" => list_items(api, args).await,
        "create_item" => create_item(api, args).await,
        "update_item" => update_item(api, args).await,
        "toggle_item_done" => toggle_item_done(api, args).await,
        "reorder_item" => reorder_item(api, args).await,
        "delete_item" => delete_item(api, args).await,
        "upload_item_attachment" => upload_item_attachment_tool(api, args).await,
        "get_list" => get_list(api, args).await,
        "get_item" => get_item(api, args).await,
        "search" => search(api, args).await,
        "activity" => activity(api, args).await,
        "list_item_comments" => list_item_comments(api, args).await,
        "add_item_comment" => add_item_comment(api, args).await,
        "delete_item_comment" => delete_item_comment(api, args).await,
        "invite_member" => invite_member(api, args).await,
        "list_item_attachments" => list_item_attachments(api, args).await,
        "inspect_invite" => inspect_invite(api, args).await,
        "accept_invite" => accept_invite(api, args).await,
        _ => Err(tr_args("mcp-unknown-tool", &[("name", name.to_string())])),
    }
}

async fn dispatch_workspace_tool(
    api: &ApiClient,
    name: &str,
    args: &Map<String, Value>,
) -> Option<Result<Value, String>> {
    let result = match name {
        "list_lists" => list_lists(api).await,
        "create_list" => create_list(api, args).await,
        "update_list" => update_list(api, args).await,
        "delete_list" => delete_list(api, args).await,
        "list_folders" => list_folders(api).await,
        "create_folder" => create_folder(api, args).await,
        "update_folder" => update_folder(api, args).await,
        "delete_folder" => delete_folder(api, args).await,
        "list_members" => list_members(api, args).await,
        "remove_member" => remove_member(api, args).await,
        "update_member_role" => update_member_role(api, args).await,
        "undo_list" => undo_list(api, args).await,
        "redo_list" => redo_list(api, args).await,
        _ => return None,
    };
    Some(result)
}

async fn handle_tool_call(params: &Value) -> Result<Value, String> {
    initialize_mcp_file_policy();
    let config = Config::load();
    let api = ApiClient::new(&config)?;
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| tr("mcp-tool-name-missing"))?;
    let args = params
        .get("arguments")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if name == "upload_item_attachment" && !mcp_file_uploads_enabled() {
        return Err(tr("mcp-file-uploads-disabled"));
    }

    let span = telemetry::TraceSpan::child("mcp.tool", "mcp.tool");
    span.set_tag("action", mcp_tool_trace_name(name));
    span.set_data_i64("argument.count", args.len() as i64);

    let result = match validate_tool_arguments(name, &args) {
        Ok(()) if name == "get_item_attachment" => get_item_attachment(&api, &args).await,
        Ok(()) => dispatch_named_tool(&api, name, &args).await,
        Err(message) => Err(message),
    };
    if name == "get_item_attachment" {
        span.set_status(result.is_ok());
        span.finish();
        return Ok(result.unwrap_or_else(tool_error_result));
    }

    span.set_status(result.is_ok());
    span.finish();
    Ok(match result {
        Ok(mut value) => {
            restore_note_line_breaks(&mut value);
            let previews = if name == "inspect_invite" {
                serde_json::from_value::<LinkPreview>(value.clone())
                    .map(|preview| vec![preview])
                    .unwrap_or_default()
            } else if tool_resolves_link_previews(name) {
                let texts = tool_user_texts(name, &value);
                let mut resolver = LinkPreviewResolver::new(api.clone());
                tokio::time::timeout(
                    OPTIONAL_PREVIEW_BUDGET,
                    resolver.resolve_texts(texts.iter().map(String::as_str)),
                )
                .await
                .unwrap_or_default()
            } else {
                Vec::new()
            };
            tool_result_with_previews(value, previews, false)
        }
        Err(message) => tool_error_result(message),
    })
}

fn restore_note_line_breaks(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(notes)) = map.get_mut("notes") {
                *notes = notes
                    .replace("<br />", "\n")
                    .replace("<br/>", "\n")
                    .replace("<br>", "\n");
            }
            for child in map.values_mut() {
                restore_note_line_breaks(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                restore_note_line_breaks(item);
            }
        }
        _ => {}
    }
}

fn tool_resolves_link_previews(name: &str) -> bool {
    matches!(
        name,
        "list_lists"
            | "list_items"
            | "get_list"
            | "get_item"
            | "search"
            | "activity"
            | "list_item_comments"
    )
}

fn mcp_method_trace_name(method: &str) -> &'static str {
    match method {
        "initialize" => "initialize",
        "ping" => "ping",
        "tools/list" => "tools_list",
        "tools/call" => "tools_call",
        _ => "unknown",
    }
}

fn mcp_tool_trace_name(name: &str) -> &'static str {
    const KNOWN_TOOLS: &[&str] = &[
        "list_lists",
        "create_list",
        "update_list",
        "delete_list",
        "list_folders",
        "create_folder",
        "update_folder",
        "delete_folder",
        "list_members",
        "remove_member",
        "update_member_role",
        "undo_list",
        "redo_list",
        "list_items",
        "create_item",
        "update_item",
        "toggle_item_done",
        "reorder_item",
        "delete_item",
        "upload_item_attachment",
        "get_list",
        "get_item",
        "search",
        "activity",
        "list_item_comments",
        "add_item_comment",
        "delete_item_comment",
        "invite_member",
        "list_item_attachments",
        "get_item_attachment",
        "calendar_range",
        "calendar_sources",
        "list_calendar_feeds",
        "create_calendar_feed",
        "update_calendar_feed",
        "delete_calendar_feed",
        "update_item_schedule",
        "list_focus_sessions",
        "log_focus_session",
        "get_item_time_summary",
        "get_active_focus_recording",
        "start_focus_recording",
        "pause_focus_recording",
        "resume_focus_recording",
        "next_focus_phase",
        "stop_focus_recording",
        "discard_focus_recording",
        "update_focus_session",
        "delete_focus_session",
        "get_focus_recording_settings",
        "update_focus_recording_settings",
        "suggest_focus_tasks",
        "inspect_invite",
        "accept_invite",
    ];
    KNOWN_TOOLS
        .iter()
        .copied()
        .find(|candidate| *candidate == name)
        .unwrap_or("unknown")
}

async fn list_lists(api: &ApiClient) -> Result<Value, String> {
    let lists: Vec<ShoppingList> = api.lists_with_folder_names().await?;
    serde_json::to_value(lists).map_err(|e| e.to_string())
}

async fn create_list(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let mut body = Map::new();
    body.insert(
        "name".to_string(),
        Value::String(required_string(args, "name")?),
    );
    insert_optional_string(args, &mut body, "icon", "icon")?;
    insert_optional_string(args, &mut body, "color", "color")?;
    if let Some(folder_id) = optional_i64(args, "folder_id")? {
        body.insert("folder_id".to_string(), Value::from(folder_id));
    }
    if let Some(list_type) = optional_string(args, "list_type")? {
        body.insert(
            "list_type".to_string(),
            Value::String(normalize_list_type(Some(list_type)).unwrap_or_default()),
        );
    }
    if let Some(content) = optional_preserved_string(args, "note_content")? {
        body.insert("note_content".to_string(), Value::String(content));
    }
    api.post("/lists", &Value::Object(body)).await
}

async fn update_list(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let mut body = Map::new();
    insert_optional_string(args, &mut body, "name", "name")?;
    insert_clearable_string(args, &mut body, "icon", "icon")?;
    insert_clearable_string(args, &mut body, "color", "color")?;
    if let Some(folder_id) = args.get("folder_id") {
        if folder_id.is_null() {
            body.insert("folder_id".to_string(), Value::Null);
        } else {
            body.insert(
                "folder_id".to_string(),
                Value::from(required_i64(args, "folder_id")?),
            );
        }
    }

    if let Some(enabled) = optional_bool(args, "upvotes_enabled")? {
        body.insert("upvotes_enabled".to_string(), Value::Bool(enabled));
    }
    let note_content = optional_preserved_string(args, "note_content")?;
    if body.is_empty() && note_content.is_none() {
        return Err(tr("mcp-no-changes"));
    }
    let payload = if let Some(content) = note_content {
        let current: Value = api.get(&format!("/lists/{id}")).await?;
        safe_update_payload(&current, &content, body)?
    } else {
        Value::Object(body)
    };
    api.put(&format!("/lists/{id}"), &payload).await
}

async fn delete_list(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    if optional_bool(args, "confirmed")? != Some(true) {
        return Err(tr("mcp-delete-list-confirmation-required"));
    }
    let id = required_i64(args, "id")?;
    api.delete(&format!("/lists/{id}")).await
}

async fn list_folders(api: &ApiClient) -> Result<Value, String> {
    api.get("/folders").await
}

async fn create_folder(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let mut body = Map::new();
    body.insert(
        "name".to_string(),
        Value::String(required_string(args, "name")?),
    );
    insert_optional_string(args, &mut body, "icon", "icon")?;
    insert_optional_string(args, &mut body, "color", "color")?;
    insert_optional_i64(args, &mut body, "parent_folder_id")?;
    api.post("/folders", &Value::Object(body)).await
}

async fn update_folder(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let mut body = Map::new();
    insert_optional_string(args, &mut body, "name", "name")?;
    insert_clearable_string(args, &mut body, "icon", "icon")?;
    insert_clearable_string(args, &mut body, "color", "color")?;
    insert_optional_i64(args, &mut body, "parent_folder_id")?;
    if body.is_empty() {
        return Err(tr("mcp-no-changes"));
    }
    api.put(&format!("/folders/{id}"), &Value::Object(body))
        .await
}

async fn delete_folder(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    api.delete(&format!("/folders/{id}")).await
}

async fn list_members(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let list_id = required_i64(args, "list_id")?;
    api.get(&format!("/lists/{list_id}/members")).await
}

async fn remove_member(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let list_id = required_i64(args, "list_id")?;
    let user_id = required_i64(args, "user_id")?;
    api.delete(&format!("/lists/{list_id}/members/{user_id}"))
        .await
}

async fn update_member_role(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let list_id = required_i64(args, "list_id")?;
    let user_id = required_i64(args, "user_id")?;
    let role = required_string(args, "role")?;
    if !matches!(role.as_str(), "owner" | "admin" | "editor" | "viewer") {
        return Err(tr_args("mcp-argument-invalid", &[("name", "role".into())]));
    }
    let role = if role == "viewer" { "reader" } else { &role };
    api.patch_json(
        &format!("/lists/{list_id}/members/{user_id}"),
        &json!({"role": role}),
    )
    .await
}

async fn undo_list(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let list_id = required_i64(args, "list_id")?;
    api.post(&format!("/lists/{list_id}/undo"), &empty_json_object())
        .await
}

async fn redo_list(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let list_id = required_i64(args, "list_id")?;
    api.post(&format!("/lists/{list_id}/redo"), &empty_json_object())
        .await
}

#[derive(Default)]
struct ItemListQuery {
    open: bool,
    completed: bool,
    state: Option<String>,
    contains: Option<String>,
    newest: bool,
    oldest: bool,
    offset: Option<usize>,
    limit: Option<usize>,
}

impl ItemListQuery {
    fn parse(args: &Map<String, Value>) -> Result<Option<Self>, String> {
        for (first, second) in [
            ("open", "completed"),
            ("newest", "oldest"),
            ("untagged", "tag"),
            ("top_level", "parent_item_id"),
        ] {
            if argument_is_set(args, first) && argument_is_set(args, second) {
                return Err(tr_args(
                    "mcp-argument-conflict",
                    &[("first", first.into()), ("second", second.into())],
                ));
            }
        }
        let limit = optional_i64(args, "limit")?;
        if limit.is_some_and(|value| value < 0) {
            return Err(tr_args("mcp-argument-invalid", &[("name", "limit".into())]));
        }
        if limit == Some(0) {
            return Ok(None);
        }
        Ok(Some(Self {
            open: optional_bool(args, "open")?.unwrap_or(false),
            completed: optional_bool(args, "completed")?.unwrap_or(false),
            state: optional_string(args, "state")?.map(|value| value.to_ascii_lowercase()),
            contains: optional_string(args, "contains")?.map(|value| value.to_lowercase()),
            newest: optional_bool(args, "newest")?.unwrap_or(false),
            oldest: optional_bool(args, "oldest")?.unwrap_or(false),
            offset: optional_i64(args, "offset")?
                .map(|value| value.max(0) as usize)
                .filter(|value| *value > 0),
            limit: limit.map(|value| value as usize).filter(|value| *value > 0),
        }))
    }

    fn matches(&self, item: &ListItem, attributes: &ItemAttributeFilter) -> bool {
        if !attributes.matches(item) {
            return false;
        }
        let is_done = item.is_done.unwrap_or(false);
        if self.open && is_done || self.completed && !is_done {
            return false;
        }
        if let Some(state) = self.state.as_deref() {
            let item_state = item
                .progress
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if item_state != state {
                return false;
            }
        }
        self.contains
            .as_deref()
            .is_none_or(|query| item.contains_text_or_notes(query))
    }
}

fn argument_is_set(args: &Map<String, Value>, name: &str) -> bool {
    args.get(name).is_some_and(|value| !value.is_null())
}

async fn list_items(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let list_id = required_i64(args, "list_id")?;
    let Some(query) = ItemListQuery::parse(args)? else {
        return Ok(json!([]));
    };
    let attribute_filter = item_attribute_filter(api, list_id, args).await?;
    let items: Vec<ListItem> = api.get(&format!("/lists/{list_id}/items")).await?;
    let mut filtered: Vec<ListItem> = items
        .into_iter()
        .filter(|item| query.matches(item, &attribute_filter))
        .collect();

    if query.newest {
        filtered.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    } else if query.oldest {
        filtered.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    }

    crate::cli::page_items(&mut filtered, query.offset, query.limit);

    serde_json::to_value(filtered).map_err(|e| e.to_string())
}

async fn item_attribute_filter(
    api: &ApiClient,
    list_id: i64,
    args: &Map<String, Value>,
) -> Result<ItemAttributeFilter, String> {
    let priority = optional_string(args, "priority")?
        .map(|value| crate::cli::parse_priority(&value))
        .transpose()?;
    let assignee = match user_refs(args, "assignee")? {
        Some(references) => {
            crate::cli::resolve_user_refs(api, crate::cli::Scope::List(list_id), &references)
                .await?
                .first()
                .copied()
        }
        None => None,
    };
    Ok(ItemAttributeFilter {
        tag: optional_string(args, "tag")?,
        untagged: optional_bool(args, "untagged")?.unwrap_or(false),
        parent: optional_i64(args, "parent_item_id")?,
        top_level: optional_bool(args, "top_level")?.unwrap_or(false),
        assignee,
        priority,
    })
}

/// Read `name` as a single reference or an array of references, where each
/// reference is a numeric id or a string (handle, email or name).
fn user_refs(args: &Map<String, Value>, name: &str) -> Result<Option<Vec<String>>, String> {
    let reference = |value: &Value| match value {
        Value::Number(number) => number.as_i64().map(|id| id.to_string()),
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
        _ => None,
    };
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                reference(value)
                    .ok_or_else(|| tr_args("mcp-argument-must-int-array", &[("name", name.into())]))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(value) => reference(value)
            .map(|single| Some(vec![single]))
            .ok_or_else(|| tr_args("mcp-argument-must-int", &[("name", name.into())])),
    }
}

async fn create_item(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let list_id = required_i64(args, "list_id")?;
    let list: Value = api.get(&format!("/lists/{list_id}")).await?;
    ensure_task_list(&list)?;
    let text = required_string(args, "text")?;
    let mut body = Map::new();
    body.insert("text".to_string(), Value::String(text));
    insert_optional_string(args, &mut body, "notes", "notes")?;
    insert_optional_string(args, &mut body, "due_date", "due_date")?;
    insert_optional_string(args, &mut body, "due_time", "due_time")?;
    insert_optional_string(args, &mut body, "planned_date", "planned_date")?;
    insert_optional_string(args, &mut body, "planned_time", "planned_time")?;
    insert_reminder_fields(args, &mut body)?;
    if let Some(priority) = optional_clearable_string(args, "priority")? {
        let priority = crate::cli::parse_priority(&priority)?;
        if !priority.is_empty() {
            body.insert("priority".to_string(), Value::String(priority));
        }
    }
    insert_optional_string(args, &mut body, "progress", "progress")?;
    if let Some(tags) = optional_string_array(args, "tags")? {
        body.insert("tags".to_string(), Value::Array(tags));
    }
    if let Some(parent_item_id) = optional_i64(args, "parent_item_id")? {
        body.insert("parent_item_id".to_string(), Value::from(parent_item_id));
    }
    if let Some(references) = user_refs(args, "assigned_to")? {
        let ids = crate::cli::resolve_user_refs(api, crate::cli::Scope::List(list_id), &references)
            .await?;
        body.insert(
            "assigned_to".to_string(),
            Value::Array(ids.into_iter().map(Value::from).collect()),
        );
    }
    insert_habit_health_fields(args, &mut body, false)?;

    api.post(&format!("/lists/{list_id}/items"), &Value::Object(body))
        .await
}

async fn update_item(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let body = build_update_item_body(api, id, args).await?;
    api.put(&format!("/items/{id}"), &Value::Object(body)).await
}

async fn build_update_item_body(
    api: &ApiClient,
    id: i64,
    args: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut body = Map::new();
    insert_update_item_scalars(args, &mut body)?;
    insert_update_item_relations(api, id, args, &mut body).await?;
    insert_habit_health_fields(args, &mut body, true)?;
    if body.is_empty() {
        return Err(tr("mcp-no-changes"));
    }
    Ok(body)
}

fn insert_update_item_scalars(
    args: &Map<String, Value>,
    body: &mut Map<String, Value>,
) -> Result<(), String> {
    insert_optional_string(args, body, "text", "text")?;
    insert_clearable_string(args, body, "notes", "notes")?;
    insert_clearable_string(args, body, "due_date", "due_date")?;
    insert_clearable_string(args, body, "due_time", "due_time")?;
    insert_clearable_string(args, body, "planned_date", "planned_date")?;
    insert_clearable_string(args, body, "planned_time", "planned_time")?;
    insert_reminder_fields(args, body)?;
    insert_clearable_string(args, body, "reminder_time", "reminder_time")?;
    if let Some(priority) = optional_clearable_string(args, "priority")? {
        body.insert(
            "priority".to_string(),
            Value::String(crate::cli::parse_priority(&priority)?),
        );
    }
    insert_clearable_string(args, body, "color", "color")?;
    insert_clearable_string(args, body, "progress", "progress")?;
    if let Some(tags) = optional_string_array(args, "tags")? {
        body.insert("tags".to_string(), Value::Array(tags));
    }
    Ok(())
}

async fn insert_update_item_relations(
    api: &ApiClient,
    id: i64,
    args: &Map<String, Value>,
    body: &mut Map<String, Value>,
) -> Result<(), String> {
    if let Some(references) = user_refs(args, "assigned_to")? {
        let ids =
            crate::cli::resolve_user_refs(api, crate::cli::Scope::Item(id), &references).await?;
        body.insert(
            "assigned_to".to_string(),
            Value::Array(ids.into_iter().map(Value::from).collect()),
        );
    }
    if args.contains_key("parent_item_id") {
        let parent = optional_i64(args, "parent_item_id")?.map_or(Value::Null, Value::from);
        body.insert("parent_item_id".to_string(), parent);
    }
    Ok(())
}

async fn toggle_item_done(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    api.patch_json(&format!("/items/{id}/done"), &empty_json_object())
        .await
}

async fn reorder_item(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let target = crate::cli::reorder_target_or(
        optional_i64(args, "before_id")?,
        optional_i64(args, "after_id")?,
        optional_i64(args, "index")?,
        "mcp-reorder-target-exactly-one",
    )?;
    crate::cli::reorder_item(api, id, target).await
}

async fn delete_item(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    api.delete(&format!("/items/{id}")).await
}

async fn upload_item_attachment_tool(
    api: &ApiClient,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let path = PathBuf::from(required_string(args, "path")?);
    ensure_mcp_upload_allowed(&path)?;
    let attachment = upload_item_attachment(
        api,
        id,
        &AttachmentUpload {
            path,
            sensitive: optional_bool(args, "sensitive")?.unwrap_or(false),
            context: optional_string(args, "context")?,
            alt_text: optional_string(args, "alt_text")?,
        },
    )
    .await?;
    serde_json::to_value(attachment).map_err(|error| error.to_string())
}

async fn list_item_comments(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    api.get(&format!("/items/{id}/comments")).await
}

async fn add_item_comment(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let text = required_string(args, "text")?;
    api.post(&format!("/items/{id}/comments"), &json!({"text": text}))
        .await
}

async fn delete_item_comment(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let comment_id = required_i64(args, "comment_id")?;
    api.delete(&format!("/items/{id}/comments/{comment_id}"))
        .await
}

async fn invite_member(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let list_id = required_i64(args, "list_id")?;
    let email = required_string(args, "email")?;
    let role = optional_string(args, "role")?.unwrap_or_else(|| "editor".to_string());
    if !matches!(role.as_str(), "editor" | "viewer") {
        return Err(tr_args("mcp-argument-invalid", &[("name", "role".into())]));
    }
    api.post(
        &format!("/lists/{list_id}/invite"),
        &json!({"email": email, "role": role}),
    )
    .await
}

async fn list_item_attachments(
    api: &ApiClient,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let item: ListItem = api.get(&format!("/items/{id}")).await?;
    serde_json::to_value(item.attachments.unwrap_or_default()).map_err(|e| e.to_string())
}

const MCP_ATTACHMENT_IMAGE_LIMIT: usize = 4 * 1024 * 1024;

/// Fetch one attachment. Images up to 4 MiB come back as an MCP image block;
/// other files and larger images return metadata only. Attachments the owner
/// marked sensitive need `include_sensitive`.
async fn get_item_attachment(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let attachment_id = required_i64(args, "attachment_id")?;
    let include_sensitive = optional_bool(args, "include_sensitive")?.unwrap_or(false);
    let item: ListItem = api.get(&format!("/items/{id}")).await?;
    let attachment = item
        .attachments
        .unwrap_or_default()
        .into_iter()
        .find(|attachment| attachment.id == attachment_id)
        .ok_or_else(|| {
            tr_args(
                "mcp-attachment-not-found",
                &[("id", attachment_id.to_string())],
            )
        })?;
    let metadata = serde_json::to_string_pretty(&attachment).map_err(|e| e.to_string())?;
    if attachment.sensitive.unwrap_or(false) && !include_sensitive {
        return Err(tr("mcp-attachment-sensitive"));
    }
    let mime = attachment.mime_type.as_deref().unwrap_or_default();
    let url = attachment
        .url
        .as_deref()
        .filter(|url| !url.trim().is_empty());
    let mut content = vec![json!({"type": "text", "text": metadata})];
    if let (true, Some(url)) = (mime.starts_with("image/"), url) {
        let known_size = attachment.file_size.unwrap_or(0).max(0) as usize;
        if known_size <= MCP_ATTACHMENT_IMAGE_LIMIT {
            let bytes = api.get_bytes(url).await?;
            if bytes.len() <= MCP_ATTACHMENT_IMAGE_LIMIT {
                content.push(json!({
                    "type": "image",
                    "data": base64_encode(&bytes),
                    "mimeType": mime,
                }));
            }
        }
    }
    Ok(json!({"content": content, "isError": false}))
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18) as usize & 63] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

async fn get_list(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    api.get(&format!("/lists/{id}")).await
}

async fn get_item(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let id = required_i64(args, "id")?;
    let mut item: Value = api.get(&format!("/items/{id}")).await?;
    let comments: Value = api.get(&format!("/items/{id}/comments")).await?;
    if let Some(object) = item.as_object_mut() {
        let list = match comments {
            Value::Array(items) => Value::Array(items),
            Value::Object(map) => map
                .get("comments")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
            _ => Value::Array(Vec::new()),
        };
        object.insert("comments".to_string(), list);
    }
    Ok(item)
}

async fn search(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let query = required_string(args, "query")?;
    if let Some(error) = crate::cli::search_query_error(&query) {
        return Err(error);
    }
    api.get_query("/search", &[("q", &query)]).await
}

async fn activity(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let list_id = required_i64(args, "list_id")?;
    let limit = optional_i64(args, "limit")?.unwrap_or(20);
    if limit <= 0 {
        return Err(tr_args(
            "mcp-argument-positive",
            &[("name", "limit".into())],
        ));
    }
    let before = optional_i64(args, "before")?;
    if before.is_some_and(|cursor| cursor <= 0) {
        return Err(tr_args(
            "mcp-argument-positive",
            &[("name", "before".into())],
        ));
    }
    let all = optional_bool(args, "all")?.unwrap_or(false);
    let envelope = optional_bool(args, "envelope")?.unwrap_or(false);
    let limit_text = limit.to_string();
    let mut entries = Vec::new();
    let mut cursor = before;
    let mut page_info = None;
    for page in 0..1000 {
        let mut query = vec![("limit", limit_text.as_str()), ("envelope", "1")];
        let cursor_text = cursor.map(|value| value.to_string());
        if let Some(cursor) = cursor_text.as_deref() {
            query.push(("before", cursor));
        }
        let payload: Value = api
            .get_query(&format!("/lists/{list_id}/activity"), &query)
            .await?;
        let Some(data) = payload.get("data").and_then(Value::as_array) else {
            // Older servers return one bare array with no cursor metadata.
            return Ok(payload);
        };
        entries.extend(data.iter().cloned());
        page_info = payload.get("page_info").cloned();
        let next = payload
            .get("page_info")
            .and_then(|info| info.get("next_cursor"))
            .and_then(Value::as_i64)
            .filter(|cursor| *cursor > 0);
        if !all || next.is_none() {
            break;
        }
        if next == cursor {
            return Err(tr("cli-activity-cursor-not-advancing"));
        }
        if page == 999 {
            return Err(tr_args(
                "cli-activity-incomplete",
                &[("pages", "1000".into())],
            ));
        }
        cursor = next;
    }
    if envelope {
        let info = page_info.unwrap_or_else(|| json!({}));
        return Ok(json!({
            "data": entries,
            "page_info": {
                "limit": limit,
                "count": entries.len(),
                "next_cursor": info.get("next_cursor").cloned().unwrap_or(Value::Null),
                "truncated": info.get("truncated").and_then(Value::as_bool).unwrap_or(false),
            }
        }));
    }
    Ok(Value::Array(entries))
}

fn required_invite_link(
    args: &Map<String, Value>,
) -> Result<(String, crate::internal_links::InternalKramliLink), String> {
    let token = required_string(args, "token")?;
    crate::internal_links::parse_invite_link(&format!("https://kram.li/i/{token}"))
        .ok_or_else(|| tr("cli-invite-link-invalid"))
}

async fn inspect_invite(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let (_token, link) = required_invite_link(args)?;
    let mut resolver = LinkPreviewResolver::new(api.clone());
    let preview = resolver.resolve_strict(&link).await?;
    serde_json::to_value(preview).map_err(|error| error.to_string())
}

async fn accept_invite(api: &ApiClient, args: &Map<String, Value>) -> Result<Value, String> {
    let (token, link) = required_invite_link(args)?;
    if optional_bool(args, "confirmed")? != Some(true) {
        return Err(tr("mcp-invite-confirmation-required"));
    }
    let mut resolver = LinkPreviewResolver::new(api.clone());
    let preview = resolver.resolve_strict(&link).await?;
    if !preview.resolved
        || !preview
            .action
            .as_ref()
            .is_some_and(|action| action.kind == LinkPreviewActionKind::Accept)
    {
        return Err(tr("link-preview-unresolved"));
    }
    api.accept_invite_link(&token).await
}

fn push_string_field(value: &Value, key: &str, texts: &mut Vec<String>) {
    if let Some(text) = value.get(key).and_then(Value::as_str) {
        texts.push(text.to_string());
    }
}

fn push_attachment_texts(value: &Value, texts: &mut Vec<String>) {
    let attachments = value
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for attachment in attachments {
        push_string_field(attachment, "context", texts);
        push_string_field(attachment, "alt_text", texts);
    }
}

fn push_item_texts(value: &Value, texts: &mut Vec<String>) {
    for key in ["text", "notes", "tldr"] {
        push_string_field(value, key, texts);
    }
    push_attachment_texts(value, texts);
    for comment in value
        .get("comments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        push_string_field(comment, "text", texts);
    }
}

fn tool_user_texts(name: &str, value: &Value) -> Vec<String> {
    let mut texts = Vec::new();
    match name {
        "list_lists" => {
            for list in value.as_array().into_iter().flatten() {
                push_string_field(list, "name", &mut texts);
            }
        }
        "list_items" => {
            for item in value.as_array().into_iter().flatten() {
                push_item_texts(item, &mut texts);
            }
        }
        "get_item" => {
            push_item_texts(value, &mut texts);
        }
        "list_item_comments" => {
            for comment in value.as_array().into_iter().flatten() {
                push_string_field(comment, "text", &mut texts);
            }
        }
        "get_list" => {
            push_string_field(value, "name", &mut texts);
            push_string_field(value, "note_content", &mut texts);
        }
        "search" => {
            for list in value
                .get("lists")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                push_string_field(list, "name", &mut texts);
            }
            for item in value
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                push_string_field(item, "text", &mut texts);
            }
            if let Some(hits) = value.as_array() {
                for hit in hits {
                    push_string_field(hit, "name", &mut texts);
                    push_string_field(hit, "text", &mut texts);
                }
            }
        }
        "activity" => {
            for entry in value.as_array().into_iter().flatten() {
                texts.push(crate::output::activity_detail_text(entry.get("detail")));
            }
            // A paginated response wraps entries in `data` and adds page
            // metadata. Preserve that envelope in the tool result while
            // extracting text from either supported collection shape.
            for key in ["data", "activity", "activities"] {
                for entry in value
                    .get(key)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    texts.push(crate::output::activity_detail_text(entry.get("detail")));
                }
            }
        }
        _ => {}
    }
    texts
}

fn insert_reminder_fields(
    args: &Map<String, Value>,
    body: &mut Map<String, Value>,
) -> Result<(), String> {
    let reminder = optional_bool(args, "reminder")?;
    let reminder_time = optional_string(args, "reminder_time")?;
    let reminder_days_before = optional_i64(args, "reminder_days_before")?;
    let reminder_offsets = optional_i64_array(args, "reminder_offsets")?;
    let travel_time_minutes = optional_i64(args, "travel_time_minutes")?;
    let has_reminder_details = reminder_time.is_some()
        || reminder_days_before.is_some()
        || reminder_offsets
            .as_ref()
            .is_some_and(|offsets| !offsets.is_empty());

    if let Some(reminder) = reminder.or_else(|| has_reminder_details.then_some(true)) {
        body.insert("reminder".to_string(), Value::Bool(reminder));
    }
    if let Some(reminder_time) = reminder_time {
        body.insert("reminder_time".to_string(), Value::String(reminder_time));
    }
    if let Some(days) = reminder_days_before {
        body.insert("reminder_days_before".to_string(), Value::from(days));
    }
    if let Some(offsets) = reminder_offsets {
        body.insert("reminder_offsets".to_string(), Value::Array(offsets));
    }
    if let Some(minutes) = travel_time_minutes {
        body.insert("travel_time_minutes".to_string(), Value::from(minutes));
    }
    Ok(())
}

fn required_i64(args: &Map<String, Value>, name: &str) -> Result<i64, String> {
    optional_i64(args, name)
        .and_then(|v| v.ok_or_else(|| tr_args("mcp-required-argument", &[("name", name.into())])))
}

fn optional_i64(args: &Map<String, Value>, name: &str) -> Result<Option<i64>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_i64()
            .map(Some)
            .ok_or_else(|| tr_args("mcp-argument-must-int", &[("name", name.into())])),
        Some(Value::String(value)) => value
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| tr_args("mcp-argument-must-int", &[("name", name.into())])),
        _ => Err(tr_args("mcp-argument-must-int", &[("name", name.into())])),
    }
}

fn required_string(args: &Map<String, Value>, name: &str) -> Result<String, String> {
    optional_string(args, name)
        .and_then(|v| v.ok_or_else(|| tr_args("mcp-required-argument", &[("name", name.into())])))
}

fn optional_string(args: &Map<String, Value>, name: &str) -> Result<Option<String>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.trim().to_string()).filter(|v| !v.is_empty())),
        _ => Err(tr_args(
            "mcp-argument-must-string",
            &[("name", name.into())],
        )),
    }
}

fn optional_clearable_string(
    args: &Map<String, Value>,
    name: &str,
) -> Result<Option<String>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.trim().to_string())),
        _ => Err(tr_args(
            "mcp-argument-must-string",
            &[("name", name.into())],
        )),
    }
}

fn optional_preserved_string(
    args: &Map<String, Value>,
    name: &str,
) -> Result<Option<String>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(tr_args(
            "mcp-argument-must-string",
            &[("name", name.into())],
        )),
    }
}

fn optional_bool(args: &Map<String, Value>, name: &str) -> Result<Option<bool>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        _ => Err(tr_args("mcp-argument-must-bool", &[("name", name.into())])),
    }
}

fn optional_f64(args: &Map<String, Value>, name: &str) -> Result<Option<f64>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => Ok(value.as_f64()),
        _ => Err(tr_args(
            "mcp-argument-must-number",
            &[("name", name.into())],
        )),
    }
}

fn insert_habit_health_fields(
    args: &Map<String, Value>,
    body: &mut Map<String, Value>,
    allow_clear: bool,
) -> Result<(), String> {
    if let Some(is_habit) = optional_bool(args, "is_habit")? {
        body.insert("is_habit".to_string(), Value::Bool(is_habit));
        if is_habit && body.get("repeat_type").is_none() {
            body.insert("repeat_type".to_string(), Value::String("interval".into()));
            body.insert("repeat_interval_value".to_string(), Value::from(1));
            body.insert(
                "repeat_interval_unit".to_string(),
                Value::String("day".into()),
            );
        }
    }

    if let Some(goal_value) = args.get("health_goal") {
        if goal_value.is_null() {
            if allow_clear {
                body.insert("health_goal".to_string(), Value::Null);
            }
            return Ok(());
        }
        if let Some(object) = goal_value.as_object() {
            let metric = optional_string(object, "metric")?;
            let threshold = optional_f64(object, "threshold")?;
            let workout_type = optional_string(object, "workout_type")?;
            let goal = parse_health_goal_parts(metric, threshold, workout_type)?
                .ok_or_else(|| tr("cli-health-metric-required"))?;
            body.insert(
                "health_goal".to_string(),
                serde_json::to_value(goal).map_err(|e| e.to_string())?,
            );
            return Ok(());
        }
        return Err(tr_args(
            "mcp-argument-must-object",
            &[("name", "health_goal".into())],
        ));
    }

    // Flat MCP args (metric/threshold) as a convenience for agents.
    let metric = optional_string(args, "health_metric")?;
    let threshold = optional_f64(args, "health_threshold")?;
    let workout_type = optional_string(args, "health_workout_type")?;
    if let Some(goal) = parse_health_goal_parts(metric, threshold, workout_type)? {
        body.insert(
            "health_goal".to_string(),
            serde_json::to_value(goal).map_err(|e| e.to_string())?,
        );
    }
    Ok(())
}

fn optional_string_array(
    args: &Map<String, Value>,
    name: &str,
) -> Result<Option<Vec<Value>>, String> {
    let Some(value) = args.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let array = value
        .as_array()
        .ok_or_else(|| tr_args("mcp-argument-must-string-array", &[("name", name.into())]))?;
    let mut values = Vec::new();
    for item in array {
        let Some(text) = item.as_str() else {
            return Err(tr_args(
                "mcp-argument-must-string-array",
                &[("name", name.into())],
            ));
        };
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            values.push(Value::String(trimmed.to_string()));
        }
    }
    Ok(Some(values))
}

fn optional_i64_array(args: &Map<String, Value>, name: &str) -> Result<Option<Vec<Value>>, String> {
    let Some(value) = args.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let array = value
        .as_array()
        .ok_or_else(|| tr_args("mcp-argument-must-int-array", &[("name", name.into())]))?;
    let mut values = Vec::new();
    for item in array {
        let Some(id) = item.as_i64() else {
            return Err(tr_args(
                "mcp-argument-must-int-array",
                &[("name", name.into())],
            ));
        };
        values.push(Value::from(id));
    }
    Ok(Some(values))
}

fn insert_optional_string(
    args: &Map<String, Value>,
    body: &mut Map<String, Value>,
    arg_name: &str,
    body_name: &str,
) -> Result<(), String> {
    if let Some(value) = optional_string(args, arg_name)? {
        body.insert(body_name.to_string(), Value::String(value));
    }
    Ok(())
}

fn insert_clearable_string(
    args: &Map<String, Value>,
    body: &mut Map<String, Value>,
    arg_name: &str,
    body_name: &str,
) -> Result<(), String> {
    if let Some(value) = optional_clearable_string(args, arg_name)? {
        body.insert(body_name.to_string(), Value::String(value));
    }
    Ok(())
}

#[cfg(test)]
fn tool_result(value: Value, is_error: bool) -> Value {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    tool_text_result(text, is_error)
}

fn tool_result_with_previews(value: Value, previews: Vec<LinkPreview>, is_error: bool) -> Value {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    json!({
        "content": [{
            "type": "text",
            "text": text
        }],
        "structuredContent": {
            "data": value,
            "link_previews": previews
        },
        "isError": is_error
    })
}

/// Error result with the readable message plus a machine-readable `structuredContent` object
/// (`ok`, `error.code`, `error.status`, optional `retry_after_seconds`) so agents can branch on
/// the failure kind without parsing prose.
fn tool_error_result(message: String) -> Value {
    let mut result = tool_text_result(crate::error_report::plain_text(&message), true);
    result["structuredContent"] = crate::error_report::json_error(&message);
    result
}

fn tool_text_result(text: String, is_error: bool) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": text
        }],
        "isError": is_error
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

async fn read_message<R: AsyncRead + Unpin>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
) -> Result<Option<IncomingMessage>, String> {
    loop {
        if let Some(message) = try_parse_message(buffer)? {
            return Ok(Some(message));
        }

        let mut chunk = [0_u8; 8192];
        let bytes_read = reader.read(&mut chunk).await.map_err(read_message_error)?;
        if bytes_read == 0 {
            return Ok(take_final_message(buffer));
        }
        buffer.extend_from_slice(&chunk[..bytes_read]);
    }
}

/// Handle bytes left over when the client closes stdin.
///
/// A complete final JSON line without a trailing newline is still a valid
/// message. Anything truncated means the client went away mid-write, so there
/// is nobody to answer and nothing worth reporting.
fn take_final_message(buffer: &mut Vec<u8>) -> Option<IncomingMessage> {
    trim_leading_ascii_whitespace(buffer);
    let message = (buffer.first() == Some(&b'{'))
        .then(|| serde_json::from_slice::<Value>(buffer.trim_ascii_end()).ok())
        .flatten()
        .map(|value| IncomingMessage {
            value,
            framing: MessageFraming::JsonLine,
        });
    buffer.clear();
    message
}

fn try_parse_message(buffer: &mut Vec<u8>) -> Result<Option<IncomingMessage>, String> {
    trim_leading_ascii_whitespace(buffer);
    if buffer.is_empty() {
        return Ok(None);
    }

    if buffer.first() != Some(&b'{') {
        let Some((header_end, separator_len)) = find_header_end(buffer) else {
            return Ok(None);
        };
        let headers =
            std::str::from_utf8(&buffer[..header_end]).map_err(|_| tr("mcp-header-not-utf8"))?;
        let length = content_length(headers)?;
        let body_start = header_end + separator_len;
        let body_end = body_start + length;
        if buffer.len() < body_end {
            return Ok(None);
        }
        let body = buffer[body_start..body_end].to_vec();
        buffer.drain(..body_end);
        let value = serde_json::from_slice(&body)
            .map_err(|e| tr_args("mcp-invalid-json-body", &[("error", e.to_string())]))?;
        return Ok(Some(IncomingMessage {
            value,
            framing: MessageFraming::ContentLength,
        }));
    }

    if let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') {
        let line: Vec<u8> = buffer.drain(..=newline).collect();
        let trimmed = String::from_utf8_lossy(&line).trim().to_string();
        let value = serde_json::from_str(&trimmed)
            .map_err(|e| tr_args("mcp-invalid-json-line", &[("error", e.to_string())]))?;
        return Ok(Some(IncomingMessage {
            value,
            framing: MessageFraming::JsonLine,
        }));
    }

    Ok(None)
}

fn read_message_error(error: std::io::Error) -> String {
    tr_args("mcp-read-message-error", &[("error", error.to_string())])
}

fn write_response_error(error: std::io::Error) -> String {
    tr_args("mcp-write-response-error", &[("error", error.to_string())])
}

fn flush_response_error(error: std::io::Error) -> String {
    tr_args("mcp-flush-response-error", &[("error", error.to_string())])
}

async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
    framing: MessageFraming,
) -> Result<(), String> {
    let body = serde_json::to_vec(message).map_err(|e| e.to_string())?;
    if matches!(framing, MessageFraming::JsonLine) {
        writer
            .write_all(&body)
            .await
            .map_err(write_response_error)?;
        writer
            .write_all(b"\n")
            .await
            .map_err(write_response_error)?;
        return writer.flush().await.map_err(flush_response_error);
    }

    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer
        .write_all(header.as_bytes())
        .await
        .map_err(write_response_error)?;
    writer
        .write_all(&body)
        .await
        .map_err(write_response_error)?;
    writer.flush().await.map_err(flush_response_error)
}

fn trim_leading_ascii_whitespace(buffer: &mut Vec<u8>) {
    let count = buffer
        .iter()
        .take_while(|byte| byte.is_ascii_whitespace())
        .count();
    if count > 0 {
        buffer.drain(..count);
    }
}

fn find_header_end(buffer: &[u8]) -> Option<(usize, usize)> {
    find_bytes(buffer, b"\r\n\r\n")
        .map(|index| (index, 4))
        .or_else(|| find_bytes(buffer, b"\n\n").map(|index| (index, 2)))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_length(headers: &str) -> Result<usize, String> {
    for line in headers.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            return value
                .trim()
                .parse::<usize>()
                .map_err(|_| tr("mcp-invalid-content-length"));
        }
    }
    Err(tr("mcp-missing-content-length"))
}

fn tools() -> Vec<Value> {
    let mut tools = crate::calendar::calendar_tools();
    tools.extend(crate::time_tracking::time_tools());
    tools.extend(vec![
        json!({
            "name": "list_lists",
            "description": tr("mcp-tool-list-lists"),
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "create_list",
            "description": tr("mcp-tool-create-list"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "icon": {"type": "string"},
                    "color": {"type": "string"},
                    "folder_id": {"type": "integer"},
                    "list_type": {
                        "type": "string",
                        "enum": ["tasks", "note"],
                        "description": tr("mcp-list-type-description")
                    },
                    "note_content": {
                        "type": "string",
                        "description": tr("mcp-note-content-create-description")
                    }
                },
                "required": ["name"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "update_list",
            "description": tr("mcp-tool-update-list"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "name": {"type": "string"},
                    "icon": {"type": "string", "description": tr("mcp-clearable-icon-description")},
                    "color": {"type": "string", "description": tr("mcp-clearable-color-description")},
                    "folder_id": {"type": ["integer", "null"], "description": tr("mcp-clearable-folder-description")},
                    "note_content": {"type": "string", "description": tr("mcp-note-content-update-description")},
                    "upvotes_enabled": {"type": "boolean", "description": "Turn list upvotes on or off."}
                },
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delete_list",
            "description": tr("mcp-tool-delete-list"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "confirmed": {
                        "type": "boolean",
                        "description": tr("mcp-tool-delete-list-confirmed")
                    }
                },
                "required": ["id", "confirmed"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_folders",
            "description": tr("mcp-tool-list-folders"),
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "create_folder",
            "description": tr("mcp-tool-create-folder"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "icon": {"type": "string"},
                    "color": {"type": "string"},
                    "parent_folder_id": {"type": "integer", "description": "Optional parent folder ID."}
                },
                "required": ["name"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "update_folder",
            "description": tr("mcp-tool-update-folder"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "name": {"type": "string"},
                    "icon": {"type": "string", "description": "Send an empty string to clear it."},
                    "color": {"type": "string", "description": "Send an empty string to clear it."},
                    "parent_folder_id": {"type": ["integer", "null"], "description": "Send null to move the folder to the top level."}
                },
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delete_folder",
            "description": tr("mcp-tool-delete-folder"),
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "integer"}},
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_members",
            "description": tr("mcp-tool-list-members"),
            "inputSchema": {
                "type": "object",
                "properties": {"list_id": {"type": "integer"}},
                "required": ["list_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "remove_member",
            "description": tr("mcp-tool-remove-member"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "list_id": {"type": "integer"},
                    "user_id": {"type": "integer"}
                },
                "required": ["list_id", "user_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "update_member_role",
            "description": tr("mcp-tool-update-member-role"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "list_id": {"type": "integer"},
                    "user_id": {"type": "integer"},
                    "role": {"type": "string", "enum": ["owner", "admin", "editor", "viewer"]}
                },
                "required": ["list_id", "user_id", "role"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "undo_list",
            "description": tr("mcp-tool-undo-list"),
            "inputSchema": {
                "type": "object",
                "properties": {"list_id": {"type": "integer"}},
                "required": ["list_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "redo_list",
            "description": tr("mcp-tool-redo-list"),
            "inputSchema": {
                "type": "object",
                "properties": {"list_id": {"type": "integer"}},
                "required": ["list_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_items",
            "description": tr("mcp-tool-list-items"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "list_id": {"type": "integer"},
                    "open": {"type": "boolean"},
                    "completed": {"type": "boolean"},
                    "state": {"type": "string"},
                    "contains": {"type": "string"},
                    "newest": {"type": "boolean"},
                    "oldest": {"type": "boolean"},
                    "offset": {"type": "integer", "description": "Skip this many items after filtering and sorting."},
                    "limit": {"type": ["integer", "null"], "minimum": 0, "description": "Maximum number of items. Null or omitted means unlimited; zero returns an empty list."},
                    "tag": {"type": "string", "description": "Only items with this tag. Conflicts with untagged."},
                    "untagged": {"type": "boolean", "description": "Only items without tags. Conflicts with tag."},
                    "parent_item_id": {"type": "integer", "description": "Only direct children of this item. Conflicts with top_level."},
                    "top_level": {"type": "boolean", "description": "Only top-level items. Conflicts with parent_item_id."},
                    "assignee": {"type": ["integer", "string"], "description": "Only items assigned to this member (user ID, @handle, email or name)."},
                    "priority": {"type": "string", "enum": ["high", "medium", "low", "none"], "description": "Only items with this priority."}
                },
                "required": ["list_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "create_item",
            "description": tr("mcp-tool-create-item"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "list_id": {"type": "integer"},
                    "text": {"type": "string"},
                    "notes": {"type": "string"},
                    "due_date": {"type": "string", "description": "Due date (YYYY-MM-DD or localized text)."},
                    "due_time": {"type": "string", "description": "Due time (HH:MM)."},
                    "planned_date": {"type": "string", "description": "Planned date (YYYY-MM-DD or localized text)."},
                    "planned_time": {"type": "string", "description": "Planned time (HH:MM)."},
                    "reminder": {"type": "boolean", "description": "Enable additional reminders."},
                    "reminder_time": {"type": "string", "description": "Reminder time (HH:MM)."},
                    "reminder_days_before": {"type": "integer", "description": "Days before due date for reminder."},
                    "reminder_offsets": {"type": "array", "items": {"type": "integer"}, "description": "Additional reminder offsets in minutes."},
                    "travel_time_minutes": {"type": "integer", "description": "Travel time in minutes (independent from reminders)."},
                    "priority": {"type": "string", "enum": ["high", "medium", "low"], "description": "Item priority."},
                    "progress": {"type": "string"},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "assigned_to": {"type": "array", "items": {"type": ["integer", "string"]}, "description": "Members to assign: user IDs, @handles, emails or names."},
                    "parent_item_id": {"type": "integer"},
                    "is_habit": {"type": "boolean", "description": "Mark as habit (streak tracking). Implies a daily repeat when unset."},
                    "health_goal": {
                        "type": ["object", "null"],
                        "description": "Health goal object {metric, threshold, workout_type?}.",
                        "properties": {
                            "metric": {"type": "string"},
                            "threshold": {"type": "number"},
                            "workout_type": {"type": "string"},
                            "period": {"type": "string"}
                        },
                        "additionalProperties": false
                    },
                    "health_metric": {"type": "string", "description": "Flat alias for health_goal.metric."},
                    "health_threshold": {"type": "number", "description": "Flat alias for health_goal.threshold."},
                    "health_workout_type": {"type": "string", "description": "Flat alias for health_goal.workout_type."}
                },
                "required": ["list_id", "text"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "update_item",
            "description": tr("mcp-tool-update-item"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "text": {"type": "string"},
                    "notes": {"type": "string", "description": "Notes. Send an empty string to clear them."},
                    "due_date": {"type": "string", "description": "Due date (YYYY-MM-DD or localized text). Send an empty string to clear it."},
                    "due_time": {"type": "string", "description": "Due time (HH:MM). Send an empty string to clear it."},
                    "planned_date": {"type": "string", "description": "Planned date (YYYY-MM-DD or localized text). Send an empty string to clear it."},
                    "planned_time": {"type": "string", "description": "Planned time (HH:MM). Send an empty string to clear it."},
                    "reminder": {"type": "boolean", "description": "Enable additional reminders."},
                    "reminder_time": {"type": "string", "description": "Reminder time (HH:MM). Send an empty string to clear it."},
                    "reminder_days_before": {"type": "integer", "description": "Days before due date for reminder."},
                    "reminder_offsets": {"type": "array", "items": {"type": "integer"}, "description": "Additional reminder offsets in minutes."},
                    "travel_time_minutes": {"type": "integer", "description": "Travel time in minutes (independent from reminders)."},
                    "priority": {"type": "string", "enum": ["high", "medium", "low", "none", ""], "description": "Priority. Send none or an empty string to clear it."},
                    "color": {"type": "string", "description": "Color. Send an empty string to clear it."},
                    "progress": {"type": "string", "description": "Custom state. Send an empty string to clear it."},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "assigned_to": {"type": "array", "items": {"type": ["integer", "string"]}, "description": "Members to assign (replaces the current assignees): user IDs, @handles, emails or names."},
                    "parent_item_id": {"type": ["integer", "null"], "description": "Move the item under this parent item in the same list. Send null to move it to the top level."},
                    "is_habit": {"type": "boolean", "description": "Mark as habit (streak tracking). Implies a daily repeat when unset."},
                    "health_goal": {
                        "type": ["object", "null"],
                        "description": "Health goal object {metric, threshold, workout_type?}. Send null to clear.",
                        "properties": {
                            "metric": {"type": "string"},
                            "threshold": {"type": "number"},
                            "workout_type": {"type": "string"},
                            "period": {"type": "string"}
                        },
                        "additionalProperties": false
                    },
                    "health_metric": {"type": "string", "description": "Flat alias for health_goal.metric."},
                    "health_threshold": {"type": "number", "description": "Flat alias for health_goal.threshold."},
                    "health_workout_type": {"type": "string", "description": "Flat alias for health_goal.workout_type."}
                },
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "toggle_item_done",
            "description": tr("mcp-tool-toggle-item"),
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "integer"}},
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "reorder_item",
            "description": tr("mcp-tool-reorder-item"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "before_id": {"type": "integer", "description": "Place the item directly before this sibling item ID."},
                    "after_id": {"type": "integer", "description": "Place the item directly after this sibling item ID."},
                    "index": {"type": "integer", "description": "Place the item at this 0-based position among its siblings."}
                },
                "required": ["id"],
                "oneOf": [
                    {"required": ["before_id"]},
                    {"required": ["after_id"]},
                    {"required": ["index"]}
                ],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delete_item",
            "description": tr("mcp-tool-delete-item"),
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "integer"}},
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "upload_item_attachment",
            "description": tr("mcp-tool-upload-attachment"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "path": {"type": "string"},
                    "sensitive": {"type": "boolean"},
                    "context": {
                        "type": "string",
                        "enum": ["item", "notes"],
                        "description": "Where the file belongs: item or notes."
                    },
                    "alt_text": {"type": "string"}
                },
                "required": ["id", "path"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get_list",
            "description": tr("mcp-tool-get-list"),
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "integer"}},
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get_item",
            "description": tr("mcp-tool-get-item"),
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "integer"}},
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "search",
            "description": tr("mcp-tool-search"),
            "inputSchema": {
                "type": "object",
                "properties": {"query": {"type": "string"}},
                "required": ["query"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "activity",
            "description": tr("mcp-tool-activity"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "list_id": {"type": "integer"},
                    "limit": {"type": "integer"},
                    "before": {"type": "integer"},
                    "all": {"type": "boolean"},
                    "envelope": {"type": "boolean"}
                },
                "required": ["list_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_item_comments",
            "description": tr("mcp-tool-list-item-comments"),
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "integer"}},
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "add_item_comment",
            "description": tr("mcp-tool-add-item-comment"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "text": {"type": "string"}
                },
                "required": ["id", "text"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delete_item_comment",
            "description": tr("mcp-tool-delete-item-comment"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "Item ID."},
                    "comment_id": {"type": "integer"}
                },
                "required": ["id", "comment_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "invite_member",
            "description": tr("mcp-tool-invite-member"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "list_id": {"type": "integer"},
                    "email": {"type": "string"},
                    "role": {"type": "string", "enum": ["editor", "viewer"], "description": "Defaults to editor."}
                },
                "required": ["list_id", "email"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_item_attachments",
            "description": tr("mcp-tool-list-item-attachments"),
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "integer"}},
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get_item_attachment",
            "description": tr("mcp-tool-get-item-attachment"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "Item ID."},
                    "attachment_id": {"type": "integer"},
                    "include_sensitive": {"type": "boolean", "description": "Required to fetch attachments marked sensitive."}
                },
                "required": ["id", "attachment_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "inspect_invite",
            "description": tr("mcp-tool-inspect-invite"),
            "inputSchema": {
                "type": "object",
                "properties": {"token": {"type": "string"}},
                "required": ["token"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "accept_invite",
            "description": tr("mcp-tool-accept-invite"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "token": {"type": "string"},
                    "confirmed": {
                        "type": "boolean",
                        "description": tr("mcp-tool-accept-invite-confirmed")
                    }
                },
                "required": ["token", "confirmed"],
                "additionalProperties": false
            }
        }),
    ]);
    apply_tool_annotations(&mut tools);
    tools
}

#[cfg(test)]
mod tests {
    #[kramli_test_macros::test]
    fn item_tool_schemas_do_not_offer_quantity() {
        for tool in tools() {
            let name = tool["name"].as_str().unwrap_or_default();
            if name == "create_item" || name == "update_item" {
                let properties = tool["inputSchema"]["properties"]
                    .as_object()
                    .expect("schema properties");
                assert!(
                    !properties.contains_key("quantity"),
                    "{name} exposes quantity"
                );
                assert!(properties.contains_key("text"));
            }
        }
    }

    use super::{
        content_length, create_item, create_list, delete_item, dispatch_named_tool, error_response,
        handle_message, handle_tool_call, insert_clearable_string, insert_habit_health_fields,
        insert_optional_string, insert_reminder_fields, list_items, mcp_method_trace_name,
        mcp_tool_trace_name, optional_bool, optional_clearable_string, optional_i64,
        optional_i64_array, optional_preserved_string, optional_string, optional_string_array,
        read_message, reorder_item, required_i64, required_string, run_stdio, run_with_io,
        toggle_item_done, tool_result, tool_text_result, tools, try_parse_message, update_item,
        update_list, write_message, MessageFraming,
    };
    use crate::api::ApiClient;
    use crate::attachments::initialize_mcp_file_policy;
    use serde_json::{json, Map, Value};
    use std::fs;
    use std::future::Future;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn api_with_responses(
        responses: Vec<String>,
    ) -> (ApiClient, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let addr = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{addr}");
        let ready = (!responses.is_empty())
            .then(|| crate::test_env::register_mock_server(base_url.clone()));
        let handle = tokio::spawn(async move {
            if let Some(ready) = ready {
                let _ = ready.await;
            }
            let mut requests = Vec::new();
            for body in responses {
                let (mut stream, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .expect("test server accept timed out")
                        .expect("request should connect");
                let mut buffer = [0_u8; 4096];
                let read = stream.read(&mut buffer).await.expect("request should read");
                requests.push(String::from_utf8_lossy(&buffer[..read]).to_string());
                let header = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                stream
                    .write_all(header.as_bytes())
                    .await
                    .expect("response header should write");
                stream
                    .write_all(body.as_bytes())
                    .await
                    .expect("response body should write");
            }
            requests
        });

        (ApiClient::for_tests(&base_url), handle)
    }

    async fn server_with_status(
        status: u16,
        body: &str,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let addr = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{addr}");
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let body = body.to_string();
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("test server accept timed out")
                .expect("request should connect");
            let mut buffer = [0_u8; 4096];
            let read = stream.read(&mut buffer).await.expect("request should read");
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let header = format!(
                "HTTP/1.1 {status} TEST\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
            vec![request.lines().next().unwrap_or_default().to_string()]
        });
        (base_url, handle)
    }

    fn schedule_properties_for_tool(tool_name: &str) -> Map<String, Value> {
        let tool = tools()
            .into_iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some(tool_name))
            .expect("tool must exist");

        tool.get("inputSchema")
            .and_then(Value::as_object)
            .and_then(|schema| schema.get("properties"))
            .and_then(Value::as_object)
            .cloned()
            .expect("tool inputSchema.properties must exist")
    }

    async fn with_env_vars_async<T, Fut>(vars: &[(&str, &str)], f: impl FnOnce() -> Fut) -> T
    where
        Fut: Future<Output = T>,
    {
        crate::test_env::with_env_vars_async(vars, f).await
    }

    async fn with_env_vars_async_unlocked<T, Fut>(
        vars: &[(&str, &str)],
        f: impl FnOnce() -> Fut,
    ) -> T
    where
        Fut: Future<Output = T>,
    {
        let previous = vars
            .iter()
            .map(|(key, _)| ((*key).to_string(), std::env::var(key).ok()))
            .collect::<Vec<_>>();
        for (key, value) in vars {
            std::env::set_var(key, value);
        }

        let output = f().await;

        for (key, value) in previous {
            if let Some(value) = value {
                std::env::set_var(key, value);
            } else {
                std::env::remove_var(key);
            }
        }

        output
    }

    #[kramli_test_macros::tokio_test]
    async fn env_helper_restores_existing_values() {
        // Unique probe to avoid any cross-test env pollution on shared process state.
        let probe = format!(
            "KRAMLI_MCP_TEST_TMP_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
        );
        std::env::remove_var(&probe);

        crate::test_env::with_env_vars_async(&[(&probe, "before")], || async {
            with_env_vars_async_unlocked(&[(&probe, "during")], || async {
                assert_eq!(std::env::var(&probe).as_deref(), Ok("during"));
            })
            .await;

            assert_eq!(std::env::var(&probe).as_deref(), Ok("before"));
        })
        .await;

        assert!(std::env::var(&probe).is_err());
    }

    #[kramli_test_macros::test]
    fn parses_content_length_message() {
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let mut buffer = format!("Content-Length: {}\r\n\r\n{}", body.len(), body).into_bytes();
        let message = try_parse_message(&mut buffer)
            .expect("parse should not fail")
            .expect("message expected");
        assert_eq!(
            message.value,
            json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})
        );
        assert!(buffer.is_empty());
    }

    #[kramli_test_macros::test]
    fn parses_json_line_message() {
        let mut buffer = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".to_vec();
        let message = try_parse_message(&mut buffer)
            .expect("parse should not fail")
            .expect("message expected");
        assert_eq!(message.value["method"], "ping");
    }

    #[kramli_test_macros::test]
    fn reads_content_length_case_insensitively() {
        assert_eq!(content_length("content-length: 12").unwrap(), 12);
    }

    #[kramli_test_macros::test]
    fn trace_names_are_low_cardinality() {
        assert_eq!(mcp_method_trace_name("tools/call"), "tools_call");
        assert_eq!(mcp_method_trace_name("initialize"), "initialize");
        assert_eq!(mcp_method_trace_name("ping"), "ping");
        assert_eq!(mcp_method_trace_name("tools/list"), "tools_list");
        assert_eq!(mcp_method_trace_name("notifications/changed"), "unknown");
        assert_eq!(mcp_tool_trace_name("list_lists"), "list_lists");
        assert_eq!(mcp_tool_trace_name("create_list"), "create_list");
        assert_eq!(mcp_tool_trace_name("update_list"), "update_list");
        assert_eq!(mcp_tool_trace_name("list_items"), "list_items");
        assert_eq!(mcp_tool_trace_name("create_item"), "create_item");
        assert_eq!(mcp_tool_trace_name("update_item"), "update_item");
        assert_eq!(mcp_tool_trace_name("toggle_item_done"), "toggle_item_done");
        assert_eq!(mcp_tool_trace_name("delete_item"), "delete_item");
        assert_eq!(mcp_tool_trace_name("custom_user_input"), "unknown");
    }

    #[kramli_test_macros::tokio_test]
    async fn handles_protocol_messages_without_tool_api() {
        with_env_vars_async(&[("KRAMLI_API_KEY", ""), ("KRAMLI_URL", "")], || async {
            assert!(handle_message(json!({"jsonrpc": "2.0", "method": "ping"}))
                .await
                .is_none());
            assert!(handle_message(
                json!({"jsonrpc": "2.0", "id": 1, "method": "notifications/changed"})
            )
            .await
            .is_none());

            let initialized =
                handle_message(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
                    .await
                    .expect("initialize response");
            assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");

            let ping = handle_message(json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}))
                .await
                .expect("ping response");
            assert_eq!(ping["result"], json!({}));

            let listed = handle_message(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}))
                .await
                .expect("tools/list response");
            assert!(listed["result"]["tools"]
                .as_array()
                .is_some_and(|tools| tools.len() >= 6));

            let tool_without_credentials = handle_message(json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {"name": "list_lists"}
            }))
            .await
            .expect("tools/call error response");
            assert_eq!(tool_without_credentials["error"]["code"], -32603);

            let unknown = handle_message(json!({"jsonrpc": "2.0", "id": 4, "method": "custom"}))
                .await
                .expect("unknown response");
            assert_eq!(unknown["error"]["code"], -32601);
        })
        .await;
    }

    #[kramli_test_macros::test]
    fn reminder_details_enable_reminders_by_default() {
        let args = json!({"reminder_time": "09:00"})
            .as_object()
            .cloned()
            .unwrap();
        let mut body = Map::new();

        insert_reminder_fields(&args, &mut body).expect("valid reminder fields");

        assert_eq!(body.get("reminder"), Some(&Value::Bool(true)));
        assert_eq!(
            body.get("reminder_time"),
            Some(&Value::String("09:00".to_string()))
        );
    }

    #[kramli_test_macros::test]
    fn explicit_false_reminder_stays_false_with_details() {
        let args = json!({"reminder": false, "travel_time_minutes": 15})
            .as_object()
            .cloned()
            .unwrap();
        let mut body = Map::new();

        insert_reminder_fields(&args, &mut body).expect("valid reminder fields");

        assert_eq!(body.get("reminder"), Some(&Value::Bool(false)));
        assert_eq!(body.get("travel_time_minutes"), Some(&Value::from(15)));
    }

    #[kramli_test_macros::test]
    fn travel_time_does_not_enable_reminder_by_default() {
        let args = json!({"travel_time_minutes": 15})
            .as_object()
            .cloned()
            .unwrap();
        let mut body = Map::new();

        insert_reminder_fields(&args, &mut body).expect("valid reminder fields");

        assert_eq!(body.get("reminder"), None);
        assert_eq!(body.get("travel_time_minutes"), Some(&Value::from(15)));
    }

    #[kramli_test_macros::test]
    fn insert_habit_health_fields_sets_goal_and_daily_repeat() {
        let args = json!({
            "is_habit": true,
            "health_metric": "steps",
            "health_threshold": 10000.0
        })
        .as_object()
        .cloned()
        .expect("object");
        let mut body = Map::new();
        insert_habit_health_fields(&args, &mut body, false).expect("valid habit/health");

        assert_eq!(body.get("is_habit"), Some(&Value::Bool(true)));
        assert_eq!(body.get("repeat_type"), Some(&json!("interval")));
        assert_eq!(body.get("repeat_interval_value"), Some(&json!(1)));
        assert_eq!(body.get("repeat_interval_unit"), Some(&json!("day")));
        assert_eq!(
            body.get("health_goal"),
            Some(&json!({
                "metric": "steps",
                "threshold": 10000.0,
                "period": "daily"
            }))
        );
    }

    #[kramli_test_macros::test]
    fn insert_habit_health_fields_can_clear_goal_on_update() {
        let args = json!({ "health_goal": null })
            .as_object()
            .cloned()
            .expect("object");
        let mut body = Map::new();
        insert_habit_health_fields(&args, &mut body, true).expect("clear allowed");
        assert_eq!(body.get("health_goal"), Some(&Value::Null));
    }

    #[kramli_test_macros::test]
    fn create_item_schema_has_schedule_descriptions() {
        let properties = schedule_properties_for_tool("create_item");

        let due_date = properties
            .get("due_date")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let due_time = properties
            .get("due_time")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let planned_date = properties
            .get("planned_date")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let planned_time = properties
            .get("planned_time")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let reminder = properties
            .get("reminder")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let reminder_time = properties
            .get("reminder_time")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let reminder_days_before = properties
            .get("reminder_days_before")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let reminder_offsets = properties
            .get("reminder_offsets")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let travel_time_minutes = properties
            .get("travel_time_minutes")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);

        assert_eq!(due_date, Some("Due date (YYYY-MM-DD or localized text)."));
        assert_eq!(due_time, Some("Due time (HH:MM)."));
        assert_eq!(
            planned_date,
            Some("Planned date (YYYY-MM-DD or localized text).")
        );
        assert_eq!(planned_time, Some("Planned time (HH:MM)."));
        assert_eq!(reminder, Some("Enable additional reminders."));
        assert_eq!(reminder_time, Some("Reminder time (HH:MM)."));
        assert_eq!(
            reminder_days_before,
            Some("Days before due date for reminder.")
        );
        assert_eq!(
            reminder_offsets,
            Some("Additional reminder offsets in minutes.")
        );
        assert_eq!(
            travel_time_minutes,
            Some("Travel time in minutes (independent from reminders).")
        );
    }

    #[kramli_test_macros::test]
    fn update_item_schema_has_schedule_descriptions() {
        let properties = schedule_properties_for_tool("update_item");

        let travel_time_minutes = properties
            .get("travel_time_minutes")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let reminder = properties
            .get("reminder")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let planned_date = properties
            .get("planned_date")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);
        let notes = properties
            .get("notes")
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("description"))
            .and_then(Value::as_str);

        assert_eq!(reminder, Some("Enable additional reminders."));
        assert_eq!(
            planned_date,
            Some("Planned date (YYYY-MM-DD or localized text). Send an empty string to clear it.")
        );
        assert_eq!(notes, Some("Notes. Send an empty string to clear them."));
        assert_eq!(
            travel_time_minutes,
            Some("Travel time in minutes (independent from reminders).")
        );
    }

    #[kramli_test_macros::test]
    fn list_tool_schemas_expose_note_mutations_without_mutable_type() {
        let create = schedule_properties_for_tool("create_list");
        let update = schedule_properties_for_tool("update_list");

        assert_eq!(create["list_type"]["enum"], json!(["tasks", "note"]));
        assert!(create.contains_key("note_content"));
        assert!(update.contains_key("note_content"));
        assert!(!update.contains_key("list_type"));
    }

    #[kramli_test_macros::tokio_test]
    async fn list_tools_dispatch_note_create_and_safe_update() {
        let current = json!({
            "id": 7,
            "name": "Notes",
            "list_type": "note",
            "note_content": "Old",
            "note_delta": "[{\"insert\":\"Old\\n\"}]",
            "note_version": 4
        });
        let updated = json!({
            "id": 7,
            "name": "Notes",
            "list_type": "note",
            "note_content": "New",
            "note_delta": "[{\"insert\":\"New\\n\"}]",
            "note_version": 5
        });
        let (api, requests) = api_with_responses(vec![
            json!({"id": 8, "name": "Draft", "list_type": "note", "note_content": "Start"})
                .to_string(),
            current.to_string(),
            updated.to_string(),
        ])
        .await;
        let base_url = api.base_url_for_tests().to_string();

        let (created, changed) = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                let created = handle_tool_call(&json!({
                    "name": "create_list",
                    "arguments": {
                        "name": "Draft",
                        "list_type": "note",
                        "note_content": "Start"
                    }
                }))
                .await
                .unwrap();
                let changed = handle_tool_call(&json!({
                    "name": "update_list",
                    "arguments": {"id": 7, "note_content": "New"}
                }))
                .await
                .unwrap();
                (created, changed)
            },
        )
        .await;

        assert_eq!(created["structuredContent"]["data"]["id"], 8);
        assert_eq!(changed["structuredContent"]["data"]["note_content"], "New");
        let requests = requests.await.unwrap();
        assert!(requests[0].starts_with("POST /api/lists HTTP/1.1"));
        assert!(requests[0].contains("\"list_type\":\"note\""));
        assert!(requests[1].starts_with("GET /api/lists/7 HTTP/1.1"));
        assert!(requests[2].starts_with("PUT /api/lists/7 HTTP/1.1"));
        assert!(requests[2].contains("\"base_version\":4"));
        assert!(requests[2].contains("\"base_delta\":\"[{\\\"insert\\\":\\\"Old\\\\n\\\"}]\""));
        assert!(requests[2].contains("\"note_delta\":\"[{\\\"insert\\\":\\\"New\\\\n\\\"}]\""));
    }

    #[kramli_test_macros::tokio_test]
    async fn update_list_accepts_null_folder_id() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 7, "name": "Groceries", "folder_id": null}).to_string(),
        ])
        .await;
        let args = json!({"id": 7, "folder_id": null})
            .as_object()
            .unwrap()
            .clone();

        let updated = super::update_list(&api, &args)
            .await
            .expect("null folder_id should update");
        assert!(updated["folder_id"].is_null());

        let requests = requests.await.unwrap();
        assert!(requests[0].starts_with("PUT /api/lists/7 HTTP/1.1"));
        assert!(requests[0].contains("\"folder_id\":null"));
    }

    #[kramli_test_macros::tokio_test]
    async fn create_item_rejects_note_lists_before_posting() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 7, "name": "Notes", "list_type": "note"}).to_string(),
        ])
        .await;
        let args = json!({"list_id": 7, "text": "Not a note item"})
            .as_object()
            .unwrap()
            .clone();

        assert_eq!(
            create_item(&api, &args).await,
            Err(crate::i18n::tr("note-task-mutation-blocked"))
        );
        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("GET /api/lists/7 HTTP/1.1"));
    }

    #[kramli_test_macros::test]
    fn reminder_offsets_also_enable_reminders_by_default() {
        let args = json!({"reminder_offsets": [15, 60]})
            .as_object()
            .cloned()
            .unwrap();
        let mut body = Map::new();

        insert_reminder_fields(&args, &mut body).expect("valid reminder fields");

        assert_eq!(body.get("reminder"), Some(&Value::Bool(true)));
        assert_eq!(
            body.get("reminder_offsets"),
            Some(&Value::Array(vec![Value::from(15), Value::from(60)]))
        );
    }

    #[kramli_test_macros::test]
    fn reminder_days_before_enable_reminders_by_default() {
        let args = json!({"reminder_days_before": 2})
            .as_object()
            .cloned()
            .unwrap();
        let mut body = Map::new();

        insert_reminder_fields(&args, &mut body).expect("valid reminder fields");

        assert_eq!(body.get("reminder"), Some(&Value::Bool(true)));
        assert_eq!(body.get("reminder_days_before"), Some(&Value::from(2)));
    }

    #[kramli_test_macros::test]
    fn argument_parsers_cover_valid_null_and_error_paths() {
        let args = json!({
            "int": "42",
            "bad_int": "x",
            "bool": true,
            "text": "  hello  ",
            "blank": "   ",
            "strings": [" one ", "", "two"],
            "ints": [1, 2],
            "null": null
        })
        .as_object()
        .cloned()
        .unwrap();

        assert_eq!(required_i64(&args, "int").unwrap(), 42);
        assert_eq!(optional_i64(&args, "missing").unwrap(), None);
        assert_eq!(optional_i64(&args, "null").unwrap(), None);
        assert!(optional_i64(&args, "bad_int").is_err());
        assert!(optional_i64(&json!({"int": true}).as_object().unwrap().clone(), "int").is_err());
        assert!(required_i64(&args, "missing").is_err());

        assert_eq!(required_string(&args, "text").unwrap(), "hello");
        assert_eq!(optional_string(&args, "blank").unwrap(), None);
        assert_eq!(
            optional_clearable_string(&args, "blank").unwrap(),
            Some(String::new())
        );
        assert_eq!(optional_string(&args, "null").unwrap(), None);
        assert!(optional_string(&json!({"text": 1}).as_object().unwrap().clone(), "text").is_err());
        assert!(required_string(&args, "missing").is_err());

        assert_eq!(optional_bool(&args, "bool").unwrap(), Some(true));
        assert_eq!(optional_bool(&args, "missing").unwrap(), None);
        assert!(
            optional_bool(&json!({"bool": "yes"}).as_object().unwrap().clone(), "bool").is_err()
        );

        assert_eq!(
            optional_string_array(&args, "strings").unwrap(),
            Some(vec![
                Value::String("one".into()),
                Value::String("two".into())
            ])
        );
        assert_eq!(optional_string_array(&args, "missing").unwrap(), None);
        assert_eq!(optional_string_array(&args, "null").unwrap(), None);
        assert!(optional_string_array(
            &json!({"strings": "one"}).as_object().unwrap().clone(),
            "strings"
        )
        .is_err());
        assert!(optional_string_array(
            &json!({"strings": [1]}).as_object().unwrap().clone(),
            "strings"
        )
        .is_err());

        assert_eq!(
            optional_i64_array(&args, "ints").unwrap(),
            Some(vec![Value::from(1), Value::from(2)])
        );
        assert_eq!(optional_i64_array(&args, "missing").unwrap(), None);
        assert_eq!(optional_i64_array(&args, "null").unwrap(), None);
        assert!(
            optional_i64_array(&json!({"ints": 1}).as_object().unwrap().clone(), "ints").is_err()
        );
        assert!(
            optional_i64_array(&json!({"ints": ["x"]}).as_object().unwrap().clone(), "ints")
                .is_err()
        );
    }

    #[kramli_test_macros::test]
    fn optional_body_helpers_cover_insert_and_reminder_errors() {
        let args = json!({"name": " Kramli ", "clear": "   ", "bad_reminder": "yes"})
            .as_object()
            .cloned()
            .unwrap();
        let mut body = Map::new();

        insert_optional_string(&args, &mut body, "name", "title").unwrap();
        insert_optional_string(&args, &mut body, "missing", "missing").unwrap();
        insert_clearable_string(&args, &mut body, "clear", "notes").unwrap();

        assert_eq!(body.get("title"), Some(&Value::String("Kramli".into())));
        assert_eq!(body.get("notes"), Some(&Value::String(String::new())));
        assert!(!body.contains_key("missing"));

        let bad = json!({"reminder": "yes"}).as_object().cloned().unwrap();
        assert!(insert_reminder_fields(&bad, &mut Map::new()).is_err());
    }

    #[kramli_test_macros::test]
    fn response_helpers_shape_json_rpc_and_tool_results() {
        let tool = tool_result(json!({"ok": true}), false);
        assert!(!tool["isError"].as_bool().unwrap_or(true));
        assert!(tool["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("ok")));

        let text = tool_text_result("failed".to_string(), true);
        assert!(text["isError"].as_bool().unwrap_or(false));
        assert_eq!(text["content"][0]["text"], "failed");

        let err = error_response(Value::from(9), -1, "nope");
        assert_eq!(err["jsonrpc"], "2.0");
        assert_eq!(err["id"], 9);
        assert_eq!(err["error"]["code"], -1);
        assert_eq!(err["error"]["message"], "nope");
    }

    #[kramli_test_macros::test]
    fn create_item_schema_required_fields_are_stable() {
        let tool = tools()
            .into_iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some("create_item"))
            .expect("create_item tool must exist");

        let required = tool
            .get("inputSchema")
            .and_then(Value::as_object)
            .and_then(|schema| schema.get("required"))
            .and_then(Value::as_array)
            .cloned()
            .expect("required array must exist");

        assert_eq!(
            required,
            vec![
                Value::String("list_id".into()),
                Value::String("text".into())
            ]
        );
    }

    #[kramli_test_macros::test]
    fn update_item_schema_required_fields_are_stable() {
        let tool = tools()
            .into_iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some("update_item"))
            .expect("update_item tool must exist");

        let required = tool
            .get("inputSchema")
            .and_then(Value::as_object)
            .and_then(|schema| schema.get("required"))
            .and_then(Value::as_array)
            .cloned()
            .expect("required array must exist");

        assert_eq!(required, vec![Value::String("id".into())]);
    }

    #[kramli_test_macros::tokio_test]
    async fn writes_json_line_response_for_json_line_message() {
        let mut output = Vec::new();
        write_message(
            &mut output,
            &json!({"jsonrpc": "2.0", "id": 1, "result": {}}),
            MessageFraming::JsonLine,
        )
        .await
        .expect("write should not fail");

        assert!(output.ends_with(b"\n"));
        assert!(!output.starts_with(b"Content-Length:"));
    }

    #[kramli_test_macros::tokio_test]
    async fn reads_messages_until_complete_or_eof() {
        let mut reader = b"  \n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".as_slice();
        let mut buffer = Vec::new();
        let message = read_message(&mut reader, &mut buffer)
            .await
            .expect("read should succeed")
            .expect("message expected");

        assert_eq!(message.value["method"], "ping");
        assert!(matches!(message.framing, MessageFraming::JsonLine));

        let mut empty_reader = b" \n\t".as_slice();
        let mut empty_buffer = Vec::new();
        assert!(read_message(&mut empty_reader, &mut empty_buffer)
            .await
            .expect("whitespace eof")
            .is_none());

        let mut incomplete_reader = b"{\"jsonrpc\":".as_slice();
        let mut incomplete_buffer = Vec::new();
        assert!(read_message(&mut incomplete_reader, &mut incomplete_buffer)
            .await
            .expect("truncated final message is dropped silently")
            .is_none());
        assert!(incomplete_buffer.is_empty());

        let mut unterminated_reader =
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}".as_slice();
        let mut unterminated_buffer = Vec::new();
        let message = read_message(&mut unterminated_reader, &mut unterminated_buffer)
            .await
            .expect("unterminated final line should parse")
            .expect("message expected");
        assert_eq!(message.value["id"], 2);
        assert!(matches!(message.framing, MessageFraming::JsonLine));
    }

    #[kramli_test_macros::test]
    fn parser_reports_header_and_json_errors() {
        let body = b"not-json";
        let mut invalid_body = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        invalid_body.extend_from_slice(body);
        assert!(try_parse_message(&mut invalid_body).is_err());

        let mut invalid_line = b"{invalid}\n".to_vec();
        assert!(try_parse_message(&mut invalid_line).is_err());

        let mut empty_line = b"\n".to_vec();
        assert!(try_parse_message(&mut empty_line)
            .expect("empty line parses as no message")
            .is_none());

        let mut partial_header = b"Content-Length: 5\r\n".to_vec();
        assert!(try_parse_message(&mut partial_header)
            .expect("partial header waits")
            .is_none());

        let mut invalid_header = vec![0xff, b':', b' ', b'1', b'\r', b'\n', b'\r', b'\n'];
        invalid_header.extend_from_slice(b"{}");
        assert!(try_parse_message(&mut invalid_header).is_err());

        assert!(content_length("Content-Type: application/json").is_err());
        assert!(content_length("Content-Length: nope").is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn writes_content_length_response_for_header_framing() {
        let mut output = Vec::new();

        write_message(
            &mut output,
            &json!({"jsonrpc": "2.0", "id": 1, "result": {"ok": true}}),
            MessageFraming::ContentLength,
        )
        .await
        .expect("write should not fail");

        let text = String::from_utf8(output).expect("utf8 output");
        assert!(text.starts_with("Content-Length: "));
        assert!(text.contains("\r\n\r\n"));
        assert!(text.contains("\"ok\":true"));
    }

    #[kramli_test_macros::tokio_test]
    async fn list_items_and_item_mutations_cover_api_paths() {
        let (api, requests) = api_with_responses(vec![
            json!([
                {
                    "id": 1,
                    "list_id": 7,
                    "text": "Tea",
                    "notes": "Milk from the farm",
                    "is_done": false,
                    "progress": "Todo",
                    "created_at": "2026-01-03"
                },
                {
                    "id": 2,
                    "list_id": 7,
                    "text": "Milk done",
                    "is_done": true,
                    "progress": "Todo",
                    "created_at": "2026-01-02"
                },
                {
                    "id": 3,
                    "list_id": 7,
                    "text": "Bread",
                    "is_done": false,
                    "progress": "Todo",
                    "created_at": "2026-01-01"
                }
            ])
            .to_string(),
            json!([
                {
                    "id": 10,
                    "list_id": 7,
                    "text": "first",
                    "is_done": false,
                    "created_at": "2026-01-01"
                },
                {
                    "id": 11,
                    "list_id": 7,
                    "text": "second",
                    "is_done": false,
                    "created_at": "2026-01-02"
                }
            ])
            .to_string(),
            json!({"id": 7, "name": "Tasks", "list_type": "tasks"}).to_string(),
            json!({"id": 99, "text": "Created"}).to_string(),
            json!({"id": 99, "text": "Updated"}).to_string(),
            json!({"id": 99, "is_done": true}).to_string(),
            json!({"ok": true}).to_string(),
        ])
        .await;

        let args = json!({
            "list_id": 7,
            "open": true,
            "state": "todo",
            "contains": "milk",
            "newest": true,
            "limit": 1
        })
        .as_object()
        .cloned()
        .expect("args object");
        let filtered = list_items(&api, &args)
            .await
            .expect("list_items should succeed");
        let filtered = filtered.as_array().expect("array response");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["id"], 1);

        let args = json!({
            "list_id": 7,
            "oldest": true,
            "completed": false
        })
        .as_object()
        .cloned()
        .expect("args object");
        let ordered = list_items(&api, &args)
            .await
            .expect("list_items should succeed");
        let ordered = ordered.as_array().expect("array response");
        assert_eq!(ordered[0]["id"], 10);

        let create_args = json!({
            "list_id": 7,
            "text": "Created",
            "quantity": "2",
            "notes": "memo",
            "due_date": "2026-02-01",
            "due_time": "09:00",
            "planned_date": "2026-01-31",
            "planned_time": "18:00",
            "reminder_time": "08:30",
            "reminder_offsets": [30, 60],
            "travel_time_minutes": 15,
            "priority": "high",
            "progress": "todo",
            "tags": ["x", "y"],
            "parent_item_id": 5
        })
        .as_object()
        .cloned()
        .expect("args object");
        let created = create_item(&api, &create_args)
            .await
            .expect("create_item should succeed");
        assert_eq!(created["id"], 99);

        let update_args = json!({
            "id": 99,
            "text": "Updated",
            "quantity": "",
            "notes": "   ",
            "due_date": "",
            "reminder_time": "",
            "color": "",
            "assigned_to": [1, 2],
            "reminder": false
        })
        .as_object()
        .cloned()
        .expect("args object");
        let updated = update_item(&api, &update_args)
            .await
            .expect("update_item should succeed");
        assert_eq!(updated["text"], "Updated");

        let no_change_args = json!({"id": 99}).as_object().cloned().expect("args object");
        assert!(update_item(&api, &no_change_args).await.is_err());

        let toggle_args = json!({"id": 99}).as_object().cloned().expect("args object");
        let toggled = toggle_item_done(&api, &toggle_args)
            .await
            .expect("toggle should succeed");
        assert_eq!(toggled["is_done"].as_bool(), Some(true));

        let deleted = delete_item(&api, &toggle_args)
            .await
            .expect("delete should succeed");
        assert_eq!(deleted["ok"].as_bool(), Some(true));

        let requests = requests.await.expect("server should finish");
        let first_lines = requests
            .iter()
            .map(|request| request.lines().next().unwrap_or_default().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            first_lines,
            vec![
                "GET /api/lists/7/items HTTP/1.1",
                "GET /api/lists/7/items HTTP/1.1",
                "GET /api/lists/7 HTTP/1.1",
                "POST /api/lists/7/items HTTP/1.1",
                "PUT /api/items/99 HTTP/1.1",
                "PATCH /api/items/99/done HTTP/1.1",
                "DELETE /api/items/99 HTTP/1.1"
            ]
        );

        assert!(requests[3].contains("\"parent_item_id\":5"));
        assert!(requests[3].contains("\"reminder\":true"));
        assert!(requests[4].contains("\"assigned_to\":[1,2]"));
        assert!(requests[4].contains("\"reminder\":false"));
        assert!(!requests[3].contains("quantity"));
        assert!(!requests[4].contains("quantity"));
        assert!(requests[4].contains("\"notes\":\"\""));
        assert!(requests[4].contains("\"due_date\":\"\""));
        assert!(requests[4].contains("\"reminder_time\":\"\""));
        assert!(requests[4].contains("\"color\":\"\""));
    }

    #[kramli_test_macros::tokio_test]
    async fn list_items_offset_skips_after_filtering_and_before_limit() {
        let items = (1..=5)
            .map(|id| json!({"id": id, "list_id": 7, "text": format!("item {id}"), "is_done": false}))
            .collect::<Vec<_>>();
        let (api, _requests) = api_with_responses(vec![
            json!(items).to_string(),
            json!(items).to_string(),
            json!(items).to_string(),
        ])
        .await;

        let page = |args: Value| {
            let api = &api;
            async move {
                let args = args.as_object().cloned().expect("args object");
                let value = list_items(api, &args).await.expect("list_items");
                value
                    .as_array()
                    .expect("array")
                    .iter()
                    .map(|item| item["id"].as_i64().expect("id"))
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(
            page(json!({"list_id": 7, "offset": 1, "limit": 2})).await,
            vec![2, 3]
        );
        assert_eq!(page(json!({"list_id": 7, "offset": 4})).await, vec![5]);
        assert!(page(json!({"list_id": 7, "offset": 99})).await.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn reorder_item_sends_parent_and_target_to_the_list_reorder_endpoint() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 5, "list_id": 7, "text": "Child", "parent_item_id": 3}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"id": 6, "list_id": 7, "text": "Top"}).to_string(),
            json!({"ok": true}).to_string(),
        ])
        .await;

        let after = json!({"id": 5, "after_id": 9})
            .as_object()
            .cloned()
            .expect("args object");
        assert_eq!(
            reorder_item(&api, &after).await.expect("reorder after")["ok"],
            true
        );
        let index = json!({"id": 6, "index": 0})
            .as_object()
            .cloned()
            .expect("args object");
        reorder_item(&api, &index).await.expect("reorder index");

        let none = json!({"id": 5}).as_object().cloned().expect("args object");
        assert!(reorder_item(&api, &none).await.is_err());
        let two = json!({"id": 5, "before_id": 1, "index": 0})
            .as_object()
            .cloned()
            .expect("args object");
        assert!(reorder_item(&api, &two).await.is_err());
        let negative = json!({"id": 5, "index": -1})
            .as_object()
            .cloned()
            .expect("args object");
        assert!(reorder_item(&api, &negative).await.is_err());

        let requests = requests.await.expect("server should finish");
        let first_lines = requests
            .iter()
            .map(|request| request.lines().next().unwrap_or_default().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            first_lines,
            vec![
                "GET /api/items/5 HTTP/1.1",
                "PUT /api/lists/7/reorder HTTP/1.1",
                "GET /api/items/6 HTTP/1.1",
                "PUT /api/lists/7/reorder HTTP/1.1",
            ]
        );
        for fragment in ["\"item_id\":5", "\"parent_item_id\":3", "\"after_id\":9"] {
            assert!(
                requests[1].contains(fragment),
                "{fragment}: {}",
                requests[1]
            );
        }
        for fragment in ["\"item_id\":6", "\"parent_item_id\":null", "\"index\":0"] {
            assert!(
                requests[3].contains(fragment),
                "{fragment}: {}",
                requests[3]
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn reorder_item_is_routed_by_name_and_listed_with_a_trace_name() {
        assert_eq!(mcp_tool_trace_name("reorder_item"), "reorder_item");
        assert!(tools()
            .iter()
            .any(|tool| tool["name"] == "reorder_item" && tool["inputSchema"]["oneOf"].is_array()));

        let (api, requests) = api_with_responses(vec![
            json!({"id": 5, "list_id": 7, "text": "Item"}).to_string(),
            json!({"ok": true}).to_string(),
        ])
        .await;
        let base_url = api.base_url_for_tests().to_string();
        let routed = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                handle_tool_call(&json!({
                    "name": "reorder_item",
                    "arguments": {"id": 5, "before_id": 8}
                }))
                .await
            },
        )
        .await
        .expect("reorder_item should be routed");
        assert!(routed["structuredContent"]["data"]["ok"]
            .as_bool()
            .unwrap_or(false));
        let requests = requests.await.expect("server should finish");
        assert!(requests[1].starts_with("PUT /api/lists/7/reorder HTTP/1.1"));
    }

    #[kramli_test_macros::tokio_test]
    async fn io_loop_and_tool_dispatch_cover_remaining_paths() {
        let (stream_client, stream_server) = tokio::io::duplex(4096);
        let (mut reader, mut writer) = tokio::io::split(stream_server);
        let mut client = stream_client;
        let server_task = tokio::spawn(async move { run_with_io(&mut reader, &mut writer).await });

        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .await
            .expect("request should be written");
        client
            .shutdown()
            .await
            .expect("client write side should close");
        let mut output = Vec::new();
        client
            .read_to_end(&mut output)
            .await
            .expect("response should be readable");
        server_task
            .await
            .expect("io task join should succeed")
            .expect("io loop should succeed");

        let text = String::from_utf8(output).expect("response output should be utf8");
        assert!(text.contains("\"result\":{}"));

        with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                let missing_name = handle_tool_call(&json!({})).await;
                assert!(missing_name.is_err());

                let unknown = handle_tool_call(&json!({"name": "unknown_tool"}))
                    .await
                    .expect("unknown tool should return tool error result");
                assert!(unknown
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false));

                let missing_args =
                    handle_tool_call(&json!({"name": "list_items", "arguments": {}}))
                        .await
                        .expect("list_items without args should return tool error result");
                assert!(missing_args
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false));
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn list_lists_and_handle_tool_call_cover_success_path() {
        let (api, requests) = api_with_responses(vec![
            json!([
                {
                    "id": 7,
                    "name": "Groceries",
                    "icon": "cart",
                    "color": "#00aa00"
                }
            ])
            .to_string(),
            json!([
                {
                    "id": 9,
                    "name": "Weekend",
                    "icon": "calendar",
                    "color": "#112233"
                }
            ])
            .to_string(),
        ])
        .await;

        let listed = super::list_lists(&api)
            .await
            .expect("list_lists should succeed");
        assert_eq!(listed[0]["id"], 7);

        let base_url = api.base_url_for_tests().to_string();
        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
                ("KRAMLI_LANG", "en"),
            ],
            || async {
                handle_tool_call(&json!({"name": "list_lists"}))
                    .await
                    .expect("list_lists tool should succeed")
            },
        )
        .await;
        assert!(!result["isError"].as_bool().unwrap_or(true));
        assert!(result["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("Weekend")));
        assert_eq!(result["structuredContent"]["data"][0]["id"], 9);
        assert_eq!(result["structuredContent"]["link_previews"], json!([]));

        let requests = requests.await.expect("server should finish");
        let first_lines = requests
            .iter()
            .map(|request| request.lines().next().unwrap_or_default().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            first_lines,
            vec!["GET /api/lists HTTP/1.1", "GET /api/lists HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn list_items_and_update_tags_cover_remaining_filter_and_body_paths() {
        let (api, requests) = api_with_responses(vec![
            json!([
                {
                    "id": 1,
                    "list_id": 5,
                    "text": "Open",
                    "is_done": false,
                    "progress": "todo",
                    "created_at": "2026-01-01"
                },
                {
                    "id": 2,
                    "list_id": 5,
                    "text": "Done",
                    "is_done": true,
                    "progress": "done",
                    "created_at": "2026-01-02"
                }
            ])
            .to_string(),
            json!([
                {
                    "id": 1,
                    "list_id": 5,
                    "text": "Open",
                    "is_done": false,
                    "progress": "todo",
                    "created_at": "2026-01-01"
                }
            ])
            .to_string(),
            json!({"id": 9, "text": "Tagged"}).to_string(),
        ])
        .await;

        let completed_args = json!({"list_id": 5, "completed": true})
            .as_object()
            .cloned()
            .expect("args object");
        let completed = list_items(&api, &completed_args)
            .await
            .expect("completed list should succeed");
        assert_eq!(completed.as_array().expect("array").len(), 1);
        assert_eq!(completed[0]["id"], 2);

        let mismatched_state_args = json!({"list_id": 5, "state": "in_progress", "oldest": true})
            .as_object()
            .cloned()
            .expect("args object");
        let mismatched = list_items(&api, &mismatched_state_args)
            .await
            .expect("state mismatch query should succeed");
        assert!(mismatched.as_array().expect("array").is_empty());

        let update_args = json!({"id": 9, "tags": ["  one  ", "two", ""]})
            .as_object()
            .cloned()
            .expect("args object");
        let updated = update_item(&api, &update_args)
            .await
            .expect("update with tags should succeed");
        assert_eq!(updated["id"], 9);

        let requests = requests.await.expect("server should finish");
        assert!(requests[2].contains("\"tags\":[\"one\",\"two\"]"));
    }

    #[kramli_test_macros::test]
    fn structured_tool_result_keeps_compatibility_text_exact() {
        let value = json!({"id": 7, "text": "https://kramli.de/privacy"});
        let expected = serde_json::to_string_pretty(&value).unwrap();
        let result = super::tool_result_with_previews(value.clone(), Vec::new(), false);
        assert_eq!(result["content"][0]["text"], expected);
        assert_eq!(result["structuredContent"]["data"], value);
        assert_eq!(result["structuredContent"]["link_previews"], json!([]));
    }

    #[kramli_test_macros::tokio_test]
    async fn get_list_tool_returns_note_previews_without_posting() {
        let original = json!({
            "id": 7,
            "name": "Notes",
            "list_type": "note",
            "note_content": "One https://kramli.de/lists/42 and https://kramli.de/privacy"
        });
        let (api, requests) = api_with_responses(vec![
            original.to_string(),
            json!({"resolved": true, "list_name": "Linked list"}).to_string(),
        ])
        .await;
        let base_url = api.base_url_for_tests().to_string();
        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                handle_tool_call(&json!({
                    "name": "get_list",
                    "arguments": {"id": 7}
                }))
                .await
                .unwrap()
            },
        )
        .await;

        assert_eq!(
            result["content"][0]["text"],
            serde_json::to_string_pretty(&original).unwrap()
        );
        assert_eq!(result["structuredContent"]["data"], original);
        let previews = result["structuredContent"]["link_previews"]
            .as_array()
            .unwrap();
        assert_eq!(previews.len(), 2);
        assert_eq!(previews[0]["action"]["kind"], "open");
        let requests = requests.await.unwrap();
        assert!(requests.iter().all(|request| request.starts_with("GET ")));
    }

    #[kramli_test_macros::tokio_test]
    async fn primary_read_result_returns_when_optional_preview_exceeds_budget() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let server = tokio::spawn(async move {
            let _ = ready.await;
            let (mut primary, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 4096];
            let _ = primary.read(&mut buffer).await.unwrap();
            let body = json!({
                "id": 7,
                "name": "Notes",
                "note_content": "https://kramli.de/lists/42"
            })
            .to_string();
            let header = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            primary.write_all(header.as_bytes()).await.unwrap();
            primary.write_all(body.as_bytes()).await.unwrap();

            let (mut preview, _) = listener.accept().await.unwrap();
            let _ = preview.read(&mut buffer).await.unwrap();
            tokio::time::sleep(Duration::from_secs(3)).await;
        });
        let (result, elapsed) = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                let started = tokio::time::Instant::now();
                let result = handle_tool_call(&json!({
                    "name": "get_list",
                    "arguments": {"id": 7}
                }))
                .await
                .unwrap();
                (result, started.elapsed())
            },
        )
        .await;
        assert!(elapsed < Duration::from_secs(2));
        assert_eq!(result["structuredContent"]["data"]["id"], 7);
        let _ = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("slow preview handler should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn invite_tools_require_confirmation_and_never_accept_during_inspection() {
        let (api, requests) = api_with_responses(vec![
            json!({
                "list_id": 7,
                "list_name": "Shared",
                "already_member": false,
                "invite_url": "https://kram.li/i/InviteToken_1"
            })
            .to_string(),
            json!({
                "list_id": 7,
                "list_name": "Shared",
                "already_member": false,
                "invite_url": "https://kram.li/i/InviteToken_1"
            })
            .to_string(),
            json!({"ok": true, "list_id": 7}).to_string(),
            json!({
                "list_id": 8,
                "list_name": "Member",
                "already_member": true,
                "invite_url": "https://kram.li/i/MemberToken_1"
            })
            .to_string(),
        ])
        .await;
        let invite_args = json!({"token": "InviteToken_1"})
            .as_object()
            .unwrap()
            .clone();
        let inspected = super::inspect_invite(&api, &invite_args).await.unwrap();
        assert_eq!(inspected["action"]["kind"], "accept");

        let rejected_args = json!({"token": "InviteToken_1", "confirmed": false})
            .as_object()
            .unwrap()
            .clone();
        assert!(super::accept_invite(&api, &rejected_args).await.is_err());

        let accepted_args = json!({"token": "InviteToken_1", "confirmed": true})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            super::accept_invite(&api, &accepted_args).await.unwrap()["ok"],
            true
        );

        let member_args = json!({"token": "MemberToken_1", "confirmed": true})
            .as_object()
            .unwrap()
            .clone();
        assert!(super::accept_invite(&api, &member_args).await.is_err());
        let requests = requests.await.unwrap();
        let methods = requests
            .iter()
            .map(|request| request.lines().next().unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(
            methods,
            vec![
                "GET /api/invite-links/InviteToken_1 HTTP/1.1",
                "GET /api/invite-links/InviteToken_1 HTTP/1.1",
                "POST /api/invite-links/InviteToken_1/accept HTTP/1.1",
                "GET /api/invite-links/MemberToken_1 HTTP/1.1"
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn explicit_invite_tool_surfaces_auth_and_expiry_failures() {
        for (status, body) in [
            (401, r#"{"error":"authentication required"}"#),
            (410, r#"{"error":"invite expired"}"#),
        ] {
            let (base_url, requests) = server_with_status(status, body).await;
            let result = with_env_vars_async(
                &[
                    ("KRAMLI_URL", base_url.as_str()),
                    ("KRAMLI_API_KEY", "kramli_test"),
                ],
                || async {
                    handle_tool_call(&json!({
                        "name": "inspect_invite",
                        "arguments": {"token": "InviteToken_1"}
                    }))
                    .await
                    .unwrap()
                },
            )
            .await;
            assert_eq!(result["isError"].as_bool(), Some(true));
            let text = result["content"][0]["text"].as_str().unwrap_or_default();
            assert!(
                text.contains(&status.to_string())
                    || text.contains("auth")
                    || text.contains("expired")
            );
            assert_eq!(
                requests.await.unwrap(),
                vec!["GET /api/invite-links/InviteToken_1 HTTP/1.1"]
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn tool_errors_carry_structured_code_and_status() {
        for (status, body, code) in [
            (404, r#"{"error":"Eintrag nicht gefunden"}"#, "not_found"),
            (
                400,
                r#"{"error":"Ungültige Anfrage","code":"invalid_priority"}"#,
                "invalid_priority",
            ),
            (403, r#"{"error":"Keine Berechtigung"}"#, "forbidden"),
        ] {
            let (base_url, requests) = server_with_status(status, body).await;
            let result = with_env_vars_async(
                &[
                    ("KRAMLI_URL", base_url.as_str()),
                    ("KRAMLI_API_KEY", "kramli_test"),
                ],
                || async {
                    handle_tool_call(&json!({
                        "name": "get_item",
                        "arguments": {"id": 5}
                    }))
                    .await
                    .unwrap()
                },
            )
            .await;
            requests.await.unwrap();

            assert_eq!(result["isError"].as_bool(), Some(true));
            let structured = &result["structuredContent"];
            assert_eq!(structured["ok"].as_bool(), Some(false));
            assert_eq!(structured["error"]["code"], code);
            assert_eq!(structured["error"]["status"], status);
            assert!(result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .contains(&status.to_string()));
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn tool_errors_without_an_api_response_use_the_generic_code() {
        let result = handle_tool_call(&json!({"name": "list_items", "arguments": {}}))
            .await
            .unwrap_or_else(super::tool_error_result);
        assert_eq!(result["isError"].as_bool(), Some(true));
        assert_eq!(result["structuredContent"]["error"]["status"], Value::Null);
    }

    #[kramli_test_macros::tokio_test]
    async fn upload_attachment_tool_requires_explicit_opt_in() {
        let cwd = std::env::current_dir().expect("cwd");
        let denied = cwd.join(format!("mcp-upload-denied-{}", std::process::id()));
        fs::create_dir_all(&denied).unwrap();
        let png = denied.join("x.png");
        fs::write(&png, [1, 2, 3]).unwrap();

        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                ("KRAMLI_API_KEY", "kramli_test"),
                ("KRAMLI_MCP_ALLOW_FILE_UPLOADS", "0"),
            ],
            || async {
                handle_tool_call(&json!({
                    "name": "upload_item_attachment",
                    "arguments": {
                        "id": 1,
                        "path": png.to_str().expect("png path utf-8")
                    }
                }))
                .await
            },
        )
        .await;
        assert!(result.is_err());
        let _ = fs::remove_dir_all(denied);
    }

    #[kramli_test_macros::tokio_test]
    async fn upload_attachment_tool_posts_multipart_when_enabled() {
        let cwd = std::env::current_dir().expect("cwd");
        let root = cwd.join(format!("kramli-mcp-upload-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let png = root.join("item.png");
        fs::write(&png, [137, 80, 78, 71]).unwrap();

        let (api, requests) = api_with_responses(vec![json!({
            "attachment": {
                "id": 3,
                "filename": "item.png",
                "content_type": "image/png"
            }
        })
        .to_string()])
        .await;
        let base_url = api.base_url_for_tests().to_string();

        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
                ("KRAMLI_MCP_ALLOW_FILE_UPLOADS", "1"),
            ],
            || async {
                initialize_mcp_file_policy();
                handle_tool_call(&json!({
                    "name": "upload_item_attachment",
                    "arguments": {
                        "id": 5,
                        "path": png.to_str().expect("png path utf-8"),
                        "sensitive": true,
                        "context": "receipt"
                    }
                }))
                .await
                .expect("upload tool should succeed")
            },
        )
        .await;
        assert!(!result["isError"].as_bool().unwrap_or(true));
        assert_eq!(result["structuredContent"]["data"]["id"], 3);

        let requests = requests.await.expect("server should finish");
        assert!(requests[0].contains("POST /api/items/5/attachments"));
        let _ = fs::remove_dir_all(root);
    }

    #[kramli_test_macros::tokio_test]
    async fn update_list_tool_accepts_integer_folder_id() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 7, "name": "Groceries", "folder_id": 3}).to_string(),
        ])
        .await;
        let args = json!({"id": 7, "folder_id": 3})
            .as_object()
            .cloned()
            .unwrap();
        let updated = update_list(&api, &args)
            .await
            .expect("folder update should succeed");
        assert_eq!(updated["folder_id"], 3);
        let requests = requests.await.unwrap();
        assert!(requests[0].starts_with("PUT /api/lists/7 HTTP/1.1"));
        assert!(requests[0].contains("\"folder_id\":3"));
    }

    #[kramli_test_macros::tokio_test]
    async fn update_list_tool_rejects_empty_payload_without_note_content() {
        let args = json!({"id": 7}).as_object().cloned().unwrap();
        let api = ApiClient::for_tests("http://127.0.0.1:9");
        let err = update_list(&api, &args)
            .await
            .expect_err("empty update should fail");
        assert!(!err.is_empty());
    }

    #[kramli_test_macros::test]
    fn get_item_tool_user_texts_include_attachment_fields() {
        let value = json!({
            "text": "Item",
            "attachments": [{
                "context": "receipt",
                "alt_text": "Receipt photo"
            }]
        });
        let texts = super::tool_user_texts("get_item", &value);
        assert!(texts.iter().any(|text| text.contains("receipt")));
        assert!(texts.iter().any(|text| text.contains("Receipt photo")));
    }

    #[kramli_test_macros::test]
    fn every_enriched_tool_extracts_only_its_user_text_fields() {
        let link = "https://kramli.de/privacy";
        let cases = [
            ("list_lists", json!([{"name": link, "role": link}]), 1),
            (
                "list_items",
                json!([{"text": link, "notes": link, "progress": link}]),
                2,
            ),
            (
                "get_list",
                json!({"name": link, "note_content": link, "color": link}),
                2,
            ),
            (
                "get_item",
                json!({"text": link, "comments": [{"text": link}]}),
                2,
            ),
            ("search", json!({"items": [{"text": link}]}), 1),
            ("activity", json!([{"detail": {"text": link}}]), 1),
        ];
        for (name, value, expected) in cases {
            assert_eq!(
                super::tool_user_texts(name, &value).len(),
                expected,
                "{name}"
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn new_read_tools_use_expected_get_contracts() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 5, "text": "Item"}).to_string(),
            json!([{"id": 1, "text": "Note"}]).to_string(),
            json!({"items": [{"id": 5, "text": "Item"}]}).to_string(),
            json!([{"id": 2, "detail": {"text": "Changed"}}]).to_string(),
        ])
        .await;
        let item_args = json!({"id": 5}).as_object().unwrap().clone();
        let search_args = json!({"query": "Item"}).as_object().unwrap().clone();
        let activity_args = json!({"list_id": 7, "limit": 5})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(super::get_item(&api, &item_args).await.unwrap()["id"], 5);
        assert!(super::search(&api, &search_args).await.unwrap()["items"].is_array());
        assert!(super::activity(&api, &activity_args)
            .await
            .unwrap()
            .is_array());
        let requests = requests.await.unwrap();
        assert_eq!(
            requests[0].lines().next().unwrap(),
            "GET /api/items/5 HTTP/1.1"
        );
        assert_eq!(
            requests[1].lines().next().unwrap(),
            "GET /api/items/5/comments HTTP/1.1"
        );
        assert!(requests[2].starts_with("GET /api/search?"));
        assert!(requests[3].starts_with("GET /api/lists/7/activity?"));
        assert!(requests.iter().all(|request| request.starts_with("GET ")));
    }

    #[kramli_test_macros::test]
    fn parser_waits_for_full_content_length_body_and_skips_header_lines_without_colon() {
        let body = b"{}";
        let mut incomplete = b"HeaderWithoutColon\r\nContent-Length: 2\r\n\r\n{".to_vec();
        assert!(try_parse_message(&mut incomplete)
            .expect("incomplete body should wait")
            .is_none());

        let mut complete = b"HeaderWithoutColon\r\nContent-Length: 2\r\n\r\n{}".to_vec();
        let parsed = try_parse_message(&mut complete)
            .expect("complete body should parse")
            .expect("message expected");
        assert_eq!(parsed.value, json!({}));
        assert!(matches!(parsed.framing, MessageFraming::ContentLength));
        assert!(complete.is_empty());

        let mut no_content_length = b"HeaderWithoutColon\r\nAnotherBadLine\r\n\r\n{}".to_vec();
        assert!(try_parse_message(&mut no_content_length).is_err());

        assert_eq!(body.len(), 2);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_stdio_loop_exits_on_eof() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            // Do not call run_stdio() with process stdin: the blocking stdin read is
            // not reliably cancelled by tokio::time::timeout and can hang the suite.
            initialize_mcp_file_policy();
            let mut input = tokio::io::empty();
            let mut output = Vec::new();
            run_with_io(&mut input, &mut output)
                .await
                .expect("EOF on MCP stdin should exit cleanly");
            assert!(output.is_empty());
        })
        .await;
        result.expect("run_with_io EOF test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_stdio_test_entrypoint_exits_on_eof() {
        run_stdio()
            .await
            .expect("test run_stdio wrapper should exit on EOF");
    }

    #[kramli_test_macros::test]
    fn optional_preserved_and_clearable_string_parsers_reject_non_strings() {
        let bad = json!({"value": 1}).as_object().cloned().unwrap();
        assert!(optional_clearable_string(&bad, "value").is_err());
        assert!(optional_preserved_string(&bad, "value").is_err());
        assert_eq!(
            optional_preserved_string(
                &json!({"value": " keep "}).as_object().cloned().unwrap(),
                "value"
            )
            .unwrap(),
            Some(" keep ".to_string())
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn named_dispatch_routes_calendar_workspace_and_comment_tools() {
        let object = |value: Value| value.as_object().expect("object").clone();
        let (api, requests) = api_with_responses(vec![
            json!({"sources": [{"id": 1}]}).to_string(),
            json!([{"id": 3, "name": "Home"}]).to_string(),
            json!({"id": 4, "name": "Nested"}).to_string(),
            json!({"id": 4, "name": "Renamed"}).to_string(),
            json!({"ok": true}).to_string(),
            json!([{"user_id": 9, "role": "editor"}]).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true, "role": "reader"}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true, "item": {"id": 5}}).to_string(),
        ])
        .await;

        assert_eq!(
            dispatch_named_tool(&api, "calendar_sources", &Map::new())
                .await
                .expect("calendar dispatch")["sources"][0]["id"],
            1
        );
        assert_eq!(
            dispatch_named_tool(&api, "list_folders", &Map::new())
                .await
                .expect("list folders dispatch")[0]["id"],
            3
        );
        dispatch_named_tool(&api, "create_folder", &object(json!({"name": "Nested"})))
            .await
            .expect("create folder dispatch");
        dispatch_named_tool(
            &api,
            "update_folder",
            &object(json!({"id": 4, "name": "Renamed"})),
        )
        .await
        .expect("update folder dispatch");
        dispatch_named_tool(&api, "delete_folder", &object(json!({"id": 4})))
            .await
            .expect("delete folder dispatch");
        dispatch_named_tool(&api, "list_members", &object(json!({"list_id": 7})))
            .await
            .expect("list members dispatch");
        dispatch_named_tool(
            &api,
            "remove_member",
            &object(json!({"list_id": 7, "user_id": 9})),
        )
        .await
        .expect("remove member dispatch");
        dispatch_named_tool(
            &api,
            "update_member_role",
            &object(json!({"list_id": 7, "user_id": 9, "role": "viewer"})),
        )
        .await
        .expect("member role dispatch");
        dispatch_named_tool(&api, "redo_list", &object(json!({"list_id": 7})))
            .await
            .expect("redo dispatch");
        dispatch_named_tool(
            &api,
            "delete_item_comment",
            &object(json!({"id": 5, "comment_id": 2})),
        )
        .await
        .expect("delete comment dispatch");

        let requests = requests.await.expect("server should finish");
        let routes = requests
            .iter()
            .map(|request| request.lines().next().unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(
            routes,
            vec![
                "GET /api/calendar/sources HTTP/1.1",
                "GET /api/folders HTTP/1.1",
                "POST /api/folders HTTP/1.1",
                "PUT /api/folders/4 HTTP/1.1",
                "DELETE /api/folders/4 HTTP/1.1",
                "GET /api/lists/7/members HTTP/1.1",
                "DELETE /api/lists/7/members/9 HTTP/1.1",
                "PATCH /api/lists/7/members/9 HTTP/1.1",
                "POST /api/lists/7/redo HTTP/1.1",
                "DELETE /api/items/5/comments/2 HTTP/1.1",
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn named_dispatch_rejects_unknown_tools_and_invalid_arguments_without_http() {
        let api = ApiClient::for_tests("http://127.0.0.1:9");
        let unknown = dispatch_named_tool(&api, "definitely_not_a_tool", &Map::new())
            .await
            .expect_err("unknown names must not fall through silently");
        assert!(unknown.contains("definitely_not_a_tool"), "{unknown}");

        let (api, requests) = api_with_responses(Vec::new()).await;
        let base_url = api.base_url_for_tests().to_string();
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                let arguments = json!({"id": 5, "comment_id": 2, "unexpected": true});
                let error = handle_tool_call(&json!({
                    "name": "delete_item_comment",
                    "arguments": arguments
                }))
                .await
                .expect("argument errors are tool results");
                assert_eq!(error["isError"].as_bool(), Some(true));
                assert!(error["content"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("unexpected"));

                let error = handle_tool_call(&json!({
                    "name": "activity",
                    "arguments": {"list_id": 7, "limit": 0}
                }))
                .await
                .expect("activity argument errors are tool results");
                assert_eq!(error["isError"].as_bool(), Some(true));
                assert!(error["content"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("limit"));
            },
        )
        .await;
        assert!(requests
            .await
            .expect("empty server should finish")
            .is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn activity_rejects_non_positive_cursor_before_http() {
        let api = ApiClient::for_tests("http://127.0.0.1:9");
        for before in [0, -1] {
            let args = json!({"list_id": 7, "before": before});
            let error = super::activity(&api, args.as_object().expect("object"))
                .await
                .expect_err("non-positive cursors must fail locally");
            assert!(error.contains("before"), "{error}");
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn activity_all_aggregates_cursor_pages_and_returns_envelope() {
        let (api, requests) = api_with_responses(vec![
            json!({
                "data": [{"id": 30, "detail": {"text": "newest"}}],
                "page_info": {"next_cursor": 29, "truncated": true}
            })
            .to_string(),
            json!({
                "data": [{"id": 29, "detail": {"text": "older"}}],
                "page_info": {"next_cursor": null, "truncated": false}
            })
            .to_string(),
        ])
        .await;
        let args = json!({
            "list_id": 7,
            "limit": 1,
            "before": 31,
            "all": true,
            "envelope": true
        });
        let result = super::activity(&api, args.as_object().expect("object"))
            .await
            .expect("all activity pages should aggregate");
        assert_eq!(result["data"].as_array().map(Vec::len), Some(2));
        assert_eq!(result["data"][0]["id"], 30);
        assert_eq!(result["data"][1]["id"], 29);
        assert_eq!(result["page_info"]["limit"], 1);
        assert_eq!(result["page_info"]["count"], 2);
        assert!(result["page_info"]["next_cursor"].is_null());
        assert_eq!(result["page_info"]["truncated"].as_bool(), Some(false));

        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 2);
        let query = |request: &str| {
            let path = request.split_whitespace().nth(1).expect("request path");
            let url = reqwest::Url::parse(&format!("http://localhost{path}")).expect("request URL");
            assert_eq!(url.path(), "/api/lists/7/activity");
            url.query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            query(&requests[0]),
            vec![
                ("limit".to_string(), "1".to_string()),
                ("envelope".to_string(), "1".to_string()),
                ("before".to_string(), "31".to_string()),
            ]
        );
        assert_eq!(
            query(&requests[1]),
            vec![
                ("limit".to_string(), "1".to_string()),
                ("envelope".to_string(), "1".to_string()),
                ("before".to_string(), "29".to_string()),
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn activity_single_page_ignores_available_cursor_unless_all_is_set() {
        let page = json!({
            "data": [{"id": 30}],
            "page_info": {"next_cursor": 29, "truncated": true}
        });
        let (api, requests) = api_with_responses(vec![page.to_string()]).await;
        let args = json!({"list_id": 7, "limit": 1});
        let result = super::activity(&api, args.as_object().expect("object"))
            .await
            .expect("single-page activity should succeed");
        assert_eq!(result, json!([{"id": 30}]));
        assert_eq!(requests.await.expect("server should finish").len(), 1);

        let (api, requests) = api_with_responses(vec![page.to_string()]).await;
        let args = json!({"list_id": 7, "limit": 1, "envelope": true});
        let result = super::activity(&api, args.as_object().expect("object"))
            .await
            .expect("enveloped activity should succeed");
        assert_eq!(result["page_info"]["next_cursor"], 29);
        assert_eq!(result["page_info"]["truncated"].as_bool(), Some(true));
        assert_eq!(result["page_info"]["count"], 1);
        assert_eq!(requests.await.expect("server should finish").len(), 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn activity_all_rejects_non_advancing_cursor() {
        let (api, requests) = api_with_responses(vec![
            json!({
                "data": [{"id": 30}],
                "page_info": {"next_cursor": 29, "truncated": true}
            })
            .to_string(),
            json!({
                "data": [{"id": 29}],
                "page_info": {"next_cursor": 29, "truncated": true}
            })
            .to_string(),
        ])
        .await;
        let args = json!({"list_id": 7, "all": true});
        let error = super::activity(&api, args.as_object().expect("object"))
            .await
            .expect_err("a repeated cursor must stop pagination");
        assert_eq!(error, super::tr("cli-activity-cursor-not-advancing"));
        assert_eq!(requests.await.expect("server should finish").len(), 2);
    }

    #[kramli_test_macros::tokio_test]
    async fn activity_all_stops_at_one_thousand_pages() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let base_url = format!("http://{}", listener.local_addr().expect("addr"));
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let requests = tokio::spawn(async move {
            let _ = ready.await;
            for page in 1..=1000_i64 {
                let (mut stream, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .expect("test server accept timed out")
                        .expect("request should connect");
                let mut buffer = [0_u8; 4096];
                let read = stream.read(&mut buffer).await.expect("request should read");
                let request = String::from_utf8_lossy(&buffer[..read]);
                assert!(
                    request.starts_with("GET /api/lists/7/activity?"),
                    "{request}"
                );
                let body = json!({
                    "data": [{"id": page}],
                    "page_info": {"next_cursor": page + 1, "truncated": true}
                })
                .to_string();
                let header = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            }
        });
        let api = ApiClient::for_tests(&base_url);
        let args = json!({"list_id": 7, "all": true});
        let error = super::activity(&api, args.as_object().expect("object"))
            .await
            .expect_err("unbounded pagination must stop at the page cap");
        assert_eq!(
            error,
            super::tr_args("cli-activity-incomplete", &[("pages", "1000".into())])
        );
        requests.await.expect("server should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn create_list_tool_posts_optional_folder_type_and_note_content() {
        let (api, requests) =
            api_with_responses(vec![json!({"id": 9, "name": "Notes"}).to_string()]).await;
        let args = json!({
            "name": "Notes",
            "folder_id": 3,
            "list_type": "note",
            "note_content": "  keep spacing  "
        })
        .as_object()
        .cloned()
        .unwrap();
        let created = create_list(&api, &args)
            .await
            .expect("create_list should post");
        assert_eq!(created["id"], 9);
        let requests = requests.await.unwrap();
        assert!(requests[0].starts_with("POST /api/lists HTTP/1.1"));
        assert!(requests[0].contains("\"folder_id\":3"));
        assert!(requests[0].contains("\"note_content\":\"  keep spacing  \""));
    }

    #[kramli_test_macros::tokio_test]
    async fn inspect_invite_tool_wraps_structured_preview_payload() {
        let (base_url, requests) = server_with_status(
            200,
            &json!({
                "list_id": 7,
                "list_name": "Shared",
                "already_member": false,
                "invite_url": "https://kram.li/i/InviteToken_1"
            })
            .to_string(),
        )
        .await;
        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                handle_tool_call(&json!({
                    "name": "inspect_invite",
                    "arguments": {"token": "InviteToken_1"}
                }))
                .await
                .unwrap()
            },
        )
        .await;
        let previews = result["structuredContent"]["link_previews"]
            .as_array()
            .expect("inspect_invite should attach preview payload");
        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0]["action"]["kind"], "accept");
        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 1);
    }

    #[kramli_test_macros::test]
    fn tool_user_texts_search_covers_array_and_grouped_hits() {
        let grouped = json!({
            "lists": [{"name": "Groceries"}],
            "items": [{"text": "Milk"}]
        });
        let grouped_texts = super::tool_user_texts("search", &grouped);
        assert!(grouped_texts.iter().any(|text| text.contains("Groceries")));
        assert!(grouped_texts.iter().any(|text| text.contains("Milk")));

        let flat = json!([{"name": "Folder"}, {"text": "Task"}]);
        let flat_texts = super::tool_user_texts("search", &flat);
        assert!(flat_texts.iter().any(|text| text.contains("Folder")));
        assert!(flat_texts.iter().any(|text| text.contains("Task")));
    }

    #[kramli_test_macros::tokio_test]
    async fn run_with_io_emits_length_prefixed_response() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
            let input = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
            let mut reader = input.as_bytes();
            let mut output = Vec::new();
            run_with_io(&mut reader, &mut output)
                .await
                .expect("run_with_io should write a ping response");
            let text = String::from_utf8(output).expect("response output should be utf8");
            assert!(text.contains("Content-Length:"));
            assert!(text.contains("\"result\":{}"));
        })
        .await;
        result.expect("run_with_io ping response test should finish within 20s");
    }

    #[kramli_test_macros::test]
    fn tool_user_texts_is_empty_for_unknown_tool_name() {
        assert!(super::tool_user_texts("unknown_tool", &json!({"text": "ignored"})).is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn api_with_responses_awaits_mock_server_registration() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let (api, requests) =
                api_with_responses(vec![json!([{"id": 7, "name": "Groceries"}]).to_string()]).await;
            tokio::task::yield_now().await;
            let base_url = api.base_url_for_tests().to_string();
            let listed = with_env_vars_async(
                &[
                    ("KRAMLI_URL", base_url.as_str()),
                    ("KRAMLI_API_KEY", "kramli_test"),
                ],
                || async {
                    super::list_lists(&api)
                        .await
                        .expect("list_lists should succeed")
                },
            )
            .await;
            assert_eq!(listed[0]["name"], "Groceries");
            let requests = requests.await.expect("mock server should finish");
            assert!(requests[0].starts_with("GET /api/lists HTTP/1.1"));
        })
        .await;
        result.expect("mcp mock server registration test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn with_env_vars_async_unlocked_restores_unset_vars() {
        const TEST_ENV: &str = "KRAMLI_MCP_ABSENT_ENV";
        std::env::remove_var(TEST_ENV);
        with_env_vars_async_unlocked(&[(TEST_ENV, "during")], || async {
            assert_eq!(std::env::var(TEST_ENV).as_deref(), Ok("during"));
        })
        .await;
        assert!(std::env::var(TEST_ENV).is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn preview_budget_waits_for_slow_preview_handler() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let (preview_connected, preview_connected_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let _ = ready.await;
            let (mut primary, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 4096];
            let _ = primary.read(&mut buffer).await.unwrap();
            let body = json!({
                "id": 7,
                "name": "Notes",
                "note_content": "https://kramli.de/lists/42"
            })
            .to_string();
            let header = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            primary.write_all(header.as_bytes()).await.unwrap();
            primary.write_all(body.as_bytes()).await.unwrap();

            let (mut preview, _) = listener.accept().await.unwrap();
            let _ = preview.read(&mut buffer).await.unwrap();
            let _ = preview_connected.send(());
            tokio::time::sleep(Duration::from_secs(3)).await;
        });
        let (result, elapsed) = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                let started = tokio::time::Instant::now();
                let result = handle_tool_call(&json!({
                    "name": "get_list",
                    "arguments": {"id": 7}
                }))
                .await
                .unwrap();
                (result, started.elapsed())
            },
        )
        .await;
        preview_connected_rx
            .await
            .expect("preview handler should accept before client returns");
        assert!(elapsed < Duration::from_secs(2));
        assert_eq!(result["structuredContent"]["data"]["id"], 7);
        let _ = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("slow preview handler should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn io_loop_ignores_notifications_and_replies_to_requests() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let input = concat!(
                "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n"
            );
            let mut reader = input.as_bytes();
            let mut output = Vec::new();
            run_with_io(&mut reader, &mut output)
                .await
                .expect("io loop should ignore notifications and answer ping");
            let text = String::from_utf8(output).expect("response output should be utf8");
            assert!(!text.contains("notifications/initialized"));
            assert!(text.contains("\"id\":1"));
            assert!(text.contains("\"result\":{}"));
        })
        .await;
        result.expect("notification io loop test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn handle_tool_call_routes_item_and_read_tools() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let base_url = {
                let (api, requests) = api_with_responses(vec![
                    json!([{"id": 1, "list_id": 7, "text": "Tea", "is_done": false}]).to_string(),
                ])
                .await;
                let base_url = api.base_url_for_tests().to_string();
                with_env_vars_async(
                    &[
                        ("KRAMLI_URL", base_url.as_str()),
                        ("KRAMLI_API_KEY", "kramli_test"),
                    ],
                    || async {
                        let listed = handle_tool_call(&json!({
                            "name": "list_items",
                            "arguments": {"list_id": 7}
                        }))
                        .await
                        .expect("list_items tool should succeed");
                        assert_eq!(listed["structuredContent"]["data"][0]["id"], 1);
                    },
                )
                .await;
                let requests = requests.await.expect("list_items server should finish");
                assert!(requests[0].starts_with("GET /api/lists/7/items"));
                base_url
            };

            let run_tool = |responses: Vec<String>, payload: Value, assert_fn: fn(&Value)| {
                async move {
                    let (api, requests) = api_with_responses(responses).await;
                    let base_url = api.base_url_for_tests().to_string();
                    with_env_vars_async(
                        &[
                            ("KRAMLI_URL", base_url.as_str()),
                            ("KRAMLI_API_KEY", "kramli_test"),
                        ],
                        || async {
                            let result = handle_tool_call(&payload)
                                .await
                                .expect("tool call should succeed");
                            assert_fn(&result);
                        },
                    )
                    .await;
                    requests.await.expect("mock server should finish")
                }
            };

            run_tool(
                vec![
                    json!({"id": 7, "name": "Tasks", "list_type": "tasks"}).to_string(),
                    json!({"id": 9, "text": "Created"}).to_string(),
                ],
                json!({
                    "name": "create_item",
                    "arguments": {"list_id": 7, "text": "Created"}
                }),
                |result| assert_eq!(result["structuredContent"]["data"]["id"], 9),
            )
            .await;

            run_tool(
                vec![json!({"id": 9, "text": "Updated"}).to_string()],
                json!({
                    "name": "update_item",
                    "arguments": {"id": 9, "text": "Updated"}
                }),
                |result| assert_eq!(result["structuredContent"]["data"]["text"], "Updated"),
            )
            .await;

            run_tool(
                vec![json!({"id": 9, "is_done": true}).to_string()],
                json!({"name": "toggle_item_done", "arguments": {"id": 9}}),
                |result| assert_eq!(result["structuredContent"]["data"]["is_done"].as_bool(), Some(true)),
            )
            .await;

            run_tool(
                vec![json!({"ok": true}).to_string()],
                json!({"name": "delete_item", "arguments": {"id": 9}}),
                |result| assert_eq!(result["structuredContent"]["data"]["ok"].as_bool(), Some(true)),
            )
            .await;

            run_tool(
                vec![
                    json!({"id": 9, "text": "Item", "notes": "one<br>two"}).to_string(),
                    json!([]).to_string(),
                ],
                json!({"name": "get_item", "arguments": {"id": 9}}),
                |result| {
                    assert_eq!(result["structuredContent"]["data"]["id"], 9);
                    assert_eq!(result["structuredContent"]["data"]["notes"], "one\ntwo");
                },
            )
            .await;

            run_tool(
                vec![json!({"items": [{"id": 9, "text": "Item"}]}).to_string()],
                json!({"name": "search", "arguments": {"query": "Item"}}),
                |result| {
                    assert!(result["structuredContent"]["data"]["items"].is_array());
                },
            )
            .await;

            run_tool(
                vec![json!([{"id": 2, "detail": {"text": "Changed"}}]).to_string()],
                json!({"name": "activity", "arguments": {"list_id": 7, "limit": 5}}),
                |result| assert!(result["structuredContent"]["data"].is_array()),
            )
            .await;

            let (api, requests) = api_with_responses(vec![
                json!({
                    "list_id": 7,
                    "list_name": "Shared",
                    "already_member": false,
                    "invite_url": "https://kram.li/i/InviteToken_1"
                })
                .to_string(),
                json!({"ok": true, "list_id": 7}).to_string(),
            ])
            .await;
            with_env_vars_async(
                &[
                    ("KRAMLI_URL", api.base_url_for_tests()),
                    ("KRAMLI_API_KEY", "kramli_test"),
                ],
                || async {
                    let accepted = handle_tool_call(&json!({
                        "name": "accept_invite",
                        "arguments": {"token": "InviteToken_1", "confirmed": true}
                    }))
                    .await
                    .expect("accept_invite tool should succeed");
                    assert_eq!(accepted["structuredContent"]["data"]["ok"].as_bool(), Some(true));
                },
            )
            .await;
            let requests = requests.await.expect("accept invite server should finish");
            assert!(requests
                .iter()
                .any(|request| request.contains("POST /api/invite-links/InviteToken_1/accept")));

            let _ = base_url;
        })
        .await;
        result.expect("handle_tool_call routing test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn api_with_responses_skips_registration_gate_for_empty_response_list() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let (_api, requests) = api_with_responses(vec![]).await;
            let captured = requests.await.expect("empty-response server should finish");
            assert!(captured.is_empty());
        })
        .await;
        result.expect("mcp empty-response registration gate test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn api_with_responses_waits_for_mock_server_registration() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let (api, requests) =
                api_with_responses(vec![json!({"ready": true}).to_string()]).await;
            tokio::task::yield_now().await;
            api.get::<Value>("/registration-check")
                .await
                .expect("mock server should respond after registration gate");
            let captured = requests.await.expect("mock server should finish");
            assert_eq!(
                captured[0].lines().next().unwrap_or_default(),
                "GET /api/registration-check HTTP/1.1"
            );
        })
        .await;
        result.expect("mcp mock server registration gate test should finish within 20s");
    }

    #[kramli_test_macros::test]
    fn base64_encoder_matches_rfc_4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(super::base64_encode(input.as_bytes()), expected);
        }
        assert_eq!(super::base64_encode(&[0xff, 0xfe, 0xfd, 0x00]), "//79AA==");
    }

    #[kramli_test_macros::test]
    fn new_tools_and_filters_are_advertised_with_required_arguments() {
        let required = |name: &str| -> Vec<String> {
            tools()
                .into_iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("tool {name} must be listed"))["inputSchema"]["required"]
                .as_array()
                .expect("required list")
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        };
        assert_eq!(required("list_item_comments"), ["id"]);
        assert_eq!(required("add_item_comment"), ["id", "text"]);
        assert_eq!(required("invite_member"), ["list_id", "email"]);
        assert_eq!(required("list_item_attachments"), ["id"]);
        assert_eq!(required("get_item_attachment"), ["id", "attachment_id"]);
        let list_items = schedule_properties_for_tool("list_items");
        for key in [
            "tag",
            "untagged",
            "parent_item_id",
            "top_level",
            "assignee",
            "priority",
        ] {
            assert!(list_items.contains_key(key), "list_items lacks {key}");
        }
        for tool in ["create_item", "update_item"] {
            let properties = schedule_properties_for_tool(tool);
            assert!(
                properties.contains_key("assigned_to"),
                "{tool} lacks assigned_to"
            );
            let allowed = properties["priority"]["enum"]
                .as_array()
                .expect("priority enum");
            assert!(allowed.contains(&json!("high")), "{tool} lacks high");
            assert!(!allowed.contains(&json!("max")), "{tool} offers max");
        }
        let update_priorities =
            schedule_properties_for_tool("update_item")["priority"]["enum"].clone();
        assert!(update_priorities
            .as_array()
            .expect("enum")
            .contains(&json!("none")));
        assert!(schedule_properties_for_tool("update_item").contains_key("parent_item_id"));
    }

    #[kramli_test_macros::tokio_test]
    async fn invalid_priority_is_rejected_before_any_request() {
        let closed = ApiClient::for_tests("http://127.0.0.1:9");
        let args = json!({"id": 5, "priority": "urgent"});
        let error = update_item(&closed, args.as_object().expect("object"))
            .await
            .expect_err("update_item must reject unknown priorities");
        assert!(error.contains("urgent"), "{error}");
        let (api, requests) =
            api_with_responses(vec![json!({"id": 7, "name": "Groceries"}).to_string()]).await;
        let args = json!({"list_id": 7, "text": "Milk", "priority": "urgent"});
        let error = create_item(&api, args.as_object().expect("object"))
            .await
            .expect_err("create_item must reject unknown priorities");
        assert!(error.contains("urgent"), "{error}");
        assert_eq!(requests.await.expect("server should finish").len(), 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn comment_and_invite_tools_call_the_expected_endpoints() {
        let (api, requests) = api_with_responses(vec![
            json!([{"id": 1, "text": "first"}]).to_string(),
            json!({"comment": {"id": 2, "text": "second"}}).to_string(),
            json!({"ok": true}).to_string(),
        ])
        .await;
        let object = |value: Value| value.as_object().expect("object").clone();
        let listed = super::list_item_comments(&api, &object(json!({"id": 5})))
            .await
            .expect("comments list");
        assert_eq!(listed[0]["text"], "first");
        super::add_item_comment(&api, &object(json!({"id": 5, "text": "second"})))
            .await
            .expect("comment add");
        super::invite_member(
            &api,
            &object(json!({"list_id": 7, "email": "new@example.test", "role": "viewer"})),
        )
        .await
        .expect("invite");
        let requests = requests.await.expect("server should finish");
        assert!(
            requests[0].starts_with("GET /api/items/5/comments "),
            "{}",
            requests[0]
        );
        assert!(
            requests[1].starts_with("POST /api/items/5/comments "),
            "{}",
            requests[1]
        );
        assert!(
            requests[1].contains(r#""text":"second""#),
            "{}",
            requests[1]
        );
        assert!(
            requests[2].starts_with("POST /api/lists/7/invite "),
            "{}",
            requests[2]
        );
        assert!(
            requests[2].contains(r#""role":"viewer""#),
            "{}",
            requests[2]
        );
        assert!(
            requests[2].contains(r#""email":"new@example.test""#),
            "{}",
            requests[2]
        );

        let closed = ApiClient::for_tests("http://127.0.0.1:9");
        let error = super::invite_member(
            &closed,
            &object(json!({"list_id": 7, "email": "a@example.test", "role": "owner"})),
        )
        .await
        .expect_err("owner invites must be refused locally");
        assert!(error.contains("role"), "{error}");
    }

    #[kramli_test_macros::tokio_test]
    async fn attachment_tools_return_image_blocks_and_guard_sensitive_files() {
        let item = |sensitive: bool| {
            json!({
                "id": 20, "list_id": 7, "text": "Receipt",
                "attachments": [
                    {"id": 1, "filename": "a.png", "mime_type": "image/png",
                     "url": "/lists/uploads/a.png", "file_size": 4, "sensitive": sensitive},
                    {"id": 2, "filename": "b.pdf", "mime_type": "application/pdf",
                     "url": "/lists/uploads/b.pdf", "file_size": 4}
                ]
            })
            .to_string()
        };
        let object = |value: Value| value.as_object().expect("object").clone();

        let (api, requests) = api_with_responses(vec![item(false)]).await;
        let listed = super::list_item_attachments(&api, &object(json!({"id": 20})))
            .await
            .expect("attachments list");
        assert_eq!(listed.as_array().map(Vec::len), Some(2));
        requests.await.expect("server should finish");

        let (api, requests) =
            api_with_responses(vec![item(false), "\u{1}\u{2}\u{3}".to_string()]).await;
        let fetched =
            super::get_item_attachment(&api, &object(json!({"id": 20, "attachment_id": 1})))
                .await
                .expect("image attachment");
        assert_eq!(fetched["isError"].as_bool(), Some(false));
        assert_eq!(fetched["content"][0]["type"], "text");
        assert_eq!(fetched["content"][1]["type"], "image");
        assert_eq!(fetched["content"][1]["mimeType"], "image/png");
        assert_eq!(fetched["content"][1]["data"], "AQID");
        let requests = requests.await.expect("server should finish");
        assert!(
            requests[1].starts_with("GET /lists/uploads/a.png "),
            "{}",
            requests[1]
        );

        let (api, requests) = api_with_responses(vec![item(false)]).await;
        let pdf = super::get_item_attachment(&api, &object(json!({"id": 20, "attachment_id": 2})))
            .await
            .expect("non-image attachment returns metadata only");
        assert_eq!(pdf["content"].as_array().map(Vec::len), Some(1));
        requests.await.expect("server should finish");

        let (api, requests) = api_with_responses(vec![item(true)]).await;
        let blocked =
            super::get_item_attachment(&api, &object(json!({"id": 20, "attachment_id": 1})))
                .await
                .expect_err("sensitive attachments need an explicit opt-in");
        assert!(blocked.contains("include_sensitive"), "{blocked}");
        assert_eq!(requests.await.expect("server should finish").len(), 1);

        let (api, requests) =
            api_with_responses(vec![item(true), "\u{1}\u{2}\u{3}".to_string()]).await;
        let allowed = super::get_item_attachment(
            &api,
            &object(json!({"id": 20, "attachment_id": 1, "include_sensitive": true})),
        )
        .await
        .expect("opt-in returns sensitive attachment");
        assert_eq!(allowed["content"][1]["type"], "image");
        requests.await.expect("server should finish");

        let (api, requests) = api_with_responses(vec![item(false)]).await;
        let missing =
            super::get_item_attachment(&api, &object(json!({"id": 20, "attachment_id": 99})))
                .await
                .expect_err("unknown attachment id");
        assert!(missing.contains("99"), "{missing}");
        requests.await.expect("server should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn assigned_to_and_assignee_accept_names_and_resolve_against_members() {
        let members = json!([
            {"user_id": 4, "display_name": "Ada", "kramli_id": "ada"}
        ])
        .to_string();
        let (api, requests) = api_with_responses(vec![
            members.clone(),
            json!([
                {"id": 1, "text": "Mine", "assigned_to": [4]},
                {"id": 2, "text": "Other", "assigned_to": [9]}
            ])
            .to_string(),
        ])
        .await;
        let args = json!({"list_id": 7, "assignee": "@ada"});
        let listed = list_items(&api, args.as_object().expect("object"))
            .await
            .expect("filtered list");
        assert_eq!(listed.as_array().map(Vec::len), Some(1));
        assert_eq!(listed[0]["id"], 1);
        let requests = requests.await.expect("server should finish");
        assert!(
            requests[0].starts_with("GET /api/lists/7/members "),
            "{}",
            requests[0]
        );

        let (api, requests) = api_with_responses(vec![members]).await;
        let args = json!({"list_id": 7, "assignee": "ghost"});
        let error = list_items(&api, args.as_object().expect("object"))
            .await
            .expect_err("unknown assignee must fail, not return everything");
        assert!(error.contains("ghost"), "{error}");
        requests.await.expect("server should finish");
    }

    #[kramli_test_macros::test]
    fn required_invite_link_rejects_tokens_that_do_not_form_an_invite_url() {
        let mut args = serde_json::Map::new();
        args.insert("token".to_string(), serde_json::json!("bad token/x"));
        let error = super::required_invite_link(&args).expect_err("invalid token must fail");
        assert_eq!(error, super::tr("cli-invite-link-invalid"));
    }

    #[kramli_test_macros::test]
    fn optional_i64_rejects_non_integer_numbers() {
        let mut args = serde_json::Map::new();
        args.insert("limit".to_string(), serde_json::json!(1.5));
        let error = super::optional_i64(&args, "limit").expect_err("float must be rejected");
        assert!(error.contains("limit"));
    }

    #[kramli_test_macros::tokio_test]
    async fn lifecycle_tools_use_server_routes_payloads_and_confirmation() {
        let (api, requests) = api_with_responses(vec![
            json!({"ok": true, "undo_token": "restore-list"}).to_string(),
            json!([{"id": 3, "name": "Home"}]).to_string(),
            json!({"id": 4, "name": "Nested", "parent_folder_id": 3}).to_string(),
            json!({"id": 4, "name": "Top", "parent_folder_id": null}).to_string(),
            json!({"ok": true}).to_string(),
            json!([{"user_id": 9, "role": "editor"}]).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true, "role": "reader"}).to_string(),
            json!({"ok": true, "action": "item_deleted"}).to_string(),
            json!({"ok": true, "action": "item_created"}).to_string(),
            json!({"ok": true, "item": {"id": 5, "comments": []}}).to_string(),
        ])
        .await;
        let object = |value: Value| value.as_object().expect("object").clone();
        for arguments in [json!({"id": 7}), json!({"id": 7, "confirmed": false})] {
            assert!(super::delete_list(&api, &object(arguments)).await.is_err());
        }
        assert_eq!(
            super::delete_list(&api, &object(json!({"id": 7, "confirmed": true})))
                .await
                .expect("confirmed delete")["undo_token"],
            "restore-list"
        );
        assert_eq!(super::list_folders(&api).await.unwrap()[0]["id"], 3);
        super::create_folder(
            &api,
            &object(json!({"name": "Nested", "icon": "folder", "parent_folder_id": 3})),
        )
        .await
        .expect("create folder");
        super::update_folder(&api, &object(json!({"id": 4, "parent_folder_id": null})))
            .await
            .expect("clear parent");
        super::delete_folder(&api, &object(json!({"id": 4})))
            .await
            .expect("delete folder");
        super::list_members(&api, &object(json!({"list_id": 7})))
            .await
            .expect("list members");
        super::remove_member(&api, &object(json!({"list_id": 7, "user_id": 9})))
            .await
            .expect("remove member");
        super::update_member_role(
            &api,
            &object(json!({"list_id": 7, "user_id": 9, "role": "viewer"})),
        )
        .await
        .expect("viewer role");
        super::undo_list(&api, &object(json!({"list_id": 7})))
            .await
            .expect("undo");
        super::redo_list(&api, &object(json!({"list_id": 7})))
            .await
            .expect("redo");
        assert_eq!(
            super::delete_item_comment(&api, &object(json!({"id": 5, "comment_id": 2})))
                .await
                .expect("comment delete")["item"]["id"],
            5
        );
        let requests = requests.await.expect("server should finish");
        let first_lines = requests
            .iter()
            .map(|request| request.lines().next().unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(
            first_lines,
            vec![
                "DELETE /api/lists/7 HTTP/1.1",
                "GET /api/folders HTTP/1.1",
                "POST /api/folders HTTP/1.1",
                "PUT /api/folders/4 HTTP/1.1",
                "DELETE /api/folders/4 HTTP/1.1",
                "GET /api/lists/7/members HTTP/1.1",
                "DELETE /api/lists/7/members/9 HTTP/1.1",
                "PATCH /api/lists/7/members/9 HTTP/1.1",
                "POST /api/lists/7/undo HTTP/1.1",
                "POST /api/lists/7/redo HTTP/1.1",
                "DELETE /api/items/5/comments/2 HTTP/1.1",
            ]
        );
        assert!(
            requests[2].contains(r#""parent_folder_id":3"#),
            "{}",
            requests[2]
        );
        assert!(
            requests[3].contains(r#""parent_folder_id":null"#),
            "{}",
            requests[3]
        );
        assert!(
            requests[7].contains(r#""role":"reader""#),
            "{}",
            requests[7]
        );

        let api = ApiClient::for_tests("http://127.0.0.1:9");
        assert!(super::update_folder(&api, &object(json!({"id": 4})))
            .await
            .is_err());
        assert!(super::update_member_role(
            &api,
            &object(json!({"list_id": 7, "user_id": 9, "role": "moderator"})),
        )
        .await
        .is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn lifecycle_dispatch_and_delete_confirmation_reject_invalid_input_before_http() {
        let (api, requests) = api_with_responses(vec![
            json!({"ok": true, "action": "item_deleted"}).to_string(),
            json!({"ok": true}).to_string(),
        ])
        .await;
        let base_url = api.base_url_for_tests().to_string();
        let results = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                let rejected = handle_tool_call(&json!({
                    "name": "delete_list",
                    "arguments": {"id": 7, "confirmed": false, "unexpected": true}
                }))
                .await
                .expect("invalid args return a tool error");
                let missing_confirmation = handle_tool_call(&json!({
                    "name": "delete_list", "arguments": {"id": 7}
                }))
                .await
                .expect("confirmation guard returns a tool error");
                let undone = handle_tool_call(&json!({
                    "name": "undo_list", "arguments": {"list_id": 7}
                }))
                .await
                .expect("undo dispatch");
                let deleted = handle_tool_call(&json!({
                    "name": "delete_list", "arguments": {"id": 7, "confirmed": true}
                }))
                .await
                .expect("confirmed delete dispatch");
                vec![rejected, missing_confirmation, undone, deleted]
            },
        )
        .await;
        assert_eq!(results[0]["isError"].as_bool(), Some(true));
        assert!(results[0]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("unexpected")));
        assert!(results[1]["isError"].as_bool().unwrap_or(false));
        assert_eq!(
            results[2]["structuredContent"]["data"]["action"],
            "item_deleted"
        );
        assert_eq!(
            results[3]["structuredContent"]["data"]["ok"].as_bool(),
            Some(true)
        );
        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 2);
        assert!(requests[0].starts_with("POST /api/lists/7/undo "));
        assert!(requests[1].starts_with("DELETE /api/lists/7 "));
        for name in [
            "delete_item_comment",
            "list_folders",
            "create_folder",
            "update_folder",
            "delete_folder",
            "list_members",
            "remove_member",
            "update_member_role",
            "delete_list",
            "undo_list",
            "redo_list",
        ] {
            assert_eq!(mcp_tool_trace_name(name), name);
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn list_items_rejects_filter_conflicts_and_enforces_limit_semantics() {
        let api = ApiClient::for_tests("http://127.0.0.1:9");
        for arguments in [
            json!({"list_id": 7, "open": true, "completed": true}),
            json!({"list_id": 7, "newest": true, "oldest": true}),
            json!({"list_id": 7, "tag": "home", "untagged": true}),
            json!({"list_id": 7, "parent_item_id": 9, "top_level": true}),
            json!({"list_id": 7, "limit": -1}),
        ] {
            let error = list_items(&api, arguments.as_object().expect("object"))
                .await
                .expect_err("conflicting or negative filters must fail without HTTP");
            assert!(!error.is_empty());
        }
        let zero = list_items(
            &api,
            json!({"list_id": 7, "limit": 0})
                .as_object()
                .expect("object"),
        )
        .await
        .expect("zero limit does not need to fetch items");
        assert_eq!(zero, json!([]));

        let items = json!([
            {"id": 1, "list_id": 7, "text": "First"},
            {"id": 2, "list_id": 7, "text": "Second"}
        ]);
        let (api, requests) = api_with_responses(vec![items.to_string(), items.to_string()]).await;
        for limit in [Value::Null, Value::from(1)] {
            let args = json!({"list_id": 7, "limit": limit});
            let result = list_items(&api, args.as_object().expect("object"))
                .await
                .expect("null and positive limits are valid");
            assert_eq!(
                result.as_array().map(Vec::len),
                Some(if args["limit"].is_null() { 2 } else { 1 })
            );
        }
        assert_eq!(requests.await.expect("server should finish").len(), 2);
    }

    #[kramli_test_macros::test]
    fn all_tool_schemas_have_complete_behavior_annotations_and_lifecycle_arguments() {
        let tools = tools();
        assert!(tools.len() >= 31);
        for tool in &tools {
            let name = tool["name"].as_str().expect("tool name");
            let annotations = &tool["annotations"];
            for key in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(annotations[key].is_boolean(), "{name} lacks {key}");
            }
            assert_eq!(annotations["openWorldHint"].as_bool(), Some(true), "{name}");
            if name.starts_with("list_")
                || name.starts_with("get_")
                || matches!(
                    name,
                    "search"
                        | "activity"
                        | "inspect_invite"
                        | "calendar_range"
                        | "calendar_sources"
                        | "suggest_focus_tasks"
                )
            {
                assert_eq!(annotations["readOnlyHint"].as_bool(), Some(true), "{name}");
                assert_eq!(
                    annotations["idempotentHint"].as_bool(),
                    Some(true),
                    "{name}"
                );
            } else {
                assert_eq!(annotations["readOnlyHint"].as_bool(), Some(false), "{name}");
            }
            if name.starts_with("delete_")
                || matches!(
                    name,
                    "remove_member"
                        | "undo_list"
                        | "redo_list"
                        | "toggle_item_done"
                        | "discard_focus_recording"
                )
            {
                assert_eq!(
                    annotations["destructiveHint"].as_bool(),
                    Some(true),
                    "{name}"
                );
            } else {
                assert_eq!(
                    annotations["destructiveHint"].as_bool(),
                    Some(false),
                    "{name}"
                );
            }
        }
        for (name, expected) in [
            ("delete_item_comment", vec!["id", "comment_id"]),
            ("delete_list", vec!["id", "confirmed"]),
            ("create_folder", vec!["name"]),
            ("update_folder", vec!["id"]),
            ("remove_member", vec!["list_id", "user_id"]),
            ("update_member_role", vec!["list_id", "user_id", "role"]),
            ("undo_list", vec!["list_id"]),
            ("redo_list", vec!["list_id"]),
        ] {
            let tool = tools
                .iter()
                .find(|tool| tool["name"] == name)
                .expect("tool");
            let required = tool["inputSchema"]["required"]
                .as_array()
                .expect("required")
                .iter()
                .map(|value| value.as_str().expect("required name"))
                .collect::<Vec<_>>();
            assert_eq!(required, expected, "{name}");
        }
    }

    #[kramli_test_macros::test]
    fn structured_results_preserve_wrapped_activity_metadata_and_extract_its_text() {
        let activity = json!({
            "data": [{"id": 9, "detail": {"text": "https://kramli.de/privacy"}}],
            "page_info": {"next_cursor": 9, "truncated": true}
        });
        let result = super::tool_result_with_previews(activity.clone(), Vec::new(), false);
        assert_eq!(result["structuredContent"]["data"], activity);
        assert_eq!(super::tool_user_texts("activity", &activity).len(), 1);
        let single_collection = json!({"activity": [{"detail": {"text": "Changed"}}]});
        assert_eq!(
            super::tool_user_texts("activity", &single_collection).len(),
            1
        );
    }

    #[kramli_test_macros::test]
    fn io_error_helpers_name_the_failing_step() {
        let make = || std::io::Error::other("pipe closed");
        assert!(super::read_message_error(make()).contains("pipe closed"));
        assert!(super::write_response_error(make()).contains("pipe closed"));
        assert!(super::flush_response_error(make()).contains("pipe closed"));
    }

    struct BrokenWriter {
        writes_before_failure: usize,
        fail_flush: bool,
    }

    impl tokio::io::AsyncWrite for BrokenWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self.writes_before_failure == 0 {
                return std::task::Poll::Ready(Err(std::io::Error::other("write failed")));
            }
            self.writes_before_failure -= 1;
            std::task::Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if self.fail_flush {
                return std::task::Poll::Ready(Err(std::io::Error::other("flush failed")));
            }
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn write_message_reports_write_and_flush_failures_for_both_framings() {
        let message = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {}});
        for framing in [
            super::MessageFraming::JsonLine,
            super::MessageFraming::ContentLength,
        ] {
            for writes_before_failure in 0..2 {
                let mut writer = BrokenWriter {
                    writes_before_failure,
                    fail_flush: false,
                };
                let error = super::write_message(&mut writer, &message, framing)
                    .await
                    .expect_err("write must fail");
                assert!(error.contains("write failed"), "{error}");
            }
            let mut writer = BrokenWriter {
                writes_before_failure: 2,
                fail_flush: true,
            };
            let error = super::write_message(&mut writer, &message, framing)
                .await
                .expect_err("flush must fail");
            assert!(error.contains("flush failed"), "{error}");

            let mut healthy = BrokenWriter {
                writes_before_failure: 2,
                fail_flush: false,
            };
            super::write_message(&mut healthy, &message, framing)
                .await
                .expect("healthy writer must succeed");
            tokio::io::AsyncWriteExt::shutdown(&mut healthy)
                .await
                .expect("shutdown must succeed");
        }
    }

    struct BrokenReader;

    impl tokio::io::AsyncRead for BrokenReader {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Err(std::io::Error::other("read failed")))
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn read_message_reports_reader_failures() {
        let mut buffer = Vec::new();
        let error = super::read_message(&mut BrokenReader, &mut buffer)
            .await
            .err()
            .expect("reader failure must surface");
        assert!(error.contains("read failed"), "{error}");
    }

    #[kramli_test_macros::tokio_test]
    async fn comment_invite_and_attachment_tools_run_through_the_tool_call_entrypoint() {
        let attachment_item = json!({
            "id": 20, "list_id": 7, "text": "Receipt",
            "attachments": [
                {"id": 2, "filename": "b.pdf", "mime_type": "application/pdf",
                 "url": "/lists/uploads/b.pdf", "file_size": 4}
            ]
        })
        .to_string();
        let (api, requests) = api_with_responses(vec![
            json!([{"id": 1, "text": "First comment"}]).to_string(),
            json!({"id": 2, "text": "Second comment"}).to_string(),
            json!({"ok": true}).to_string(),
            attachment_item.clone(),
            attachment_item,
        ])
        .await;
        let base_url = api.base_url_for_tests().to_string();
        let calls = [
            ("list_item_comments", json!({"id": 20})),
            (
                "add_item_comment",
                json!({"id": 20, "text": "Second comment"}),
            ),
            (
                "invite_member",
                json!({"list_id": 7, "email": "a@example.test", "role": "viewer"}),
            ),
            ("list_item_attachments", json!({"id": 20})),
            ("get_item_attachment", json!({"id": 20, "attachment_id": 2})),
        ];
        let results = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                let mut results = Vec::new();
                for (name, arguments) in calls {
                    results.push(
                        handle_tool_call(&json!({"name": name, "arguments": arguments}))
                            .await
                            .expect("tool call should return a result"),
                    );
                }
                results
            },
        )
        .await;
        assert_eq!(results.len(), 5);
        assert_eq!(results[4]["isError"].as_bool(), Some(false));
        let requests = requests.await.expect("server should finish");
        assert!(requests[0].starts_with("GET /api/items/20/comments "));
        assert!(requests[1].starts_with("POST /api/items/20/comments "));
        assert!(requests[2].starts_with("POST /api/lists/7/invite "));
    }

    #[kramli_test_macros::tokio_test]
    async fn get_item_attachment_tool_call_reports_errors_as_tool_text() {
        let (api, requests) = api_with_responses(vec![json!({
            "id": 20, "list_id": 7, "text": "Receipt", "attachments": []
        })
        .to_string()])
        .await;
        let base_url = api.base_url_for_tests().to_string();
        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                handle_tool_call(&json!({
                    "name": "get_item_attachment",
                    "arguments": {"id": 20, "attachment_id": 99}
                }))
                .await
                .expect("attachment errors are returned as tool results")
            },
        )
        .await;
        assert_eq!(result["isError"].as_bool(), Some(true));
        requests.await.expect("server should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn item_attribute_filter_parses_priority_and_rejects_bad_references() {
        let api = ApiClient::for_tests("https://kramli.test");
        let object = |value: Value| value.as_object().expect("object").clone();
        let filter = super::item_attribute_filter(&api, 7, &object(json!({"priority": "HIGH"})))
            .await
            .expect("priority filter");
        assert_eq!(filter.priority.as_deref(), Some("high"));
        let error = super::item_attribute_filter(&api, 7, &object(json!({"priority": "urgent"})))
            .await
            .expect_err("unknown priority must fail");
        assert!(error.contains("urgent"), "{error}");

        assert!(super::user_refs(&object(json!({"assignee": true})), "assignee").is_err());
        assert!(super::user_refs(&object(json!({"assignee": ["a", false]})), "assignee").is_err());
        assert_eq!(
            super::user_refs(&object(json!({"assignee": [4, " ada "]})), "assignee"),
            Ok(Some(vec!["4".to_string(), "ada".to_string()]))
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn create_item_accepts_cleared_priority_assignees_and_parent() {
        let object = |value: Value| value.as_object().expect("object").clone();
        let (api, requests) = api_with_responses(vec![
            json!({"id": 7, "name": "Tasks", "list_type": "tasks"}).to_string(),
            json!([{"user_id": 4, "display_name": "Ada", "kramli_id": "ada"}]).to_string(),
            json!({"id": 30, "text": "Child"}).to_string(),
        ])
        .await;
        let created = super::create_item(
            &api,
            &object(json!({
                "list_id": 7,
                "text": "Child",
                "priority": "none",
                "assigned_to": "@ada",
                "parent_item_id": 3
            })),
        )
        .await
        .expect("create should succeed");
        assert_eq!(created["id"], 30);
        let requests = requests.await.expect("server should finish");
        let post = requests.last().expect("post request");
        assert!(post.starts_with("POST /api/lists/7/items "), "{post}");
        assert!(post.contains("\"parent_item_id\":3"), "{post}");
        assert!(post.contains("\"assigned_to\":[4]"), "{post}");
        assert!(!post.contains("priority"), "{post}");
    }

    #[kramli_test_macros::tokio_test]
    async fn update_item_body_sets_or_clears_the_parent_item() {
        let api = ApiClient::for_tests("https://kramli.test");
        let object = |value: Value| value.as_object().expect("object").clone();
        let cleared =
            super::build_update_item_body(&api, 5, &object(json!({"parent_item_id": null})))
                .await
                .expect("null parent clears");
        assert_eq!(cleared.get("parent_item_id"), Some(&Value::Null));
        let moved = super::build_update_item_body(&api, 5, &object(json!({"parent_item_id": 9})))
            .await
            .expect("numeric parent moves");
        assert_eq!(moved.get("parent_item_id"), Some(&Value::from(9)));
        assert!(
            super::build_update_item_body(&api, 5, &object(json!({"parent_item_id": "nine"})))
                .await
                .is_err()
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn attachment_images_over_the_size_limit_are_not_inlined() {
        let object = |value: Value| value.as_object().expect("object").clone();
        let item = |size: usize| {
            json!({
                "id": 20, "list_id": 7, "text": "Photo",
                "attachments": [
                    {"id": 1, "filename": "a.png", "mime_type": "image/png",
                     "url": "/lists/uploads/a.png", "file_size": size}
                ]
            })
            .to_string()
        };

        let (api, requests) =
            api_with_responses(vec![item(super::MCP_ATTACHMENT_IMAGE_LIMIT + 1)]).await;
        let declared =
            super::get_item_attachment(&api, &object(json!({"id": 20, "attachment_id": 1})))
                .await
                .expect("oversized declared size returns metadata only");
        assert_eq!(declared["content"].as_array().map(Vec::len), Some(1));
        requests.await.expect("server should finish");

        let oversized_body = "x".repeat(super::MCP_ATTACHMENT_IMAGE_LIMIT + 1);
        let (api, requests) = api_with_responses(vec![item(4), oversized_body]).await;
        let actual =
            super::get_item_attachment(&api, &object(json!({"id": 20, "attachment_id": 1})))
                .await
                .expect("oversized body returns metadata only");
        assert_eq!(actual["content"].as_array().map(Vec::len), Some(1));
        requests.await.expect("server should finish");
    }
}
