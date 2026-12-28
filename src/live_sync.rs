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

#[derive(Clone, Copy)]
struct ConnectionTiming {
    write_timeout: Duration,
    connect_timeout: Duration,
    handshake_timeout: Duration,
    read_timeout: Duration,
    client_ping_interval: Duration,
    reconnect_initial_delay: Duration,
    reconnect_max_delay: Duration,
}

const CONNECTION_TIMING: ConnectionTiming = ConnectionTiming {
    write_timeout: Duration::from_secs(10),
    connect_timeout: Duration::from_secs(10),
    handshake_timeout: Duration::from_secs(10),
    read_timeout: Duration::from_secs(90),
    client_ping_interval: Duration::from_secs(20),
    reconnect_initial_delay: Duration::from_secs(1),
    reconnect_max_delay: Duration::from_secs(30),
};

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
                CONNECTION_TIMING,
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
        let _ = tokio::time::timeout(CONNECTION_TIMING.write_timeout, &mut self.task).await;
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
    #[cfg(test)]
    request_error: Option<String>,
    #[cfg(test)]
    connect_delay: Option<Duration>,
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
            #[cfg(test)]
            request_error: None,
            #[cfg(test)]
            connect_delay: None,
        })
    }

    fn request(
        &self,
    ) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, String> {
        #[cfg(test)]
        if let Some(error) = &self.request_error {
            return Err(error.clone());
        }
        self.request_for_url(self.url.as_str())
    }

    fn request_for_url(
        &self,
        url: &str,
    ) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, String> {
        let mut request = url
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
    timing: ConnectionTiming,
    mut list_ids: BTreeSet<i64>,
    events: mpsc::UnboundedSender<LiveEvent>,
    mut commands: mpsc::UnboundedReceiver<LiveSubscription>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut reconnect_delay = timing.reconnect_initial_delay;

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
            result = tokio::time::timeout(timing.connect_timeout, async {
                #[cfg(test)]
                if let Some(delay) = config.connect_delay {
                    tokio::time::sleep(delay).await;
                }
                tokio_tungstenite::connect_async(request).await
            }) => result,
        };

        let end = match connection {
            Ok(Ok((socket, _response))) => {
                reconnect_delay = timing.reconnect_initial_delay;
                run_connection(
                    socket,
                    timing,
                    &mut list_ids,
                    &events,
                    &mut commands,
                    &mut shutdown,
                )
                .await
            }
            Ok(Err(error)) => {
                ConnectionEnd::Disconnected(format!("WebSocket connect failed: {error}"))
            }
            Err(_) => ConnectionEnd::Disconnected(format!(
                "WebSocket connect timed out after {} seconds",
                timing.connect_timeout.as_secs()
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
        reconnect_delay = (reconnect_delay * 2).min(timing.reconnect_max_delay);
    }
}

#[derive(Debug)]
enum ConnectionEnd {
    Disconnected(String),
    Stop,
}

async fn run_connection<S>(
    socket: tokio_tungstenite::WebSocketStream<S>,
    timing: ConnectionTiming,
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
    let read_deadline = tokio::time::sleep(timing.handshake_timeout);
    tokio::pin!(read_deadline);
    let mut heartbeat = tokio::time::interval(timing.client_ping_interval);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    heartbeat.tick().await;

    loop {
        if *shutdown.borrow() {
            let _ =
                tokio::time::timeout(timing.write_timeout, writer.send(Message::Close(None))).await;
            return ConnectionEnd::Stop;
        }
        tokio::select! {
            _ = wait_for_shutdown(shutdown) => {
                let _ = tokio::time::timeout(timing.write_timeout, writer.send(Message::Close(None))).await;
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
                    if let Err(reason) = send_subscription(&mut writer, event, list_id, timing).await {
                        return ConnectionEnd::Disconnected(reason);
                    }
                }
            }
            _ = heartbeat.tick() => {
                if socket_connected {
                    if let Err(reason) = send_text(&mut writer, "2".to_string(), timing).await {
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
                        read_deadline.as_mut().reset(Instant::now() + timing.read_timeout);
                        match process_engine_io_packet(text.as_str(), socket_connected, timing, events, &mut writer).await {
                            Ok(PacketOutcome::Continue) => {}
                            Ok(PacketOutcome::Connected) => {
                                socket_connected = true;
                                let span = crate::telemetry::TraceSpan::child("socket.reconnect", "socket.reconnect");
                                span.set_tag("outcome", "ok");
                                span.set_data_i64("socket.reconnect_attempt", 1);
                                span.finish();
                                if let Err(reason) = replay_subscriptions(&mut writer, list_ids, timing).await {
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
                        read_deadline.as_mut().reset(Instant::now() + timing.read_timeout);
                        if let Err(reason) = send_message(&mut writer, Message::Pong(data), timing).await {
                            return ConnectionEnd::Disconnected(reason);
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        read_deadline.as_mut().reset(Instant::now() + timing.read_timeout);
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let detail = frame.map_or_else(|| "no close frame".to_string(), |frame| {
                            format!("{} {}", frame.code, frame.reason).trim().to_string()
                        });
                        return ConnectionEnd::Disconnected(format!("WebSocket closed: {detail}"));
                    }
                    Some(Ok(Message::Frame(_))) => {}
                    Some(Err(tokio_tungstenite::tungstenite::Error::Protocol(
                        tokio_tungstenite::tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
                    ))) => {
                        return ConnectionEnd::Disconnected("WebSocket stream ended".to_string());
                    }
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
    timing: ConnectionTiming,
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
            send_text(writer, "40{}".to_string(), timing).await?;
            Ok(PacketOutcome::Continue)
        }
        "1" => Err("server closed the Engine.IO connection".to_string()),
        "2" => {
            send_text(writer, format!("3{data}"), timing).await?;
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
    timing: ConnectionTiming,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    for list_id in list_ids {
        send_subscription(writer, "join_list", *list_id, timing).await?;
    }
    Ok(())
}

async fn send_subscription<S>(
    writer: &mut futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<S>, Message>,
    event: &str,
    list_id: i64,
    timing: ConnectionTiming,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let data = serde_json::to_string(&json!([event, {"list_id": list_id}]))
        .map_err(|error| format!("could not encode Socket.IO subscription: {error}"))?;
    send_text(writer, format!("42{data}"), timing).await
}

async fn send_text<S>(
    writer: &mut futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<S>, Message>,
    text: String,
    timing: ConnectionTiming,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    send_message(writer, Message::Text(text.into()), timing).await
}

async fn send_message<S>(
    writer: &mut futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<S>, Message>,
    message: Message,
    timing: ConnectionTiming,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    match tokio::time::timeout(timing.write_timeout, writer.send(message)).await {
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
#[allow(clippy::result_large_err)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[derive(Clone, Copy)]
    enum MemoryWriteMode {
        Ready,
        ErrorAfter(usize),
        Pending,
    }

    struct MemoryStream {
        input: Cursor<Vec<u8>>,
        write_mode: MemoryWriteMode,
        writes: usize,
        hold_read_open: bool,
    }

    impl MemoryStream {
        fn new(input: Vec<u8>, write_mode: MemoryWriteMode) -> Self {
            Self {
                input: Cursor::new(input),
                write_mode,
                writes: 0,
                hold_read_open: false,
            }
        }

        fn hold_read_open(mut self) -> Self {
            self.hold_read_open = true;
            self
        }
    }

    impl AsyncRead for MemoryStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let position = self.input.position() as usize;
            if self.hold_read_open && position == self.input.get_ref().len() {
                return Poll::Pending;
            }
            let remaining = &self.input.get_ref()[position..];
            let count = remaining.len().min(buffer.remaining());
            buffer.put_slice(&remaining[..count]);
            self.input.set_position((position + count) as u64);
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for MemoryStream {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buffer: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            let this = self.get_mut();
            this.writes += 1;
            match this.write_mode {
                MemoryWriteMode::Ready => Poll::Ready(Ok(buffer.len())),
                MemoryWriteMode::ErrorAfter(successful_writes)
                    if this.writes > successful_writes =>
                {
                    Poll::Ready(Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "local test write failure",
                    )))
                }
                MemoryWriteMode::ErrorAfter(_) => Poll::Ready(Ok(buffer.len())),
                MemoryWriteMode::Pending => Poll::Pending,
            }
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    async fn memory_socket(
        bytes: Vec<u8>,
        write_mode: MemoryWriteMode,
    ) -> tokio_tungstenite::WebSocketStream<MemoryStream> {
        tokio_tungstenite::WebSocketStream::from_raw_socket(
            MemoryStream::new(bytes, write_mode),
            Role::Client,
            None,
        )
        .await
    }

    async fn held_memory_socket(
        bytes: Vec<u8>,
        write_mode: MemoryWriteMode,
    ) -> tokio_tungstenite::WebSocketStream<MemoryStream> {
        tokio_tungstenite::WebSocketStream::from_raw_socket(
            MemoryStream::new(bytes, write_mode).hold_read_open(),
            Role::Client,
            None,
        )
        .await
    }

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

    #[kramli_test_macros::test]
    fn spawn_without_tokio_runtime_returns_error() {
        let error = match LiveSyncClient::spawn("https://example.test", "secret", vec![]) {
            Ok(_) => panic!("spawning without a runtime should fail"),
            Err(error) => error,
        };
        assert!(error.starts_with("live sync requires a Tokio runtime:"));
    }

    #[kramli_test_macros::test]
    fn invalid_host_in_websocket_request_returns_error() {
        let config = ConnectionConfig::new("https://example.test".into(), "secret".into())
            .expect("valid connection config");
        let error = config
            .request_for_url("not a websocket URL")
            .expect_err("invalid URL cannot create a WebSocket request");
        assert!(error.starts_with("could not create WebSocket request:"));
    }

    #[kramli_test_macros::tokio_test]
    async fn stopped_subscription_command_returns_public_error() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local mock WebSocket");
        let address = listener.local_addr().expect("local mock address");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept local client");
            let mut socket = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept WebSocket");
            open_socket(&mut socket).await;
        });
        let (client, mut events) =
            LiveSyncClient::spawn(format!("http://{address}"), "secret", vec![])
                .expect("spawn local client");
        assert!(matches!(
            next_event(&mut events).await,
            LiveEvent::Connected { .. }
        ));
        let subscriptions = client.subscription_sender();
        client.shutdown().await;
        server.await.expect("server completed handshake");
        let stopped_client = LiveSyncClient {
            subscriptions,
            shutdown: watch::channel(false).0,
            task: tokio::spawn(async {}),
        };
        assert_eq!(
            stopped_client.subscribe(8).expect_err("client is stopped"),
            "live sync is stopped"
        );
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
        match next_message(socket).await {
            Message::Text(text) => text.to_string(),
            Message::Close(_) => panic!("client closed before completing the handshake"),
            other => panic!("unexpected non-text packet from client: {other:?}"),
        }
    }

    async fn next_message<S>(socket: &mut tokio_tungstenite::WebSocketStream<S>) -> Message
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("client packet should arrive before timeout")
            .expect("WebSocket should remain open")
            .expect("client packet should be valid")
    }

    async fn open_socket<S>(socket: &mut tokio_tungstenite::WebSocketStream<S>)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        socket
            .send(Message::text(r#"0{"sid":"test"}"#))
            .await
            .expect("send Engine.IO open");
        assert_eq!(next_text(socket).await, "40{}");
        socket
            .send(Message::text(r#"40{"sid":"test"}"#))
            .await
            .expect("send Socket.IO connect");
    }

    #[kramli_test_macros::tokio_test]
    async fn live_join_leave_and_channel_sender_send_only_list_ids() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local mock WebSocket");
        let address = listener.local_addr().expect("local mock address");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept local client");
            let mut socket = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept WebSocket");
            open_socket(&mut socket).await;
            assert_eq!(
                next_text(&mut socket).await,
                r#"42["join_list",{"list_id":7}]"#
            );
            assert_eq!(
                next_text(&mut socket).await,
                r#"42["join_list",{"list_id":9}]"#
            );
            assert_eq!(
                next_text(&mut socket).await,
                r#"42["leave_list",{"list_id":7}]"#
            );
            assert_eq!(
                next_text(&mut socket).await,
                r#"42["join_list",{"list_id":11}]"#
            );
        });
        let (client, mut events) =
            LiveSyncClient::spawn(format!("http://{address}"), "secret", vec![7])
                .expect("spawn local client");
        assert!(matches!(
            next_event(&mut events).await,
            LiveEvent::Connected { .. }
        ));
        client.subscribe(9).expect("queue join");
        client.unsubscribe(7).expect("queue leave");
        client
            .subscription_sender()
            .send(LiveSubscription::Join(11))
            .expect("cloned command sender remains usable");
        server.await.expect("subscription packets were exchanged");
        client.shutdown().await;
    }

    #[kramli_test_macros::tokio_test]
    async fn failed_connect_replays_subscription_changes_with_bounded_backoff() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local mock WebSocket");
        let address = listener.local_addr().expect("local mock address");
        let (first_accepted_tx, first_accepted_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept first client");
            first_accepted_tx.send(()).expect("notify first accept");
            drop(stream);

            let (stream, _) = listener.accept().await.expect("accept second client");
            let mut socket = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept second WebSocket");
            open_socket(&mut socket).await;
            assert_eq!(
                next_text(&mut socket).await,
                r#"42["join_list",{"list_id":8}]"#
            );
        });
        let (client, mut events) =
            LiveSyncClient::spawn(format!("http://{address}"), "secret", vec![7])
                .expect("spawn reconnecting client");
        let reason = next_event(&mut events).await;
        assert!(
            matches!(reason, LiveEvent::Disconnected { reason } if reason.starts_with("WebSocket connect failed:"))
        );
        first_accepted_rx
            .await
            .expect("first connection was attempted");
        client.subscribe(8).expect("record join while offline");
        client.unsubscribe(7).expect("record leave while offline");
        tokio::task::yield_now().await;
        let connected = next_event(&mut events).await;
        assert!(matches!(connected, LiveEvent::Connected { list_ids } if list_ids == vec![8]));
        client.shutdown().await;
        server
            .await
            .expect("reconnection replayed current subscriptions");
    }

    #[kramli_test_macros::tokio_test]
    async fn reconnect_shutdown_stops_backoff_without_another_connection() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local mock WebSocket");
        let address = listener.local_addr().expect("local mock address");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept local client");
            drop(stream);
        });
        let (client, mut events) =
            LiveSyncClient::spawn(format!("http://{address}"), "secret", vec![])
                .expect("spawn reconnecting client");
        assert!(matches!(
            next_event(&mut events).await,
            LiveEvent::Disconnected { .. }
        ));
        server.await.expect("first failed connection completed");
        client.shutdown().await;
        assert!(events.recv().await.is_none());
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
        assert!(parse_socket_io_event("[]").is_none());
    }

    #[kramli_test_macros::tokio_test]
    async fn invalid_subscription_ids_and_closed_command_channel_are_rejected() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local mock WebSocket");
        let address = listener.local_addr().expect("local mock address");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept local client");
            let mut socket = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept WebSocket");
            open_socket(&mut socket).await;
        });
        let (client, mut events) =
            LiveSyncClient::spawn(format!("http://{address}"), "secret", vec![-3, 0, 7, 7])
                .expect("spawn local client");
        assert!(
            matches!(next_event(&mut events).await, LiveEvent::Connected { list_ids } if list_ids == vec![7])
        );
        assert_eq!(
            client.subscribe(0).expect_err("zero list id is invalid"),
            "list_id must be a positive integer"
        );
        assert_eq!(
            client
                .unsubscribe(-1)
                .expect_err("negative list id is invalid"),
            "list_id must be a positive integer"
        );
        let sender = client.subscription_sender();
        client.shutdown().await;
        server.await.expect("client stopped cleanly");
        drop(events);
        assert!(
            sender.send(LiveSubscription::Join(1)).is_err(),
            "stopped client closes its command channel"
        );
    }

    #[kramli_test_macros::test]
    fn connection_config_rejects_credentials_bad_urls_and_invalid_api_keys() {
        let error = |url: &str, key: &str| match ConnectionConfig::new(url.into(), key.into()) {
            Ok(_) => panic!("invalid connection config should be rejected"),
            Err(error) => error,
        };
        assert!(error("not a URL", "secret").starts_with("invalid live sync base URL:"));
        assert_eq!(
            error("ftp://example.test", "secret"),
            "unsupported live sync URL scheme \"ftp\"; expected http or https"
        );
        for url in [
            "https://user@example.test",
            "https://:password@example.test",
        ] {
            assert_eq!(
                error(url, "secret"),
                "live sync base URL must not contain credentials"
            );
        }
        assert!(error("http://", "secret").starts_with("invalid live sync base URL:"));
        assert!(error("https://example.test", "bad\nkey").starts_with("invalid X-API-Key header:"));
        assert_eq!(
            error("https://example.test", " \t"),
            "X-API-Key must not be empty"
        );
    }

    #[kramli_test_macros::test]
    fn endpoint_discards_url_query_fragment_and_trailing_slashes() {
        let config = ConnectionConfig::new(
            " http://example.test/base///?token=private#fragment ".into(),
            " secret ".into(),
        )
        .expect("valid endpoint");
        assert_eq!(
            config.url.as_str(),
            "ws://example.test/base/socket.io/?EIO=4&transport=websocket"
        );
        assert_eq!(config.origin, "http://example.test");
        assert_eq!(config.api_key, "secret");
        let request = config.request().expect("valid request");
        assert!(!request.uri().to_string().contains("private"));
        assert!(!request.uri().to_string().contains("secret"));
    }

    #[kramli_test_macros::tokio_test]
    async fn engine_io_protocol_packets_and_malformed_events_do_not_break_sync() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local mock WebSocket");
        let address = listener.local_addr().expect("local mock address");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept local client");
            let mut socket = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept WebSocket");
            open_socket(&mut socket).await;
            for packet in ["3", "4", "40{}", "45ignored", "42not-json", "9ignored"] {
                socket
                    .send(Message::text(packet))
                    .await
                    .expect("send protocol packet");
            }
            socket.send(Message::binary(vec![1, 2, 3])).await.unwrap();
            socket.send(Message::Ping(vec![4, 5].into())).await.unwrap();
            assert!(
                matches!(next_message(&mut socket).await, Message::Pong(data) if data == vec![4, 5])
            );
            socket.send(Message::Pong(vec![].into())).await.unwrap();
            socket
                .send(Message::text(r#"42["lists:changed",{"reason":"refresh"}]"#))
                .await
                .unwrap();
        });
        let (client, mut events) =
            LiveSyncClient::spawn(format!("http://{address}"), "secret", vec![])
                .expect("spawn local client");
        assert!(matches!(
            next_event(&mut events).await,
            LiveEvent::Connected { .. }
        ));
        let changed = next_event(&mut events).await;
        assert!(
            matches!(changed, LiveEvent::ListsChanged { ref reason, .. } if reason.as_deref() == Some("refresh"))
        );
        assert_eq!(changed.list_id(), None);
        assert_eq!(changed.event_type(), Some("lists:changed"));
        server
            .await
            .expect("ignored packets did not terminate sync");
        client.shutdown().await;
    }

    #[kramli_test_macros::tokio_test]
    async fn websocket_close_and_protocol_errors_report_redacted_disconnect_reasons() {
        for (packet, expected) in [
            ("", "received an empty Engine.IO packet"),
            ("1", "server closed the Engine.IO connection"),
            ("41", "server disconnected the Socket.IO namespace"),
            (
                r#"44{"message":"unauthorized"}"#,
                r#"Socket.IO connection rejected: {"message":"unauthorized"}"#,
            ),
        ] {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .expect("bind local mock WebSocket");
            let address = listener.local_addr().expect("local mock address");
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.expect("accept local client");
                let mut socket = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("accept WebSocket");
                socket.send(Message::text(packet)).await.unwrap();
            });
            let (client, mut events) =
                LiveSyncClient::spawn(format!("http://{address}"), "never-in-event", vec![])
                    .expect("spawn local client");
            let disconnected = next_event(&mut events).await;
            let LiveEvent::Disconnected { reason } = disconnected else {
                panic!("expected protocol disconnect");
            };
            assert_eq!(reason, expected);
            assert!(!reason.contains("never-in-event"));
            drop(events);
            client.shutdown().await;
            server.await.expect("protocol packet sent");
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn memory_websocket_frames_cover_close_reason_protocol_error_and_eof() {
        let close_frame = {
            let mut bytes = vec![0x88, 0x0d, 0x03, 0xe8];
            bytes.extend_from_slice(b"maintenance");
            bytes
        };
        for (bytes, expected) in [
            (close_frame, "WebSocket closed: 1000 maintenance"),
            (vec![0x88, 0x00], "WebSocket closed: no close frame"),
            (vec![0x8f, 0x00], "WebSocket read failed:"),
            (vec![], "WebSocket stream ended"),
        ] {
            let socket = memory_socket(bytes, MemoryWriteMode::Ready).await;
            let (event_tx, _event_rx) = mpsc::unbounded_channel();
            let (_command_tx, mut command_rx) = mpsc::unbounded_channel();
            let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let end = run_connection(
                socket,
                CONNECTION_TIMING,
                &mut BTreeSet::new(),
                &event_tx,
                &mut command_rx,
                &mut shutdown_rx,
            )
            .await;
            let ConnectionEnd::Disconnected(reason) = end else {
                panic!("expected WebSocket disconnect");
            };
            assert!(
                reason.starts_with(expected),
                "expected {expected:?}, got {reason:?}"
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn memory_websocket_write_failures_return_disconnect_reasons() {
        for (packet, expected) in [
            (r#"0{"sid":"test"}"#, "WebSocket write failed:"),
            ("2payload", "WebSocket write failed:"),
        ] {
            let mut bytes = vec![0x81, packet.len() as u8];
            bytes.extend_from_slice(packet.as_bytes());
            let socket = memory_socket(bytes, MemoryWriteMode::ErrorAfter(0)).await;
            let (event_tx, _event_rx) = mpsc::unbounded_channel();
            let (_command_tx, mut command_rx) = mpsc::unbounded_channel();
            let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let end = run_connection(
                socket,
                CONNECTION_TIMING,
                &mut BTreeSet::new(),
                &event_tx,
                &mut command_rx,
                &mut shutdown_rx,
            )
            .await;
            assert!(
                matches!(end, ConnectionEnd::Disconnected(reason) if reason.starts_with(expected))
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn connected_command_and_replay_write_failures_return_disconnects() {
        for successful_writes in [1, 2] {
            let packets = [r#"0{"sid":"test"}"#, r#"40{"sid":"test"}"#];
            let mut framed = Vec::new();
            for packet in packets {
                framed.extend_from_slice(&[0x81, packet.len() as u8]);
                framed.extend_from_slice(packet.as_bytes());
            }
            let socket = if successful_writes == 1 {
                memory_socket(framed, MemoryWriteMode::ErrorAfter(successful_writes)).await
            } else {
                held_memory_socket(framed, MemoryWriteMode::ErrorAfter(successful_writes)).await
            };
            let (event_tx, _event_rx) = mpsc::unbounded_channel();
            let (command_tx, mut command_rx) = mpsc::unbounded_channel();
            if successful_writes == 2 {
                command_tx.send(LiveSubscription::Join(8)).unwrap();
            }
            let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let end = run_connection(
                socket,
                CONNECTION_TIMING,
                &mut BTreeSet::from([7]),
                &event_tx,
                &mut command_rx,
                &mut shutdown_rx,
            )
            .await;
            assert!(
                matches!(end, ConnectionEnd::Disconnected(reason) if reason.starts_with("WebSocket write failed:"))
            );
        }
    }

    #[kramli_test_macros::tokio_test(paused_time)]
    async fn connected_heartbeat_write_failure_returns_disconnect() {
        let packets = [r#"0{"sid":"test"}"#, r#"40{"sid":"test"}"#];
        let mut framed = Vec::new();
        for packet in packets {
            framed.extend_from_slice(&[0x81, packet.len() as u8]);
            framed.extend_from_slice(packet.as_bytes());
        }
        let socket = held_memory_socket(framed, MemoryWriteMode::ErrorAfter(2)).await;
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let (_command_tx, mut command_rx) = mpsc::unbounded_channel();
        let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let mut list_ids = BTreeSet::new();
        let connection = run_connection(
            socket,
            CONNECTION_TIMING,
            &mut list_ids,
            &event_tx,
            &mut command_rx,
            &mut shutdown_rx,
        );
        tokio::pin!(connection);
        tokio::select! {
            end = &mut connection => {
                let ConnectionEnd::Disconnected(reason) = end else {
                    panic!("expected heartbeat write failure");
                };
                assert!(reason.starts_with("WebSocket write failed:"), "{reason}");
            }
            _ = tokio::time::sleep(CONNECTION_TIMING.client_ping_interval) => {
                let end = connection.await;
                let ConnectionEnd::Disconnected(reason) = end else {
                    panic!("expected heartbeat write failure");
                };
                assert!(reason.starts_with("WebSocket write failed:"), "{reason}");
            }
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn memory_websocket_ping_write_failure_returns_disconnect() {
        let socket = memory_socket(vec![0x89, 0x01, 7], MemoryWriteMode::ErrorAfter(0)).await;
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let (_command_tx, mut command_rx) = mpsc::unbounded_channel();
        let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let end = run_connection(
            socket,
            CONNECTION_TIMING,
            &mut BTreeSet::new(),
            &event_tx,
            &mut command_rx,
            &mut shutdown_rx,
        )
        .await;
        assert!(
            matches!(end, ConnectionEnd::Disconnected(reason) if reason.starts_with("WebSocket write failed:"))
        );
    }

    #[kramli_test_macros::tokio_test(paused_time)]
    async fn blocked_websocket_write_times_out() {
        let socket = memory_socket(Vec::new(), MemoryWriteMode::Pending).await;
        let (mut writer, _reader) = socket.split();
        assert_eq!(
            send_text(&mut writer, "2".into(), CONNECTION_TIMING)
                .await
                .expect_err("blocked memory write should time out"),
            "WebSocket write timed out"
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn closing_event_receiver_stops_after_connected_or_mutation_packets() {
        for with_initial_subscription in [true, false] {
            let mut framed = Vec::new();
            let packets: &[&str] = if with_initial_subscription {
                &[r#"0{"sid":"test"}"#, r#"40{"sid":"test"}"#]
            } else {
                &[r#"42["lists:changed",{}]"#]
            };
            for packet in packets {
                framed.extend_from_slice(&[0x81, packet.len() as u8]);
                framed.extend_from_slice(packet.as_bytes());
            }
            let socket = memory_socket(framed, MemoryWriteMode::Ready).await;
            let (event_tx, event_rx) = mpsc::unbounded_channel();
            drop(event_rx);
            let (_command_tx, mut command_rx) = mpsc::unbounded_channel();
            let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let mut list_ids = with_initial_subscription.then_some(7).into_iter().collect();
            let end = run_connection(
                socket,
                CONNECTION_TIMING,
                &mut list_ids,
                &event_tx,
                &mut command_rx,
                &mut shutdown_rx,
            )
            .await;
            assert!(matches!(end, ConnectionEnd::Stop));
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn pre_handshake_commands_and_command_channel_close_stop_cleanly() {
        for close_channel in [false, true] {
            let socket = if close_channel {
                held_memory_socket(Vec::new(), MemoryWriteMode::Ready).await
            } else {
                memory_socket(Vec::new(), MemoryWriteMode::Ready).await
            };
            let (event_tx, _event_rx) = mpsc::unbounded_channel();
            let (command_tx, mut command_rx) = mpsc::unbounded_channel();
            let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
            if close_channel {
                drop(command_tx);
            } else {
                command_tx.send(LiveSubscription::Join(7)).unwrap();
                command_tx.send(LiveSubscription::Leave(7)).unwrap();
                shutdown_tx.send(true).unwrap();
            }
            let mut list_ids = BTreeSet::new();
            let end = run_connection(
                socket,
                CONNECTION_TIMING,
                &mut list_ids,
                &event_tx,
                &mut command_rx,
                &mut shutdown_rx,
            )
            .await;
            assert!(matches!(end, ConnectionEnd::Stop));
            assert!(list_ids.is_empty());
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn run_client_stops_when_event_receiver_is_already_closed() {
        let config = ConnectionConfig::new("http://127.0.0.1:9".into(), "secret".into()).unwrap();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        drop(event_rx);
        let (_command_tx, command_rx) = mpsc::unbounded_channel();
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        run_client(
            config,
            CONNECTION_TIMING,
            BTreeSet::new(),
            event_tx,
            command_rx,
            shutdown_rx,
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_client_stops_when_shutdown_is_already_requested() {
        let config = ConnectionConfig::new("http://127.0.0.1:9".into(), "secret".into()).unwrap();
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let (_command_tx, command_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(true);
        run_client(
            config,
            CONNECTION_TIMING,
            BTreeSet::new(),
            event_tx,
            command_rx,
            shutdown_rx,
        )
        .await;
        drop(shutdown_tx);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_client_reports_invalid_websocket_request_and_stops() {
        let mut config =
            ConnectionConfig::new("https://example.test".into(), "secret".into()).unwrap();
        config.request_error = Some("could not create WebSocket request: test".into());
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let (_command_tx, command_rx) = mpsc::unbounded_channel();
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        run_client(
            config,
            CONNECTION_TIMING,
            BTreeSet::new(),
            event_tx,
            command_rx,
            shutdown_rx,
        )
        .await;
        assert!(matches!(
            next_event(&mut event_rx).await,
            LiveEvent::Disconnected { reason } if reason.starts_with("could not create WebSocket request:")
        ));
    }

    #[kramli_test_macros::tokio_test]
    async fn disconnected_event_send_failure_stops_after_failed_connection() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local failed-upgrade server");
        let address = listener.local_addr().expect("local mock address");
        let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener
                .accept()
                .await
                .expect("accept failed-upgrade client");
            accepted_tx.send(()).expect("notify failed-upgrade attempt");
            drop(stream);
        });
        let config = ConnectionConfig::new(format!("http://{address}"), "secret".into()).unwrap();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (_command_tx, command_rx) = mpsc::unbounded_channel();
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let client = tokio::spawn(run_client(
            config,
            CONNECTION_TIMING,
            BTreeSet::new(),
            event_tx,
            command_rx,
            shutdown_rx,
        ));
        accepted_rx.await.expect("failed connection was attempted");
        drop(event_rx);
        client
            .await
            .expect("disconnect send failure stops client task");
        server.await.expect("failed-upgrade connection completed");
    }

    #[kramli_test_macros::tokio_test(paused_time)]
    async fn stalled_connect_times_out_and_disconnect_send_failure_stops_client() {
        let mut config =
            ConnectionConfig::new("http://127.0.0.1:9".into(), "secret".into()).unwrap();
        config.connect_delay = Some(CONNECTION_TIMING.connect_timeout + Duration::from_secs(1));
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let (_command_tx, command_rx) = mpsc::unbounded_channel();
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let client = tokio::spawn(run_client(
            config,
            CONNECTION_TIMING,
            BTreeSet::new(),
            event_tx,
            command_rx,
            shutdown_rx,
        ));
        tokio::time::advance(CONNECTION_TIMING.connect_timeout).await;
        assert!(matches!(
            event_rx.recv().await,
            Some(LiveEvent::Disconnected { reason }) if reason.starts_with("WebSocket connect timed out after ")
        ));
        drop(event_rx);
        client
            .await
            .expect("closed event receiver stops reconnect loop");
    }

    #[kramli_test_macros::tokio_test(paused_time)]
    async fn handshake_and_read_deadlines_use_paused_time() {
        for (complete_handshake, expected) in [
            (false, "Socket.IO handshake timed out"),
            (true, "Socket.IO read timed out"),
        ] {
            let (client, server) = tokio::io::duplex(4096);
            let client_socket =
                tokio_tungstenite::WebSocketStream::from_raw_socket(client, Role::Client, None)
                    .await;
            let server_socket =
                tokio_tungstenite::WebSocketStream::from_raw_socket(server, Role::Server, None)
                    .await;
            let server = tokio::spawn(async move {
                let mut socket = server_socket;
                if complete_handshake {
                    socket
                        .send(Message::text(r#"0{"sid":"test"}"#))
                        .await
                        .expect("send Engine.IO open");
                    socket.next().await;
                    socket
                        .send(Message::text(r#"40{"sid":"test"}"#))
                        .await
                        .expect("send Socket.IO connect");
                }
                socket
            });
            let (event_tx, event_rx) = mpsc::unbounded_channel();
            let (_command_tx, mut command_rx) = mpsc::unbounded_channel();
            let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let mut list_ids = BTreeSet::new();
            let connection = run_connection(
                client_socket,
                CONNECTION_TIMING,
                &mut list_ids,
                &event_tx,
                &mut command_rx,
                &mut shutdown_rx,
            );
            tokio::pin!(connection);
            let deadline = if complete_handshake {
                CONNECTION_TIMING.read_timeout
            } else {
                CONNECTION_TIMING.handshake_timeout
            };
            let end = tokio::select! {
                result = &mut connection => result,
                _ = tokio::time::sleep(deadline) => connection.await,
            };
            assert!(matches!(end, ConnectionEnd::Disconnected(reason) if reason == expected));
            drop(event_rx);
            server.abort();
        }
    }

    #[kramli_test_macros::tokio_test(paused_time)]
    async fn socket_connected_heartbeat_uses_virtual_time() {
        let packets = [r#"0{"sid":"test"}"#, r#"40{"sid":"test"}"#];
        let mut framed = Vec::new();
        for packet in packets {
            framed.extend_from_slice(&[0x81, packet.len() as u8]);
            framed.extend_from_slice(packet.as_bytes());
        }
        let socket = held_memory_socket(framed, MemoryWriteMode::Ready).await;
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let (_command_tx, mut command_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let mut list_ids = BTreeSet::new();
        let connection = run_connection(
            socket,
            CONNECTION_TIMING,
            &mut list_ids,
            &event_tx,
            &mut command_rx,
            &mut shutdown_rx,
        );
        tokio::pin!(connection);
        tokio::select! {
            end = &mut connection => panic!("connection ended before heartbeat: {end:?}"),
            _ = tokio::time::sleep(CONNECTION_TIMING.client_ping_interval) => {}
        }
        shutdown_tx.send(true).expect("request connection shutdown");
        assert!(matches!(connection.await, ConnectionEnd::Stop));
    }

    #[kramli_test_macros::tokio_test]
    async fn wait_for_reconnect_records_commands_and_honors_channel_closure() {
        let mut list_ids = BTreeSet::from([7]);
        let (command_tx, mut command_rx) = mpsc::unbounded_channel();
        let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let waiter = tokio::spawn(async move {
            wait_for_reconnect(
                Duration::from_secs(60),
                &mut list_ids,
                &mut command_rx,
                &mut shutdown_rx,
            )
            .await
        });
        command_tx.send(LiveSubscription::Join(9)).unwrap();
        command_tx.send(LiveSubscription::Leave(7)).unwrap();
        drop(command_tx);
        assert!(!waiter.await.expect("waiter completes"));

        let (_command_tx, mut command_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        shutdown_tx.send(true).unwrap();
        let mut list_ids = BTreeSet::new();
        assert!(
            !wait_for_reconnect(
                Duration::from_secs(60),
                &mut list_ids,
                &mut command_rx,
                &mut shutdown_rx
            )
            .await
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn wait_for_reconnect_expiry_returns_true() {
        let (_command_tx, mut command_rx) = mpsc::unbounded_channel();
        let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let waiter = tokio::spawn(async move {
            wait_for_reconnect(
                Duration::ZERO,
                &mut BTreeSet::new(),
                &mut command_rx,
                &mut shutdown_rx,
            )
            .await
        });
        tokio::task::yield_now().await;
        assert!(waiter.await.expect("waiter completes"));
    }

    #[kramli_test_macros::tokio_test]
    async fn wait_for_shutdown_handles_sender_drop_and_false_changes() {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        shutdown_tx.send(false).unwrap();
        drop(shutdown_tx);
        wait_for_shutdown(&mut shutdown_rx).await;
    }

    #[kramli_test_macros::test]
    fn mutation_accessors_expose_list_and_event_type_for_all_variants() {
        let events = [
            parse_socket_io_event(r#"["list:deleted",{"list_id":1}]"#).unwrap(),
            parse_socket_io_event(r#"["item:deleted",{"list_id":2,"item_id":3}]"#).unwrap(),
            parse_socket_io_event(r#"["list:updated",{"list_id":4,"note_delta":{}}]"#).unwrap(),
            parse_socket_io_event(r#"["future:event",{"list_id":5}]"#).unwrap(),
        ];
        assert_eq!(
            events.iter().map(LiveEvent::list_id).collect::<Vec<_>>(),
            vec![Some(1), Some(2), Some(4), Some(5)]
        );
        assert_eq!(
            events.iter().map(LiveEvent::event_type).collect::<Vec<_>>(),
            vec![
                Some("list:deleted"),
                Some("item:deleted"),
                Some("list:updated"),
                Some("future:event")
            ]
        );
        let lifecycle = [
            LiveEvent::Connected { list_ids: vec![] },
            LiveEvent::Disconnected {
                reason: "offline".into(),
            },
        ];
        for event in lifecycle {
            assert_eq!(event.list_id(), None);
            assert_eq!(event.event_type(), None);
        }
    }

    #[kramli_test_macros::test]
    fn mutation_action_defaults_cover_backend_event_names() {
        for (name, expected) in [
            ("item:created", "created"),
            ("item:updated", "updated"),
            ("item:toggled", "updated"),
            ("item:progress", "updated"),
            ("item:deleted", "deleted"),
            ("items:reordered", "reordered"),
            ("items:checked_all", "checked_all"),
            ("items:cleared", "cleared"),
            ("comment:created", "comment_created"),
            ("comment:deleted", "comment_deleted"),
            ("lists:changed", "changed"),
            ("folders:changed", "changed"),
            ("list:updated", "updated"),
            ("list:deleted", "deleted"),
            ("member:added", "member_added"),
            ("member:removed", "member_removed"),
        ] {
            let event = parse_socket_io_event(&format!(r#"["{name}",{{}}]"#)).unwrap();
            assert_eq!(event.event_type(), Some(name));
            let action = match event {
                LiveEvent::ListsChanged { action, .. }
                | LiveEvent::ItemsChanged { action, .. }
                | LiveEvent::NoteChanged { action, .. }
                | LiveEvent::Other { action, .. } => action,
                _ => panic!("expected mutation event"),
            };
            assert_eq!(action, expected, "event {name}");
        }
    }

    #[kramli_test_macros::test]
    fn parsing_preserves_partial_payloads_nested_ids_and_numeric_conversions() {
        let bulk = parse_socket_io_event(
            r#"["items:reordered",{"list":{"id":12},"item_ids":[1,"2",null,3]}]"#,
        )
        .unwrap();
        assert!(
            matches!(bulk, LiveEvent::ItemsChanged { list_id: Some(12), item_ids, item_id: None, .. } if item_ids == vec![1, 2, 3])
        );

        let partial = parse_socket_io_event(
            r#"["item:updated",{"item":{"list_id":"13","id":14},"action":"custom"}]"#,
        )
        .unwrap();
        assert!(
            matches!(partial, LiveEvent::ItemsChanged { list_id: Some(13), item_id: Some(14), item_ids, action, .. } if item_ids == vec![14] && action == "custom")
        );

        let empty_ids =
            parse_socket_io_event(r#"["item:toggled",{"list_id":1,"item_id":5,"item_ids":[]}]"#)
                .unwrap();
        assert!(
            matches!(empty_ids, LiveEvent::ItemsChanged { item_ids, .. } if item_ids == vec![5])
        );

        let no_ids = parse_socket_io_event(r#"["item:toggled",{"item_ids":null}]"#).unwrap();
        assert!(matches!(no_ids, LiveEvent::ItemsChanged { item_ids, .. } if item_ids.is_empty()));

        let missing_payload = parse_socket_io_event(r#"["future:event"]"#).unwrap();
        assert!(matches!(
            missing_payload,
            LiveEvent::Other {
                payload: Value::Null,
                ..
            }
        ));

        let overflow = parse_socket_io_event(
            r#"["future:event",{"list_id":18446744073709551615,"item_id":"not-a-number"}]"#,
        )
        .unwrap();
        assert!(matches!(
            overflow,
            LiveEvent::Other {
                list_id: None,
                item_id: None,
                ..
            }
        ));

        assert_eq!(value_as_i64(&json!(u64::MAX)), None);
        assert_eq!(value_as_i64(&json!("42")), Some(42));
        assert_eq!(value_as_i64(&json!(true)), None);
    }

    #[kramli_test_macros::test]
    fn note_fields_and_list_reasons_remain_available_for_reconciliation() {
        let note = parse_socket_io_event(
            r#"["list:updated",{"list_id":8,"note_content":"text","note_delta":{"ops":[]},"note_version":"9","note_edited_at":"now"}]"#,
        )
        .unwrap();
        match note {
            LiveEvent::NoteChanged {
                note_content,
                note_delta,
                note_version,
                action,
                raw,
                ..
            } => {
                assert_eq!(note_content, Some(json!("text")));
                assert_eq!(note_delta, Some(json!({"ops": []})));
                assert_eq!(note_version, Some(9));
                assert_eq!(action, "updated");
                assert_eq!(raw[0], "list:updated");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        let member = parse_socket_io_event(
            r#"["member:added",{"list":{"id":8,"name":"Shared"},"reason":"invite"}]"#,
        )
        .unwrap();
        assert!(
            matches!(member, LiveEvent::ListsChanged { list_id: Some(8), list: Some(_), reason, action, .. } if reason.as_deref() == Some("invite") && action == "member_added")
        );
        let general = parse_socket_io_event(r#"["lists:changed",{}]"#).unwrap();
        assert!(matches!(
            general,
            LiveEvent::ListsChanged {
                list: None,
                reason: None,
                ..
            }
        ));
    }
}
