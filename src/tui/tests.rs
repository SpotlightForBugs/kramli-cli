use super::*;
use crate::live_sync::LiveEvent;
use serde_json::json;

pub(crate) use super::existing_tests::{sample_item, test_app, test_list};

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
