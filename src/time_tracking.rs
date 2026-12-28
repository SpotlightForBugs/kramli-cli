use std::io::IsTerminal;
use std::sync::atomic::{AtomicU64, Ordering};

use clap::Subcommand;
use colored::Colorize;
use dialoguer::Confirm;
use serde_json::{json, Map, Value};

use crate::api::ApiClient;
use crate::config::Config;
use crate::i18n::{tr, tr_args};
use crate::schedule_text::is_iso_calendar_date;

const MAX_SESSION_SECONDS: i64 = 12 * 60 * 60;

#[derive(Clone, Debug, Subcommand)]
/// Focus session history, active timers and recording settings.
pub(crate) enum TimeCmd {
    /// List tracked focus sessions in an inclusive date range
    Sessions {
        /// First date (YYYY-MM-DD; defaults to today)
        #[arg(long)]
        from: Option<String>,
        /// Last date (YYYY-MM-DD; defaults to --from)
        #[arg(long)]
        to: Option<String>,
        /// Filter by work, short_break or long_break
        #[arg(long, value_parser = phase)]
        phase: Option<String>,
        /// Filter by positive item ID
        #[arg(long, value_parser = positive_id)]
        item_id: Option<i64>,
        /// Filter by positive list ID
        #[arg(long, value_parser = positive_id)]
        list_id: Option<i64>,
        /// Case-insensitive task/list text filter
        #[arg(long)]
        query: Option<String>,
    },
    /// Record a completed work session manually
    Log {
        /// Duration in whole seconds (1 to 43200)
        #[arg(long)]
        duration_seconds: i64,
        /// Linked positive item ID
        #[arg(long, value_parser = positive_id)]
        item_id: Option<i64>,
        /// Linked positive list ID
        #[arg(long, value_parser = positive_id)]
        list_id: Option<i64>,
        /// Task description
        #[arg(long)]
        task_text: Option<String>,
        /// Optional note
        #[arg(long)]
        note: Option<String>,
        /// Session phase (defaults to work)
        #[arg(long, value_parser = phase, default_value = "work")]
        phase: String,
        /// Session start (ISO timestamp)
        #[arg(long)]
        started_at: Option<String>,
        /// Session end (ISO timestamp)
        #[arg(long)]
        ended_at: Option<String>,
        /// Timer mode
        #[arg(long, value_parser = timer_mode)]
        timer_mode: Option<String>,
        /// Mark this as an interval session
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        intervals: Option<bool>,
        /// Idempotency key (1 to 160 characters)
        #[arg(long)]
        client_id: Option<String>,
    },
    /// Show tracked time for one item
    Item {
        #[arg(value_parser = positive_id)]
        item_id: i64,
    },
    /// Show the active recording, or null when no timer is active
    Active,
    /// Start a server-backed timer
    Start {
        /// Optional task description
        #[arg(long)]
        task_text: Option<String>,
        /// Linked positive item ID
        #[arg(long, value_parser = positive_id)]
        item_id: Option<i64>,
        /// Linked positive list ID
        #[arg(long, value_parser = positive_id)]
        list_id: Option<i64>,
        /// Optional note
        #[arg(long)]
        note: Option<String>,
        /// Timer mode (defaults to count_up)
        #[arg(long, value_parser = timer_mode, default_value = "count_up")]
        timer_mode: String,
        /// Start paused (migration only)
        #[arg(long)]
        paused: bool,
        /// Initial phase
        #[arg(long, value_parser = phase, default_value = "work")]
        phase: String,
        /// Original start time (migration only; must be in the past)
        #[arg(long)]
        started_at: Option<String>,
        /// Accumulated seconds in the current phase (migration only)
        #[arg(long, default_value = "0", value_parser = nonnegative_seconds)]
        active_seconds: i64,
        /// Accumulated work seconds (migration only)
        #[arg(long, value_parser = nonnegative_seconds)]
        work_seconds: Option<i64>,
        /// Completed pomodoro rounds (migration only)
        #[arg(long, default_value = "0", value_parser = nonnegative_seconds)]
        rounds_completed: i64,
        /// Pomodoro work minutes (1 to 180)
        #[arg(long, value_parser = minutes)]
        work_minutes: Option<i64>,
        /// Short-break minutes (1 to 180)
        #[arg(long, value_parser = minutes)]
        short_minutes: Option<i64>,
        /// Long-break minutes (1 to 180)
        #[arg(long, value_parser = minutes)]
        long_minutes: Option<i64>,
        /// Pomodoro rounds (1 to 12)
        #[arg(long, value_parser = rounds)]
        rounds: Option<i64>,
        /// Idempotency key (a random key is generated when omitted)
        #[arg(long)]
        client_id: Option<String>,
    },
    /// Pause an active recording
    Pause {
        #[arg(value_parser = positive_id)]
        recording_id: i64,
    },
    /// Resume a paused recording
    Resume {
        #[arg(value_parser = positive_id)]
        recording_id: i64,
    },
    /// Advance a recording to its next phase
    NextPhase {
        #[arg(value_parser = positive_id)]
        recording_id: i64,
        /// Explicit next phase; otherwise the server chooses it
        #[arg(long, value_parser = phase)]
        phase: Option<String>,
    },
    /// Stop a timer and save its work session
    Stop {
        #[arg(value_parser = positive_id)]
        recording_id: i64,
        /// Idempotency key for retrying a stop after a timeout
        #[arg(long)]
        client_id: Option<String>,
    },
    /// Discard a timer without saving a work session
    Discard {
        #[arg(value_parser = positive_id)]
        recording_id: i64,
        /// Confirm discard without an interactive prompt
        #[arg(long, alias = "confirm")]
        yes: bool,
    },
    /// Update a recorded session
    Update {
        #[arg(value_parser = positive_id)]
        session_id: i64,
        /// New duration in whole seconds (1 to 43200)
        #[arg(long)]
        duration_seconds: Option<i64>,
        /// New phase
        #[arg(long, value_parser = phase)]
        phase: Option<String>,
        /// New task description (empty clears it)
        #[arg(long)]
        task_text: Option<String>,
        /// New note (empty clears it)
        #[arg(long)]
        note: Option<String>,
        /// New session source
        #[arg(long, value_parser = session_source)]
        source: Option<String>,
        /// New start (ISO timestamp)
        #[arg(long)]
        started_at: Option<String>,
        /// New end (ISO timestamp)
        #[arg(long)]
        ended_at: Option<String>,
        /// Replace linked item ID
        #[arg(long, value_parser = positive_id)]
        item_id: Option<i64>,
        /// Replace linked list ID
        #[arg(long, value_parser = positive_id)]
        list_id: Option<i64>,
    },
    /// Delete a recorded session after confirmation
    Delete {
        #[arg(value_parser = positive_id)]
        session_id: i64,
        /// Confirm deletion without an interactive prompt
        #[arg(long, alias = "confirm")]
        yes: bool,
    },
    /// Show or update recording preferences
    Settings {
        /// Timer mode
        #[arg(long, value_parser = timer_mode)]
        timer_mode: Option<String>,
        /// Work minutes (1 to 180)
        #[arg(long, value_parser = minutes)]
        work_minutes: Option<i64>,
        /// Short-break minutes (1 to 180)
        #[arg(long, value_parser = minutes)]
        short_minutes: Option<i64>,
        /// Long-break minutes (1 to 180)
        #[arg(long, value_parser = minutes)]
        long_minutes: Option<i64>,
        /// Pomodoro rounds (1 to 12)
        #[arg(long, value_parser = rounds)]
        rounds: Option<i64>,
    },
    /// Find open tasks to link to a timer
    Suggestions {
        /// Search text (two or more characters finds matches)
        #[arg(long, default_value = "")]
        query: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TimeRequest {
    pub(crate) method: &'static str,
    pub(crate) path: String,
    pub(crate) body: Option<Value>,
}

#[derive(Clone, Copy)]
enum Output {
    Sessions,
    SessionSaved,
    Item,
    Active,
    Recording,
    RecordingDiscarded,
    SessionDeleted,
    Settings,
    Suggestions,
}

pub(crate) async fn run_time(command: TimeCmd, as_json: bool) -> Result<(), String> {
    validate_command(&command)?;
    confirm_destructive(&command, as_json)?;
    let api = ApiClient::new(&Config::load())?;
    let (value, output) = execute_time(&api, command).await?;
    print_time_value(&value, output, as_json);
    Ok(())
}

async fn execute_time(api: &ApiClient, command: TimeCmd) -> Result<(Value, Output), String> {
    let request = request_for(&command)?;
    let value = match (request.method, request.path.as_str()) {
        ("GET", path) if path.contains('?') => {
            let (base, query) = path.split_once('?').unwrap_or((path, ""));
            let pairs: Vec<(String, String)> = query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .map(|(key, value)| {
                    (
                        key.to_string(),
                        value
                            .replace('+', " ")
                            .replace("%20", " ")
                            .replace("%2C", ","),
                    )
                })
                .collect();
            let borrowed: Vec<(&str, &str)> = pairs
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            api.get_query(base, &borrowed).await?
        }
        ("GET", path) => api.get(path).await?,
        ("POST", path) => api.post(path, &request.body.unwrap_or(Value::Null)).await?,
        ("PATCH", path) => {
            api.patch_json(path, &request.body.unwrap_or(Value::Null))
                .await?
        }
        ("PUT", path) => api.put(path, &request.body.unwrap_or(Value::Null)).await?,
        ("DELETE", path) => api.delete(path).await?,
        _ => return Err(tr("time-invalid-request")),
    };
    let output = match command {
        TimeCmd::Sessions { .. } => Output::Sessions,
        TimeCmd::Log { .. } => Output::SessionSaved,
        TimeCmd::Item { .. } => Output::Item,
        TimeCmd::Active => Output::Active,
        TimeCmd::Start { .. }
        | TimeCmd::Pause { .. }
        | TimeCmd::Resume { .. }
        | TimeCmd::NextPhase { .. } => Output::Recording,
        TimeCmd::Stop { .. } => Output::SessionSaved,
        TimeCmd::Discard { .. } => Output::RecordingDiscarded,
        TimeCmd::Update { .. } => Output::SessionSaved,
        TimeCmd::Delete { .. } => Output::SessionDeleted,
        TimeCmd::Settings { .. } => Output::Settings,
        TimeCmd::Suggestions { .. } => Output::Suggestions,
    };
    Ok((value, output))
}

fn validate_command(command: &TimeCmd) -> Result<(), String> {
    request_for(command).map(|_| ())
}

fn request_for(command: &TimeCmd) -> Result<TimeRequest, String> {
    match command {
        TimeCmd::Sessions {
            from,
            to,
            phase,
            item_id,
            list_id,
            query,
        } => {
            if let Some(from) = from {
                validate_iso_date(from, "from")?;
            }
            if let Some(to) = to {
                validate_iso_date(to, "to")?;
            }
            if let (Some(from), Some(to)) = (from, to) {
                if from > to {
                    return Err(tr("time-range-invalid"));
                }
            }
            if let Some(phase) = phase {
                validate_phase(phase)?;
            }
            let mut query_parts = Vec::new();
            if let Some(from) = from {
                query_parts.push(("from", from.clone()));
            }
            if let Some(to) = to {
                query_parts.push(("to", to.clone()));
            }
            if let Some(phase) = phase {
                query_parts.push(("phase", phase.clone()));
            }
            if let Some(item_id) = item_id {
                query_parts.push(("item_id", positive(*item_id, "item_id")?.to_string()));
            }
            if let Some(list_id) = list_id {
                query_parts.push(("list_id", positive(*list_id, "list_id")?.to_string()));
            }
            if let Some(query) = query {
                query_parts.push(("q", bounded_text(query, 200, "query")?));
            }
            let borrowed: Vec<(&str, &str)> = query_parts
                .iter()
                .map(|(key, value)| (*key, value.as_str()))
                .collect();
            Ok(TimeRequest {
                method: "GET",
                path: crate::cli::dry_run_query_path("/focus/sessions", &borrowed),
                body: None,
            })
        }
        TimeCmd::Log {
            duration_seconds,
            item_id,
            list_id,
            task_text,
            note,
            phase,
            started_at,
            ended_at,
            timer_mode,
            intervals,
            client_id,
        } => {
            let mut body = Map::new();
            body.insert(
                "duration_seconds".into(),
                Value::from(session_seconds(*duration_seconds)?),
            );
            insert_optional_id(&mut body, "item_id", *item_id)?;
            insert_optional_id(&mut body, "list_id", *list_id)?;
            insert_optional_trimmed(&mut body, "task_text", task_text.clone(), 500)?;
            insert_optional_trimmed(&mut body, "note", note.clone(), 2000)?;
            body.insert("phase".into(), Value::String(validate_phase(phase)?.into()));
            insert_optional_trimmed(&mut body, "started_at", started_at.clone(), 80)?;
            insert_optional_trimmed(&mut body, "ended_at", ended_at.clone(), 80)?;
            if let Some(mode) = timer_mode {
                body.insert(
                    "timer_mode".into(),
                    Value::String(validate_timer_mode(mode)?.into()),
                );
            }
            if let Some(intervals) = intervals {
                body.insert("intervals".into(), Value::Bool(*intervals));
            }
            body.insert("source".into(), Value::String("manual".into()));
            insert_optional_client_id(&mut body, client_id.clone())?;
            Ok(TimeRequest {
                method: "POST",
                path: "/focus/sessions".into(),
                body: Some(Value::Object(body)),
            })
        }
        TimeCmd::Item { item_id } => Ok(TimeRequest {
            method: "GET",
            path: format!("/items/{}/time", positive(*item_id, "item_id")?),
            body: None,
        }),
        TimeCmd::Active => Ok(TimeRequest {
            method: "GET",
            path: "/focus/active".into(),
            body: None,
        }),
        TimeCmd::Start {
            task_text,
            item_id,
            list_id,
            note,
            timer_mode,
            paused,
            phase,
            started_at,
            active_seconds,
            work_seconds,
            rounds_completed,
            work_minutes,
            short_minutes,
            long_minutes,
            rounds,
            client_id,
        } => {
            let mut body = Map::new();
            body.insert(
                "client_id".into(),
                Value::String(match client_id {
                    Some(id) => validate_client_id(id)?,
                    None => new_client_id(),
                }),
            );
            insert_optional_trimmed(&mut body, "task_text", task_text.clone(), 500)?;
            insert_optional_id(&mut body, "item_id", *item_id)?;
            insert_optional_id(&mut body, "list_id", *list_id)?;
            insert_optional_trimmed(&mut body, "note", note.clone(), 2000)?;
            body.insert(
                "timer_mode".into(),
                Value::String(validate_timer_mode(timer_mode)?.into()),
            );
            body.insert(
                "status".into(),
                Value::String(if *paused { "paused" } else { "running" }.into()),
            );
            body.insert("phase".into(), Value::String(validate_phase(phase)?.into()));
            insert_optional_trimmed(&mut body, "started_at", started_at.clone(), 80)?;
            body.insert(
                "active_seconds".into(),
                Value::from(migration_seconds(*active_seconds, "active_seconds")?),
            );
            if let Some(work_seconds) = work_seconds {
                body.insert(
                    "work_seconds".into(),
                    Value::from(migration_seconds(*work_seconds, "work_seconds")?),
                );
            }
            body.insert(
                "rounds_completed".into(),
                Value::from(migration_seconds(*rounds_completed, "rounds_completed")?),
            );
            if let Some(intervals) =
                interval_config(*work_minutes, *short_minutes, *long_minutes, *rounds)?
            {
                body.insert("interval_config".into(), intervals);
            }
            Ok(TimeRequest {
                method: "POST",
                path: "/focus/active".into(),
                body: Some(Value::Object(body)),
            })
        }
        TimeCmd::Pause { recording_id } => Ok(recording_action(recording_id, "pause", None)?),
        TimeCmd::Resume { recording_id } => Ok(recording_action(recording_id, "resume", None)?),
        TimeCmd::NextPhase {
            recording_id,
            phase,
        } => {
            let body = if let Some(phase) = phase {
                json!({"phase": validate_phase(phase)?})
            } else {
                json!({})
            };
            Ok(recording_action(recording_id, "next-phase", Some(body))?)
        }
        TimeCmd::Stop {
            recording_id,
            client_id,
        } => {
            let body = if let Some(id) = client_id {
                json!({"client_id": validate_client_id(id)?})
            } else {
                json!({})
            };
            Ok(recording_action(recording_id, "stop", Some(body))?)
        }
        TimeCmd::Discard { recording_id, .. } => {
            Ok(recording_action(recording_id, "discard", Some(json!({})))?)
        }
        TimeCmd::Update {
            session_id,
            duration_seconds,
            phase,
            task_text,
            note,
            source,
            started_at,
            ended_at,
            item_id,
            list_id,
        } => {
            let mut body = Map::new();
            if let Some(seconds) = duration_seconds {
                body.insert(
                    "duration_seconds".into(),
                    Value::from(session_seconds(*seconds)?),
                );
            }
            if let Some(phase) = phase {
                body.insert("phase".into(), Value::String(validate_phase(phase)?.into()));
            }
            insert_optional_trimmed(&mut body, "task_text", task_text.clone(), 500)?;
            insert_optional_trimmed(&mut body, "note", note.clone(), 2000)?;
            if let Some(source) = source {
                body.insert(
                    "source".into(),
                    Value::String(validate_session_source(source)?.into()),
                );
            }
            insert_optional_trimmed(&mut body, "started_at", started_at.clone(), 80)?;
            insert_optional_trimmed(&mut body, "ended_at", ended_at.clone(), 80)?;
            insert_optional_id(&mut body, "item_id", *item_id)?;
            insert_optional_id(&mut body, "list_id", *list_id)?;
            if body.is_empty() {
                return Err(tr("time-no-changes"));
            }
            Ok(TimeRequest {
                method: "PATCH",
                path: format!("/focus/sessions/{}", positive(*session_id, "session_id")?),
                body: Some(Value::Object(body)),
            })
        }
        TimeCmd::Delete { session_id, .. } => Ok(TimeRequest {
            method: "DELETE",
            path: format!("/focus/sessions/{}", positive(*session_id, "session_id")?),
            body: None,
        }),
        TimeCmd::Settings {
            timer_mode,
            work_minutes,
            short_minutes,
            long_minutes,
            rounds,
        } => {
            let mut settings = Map::new();
            if let Some(mode) = timer_mode {
                settings.insert(
                    "timer_mode".into(),
                    Value::String(validate_timer_mode(mode)?.into()),
                );
            }
            insert_minutes(&mut settings, "work_minutes", *work_minutes)?;
            insert_minutes(&mut settings, "short_minutes", *short_minutes)?;
            insert_minutes(&mut settings, "long_minutes", *long_minutes)?;
            if let Some(rounds) = rounds {
                settings.insert("rounds".into(), Value::from(validate_rounds(*rounds)?));
            }
            if settings.is_empty() {
                return Ok(TimeRequest {
                    method: "GET",
                    path: "/focus/recording-settings".into(),
                    body: None,
                });
            }
            Ok(TimeRequest {
                method: "PUT",
                path: "/focus/recording-settings".into(),
                body: Some(json!({"settings": Value::Object(settings)})),
            })
        }
        TimeCmd::Suggestions { query } => Ok(TimeRequest {
            method: "GET",
            path: crate::cli::dry_run_query_path(
                "/focus/task-suggestions",
                &[("q", &bounded_text(query, 500, "query")?)],
            ),
            body: None,
        }),
    }
}

fn recording_action(
    recording_id: &i64,
    action: &str,
    body: Option<Value>,
) -> Result<TimeRequest, String> {
    Ok(TimeRequest {
        method: "POST",
        path: format!(
            "/focus/active/{}/{}",
            positive(*recording_id, "recording_id")?,
            action
        ),
        body: Some(body.unwrap_or_else(|| json!({}))),
    })
}

pub(crate) fn time_dry_run(
    command: &TimeCmd,
    make_request: impl FnOnce(&'static str, String, Option<Value>) -> crate::cli::DryRunRequest,
) -> Result<Vec<crate::cli::DryRunRequest>, String> {
    let request = request_for(command)?;
    Ok(vec![make_request(
        request.method,
        request.path,
        request.body,
    )])
}

pub(crate) fn time_tools() -> Vec<Value> {
    let id = |name: &str| (name.to_string(), json!({"type": "integer", "minimum": 1}));
    let text = |name: &str| (name.to_string(), json!({"type": "string"}));
    let bool_arg = |name: &str| (name.to_string(), json!({"type": "boolean"}));
    let schema = |properties: Map<String, Value>, required: &[&str]| {
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        })
    };
    vec![
        json!({
            "name": "list_focus_sessions",
            "description": tr("mcp-tool-list-focus-sessions"),
            "inputSchema": schema(Map::from_iter([
                text("from"), text("to"), text("phase"), id("item_id"), id("list_id"), text("query")
            ]), &[])
        }),
        json!({
            "name": "log_focus_session",
            "description": tr("mcp-tool-log-focus-session"),
            "inputSchema": schema(Map::from_iter([
                ("duration_seconds".into(), json!({"type": "integer", "minimum": 1, "maximum": MAX_SESSION_SECONDS})),
                id("item_id"), id("list_id"), text("task_text"), text("note"), text("phase"),
                text("started_at"), text("ended_at"), text("timer_mode"), bool_arg("intervals"), text("client_id")
            ]), &["duration_seconds"])
        }),
        json!({
            "name": "get_item_time_summary",
            "description": tr("mcp-tool-get-item-time-summary"),
            "inputSchema": schema(Map::from_iter([id("item_id")]), &["item_id"])
        }),
        json!({
            "name": "get_active_focus_recording",
            "description": tr("mcp-tool-get-active-focus-recording"),
            "inputSchema": empty_tool_schema()
        }),
        json!({
            "name": "start_focus_recording",
            "description": tr("mcp-tool-start-focus-recording"),
            "inputSchema": schema(Map::from_iter([
                text("task_text"), id("item_id"), id("list_id"), text("note"), text("timer_mode"),
                bool_arg("paused"), text("phase"), text("started_at"),
                ("active_seconds".into(), json!({"type": "integer", "minimum": 0, "maximum": MAX_SESSION_SECONDS})),
                ("work_seconds".into(), json!({"type": "integer", "minimum": 0, "maximum": MAX_SESSION_SECONDS})),
                ("rounds_completed".into(), json!({"type": "integer", "minimum": 0, "maximum": MAX_SESSION_SECONDS})),
                ("work_minutes".into(), json!({"type": "integer", "minimum": 1, "maximum": 180})),
                ("short_minutes".into(), json!({"type": "integer", "minimum": 1, "maximum": 180})),
                ("long_minutes".into(), json!({"type": "integer", "minimum": 1, "maximum": 180})),
                ("rounds".into(), json!({"type": "integer", "minimum": 1, "maximum": 12})),
                text("client_id")
            ]), &[])
        }),
        json!({
            "name": "pause_focus_recording",
            "description": tr("mcp-tool-pause-focus-recording"),
            "inputSchema": schema(Map::from_iter([id("recording_id")]), &["recording_id"])
        }),
        json!({
            "name": "resume_focus_recording",
            "description": tr("mcp-tool-resume-focus-recording"),
            "inputSchema": schema(Map::from_iter([id("recording_id")]), &["recording_id"])
        }),
        json!({
            "name": "next_focus_phase",
            "description": tr("mcp-tool-next-focus-phase"),
            "inputSchema": schema(Map::from_iter([id("recording_id"), text("phase")]), &["recording_id"])
        }),
        json!({
            "name": "stop_focus_recording",
            "description": tr("mcp-tool-stop-focus-recording"),
            "inputSchema": schema(Map::from_iter([id("recording_id"), text("client_id")]), &["recording_id"])
        }),
        json!({
            "name": "discard_focus_recording",
            "description": tr("mcp-tool-discard-focus-recording"),
            "inputSchema": schema(Map::from_iter([id("recording_id"), bool_arg("confirmed")]), &["recording_id", "confirmed"])
        }),
        json!({
            "name": "update_focus_session",
            "description": tr("mcp-tool-update-focus-session"),
            "inputSchema": schema(Map::from_iter([
                id("session_id"), ("duration_seconds".into(), json!({"type": "integer", "minimum": 1, "maximum": MAX_SESSION_SECONDS})),
                text("phase"), text("task_text"), text("note"), text("source"), text("started_at"),
                text("ended_at"), id("item_id"), id("list_id")
            ]), &["session_id"])
        }),
        json!({
            "name": "delete_focus_session",
            "description": tr("mcp-tool-delete-focus-session"),
            "inputSchema": schema(Map::from_iter([id("session_id"), bool_arg("confirmed")]), &["session_id", "confirmed"])
        }),
        json!({
            "name": "get_focus_recording_settings",
            "description": tr("mcp-tool-get-focus-recording-settings"),
            "inputSchema": empty_tool_schema()
        }),
        json!({
            "name": "update_focus_recording_settings",
            "description": tr("mcp-tool-update-focus-recording-settings"),
            "inputSchema": schema(Map::from_iter([
                text("timer_mode"),
                ("work_minutes".into(), json!({"type": "integer", "minimum": 1, "maximum": 180})),
                ("short_minutes".into(), json!({"type": "integer", "minimum": 1, "maximum": 180})),
                ("long_minutes".into(), json!({"type": "integer", "minimum": 1, "maximum": 180})),
                ("rounds".into(), json!({"type": "integer", "minimum": 1, "maximum": 12}))
            ]), &[])
        }),
        json!({
            "name": "suggest_focus_tasks",
            "description": tr("mcp-tool-suggest-focus-tasks"),
            "inputSchema": schema(Map::from_iter([text("query")]), &[])
        }),
    ]
}

fn empty_tool_schema() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

pub(crate) async fn dispatch_time_tool(
    api: &ApiClient,
    name: &str,
    args: &Map<String, Value>,
) -> Option<Result<Value, String>> {
    let command = match command_from_mcp(name, args) {
        Ok(Some(command)) => command,
        Ok(None) => return None,
        Err(error) => return Some(Err(error)),
    };
    Some(execute_time(api, command).await.map(|(value, _)| value))
}

fn command_from_mcp(name: &str, args: &Map<String, Value>) -> Result<Option<TimeCmd>, String> {
    let command = match name {
        "list_focus_sessions" => TimeCmd::Sessions {
            from: optional_mcp_string(args, "from")?,
            to: optional_mcp_string(args, "to")?,
            phase: optional_mcp_string(args, "phase")?,
            item_id: optional_mcp_id(args, "item_id")?,
            list_id: optional_mcp_id(args, "list_id")?,
            query: optional_mcp_string(args, "query")?,
        },
        "log_focus_session" => TimeCmd::Log {
            duration_seconds: required_mcp_i64(args, "duration_seconds")?,
            item_id: optional_mcp_id(args, "item_id")?,
            list_id: optional_mcp_id(args, "list_id")?,
            task_text: optional_mcp_string(args, "task_text")?,
            note: optional_mcp_string(args, "note")?,
            phase: optional_mcp_string(args, "phase")?.unwrap_or_else(|| "work".into()),
            started_at: optional_mcp_string(args, "started_at")?,
            ended_at: optional_mcp_string(args, "ended_at")?,
            timer_mode: optional_mcp_string(args, "timer_mode")?,
            intervals: optional_mcp_bool(args, "intervals")?,
            client_id: optional_mcp_string(args, "client_id")?,
        },
        "get_item_time_summary" => TimeCmd::Item {
            item_id: required_mcp_id(args, "item_id")?,
        },
        "get_active_focus_recording" => TimeCmd::Active,
        "start_focus_recording" => TimeCmd::Start {
            task_text: optional_mcp_string(args, "task_text")?,
            item_id: optional_mcp_id(args, "item_id")?,
            list_id: optional_mcp_id(args, "list_id")?,
            note: optional_mcp_string(args, "note")?,
            timer_mode: optional_mcp_string(args, "timer_mode")?
                .unwrap_or_else(|| "count_up".into()),
            paused: optional_mcp_bool(args, "paused")?.unwrap_or(false),
            phase: optional_mcp_string(args, "phase")?.unwrap_or_else(|| "work".into()),
            started_at: optional_mcp_string(args, "started_at")?,
            active_seconds: optional_mcp_i64(args, "active_seconds")?.unwrap_or(0),
            work_seconds: optional_mcp_i64(args, "work_seconds")?,
            rounds_completed: optional_mcp_i64(args, "rounds_completed")?.unwrap_or(0),
            work_minutes: optional_mcp_i64(args, "work_minutes")?,
            short_minutes: optional_mcp_i64(args, "short_minutes")?,
            long_minutes: optional_mcp_i64(args, "long_minutes")?,
            rounds: optional_mcp_i64(args, "rounds")?,
            client_id: optional_mcp_string(args, "client_id")?,
        },
        "pause_focus_recording" => TimeCmd::Pause {
            recording_id: required_mcp_id(args, "recording_id")?,
        },
        "resume_focus_recording" => TimeCmd::Resume {
            recording_id: required_mcp_id(args, "recording_id")?,
        },
        "next_focus_phase" => TimeCmd::NextPhase {
            recording_id: required_mcp_id(args, "recording_id")?,
            phase: optional_mcp_string(args, "phase")?,
        },
        "stop_focus_recording" => TimeCmd::Stop {
            recording_id: required_mcp_id(args, "recording_id")?,
            client_id: optional_mcp_string(args, "client_id")?,
        },
        "discard_focus_recording" => {
            if optional_mcp_bool(args, "confirmed")? != Some(true) {
                return Err(tr("mcp-discard-focus-confirmation-required"));
            }
            TimeCmd::Discard {
                recording_id: required_mcp_id(args, "recording_id")?,
                yes: true,
            }
        }
        "update_focus_session" => TimeCmd::Update {
            session_id: required_mcp_id(args, "session_id")?,
            duration_seconds: optional_mcp_i64(args, "duration_seconds")?,
            phase: optional_mcp_string(args, "phase")?,
            task_text: optional_mcp_string(args, "task_text")?,
            note: optional_mcp_string(args, "note")?,
            source: optional_mcp_string(args, "source")?,
            started_at: optional_mcp_string(args, "started_at")?,
            ended_at: optional_mcp_string(args, "ended_at")?,
            item_id: optional_mcp_id(args, "item_id")?,
            list_id: optional_mcp_id(args, "list_id")?,
        },
        "delete_focus_session" => {
            if optional_mcp_bool(args, "confirmed")? != Some(true) {
                return Err(tr("mcp-delete-focus-confirmation-required"));
            }
            TimeCmd::Delete {
                session_id: required_mcp_id(args, "session_id")?,
                yes: true,
            }
        }
        "get_focus_recording_settings" => TimeCmd::Settings {
            timer_mode: None,
            work_minutes: None,
            short_minutes: None,
            long_minutes: None,
            rounds: None,
        },
        "update_focus_recording_settings" => TimeCmd::Settings {
            timer_mode: optional_mcp_string(args, "timer_mode")?,
            work_minutes: optional_mcp_i64(args, "work_minutes")?,
            short_minutes: optional_mcp_i64(args, "short_minutes")?,
            long_minutes: optional_mcp_i64(args, "long_minutes")?,
            rounds: optional_mcp_i64(args, "rounds")?,
        },
        "suggest_focus_tasks" => TimeCmd::Suggestions {
            query: optional_mcp_string(args, "query")?.unwrap_or_default(),
        },
        _ => return Ok(None),
    };
    Ok(Some(command))
}

fn interval_config(
    work_minutes: Option<i64>,
    short_minutes: Option<i64>,
    long_minutes: Option<i64>,
    rounds: Option<i64>,
) -> Result<Option<Value>, String> {
    let mut config = Map::new();
    insert_minutes(&mut config, "work_minutes", work_minutes)?;
    insert_minutes(&mut config, "short_minutes", short_minutes)?;
    insert_minutes(&mut config, "long_minutes", long_minutes)?;
    if let Some(rounds) = rounds {
        config.insert("rounds".into(), Value::from(validate_rounds(rounds)?));
    }
    if config.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Value::Object(config)))
    }
}

