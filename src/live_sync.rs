//! Socket.IO live updates over a single authenticated WebSocket.
//!
//! The client uses Engine.IO 4 with WebSocket transport only; it never polls.
//! Call [`LiveSyncClient::spawn`] on a Tokio runtime, consume its event
//! receiver in the TUI, and use [`LiveSyncClient::subscribe`] as lists open.
//! Subscriptions requested before or during connection are remembered and
//! replayed after every reconnect.
//!
//! Authentication is sent only as the `X-API-Key` WebSocket upgrade header,
//! never in the URL or Socket.IO event payload. The supplied backend
//! (`app/sync.py`) also supports `auth.session_token`, Firebase tokens, and
//! the CLI `X-API-Key` handshake used by this client.
//!
//! Optimistic UI updates should be reconciled from the retained event payload:
//! `item:created` and `item:updated` normally include a complete `item`, while
//! toggles, progress changes, deletion and bulk changes contain partial data.
//! Refresh the affected list when a partial payload cannot reconcile local
//! state. This module does not queue offline writes.

use std::collections::BTreeSet;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{header::ORIGIN, HeaderValue};
use tokio_tungstenite::tungstenite::Message;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(90);
const CLIENT_PING_INTERVAL: Duration = Duration::from_secs(20);
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_secs(1);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(30);

/// TUI command to join or leave a backend `list:<list_id>` room.
///
/// Sending this through [`LiveSyncClient::subscription_sender`] allows the TUI
/// to move subscriptions without owning the WebSocket writer. Commands sent
/// while disconnected take effect on the next successful Socket.IO handshake.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LiveSubscription {
    /// Emit Socket.IO `join_list` with `{"list_id": list_id}`.
    Join(i64),
    /// Emit Socket.IO `leave_list` with `{"list_id": list_id}`.
    Leave(i64),
}

/// A live update, including the unmodified Socket.IO payload for reconciliation.
///
/// `event_type` is the exact backend name (for example `item:updated`).
/// `payload` is the second array element of the Socket.IO `42[...]` packet.
/// `raw` is the complete parsed `["event", payload]` array. Unknown backend
/// events are retained as [`LiveEvent::Other`] instead of being discarded.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(crate) enum LiveEvent {
    /// The user's list overview, list metadata, or membership needs reconciliation.
    ListsChanged {
        /// Affected list, absent for a general `lists:changed` refresh.
        list_id: Option<i64>,
        /// `list:updated` exposes its top-level metadata object here.
        list: Option<Value>,
        /// Backend-provided reason, such as `member_added`, when present.
        reason: Option<String>,
        /// Exact backend event name.
        event_type: String,
        /// Normalized mutation action (`created`, `updated`, `deleted`, or reason).
        action: String,
        /// Complete unmodified event payload.
        payload: Value,
        /// Complete Socket.IO JSON array.
        raw: Value,
    },
    /// One or more items changed, including comments and item ordering.
    ItemsChanged {
        /// Owning list, if supplied by the backend.
        list_id: Option<i64>,
        /// Primary item id, falling back to `item.id`.
        item_id: Option<i64>,
        /// All affected ids; contains `item_id` when no `item_ids` array exists.
        item_ids: Vec<i64>,
        /// Full item supplied by create/update/comment events, when available.
        item: Option<Value>,
        /// Exact backend event name (also usable as the mutation `type`).
        event_type: String,
        /// Normalized action such as `created`, `updated`, or `reordered`.
        action: String,
        /// Complete unmodified event payload, including partial item patches.
        payload: Value,
        /// Complete Socket.IO JSON array.
        raw: Value,
    },
    /// Note content changed. Notes use `list:updated`, not a separate event name.
    NoteChanged {
        /// Note list id.
        list_id: Option<i64>,
        /// HTML/Markdown note content, retained as JSON for forward compatibility.
        note_content: Option<Value>,
        /// Serialized editor delta supplied by the backend.
        note_delta: Option<Value>,
        /// Monotonic note revision, when present.
        note_version: Option<i64>,
        /// Always `list:updated`, matching the backend event name.
        event_type: String,
        /// Always `updated`; retained for a uniform reconciliation interface.
        action: String,
        /// Complete list/note metadata and editor attribution.
        payload: Value,
        /// Complete Socket.IO JSON array.
        raw: Value,
    },
    /// Socket.IO connected and all requested list rooms were sent `join_list`.
    Connected {
        /// Subscriptions requested at connection time, sorted and deduplicated.
        list_ids: Vec<i64>,
    },
    /// Transport closed, timed out, or failed; the client retries with backoff.
    Disconnected {
        /// Human-readable transport/protocol reason without credentials.
        reason: String,
    },
    /// An event not interpreted above, preserved for future backend features.
    Other {
        /// Exact backend event name.
        event_type: String,
        /// List id when present in the payload.
        list_id: Option<i64>,
        /// Item id when present in the payload or nested item.
        item_id: Option<i64>,
        /// Normalized action, defaulting to `changed` for future events.
        action: String,
        /// Complete unmodified event payload.
        payload: Value,
        /// Complete Socket.IO JSON array.
        raw: Value,
    },
}

