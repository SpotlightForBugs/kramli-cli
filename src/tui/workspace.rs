use crossterm::event::{KeyCode, KeyEvent};
use serde_json::{Map, Value};

use crate::i18n::{tr, tr_args};
use crate::schedule_text::SentenceSchedule;

use super::interaction::{
    fit_display_cell, handle_grouped_editor_key, is_palette_shortcut, paste_into_editor,
    wrap_display_lines, ConfirmationKind, PaletteKey, TextBuffer,
};
use super::operations::OperationResult;
use super::*;

impl App {
    pub(crate) fn refresh_quick_add_schedule_preview(&mut self) {
        self.quick_add_schedule_generation = self.quick_add_schedule_generation.wrapping_add(1);
        self.quick_add_schedule_preview = None;
        self.quick_add_schedule_loading = false;
        let generation = self.quick_add_schedule_generation;
        let Some(text) = self
            .editor
            .as_ref()
            .filter(|editor| editor.mode == EditorMode::QuickAdd)
            .map(|editor| editor.text.clone())
        else {
            return;
        };
        if !quick_add_schedule_candidate(&text) {
            return;
        }
        self.quick_add_schedule_loading = true;
        if let Some(task) = self.quick_add_schedule_task.take() {
            task.abort();
        }
        let api = self.api.clone();
        let (default_field, reference_date) = self.quick_add_schedule_context();
        self.quick_add_schedule_task = Some(self.spawn_load(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let result = if let Some(reference_date) = reference_date {
                crate::schedule_text::resolve_sentence_schedule_with_context(
                    &api,
                    &text,
                    default_field,
                    Some(reference_date.as_str()),
                )
                .await
            } else {
                crate::schedule_text::resolve_sentence_schedule(&api, &text).await
            }
            .unwrap_or(None);
            super::LoadMessage::QuickAddSchedulePreview {
                generation,
                text,
                result,
            }
        }));
    }

    fn quick_add_schedule_context(&self) -> (&'static str, Option<String>) {
        if matches!(self.mode, ViewMode::Calendar | ViewMode::UnifiedCalendar) {
            (
                "planned",
                Some(format_iso_date(self.calendar_selected_or_today())),
            )
        } else {
            ("due", None)
        }
    }

    pub(crate) fn apply_quick_add_schedule_preview(
        &mut self,
        generation: u64,
        text: String,
        result: Option<SentenceSchedule>,
    ) {
        if generation != self.quick_add_schedule_generation
            || self
                .editor
                .as_ref()
                .is_none_or(|editor| editor.mode != EditorMode::QuickAdd || editor.text != text)
        {
            return;
        }
        self.quick_add_schedule_loading = false;
        self.quick_add_schedule_preview = result;
    }

    pub(crate) fn start_save_editor(&mut self) -> Result<(), String> {
        self.drain_load_messages();
        let Some(editor) = self.editor.as_ref().cloned() else {
            return Ok(());
        };
        if self.pending_operations.values().any(|pending| {
            pending.editor.as_ref().is_some_and(|pending_editor| {
                pending_editor.mode == editor.mode
                    && pending_editor.item_id == editor.item_id
                    && workspace::editor_values(pending_editor) == workspace::editor_values(&editor)
            })
        }) {
            return Ok(());
        }
        match editor.mode {
            EditorMode::Filter => return self.save_filter_editor(&editor),
            EditorMode::Palette => return Ok(()),
            EditorMode::FolderName => {
                self.save_folder_name(&editor);
                return Ok(());
            }
            EditorMode::Note => {
                self.save_note_editor(&editor);
                return Ok(());
            }
            EditorMode::Attachment => {
                self.start_attachment_upload(&editor);
                return Ok(());
            }
            _ => {}
        }
        if !self.task_mutation_allowed() {
            self.editor = None;
            return Ok(());
        }
        let text = editor.text.trim().to_string();
        if text.is_empty() {
            self.set_error_status(tr("label-text"));
            self.editor_status = Some(tr("label-text"));
            return Ok(());
        }
        if editor.mode == EditorMode::Comment {
            self.save_comment_editor(&editor, &text);
            return Ok(());
        }
        let (due_date, progress, current_progress) = if editor.mode == EditorMode::QuickAdd {
            (String::default(), String::default(), String::default())
        } else {
            let Some(values) = self.validate_editor_schedule_and_progress(&editor) else {
                return Ok(());
            };
            values
        };
        let mut body =
            build_item_editor_body(&editor, &text, &due_date, &progress, &current_progress)?;
        if editor.mode == EditorMode::QuickAdd
            && matches!(self.mode, ViewMode::Calendar | ViewMode::UnifiedCalendar)
        {
            body.insert(
                "planned_date".to_string(),
                Value::String(format_iso_date(self.calendar_selected_or_today())),
            );
        }
        self.persist_item_editor(editor, body);
        Ok(())
    }

    pub(crate) fn persist_item_editor(&mut self, editor: EditorState, body: Map<String, Value>) {
        let Some(list_id) = self.calendar_destination_list_id() else {
            return;
        };
        let mode = editor.mode;
        let item_id = editor.item_id;
        let before_items = (mode == EditorMode::Edit || mode == EditorMode::QuickAdd)
            .then(|| (list_id, self.items.clone()));
        if mode == EditorMode::Edit {
            if let Some(item_id) = item_id {
                if let Some(item) = self.items.iter_mut().find(|item| item.id == item_id) {
                    for (name, value) in &body {
                        let field = match name.as_str() {
                            "text" => {
                                item.text = value.as_str().unwrap_or_default().to_string();
                                continue;
                            }
                            "due_date" => &mut item.due_date,
                            "due_time" => &mut item.due_time,
                            "planned_date" => &mut item.planned_date,
                            "planned_time" => &mut item.planned_time,
                            "notes" => &mut item.notes,
                            "repeat_label" => &mut item.repeat_label,
                            _ => continue,
                        };
                        *field = value.as_str().map(str::to_string);
                    }
                    if let Some(priority) = body.get("priority").and_then(Value::as_str) {
                        item.priority = Some(priority.to_string());
                    }
                    if let Some(progress) = body.get("progress").and_then(Value::as_str) {
                        item.progress = Some(progress.to_string());
                    }
                }
            }
        } else if mode == EditorMode::QuickAdd {
            let text = body
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if let Ok(optimistic) = serde_json::from_value::<ListItem>(serde_json::json!({
                "id": -(self.next_operation_id.wrapping_add(1) as i64),
                "text": text,
                "list_id": list_id,
            })) {
                self.items.push(optimistic);
                self.selected_item = self.items.len().saturating_sub(1);
            }
            self.editor = None;
        }
        let api = self.api.clone();
        let (default_field, reference_date) = self.quick_add_schedule_context();
        self.spawn_operation(Some(editor), async move {
            let mut body = body;
            if mode == EditorMode::QuickAdd {
                if let Some(text) = body.get("text").and_then(Value::as_str) {
                    if quick_add_schedule_candidate(text) {
                        if let Some(schedule) =
                            crate::schedule_text::resolve_sentence_schedule_with_context(
                                &api,
                                text,
                                default_field,
                                reference_date.as_deref(),
                            )
                            .await
                            .unwrap_or(None)
                        {
                            apply_sentence_schedule(&mut body, schedule);
                        }
                    }
                }
            }
            let result = match mode {
                EditorMode::Create | EditorMode::QuickAdd => {
                    api.post(&format!("/lists/{list_id}/items"), &Value::Object(body))
                        .await
                }
                _ => {
                    let Some(item_id) = item_id else {
                        return OperationResult::ItemSaved {
                            mode,
                            result: Err(tr_args("cli-item-not-found", &[("id", "0".to_string())])),
                        };
                    };
                    api.put(&format!("/items/{item_id}"), &Value::Object(body))
                        .await
                }
            };
            OperationResult::ItemSaved { mode, result }
        });
        if let Some(pending) = self.pending_operations.get_mut(&self.next_operation_id) {
            pending.before_items = before_items;
        }
    }

    pub(crate) fn open_quick_add(&mut self) -> Result<(), String> {
        if !self.task_mutation_allowed() {
            return Ok(());
        }
        if self.calendar_destination_list_id().is_none() {
            self.status = Some(
                if matches!(self.mode, ViewMode::Calendar | ViewMode::UnifiedCalendar)
                    && self.calendar_view.scope == calendar_view::CalendarScope::Unified
                {
                    tr("tui-calendar-personal-unavailable")
                } else {
                    tr("output-no-lists")
                },
            );
            return Ok(());
        }
        self.editor_status = None;
        self.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        self.refresh_quick_add_schedule_preview();
        Ok(())
    }

    pub(crate) fn open_palette(&mut self) {
        let mut editor = EditorState::blank(EditorMode::Palette, None);
        editor.palette = Some(interaction::CommandPalette::default());
        self.editor = Some(editor);
    }

    pub(crate) fn request_editor_close(&mut self) {
        if self.editor.as_ref().is_some_and(EditorState::is_dirty)
            || self
                .focus_session_editor
                .as_ref()
                .is_some_and(FocusSessionEditorState::is_dirty)
        {
            self.confirmation = Some(ConfirmationKind::DiscardEditor);
        } else {
            self.editor = None;
            self.editor_status = None;
        }
    }

    pub(crate) fn request_quit(&mut self) {
        if self.editor.as_ref().is_some_and(EditorState::is_dirty)
            || self
                .focus_session_editor
                .as_ref()
                .is_some_and(FocusSessionEditorState::is_dirty)
            || self
                .note_editor
                .as_ref()
                .is_some_and(|editor| editor.document.is_dirty())
        {
            self.confirmation = Some(ConfirmationKind::Quit);
        } else {
            self.should_quit = true;
        }
    }

    pub(crate) fn handle_workspace_key(&mut self, key: KeyEvent) -> Result<bool, String> {
        if self.handle_confirmation_key(key) {
            return Ok(true);
        }
        if self.editor.is_none() && is_palette_shortcut(key) {
            self.open_palette();
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) async fn handle_grouped_editor_key(&mut self, key: KeyEvent) -> Result<(), String> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            return self.start_save_editor();
        }
        if key.code == KeyCode::Esc {
            if self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.mention_start.is_some())
            {
                if let Some(editor) = self.editor.as_mut() {
                    editor.mention_start = None;
                }
                return Ok(());
            }
            self.request_editor_close();
            return Ok(());
        }
        let Some(mode) = self.editor.as_ref().map(|editor| editor.mode) else {
            return Ok(());
        };
        if mode == EditorMode::Palette {
            return self.handle_palette_editor_key(key).await;
        }
        let active_field = self.editor.as_ref().map(|editor| editor.active_field);
        if self.handle_editor_mention_key(key) == Some(true) {
            if mode == EditorMode::QuickAdd {
                self.refresh_quick_add_schedule_preview();
            }
            return Ok(());
        }
        if should_submit_editor_key(mode, active_field, key) {
            return self.start_save_editor();
        }
        if matches!(mode, EditorMode::Create | EditorMode::Edit)
            && active_field == Some(EditorField::Text)
            && key.code == KeyCode::Down
        {
            if let Some(editor) = self.editor.as_mut() {
                interaction::move_field(editor, 1);
            }
            return Ok(());
        }
        let choices = if matches!(mode, EditorMode::Create | EditorMode::Edit)
            && active_field == Some(EditorField::Progress)
        {
            self.progress_choices()
        } else {
            Vec::new()
        };
        let text_before = self.editor.as_ref().map(|editor| editor.text.clone());
        let tags = if matches!(mode, EditorMode::Create | EditorMode::Edit)
            && active_field == Some(EditorField::Tags)
            && (key.modifiers.contains(KeyModifiers::ALT)
                || key.modifiers.contains(KeyModifiers::CONTROL))
            && matches!(key.code, KeyCode::Up | KeyCode::Down)
        {
            self.tag_suggestions()
        } else {
            Vec::new()
        };
        let active_field_before = active_field;
        let handled = self
            .editor
            .as_mut()
            .is_some_and(|editor| apply_grouped_editor_input(editor, mode, key, &choices, &tags));
        if active_field_before != self.editor.as_ref().map(|editor| editor.active_field) {
            if let Some(editor) = self.editor.as_mut() {
                editor.mention_start = None;
                editor.mention_completion.selected = 0;
            }
        }
        self.update_editor_mention_start();
        if mode == EditorMode::QuickAdd
            && text_before != self.editor.as_ref().map(|editor| editor.text.clone())
        {
            self.refresh_quick_add_schedule_preview();
        }
        if !handled {
            self.editor_status = Some(tr("tui-input-invalid"));
        }
        Ok(())
    }

    async fn handle_palette_editor_key(&mut self, key: KeyEvent) -> Result<(), String> {
        let result = self
            .editor
            .as_mut()
            .and_then(|editor| editor.palette.as_mut())
            .map(|palette| palette.handle_key(key, &self.key_bindings));
        match result {
            Some(PaletteKey::Close) => self.editor = None,
            Some(PaletteKey::Run(action)) => {
                self.editor = None;
                if let Some(action) = action {
                    self.trigger_footer_action(action).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn handle_confirmation_key(&mut self, key: KeyEvent) -> bool {
        let Some(confirmation) = self.confirmation.clone() else {
            return false;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.confirmation = None;
            }
            KeyCode::Enter
            | KeyCode::Char('y')
            | KeyCode::Char('Y')
            | KeyCode::Char('j')
            | KeyCode::Char('J') => {
                self.confirmation = None;
                match confirmation {
                    ConfirmationKind::DeleteItem { item_id, .. } => {
                        self.delete_confirmed_item(item_id);
                    }
                    ConfirmationKind::DeleteList { list_id, .. } => {
                        self.start_delete_list(list_id);
                    }
                    ConfirmationKind::LeaveList { list_id, .. } => {
                        self.start_leave_list(list_id);
                    }
                    ConfirmationKind::DeleteFolder { folder_id, .. } => {
                        self.start_delete_folder(folder_id);
                    }
                    ConfirmationKind::DeleteComment {
                        item_id,
                        comment_id,
                        ..
                    } => {
                        self.start_comment_delete(item_id, comment_id);
                    }
                    ConfirmationKind::DeleteFocusSession { session_id, .. } => {
                        self.delete_focus_session(session_id);
                    }
                    ConfirmationKind::DiscardFocusSession => {
                        self.focus_session_editor = None;
                    }
                    ConfirmationKind::DiscardEditor => {
                        self.editor = None;
                        self.editor_status = None;
                    }
                    ConfirmationKind::Quit => self.should_quit = true,
                }
            }
            _ => {}
        }
        true
    }

    pub(crate) fn set_status_text(&mut self, text: impl Into<String>) {
        self.status = Some(text.into());
        self.status_set_at = Instant::now();
        self.status_is_error = false;
    }

    pub(crate) fn set_error_status(&mut self, text: impl Into<String>) {
        self.status = Some(text.into());
        self.status_set_at = Instant::now();
        self.status_is_error = true;
    }

    #[cfg(test)]
    pub(crate) async fn settle_next_operation(&mut self) -> Result<(), String> {
        let Some(message) = self.rx.recv().await else {
            return Ok(());
        };
        if let LoadMessage::Operation {
            operation_id,
            result,
        } = message
        {
            self.apply_operation_result(operation_id, *result);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn save_editor(&mut self) -> Result<(), String> {
        self.start_save_editor()?;
        let operation_id = self.next_operation_id;
        self.settle_operation(operation_id).await
    }

    #[cfg(test)]
    pub(crate) async fn settle_operation(&mut self, operation_id: u64) -> Result<(), String> {
        while self.pending_operations.contains_key(&operation_id) {
            let Some(message) = self.rx.recv().await else {
                return Ok(());
            };
            if let LoadMessage::Operation {
                operation_id: completed_id,
                result,
            } = message
            {
                self.apply_operation_result(completed_id, *result);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn show_members_summary(&mut self) -> Result<(), String> {
        self.start_members_summary();
        let operation_id = self.next_operation_id;
        #[cfg(test)]
        tokio::task::yield_now().await;
        if !self.pending_operations.contains_key(&operation_id) {
            return Ok(());
        }
        self.settle_operation(operation_id).await
    }
}

fn should_submit_editor_key(
    mode: EditorMode,
    active_field: Option<EditorField>,
    key: KeyEvent,
) -> bool {
    if key.code != KeyCode::Enter {
        return false;
    }
    if matches!(
        mode,
        EditorMode::QuickAdd | EditorMode::Filter | EditorMode::FolderName
    ) {
        return true;
    }
    matches!(mode, EditorMode::Create | EditorMode::Edit) && active_field == Some(EditorField::Text)
}

fn apply_grouped_editor_input(
    editor: &mut EditorState,
    mode: EditorMode,
    key: KeyEvent,
    choices: &[String],
    tags: &[String],
) -> bool {
    if matches!(mode, EditorMode::Note | EditorMode::Comment) && key.code == KeyCode::Enter {
        return paste_into_editor(editor, "\n");
    }
    if (key.modifiers.contains(KeyModifiers::ALT) || key.modifiers.contains(KeyModifiers::CONTROL))
        && matches!(key.code, KeyCode::Up | KeyCode::Down)
    {
        return interaction::apply_suggestion(
            editor,
            if key.code == KeyCode::Up { -1 } else { 1 },
            choices,
            tags,
        );
    }
    handle_grouped_editor_key(editor, key, choices)
}

pub(crate) fn draw_workspace_editor(frame: &mut Frame<'_>, app: &mut App) {
    let Some(mode) = app.editor.as_ref().map(|editor| editor.mode) else {
        return;
    };
    if app.local_search_return.is_some() {
        draw_local_search(frame, app);
        return;
    }
    if mode == EditorMode::Palette {
        draw_palette(frame, app);
        return;
    }
    if mode == EditorMode::QuickAdd {
        draw_quick_add(frame, app);
        return;
    }
    let Some(editor) = app.editor.as_mut() else {
        return;
    };
    let layout = editor_layout(frame.area());
    frame.render_widget(Clear, layout.outer);
    let title = match editor.mode {
        EditorMode::Create => tr("tui-editor-create"),
        EditorMode::Edit => tr("tui-editor-edit"),
        EditorMode::Note => tr("label-notes"),
        EditorMode::Comment => tr("label-comments"),
        EditorMode::Filter => tr("label-text"),
        EditorMode::Attachment => tr("attachment-path"),
        EditorMode::QuickAdd => tr("tui-quick-add-title"),
        EditorMode::Palette => unreachable!(),
        EditorMode::FolderName => tr("tui-folder-name-title"),
    };
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(ACCENT()))
            .style(Style::default().bg(SURFACE_BG()))
            .title(title),
        layout.outer,
    );
    let hint = if matches!(editor.mode, EditorMode::Create | EditorMode::Edit) {
        tr("tui-editor-grouped-hint")
    } else {
        tr("tui-editor-controls")
    };
    frame.render_widget(
        Paragraph::new(hint)
            .wrap(Wrap { trim: true })
            .style(Style::default().fg(MUTED_TEXT())),
        layout.progress,
    );
    if matches!(editor.mode, EditorMode::Create | EditorMode::Edit) {
        editor.expanded_sections.insert(EditorSection::Content);
        draw_grouped_fields(frame, layout.field, editor);
    } else {
        let mut buffer = TextBuffer::new(editor.text.clone());
        buffer.cursor = editor.cursor.min(editor.text.len());
        frame.render_widget(
            Paragraph::new(buffer.rendered_value()).wrap(Wrap {
                trim: editor.mode != EditorMode::Note,
            }),
            layout.field,
        );
    }
    let status = app.editor_status.clone().unwrap_or_else(|| {
        if app.saving_editor {
            tr("tui-saving")
        } else {
            String::default()
        }
    });
    frame.render_widget(
        Paragraph::new(status).style(Style::default().fg(if app.status_is_error {
            Color::Rgb(255, 133, 126)
        } else {
            STATUS_COLOR
        })),
        layout.hint,
    );
    for (rect, label, style) in [
        (
            layout.prev,
            " [←] ",
            Style::default().fg(SELECTED_FG()).bg(SELECTED_BG()),
        ),
        (
            layout.next,
            " [→] ",
            Style::default().fg(SELECTED_FG()).bg(SELECTED_BG()),
        ),
        (
            layout.save,
            " [✓] ",
            Style::default().fg(theme::readable_on_save()).bg(SAVE_BG()),
        ),
        (
            layout.cancel,
            " [✕] ",
            Style::default().fg(Color::White).bg(CANCEL_BG),
        ),
    ] {
        frame.render_widget(Paragraph::new(label).style(style), rect);
    }
}

pub(crate) fn quick_add_layout(area: Rect) -> (Rect, Rect, Rect) {
    let outer = centered_horizontal(area, 68, 11, 5);
    let rows = quick_add_rows(outer);
    let input = rows[1];
    let save = Rect::new(
        outer.x + outer.width.saturating_sub(13),
        outer.y + outer.height.saturating_sub(2),
        12,
        1,
    );
    (outer, input, save)
}

fn quick_add_rows(outer: Rect) -> std::rc::Rc<[Rect]> {
    let block = Block::default().borders(Borders::ALL);
    let inner = block.inner(outer);
    Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(inner)
}

fn quick_add_schedule_label(field: &str) -> String {
    tr(if field == "planned" {
        "tui-calendar-planned"
    } else {
        "tui-calendar-due"
    })
}

fn quick_add_schedule_summary(schedule: &SentenceSchedule) -> String {
    let mut summary = format!(
        "{} · {} {}",
        tr("tui-quick-add-duckling"),
        quick_add_schedule_label(&schedule.field),
        schedule.date
    );
    if let Some(time) = schedule.time.as_deref() {
        summary.push_str(&format!(" · {} {time}", tr("tui-quick-add-schedule-time")));
    }
    match (schedule.end_date.as_deref(), schedule.end_time.as_deref()) {
        (Some(end_date), end_time) if end_date != schedule.date => {
            summary.push_str(&format!(
                " · {} {end_date}",
                tr("tui-quick-add-schedule-until")
            ));
            if let Some(end_time) = end_time {
                summary.push_str(&format!(" {end_time}"));
            }
        }
        (_, Some(end_time)) if Some(end_time) != schedule.time.as_deref() => {
            summary.push_str(&format!(
                " · {} {end_time}",
                tr("tui-quick-add-schedule-until")
            ));
        }
        _ => {}
    }
    summary
}

fn quick_add_remaining_title(text: &str, schedule: &SentenceSchedule) -> String {
    if let (Some(start), Some(end), Some(matched_text)) = (
        schedule.matched_start,
        schedule.matched_end,
        schedule.matched_text.as_deref(),
    ) {
        if text
            .chars()
            .skip(start)
            .take(end.saturating_sub(start))
            .eq(matched_text.chars())
        {
            if let Some(remaining) =
                crate::schedule_text::remove_sentence_schedule_span(text, start, end)
            {
                return remaining;
            }
        }
    }
    let Some(matched_text) = schedule.matched_text.as_deref() else {
        return text.to_string();
    };
    let Some(start) = text.find(matched_text) else {
        return text.to_string();
    };
    let remaining = format!("{}{}", &text[..start], &text[start + matched_text.len()..]);
    let remaining = remaining.split_whitespace().collect::<Vec<_>>().join(" ");
    if remaining.is_empty() {
        text.to_string()
    } else {
        remaining
    }
}

fn quick_add_preview_lines(app: &App) -> Vec<Line<'static>> {
    let Some(editor) = app.editor.as_ref() else {
        return Vec::new();
    };
    if let Some(schedule) = app.quick_add_schedule_preview.as_ref() {
        return vec![
            Line::from(quick_add_schedule_summary(schedule)),
            Line::from(format!(
                "{}: {}",
                tr("tui-quick-add-remaining-title"),
                quick_add_remaining_title(&editor.text, schedule)
            )),
        ];
    }
    if app.quick_add_schedule_loading {
        vec![Line::from(tr("tui-quick-add-duckling-loading"))]
    } else {
        Vec::new()
    }
}

fn draw_quick_add(frame: &mut Frame<'_>, app: &App) {
    let Some(editor) = app.editor.as_ref() else {
        return;
    };
    let (outer, input, save) = quick_add_layout(frame.area());
    frame.render_widget(Clear, outer);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(ACCENT()))
        .style(Style::default().bg(SURFACE_BG()))
        .title(tr("tui-quick-add-title"));
    frame.render_widget(block, outer);
    let rows = quick_add_rows(outer);
    frame.render_widget(
        Paragraph::new(tr("tui-quick-add-hint")).style(Style::default().fg(MUTED_TEXT())),
        rows[0],
    );
    frame.render_widget(
        Paragraph::new(" ").style(Style::default().bg(FIELD_BG())),
        input,
    );
    for (row, line) in rows[2..4].iter().zip(quick_add_preview_lines(app)) {
        frame.render_widget(
            Paragraph::new(line).style(Style::default().fg(STATUS_COLOR)),
            *row,
        );
    }
    frame.render_widget(
        Paragraph::new(format!(
            "{} · {}",
            tr("label-items"),
            app.selected_list_display_name()
        ))
        .style(Style::default().fg(ACCENT())),
        rows[4],
    );
    frame.render_widget(
        Paragraph::new(" [Enter] ✓ ")
            .style(Style::default().fg(theme::readable_on_save()).bg(SAVE_BG())),
        save,
    );
    let mut buffer = TextBuffer::new(editor.text.clone());
    buffer.cursor = editor.cursor.min(editor.text.len());
    frame.render_widget(
        Paragraph::new(buffer.rendered_value()).style(Style::default().fg(Color::White)),
        Rect::new(input.x + 1, input.y, input.width.saturating_sub(2), 1),
    );
}

fn centered_horizontal(area: Rect, max_width: u16, height: u16, top: u16) -> Rect {
    let width = max_width.min(area.width.saturating_sub(2).max(1));
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + top.min(area.height.saturating_sub(height)),
        width,
        height.min(area.height),
    )
}

fn palette_layout(area: Rect) -> (Rect, Rect, Rect) {
    let (outer, inner) = centered_popup(area, 44, 72, 10, 20);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(3)])
        .split(inner);
    (outer, rows[0], rows[1])
}

