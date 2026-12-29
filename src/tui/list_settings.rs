use serde_json::{json, Map, Value};

use crate::i18n::{tr, tr_args};
use crate::models::{Folder, ShoppingList};

use super::interaction::TextBuffer;
use super::operations::OperationResult;
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ListDialogMode {
    CreateList,
    EditList,
}

#[derive(Clone, Debug)]
pub(crate) struct ListSettingsState {
    pub(crate) list_id: Option<i64>,
    pub(crate) mode: ListDialogMode,
    pub(crate) name: String,
    pub(crate) folder_id: Option<i64>,
    pub(crate) view_mode: ViewMode,
    pub(crate) archived: bool,
    pub(crate) archive_mode: String,
    pub(crate) cursor: usize,
    pub(crate) folder_index: usize,
}

impl ListSettingsState {
    pub(crate) fn for_list(list: &ShoppingList) -> Self {
        Self {
            list_id: Some(list.id),
            mode: ListDialogMode::EditList,
            name: list.name.clone(),
            folder_id: list.folder_id,
            view_mode: ViewMode::from_api(list.view_mode.as_deref()),
            archived: list.archived.unwrap_or(false),
            archive_mode: list
                .archive_mode
                .clone()
                .unwrap_or_else(|| "permanent".into()),
            cursor: list.name.len(),
            folder_index: 0,
        }
    }

    fn create() -> Self {
        Self {
            list_id: None,
            mode: ListDialogMode::CreateList,
            name: String::default(),
            folder_id: None,
            view_mode: ViewMode::List,
            archived: false,
            archive_mode: "permanent".into(),
            cursor: 0,
            folder_index: 0,
        }
    }
}

#[derive(Debug)]
pub(crate) enum WorkspaceMutation {
    ListSaved {
        create: bool,
        select_view: bool,
        archive: Option<(bool, String)>,
        result: Result<(ShoppingList, Option<Value>), String>,
    },
    ListDeleted {
        list_id: i64,
        result: Result<Value, String>,
    },
    FolderSaved {
        result: Result<Folder, String>,
    },
    FolderDeleted {
        folder_id: i64,
        result: Result<Value, String>,
    },
    ViewModeSaved {
        list_id: i64,
        result: Result<ShoppingList, String>,
    },
    ListLeft {
        list_id: i64,
        result: Result<Value, String>,
    },
}

impl App {
    pub(crate) fn open_list_settings(&mut self) {
        let Some(list) = self.selected_list() else {
            self.set_error_status(tr("output-no-lists"));
            return;
        };
        let mut state = ListSettingsState::for_list(list);
        state.folder_index = self
            .folders
            .iter()
            .position(|folder| Some(folder.id) == state.folder_id)
            .map_or(0, |index| index + 1);
        self.list_settings = Some(state);
        if !self.folders_loaded {
            let api = self.api.clone();
            self.spawn_operation(None, async move {
                OperationResult::Folders {
                    result: api.get("/folders").await,
                }
            });
        }
    }

    pub(crate) fn open_create_list(&mut self) {
        self.list_settings = Some(ListSettingsState::create());
    }