#[allow(dead_code)]
impl LiveEvent {
    /// Affected list id for mutation events, if the backend supplied one.
    pub(crate) fn list_id(&self) -> Option<i64> {
        match self {
            Self::ListsChanged { list_id, .. }
            | Self::ItemsChanged { list_id, .. }
            | Self::NoteChanged { list_id, .. }
            | Self::Other { list_id, .. } => *list_id,
            Self::Connected { .. } | Self::Disconnected { .. } => None,
        }
    }

    /// Exact backend event name for mutation events.
    pub(crate) fn event_type(&self) -> Option<&str> {
        match self {
            Self::ListsChanged { event_type, .. }
            | Self::ItemsChanged { event_type, .. }
            | Self::Other { event_type, .. }
            | Self::NoteChanged { event_type, .. } => Some(event_type),
            Self::Connected { .. } | Self::Disconnected { .. } => None,
        }
    }
}

/// Running Socket.IO client and its outgoing subscription command channel.
///
/// Dropping the handle shuts down its background task. Dropping only the event
/// receiver also stops network activity. There is one reader/writer task per
/// client and no polling or unbounded reconnect spin.
#[allow(dead_code)]
pub(crate) struct LiveSyncClient {
    subscriptions: mpsc::UnboundedSender<LiveSubscription>,
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}

#[allow(dead_code)]
impl LiveSyncClient {
    /// Spawn a Socket.IO client for `base_url` and return its asynchronous events.
    ///
    /// The endpoint is `<base>/socket.io/?EIO=4&transport=websocket`, with
    /// `http`/`https` converted to `ws`/`wss`. `initial_list_ids` may contain the
    /// currently selected list and any lists pre-cached by the TUI. Invalid URLs
    /// or headers return an error immediately. Transient network failures emit
    /// [`LiveEvent::Disconnected`] and reconnect with capped exponential backoff.
    pub(crate) fn spawn(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        initial_list_ids: Vec<i64>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<LiveEvent>), String> {
        let (event_sender, event_receiver) = mpsc::unbounded_channel();
        let (subscription_sender, subscription_receiver) = mpsc::unbounded_channel();
        let (shutdown_sender, shutdown_receiver) = watch::channel(false);
        let subscriptions = initial_list_ids
            .into_iter()
            .filter(|list_id| *list_id > 0)
            .collect::<BTreeSet<_>>();
        let config = ConnectionConfig::new(base_url.into(), api_key.into())?;
        let task = tokio::runtime::Handle::try_current()
            .map_err(|error| format!("live sync requires a Tokio runtime: {error}"))?
            .spawn(run_client(
                config,
                subscriptions,
                event_sender,
                subscription_receiver,
                shutdown_receiver,
            ));
        Ok((
            Self {
                subscriptions: subscription_sender,
                shutdown: shutdown_sender,
                task,
            },
            event_receiver,
        ))
    }