fn insert_optional_id(
    body: &mut Map<String, Value>,
    key: &str,
    value: Option<i64>,
) -> Result<(), String> {
    if let Some(id) = value {
        body.insert(key.into(), Value::from(positive(id, key)?));
    }
    Ok(())
}

fn insert_optional_trimmed(
    body: &mut Map<String, Value>,
    key: &str,
    value: Option<String>,
    max_chars: usize,
) -> Result<(), String> {
    if let Some(value) = value {
        body.insert(
            key.into(),
            Value::String(bounded_text(&value, max_chars, key)?),
        );
    }
    Ok(())
}

fn insert_optional_client_id(
    body: &mut Map<String, Value>,
    client_id: Option<String>,
) -> Result<(), String> {
    if let Some(id) = client_id {
        body.insert("client_id".into(), Value::String(validate_client_id(&id)?));
    }
    Ok(())
}

fn insert_minutes(
    body: &mut Map<String, Value>,
    key: &str,
    value: Option<i64>,
) -> Result<(), String> {
    if let Some(minutes) = value {
        body.insert(key.into(), Value::from(validate_minutes(minutes, key)?));
    }
    Ok(())
}

fn positive_id(raw: &str) -> Result<i64, String> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| tr_args("mcp-argument-must-int", &[("name", "id".into())]))
        .and_then(|id| positive(id, "id"))
}

