use crossterm::event::{KeyCode, KeyEvent};
use serde_json::{Map, Value};

use crate::i18n::{tr, tr_args};
use crate::schedule_text::{resolve_sentence_schedule, SentenceSchedule};

use super::interaction::{
    fit_display_cell, handle_grouped_editor_key, is_palette_shortcut, paste_into_editor,
    wrap_display_lines, ConfirmationKind, PaletteKey, TextBuffer,
};
use super::operations::OperationResult;
use super::*;

impl App {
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
            (
                if self.mode == ViewMode::Calendar {
                    self.calendar_selected_date
                        .map(format_iso_date)
                        .unwrap_or_default()
                } else {
                    String::default()
                },
                String::default(),
                String::default(),
            )
        } else {
            let Some(values) = self.validate_editor_schedule_and_progress(&editor) else {
                return Ok(());
            };
            values
        };
        let body = build_item_editor_body(&editor, &text, &due_date, &progress, &current_progress)?;
        self.persist_item_editor(editor, body);
        Ok(())
    }

    pub(crate) fn persist_item_editor(&mut self, editor: EditorState, body: Map<String, Value>) {
        let Some(list_id) = self.selected_list_id() else {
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
        self.spawn_operation(Some(editor), async move {
            let mut body = body;
            if mode == EditorMode::QuickAdd {
                if let Some(text) = body.get("text").and_then(Value::as_str) {
                    if quick_add_schedule_candidate(text) {
                        if let Some(schedule) =
                            resolve_sentence_schedule(&api, text).await.unwrap_or(None)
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
        if self.selected_list_id().is_none() {
            self.status = Some(tr("output-no-lists"));
            return Ok(());
        }
        self.editor_status = None;
        self.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
        Ok(())
    }

    pub(crate) fn open_palette(&mut self) {
        let mut editor = EditorState::blank(EditorMode::Palette, None);
        editor.palette = Some(interaction::CommandPalette::default());
        self.editor = Some(editor);
    }

    pub(crate) fn request_editor_close(&mut self) {
        if self.editor.as_ref().is_some_and(EditorState::is_dirty) {
            self.confirmation = Some(ConfirmationKind::DiscardEditor);
        } else {
            self.editor = None;
            self.editor_status = None;
        }
    }

    pub(crate) fn request_quit(&mut self) {
        if self.editor.as_ref().is_some_and(EditorState::is_dirty)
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
        let handled = self
            .editor
            .as_mut()
            .is_some_and(|editor| apply_grouped_editor_input(editor, mode, key, &choices, &tags));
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
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.confirmation = None;
                match confirmation {
                    ConfirmationKind::DeleteItem { item_id, .. } => {
                        self.delete_confirmed_item(item_id);
                    }
                    ConfirmationKind::DeleteList { list_id, .. } => {
                        self.start_delete_list(list_id);
                    }
                    ConfirmationKind::DeleteFolder { folder_id, .. } => {
                        self.start_delete_folder(folder_id);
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
    pub(crate) async fn toggle_selected_done(&mut self) -> Result<(), String> {
        self.start_toggle_done();
        let operation_id = self.next_operation_id;
        #[cfg(test)]
        tokio::task::yield_now().await;
        if !self.pending_operations.contains_key(&operation_id) {
            return Ok(());
        }
        self.settle_operation(operation_id).await
    }

    #[cfg(test)]
    pub(crate) async fn delete_selected_item(&mut self) -> Result<(), String> {
        if !self.task_mutation_allowed() {
            return Ok(());
        }
        let Some(item_id) = self.selected_item().map(|item| item.id) else {
            return Ok(());
        };
        self.delete_confirmed_item(item_id);
        let operation_id = self.next_operation_id;
        #[cfg(test)]
        tokio::task::yield_now().await;
        if !self.pending_operations.contains_key(&operation_id) {
            return Ok(());
        }
        self.settle_operation(operation_id).await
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
            .border_style(Style::default().fg(ACCENT))
            .style(Style::default().bg(SURFACE_BG))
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
            .style(Style::default().fg(MUTED_TEXT)),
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
            Style::default().fg(Color::White).bg(SELECTED_BG),
        ),
        (
            layout.next,
            " [→] ",
            Style::default().fg(Color::White).bg(SELECTED_BG),
        ),
        (
            layout.save,
            " [✓] ",
            Style::default().fg(Color::White).bg(SAVE_BG),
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
    let outer = centered_horizontal(area, 68, 7, 5);
    let input = Rect::new(outer.x + 1, outer.y + 2, outer.width.saturating_sub(2), 1);
    let save = Rect::new(
        outer.x + outer.width.saturating_sub(13),
        outer.y + outer.height.saturating_sub(2),
        12,
        1,
    );
    (outer, input, save)
}

fn draw_quick_add(frame: &mut Frame<'_>, app: &App) {
    let Some(editor) = app.editor.as_ref() else {
        return;
    };
    let outer = centered_horizontal(frame.area(), 68, 7, 5);
    frame.render_widget(Clear, outer);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(ACCENT))
        .style(Style::default().bg(SURFACE_BG))
        .title(tr("tui-quick-add-title"));
    let inner = block.inner(outer);
    frame.render_widget(block, outer);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);
    frame.render_widget(
        Paragraph::new(tr("tui-quick-add-hint")).style(Style::default().fg(MUTED_TEXT)),
        rows[0],
    );
    let input = Rect::new(rows[1].x, rows[1].y, rows[1].width, 1);
    frame.render_widget(
        Paragraph::new(" ").style(Style::default().bg(FIELD_BG)),
        input,
    );
    frame.render_widget(
        Paragraph::new(format!(
            "{} · {}",
            tr("label-items"),
            app.selected_list_display_name()
        ))
        .style(Style::default().fg(ACCENT)),
        rows[2],
    );
    frame.render_widget(
        Paragraph::new(" [Enter] ✓ ").style(Style::default().fg(Color::White).bg(SAVE_BG)),
        Rect::new(
            outer.x + outer.width.saturating_sub(13),
            outer.y + outer.height.saturating_sub(2),
            12,
            1,
        ),
    );
    let mut buffer = TextBuffer::new(editor.text.clone());
    buffer.cursor = editor.cursor.min(editor.text.len());
    frame.render_widget(
        Paragraph::new(buffer.rendered_value()).style(Style::default().fg(Color::White)),
        Rect::new(rows[1].x + 1, rows[1].y, rows[1].width.saturating_sub(2), 1),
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
            .border_style(Style::default().fg(ACCENT)),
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
                Line::styled(label, Style::default().fg(Color::White).bg(SELECTED_BG))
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
        ConfirmationKind::DeleteFolder { name, .. } => (
            tr("tui-delete-folder-title"),
            tr_args("tui-delete-folder-body", &[("folder", name.clone())]),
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
                        .style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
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
                        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    }),
                    Rect::new(area.x, y, label_width as u16, height),
                );
                frame.render_widget(
                    Paragraph::new(lines.join("\n")).style(if active {
                        Style::default().fg(Color::White).bg(SELECTED_BG)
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