    /// Cloneable sender for joining/leaving list rooms from TUI tasks.
    pub(crate) fn subscription_sender(&self) -> mpsc::UnboundedSender<LiveSubscription> {
        self.subscriptions.clone()
    }

    /// Subscribe to a list immediately or after the next reconnect.
    pub(crate) fn subscribe(&self, list_id: i64) -> Result<(), String> {
        self.send_subscription(LiveSubscription::Join(list_id))
    }

    /// Leave a list room while retaining other live subscriptions.
    pub(crate) fn unsubscribe(&self, list_id: i64) -> Result<(), String> {
        self.send_subscription(LiveSubscription::Leave(list_id))
    }

    /// Request a graceful stop and wait up to ten seconds for the task to finish.
    /// Dropping `self` afterwards aborts any task stuck in transport cleanup.
    pub(crate) async fn shutdown(mut self) {
        let _ = self.shutdown.send(true);
        let _ = tokio::time::timeout(WRITE_TIMEOUT, &mut self.task).await;
    }

    fn send_subscription(&self, subscription: LiveSubscription) -> Result<(), String> {
        let list_id = match subscription {
            LiveSubscription::Join(list_id) | LiveSubscription::Leave(list_id) => list_id,
        };
        if list_id <= 0 {
            return Err("list_id must be a positive integer".to_string());
        }
        self.subscriptions
            .send(subscription)
            .map_err(|_| "live sync is stopped".to_string())
    }
}

impl Drop for LiveSyncClient {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.task.abort();
    }
}

struct ConnectionConfig {
    url: reqwest::Url,
    origin: HeaderValue,
    api_key: HeaderValue,
}

impl ConnectionConfig {
    fn new(base_url: String, api_key: String) -> Result<Self, String> {
        let mut url = reqwest::Url::parse(base_url.trim())
            .map_err(|error| format!("invalid live sync base URL: {error}"))?;
        let websocket_scheme = match url.scheme() {
            "http" => "ws",
            "https" => "wss",
            scheme => {
                return Err(format!(
                    "unsupported live sync URL scheme {scheme:?}; expected http or https"
                ));
            }
        };
        if !url.username().is_empty() || url.password().is_some() {
            return Err("live sync base URL must not contain credentials".to_string());
        }
        if url.host_str().is_none() {
            return Err("live sync base URL must contain a host".to_string());
        }
        url.set_fragment(None);
        url.set_query(None);
        let mut origin_url = url.clone();
        origin_url.set_path("/");
        let origin = origin_url
            .as_str()
            .trim_end_matches('/')
            .parse::<HeaderValue>()
            .map_err(|error| format!("invalid live sync Origin header: {error}"))?;
        let api_key = HeaderValue::from_str(api_key.trim())
            .map_err(|error| format!("invalid X-API-Key header: {error}"))?;
        if api_key.is_empty() {
            return Err("X-API-Key must not be empty".to_string());
        }
        url.set_scheme(websocket_scheme)
            .map_err(|_| "could not select WebSocket URL scheme".to_string())?;
        let base_path = url.path().trim_end_matches('/');
        url.set_path(&format!("{base_path}/socket.io/"));
        url.set_query(Some("EIO=4&transport=websocket"));
        Ok(Self {
            url,
            origin,
            api_key,
        })
    }

    fn request(
        &self,
    ) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, String> {
        let mut request = self
            .url
            .as_str()
            .into_client_request()
            .map_err(|error| format!("could not create WebSocket request: {error}"))?;
        request
            .headers_mut()
            .insert("x-api-key", self.api_key.clone());
        request.headers_mut().insert(ORIGIN, self.origin.clone());
        Ok(request)
    }
}