pub(crate) fn palette_action_at_mouse(
    app: &mut App,
    area: Rect,
    mouse: MouseEvent,
) -> Option<FooterAction> {
    let palette = app.editor.as_mut()?.palette.as_mut()?;
    let (outer, _input, actions_area) = palette_layout(area);
    if !rect_contains(outer, mouse.column, mouse.row) {
        app.editor = None;
        return None;
    }
    if !rect_contains(actions_area, mouse.column, mouse.row) {
        return None;
    }
    let actions = palette.matching_actions(&app.key_bindings);
    palette.ensure_visible(actions_area.height as usize);
    let index = palette.scroll + mouse.row.saturating_sub(actions_area.y) as usize;
    let action = actions.get(index).copied()?;
    palette.selected = index;
    Some(action)
}

pub(crate) fn draw_palette(frame: &mut Frame<'_>, app: &mut App) {
    let Some(palette) = app
        .editor
        .as_mut()
        .and_then(|editor| editor.palette.as_mut())
    else {
        return;
    };
    let (outer, input, actions_area) = palette_layout(frame.area());
    frame.render_widget(Clear, outer);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(tr("tui-palette-title"))
            .border_style(Style::default().fg(ACCENT())),
        outer,
    );
    frame.render_widget(
        Paragraph::new(format!("> {}", palette.input.rendered_value())),
        input,
    );
    let actions = palette.matching_actions(&app.key_bindings);
    palette.ensure_visible(actions_area.height as usize);
    let lines = actions
        .iter()
        .enumerate()
        .skip(palette.scroll)
        .take(actions_area.height as usize)
        .map(|(index, action)| {
            let label = format!(
                "{} {}",
                fit_display_cell(&format!("[{}]", app.key_bindings.label_for(*action)), 8),
                action.chip_label()
            );
            if index == palette.selected {
                Line::styled(label, Style::default().fg(SELECTED_FG()).bg(SELECTED_BG()))
            } else {
                Line::from(label)
            }
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), actions_area);
}

