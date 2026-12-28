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
