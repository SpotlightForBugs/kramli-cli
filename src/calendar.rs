use std::io::IsTerminal;

#[cfg(test)]
use clap::Parser;
use clap::Subcommand;
use colored::Colorize;
use dialoguer::Confirm;
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::api::ApiClient;
use crate::config::Config;
use crate::i18n::{tr, tr_args};
use crate::schedule_text::{is_iso_calendar_date, resolve_calendar_day, ResolvedDay};

#[derive(Clone, Debug, Subcommand)]
/// Unified calendar reads, feed management and item scheduling.
pub(crate) enum CalendarCmd {
    /// Show events in an inclusive date range
    Range {
        /// First date (ISO YYYY-MM-DD, today, yesterday or tomorrow)
        #[arg(long, required_unless_present = "start", conflicts_with = "start")]
        from: Option<String>,
        /// Last date (ISO YYYY-MM-DD, today, yesterday or tomorrow)
        #[arg(long, required_unless_present = "end", conflicts_with = "end")]
        to: Option<String>,
        /// Alias for --from
        #[arg(long)]
        start: Option<String>,
        /// Alias for --to
        #[arg(long)]
        end: Option<String>,
        /// Limit results to these positive list IDs (comma-separated)
        #[arg(long, value_delimiter = ',', value_parser = positive_id)]
        list_ids: Option<Vec<i64>>,
        /// Include completed items (optionally true or false)
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        include_done: Option<bool>,
        /// Include external calendar feeds (optionally true or false)
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        include_feeds: Option<bool>,
    },
    /// Show list, focus and external calendar sources
    Sources,
    /// Manage external calendar feeds
    Feeds {
        #[command(subcommand)]
        action: CalendarFeedCmd,
    },
    /// Update an item's due or planned date and time
    Schedule {
        /// Item ID
        #[arg(value_parser = positive_id)]
        item_id: i64,
        /// Due date (ISO YYYY-MM-DD; empty clears it)
        #[arg(long, conflicts_with = "due_date")]
        due: Option<String>,
        /// Alias for --due
        #[arg(long, conflicts_with = "due")]
        due_date: Option<String>,
        /// Planned date (ISO YYYY-MM-DD; empty clears it)
        #[arg(long, conflicts_with = "planned_date")]
        planned: Option<String>,
        /// Alias for --planned
        #[arg(long, conflicts_with = "planned")]
        planned_date: Option<String>,
        /// Due time (HH:MM; empty clears it)
        #[arg(long)]
        due_time: Option<String>,
        /// Planned time (HH:MM; empty clears it)
        #[arg(long)]
        planned_time: Option<String>,
        /// Current item revision for optimistic locking
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        revision: Option<i64>,
    },
}

#[derive(Clone, Debug, Subcommand)]
/// External calendar feed subcommands.
pub(crate) enum CalendarFeedCmd {
    /// List calendar feeds
    #[command(alias = "ls")]
    List,
    /// Add an HTTPS, HTTP or webcal calendar feed
    Create {
        /// Calendar feed URL
        url: String,
        /// Display name (the server supplies a default)
        #[arg(long)]
        name: Option<String>,
        /// Feed color, for example #10b981
        #[arg(short, long)]
        color: Option<String>,
    },
    /// Change a calendar feed
    Update {
        /// Feed ID
        #[arg(value_parser = positive_id)]
        id: i64,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        url: Option<String>,
        #[arg(short, long)]
        color: Option<String>,
        /// Enable or disable the feed (optionally true or false)
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        enabled: Option<bool>,
    },
    /// Delete a calendar feed after confirmation
    #[command(alias = "rm")]
    Delete {
        /// Feed ID
        #[arg(value_parser = positive_id)]
        id: i64,
        /// Confirm deletion without an interactive prompt
        #[arg(long, alias = "confirm")]
        yes: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(dead_code)]
/// A calendar request suitable for the CLI dry-run preview.
pub(crate) struct CalendarRequest {
    pub(crate) method: &'static str,
    pub(crate) path: String,
    pub(crate) body: Option<Value>,
}

#[derive(Clone, Copy)]
enum CalendarOutput {
    Range,
    Sources,
    Feeds,
    FeedCreated,
    FeedUpdated,
    FeedDeleted,
    ScheduleUpdated,
}

pub(crate) struct RangeInput {
    pub(crate) start: String,
    pub(crate) end: String,
    pub(crate) list_ids: Option<Vec<i64>>,
    pub(crate) include_done: Option<bool>,
    pub(crate) include_feeds: Option<bool>,
    pub(crate) include_overdue: bool,
}

/// Execute a calendar command using the configured Kramli API credentials.
pub(crate) async fn run_calendar(command: CalendarCmd, as_json: bool) -> Result<(), String> {
    validate_calendar_command(&command)?;
    confirm_calendar_delete(&command, as_json)?;
    let api = ApiClient::new(&Config::load())?;
    let (value, output) = execute_calendar(&api, command).await?;
    print_calendar_value(&value, output, as_json);
    Ok(())
}

/// Return the seven calendar tools for the MCP `tools/list` response.
pub(crate) fn calendar_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "calendar_range",
            "description": tr("mcp-tool-calendar-range"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": {"type": "string"},
                    "to": {"type": "string"},
                    "start": {"type": "string"},
                    "end": {"type": "string"},
                    "list_ids": {"type": "array", "items": {"type": "integer", "minimum": 1}},
                    "include_done": {"type": "boolean"},
                    "include_feeds": {"type": "boolean"}
                },
                "anyOf": [
                    {"required": ["from", "to"]},
                    {"required": ["start", "end"]},
                    {"required": ["from", "end"]},
                    {"required": ["start", "to"]}
                ],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "calendar_sources",
            "description": tr("mcp-tool-calendar-sources"),
            "inputSchema": empty_tool_schema()
        }),
        json!({
            "name": "list_calendar_feeds",
            "description": tr("mcp-tool-list-calendar-feeds"),
            "inputSchema": empty_tool_schema()
        }),
        json!({
            "name": "create_calendar_feed",
            "description": tr("mcp-tool-create-calendar-feed"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "name": {"type": "string"},
                    "color": {"type": "string"}
                },
                "required": ["url"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "update_calendar_feed",
            "description": tr("mcp-tool-update-calendar-feed"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "minimum": 1},
                    "name": {"type": "string"},
                    "url": {"type": "string"},
                    "color": {"type": "string"},
                    "enabled": {"type": "boolean"}
                },
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delete_calendar_feed",
            "description": tr("mcp-tool-delete-calendar-feed"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "minimum": 1},
                    "confirmed": {"type": "boolean"}
                },
                "required": ["id", "confirmed"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "update_item_schedule",
            "description": tr("mcp-tool-update-item-schedule"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "item_id": {"type": "integer", "minimum": 1},
                    "due_date": {"type": ["string", "null"]},
                    "due_time": {"type": ["string", "null"]},
                    "planned_date": {"type": ["string", "null"]},
                    "planned_time": {"type": ["string", "null"]},
                    "revision": {"type": "integer", "minimum": 1}
                },
                "required": ["item_id"],
                "additionalProperties": false
            }
        }),
    ]
}

fn empty_tool_schema() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

/// Dispatch a calendar MCP call, or return `None` for a non-calendar tool.
pub(crate) async fn dispatch_calendar_tool(
    api: &ApiClient,
    name: &str,
    args: &Map<String, Value>,
) -> Option<Result<Value, String>> {
    let command = match calendar_command_from_mcp(name, args) {
        Ok(Some(command)) => command,
        Ok(None) => return None,
        Err(error) => return Some(Err(error)),
    };
    Some(execute_calendar(api, command).await.map(|(value, _)| value))
}

/// Build requests without contacting the API. Natural-language dates stay
/// unresolved: dry-run previews the eventual GET, not the parser lookup.
pub(crate) fn calendar_dry_run(
    command: &CalendarCmd,
) -> Result<Option<Vec<CalendarRequest>>, String> {
    validate_calendar_command(command)?;
    Ok(match command {
        CalendarCmd::Range {
            from,
            to,
            start,
            end,
            list_ids,
            include_done,
            include_feeds,
        } => {
            let input = range_input(
                from.clone(),
                to.clone(),
                start.clone(),
                end.clone(),
                list_ids.clone(),
                *include_done,
                *include_feeds,
            )?;
            let query = range_query(&input)?;
            let borrowed: Vec<(&str, &str)> = query
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            Some(vec![CalendarRequest {
                method: "GET",
                path: crate::cli::dry_run_query_path("/api/calendar/range", &borrowed),
                body: None,
            }])
        }
        CalendarCmd::Sources => Some(vec![CalendarRequest {
            method: "GET",
            path: "/api/calendar/sources".to_string(),
            body: None,
        }]),
        CalendarCmd::Feeds {
            action: CalendarFeedCmd::List,
        } => Some(vec![CalendarRequest {
            method: "GET",
            path: "/api/calendar/feeds".to_string(),
            body: None,
        }]),
        CalendarCmd::Feeds {
            action: CalendarFeedCmd::Create { url, name, color },
        } => Some(vec![CalendarRequest {
            method: "POST",
            path: "/api/calendar/feeds".to_string(),
            body: Some(feed_create_body(url, name.clone(), color.clone())?),
        }]),
        CalendarCmd::Feeds {
            action:
                CalendarFeedCmd::Update {
                    id,
                    name,
                    url,
                    color,
                    enabled,
                },
        } => Some(vec![CalendarRequest {
            method: "PATCH",
            path: format!("/api/calendar/feeds/{}", positive_calendar_id(*id)?),
            body: Some(feed_update_body(
                name.clone(),
                url.clone(),
                color.clone(),
                *enabled,
            )?),
        }]),
        CalendarCmd::Feeds {
            action: CalendarFeedCmd::Delete { id, .. },
        } => Some(vec![CalendarRequest {
            method: "DELETE",
            path: format!("/api/calendar/feeds/{}", positive_calendar_id(*id)?),
            body: None,
        }]),
        CalendarCmd::Schedule {
            item_id,
            due,
            due_date,
            planned,
            planned_date,
            due_time,
            planned_time,
            revision,
        } => Some(vec![CalendarRequest {
            method: "PATCH",
            path: format!("/api/items/{}/schedule", positive_calendar_id(*item_id)?),
            body: Some(schedule_body(
                schedule_alias(due, due_date, "due", "due_date")?,
                due_time.clone(),
                schedule_alias(planned, planned_date, "planned", "planned_date")?,
                planned_time.clone(),
                *revision,
            )?),
        }]),
    })
}

