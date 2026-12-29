use crate::mentions::MentionCompletionState;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use serde_json::{json, Value};

use crate::calendar_events::CalendarEvent;
use crate::i18n::tr;

use super::interaction::{fit_display_cell, ConfirmationKind, TextBuffer};
use super::operations::OperationResult;
use super::*;

const FIELD_COUNT: usize = 4;

impl App {
    pub(crate) fn apply_focus_session_detail(
        &mut self,
        event_id: String,
        result: Result<Value, String>,
    ) {
        if self.loading_focus_session.as_deref() != Some(event_id.as_str()) {
            return;
        }
        self.loading_focus_session = None;
        let event = self
            .calendar_view
            .range
            .as_ref()
            .and_then(|range| range.events.iter().find(|event| event.id == event_id))
            .cloned();
        let Some(event) = event else {
            self.set_error_status(tr("calendar-no-events"));
            return;
        };
        match result {
            Ok(payload) => {
                let session = payload.get("session").unwrap_or(&payload);
                let Some(session_id) = session.get("id").and_then(Value::as_i64).or(event.focus_id)
                else {
                    self.set_error_status(tr("tui-calendar-read-only"));
                    return;
                };
                self.focus_session_editor =
                    Some(focus_editor_from_session(&event, session_id, session));
            }
            Err(error) => self.set_error_status(error),
        }
    }