fn positive(id: i64, name: &str) -> Result<i64, String> {
    if id <= 0 {
        return Err(tr_args("mcp-argument-positive", &[("name", name.into())]));
    }
    Ok(id)
}

fn session_seconds(seconds: i64) -> Result<i64, String> {
    if !(1..=MAX_SESSION_SECONDS).contains(&seconds) {
        return Err(tr_args(
            "time-duration-invalid",
            &[("max", MAX_SESSION_SECONDS.to_string())],
        ));
    }
    Ok(seconds)
}

fn migration_seconds(seconds: i64, name: &str) -> Result<i64, String> {
    if !(0..=MAX_SESSION_SECONDS).contains(&seconds) {
        return Err(tr_args("time-seconds-invalid", &[("name", name.into())]));
    }
    Ok(seconds)
}

fn nonnegative_seconds(raw: &str) -> Result<i64, String> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| tr_args("mcp-argument-must-int", &[("name", "seconds".into())]))
        .and_then(|value| migration_seconds(value, "seconds"))
}

fn validate_minutes(minutes: i64, name: &str) -> Result<i64, String> {
    if !(1..=180).contains(&minutes) {
        return Err(tr_args("time-minutes-invalid", &[("name", name.into())]));
    }
    Ok(minutes)
}

fn minutes(raw: &str) -> Result<i64, String> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| tr_args("mcp-argument-must-int", &[("name", "minutes".into())]))
        .and_then(|value| validate_minutes(value, "minutes"))
}