async fn run_client(
    config: ConnectionConfig,
    mut list_ids: BTreeSet<i64>,
    events: mpsc::UnboundedSender<LiveEvent>,
    mut commands: mpsc::UnboundedReceiver<LiveSubscription>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut reconnect_delay = RECONNECT_INITIAL_DELAY;

    loop {
        if events.is_closed() {
            return;
        }
        let request = match config.request() {
            Ok(request) => request,
            Err(reason) => {
                let _ = events.send(LiveEvent::Disconnected { reason });
                return;
            }
        };
        let connection = tokio::select! {
            _ = wait_for_shutdown(&mut shutdown) => return,
            result = tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request)) => result,
        };

        let end = match connection {
            Ok(Ok((socket, _response))) => {
                reconnect_delay = RECONNECT_INITIAL_DELAY;
                run_connection(socket, &mut list_ids, &events, &mut commands, &mut shutdown).await
            }
            Ok(Err(error)) => {
                ConnectionEnd::Disconnected(format!("WebSocket connect failed: {error}"))
            }
            Err(_) => ConnectionEnd::Disconnected(format!(
                "WebSocket connect timed out after {} seconds",
                CONNECT_TIMEOUT.as_secs()
            )),
        };

        match end {
            ConnectionEnd::Stop => return,
            ConnectionEnd::Disconnected(reason) => {
                if events.send(LiveEvent::Disconnected { reason }).is_err() {
                    return;
                }
            }
        }

        if !wait_for_reconnect(reconnect_delay, &mut list_ids, &mut commands, &mut shutdown).await {
            return;
        }
        reconnect_delay = (reconnect_delay * 2).min(RECONNECT_MAX_DELAY);
    }
}

enum ConnectionEnd {
    Disconnected(String),
    Stop,
}