fn calendar_command_from_mcp(
    name: &str,
    args: &Map<String, Value>,
) -> Result<Option<CalendarCmd>, String> {
    match name {
        "calendar_range" => mcp_range_command(args).map(Some),
        "calendar_sources" => Ok(Some(CalendarCmd::Sources)),
        "list_calendar_feeds" => Ok(Some(CalendarCmd::Feeds {
            action: CalendarFeedCmd::List,
        })),
        "create_calendar_feed" => mcp_create_feed_command(args).map(Some),
        "update_calendar_feed" => mcp_update_feed_command(args).map(Some),
        "delete_calendar_feed" => mcp_delete_feed_command(args).map(Some),
        "update_item_schedule" => mcp_schedule_command(args).map(Some),
        _ => Ok(None),
    }
}

fn mcp_range_command(args: &Map<String, Value>) -> Result<CalendarCmd, String> {
    Ok(CalendarCmd::Range {
        from: optional_mcp_string(args, "from")?,
        to: optional_mcp_string(args, "to")?,
        start: optional_mcp_string(args, "start")?,
        end: optional_mcp_string(args, "end")?,
        list_ids: optional_mcp_list_ids(args, "list_ids")?,
        include_done: optional_mcp_bool(args, "include_done")?,
        include_feeds: optional_mcp_bool(args, "include_feeds")?,
    })
}

fn mcp_create_feed_command(args: &Map<String, Value>) -> Result<CalendarCmd, String> {
    Ok(CalendarCmd::Feeds {
        action: CalendarFeedCmd::Create {
            url: required_mcp_string(args, "url")?,
            name: optional_mcp_string(args, "name")?,
            color: optional_mcp_string(args, "color")?,
        },
    })
}

fn mcp_update_feed_command(args: &Map<String, Value>) -> Result<CalendarCmd, String> {
    Ok(CalendarCmd::Feeds {
        action: CalendarFeedCmd::Update {
            id: positive_required_mcp_id(args, "id")?,
            name: optional_mcp_string(args, "name")?,
            url: optional_mcp_string(args, "url")?,
            color: optional_mcp_string(args, "color")?,
            enabled: optional_mcp_bool(args, "enabled")?,
        },
    })
}

fn mcp_delete_feed_command(args: &Map<String, Value>) -> Result<CalendarCmd, String> {
    let id = positive_required_mcp_id(args, "id")?;
    if optional_mcp_bool(args, "confirmed")? != Some(true) {
        return Err(tr("mcp-delete-feed-confirmation-required"));
    }
    Ok(CalendarCmd::Feeds {
        action: CalendarFeedCmd::Delete { id, yes: true },
    })
}

fn mcp_schedule_command(args: &Map<String, Value>) -> Result<CalendarCmd, String> {
    Ok(CalendarCmd::Schedule {
        item_id: positive_required_mcp_id(args, "item_id")?,
        due: None,
        due_date: optional_mcp_schedule_value(args, "due_date")?,
        planned: None,
        planned_date: optional_mcp_schedule_value(args, "planned_date")?,
        due_time: optional_mcp_schedule_value(args, "due_time")?,
        planned_time: optional_mcp_schedule_value(args, "planned_time")?,
        revision: positive_optional_mcp_id(args, "revision")?,
    })
}

fn validate_calendar_command(command: &CalendarCmd) -> Result<(), String> {
    match command {
        CalendarCmd::Range {
            from,
            to,
            start,
            end,
            list_ids,
            include_done,
            include_feeds,
        } => {
            range_query(&range_input(
                from.clone(),
                to.clone(),
                start.clone(),
                end.clone(),
                list_ids.clone(),
                *include_done,
                *include_feeds,
            )?)?;
            Ok(())
        }
        CalendarCmd::Sources => Ok(()),
        CalendarCmd::Feeds {
            action: CalendarFeedCmd::List,
        } => Ok(()),
        CalendarCmd::Feeds {
            action: CalendarFeedCmd::Create { url, name, color },
        } => feed_create_body(url, name.clone(), color.clone()).map(|_| ()),
        CalendarCmd::Feeds {
            action:
                CalendarFeedCmd::Update {
                    id,
                    name,
                    url,
                    color,
                    enabled,
                },
        } => {
            positive_calendar_id(*id)?;
            feed_update_body(name.clone(), url.clone(), color.clone(), *enabled).map(|_| ())
        }
        CalendarCmd::Feeds {
            action: CalendarFeedCmd::Delete { id, .. },
        } => positive_calendar_id(*id).map(|_| ()),
        CalendarCmd::Schedule {
            item_id,
            due,
            due_date,
            planned,
            planned_date,
            due_time,
            planned_time,
            revision,
        } => {
            positive_calendar_id(*item_id)?;
            schedule_body(
                schedule_alias(due, due_date, "due", "due_date")?,
                due_time.clone(),
                schedule_alias(planned, planned_date, "planned", "planned_date")?,
                planned_time.clone(),
                *revision,
            )
            .map(|_| ())
        }
    }
}

async fn execute_calendar(
    api: &ApiClient,
    command: CalendarCmd,
) -> Result<(Value, CalendarOutput), String> {
    match command {
        CalendarCmd::Range {
            from,
            to,
            start,
            end,
            list_ids,
            include_done,
            include_feeds,
        } => {
            execute_calendar_range(
                api,
                range_input(from, to, start, end, list_ids, include_done, include_feeds)?,
            )
            .await
        }
        CalendarCmd::Sources => {
            let value = api.get("/calendar/sources").await?;
            Ok((value, CalendarOutput::Sources))
        }
        CalendarCmd::Feeds { action } => execute_calendar_feed(api, action).await,
        CalendarCmd::Schedule {
            item_id,
            due,
            due_date,
            planned,
            planned_date,
            due_time,
            planned_time,
            revision,
        } => {
            let body = schedule_body(
                schedule_alias(&due, &due_date, "due", "due_date")?,
                due_time,
                schedule_alias(&planned, &planned_date, "planned", "planned_date")?,
                planned_time,
                revision,
            )?;
            execute_item_schedule(api, item_id, body).await
        }
    }
}

async fn execute_calendar_feed(
    api: &ApiClient,
    action: CalendarFeedCmd,
) -> Result<(Value, CalendarOutput), String> {
    match action {
        CalendarFeedCmd::List => {
            let value = api.get("/calendar/feeds").await?;
            Ok((value, CalendarOutput::Feeds))
        }
        CalendarFeedCmd::Create { url, name, color } => {
            let body = feed_create_body(&url, name, color)?;
            let value = api.post("/calendar/feeds", &body).await?;
            Ok((value, CalendarOutput::FeedCreated))
        }
        CalendarFeedCmd::Update {
            id,
            name,
            url,
            color,
            enabled,
        } => {
            let body = feed_update_body(name, url, color, enabled)?;
            let value = api
                .patch_json(
                    &format!("/calendar/feeds/{}", positive_calendar_id(id)?),
                    &body,
                )
                .await?;
            Ok((value, CalendarOutput::FeedUpdated))
        }
        CalendarFeedCmd::Delete { id, .. } => {
            let value = api
                .delete(&format!("/calendar/feeds/{}", positive_calendar_id(id)?))
                .await?;
            Ok((value, CalendarOutput::FeedDeleted))
        }
    }
}

async fn execute_calendar_range(
    api: &ApiClient,
    input: RangeInput,
) -> Result<(Value, CalendarOutput), String> {
    fetch_calendar_range(api, input)
        .await
        .map(|value| (value, CalendarOutput::Range))
}

pub(crate) async fn fetch_calendar_range(
    api: &ApiClient,
    mut input: RangeInput,
) -> Result<Value, String> {
    input.start = resolve_calendar_day(api, &input.start)
        .await?
        .date
        .ok_or_else(|| tr("calendar-range-start-required"))?;
    input.end = resolve_calendar_day(api, &input.end)
        .await?
        .date
        .ok_or_else(|| tr("calendar-range-end-required"))?;
    let query = range_query(&input)?;
    let borrowed: Vec<(&str, &str)> = query
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    api.get_query("/calendar/range", &borrowed).await
}

