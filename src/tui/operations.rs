use serde_json::{Map, Value};

use crate::attachments::{upload_item_attachment, AttachmentUpload};
use crate::i18n::{tr, tr_args};
use crate::models::{ItemComment, ListItem, Member};
use crate::note::NoteDocument;

use super::interaction::ConfirmationKind;
use super::list_settings::WorkspaceMutation;
use super::*;

#[derive(Clone, Debug)]
pub(crate) struct PendingOperation {
    pub(crate) editor: Option<EditorState>,
    pub(crate) list_id: Option<i64>,
    pub(crate) before_items: Option<(i64, Vec<ListItem>)>,
    pub(crate) toggle: Option<PendingToggle>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingToggle {
    pub(crate) item_id: i64,
    pub(crate) previous_done: bool,
    pub(crate) generation: u64,
}

#[derive(Debug)]
pub(crate) enum OperationResult {
    WorkspaceMutation(WorkspaceMutation),
    Folders {
        result: Result<Vec<crate::models::Folder>, String>,
    },
    ItemSaved {
        mode: EditorMode,
        result: Result<ListItem, String>,
    },
    ItemToggled {
        item_id: i64,
        result: Result<ListItem, String>,
    },
    ItemDeleted {
        item_id: i64,
        result: Result<Value, String>,
    },
    NoteSaved {
        list_id: i64,
        editor_instance_id: u64,
        operation_id: u64,
        submitted_revision: u64,
        document: NoteDocument,
        result: Result<Value, (String, Option<Value>)>,
    },
    CommentAdded {
        item_id: i64,
        result: Result<ItemComment, String>,
    },
    CommentDeleted {
        item_id: i64,
        comment_id: i64,
        result: Result<Value, String>,
    },
    AttachmentUploaded {
        item_id: i64,
        result: Result<crate::models::Attachment, String>,
    },
    Members {
        list_id: i64,
        result: Result<Vec<Member>, String>,
    },
    Invite {
        result: Result<Value, String>,
    },
    Undo {
        result: Result<Value, String>,
    },
    CalendarScheduleUpdated {
        item_id: i64,
        result: Result<Value, (String, Option<Value>)>,
    },
    FocusSessionUpdated {
        result: Result<Value, String>,
    },
    FocusSessionDeleted {
        session_id: i64,
        result: Result<Value, String>,
    },
}

impl App {
    pub(crate) fn spawn_operation(
        &mut self,
        editor: Option<EditorState>,
        operation: impl std::future::Future<Output = OperationResult> + Send + 'static,
    ) {
        self.saving_editor = editor.is_some() || self.saving_editor;
        self.next_operation_id = self.next_operation_id.wrapping_add(1);
        let operation_id = self.next_operation_id;
        let list_id = editor.as_ref().map_or_else(
            || self.selected_list_id(),
            |editor| {
                editor
                    .item_id
                    .and_then(|id| self.items.iter().find(|item| item.id == id))
                    .and_then(|item| item.list_id)
                    .or_else(|| self.selected_list_id())
            },
        );
        self.pending_operations.insert(
            operation_id,
            PendingOperation {
                editor,
                list_id,
                before_items: None,
                toggle: None,
            },
        );
        self.spawn_load(async move {
            LoadMessage::Operation {
                operation_id,
                result: Box::new(operation.await),
            }
        });
    }

    pub(crate) fn apply_operation_result(&mut self, operation_id: u64, result: OperationResult) {
        let Some(pending) = self.pending_operations.remove(&operation_id) else {
            return;
        };
        let current_toggle = match (&result, pending.toggle) {
            (OperationResult::ItemToggled { item_id, .. }, Some(toggle))
                if self.toggle_generations.get(item_id) == Some(&toggle.generation) =>
            {
                self.toggle_generations.remove(item_id);
                Some(toggle)
            }
            _ => None,
        };
        self.saving_editor = self
            .pending_operations
            .values()
            .any(|pending| pending.editor.is_some());
        self.status_is_error = false;
        self.status_set_at = Instant::now();
        if matches!(
            result,
            OperationResult::ItemSaved { .. }
                | OperationResult::ItemToggled { .. }
                | OperationResult::Undo { .. }
        ) {
            self.live_refresh_after = Some(Instant::now() + Duration::from_millis(1200));
        }
        if operation_result_failed(&result) {
            self.apply_failed_operation(pending, result, current_toggle);
            return;
        }

        self.editor_status = None;

        match result {
            OperationResult::ItemSaved {
                mode,
                result: Ok(updated),
            } => self.apply_item_saved(mode, updated, pending),
            OperationResult::ItemToggled {
                item_id: _,
                result: Ok(updated),
            } => {
                if let Some(toggle) = current_toggle {
                    self.apply_toggle_success(toggle.item_id, updated);
                    self.set_status_text(tr("cli-item-toggled"));
                }
                // Older completions belong to superseded toggles. They must
                // not overwrite the latest optimistic state or move selection.
            }
            OperationResult::ItemDeleted {
                item_id,
                result: Ok(_),
            } => self.apply_item_deleted(item_id, pending.before_items.is_none()),
            OperationResult::NoteSaved {
                list_id,
                editor_instance_id,
                operation_id,
                submitted_revision,
                document,
                result: Ok(updated),
            } => self.apply_note_saved(
                list_id,
                editor_instance_id,
                operation_id,
                submitted_revision,
                document,
                updated,
            ),
            OperationResult::CommentAdded {
                item_id,
                result: Ok(comment),
            } => {
                self.invalidate_comment_requests(item_id);
                let comments = self.comments_cache.entry(item_id).or_default();
                if !comments.iter().any(|current| current.id == comment.id) {
                    comments.push(comment);
                }
                self.invalidate_item_link_previews(item_id);
                if self.editor.as_ref().is_some_and(|editor| {
                    editor.mode == EditorMode::Comment && editor.item_id == Some(item_id)
                }) {
                    self.editor = None;
                }
                self.set_status_text(tr("label-comments"));
                self.reconcile_comment_count(item_id);
                if self.editor.is_none() {
                    self.comment_browser = Some(comments::CommentBrowserState {
                        item_id,
                        selected: self
                            .comments_cache
                            .get(&item_id)
                            .map_or(0, |comments| comments.len().saturating_sub(1)),
                    });
                }
                self.load_link_previews_for_selected_item();
            }
            OperationResult::CommentDeleted {
                item_id,
                comment_id,
                result: Ok(_),
            } => self.apply_comment_deleted(item_id, comment_id),
            OperationResult::AttachmentUploaded {
                item_id,
                result: Ok(attachment),
            } => {
                self.editor = None;
                self.set_status_text(tr_args(
                    "attachment-uploaded",
                    &[("filename", attachment.original_filename.unwrap_or_default())],
                ));
                self.invalidate_item_link_previews(item_id);
                self.reload_items_force_background();
            }
            OperationResult::Members {
                list_id,
                result: Ok(members),
            } => {
                self.members_cache.insert(list_id, members.clone());
                self.set_status_text(members_summary(&members));
            }
            OperationResult::Invite {
                result: Ok(response),
            } => {
                let url = invite_url_from_response(&response).unwrap_or_else(|| "-".to_string());
                self.set_status_text(tr_args("cli-invite-link", &[("url", url)]));
            }
            OperationResult::WorkspaceMutation(mutation) => {
                self.apply_workspace_mutation(mutation);
            }
            OperationResult::Folders {
                result: Ok(folders),
            } => {
                self.folders = folders;
                self.folders_loaded = true;
            }
            OperationResult::Undo { result: Ok(_) } => {
                self.set_status_text(tr("cli-undo-done"));
                self.invalidate_all_link_previews();
                self.reload_items_force_background();
            }
            OperationResult::CalendarScheduleUpdated {
                item_id,
                result: Ok(updated),
            } => self.apply_calendar_schedule_updated(item_id, updated),
            OperationResult::FocusSessionUpdated {
                result: Ok(updated),
            } => {
                let event_id = updated
                    .get("session")
                    .and_then(|session| session.get("id"))
                    .and_then(Value::as_i64)
                    .and_then(|session_id| {
                        self.calendar_view.range.as_ref().and_then(|range| {
                            range
                                .events
                                .iter()
                                .find(|event| event.focus_id == Some(session_id))
                        })
                    })
                    .map(|event| event.id.clone());
                if let Some(updated_event) = updated
                    .get("calendar_event")
                    .or_else(|| updated.get("event"))
                    .and_then(|event| serde_json::from_value(event.clone()).ok())
                {
                    self.update_focus_event(event_id.as_deref(), updated_event);
                } else {
                    self.apply_focus_session_update_to_range(event_id.as_deref(), &updated);
                }
                self.focus_session_editor = None;
                self.set_status_text(tr("time-session-saved"));
                self.refresh_calendar_after_focus_change();
            }
            OperationResult::FocusSessionDeleted {
                session_id,
                result: Ok(_),
            } => {
                self.remove_focus_session(session_id);
                self.set_status_text(tr("time-session-deleted"));
                self.refresh_calendar_after_focus_change();
            }
            _ => {}
        }
    }