async fn run_connection<S>(
    socket: tokio_tungstenite::WebSocketStream<S>,
    list_ids: &mut BTreeSet<i64>,
    events: &mpsc::UnboundedSender<LiveEvent>,
    commands: &mut mpsc::UnboundedReceiver<LiveSubscription>,
    shutdown: &mut watch::Receiver<bool>,
) -> ConnectionEnd
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (mut writer, mut reader) = socket.split();
    let mut socket_connected = false;
    let read_deadline = tokio::time::sleep(HANDSHAKE_TIMEOUT);
    tokio::pin!(read_deadline);
    let mut heartbeat = tokio::time::interval(CLIENT_PING_INTERVAL);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    heartbeat.tick().await;

    loop {
        tokio::select! {
            _ = wait_for_shutdown(shutdown) => {
                let _ = tokio::time::timeout(WRITE_TIMEOUT, writer.send(Message::Close(None))).await;
                return ConnectionEnd::Stop;
            }
            command = commands.recv() => {
                let Some(command) = command else {
                    return ConnectionEnd::Stop;
                };
                let (list_id, join) = match command {
                    LiveSubscription::Join(list_id) => (list_id, true),
                    LiveSubscription::Leave(list_id) => (list_id, false),
                };
                if join {
                    list_ids.insert(list_id);
                } else {
                    list_ids.remove(&list_id);
                }
                if socket_connected {
                    let event = if join { "join_list" } else { "leave_list" };
                    if let Err(reason) = send_subscription(&mut writer, event, list_id).await {
                        return ConnectionEnd::Disconnected(reason);
                    }
                }
            }
            _ = heartbeat.tick() => {
                if socket_connected {
                    if let Err(reason) = send_text(&mut writer, "2".to_string()).await {
                        return ConnectionEnd::Disconnected(reason);
                    }
                }
            }
            _ = &mut read_deadline => {
                let phase = if socket_connected { "read" } else { "handshake" };
                return ConnectionEnd::Disconnected(format!("Socket.IO {phase} timed out"));
            }
            message = reader.next() => {
                match message {
                    Some(Ok(Message::Text(text))) => {
                        read_deadline.as_mut().reset(Instant::now() + READ_TIMEOUT);
                        match process_engine_io_packet(text.as_str(), socket_connected, events, &mut writer).await {
                            Ok(PacketOutcome::Continue) => {}
                            Ok(PacketOutcome::Connected) => {
                                socket_connected = true;
                                let span = crate::telemetry::TraceSpan::child("socket.reconnect", "socket.reconnect");
                                span.set_tag("outcome", "ok");
                                span.set_data_i64("socket.reconnect_attempt", 1);
                                span.finish();
                                if let Err(reason) = replay_subscriptions(&mut writer, list_ids).await {
                                    return ConnectionEnd::Disconnected(reason);
                                }
                                if events.send(LiveEvent::Connected { list_ids: list_ids.iter().copied().collect() }).is_err() {
                                    return ConnectionEnd::Stop;
                                }
                            }
                            Ok(PacketOutcome::Stop) => return ConnectionEnd::Stop,
                            Err(reason) => return ConnectionEnd::Disconnected(reason),
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        // JSON Socket.IO packets are text; binary Engine.IO attachment
                        // packets do not carry a mutation without the associated JSON.
                    }
                    Some(Ok(Message::Ping(data))) => {
                        read_deadline.as_mut().reset(Instant::now() + READ_TIMEOUT);
                        if let Err(reason) = send_message(&mut writer, Message::Pong(data)).await {
                            return ConnectionEnd::Disconnected(reason);
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        read_deadline.as_mut().reset(Instant::now() + READ_TIMEOUT);
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let detail = frame.map_or_else(|| "no close frame".to_string(), |frame| {
                            format!("{} {}", frame.code, frame.reason).trim().to_string()
                        });
                        return ConnectionEnd::Disconnected(format!("WebSocket closed: {detail}"));
                    }
                    Some(Ok(Message::Frame(_))) => {}
                    Some(Err(error)) => {
                        return ConnectionEnd::Disconnected(format!("WebSocket read failed: {error}"));
                    }
                    None => return ConnectionEnd::Disconnected("WebSocket stream ended".to_string()),
                }
            }
        }
    }
}

enum PacketOutcome {
    Continue,
    Connected,
    Stop,
}

async fn process_engine_io_packet<S>(
    packet: &str,
    socket_connected: bool,
    events: &mpsc::UnboundedSender<LiveEvent>,
    writer: &mut futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<S>, Message>,
) -> Result<PacketOutcome, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some((packet_type, data)) = packet.split_at_checked(1) else {
        return Err("received an empty Engine.IO packet".to_string());
    };
    match packet_type {
        "0" => {
            send_text(writer, "40{}".to_string()).await?;
            Ok(PacketOutcome::Continue)
        }
        "1" => Err("server closed the Engine.IO connection".to_string()),
        "2" => {
            send_text(writer, format!("3{data}")).await?;
            Ok(PacketOutcome::Continue)
        }
        "3" => Ok(PacketOutcome::Continue),
        "4" => {
            let Some((socket_type, socket_data)) = data.split_at_checked(1) else {
                return Ok(PacketOutcome::Continue);
            };
            match socket_type {
                "0" if !socket_connected => Ok(PacketOutcome::Connected),
                "0" => Ok(PacketOutcome::Continue),
                "1" => Err("server disconnected the Socket.IO namespace".to_string()),
                "2" => {
                    if let Some(event) = parse_socket_io_event(socket_data) {
                        if events.send(event).is_err() {
                            return Ok(PacketOutcome::Stop);
                        }
                    }
                    Ok(PacketOutcome::Continue)
                }
                "4" => Err(format!("Socket.IO connection rejected: {socket_data}")),
                _ => Ok(PacketOutcome::Continue),
            }
        }
        _ => Ok(PacketOutcome::Continue),
    }
}

