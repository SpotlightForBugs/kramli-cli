use serde_json::{Map, Value};

use crate::attachments::{upload_item_attachment, AttachmentUpload};
use crate::i18n::{tr, tr_args};
use crate::models::{ItemComment, ListItem, Member};
use crate::note::NoteDocument;

use super::interaction::ConfirmationKind;
use super::*;

#[derive(Clone, Debug)]
pub(crate) struct PendingOperation {
    pub(crate) editor: Option<EditorState>,
    pub(crate) list_id: Option<i64>,
    pub(crate) before_items: Option<(i64, Vec<ListItem>)>,
}

#[derive(Debug)]
pub(crate) enum OperationResult {
    WorkspaceMutation(super::list_settings::WorkspaceMutation),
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
        submitted_revision: u64,
        document: NoteDocument,
        result: Result<Value, (String, Option<Value>)>,
    },
    CommentAdded {
        item_id: i64,
        result: Result<ItemComment, String>,
    },
    AttachmentUploaded {
        item_id: i64,
        result: Result<crate::models::Attachment, String>,
    },
    Members {
        result: Result<Vec<Member>, String>,
    },
    Invite {
        result: Result<Value, String>,
    },
    Undo {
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
        let failed = match &result {
            OperationResult::ItemSaved { result, .. }
            | OperationResult::ItemToggled { result, .. } => result.is_err(),
            OperationResult::NoteSaved { result, .. } => result.is_err(),
            OperationResult::ItemDeleted { result, .. }
            | OperationResult::Invite { result, .. }
            | OperationResult::Undo { result, .. } => result.is_err(),
            OperationResult::CommentAdded { result, .. } => result.is_err(),
            OperationResult::AttachmentUploaded { result, .. } => result.is_err(),
            OperationResult::Members { result } => result.is_err(),
            OperationResult::Folders { result } => result.is_err(),
            OperationResult::WorkspaceMutation(mutation) => match mutation {
                super::list_settings::WorkspaceMutation::ListSaved { result, .. } => {
                    result.is_err()
                }
                super::list_settings::WorkspaceMutation::ListDeleted { result, .. }
                | super::list_settings::WorkspaceMutation::FolderDeleted { result, .. } => {
                    result.is_err()
                }
                super::list_settings::WorkspaceMutation::ViewModeSaved { result, .. } => {
                    result.is_err()
                }
                super::list_settings::WorkspaceMutation::FolderSaved { result } => result.is_err(),
            },
        };

        if failed {
            let note_conflict = match &result {
                OperationResult::NoteSaved {
                    list_id,
                    editor_instance_id,
                    result: Err((_, error_payload)),
                    ..
                } => error_payload
                    .as_ref()
                    .and_then(live_sync::note_conflict_payload)
                    .map(|payload| (*list_id, *editor_instance_id, payload)),
                _ => None,
            };
            let failed_note = match &result {
                OperationResult::NoteSaved {
                    list_id,
                    editor_instance_id,
                    result: Err(_),
                    ..
                } => Some((*list_id, *editor_instance_id)),
                _ => None,
            };
            let error = match result {
                OperationResult::ItemSaved { result, .. }
                | OperationResult::ItemToggled { result, .. } => result.unwrap_err(),
                OperationResult::ItemDeleted { result, .. }
                | OperationResult::Invite { result, .. }
                | OperationResult::Undo { result, .. } => result.unwrap_err(),
                OperationResult::NoteSaved { result, .. } => result.unwrap_err().0,
                OperationResult::CommentAdded { result, .. } => result.unwrap_err(),
                OperationResult::AttachmentUploaded { result, .. } => result.unwrap_err(),
                OperationResult::Members { result } => result.unwrap_err(),
                OperationResult::Folders { result } => result.unwrap_err(),
                OperationResult::WorkspaceMutation(mutation) => match mutation {
                    super::list_settings::WorkspaceMutation::ListSaved { result, .. } => {
                        result.unwrap_err()
                    }
                    super::list_settings::WorkspaceMutation::ListDeleted { result, .. }
                    | super::list_settings::WorkspaceMutation::FolderDeleted { result, .. } => {
                        result.unwrap_err()
                    }
                    super::list_settings::WorkspaceMutation::ViewModeSaved { result, .. } => {
                        result.unwrap_err()
                    }
                    super::list_settings::WorkspaceMutation::FolderSaved { result } => {
                        result.unwrap_err()
                    }
                },
            };
            if let Some((list_id, editor_instance_id, payload)) = note_conflict {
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
                    editor.list_id == list_id && editor.instance_id == editor_instance_id
                }) {
                    editor.saving = false;
                    match editor.document.rebase_remote(&payload) {
                        Ok(outcome) => {
                            editor.apply_merge_outcome(outcome, payload);
                            editor.status = Some(error.clone());
                        }
                        Err(parse_error) => editor.status = Some(parse_error),
                    }
                }
            }
            if let Some((list_id, before)) = pending.before_items {
                self.items_cache.insert(list_id, before.clone());
                if self.selected_list_id() == Some(list_id) {
                    self.items = before;
                }
                self.mark_cache_dirty();
            }
            let failed_note_instance = failed_note;
            if let Some((list_id, instance_id)) = failed_note_instance {
                if let Some(editor) = self
                    .note_editor
                    .as_mut()
                    .filter(|editor| editor.list_id == list_id && editor.instance_id == instance_id)
                {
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
            } else {
                self.set_error_status(error);
            }
            self.status_is_error = true;
            return;
        }

        self.editor_status = None;

        match result {
            OperationResult::ItemSaved {
                mode,
                result: Ok(updated),
            } => {
                self.items.retain(|item| item.id >= 0);
                let updated_id = updated.id;
                let list_id = updated.list_id.or(pending.list_id);
                if self.selected_list_id() == list_id {
                    upsert_item(&mut self.items, updated.clone());
                    self.set_selected_item_by_id(updated_id);
                    self.items_cache
                        .insert(list_id.unwrap_or(0), self.items.clone());
                } else if let Some(list_id) = list_id {
                    self.items_cache
                        .entry(list_id)
                        .and_modify(|items| upsert_item(items, updated.clone()))
                        .or_insert_with(|| vec![updated.clone()]);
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
            OperationResult::ItemToggled {
                item_id,
                result: Ok(updated),
            } => {
                replace_item_if_present(&mut self.items, updated);
                if let Some(list_id) = self.selected_list_id() {
                    self.items_cache.insert(list_id, self.items.clone());
                }
                self.mark_cache_dirty();
                self.invalidate_item_link_previews(item_id);
                self.set_selected_item_by_id(item_id);
                self.set_status_text(tr("cli-item-toggled"));
                self.load_link_previews_for_selected_item();
            }
            OperationResult::ItemDeleted {
                item_id,
                result: Ok(_),
            } => {
                self.invalidate_item_link_previews(item_id);
                #[cfg(test)]
                if self.simulate_missing_deleted_item {
                    self.items.clear();
                }
                if let Some(index) = self.items.iter().position(|item| item.id == item_id) {
                    self.items.remove(index);
                    self.selected_item = index.min(self.items.len().saturating_sub(1));
                    if let Some(list_id) = self.selected_list_id() {
                        self.items_cache.insert(list_id, self.items.clone());
                    }
                } else if pending.before_items.is_none() {
                    self.reload_items_force_background();
                }
                self.mark_cache_dirty();
                self.refresh_selected_image_background();
                self.set_status_text(tr("cli-item-deleted"));
                self.load_link_previews_for_selected_item();
            }
            OperationResult::NoteSaved {
                list_id,
                editor_instance_id,
                submitted_revision,
                document,
                result: Ok(updated),
            } => {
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
                    editor.list_id == list_id && editor.instance_id == editor_instance_id
                }) {
                    editor.saving = false;
                    editor.pending_operation_id = None;
                    save_again = editor.save_again;
                    editor.save_again = false;
                    close_requested =
                        editor.close_after_save && editor.revision == submitted_revision;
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
            OperationResult::CommentAdded {
                item_id,
                result: Ok(comment),
            } => {
                self.comments_cache
                    .entry(item_id)
                    .or_default()
                    .push(comment);
                self.invalidate_item_link_previews(item_id);
                if self.editor.as_ref().is_some_and(|editor| {
                    editor.mode == EditorMode::Comment && editor.item_id == Some(item_id)
                }) {
                    self.editor = None;
                }
                self.set_status_text(tr("label-comments"));
                self.load_link_previews_for_selected_item();
            }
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
                result: Ok(members),
            } => {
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
            _ => {}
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
        editor.pending_operation_id = Some(self.next_operation_id.wrapping_add(1));
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = api.put_note(&format!("/lists/{list_id}"), &payload).await;
            OperationResult::NoteSaved {
                list_id,
                editor_instance_id,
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
        let before_items = self
            .selected_list_id()
            .map(|list_id| (list_id, self.items.clone()));
        if let Some(item) = self.items.iter_mut().find(|item| item.id == item_id) {
            item.is_done = Some(!item.is_done.unwrap_or(false));
        }
        if let Some(list_id) = self.selected_list_id() {
            self.items_cache.insert(list_id, self.items.clone());
        }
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
            pending.before_items = before_items;
        }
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
        if let Some(list_id) = self.selected_list_id() {
            self.items_cache.insert(list_id, self.items.clone());
        }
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
            OperationResult::Members { result }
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

fn upsert_item(items: &mut Vec<ListItem>, item: ListItem) {
    if let Some(index) = items.iter().position(|candidate| candidate.id == item.id) {
        items[index] = item;
    } else {
        items.push(item);
    }
}

fn replace_item_if_present(items: &mut [ListItem], item: ListItem) {
    if let Some(slot) = items.iter_mut().find(|candidate| candidate.id == item.id) {
        *slot = item;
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