    fn apply_failed_operation(
        &mut self,
        pending: PendingOperation,
        result: OperationResult,
        current_toggle: Option<PendingToggle>,
    ) {
        let note_conflict = failed_note_conflict(&result);
        let failed_note = failed_note_identity(&result);
        let focus_session_failed = matches!(
            &result,
            OperationResult::FocusSessionUpdated { .. }
                | OperationResult::FocusSessionDeleted { .. }
        );
        let calendar_result = matches!(&result, OperationResult::CalendarScheduleUpdated { .. });
        let error = operation_result_error(result);
        if calendar_result {
            self.calendar_view.range_cache.clear();
            self.calendar_view.selected_event_id = None;
            self.ensure_calendar_range(true);
        }
        if let Some((list_id, editor_instance_id, operation_id, payload)) = note_conflict {
            self.apply_note_save_conflict(
                list_id,
                editor_instance_id,
                operation_id,
                payload,
                &error,
            );
        }
        if let Some(toggle) = current_toggle {
            self.restore_toggle(toggle);
        }
        if let Some((list_id, before)) = pending.before_items {
            self.items_cache.insert(list_id, before.clone());
            if self.selected_list_id() == Some(list_id) {
                self.items = before;
            }
            self.mark_cache_dirty();
        }
        if let Some((list_id, instance_id, operation_id)) = failed_note {
            if let Some(editor) = self.note_editor.as_mut().filter(|editor| {
                editor.list_id == list_id
                    && editor.instance_id == instance_id
                    && editor.pending_operation_id == Some(operation_id)
            }) {
                editor.saving = false;
                editor.pending_operation_id = None;
                editor.save_again = false;
                editor.status = Some(error.clone());
            }
        }
        if let Some(editor) = pending.editor {
            if self.editor.is_none() {
                self.editor = Some(editor);
            }
            self.editor_status = Some(error);
        } else if focus_session_failed {
            self.editor_status = Some(error);
        } else {
            self.set_error_status(error);
        }
        self.status_is_error = true;
    }

    fn apply_note_save_conflict(
        &mut self,
        list_id: i64,
        editor_instance_id: u64,
        operation_id: u64,
        payload: Value,
        error: &str,
    ) {
        let span = crate::telemetry::TraceSpan::child("note.conflict", "note.conflict");
        span.set_tag("outcome", "conflict");
        span.set_data_i64(
            "note_version",
            payload
                .get("note_version")
                .and_then(Value::as_i64)
                .unwrap_or_default(),
        );
        span.set_status(false);
        span.finish();
        let incoming = payload.get("note_version").and_then(Value::as_i64);
        let cached = self
            .note_detail_cache
            .get(&list_id)
            .and_then(|cached| cached.get("note_version"))
            .and_then(Value::as_i64);
        if incoming.is_some_and(|version| cached.is_none_or(|cached| version >= cached)) {
            self.note_detail_cache.insert(list_id, payload.clone());
        }
        if let Some(editor) = self.note_editor.as_mut().filter(|editor| {
            editor.list_id == list_id
                && editor.instance_id == editor_instance_id
                && editor.pending_operation_id == Some(operation_id)
        }) {
            editor.saving = false;
            editor.pending_operation_id = None;
            match editor.document.rebase_remote(&payload) {
                Ok(outcome) => {
                    editor.apply_merge_outcome(outcome, payload);
                    editor.status = Some(error.to_string());
                }
                Err(parse_error) => editor.status = Some(parse_error),
            }
        }
    }

    fn apply_item_saved(&mut self, mode: EditorMode, updated: ListItem, pending: PendingOperation) {
        self.items.retain(|item| item.id >= 0);
        let updated_id = updated.id;
        let list_id = updated.list_id.or(pending.list_id);
        if self.selected_list_id() == list_id {
            upsert_item(&mut self.items, updated.clone());
            self.set_selected_item_by_id(updated_id);
            if list_id.is_some() {
                self.sync_selected_items_cache();
            }
        } else if let Some(list_id) = list_id {
            self.items_cache
                .entry(list_id)
                .and_modify(|items| upsert_item(items, updated.clone()))
                .or_insert_with(|| vec![updated.clone()]);
        }
        if let Some(list_id) = list_id {
            self.reindex_cached_list(list_id);
        }
        self.mark_cache_dirty();
        if let Some(editor) = pending.editor {
            if self.editor.as_ref().is_some_and(|active| {
                active.item_id == editor.item_id
                    && active.mode == editor.mode
                    && workspace::editor_values(active) == workspace::editor_values(&editor)
            }) {
                self.editor = None;
            }
        }
        self.invalidate_item_link_previews(updated_id);
        self.set_status_text(
            if matches!(mode, EditorMode::Create | EditorMode::QuickAdd) {
                tr_args("cli-item-created", &[("id", updated_id.to_string())])
            } else {
                tr("cli-item-updated")
            },
        );
        self.refresh_selected_image_background();
        self.load_comments_for_selected_item();
        self.load_link_previews_for_selected_item();
    }

    fn apply_item_deleted(&mut self, item_id: i64, reload_if_missing: bool) {
        self.invalidate_item_link_previews(item_id);
        #[cfg(test)]
        if self.simulate_missing_deleted_item {
            self.items.clear();
        }
        if let Some(index) = self.items.iter().position(|item| item.id == item_id) {
            self.items.remove(index);
            self.selected_item = index.min(self.items.len().saturating_sub(1));
            self.sync_selected_items_cache();
        } else if reload_if_missing {
            self.reload_items_force_background();
        }
        self.mark_cache_dirty();
        self.refresh_selected_image_background();
        self.set_status_text(tr("cli-item-deleted"));
        self.load_link_previews_for_selected_item();
    }