    pub(crate) fn handle_focus_session_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Esc {
            if self
                .focus_session_editor
                .as_ref()
                .is_some_and(|editor| editor.mention_start.is_some())
            {
                if let Some(editor) = self.focus_session_editor.as_mut() {
                    editor.mention_start = None;
                }
                return;
            }
            if self
                .focus_session_editor
                .as_ref()
                .is_some_and(FocusSessionEditorState::is_dirty)
            {
                self.confirmation = Some(ConfirmationKind::DiscardFocusSession);
            } else {
                self.focus_session_editor = None;
            }
            return;
        }
        if key.code == KeyCode::Char('d')
            && key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            self.request_delete_focus_session();
            return;
        }
        if self.handle_focus_mention_key(key) == Some(true) {
            return;
        }
        if (key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
            && key.code == KeyCode::Char('s'))
            || key.code == KeyCode::Enter
        {
            self.save_focus_session();
            return;
        }
        let Some(editor) = self.focus_session_editor.as_mut() else {
            return;
        };
        let previous_field = editor.active_field;
        match key.code {
            KeyCode::Tab | KeyCode::Down => focus_move_field(editor, 1),
            KeyCode::BackTab | KeyCode::Up => focus_move_field(editor, -1),
            _ => {
                let mut buffer = TextBuffer::new(focus_field(editor).to_string());
                buffer.cursor = editor.cursors[editor.active_field].min(buffer.value.len());
                if buffer.apply_key(key) {
                    *focus_field_mut(editor) = buffer.value;
                    editor.cursors[editor.active_field] = buffer.cursor;
                }
            }
        }
        if previous_field != editor.active_field {
            editor.mention_start = None;
        }
        self.update_focus_mention_start();
    }

    pub(crate) fn request_delete_focus_session(&mut self) {
        let (session_id, title) = if let Some(editor) = self.focus_session_editor.as_ref() {
            (editor.session_id, editor.title.clone())
        } else if let Some(event) = self.selected_calendar_event() {
            let Some(session_id) = event.focus_id else {
                self.status = Some(tr("tui-calendar-read-only"));
                return;
            };
            (session_id, event.title.clone())
        } else {
            self.status = Some(tr("calendar-no-events"));
            return;
        };
        self.confirmation = Some(ConfirmationKind::DeleteFocusSession { session_id, title });
    }

    pub(crate) fn delete_focus_session(&mut self, session_id: i64) {
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            OperationResult::FocusSessionDeleted {
                session_id,
                result: api.delete(&format!("/focus/sessions/{session_id}")).await,
            }
        });
        self.focus_session_editor = None;
    }

    fn save_focus_session(&mut self) {
        let Some(editor) = self.focus_session_editor.as_ref() else {
            return;
        };
        let title = editor.title.trim();
        let start_time = editor.start_time.trim();
        let end_time = editor.end_time.trim();
        if title.is_empty() {
            self.editor_status = Some(tr("label-text"));
            return;
        }
        let Some(start) = crate::calendar_events::parse_minutes(start_time) else {
            self.editor_status = Some(tr("tui-focus-invalid-time"));
            return;
        };
        let Some(end) = crate::calendar_events::parse_minutes(end_time) else {
            self.editor_status = Some(tr("tui-focus-invalid-time"));
            return;
        };
        if end <= start {
            self.editor_status = Some(tr("tui-focus-invalid-duration"));
            return;
        }
        let session_id = editor.session_id;
        let times_changed =
            editor
                .original_times
                .as_ref()
                .is_none_or(|(original_start, original_end)| {
                    original_start.trim() != start_time || original_end.trim() != end_time
                });
        let body = if times_changed {
            json!({
                "task_text": title,
                "note": editor.note.trim(),
                "started_at": format!("{}T{}:00", format_iso_date(editor.date), start_time),
                "ended_at": format!("{}T{}:00", format_iso_date(editor.date), end_time),
            })
        } else {
            json!({
                "task_text": title,
                "note": editor.note.trim(),
            })
        };
        let api = self.api.clone();
        self.editor_status = None;
        self.spawn_operation(None, async move {
            OperationResult::FocusSessionUpdated {
                result: api
                    .patch_json(&format!("/focus/sessions/{session_id}"), &body)
                    .await,
            }
        });
    }

    pub(crate) fn handle_focus_session_mouse(&mut self, mouse: MouseEvent, area: Rect) {
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return;
        }
        let layout = focus_session_layout(area);
        if !rect_contains(layout.outer, mouse.column, mouse.row) {
            if self
                .focus_session_editor
                .as_ref()
                .is_some_and(FocusSessionEditorState::is_dirty)
            {
                self.confirmation = Some(ConfirmationKind::DiscardFocusSession);
            } else {
                self.focus_session_editor = None;
            }
            return;
        }
        if rect_contains(layout.save, mouse.column, mouse.row) {
            self.save_focus_session();
            return;
        }
        if rect_contains(layout.cancel, mouse.column, mouse.row) {
            self.handle_focus_session_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
            return;
        }
        if rect_contains(layout.delete, mouse.column, mouse.row) {
            self.request_delete_focus_session();
            return;
        }
        if let Some(editor) = self.focus_session_editor.as_mut() {
            for (index, rect) in layout.fields.iter().enumerate() {
                if rect_contains(*rect, mouse.column, mouse.row) {
                    editor.active_field = index;
                    editor.cursors[index] = focus_field(editor).len();
                    return;
                }
            }
        }
    }

    pub(crate) fn apply_focus_session_update_to_range(
        &mut self,
        event_id: Option<&str>,
        updated: &Value,
    ) {
        let session = updated.get("session").unwrap_or(updated);
        for range in self
            .calendar_view
            .range_cache
            .values_mut()
            .chain(self.calendar_view.range.as_mut())
        {
            for event in &mut range.events {
                if event_id.is_some_and(|id| id == event.id)
                    || session.get("id").and_then(Value::as_i64) == event.focus_id
                {
                    apply_session_to_event(event, session);
                }
            }
        }
        self.mark_cache_dirty();
    }

    pub(crate) fn update_focus_event(&mut self, event_id: Option<&str>, event: CalendarEvent) {
        for range in self
            .calendar_view
            .range_cache
            .values_mut()
            .chain(self.calendar_view.range.as_mut())
        {
            if let Some(index) = range.events.iter().position(|current| {
                event_id.is_some_and(|id| id == current.id) || current.focus_id == event.focus_id
            }) {
                range.events[index] = event.clone();
            }
        }
        self.mark_cache_dirty();
    }

    pub(crate) fn remove_focus_session(&mut self, session_id: i64) {
        for range in self
            .calendar_view
            .range_cache
            .values_mut()
            .chain(self.calendar_view.range.as_mut())
        {
            range
                .events
                .retain(|event| event.focus_id != Some(session_id));
        }
        if self
            .selected_calendar_event()
            .is_some_and(|event| event.focus_id == Some(session_id))
        {
            self.calendar_view.selected_event_id = None;
        }
        self.focus_session_editor = None;
        self.mark_cache_dirty();
    }

    pub(crate) fn refresh_calendar_after_focus_change(&mut self) {
        self.calendar_view.range_cache.clear();
        self.ensure_calendar_range(true);
    }
}