async fn replay_subscriptions<S>(
    writer: &mut futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<S>, Message>,
    list_ids: &BTreeSet<i64>,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    for list_id in list_ids {
        send_subscription(writer, "join_list", *list_id).await?;
    }
    Ok(())
}

async fn send_subscription<S>(
    writer: &mut futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<S>, Message>,
    event: &str,
    list_id: i64,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let data = serde_json::to_string(&json!([event, {"list_id": list_id}]))
        .map_err(|error| format!("could not encode Socket.IO subscription: {error}"))?;
    send_text(writer, format!("42{data}")).await
}

async fn send_text<S>(
    writer: &mut futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<S>, Message>,
    text: String,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    send_message(writer, Message::Text(text.into())).await
}

async fn send_message<S>(
    writer: &mut futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<S>, Message>,
    message: Message,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    match tokio::time::timeout(WRITE_TIMEOUT, writer.send(message)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("WebSocket write failed: {error}")),
        Err(_) => Err("WebSocket write timed out".to_string()),
    }
}

async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    while shutdown.changed().await.is_ok() {
        if *shutdown.borrow_and_update() {
            return;
        }
    }
}

/// Wait between connections while continuing to record TUI subscription changes.
async fn wait_for_reconnect(
    delay: Duration,
    list_ids: &mut BTreeSet<i64>,
    commands: &mut mpsc::UnboundedReceiver<LiveSubscription>,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    let sleep = tokio::time::sleep(delay);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = wait_for_shutdown(shutdown) => return false,
            _ = &mut sleep => return true,
            command = commands.recv() => {
                match command {
                    Some(LiveSubscription::Join(list_id)) => {
                        list_ids.insert(list_id);
                    }
                    Some(LiveSubscription::Leave(list_id)) => {
                        list_ids.remove(&list_id);
                    }
                    None => return false,
                }
            }
        }
    }
}

pub(crate) fn parse_socket_io_event(data: &str) -> Option<LiveEvent> {
    let raw = serde_json::from_str::<Value>(data).ok()?;
    let fields = raw.as_array()?;
    let event_type = fields.first()?.as_str()?.to_string();
    let payload = fields.get(1).cloned().unwrap_or(Value::Null);
    let list_id = payload
        .get("list_id")
        .and_then(value_as_i64)
        .or_else(|| payload.pointer("/item/list_id").and_then(value_as_i64))
        .or_else(|| payload.pointer("/list/id").and_then(value_as_i64));
    let item = payload.get("item").filter(|item| item.is_object()).cloned();
    let item_id = payload.get("item_id").and_then(value_as_i64).or_else(|| {
        item.as_ref()
            .and_then(|item| item.get("id"))
            .and_then(value_as_i64)
    });
    let item_ids = payload
        .get("item_ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(value_as_i64).collect::<Vec<_>>())
        .filter(|ids| !ids.is_empty())
        .or_else(|| item_id.map(|item_id| vec![item_id]))
        .unwrap_or_default();
    let action = payload
        .get("action")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| action_for_event(&event_type).to_string());

    match event_type.as_str() {
        "item:created" | "item:updated" | "item:toggled" | "item:progress" | "item:deleted"
        | "items:reordered" | "items:checked_all" | "items:cleared" | "comment:created"
        | "comment:deleted" => Some(LiveEvent::ItemsChanged {
            list_id,
            item_id,
            item_ids,
            item,
            event_type,
            action,
            payload,
            raw,
        }),
        "list:updated"
            if [
                "note_content",
                "note_delta",
                "note_version",
                "note_edited_at",
            ]
            .iter()
            .any(|key| payload.get(*key).is_some()) =>
        {
            Some(LiveEvent::NoteChanged {
                list_id,
                note_content: payload.get("note_content").cloned(),
                note_delta: payload.get("note_delta").cloned(),
                note_version: payload.get("note_version").and_then(value_as_i64),
                event_type,
                action,
                payload,
                raw,
            })
        }
        "lists:changed" | "folders:changed" | "list:updated" | "list:deleted" | "member:added"
        | "member:removed" => {
            let reason = payload
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_string);
            let list = payload
                .get("list")
                .filter(|list| list.is_object())
                .cloned()
                .or_else(|| (event_type == "list:updated").then(|| payload.clone()));
            Some(LiveEvent::ListsChanged {
                list_id,
                list,
                reason,
                event_type,
                action,
                payload,
                raw,
            })
        }
        _ => Some(LiveEvent::Other {
            event_type,
            list_id,
            item_id,
            action,
            payload,
            raw,
        }),
    }
}