    fn apply_note_saved(
        &mut self,
        list_id: i64,
        editor_instance_id: u64,
        operation_id: u64,
        submitted_revision: u64,
        document: NoteDocument,
        updated: Value,
    ) {
        let response_valid = NoteDocument::from_payload(&updated).is_ok();
        let response_version = updated.get("note_version").and_then(Value::as_i64);
        let cached_version = self
            .note_detail_cache
            .get(&list_id)
            .and_then(|cached| cached.get("note_version"))
            .and_then(Value::as_i64);
        let newer_live_snapshot = response_version
            .is_some_and(|version| cached_version.is_some_and(|cached| version < cached));
        if response_valid && !newer_live_snapshot {
            self.note_detail_cache.insert(list_id, updated.clone());
        }
        let mut close_requested = false;
        let mut save_again = false;
        let mut acknowledgement_failed = None;
        if let Some(editor) = self.note_editor.as_mut().filter(|editor| {
            editor.list_id == list_id
                && editor.instance_id == editor_instance_id
                && editor.pending_operation_id == Some(operation_id)
        }) {
            editor.saving = false;
            editor.pending_operation_id = None;
            save_again = editor.save_again;
            editor.save_again = false;
            close_requested = editor.close_after_save && editor.revision == submitted_revision;
            let merge_result = editor
                .document
                .acknowledge_save(&updated, &document)
                .and_then(|outcome| {
                    if !outcome.conflicts.is_empty() || !newer_live_snapshot {
                        return Ok(outcome);
                    }
                    match self.note_detail_cache.get(&list_id) {
                        Some(remote) => editor.document.rebase_remote(remote),
                        None => Ok(outcome),
                    }
                });
            let remote_payload = if newer_live_snapshot {
                self.note_detail_cache
                    .get(&list_id)
                    .cloned()
                    .unwrap_or_else(|| updated.clone())
            } else {
                updated.clone()
            };
            match merge_result {
                Ok(outcome) => {
                    editor.acknowledgement_failed = false;
                    let has_conflicts = !outcome.conflicts.is_empty();
                    close_requested &= !has_conflicts;
                    editor.apply_merge_outcome(outcome, remote_payload);
                    if has_conflicts {
                        close_requested = false;
                    } else if editor.revision != submitted_revision {
                        editor.refresh_from_document();
                    }
                }
                Err(error) => {
                    editor.acknowledgement_failed = true;
                    editor.status = Some(error.clone());
                    acknowledgement_failed = Some(error);
                    close_requested = false;
                }
            }
            if !save_again {
                editor.close_after_save = close_requested;
            }
        }
        if let Some(error) = acknowledgement_failed {
            self.set_error_status(error);
        } else {
            self.set_status_text(tr("tui-note-saved"));
        }
        self.invalidate_link_preview_owner(&note_preview_owner(list_id));
        self.load_link_previews_for_note(list_id);
        if close_requested {
            self.note_editor = None;
        } else if save_again && !self.status_is_error {
            self.save_rich_note_editor();
        }
    }

    pub(crate) fn start_attachment_upload(&mut self, editor: &EditorState) {
        let Some(item_id) = editor.item_id else {
            return;
        };
        let path = editor.text.trim();
        if path.is_empty() {
            self.set_error_status(tr("attachment-path-required"));
            self.editor_status = Some(tr("attachment-path-required"));
            return;
        }
        self.set_status_text(tr("attachment-uploading"));
        let api = self.api.clone();
        let path = PathBuf::from(path);
        self.spawn_operation(Some(editor.clone()), async move {
            let result = upload_item_attachment(
                &api,
                item_id,
                &AttachmentUpload {
                    path,
                    sensitive: false,
                    context: None,
                    alt_text: None,
                },
            )
            .await;
            OperationResult::AttachmentUploaded { item_id, result }
        });
    }

    pub(crate) fn save_note_editor(&mut self, editor: &EditorState) {
        let Some(list_id) = editor.item_id else {
            return;
        };
        let Some(current) = self.note_detail_cache.get(&list_id) else {
            self.set_error_status(tr("tui-note-loading"));
            self.editor_status = Some(tr("tui-note-loading"));
            return;
        };
        let mut document = match NoteDocument::from_payload(current) {
            Ok(document) => document,
            Err(error) => {
                self.editor_status = Some(error);
                return;
            }
        };
        if let Err(error) = document.apply_markdown_edit(&editor.text) {
            self.editor_status = Some(error);
            return;
        }
        self.note_editor = Some(NoteEditorState::new(list_id, document));
        self.save_rich_note_editor();
    }

    pub(crate) fn save_rich_note_editor(&mut self) {
        self.save_rich_note_editor_with_close(false);
    }

