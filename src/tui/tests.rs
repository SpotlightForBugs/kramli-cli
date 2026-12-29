use super::*;
use crate::live_sync::LiveEvent;
use serde_json::json;

pub(crate) use super::existing_tests::test_shopping_list;
pub(crate) use super::existing_tests::{sample_item, terminal_text, test_app, test_list};

pub(crate) async fn app_with_json_responses(
    responses: Vec<serde_json::Value>,
) -> (App, tokio::task::JoinHandle<Vec<String>>) {
    let (api, requests) = existing_tests::api_with_responses(
        responses
            .into_iter()
            .map(|response| response.to_string())
            .collect(),
    )
    .await;
    (App::new(api), requests)
}

fn plain_note_document() -> NoteDocument {
    NoteDocument::from_payload(&json!({
        "id": 1,
        "list_type": "note",
        "note_version": 1,
        "note_delta": "[{\"insert\":\"Base\\n\"}]"
    }))
    .expect("note document")
}

#[kramli_test_macros::tokio_test]
async fn runtime_routes_input_to_the_active_editor_and_reports_errors() {
    let mut app = existing_tests::test_app();
    app.beta_consent_pending = false;
    app.list_settings = Some(list_settings::ListSettingsState::for_list(
        &existing_tests::test_list(),
    ));
    handle_runtime_key_event(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()))
        .await
        .unwrap();
    assert!(app.list_settings.is_none());
    app.note_editor = Some(NoteEditorState::new(1, plain_note_document()));
    handle_runtime_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty()),
    )
    .await
    .unwrap();
    assert_eq!(app.note_editor.as_ref().unwrap().text(), "xBase\n");
    app.note_editor = None;
    app.editor = Some(EditorState::blank(EditorMode::Create, None));
    handle_runtime_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty()),
    )
    .await
    .unwrap();
    assert_eq!(app.editor.as_ref().unwrap().text, "x");
    app.editor = None;
    app.lists = vec![existing_tests::test_list()];
    handle_runtime_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty()),
    )
    .await
    .unwrap();
    assert!(app.should_quit);
    app.confirmation = Some(interaction::ConfirmationKind::DiscardEditor);
    assert!(!handle_runtime_paste(&mut app, "ignored").unwrap());
    app.confirmation = None;
    app.note_editor = Some(NoteEditorState::new(1, plain_note_document()));
    assert!(handle_runtime_paste(&mut app, "more").unwrap());
    app.note_editor = None;
    app.editor = Some(EditorState::blank(EditorMode::Palette, None));
    app.editor.as_mut().unwrap().palette = Some(interaction::CommandPalette::default());
    assert!(handle_runtime_paste(&mut app, "a\nb").unwrap());
    assert_eq!(
        app.editor
            .as_ref()
            .unwrap()
            .palette
            .as_ref()
            .unwrap()
            .input
            .value(),
        "a b"
    );
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: 1,
        modifiers: KeyModifiers::empty(),
    };
    app.legal_consent_pending = true;
    handle_runtime_mouse_event(&mut terminal, &mut app, mouse)
        .await
        .unwrap();
    app.legal_consent_pending = false;
    app.list_settings = Some(list_settings::ListSettingsState::for_list(
        &existing_tests::test_list(),
    ));
    handle_runtime_mouse_event(&mut terminal, &mut app, mouse)
        .await
        .unwrap();
    app.list_settings = None;
    app.editor = Some(EditorState::blank(EditorMode::Create, None));
    handle_runtime_mouse_event(&mut terminal, &mut app, mouse)
        .await
        .unwrap();
    app.confirmation = Some(interaction::ConfirmationKind::DiscardEditor);
    handle_runtime_mouse_event(&mut terminal, &mut app, mouse)
        .await
        .unwrap();
    app.refresh_image_workers();
    assert!(!app.has_pending_images());
}

#[kramli_test_macros::tokio_test]
async fn list_settings_shortcut_and_palette_work_from_the_items_pane() {
    let mut app = test_app();
    app.beta_consent_pending = false;
    app.folders_loaded = true;
    app.lists = vec![test_list()];
    app.focus = FocusPane::Items;

    handle_runtime_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT),
    )
    .await
    .unwrap();
    assert_eq!(
        app.list_settings.as_ref().and_then(|state| state.list_id),
        Some(1)
    );
    assert_eq!(app.focus, FocusPane::Items);
    app.handle_list_settings_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));

    app.open_palette();
    let palette = app.editor.as_mut().unwrap().palette.as_mut().unwrap();
    palette.selected = palette
        .matching_actions(&app.key_bindings)
        .iter()
        .position(|action| *action == FooterAction::ListSettings)
        .unwrap();
    app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
        .await
        .unwrap();
    assert!(app.editor.is_none());
    assert_eq!(
        app.list_settings.as_ref().and_then(|state| state.list_id),
        Some(1)
    );
}

#[kramli_test_macros::tokio_test]
async fn live_list_and_item_updates_reconcile_local_state_without_debug_ui() {
    let mut app = existing_tests::test_app();
    app.lists = vec![existing_tests::test_list()];
    app.items = vec![existing_tests::sample_item(1, "before")];
    app.items_cache.insert(1, app.items.clone());
    app.tx
        .send(LoadMessage::Live {
            event: LiveEvent::ListsChanged {
                list_id: Some(1),
                list: Some(json!({
                    "id": 1,
                    "name": "Updated",
                    "icon": "cart",
                    "color": "#123456",
                    "view_mode": "calendar",
                    "folder_id": 4,
                    "folder_name": "Home",
                    "archived": true,
                    "archive_mode": "until_activity",
                    "states": [],
                    "list_type": "tasks"
                })),
                reason: None,
                event_type: "list:updated".into(),
                action: "updated".into(),
                payload: json!({"id": 1, "name": "Updated"}),
                raw: json!([]),
            },
        })
        .unwrap();
    app.drain_load_messages();
    assert_eq!(app.lists[0].name, "Updated");
    assert_eq!(app.mode, ViewMode::Calendar);
    app.apply_live_event(LiveEvent::ListsChanged {
        list_id: Some(1),
        list: None,
        reason: None,
        event_type: "list:deleted".into(),
        action: "deleted".into(),
        payload: json!({}),
        raw: json!([]),
    });
    assert!(app.lists.is_empty());
    assert!(!app.items_cache.contains_key(&1));
    app.apply_live_event(LiveEvent::ListsChanged {
        list_id: Some(2),
        list: Some(serde_json::from_value(json!({"id": 2, "name": "New"})).unwrap()),
        reason: None,
        event_type: "list:updated".into(),
        action: "updated".into(),
        payload: json!({}),
        raw: json!([]),
    });
    assert_eq!(app.lists.len(), 1);
    app.apply_live_event(LiveEvent::ItemsChanged {
        list_id: Some(1),
        item_id: Some(1),
        item_ids: vec![1],
        item: None,
        event_type: "item:progress".into(),
        action: "updated".into(),
        payload: json!({"progress": "Done", "is_done": true}),
        raw: json!([]),
    });
    app.apply_live_event(LiveEvent::ItemsChanged {
        list_id: None,
        item_id: None,
        item_ids: vec![],
        item: None,
        event_type: "items:reordered".into(),
        action: "reordered".into(),
        payload: json!({"order": [2, 1]}),
        raw: json!([]),
    });
    app.apply_live_event(LiveEvent::Other {
        event_type: "future".into(),
        list_id: None,
        item_id: None,
        action: "changed".into(),
        payload: json!({}),
        raw: json!([]),
    });
    app.apply_live_event(LiveEvent::NoteChanged {
        list_id: None,
        note_content: None,
        note_delta: None,
        note_version: None,
        event_type: "list:updated".into(),
        action: "updated".into(),
        payload: json!({}),
        raw: json!([]),
    });
    app.apply_live_event(LiveEvent::Disconnected {
        reason: "local test".into(),
    });
    app.apply_live_event(LiveEvent::Connected { list_ids: vec![1] });
    app.live_refresh_after = Some(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());
    app.flush_live_refreshes();
    app.live_subscription = None;
    app.subscribe_to_selected_list();
    app.apply_live_event(LiveEvent::NoteChanged {
        list_id: Some(1),
        note_content: Some(json!("Remote")),
        note_delta: Some(json!("[{\"insert\":\"Remote\\n\"}]")),
        note_version: Some(2),
        event_type: "list:updated".into(),
        action: "updated".into(),
        payload: json!({
            "id": 1,
            "list_type": "note",
            "note_version": 2,
            "note_delta": "[{\"insert\":\"Remote\\n\"}]"
        }),
        raw: json!([]),
    });
}