#[derive(Clone, Copy)]
pub(crate) struct ConfirmationLayout {
    pub(crate) outer: Rect,
    pub(crate) accept: Rect,
    pub(crate) cancel: Rect,
}

pub(crate) fn confirmation_layout(area: Rect) -> ConfirmationLayout {
    let (outer, inner) = centered_popup(area, 40, 72, 7, 11);
    let controls = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(6),
            Constraint::Min(1),
            Constraint::Length(6),
        ])
        .split(Rect::new(
            inner.x,
            inner.y + inner.height.saturating_sub(1),
            inner.width,
            1,
        ));
    ConfirmationLayout {
        outer,
        accept: controls[0],
        cancel: controls[2],
    }
}

pub(crate) fn draw_confirmation(frame: &mut Frame<'_>, app: &App) {
    let Some(confirmation) = app.confirmation.as_ref() else {
        return;
    };
    let (title, body) = match confirmation {
        ConfirmationKind::DeleteItem { text, .. } => (
            tr("tui-confirm-delete-title"),
            tr_args("tui-confirm-delete-body", &[("item", text.clone())]),
        ),
        ConfirmationKind::DeleteList { name, .. } => (
            tr("tui-delete-list-title"),
            tr_args("tui-delete-list-body", &[("list", name.clone())]),
        ),
        ConfirmationKind::LeaveList { name, .. } => (
            tr("tui-leave-list-title"),
            tr_args("tui-leave-list-body", &[("list", name.clone())]),
        ),
        ConfirmationKind::DeleteFolder { name, .. } => (
            tr("tui-delete-folder-title"),
            tr_args("tui-delete-folder-body", &[("folder", name.clone())]),
        ),
        ConfirmationKind::DeleteComment { text, .. } => (
            tr("tui-comment-delete-title"),
            tr_args("tui-comment-delete-body", &[("comment", text.clone())]),
        ),
        ConfirmationKind::DeleteFocusSession { title, .. } => (
            tr("tui-focus-delete-title"),
            tr_args("tui-focus-delete-body", &[("title", title.clone())]),
        ),
        ConfirmationKind::DiscardFocusSession => (
            tr("tui-confirm-discard-title"),
            tr("tui-confirm-discard-body"),
        ),
        ConfirmationKind::DiscardEditor => (
            tr("tui-confirm-discard-title"),
            tr("tui-confirm-discard-body"),
        ),
        ConfirmationKind::Quit => (tr("tui-footer-quit"), tr("tui-confirm-discard-body")),
    };
    let layout = confirmation_layout(frame.area());
    frame.render_widget(Clear, layout.outer);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(body),
            Line::from(""),
            Line::from(tr("tui-confirm-hint")),
        ])
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(Style::default().fg(Color::Rgb(255, 133, 126))),
        )
        .wrap(Wrap { trim: true }),
        layout.outer,
    );
    for (rect, label, color) in [
        (layout.accept, " [✓] ", Color::White),
        (layout.cancel, " [✕] ", Color::Rgb(255, 133, 126)),
    ] {
        frame.render_widget(
            Paragraph::new(label).style(Style::default().fg(color).add_modifier(Modifier::BOLD)),
            rect,
        );
    }
}