fn validate_rounds(rounds: i64) -> Result<i64, String> {
    if !(1..=12).contains(&rounds) {
        return Err(tr("time-rounds-invalid"));
    }
    Ok(rounds)
}

fn rounds(raw: &str) -> Result<i64, String> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| tr_args("mcp-argument-must-int", &[("name", "rounds".into())]))
        .and_then(validate_rounds)
}

fn phase(raw: &str) -> Result<String, String> {
    match raw {
        "work" | "short_break" | "long_break" => Ok(raw.to_string()),
        _ => Err(tr("time-phase-invalid")),
    }
}

fn validate_phase(value: &str) -> Result<&str, String> {
    if matches!(value, "work" | "short_break" | "long_break") {
        Ok(value)
    } else {
        Err(tr("time-phase-invalid"))
    }
}

fn timer_mode(raw: &str) -> Result<String, String> {
    validate_timer_mode(raw).map(str::to_string)
}

fn validate_timer_mode(value: &str) -> Result<&str, String> {
    if matches!(value, "count_up" | "countdown") {
        Ok(value)
    } else {
        Err(tr("time-mode-invalid"))
    }
}

fn session_source(raw: &str) -> Result<String, String> {
    validate_session_source(raw).map(str::to_string)
}

fn validate_session_source(value: &str) -> Result<&str, String> {
    if matches!(value, "timer" | "pomodoro" | "manual" | "auto") {
        Ok(value)
    } else {
        Err(tr("time-source-invalid"))
    }
}