#[kramli_test_macros::test]
fn editor_field_access_and_modifier_labels_cover_every_variant() {
    assert_eq!(ViewMode::Lists.prev(), ViewMode::Calendar);
    assert_eq!(FooterAction::ListSettings.chip_shortcut(), "S");
    let mut editor = EditorState::blank(EditorMode::Create, None);
    for field in ITEM_EDITOR_FIELDS {
        editor.active_field = field;
        let label = field.label();
        assert!(!label.is_empty(), "{field:?}");
        active_editor_value_mut(&mut editor).push('x');
        assert_eq!(active_editor_value(&editor), "x", "{field:?}");
        let _ = editor_content_translation_key_for_test(field);
    }
    for field in [
        EditorField::Text,
        EditorField::Tags,
        EditorField::Notes,
        EditorField::RepeatType,
        EditorField::RepeatDays,
        EditorField::RepeatIntervalValue,
        EditorField::RepeatIntervalUnit,
        EditorField::RepeatCron,
        EditorField::RepeatStartDate,
        EditorField::RepeatEndDate,
        EditorField::Priority,
        EditorField::Progress,
        EditorField::Parent,
        EditorField::Assignees,
        EditorField::Color,
        EditorField::Habit,
        EditorField::HealthMetric,
        EditorField::HealthThreshold,
        EditorField::HealthWorkoutType,
    ] {
        editor.active_field = field;
        let _ = field.translation_key();
    }
    crate::test_env::with_env_vars(
        &[
            ("KRAMLI_TUI_KEY_STYLE", "text"),
            ("KRAMLI_LANG", "de_DE.UTF-8"),
            ("LC_ALL", ""),
            ("LC_MESSAGES", ""),
            ("LANG", ""),
        ],
        || {
            assert!(is_german_locale());
            let _ = platform_control_label();
            let _ = platform_alt_label();
            let _ = platform_control_text_label();
        },
    );
    crate::test_env::with_env_vars(&[("KRAMLI_LANG", "en")], || {
        assert!(!is_german_locale());
        let _ = platform_control_label();
        let _ = platform_alt_label();
    });
}

fn editor_content_translation_key_for_test(field: EditorField) -> &'static str {
    match workspace::editor_group(field) {
        EditorSection::Content => field.content_translation_key(),
        EditorSection::Schedule => field.schedule_translation_key(),
        EditorSection::Organization => field.organization_translation_key(),
        EditorSection::Health => field.health_translation_key(),
    }
}

#[kramli_test_macros::test]
fn list_json_merge_retains_only_supplied_fields() {
    let mut list = existing_tests::test_list();
    merge_list_json(
        &mut list,
        &json!({
            "name": "Renamed",
            "icon": "cart",
            "color": "#abcdef",
            "view_mode": "calendar",
            "folder_id": 4,
            "folder_name": "Home",
            "archived": true,
            "archive_mode": "until_activity",
            "states": [],
            "list_type": "tasks"
        }),
    );
    assert_eq!(list.name, "Renamed");
    assert_eq!(list.icon.as_deref(), Some("cart"));
    assert_eq!(list.color.as_deref(), Some("#abcdef"));
    assert_eq!(list.view_mode.as_deref(), Some("calendar"));
    assert_eq!(list.folder_id, Some(4));
    assert_eq!(list.folder_name.as_deref(), Some("Home"));
    assert_eq!(list.archived, Some(true));
    assert_eq!(list.archive_mode.as_deref(), Some("until_activity"));
    assert_eq!(list.list_type.as_deref(), Some("tasks"));
    merge_list_json(&mut list, &Value::Null);
}

fn note_snapshot(version: i64, text: &str) -> Value {
    json!({
        "id": 1,
        "list_type": "note",
        "note_version": version,
        "note_delta": serde_json::to_string(&json!([{"insert": format!("{text}\n")}]))
            .expect("note delta")
    })
}

fn preview(action: Option<LinkPreviewActionKind>) -> LinkPreview {
    LinkPreview {
        kind: crate::internal_links::InternalLinkKind::Invite,
        canonical_url: "https://kram.li/i/example-token".into(),
        display_url: "https://kram.li/i/example-token".into(),
        resolved: true,
        list_id: Some(8),
        item_id: None,
        list_name: Some("Shared".into()),
        list_icon: None,
        list_color: None,
        list_type: None,
        item_text: None,
        folder_name: None,
        folder_icon: None,
        folder_color: None,
        role: None,
        invited_by: None,
        action: action.map(|kind| crate::internal_links::LinkPreviewAction {
            kind,
            target_url: "https://kram.li/l/example".into(),
            requires_confirmation: true,
        }),
    }
}

#[kramli_test_macros::test]
fn live_item_events_update_selection_order_counts_and_cached_items() {
    let mut app = test_app();
    app.lists = vec![test_list()];
    app.items = vec![sample_item(1, "one"), sample_item(2, "two")];
    app.items_cache.insert(1, app.items.clone());
    app.selected_item = 1;

    let mut replacement = sample_item(1, "renamed");
    replacement.list_id = Some(1);
    app.apply_live_items(
        1,
        Some(serde_json::to_value(replacement).unwrap()),
        Some(1),
        vec![],
        "item:updated",
        &json!({}),
    );
    assert_eq!(app.items[0].text, "renamed");
    assert_eq!(
        app.selected_item, 1,
        "selection follows the selected item id"
    );

    let mut created = sample_item(3, "three");
    created.list_id = Some(1);
    app.apply_live_items(
        1,
        Some(serde_json::to_value(created).unwrap()),
        Some(3),
        vec![],
        "item:created",
        &json!({}),
    );
    app.apply_live_items(
        1,
        Some(json!({"id": 1, "list_id": 1, "text": "one"})),
        Some(1),
        vec![],
        "item:progress",
        &json!({"is_done": true, "progress": "Done"}),
    );
    assert!(app.items[0].is_done.unwrap());
    assert_eq!(app.items[0].progress.as_deref(), Some("Done"));

    app.apply_live_items(1, None, Some(3), vec![3], "item:deleted", &json!({}));
    assert_eq!(app.items.len(), 2);
    app.apply_live_items(
        1,
        None,
        None,
        vec![],
        "items:reordered",
        &json!({"order": [2, 1]}),
    );
    assert_eq!(
        app.items.iter().map(|item| item.id).collect::<Vec<_>>(),
        [2, 1]
    );
    app.apply_live_items(
        1,
        None,
        None,
        vec![1, 2],
        "items:checked_all",
        &json!({"progress": "Done"}),
    );
    assert!(app.items.iter().all(|item| item.is_done == Some(true)));
    assert_eq!(app.lists[0].done_count, Some(2));
    app.apply_live_items(1, None, None, vec![2], "items:cleared", &json!({}));
    assert_eq!(app.items.len(), 1);
    assert_eq!(app.lists[0].item_count, Some(1));
    assert_eq!(app.lists[0].done_count, Some(1));
}