pub(crate) async fn update_calendar_item_schedule(
    api: &ApiClient,
    item_id: i64,
    body: Value,
) -> Result<Value, (String, Option<Value>)> {
    let mut body = body.as_object().cloned().unwrap_or_default();
    resolve_schedule_fields(api, &mut body)
        .await
        .map_err(|error| (error, None))?;
    api.patch_item_schedule(item_id, &Value::Object(body)).await
}

async fn execute_item_schedule(
    api: &ApiClient,
    item_id: i64,
    body: Value,
) -> Result<(Value, CalendarOutput), String> {
    let mut body = body.as_object().cloned().unwrap_or_default();
    resolve_schedule_fields(api, &mut body).await?;
    let body = Value::Object(body);
    let value = api
        .patch_json(
            &format!("/items/{}/schedule", positive_calendar_id(item_id)?),
            &body,
        )
        .await?;
    Ok((value, CalendarOutput::ScheduleUpdated))
}

fn range_input(
    from: Option<String>,
    to: Option<String>,
    start: Option<String>,
    end: Option<String>,
    list_ids: Option<Vec<i64>>,
    include_done: Option<bool>,
    include_feeds: Option<bool>,
) -> Result<RangeInput, String> {
    if from.is_some() && start.is_some() {
        return Err(argument_conflict("from", "start"));
    }
    if to.is_some() && end.is_some() {
        return Err(argument_conflict("to", "end"));
    }
    let start = nonempty_date(from.or(start)).ok_or_else(|| tr("calendar-range-start-required"))?;
    let end = nonempty_date(to.or(end)).ok_or_else(|| tr("calendar-range-end-required"))?;
    if let Some(ids) = &list_ids {
        for id in ids {
            positive_calendar_id(*id)?;
        }
    }
    let include_overdue = list_ids.is_none();
    Ok(RangeInput {
        start,
        end,
        list_ids,
        include_done,
        include_feeds,
        include_overdue,
    })
}

fn range_query(input: &RangeInput) -> Result<Vec<(String, String)>, String> {
    let mut query = vec![
        ("from".to_string(), input.start.clone()),
        ("to".to_string(), input.end.clone()),
    ];
    if let Some(ids) = &input.list_ids {
        let mut validated = Vec::with_capacity(ids.len());
        for id in ids {
            validated.push(positive_calendar_id(*id)?.to_string());
        }
        query.push(("list_ids".to_string(), validated.join(",")));
    }
    if let Some(include_done) = input.include_done {
        query.push(("include_done".to_string(), include_done.to_string()));
    }
    if let Some(include_feeds) = input.include_feeds {
        query.push(("include_feeds".to_string(), include_feeds.to_string()));
    }
    query.push((
        "include_overdue".to_string(),
        if input.include_overdue { "1" } else { "0" }.to_string(),
    ));
    Ok(query)
}

fn feed_create_body(
    url: &str,
    name: Option<String>,
    color: Option<String>,
) -> Result<Value, String> {
    let url = required_cli_string(url, "url")?;
    let mut body = Map::new();
    body.insert("url".to_string(), Value::String(url));
    insert_nonempty_string(&mut body, "name", name);
    insert_nonempty_string(&mut body, "color", color);
    Ok(Value::Object(body))
}

fn feed_update_body(
    name: Option<String>,
    url: Option<String>,
    color: Option<String>,
    enabled: Option<bool>,
) -> Result<Value, String> {
    let mut body = Map::new();
    insert_nonempty_string(&mut body, "name", name);
    insert_nonempty_string(&mut body, "url", url);
    insert_nonempty_string(&mut body, "color", color);
    if let Some(enabled) = enabled {
        body.insert("enabled".to_string(), Value::Bool(enabled));
    }
    if body.is_empty() {
        return Err(tr("calendar-no-changes"));
    }
    Ok(Value::Object(body))
}

fn schedule_body(
    due_date: Option<String>,
    due_time: Option<String>,
    planned_date: Option<String>,
    planned_time: Option<String>,
    revision: Option<i64>,
) -> Result<Value, String> {
    let mut body = Map::new();
    insert_schedule_value(&mut body, "due_date", due_date);
    insert_schedule_value(&mut body, "due_time", due_time);
    insert_schedule_value(&mut body, "planned_date", planned_date);
    insert_schedule_value(&mut body, "planned_time", planned_time);
    for field in ["due_date", "planned_date"] {
        if body
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|date| is_iso_date_shape(date) && !is_iso_date(date))
        {
            return Err(tr_args(
                "calendar-date-invalid",
                &[("name", field.to_string())],
            ));
        }
    }
    if body.is_empty() {
        return Err(tr("calendar-no-changes"));
    }
    if let Some(revision) = revision {
        body.insert(
            "base_revision".to_string(),
            Value::from(positive_calendar_id(revision)?),
        );
    }
    Ok(Value::Object(body))
}

fn is_iso_date(value: &str) -> bool {
    is_iso_calendar_date(value)
}

fn is_iso_date_shape(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
}

async fn resolve_schedule_fields(
    api: &ApiClient,
    body: &mut Map<String, Value>,
) -> Result<(), String> {
    for (date_field, time_field) in [("due_date", "due_time"), ("planned_date", "planned_time")] {
        let Some(raw_date) = body
            .get(date_field)
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        if raw_date.is_empty() || is_iso_calendar_date(&raw_date) {
            continue;
        }
        let ResolvedDay {
            date,
            time,
            end_date,
            end_time,
        } = resolve_calendar_day(api, &raw_date).await?;
        let Some(date) = date else {
            continue;
        };
        body.insert(date_field.to_string(), Value::String(date));
        if !body.contains_key(time_field) {
            if let Some(time) = time {
                body.insert(time_field.to_string(), Value::String(time));
            }
        }
        insert_resolved_schedule_end(body, "end_date", end_date);
        insert_resolved_schedule_end(body, "end_time", end_time);
    }
    Ok(())
}

fn insert_resolved_schedule_end(body: &mut Map<String, Value>, field: &str, value: Option<String>) {
    if let Some(value) = value {
        body.insert(field.to_string(), Value::String(value));
    }
}

fn insert_schedule_value(body: &mut Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(value) = value {
        body.insert(key.to_string(), Value::String(value.trim().to_string()));
    }
}

fn schedule_alias(
    short: &Option<String>,
    long: &Option<String>,
    short_name: &str,
    long_name: &str,
) -> Result<Option<String>, String> {
    if short.is_some() && long.is_some() {
        return Err(argument_conflict(short_name, long_name));
    }
    Ok(short.clone().or_else(|| long.clone()))
}

fn positive_id(raw: &str) -> Result<i64, String> {
    let id = raw
        .trim()
        .parse::<i64>()
        .map_err(|_| tr_args("mcp-argument-must-int", &[("name", "id".to_string())]))?;
    positive_calendar_id(id)
}

fn positive_calendar_id(id: i64) -> Result<i64, String> {
    if id <= 0 {
        return Err(tr_args(
            "mcp-argument-positive",
            &[("name", "id".to_string())],
        ));
    }
    Ok(id)
}

fn required_cli_string(value: &str, name: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(tr_args(
            "mcp-required-argument",
            &[("name", name.to_string())],
        ));
    }
    Ok(value.to_string())
}

fn nonempty_date(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_string())
    })
}

fn insert_nonempty_string(body: &mut Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(value) = nonempty_date(value) {
        body.insert(key.to_string(), Value::String(value));
    }
}

fn argument_conflict(first: &str, second: &str) -> String {
    tr_args(
        "mcp-argument-conflict",
        &[("first", first.to_string()), ("second", second.to_string())],
    )
}

fn optional_mcp_i64(args: &Map<String, Value>, name: &str) -> Result<Option<i64>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| tr_args("mcp-argument-must-int", &[("name", name.to_string())])),
        Some(Value::String(value)) => value
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| tr_args("mcp-argument-must-int", &[("name", name.to_string())])),
        _ => Err(tr_args(
            "mcp-argument-must-int",
            &[("name", name.to_string())],
        )),
    }
}

fn mcp_integer(args: &Map<String, Value>, name: &str) -> Result<i64, String> {
    optional_mcp_i64(args, name)?
        .ok_or_else(|| tr_args("mcp-argument-must-int", &[("name", name.to_string())]))
}

fn positive_required_mcp_id(args: &Map<String, Value>, name: &str) -> Result<i64, String> {
    let id = optional_mcp_i64(args, name)?
        .ok_or_else(|| tr_args("mcp-required-argument", &[("name", name.to_string())]))?;
    positive_named_mcp_id(id, name)
}

fn positive_optional_mcp_id(args: &Map<String, Value>, name: &str) -> Result<Option<i64>, String> {
    optional_mcp_i64(args, name)?
        .map(|id| positive_named_mcp_id(id, name))
        .transpose()
}

fn positive_named_mcp_id(id: i64, name: &str) -> Result<i64, String> {
    if id <= 0 {
        return Err(tr_args(
            "mcp-argument-positive",
            &[("name", name.to_string())],
        ));
    }
    Ok(id)
}

fn required_mcp_string(args: &Map<String, Value>, name: &str) -> Result<String, String> {
    optional_mcp_string(args, name)?
        .ok_or_else(|| tr_args("mcp-required-argument", &[("name", name.to_string())]))
}

fn optional_mcp_string(args: &Map<String, Value>, name: &str) -> Result<Option<String>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(nonempty_date(Some(value.clone()))),
        _ => Err(tr_args(
            "mcp-argument-must-string",
            &[("name", name.to_string())],
        )),
    }
}