fn validate_iso_date(value: &str, name: &str) -> Result<(), String> {
    if is_iso_calendar_date(value) {
        Ok(())
    } else {
        Err(tr_args("calendar-date-invalid", &[("name", name.into())]))
    }
}

fn bounded_text(value: &str, max_chars: usize, name: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.chars().count() > max_chars {
        return Err(tr_args(
            "time-text-too-long",
            &[("name", name.into()), ("max", max_chars.to_string())],
        ));
    }
    Ok(trimmed.into())
}

fn validate_client_id(value: &str) -> Result<String, String> {
    let trimmed = bounded_text(value, 160, "client_id")?;
    if trimmed.is_empty() {
        return Err(tr("time-client-id-required"));
    }
    Ok(trimmed)
}

fn new_client_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_nanos());
    format!("cli-{}-{nanos}-{sequence}", std::process::id())
}

fn confirm_destructive(command: &TimeCmd, as_json: bool) -> Result<(), String> {
    let (id, discard) = match command {
        TimeCmd::Discard { recording_id, yes } => (*recording_id, *yes),
        TimeCmd::Delete { session_id, yes } => (*session_id, *yes),
        _ => return Ok(()),
    };
    if !discard && !as_json && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        let confirmed = Confirm::new()
            .with_prompt(tr_args("time-delete-confirm", &[("id", id.to_string())]))
            .default(false)
            .interact()
            .map_err(|error| tr_args("cli-input-error", &[("error", error.to_string())]))?;
        if confirmed {
            return Ok(());
        }
    }
    if discard {
        return Ok(());
    }
    Err(tr("time-delete-confirmation-required"))
}