pub(crate) fn editor_group(field: EditorField) -> EditorSection {
    match field {
        EditorField::Text | EditorField::Notes | EditorField::Tags => EditorSection::Content,
        EditorField::DueDate
        | EditorField::DueTime
        | EditorField::PlannedDate
        | EditorField::PlannedTime
        | EditorField::Reminder
        | EditorField::ReminderTime
        | EditorField::ReminderOffsets
        | EditorField::ReminderDaysBefore
        | EditorField::TravelTimeMinutes
        | EditorField::RepeatType
        | EditorField::RepeatDays
        | EditorField::RepeatIntervalValue
        | EditorField::RepeatIntervalUnit
        | EditorField::RepeatCron
        | EditorField::RepeatStartDate
        | EditorField::RepeatEndDate => EditorSection::Schedule,
        EditorField::Priority
        | EditorField::Progress
        | EditorField::Parent
        | EditorField::Assignees
        | EditorField::Color => EditorSection::Organization,
        EditorField::Habit
        | EditorField::HealthMetric
        | EditorField::HealthThreshold
        | EditorField::HealthWorkoutType => EditorSection::Health,
    }
}

pub(crate) fn section_has_content(editor: &EditorState, section: EditorSection) -> bool {
    editor_fields(editor.mode)
        .iter()
        .copied()
        .filter(|field| editor_group(*field) == section)
        .any(|field| !editor_field_value(editor, field).trim().is_empty())
}

pub(crate) fn repeat_type_choices() -> Vec<String> {
    vec![
        tr("tui-repeat-none"),
        tr("tui-repeat-weekly"),
        tr("tui-repeat-interval"),
        tr("tui-repeat-cron-choice"),
    ]
}

pub(crate) fn repeat_unit_choices() -> Vec<String> {
    vec!["day".to_string(), "week".to_string(), "month".to_string()]
}

fn section_summary(editor: &EditorState, section: EditorSection) -> String {
    let values = editor_fields(editor.mode)
        .iter()
        .copied()
        .filter(|field| editor_group(*field) == section)
        .filter_map(|field| {
            let value = editor_field_value(editor, field).trim();
            (!value.is_empty()).then(|| format!("{}: {value}", field.label().trim_end_matches(':')))
        })
        .collect::<Vec<_>>();
    if values.is_empty() {
        tr("tui-section-empty")
    } else {
        values.join(" · ")
    }
}

fn field_lines(editor: &EditorState, field: EditorField, width: u16) -> Vec<String> {
    let label_width = 23.min(width.saturating_div(3) as usize);
    let value_width = width.saturating_sub(label_width as u16 + 2) as usize;
    let value = editor_field_value(editor, field).clone();
    if field == editor.active_field {
        let mut buffer = TextBuffer::new(value);
        buffer.cursor = editor.cursor.min(buffer.value.len());
        wrap_display_lines(&buffer.rendered_value(), value_width.max(1))
    } else {
        wrap_display_lines(&value, value_width.max(1))
    }
}

#[derive(Clone, Debug)]
pub(super) enum EditorDisplayRow {
    Section(EditorSection),
    Field(EditorField),
}

pub(crate) fn editor_display_rows(editor: &EditorState) -> Vec<EditorDisplayRow> {
    let mut rows = Vec::new();
    for section in EditorSection::ALL {
        let fields = editor_fields(editor.mode)
            .iter()
            .copied()
            .filter(|field| editor_group(*field) == section)
            .collect::<Vec<_>>();
        if fields.is_empty() {
            continue;
        }
        rows.push(EditorDisplayRow::Section(section));
        if editor.expanded_sections.contains(&section) {
            rows.extend(fields.into_iter().map(EditorDisplayRow::Field));
        }
    }
    rows
}

fn editor_row_height(editor: &EditorState, row: &EditorDisplayRow, area: Rect) -> usize {
    match row {
        EditorDisplayRow::Section(_) => 1,
        EditorDisplayRow::Field(field) => field_lines(editor, *field, area.width).len().min(3),
    }
}

fn active_display_row(editor: &EditorState, rows: &[EditorDisplayRow]) -> usize {
    rows.iter()
        .position(|row| matches!(row, EditorDisplayRow::Field(field) if *field == editor.active_field))
        .or_else(|| {
            let section = editor_group(editor.active_field);
            (!editor.expanded_sections.contains(&section))
                .then(|| rows.iter().position(|row| matches!(row, EditorDisplayRow::Section(candidate) if *candidate == section)))
                .flatten()
        })
        .unwrap_or(0)
}

fn ensure_active_field_visible(editor: &mut EditorState, area: Rect) {
    let rows = editor_display_rows(editor);
    let active = active_display_row(editor, &rows);
    editor.scroll = editor.scroll.min(active).min(rows.len().saturating_sub(1));
    while editor.scroll < active {
        let height: usize = rows
            .iter()
            .skip(editor.scroll)
            .take(active + 1 - editor.scroll)
            .map(|row| editor_row_height(editor, row, area))
            .sum();
        if height <= area.height as usize {
            break;
        }
        editor.scroll += 1;
    }
}

fn draw_grouped_fields(frame: &mut Frame<'_>, area: Rect, editor: &mut EditorState) {
    ensure_active_field_visible(editor, area);
    let rows = editor_display_rows(editor);
    let mut y = area.y;
    for row in rows.iter().skip(editor.scroll) {
        let height = editor_row_height(editor, row, area) as u16;
        if y.saturating_add(height) > area.y.saturating_add(area.height) {
            break;
        }
        match row {
            EditorDisplayRow::Section(section) => {
                let expanded = editor.expanded_sections.contains(section);
                let marker = if expanded { "▾" } else { "▸" };
                let summary = if expanded {
                    String::default()
                } else {
                    format!(" · {}", section_summary(editor, *section))
                };
                frame.render_widget(
                    Paragraph::new(format!("{marker} {}{summary}", section.title()))
                        .style(Style::default().fg(ACCENT()).add_modifier(Modifier::BOLD))
                        .scroll((0, 0)),
                    Rect::new(area.x, y, area.width, 1),
                );
            }
            EditorDisplayRow::Field(field) => {
                let field = *field;
                let lines = field_lines(editor, field, area.width);
                let active = field == editor.active_field;
                let label_width = 23.min(area.width.saturating_div(3) as usize);
                let value_width = area.width.saturating_sub(label_width as u16 + 2);
                frame.render_widget(
                    Paragraph::new(fit_display_cell(
                        field.label().trim_end_matches(':'),
                        label_width,
                    ))
                    .style(if active {
                        Style::default().fg(ACCENT()).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    }),
                    Rect::new(area.x, y, label_width as u16, height),
                );
                frame.render_widget(
                    Paragraph::new(lines.join("\n")).style(if active {
                        Style::default().fg(SELECTED_FG()).bg(SELECTED_BG())
                    } else {
                        Style::default()
                    }),
                    Rect::new(area.x + label_width as u16 + 1, y, value_width, height),
                );
            }
        }
        y = y.saturating_add(height);
    }
}

pub(crate) fn editor_field_at_mouse(
    editor: &EditorState,
    area: Rect,
    mouse: MouseEvent,
) -> Option<EditorField> {
    let mut y = area.y;
    for row in editor_display_rows(editor).iter().skip(editor.scroll) {
        let height = editor_row_height(editor, row, area) as u16;
        if rect_contains(
            Rect::new(area.x, y, area.width, height),
            mouse.column,
            mouse.row,
        ) {
            if let EditorDisplayRow::Field(field) = row {
                return Some(*field);
            }
            return None;
        }
        y = y.saturating_add(height);
        if y >= area.y.saturating_add(area.height) {
            break;
        }
    }
    None
}

pub(crate) fn editor_section_at_mouse(
    editor: &EditorState,
    area: Rect,
    mouse: MouseEvent,
) -> Option<EditorSection> {
    let mut y = area.y;
    for row in editor_display_rows(editor).iter().skip(editor.scroll) {
        let height = editor_row_height(editor, row, area) as u16;
        if rect_contains(
            Rect::new(area.x, y, area.width, height),
            mouse.column,
            mouse.row,
        ) {
            if let EditorDisplayRow::Section(section) = row {
                return Some(*section);
            }
            return None;
        }
        y = y.saturating_add(height);
        if y >= area.y.saturating_add(area.height) {
            break;
        }
    }
    None
}