    pub(crate) fn handle_list_settings_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            self.save_list_settings();
            return;
        }
        let Some(state) = self.list_settings.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.list_settings = None;
                return;
            }
            KeyCode::Char('a') => {
                self.open_create_list();
                return;
            }
            KeyCode::Char('e') => {
                self.open_list_settings();
                return;
            }
            KeyCode::Char('d') => {
                if let Some(list_id) = state.list_id {
                    self.confirmation = Some(interaction::ConfirmationKind::DeleteList {
                        list_id,
                        name: state.name.clone(),
                    });
                }
                return;
            }
            KeyCode::Char('X') => {
                if let Some(list_id) = state.list_id {
                    self.confirmation = Some(interaction::ConfirmationKind::LeaveList {
                        list_id,
                        name: state.name.clone(),
                    });
                }
                return;
            }
            KeyCode::Char('c') => {
                self.open_folder_name_dialog();
                return;
            }
            KeyCode::Char('f') if state.folder_id.is_some() => {
                let folder_id = state.folder_id.unwrap_or_default();
                let name = self
                    .folders
                    .iter()
                    .find(|folder| folder.id == folder_id)
                    .map_or_else(|| tr("label-folder-id"), |folder| folder.name.clone());
                self.confirmation =
                    Some(interaction::ConfirmationKind::DeleteFolder { folder_id, name });
                return;
            }
            KeyCode::Char('v') => {
                state.view_mode = state.view_mode.next();
                return;
            }
            KeyCode::Char('x') => {
                state.archived = !state.archived;
                return;
            }
            KeyCode::Char('m') => {
                state.archive_mode = if state.archive_mode == "until_activity" {
                    "permanent".into()
                } else {
                    "until_activity".into()
                };
                return;
            }
            KeyCode::Left | KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
                let count = self.folders.len() + 1;
                state.folder_index = if key.code == KeyCode::Left {
                    state.folder_index.saturating_sub(1)
                } else {
                    (state.folder_index + 1).min(count.saturating_sub(1))
                };
                state.folder_id = state
                    .folder_index
                    .checked_sub(1)
                    .and_then(|index| self.folders.get(index))
                    .map(|folder| folder.id);
                return;
            }
            KeyCode::BackTab => {
                state.folder_index = state.folder_index.saturating_sub(1);
                state.folder_id = state
                    .folder_index
                    .checked_sub(1)
                    .and_then(|index| self.folders.get(index))
                    .map(|folder| folder.id);
                return;
            }
            KeyCode::Tab => {
                state.folder_index = (state.folder_index + 1) % (self.folders.len() + 1);
                state.folder_id = state
                    .folder_index
                    .checked_sub(1)
                    .and_then(|index| self.folders.get(index))
                    .map(|folder| folder.id);
                return;
            }
            _ => {}
        }
        let mut buffer = TextBuffer::new(state.name.clone());
        buffer.cursor = state.cursor.min(buffer.value.len());
        if buffer.apply_key(key) {
            state.name = buffer.value;
            state.cursor = buffer.cursor;
        }
    }

    pub(crate) fn open_folder_name_dialog(&mut self) {
        let folder = self
            .list_settings
            .as_ref()
            .and_then(|state| state.folder_id)
            .and_then(|id| self.folders.iter().find(|folder| folder.id == id));
        self.editor = Some(EditorState {
            item_id: folder.map(|folder| folder.id),
            text: folder.map_or_else(String::new, |folder| folder.name.clone()),
            ..EditorState::blank(EditorMode::FolderName, None)
        });
    }

    pub(crate) fn save_list_settings(&mut self) {
        let Some(state) = self.list_settings.clone() else {
            return;
        };
        let name = state.name.trim();
        if name.is_empty() {
            self.editor_status = Some(tr("label-name"));
            return;
        }
        let create = state.mode == ListDialogMode::CreateList;
        let view_changed = state.list_id.is_some_and(|id| {
            self.lists.iter().any(|list| {
                list.id == id && list.view_mode.as_deref() != Some(state.view_mode.api_value())
            })
        });
        let mut body = Map::new();
        body.insert("name".to_string(), Value::String(name.to_string()));
        body.insert(
            "folder_id".to_string(),
            state.folder_id.map_or(Value::Null, Value::from),
        );
        if view_changed || create {
            body.insert(
                "view_mode".to_string(),
                Value::String(state.view_mode.api_value().to_string()),
            );
        }
        let archive = state.list_id.filter(|list_id| {
            self.lists.iter().any(|list| {
                list.id == *list_id
                    && (list.archived.unwrap_or(false) != state.archived
                        || list.archive_mode.as_deref().unwrap_or("permanent")
                            != state.archive_mode)
            })
        });
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result: Result<(ShoppingList, Option<Value>), String> = async {
                let mut list: ShoppingList = if create {
                    api.post("/lists", &Value::Object(body)).await?
                } else {
                    api.put(
                        &format!("/lists/{}", state.list_id.unwrap_or_default()),
                        &Value::Object(body),
                    )
                    .await?
                };
                let mut archive_response = None;
                if let Some(list_id) = archive {
                    let response: Value = api
                        .post(
                            &format!("/lists/{list_id}/archive"),
                            &json!({
                                "archived": state.archived,
                                "archive_mode": state.archive_mode,
                            }),
                        )
                        .await?;
                    list.archived = response.get("archived").and_then(Value::as_bool);
                    list.archive_mode = response
                        .get("archive_mode")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    archive_response = Some(response);
                }
                Ok((list, archive_response))
            }
            .await;
            OperationResult::WorkspaceMutation(WorkspaceMutation::ListSaved {
                create,
                select_view: create || view_changed,
                archive: archive.map(|_| (state.archived, state.archive_mode)),
                result,
            })
        });
        self.list_settings = None;
    }

    pub(crate) fn start_delete_list(&mut self, list_id: i64) {
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            OperationResult::WorkspaceMutation(WorkspaceMutation::ListDeleted {
                list_id,
                result: api.delete(&format!("/lists/{list_id}")).await,
            })
        });
        self.list_settings = None;
    }

    pub(crate) fn start_leave_list(&mut self, list_id: i64) {
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            OperationResult::WorkspaceMutation(WorkspaceMutation::ListLeft {
                list_id,
                result: api
                    .post(
                        &format!("/lists/{list_id}/leave"),
                        &Value::Object(Map::new()),
                    )
                    .await,
            })
        });
        self.list_settings = None;
    }

    pub(crate) fn start_view_mode(&mut self, list_id: i64, mode: String) {
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = api
                .put(&format!("/lists/{list_id}"), &json!({"view_mode": mode}))
                .await;
            OperationResult::WorkspaceMutation(WorkspaceMutation::ViewModeSaved { list_id, result })
        });
    }

    pub(crate) fn save_folder_name(&mut self, editor: &EditorState) {
        let name = editor.text.trim().to_string();
        if name.is_empty() {
            self.editor_status = Some(tr("label-name"));
            return;
        }
        let folder_id = editor.item_id;
        let api = self.api.clone();
        self.spawn_operation(Some(editor.clone()), async move {
            let body = json!({"name": name});
            let result = if let Some(folder_id) = folder_id {
                api.put(&format!("/folders/{folder_id}"), &body).await
            } else {
                api.post("/folders", &body).await
            };
            OperationResult::WorkspaceMutation(WorkspaceMutation::FolderSaved { result })
        });
    }

    pub(crate) fn start_delete_folder(&mut self, folder_id: i64) {
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            OperationResult::WorkspaceMutation(WorkspaceMutation::FolderDeleted {
                folder_id,
                result: api.delete(&format!("/folders/{folder_id}")).await,
            })
        });
    }

    pub(crate) fn apply_workspace_mutation(&mut self, mutation: WorkspaceMutation) {
        match mutation {
            WorkspaceMutation::ListSaved {
                create,
                select_view,
                archive,
                result: Ok((mut list, _)),
            } => {
                let id = list.id;
                if let Some((archived, archive_mode)) = archive {
                    list.archived = Some(archived);
                    list.archive_mode = Some(archive_mode);
                }
                let mode = ViewMode::from_api(list.view_mode.as_deref());
                if let Some(existing) = self.lists.iter_mut().find(|list| list.id == id) {
                    *existing = list;
                } else {
                    self.lists.push(list);
                }
                sort_lists_for_tui(&mut self.lists);
                self.selected_list = self
                    .lists
                    .iter()
                    .position(|list| list.id == id)
                    .unwrap_or(0);
                if create {
                    self.pending_open_list_id = Some(id);
                }
                if select_view {
                    self.content_mode = mode;
                    if self.mode != ViewMode::Lists {
                        self.mode = mode;
                    }
                }
                self.list_settings = None;
                self.set_status_text(if create {
                    tr_args("cli-list-created", &[("id", id.to_string())])
                } else {
                    tr("cli-list-updated")
                });
                self.reload_lists_background();
            }
            WorkspaceMutation::ListDeleted {
                list_id,
                result: Ok(_),
            }
            | WorkspaceMutation::ListLeft {
                list_id,
                result: Ok(_),
            } => {
                let leaving = matches!(mutation, WorkspaceMutation::ListLeft { .. });
                self.lists.retain(|list| list.id != list_id);
                self.items_cache.remove(&list_id);
                self.items.clear();
                self.selected_list = self.selected_list.min(self.lists.len().saturating_sub(1));
                self.list_settings = None;
                self.sync_mode_to_selected_list();
                self.rebuild_local_search_index();
                self.load_items_for_selected_list(false);
                self.mark_cache_dirty();
                self.set_status_text(if leaving {
                    tr("cli-list-left")
                } else {
                    tr("cli-list-deleted")
                });
            }
            WorkspaceMutation::FolderSaved { result: Ok(folder) } => {
                if let Some(existing) = self.folders.iter_mut().find(|entry| entry.id == folder.id)
                {
                    *existing = folder;
                } else {
                    self.folders.push(folder);
                }
                self.folders
                    .sort_by(|left, right| left.name.cmp(&right.name));
                self.folders_loaded = true;
                self.editor = None;
                self.set_status_text(tr("cli-folder-updated"));
            }
            WorkspaceMutation::FolderDeleted {
                folder_id,
                result: Ok(_),
            } => {
                self.folders.retain(|folder| folder.id != folder_id);
                for list in &mut self.lists {
                    if list.folder_id == Some(folder_id) {
                        list.folder_id = None;
                        list.folder_name = None;
                    }
                }
                self.list_settings = None;
                self.set_status_text(tr("cli-folder-deleted"));
            }
            WorkspaceMutation::ViewModeSaved {
                list_id,
                result: Ok(updated),
                ..
            } => {
                if let Some(list) = self.lists.iter_mut().find(|list| list.id == list_id) {
                    *list = updated;
                }
                self.set_status_text(tr("cli-list-updated"));
            }
            WorkspaceMutation::ListSaved {
                result: Err(error), ..
            }
            | WorkspaceMutation::ListDeleted {
                result: Err(error), ..
            }
            | WorkspaceMutation::ListLeft {
                result: Err(error), ..
            }
            | WorkspaceMutation::FolderSaved { result: Err(error) }
            | WorkspaceMutation::FolderDeleted {
                result: Err(error), ..
            } => {
                self.set_error_status(error);
            }
            _ => {}
        }
    }
}