fn focus_editor_from_session(
    event: &CalendarEvent,
    session_id: i64,
    session: &Value,
) -> FocusSessionEditorState {
    let date = parse_iso_date(&event.date).unwrap_or_else(today_utc);
    let title = session
        .get("task_text")
        .and_then(Value::as_str)
        .unwrap_or(event.title.as_str())
        .to_string();
    let start_time = session
        .get("start_time")
        .and_then(Value::as_str)
        .or(event.start_time.as_deref())
        .unwrap_or("00:00")
        .to_string();
    let end_time = session
        .get("end_time")
        .and_then(Value::as_str)
        .or(event.end_time.as_deref())
        .unwrap_or("00:30")
        .to_string();
    let note = session
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let original = Box::new(FocusSessionEditorValues {
        title: title.clone(),
        start_time: start_time.clone(),
        end_time: end_time.clone(),
        note: note.clone(),
    });
    FocusSessionEditorState {
        session_id,
        date,
        title: title.clone(),
        start_time: start_time.clone(),
        end_time: end_time.clone(),
        note: note.clone(),
        original_times: Some((start_time.clone(), end_time.clone())),
        active_field: 0,
        cursors: [title.len(), start_time.len(), end_time.len(), note.len()],
        original,
        mention_completion: MentionCompletionState::default(),
        mention_start: None,
    }
}

fn apply_session_to_event(event: &mut CalendarEvent, session: &Value) {
    if let Some(value) = session.get("task_text").and_then(Value::as_str) {
        event.title = value.to_string();
    }
    if let Some(value) = session.get("start_time").and_then(Value::as_str) {
        event.start_time = Some(value.to_string());
    }
    if let Some(value) = session.get("end_time").and_then(Value::as_str) {
        event.end_time = Some(value.to_string());
    }
    for (key, target) in [
        ("started_at", &mut event.started_at),
        ("ended_at", &mut event.ended_at),
        ("completed_at", &mut event.completed_at),
        ("note", &mut event.note),
    ] {
        if let Some(value) = session.get(key) {
            *target = value.as_str().map(str::to_string);
        }
    }
    if let Some(value) = session.get("duration_seconds").and_then(Value::as_i64) {
        event.duration_minutes = Some((value / 60).max(1));
    }
}

pub(crate) fn focus_field(editor: &FocusSessionEditorState) -> &str {
    match editor.active_field {
        0 => &editor.title,
        1 => &editor.start_time,
        2 => &editor.end_time,
        _ => &editor.note,
    }
}

pub(crate) fn focus_field_mut(editor: &mut FocusSessionEditorState) -> &mut String {
    match editor.active_field {
        0 => &mut editor.title,
        1 => &mut editor.start_time,
        2 => &mut editor.end_time,
        _ => &mut editor.note,
    }
}

fn focus_move_field(editor: &mut FocusSessionEditorState, delta: isize) {
    editor.active_field =
        (editor.active_field as isize + delta).clamp(0, FIELD_COUNT as isize - 1) as usize;
}

#[derive(Clone, Copy)]
struct FocusSessionLayout {
    outer: Rect,
    fields: [Rect; FIELD_COUNT],
    save: Rect,
    delete: Rect,
    cancel: Rect,
}