#[kramli_test_macros::tokio_test]
async fn live_note_updates_preserve_saving_and_dirty_documents() {
    let (mut app, requests) = app_with_json_responses(vec![note_snapshot(4, "Fetched")]).await;
    app.note_detail_cache.insert(1, note_snapshot(1, "Base"));
    let document = NoteDocument::from_payload(&note_snapshot(1, "Base")).unwrap();
    let mut editor = NoteEditorState::new(1, document.clone());
    editor.saving = true;
    app.note_editor = Some(editor);
    app.apply_live_note(
        1,
        Some(json!("Remote")),
        Some(json!(note_snapshot(2, "Remote")["note_delta"])),
        Some(2),
        &json!({}),
    );
    assert_eq!(app.note_editor.as_ref().unwrap().text(), "Base\n");
    assert_eq!(app.note_detail_cache[&1]["note_version"], 2);

    app.note_editor.as_mut().unwrap().saving = false;
    app.note_editor.as_mut().unwrap().document.base_version = 1;
    app.note_detail_cache.insert(1, note_snapshot(1, "Base"));
    app.apply_live_note(
        1,
        Some(json!("Remote")),
        Some(json!(note_snapshot(2, "Remote")["note_delta"])),
        Some(2),
        &json!({}),
    );
    assert_eq!(app.note_editor.as_ref().unwrap().text(), "Remote\n");

    let document = NoteDocument::from_delta("[{\"insert\":\"Remote\\nNext\\n\"}]", 2).unwrap();
    let mut editor = NoteEditorState::new(1, document);
    editor
        .document
        .apply_quill_edit(0, 0, "Local ", None, None, None, None, None, None, None)
        .unwrap();
    editor.refresh_from_document();
    app.note_editor = Some(editor);
    app.note_detail_cache.insert(1, note_snapshot(2, "Remote"));
    app.apply_live_note(
        1,
        Some(json!("Merged")),
        Some(json!(note_snapshot(3, "Merged")["note_delta"])),
        Some(3),
        &json!({}),
    );
    assert!(app.note_editor.as_ref().unwrap().text().contains("Local"));
    assert_eq!(
        app.note_editor.as_ref().unwrap().text(),
        "Local Remote\nNext\n"
    );

    let document = NoteDocument::from_payload(&note_snapshot(3, "Merged")).unwrap();
    app.note_editor = Some(NoteEditorState::new(1, document));
    app.note_detail_cache.insert(1, note_snapshot(3, "Merged"));
    app.apply_live_note(
        1,
        None,
        Some(json!(note_snapshot(2, "Older")["note_delta"])),
        Some(2),
        &json!({}),
    );
    assert_eq!(app.note_editor.as_ref().unwrap().text(), "Merged\n");

    app.note_detail_cache.clear();
    app.update_live_note_cache(1, None, None, None);
    app.note_detail_cache.insert(1, note_snapshot(3, "Merged"));
    app.apply_live_note(1, None, None, Some(4), &json!({}));
    let requests = requests.await.expect("partial live update should refresh");
    assert!(requests
        .iter()
        .any(|request| request.starts_with("GET /api/lists/1")));
}

#[kramli_test_macros::tokio_test]
async fn stale_note_details_and_invalid_merges_leave_newer_work_intact() {
    let mut app = test_app();
    app.note_detail_cache.insert(1, note_snapshot(4, "Current"));
    app.apply_note_detail_result(1, Ok(note_snapshot(3, "Older")));
    assert_eq!(app.note_detail_cache[&1]["note_version"], 4);

    let document = NoteDocument::from_delta("[{\"insert\":\"Current\\nNext\\n\"}]", 4).unwrap();
    let mut editor = NoteEditorState::new(1, document);
    editor
        .document
        .apply_quill_edit(0, 0, "Draft ", None, None, None, None, None, None, None)
        .unwrap();
    editor.refresh_from_document();
    app.note_editor = Some(editor);
    app.note_detail_cache.insert(1, note_snapshot(4, "Current"));
    app.apply_note_detail_result(1, Ok(note_snapshot(5, "Server")));
    assert_eq!(
        app.note_editor.as_ref().unwrap().text(),
        "Draft Current\nNext\n"
    );

    let document = NoteDocument::from_payload(&note_snapshot(5, "Current")).unwrap();
    app.note_editor = Some(NoteEditorState::new(1, document));
    app.note_detail_cache.insert(1, note_snapshot(5, "Current"));
    app.apply_note_detail_result(
        1,
        Ok(json!({
            "id": 1, "list_type": "note", "note_version": 6, "note_delta": "not delta"
        })),
    );
    assert!(app.note_editor.as_ref().unwrap().status.is_some());
    app.apply_note_detail_result(1, Err("offline".into()));
    app.apply_note_detail_result(2, Err("unselected error".into()));
}

