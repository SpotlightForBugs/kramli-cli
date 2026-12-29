//! Member-backed mention completion UI and editor input routing.

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::mentions::{matching_members, replace_mention, MentionCandidate};

use super::focus_session::{focus_field, focus_field_mut};
use super::*;

impl App {
    pub(crate) fn mention_candidates(&self) -> Vec<MentionCandidate> {
        self.selected_list_id()
            .and_then(|list_id| self.members_cache.get(&list_id))
            .map_or_else(Vec::new, |members| {
                crate::mentions::member_candidates(members)
            })
    }

    pub(crate) fn ensure_mention_members(&mut self) {
        let Some(list_id) = self.selected_list_id() else {
            return;
        };
        if self.members_cache.contains_key(&list_id) || !self.loading_members.insert(list_id) {
            return;
        }
        let api = self.api.clone();
        self.spawn_load(async move {
            LoadMessage::MembersLoaded {
                list_id,
                result: api.get(&format!("/lists/{list_id}/members")).await,
            }
        });
    }

    fn active_mention_match(
        &self,
        text: &str,
        cursor: usize,
        start: Option<usize>,
    ) -> Option<(std::ops::Range<usize>, Vec<MentionCandidate>)> {
        start?;
        let candidates = self.mention_candidates();
        let (range, matches) = matching_members(text, cursor, &candidates)?;
        if start != Some(range.start) {
            return None;
        }
        Some((range, matches.into_iter().cloned().collect()))
    }