fn focus_session_layout(area: Rect) -> FocusSessionLayout {
    let (outer, inner) = centered_popup(area, 54, 76, 15, 18);
    let fields = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2); FIELD_COUNT])
        .split(Rect::new(inner.x, inner.y + 2, inner.width, 8));
    let buttons = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(9),
            Constraint::Length(11),
            Constraint::Min(1),
            Constraint::Length(9),
        ])
        .split(Rect::new(
            inner.x,
            inner.bottom().saturating_sub(2),
            inner.width,
            1,
        ));
    FocusSessionLayout {
        outer,
        fields: [fields[0], fields[1], fields[2], fields[3]],
        delete: buttons[0],
        cancel: buttons[1],
        save: buttons[3],
    }
}

pub(crate) fn draw_focus_session_editor(frame: &mut Frame<'_>, app: &App) {
    let Some(editor) = app.focus_session_editor.as_ref() else {
        return;
    };
    let layout = focus_session_layout(frame.area());
    frame.render_widget(Clear, layout.outer);
    let (outer, inner) = centered_popup(frame.area(), 54, 76, 15, 18);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(ACCENT()))
            .style(Style::default().bg(SURFACE_BG()))
            .title(tr("tui-focus-edit-title")),
        outer,
    );
    frame.render_widget(
        Paragraph::new(format_iso_date(editor.date)).style(Style::default().fg(MUTED_TEXT())),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    for (index, rect) in layout.fields.iter().enumerate() {
        let label = match index {
            0 => tr("label-text"),
            1 => tr("tui-focus-start"),
            2 => tr("tui-focus-end"),
            _ => tr("label-notes"),
        };
        frame.render_widget(
            Paragraph::new(label).style(Style::default().fg(MUTED_TEXT())),
            Rect::new(rect.x, rect.y, rect.width, 1),
        );
        let active = editor.active_field == index;
        let mut buffer = TextBuffer::new(match index {
            0 => editor.title.clone(),
            1 => editor.start_time.clone(),
            2 => editor.end_time.clone(),
            _ => editor.note.clone(),
        });
        buffer.cursor = editor.cursors[index].min(buffer.value.len());
        frame.render_widget(
            Paragraph::new(fit_display_cell(
                &buffer.rendered_value(),
                rect.width.saturating_sub(2) as usize,
            ))
            .style(if active {
                Style::default().fg(Color::White).bg(FIELD_BG())
            } else {
                Style::default().fg(Color::White)
            }),
            Rect::new(rect.x + 1, rect.y + 1, rect.width.saturating_sub(2), 1),
        );
    }
    let status = app
        .editor_status
        .clone()
        .unwrap_or_else(|| tr("tui-focus-controls"));
    frame.render_widget(
        Paragraph::new(status)
            .wrap(Wrap { trim: true })
            .style(Style::default().fg(MUTED_TEXT())),
        Rect::new(inner.x, inner.bottom().saturating_sub(4), inner.width, 2),
    );
    for (rect, label, style) in [
        (
            layout.delete,
            " [^D] ",
            Style::default().fg(Color::Rgb(255, 133, 126)),
        ),
        (layout.cancel, " [Esc] ", Style::default().fg(MUTED_TEXT())),
        (
            layout.save,
            " [✓] ",
            Style::default().fg(theme::readable_on_save()).bg(SAVE_BG()),
        ),
    ] {
        frame.render_widget(Paragraph::new(label).style(style), rect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::existing_tests::test_app;

    #[kramli_test_macros::test]
    fn session_editor_preserves_unicode_text_positions() {
        let event: CalendarEvent = serde_json::from_value(json!({
            "id": "focus:8:2026-12-28",
            "kind": "focus",
            "focus_id": 8,
            "title": "Arbeit",
            "date": "2026-12-28",
            "start_time": "09:00",
            "end_time": "10:00"
        }))
        .unwrap();
        let mut app = test_app();
        app.focus_session_editor = Some(focus_editor_from_session(
            &event,
            8,
            &json!({
                "id": 8,
                "task_text": "Arbeit",
                "start_time": "09:00",
                "end_time": "10:00",
                "note": ""
            }),
        ));
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()));
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        assert_eq!(app.focus_session_editor.as_ref().unwrap().title, "Arbet");
        assert!(app.focus_session_editor.as_ref().unwrap().is_dirty());
    }

    #[kramli_test_macros::test]
    fn mention_completion_works_in_title_and_note_but_not_time_fields() {
        let event: CalendarEvent = serde_json::from_value(json!({
            "id": "focus:8:2026-12-28", "kind": "focus", "focus_id": 8,
            "title": "Ask @Jo", "date": "2026-12-28"
        }))
        .unwrap();
        let mut app = crate::tui::existing_tests::test_app();
        app.lists = vec![crate::tui::existing_tests::test_list()];
        app.members_cache.insert(
            1,
            vec![serde_json::from_value(json!({
                "user_id": 42, "kramli_id": "johannes", "display_name": "Johannes"
            }))
            .unwrap()],
        );
        app.focus_session_editor = Some(focus_editor_from_session(
            &event,
            8,
            &json!({
                "id": 8, "start_time": "09:00", "end_time": "10:00"
            }),
        ));
        app.update_focus_mention_start();
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert_eq!(
            app.focus_session_editor.as_ref().unwrap().title,
            "Ask @johannes"
        );
        assert!(app.pending_operations.is_empty());
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
        assert_eq!(app.focus_session_editor.as_ref().unwrap().active_field, 1);
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::empty()));
        assert_eq!(
            app.focus_session_editor.as_ref().unwrap().start_time,
            "09:00@"
        );
        assert!(app
            .focus_session_editor
            .as_ref()
            .unwrap()
            .mention_start
            .is_none());
    }

    #[kramli_test_macros::tokio_test]
    async fn edited_session_sends_real_times_and_deletion_is_confirmed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let base_url = format!("http://{address}");
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let requests = tokio::spawn(async move {
            let _ = ready.await;
            let mut requests = Vec::new();
            for response in [
                json!({"ok": true, "session": {"id": 8, "task_text": "Reviewed", "start_time": "09:15", "end_time": "10:30", "note": "Notes"}}),
                json!({"ok": true}),
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0_u8; 8192];
                let expected = loop {
                    let count = tokio::io::AsyncReadExt::read(&mut stream, &mut chunk)
                        .await
                        .unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&chunk[..count]);
                    if let Some(header_end) = bytes.windows(4).position(|part| part == b"\r\n\r\n")
                    {
                        let headers = String::from_utf8_lossy(&bytes[..header_end]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|value| value.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        break header_end + 4 + length;
                    }
                };
                while bytes.len() < expected {
                    let count = tokio::io::AsyncReadExt::read(&mut stream, &mut chunk)
                        .await
                        .unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&chunk[..count]);
                }
                let request = String::from_utf8(bytes).unwrap();
                let (head, body) = request.split_once("\r\n\r\n").unwrap();
                requests.push((
                    head.lines().next().unwrap().to_string(),
                    serde_json::from_str::<Value>(body).unwrap_or(Value::Null),
                ));
                let payload = response.to_string();
                tokio::io::AsyncWriteExt::write_all(&mut stream, format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                ).as_bytes()).await.unwrap();
            }
            requests
        });
        let mut app = App::new(ApiClient::for_tests(&base_url));
        let event: CalendarEvent = serde_json::from_value(json!({
            "id": "focus:8:2026-12-28", "kind": "focus", "focus_id": 8,
            "title": "Original", "date": "2026-12-28"
        }))
        .unwrap();
        app.focus_session_editor = Some(focus_editor_from_session(
            &event,
            8,
            &json!({
                "id": 8, "task_text": "Original", "start_time": "09:00", "end_time": "10:00"
            }),
        ));
        app.focus_session_editor.as_mut().unwrap().title = "Reviewed".into();
        app.focus_session_editor.as_mut().unwrap().start_time = "09:15".into();
        app.focus_session_editor.as_mut().unwrap().end_time = "10:30".into();
        app.focus_session_editor.as_mut().unwrap().note = "Notes".into();
        app.save_focus_session();
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.focus_session_editor.is_none());
        app.focus_session_editor = Some(focus_editor_from_session(&event, 8, &json!({"id": 8})));
        app.request_delete_focus_session();
        app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        app.settle_operation(app.next_operation_id).await.unwrap();
        let requests = requests.await.unwrap();
        assert_eq!(requests[0].0, "PATCH /api/focus/sessions/8 HTTP/1.1");
        assert_eq!(requests[0].1["started_at"], "2026-12-28T09:15:00");
        assert_eq!(requests[0].1["ended_at"], "2026-12-28T10:30:00");
        assert_eq!(requests[0].1["task_text"], "Reviewed");
        assert_eq!(requests[0].1["note"], "Notes");
        assert_eq!(requests[1].0, "DELETE /api/focus/sessions/8 HTTP/1.1");
    }

    #[kramli_test_macros::test]
    fn text_fields_accept_d_and_ctrl_d_requests_delete_confirmation() {
        let event: CalendarEvent = serde_json::from_value(json!({
            "id": "focus:8:2026-12-28", "kind": "focus", "focus_id": 8,
            "title": "Arbeit", "date": "2026-12-28"
        }))
        .unwrap();
        let mut app = test_app();
        app.focus_session_editor = Some(focus_editor_from_session(
            &event,
            8,
            &json!({"id": 8, "task_text": "Arbeit"}),
        ));
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::empty()));
        assert_eq!(app.focus_session_editor.as_ref().unwrap().title, "Arbeitd");
        assert!(app.confirmation.is_none());
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(matches!(
            app.confirmation,
            Some(ConfirmationKind::DeleteFocusSession { session_id: 8, .. })
        ));
        app.confirmation = None;
        app.request_quit();
        assert!(matches!(app.confirmation, Some(ConfirmationKind::Quit)));
        assert!(!app.should_quit);
    }

    #[kramli_test_macros::test]
    fn failed_session_save_retains_the_edited_values_and_reports_an_error() {
        let event: CalendarEvent = serde_json::from_value(json!({
            "id": "focus:8:2026-12-28", "kind": "focus", "focus_id": 8,
            "title": "Original", "date": "2026-12-28"
        }))
        .unwrap();
        let mut app = test_app();
        app.focus_session_editor = Some(focus_editor_from_session(
            &event,
            8,
            &json!({"id": 8, "task_text": "Original"}),
        ));
        app.focus_session_editor.as_mut().unwrap().title = "Edited".into();
        app.pending_operations.insert(
            1,
            crate::tui::operations::PendingOperation {
                editor: None,
                list_id: Some(1),
                before_items: None,
                toggle: None,
            },
        );
        app.apply_operation_result(
            1,
            OperationResult::FocusSessionUpdated {
                result: Err("offline".into()),
            },
        );
        assert_eq!(app.focus_session_editor.as_ref().unwrap().title, "Edited");
        assert_eq!(app.editor_status.as_deref(), Some("offline"));
        assert!(app.status_is_error);
    }

    #[kramli_test_macros::test]
    fn focus_field_changes_preserve_the_cursor_position() {
        let event: CalendarEvent = serde_json::from_value(json!({
            "id": "focus:8:2026-12-28", "kind": "focus", "focus_id": 8,
            "title": "Arbeit", "date": "2026-12-28"
        }))
        .unwrap();
        let mut app = test_app();
        app.focus_session_editor = Some(focus_editor_from_session(
            &event,
            8,
            &json!({
                "id": 8, "task_text": "Arbeit"
            }),
        ));
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()));
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
        app.handle_focus_session_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()));
        app.handle_focus_session_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        assert_eq!(app.focus_session_editor.as_ref().unwrap().title, "Arbt");
    }
}