impl ViewMode {
    pub(crate) fn from_api(value: Option<&str>) -> Self {
        match value {
            Some("board") => Self::Kanban,
            Some("calendar") => Self::Calendar,
            _ => Self::List,
        }
    }

    pub(crate) fn api_value(self) -> &'static str {
        match self {
            Self::Kanban => "board",
            Self::Calendar => "calendar",
            _ => "list",
        }
    }
}

pub(crate) fn handle_list_settings_mouse(app: &mut App, mouse: MouseEvent, area: Rect) {
    if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
        return;
    }
    let (outer, inner) = centered_popup(area, 56, 88, 14, 16);
    if !rect_contains(outer, mouse.column, mouse.row) {
        app.list_settings = None;
        return;
    }
    let row = mouse.row.saturating_sub(inner.y);
    match row {
        2 => {
            if let Some(state) = app.list_settings.as_mut() {
                state.cursor = state.name.len();
            }
        }
        4 => app.handle_list_settings_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())),
        5 => app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::empty())),
        6 => app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty())),
        7 => app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::empty())),
        _ => {}
    }
}

pub(crate) fn draw_list_settings(frame: &mut Frame<'_>, app: &App) {
    let Some(state) = app.list_settings.as_ref() else {
        return;
    };
    let (outer, inner) = centered_popup(frame.area(), 56, 88, 14, 16);
    let content_width = inner.width.max(1) as usize;
    frame.render_widget(Clear, outer);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(ACCENT()))
            .style(Style::default().bg(SURFACE_BG()))
            .title(tr("tui-list-settings-title")),
        outer,
    );
    let title = if state.mode == ListDialogMode::CreateList {
        tr("tui-list-create")
    } else {
        tr("tui-list-edit")
    };
    let folder = state.folder_id.and_then(|id| {
        app.folders
            .iter()
            .find(|folder| folder.id == id)
            .map(|folder| folder.name.as_str())
    });
    let cursor = state.cursor.min(state.name.len());
    let rows = vec![
        Line::from(title),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                format!("{}: ", tr("label-name").trim_end_matches(':')),
                Style::default().fg(MUTED_TEXT()),
            ),
            Span::styled(
                format!("{}▏{}", &state.name[..cursor], &state.name[cursor..]),
                Style::default().fg(Color::White).bg(FIELD_BG()),
            ),
        ]),
        Line::from(format!(
            "{}: {}",
            tr("label-folder-id"),
            folder.unwrap_or("-")
        )),
        Line::from(format!(
            "{}: {}",
            tr("label-view"),
            view_mode_title(state.view_mode)
        )),
        Line::from(format!(
            "{}: {}",
            tr("tui-archive-label"),
            if state.archived {
                tr("label-on")
            } else {
                tr("label-off")
            }
        )),
        Line::from(format!(
            "{}: {}",
            tr("tui-archive-mode-label"),
            if state.archive_mode == "until_activity" {
                tr("tui-archive-until-activity")
            } else {
                tr("tui-archive-permanent")
            }
        )),
        Line::from(""),
        Line::from(tr("tui-list-settings-shortcuts")),
        Line::from(tr("tui-list-settings-management")),
    ];
    let mut rows = rows;
    let help_start = rows.len().saturating_sub(2);
    let shortcuts = rows[help_start].to_string();
    let management = rows[help_start + 1].to_string();
    let mut wrapped = interaction::wrap_display_lines(&shortcuts, content_width);
    wrapped.extend(interaction::wrap_display_lines(&management, content_width));
    rows.splice(help_start.., wrapped.into_iter().map(Line::from));
    frame.render_widget(Paragraph::new(rows).wrap(Wrap { trim: true }), inner);
}