fn print_time_value(value: &Value, output: Output, as_json: bool) {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_default()
        );
        return;
    }
    match output {
        Output::Sessions => print_sessions(value),
        Output::Item => print_item_summary(value),
        Output::Active | Output::Recording => print_recording(value),
        Output::SessionSaved => println!("{} {}", "✓".green(), tr("time-session-saved")),
        Output::RecordingDiscarded => {
            println!("{} {}", "✓".green(), tr("time-recording-discarded"))
        }
        Output::SessionDeleted => println!("{} {}", "✓".green(), tr("time-session-deleted")),
        Output::Settings => print_settings(value),
        Output::Suggestions => print_suggestions(value),
    }
}

fn print_sessions(value: &Value) {
    let total = value
        .get("total_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    println!("{} ({total}s)", tr("time-total"));
    for session in value
        .get("sessions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        print_session(&session);
    }
}

fn print_item_summary(value: &Value) {
    let total = value
        .get("total_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    println!("{} ({total}s)", tr("time-total"));
    for session in value
        .get("sessions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        print_session(&session);
    }
}

fn print_session(session: &Value) {
    let id = session.get("id").and_then(Value::as_i64).unwrap_or(0);
    let task = session
        .get("task_text")
        .and_then(Value::as_str)
        .unwrap_or("-");
    let date = session.get("date").and_then(Value::as_str).unwrap_or("");
    let start = session
        .get("start_time")
        .and_then(Value::as_str)
        .unwrap_or("");
    let end = session
        .get("end_time")
        .and_then(Value::as_str)
        .unwrap_or("");
    let phase = session
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or("work");
    let seconds = session
        .get("duration_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    println!("#{id}\t{task}\t{date} {start}-{end}\t{phase}\t{seconds}s");
}

fn print_recording(value: &Value) {
    let recording = value.get("recording").unwrap_or(value);
    if recording.is_null() {
        println!("{}", tr("time-no-active"));
        return;
    }
    print_session(recording);
    let status = recording
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("running");
    let elapsed = recording
        .get("elapsed_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    println!("{status}\t{elapsed}s");
}

fn print_settings(value: &Value) {
    let settings = value.get("settings").unwrap_or(value);
    let mode = settings
        .get("timer_mode")
        .and_then(Value::as_str)
        .unwrap_or("count_up");
    let work = settings
        .get("work_minutes")
        .and_then(Value::as_i64)
        .unwrap_or(25);
    let short = settings
        .get("short_minutes")
        .and_then(Value::as_i64)
        .unwrap_or(5);
    let long = settings
        .get("long_minutes")
        .and_then(Value::as_i64)
        .unwrap_or(15);
    let rounds = settings.get("rounds").and_then(Value::as_i64).unwrap_or(4);
    println!("{mode}\twork={work}m\tshort={short}m\tlong={long}m\trounds={rounds}");
}

fn print_suggestions(value: &Value) {
    for (key, heading) in [
        ("suggestions", "time-suggested-tasks"),
        ("recent_tasks", "time-recent-tasks"),
    ] {
        let tasks = value
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if tasks.is_empty() {
            continue;
        }
        println!("{}", tr(heading));
        for task in tasks {
            let id = task.get("item_id").and_then(Value::as_i64).unwrap_or(0);
            let title = task.get("title").and_then(Value::as_str).unwrap_or("-");
            let list = task.get("list_name").and_then(Value::as_str).unwrap_or("-");
            println!("#{id}\t{title}\t{list}");
        }
    }
    if value.get("empty_state").and_then(Value::as_str).is_some() {
        println!("{}", tr("time-no-suggestions"));
    }
}

fn optional_mcp_i64(args: &Map<String, Value>, name: &str) -> Result<Option<i64>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value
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

fn required_mcp_i64(args: &Map<String, Value>, name: &str) -> Result<i64, String> {
    optional_mcp_i64(args, name)?
        .ok_or_else(|| tr_args("mcp-required-argument", &[("name", name.into())]))
}

fn optional_mcp_id(args: &Map<String, Value>, name: &str) -> Result<Option<i64>, String> {
    optional_mcp_i64(args, name)?
        .map(|id| positive(id, name))
        .transpose()
}

fn required_mcp_id(args: &Map<String, Value>, name: &str) -> Result<i64, String> {
    optional_mcp_id(args, name)?
        .ok_or_else(|| tr_args("mcp-required-argument", &[("name", name.into())]))
}

fn optional_mcp_string(args: &Map<String, Value>, name: &str) -> Result<Option<String>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(tr_args(
            "mcp-argument-must-string",
            &[("name", name.into())],
        )),
    }
}

fn optional_mcp_bool(args: &Map<String, Value>, name: &str) -> Result<Option<bool>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        _ => Err(tr_args("mcp-argument-must-bool", &[("name", name.into())])),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::test_env::register_mock_server;

    async fn api_with_responses(
        responses: Vec<Value>,
    ) -> (ApiClient, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let base_url = format!("http://{address}");
        let ready = register_mock_server(base_url.clone());
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 8192];
                let expected_length = loop {
                    let read = stream.read(&mut chunk).await.unwrap();
                    assert!(read > 0);
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(header_end) = buffer.windows(4).position(|part| part == b"\r\n\r\n")
                    {
                        let headers = String::from_utf8_lossy(&buffer[..header_end]);
                        let content_length = headers
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(str::to_string)
                            })
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        break header_end + 4 + content_length;
                    }
                };
                while buffer.len() < expected_length {
                    let read = stream.read(&mut chunk).await.unwrap();
                    buffer.extend_from_slice(&chunk[..read]);
                }
                requests.push(String::from_utf8(buffer).unwrap());
                let body = response.to_string();
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(headers.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            }
            requests
        });
        (ApiClient::for_tests(&base_url), handle)
    }

    fn start_command() -> TimeCmd {
        TimeCmd::Start {
            task_text: Some("Review report".into()),
            item_id: Some(72),
            list_id: Some(7),
            note: Some("Quiet work".into()),
            timer_mode: "countdown".into(),
            paused: true,
            phase: "work".into(),
            started_at: Some("2026-12-28T10:00:00+01:00".into()),
            active_seconds: 300,
            work_seconds: Some(300),
            rounds_completed: 1,
            work_minutes: Some(50),
            short_minutes: Some(10),
            long_minutes: Some(20),
            rounds: Some(3),
            client_id: Some("timer-test".into()),
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn timer_start_pause_resume_next_phase_and_stop_use_real_contract() {
        let (api, requests) = api_with_responses(vec![
            json!({"recording": {"id": 4, "status": "paused", "elapsed_seconds": 300}}),
            json!({"recording": {"id": 4, "status": "paused"}}),
            json!({"recording": {"id": 4, "status": "running"}}),
            json!({"recording": {"id": 4, "phase": "short_break"}}),
            json!({"ok": true, "session": {"id": 9, "duration_seconds": 300}}),
            json!({"recording": null}),
        ])
        .await;
        let (recording, _) = execute_time(&api, start_command()).await.unwrap();
        assert_eq!(recording["recording"]["id"], 4);
        execute_time(&api, TimeCmd::Pause { recording_id: 4 })
            .await
            .unwrap();
        execute_time(&api, TimeCmd::Resume { recording_id: 4 })
            .await
            .unwrap();
        execute_time(
            &api,
            TimeCmd::NextPhase {
                recording_id: 4,
                phase: None,
            },
        )
        .await
        .unwrap();
        execute_time(
            &api,
            TimeCmd::Stop {
                recording_id: 4,
                client_id: Some("timer-test".into()),
            },
        )
        .await
        .unwrap();
        let (active, _) = execute_time(&api, TimeCmd::Active).await.unwrap();
        assert!(active["recording"].is_null());

        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 6);
        assert!(requests[0].starts_with("POST /api/focus/active "));
        let start_body: Value =
            serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(start_body["client_id"], "timer-test");
        assert_eq!(start_body["status"], "paused");
        assert_eq!(
            start_body["interval_config"],
            json!({"work_minutes": 50, "short_minutes": 10, "long_minutes": 20, "rounds": 3})
        );
        assert!(requests[1].starts_with("POST /api/focus/active/4/pause "));
        assert!(requests[2].starts_with("POST /api/focus/active/4/resume "));
        assert!(requests[3].starts_with("POST /api/focus/active/4/next-phase "));
        assert!(requests[4].starts_with("POST /api/focus/active/4/stop "));
        assert!(requests[5].starts_with("GET /api/focus/active "));
    }

    #[kramli_test_macros::tokio_test]
    async fn session_log_summary_update_delete_and_settings_use_shared_execution() {
        let (api, requests) = api_with_responses(vec![
            json!({"sessions": [{"id": 1, "task_text": "Review"}], "total_seconds": 1500}),
            json!({"id": 1, "session": {"id": 1, "duration_seconds": 1500}}),
            json!({"item_id": 72, "total_seconds": 1500, "sessions": []}),
            json!({"ok": true, "session": {"id": 1, "duration_seconds": 1800}}),
            json!({"ok": true}),
            json!({"settings": {"timer_mode": "countdown", "work_minutes": 50}}),
            json!({"suggestions": [{"item_id": 72, "title": "Review"}], "recent_tasks": []}),
        ])
        .await;
        execute_time(
            &api,
            TimeCmd::Sessions {
                from: Some("2026-12-01".into()),
                to: Some("2026-12-28".into()),
                phase: Some("work".into()),
                item_id: Some(72),
                list_id: Some(7),
                query: Some("Review".into()),
            },
        )
        .await
        .unwrap();
        execute_time(
            &api,
            TimeCmd::Log {
                duration_seconds: 1500,
                item_id: Some(72),
                list_id: Some(7),
                task_text: Some("Review".into()),
                note: Some("Focused".into()),
                phase: "work".into(),
                started_at: None,
                ended_at: None,
                timer_mode: Some("count_up".into()),
                intervals: Some(true),
                client_id: Some("manual-test".into()),
            },
        )
        .await
        .unwrap();
        execute_time(&api, TimeCmd::Item { item_id: 72 })
            .await
            .unwrap();
        execute_time(
            &api,
            TimeCmd::Update {
                session_id: 1,
                duration_seconds: Some(1800),
                phase: None,
                task_text: None,
                note: Some("Corrected".into()),
                source: Some("manual".into()),
                started_at: None,
                ended_at: None,
                item_id: None,
                list_id: None,
            },
        )
        .await
        .unwrap();
        execute_time(
            &api,
            TimeCmd::Delete {
                session_id: 1,
                yes: true,
            },
        )
        .await
        .unwrap();
        execute_time(
            &api,
            TimeCmd::Settings {
                timer_mode: Some("countdown".into()),
                work_minutes: Some(50),
                short_minutes: None,
                long_minutes: None,
                rounds: None,
            },
        )
        .await
        .unwrap();
        execute_time(
            &api,
            TimeCmd::Suggestions {
                query: "Review".into(),
            },
        )
        .await
        .unwrap();

        let requests = requests.await.unwrap();
        assert!(requests[0].starts_with("GET /api/focus/sessions?from=2026-12-01&to=2026-12-28&phase=work&item_id=72&list_id=7&q=Review "));
        assert!(requests[1].starts_with("POST /api/focus/sessions "));
        assert!(requests[2].starts_with("GET /api/items/72/time "));
        assert!(requests[3].starts_with("PATCH /api/focus/sessions/1 "));
        assert!(requests[4].starts_with("DELETE /api/focus/sessions/1 "));
        assert!(requests[5].starts_with("PUT /api/focus/recording-settings "));
        assert!(requests[6].starts_with("GET /api/focus/task-suggestions?q=Review "));
    }

    #[kramli_test_macros::tokio_test]
    async fn mcp_schemas_dispatch_and_destructive_guards_match_backend_contract() {
        let tools = time_tools();
        assert_eq!(tools.len(), 15);
        assert!(dispatch_time_tool(
            &ApiClient::for_tests("http://127.0.0.1:1"),
            "not_a_timer_tool",
            &Map::new()
        )
        .await
        .is_none());
        let error = command_from_mcp(
            "discard_focus_recording",
            &Map::from_iter([("recording_id".into(), json!(4))]),
        )
        .unwrap_err();
        assert!(error.contains("confirm") || error.contains("bestät") || !error.is_empty());
        let command = command_from_mcp(
            "start_focus_recording",
            &Map::from_iter([
                ("task_text".into(), json!("Review")),
                ("work_minutes".into(), json!(50)),
            ]),
        )
        .unwrap()
        .unwrap();
        let request = request_for(&command).unwrap();
        assert_eq!(request.path, "/focus/active");
        assert_eq!(request.body.unwrap()["interval_config"]["work_minutes"], 50);
        let command = command_from_mcp("get_focus_recording_settings", &Map::new())
            .unwrap()
            .unwrap();
        assert_eq!(request_for(&command).unwrap().method, "GET");
    }

    #[kramli_test_macros::test]
    fn request_builders_validate_ranges_shapes_and_dry_run_without_network() {
        let request = request_for(&TimeCmd::Log {
            duration_seconds: 3600,
            item_id: Some(72),
            list_id: Some(7),
            task_text: Some("Review".into()),
            note: None,
            phase: "work".into(),
            started_at: Some("2026-12-28T09:00:00Z".into()),
            ended_at: Some("2026-12-28T10:00:00Z".into()),
            timer_mode: Some("count_up".into()),
            intervals: Some(true),
            client_id: Some("log-test".into()),
        })
        .unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.body.unwrap()["duration_seconds"], 3600);
        assert!(request_for(&TimeCmd::Log {
            duration_seconds: 0,
            item_id: None,
            list_id: None,
            task_text: None,
            note: None,
            phase: "work".into(),
            started_at: None,
            ended_at: None,
            timer_mode: None,
            intervals: None,
            client_id: None,
        })
        .is_err());
        assert!(request_for(&TimeCmd::Sessions {
            from: Some("not-a-date".into()),
            to: None,
            phase: None,
            item_id: None,
            list_id: None,
            query: None,
        })
        .is_err());
        assert!(request_for(&TimeCmd::Settings {
            timer_mode: Some("forever".into()),
            work_minutes: None,
            short_minutes: None,
            long_minutes: None,
            rounds: None,
        })
        .is_err());
        assert!(request_for(&TimeCmd::Suggestions { query: "ab".into() }).is_ok());
        let preview = time_dry_run(&TimeCmd::Active, |method, path, body| {
            crate::cli::DryRunRequest {
                method: method.into(),
                path,
                body,
            }
        })
        .unwrap();
        assert_eq!(preview[0].method, "GET");
        assert_eq!(preview[0].path, "/focus/active");
    }

    #[kramli_test_macros::tokio_test]
    async fn configured_cli_entrypoint_and_human_output_cover_all_timer_surfaces() {
        let (api, requests) = api_with_responses(vec![
            json!({"sessions": [{"id": 1, "task_text": "Review", "date": "2026-12-28", "start_time": "09:00", "end_time": "09:25", "duration_seconds": 1500}], "total_seconds": 1500}),
            json!({"id": 1, "session": {"id": 1}}),
            json!({"item_id": 72, "total_seconds": 1500, "sessions": []}),
            json!({"recording": null}),
            json!({"recording": {"id": 4, "status": "paused"}}),
            json!({"recording": {"id": 4, "status": "paused"}}),
            json!({"recording": {"id": 4, "status": "running"}}),
            json!({"recording": {"id": 4, "phase": "short_break"}}),
            json!({"ok": true, "session": {"id": 1}}),
            json!({"ok": true}),
            json!({"ok": true, "session": {"id": 1}}),
            json!({"ok": true}),
            json!({"settings": {"timer_mode": "countdown", "work_minutes": 50, "short_minutes": 10, "long_minutes": 20, "rounds": 3}}),
            json!({"suggestions": [{"item_id": 72, "title": "Review", "list_name": "Work"}], "recent_tasks": [{"item_id": 73, "title": "Other", "list_name": "Work"}], "empty_state": "no_matches"}),
        ]).await;
        let base_url = api.base_url_for_tests().to_string();
        crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                run_time(
                    TimeCmd::Sessions {
                        from: None,
                        to: None,
                        phase: None,
                        item_id: None,
                        list_id: None,
                        query: None,
                    },
                    false,
                )
                .await
                .unwrap();
                run_time(
                    TimeCmd::Log {
                        duration_seconds: 1500,
                        item_id: None,
                        list_id: None,
                        task_text: None,
                        note: None,
                        phase: "work".into(),
                        started_at: None,
                        ended_at: None,
                        timer_mode: None,
                        intervals: None,
                        client_id: None,
                    },
                    false,
                )
                .await
                .unwrap();
                run_time(TimeCmd::Item { item_id: 72 }, false)
                    .await
                    .unwrap();
                run_time(TimeCmd::Active, false).await.unwrap();
                run_time(start_command(), false).await.unwrap();
                run_time(TimeCmd::Pause { recording_id: 4 }, false)
                    .await
                    .unwrap();
                run_time(TimeCmd::Resume { recording_id: 4 }, false)
                    .await
                    .unwrap();
                run_time(
                    TimeCmd::NextPhase {
                        recording_id: 4,
                        phase: None,
                    },
                    false,
                )
                .await
                .unwrap();
                run_time(
                    TimeCmd::Stop {
                        recording_id: 4,
                        client_id: None,
                    },
                    false,
                )
                .await
                .unwrap();
                run_time(
                    TimeCmd::Discard {
                        recording_id: 4,
                        yes: true,
                    },
                    false,
                )
                .await
                .unwrap();
                run_time(
                    TimeCmd::Update {
                        session_id: 1,
                        duration_seconds: Some(1800),
                        phase: None,
                        task_text: None,
                        note: None,
                        source: None,
                        started_at: None,
                        ended_at: None,
                        item_id: None,
                        list_id: None,
                    },
                    false,
                )
                .await
                .unwrap();
                run_time(
                    TimeCmd::Delete {
                        session_id: 1,
                        yes: true,
                    },
                    false,
                )
                .await
                .unwrap();
                run_time(
                    TimeCmd::Settings {
                        timer_mode: None,
                        work_minutes: None,
                        short_minutes: None,
                        long_minutes: None,
                        rounds: None,
                    },
                    false,
                )
                .await
                .unwrap();
                run_time(
                    TimeCmd::Suggestions {
                        query: "Review".into(),
                    },
                    true,
                )
                .await
                .unwrap();
            },
        )
        .await;
        assert_eq!(requests.await.unwrap().len(), 14);
    }
}