#[kramli_test_macros::tokio_test]
async fn cached_link_previews_ignore_stale_results_and_activate_invites() {
    let (mut app, requests) =
        app_with_json_responses(vec![json!({"list_id": 8}), json!([]), json!([]), json!([])]).await;
    let mut item = sample_item(1, "Task");
    item.notes = Some("Details".into());
    item.tldr = Some("Summary".into());
    item.attachments = Some(vec![Attachment {
        id: 1,
        filename: None,
        original_filename: None,
        mime_type: None,
        file_size: None,
        url: None,
        position: None,
        sensitive: None,
        context: Some("Context".into()),
        alt_text: Some("Alt".into()),
    }]);
    app.items = vec![item];
    app.comments_cache.insert(
        1,
        vec![ItemComment {
            id: 1,
            text: Some("Comment".into()),
            user_id: None,
            user_name: None,
            user_email: None,
            created_at: None,
        }],
    );
    app.load_link_previews_for_selected_item();
    assert_eq!(app.pending_link_previews.len(), 1);
    app.load_link_previews_for_selected_item();
    let identity = app.pending_link_previews[&item_preview_owner(1)];
    app.tx
        .send(LoadMessage::LinkPreviews {
            owner: item_preview_owner(1),
            identity,
            previews: vec![preview(None)],
        })
        .unwrap();
    assert!(app.drain_load_messages());
    assert_eq!(app.current_link_previews().len(), 1);
    app.load_link_previews_for_selected_item();
    assert!(app.pending_link_previews.is_empty());

    app.activate_link_preview().await.unwrap();
    assert!(app
        .status
        .as_deref()
        .is_some_and(|status| !status.is_empty()));
    app.link_previews
        .insert(item_preview_owner(1), vec![preview(None)]);
    app.link_previews.get_mut(&item_preview_owner(1)).unwrap()[0].action = None;
    app.activate_link_preview().await.unwrap();

    app.link_previews.insert(
        item_preview_owner(1),
        vec![preview(Some(LinkPreviewActionKind::Accept))],
    );
    app.select_link_preview(-1);
    app.select_link_preview(1);
    app.activate_link_preview().await.unwrap();
    assert!(app.invite_confirmation.is_some());
    assert!(
        app.handle_invite_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
    );
    assert!(app.accepting_invite);
    app.handle_invite_confirmation_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
    assert!(
        app.invite_confirmation.is_some(),
        "acceptance cannot be cancelled twice"
    );
    for _ in 0..100 {
        app.drain_load_messages();
        if !app.accepting_invite && !app.loading_lists {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(!app.accepting_invite);
    assert!(app.invite_confirmation.is_none());
    assert_eq!(app.pending_open_list_id, Some(8));

    app.lists = vec![test_list()];
    app.open_list_from_preview(1, Some(3));
    assert_eq!(app.pending_open_item_id, Some(3));
    app.open_list_from_preview(99, None);
    assert_eq!(app.pending_open_list_id, Some(99));
    for _ in 0..100 {
        app.drain_load_messages();
        tokio::task::yield_now().await;
        if app.rx.is_empty() {
            break;
        }
    }
    let requests = requests.await.expect("local invite and refresh requests");
    assert!(requests
        .iter()
        .any(|request| request.starts_with("POST /api/invite-links/example-token/accept")));
}

#[kramli_test_macros::tokio_test]
async fn quick_capture_paste_and_legal_acceptance_follow_async_contracts() {
    let (mut app, requests) = app_with_json_responses(vec![
        json!({"id": 9, "list_id": 1, "text": "Buy milk"}),
        json!({"legal": {"pending": []}}),
        json!([]),
    ])
    .await;
    app.lists = vec![test_list()];
    app.beta_consent_pending = false;
    app.editor = Some(EditorState::blank(EditorMode::QuickAdd, None));
    assert!(handle_runtime_paste(&mut app, "Buy milk\n").unwrap());
    let operation = app.next_operation_id;
    assert_eq!(app.items.len(), 1, "optimistic item after starting save");
    app.settle_next_operation().await.unwrap();
    assert_eq!(
        app.items.len(),
        1,
        "operation {operation}, next {}, pending {:?}, status {:?}, editor {:?}",
        app.next_operation_id,
        app.pending_operations.keys().collect::<Vec<_>>(),
        app.status,
        app.editor
            .as_ref()
            .map(|editor| (&editor.text, &editor.cursor))
    );
    assert_eq!(app.items[0].text, "Buy milk");

    app.legal_consent_pending = true;
    app.legal_pending_docs = vec!["terms".into()];
    app.accept_legal_consent();
    assert!(app.legal_accepting);
    app.accept_legal_consent();
    for _ in 0..100 {
        app.drain_load_messages();
        if !app.legal_consent_pending && !app.loading_lists {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(!app.legal_accepting);
    assert!(!app.legal_consent_pending);
    app.decline_legal_consent();
    assert!(app.should_quit);
    let requests = requests.await.expect("quick capture and legal requests");
    assert!(requests
        .iter()
        .any(|request| request.starts_with("POST /api/lists/1/items")));
    assert!(requests
        .iter()
        .any(|request| request.starts_with("POST /api/accept-terms")));
}

#[kramli_test_macros::tokio_test]
async fn stale_list_and_item_results_do_not_replace_current_data() {
    let (mut app, requests) = app_with_json_responses(vec![
        json!([{"id": 2, "list_id": 2, "text": "Fresh"}]),
        json!([]),
    ])
    .await;
    app.lists_generation = 2;
    app.lists = vec![serde_json::from_value(json!({"id": 2, "name": "Current"})).unwrap()];
    app.apply_lists_result(1, Ok(vec![test_list()]));
    assert_eq!(app.lists[0].id, 2);
    app.items_cache.insert(99, vec![sample_item(99, "Orphan")]);
    app.apply_lists_result(
        2,
        Ok(vec![serde_json::from_value(
            json!({"id": 2, "name": "Tasks", "view_mode": "board"}),
        )
        .unwrap()]),
    );
    assert!(!app.items_cache.contains_key(&99));
    assert_eq!(app.mode, ViewMode::Kanban);

    let generation = app.items_generations[&2];
    app.apply_items_result(generation - 1, 2, Ok(vec![sample_item(2, "Stale")]));
    assert!(app.items.is_empty());
    app.status_set_at = Instant::now().checked_sub(Duration::from_secs(3)).unwrap();
    app.apply_items_result(
        generation,
        2,
        Ok(vec![serde_json::from_value(
            json!({"id": 2, "list_id": 2, "text": "Fresh"}),
        )
        .unwrap()]),
    );
    assert_eq!(app.items[0].text, "Fresh");
    assert!(app
        .status
        .as_deref()
        .is_some_and(|status| status.contains('1')));
    app.items_generations.insert(1, 1);
    app.apply_items_result(1, 1, Ok(vec![sample_item(1, "Other")]));
    assert_eq!(app.items_cache[&1][0].text, "Other");
    let requests = requests.await.expect("local refresh requests");
    assert!(requests
        .iter()
        .any(|request| request.starts_with("GET /api/lists/2/items")));
}

#[kramli_test_macros::tokio_test]
async fn list_navigation_does_not_open_notes_and_global_shortcut_is_direct() {
    let mut app = test_app();
    app.beta_consent_pending = false;
    app.lists = vec![
        test_list(),
        serde_json::from_value(json!({"id": 2, "name": "Notes", "list_type": "note"})).unwrap(),
    ];
    app.focus = FocusPane::Lists;
    handle_runtime_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::empty()),
    )
    .await
    .unwrap();
    assert_eq!(app.selected_list_id(), Some(2));
    assert_eq!(app.focus, FocusPane::Lists);
    assert!(app.note_editor.is_none());
    handle_runtime_key_event(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::empty()))
        .await
        .unwrap();
    assert_eq!(app.selected_list_id(), Some(1));
    handle_runtime_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::empty()),
    )
    .await
    .unwrap();
    assert_eq!(app.selected_list_id(), Some(2));
    assert!(app.note_editor.is_none());
    handle_runtime_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Char('4'), KeyModifiers::empty()),
    )
    .await
    .unwrap();
    assert_eq!(app.mode, ViewMode::UnifiedCalendar);
    assert_eq!(
        app.calendar_view.scope,
        calendar_view::CalendarScope::Unified
    );
}

#[kramli_test_macros::tokio_test]
async fn local_search_opens_matches_in_other_lists_with_their_saved_view() {
    let mut app = test_app();
    app.beta_consent_pending = false;
    let first = test_list();
    let mut second = test_list();
    second.id = 2;
    second.name = "Shared".into();
    second.view_mode = Some("board".into());
    app.lists = vec![first, second];
    let mut other = sample_item(8, "Find this");
    other.list_id = Some(2);
    other.notes = Some("Ölmüller".into());
    app.items_cache.insert(2, vec![other]);
    app.rebuild_local_search_index();
    assert_eq!(app.local_search_index.search("ölmüller"), [(2, 8)]);

    handle_runtime_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
    )
    .await
    .unwrap();
    assert!(app.local_search_return.is_some());
    for character in "ölmüller".chars() {
        handle_runtime_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Char(character), KeyModifiers::empty()),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        app.editor.as_ref().map(|editor| editor.text.as_str()),
        Some("ölmüller")
    );
    assert_eq!(app.local_search_matches, [(2, 8)]);
    handle_runtime_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()),
    )
    .await
    .unwrap();
    assert_eq!(app.selected_list_id(), Some(2));
    assert_eq!(app.items.len(), 1, "the matched list stays cached");
    assert_eq!(app.items[0].id, 8);
    assert_eq!(
        app.selected_item, 0,
        "pending item must select the first and only cached row"
    );
    assert_eq!(app.pending_open_item_id, None);
    assert_eq!(app.selected_item().map(|item| item.id), Some(8));
    assert_eq!(app.mode, ViewMode::Kanban);
    assert!(app.local_search_return.is_none());
}

#[kramli_test_macros::tokio_test]
async fn every_list_opens_in_its_saved_default_view() {
    let mut app = test_app();
    app.lists = vec![
        test_shopping_list(1, "Board", None, None, None, false),
        test_shopping_list(2, "List", None, None, None, false),
        test_shopping_list(3, "Calendar", None, None, None, false),
    ];
    app.lists[0].view_mode = Some("board".into());
    app.lists[1].view_mode = Some("list".into());
    app.lists[2].view_mode = Some("calendar".into());
    app.mode = ViewMode::Kanban;
    app.content_mode = ViewMode::Kanban;
    app.focus = FocusPane::Lists;
    app.selected_list = 0;

    app.move_selected_list(1);
    app.reload_items();
    assert_eq!(app.mode, ViewMode::List);
    assert_eq!(app.content_mode, ViewMode::List);
    app.move_selected_list(1);
    app.reload_items();
    assert_eq!(app.mode, ViewMode::Calendar);
    assert_eq!(
        app.calendar_view.scope,
        calendar_view::CalendarScope::SelectedList
    );
    app.move_selected_list(-1);
    app.move_selected_list(-1);
    app.reload_items();
    assert_eq!(app.mode, ViewMode::Kanban);
    assert_eq!(app.content_mode, ViewMode::Kanban);
}