pub(crate) fn editor_values(editor: &EditorState) -> Vec<String> {
    vec![
        editor.text.clone(),
        editor.repeat_type.clone(),
        editor.repeat_days.clone(),
        editor.repeat_interval_value.clone(),
        editor.repeat_interval_unit.clone(),
        editor.repeat_cron.clone(),
        editor.repeat_start_date.clone(),
        editor.repeat_end_date.clone(),
        editor.due_date.clone(),
        editor.due_time.clone(),
        editor.planned_date.clone(),
        editor.planned_time.clone(),
        editor.reminder.clone(),
        editor.reminder_time.clone(),
        editor.reminder_offsets.clone(),
        editor.reminder_days_before.clone(),
        editor.travel_time_minutes.clone(),
        editor.priority.clone(),
        editor.tags.clone(),
        editor.progress.clone(),
        editor.parent.clone(),
        editor.assignees.clone(),
        editor.color.clone(),
        editor.habit.clone(),
        editor.health_metric.clone(),
        editor.health_threshold.clone(),
        editor.health_workout_type.clone(),
        editor.notes.clone(),
    ]
}

fn quick_add_schedule_candidate(text: &str) -> bool {
    let text = text.trim();
    text.chars().count() >= 3
        && text
            .chars()
            .any(|character| character.is_alphabetic() && !character.is_ascii_digit())
        && quick_add_has_schedule_cue(text)
}

fn quick_add_has_schedule_cue(text: &str) -> bool {
    if crate::schedule_text::is_iso_calendar_date(text)
        || text
            .split_whitespace()
            .any(crate::schedule_text::is_iso_calendar_date)
    {
        return true;
    }
    let lower = text.to_lowercase();
    if text.contains(':')
        || text.contains('@')
        || text.contains('/')
        || lower.contains(" am")
        || lower.contains(" pm")
        || text
            .chars()
            .any(|character| character.is_numeric() && !character.is_ascii_digit())
    {
        return true;
    }
    text.split_whitespace().any(|word| {
        let normalized = word
            .trim_matches(|character: char| !character.is_alphabetic())
            .to_lowercase();
        matches!(
            normalized.as_str(),
            "today"
                | "tomorrow"
                | "yesterday"
                | "tonight"
                | "morning"
                | "afternoon"
                | "evening"
                | "midnight"
                | "noon"
                | "monday"
                | "tuesday"
                | "wednesday"
                | "thursday"
                | "friday"
                | "saturday"
                | "sunday"
                | "january"
                | "february"
                | "march"
                | "april"
                | "may"
                | "june"
                | "july"
                | "august"
                | "september"
                | "october"
                | "november"
                | "december"
                | "heute"
                | "morgen"
                | "übermorgen"
                | "gestern"
                | "vormittag"
                | "nachmittag"
                | "abend"
                | "mittag"
                | "mitternacht"
                | "montag"
                | "dienstag"
                | "mittwoch"
                | "donnerstag"
                | "freitag"
                | "samstag"
                | "sonntag"
                | "januar"
                | "februar"
                | "märz"
                | "mai"
                | "juni"
                | "juli"
                | "oktober"
                | "dezember"
        )
    })
}