    pub(crate) fn handle_editor_mention_key(&mut self, key: KeyEvent) -> Option<bool> {
        let (text, cursor, start) = {
            let editor = self.editor.as_mut()?;
            if !editor_supports_mentions(editor) {
                return Some(false);
            }
            if crate::mentions::mention_range(active_editor_value(editor), editor.cursor).is_none()
            {
                editor.mention_start = None;
                editor.mention_completion.selected = 0;
                return Some(false);
            }
            (
                active_editor_value(editor).to_string(),
                editor.cursor,
                editor.mention_start,
            )
        };
        self.ensure_mention_members();
        let Some((range, matches)) = self.active_mention_match(&text, cursor, start) else {
            return Some(false);
        };
        let editor = self.editor.as_mut()?;
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                editor.mention_completion.selected = wrapped_index(
                    editor.mention_completion.selected,
                    if key.code == KeyCode::Up { -1 } else { 1 },
                    matches.len(),
                );
            }
            KeyCode::Enter | KeyCode::Tab => {
                let candidate =
                    matches.get(editor.mention_completion.selected.min(matches.len() - 1))?;
                let mut cursor = editor.cursor;
                replace_mention(
                    active_editor_value_mut(editor),
                    &mut cursor,
                    range,
                    &candidate.handle,
                );
                editor.cursor = cursor;
                editor.mention_start = None;
                editor.mention_completion.selected = 0;
            }
            _ => return Some(false),
        }
        Some(true)
    }

    pub(crate) fn update_editor_mention_start(&mut self) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if !editor_supports_mentions(editor) {
            return;
        }
        editor.mention_start =
            crate::mentions::mention_range(active_editor_value(editor), editor.cursor)
                .map(|range| range.start);
        editor.mention_completion.selected = 0;
    }

    pub(crate) fn handle_focus_mention_key(&mut self, key: KeyEvent) -> Option<bool> {
        let (text, cursor, start) = {
            let editor = self.focus_session_editor.as_mut()?;
            if !matches!(editor.active_field, 0 | 3) {
                editor.mention_start = None;
                return Some(false);
            }
            (
                focus_field(editor).to_string(),
                editor.cursors[editor.active_field],
                editor.mention_start,
            )
        };
        self.ensure_mention_members();
        let Some((range, matches)) = self.active_mention_match(&text, cursor, start) else {
            return Some(false);
        };
        let editor = self.focus_session_editor.as_mut()?;
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                editor.mention_completion.selected = wrapped_index(
                    editor.mention_completion.selected,
                    if key.code == KeyCode::Up { -1 } else { 1 },
                    matches.len(),
                );
            }
            KeyCode::Enter | KeyCode::Tab => {
                let candidate =
                    matches.get(editor.mention_completion.selected.min(matches.len() - 1))?;
                let mut cursor = editor.cursors[editor.active_field];
                replace_mention(
                    focus_field_mut(editor),
                    &mut cursor,
                    range,
                    &candidate.handle,
                );
                editor.cursors[editor.active_field] = cursor;
                editor.mention_start = None;
                editor.mention_completion.selected = 0;
            }
            _ => return Some(false),
        }
        Some(true)
    }

    pub(crate) fn update_focus_mention_start(&mut self) {
        let Some(editor) = self.focus_session_editor.as_mut() else {
            return;
        };
        editor.mention_start = if matches!(editor.active_field, 0 | 3) {
            crate::mentions::mention_range(focus_field(editor), editor.cursors[editor.active_field])
                .map(|range| range.start)
        } else {
            None
        };
        editor.mention_completion.selected = 0;
    }

    pub(crate) fn handle_editor_mention_mouse(&mut self, mouse: MouseEvent, area: Rect) -> bool {
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return false;
        }
        let Some(popup) = self.mention_popup(area) else {
            return false;
        };
        if !rect_contains(popup, mouse.column, mouse.row) {
            return false;
        }
        let row = mouse.row.saturating_sub(popup.y + 1) as usize;
        if mouse.row + 1 >= popup.bottom() {
            return false;
        }
        let rows = if self.editor.is_some() {
            self.editor_mention_rows()
        } else {
            self.focus_mention_rows()
        };
        if row >= rows.len() {
            return false;
        }
        if self.editor.is_some() {
            if let Some(editor) = self.editor.as_mut() {
                editor.mention_completion.selected = row;
            }
            self.handle_editor_mention_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        } else {
            if let Some(editor) = self.focus_session_editor.as_mut() {
                editor.mention_completion.selected = row;
            }
            self.handle_focus_mention_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        }
        true
    }

    fn editor_mention_rows(&self) -> Vec<(MentionCandidate, bool)> {
        let Some(editor) = self.editor.as_ref() else {
            return Vec::new();
        };
        if !editor_supports_mentions(editor) {
            return Vec::new();
        }
        self.active_mention_match(
            active_editor_value(editor),
            editor.cursor,
            editor.mention_start,
        )
        .map_or_else(Vec::new, |(_, matches)| {
            matches
                .into_iter()
                .enumerate()
                .map(|(index, member)| (member, index == editor.mention_completion.selected))
                .collect()
        })
    }

    fn focus_mention_rows(&self) -> Vec<(MentionCandidate, bool)> {
        let Some(editor) = self.focus_session_editor.as_ref() else {
            return Vec::new();
        };
        if !matches!(editor.active_field, 0 | 3) {
            return Vec::new();
        }
        self.active_mention_match(
            focus_field(editor),
            editor.cursors[editor.active_field],
            editor.mention_start,
        )
        .map_or_else(Vec::new, |(_, matches)| {
            matches
                .into_iter()
                .enumerate()
                .map(|(index, member)| (member, index == editor.mention_completion.selected))
                .collect()
        })
    }
}

fn editor_supports_mentions(editor: &EditorState) -> bool {
    matches!(
        editor.mode,
        EditorMode::Create
            | EditorMode::Edit
            | EditorMode::Note
            | EditorMode::Comment
            | EditorMode::QuickAdd
    ) && matches!(editor.active_field, EditorField::Text | EditorField::Notes)
}

fn mention_popup_for_rows(area: Rect, rows: &[(MentionCandidate, bool)]) -> Option<Rect> {
    if rows.is_empty() {
        return None;
    }
    let width = rows
        .iter()
        .fold(24_u16, |width, (member, _)| {
            width.max(member.display_name.width() as u16 + member.handle.width() as u16 + 9)
        })
        .min(area.width.saturating_sub(2));
    let height = rows.len() as u16 + 2;
    Some(Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.bottom().saturating_sub(height + 5),
        width,
        height.min(area.height),
    ))
}