#[kramli_test_macros::test]
fn filtered_out_items_are_not_shown_as_the_current_detail_selection() {
    let mut app = test_app();
    app.lists = vec![test_list()];
    app.items = vec![sample_item(1, "Milk"), sample_item(2, "Bread")];
    app.selected_item = 0;
    app.item_filter = "bread".into();
    assert_eq!(app.visible_item_indices(), vec![1]);
    assert_eq!(app.selected_item().map(|item| item.id), None);
    assert_eq!(app.selected_item, 0);
    app.selected_item = 1;
    assert_eq!(app.selected_item().map(|item| item.id), Some(2));
}

#[kramli_test_macros::tokio_test]
async fn switching_cached_lists_starts_one_items_refresh_and_keeps_cached_content() {
    let (mut app, requests) = app_with_json_responses(vec![json!([])]).await;
    app.beta_consent_pending = false;
    app.lists = vec![
        test_shopping_list(1, "One", None, Some(1), None, false),
        test_shopping_list(2, "Two", None, Some(1), None, false),
    ];
    let first = sample_item(1, "First");
    let second = sample_item(2, "Second");
    app.items_cache.insert(1, vec![first]);
    app.items_cache.insert(2, vec![second]);
    app.focus = FocusPane::Lists;
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
        .await
        .unwrap();
    assert_eq!(app.selected_list_id(), Some(2));
    assert_eq!(app.items[0].text, "Second");
    assert_eq!(app.items_generations[&2], 1);
    assert_eq!(app.items_cache[&2][0].text, "Second");
    drop(app);
    assert_eq!(
        requests.await.unwrap(),
        vec!["GET /api/lists/2/items HTTP/1.1"]
    );
}

#[kramli_test_macros::tokio_test]
async fn switching_calendar_lists_starts_one_range_refresh_per_selection() {
    let (mut app, requests) = app_with_json_responses(vec![json!({
        "start": "2026-12-20",
        "end": "2027-01-16",
        "events": []
    })])
    .await;
    app.beta_consent_pending = false;
    let mut first = test_shopping_list(1, "Calendar", None, None, None, false);
    first.view_mode = Some("calendar".into());
    let mut second = test_shopping_list(2, "Next", None, None, None, false);
    second.view_mode = Some("calendar".into());
    app.lists = vec![first, second];
    app.focus = FocusPane::Lists;
    app.mode = ViewMode::Calendar;
    app.content_mode = ViewMode::Calendar;
    app.calendar_view.selected_date = Some(SimpleDate {
        year: 2026,
        month: 12,
        day: 29,
    });
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
        .await
        .unwrap();
    assert_eq!(app.selected_list_id(), Some(2));
    assert_eq!(app.mode, ViewMode::Calendar);
    assert!(
        app.calendar_view.loading.is_some() || app.calendar_view.requested.is_some(),
        "list generation={:?}, loading={:?}, requested={:?}, scope={:?}",
        app.items_generations,
        app.calendar_view.loading,
        app.calendar_view.requested,
        app.calendar_view.scope
    );
    for _ in 0..100 {
        app.drain_load_messages();
        if app.calendar_view.range.is_some() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(app.calendar_view.range.is_some());
    drop(app);
    let requests = requests.await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with("GET /api/calendar/range?"));
    assert!(requests[0].contains("list_ids=2"));
}

#[kramli_test_macros::tokio_test]
async fn global_calendar_header_button_and_palette_action_open_unified_calendar() {
    let (mut app, requests) = app_with_json_responses(Vec::new()).await;
    app.beta_consent_pending = false;
    app.lists = vec![test_list()];
    app.mode = ViewMode::List;
    app.content_mode = ViewMode::List;
    let area = Rect::new(0, 0, 140, 30);
    let layout = ui_layout(area, true);
    let header = workspace_header_layout(area, layout.lists.width);
    assert!(header.all_calendars.x >= header.calendar.right());
    assert!(header.all_calendars.right() <= header.status.right());
    assert!(app.handle_tab_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: header.all_calendars.x,
            row: header.all_calendars.y,
            modifiers: KeyModifiers::empty(),
        },
        &layout,
        true,
    ));
    assert_eq!(app.mode, ViewMode::UnifiedCalendar);
    assert_eq!(
        app.calendar_view.scope,
        calendar_view::CalendarScope::Unified
    );

    app.mode = ViewMode::List;
    app.content_mode = ViewMode::List;
    app.trigger_footer_action(FooterAction::GlobalCalendar)
        .await
        .unwrap();
    assert_eq!(app.mode, ViewMode::UnifiedCalendar);
    assert!(requests.await.unwrap().is_empty());
}

#[kramli_test_macros::test]
fn global_calendar_labels_are_measured_without_overlapping_header_controls() {
    crate::i18n::set_locale("de");
    let header = workspace_header_layout(Rect::new(0, 0, 140, 2), 30);
    assert!(header.list.right() <= header.kanban.x);
    assert!(header.kanban.right() <= header.calendar.x);
    assert!(header.calendar.right() <= header.all_calendars.x);
    assert!(header.all_calendars.right() <= header.status.right());
    assert_eq!(tr("view-all-calendars"), "Alle Kalender");
    crate::i18n::set_locale("en");
}

#[kramli_test_macros::tokio_test]
async fn cached_navigation_restores_each_list_view_and_reconciles_counts() {
    let mut app = test_app();
    app.lists = vec![
        test_list(),
        serde_json::from_value(json!({"id": 2, "name": "Tasks", "view_mode": "list"})).unwrap(),
    ];
    app.lists[0].view_mode = Some("calendar".into());
    app.lists[1].item_count = Some(0);
    app.lists[1].done_count = Some(0);
    app.selected_list = 1;
    app.mode = ViewMode::List;
    app.content_mode = ViewMode::List;
    app.focus = FocusPane::Lists;
    app.move_selected_list(-1);
    app.reload_items();
    assert_eq!(app.mode, ViewMode::Calendar);
    assert_eq!(
        app.calendar_view.scope,
        calendar_view::CalendarScope::SelectedList
    );
    app.move_selected_list(1);
    app.reload_items();
    assert_eq!(app.mode, ViewMode::List);
    assert_eq!(app.content_mode, ViewMode::List);

    let generation = app.items_generations[&2];
    let items = (1..=5)
        .map(|id| {
            serde_json::from_value(json!({
                "id": id, "list_id": 2, "text": format!("Task {id}"), "is_done": true
            }))
            .unwrap()
        })
        .collect::<Vec<ListItem>>();
    app.apply_items_result(generation, 2, Ok(items));
    assert_eq!(app.lists[1].item_count, Some(5));
    assert_eq!(app.lists[1].done_count, Some(5));
    assert_eq!(
        app.items
            .iter()
            .filter(|item| item.is_done == Some(true))
            .count(),
        5
    );
    assert!(!app.refreshing_items.contains(&2));

    app.lists[1].item_count = Some(0);
    app.lists[1].done_count = Some(0);
    app.items_cache.insert(2, app.items.clone());
    app.load_items_for_selected_list(false);
    assert_eq!(app.lists[1].item_count, Some(5));
    assert_eq!(app.lists[1].done_count, Some(5));
    assert_eq!(app.loading_items_for, Some(2));
    assert_eq!(
        app.items.len(),
        5,
        "cached items stay visible while refreshing"
    );
}

#[kramli_test_macros::tokio_test]
async fn german_confirmation_prompt_shows_y_and_accepts_enter_and_y() {
    crate::i18n::set_locale("de");
    assert_eq!(
        tr("tui-confirm-hint"),
        "Enter oder Y: bestätigen  ·  Esc oder N: abbrechen"
    );
    let mut app = test_app();
    app.confirmation = Some(interaction::ConfirmationKind::Quit);
    assert!(app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())));
    assert!(app.should_quit);

    app.should_quit = false;
    app.confirmation = Some(interaction::ConfirmationKind::Quit);
    assert!(app.handle_confirmation_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::empty())));
    assert!(app.should_quit);

    for key in ['j', 'J'] {
        app.should_quit = false;
        app.confirmation = Some(interaction::ConfirmationKind::Quit);
        assert!(
            app.handle_confirmation_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::empty()))
        );
        assert!(
            app.should_quit,
            "{key} remains a German compatibility alias"
        );
    }
    crate::i18n::set_locale("en");
}