fn action_for_event(event_type: &str) -> &str {
    match event_type {
        "item:created" => "created",
        "item:updated" | "item:toggled" | "item:progress" => "updated",
        "item:deleted" => "deleted",
        "items:reordered" => "reordered",
        "items:checked_all" => "checked_all",
        "items:cleared" => "cleared",
        "comment:created" => "comment_created",
        "comment:deleted" => "comment_deleted",
        "list:updated" => "updated",
        "list:deleted" => "deleted",
        "member:added" => "member_added",
        "member:removed" => "member_removed",
        _ => "changed",
    }
}

fn value_as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|value| i64::try_from(value).ok()))
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[kramli_test_macros::tokio_test]
    async fn socket_io_transport_authenticates_subscribes_pings_and_emits_events() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local mock WebSocket");
        let address = listener.local_addr().expect("local mock address");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept local client");
            let mut socket = tokio_tungstenite::accept_hdr_async(
                stream,
                |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                 response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                    assert_eq!(request.headers()["x-api-key"], "kramli_test");
                    assert_eq!(
                        request.headers()["origin"]
                            .to_str()
                            .expect("valid local Origin"),
                        format!("http://{address}")
                    );
                    assert_eq!(
                        request.uri(),
                        "/socket.io/?EIO=4&transport=websocket"
                    );
                    Ok(response)
                },
            )
            .await
            .expect("accept WebSocket upgrade");
            socket
                .send(Message::text(
                    r#"0{"sid":"test","pingInterval":25000,"pingTimeout":20000}"#,
                ))
                .await
                .expect("send Engine.IO open");
            assert_eq!(next_text(&mut socket).await, "40{}");
            socket
                .send(Message::text(r#"40{"sid":"test"}"#))
                .await
                .unwrap();
            assert_eq!(
                next_text(&mut socket).await,
                r#"42["join_list",{"list_id":7}]"#
            );
            socket
                .send(Message::text(
                    r#"42["item:created",{"list_id":7,"item":{"id":10,"text":"Coffee"}}]"#,
                ))
                .await
                .unwrap();
            socket.send(Message::text("2")).await.unwrap();
            assert_eq!(next_text(&mut socket).await, "3");
            socket
                .send(Message::text(
                    r#"42["item:toggled",{"list_id":7,"item_id":10,"is_done":true}]"#,
                ))
                .await
                .unwrap();
        });

        let (client, mut events) =
            LiveSyncClient::spawn(format!("http://{address}"), "kramli_test", vec![7])
                .expect("spawn live sync on Tokio runtime");
        let connected = next_event(&mut events).await;
        assert!(matches!(connected, LiveEvent::Connected { list_ids } if list_ids == vec![7]));
        let created = next_event(&mut events).await;
        assert!(matches!(
            created,
            LiveEvent::ItemsChanged {
                item_id: Some(10),
                ..
            }
        ));
        let toggled = next_event(&mut events).await;
        assert!(
            matches!(toggled, LiveEvent::ItemsChanged { action, payload, .. } if action == "updated" && payload["is_done"] == true)
        );
        client.shutdown().await;
        server.await.expect("mock Socket.IO server should finish");
    }

    async fn next_event(events: &mut mpsc::UnboundedReceiver<LiveEvent>) -> LiveEvent {
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("live event should arrive before timeout")
            .expect("live event channel should remain open")
    }

    async fn next_text<S>(socket: &mut tokio_tungstenite::WebSocketStream<S>) -> String
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        loop {
            match tokio::time::timeout(Duration::from_secs(2), socket.next())
                .await
                .expect("client packet should arrive before timeout")
                .expect("WebSocket should remain open")
                .expect("client packet should be valid")
            {
                Message::Text(text) => return text.to_string(),
                Message::Close(_) => panic!("client closed before completing the handshake"),
                _ => {}
            }
        }
    }

    #[kramli_test_macros::test]
    fn endpoint_uses_websocket_socket_io_transport_and_preserves_base_path() {
        let config = ConnectionConfig::new(
            "https://example.test/kramli/".to_string(),
            "kramli_test".to_string(),
        )
        .expect("valid endpoint");
        assert_eq!(
            config.url.as_str(),
            "wss://example.test/kramli/socket.io/?EIO=4&transport=websocket"
        );
        assert_eq!(config.origin, "https://example.test");
        let request = config.request().expect("valid upgrade request");
        assert_eq!(request.headers()["x-api-key"], "kramli_test");
        assert!(!config.url.as_str().contains("kramli_test"));
    }

    #[kramli_test_macros::test]
    fn item_event_preserves_ids_full_item_action_type_and_raw_payload() {
        let event = parse_socket_io_event(
            r#"["item:updated",{"list_id":7,"item":{"id":42,"text":"Milk"},"deferred_cache_token":"abc"}]"#,
        )
        .expect("valid item event");
        match event {
            LiveEvent::ItemsChanged {
                list_id,
                item_id,
                item_ids,
                item,
                event_type,
                action,
                payload,
                raw,
            } => {
                assert_eq!(list_id, Some(7));
                assert_eq!(item_id, Some(42));
                assert_eq!(item_ids, vec![42]);
                assert_eq!(item.unwrap()["text"], "Milk");
                assert_eq!(event_type, "item:updated");
                assert_eq!(action, "updated");
                assert_eq!(payload["deferred_cache_token"], "abc");
                assert_eq!(raw[0], "item:updated");
                assert_eq!(raw[1], payload);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[kramli_test_macros::test]
    fn note_and_list_updates_share_list_updated_but_stay_distinguishable() {
        let note = parse_socket_io_event(
            r##"["list:updated",{"list_id":9,"note_content":"# Note","note_version":4}]"##,
        )
        .expect("valid note event");
        match note {
            LiveEvent::NoteChanged {
                list_id,
                note_version,
                ..
            } => {
                assert_eq!(list_id, Some(9));
                assert_eq!(note_version, Some(4));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let list = parse_socket_io_event(
            r#"["list:updated",{"list_id":9,"name":"Renamed","color":"blue"}]"#,
        )
        .expect("valid list event");
        match list {
            LiveEvent::ListsChanged {
                list_id,
                list: Some(list),
                ..
            } => {
                assert_eq!(list_id, Some(9));
                assert_eq!(list["name"], "Renamed");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[kramli_test_macros::test]
    fn unknown_event_keeps_complete_payload_instead_of_dropping_it() {
        let event = parse_socket_io_event(r#"["future:event",{"list_id":3,"custom":[1,2]}]"#)
            .expect("valid future event");
        match event {
            LiveEvent::Other {
                event_type,
                payload,
                raw,
                ..
            } => {
                assert_eq!(event_type, "future:event");
                assert_eq!(payload["custom"], json!([1, 2]));
                assert_eq!(raw[1], payload);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[kramli_test_macros::test]
    fn malformed_packets_are_ignored_without_panicking() {
        assert!(parse_socket_io_event("not JSON").is_none());
        assert!(parse_socket_io_event("{}").is_none());
        assert!(parse_socket_io_event("[42,{}]").is_none());
        assert!(parse_socket_io_event("null").is_none());
    }
}