fn apply_sentence_schedule(body: &mut Map<String, Value>, schedule: SentenceSchedule) {
    let (date_field, time_field) = if schedule.field == "planned" {
        ("planned_date", "planned_time")
    } else {
        ("due_date", "due_time")
    };
    body.insert(date_field.to_string(), Value::String(schedule.date));
    if let Some(time) = schedule.time {
        body.insert(time_field.to_string(), Value::String(time));
    }
    if let Some(end_date) = schedule.end_date {
        body.insert("end_date".to_string(), Value::String(end_date));
    }
    if let Some(end_time) = schedule.end_time {
        body.insert("end_time".to_string(), Value::String(end_time));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::test_env::register_mock_server;

    async fn quick_add_api_with_body_capture(
        responses: Vec<(u16, Value)>,
    ) -> (ApiClient, tokio::task::JoinHandle<Vec<(String, Value)>>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let address = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{address}");
        let ready = register_mock_server(base_url.clone());
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let mut requests = Vec::new();
            for (status, response) in responses {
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
                let request = String::from_utf8(buffer).expect("request should be UTF-8");
                let (head, body) = request.split_once("\r\n\r\n").unwrap();
                requests.push((
                    head.lines().next().unwrap().to_string(),
                    serde_json::from_str(body).unwrap_or(Value::Null),
                ));
                let payload = response.to_string();
                let headers = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                stream.write_all(headers.as_bytes()).await.unwrap();
                stream.write_all(payload.as_bytes()).await.unwrap();
            }
            requests
        });
        (ApiClient::for_tests(&base_url), handle)
    }

    #[kramli_test_macros::tokio_test]
    async fn quick_add_enter_resolves_schedule_without_changing_title() {
        let title = "Zahnarzt morgen 14:30";
        let (api, requests) = quick_add_api_with_body_capture(vec![
            (
                200,
                json!({"match": {"span": [9, 21], "field": "planned", "date": "2026-12-27", "time": "14:30", "end_date": "2026-12-27", "end_time": "15:00"}, "matches": []}),
            ),
            (
                200,
                json!({"id": 91, "list_id": 1, "text": title, "is_done": false}),
            ),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![crate::tui::tests::test_list()];
        app.open_quick_add().unwrap();
        app.editor.as_mut().unwrap().text = title.to_string();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();

        assert!(app.editor.is_none());
        assert!(app
            .items
            .iter()
            .any(|item| item.id < 0 && item.text == title));
        app.settle_operation(app.next_operation_id).await.unwrap();

        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].0, "POST /api/schedule/preview HTTP/1.1");
        assert_eq!(
            requests[0].1,
            json!({"sentence": title, "default_field": "due"})
        );
        assert_eq!(requests[1].0, "POST /api/lists/1/items HTTP/1.1");
        assert_eq!(requests[1].1["text"], title);
        assert_eq!(requests[1].1["due_date"], "");
        assert_eq!(requests[1].1["planned_date"], "2026-12-27");
        assert_eq!(requests[1].1["planned_time"], "14:30");
        assert_eq!(requests[1].1["end_date"], "2026-12-27");
        assert_eq!(requests[1].1["end_time"], "15:00");
        assert_eq!(app.items.last().map(|item| item.text.as_str()), Some(title));
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_quick_add_today_uses_planned_date_and_selected_reference_date() {
        let title = "Review today";
        let (api, requests) = quick_add_api_with_body_capture(vec![
            (
                200,
                json!({"match": {"span": [7, 12], "start": 7, "end": 12, "field": "planned", "date": "2026-12-29", "time": null}}),
            ),
            (
                200,
                json!({"id": 91, "list_id": 1, "text": title, "is_done": false}),
            ),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![crate::tui::tests::test_list()];
        app.mode = ViewMode::Calendar;
        app.calendar_view.selected_date = Some(SimpleDate {
            year: 2026,
            month: 12,
            day: 29,
        });
        app.open_quick_add().unwrap();
        app.editor.as_mut().unwrap().text = title.into();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].1,
            json!({"sentence": title, "default_field": "planned", "reference_date": "2026-12-29"})
        );
        assert_eq!(requests[1].1["text"], title);
        assert_eq!(requests[1].1["planned_date"], "2026-12-29");
        assert_eq!(requests[1].1["due_date"], "");
    }

    #[kramli_test_macros::tokio_test]
    async fn quick_add_creates_original_item_when_schedule_preview_fails() {
        let title = "Dentist tomorrow 14:30";
        let (api, requests) = quick_add_api_with_body_capture(vec![
            (500, json!({"error": "parser unavailable"})),
            (
                200,
                json!({"id": 92, "list_id": 1, "text": title, "is_done": false}),
            ),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![crate::tui::tests::test_list()];
        app.open_quick_add().unwrap();
        app.editor.as_mut().unwrap().text = title.to_string();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();

        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].1["text"], title);
        assert_eq!(requests[1].1["due_date"], "");
        assert_eq!(requests[1].1["due_time"], "");
        assert_eq!(requests[1].1["planned_date"], "");
        assert_eq!(requests[1].1["planned_time"], "");
        assert_eq!(app.items.last().map(|item| item.id), Some(92));
    }

    #[kramli_test_macros::tokio_test]
    async fn editor_save_routes_modes_and_preserves_quick_capture() {
        let (api, requests) = quick_add_api_with_body_capture(vec![
            (
                200,
                json!({"id": 1, "list_id": 1, "text": "new", "is_done": false}),
            ),
            (
                200,
                json!({"id": 2, "list_id": 1, "text": "created", "is_done": false}),
            ),
            (
                200,
                json!({"id": 3, "list_id": 1, "text": "quick", "is_done": false}),
            ),
        ])
        .await;
        let mut app = App::new(api);
        app.start_save_editor().unwrap();
        app.editor = Some(EditorState::blank(EditorMode::Filter, None));
        app.start_save_editor().unwrap();
        app.editor = Some(EditorState::blank(EditorMode::Palette, None));
        app.start_save_editor().unwrap();
        app.editor = Some(EditorState::blank(EditorMode::FolderName, Some(1)));
        app.start_save_editor().unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.editor = Some(EditorState::blank(EditorMode::Note, Some(1)));
        app.start_save_editor().unwrap();
        app.editor = Some(EditorState::blank(EditorMode::Attachment, Some(1)));
        app.start_save_editor().unwrap();
        app.block_task_mutations = true;
        app.editor = Some(EditorState::blank(EditorMode::Create, None));
        app.start_save_editor().unwrap();
        assert!(app.editor.is_none());
        app.block_task_mutations = false;
        app.editor = Some(EditorState::blank(EditorMode::Comment, Some(1)));
        app.start_save_editor().unwrap();
        assert_eq!(
            app.editor_status.as_deref(),
            Some(tr("label-text").as_str())
        );
        app.editor.as_mut().unwrap().text = "Comment".into();
        app.start_save_editor().unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.lists = vec![crate::tui::tests::test_list()];
        app.items = vec![crate::tui::tests::sample_item(1, "old")];
        let mut edit = EditorState::blank(EditorMode::Edit, Some(1));
        edit.text = "new".into();
        edit.due_date = "2026-12-27".into();
        edit.due_time = "12:00".into();
        edit.planned_date = "2026-12-28".into();
        edit.planned_time = "13:00".into();
        edit.notes = "notes".into();
        edit.repeat_type = "weekly".into();
        edit.repeat_days = "1".into();
        edit.priority = "high".into();
        edit.progress = "Open".into();
        app.editor = Some(edit);
        app.start_save_editor().unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert_eq!(app.items[0].text, "new");
        app.editor = Some(EditorState::blank(EditorMode::Edit, None));
        app.start_save_editor().unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.editor = Some(EditorState::blank(EditorMode::Create, None));
        app.start_save_editor().unwrap();
        assert!(app.editor_status.is_some());
        app.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        app.start_save_editor().unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        app.pending_operations.insert(
            99,
            super::operations::PendingOperation {
                editor: app.editor.clone(),
                list_id: Some(1),
                before_items: None,
                toggle: None,
            },
        );
        app.start_save_editor().unwrap();
        app.pending_operations.clear();
        app.mode = ViewMode::Calendar;
        app.calendar_view.selected_date = Some(SimpleDate {
            year: 2026,
            month: 12,
            day: 27,
        });
        app.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        app.editor.as_mut().unwrap().text = "Milk".into();
        app.start_save_editor().unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert_eq!(requests.await.unwrap().len(), 3);
    }

    #[kramli_test_macros::tokio_test]
    async fn editor_navigation_confirmation_and_schedule_helpers_cover_remaining_paths() {
        fn key(code: KeyCode) -> KeyEvent {
            KeyEvent::new(code, KeyModifiers::empty())
        }
        let mut app = App::new(ApiClient::for_tests("http://127.0.0.1:9"));
        app.open_quick_add().unwrap();
        assert!(app.status.is_some());
        app.lists = vec![crate::tui::tests::test_list()];
        app.open_quick_add().unwrap();
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.mode),
            Some(EditorMode::QuickAdd)
        );
        app.request_editor_close();
        assert!(app.confirmation.is_some());
        app.confirmation = None;
        app.editor = Some(EditorState::blank(EditorMode::Palette, None));
        app.request_editor_close();
        assert!(app.editor.is_none());
        app.request_quit();
        assert!(app.should_quit);
        app.should_quit = false;
        app.editor = Some(EditorState::blank(EditorMode::Create, None).finish());
        app.editor.as_mut().unwrap().text = "changed".into();
        app.request_quit();
        assert_eq!(app.confirmation, Some(ConfirmationKind::Quit));
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
        assert!(app.handle_confirmation_key(esc));
        app.confirmation = Some(ConfirmationKind::DiscardEditor);
        app.handle_confirmation_key(esc);
        app.confirmation = Some(ConfirmationKind::Quit);
        app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert!(app.should_quit);
        app.confirmation = Some(ConfirmationKind::DeleteFolder {
            folder_id: 1,
            name: "Folder".into(),
        });
        app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        app.set_error_status("error");
        assert!(app.status_is_error);
        app.set_status_text("ok");
        assert!(!app.status_is_error);
        app.editor = None;
        assert!(app
            .handle_workspace_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL))
            .unwrap());
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
            .await
            .unwrap();
        app.editor = Some(EditorState::blank(EditorMode::Palette, None));
        app.editor.as_mut().unwrap().palette = Some(interaction::CommandPalette::default());
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()))
            .await
            .unwrap();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty()))
            .await
            .unwrap();
        app.editor = None;
        app.handle_grouped_editor_key(key(KeyCode::Esc))
            .await
            .unwrap();
        app.editor = Some(EditorState::blank(EditorMode::Create, None));
        app.handle_grouped_editor_key(key(KeyCode::Down))
            .await
            .unwrap();
        app.editor.as_mut().unwrap().active_field = EditorField::Progress;
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL))
            .await
            .unwrap();
        app.editor.as_mut().unwrap().active_field = EditorField::Tags;
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL))
            .await
            .unwrap();
        app.editor.as_mut().unwrap().active_field = EditorField::Text;
        app.handle_grouped_editor_key(key(KeyCode::Esc))
            .await
            .unwrap();
        assert!(apply_grouped_editor_input(
            &mut EditorState::blank(EditorMode::Note, None),
            EditorMode::Note,
            key(KeyCode::Enter),
            &[],
            &[]
        ));
        assert!(!should_submit_editor_key(
            EditorMode::Create,
            Some(EditorField::Text),
            key(KeyCode::Esc)
        ));
        assert!(should_submit_editor_key(
            EditorMode::QuickAdd,
            None,
            key(KeyCode::Enter)
        ));
        assert!(should_submit_editor_key(
            EditorMode::Filter,
            None,
            key(KeyCode::Enter)
        ));
        assert!(should_submit_editor_key(
            EditorMode::FolderName,
            None,
            key(KeyCode::Enter)
        ));
        assert!(should_submit_editor_key(
            EditorMode::Create,
            Some(EditorField::Text),
            key(KeyCode::Enter)
        ));
        assert!(apply_grouped_editor_input(
            &mut EditorState {
                active_field: EditorField::Reminder,
                ..EditorState::blank(EditorMode::Create, None)
            },
            EditorMode::Create,
            KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL),
            &[],
            &[]
        ));
        assert!(!apply_grouped_editor_input(
            &mut EditorState::blank(EditorMode::Create, None),
            EditorMode::Create,
            key(KeyCode::Esc),
            &[],
            &[]
        ));
        for text in [
            "Dentist 12:30",
            "Dentist @home",
            "Dentist 12/30",
            "Dentist 5 pm",
            "Dentist 5 am",
            "Dentist ١٢",
        ] {
            assert!(quick_add_schedule_candidate(text));
        }
        let mut body = Map::new();
        apply_sentence_schedule(
            &mut body,
            SentenceSchedule {
                field: "due".into(),
                date: "2026-12-27".into(),
                time: Some("12:00".into()),
                end_date: Some("2026-12-28".into()),
                end_time: Some("13:00".into()),
                matched_text: None,
                matched_start: None,
                matched_end: None,
            },
        );
        assert_eq!(body["due_date"], "2026-12-27");
        assert_eq!(body["end_time"], "13:00");
        apply_sentence_schedule(
            &mut body,
            SentenceSchedule {
                field: "planned".into(),
                date: "2026-12-29".into(),
                time: None,
                end_date: None,
                end_time: None,
                matched_text: None,
                matched_start: None,
                matched_end: None,
            },
        );
        assert_eq!(body["planned_date"], "2026-12-29");
        let editor = EditorState::blank(EditorMode::Create, None);
        assert_eq!(
            section_summary(&editor, EditorSection::Health),
            tr("tui-section-empty")
        );
        assert!(!section_has_content(&editor, EditorSection::Content));
        assert!(!repeat_type_choices().is_empty());
        assert_eq!(repeat_unit_choices().len(), 3);
        assert!(!editor_values(&editor).is_empty());
        let mut scroll_editor = editor.clone();
        scroll_editor.expanded_sections.clear();
        scroll_editor.active_field = EditorField::HealthMetric;
        ensure_active_field_visible(&mut scroll_editor, Rect::new(0, 0, 40, 2));
        assert!(scroll_editor.scroll > 0);
        let mut mouse_editor = editor.clone();
        let area = Rect::new(0, 0, 40, 4);
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::empty(),
        };
        let _ = editor_field_at_mouse(&mouse_editor, area, mouse);
        let _ = editor_section_at_mouse(&mouse_editor, area, mouse);
        mouse_editor.scroll = 99;
        assert_eq!(editor_field_at_mouse(&mouse_editor, area, mouse), None);
        assert_eq!(editor_section_at_mouse(&mouse_editor, area, mouse), None);
    }

    #[kramli_test_macros::test]
    fn health_goal_fields_serialize_and_clear_edit_values() {
        let mut editor = EditorState::blank(EditorMode::Edit, Some(1));
        editor.health_metric = "steps".into();
        editor.health_threshold = "8000".into();
        let mut body = Map::new();
        insert_editor_health_fields(&editor, &mut body).unwrap();
        assert_eq!(body["health_goal"]["metric"], "steps");
        assert_eq!(body["health_goal"]["threshold"], 8000.0);

        editor.health_metric.clear();
        editor.health_threshold.clear();
        insert_editor_health_fields(&editor, &mut body).unwrap();
        assert_eq!(body["health_goal"], Value::Null);
    }

    #[kramli_test_macros::test]
    fn editor_rendering_and_palette_hit_testing_cover_modes() {
        let mut app = App::new(ApiClient::for_tests("http://127.0.0.1:9"));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|frame| draw_workspace_editor(frame, &mut app))
            .unwrap();
        for mode in [
            EditorMode::Create,
            EditorMode::Edit,
            EditorMode::Note,
            EditorMode::Comment,
            EditorMode::Filter,
            EditorMode::Attachment,
            EditorMode::QuickAdd,
            EditorMode::FolderName,
        ] {
            app.editor = Some(EditorState::blank(mode, Some(1)));
            app.editor.as_mut().unwrap().text = "Example".into();
            app.editor_status = Some("status".into());
            terminal
                .draw(|frame| draw_workspace_editor(frame, &mut app))
                .unwrap();
        }
        app.editor_status = None;
        app.saving_editor = true;
        app.status_is_error = true;
        terminal
            .draw(|frame| draw_workspace_editor(frame, &mut app))
            .unwrap();
        app.open_palette();
        terminal
            .draw(|frame| draw_workspace_editor(frame, &mut app))
            .unwrap();
        let area = Rect::new(0, 0, 120, 40);
        let (outer, _input, actions) = palette_layout(area);
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: actions.x,
            row: actions.y,
            modifiers: KeyModifiers::empty(),
        };
        assert!(palette_action_at_mouse(&mut app, area, mouse).is_some());
        assert!(palette_action_at_mouse(
            &mut app,
            area,
            MouseEvent {
                row: outer.y,
                ..mouse
            }
        )
        .is_none());
        assert!(palette_action_at_mouse(
            &mut app,
            area,
            MouseEvent {
                row: outer.y + outer.height + 1,
                ..mouse
            }
        )
        .is_none());
        app.editor = None;
        assert!(palette_action_at_mouse(&mut app, area, mouse).is_none());
        for confirmation in [
            ConfirmationKind::DeleteItem {
                item_id: 1,
                text: "Milk".into(),
            },
            ConfirmationKind::DeleteList {
                list_id: 1,
                name: "List".into(),
            },
            ConfirmationKind::DeleteFolder {
                folder_id: 1,
                name: "Folder".into(),
            },
            ConfirmationKind::DiscardEditor,
            ConfirmationKind::Quit,
        ] {
            app.confirmation = Some(confirmation);
            terminal
                .draw(|frame| draw_confirmation(frame, &app))
                .unwrap();
        }
        app.confirmation = None;
        terminal
            .draw(|frame| draw_confirmation(frame, &app))
            .unwrap();
        assert!(quick_add_layout(Rect::new(0, 0, 4, 4)).0.width > 0);
        let _ = confirmation_layout(Rect::new(0, 0, 4, 4));
    }

    #[kramli_test_macros::tokio_test]
    async fn editor_settling_helpers_apply_pending_messages() {
        let mut app = App::new(ApiClient::for_tests("http://127.0.0.1:9"));
        app.next_operation_id = 1;
        app.pending_operations.insert(
            1,
            super::operations::PendingOperation {
                editor: None,
                list_id: None,
                before_items: None,
                toggle: None,
            },
        );
        app.tx
            .send(LoadMessage::Operation {
                operation_id: 1,
                result: Box::new(OperationResult::Undo {
                    result: Ok(Value::Null),
                }),
            })
            .unwrap();
        app.settle_next_operation().await.unwrap();
        app.settle_operation(99).await.unwrap();
        app.lists = vec![crate::tui::tests::test_list()];
        app.settle_operation(app.next_operation_id).await.unwrap();
    }

    #[kramli_test_macros::tokio_test]
    async fn edit_save_without_an_item_id_returns_an_error_without_http() {
        let (mut app, requests) = crate::tui::tests::app_with_json_responses(Vec::new()).await;
        app.lists = vec![crate::tui::tests::test_list()];
        let mut editor = EditorState::blank(EditorMode::Edit, None);
        editor.text = "Edited".into();
        app.editor = Some(editor);
        app.start_save_editor().unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.editor_status.is_some());
        assert!(requests.await.unwrap().is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn editor_saves_validate_mutate_and_recover_missing_items() {
        let mut app = App::new(ApiClient::for_tests("http://127.0.0.1:9"));
        let editor = EditorState::blank(EditorMode::Edit, Some(7));
        app.persist_item_editor(editor, Map::new());
        assert_eq!(app.next_operation_id, 0);
        assert!(app.pending_operations.is_empty());

        app.block_task_mutations = true;
        app.lists = vec![crate::tui::tests::test_list()];
        app.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        app.open_quick_add().unwrap();
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.mode),
            Some(EditorMode::QuickAdd)
        );
        assert_eq!(
            app.status.as_deref(),
            Some(tr("note-task-mutation-blocked").as_str())
        );
        app.block_task_mutations = false;

        app.editor = Some(EditorState {
            text: "Task".into(),
            due_date: "2026-02-29".into(),
            ..EditorState::blank(EditorMode::Create, None)
        });
        app.start_save_editor().unwrap();
        assert!(app.editor.is_some());
        assert!(app.pending_operations.is_empty());
        assert_eq!(
            app.status.as_deref(),
            Some(format!("{}: YYYY-MM-DD", tr("label-due").trim_end_matches(':')).as_str())
        );

        app.items = vec![crate::tui::tests::sample_item(7, "Before")];
        app.editor = Some(EditorState {
            text: "After".into(),
            repeat_type: "weekly".into(),
            ..EditorState::blank(EditorMode::Edit, Some(7))
        });
        app.persist_item_editor(
            app.editor.clone().unwrap(),
            serde_json::from_value(json!({"text": "After", "repeat_label": "every week"})).unwrap(),
        );
        let operation_id = app.next_operation_id;
        assert_eq!(app.items[0].text, "After");
        assert_eq!(app.items[0].repeat_label.as_deref(), Some("every week"));
        app.settle_operation(operation_id).await.unwrap();
        assert_eq!(app.items[0].text, "Before");
        assert_eq!(app.items[0].repeat_label, None);
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.item_id),
            Some(Some(7))
        );
        assert!(app
            .editor_status
            .as_deref()
            .is_some_and(|status| status.contains("0")));
        assert!(app.status_is_error);
        assert!(app.pending_operations.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn palette_and_confirmation_keys_commit_expected_workspace_actions() {
        let (mut app, requests) = crate::tui::tests::app_with_json_responses(vec![
            json!({"deleted": true}),
            json!({"deleted": true}),
            json!({"deleted": true}),
        ])
        .await;
        app.lists = vec![crate::tui::tests::test_list()];
        app.items = vec![crate::tui::tests::sample_item(7, "Task")];

        app.confirmation = Some(ConfirmationKind::DeleteList {
            list_id: 1,
            name: "Groceries".into(),
        });
        assert!(app
            .handle_workspace_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::empty()))
            .unwrap());
        assert!(app.confirmation.is_none());
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.confirmation = Some(ConfirmationKind::DeleteFolder {
            folder_id: 4,
            name: "Home".into(),
        });
        assert!(app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())));
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.confirmation = Some(ConfirmationKind::DeleteItem {
            item_id: 7,
            text: "Task".into(),
        });
        assert!(
            app.handle_confirmation_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::empty()))
        );
        assert!(app.items.is_empty());
        while let Some(operation_id) = app.pending_operations.keys().next().copied() {
            app.settle_operation(operation_id).await.unwrap();
        }
        assert_eq!(
            requests.await.unwrap(),
            [
                "DELETE /api/lists/1 HTTP/1.1",
                "DELETE /api/folders/4 HTTP/1.1",
                "DELETE /api/items/7 HTTP/1.1",
            ]
        );

        app.editor = Some(EditorState {
            text: "unsaved".into(),
            ..EditorState::blank(EditorMode::Edit, Some(7))
        });
        app.editor_status = Some("invalid".into());
        app.confirmation = Some(ConfirmationKind::DiscardEditor);
        assert!(
            app.handle_confirmation_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::empty()))
        );
        assert!(app.editor.is_none());
        assert!(app.editor_status.is_none());
        assert!(!app.should_quit);

        app.confirmation = Some(ConfirmationKind::Quit);
        assert!(app.handle_confirmation_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty())));
        assert!(app.confirmation.is_some());
        assert!(!app.should_quit);

        app.open_palette();
        app.editor
            .as_mut()
            .unwrap()
            .palette
            .as_mut()
            .unwrap()
            .input
            .insert("Help");
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_none());
        assert!(app.show_help);

        app.editor = Some(EditorState::blank(EditorMode::Palette, None));
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_none());
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_none());

        app.open_palette();
        app.editor
            .as_mut()
            .unwrap()
            .palette
            .as_mut()
            .unwrap()
            .input
            .insert("not an action");
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_none());
        assert!(!app.should_quit);

        app.open_palette();
        app.handle_palette_editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_none());
        app.confirmation = Some(ConfirmationKind::DiscardEditor);
        assert!(app
            .handle_workspace_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty()))
            .unwrap());
        assert_eq!(app.confirmation, Some(ConfirmationKind::DiscardEditor));

        app.editor = Some(EditorState::blank(EditorMode::Palette, None));
        app.request_editor_close();
        assert!(app.editor.is_none());
        app.should_quit = false;
        app.request_quit();
        assert!(app.should_quit);
        app.should_quit = false;
        app.editor = Some(EditorState::blank(EditorMode::Edit, Some(1)).finish());
        app.editor.as_mut().unwrap().text = "unsaved".into();
        app.request_quit();
        assert_eq!(app.confirmation, Some(ConfirmationKind::Quit));
        assert!(!app.should_quit);
    }

    #[kramli_test_macros::test]
    fn editor_rows_mouse_boundaries_and_defensive_rendering_are_deterministic() {
        let mut app = App::new(ApiClient::for_tests("http://127.0.0.1:9"));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(60, 20)).unwrap();
        terminal.draw(|frame| draw_quick_add(frame, &app)).unwrap();
        terminal
            .draw(|frame| draw_palette(frame, &mut app))
            .unwrap();

        // These states are unreachable through normal input, but render safely if
        // a future state transition leaves an editor without its expected fields.
        for (render, editor) in [
            (
                draw_workspace_editor as fn(&mut Frame<'_>, &mut App),
                EditorState::blank(EditorMode::Create, None),
            ),
            (
                draw_palette as fn(&mut Frame<'_>, &mut App),
                EditorState::blank(EditorMode::Palette, None),
            ),
        ] {
            app.editor = Some(editor);
            terminal.draw(|frame| render(frame, &mut app)).unwrap();
        }
        app.editor = None;

        for mode in [
            EditorMode::Note,
            EditorMode::Comment,
            EditorMode::Filter,
            EditorMode::Attachment,
            EditorMode::QuickAdd,
            EditorMode::Palette,
            EditorMode::FolderName,
        ] {
            let rows = editor_display_rows(&EditorState::blank(mode, None));
            assert_eq!(rows.len(), 1);
            assert!(matches!(
                rows[0],
                EditorDisplayRow::Section(EditorSection::Content)
            ));
        }

        let mut editor = EditorState::blank(EditorMode::Create, None);
        editor.expanded_sections.insert(EditorSection::Content);
        let area = Rect::new(0, 0, 50, 20);
        assert_eq!(
            editor_field_at_mouse(
                &editor,
                area,
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 1,
                    row: 1,
                    modifiers: KeyModifiers::empty(),
                }
            ),
            Some(EditorField::Text)
        );
        assert_eq!(
            editor_section_at_mouse(
                &editor,
                area,
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 1,
                    row: 0,
                    modifiers: KeyModifiers::empty(),
                }
            ),
            Some(EditorSection::Content)
        );
        assert_eq!(
            editor_section_at_mouse(
                &editor,
                area,
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 1,
                    row: 1,
                    modifiers: KeyModifiers::empty(),
                }
            ),
            None
        );
        assert_eq!(
            editor_field_at_mouse(
                &editor,
                area,
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 1,
                    row: 0,
                    modifiers: KeyModifiers::empty(),
                }
            ),
            None
        );

        editor.expanded_sections = EditorSection::ALL.into_iter().collect();
        let short_area = Rect::new(0, 0, 50, 2);
        let below_visible_rows = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 5,
            modifiers: KeyModifiers::empty(),
        };
        assert_eq!(
            editor_field_at_mouse(&editor, short_area, below_visible_rows),
            None
        );
        assert_eq!(
            editor_section_at_mouse(&editor, short_area, below_visible_rows),
            None
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn member_summary_helper_handles_no_list() {
        let mut app = App::new(ApiClient::for_tests("http://127.0.0.1:9"));
        let original_status = app.status.clone();
        app.show_members_summary().await.unwrap();
        assert!(app.pending_operations.is_empty());
        assert_eq!(app.next_operation_id, 0);
        assert_eq!(app.status, original_status);
    }

    fn preview_schedule() -> SentenceSchedule {
        SentenceSchedule {
            field: "planned".into(),
            date: "2026-12-27".into(),
            time: Some("14:30".into()),
            end_date: Some("2026-12-27".into()),
            end_time: Some("15:00".into()),
            matched_text: Some("morgen 14:30".into()),
            matched_start: Some(9),
            matched_end: Some(21),
        }
    }

    #[kramli_test_macros::test]
    fn quick_add_schedule_preview_ignores_stale_generation_and_text_with_matching_identity() {
        let mut app = App::new(ApiClient::for_tests("http://127.0.0.1:9"));
        app.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        app.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        app.editor.as_mut().unwrap().text = "Zahnarzt morgen 14:30".into();
        app.quick_add_schedule_generation = 5;
        app.quick_add_schedule_loading = true;
        app.apply_quick_add_schedule_preview(
            5,
            "Zahnarzt morgen 14:30".into(),
            Some(preview_schedule()),
        );
        assert_eq!(app.quick_add_schedule_preview, Some(preview_schedule()));
        assert!(!app.quick_add_schedule_loading);

        app.apply_quick_add_schedule_preview(4, "Zahnarzt morgen 14:30".into(), None);
        assert_eq!(app.quick_add_schedule_preview, Some(preview_schedule()));

        app.editor.as_mut().unwrap().text = "Zahnarzt übermorgen 14:30".into();
        app.apply_quick_add_schedule_preview(6, "Zahnarzt morgen 14:30".into(), None);
        assert_eq!(app.quick_add_schedule_preview, Some(preview_schedule()));

        app.editor = None;
        app.apply_quick_add_schedule_preview(6, "Zahnarzt morgen 14:30".into(), None);
        assert_eq!(app.quick_add_schedule_preview, Some(preview_schedule()));

        app.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        app.editor.as_mut().unwrap().text = "Zahnarzt morgen 14:30".into();
        app.quick_add_schedule_generation = 6;
        app.quick_add_schedule_loading = true;
        app.apply_quick_add_schedule_preview(6, "Zahnarzt morgen 14:30".into(), None);
        assert!(app.quick_add_schedule_preview.is_none());
        assert!(!app.quick_add_schedule_loading);
    }

    #[kramli_test_macros::tokio_test]
    async fn quick_add_schedule_preview_debounces_and_applies_only_latest_input() {
        let title = "Zahnarzt morgen 14:30";
        let (api, requests) = quick_add_api_with_body_capture(vec![(
            200,
            json!({"match": {"span": "morgen 14:30", "start": 9, "end": 21, "field": "planned", "date": "2026-12-27", "time": "14:30", "end_date": "2026-12-27", "end_time": "15:00"}}),
        )])
        .await;
        let mut app = App::new(api);
        app.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        app.editor.as_mut().unwrap().text = "Buy milk".into();
        app.refresh_quick_add_schedule_preview();
        let first_generation = app.quick_add_schedule_generation;
        assert!(!app.quick_add_schedule_loading);

        app.editor.as_mut().unwrap().text = title.into();
        app.refresh_quick_add_schedule_preview();
        app.apply_quick_add_schedule_preview(
            first_generation,
            "Buy milk".into(),
            Some(preview_schedule()),
        );
        assert!(app.quick_add_schedule_preview.is_none());
        assert!(app.quick_add_schedule_loading);

        assert!(app.rx.try_recv().is_err());
        let (generation, text, result) = tokio::time::timeout(
            Duration::from_millis(400),
            receive_quick_add_schedule_preview(&mut app),
        )
        .await
        .expect("debounced schedule preview timed out");
        assert_eq!(generation, first_generation.wrapping_add(1));
        assert_eq!(text, title);
        app.apply_quick_add_schedule_preview(generation, text, result);
        assert_eq!(app.quick_add_schedule_preview, Some(preview_schedule()));
        assert!(!app.quick_add_schedule_loading);
        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].1,
            json!({"sentence": title, "default_field": "due"})
        );
    }

    async fn receive_quick_add_schedule_preview(
        app: &mut App,
    ) -> (u64, String, Option<SentenceSchedule>) {
        let LoadMessage::QuickAddSchedulePreview {
            generation,
            text,
            result,
        } = app.rx.recv().await.unwrap()
        else {
            panic!("expected a schedule preview message");
        };
        (generation, text, result)
    }

    #[kramli_test_macros::tokio_test]
    async fn quick_add_renders_condensed_duckling_match_with_detailed_field() {
        let title = "tomorrow at 12 PM";
        let (api, requests) = quick_add_api_with_body_capture(vec![(
            200,
            json!({
                "match": {"date": "2026-12-30", "end": 17, "end_date": null, "end_time": null,
                    "span": title, "start": 0, "time": "12:00"},
                "matches": [{"canSwitch": true, "date": "2026-12-30", "end": 17,
                    "end_date": null, "end_time": null, "field": "due", "source": "relative",
                    "span": title, "start": 0, "time": "12:00"}],
                "results": []
            }),
        )])
        .await;
        let mut app = App::new(api);
        app.lists = vec![crate::tui::tests::test_list()];
        app.open_quick_add().unwrap();
        app.editor.as_mut().unwrap().text = title.into();
        app.refresh_quick_add_schedule_preview();
        let (generation, text, result) = tokio::time::timeout(
            Duration::from_secs(2),
            receive_quick_add_schedule_preview(&mut app),
        )
        .await
        .expect("Duckling preview should arrive");
        app.apply_quick_add_schedule_preview(generation, text, result);
        assert_eq!(
            app.quick_add_schedule_preview
                .as_ref()
                .map(|schedule| schedule.field.as_str()),
            Some("due")
        );
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        terminal.draw(|frame| draw_quick_add(frame, &app)).unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(rendered.contains("Duckling"), "{rendered}");
        assert!(rendered.contains("2026-12-30"), "{rendered}");
        assert!(rendered.contains("12:00"), "{rendered}");
        assert!(rendered.contains(&tr("tui-calendar-due")), "{rendered}");
        assert_eq!(app.editor.as_ref().unwrap().text, title);
        assert_eq!(requests.await.unwrap().len(), 1);
    }

    #[kramli_test_macros::test]
    fn quick_add_draw_shows_duckling_schedule_and_remaining_title() {
        let mut app = App::new(ApiClient::for_tests("http://127.0.0.1:9"));
        app.lists = vec![crate::tui::tests::test_list()];
        app.open_quick_add().unwrap();
        let title = "Zahnarzt morgen 14:30 nacharbeiten";
        app.editor.as_mut().unwrap().text = title.into();
        app.quick_add_schedule_preview = Some(SentenceSchedule {
            matched_text: Some("morgen 14:30 nacharbeiten".into()),
            matched_start: None,
            matched_end: None,
            ..preview_schedule()
        });
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        terminal.draw(|frame| draw_quick_add(frame, &app)).unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(rendered.contains("Duckling"));
        assert!(rendered.contains(&tr("tui-calendar-planned")));
        assert!(rendered.contains("2026-12-27"));
        assert!(rendered.contains("14:30"));
        assert!(rendered.contains("15:00"));
        assert!(rendered.contains(&tr("tui-quick-add-remaining-title")));
        assert!(rendered.contains("Zahnarzt"));
        assert_eq!(app.editor.as_ref().unwrap().text, title);

        app.quick_add_schedule_preview = None;
        app.quick_add_schedule_loading = true;
        terminal.draw(|frame| draw_quick_add(frame, &app)).unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(rendered.contains(&tr("tui-quick-add-duckling-loading")));
    }

    #[kramli_test_macros::test]
    fn quick_add_schedule_candidates_require_text_and_a_date_cue() {
        assert!(quick_add_schedule_candidate("Dentist tomorrow"));
        assert!(quick_add_schedule_candidate("Dentist next Friday"));
        assert!(quick_add_schedule_candidate("Zahnarzt morgen 14:30"));
        assert!(quick_add_schedule_candidate("Meeting 2026-12-26"));
        assert!(!quick_add_schedule_candidate("Buy milk"));
        assert!(!quick_add_schedule_candidate("14:30"));
        assert!(!quick_add_schedule_candidate("ab"));
        assert!(!quick_add_schedule_candidate("   "));
    }
}