#[kramli_test_macros::tokio_test]
async fn list_note_payloads_restore_immediately_and_refresh_without_detail_requests() {
    let (mut app, requests) = app_with_json_responses(vec![json!([{
        "id": 1,
        "name": "Notes",
        "list_type": "note",
        "note_version": 5,
        "note_content": "# Fresh title\n\nFresh **content**",
        "note_delta": serde_json::to_string(&json!([
            {"insert": "Fresh title"},
            {"insert": "\n", "attributes": {"heading": 1}},
            {"insert": "Fresh "},
            {"insert": "content", "attributes": {"b": true}},
            {"insert": "\n"}
        ])).unwrap(),
    }])])
    .await;
    let cached: ShoppingList = serde_json::from_value(json!({
        "id": 1,
        "name": "Notes",
        "list_type": "note",
        "note_version": 4,
        "note_content": "Cached offline text",
        "note_delta": "[{\"insert\":\"Cached offline text\\n\"}]",
    }))
    .unwrap();
    app.lists = vec![cached.clone()];
    app.cache_note_snapshot_from_list(1);
    app.load_items_for_selected_list(false);
    assert_eq!(app.loading_items_for, None);
    assert_eq!(
        app.note_detail_cache[&1]["note_content"].as_str(),
        Some("Cached offline text")
    );
    assert!(note_mode_lines(&app)
        .iter()
        .map(Line::to_string)
        .any(|line| line.contains("Cached offline text")));
    assert!(
        !app.refreshing_notes.contains(&1),
        "the embedded complete snapshot needs no detail request"
    );

    app.refresh_notes_from_lists();
    assert!(app.loading_lists);
    assert_eq!(app.note_detail_cache[&1]["note_version"], 4);
    for _ in 0..20 {
        app.drain_load_messages();
        tokio::task::yield_now().await;
        if !app.loading_lists {
            break;
        }
    }
    assert_eq!(app.note_detail_cache[&1]["note_version"], 5);
    assert_eq!(
        app.lists[0].note_content.as_deref(),
        app.note_detail_cache[&1]["note_content"].as_str()
    );
    assert!(note_mode_lines(&app)
        .iter()
        .map(Line::to_string)
        .any(|line| line.contains("Fresh title")));
    let requests = requests.await.expect("list refresh request");
    assert_eq!(requests, vec!["GET /api/lists HTTP/1.1"]);

    let stale: ShoppingList = serde_json::from_value(json!({
        "id": 1, "name": "Notes", "list_type": "note", "note_version": 3,
        "note_content": "Stale", "note_delta": "[{\"insert\":\"Stale\\n\"}]"
    }))
    .unwrap();
    app.cache_note_snapshot(&stale);
    assert_eq!(app.note_detail_cache[&1]["note_version"], 5);
}

#[kramli_test_macros::tokio_test]
async fn note_double_click_opens_only_that_note_and_wrapped_cards_keep_their_hits() {
    let (mut app, _requests) = app_with_json_responses(Vec::new()).await;
    let mut note: ShoppingList = serde_json::from_value(json!({
        "id": 1, "name": "Notes", "list_type": "note"
    }))
    .unwrap();
    app.lists = vec![note.clone()];
    app.note_detail_cache.insert(
        1,
        json!({
            "id": 1, "list_type": "note", "note_version": 1,
            "note_delta": serde_json::to_string(&json!([
                {"insert": "Exchanges"},
                {"insert": "\n", "attributes": {"heading": 1}},
                {"insert": "See "},
                {"insert": "documentation", "attributes": {"b": true}},
                {"insert": "\n"}
            ])).unwrap()
        }),
    );
    let lines = note_mode_lines(&app);
    let text = lines
        .iter()
        .map(Line::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Exchanges"));
    assert!(!text.contains("# Exchanges"));
    assert!(!text.contains("**documentation**"));

    let area = Rect::new(0, 0, 80, 24);
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: 2,
        modifiers: KeyModifiers::empty(),
    };
    app.handle_note_mode_mouse(click, area, true).await.unwrap();
    assert!(app.note_editor.is_none(), "single click only selects");
    app.handle_note_mode_mouse(click, area, true).await.unwrap();
    assert_eq!(
        app.note_editor.as_ref().map(|editor| editor.list_id),
        Some(1)
    );
    app.note_editor = None;
    note.id = 2;
    app.lists.push(note);
    app.selected_list = 1;
    app.note_detail_cache
        .insert(2, json!({"note_content": "Other"}));
    app.handle_note_mode_mouse(click, area, true).await.unwrap();
    assert!(
        app.note_editor.is_none(),
        "a different note starts a new click sequence"
    );
    app.selected_list = 0;

    app.link_previews.insert(
        note_preview_owner(1),
        vec![LinkPreview {
            kind: crate::internal_links::InternalLinkKind::Invite,
            canonical_url: "https://kram.li/i/example-token".into(),
            display_url: "https://kram.li/i/a-very-long-wrapped-preview-address".into(),
            resolved: false,
            list_id: None,
            item_id: None,
            list_name: None,
            list_icon: None,
            list_color: None,
            list_type: None,
            item_text: None,
            folder_name: None,
            folder_icon: None,
            folder_color: None,
            role: None,
            invited_by: None,
            action: None,
        }],
    );
    let lines = note_mode_lines(&app);
    let preview_start = lines
        .iter()
        .rposition(|line| line.to_string() == tr("link-preview-section"))
        .unwrap();
    let visual_row = lines[..=preview_start + 2]
        .iter()
        .map(|line| note_visual_line_height(line, 18))
        .sum::<usize>()
        - 1;
    assert_eq!(
        note_preview_index_at_visual_row(&lines, 18, visual_row),
        Some(0)
    );
    assert_eq!(
        clamp_note_scroll(&lines, 18, 4, u16::MAX) as usize,
        note_visual_height(&lines, 18) - 4
    );
}

#[kramli_test_macros::test]
fn mixed_link_previews_remain_visible_and_refresh_without_flapping() {
    let mut app = test_app();
    let owner = item_preview_owner(1);
    let identity = PreviewRequestIdentity {
        generation: 1,
        fingerprint: 7,
    };
    app.link_previews.insert(
        owner.clone(),
        vec![preview(Some(LinkPreviewActionKind::Open))],
    );
    app.pending_link_previews.insert(owner.clone(), identity);
    app.tx
        .send(LoadMessage::LinkPreviews {
            owner: owner.clone(),
            identity,
            previews: vec![
                preview(Some(LinkPreviewActionKind::Open)),
                LinkPreview {
                    resolved: false,
                    action: None,
                    ..preview(None)
                },
            ],
        })
        .unwrap();
    app.drain_load_messages();
    assert_eq!(app.link_previews[&owner].len(), 2);
    assert!(
        !app.link_preview_fingerprints.contains_key(&owner),
        "an unresolved result stays retryable while the other preview remains visible"
    );
    assert!(app.pending_link_previews.is_empty());
}

#[kramli_test_macros::tokio_test]
async fn live_reconciliation_refreshes_calendar_ranges() {
    let (mut app, requests) = app_with_json_responses(vec![
        json!([]),
        json!({"start": "2026-07-06", "end": "2026-08-02", "events": []}),
    ])
    .await;
    app.lists = vec![test_list()];
    app.mode = ViewMode::Calendar;
    app.content_mode = ViewMode::Calendar;
    app.focus = FocusPane::Items;
    app.calendar_view.selected_date = Some(SimpleDate {
        year: 2026,
        month: 7,
        day: 14,
    });
    app.live_refresh_after = Some(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());
    app.flush_live_refreshes();
    assert!(app.calendar_view.loading.is_some());
    for _ in 0..20 {
        app.drain_load_messages();
        tokio::task::yield_now().await;
    }
    let requests = requests.await.expect("live refresh requests");
    assert!(requests
        .iter()
        .any(|request| request.starts_with("GET /api/lists/1/items")));
    assert!(requests
        .iter()
        .any(|request| request.starts_with("GET /api/calendar/range?")));
}