fn optional_mcp_schedule_value(
    args: &Map<String, Value>,
    name: &str,
) -> Result<Option<String>, String> {
    match args.get(name) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(String::default())),
        Some(Value::String(value)) => Ok(Some(value.trim().to_string())),
        _ => Err(tr_args(
            "mcp-argument-must-string",
            &[("name", name.to_string())],
        )),
    }
}

fn optional_mcp_bool(args: &Map<String, Value>, name: &str) -> Result<Option<bool>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        _ => Err(tr_args(
            "mcp-argument-must-bool",
            &[("name", name.to_string())],
        )),
    }
}

fn optional_mcp_list_ids(
    args: &Map<String, Value>,
    name: &str,
) -> Result<Option<Vec<i64>>, String> {
    let Some(value) = args.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(values) = value.as_array() else {
        return Err(tr_args(
            "mcp-argument-must-int-array",
            &[("name", name.to_string())],
        ));
    };
    values
        .iter()
        .map(|value| {
            match value {
                Value::Number(number) => number.as_i64().ok_or_else(|| {
                    tr_args("mcp-argument-must-int-array", &[("name", name.to_string())])
                }),
                Value::String(_raw) => {
                    let item = Map::from_iter([(name.to_string(), value.clone())]);
                    mcp_integer(&item, name)
                }
                _ => Err(tr_args(
                    "mcp-argument-must-int-array",
                    &[("name", name.to_string())],
                )),
            }
            .and_then(|id| positive_named_mcp_id(id, name))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn confirm_calendar_delete(command: &CalendarCmd, as_json: bool) -> Result<(), String> {
    let CalendarCmd::Feeds {
        action: CalendarFeedCmd::Delete { id, yes: false },
    } = command
    else {
        return Ok(());
    };
    if !as_json && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        let confirmed = Confirm::new()
            .with_prompt(tr_args(
                "cli-calendar-delete-feed-confirm",
                &[("id", id.to_string())],
            ))
            .default(false)
            .interact()
            .map_err(|error| tr_args("cli-input-error", &[("error", error.to_string())]))?;
        if confirmed {
            return Ok(());
        }
    }
    Err(tr("cli-calendar-delete-feed-confirmation-required"))
}

fn print_calendar_value(value: &Value, output: CalendarOutput, as_json: bool) {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_default()
        );
        return;
    }
    match output {
        CalendarOutput::Range => print_range(value),
        CalendarOutput::Sources => print_sources(value),
        CalendarOutput::Feeds => print_feeds(value),
        CalendarOutput::FeedCreated => println!(
            "{} {}",
            "✓".green(),
            tr_args(
                "cli-calendar-feed-created",
                &[("id", display_id(value.get("id")))]
            )
        ),
        CalendarOutput::FeedUpdated => {
            println!("{} {}", "✓".green(), tr("cli-calendar-feed-updated"));
        }
        CalendarOutput::FeedDeleted => {
            println!("{} {}", "✓".green(), tr("cli-calendar-feed-deleted"));
        }
        CalendarOutput::ScheduleUpdated => println!(
            "{} {}",
            "✓".green(),
            tr_args(
                "cli-calendar-schedule-updated",
                &[("id", display_id(value.get("id")))]
            )
        ),
    }
}

fn print_range(value: &Value) {
    let start = value.get("start").and_then(Value::as_str).unwrap_or("");
    let end = value.get("end").and_then(Value::as_str).unwrap_or("");
    println!("{start} -> {end}");
    let events = value
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if events.is_empty() {
        println!("{}", tr("calendar-no-events"));
        return;
    }
    for event in events {
        let date = event.get("date").and_then(Value::as_str).unwrap_or("");
        let time = event
            .get("start_time")
            .and_then(Value::as_str)
            .unwrap_or("");
        let title = event.get("title").and_then(Value::as_str).unwrap_or("");
        let kind = event.get("kind").and_then(Value::as_str).unwrap_or("");
        let role = event
            .get("date_role")
            .and_then(Value::as_str)
            .map(|role| format!("/{role}"))
            .unwrap_or_default();
        let list_name = event
            .get("list_name")
            .and_then(Value::as_str)
            .map(|name| format!(" [{name}]"))
            .unwrap_or_default();
        println!("{date} {time} {title} ({kind}{role}){list_name}");
    }
}