impl App {
    fn mention_popup(&self, area: Rect) -> Option<Rect> {
        let editor_rows = self.editor_mention_rows();
        let focus_rows = self.focus_mention_rows();
        let rows = if editor_rows.is_empty() {
            focus_rows
        } else {
            editor_rows
        };
        mention_popup_for_rows(area, &rows)
    }
}

pub(crate) fn draw_editor_mentions(frame: &mut Frame<'_>, app: &App) {
    let editor_rows = app.editor_mention_rows();
    let focus_rows = app.focus_mention_rows();
    let rows = if editor_rows.is_empty() {
        focus_rows
    } else {
        editor_rows
    };
    let Some(popup) = mention_popup_for_rows(frame.area(), &rows) else {
        return;
    };
    frame.render_widget(Clear, popup);
    let lines = rows
        .into_iter()
        .map(|(member, selected)| {
            Line::styled(
                format!(" @{}  {}", member.handle, member.display_name),
                if selected {
                    Style::default().fg(SELECTED_FG()).bg(SELECTED_BG())
                } else {
                    Style::default()
                },
            )
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(ACCENT())),
        ),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::tests::{terminal_text, test_app, test_list};
    use serde_json::json;

    fn app_with_members() -> App {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.members_cache.insert(1, vec![
            serde_json::from_value(json!({"user_id": 42, "kramli_id": "johannes", "display_name": "Johannes Häusler"})).unwrap(),
            serde_json::from_value(json!({"user_id": 43, "kramli_id": "jane", "display_name": "Jane Doe"})).unwrap(),
        ]);
        app
    }

    #[kramli_test_macros::tokio_test]
    async fn completion_replaces_only_the_token_and_enter_does_not_submit() {
        let mut app = app_with_members();
        app.editor = Some(EditorState {
            text: "Ask @Jo now".into(),
            cursor: "Ask @Jo".len(),
            ..EditorState::blank(EditorMode::QuickAdd, None)
        });
        app.update_editor_mention_start();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.text, "Ask @johannes now");
        assert_eq!(editor.cursor, 13);
        assert!(app.pending_operations.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn arrows_choose_members_and_escape_only_dismisses_completion() {
        let mut app = app_with_members();
        app.editor = Some(EditorState {
            text: "Ask @j".into(),
            cursor: 6,
            ..EditorState::blank(EditorMode::Comment, Some(7))
        });
        app.update_editor_mention_start();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().mention_completion.selected, 1);
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().text, "Ask @johannes");
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::empty()))
            .await
            .unwrap();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_some());
        assert!(app.editor.as_ref().unwrap().mention_start.is_none());
    }

    #[kramli_test_macros::test]
    fn completion_popup_renders_member_names_without_covering_the_editor_controls() {
        let mut app = app_with_members();
        app.editor = Some(EditorState {
            text: "Ask @j".into(),
            cursor: 6,
            ..EditorState::blank(EditorMode::Comment, Some(7))
        });
        app.update_editor_mention_start();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(70, 25)).unwrap();
        terminal
            .draw(|frame| {
                super::super::workspace::draw_workspace_editor(frame, &mut app);
                draw_editor_mentions(frame, &app);
            })
            .unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains("@johannes"));
        assert!(text.contains("Johannes Häusler"));
    }

    #[kramli_test_macros::test]
    fn mouse_click_selects_the_clicked_member() {
        let mut app = app_with_members();
        app.editor = Some(EditorState {
            text: "Ask @j".into(),
            cursor: 6,
            ..EditorState::blank(EditorMode::Comment, Some(7))
        });
        app.update_editor_mention_start();
        let area = Rect::new(0, 0, 70, 25);
        let popup = app.mention_popup(area).unwrap();
        assert!(app.handle_editor_mention_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: popup.x + 2,
                row: popup.y + 2,
                modifiers: KeyModifiers::empty(),
            },
            area
        ));
        assert_eq!(app.editor.as_ref().unwrap().text, "Ask @johannes");
    }
}