#[kramli_test_macros::test]
fn status_messages_use_a_dedicated_header_instead_of_the_footer() {
    let mut app = test_app();
    app.beta_consent_pending = false;
    app.lists = vec![test_list()];
    app.items = vec![sample_item(1, "Milk")];
    app.items_cache.insert(1, app.items.clone());
    app.status = Some("Saved without changing the title".into());

    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();
    let header: String = (0..120)
        .map(|x| buffer.cell((x, 0)).unwrap().symbol())
        .collect();
    assert!(header
        .trim_end()
        .ends_with("Saved without changing the title"));
    assert_eq!(buffer.cell((0, 1)).unwrap().symbol(), "k");
    for y in 26..30 {
        let row: String = (0..120)
            .map(|x| buffer.cell((x, y)).unwrap().symbol())
            .collect();
        assert!(!row.contains("Saved without changing the title"));
    }

    app.status = Some("A notice that is longer than the available status row".into());
    let mut narrow = Terminal::new(ratatui::backend::TestBackend::new(30, 12)).unwrap();
    narrow.draw(|frame| draw_ui(frame, &mut app)).unwrap();
    let buffer = narrow.backend().buffer();
    let header: String = (0..30)
        .map(|x| buffer.cell((x, 0)).unwrap().symbol())
        .collect();
    assert_eq!(header.trim(), "A notice that is longer than");
    assert_eq!(UnicodeWidthStr::width(header.as_str()), 30);
    for y in 8..12 {
        let row: String = (0..30)
            .map(|x| buffer.cell((x, y)).unwrap().symbol())
            .collect();
        assert!(!row.contains("A notice"));
    }
}

#[kramli_test_macros::test]
fn sidebar_has_one_heading_without_a_redundant_type_or_count_row() {
    crate::i18n::set_locale("de");
    let mut app = test_app();
    app.beta_consent_pending = false;
    app.lists = vec![serde_json::from_value(json!({
        "id": 1,
        "name": "Groceries",
        "item_count": 10,
        "done_count": 3
    }))
    .unwrap()];
    app.selected_list = 0;
    app.profile_name = Some("Test profile".into());

    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(30, 12)).unwrap();
    terminal
        .draw(|frame| draw_lists_panel(frame, &mut app, Rect::new(0, 0, 30, 12)))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = (0..12)
        .map(|y| {
            (0..30)
                .map(|x| buffer.cell((x, y)).unwrap().symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>();

    assert_eq!(tr("label-lists"), "Liste:");
    assert!(rows[0].contains(&tr("label-lists")));
    assert!(rows[0].contains("Groceries"));
    assert!(rows[1..].iter().all(|row| !row.contains(&tr("view-list"))));
    assert!(!rows.iter().any(|row| row.contains("Liste · 1")));
    assert!(
        rows[1..].iter().any(|row| row.contains("7/10")),
        "per-list count missing from rendered sidebar:\n{}",
        rows.join("\n")
    );
    assert_eq!(profile_panel_height(), 3);
    assert_eq!(list_panel_rows_area(Rect::new(0, 0, 30, 12)).y, 3);
    crate::i18n::set_locale("en");
}

#[kramli_test_macros::tokio_test]
async fn sidebar_mouse_targets_follow_the_removed_count_row() {
    let (mut app, requests) = app_with_json_responses(vec![json!([])]).await;
    app.beta_consent_pending = false;
    app.lists = vec![
        test_shopping_list(1, "One", None, Some(1), None, false),
        test_shopping_list(2, "Two", None, Some(1), None, false),
    ];
    let lists = Rect::new(0, 0, 30, 12);
    let rows = list_panel_rows_area(lists);
    let target_row = list_panel_rows(&app.lists)
        .iter()
        .position(|row| row.list_index == Some(1))
        .expect("second list should have a visible row");
    app.handle_list_panel_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rows.x,
            row: rows.y + target_row as u16,
            modifiers: KeyModifiers::empty(),
        },
        lists,
        true,
    );
    assert_eq!(app.selected_list, 1);
    assert_eq!(app.mode, ViewMode::List);
    assert_eq!(app.focus, FocusPane::Items);
    drop(app);
    assert_eq!(
        requests.await.unwrap(),
        vec!["GET /api/lists/2/items HTTP/1.1"]
    );
}

#[kramli_test_macros::test]
fn sidebar_marquee_changes_only_the_selected_title_and_keeps_row_suffixes() {
    let mut app = test_app();
    app.beta_consent_pending = false;
    app.lists = vec![
        serde_json::from_value(json!({
            "id": 1, "name": "A very long archived title", "archived": true,
            "item_count": 5, "done_count": 2
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "id": 2, "name": "Short", "item_count": 1, "done_count": 0
        }))
        .unwrap(),
    ];
    app.marquee_now = Some(Instant::now());
    let area = Rect::new(0, 0, 30, 12);
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(30, 12)).unwrap();
    terminal
        .draw(|frame| draw_lists_panel(frame, &mut app, area))
        .unwrap();
    let before = terminal_text(&terminal);
    assert!(before.contains("3/5"));
    assert!(before.contains("Short"));
    assert!(before.contains('A'));

    app.marquee_now = Some(app.marquee_now.unwrap() + Duration::from_millis(1_440));
    terminal
        .draw(|frame| draw_lists_panel(frame, &mut app, area))
        .unwrap();
    let after = terminal_text(&terminal);
    assert_ne!(
        before, after,
        "the selected title scrolls after its start pause"
    );
    assert!(
        after.contains("3/5"),
        "the selected row count does not scroll"
    );
    assert!(
        after.contains('A'),
        "the archive marker remains on the selected row"
    );
    assert!(
        after.contains("Short"),
        "the unselected row remains unchanged"
    );
    assert!(app.selected_list_title_needs_marquee());
}

#[kramli_test_macros::tokio_test]
async fn shared_list_can_be_left_after_confirmation_without_changing_other_caches() {
    let (mut app, requests) = app_with_json_responses(vec![json!({"ok": true})]).await;
    app.lists = vec![test_shopping_list(7, "Shared", None, None, None, false)];
    app.items_cache.insert(7, vec![sample_item(8, "Task")]);
    app.items_cache.insert(9, vec![sample_item(9, "Other")]);
    app.confirmation = Some(interaction::ConfirmationKind::LeaveList {
        list_id: 7,
        name: "Shared".into(),
    });
    assert!(app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())));
    assert!(app.confirmation.is_none());
    app.settle_operation(app.next_operation_id).await.unwrap();
    assert!(app.lists.is_empty());
    assert!(!app.items_cache.contains_key(&7));
    assert!(app.items_cache.contains_key(&9));
    assert_eq!(app.status, Some(tr("cli-list-left")));
    assert_eq!(
        requests.await.unwrap(),
        vec!["POST /api/lists/7/leave HTTP/1.1"]
    );
}

