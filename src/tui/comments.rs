//! Comment browsing and confirmed deletion for the terminal UI.

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use super::interaction::ConfirmationKind;
use super::operations::OperationResult;
use super::*;

#[derive(Clone, Debug, Default)]
pub(crate) struct CommentBrowserState {
    pub(crate) item_id: i64,
    pub(crate) selected: usize,
}

impl App {
    pub(crate) fn open_comment_browser(&mut self) -> Result<(), String> {
        if !self.task_mutation_allowed() {
            return Ok(());
        }
        let Some(item_id) = self.selected_item().map(|item| item.id) else {
            self.status = Some(tr("output-no-items"));
            return Ok(());
        };
        self.comment_browser = Some(CommentBrowserState {
            item_id,
            selected: self
                .comments_cache
                .get(&item_id)
                .map_or(0, |comments| comments.len().saturating_sub(1)),
        });
        self.invalidate_comment_requests(item_id);
        self.load_comments_for_selected_item();
        Ok(())
    }

    pub(crate) fn close_comment_browser(&mut self) {
        self.comment_browser = None;
    }

    pub(crate) fn reconcile_comment_count(&mut self, item_id: i64) {
        let count = self.comments_cache.get(&item_id).map_or(0, Vec::len) as i64;
        for items in self
            .items_cache
            .values_mut()
            .chain(std::iter::once(&mut self.items))
        {
            if let Some(item) = items.iter_mut().find(|item| item.id == item_id) {
                item.comment_count = Some(count);
            }
        }
        self.mark_cache_dirty();
    }

    pub(crate) fn handle_comment_browser_key(&mut self, key: KeyEvent) {
        let Some(browser) = self.comment_browser.as_mut() else {
            return;
        };
        let count = self
            .comments_cache
            .get(&browser.item_id)
            .map_or(0, Vec::len);
        match key.code {
            KeyCode::Esc => self.close_comment_browser(),
            KeyCode::Up => browser.selected = browser.selected.saturating_sub(1),
            KeyCode::Down => {
                browser.selected = (browser.selected + 1).min(count.saturating_sub(1));
            }
            KeyCode::Char('a') | KeyCode::Char('c') => {
                let item_id = browser.item_id;
                let _ = self.open_comment_editor_for_item(item_id);
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                let Some(comment) = self
                    .comments_cache
                    .get(&browser.item_id)
                    .and_then(|comments| comments.get(browser.selected))
                else {
                    return;
                };
                self.confirmation = Some(ConfirmationKind::DeleteComment {
                    item_id: browser.item_id,
                    comment_id: comment.id,
                    text: comment.text.clone().unwrap_or_default(),
                });
            }
            _ => {}
        }
    }

    pub(crate) fn start_comment_delete(&mut self, item_id: i64, comment_id: i64) {
        self.invalidate_comment_requests(item_id);
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = api
                .delete(&format!("/items/{item_id}/comments/{comment_id}"))
                .await;
            OperationResult::CommentDeleted {
                item_id,
                comment_id,
                result,
            }
        });
    }

    pub(crate) fn apply_comment_deleted(&mut self, item_id: i64, comment_id: i64) {
        if let Some(comments) = self.comments_cache.get_mut(&item_id) {
            comments.retain(|comment| comment.id != comment_id);
        }
        self.reconcile_comment_count(item_id);
        if let Some(browser) = self
            .comment_browser
            .as_mut()
            .filter(|browser| browser.item_id == item_id)
        {
            browser.selected = browser.selected.min(
                self.comments_cache
                    .get(&item_id)
                    .map_or(0, Vec::len)
                    .saturating_sub(1),
            );
        }
        self.invalidate_item_link_previews(item_id);
        self.load_link_previews_for_selected_item();
        self.set_status_text(tr("cli-comment-deleted"));
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CommentBrowserLayout {
    outer: Rect,
    pub(crate) comments: Rect,
}

pub(crate) fn comment_browser_layout(area: Rect) -> CommentBrowserLayout {
    let (outer, inner) = centered_popup(area, 72, 90, 20, 32);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(2)])
        .split(inner);
    let comments = rows[0];
    CommentBrowserLayout { outer, comments }
}

