use super::tests::{app_with_json_responses, sample_item, terminal_text, test_app, test_list};
use super::*;
use serde_json::json;

#[kramli_test_macros::tokio_test]
async fn comment_browser_adds_and_deletes_with_confirmation_and_updates_counts() {
    let (mut app, requests) = app_with_json_responses(vec![
        json!([{"id": 1, "text": "Existing", "user_name": "Ada"}]),
        json!({"id": 2, "text": "Added", "user_name": "Ada"}),
        json!({"ok": true}),
    ])
    .await;
    app.lists = vec![test_list()];
    let item = sample_item(1, "Task");
    app.items = vec![item.clone()];
    app.items_cache.insert(1, app.items.clone());
    app.open_comment_browser().unwrap();
    let message = tokio::time::timeout(Duration::from_secs(2), app.rx.recv())
        .await
        .expect("comment request should finish")
        .expect("comment channel should remain open");
    let LoadMessage::Comments {
        item_id,
        generation,
        result,
    } = message
    else {
        panic!("expected initial comments response");
    };
    app.apply_comments_result(item_id, generation, result);
    assert_eq!(app.comments_cache.get(&1).map(Vec::len), Some(1));
    assert_eq!(app.comment_browser.as_ref().unwrap().selected, 0);

    app.handle_comment_browser_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty()));
    assert!(app.comment_browser.is_some());
    app.editor.as_mut().unwrap().text = "Added".into();
    app.start_save_editor().unwrap();
    let add_operation = app.next_operation_id;
    app.settle_operation(add_operation).await.unwrap();
    assert_eq!(app.comments_cache.get(&1).map(Vec::len), Some(2));
    assert_eq!(app.items[0].comment_count, Some(2));

    app.open_comment_browser().unwrap();
    app.handle_comment_browser_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()));
    app.handle_comment_browser_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::empty()));
    assert!(matches!(
        app.confirmation,
        Some(interaction::ConfirmationKind::DeleteComment {
            item_id: 1,
            comment_id: 2,
            ..
        })
    ));
    app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    let operation_id = app.next_operation_id;
    app.settle_operation(operation_id).await.unwrap();
    assert_eq!(app.comments_cache.get(&1).map(Vec::len), Some(1));
    assert_eq!(app.items[0].comment_count, Some(1));
    assert_eq!(app.status, Some(tr("cli-comment-deleted")));

    let requests = requests.await.unwrap();
    assert_eq!(requests[0], "GET /api/items/1/comments HTTP/1.1");
    assert_eq!(requests[1], "POST /api/items/1/comments HTTP/1.1");
    assert_eq!(requests[2], "DELETE /api/items/1/comments/2 HTTP/1.1");
}

#[kramli_test_macros::tokio_test]
async fn comment_browser_empty_and_failed_deletion_leave_content_unchanged() {
    let (mut app, requests) = app_with_json_responses(vec![json!([])]).await;
    app.lists = vec![test_list()];
    app.items = vec![sample_item(1, "Task")];
    app.open_comment_browser().unwrap();
    for _ in 0..20 {
        app.drain_load_messages();
        tokio::task::yield_now().await;
    }
    app.handle_comment_browser_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::empty()));
    assert!(app.confirmation.is_none());
    app.handle_comment_browser_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
    assert!(app.comment_browser.is_none());

    app.comments_cache.insert(
        1,
        vec![serde_json::from_value(json!({"id": 9, "text": "Keep"})).unwrap()],
    );
    app.comment_browser = Some(comments::CommentBrowserState {
        item_id: 1,
        selected: 0,
    });
    app.handle_comment_browser_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::empty()));
    app.handle_confirmation_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::empty()));
    assert_eq!(app.comments_cache.get(&1).map(Vec::len), Some(1));
    assert!(requests.await.unwrap().len() == 1);
}

#[kramli_test_macros::test]
fn comment_browser_renders_authors_text_and_controls() {
    let mut app = test_app();
    app.comments_cache.insert(
        1,
        vec![serde_json::from_value(
            json!({"id": 1, "text": "Readable comment", "user_name": "Ada"}),
        )
        .unwrap()],
    );
    app.comment_browser = Some(comments::CommentBrowserState {
        item_id: 1,
        selected: 0,
    });
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| comments::draw_comment_browser(frame, &app))
        .unwrap();
    let text = terminal_text(&terminal);
    assert!(text.contains("Ada: Readable comment"));
    assert!(text.contains(&tr("tui-comments-controls")));
}

#[kramli_test_macros::tokio_test]
async fn comment_editor_targets_the_selected_item_and_stale_reads_cannot_restore_deletions() {
    let (mut app, requests) = app_with_json_responses(vec![
        json!({"id": 90, "text": "Correct item", "user_name": "Ada"}),
        json!({"ok": true}),
    ])
    .await;
    app.lists = vec![test_list()];
    app.items = vec![sample_item(7, "Task")];
    app.items_cache.insert(1, app.items.clone());
    app.comment_browser = Some(comments::CommentBrowserState {
        item_id: 7,
        selected: 0,
    });
    app.handle_comment_browser_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty()));
    assert_eq!(app.editor.as_ref().unwrap().item_id, Some(7));
    app.editor.as_mut().unwrap().text = "Correct item".into();
    app.start_save_editor().unwrap();
    app.settle_next_operation().await.unwrap();
    assert!(app.comment_browser.is_some());
    assert_eq!(app.items_cache[&1][0].comment_count, Some(1));

    app.comments_cache.insert(
        7,
        vec![serde_json::from_value(json!({"id": 90, "text": "Correct item"})).unwrap()],
    );
    let generation_before_delete = app.comment_generations[&7];
    app.handle_comment_browser_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::empty()));
    app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    let delete_operation = app.next_operation_id;
    app.settle_operation(delete_operation).await.unwrap();
    app.apply_comments_result(
        7,
        generation_before_delete,
        Ok(vec![serde_json::from_value(
            json!({"id": 90, "text": "Stale"}),
        )
        .unwrap()]),
    );
    assert!(app.comments_cache[&7].is_empty());
    assert_eq!(app.items_cache[&1][0].comment_count, Some(0));
    let requests = requests.await.unwrap();
    assert_eq!(requests[0], "POST /api/items/7/comments HTTP/1.1");
    assert_eq!(requests[1], "DELETE /api/items/7/comments/90 HTTP/1.1");
}

#[kramli_test_macros::test]
fn comment_browser_mouse_selects_and_requires_confirmation_for_delete_target() {
    let mut app = test_app();
    app.comments_cache.insert(
        7,
        vec![
            serde_json::from_value(json!({"id": 1, "text": "First"})).unwrap(),
            serde_json::from_value(json!({"id": 2, "text": "Second"})).unwrap(),
        ],
    );
    app.comment_browser = Some(comments::CommentBrowserState {
        item_id: 7,
        selected: 1,
    });
    let area = Rect::new(0, 0, 100, 30);
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| comments::draw_comment_browser(frame, &app))
        .unwrap();
    let layout = comments::comment_browser_layout(area);
    let delete = comments::comment_delete_area(layout.comments, 1, 2);
    app.handle_comment_browser_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: delete.x + 1,
            row: delete.y,
            modifiers: KeyModifiers::empty(),
        },
        area,
    );
    assert!(matches!(
        app.confirmation,
        Some(interaction::ConfirmationKind::DeleteComment {
            item_id: 7,
            comment_id: 2,
            ..
        })
    ));
}