    pub(crate) fn save_rich_note_editor_with_close(&mut self, close_after_save: bool) {
        let Some(editor) = self.note_editor.as_mut() else {
            return;
        };
        if editor.saving {
            // Save-and-close upgrades the in-flight request. Another explicit
            // save queues the latest revision after the acknowledgement.
            editor.close_after_save |= close_after_save;
            editor.save_again = true;
            return;
        }
        if !editor.conflicts.is_empty() || editor.acknowledgement_failed {
            return;
        }
        editor.sync_document();
        if editor.status.is_some() {
            return;
        }
        editor.close_after_save |= close_after_save;
        let list_id = editor.list_id;
        let editor_instance_id = editor.instance_id;
        let submitted_revision = editor.revision;
        let document = editor.document.clone();
        let payload = match document.update_payload() {
            Ok(payload) => payload,
            Err(error) => {
                editor.status = Some(error);
                return;
            }
        };
        editor.saving = true;
        let operation_id = self.next_operation_id.wrapping_add(1);
        editor.pending_operation_id = Some(operation_id);
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = api.put_note(&format!("/lists/{list_id}"), &payload).await;
            OperationResult::NoteSaved {
                list_id,
                editor_instance_id,
                operation_id,
                submitted_revision,
                document,
                result,
            }
        });
    }

    pub(crate) fn save_comment_editor(&mut self, editor: &EditorState, text: &str) {
        let Some(item_id) = editor.item_id else {
            return;
        };
        let api = self.api.clone();
        let body = serde_json::json!({"text": text});
        self.spawn_operation(Some(editor.clone()), async move {
            let result = api.post(&format!("/items/{item_id}/comments"), &body).await;
            OperationResult::CommentAdded { item_id, result }
        });
    }

    pub(crate) fn start_toggle_done(&mut self) {
        if !self.task_mutation_allowed() {
            return;
        }
        let Some(item_id) = self.selected_item().map(|item| item.id) else {
            return;
        };
        let Some(list_id) = self.selected_list_id() else {
            return;
        };
        let previous_done = self
            .items
            .iter()
            .find(|item| item.id == item_id)
            .map(|item| item.is_done.unwrap_or(false));
        let Some(previous_done) = previous_done else {
            return;
        };
        let generation = self
            .toggle_generations
            .get(&item_id)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1);
        self.toggle_generations.insert(item_id, generation);
        self.toggle_started_at.insert(item_id, Instant::now());
        if let Some(item) = self.items.iter_mut().find(|item| item.id == item_id) {
            item.is_done = Some(!previous_done);
        }
        self.sync_selected_items_cache();
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = api
                .patch_json(
                    &format!("/items/{item_id}/done"),
                    &Value::Object(Map::new()),
                )
                .await;
            OperationResult::ItemToggled { item_id, result }
        });
        if let Some(pending) = self.pending_operations.get_mut(&self.next_operation_id) {
            pending.toggle = Some(PendingToggle {
                item_id,
                previous_done,
                generation,
            });
            pending.list_id = Some(list_id);
        }
    }

    fn apply_toggle_success(&mut self, item_id: i64, updated: ListItem) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == item_id) {
            item.is_done = updated.is_done;
        }
        if let Some(items) = self
            .items_cache
            .values_mut()
            .find(|items| items.iter().any(|item| item.id == item_id))
        {
            if let Some(item) = items.iter_mut().find(|item| item.id == item_id) {
                item.is_done = updated.is_done;
            }
        }
        if let Some(list_id) = updated.list_id.or(self.selected_list_id()) {
            if let Some(items) = self.items_cache.get(&list_id).cloned() {
                self.update_list_counts(list_id, &items);
            }
        }
        self.toggle_started_at.remove(&item_id);
        self.mark_cache_dirty();
        self.invalidate_item_link_previews(item_id);
        self.load_link_previews_for_selected_item();
    }

    fn restore_toggle(&mut self, toggle: PendingToggle) {
        for items in self
            .items_cache
            .values_mut()
            .chain(std::iter::once(&mut self.items))
        {
            if let Some(item) = items.iter_mut().find(|item| item.id == toggle.item_id) {
                item.is_done = Some(toggle.previous_done);
            }
        }
        if let Some(list_id) = self.selected_list_id() {
            if let Some(items) = self.items_cache.get(&list_id).cloned() {
                self.update_list_counts(list_id, &items);
            }
        }
        self.toggle_started_at.remove(&toggle.item_id);
        self.mark_cache_dirty();
    }

    pub(crate) fn request_delete_item(&mut self) {
        if !self.task_mutation_allowed() {
            return;
        }
        let Some(item) = self.selected_item() else {
            return;
        };
        self.confirmation = Some(ConfirmationKind::DeleteItem {
            item_id: item.id,
            text: item.text.clone(),
        });
    }

    pub(crate) fn delete_confirmed_item(&mut self, item_id: i64) {
        let before_items = self
            .selected_list_id()
            .map(|list_id| (list_id, self.items.clone()));
        self.items.retain(|item| item.id != item_id);
        self.sync_selected_items_cache();
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = api.delete(&format!("/items/{item_id}")).await;
            OperationResult::ItemDeleted { item_id, result }
        });
        if let Some(pending) = self.pending_operations.get_mut(&self.next_operation_id) {
            pending.before_items = before_items;
        }
    }

    pub(crate) fn start_members_summary(&mut self) {
        let Some(list_id) = self.selected_list_id() else {
            return;
        };
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = api.get(&format!("/lists/{list_id}/members")).await;
            OperationResult::Members { list_id, result }
        });
    }

    pub(crate) fn start_invite_link(&mut self) {
        let Some(list_id) = self.selected_list_id() else {
            return;
        };
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = api
                .post(
                    &format!("/lists/{list_id}/invite-link"),
                    &Value::Object(Map::new()),
                )
                .await;
            OperationResult::Invite { result }
        });
    }

    pub(crate) fn start_undo(&mut self) {
        let Some(list_id) = self.selected_list_id() else {
            return;
        };
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = api
                .post(
                    &format!("/lists/{list_id}/undo"),
                    &Value::Object(Map::new()),
                )
                .await;
            OperationResult::Undo { result }
        });
    }
}

fn operation_result_failed(result: &OperationResult) -> bool {
    match result {
        OperationResult::ItemSaved { result, .. } | OperationResult::ItemToggled { result, .. } => {
            result.is_err()
        }
        OperationResult::NoteSaved { result, .. } => result.is_err(),
        OperationResult::ItemDeleted { result, .. }
        | OperationResult::Invite { result, .. }
        | OperationResult::Undo { result, .. } => result.is_err(),
        OperationResult::CalendarScheduleUpdated { result, .. } => result.is_err(),
        OperationResult::FocusSessionUpdated { result }
        | OperationResult::FocusSessionDeleted { result, .. } => result.is_err(),
        OperationResult::CommentAdded { result, .. } => result.is_err(),
        OperationResult::CommentDeleted { result, .. } => result.is_err(),
        OperationResult::AttachmentUploaded { result, .. } => result.is_err(),
        OperationResult::Members { result, .. } => result.is_err(),
        OperationResult::Folders { result } => result.is_err(),
        OperationResult::WorkspaceMutation(mutation) => match mutation {
            WorkspaceMutation::ListSaved { result, .. } => result.is_err(),
            WorkspaceMutation::ListDeleted { result, .. }
            | WorkspaceMutation::ListLeft { result, .. }
            | WorkspaceMutation::FolderDeleted { result, .. } => result.is_err(),
            WorkspaceMutation::ViewModeSaved { result, .. } => result.is_err(),
            WorkspaceMutation::FolderSaved { result } => result.is_err(),
        },
    }
}

fn failed_note_conflict(result: &OperationResult) -> Option<(i64, u64, u64, Value)> {
    let OperationResult::NoteSaved {
        list_id,
        editor_instance_id,
        operation_id,
        result: Err((_, error_payload)),
        ..
    } = result
    else {
        return None;
    };
    error_payload
        .as_ref()
        .and_then(live_sync::note_conflict_payload)
        .map(|payload| (*list_id, *editor_instance_id, *operation_id, payload))
}

fn failed_note_identity(result: &OperationResult) -> Option<(i64, u64, u64)> {
    match result {
        OperationResult::NoteSaved {
            list_id,
            editor_instance_id,
            operation_id,
            result: Err(_),
            ..
        } => Some((*list_id, *editor_instance_id, *operation_id)),
        _ => None,
    }
}

fn operation_result_error(result: OperationResult) -> String {
    match result {
        OperationResult::ItemSaved { result, .. } | OperationResult::ItemToggled { result, .. } => {
            result.unwrap_err()
        }
        OperationResult::ItemDeleted { result, .. }
        | OperationResult::Invite { result, .. }
        | OperationResult::Undo { result, .. } => result.unwrap_err(),
        OperationResult::CalendarScheduleUpdated { result, .. } => result.unwrap_err().0,
        OperationResult::FocusSessionUpdated { result }
        | OperationResult::FocusSessionDeleted { result, .. } => result.unwrap_err(),
        OperationResult::NoteSaved { result, .. } => result.unwrap_err().0,
        OperationResult::CommentAdded { result, .. } => result.unwrap_err(),
        OperationResult::CommentDeleted { result, .. } => result.unwrap_err(),
        OperationResult::AttachmentUploaded { result, .. } => result.unwrap_err(),
        OperationResult::Members { result, .. } => result.unwrap_err(),
        OperationResult::Folders { result } => result.unwrap_err(),
        OperationResult::WorkspaceMutation(mutation) => workspace_mutation_error(mutation),
    }
}