pub(crate) fn comment_delete_area(comments: Rect, selected: usize, count: usize) -> Rect {
    if count == 0 {
        return Rect::default();
    }
    let start = selected
        .saturating_add(1)
        .saturating_sub(comments.height as usize);
    Rect::new(
        comments.right().saturating_sub(10),
        comments.y + selected.saturating_sub(start) as u16,
        9.min(comments.width),
        1.min(comments.height),
    )
}

impl App {
    pub(crate) fn handle_comment_browser_mouse(&mut self, mouse: MouseEvent, area: Rect) {
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return;
        }
        let layout = comment_browser_layout(area);
        if !rect_contains(layout.outer, mouse.column, mouse.row) {
            self.close_comment_browser();
            return;
        }
        if !rect_contains(layout.comments, mouse.column, mouse.row) {
            return;
        }
        let Some(browser) = self.comment_browser.as_mut() else {
            return;
        };
        let Some(comments) = self.comments_cache.get(&browser.item_id) else {
            return;
        };
        let visible = layout.comments.height as usize;
        let start = browser.selected.saturating_add(1).saturating_sub(visible);
        let index = start + mouse.row.saturating_sub(layout.comments.y) as usize;
        if index >= comments.len() {
            return;
        }
        browser.selected = index;
        let delete = comment_delete_area(layout.comments, browser.selected, comments.len());
        if rect_contains(delete, mouse.column, mouse.row) {
            let comment = &comments[index];
            self.confirmation = Some(ConfirmationKind::DeleteComment {
                item_id: browser.item_id,
                comment_id: comment.id,
                text: comment.text.clone().unwrap_or_default(),
            });
        }
    }
}

pub(crate) fn draw_comment_browser(frame: &mut Frame<'_>, app: &App) {
    let Some(browser) = app.comment_browser.as_ref() else {
        return;
    };
    let layout = comment_browser_layout(frame.area());
    let outer = layout.outer;
    frame.render_widget(Clear, outer);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(ACCENT()))
            .title(tr("label-comments")),
        outer,
    );
    let rows = [
        layout.comments,
        Rect::new(
            layout.comments.x,
            layout.comments.bottom(),
            layout.comments.width,
            2,
        ),
    ];
    let Some(comments) = app.comments_cache.get(&browser.item_id) else {
        frame.render_widget(
            Paragraph::new(tr("tui-focus-loading")).wrap(Wrap { trim: true }),
            rows[0],
        );
        frame.render_widget(
            Paragraph::new(tr("tui-comments-controls"))
                .style(Style::default().fg(MUTED_TEXT()))
                .wrap(Wrap { trim: true }),
            rows[1],
        );
        return;
    };
    if comments.is_empty() {
        frame.render_widget(
            Paragraph::new(tr("tui-comments-empty")).wrap(Wrap { trim: true }),
            rows[0],
        );
    } else {
        let visible = rows[0].height as usize;
        let selected = browser.selected.min(comments.len().saturating_sub(1));
        let start = selected.saturating_add(1).saturating_sub(visible);
        let lines = comments
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
            .map(|(index, comment)| {
                let author = comment
                    .user_name
                    .as_deref()
                    .or(comment.user_email.as_deref())
                    .unwrap_or("?");
                let text = comment.text.as_deref().unwrap_or_default();
                Line::from(vec![
                    Span::styled(
                        if index == selected { "› " } else { "  " },
                        Style::default().fg(ACCENT()),
                    ),
                    Span::styled(
                        format!("{author}: "),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(text),
                ])
                .style(if index == selected {
                    Style::default().bg(SELECTED_BG()).fg(SELECTED_FG())
                } else {
                    Style::default()
                })
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rows[0]);
    }
    let browser = app.comment_browser.as_ref().unwrap();
    if let Some(comments) = app
        .comments_cache
        .get(&browser.item_id)
        .filter(|comments| !comments.is_empty())
    {
        let delete = comment_delete_area(layout.comments, browser.selected, comments.len());
        let label = interaction::fit_display_cell(
            &format!(" {} ", tr("tui-footer-delete")),
            delete.width as usize,
        );
        frame.render_widget(
            Paragraph::new(label).style(Style::default().fg(Color::Rgb(255, 133, 126))),
            delete,
        );
    }
    frame.render_widget(
        Paragraph::new(tr("tui-comments-controls"))
            .style(Style::default().fg(MUTED_TEXT()))
            .wrap(Wrap { trim: true }),
        rows[1],
    );
}