#[kramli_test_macros::test]
fn item_notes_use_the_notepad_markdown_renderer() {
    let mut app = test_app();
    app.lists = vec![test_list()];
    let mut item = sample_item(1, "Task");
    item.notes = Some("# Plan\n\n- **bold**\n- `code`\n\n[guide](https://example.com)".into());
    app.items = vec![item];
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| draw_item_detail(frame, &mut app, frame.area()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text = terminal_text(&terminal);
    assert!(text.contains("Plan"));
    assert!(text.contains("• bold"));
    assert!(text.contains("code"));
    assert!(text.contains("guide (https://example.com)"));
    assert!(!text.contains("# Plan"));
    assert!(!text.contains("**bold**"));
    assert!(!text.contains("[guide]"));
    let heading = buffer
        .content()
        .iter()
        .find(|cell| cell.symbol() == "P" && cell.fg == theme::accent())
        .expect("Markdown heading cell");
    assert_eq!(heading.fg, theme::accent());
}

#[kramli_test_macros::tokio_test]
async fn cached_detail_images_decode_off_the_input_path_and_ignore_stale_selections() {
    let source = "https://example.test/cached.png";
    let (mut app, requests) = app_with_json_responses(Vec::new()).await;
    app.lists = vec![test_list()];
    let mut item = sample_item(1, "Cached image");
    item.image_url = Some(source.into());
    app.items = vec![item.clone()];
    app.set_inline_images_enabled(true);
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(2, 2)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    app.image_cache.insert(source.into(), bytes.into_inner());
    app.refresh_selected_image_background();
    assert!(app.detail_image.is_none());
    assert_eq!(app.pending_decoded_image.as_deref(), Some(source));
    app.refresh_selected_image_background();
    assert_eq!(
        app.pending_decoded_image.as_deref(),
        Some(source),
        "the same cached image must not be decoded twice"
    );
    app.items[0].image_url = Some("https://example.test/other.png".into());
    app.apply_decoded_image_result(source.into(), Ok(DynamicImage::new_rgba8(2, 2)));
    assert!(
        app.detail_image.is_none(),
        "stale decode must not replace the new selection"
    );
    assert!(requests.await.unwrap().is_empty());
}

#[kramli_test_macros::tokio_test]
async fn cached_detail_images_render_without_another_download_and_bad_refresh_keeps_cache() {
    let source = "https://example.test/detail.png";
    let (mut app, requests) = app_with_json_responses(Vec::new()).await;
    let mut item = sample_item(1, "Image");
    item.image_url = Some(source.into());
    app.lists = vec![test_list()];
    app.items = vec![item];
    app.set_inline_images_enabled(true);
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(2, 2)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let bytes = bytes.into_inner();
    app.image_cache.insert(source.into(), bytes);
    app.refresh_selected_image_background();
    assert!(app.detail_image.is_none());
    assert!(app.pending_detail_image.is_none());
    assert!(app.decoded_image_cache.is_empty());
    for _ in 0..100 {
        app.drain_load_messages();
        if app.detail_image.is_some() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(app.detail_image.is_some());
    assert!(!app.decoded_image_cache.is_empty());
    assert!(requests.await.unwrap().is_empty());

    app.pending_detail_image = Some(source.into());
    app.detail_image = None;
    app.apply_detail_image_result(source.into(), Ok(Vec::new()));
    assert!(app.detail_image.is_none());
    assert!(app.image_cache.contains_key(source));
    app.refresh_selected_image_background();
    assert!(app.detail_image.is_some());
}

#[kramli_test_macros::test]
fn profile_palette_invalidates_old_icon_colors_without_accepting_stale_results() {
    let mut app = test_app();
    let old_color = app.theme_icon_color.clone();
    app.pending_list_icons
        .insert("cart".into(), old_color.clone());
    app.failed_list_icons.insert("cart".into());
    app.apply_theme_preferences(theme::ThemePreferences {
        theme_preference: Some("dark".into()),
        accent_color: Some("3b82f6".into()),
    });
    assert_ne!(app.theme_icon_color, old_color);
    assert!(app.failed_list_icons.is_empty());
    assert_eq!(SELECTED_BG(), Color::Rgb(0x3b, 0x82, 0xf6));

    app.pending_list_icons
        .insert("cart".into(), old_color.clone());
    app.pending_list_icons
        .insert("cart".into(), app.theme_icon_color.clone());
    app.apply_list_icon_result("cart".into(), old_color, Ok(DynamicImage::new_rgba8(2, 2)));
    assert!(app.pending_list_icons.contains_key("cart"));
    assert!(app.list_icon_images.is_empty());
}

#[kramli_test_macros::tokio_test]
async fn event_loop_idle_turn_is_followed_by_a_real_io_error() {
    let mut app = test_app();
    app.beta_consent_pending = false;
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(60, 12)).unwrap();
    let polls = std::cell::Cell::new(0);
    let error = run_event_loop_with_io(
        &mut terminal,
        &mut app,
        |_| {
            polls.set(polls.get() + 1);
            if polls.get() == 1 {
                Ok(false)
            } else {
                Err("poll stopped".into())
            }
        },
        || panic!("idle turns must not read an event"),
    )
    .await
    .unwrap_err();
    assert_eq!(error, "poll stopped");
    assert_eq!(polls.get(), 2);
}

#[kramli_test_macros::test]
fn pending_toggle_spinner_uses_the_checkbox_cell_and_animates_without_layout_changes() {
    let mut app = test_app();
    app.lists = vec![test_list()];
    app.items = vec![sample_item(1, "First")];
    app.toggle_generations.insert(1, 1);
    app.toggle_started_at
        .insert(1, Instant::now() - Duration::from_millis(90));
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(60, 16)).unwrap();
    terminal
        .draw(|frame| draw_list_mode(frame, &mut app, frame.area()))
        .unwrap();
    let first = terminal_text(&terminal);
    assert!(first.contains('⠙'), "{first}");
    assert!(!first.contains("[ ]"), "{first}");
    app.toggle_started_at
        .insert(1, Instant::now() - Duration::from_millis(170));
    terminal
        .draw(|frame| draw_list_mode(frame, &mut app, frame.area()))
        .unwrap();
    let second = terminal_text(&terminal);
    assert!(second.contains('⠹'), "{second}");
    assert_eq!(first.len(), second.len());
    assert_eq!(first.find("First"), second.find("First"));
}

#[kramli_test_macros::tokio_test]
async fn refreshed_items_keep_pending_toggle_and_selection_identity() {
    let mut app = test_app();
    app.lists = vec![test_list()];
    app.items = vec![sample_item(1, "first"), sample_item(2, "second")];
    app.items_cache.insert(1, app.items.clone());
    app.toggle_generations.insert(1, 1);
    app.pending_operations.insert(
        4,
        operations::PendingOperation {
            editor: None,
            list_id: Some(1),
            before_items: None,
            toggle: Some(operations::PendingToggle {
                item_id: 1,
                previous_done: false,
                generation: 1,
            }),
        },
    );
    app.selected_item = 1;
    app.items_generations.insert(1, 3);
    app.apply_items_result(
        3,
        1,
        Ok(vec![
            serde_json::from_value(
                json!({"id": 1, "list_id": 1, "text": "first", "notes": "fresh", "is_done": false}),
            )
            .unwrap(),
            serde_json::from_value(
                json!({"id": 2, "list_id": 1, "text": "second", "is_done": true}),
            )
            .unwrap(),
        ]),
    );
    assert_eq!(app.selected_item, 1);
    assert_eq!(app.items[0].is_done, Some(true));
    assert_eq!(app.items[0].notes.as_deref(), Some("fresh"));
    assert_eq!(app.items[1].is_done, Some(true));
    assert_eq!(app.lists[0].done_count, Some(2));
}

#[kramli_test_macros::test]
fn live_toggle_event_does_not_override_pending_toggle() {
    let mut app = test_app();
    app.lists = vec![test_list()];
    app.items = vec![sample_item(1, "first")];
    app.items[0].is_done = Some(true);
    app.items_cache.insert(1, app.items.clone());
    app.toggle_generations.insert(1, 1);
    app.apply_live_items(
        1,
        None,
        Some(1),
        Vec::new(),
        "item:toggled",
        &json!({"is_done": false, "progress": "Done"}),
    );
    assert_eq!(app.items[0].is_done, Some(true));
    assert_eq!(app.items[0].progress.as_deref(), Some("Done"));
    app.toggle_generations.clear();
    app.apply_live_items(
        1,
        None,
        Some(1),
        Vec::new(),
        "item:toggled",
        &json!({"is_done": false}),
    );
    assert_eq!(app.items[0].is_done, Some(false));
}