fn workspace_mutation_error(mutation: WorkspaceMutation) -> String {
    match mutation {
        WorkspaceMutation::ListSaved { result, .. } => result.unwrap_err(),
        WorkspaceMutation::ListDeleted { result, .. }
        | WorkspaceMutation::ListLeft { result, .. }
        | WorkspaceMutation::FolderDeleted { result, .. } => result.unwrap_err(),
        WorkspaceMutation::ViewModeSaved { result, .. } => result.unwrap_err(),
        WorkspaceMutation::FolderSaved { result } => result.unwrap_err(),
    }
}

fn upsert_item(items: &mut Vec<ListItem>, item: ListItem) {
    if let Some(index) = items.iter().position(|candidate| candidate.id == item.id) {
        items[index] = item;
    } else {
        items.push(item);
    }
}

fn members_summary(members: &[Member]) -> String {
    if members.is_empty() {
        return tr("output-no-members");
    }
    let preview = members
        .iter()
        .take(3)
        .map(|member| {
            member
                .display_name
                .as_deref()
                .or(member.email.as_deref())
                .unwrap_or("?")
                .to_string()
        })
        .collect::<Vec<_>>()
        .join(", ");
    if members.len() > 3 {
        format!(
            "{}: {} · {} +{}",
            tr("member-type-member"),
            members.len(),
            preview,
            members.len() - 3
        )
    } else {
        format!(
            "{}: {} · {}",
            tr("member-type-member"),
            members.len(),
            preview
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::tests::{sample_item, test_app, test_list};
    use serde_json::json;

    fn pending(app: &mut App, editor: Option<EditorState>) -> u64 {
        app.next_operation_id += 1;
        let id = app.next_operation_id;
        app.pending_operations.insert(
            id,
            PendingOperation {
                editor,
                list_id: Some(1),
                before_items: None,
                toggle: None,
            },
        );
        id
    }

    fn note_document() -> NoteDocument {
        NoteDocument::from_payload(&serde_json::json!({
            "id": 1,
            "list_type": "note",
            "note_version": 1,
            "note_delta": "[{\"insert\":\"Base\\n\"}]"
        }))
        .expect("note document")
    }

    #[kramli_test_macros::tokio_test]
    async fn completed_operations_update_items_comments_folders_and_status() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "before")];
        let id = pending(
            &mut app,
            Some(EditorState::blank(EditorMode::QuickAdd, None)),
        );
        app.editor.clone_from(&app.pending_operations[&id].editor);
        let updated = sample_item(1, "after");
        app.apply_operation_result(
            id,
            OperationResult::ItemSaved {
                mode: EditorMode::QuickAdd,
                result: Ok(updated),
            },
        );
        assert_eq!(app.items[0].text, "after");
        assert!(app.editor.is_none());
        app.selected_list = 2;
        app.apply_item_saved(
            EditorMode::Edit,
            sample_item(2, "other"),
            PendingOperation {
                editor: None,
                list_id: Some(1),
                before_items: None,
                toggle: None,
            },
        );
        assert!(app.items_cache[&1].iter().any(|item| item.text == "other"));
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::ItemToggled {
                item_id: 1,
                result: Ok(sample_item(1, "done")),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::ItemDeleted {
                item_id: 1,
                result: Ok(Value::Null),
            },
        );
        app.apply_item_deleted(999, true);
        let id = pending(
            &mut app,
            Some(EditorState::blank(EditorMode::Comment, Some(1))),
        );
        app.editor.clone_from(&app.pending_operations[&id].editor);
        let comment: ItemComment =
            serde_json::from_value(serde_json::json!({"id": 3, "text": "Looks good"})).unwrap();
        app.apply_operation_result(
            id,
            OperationResult::CommentAdded {
                item_id: 1,
                result: Ok(comment),
            },
        );
        assert!(app.editor.is_none());
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::AttachmentUploaded {
                item_id: 1,
                result: Ok(serde_json::from_value(
                    serde_json::json!({"id": 8, "original_filename": "image.png"}),
                )
                .unwrap()),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::Folders {
                result: Ok(Vec::new()),
            },
        );
        assert!(app.folders_loaded);
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::Invite {
                result: Ok(serde_json::json!({"url": "https://kram.li/i/example"})),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::Undo {
                result: Ok(Value::Null),
            },
        );
        app.apply_operation_result(
            999,
            OperationResult::Undo {
                result: Ok(Value::Null),
            },
        );
        assert!(app.pending_operations.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn item_toggle_updates_selected_items_and_their_cache() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "done");
        item.is_done = Some(true);
        app.items = vec![item];
        app.items_cache.insert(1, app.items.clone());
        app.toggle_generations.insert(1, 1);
        let id = pending(&mut app, None);
        app.pending_operations.get_mut(&id).unwrap().toggle = Some(PendingToggle {
            item_id: 1,
            previous_done: false,
            generation: 1,
        });
        app.apply_operation_result(
            id,
            OperationResult::ItemToggled {
                item_id: 1,
                result: Ok(sample_item(1, "done")),
            },
        );
        assert_eq!(app.items[0].text, "done");
        assert_eq!(app.items_cache[&1][0].text, "done");
        assert!(app.live_refresh_after.is_some());
        assert!(app.cache_dirty);
        assert_eq!(app.selected_item().map(|item| item.id), Some(1));
    }

    #[kramli_test_macros::tokio_test]
    async fn rapid_toggle_completions_preserve_selection_and_latest_done_state() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "first"), sample_item(2, "second")];
        app.items_cache.insert(1, app.items.clone());
        app.toggle_generations.insert(1, 1);
        app.toggle_generations.insert(2, 1);
        let first = pending(&mut app, None);
        app.pending_operations.get_mut(&first).unwrap().before_items = None;
        app.pending_operations.get_mut(&first).unwrap().toggle = Some(PendingToggle {
            item_id: 1,
            previous_done: false,
            generation: 1,
        });
        let second = pending(&mut app, None);
        app.pending_operations
            .get_mut(&second)
            .unwrap()
            .before_items = None;
        app.pending_operations.get_mut(&second).unwrap().toggle = Some(PendingToggle {
            item_id: 2,
            previous_done: false,
            generation: 1,
        });
        app.selected_item = 1;

        let mut updated_second = sample_item(2, "server second");
        updated_second.is_done = Some(true);
        app.apply_operation_result(
            second,
            OperationResult::ItemToggled {
                item_id: 2,
                result: Ok(updated_second),
            },
        );
        assert_eq!(app.selected_item, 1);
        let mut updated_first = sample_item(1, "server first");
        updated_first.is_done = Some(true);
        app.apply_operation_result(
            first,
            OperationResult::ItemToggled {
                item_id: 1,
                result: Ok(updated_first),
            },
        );
        assert_eq!(app.selected_item, 1);
        assert_eq!(app.selected_item().map(|item| item.id), Some(2));
        assert_eq!(
            app.items[0].text, "first",
            "unrelated fields stay optimistic"
        );
        assert_eq!(app.items[0].is_done, Some(true));
        assert_eq!(app.items[1].text, "second");
        assert!(app.toggle_generations.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn superseded_toggle_response_cannot_overwrite_or_move_newer_selection() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "first"), sample_item(2, "second")];
        app.items_cache.insert(1, app.items.clone());
        app.toggle_generations.insert(1, 2);
        let first = pending(&mut app, None);
        app.pending_operations.get_mut(&first).unwrap().before_items = None;
        app.pending_operations.get_mut(&first).unwrap().toggle = Some(PendingToggle {
            item_id: 1,
            previous_done: false,
            generation: 1,
        });
        let second = pending(&mut app, None);
        app.pending_operations
            .get_mut(&second)
            .unwrap()
            .before_items = None;
        app.pending_operations.get_mut(&second).unwrap().toggle = Some(PendingToggle {
            item_id: 1,
            previous_done: false,
            generation: 2,
        });
        app.items[0].is_done = Some(false);
        app.items_cache.get_mut(&1).unwrap()[0].is_done = Some(false);
        app.selected_item = 1;
        let mut stale = sample_item(1, "stale");
        stale.is_done = Some(true);
        app.apply_operation_result(
            first,
            OperationResult::ItemToggled {
                item_id: 1,
                result: Ok(stale),
            },
        );
        assert_eq!(app.items[0].is_done, Some(false));
        assert_eq!(app.selected_item, 1);
        assert_eq!(app.toggle_generations.get(&1), Some(&2));
        app.apply_operation_result(
            second,
            OperationResult::ItemToggled {
                item_id: 1,
                result: Err("offline".into()),
            },
        );
        assert_eq!(app.items[0].is_done, Some(false));
        assert_eq!(app.items_cache[&1][0].is_done, Some(false));
        assert_eq!(app.selected_item, 1);
        assert!(app.toggle_generations.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn failed_toggle_restores_only_that_item_not_later_changes() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "first"), sample_item(2, "second")];
        app.items_cache.insert(1, app.items.clone());
        app.toggle_generations.insert(1, 1);
        let id = pending(&mut app, None);
        app.pending_operations.get_mut(&id).unwrap().before_items = None;
        app.pending_operations.get_mut(&id).unwrap().toggle = Some(PendingToggle {
            item_id: 1,
            previous_done: false,
            generation: 1,
        });
        app.items[0].is_done = Some(true);
        app.items[1].is_done = Some(true);
        app.items_cache
            .get_mut(&1)
            .unwrap()
            .iter_mut()
            .for_each(|item| item.is_done = Some(true));
        app.selected_item = 1;
        app.apply_operation_result(
            id,
            OperationResult::ItemToggled {
                item_id: 1,
                result: Err("offline".into()),
            },
        );
        assert_eq!(app.items[0].is_done, Some(false));
        assert_eq!(app.items[1].is_done, Some(true));
        assert_eq!(app.selected_item, 1);
        assert_eq!(app.lists[0].done_count, Some(1));
    }

    #[kramli_test_macros::test]
    fn operation_errors_restore_pending_state_and_prior_items() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        let id = pending(&mut app, Some(EditorState::blank(EditorMode::Create, None)));
        app.pending_operations.get_mut(&id).unwrap().before_items =
            Some((1, vec![sample_item(1, "before")]));
        app.apply_operation_result(
            id,
            OperationResult::ItemSaved {
                mode: EditorMode::Create,
                result: Err("failed".into()),
            },
        );
        assert!(app.editor.is_some());
        assert!(app.status_is_error);
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::ItemToggled {
                item_id: 1,
                result: Err("failed".into()),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::ItemDeleted {
                item_id: 1,
                result: Err("failed".into()),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::CommentAdded {
                item_id: 1,
                result: Err("failed".into()),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::AttachmentUploaded {
                item_id: 1,
                result: Err("failed".into()),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::Members {
                list_id: 1,
                result: Err("failed".into()),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::Invite {
                result: Err("failed".into()),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::Undo {
                result: Err("failed".into()),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::Folders {
                result: Err("failed".into()),
            },
        );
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
                folder_id: 1,
                result: Err("failed".into()),
            },
            WorkspaceMutation::ViewModeSaved {
                list_id: 1,
                result: Err("failed".into()),
            },
        ] {
            let id = pending(&mut app, None);
            app.apply_operation_result(id, OperationResult::WorkspaceMutation(mutation));
        }
        assert_eq!(app.items[0].text, "before");
    }

    #[kramli_test_macros::tokio_test]
    async fn note_save_conflicts_and_failures_keep_the_matching_editor_open() {
        let mut app = test_app();
        let document = note_document();
        app.note_editor = Some(NoteEditorState::new(1, document.clone()));
        let instance_id = app.note_editor.as_ref().unwrap().instance_id;
        app.note_editor.as_mut().unwrap().saving = true;
        app.note_editor.as_mut().unwrap().pending_operation_id = Some(2);
        app.note_editor.as_mut().unwrap().save_again = true;
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 1,
                submitted_revision: 0,
                document: document.clone(),
                result: Err((
                    "stale conflict".into(),
                    Some(serde_json::json!({
                        "code": "note_conflict",
                        "server_version": 2,
                        "server_delta": "[{\"insert\":\"Remote\\n\"}]"
                    })),
                )),
            },
        );
        assert!(app.note_editor.as_ref().unwrap().saving);
        assert_eq!(
            app.note_editor.as_ref().unwrap().pending_operation_id,
            Some(2)
        );
        assert!(app.note_editor.as_ref().unwrap().save_again);
        assert_eq!(app.note_editor.as_ref().unwrap().text(), "Base\n");
        assert_eq!(app.note_detail_cache[&1]["note_version"], 2);
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 2,
                submitted_revision: 0,
                document: document.clone(),
                result: Err((
                    "conflict".into(),
                    Some(serde_json::json!({
                        "code": "note_conflict",
                        "server_version": 3,
                        "server_delta": "[{\"insert\":\"Remote\\n\"}]"
                    })),
                )),
            },
        );
        assert!(app.note_editor.is_some());
        assert!(app.status_is_error);
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 2,
                submitted_revision: 0,
                document: document.clone(),
                result: Err((
                    "conflict".into(),
                    Some(serde_json::json!({
                        "note_version": 3,
                        "note_delta": "not valid delta"
                    })),
                )),
            },
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 2,
                submitted_revision: 0,
                document,
                result: Err(("network".into(), None)),
            },
        );
        assert_eq!(
            app.note_editor.as_ref().map(|editor| editor.saving),
            Some(false)
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn conflict_rebase_and_save_validation_preserve_pending_editor_state() {
        let (mut app, requests) =
            crate::tui::tests::app_with_json_responses(vec![serde_json::json!({
                "id": 1, "list_type": "note", "note_version": 4,
                "note_delta": "[{\"insert\":\"Remote\\n\"}]"
            })])
            .await;
        let document = note_document();
        app.note_editor = Some(NoteEditorState::new(1, document.clone()));
        let instance_id = app.note_editor.as_ref().unwrap().instance_id;
        let payload = serde_json::json!({
            "id": 1,
            "list_type": "note",
            "note_version": 3,
            "note_delta": "[{\"insert\":\"Remote\\n\"}]"
        });
        app.note_detail_cache.insert(1, payload.clone());
        app.apply_note_save_conflict(1, instance_id, 1, payload.clone(), "conflict");
        assert_eq!(app.note_detail_cache[&1]["note_version"], 3);
        assert!(app
            .note_editor
            .as_ref()
            .is_some_and(|editor| !editor.saving));
        app.apply_note_save_conflict(1, instance_id, 1, payload, "still conflict");
        app.apply_operation_result(
            999,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 2,
                submitted_revision: 0,
                document: document.clone(),
                result: Ok(serde_json::json!({
                    "id": 1,
                    "list_type": "note",
                    "note_version": 3,
                    "note_delta": "[{\"insert\":\"Remote\\n\"}]"
                })),
            },
        );
        app.simulate_missing_deleted_item = true;
        app.items = vec![sample_item(1, "before")];
        app.apply_item_deleted(1, false);
        assert!(app.items.is_empty());
        app.note_editor = Some(NoteEditorState::new(1, document));
        app.note_detail_cache.insert(
            1,
            serde_json::json!({
                "id": 1,
                "list_type": "note",
                "note_version": 3,
                "note_delta": "[{\"insert\":\"Remote\\n\"}]"
            }),
        );
        app.save_note_editor(&EditorState::blank(EditorMode::Note, Some(1)));
        while let Some(id) = app.pending_operations.keys().next().copied() {
            app.settle_operation(id).await.unwrap();
        }
        app.save_rich_note_editor_with_close(true);
        app.note_editor.as_mut().unwrap().status = Some("invalid".into());
        app.save_rich_note_editor();
        app.note_editor.as_mut().unwrap().acknowledgement_failed = true;
        app.save_rich_note_editor();
        app.note_editor.as_mut().unwrap().acknowledgement_failed = false;
        app.note_editor.as_mut().unwrap().status = None;
        app.note_editor.as_mut().unwrap().conflicts = vec![crate::note::ConflictHunk {
            start_line: 0,
            end_line: 1,
            base: String::new(),
            local: String::new(),
            server: String::new(),
        }];
        app.save_rich_note_editor();
        app.start_toggle_done();
        app.request_delete_item();
        let requests = requests.await.expect("note save request should complete");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("PUT /api/lists/1"));
    }

    #[kramli_test_macros::tokio_test]
    async fn note_save_reconciliation_handles_stale_versions_and_pending_revisions() {
        let mut app = test_app();
        let document = note_document();
        let mut editor = NoteEditorState::new(1, document.clone());
        let instance_id = editor.instance_id;
        editor.pending_operation_id = Some(7);
        editor.saving = true;
        editor.revision = 4;
        app.note_editor = Some(editor);
        app.note_detail_cache.insert(
            1,
            serde_json::json!({
                "id": 1, "list_type": "note", "note_version": 5,
                "note_delta": "[{\"insert\":\"Newer\\n\"}]"
            }),
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 7,
                submitted_revision: 2,
                document: document.clone(),
                result: Ok(serde_json::json!({
                    "id": 1, "list_type": "note", "note_version": 4,
                    "note_delta": "[{\"insert\":\"Older\\n\"}]"
                })),
            },
        );
        assert!(app.note_editor.is_some());
        assert_eq!(app.note_detail_cache[&1]["note_version"], 5);
        assert!(!app.note_editor.as_ref().unwrap().saving);
        assert!(app
            .note_editor
            .as_ref()
            .unwrap()
            .pending_operation_id
            .is_none());

        let mut app = test_app();
        let mut editor = NoteEditorState::new(1, document.clone());
        let instance_id = editor.instance_id;
        editor.pending_operation_id = Some(9);
        editor.saving = true;
        editor.save_again = true;
        app.note_editor = Some(editor);
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 9,
                submitted_revision: 0,
                document: document.clone(),
                result: Err(("save failed".into(), None)),
            },
        );
        assert!(app.note_editor.as_ref().unwrap().status.is_some());
        assert!(!app.note_editor.as_ref().unwrap().save_again);
        assert!(app.status_is_error);

        let mut app = test_app();
        app.note_detail_cache.clear();
        let mut editor = NoteEditorState::new(1, document.clone());
        let instance_id = editor.instance_id;
        editor.pending_operation_id = Some(7);
        editor.saving = true;
        editor.close_after_save = true;
        editor.revision = 2;
        app.note_editor = Some(editor);
        app.note_editor
            .as_mut()
            .unwrap()
            .document
            .apply_markdown_edit("Local")
            .unwrap();
        app.note_detail_cache.insert(
            1,
            serde_json::json!({
                "id": 1, "list_type": "note", "note_version": 5,
                "note_delta": "[{\"insert\":\"Newer\\n\"}]"
            }),
        );
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 7,
                submitted_revision: 2,
                document,
                result: Ok(serde_json::json!({
                    "id": 1, "list_type": "note", "note_version": 4,
                    "note_delta": "[{\"insert\":\"Older\\n\"}]"
                })),
            },
        );
        assert!(
            app.note_editor.is_some(),
            "a locally edited conflict must not close the editor"
        );
        assert!(app.note_detail_cache.contains_key(&1));

        let mut app = test_app();
        let editor = EditorState::blank(EditorMode::Note, Some(1));
        app.save_note_editor(&editor);
        assert_eq!(
            app.editor_status.as_deref(),
            Some(tr("tui-note-loading").as_str())
        );
        app.note_detail_cache.insert(
            1,
            serde_json::json!({"id": 1, "list_type": "note", "note_delta": "invalid"}),
        );
        app.save_note_editor(&editor);
        assert!(app.editor_status.is_some());
        app.note_detail_cache.insert(
            1,
            serde_json::json!({
                "id": 1, "list_type": "note", "note_version": 1,
                "note_delta": "[{\"insert\":{\"future\":\"opaque\"}}]"
            }),
        );
        app.save_note_editor(&editor);
        assert!(app.editor_status.is_some());
    }

    #[kramli_test_macros::tokio_test]
    async fn note_acknowledgement_closes_only_after_a_clean_save() {
        let mut app = test_app();
        let document = note_document();
        let mut editor = NoteEditorState::new(1, document.clone());
        let instance_id = editor.instance_id;
        editor.close_after_save = true;
        editor.saving = true;
        editor.pending_operation_id = Some(1);
        app.note_editor = Some(editor);
        let id = pending(&mut app, None);
        let updated = serde_json::json!({"id": 1, "list_type": "note", "note_version": 2, "note_delta": document.to_delta_json().unwrap()});
        app.apply_operation_result(
            id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 1,
                submitted_revision: app.note_editor.as_ref().map_or(0, |editor| editor.revision),
                document: document.clone(),
                result: Ok(updated),
            },
        );
        assert!(app.note_editor.is_none());
        app.note_editor = Some(NoteEditorState::new(1, document.clone()));
        let instance_id = app.note_editor.as_ref().unwrap().instance_id;
        app.note_editor.as_mut().unwrap().saving = true;
        app.note_editor.as_mut().unwrap().pending_operation_id = Some(2);
        let id = pending(&mut app, None);
        app.apply_operation_result(
            id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 2,
                submitted_revision: 0,
                document,
                result: Ok(serde_json::json!({"note_version": 2, "note_delta": "invalid"})),
            },
        );
        assert!(app.status_is_error);
    }

    #[kramli_test_macros::test]
    fn saved_items_and_deletions_reconcile_the_selected_list_cache() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.selected_list = 2;
        app.items_cache.remove(&1);
        app.apply_item_saved(
            EditorMode::Create,
            sample_item(2, "saved elsewhere"),
            PendingOperation {
                editor: None,
                list_id: Some(1),
                before_items: None,
                toggle: None,
            },
        );
        assert_eq!(app.items_cache[&1][0].text, "saved elsewhere");

        app.items = vec![sample_item(1, "delete")];
        app.selected_list = 0;
        app.apply_item_deleted(1, false);
        assert!(app.items.is_empty());
        assert!(app.items_cache[&1].is_empty());

        let mut app = test_app();
        app.block_task_mutations = true;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "unchanged")];
        app.start_toggle_done();
        app.request_delete_item();
        assert!(app.pending_operations.is_empty());
        assert!(app.confirmation.is_none());
        assert!(!app.items[0].is_done.unwrap_or(false));
    }

    #[kramli_test_macros::test]
    fn malformed_conflict_payload_preserves_local_edits_and_clears_pending_save() {
        let mut app = test_app();
        let document = note_document();
        let mut editor = NoteEditorState::new(1, document);
        editor.pending_operation_id = Some(2);
        editor.saving = true;
        let instance_id = editor.instance_id;
        app.note_editor = Some(editor);
        app.note_editor
            .as_mut()
            .unwrap()
            .handle_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::empty()));
        let local_delta = app
            .note_editor
            .as_ref()
            .unwrap()
            .document
            .to_delta_json()
            .unwrap();

        app.apply_note_save_conflict(
            1,
            instance_id,
            2,
            json!({"note_version": 3, "note_delta": "not valid delta"}),
            "conflict",
        );
        let editor = app.note_editor.as_ref().unwrap();
        assert!(!editor.saving);
        assert_eq!(editor.pending_operation_id, None);
        assert_eq!(editor.document.to_delta_json().unwrap(), local_delta);
        assert_eq!(
            editor.status.as_deref(),
            Some(tr("cli-note-metadata-required").as_str())
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn save_guards_do_not_start_invalid_or_blocked_note_operations() {
        let mut app = test_app();
        app.save_rich_note_editor();
        app.save_note_editor(&EditorState::blank(EditorMode::Note, None));
        app.save_comment_editor(&EditorState::blank(EditorMode::Comment, None), "unused");
        assert!(app.pending_operations.is_empty());

        app.note_editor = Some(NoteEditorState::new(1, note_document()));
        app.note_editor.as_mut().unwrap().saving = true;
        app.save_rich_note_editor_with_close(true);
        assert!(app.note_editor.as_ref().unwrap().save_again);
        assert!(app.note_editor.as_ref().unwrap().close_after_save);
        assert!(app.pending_operations.is_empty());
        app.note_editor.as_mut().unwrap().saving = false;
        app.note_editor.as_mut().unwrap().acknowledgement_failed = true;
        app.save_rich_note_editor();
        app.note_editor.as_mut().unwrap().acknowledgement_failed = false;
        app.note_editor.as_mut().unwrap().conflicts = vec![crate::note::ConflictHunk {
            start_line: 0,
            end_line: 1,
            base: String::default(),
            local: String::default(),
            server: String::default(),
        }];
        app.save_rich_note_editor();
        assert!(app.pending_operations.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn clean_acknowledgement_queues_the_latest_revision_without_closing() {
        // A queued save keeps its own operation identity until the clean close.
        let (mut app, requests) = crate::tui::tests::app_with_json_responses(vec![
            json!({"id": 1, "list_type": "note", "note_version": 2, "note_delta": "[{\"insert\":\"Base\\n\"}]"}),
            json!({"id": 1, "list_type": "note", "note_version": 3, "note_delta": "[{\"insert\":\"Base!\\n\"}]"}),
        ])
        .await;
        app.note_editor = Some(NoteEditorState::new(1, note_document()));
        app.save_rich_note_editor_with_close(true);
        app.note_editor.as_mut().unwrap().saving = false;
        app.note_editor
            .as_mut()
            .unwrap()
            .handle_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::empty()));
        app.save_rich_note_editor();
        app.note_editor.as_mut().unwrap().save_again = true;
        app.save_rich_note_editor_with_close(true);
        let first_id = pending(&mut app, None);
        let instance_id = app.note_editor.as_ref().unwrap().instance_id;
        app.apply_operation_result(
            first_id,
            OperationResult::NoteSaved {
                list_id: 1,
                editor_instance_id: instance_id,
                operation_id: 1,
                submitted_revision: 0,
                document: note_document(),
                result: Ok(json!({"id": 1, "list_type": "note", "note_version": 2, "note_delta": "[{\"insert\":\"Base\\n\"}]"})),
            },
        );
        assert!(app.note_editor.as_ref().is_some_and(|editor| editor.saving));
        assert!(app.pending_operations.contains_key(&2));
        assert!(app.note_editor.as_ref().unwrap().close_after_save);
        app.settle_operation(2).await.unwrap();
        assert!(app.note_editor.is_none());
        assert!(requests.await.unwrap().len() >= 2);
    }

    #[kramli_test_macros::tokio_test]
    async fn operation_starters_cover_validation_and_member_summary() {
        let (mut app, requests) = crate::tui::tests::app_with_json_responses(vec![
            json!({"id": 1, "list_id": 1, "text": "task", "is_done": true}),
            json!([{"user_id": 1, "display_name": "Member 1"}]),
            json!({"url": "https://kram.li/i/example"}),
            json!({"ok": true}),
        ])
        .await;
        app.start_attachment_upload(&EditorState::blank(EditorMode::Attachment, None));
        let mut editor = EditorState::blank(EditorMode::Attachment, Some(1));
        app.start_attachment_upload(&editor);
        editor.text = " ".into();
        app.start_attachment_upload(&editor);
        assert!(app.editor_status.is_some());
        app.start_toggle_done();
        app.request_delete_item();
        app.start_members_summary();
        app.start_invite_link();
        app.start_undo();
        assert!(app.pending_operations.is_empty());
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "task")];
        app.start_toggle_done();
        app.request_delete_item();
        assert!(app.confirmation.is_some());
        app.start_members_summary();
        app.start_invite_link();
        app.start_undo();
        while let Some(id) = app.pending_operations.keys().next().copied() {
            app.settle_operation(id).await.unwrap();
        }
        assert_eq!(members_summary(&[]), tr("output-no-members"));
        let members: Vec<Member> = (1..=4)
            .map(|id| {
                serde_json::from_value(
                    serde_json::json!({"user_id": id, "display_name": format!("Member {id}")}),
                )
                .unwrap()
            })
            .collect();
        assert!(members_summary(&members).contains("+1"));
        assert!(members_summary(&members[..2]).contains("Member 1"));
        let requests = requests.await.expect("operation requests should complete");
        assert!(requests
            .iter()
            .any(|request| request.starts_with("PATCH /api/items/1/done")));
        assert!(requests
            .iter()
            .any(|request| request.starts_with("GET /api/lists/1/members")));
        assert!(requests
            .iter()
            .any(|request| request.starts_with("POST /api/lists/1/invite-link")));
        assert!(requests
            .iter()
            .any(|request| request.starts_with("POST /api/lists/1/undo")));
    }
}
