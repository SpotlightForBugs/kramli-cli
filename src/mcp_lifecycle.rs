use serde_json::{json, Map, Value};

use crate::i18n::tr_args;

pub(super) fn insert_optional_i64(
    args: &Map<String, Value>,
    body: &mut Map<String, Value>,
    name: &str,
) -> Result<(), String> {
    if !args.contains_key(name) {
        return Ok(());
    }
    let value = super::optional_i64(args, name)?.map_or(Value::Null, Value::from);
    body.insert(name.to_string(), value);
    Ok(())
}

/// MCP clients are not required to validate `inputSchema` before calling a
/// tool. Reject unexpected top-level properties here as well so a caller can
/// never bypass the advertised contract (notably deletion confirmation).
pub(super) fn validate_tool_arguments(name: &str, args: &Map<String, Value>) -> Result<(), String> {
    let Some(schema) = super::tools()
        .into_iter()
        .find(|tool| tool["name"] == name)
        .and_then(|tool| tool["inputSchema"].as_object().cloned())
    else {
        // Unknown tools retain the dispatch layer's normal unknown-tool error.
        return Ok(());
    };
    let properties = schema["properties"].as_object();
    if let Some(unexpected) = args
        .keys()
        .find(|key| properties.is_none_or(|properties| !properties.contains_key(*key)))
    {
        return Err(tr_args(
            "mcp-argument-invalid",
            &[("name", unexpected.clone())],
        ));
    }
    Ok(())
}

pub(super) fn apply_tool_annotations(tools: &mut [Value]) {
    for tool in tools {
        let name = tool["name"].as_str().unwrap_or_default();
        let (read_only, destructive, idempotent) = match name {
            "list_lists"
            | "list_items"
            | "list_folders"
            | "list_members"
            | "get_list"
            | "get_item"
            | "search"
            | "activity"
            | "list_item_comments"
            | "list_item_attachments"
            | "get_item_attachment"
            | "inspect_invite"
            | "calendar_range"
            | "calendar_sources"
            | "list_calendar_feeds" => (true, false, true),
            "create_list"
            | "create_item"
            | "create_folder"
            | "add_item_comment"
            | "create_calendar_feed" => (false, false, false),
            "update_list"
            | "update_item"
            | "update_folder"
            | "update_member_role"
            | "update_calendar_feed"
            | "update_item_schedule" => (false, false, true),
            "delete_list"
            | "delete_item"
            | "delete_folder"
            | "delete_item_comment"
            | "delete_calendar_feed"
            | "remove_member" => (false, true, true),
            "undo_list" | "redo_list" | "toggle_item_done" => (false, true, false),
            "invite_member" | "accept_invite" => (false, false, true),
            "upload_item_attachment" => (false, false, false),
            _ => (false, false, false),
        };
        tool["annotations"] = json!({
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "idempotentHint": idempotent,
            "openWorldHint": true,
        });
    }
}