fn print_sources(value: &Value) {
    let sources = value
        .get("sources")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if sources.is_empty() {
        println!("{}", tr("calendar-no-sources"));
        return;
    }
    for source in sources {
        let id = source.get("id").and_then(Value::as_str).unwrap_or("");
        let kind = source.get("kind").and_then(Value::as_str).unwrap_or("");
        let name = source.get("name").and_then(Value::as_str).unwrap_or("");
        let enabled = source
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let read_only = source
            .get("read_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        println!("{id}\t{kind}\t{name}\tenabled={enabled}\tread_only={read_only}");
    }
}

fn print_feeds(value: &Value) {
    let feeds = value
        .get("feeds")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if feeds.is_empty() {
        println!("{}", tr("calendar-no-feeds"));
        return;
    }
    for feed in feeds {
        let id = display_id(feed.get("id"));
        let name = feed.get("name").and_then(Value::as_str).unwrap_or("");
        let url = feed.get("url").and_then(Value::as_str).unwrap_or("");
        let enabled = feed
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        println!("#{id}\t{name}\t{url}\tenabled={enabled}");
    }
}

fn display_id(value: Option<&Value>) -> String {
    value
        .and_then(|value| {
            value
                .as_i64()
                .map(|id| id.to_string())
                .or_else(|| value.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| tr("common-unknown"))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::test_env::register_mock_server;

    #[derive(Parser)]
    struct CalendarTestCli {
        #[command(subcommand)]
        command: CalendarCmd,
    }

    async fn api_with_responses(
        responses: Vec<Value>,
    ) -> (ApiClient, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let address = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{address}");
        let ready = register_mock_server(base_url.clone());
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .expect("test server accept timed out")
                        .expect("request should connect");
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                let expected_length = loop {
                    let read = stream.read(&mut chunk).await.expect("request should read");
                    assert!(read > 0, "request should not end before its body");
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(header_end) = buffer.windows(4).position(|part| part == b"\r\n\r\n")
                    {
                        let headers = String::from_utf8_lossy(&buffer[..header_end]);
                        let content_length = headers
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|value| value.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        break header_end + 4 + content_length;
                    }
                };
                while buffer.len() < expected_length {
                    let read = stream
                        .read(&mut chunk)
                        .await
                        .expect("request body should read");
                    assert!(read > 0, "request should contain its full JSON body");
                    buffer.extend_from_slice(&chunk[..read]);
                }
                requests.push(String::from_utf8(buffer).expect("request should be UTF-8"));
                let payload = response.to_string();
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                stream
                    .write_all(headers.as_bytes())
                    .await
                    .expect("response header should write");
                stream
                    .write_all(payload.as_bytes())
                    .await
                    .expect("response body should write");
            }
            requests
        });
        (ApiClient::for_tests(&base_url), handle)
    }

    fn request_body(request: &str) -> Value {
        request
            .split_once("\r\n\r\n")
            .and_then(|(_, body)| serde_json::from_str(body).ok())
            .unwrap_or(Value::Null)
    }

    fn query_values(request: &str) -> Vec<(String, String)> {
        let target = request
            .split_whitespace()
            .nth(1)
            .expect("request should have a target");
        reqwest::Url::parse(&format!("http://calendar.test{target}"))
            .expect("request target should be a valid URL")
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    }

    fn range_preview() -> [Value; 2] {
        [
            json!({"results": [{"text": "today", "date": "2026-12-26"}]}),
            json!({"results": [{"text": "tomorrow", "date": "2026-12-27"}]}),
        ]
    }

    fn range_command() -> CalendarCmd {
        CalendarCmd::Range {
            from: Some("today".to_string()),
            to: Some("tomorrow".to_string()),
            start: None,
            end: None,
            list_ids: Some(vec![4, 8]),
            include_done: Some(true),
            include_feeds: Some(false),
        }
    }

    fn empty_range_command() -> CalendarCmd {
        CalendarCmd::Range {
            from: Some("today".to_string()),
            to: Some("tomorrow".to_string()),
            start: None,
            end: None,
            list_ids: None,
            include_done: None,
            include_feeds: None,
        }
    }

    fn schedule_command() -> CalendarCmd {
        CalendarCmd::Schedule {
            item_id: 72,
            due: Some("2026-12-26".to_string()),
            due_date: None,
            planned: None,
            planned_date: Some("2026-12-31".to_string()),
            due_time: Some("09:30".to_string()),
            planned_time: None,
            revision: Some(5),
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn cli_range_and_sources_use_unified_calendar_endpoints() {
        let range = json!({
            "start": "2026-12-26",
            "end": "2026-12-27",
            "events": [{"id": "item:72:due:2026-12-26", "title": "Milk", "kind": "item", "date": "2026-12-26", "date_role": "due"}],
            "unused_for_readable_output": false
        });
        let sources = json!({"sources": [{"id": "list:4", "kind": "list", "name": "Food"}]});
        let (api, requests) = api_with_responses(vec![
            range_preview()[0].clone(),
            range_preview()[1].clone(),
            range.clone(),
            sources,
            range_preview()[0].clone(),
            range_preview()[1].clone(),
            range,
        ])
        .await;

        let (range_value, _) = execute_calendar(&api, range_command())
            .await
            .expect("range should succeed");
        assert_eq!(range_value["events"][0]["title"], "Milk");
        let (sources_value, _) = execute_calendar(&api, CalendarCmd::Sources)
            .await
            .expect("sources should succeed");
        assert_eq!(sources_value["sources"][0]["id"], "list:4");
        let (empty_range_value, _) = execute_calendar(&api, empty_range_command())
            .await
            .expect("range without optional query fields should succeed");
        assert_eq!(empty_range_value["events"][0]["title"], "Milk");

        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 7);
        assert!(requests[2].starts_with("GET /api/calendar/range?"));
        assert_eq!(
            query_values(&requests[2]),
            vec![
                ("from".to_string(), "2026-12-26".to_string()),
                ("to".to_string(), "2026-12-27".to_string()),
                ("list_ids".to_string(), "4,8".to_string()),
                ("include_done".to_string(), "true".to_string()),
                ("include_feeds".to_string(), "false".to_string()),
                ("include_overdue".to_string(), "0".to_string())
            ]
        );
        assert!(requests[3].starts_with("GET /api/calendar/sources HTTP/1.1"));
        assert!(requests[6].starts_with("GET /api/calendar/range?"));
        assert_eq!(
            query_values(&requests[6]),
            vec![
                ("from".to_string(), "2026-12-26".to_string()),
                ("to".to_string(), "2026-12-27".to_string()),
                ("include_overdue".to_string(), "1".to_string())
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn configured_cli_entrypoint_runs_every_calendar_command() {
        let (api, requests) = api_with_responses(vec![
            range_preview()[0].clone(),
            range_preview()[1].clone(),
            json!({"events": [], "start": "2026-12-26", "end": "2026-12-27"}),
            json!({"sources": []}),
            json!({"feeds": []}),
            json!({"id": 8, "name": "Team", "url": "https://example.com/team.ics"}),
            json!({"id": 8, "name": "Team", "enabled": true}),
            json!({"ok": true}),
            json!({"ok": true, "id": 72, "revision": 6}),
        ])
        .await;
        let base_url = api.base_url_for_tests().to_string();
        crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                let commands = vec![
                    range_command(),
                    CalendarCmd::Sources,
                    CalendarCmd::Feeds {
                        action: CalendarFeedCmd::List,
                    },
                    CalendarCmd::Feeds {
                        action: CalendarFeedCmd::Create {
                            url: "https://example.com/team.ics".to_string(),
                            name: Some("Team".to_string()),
                            color: None,
                        },
                    },
                    CalendarCmd::Feeds {
                        action: CalendarFeedCmd::Update {
                            id: 8,
                            name: None,
                            url: None,
                            color: None,
                            enabled: Some(true),
                        },
                    },
                    CalendarCmd::Feeds {
                        action: CalendarFeedCmd::Delete { id: 8, yes: true },
                    },
                    schedule_command(),
                ];
                for command in commands {
                    run_calendar(command, true)
                        .await
                        .expect("configured CLI command should succeed");
                }
            },
        )
        .await;
        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 9);
        assert!(requests[2].starts_with("GET /api/calendar/range?"));
        assert!(requests[3].starts_with("GET /api/calendar/sources HTTP/1.1"));
        assert!(requests[4].starts_with("GET /api/calendar/feeds HTTP/1.1"));
        assert!(requests[5].starts_with("POST /api/calendar/feeds HTTP/1.1"));
        assert!(requests[6].starts_with("PATCH /api/calendar/feeds/8 HTTP/1.1"));
        assert!(requests[7].starts_with("DELETE /api/calendar/feeds/8 HTTP/1.1"));
        assert!(requests[8].starts_with("PATCH /api/items/72/schedule HTTP/1.1"));
    }

    #[kramli_test_macros::tokio_test]
    async fn cli_feed_crud_and_schedule_send_the_expected_json_payloads() {
        let (api, requests) = api_with_responses(vec![
            json!({"feeds": [{"id": 3, "name": "Family", "url": "https://example.com/family.ics", "enabled": true}]}),
            json!({"id": 4, "name": "Work", "url": "webcal://example.com/work.ics", "enabled": true}),
            json!({"id": 4, "name": "Renamed", "url": "webcal://example.com/work.ics", "enabled": false}),
            json!({"ok": true}),
            json!({"ok": true, "id": 72, "revision": 6, "due_date": "2026-12-26", "planned_date": "2026-12-31"}),
        ])
        .await;

        let (feeds, _) = execute_calendar(
            &api,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::List,
            },
        )
        .await
        .expect("feed list should succeed");
        assert_eq!(feeds["feeds"][0]["id"], 3);
        let (created, _) = execute_calendar(
            &api,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Create {
                    url: " webcal://example.com/work.ics ".to_string(),
                    name: Some("Work".to_string()),
                    color: Some("#abcdef".to_string()),
                },
            },
        )
        .await
        .expect("feed create should succeed");
        assert_eq!(created["id"], 4);
        execute_calendar(
            &api,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Update {
                    id: 4,
                    name: Some("Renamed".to_string()),
                    url: None,
                    color: None,
                    enabled: Some(false),
                },
            },
        )
        .await
        .expect("feed update should succeed");
        execute_calendar(
            &api,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Delete { id: 4, yes: true },
            },
        )
        .await
        .expect("feed delete should succeed");
        let (scheduled, _) = execute_calendar(&api, schedule_command())
            .await
            .expect("schedule should succeed");
        assert_eq!(scheduled["revision"], 6);

        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 5);
        assert!(requests[0].starts_with("GET /api/calendar/feeds HTTP/1.1"));
        assert!(requests[1].starts_with("POST /api/calendar/feeds HTTP/1.1"));
        assert_eq!(
            request_body(&requests[1]),
            json!({"url": "webcal://example.com/work.ics", "name": "Work", "color": "#abcdef"})
        );
        assert!(requests[2].starts_with("PATCH /api/calendar/feeds/4 HTTP/1.1"));
        assert_eq!(
            request_body(&requests[2]),
            json!({"name": "Renamed", "enabled": false})
        );
        assert!(requests[3].starts_with("DELETE /api/calendar/feeds/4 HTTP/1.1"));
        assert!(requests[4].starts_with("PATCH /api/items/72/schedule HTTP/1.1"));
        assert_eq!(
            request_body(&requests[4]),
            json!({
                "due_date": "2026-12-26",
                "due_time": "09:30",
                "planned_date": "2026-12-31",
                "base_revision": 5
            })
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn natural_language_schedule_resolves_preview_before_patch_and_preserves_explicit_times()
    {
        let (api, requests) = api_with_responses(vec![
            json!({"results": [{"text": "morgen 14:30", "date": "2026-12-27", "time": "14:30", "end_date": "2026-12-27", "end_time": "15:00"}]}),
            json!({"results": [{"text": "nächsten Freitag um 16:00", "date": "2027-01-01", "time": "16:00", "end_date": "2027-01-02", "end_time": "17:00"}]}),
            json!({"ok": true, "id": 72}),
        ])
        .await;
        execute_calendar(
            &api,
            CalendarCmd::Schedule {
                item_id: 72,
                due: Some("morgen 14:30".to_string()),
                due_date: None,
                planned: Some("nächsten Freitag um 16:00".to_string()),
                planned_date: None,
                due_time: Some("09:15".to_string()),
                planned_time: None,
                revision: None,
            },
        )
        .await
        .expect("natural-language schedule should resolve");

        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[0].starts_with("POST /api/schedule/preview HTTP/1.1"));
        assert!(requests[1].starts_with("POST /api/schedule/preview HTTP/1.1"));
        assert_eq!(
            request_body(&requests[0]),
            json!({"phrases": ["morgen 14:30"]})
        );
        assert_eq!(
            request_body(&requests[1]),
            json!({"phrases": ["nächsten Freitag um 16:00"]})
        );
        assert!(requests[2].starts_with("PATCH /api/items/72/schedule HTTP/1.1"));
        assert_eq!(
            request_body(&requests[2]),
            json!({
                "due_date": "2026-12-27",
                "due_time": "09:15",
                "planned_date": "2027-01-01",
                "planned_time": "16:00",
                "end_date": "2027-01-02",
                "end_time": "17:00"
            })
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn natural_language_range_resolves_phrases_and_ignores_times() {
        let (api, requests) = api_with_responses(vec![
            json!({"results": [{"text": "nächsten Montag", "date": "2026-12-28", "time": "08:00", "end_date": "2026-12-29", "end_time": "09:00"}]}),
            json!({"results": [{"text": "übermorgen", "date": "2026-12-29", "time": "18:00"}]}),
            json!({"start": "2026-12-28", "end": "2026-12-29", "events": []}),
        ])
        .await;
        execute_calendar(
            &api,
            CalendarCmd::Range {
                from: Some("nächsten Montag".to_string()),
                to: Some("übermorgen".to_string()),
                start: None,
                end: None,
                list_ids: None,
                include_done: None,
                include_feeds: None,
            },
        )
        .await
        .expect("natural-language range should resolve");

        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[0].starts_with("POST /api/schedule/preview HTTP/1.1"));
        assert!(requests[1].starts_with("POST /api/schedule/preview HTTP/1.1"));
        assert!(requests[2].starts_with("GET /api/calendar/range?"));
        assert_eq!(
            query_values(&requests[2]),
            vec![
                ("from".to_string(), "2026-12-28".to_string()),
                ("to".to_string(), "2026-12-29".to_string()),
                ("include_overdue".to_string(), "1".to_string())
            ]
        );
    }

    #[kramli_test_macros::test]
    fn schedule_dry_run_preserves_natural_language_and_empty_clear_values() {
        let command = CalendarCmd::Schedule {
            item_id: 72,
            due: Some("morgen 14:30".to_string()),
            due_date: None,
            planned: Some(String::default()),
            planned_date: None,
            due_time: None,
            planned_time: None,
            revision: None,
        };
        let requests = calendar_dry_run(&command).unwrap().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].body,
            Some(json!({"due_date": "morgen 14:30", "planned_date": ""}))
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn range_dry_run_accepts_iso_dates_but_execution_resolves_them_without_preview() {
        let command = CalendarCmd::Range {
            from: Some("2026-12-26".to_string()),
            to: Some("2026-12-27".to_string()),
            start: None,
            end: None,
            list_ids: None,
            include_done: None,
            include_feeds: None,
        };
        let preview = calendar_dry_run(&command).unwrap().unwrap();
        assert_eq!(preview.len(), 1);
        assert!(preview[0].path.contains("from=2026-12-26"));
        assert!(preview[0].path.contains("to=2026-12-27"));

        let (api, requests) = api_with_responses(vec![
            json!({"start": "2026-12-26", "end": "2026-12-27", "events": []}),
        ])
        .await;
        execute_calendar(&api, command)
            .await
            .expect("ISO range should resolve without preview requests");
        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("GET /api/calendar/range?"));
    }

    #[kramli_test_macros::tokio_test]
    async fn feed_create_trims_optional_fields_and_rejects_blank_url_before_api_calls() {
        let (api, requests) = api_with_responses(vec![json!({"id": 8})]).await;
        execute_calendar(
            &api,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Create {
                    url: " https://example.com/feed.ics ".to_string(),
                    name: Some(" Family ".to_string()),
                    color: Some(" ".to_string()),
                },
            },
        )
        .await
        .expect("feed creation should trim values");
        let requests = requests.await.expect("server should finish");
        assert_eq!(
            request_body(&requests[0]),
            json!({"url": "https://example.com/feed.ics", "name": "Family"})
        );

        let offline = ApiClient::for_tests("http://127.0.0.1:9");
        let Err(error) = execute_calendar(
            &offline,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Create {
                    url: " ".to_string(),
                    name: None,
                    color: None,
                },
            },
        )
        .await
        else {
            panic!("blank URL should not contact the API");
        };
        assert_eq!(
            error,
            tr_args("mcp-required-argument", &[("name", "url".to_string())])
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn natural_language_due_date_uses_preview_time_and_end_fields() {
        let (api, requests) = api_with_responses(vec![
            json!({"results": [{
                "text": "morgen 14:30",
                "date": "2026-12-27",
                "time": "14:30",
                "end_date": "2026-12-27",
                "end_time": "15:00"
            }]}),
            json!({"ok": true, "id": 72}),
        ])
        .await;

        execute_calendar(
            &api,
            CalendarCmd::Schedule {
                item_id: 72,
                due: Some("morgen 14:30".to_string()),
                due_date: None,
                planned: None,
                planned_date: None,
                due_time: None,
                planned_time: None,
                revision: None,
            },
        )
        .await
        .expect("due-date preview should supply its complete schedule");

        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 2);
        assert!(requests[1].starts_with("PATCH /api/items/72/schedule HTTP/1.1"));
        assert_eq!(
            request_body(&requests[1]),
            json!({
                "due_date": "2026-12-27",
                "due_time": "14:30",
                "end_date": "2026-12-27",
                "end_time": "15:00"
            })
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn every_mcp_calendar_handler_uses_the_shared_request_contract() {
        let (api, requests) = api_with_responses(vec![
            range_preview()[0].clone(),
            range_preview()[1].clone(),
            json!({"events": [], "start": "2026-12-26", "end": "2026-12-27"}),
            json!({"sources": []}),
            json!({"feeds": []}),
            json!({"id": 8, "name": "Team", "url": "https://example.com/team.ics"}),
            json!({"id": 8, "name": "Team", "enabled": true}),
            json!({"ok": true}),
            json!({"ok": true, "id": 72, "revision": 6}),
        ])
        .await;
        let calls = [
            (
                "calendar_range",
                json!({"from": "today", "to": "tomorrow", "list_ids": [4, 8], "include_done": true, "include_feeds": false}),
            ),
            ("calendar_sources", json!({})),
            ("list_calendar_feeds", json!({})),
            (
                "create_calendar_feed",
                json!({"url": "https://example.com/team.ics", "name": "Team", "color": "#123456"}),
            ),
            (
                "update_calendar_feed",
                json!({"id": 8, "name": "Team", "enabled": true}),
            ),
            ("delete_calendar_feed", json!({"id": 8, "confirmed": true})),
            (
                "update_item_schedule",
                json!({"item_id": 72, "due_date": "2026-12-26", "planned_time": "14:00", "revision": 5}),
            ),
        ];
        for (name, arguments) in calls {
            let result = dispatch_calendar_tool(&api, name, arguments.as_object().unwrap())
                .await
                .unwrap_or_else(|| panic!("{name} should be a calendar tool"))
                .unwrap_or_else(|error| panic!("{name} should succeed: {error}"));
            assert!(result.is_object(), "{name} should return its JSON response");
        }
        assert!(
            dispatch_calendar_tool(&api, "not_a_calendar_tool", &Map::new())
                .await
                .is_none()
        );

        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 9);
        assert!(requests[2].starts_with("GET /api/calendar/range?"));
        assert!(requests[3].starts_with("GET /api/calendar/sources HTTP/1.1"));
        assert!(requests[4].starts_with("GET /api/calendar/feeds HTTP/1.1"));
        assert!(requests[5].starts_with("POST /api/calendar/feeds HTTP/1.1"));
        assert_eq!(
            request_body(&requests[5]),
            json!({"url": "https://example.com/team.ics", "name": "Team", "color": "#123456"})
        );
        assert!(requests[6].starts_with("PATCH /api/calendar/feeds/8 HTTP/1.1"));
        assert!(requests[7].starts_with("DELETE /api/calendar/feeds/8 HTTP/1.1"));
        assert!(requests[8].starts_with("PATCH /api/items/72/schedule HTTP/1.1"));
        assert_eq!(
            request_body(&requests[8]),
            json!({"due_date": "2026-12-26", "planned_time": "14:00", "base_revision": 5})
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn range_requires_a_resolved_start_and_end_date() {
        let (api, requests) = api_with_responses(vec![json!({"results": [{}]})]).await;
        let Err(error) = execute_calendar(&api, range_command()).await else {
            panic!("range should fail without both dates");
        };
        assert_eq!(
            error,
            tr_args(
                "schedule-parse-unreadable",
                &[("phrase", "today".to_string())]
            )
        );
        let (api, second) = api_with_responses(vec![
            json!({"results": [{"date": "2026-12-26"}]}),
            json!({"results": [{"date": null}]}),
        ])
        .await;
        let Err(error) = execute_calendar(&api, range_command()).await else {
            panic!("range should fail without both dates");
        };
        assert_eq!(
            error,
            tr_args(
                "schedule-parse-unreadable",
                &[("phrase", "tomorrow".to_string())]
            )
        );
        requests.await.unwrap();
        second.await.unwrap();
    }

    #[kramli_test_macros::tokio_test]
    async fn mcp_list_id_parser_handles_string_numbers_and_invalid_shapes() {
        let args = Map::from_iter([("list_ids".into(), json!([1, "2", 0, "bad", true]))]);
        assert!(optional_mcp_list_ids(&args, "list_ids").is_err());
        let args = Map::from_iter([("list_ids".into(), json!([1, "2"]))]);
        assert_eq!(
            optional_mcp_list_ids(&args, "list_ids").unwrap(),
            Some(vec![1, 2])
        );
        assert_eq!(
            optional_mcp_list_ids(&Map::new(), "list_ids").unwrap(),
            None
        );
        let args = Map::from_iter([("list_ids".into(), Value::Null)]);
        assert_eq!(optional_mcp_list_ids(&args, "list_ids").unwrap(), None);
        let args = Map::from_iter([("list_ids".into(), json!(false))]);
        assert!(optional_mcp_list_ids(&args, "list_ids").is_err());
        let args = Map::from_iter([("list_ids".into(), json!([null]))]);
        assert!(optional_mcp_list_ids(&args, "list_ids").is_err());
        let args = Map::from_iter([("list_ids".into(), json!([1.5]))]);
        assert!(optional_mcp_list_ids(&args, "list_ids").is_err());
    }

    #[kramli_test_macros::test]
    fn dry_run_feed_mutations_and_argument_errors_are_deterministic() {
        for (path, command) in [
            ("/api/calendar/sources", CalendarCmd::Sources),
            (
                "/api/calendar/feeds",
                CalendarCmd::Feeds {
                    action: CalendarFeedCmd::List,
                },
            ),
        ] {
            let requests = calendar_dry_run(&command).unwrap().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].path, path);
            assert!(requests[0].body.is_none());
        }
        for (name, command) in [
            (
                "update",
                CalendarCmd::Feeds {
                    action: CalendarFeedCmd::Update {
                        id: 9,
                        name: Some("Team".into()),
                        url: Some("webcal://example.com/team.ics".into()),
                        color: Some("#abcdef".into()),
                        enabled: Some(false),
                    },
                },
            ),
            (
                "delete",
                CalendarCmd::Feeds {
                    action: CalendarFeedCmd::Delete { id: 9, yes: true },
                },
            ),
        ] {
            let requests = calendar_dry_run(&command)
                .expect("dry-run request")
                .expect("mutation preview");
            assert_eq!(requests.len(), 1, "{name}");
            assert!(requests[0].path.ends_with("/9"));
            assert!(requests[0].body.is_some() == (name == "update"));
        }
        for command in [
            CalendarCmd::Range {
                from: Some("today".into()),
                to: Some("tomorrow".into()),
                start: Some("today".into()),
                end: None,
                list_ids: None,
                include_done: None,
                include_feeds: None,
            },
            CalendarCmd::Range {
                from: Some("today".into()),
                to: Some("tomorrow".into()),
                start: None,
                end: Some("tomorrow".into()),
                list_ids: None,
                include_done: None,
                include_feeds: None,
            },
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Update {
                    id: 1,
                    name: None,
                    url: None,
                    color: None,
                    enabled: None,
                },
            },
            CalendarCmd::Schedule {
                item_id: 1,
                due: Some("today".into()),
                due_date: Some("tomorrow".into()),
                planned: None,
                planned_date: None,
                due_time: None,
                planned_time: None,
                revision: None,
            },
            CalendarCmd::Schedule {
                item_id: 1,
                due: None,
                due_date: None,
                planned: None,
                planned_date: None,
                due_time: None,
                planned_time: None,
                revision: None,
            },
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Update {
                    id: 0,
                    name: Some("invalid".into()),
                    url: None,
                    color: None,
                    enabled: None,
                },
            },
        ] {
            assert!(calendar_dry_run(&command).is_err(), "{command:?}");
        }
        assert_eq!(confirm_calendar_delete(&CalendarCmd::Sources, true), Ok(()));
        let delete_without_confirmation = CalendarCmd::Feeds {
            action: CalendarFeedCmd::Delete { id: 9, yes: false },
        };
        assert_eq!(
            confirm_calendar_delete(&delete_without_confirmation, true).unwrap_err(),
            tr("cli-calendar-delete-feed-confirmation-required")
        );
        let args = Map::from_iter([
            ("from".into(), json!([])),
            ("to".into(), json!(false)),
            ("list_ids".into(), json!([1, "2"])),
            ("include_done".into(), json!(true)),
            ("include_feeds".into(), json!(false)),
            ("name".into(), json!(3)),
            ("url".into(), json!("webcal://example.com/team.ics")),
            ("enabled".into(), json!("yes")),
            ("id".into(), json!("bad")),
            ("item_id".into(), json!(0)),
            ("due_date".into(), json!(null)),
            ("planned_date".into(), json!("tomorrow")),
            ("due_time".into(), json!(null)),
            ("planned_time".into(), json!(null)),
        ]);
        assert!(mcp_range_command(&args).is_err());
        assert!(mcp_create_feed_command(&args).is_err());
        assert!(mcp_update_feed_command(&args).is_err());
        assert!(mcp_schedule_command(&args).is_err());
        assert_eq!(
            optional_mcp_list_ids(&args, "list_ids").unwrap(),
            Some(vec![1, 2])
        );
        assert!(optional_mcp_bool(&args, "enabled").is_err());
        assert!(optional_mcp_string(&args, "name").is_err());
        assert_eq!(
            optional_mcp_schedule_value(&args, "due_date").unwrap(),
            Some(String::new())
        );
        assert!(mcp_integer(&args, "id").is_err());
        assert!(mcp_integer(&Map::new(), "id").is_err());
        assert!(required_mcp_string(&Map::new(), "url").is_err());
        assert_eq!(
            positive_id("bad"),
            Err(tr_args(
                "mcp-argument-must-int",
                &[("name", "id".to_string())]
            ))
        );
        assert_eq!(
            positive_calendar_id(0),
            Err(tr_args(
                "mcp-argument-positive",
                &[("name", "id".to_string())]
            ))
        );
        assert_eq!(
            positive_required_mcp_id(&Map::new(), "id"),
            Err(tr_args(
                "mcp-required-argument",
                &[("name", "id".to_string())]
            ))
        );
        assert!(calendar_dry_run(&CalendarCmd::Schedule {
            item_id: 0,
            due: None,
            due_date: Some("2026-12-26".into()),
            planned: None,
            planned_date: None,
            due_time: None,
            planned_time: None,
            revision: None,
        })
        .is_err());
        assert_eq!(
            schedule_alias(
                &Some("today".into()),
                &Some("tomorrow".into()),
                "due",
                "due_date"
            ),
            Err(argument_conflict("due", "due_date"))
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn mcp_validation_rejects_invalid_arguments_before_sending_requests() {
        let api = ApiClient::for_tests("http://127.0.0.1:9");
        let cases = [
            ("calendar_range", json!({"from": "today"})),
            (
                "calendar_range",
                json!({"from": "today", "to": "tomorrow", "list_ids": [0]}),
            ),
            ("update_calendar_feed", json!({"id": -1, "name": "Work"})),
            ("delete_calendar_feed", json!({"id": 4})),
            ("delete_calendar_feed", json!({"id": 4, "confirmed": false})),
            (
                "update_item_schedule",
                json!({"item_id": 0, "due_date": "2026-12-26"}),
            ),
            (
                "update_item_schedule",
                json!({"item_id": 72, "revision": 1.5, "due_date": "2026-12-26"}),
            ),
            (
                "update_item_schedule",
                json!({"item_id": 72, "revision": 4}),
            ),
            (
                "update_item_schedule",
                json!({"item_id": 72, "due_date": "2026-99-99"}),
            ),
        ];
        for (name, arguments) in cases {
            let error = dispatch_calendar_tool(&api, name, arguments.as_object().unwrap())
                .await
                .unwrap_or_else(|| panic!("{name} should be recognized"))
                .expect_err("invalid arguments must be rejected");
            assert!(!error.is_empty(), "{name} should explain the error");
        }
    }

    #[kramli_test_macros::test]
    fn dry_run_rejects_blank_required_values_and_invalid_schedule_dates() {
        let create = CalendarCmd::Feeds {
            action: CalendarFeedCmd::Create {
                url: "  \t ".to_string(),
                name: None,
                color: None,
            },
        };
        assert_eq!(
            calendar_dry_run(&create).unwrap_err(),
            tr_args("mcp-required-argument", &[("name", "url".to_string())])
        );

        for date in ["2026-02-29", "2026-04-31", "0000-01-01"] {
            let command = CalendarCmd::Schedule {
                item_id: 72,
                due: None,
                due_date: Some(date.to_string()),
                planned: None,
                planned_date: None,
                due_time: None,
                planned_time: None,
                revision: None,
            };
            assert_eq!(
                calendar_dry_run(&command).unwrap_err(),
                tr_args("calendar-date-invalid", &[("name", "due_date".to_string())])
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn mcp_calendar_arguments_reject_wrong_types_and_missing_ids() {
        let api = ApiClient::for_tests("http://127.0.0.1:9");
        for (name, arguments) in [
            ("calendar_range", json!({"from": true, "to": "tomorrow"})),
            ("calendar_range", json!({"from": "today", "to": true})),
            (
                "calendar_range",
                json!({"from": "today", "to": "tomorrow", "include_feeds": 1}),
            ),
            (
                "calendar_range",
                json!({"from": "today", "to": "tomorrow", "include_done": 1}),
            ),
            ("create_calendar_feed", json!({"url": false})),
            ("update_calendar_feed", json!({"name": "Work"})),
            ("update_calendar_feed", json!({"id": []})),
            (
                "delete_calendar_feed",
                json!({"id": null, "confirmed": true}),
            ),
            ("update_item_schedule", json!({"due_date": "2026-12-26"})),
            ("update_item_schedule", json!({"item_id": "bad"})),
            ("update_item_schedule", json!({"item_id": true})),
            (
                "update_item_schedule",
                json!({"item_id": 72, "due_date": true}),
            ),
            (
                "update_item_schedule",
                json!({"item_id": 72, "planned_time": false}),
            ),
            (
                "update_item_schedule",
                json!({"item_id": 72, "revision": false}),
            ),
        ] {
            let error = dispatch_calendar_tool(&api, name, arguments.as_object().unwrap())
                .await
                .expect("calendar tool should be recognized")
                .expect_err("invalid MCP arguments should fail without a request");
            assert!(
                !error.is_empty(),
                "{name} should explain its argument error"
            );
        }

        assert_eq!(
            optional_mcp_schedule_value(&Map::new(), "due_date").unwrap(),
            None
        );
        assert!(matches!(
            mcp_schedule_command(&Map::from_iter([
                ("item_id".to_string(), json!("72")),
                ("due_date".to_string(), json!(" 2026-12-26 ")),
            ]))
            .unwrap(),
            CalendarCmd::Schedule { item_id: 72, due_date: Some(date), .. } if date == "2026-12-26"
        ));
    }

    #[kramli_test_macros::test]
    fn calendar_output_helpers_cover_all_display_variants() {
        print_calendar_value(&json!({"id": "feed-8"}), CalendarOutput::FeedCreated, false);
        print_calendar_value(&json!({}), CalendarOutput::FeedUpdated, false);
        print_calendar_value(&json!({}), CalendarOutput::FeedDeleted, false);
        print_range(&json!({"events": []}));
        print_sources(&json!({"sources": []}));
        print_feeds(&json!({"feeds": []}));
        let delete = CalendarCmd::Feeds {
            action: CalendarFeedCmd::Delete { id: 8, yes: false },
        };
        assert!(confirm_calendar_delete(&delete, false).is_err());
    }

    #[kramli_test_macros::test]
    fn mcp_schedule_command_constructor_only_converts_arguments() {
        assert!(matches!(
            mcp_schedule_command(&Map::from_iter([("item_id".to_string(), json!(72))])).unwrap(),
            CalendarCmd::Schedule { item_id: 72, .. }
        ));
    }

    #[kramli_test_macros::test]
    fn calendar_output_helpers_handle_missing_ids_and_unknown_display_values() {
        assert_eq!(display_id(Some(&json!("feed-7"))), "feed-7");
        assert_eq!(display_id(Some(&Value::Null)), tr("common-unknown"));
        print_calendar_value(&json!({"id": 72}), CalendarOutput::ScheduleUpdated, true);
    }

    #[kramli_test_macros::test]
    fn clap_parses_calendar_aliases_and_rejects_non_positive_ids() {
        let cli = CalendarTestCli::try_parse_from([
            "calendar",
            "range",
            "--start",
            "yesterday",
            "--end",
            "today",
            "--list-ids",
            "4,8",
            "--include-done",
            "--include-feeds",
            "false",
        ])
        .expect("range aliases should parse");
        assert!(matches!(
            cli.command,
            CalendarCmd::Range {
                start: Some(start),
                end: Some(end),
                list_ids: Some(ids),
                include_done: Some(true),
                include_feeds: Some(false),
                ..
            } if start == "yesterday" && end == "today" && ids == vec![4, 8]
        ));

        let cli = CalendarTestCli::try_parse_from([
            "calendar",
            "feeds",
            "create",
            "https://example.com/feed.ics",
            "--name",
            "Family",
            "--color",
            "#abcdef",
        ])
        .expect("feed create should parse");
        assert!(matches!(
            cli.command,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Create { url, name: Some(name), color: Some(color) }
            } if url == "https://example.com/feed.ics" && name == "Family" && color == "#abcdef"
        ));

        let cli = CalendarTestCli::try_parse_from([
            "calendar",
            "feeds",
            "update",
            "8",
            "--enabled",
            "false",
        ])
        .expect("feed enabled flag should parse");
        assert!(matches!(
            cli.command,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Update {
                    id: 8,
                    enabled: Some(false),
                    ..
                }
            }
        ));

        let cli = CalendarTestCli::try_parse_from([
            "calendar",
            "schedule",
            "72",
            "--due-date",
            "2026-12-31",
            "--planned-time",
            "10:15",
            "--revision",
            "4",
        ])
        .expect("schedule aliases should parse");
        assert!(matches!(
            cli.command,
            CalendarCmd::Schedule { item_id: 72, due_date: Some(due), revision: Some(4), .. }
                if due == "2026-12-31"
        ));

        for arguments in [
            vec!["calendar", "feeds", "delete", "0", "--yes"],
            vec!["calendar", "schedule", "-2", "--due", "today"],
            vec![
                "calendar",
                "range",
                "--from",
                "today",
                "--to",
                "tomorrow",
                "--list-ids",
                "1,0",
            ],
            vec![
                "calendar",
                "schedule",
                "72",
                "--revision",
                "0",
                "--due",
                "today",
            ],
        ] {
            assert!(
                CalendarTestCli::try_parse_from(arguments).is_err(),
                "non-positive IDs must be rejected"
            );
        }
    }

    #[kramli_test_macros::test]
    fn dry_run_builds_mutations_and_validates_dates_and_ids() {
        let create = calendar_dry_run(&CalendarCmd::Feeds {
            action: CalendarFeedCmd::Create {
                url: "https://example.com/feed.ics".to_string(),
                name: Some("Family".to_string()),
                color: None,
            },
        })
        .expect("create preview should build")
        .expect("create should be dry-runnable");
        assert_eq!(create.len(), 1);
        assert_eq!(create[0].method, "POST");
        assert_eq!(create[0].path, "/api/calendar/feeds");
        assert_eq!(
            create[0].body,
            Some(json!({"url": "https://example.com/feed.ics", "name": "Family"}))
        );

        let schedule = calendar_dry_run(&schedule_command())
            .expect("schedule preview should build")
            .expect("schedule should be dry-runnable");
        assert_eq!(schedule[0].method, "PATCH");
        assert_eq!(schedule[0].path, "/api/items/72/schedule");
        assert_eq!(schedule[0].body.as_ref().unwrap()["base_revision"], 5);

        let sources = calendar_dry_run(&CalendarCmd::Sources)
            .expect("sources preview should build")
            .expect("sources should be dry-runnable");
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].method, "GET");
        assert_eq!(sources[0].path, "/api/calendar/sources");

        let feeds = calendar_dry_run(&CalendarCmd::Feeds {
            action: CalendarFeedCmd::List,
        })
        .expect("feed list preview should build")
        .expect("feed list should be dry-runnable");
        assert_eq!(feeds.len(), 1);
        assert_eq!(feeds[0].method, "GET");
        assert_eq!(feeds[0].path, "/api/calendar/feeds");
        let missing_end = CalendarCmd::Range {
            from: Some("today".to_string()),
            to: None,
            start: None,
            end: None,
            list_ids: None,
            include_done: None,
            include_feeds: None,
        };
        assert!(calendar_dry_run(&missing_end).is_err());

        for invalid in ["today", "2026-99-99", "2025-02-29", "2026-00-10"] {
            assert!(!is_iso_date(invalid), "{invalid} must be rejected");
        }
        assert!(is_iso_date("2026-12-26"));
        assert!(is_iso_date("2024-02-29"));
    }

    #[kramli_test_macros::test]
    fn range_dry_run_preserves_unresolved_phrases_and_encodes_query() {
        let requests = calendar_dry_run(&CalendarCmd::Range {
            from: Some("next Monday + tea".to_string()),
            to: Some("2026-12-31".to_string()),
            start: None,
            end: None,
            list_ids: Some(vec![4, 8]),
            include_done: Some(true),
            include_feeds: Some(false),
        })
        .expect("range preview should build")
        .expect("range should be dry-runnable");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(
            requests[0].path,
            "/api/calendar/range?from=next+Monday+%2B+tea&to=2026-12-31&list_ids=4%2C8&include_done=true&include_feeds=false&include_overdue=0"
        );
        assert_eq!(requests[0].body, None);
        assert!(!requests[0].path.contains("schedule/preview"));
    }

    #[kramli_test_macros::test]
    fn calendar_tool_schemas_cover_the_mcp_surface() {
        let tools = calendar_tools();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            names,
            vec![
                "calendar_range",
                "calendar_sources",
                "list_calendar_feeds",
                "create_calendar_feed",
                "update_calendar_feed",
                "delete_calendar_feed",
                "update_item_schedule"
            ]
        );
        assert!(tools.iter().all(|tool| {
            tool.get("inputSchema")
                .and_then(|schema| schema.get("additionalProperties"))
                == Some(&Value::Bool(false))
        }));
        let delete = tools
            .iter()
            .find(|tool| tool["name"] == "delete_calendar_feed")
            .expect("delete feed schema should exist");
        assert_eq!(
            delete["inputSchema"]["properties"]["confirmed"]["type"],
            "boolean"
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn human_calendar_output_handles_empty_and_populated_responses() {
        let (api, requests) = api_with_responses(vec![
            range_preview()[0].clone(),
            range_preview()[1].clone(),
            json!({"start": "2026-12-26", "end": "2026-12-26", "events": []}),
            json!({"sources": []}),
            json!({"feeds": []}),
            range_preview()[0].clone(),
            range_preview()[1].clone(),
            json!({"start": "2026-12-26", "end": "2026-12-26", "events": [{"date": "2026-12-26", "start_time": "09:00", "title": "Dentist", "kind": "item", "date_role": "planned", "list_name": "Family"}]}),
            json!({"sources": [{"id": "list:4", "kind": "list", "name": "Family", "enabled": true, "read_only": false}]}),
            json!({"feeds": [{"id": 3, "name": "Family", "url": "https://example.com/feed.ics", "enabled": true}]}),
            json!({"id": 3}),
            json!({"id": 3}),
            json!({"ok": true}),
            json!({"id": 72}),
        ])
        .await;
        let commands = vec![
            range_command(),
            CalendarCmd::Sources,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::List,
            },
            range_command(),
            CalendarCmd::Sources,
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::List,
            },
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Create {
                    url: "https://example.com/feed.ics".to_string(),
                    name: None,
                    color: None,
                },
            },
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Update {
                    id: 3,
                    name: Some("Renamed".to_string()),
                    url: None,
                    color: None,
                    enabled: None,
                },
            },
            CalendarCmd::Feeds {
                action: CalendarFeedCmd::Delete { id: 3, yes: true },
            },
            schedule_command(),
        ];
        for command in commands {
            let (value, output) = execute_calendar(&api, command)
                .await
                .expect("human output response should load");
            print_calendar_value(&value, output, false);
        }
        assert_eq!(requests.await.expect("server should finish").len(), 14);
    }
}