fn view_mode_title(mode: ViewMode) -> String {
    match mode {
        ViewMode::List | ViewMode::Lists => tr("view-list"),
        ViewMode::Kanban => tr("view-board"),
        ViewMode::Calendar | ViewMode::UnifiedCalendar => tr("view-calendar"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::tests::{sample_item, test_app, test_list};

    fn mouse(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::empty(),
        }
    }

    #[kramli_test_macros::test]
    fn folder_navigation_is_bounded_and_clears_missing_selection() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.folders_loaded = true;
        app.folders = vec![serde_json::from_value(json!({"id": 4, "name": "Home"})).unwrap()];
        app.open_list_settings();
        app.handle_list_settings_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()));
        assert_eq!(app.list_settings.as_ref().unwrap().folder_id, None);
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
        assert_eq!(app.list_settings.as_ref().unwrap().folder_id, None);
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()));
        assert_eq!(app.list_settings.as_ref().unwrap().folder_id, None);
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        assert_eq!(
            app.list_settings.as_ref().and_then(|state| state.folder_id),
            Some(4)
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn list_settings_controls_update_name_folder_view_and_archive() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.open_list_settings();
        assert!(app.list_settings.is_some());
        app.open_list_settings();
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::empty()));
        assert_eq!(
            app.list_settings
                .as_ref()
                .map(|state| { (state.archived, state.archive_mode.as_str(), state.view_mode) }),
            Some((true, "until_activity", ViewMode::List))
        );
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::empty()));
        assert_eq!(
            app.list_settings
                .as_ref()
                .map(|state| state.archive_mode.as_str()),
            Some("permanent")
        );
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty()));
        assert_eq!(
            app.list_settings.as_ref().map(|state| state.mode),
            Some(ListDialogMode::CreateList)
        );
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::empty()));
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.mode),
            Some(EditorMode::FolderName)
        );
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::empty()));
        assert!(app.confirmation.is_some());
        app.confirmation = None;
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
        assert!(app.list_settings.is_none());
        let mut app = test_app();
        app.open_list_settings();
        assert_eq!(app.status.as_deref(), Some(tr("output-no-lists").as_str()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.pending_operations.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn folder_selection_and_folder_dialog_preserve_the_selected_folder() {
        let (mut app, requests) = crate::tui::tests::app_with_json_responses(vec![
            json!([{"id": 4, "name": "Home"}]),
            json!({"id": 4, "name": "Renamed"}),
        ])
        .await;
        app.lists = vec![test_list()];
        app.folders = vec![serde_json::from_value(json!({"id": 4, "name": "Home"})).unwrap()];
        app.open_list_settings();
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
        assert_eq!(
            app.list_settings.as_ref().and_then(|state| state.folder_id),
            Some(4)
        );
        app.handle_list_settings_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()));
        assert_eq!(
            app.list_settings.as_ref().and_then(|state| state.folder_id),
            None
        );
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
        if !app.pending_operations.is_empty() {
            app.settle_operation(app.next_operation_id).await.unwrap();
        }
        app.list_settings.as_mut().unwrap().folder_id = Some(4);
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::empty()));
        assert!(matches!(
            app.confirmation,
            Some(interaction::ConfirmationKind::DeleteFolder { folder_id: 4, .. })
        ));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::empty()));
        assert_eq!(
            app.editor.as_ref().and_then(|editor| editor.item_id),
            Some(4)
        );
        app.editor.as_mut().unwrap().text = "Renamed".into();
        let editor = app.editor.clone().unwrap();
        app.save_folder_name(&editor);
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.editor = Some(EditorState::blank(EditorMode::FolderName, Some(4)));
        app.editor.as_mut().unwrap().text = " ".into();
        let editor = app.editor.clone().unwrap();
        app.save_folder_name(&editor);
        assert_eq!(
            app.editor_status.as_deref(),
            Some(tr("label-name").as_str())
        );
        let requests = requests.await.expect("folder requests should complete");
        assert!(requests
            .iter()
            .any(|request| request.starts_with("PUT /api/folders/4")));
    }

    async fn list_settings_api() -> (ApiClient, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local list settings server");
        let address = listener.local_addr().expect("local address");
        let base_url = format!("http://{address}");
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let server = tokio::spawn(async move {
            let _ = ready.await;
            let mut requests = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().await.expect("accept local request");
                let mut buffer = [0_u8; 8192];
                let count = stream.read(&mut buffer).await.expect("read request");
                let request = String::from_utf8_lossy(&buffer[..count]);
                let first_line = request.lines().next().unwrap_or_default().to_string();
                requests.push(first_line.clone());
                let body = match first_line.as_str() {
                    "POST /api/lists HTTP/1.1" => {
                        json!({"id": 2, "name": "New list", "view_mode": "list"})
                    }
                    "GET /api/folders HTTP/1.1" => json!([]),
                    "GET /api/lists HTTP/1.1" => {
                        json!([{"id": 2, "name": "New list", "view_mode": "list"}])
                    }
                    "POST /api/lists/1/archive HTTP/1.1" => {
                        json!({"archived": true, "archive_mode": "until_activity"})
                    }
                    "PUT /api/lists/1 HTTP/1.1" => {
                        json!({"id": 1, "name": "Groceries", "view_mode": "calendar"})
                    }
                    _ => json!({"deleted": true}),
                };
                let body = body.to_string();
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(headers.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
                if first_line == "DELETE /api/folders/4 HTTP/1.1" {
                    break;
                }
            }
            requests
        });
        (ApiClient::for_tests(&base_url), server)
    }

    #[kramli_test_macros::tokio_test]
    async fn list_settings_save_validates_and_closes_after_starting_requests() {
        let (api, requests) = list_settings_api().await;
        let mut app = App::new(api);
        app.open_create_list();
        app.save_list_settings();
        assert_eq!(
            app.editor_status.as_deref(),
            Some(tr("label-name").as_str())
        );
        app.list_settings.as_mut().unwrap().name = "New list".into();
        app.save_list_settings();
        assert!(app.list_settings.is_none());
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.lists = vec![test_list()];
        app.items_cache.clear();
        app.selected_list = 0;
        app.open_list_settings();
        app.list_settings.as_mut().unwrap().view_mode = ViewMode::Calendar;
        app.list_settings.as_mut().unwrap().archived = true;
        app.list_settings.as_mut().unwrap().archive_mode = "until_activity".into();
        app.save_list_settings();
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.lists = vec![test_list()];
        app.start_view_mode(1, "calendar".into());
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.start_delete_list(1);
        assert!(app.list_settings.is_none());
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.start_delete_folder(4);
        app.settle_operation(app.next_operation_id).await.unwrap();
        let requests = requests
            .await
            .expect("list settings requests should complete");
        assert_eq!(requests.len(), 9, "{requests:?}");
        assert!(requests
            .iter()
            .any(|request| request.starts_with("POST /api/lists ")));
        assert!(requests
            .iter()
            .any(|request| request.starts_with("PUT /api/lists/1")));
        assert!(requests
            .iter()
            .any(|request| request.starts_with("POST /api/lists/1/archive")));
        assert!(requests
            .iter()
            .any(|request| request.starts_with("DELETE /api/lists/1")));
        assert!(requests
            .iter()
            .any(|request| request.starts_with("DELETE /api/folders/4")));
    }

    #[kramli_test_macros::tokio_test]
    async fn list_settings_edits_name_folder_view_and_archive_controls() {
        let (mut app, requests) = crate::tui::tests::app_with_json_responses(vec![
            json!([{"id": 4, "name": "Home"}]),
            json!({"id": 1, "name": "Renamed", "view_mode": "calendar"}),
            json!({"archived": true, "archive_mode": "until_activity"}),
            json!([{"id": 1, "name": "Renamed", "view_mode": "calendar"}]),
        ])
        .await;
        app.lists = vec![test_list()];
        app.folders = vec![serde_json::from_value(json!({"id": 4, "name": "Home"})).unwrap()];
        app.open_list_settings();
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::empty()));
        assert_eq!(app.list_settings.as_ref().unwrap().name, "Z");
        assert_eq!(app.list_settings.as_ref().unwrap().cursor, 1);
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Right, KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Home, KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::End, KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::empty()));
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::empty()));
        assert!(app.confirmation.is_some());
        app.confirmation = None;
        app.list_settings.as_mut().unwrap().folder_id = Some(4);
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::empty()));
        assert!(app.confirmation.is_some());
        app.confirmation = None;
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::empty()));
        app.editor.as_mut().unwrap().text = "New folder".into();
        app.editor.as_mut().unwrap().item_id = None;
        let editor = app.editor.clone().unwrap();
        app.save_folder_name(&editor);
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.open_list_settings();
        app.list_settings.as_mut().unwrap().archived = true;
        app.list_settings.as_mut().unwrap().archive_mode = "until_activity".into();
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        app.settle_operation(app.next_operation_id).await.unwrap();
        let requests = requests.await.expect("list settings requests");
        assert!(requests
            .iter()
            .any(|request| request.starts_with("POST /api/folders")));
        assert!(requests
            .iter()
            .any(|request| request.starts_with("PUT /api/lists/1")));
    }

    #[kramli_test_macros::tokio_test]
    async fn archive_mode_only_save_sends_put_archive_and_reload_requests() {
        let (mut app, requests) = crate::tui::tests::app_with_json_responses(vec![
            json!({"id": 1, "name": "Groceries"}),
            json!({"archived": false, "archive_mode": "until_activity"}),
            json!([{"id": 1, "name": "Groceries", "archive_mode": "until_activity"}]),
        ])
        .await;
        app.folders_loaded = true;
        app.lists = vec![test_list()];
        app.open_list_settings();
        app.list_settings.as_mut().unwrap().archive_mode = "until_activity".into();

        app.save_list_settings();
        assert!(app.list_settings.is_none());
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert_eq!(app.lists[0].archived, Some(false));
        assert_eq!(app.lists[0].archive_mode.as_deref(), Some("until_activity"));
        assert!(app.pending_operations.is_empty());

        let requests = requests.await.expect("archive requests should complete");
        assert_eq!(
            requests,
            vec![
                "PUT /api/lists/1 HTTP/1.1",
                "POST /api/lists/1/archive HTTP/1.1",
                "GET /api/lists HTTP/1.1",
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn deletion_confirmations_start_the_requested_api_operations() {
        let (mut app, requests) = crate::tui::tests::app_with_json_responses(vec![
            json!({"deleted": true}),
            json!({"deleted": true}),
        ])
        .await;
        app.folders_loaded = true;
        app.lists = vec![test_list()];
        app.folders = vec![serde_json::from_value(json!({"id": 4, "name": "Home"})).unwrap()];
        app.open_list_settings();

        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::empty()));
        assert!(matches!(
            app.confirmation,
            Some(interaction::ConfirmationKind::DeleteList {
                list_id: 1,
                ref name,
            }) if name == "Groceries"
        ));
        assert!(app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())));
        assert!(app.confirmation.is_none());
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.lists.is_empty());
        assert!(app.pending_operations.is_empty());

        app.lists = vec![test_list()];
        app.open_list_settings();
        app.list_settings.as_mut().unwrap().folder_id = Some(4);
        app.handle_list_settings_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::empty()));
        assert!(matches!(
            app.confirmation,
            Some(interaction::ConfirmationKind::DeleteFolder {
                folder_id: 4,
                ref name,
            }) if name == "Home"
        ));
        assert!(
            app.handle_confirmation_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::empty()))
        );
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.folders.is_empty());
        assert!(app.lists[0].folder_id.is_none());
        assert!(app.pending_operations.is_empty());

        let requests = requests.await.expect("delete requests should complete");
        assert_eq!(
            requests,
            vec![
                "DELETE /api/lists/1 HTTP/1.1",
                "DELETE /api/folders/4 HTTP/1.1",
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn workspace_mutations_sort_new_folders_and_render_an_unknown_folder_id() {
        let mut app = test_app();
        app.folders = vec![serde_json::from_value(json!({"id": 2, "name": "Zulu"})).unwrap()];
        app.apply_workspace_mutation(WorkspaceMutation::FolderSaved {
            result: Ok(serde_json::from_value(json!({"id": 4, "name": "Alpha"})).unwrap()),
        });
        assert_eq!(
            app.folders
                .iter()
                .map(|folder| folder.id)
                .collect::<Vec<_>>(),
            vec![4, 2]
        );
        assert!(app.folders_loaded);
        assert!(app.editor.is_none());

        app.list_settings = Some(ListSettingsState::for_list(&test_list()));
        app.list_settings.as_mut().unwrap().folder_id = Some(99);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| draw_list_settings(frame, &app))
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(rendered.contains(&tr("label-folder-id")));
        assert!(rendered.contains(&format!("{}: -", tr("label-folder-id"))));
    }

    #[kramli_test_macros::tokio_test]
    async fn list_settings_mouse_and_rendering_cover_each_control() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.open_list_settings();
        let area = Rect::new(0, 0, 120, 40);
        let (outer, inner) = centered_popup(area, 56, 88, 14, 16);
        for row in [2, 4, 5, 6, 7, 10] {
            handle_list_settings_mouse(&mut app, mouse(inner.x, inner.y + row), area);
        }
        handle_list_settings_mouse(&mut app, mouse(inner.x, inner.y), area);
        handle_list_settings_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Moved,
                ..mouse(inner.x, inner.y)
            },
            area,
        );
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|frame| draw_list_settings(frame, &app))
            .unwrap();
        app.open_create_list();
        terminal
            .draw(|frame| draw_list_settings(frame, &app))
            .unwrap();
        app.list_settings = None;
        terminal
            .draw(|frame| draw_list_settings(frame, &app))
            .unwrap();
        handle_list_settings_mouse(&mut app, mouse(0, 0), area);
        assert!(app.list_settings.is_none());
        assert!(outer.width > 0);
        assert_eq!(ViewMode::from_api(Some("board")), ViewMode::Kanban);
        assert_eq!(ViewMode::from_api(Some("calendar")), ViewMode::Calendar);
        assert_eq!(ViewMode::from_api(None), ViewMode::List);
        assert_eq!(ViewMode::Kanban.api_value(), "board");
        assert_eq!(ViewMode::Calendar.api_value(), "calendar");
        assert_eq!(ViewMode::List.api_value(), "list");
        assert_eq!(view_mode_title(ViewMode::Lists), tr("view-list"));
        assert_eq!(view_mode_title(ViewMode::Kanban), tr("view-board"));
        assert_eq!(view_mode_title(ViewMode::Calendar), tr("view-calendar"));
        let _ = sample_item(1, "unused");
    }

    #[kramli_test_macros::tokio_test]
    async fn workspace_mutation_results_update_lists_folders_and_errors() {
        let mut app = test_app();
        let list = test_list();
        app.apply_workspace_mutation(WorkspaceMutation::ListSaved {
            create: true,
            select_view: true,
            archive: Some((true, "until_activity".into())),
            result: Ok((list.clone(), None)),
        });
        app.apply_workspace_mutation(WorkspaceMutation::ListSaved {
            create: false,
            select_view: false,
            archive: None,
            result: Ok((list.clone(), None)),
        });
        let folder: Folder = serde_json::from_value(json!({"id": 4, "name": "Home"})).unwrap();
        app.apply_workspace_mutation(WorkspaceMutation::FolderSaved {
            result: Ok(serde_json::from_value(json!({"id": 4, "name": "Home"})).unwrap()),
        });
        app.apply_workspace_mutation(WorkspaceMutation::FolderSaved { result: Ok(folder) });
        app.lists[0].folder_id = Some(4);
        app.apply_workspace_mutation(WorkspaceMutation::FolderDeleted {
            folder_id: 4,
            result: Ok(Value::Null),
        });
        app.apply_workspace_mutation(WorkspaceMutation::ViewModeSaved {
            list_id: 1,
            result: Ok(list.clone()),
        });
        app.apply_workspace_mutation(WorkspaceMutation::ListDeleted {
            list_id: 1,
            result: Ok(Value::Null),
        });
        for mutation in [
            WorkspaceMutation::ListSaved {
                create: false,
                select_view: false,
                archive: None,
                result: Err("failed".into()),
            },
            WorkspaceMutation::ListDeleted {
                list_id: 1,
                result: Err("failed".into()),
            },
            WorkspaceMutation::FolderSaved {
                result: Err("failed".into()),
            },
            WorkspaceMutation::FolderDeleted {
                folder_id: 4,
                result: Err("failed".into()),
            },
            WorkspaceMutation::ViewModeSaved {
                list_id: 1,
                result: Err("failed".into()),
            },
        ] {
            app.apply_workspace_mutation(mutation);
            assert!(app.status_is_error);
        }
        assert!(app.pending_operations.is_empty());
    }
}
