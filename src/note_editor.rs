//! Quill-style rich-text note editor with mouse and standard keyboard controls.

use std::collections::VecDeque;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, StatefulImage};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::i18n::tr;
use crate::mentions::{matching_members, MentionCandidate, MentionCompletionState};
use crate::mermaid::MermaidRenderer;
use crate::note::{ConflictHunk, NoteDocument, QuillBlockStyle, QuillLine, QuillRun};
use crate::tui::theme::{
    accent as ACCENT, muted_text as MUTED, selected_bg as SELECTED_BG, selected_fg as SELECTED_FG,
};
const HISTORY_LIMIT: usize = 128;
const MERMAID_IMAGE_ROWS: usize = 12;
const TOOLBAR_BUTTONS: &[ToolbarButton] = &[
    ToolbarButton::Bold,
    ToolbarButton::Italic,
    ToolbarButton::Underline,
    ToolbarButton::Heading1,
    ToolbarButton::Heading2,
    ToolbarButton::Bullet,
    ToolbarButton::Ordered,
    ToolbarButton::Quote,
    ToolbarButton::Code,
    ToolbarButton::Link,
];
const TOOLBAR_BUTTON_WIDTH: u16 = 5;
const EDITOR_CONTENT_TOP: u16 = 2;
const EDITOR_CONTENT_LEFT: u16 = 1;
const EDITOR_TOOLBAR_FROM_BOTTOM: u16 = 2;

#[derive(Clone, Copy)]
struct EditorLayout {
    content: Rect,
    toolbar: Rect,
    status: Rect,
}

fn editor_layout(area: Rect) -> EditorLayout {
    let toolbar_y = area.bottom().saturating_sub(EDITOR_TOOLBAR_FROM_BOTTOM + 1);
    EditorLayout {
        content: Rect::new(
            area.x,
            area.y.saturating_add(EDITOR_CONTENT_TOP).min(area.bottom()),
            area.width,
            toolbar_y.saturating_sub(area.y.saturating_add(EDITOR_CONTENT_TOP)),
        ),
        toolbar: Rect::new(
            area.x,
            toolbar_y,
            area.width,
            u16::from(toolbar_y < area.bottom()),
        ),
        status: Rect::new(
            area.x,
            area.bottom().saturating_sub(EDITOR_TOOLBAR_FROM_BOTTOM),
            area.width,
            EDITOR_TOOLBAR_FROM_BOTTOM.min(area.height),
        ),
    }
}

fn toolbar_hit_areas(area: Rect) -> Vec<(Rect, ToolbarButton)> {
    let toolbar = editor_layout(area).toolbar;
    let mut x = toolbar.x.saturating_add(1);
    TOOLBAR_BUTTONS
        .iter()
        .copied()
        .map(|button| {
            let rect = Rect::new(x, toolbar.y, TOOLBAR_BUTTON_WIDTH, toolbar.height);
            x = x.saturating_add(TOOLBAR_BUTTON_WIDTH);
            (rect, button)
        })
        .collect()
}

trait TextClipboard {
    fn read(&mut self) -> Option<String>;
    fn write(&mut self, text: &str);
}

#[derive(Default)]
struct SystemClipboard {
    clipboard: Option<Option<arboard::Clipboard>>,
}

impl TextClipboard for SystemClipboard {
    fn read(&mut self) -> Option<String> {
        self.clipboard
            .get_or_insert_with(|| arboard::Clipboard::new().ok())
            .as_mut()?
            .get_text()
            .ok()
    }

    fn write(&mut self, text: &str) {
        if let Some(clipboard) = self
            .clipboard
            .get_or_insert_with(|| arboard::Clipboard::new().ok())
        {
            let _ = clipboard.set_text(text.to_string());
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NoteEditorMode {
    Hybrid,
    Conflict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NoteEditorAction {
    None,
    Save,
    SaveAndClose,
    Close,
    Quit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConflictChoice {
    Local,
    Server,
    Merged,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Snapshot {
    cursor: usize,
    anchor: Option<usize>,
    delta: String,
    insertion_attributes: Option<serde_json::Map<String, serde_json::Value>>,
}

static NEXT_EDITOR_INSTANCE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) struct NoteEditorState {
    pub(crate) list_id: i64,
    pub(crate) instance_id: u64,
    pub(crate) revision: u64,
    pub(crate) document: NoteDocument,
    pub(crate) mode: NoteEditorMode,
    pub(crate) close_after_save: bool,
    pub(crate) conflicts: Vec<ConflictHunk>,
    pub(crate) merged_markdown: Option<String>,
    pub(crate) server_payload: Option<serde_json::Value>,
    pub(crate) status: Option<String>,
    pub(crate) acknowledgement_failed: bool,
    pub(crate) saving: bool,
    pub(crate) save_again: bool,
    pub(crate) pending_operation_id: Option<u64>,
    pub(crate) view_scroll: u16,
    cursor: usize,
    anchor: Option<usize>,
    history: VecDeque<Snapshot>,
    redo: Vec<Snapshot>,
    pending_discard: bool,
    conflict_choice: ConflictChoice,
    toolbar_focus: bool,
    toolbar_selection: usize,
    link_editing: bool,
    link_buffer: String,
    link_cursor: usize,
    clipboard: String,
    system_clipboard: Box<dyn TextClipboard>,
    mouse_selecting: bool,
    toolbar_icons: crate::icon_images::IconImageRenderer,
    mention_members: Vec<MentionCandidate>,
    mention_completion: MentionCompletionState,
    mention_start: Option<usize>,
}

impl NoteEditorState {
    pub(crate) fn new(list_id: i64, document: NoteDocument) -> Self {
        Self {
            list_id,
            instance_id: NEXT_EDITOR_INSTANCE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            revision: 0,
            document,
            mode: NoteEditorMode::Hybrid,
            close_after_save: false,
            conflicts: Vec::new(),
            merged_markdown: None,
            server_payload: None,
            status: None,
            acknowledgement_failed: false,
            saving: false,
            save_again: false,
            pending_operation_id: None,
            view_scroll: 0,
            cursor: 0,
            anchor: None,
            history: VecDeque::new(),
            redo: Vec::new(),
            pending_discard: false,
            conflict_choice: ConflictChoice::Local,
            toolbar_focus: false,
            toolbar_selection: 0,
            link_editing: false,
            link_buffer: String::default(),
            link_cursor: 0,
            clipboard: String::default(),
            system_clipboard: Box::<SystemClipboard>::default(),
            mouse_selecting: false,
            toolbar_icons: crate::icon_images::IconImageRenderer::default(),
            mention_members: Vec::new(),
            mention_completion: MentionCompletionState::default(),
            mention_start: None,
        }
    }

    pub(crate) fn has_mention_prefix(&self) -> bool {
        self.mention_start.is_some()
    }

    pub(crate) fn set_mention_members(&mut self, members: Vec<MentionCandidate>) {
        self.mention_members = members;
        self.update_mention_start();
    }

    fn active_mention(&self) -> Option<(usize, usize, Vec<MentionCandidate>)> {
        if self.mode != NoteEditorMode::Hybrid || self.link_editing || self.toolbar_focus {
            return None;
        }
        let text = self.text();
        let cursor = self
            .text()
            .char_indices()
            .nth(self.cursor)
            .map_or(text.len(), |(index, _)| index);
        let (range, matches) = matching_members(&text, cursor, &self.mention_members)?;
        if self.mention_start != Some(range.start) {
            return None;
        }
        Some((
            range.start,
            range.end,
            matches.into_iter().cloned().collect(),
        ))
    }

    fn handle_mention_key(&mut self, key: KeyEvent) -> Option<NoteEditorAction> {
        let (start, end, matches) = self.active_mention()?;
        let text = self.text();
        let start_char = text[..start].chars().count();
        let end_char = text[..end].chars().count();
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                let length = matches.len() as isize;
                self.mention_completion.selected = (self.mention_completion.selected as isize
                    + if key.code == KeyCode::Up { -1 } else { 1 })
                .rem_euclid(length) as usize;
            }
            KeyCode::Enter | KeyCode::Tab => {
                let candidate =
                    matches.get(self.mention_completion.selected.min(matches.len() - 1))?;
                self.record_history();
                match self.document.insert_mention(
                    start_char,
                    end_char,
                    &candidate.handle,
                    candidate.user_id,
                ) {
                    Ok(cursor) => {
                        self.cursor = cursor;
                        self.anchor = None;
                        self.revision = self.revision.wrapping_add(1);
                        self.close_after_save = false;
                        self.mention_start = None;
                        self.mention_completion.selected = 0;
                        self.status = None;
                    }
                    Err(error) => self.status = Some(error),
                }
            }
            KeyCode::Esc => {
                self.mention_start = None;
                self.mention_completion.selected = 0;
            }
            _ => return None,
        }
        Some(NoteEditorAction::None)
    }

    fn update_mention_start(&mut self) {
        let text = self.text();
        let cursor = text
            .char_indices()
            .nth(self.cursor)
            .map_or(text.len(), |(index, _)| index);
        self.mention_start = crate::mentions::mention_range(&text, cursor).map(|range| range.start);
        self.mention_completion.selected = 0;
    }

    pub(crate) fn text(&self) -> String {
        self.document
            .quill_lines()
            .iter()
            .fold(String::default(), |mut text, line| {
                for run in &line.runs {
                    text.push_str(&run.text);
                }
                if line.has_newline {
                    text.push('\n');
                }
                text
            })
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            cursor: self.cursor,
            anchor: self.anchor,
            delta: self.document.quill_ops_json(),
            insertion_attributes: self.document.collapsed_insertion_attributes().cloned(),
        }
    }

    fn record_history(&mut self) {
        if self.history.back() == Some(&self.snapshot()) {
            return;
        }
        if self.history.len() >= HISTORY_LIMIT {
            self.history.pop_front();
        }
        self.history.push_back(self.snapshot());
        self.redo.clear();
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.document
            .replace_quill_ops_json(&snapshot.delta)
            .unwrap_or_else(|error| self.status = Some(error));
        self.document
            .set_insertion_attributes(snapshot.insertion_attributes);
        self.cursor = snapshot.cursor.min(plain_document_length(&self.document));
        self.anchor = snapshot.anchor;
        self.revision = self.revision.wrapping_add(1);
        self.close_after_save = false;
    }

    fn undo(&mut self) {
        let Some(snapshot) = self.history.pop_back() else {
            return;
        };
        self.redo.push(self.snapshot());
        self.restore(snapshot);
    }

    fn redo(&mut self) {
        let Some(snapshot) = self.redo.pop() else {
            return;
        };
        self.history.push_back(self.snapshot());
        self.restore(snapshot);
    }

    fn selection(&self) -> (usize, usize) {
        self.anchor.map_or((self.cursor, self.cursor), |anchor| {
            (self.cursor.min(anchor), self.cursor.max(anchor))
        })
    }

    fn selected_text(&self) -> String {
        let (start, end) = self.selection();
        self.text()
            .chars()
            .skip(start)
            .take(end.saturating_sub(start))
            .collect()
    }

    fn replace_selection(&mut self, replacement: &str) {
        self.record_history();
        let (start, end) = self.selection();
        let replacement = replacement.replace('\r', "");
        match self.document.apply_quill_edit(
            start,
            end,
            &replacement,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ) {
            Ok(()) => {
                self.cursor = start + replacement.chars().count();
                self.anchor = None;
                self.revision = self.revision.wrapping_add(1);
                self.close_after_save = false;
                self.status = None;
            }
            Err(error) => self.status = Some(error),
        }
    }

    pub(crate) fn paste(&mut self, text: &str) {
        if self.link_editing {
            let text = text.replace('\r', "");
            let index = self
                .link_buffer
                .char_indices()
                .nth(self.link_cursor)
                .map_or(self.link_buffer.len(), |(index, _)| index);
            self.link_buffer.insert_str(index, &text);
            self.link_cursor += text.chars().count();
        } else if self.mode == NoteEditorMode::Hybrid {
            self.replace_selection(text);
        }
    }

    pub(crate) fn copy_selection(&mut self, cut: bool) -> String {
        let text = self.selected_text();
        if !text.is_empty() {
            self.system_clipboard.write(&text);
            self.clipboard.clone_from(&text);
            if cut {
                self.replace_selection("");
            }
        }
        text
    }

    fn paste_system_clipboard(&mut self) {
        let text = self
            .system_clipboard
            .read()
            .unwrap_or_else(|| self.clipboard.clone());
        self.paste(&text);
    }

    fn keep_anchor(&mut self, select: bool) {
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
    }

    fn collapse_selection_for_horizontal_movement(&mut self, select: bool, left: bool) -> bool {
        let (start, end) = self.selection();
        if select || start == end {
            return false;
        }
        self.anchor = None;
        self.cursor = if left { start } else { end };
        true
    }

    fn move_left(&mut self, select: bool, word: bool) {
        if self.collapse_selection_for_horizontal_movement(select, true) {
            return;
        }
        self.keep_anchor(select);
        if word {
            let prefix = self.text().chars().take(self.cursor).collect::<String>();
            let word_prefix = prefix.trim_end_matches(char::is_whitespace);
            self.cursor = word_prefix
                .chars()
                .collect::<Vec<_>>()
                .iter()
                .rposition(|ch| ch.is_whitespace())
                .map_or(0, |index| index + 1);
        } else {
            self.cursor = previous_grapheme_boundary(&self.text(), self.cursor);
        }
    }

    fn move_right(&mut self, select: bool, word: bool) {
        if self.collapse_selection_for_horizontal_movement(select, false) {
            return;
        }
        self.keep_anchor(select);
        let len = plain_document_length(&self.document);
        if word {
            let chars = self.text().chars().collect::<Vec<_>>();
            let mut position = self.cursor;
            while position < len && !chars[position].is_whitespace() {
                position += 1;
            }
            while position < len && chars[position].is_whitespace() {
                position += 1;
            }
            self.cursor = position;
        } else {
            self.cursor = next_grapheme_boundary(&self.text(), self.cursor, len);
        }
    }

    fn line_position(&self) -> (usize, usize) {
        let prefix = self.text().chars().take(self.cursor).collect::<Vec<_>>();
        let row = prefix.iter().filter(|ch| **ch == '\n').count();
        let col = prefix.iter().rev().take_while(|ch| **ch != '\n').count();
        (row, col)
    }

    fn position_for_visual_cell(&self, row: usize, column: usize) -> usize {
        let document = self.document.quill_lines();
        let Some(line) = document.get(row) else {
            return plain_document_length(&self.document);
        };
        let prefix_width = EDITOR_CONTENT_LEFT as usize
            + line_prefix(line).map_or(0, |(prefix, _)| prefix.width() + 2);
        if column < prefix_width {
            return line.start;
        }
        let mut width = prefix_width;
        let mut position = line.start;
        let line_text = self
            .text()
            .chars()
            .skip(line.start)
            .take(line.end - line.start)
            .collect::<String>();
        for grapheme in line_text.graphemes(true) {
            let next_width = width + grapheme_width(grapheme);
            if column < next_width {
                break;
            }
            width = next_width;
            position += grapheme.chars().count();
        }
        position
    }

    fn visual_cursor(&self) -> (usize, usize) {
        let (row, _) = self.line_position();
        let document = self.document.quill_lines();
        let Some(line) = document.get(row) else {
            return (row, 0);
        };
        let visual_row = visual_row_for_source_row(&document, row);
        let prefix = self
            .text()
            .chars()
            .skip(line.start)
            .take(self.cursor.saturating_sub(line.start))
            .collect::<String>();
        let column = EDITOR_CONTENT_LEFT as usize
            + line_prefix(line).map_or(0, |(prefix, _)| prefix.width() + 2)
            + prefix.graphemes(true).map(grapheme_width).sum::<usize>();
        (visual_row, column)
    }

    fn move_vertical(&mut self, down: bool, select: bool) {
        self.keep_anchor(select);
        let (row, _) = self.line_position();
        let document = self.document.quill_lines();
        let (_, col) = self.visual_cursor();
        let visual_row = visual_row_for_source_row(&document, row);
        let mut target = if down {
            visual_row.saturating_add(1)
        } else {
            visual_row.saturating_sub(1)
        };
        let source_row = if down {
            loop {
                let source = source_row_for_visual_row(&document, target);
                if visual_row_for_source_row(&document, source) > visual_row
                    || target >= visual_row + MERMAID_IMAGE_ROWS
                {
                    break source;
                }
                target = target.saturating_add(1);
            }
        } else {
            loop {
                let source = source_row_for_visual_row(&document, target);
                let previous = visual_row_for_source_row(&document, source);
                if previous < visual_row || target == 0 {
                    break source;
                }
                target = target.saturating_sub(1);
            }
        };
        self.cursor = self.position_for_visual_cell(source_row, col);
    }

    fn format_active(&self, button: ToolbarButton) -> bool {
        let (start, end) = self.selection();
        let lines = self.document.quill_lines();
        if start == end {
            if let Some(attributes) = self.document.collapsed_insertion_attributes() {
                if inline_attribute_active(attributes, button) {
                    return true;
                }
            }
            if let Some(target) = block_for_button(button) {
                return lines
                    .get(self.line_position().0)
                    .is_some_and(|line| line.block == target);
            }
            return inline_format_at_position(&lines, start, button);
        }
        if let Some(target) = block_for_button(button) {
            return lines
                .iter()
                .any(|line| line.start < end && line.end >= start && line.block == target);
        }
        lines.iter().any(|line| {
            line.runs
                .iter()
                .any(|run| run.start < end && run.end > start && inline_run_active(run, button))
        })
    }

    fn apply_toolbar(&mut self, button: ToolbarButton) -> NoteEditorAction {
        if button == ToolbarButton::Save {
            return NoteEditorAction::SaveAndClose;
        }
        if button == ToolbarButton::Back {
            return self.request_close();
        }
        if self.mode != NoteEditorMode::Hybrid {
            return NoteEditorAction::None;
        }
        if button.is_block_format() {
            self.apply_block_format(button);
        } else {
            self.apply_inline_format(button);
        }
        NoteEditorAction::None
    }

    fn apply_inline_format(&mut self, button: ToolbarButton) {
        let active = self.format_active(button);
        let (start, end) = self.selection();
        let old_snapshot = self.snapshot();
        let replacement = self
            .text()
            .chars()
            .skip(start)
            .take(end - start)
            .collect::<String>();
        let result = match button {
            ToolbarButton::Bold => self.document.apply_quill_edit(
                start,
                end,
                &replacement,
                Some(!active),
                None,
                None,
                None,
                None,
                None,
                None,
            ),
            ToolbarButton::Italic => self.document.apply_quill_edit(
                start,
                end,
                &replacement,
                None,
                Some(!active),
                None,
                None,
                None,
                None,
                None,
            ),
            ToolbarButton::Underline => self.document.apply_quill_edit(
                start,
                end,
                &replacement,
                None,
                None,
                Some(!active),
                None,
                None,
                None,
                None,
            ),
            ToolbarButton::Link => {
                if active {
                    self.document.apply_quill_edit(
                        start,
                        end,
                        &replacement,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(String::default()),
                        None,
                    )
                } else {
                    self.link_editing = true;
                    self.link_buffer = self
                        .document
                        .quill_lines()
                        .iter()
                        .flat_map(|line| line.runs.iter())
                        .filter(|run| run.start < end && run.end > start)
                        .find_map(|run| run.link.clone())
                        .unwrap_or_else(|| "https://".to_string());
                    self.link_cursor = self.link_buffer.chars().count();
                    return;
                }
            }
            _ => return,
        };
        if let Err(error) = result {
            self.status = Some(error);
            return;
        }
        if self.document.quill_ops_json() != old_snapshot.delta
            || self.document.collapsed_insertion_attributes()
                != old_snapshot.insertion_attributes.as_ref()
        {
            self.history.push_back(old_snapshot);
            self.redo.clear();
            self.revision = self.revision.wrapping_add(1);
            self.close_after_save = false;
        }
        self.status = None;
    }

    fn apply_block_format(&mut self, button: ToolbarButton) {
        self.record_history();
        let (start, end) = self.selection();
        let Some(target) = block_for_button(button) else {
            return;
        };
        let replacement = self
            .text()
            .chars()
            .skip(start)
            .take(end - start)
            .collect::<String>();
        let matches = if start == end {
            self.document
                .quill_lines()
                .get(self.line_position().0)
                .is_some_and(|line| line.block == target)
        } else {
            self.document
                .quill_lines()
                .iter()
                .any(|line| line.start < end && line.end >= start && line.block == target)
        };
        match self.document.apply_quill_edit(
            start,
            end,
            &replacement,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(if matches {
                QuillBlockStyle::Plain
            } else {
                target
            }),
        ) {
            Ok(()) => {
                self.revision = self.revision.wrapping_add(1);
                self.close_after_save = false;
                self.status = None;
            }
            Err(error) => self.status = Some(error),
        }
    }

    pub(crate) fn apply_merge_outcome(
        &mut self,
        outcome: crate::note::MergeOutcome,
        server: serde_json::Value,
    ) {
        self.conflicts = outcome.conflicts;
        self.merged_markdown = outcome.merged_delta.filter(|_| !self.conflicts.is_empty());
        self.server_payload = Some(server);
        if self.conflicts.is_empty() {
            self.refresh_from_document();
        } else {
            self.mode = NoteEditorMode::Conflict;
        }
    }

    pub(crate) fn sync_document(&mut self) {
        self.status = None;
    }

    pub(crate) fn refresh_from_document(&mut self) {
        self.mention_start = None;
        self.mention_completion.selected = 0;
        self.cursor = next_grapheme_boundary(
            &self.text(),
            previous_grapheme_boundary(&self.text(), self.cursor),
            plain_document_length(&self.document),
        );
        self.anchor = None;
        self.mode = NoteEditorMode::Hybrid;
    }

    fn request_close(&mut self) -> NoteEditorAction {
        if self.saving {
            self.close_after_save = true;
            NoteEditorAction::None
        } else if self.document.is_dirty() {
            self.pending_discard = true;
            self.status = Some(tr("note-editor-discard-confirm"));
            NoteEditorAction::None
        } else {
            NoteEditorAction::Close
        }
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> NoteEditorAction {
        if is_plain_control_quit(key) {
            return NoteEditorAction::Quit;
        }
        if self.pending_discard {
            return self.handle_discard_key(key);
        }
        if self.mode == NoteEditorMode::Conflict {
            return self.handle_conflict_key(key);
        }
        if self.link_editing {
            return self.handle_link_key(key);
        }
        if let Some(action) = self.handle_mention_key(key) {
            return action;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            return self.handle_modified_key(key);
        }
        if self.toolbar_focus {
            return self.handle_toolbar_key(key);
        }
        let previous_start = self.mention_start;
        let action = self.handle_document_key(key);
        self.update_mention_start();
        if previous_start != self.mention_start {
            self.mention_completion.selected = 0;
        }
        action
    }

    fn handle_discard_key(&mut self, key: KeyEvent) -> NoteEditorAction {
        match key.code {
            KeyCode::Enter => NoteEditorAction::Close,
            KeyCode::Esc => {
                self.pending_discard = false;
                self.status = None;
                NoteEditorAction::None
            }
            _ => NoteEditorAction::None,
        }
    }

    fn handle_modified_key(&mut self, key: KeyEvent) -> NoteEditorAction {
        let select = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Char('s') => NoteEditorAction::Save,
            KeyCode::Enter => NoteEditorAction::SaveAndClose,
            KeyCode::Char('z') => {
                self.undo();
                NoteEditorAction::None
            }
            KeyCode::Char('y') => {
                self.redo();
                NoteEditorAction::None
            }
            KeyCode::Char('b') => self.apply_toolbar(ToolbarButton::Bold),
            KeyCode::Char('i') => self.apply_toolbar(ToolbarButton::Italic),
            KeyCode::Char('u') => self.apply_toolbar(ToolbarButton::Underline),
            KeyCode::Char('k') => self.apply_toolbar(ToolbarButton::Link),
            KeyCode::Char('x') => {
                self.copy_selection(true);
                NoteEditorAction::None
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::SUPER) => {
                self.copy_selection(false);
                NoteEditorAction::None
            }
            KeyCode::Char('C') if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.copy_selection(false);
                NoteEditorAction::None
            }
            KeyCode::Char('v') => {
                self.paste_system_clipboard();
                NoteEditorAction::None
            }
            KeyCode::Char('a') => {
                self.anchor = Some(0);
                self.cursor = plain_document_length(&self.document);
                NoteEditorAction::None
            }
            KeyCode::Left => {
                self.move_left(select, true);
                NoteEditorAction::None
            }
            KeyCode::Right => {
                self.move_right(select, true);
                NoteEditorAction::None
            }
            KeyCode::BackTab => {
                self.toolbar_focus = true;
                self.toolbar_selection = self
                    .toolbar_selection
                    .checked_sub(1)
                    .unwrap_or_else(|| TOOLBAR_BUTTONS.len() - 1);
                NoteEditorAction::None
            }
            KeyCode::Tab => {
                self.toolbar_focus = true;
                self.toolbar_selection = (self.toolbar_selection + 1) % TOOLBAR_BUTTONS.len();
                NoteEditorAction::None
            }
            _ => NoteEditorAction::None,
        }
    }

    fn handle_toolbar_key(&mut self, key: KeyEvent) -> NoteEditorAction {
        match key.code {
            KeyCode::Left => {
                self.toolbar_selection = self.toolbar_selection.saturating_sub(1);
            }
            KeyCode::Right => {
                self.toolbar_selection =
                    (self.toolbar_selection + 1).min(TOOLBAR_BUTTONS.len() - 1);
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.toolbar_focus = false;
                return self.apply_toolbar(TOOLBAR_BUTTONS[self.toolbar_selection]);
            }
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Esc => self.toolbar_focus = false,
            _ => {}
        }
        NoteEditorAction::None
    }

    fn handle_document_key(&mut self, key: KeyEvent) -> NoteEditorAction {
        let select = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => return self.request_close(),
            KeyCode::BackTab => {
                self.toolbar_focus = true;
                self.toolbar_selection = TOOLBAR_BUTTONS.len() - 1;
            }
            KeyCode::Tab => {
                self.toolbar_focus = true;
                self.toolbar_selection = 0;
            }
            KeyCode::Enter => self.replace_selection("\n"),
            KeyCode::Backspace => self.delete_grapheme(false),
            KeyCode::Delete => self.delete_grapheme(true),
            KeyCode::Left => self.move_left(select, false),
            KeyCode::Right => self.move_right(select, false),
            KeyCode::Up => self.move_vertical(false, select),
            KeyCode::Down => self.move_vertical(true, select),
            KeyCode::Home => {
                self.keep_anchor(select);
                self.cursor -= self.line_position().1;
            }
            KeyCode::End => {
                self.keep_anchor(select);
                let (row, _) = self.line_position();
                self.cursor = self
                    .document
                    .quill_lines()
                    .get(row)
                    .map_or_else(|| plain_document_length(&self.document), |line| line.end);
            }
            KeyCode::PageUp => self.view_scroll = self.view_scroll.saturating_sub(10),
            KeyCode::PageDown => self.view_scroll = self.view_scroll.saturating_add(10),
            KeyCode::Char(ch)
                if !key.modifiers.intersects(
                    KeyModifiers::ALT | KeyModifiers::CONTROL | KeyModifiers::SUPER,
                ) =>
            {
                self.replace_selection(&ch.to_string());
            }
            _ => {}
        }
        NoteEditorAction::None
    }

    fn delete_grapheme(&mut self, forward: bool) {
        if self.selection().0 == self.selection().1 {
            let text = self.text();
            if forward {
                let start = self.cursor;
                let end =
                    next_grapheme_boundary(&text, start, plain_document_length(&self.document));
                self.anchor = Some(start);
                self.cursor = end.min(text.chars().count());
            } else if self.cursor > 0 {
                self.anchor = Some(previous_grapheme_boundary(&text, self.cursor));
            } else {
                return;
            }
        }
        self.replace_selection("");
    }

    fn handle_conflict_key(&mut self, key: KeyEvent) -> NoteEditorAction {
        match key.code {
            KeyCode::Esc => {
                self.pending_discard = true;
                self.status = Some(tr("note-editor-discard-confirm"));
            }
            KeyCode::Tab | KeyCode::Left | KeyCode::Right => {
                self.conflict_choice = match self.conflict_choice {
                    ConflictChoice::Local => ConflictChoice::Server,
                    ConflictChoice::Server if self.merged_markdown.is_some() => {
                        ConflictChoice::Merged
                    }
                    ConflictChoice::Server | ConflictChoice::Merged => ConflictChoice::Local,
                };
            }
            KeyCode::Enter => match self.conflict_choice {
                ConflictChoice::Local => {
                    self.conflicts.clear();
                    self.merged_markdown = None;
                    self.refresh_from_document();
                }
                ConflictChoice::Server => {
                    if let Some(payload) = self.server_payload.clone() {
                        if self.document.choose_server(&payload).is_ok() {
                            self.conflicts.clear();
                            self.merged_markdown = None;
                            self.refresh_from_document();
                        }
                    }
                }
                ConflictChoice::Merged => {
                    if let Some(merged) = self.merged_markdown.clone() {
                        match self.document.replace_quill_ops_json(&merged) {
                            Ok(()) => {
                                self.conflicts.clear();
                                self.merged_markdown = None;
                                self.refresh_from_document();
                            }
                            Err(error) => self.status = Some(error),
                        }
                    }
                }
            },
            _ => {}
        }
        NoteEditorAction::None
    }

    fn handle_link_key(&mut self, key: KeyEvent) -> NoteEditorAction {
        match key.code {
            KeyCode::Esc => {
                self.link_editing = false;
                self.link_buffer.clear();
            }
            KeyCode::Enter => {
                if !self.link_buffer.trim().is_empty() {
                    let url = self.link_buffer.trim().to_string();
                    let (start, end) = self.selection();
                    let old_snapshot = self.snapshot();
                    let replacement = self
                        .text()
                        .chars()
                        .skip(start)
                        .take(end.saturating_sub(start))
                        .collect::<String>();
                    match self.document.apply_quill_edit(
                        start,
                        end,
                        &replacement,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(url),
                        None,
                    ) {
                        Ok(()) => {
                            self.history.push_back(old_snapshot);
                            self.redo.clear();
                            self.revision = self.revision.wrapping_add(1);
                            self.close_after_save = false;
                            self.status = None;
                        }
                        Err(error) => self.status = Some(error),
                    }
                }
                self.link_editing = false;
            }
            KeyCode::Backspace => {
                let start = previous_grapheme_boundary(&self.link_buffer, self.link_cursor);
                let end = self.link_cursor;
                if start < end {
                    let byte_start = char_to_byte(&self.link_buffer, start);
                    let byte_end = char_to_byte(&self.link_buffer, end);
                    self.link_buffer.replace_range(byte_start..byte_end, "");
                    self.link_cursor = start;
                }
            }
            KeyCode::Left => {
                self.link_cursor = previous_grapheme_boundary(&self.link_buffer, self.link_cursor)
            }
            KeyCode::Right => {
                self.link_cursor = next_grapheme_boundary(
                    &self.link_buffer,
                    self.link_cursor,
                    self.link_buffer.chars().count(),
                )
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
            {
                let index = self
                    .link_buffer
                    .char_indices()
                    .nth(self.link_cursor)
                    .map_or(self.link_buffer.len(), |(index, _)| index);
                self.link_buffer.insert(index, ch);
                self.link_cursor += 1;
            }
            _ => {}
        }
        NoteEditorAction::None
    }

    pub(crate) fn handle_mouse(&mut self, mouse: MouseEvent, area: Rect) -> NoteEditorAction {
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.view_scroll = self.view_scroll.saturating_sub(3);
                return NoteEditorAction::None;
            }
            MouseEventKind::ScrollDown => {
                self.view_scroll = self.view_scroll.saturating_add(3);
                return NoteEditorAction::None;
            }
            _ => {}
        }
        let layout = editor_layout(area);
        if mouse.row < layout.content.y
            && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
        {
            if mouse.row == area.y && mouse.column < area.x + 3 {
                return self.apply_toolbar(ToolbarButton::Back);
            }
            if mouse.row == area.y + 1 && mouse.column >= area.right().saturating_sub(6) {
                return self.apply_toolbar(ToolbarButton::Save);
            }
            return NoteEditorAction::None;
        }
        if mouse.row == layout.toolbar.y {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                for (index, (rect, button)) in toolbar_hit_areas(area).into_iter().enumerate() {
                    if rect.contains((mouse.column, mouse.row).into()) {
                        self.toolbar_selection = index;
                        return self.apply_toolbar(button);
                    }
                }
            }
            return NoteEditorAction::None;
        }
        if mouse.row >= layout.status.y {
            return NoteEditorAction::None;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.toolbar_focus = false;
                self.mouse_selecting = true;
                self.cursor = self.mouse_position(mouse, area);
                self.anchor = Some(self.cursor);
            }
            MouseEventKind::Drag(MouseButton::Left) if self.mouse_selecting => {
                self.cursor = self.mouse_position(mouse, area);
            }
            MouseEventKind::Up(MouseButton::Left) => self.mouse_selecting = false,
            _ => {}
        }
        NoteEditorAction::None
    }

    fn mouse_position(&self, mouse: MouseEvent, area: Rect) -> usize {
        let visual_row = mouse.row.saturating_sub(area.y + EDITOR_CONTENT_TOP) as usize
            + self.view_scroll as usize;
        let source_row = source_row_for_visual_row(&self.document.quill_lines(), visual_row);
        self.position_for_visual_cell(source_row, mouse.column.saturating_sub(area.x) as usize)
    }

    fn toolbar_label(&self) -> String {
        TOOLBAR_BUTTONS
            .get(self.toolbar_selection)
            .map_or_else(String::new, |button| button.label())
    }

    fn toolbar_glyph(&self, button: ToolbarButton) -> String {
        button.text_fallback().to_string()
    }

    pub(crate) fn refresh_images(&mut self) {
        let _ = self.toolbar_icons.needs_redraw();
    }

    pub(crate) fn has_pending_images(&mut self) -> bool {
        self.toolbar_icons.needs_redraw()
    }

    fn toolbar_protocol(
        &mut self,
        button: ToolbarButton,
        picker: Option<&Picker>,
        area: Rect,
    ) -> Option<&mut StatefulProtocol> {
        let picker = picker?;
        if !matches!(
            picker.protocol_type(),
            ratatui_image::picker::ProtocolType::Kitty
                | ratatui_image::picker::ProtocolType::Iterm2
                | ratatui_image::picker::ProtocolType::Sixel
        ) {
            return None;
        }
        let color = if self.format_active(button) {
            "#ffffff"
        } else {
            "#92a0b0"
        };
        let key = format!("{}:{color}:{:?}", button.icon(), picker.protocol_type());
        let image = crate::bundled_icons::svg_image(button.icon(), color)?;
        self.toolbar_icons.image(&key, image, picker, area)
    }
}

fn inline_attribute_active(
    attributes: &serde_json::Map<String, serde_json::Value>,
    button: ToolbarButton,
) -> bool {
    match button {
        ToolbarButton::Bold => attributes.get("b") == Some(&serde_json::Value::Bool(true)),
        ToolbarButton::Italic => attributes.get("i") == Some(&serde_json::Value::Bool(true)),
        ToolbarButton::Underline => attributes.get("u") == Some(&serde_json::Value::Bool(true)),
        ToolbarButton::Link => attributes.contains_key("a") || attributes.contains_key("link"),
        _ => false,
    }
}

fn inline_run_active(run: &QuillRun, button: ToolbarButton) -> bool {
    match button {
        ToolbarButton::Bold => run.bold,
        ToolbarButton::Italic => run.italic,
        ToolbarButton::Underline => run.underline,
        ToolbarButton::Link => run.link.is_some(),
        _ => false,
    }
}

fn inline_format_at_position(lines: &[QuillLine], position: usize, button: ToolbarButton) -> bool {
    lines.iter().any(|line| {
        line.runs
            .iter()
            .any(|run| (run.start..=run.end).contains(&position) && inline_run_active(run, button))
    })
}

fn block_for_button(button: ToolbarButton) -> Option<QuillBlockStyle> {
    match button {
        ToolbarButton::Heading1 => Some(QuillBlockStyle::Heading(1)),
        ToolbarButton::Heading2 => Some(QuillBlockStyle::Heading(2)),
        ToolbarButton::Bullet => Some(QuillBlockStyle::Bullet),
        ToolbarButton::Ordered => Some(QuillBlockStyle::Ordered),
        ToolbarButton::Quote => Some(QuillBlockStyle::Quote),
        ToolbarButton::Code => Some(QuillBlockStyle::Code),
        _ => None,
    }
}

fn char_to_byte(text: &str, cursor: usize) -> usize {
    text.char_indices()
        .nth(cursor)
        .map_or(text.len(), |(index, _)| index)
}

fn previous_grapheme_boundary(text: &str, cursor: usize) -> usize {
    let mut offset = 0;
    let mut previous = 0;
    for grapheme in text.graphemes(true) {
        if offset >= cursor {
            break;
        }
        previous = offset;
        offset += grapheme.chars().count();
    }
    if cursor >= text.chars().count() {
        previous
    } else {
        previous.min(cursor)
    }
}

fn next_grapheme_boundary(text: &str, cursor: usize, len: usize) -> usize {
    let mut offset = 0;
    for grapheme in text.graphemes(true) {
        let next = offset + grapheme.chars().count();
        if next > cursor {
            return next.min(len);
        }
        offset = next;
    }
    len
}

fn grapheme_width(grapheme: &str) -> usize {
    UnicodeWidthStr::width(grapheme).max(1)
}

fn plain_document_length(document: &NoteDocument) -> usize {
    document
        .quill_lines()
        .iter()
        .map(|line| {
            line.runs
                .iter()
                .map(|run| run.text.chars().count())
                .sum::<usize>()
                + usize::from(line.has_newline)
        })
        .sum()
}

fn is_plain_control_quit(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::SHIFT)
        && !key.modifiers.contains(KeyModifiers::SUPER)
        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
}

fn native_shortcut_hint(hint: String) -> String {
    if cfg!(target_os = "macos") {
        hint.replace("Ctrl+S", "Cmd+S")
    } else {
        hint
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ToolbarButton {
    Bold,
    Italic,
    Underline,
    Link,
    Heading1,
    Heading2,
    Bullet,
    Ordered,
    Quote,
    Code,
    Back,
    Save,
}

impl ToolbarButton {
    fn is_block_format(self) -> bool {
        matches!(
            self,
            Self::Heading1
                | Self::Heading2
                | Self::Bullet
                | Self::Ordered
                | Self::Quote
                | Self::Code
        )
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Bold => "type-bold",
            Self::Italic => "type-italic",
            Self::Underline => "type-underline",
            Self::Link => "link-45deg",
            Self::Heading1 => "type-h1",
            Self::Heading2 => "type-h2",
            Self::Bullet => "list-ul",
            Self::Ordered => "list-ol",
            Self::Quote => "quote",
            Self::Code => "code-slash",
            Self::Back => "chevron-left",
            Self::Save => "check-lg",
        }
    }

    fn text_fallback(self) -> &'static str {
        match self {
            Self::Bold => "B",
            Self::Italic => "I",
            Self::Underline => "U",
            Self::Link => "🔗",
            Self::Heading1 => "H1",
            Self::Heading2 => "H2",
            Self::Bullet => "•",
            Self::Ordered => "1.",
            Self::Quote => "❯",
            Self::Code => "</",
            Self::Back => "‹",
            Self::Save => "✓",
        }
    }

    fn label(self) -> String {
        match self {
            Self::Bold => tr("note-editor-bold"),
            Self::Italic => tr("note-editor-italic"),
            Self::Underline => tr("note-editor-underline"),
            Self::Link => tr("note-editor-link"),
            Self::Heading1 | Self::Heading2 => tr("note-editor-heading"),
            Self::Bullet => tr("note-editor-bullet-list"),
            Self::Ordered => tr("note-editor-ordered-list"),
            Self::Quote => tr("note-editor-blockquote"),
            Self::Code => tr("note-editor-code"),
            Self::Back => tr("tui-editor-back"),
            Self::Save => tr("tui-editor-done"),
        }
    }
}

pub(crate) fn draw_note_editor_with_images(
    frame: &mut Frame<'_>,
    state: &mut NoteEditorState,
    title: &str,
    mut images: Option<(&Picker, &mut MermaidRenderer)>,
) {
    let area = frame.area();
    let layout = editor_layout(area);
    frame.render_widget(Clear, area);
    frame.render_widget(
        Block::default().style(Style::default().bg(crate::tui::theme::surface_bg())),
        area,
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " ‹ ",
                Style::default().fg(ACCENT()).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                title.to_string(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
        ])),
        Rect::new(area.x, area.y, area.width, 1.min(area.height)),
    );
    if area.height > 1 {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    " ✓ ",
                    Style::default()
                        .fg(crate::tui::theme::readable_on_save())
                        .bg(crate::tui::theme::save_bg()),
                ),
                Span::styled(
                    format!(" {}", tr("tui-editor-done")),
                    Style::default().fg(ACCENT()),
                ),
            ]))
            .alignment(Alignment::Right),
            Rect::new(area.x, area.y + 1, area.width, 1),
        );
    }
    if state.mode == NoteEditorMode::Conflict {
        draw_conflicts(frame, state, layout.content);
    } else {
        let picker = images.as_ref().map(|(picker, _)| *picker);
        if let Some((_, renderer)) = images.as_mut() {
            draw_rich_text(
                frame,
                state,
                layout.content,
                Some((picker.unwrap(), renderer)),
            );
        } else {
            draw_rich_text(frame, state, layout.content, None);
        }
        draw_toolbar(frame, state, area, picker);
        draw_status(frame, state, layout);
        draw_mention_completion(frame, state, layout.content);
        return;
    }
    draw_toolbar(frame, state, area, None);
    draw_status(frame, state, layout);
}

fn draw_mention_completion(frame: &mut Frame<'_>, state: &NoteEditorState, content: Rect) {
    let Some((_, _, matches)) = state.active_mention() else {
        return;
    };
    let width = matches
        .iter()
        .fold(24_u16, |width, member| {
            width.max(member.handle.width() as u16 + member.display_name.width() as u16 + 9)
        })
        .min(frame.area().width.saturating_sub(2));
    let height = matches.len() as u16 + 2;
    let area = Rect::new(
        content.x + content.width.saturating_sub(width) / 2,
        content.bottom().saturating_sub(height + 1),
        width,
        height.min(frame.area().height),
    );
    frame.render_widget(Clear, area);
    let lines = matches
        .iter()
        .enumerate()
        .map(|(index, member)| {
            Line::styled(
                format!(" @{}  {}", member.handle, member.display_name),
                if index == state.mention_completion.selected {
                    Style::default().fg(SELECTED_FG()).bg(SELECTED_BG())
                } else {
                    Style::default()
                },
            )
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines).block(Block::default().borders(ratatui::widgets::Borders::ALL)),
        area,
    );
}

fn draw_status(frame: &mut Frame<'_>, state: &NoteEditorState, layout: EditorLayout) {
    if state.link_editing {
        let label = tr("note-editor-link");
        let prefix = format!(" {label}: ");
        let cursor_column = prefix.width()
            + state
                .link_buffer
                .graphemes(true)
                .take(state.link_cursor)
                .map(UnicodeWidthStr::width)
                .sum::<usize>();
        frame.render_widget(
            Paragraph::new(format!("{prefix}{}", state.link_buffer))
                .style(Style::default().fg(MUTED())),
            layout.status,
        );
        let max_cursor = layout.status.width.saturating_sub(1) as usize;
        let x = layout
            .status
            .x
            .saturating_add(cursor_column.min(max_cursor) as u16);
        if layout.status.contains((x, layout.status.y).into()) {
            frame.set_cursor_position((x, layout.status.y));
        }
        return;
    }
    let status = if state.pending_discard {
        tr("note-editor-discard-confirm")
    } else if let Some(error) = &state.status {
        error.clone()
    } else if state.saving {
        tr("tui-saving")
    } else {
        native_shortcut_hint(tr("note-editor-quill-hint"))
    };
    frame.render_widget(
        Paragraph::new(format!(" {} {status}", state.toolbar_label()))
            .style(Style::default().fg(MUTED())),
        layout.status,
    );
}

fn draw_conflicts(frame: &mut Frame<'_>, state: &NoteEditorState, area: Rect) {
    let mut lines = vec![Line::styled(
        tr("note-editor-conflict-hint"),
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )];
    let selected = match state.conflict_choice {
        ConflictChoice::Local => tr("note-editor-local"),
        ConflictChoice::Server => tr("note-editor-server"),
        ConflictChoice::Merged => tr("note-editor-merged"),
    };
    lines.push(Line::from(format!("> {selected}")));
    for hunk in &state.conflicts {
        for (label, value) in [
            ("note-editor-base", &hunk.base),
            ("note-editor-local", &hunk.local),
            ("note-editor-server", &hunk.server),
        ] {
            lines.push(Line::from(format!("{}: {value}", tr(label))));
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

use crate::mermaid::mermaid_ranges;

fn visual_row_for_source_row(lines: &[QuillLine], row: usize) -> usize {
    row + mermaid_ranges(lines)
        .iter()
        .filter(|range| range.end_row <= row)
        .count()
        * MERMAID_IMAGE_ROWS
}

fn source_row_for_visual_row(lines: &[QuillLine], visual_row: usize) -> usize {
    let ranges = mermaid_ranges(lines);
    let mut row = 0;
    let mut visual = 0;
    while row < lines.len() {
        if visual == visual_row {
            return row;
        }
        if let Some(range) = ranges.iter().find(|range| range.start_row == row) {
            let source_rows = range.end_row - range.start_row;
            let end = visual + source_rows + MERMAID_IMAGE_ROWS;
            if visual_row < end {
                if visual_row < visual + source_rows {
                    return range.start_row + visual_row - visual;
                }
                return range.end_row.min(lines.len().saturating_sub(1));
            }
            visual = end;
            row = range.end_row;
        } else {
            visual += 1;
            row += 1;
        }
    }
    lines.len().saturating_sub(1)
}

fn line_prefix(line: &QuillLine) -> Option<(&'static str, Style)> {
    match line.block {
        QuillBlockStyle::Bullet => Some(("•", Style::default().fg(MUTED()))),
        QuillBlockStyle::Ordered => Some(("1.", Style::default().fg(MUTED()))),
        QuillBlockStyle::Quote => Some(("│", Style::default().fg(MUTED()))),
        _ => None,
    }
}

fn selection_spans(
    run: &QuillRun,
    block: QuillBlockStyle,
    start: usize,
    end: usize,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut position = run.start;
    for grapheme in run.text.graphemes(true) {
        let next = position + grapheme.chars().count();
        spans.push(Span::styled(
            grapheme.to_string(),
            run_style(run, block, position < end && next > start),
        ));
        position = next;
    }
    spans
}

fn run_style(run: &QuillRun, block: QuillBlockStyle, selected: bool) -> Style {
    let mut style = Style::default().fg(Color::White);
    if selected {
        style = style.bg(SELECTED_BG());
    }
    if run.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if run.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if run.underline || run.link.is_some() {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if run.strike {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    if run.code || block == QuillBlockStyle::Code {
        style = style.fg(Color::Green);
    }
    if let QuillBlockStyle::Heading(level) = block {
        style = style
            .fg(match level {
                1 => ACCENT(),
                2 => Color::Cyan,
                _ => Color::Magenta,
            })
            .add_modifier(Modifier::BOLD);
    }
    style
}

fn draw_rich_text(
    frame: &mut Frame<'_>,
    state: &mut NoteEditorState,
    area: Rect,
    images: Option<(&Picker, &mut MermaidRenderer)>,
) {
    let lines = state.document.quill_lines();
    let (start, end) = state.selection();
    let mermaid_ranges = mermaid_ranges(&lines);
    for (row, line) in lines.iter().enumerate() {
        let mut spans = line_prefix(line).map_or_else(Vec::new, |(prefix, style)| {
            vec![Span::styled(prefix, style), Span::raw("  ")]
        });
        if line.opaque {
            spans.push(Span::styled(
                format!("[{}]", tr("note-editor-embed")),
                Style::default().fg(Color::Magenta),
            ));
        } else {
            for run in &line.runs {
                spans.extend(selection_spans(run, line.block, start, end));
            }
        }
        let line_area = Rect::new(
            area.x,
            area.y.saturating_add(
                visual_row_for_source_row(&lines, row).saturating_sub(state.view_scroll as usize)
                    as u16,
            ),
            area.width,
            1,
        );
        spans.insert(0, Span::raw(" "));
        if visual_row_for_source_row(&lines, row) >= state.view_scroll as usize
            && area.contains((line_area.x, line_area.y).into())
        {
            frame.render_widget(Paragraph::new(Line::from(spans)), line_area);
        }
    }
    if let Some((picker, renderer)) = images {
        for range in mermaid_ranges {
            let preview_row =
                visual_row_for_source_row(&lines, range.end_row).saturating_sub(MERMAID_IMAGE_ROWS);
            let image_y = area
                .y
                .saturating_add(preview_row.saturating_sub(state.view_scroll as usize) as u16);
            let height = MERMAID_IMAGE_ROWS.min(area.bottom().saturating_sub(image_y) as usize);
            if height < 2 || preview_row < state.view_scroll as usize {
                continue;
            }
            let label_area = Rect::new(area.x + 1, image_y, area.width.saturating_sub(2), 1);
            let image_area = Rect::new(
                area.x + 1,
                image_y + 1,
                area.width.saturating_sub(2),
                (height - 1) as u16,
            );
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("◇ ", Style::default().fg(ACCENT())),
                    Span::styled(
                        tr("note-editor-mermaid-preview"),
                        Style::default().fg(MUTED()),
                    ),
                ])),
                label_area,
            );
            if let Some(protocol) = renderer.image(&range.source, picker, image_area) {
                frame.render_stateful_widget(
                    StatefulImage::default().resize(Resize::Fit(None)),
                    image_area,
                    protocol,
                );
            }
        }
    }
    let (row, col) = state.visual_cursor();
    let x = area.x.saturating_add(col.min(u16::MAX as usize) as u16);
    let y = area
        .y
        .saturating_add(row.saturating_sub(state.view_scroll as usize) as u16);
    if !state.link_editing && area.contains((x, y).into()) {
        frame.set_cursor_position((x, y));
    }
}

fn draw_toolbar(
    frame: &mut Frame<'_>,
    state: &mut NoteEditorState,
    area: Rect,
    picker: Option<&Picker>,
) {
    let toolbar = editor_layout(area).toolbar;
    let background = crate::tui::theme::field_bg();
    frame.render_widget(
        Block::default().style(Style::default().bg(background)),
        toolbar,
    );
    for (index, (rect, button)) in toolbar_hit_areas(area).into_iter().enumerate() {
        if matches!(index, 3 | 5 | 9) {
            frame.render_widget(
                Paragraph::new("│")
                    .style(Style::default().fg(Color::Rgb(62, 77, 91)).bg(background)),
                Rect::new(rect.x.saturating_sub(1), rect.y, 1, rect.height),
            );
        }
        let active = (state.toolbar_focus && state.toolbar_selection == index)
            || state.format_active(button);
        let style = if active {
            Style::default().fg(SELECTED_FG()).bg(SELECTED_BG())
        } else {
            Style::default().fg(MUTED()).bg(background)
        };
        frame.render_widget(Block::default().style(style), rect);
        if let Some(protocol) = state.toolbar_protocol(button, picker, rect) {
            frame.render_stateful_widget(
                StatefulImage::default().resize(Resize::Fit(None)),
                rect,
                protocol,
            );
        } else {
            let glyph = state.toolbar_glyph(button);
            let fallback_style = match (active, button) {
                (false, ToolbarButton::Bold) => style.add_modifier(Modifier::BOLD),
                (false, ToolbarButton::Italic) => style.add_modifier(Modifier::ITALIC),
                (false, ToolbarButton::Underline) => style.add_modifier(Modifier::UNDERLINED),
                _ => style,
            };
            frame.render_widget(
                Paragraph::new(glyph)
                    .style(fallback_style)
                    .alignment(Alignment::Center),
                rect,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct TestClipboard {
        text: Arc<Mutex<String>>,
    }

    impl TestClipboard {
        fn text(&self) -> String {
            self.text.lock().expect("test clipboard").clone()
        }
    }

    impl TextClipboard for TestClipboard {
        fn read(&mut self) -> Option<String> {
            Some(self.text())
        }

        fn write(&mut self, text: &str) {
            *self.text.lock().expect("test clipboard") = text.to_string();
        }
    }

    fn with_clipboard(editor: &mut NoteEditorState) -> TestClipboard {
        let clipboard = TestClipboard::default();
        editor.system_clipboard = Box::new(clipboard.clone());
        clipboard
    }

    fn plain_editor(text: &str) -> NoteEditorState {
        let delta = serde_json::to_string(&format!("{text}\n")).unwrap();
        NoteEditorState::new(
            1,
            NoteDocument::from_delta(&format!("[{{\"insert\":{delta}}}]"), 1).unwrap(),
        )
    }

    fn key(editor: &mut NoteEditorState, ch: char) -> NoteEditorAction {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty()))
    }

    fn control(editor: &mut NoteEditorState, ch: char) -> NoteEditorAction {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL))
    }

    fn rendered(editor: &mut NoteEditorState) -> ratatui::Terminal<ratatui::backend::TestBackend> {
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| draw_note_editor_with_images(frame, editor, "Notes", None))
            .unwrap();
        terminal
    }

    fn text(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| {
                if cell.symbol().chars().count() == 1 {
                    cell.symbol().to_string()
                } else {
                    " ".to_string()
                }
            })
            .collect()
    }

    #[kramli_test_macros::test]
    fn member_completion_replaces_only_the_active_token_and_preserves_mention_metadata() {
        let payload = serde_json::json!({
            "list_type": "note", "note_version": 1,
            "note_delta": serde_json::to_string(&serde_json::json!([{"insert":"Ask @Jo now\n"}])).unwrap()
        });
        let mut editor = NoteEditorState::new(1, NoteDocument::from_payload(&payload).unwrap());
        for _ in 0..7 {
            editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::empty()));
        }
        editor.set_mention_members(vec![MentionCandidate {
            user_id: 42,
            handle: "johannes".into(),
            display_name: "Johannes Häusler".into(),
        }]);
        editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert_eq!(editor.text(), "Ask @johannes now\n");
        let delta: serde_json::Value =
            serde_json::from_str(&editor.document.quill_ops_json()).unwrap();
        assert!(delta
            .as_array()
            .unwrap()
            .iter()
            .any(|op| { op["insert"] == "@johannes" && op["attributes"]["a"] == "mention:42" }));
        assert!(editor.document.is_dirty());
        assert_eq!(editor.cursor, 13);
    }

    #[kramli_test_macros::test]
    fn quill_typing_navigation_and_selection_use_standard_shortcuts() {
        let mut editor = plain_editor("first");
        key(&mut editor, 'i');
        assert_eq!(editor.text(), "ifirst\n");
        editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        control(&mut editor, 'b');
        assert!(
            editor
                .document
                .to_delta_json()
                .unwrap()
                .contains("\"b\":true"),
            "{}",
            editor.document.to_delta_json().unwrap()
        );
        assert!(editor.text().contains("ifirst"));
        assert!(!text(&rendered(&mut editor)).contains("**"));
    }

    #[kramli_test_macros::test]
    fn rich_text_and_text_toolbar_preserve_visible_formatting() {
        let delta = "[{\"insert\":\"Title\"},{\"insert\":\"\\n\",\"attributes\":{\"heading\":1}},{\"insert\":\"Bold\",\"attributes\":{\"b\":true}},{\"insert\":\" and \"},{\"insert\":\"italic\",\"attributes\":{\"i\":true}},{\"insert\":\" \"},{\"insert\":\"link\",\"attributes\":{\"a\":\"https://example.com\"}},{\"insert\":\"\\n\"}]";
        let mut editor = NoteEditorState::new(1, NoteDocument::from_delta(delta, 1).unwrap());
        let terminal = rendered(&mut editor);
        let buffer = terminal.backend().buffer();
        assert!(!text(&terminal).contains("H1  Title"));
        assert!(text(&terminal).contains("Bold and italic link"));
        for (column, word, modifier) in [
            (1, "Bold", Modifier::BOLD),
            (10, "italic", Modifier::ITALIC),
            (17, "link", Modifier::UNDERLINED),
        ] {
            for (offset, expected) in word.chars().enumerate() {
                let cell = buffer.cell((column + offset as u16, 3)).unwrap();
                assert_eq!(cell.symbol(), expected.to_string());
                assert!(cell.modifier.contains(modifier), "{word}");
            }
        }
        for button in [
            ToolbarButton::Bold,
            ToolbarButton::Italic,
            ToolbarButton::Underline,
        ] {
            assert_eq!(button.text_fallback().chars().count(), 1);
        }
        assert_eq!(ToolbarButton::Link.text_fallback(), "🔗");
        let toolbar = editor_layout(Rect::new(0, 0, 80, 24)).toolbar;
        let bold = buffer.cell((toolbar.x + 3, toolbar.y)).unwrap();
        let italic = buffer.cell((toolbar.x + 8, toolbar.y)).unwrap();
        let underline = buffer.cell((toolbar.x + 13, toolbar.y)).unwrap();
        assert!(bold.modifier.contains(Modifier::BOLD));
        assert!(italic.modifier.contains(Modifier::ITALIC));
        assert!(underline.modifier.contains(Modifier::UNDERLINED));
    }

    fn completed_mermaid_editor() -> NoteEditorState {
        let mut editor = plain_editor("");
        editor.document.replace_quill_ops_json(concat!(
            "[{\"insert\":\"flowchart LR\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},",
            "{\"insert\":\"A-->B\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}}]"
        )).unwrap();
        editor
    }

    #[kramli_test_macros::test]
    fn no_op_undo_and_redo_do_not_change_editor_state() {
        let mut editor = plain_editor("stable");
        let delta = editor.document.to_delta_json().unwrap();
        editor.cursor = 2;
        editor.anchor = Some(4);
        let revision = editor.revision;
        control(&mut editor, 'z');
        control(&mut editor, 'y');
        assert_eq!(editor.document.to_delta_json().unwrap(), delta);
        assert_eq!((editor.cursor, editor.selection()), (2, (2, 4)));
        assert_eq!(editor.revision, revision);
        assert!(editor.redo.is_empty());
    }

    #[kramli_test_macros::test]
    fn down_moves_across_mermaid_source_and_image_rows() {
        let mut editor = plain_editor("start");
        editor.document.replace_quill_ops_json(concat!(
            "[{\"insert\":\"start\\nflowchart LR\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},",
            "{\"insert\":\"A-->B\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},",
            "{\"insert\":\"after\\n\"}]"
        )).unwrap();
        let lines = editor.document.quill_lines();
        let after = lines[3].start;
        assert_eq!(visual_row_for_source_row(&lines, 0), 0);
        assert_eq!(visual_row_for_source_row(&lines, 3), 15);
        assert_eq!(mermaid_ranges(&lines).len(), 1);
        editor.cursor = 0;
        editor.handle_key(event(KeyCode::Down));
        assert_eq!(editor.cursor, lines[1].start);
        editor.handle_key(event(KeyCode::Down));
        assert_eq!(editor.cursor, lines[2].start);
        editor.handle_key(event(KeyCode::Down));
        assert_eq!(editor.cursor, after);
        assert_eq!(editor.line_position().0, 3);
        assert_eq!(editor.visual_cursor().0, 15);
        let clicked = editor.mouse_position(
            mouse(MouseEventKind::Down(MouseButton::Left), 2, 18),
            Rect::new(0, 0, 80, 24),
        );
        assert_eq!(clicked, lines[3].start + 1);

        let mut diagram_only = completed_mermaid_editor();
        let lines = diagram_only.document.quill_lines();
        assert_eq!(mermaid_ranges(&lines).len(), 1);
        assert_eq!(source_row_for_visual_row(&lines, 1), 1);
        assert_eq!(source_row_for_visual_row(&lines, 2), 1);
        assert_eq!(source_row_for_visual_row(&lines, 12), 1);
        diagram_only.cursor = 0;
        diagram_only.move_vertical(true, false);
        assert_eq!(diagram_only.line_position().0, 1);
        let mut last_source = completed_mermaid_editor();
        let last_row = last_source.document.quill_lines().len() - 1;
        last_source.cursor = last_source.document.quill_lines()[last_row].start;
        last_source.handle_key(event(KeyCode::Down));
        assert_eq!(last_source.line_position().0, last_row);
    }

    #[kramli_test_macros::test]
    fn collapsed_backspace_at_document_start_records_only_the_real_no_op() {
        let mut editor = plain_editor("start");
        let before = editor.document.to_delta_json().unwrap();
        let revision = editor.revision;
        editor.handle_key(event(KeyCode::Backspace));
        assert_eq!(editor.document.to_delta_json().unwrap(), before);
        assert_eq!(editor.revision, revision);
        assert!(editor.status.is_none());
        key(&mut editor, 'x');
        control(&mut editor, 'z');
        assert_eq!(editor.document.to_delta_json().unwrap(), before);
    }

    #[kramli_test_macros::test]
    fn collapsed_backspace_at_start_does_not_delete_forward() {
        let mut editor = plain_editor("abc");
        editor.handle_key(event(KeyCode::Backspace));
        assert_eq!(editor.text(), "abc\n");
        assert_eq!(editor.cursor, 0);
        editor.handle_key(event(KeyCode::Delete));
        assert_eq!(editor.text(), "bc\n");
    }

    #[kramli_test_macros::test]
    fn failed_server_conflict_selection_leaves_the_local_document_untouched() {
        let mut editor = plain_editor("local");
        let before = editor.document.to_delta_json().unwrap();
        let conflicts = vec![ConflictHunk {
            start_line: 0,
            end_line: 1,
            base: "base".into(),
            local: "local".into(),
            server: "server".into(),
        }];
        editor.mode = NoteEditorMode::Conflict;
        editor.conflicts = conflicts;
        editor.conflict_choice = ConflictChoice::Server;
        editor.server_payload = Some(serde_json::json!({
            "list_type": "tasks",
            "note_delta": "[{\"insert\":\"server\\n\"}]"
        }));
        editor.handle_key(event(KeyCode::Enter));
        assert_eq!(editor.document.to_delta_json().unwrap(), before);
        assert_eq!(editor.mode, NoteEditorMode::Conflict);
        assert_eq!(editor.conflicts.len(), 1);

        let mut editor = plain_editor("local");
        editor.mode = NoteEditorMode::Conflict;
        editor.conflicts = vec![ConflictHunk {
            start_line: 0,
            end_line: 1,
            base: "base".into(),
            local: "local".into(),
            server: "server".into(),
        }];
        editor.conflict_choice = ConflictChoice::Server;
        editor.server_payload = Some(serde_json::json!({
            "list_type": "note",
            "note_content": "server",
            "note_delta": "not-json",
            "note_version": 2
        }));
        editor.handle_key(event(KeyCode::Enter));
        assert_eq!(editor.text(), "local\n");
        assert_eq!(editor.mode, NoteEditorMode::Conflict);
    }

    #[kramli_test_macros::test]
    fn committed_link_edit_is_undoable_and_redoable() {
        let mut editor = plain_editor("website");
        control(&mut editor, 'a');
        let base = editor.document.to_delta_json().unwrap();
        editor.apply_toolbar(ToolbarButton::Link);
        editor.paste("https://example.com");
        editor.handle_key(event(KeyCode::Enter));
        assert!(editor
            .document
            .to_delta_json()
            .unwrap()
            .contains("example.com"));
        assert_eq!(editor.text(), "website\n");
        control(&mut editor, 'z');
        assert_eq!(editor.document.to_delta_json().unwrap(), base);
        assert_eq!(editor.selection(), (0, 8));
        control(&mut editor, 'y');
        assert!(editor
            .document
            .to_delta_json()
            .unwrap()
            .contains("example.com"));
        assert_eq!(editor.text(), "website\n");
    }

    #[kramli_test_macros::test]
    fn partial_selection_splits_runs_at_grapheme_boundaries_and_preserves_styles() {
        let mut editor = NoteEditorState::new(
            1,
            NoteDocument::from_delta(
                "[{\"insert\":\"A👩‍👩‍👧‍👧e\\u0301B\",\"attributes\":{\"b\":true,\"i\":true,\"u\":true,\"s\":true,\"a\":\"https://example.com\"}},{\"insert\":\"\\n\"}]",
                1,
            )
            .unwrap(),
        );
        editor.anchor = Some(1);
        editor.cursor = 10;
        assert_eq!(editor.selection(), (1, 10));
        let run = &editor.document.quill_lines()[0].runs[0];
        let spans = selection_spans(run, QuillBlockStyle::Plain, 1, 10);
        assert_eq!(
            spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            "A👩‍👩‍👧‍👧e\u{301}B"
        );
        let selected = spans
            .iter()
            .map(|span| span.style.bg == Some(SELECTED_BG()))
            .collect::<Vec<_>>();
        assert_eq!(selected, [false, true, true, false]);
        for span in &spans {
            for modifier in [
                Modifier::BOLD,
                Modifier::ITALIC,
                Modifier::UNDERLINED,
                Modifier::CROSSED_OUT,
            ] {
                assert!(span.style.add_modifier.contains(modifier));
            }
        }
        assert_eq!(run.link.as_deref(), Some("https://example.com"));
        let terminal = rendered(&mut editor);
        let buffer = terminal.backend().buffer();
        for (column, expected) in [(1, false), (2, true), (4, true), (5, false)] {
            assert_eq!(
                buffer.cell((column, 2)).unwrap().bg == SELECTED_BG(),
                expected,
                "unexpected selection at column {column}"
            );
        }
        assert_ne!(buffer.cell((3, 2)).unwrap().symbol(), "e");
    }

    #[kramli_test_macros::test]
    fn native_hint_and_both_save_shortcuts_remain_available() {
        let hint = "Ctrl+S: save · Ctrl+S";
        let expected = if cfg!(target_os = "macos") {
            "Cmd+S: save · Cmd+S"
        } else {
            hint
        };
        assert_eq!(native_shortcut_hint(hint.to_string()), expected);
        let mut editor = plain_editor("save");
        assert!(
            text(&rendered(&mut editor)).contains(if cfg!(target_os = "macos") {
                "Cmd+S"
            } else {
                "Ctrl+S"
            })
        );
        assert_eq!(control(&mut editor, 's'), NoteEditorAction::Save);
        assert_eq!(
            editor.handle_key(modified(KeyCode::Char('s'), KeyModifiers::SUPER)),
            NoteEditorAction::Save
        );
    }

    #[kramli_test_macros::test]
    fn mouse_selection_tracks_wide_grapheme_cells() {
        let mut editor = plain_editor("A👩‍👩‍👧‍👧B");
        let area = Rect::new(0, 0, 80, 24);
        editor.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 1, 2), area);
        editor.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 3, 2), area);
        assert_eq!(editor.selection(), (0, 1));
        assert_eq!(editor.selected_text(), "A");
        editor.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 4, 2), area);
        editor.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 4, 2), area);
        assert_eq!(editor.selection(), (0, 8));
        assert_eq!(editor.selected_text(), "A👩‍👩‍👧‍👧");
    }

    #[kramli_test_macros::test]
    fn graphics_protocol_toolbar_draws_inactive_icons_after_worker_completion() {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
        let mut editor = plain_editor("icon");
        let area = Rect::new(0, 0, 4, 1);
        assert!(editor
            .toolbar_protocol(ToolbarButton::Bold, Some(&picker), area)
            .is_none());
        assert_eq!(editor.toolbar_icons.rendered_count(), 1);
        assert!(editor
            .toolbar_protocol(ToolbarButton::Bold, Some(&picker), area)
            .is_some());

        let mut renderer = MermaidRenderer::default();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                draw_note_editor_with_images(
                    frame,
                    &mut editor,
                    "Notes",
                    Some((&picker, &mut renderer)),
                )
            })
            .unwrap();
        assert_eq!(editor.toolbar_icons.rendered_count(), TOOLBAR_BUTTONS.len());
        for (rect, button) in toolbar_hit_areas(Rect::new(0, 0, 80, 24)) {
            let protocol = editor.toolbar_protocol(button, Some(&picker), rect);
            assert!(protocol.is_some(), "{button:?} uses only the image branch");
        }
        terminal
            .draw(|frame| {
                draw_note_editor_with_images(
                    frame,
                    &mut editor,
                    "Notes",
                    Some((&picker, &mut renderer)),
                )
            })
            .unwrap();
    }

    #[kramli_test_macros::test]
    fn graphics_protocol_toolbar_uses_active_color_and_rasterizes_icons() {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
        let mut editor = plain_editor("icon");
        editor
            .document
            .set_insertion_attributes(Some(serde_json::Map::from_iter([(
                "b".into(),
                serde_json::Value::Bool(true),
            )])));
        let area = Rect::new(0, 0, 4, 1);
        editor.toolbar_icons = crate::icon_images::IconImageRenderer::default();
        assert!(editor
            .toolbar_protocol(ToolbarButton::Bold, Some(&picker), area)
            .is_none());
        assert_eq!(editor.toolbar_icons.rendered_count(), 1);
        assert!(editor
            .toolbar_protocol(ToolbarButton::Bold, Some(&picker), area)
            .is_some());
        editor.toolbar_icons = crate::icon_images::IconImageRenderer::default();
        assert!(editor
            .toolbar_protocol(ToolbarButton::Back, Some(&picker), area)
            .is_none());
        assert_eq!(editor.toolbar_icons.rendered_count(), 1);
    }

    #[kramli_test_macros::test]
    #[cfg(unix)]
    fn mermaid_halfblocks_render_after_worker_completion() {
        let script =
            std::env::temp_dir().join(format!("kramli-editor-mermaid-{}", std::process::id()));
        std::fs::write(&script, "#!/bin/sh\ncat >/dev/null\nprintf '<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"32\"><rect width=\"80\" height=\"32\" fill=\"#121c27\"/><path d=\"M8 16H72M64 8L72 16L64 24\" stroke=\"#7ec8ff\" stroke-width=\"4\" fill=\"none\"/><circle cx=\"8\" cy=\"16\" r=\"6\" fill=\"#7ec8ff\"/></svg>'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        crate::test_env::with_env_vars(&[("KRAMLI_MERMAID_CLI", script.to_str().unwrap())], || {
            let mut editor = plain_editor("");
            editor.document.replace_quill_ops_json("[{\"insert\":\"flowchart LR\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},{\"insert\":\"A-->B\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}}]").unwrap();
            let mut picker = Picker::halfblocks();
            picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
            let mut renderer = MermaidRenderer::default();
            let backend = ratatui::backend::TestBackend::new(80, 24);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    draw_note_editor_with_images(
                        frame,
                        &mut editor,
                        "Notes",
                        Some((&picker, &mut renderer)),
                    )
                })
                .unwrap();
            renderer.wait_for_completion();
            assert!(renderer.needs_redraw());
            assert!(!renderer.failed("flowchart LR\nA-->B\n"));
            terminal
                .draw(|frame| {
                    draw_note_editor_with_images(
                        frame,
                        &mut editor,
                        "Notes",
                        Some((&picker, &mut renderer)),
                    )
                })
                .unwrap();
            let content = text(&terminal);
            assert!(content.contains("Mermaid preview"), "{content}");
            assert_eq!(
                picker.protocol_type(),
                ratatui_image::picker::ProtocolType::Kitty
            );
            assert_eq!(editor.toolbar_icons.rendered_count(), TOOLBAR_BUTTONS.len());
        });
        let _ = std::fs::remove_file(script);
    }

    #[kramli_test_macros::test]
    #[cfg(unix)]
    fn mermaid_halfblocks_render_real_image_after_worker_completion() {
        let script =
            std::env::temp_dir().join(format!("kramli-editor-halfblocks-{}", std::process::id()));
        std::fs::write(&script, "#!/bin/sh\ncat >/dev/null\nprintf '<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"32\"><rect width=\"80\" height=\"32\" fill=\"#121c27\"/><path d=\"M8 16H72M64 8L72 16L64 24\" stroke=\"#7ec8ff\" stroke-width=\"4\" fill=\"none\"/><circle cx=\"8\" cy=\"16\" r=\"6\" fill=\"#7ec8ff\"/></svg>'\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        crate::test_env::with_env_vars(&[("KRAMLI_MERMAID_CLI", script.to_str().unwrap())], || {
            let mut editor = completed_mermaid_editor();
            let picker = Picker::halfblocks();
            let mut renderer = MermaidRenderer::default();
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            terminal
                .draw(|frame| {
                    draw_note_editor_with_images(
                        frame,
                        &mut editor,
                        "Notes",
                        Some((&picker, &mut renderer)),
                    )
                })
                .unwrap();
            renderer.wait_for_completion();
            assert!(renderer.needs_redraw());
            assert!(!renderer.failed("flowchart LR\nA-->B\n"));
            terminal
                .draw(|frame| {
                    draw_note_editor_with_images(
                        frame,
                        &mut editor,
                        "Notes",
                        Some((&picker, &mut renderer)),
                    )
                })
                .unwrap();
            let content = text(&terminal);
            assert!(content.contains("Mermaid preview"), "{content}");
            assert!(content.contains('▀') || content.contains('▄'), "{content}");
        });
        let _ = std::fs::remove_file(script);
    }

    #[kramli_test_macros::test]
    fn mouse_positions_selection_and_toolbar_applies_bold() {
        let mut editor = plain_editor("note text");
        let area = Rect::new(0, 0, 80, 24);
        for (kind, column) in [
            (MouseEventKind::Down(MouseButton::Left), 0),
            (MouseEventKind::Drag(MouseButton::Left), 5),
            (MouseEventKind::Up(MouseButton::Left), 5),
        ] {
            editor.handle_mouse(
                MouseEvent {
                    kind,
                    column,
                    row: 2,
                    modifiers: KeyModifiers::empty(),
                },
                area,
            );
        }
        assert_eq!(editor.selection(), (0, 4));
        let (rect, button) = toolbar_hit_areas(area)[0];
        assert_eq!(button, ToolbarButton::Bold);
        let action = editor.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.x + 1,
                row: rect.y,
                modifiers: KeyModifiers::empty(),
            },
            area,
        );
        assert_eq!(action, NoteEditorAction::None);
        assert!(editor
            .document
            .to_delta_json()
            .unwrap()
            .contains("\"b\":true"));
        assert_eq!(editor.text(), "note text\n");
    }

    #[kramli_test_macros::test]
    fn standard_undo_redo_and_clipboard_preserve_document() {
        let mut editor = plain_editor("one");
        let clipboard = with_clipboard(&mut editor);
        let base = editor.document.to_delta_json().unwrap();
        key(&mut editor, 'x');
        assert_ne!(editor.document.to_delta_json().unwrap(), base);
        control(&mut editor, 'z');
        assert_eq!(editor.document.to_delta_json().unwrap(), base);
        assert!(!editor.document.is_dirty());
        control(&mut editor, 'y');
        assert_eq!(editor.text(), "xone\n");
        control(&mut editor, 'z');
        key(&mut editor, 'y');
        editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        assert_eq!(control(&mut editor, 'c'), NoteEditorAction::Quit);
        editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER));
        assert_eq!(clipboard.text(), "y");
        control(&mut editor, 'v');
        assert_eq!(editor.text(), "yone\n");
        control(&mut editor, 'a');
        control(&mut editor, 'x');
        assert_eq!(clipboard.text(), "yone\n");
        assert_eq!(editor.text(), "");
        control(&mut editor, 'v');
        assert_eq!(editor.text(), "yone\n");
        assert_eq!(
            editor.document.to_delta_json().unwrap(),
            "[{\"insert\":\"yone\\n\"}]"
        );
    }

    #[kramli_test_macros::test]
    fn collapsed_format_applies_to_typed_text_without_changing_the_base() {
        let mut editor = plain_editor("");
        let base = editor.document.to_delta_json().unwrap();
        control(&mut editor, 'b');
        assert_eq!(editor.document.to_delta_json().unwrap(), base);
        assert!(!editor.document.is_dirty());
        assert!(editor.format_active(ToolbarButton::Bold));
        key(&mut editor, 'A');
        assert!(editor
            .document
            .to_delta_json()
            .unwrap()
            .contains("\"b\":true"));
        control(&mut editor, 'z');
        assert_eq!(editor.document.to_delta_json().unwrap(), base);
        assert!(editor.format_active(ToolbarButton::Bold));
    }

    #[kramli_test_macros::test]
    fn link_editor_displays_one_label_and_places_cursor_after_url() {
        let mut editor = plain_editor("website");
        control(&mut editor, 'a');
        editor.apply_toolbar(ToolbarButton::Link);
        editor.link_buffer = "https://example.com/ä".into();
        editor.link_cursor = editor.link_buffer.chars().count();
        let mut terminal = rendered(&mut editor);
        let rendered = text(&terminal);
        assert_eq!(rendered.matches("Link:").count(), 1);
        assert!(rendered.contains("Link: https://example.com/ä"));
        let position = terminal.backend_mut().get_cursor_position().unwrap();
        let row = editor_layout(Rect::new(0, 0, 80, 24)).status.y;
        let expected_x =
            format!(" {}: ", tr("note-editor-link")).width() + "https://example.com/ä".width();
        assert_eq!(
            position,
            ratatui::layout::Position::new(expected_x as u16, row)
        );
    }

    #[kramli_test_macros::test]
    fn unicode_link_editing_uses_character_offsets_and_defers_mutation() {
        let mut editor = plain_editor("website");
        control(&mut editor, 'a');
        let base = editor.document.to_delta_json().unwrap();
        editor.apply_toolbar(ToolbarButton::Link);
        editor.link_buffer = "https://example.com/ü".to_string();
        editor.link_cursor = editor.link_buffer.chars().count();
        editor.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        editor.paste("ä");
        assert_eq!(editor.link_buffer, "https://example.com/ä");
        assert_eq!(editor.document.to_delta_json().unwrap(), base);
        editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert!(editor
            .document
            .to_delta_json()
            .unwrap()
            .contains("https://example.com/ä"));
        assert_eq!(editor.text(), "website\n");
    }

    #[kramli_test_macros::test]
    fn block_toolbar_and_history_keep_delta_and_rich_text_aligned() {
        let mut editor = plain_editor("heading");
        key(&mut editor, 'a');
        control(&mut editor, 'a');
        let action = editor.apply_toolbar(ToolbarButton::Heading1);
        assert!(matches!(action, NoteEditorAction::None));
        assert!(editor.document.to_delta_json().unwrap().contains("heading"));
        assert!(editor.text().contains("heading"));
        assert!(!text(&rendered(&mut editor)).contains("**heading**"));
        control(&mut editor, 'z');
        assert_eq!(editor.document.base_version, 1);
    }

    #[kramli_test_macros::test]
    fn link_editor_and_embed_protection_remain_safe() {
        let mut editor = plain_editor("https://example.com");
        control(&mut editor, 'a');
        editor.apply_toolbar(ToolbarButton::Link);
        assert!(editor.link_editing);
        editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert!(!editor.link_editing);
        assert!(editor
            .document
            .to_delta_json()
            .unwrap()
            .contains("https://example.com"));
        let document = NoteDocument::from_delta("[{\"insert\":{\"_type\":\"image\",\"source\":\"https://example.com/a.png\"}},{\"insert\":\"\\n\"}]", 1).unwrap();
        let mut editor = NoteEditorState::new(1, document);
        let before = editor.document.to_delta_json().unwrap();
        control(&mut editor, 'b');
        assert_eq!(editor.document.to_delta_json().unwrap(), before);
    }

    #[kramli_test_macros::test]
    fn grapheme_navigation_and_deletion_preserve_emoji_clusters() {
        let mut editor = plain_editor("A👩‍👩‍👧‍👧e\u{301}B");
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::empty()));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::empty()));
        assert_eq!(editor.cursor, 8);
        editor.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        assert_eq!(editor.text(), "Ae\u{301}B\n");
        editor.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::empty()));
        assert_eq!(editor.text(), "AB\n");
        editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()));
        editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()));
        assert_eq!(editor.cursor, 0);
        assert_eq!(
            editor.document.to_delta_json().unwrap(),
            "[{\"insert\":\"AB\\n\"}]"
        );
    }

    #[kramli_test_macros::test]
    fn mermaid_reserves_rows_before_following_text_and_input_positions() {
        let mut editor = plain_editor("");
        editor.document.replace_quill_ops_json(
            "[{\"insert\":\"flowchart LR\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},{\"insert\":\"A-->B\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},{\"insert\":\"After diagram\"},{\"insert\":\"\\n\"}]",
        ).unwrap();
        let lines = editor.document.quill_lines();
        assert_eq!(mermaid_ranges(&lines).len(), 1);
        assert_eq!(visual_row_for_source_row(&lines, 2), 14);
        assert_eq!(source_row_for_visual_row(&lines, 14), 2);
        assert_eq!(source_row_for_visual_row(&lines, 3), 2);
        let buffer = text(&rendered(&mut editor));
        assert!(buffer.contains("After diagram"));
        let after_row = buffer.find("After diagram").unwrap() / 80;
        assert_eq!(after_row, 16, "{buffer}");
        editor.cursor = lines[2].start;
        assert_eq!(editor.visual_cursor().0, 14);
    }

    #[kramli_test_macros::test]
    fn merged_conflict_uses_canonical_delta_and_opaque_conflicts_hide_merged() {
        let mut editor = plain_editor("base");
        editor.mode = NoteEditorMode::Conflict;
        editor.conflicts = vec![ConflictHunk {
            start_line: 0,
            end_line: 1,
            base: "base".into(),
            local: "local".into(),
            server: "server".into(),
        }];
        editor.merged_markdown = Some(
            "[{\"insert\":\"merged\",\"attributes\":{\"b\":true}},{\"insert\":\"\\n\"}]".into(),
        );
        editor.conflict_choice = ConflictChoice::Merged;
        editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert!(editor.conflicts.is_empty());
        assert!(editor.document.quill_lines()[0].runs[0].bold);
        editor.conflicts = vec![ConflictHunk {
            start_line: 0,
            end_line: 1,
            base: String::new(),
            local: String::new(),
            server: String::new(),
        }];
        editor.apply_merge_outcome(
            crate::note::MergeOutcome {
                markdown: "local".into(),
                merged_delta: None,
                conflicts: vec![ConflictHunk {
                    start_line: 0,
                    end_line: 1,
                    base: String::new(),
                    local: String::new(),
                    server: String::new(),
                }],
            },
            serde_json::Value::Null,
        );
        editor.conflict_choice = ConflictChoice::Server;
        editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
        assert_eq!(editor.conflict_choice, ConflictChoice::Local);
    }

    #[kramli_test_macros::test]
    fn mermaid_mapping_handles_plain_prefix_and_multiple_diagrams() {
        let mut editor = plain_editor("before");
        editor.document.replace_quill_ops_json("[{\"insert\":\"before\\nflowchart LR\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},{\"insert\":\"A-->B\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},{\"insert\":\"between\\nflowchart LR\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},{\"insert\":\"C-->D\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},{\"insert\":\"after\\n\"}]").unwrap();
        let lines = editor.document.quill_lines();
        assert_eq!(source_row_for_visual_row(&lines, 0), 0);
        for row in 0..lines.len() {
            let visual = visual_row_for_source_row(&lines, row);
            assert_eq!(
                source_row_for_visual_row(&lines, visual),
                row,
                "row={row} visual={visual}"
            );
        }
    }

    #[kramli_test_macros::test]
    fn end_and_vertical_navigation_respect_unterminated_graphemes_and_diagrams() {
        let mut editor = NoteEditorState::new(
            1,
            NoteDocument::from_delta("[{\"insert\":\"A👩‍👩‍👧‍👧\"}]", 1).unwrap(),
        );
        editor.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::empty()));
        assert_eq!(editor.cursor, editor.text().chars().count());
        editor.document.replace_quill_ops_json("[{\"insert\":\"flowchart LR\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},{\"insert\":\"A-->B\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},{\"insert\":\"after\\n\"}]").unwrap();
        let after = editor.document.quill_lines()[2].start;
        editor.cursor = after;
        editor.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()));
        let above = editor.cursor;
        editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()));
        assert!(editor.cursor > above);
        editor.cursor = after;
        let before = editor.cursor;
        editor.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()));
        assert!(editor.cursor < before);
        let above = editor.cursor;
        editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()));
        assert!(editor.cursor > above);
    }

    #[kramli_test_macros::test]
    fn link_buffer_navigation_and_backspace_use_graphemes() {
        let mut editor = plain_editor("link");
        control(&mut editor, 'a');
        editor.apply_toolbar(ToolbarButton::Link);
        editor.link_buffer = "https://x/👩‍👩‍👧‍👧e\u{301}".into();
        editor.link_cursor = editor.link_buffer.chars().count();
        editor.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        assert!(editor.link_buffer.ends_with('👧'));
        editor.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        assert_eq!(editor.link_buffer, "https://x/");
        assert_eq!(control(&mut editor, 'c'), NoteEditorAction::Quit);
    }

    #[kramli_test_macros::test]
    fn clipboard_copy_variants_do_not_disable_plain_control_quit() {
        let mut editor = plain_editor("copy");
        control(&mut editor, 'a');
        editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER));
        assert_eq!(editor.selected_text(), "copy\n");
        editor.handle_key(KeyEvent::new(
            KeyCode::Char('C'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(editor.text(), "copy\n");
        assert_eq!(control(&mut editor, 'c'), NoteEditorAction::Quit);
    }

    #[kramli_test_macros::test]
    fn escape_discard_and_save_close_use_existing_async_contract() {
        let mut editor = plain_editor("text");
        key(&mut editor, 'x');
        assert!(matches!(
            editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty())),
            NoteEditorAction::None
        ));
        assert!(editor.pending_discard);
        editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
        assert!(!editor.pending_discard);
        assert!(matches!(
            editor.apply_toolbar(ToolbarButton::Save),
            NoteEditorAction::SaveAndClose
        ));
    }

    fn event(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::empty())
    }

    fn modified(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::empty(),
        }
    }

    #[kramli_test_macros::test]
    fn history_deduplicates_bounds_undo_redo_and_restores_insertion_state() {
        let mut editor = plain_editor("");
        editor.record_history();
        let history = editor.history.len();
        editor.record_history();
        assert_eq!(editor.history.len(), history);
        control(&mut editor, 'z');
        control(&mut editor, 'y');
        for ch in "abcdefghijklmnopqrstuvwxyz"
            .chars()
            .cycle()
            .take(HISTORY_LIMIT + 2)
        {
            key(&mut editor, ch);
        }
        assert_eq!(editor.history.len(), HISTORY_LIMIT);
        assert_eq!(editor.redo.len(), 0);
        editor.close_after_save = true;
        control(&mut editor, 'z');
        assert!(!editor.close_after_save);
        let restored_revision = editor.revision;
        let snapshot = Snapshot {
            cursor: usize::MAX,
            anchor: Some(0),
            delta: "not-json".to_string(),
            insertion_attributes: None,
        };
        editor.restore(snapshot);
        assert!(editor.status.is_some());
        assert!(editor.cursor <= plain_document_length(&editor.document));
        assert_eq!(editor.revision, restored_revision + 1);
    }

    #[kramli_test_macros::test]
    fn paste_cut_and_clipboard_fallback_respect_mode_and_empty_selection() {
        struct UnavailableClipboard;
        impl TextClipboard for UnavailableClipboard {
            fn read(&mut self) -> Option<String> {
                None
            }

            fn write(&mut self, _text: &str) {}
        }
        let mut editor = plain_editor("copy");
        editor.system_clipboard = Box::new(UnavailableClipboard);
        assert_eq!(editor.copy_selection(false), "");
        control(&mut editor, 'a');
        editor.copy_selection(false);
        control(&mut editor, 'v');
        assert_eq!(editor.text(), "copy\n");
        editor.mode = NoteEditorMode::Conflict;
        editor.paste("ignored");
        assert_eq!(editor.text(), "copy\n");
        editor.mode = NoteEditorMode::Hybrid;
        editor.link_editing = true;
        editor.link_buffer = "ab".into();
        editor.link_cursor = 1;
        editor.paste("\r\nX");
        assert_eq!(editor.link_buffer, "a\nXb");
        assert_eq!(editor.link_cursor, 3);
        let mut system = SystemClipboard {
            clipboard: Some(None),
        };
        assert_eq!(system.read(), None);
        system.write("ignored without a system clipboard");
        let mut system = SystemClipboard::default();
        let _ = system.read();
        system.write("clipboard write should remain non-fatal when unavailable");
        control(&mut editor, 'z');
        control(&mut editor, 'y');
        editor.handle_key(event(KeyCode::Delete));
        let mut protected = NoteEditorState::new(
            1,
            NoteDocument::from_delta("[{\"insert\":{\"image\":\"x\"}},{\"insert\":\"\\n\"}]", 1)
                .unwrap(),
        );
        protected.replace_selection("blocked");
        assert!(protected.status.is_some());
    }

    #[kramli_test_macros::test]
    fn word_navigation_visual_positions_and_format_activity_match_the_cursor() {
        let mut editor = plain_editor("one two\nthree");
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(editor.cursor, 4);
        editor.handle_key(modified(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(editor.cursor, 0);
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::CONTROL));
        editor.handle_key(modified(
            KeyCode::Left,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(editor.selection(), (0, 4));
        editor.handle_key(event(KeyCode::Left));
        assert_eq!((editor.cursor, editor.selection()), (0, (0, 0)));
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::SHIFT));
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::SHIFT));
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::SHIFT));
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!(editor.selection(), (0, 4));
        editor.handle_key(event(KeyCode::Right));
        assert_eq!((editor.cursor, editor.selection()), (4, (4, 4)));
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::SUPER));
        assert_eq!(editor.cursor, 8);
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::SUPER));
        assert_eq!(editor.cursor, 14);
        editor.handle_key(modified(KeyCode::Left, KeyModifiers::SUPER));
        assert_eq!(editor.cursor, 8);
        editor.handle_key(modified(KeyCode::Left, KeyModifiers::SUPER));
        assert_eq!(editor.cursor, 4);
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::SUPER));
        editor.handle_key(modified(KeyCode::Right, KeyModifiers::SUPER));
        assert_eq!(editor.cursor, 14);
        editor.document.set_insertion_attributes(None);
        let mut linked_cursor = plain_editor("plain");
        linked_cursor
            .document
            .set_insertion_attributes(Some(serde_json::Map::from_iter([(
                "a".into(),
                serde_json::Value::String("https://example.com".into()),
            )])));
        assert!(linked_cursor.format_active(ToolbarButton::Link));
        linked_cursor
            .document
            .set_insertion_attributes(Some(serde_json::Map::from_iter([(
                "link".into(),
                serde_json::Value::String("https://example.com".into()),
            )])));
        assert!(linked_cursor.format_active(ToolbarButton::Link));
        assert_eq!(
            editor.position_for_visual_cell(99, 0),
            plain_document_length(&editor.document)
        );
        assert_eq!(editor.position_for_visual_cell(0, 0), 0);
        assert_eq!(editor.visual_cursor(), (2, 0));
        editor
            .document
            .set_insertion_attributes(Some(serde_json::Map::from_iter([
                ("b".into(), serde_json::Value::Bool(true)),
                ("i".into(), serde_json::Value::Bool(true)),
                ("u".into(), serde_json::Value::Bool(true)),
            ])));
        editor.anchor = None;
        for button in [
            ToolbarButton::Bold,
            ToolbarButton::Italic,
            ToolbarButton::Underline,
        ] {
            assert!(editor.format_active(button), "{button:?}");
        }
        assert!(!editor.format_active(ToolbarButton::Link));
        assert!(!editor.format_active(ToolbarButton::Heading1));
        editor.document.set_insertion_attributes(None);
        editor
            .document
            .apply_quill_edit(
                0,
                0,
                "",
                None,
                None,
                None,
                None,
                None,
                None,
                Some(QuillBlockStyle::Heading(1)),
            )
            .unwrap();
        editor.cursor = 0;
        assert!(editor.format_active(ToolbarButton::Heading1));
        assert!(!editor.format_active(ToolbarButton::Link));
        editor.anchor = Some(0);
        editor.cursor = 3;
        assert!(!editor.format_active(ToolbarButton::Link));
        editor
            .document
            .apply_quill_edit(
                0,
                3,
                "one",
                None,
                None,
                None,
                None,
                None,
                Some("https://example.com".into()),
                None,
            )
            .unwrap();
        assert!(editor.format_active(ToolbarButton::Link));
    }

    #[kramli_test_macros::test]
    fn inline_and_block_toolbar_actions_toggle_styles_and_reject_protected_content() {
        let mut editor = plain_editor("style");
        control(&mut editor, 'a');
        for (button, key) in [
            (ToolbarButton::Italic, "i"),
            (ToolbarButton::Underline, "u"),
        ] {
            editor.apply_toolbar(button);
            assert!(editor
                .document
                .to_delta_json()
                .unwrap()
                .contains(&format!("\"{key}\":true")));
            editor.apply_toolbar(button);
            assert!(!editor
                .document
                .to_delta_json()
                .unwrap()
                .contains(&format!("\"{key}\":true")));
        }
        editor.apply_inline_format(ToolbarButton::Code);
        assert_eq!(
            editor.document.to_delta_json().unwrap(),
            "[{\"insert\":\"style\\n\"}]"
        );
        editor.apply_block_format(ToolbarButton::Bold);
        for (button, block) in [
            (ToolbarButton::Heading2, QuillBlockStyle::Heading(2)),
            (ToolbarButton::Bullet, QuillBlockStyle::Bullet),
            (ToolbarButton::Ordered, QuillBlockStyle::Ordered),
            (ToolbarButton::Quote, QuillBlockStyle::Quote),
            (ToolbarButton::Code, QuillBlockStyle::Code),
        ] {
            editor.apply_toolbar(button);
            assert!(editor
                .document
                .quill_lines()
                .iter()
                .any(|line| line.block == block));
            editor.apply_toolbar(button);
            assert!(editor
                .document
                .quill_lines()
                .iter()
                .all(|line| line.block != block));
        }
        editor.mode = NoteEditorMode::Conflict;
        assert_eq!(
            editor.apply_toolbar(ToolbarButton::Bold),
            NoteEditorAction::None
        );
        editor.mode = NoteEditorMode::Hybrid;
        let document =
            NoteDocument::from_delta("[{\"insert\":{\"image\":\"x\"}},{\"insert\":\"\\n\"}]", 1)
                .unwrap();
        let mut protected = NoteEditorState::new(1, document);
        protected.apply_toolbar(ToolbarButton::Heading1);
        assert!(protected.status.is_some());
        protected.sync_document();
        assert_eq!(protected.status, None);
    }

    #[kramli_test_macros::test]
    fn modified_shortcuts_cover_save_focus_link_cut_copy_and_ignored_keys() {
        let mut editor = plain_editor("shortcuts");
        assert_eq!(control(&mut editor, 's'), NoteEditorAction::Save);
        control(&mut editor, 'i');
        assert_eq!(
            editor.document.collapsed_insertion_attributes().unwrap()["i"],
            true
        );
        control(&mut editor, 'u');
        assert_eq!(
            editor.document.collapsed_insertion_attributes().unwrap()["u"],
            true
        );
        editor.handle_key(event(KeyCode::Enter));
        assert_eq!(editor.text(), "\nshortcuts\n");
        assert_eq!(
            editor.handle_key(modified(KeyCode::Enter, KeyModifiers::CONTROL)),
            NoteEditorAction::SaveAndClose
        );
        control(&mut editor, 'a');
        editor.handle_key(modified(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert!(editor.link_editing);
        editor.handle_key(event(KeyCode::Esc));
        editor.handle_key(modified(KeyCode::Tab, KeyModifiers::CONTROL));
        assert!(editor.toolbar_focus);
        assert_eq!(editor.toolbar_selection, 1);
        editor.handle_key(modified(KeyCode::BackTab, KeyModifiers::CONTROL));
        assert_eq!(editor.toolbar_selection, 0);
        editor.toolbar_selection = 0;
        editor.handle_key(modified(KeyCode::BackTab, KeyModifiers::CONTROL));
        assert_eq!(editor.toolbar_selection, TOOLBAR_BUTTONS.len() - 1);
        editor.handle_key(modified(KeyCode::Char('?'), KeyModifiers::CONTROL));
        editor.toolbar_focus = false;
        editor.handle_key(modified(KeyCode::Char('x'), KeyModifiers::CONTROL));
        assert_eq!(editor.text(), "");
        editor.handle_key(modified(
            KeyCode::Char('C'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
    }

    #[kramli_test_macros::test]
    fn toolbar_keyboard_navigation_wraps_focus_and_activates_both_accept_keys() {
        let mut editor = plain_editor("text");
        editor.handle_key(event(KeyCode::BackTab));
        assert!(editor.toolbar_focus);
        assert_eq!(editor.toolbar_selection, TOOLBAR_BUTTONS.len() - 1);
        editor.handle_key(event(KeyCode::Right));
        assert_eq!(editor.toolbar_selection, TOOLBAR_BUTTONS.len() - 1);
        editor.handle_key(event(KeyCode::Char(' ')));
        assert!(!editor.toolbar_focus);
        editor.handle_key(event(KeyCode::Esc));
        editor.handle_key(event(KeyCode::Tab));
        assert_eq!(editor.toolbar_selection, 0);
        editor.handle_key(event(KeyCode::Left));
        assert_eq!(editor.toolbar_selection, 0);
        editor.handle_key(event(KeyCode::Enter));
        assert!(editor.document.collapsed_insertion_attributes().is_some());
        editor
            .document
            .set_insertion_attributes(Some(serde_json::Map::new()));
        editor.cursor = 0;
        editor.anchor = Some(5);
        for (button, active_key) in [
            (ToolbarButton::Bold, "b"),
            (ToolbarButton::Italic, "i"),
            (ToolbarButton::Underline, "u"),
        ] {
            editor.apply_toolbar(button);
            assert!(editor
                .document
                .to_delta_json()
                .unwrap()
                .contains(&format!("\"{active_key}\":true")));
            editor.apply_toolbar(button);
            assert!(!editor
                .document
                .to_delta_json()
                .unwrap()
                .contains(&format!("\"{active_key}\":true")));
        }
        editor
            .document
            .apply_quill_edit(
                0,
                5,
                "style",
                None,
                None,
                None,
                None,
                None,
                Some("https://example.com".into()),
                None,
            )
            .unwrap();
        editor.apply_toolbar(ToolbarButton::Link);
        assert!(!editor
            .document
            .to_delta_json()
            .unwrap()
            .contains("example.com"));
        editor.apply_toolbar(ToolbarButton::Link);
        assert!(editor.link_editing);
        editor.handle_key(event(KeyCode::Esc));
        for code in [KeyCode::Tab, KeyCode::BackTab, KeyCode::Esc] {
            editor.toolbar_focus = true;
            editor.handle_key(modified(code, KeyModifiers::SHIFT));
            assert!(!editor.toolbar_focus);
        }
        editor.toolbar_focus = true;
        editor.handle_key(event(KeyCode::Char('?')));
        assert!(editor.toolbar_focus);
    }

    #[kramli_test_macros::test]
    fn document_keys_handle_home_end_scroll_delete_boundaries_and_discard_confirmation() {
        let mut editor = plain_editor("one\ntwo");
        editor.cursor = 5;
        editor.handle_key(modified(KeyCode::Home, KeyModifiers::SHIFT));
        assert_eq!(editor.selection(), (4, 5));
        editor.handle_key(event(KeyCode::End));
        assert_eq!(editor.cursor, 7);
        editor.handle_key(event(KeyCode::PageDown));
        editor.handle_key(event(KeyCode::PageUp));
        assert_eq!(editor.view_scroll, 0);
        editor.handle_key(event(KeyCode::Backspace));
        assert_eq!(editor.text(), "one\ntw\n");
        assert_eq!(
            editor.document.to_delta_json().unwrap(),
            "[{\"insert\":\"one\\ntw\\n\"}]"
        );
        editor.handle_key(event(KeyCode::Delete));
        assert_eq!(editor.text(), "one\ntw");
        editor.handle_key(modified(KeyCode::Char('x'), KeyModifiers::ALT));
        assert_eq!(editor.text(), "one\ntw");
        editor.handle_key(event(KeyCode::F(1)));
        editor.handle_key(modified(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL | KeyModifiers::SUPER,
        ));
        editor.cursor = 0;
        editor.handle_key(event(KeyCode::Backspace));
        editor.cursor = plain_document_length(&editor.document);
        editor.handle_key(event(KeyCode::Delete));
        assert_eq!(editor.text(), "one\ntw");
        editor.pending_discard = true;
        editor.handle_key(event(KeyCode::Char('x')));
        assert!(editor.pending_discard);
        assert_eq!(
            editor.handle_key(event(KeyCode::Enter)),
            NoteEditorAction::Close
        );
        editor.pending_discard = false;
        editor.saving = true;
        assert_eq!(editor.request_close(), NoteEditorAction::None);
        assert!(editor.close_after_save);
        editor.saving = false;
        editor
            .document
            .replace_quill_ops_json(&editor.document.base_delta_json())
            .unwrap();
        assert_eq!(editor.request_close(), NoteEditorAction::Close);
    }

    #[kramli_test_macros::test]
    fn conflict_keyboard_choices_accept_local_server_and_report_invalid_merged_delta() {
        let server = serde_json::json!({
            "list_type": "note", "note_content": "server", "note_version": 2,
            "note_delta": "[{\"insert\":\"server\\n\"}]"
        });
        let hunk = ConflictHunk {
            start_line: 0,
            end_line: 1,
            base: "base".into(),
            local: "local".into(),
            server: "server".into(),
        };
        let mut editor = plain_editor("local");
        editor.apply_merge_outcome(
            crate::note::MergeOutcome {
                markdown: "local".into(),
                merged_delta: Some("[{\"insert\":\"merged\\n\"}]".into()),
                conflicts: vec![hunk.clone()],
            },
            server.clone(),
        );
        assert_eq!(editor.mode, NoteEditorMode::Conflict);
        editor.handle_key(event(KeyCode::Left));
        assert_eq!(editor.conflict_choice, ConflictChoice::Server);
        editor.handle_key(event(KeyCode::Right));
        assert_eq!(editor.conflict_choice, ConflictChoice::Merged);
        editor.merged_markdown = Some("not-json".into());
        editor.handle_key(event(KeyCode::Enter));
        assert!(editor.status.is_some());
        editor.handle_key(event(KeyCode::Tab));
        assert_eq!(editor.conflict_choice, ConflictChoice::Local);
        editor.handle_key(event(KeyCode::Enter));
        assert_eq!(editor.mode, NoteEditorMode::Hybrid);
        editor.conflicts = vec![hunk.clone()];
        editor.mode = NoteEditorMode::Conflict;
        editor.conflict_choice = ConflictChoice::Server;
        editor.server_payload = Some(serde_json::json!({"list_type":"tasks"}));
        editor.handle_key(event(KeyCode::Enter));
        assert_eq!(editor.mode, NoteEditorMode::Conflict);
        editor.server_payload = None;
        editor.conflict_choice = ConflictChoice::Merged;
        editor.merged_markdown = None;
        editor.handle_key(event(KeyCode::Enter));
        assert_eq!(editor.mode, NoteEditorMode::Conflict);
        editor.handle_key(event(KeyCode::F(1)));
        assert_eq!(editor.mode, NoteEditorMode::Conflict);
        editor.conflict_choice = ConflictChoice::Server;
        editor.server_payload = Some(server);
        editor.handle_key(event(KeyCode::Enter));
        assert_eq!(editor.text(), "server\n");
        editor.mode = NoteEditorMode::Conflict;
        editor.conflicts = vec![hunk];
        editor.handle_key(event(KeyCode::Esc));
        assert!(editor.pending_discard);
        editor.apply_merge_outcome(
            crate::note::MergeOutcome {
                markdown: "clean".into(),
                merged_delta: Some("ignored-without-conflicts".into()),
                conflicts: vec![],
            },
            serde_json::Value::Null,
        );
        assert_eq!(editor.mode, NoteEditorMode::Hybrid);
        assert_eq!(editor.merged_markdown, None);
        editor.sync_document();
        assert_eq!(editor.status, None);
    }

    #[kramli_test_macros::test]
    fn link_editor_handles_cancellation_invalid_urls_empty_input_and_control_characters() {
        let mut editor = plain_editor("link");
        control(&mut editor, 'a');
        editor.apply_toolbar(ToolbarButton::Link);
        editor.handle_key(event(KeyCode::Esc));
        assert!(!editor.link_editing);
        assert!(editor.link_buffer.is_empty());
        for url in ["   ", "javascript:alert(1)"] {
            editor.link_editing = true;
            editor.link_buffer = url.into();
            editor.link_cursor = editor.link_buffer.chars().count();
            editor.handle_key(event(KeyCode::Enter));
            assert!(!editor.link_editing);
            if url.starts_with("javascript") {
                assert!(editor.status.is_some());
            }
        }
        editor.link_editing = true;
        editor.link_buffer = "éx".into();
        editor.link_cursor = 1;
        editor.handle_key(event(KeyCode::Right));
        assert_eq!(editor.link_cursor, 2);
        editor.handle_key(event(KeyCode::Left));
        assert_eq!(editor.link_cursor, 1);
        editor.handle_key(event(KeyCode::Char('ü')));
        assert_eq!(editor.link_buffer, "éüx");
        editor.handle_key(modified(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(editor.link_buffer, "éüx");
        editor.handle_key(event(KeyCode::Backspace));
        assert_eq!(editor.link_buffer, "éx");
        editor.link_cursor = 0;
        editor.handle_key(event(KeyCode::Backspace));
        assert_eq!(editor.link_buffer, "éx");
        editor.handle_key(event(KeyCode::F(1)));
        assert!(editor.link_editing);
    }

    #[kramli_test_macros::test]
    fn mouse_routes_scroll_header_toolbar_status_and_ignored_events() {
        let mut editor = plain_editor("mouse");
        let area = Rect::new(0, 0, 80, 24);
        editor.view_scroll = 2;
        editor.handle_mouse(mouse(MouseEventKind::ScrollUp, 10, 10), area);
        assert_eq!(editor.view_scroll, 0);
        editor.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 10), area);
        assert_eq!(editor.view_scroll, 3);
        assert_eq!(
            editor.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0), area),
            NoteEditorAction::Close
        );
        assert_eq!(
            editor.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 79, 1), area),
            NoteEditorAction::SaveAndClose
        );
        assert_eq!(
            editor.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, 0), area),
            NoteEditorAction::None
        );
        let toolbar = editor_layout(area).toolbar;
        assert_eq!(
            editor.handle_mouse(
                mouse(MouseEventKind::Down(MouseButton::Left), 79, toolbar.y),
                area
            ),
            NoteEditorAction::None
        );
        assert_eq!(
            editor.handle_mouse(
                mouse(MouseEventKind::Down(MouseButton::Right), 2, toolbar.y),
                area
            ),
            NoteEditorAction::None
        );
        assert_eq!(
            editor.handle_mouse(mouse(MouseEventKind::Moved, 10, 23), area),
            NoteEditorAction::None
        );
        editor.mouse_selecting = true;
        editor.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 10, 2), area);
        assert!(!editor.mouse_selecting);
        editor.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 10, 2), area);
        editor.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Right), 10, 2), area);
    }

    #[kramli_test_macros::test]
    fn toolbar_metadata_icons_and_labels_stay_aligned_with_every_button() {
        let buttons = [
            ToolbarButton::Bold,
            ToolbarButton::Italic,
            ToolbarButton::Underline,
            ToolbarButton::Link,
            ToolbarButton::Heading1,
            ToolbarButton::Heading2,
            ToolbarButton::Bullet,
            ToolbarButton::Ordered,
            ToolbarButton::Quote,
            ToolbarButton::Code,
            ToolbarButton::Back,
            ToolbarButton::Save,
        ];
        for button in buttons {
            assert!(!button.icon().is_empty());
            assert!(!button.text_fallback().is_empty());
            assert!(!button.label().is_empty());
            assert_eq!(button.is_block_format(), block_for_button(button).is_some());
        }
        let mut editor = plain_editor("x");
        editor.toolbar_selection = TOOLBAR_BUTTONS.len();
        assert_eq!(editor.toolbar_label(), "");
        editor.toolbar_selection = 0;
        assert_eq!(editor.toolbar_label(), ToolbarButton::Bold.label());
        assert_eq!(editor.toolbar_glyph(ToolbarButton::Link), "🔗");
        assert!(editor
            .toolbar_protocol(ToolbarButton::Bold, None, Rect::new(0, 0, 4, 1))
            .is_none());
        let picker = Picker::halfblocks();
        assert!(editor
            .toolbar_protocol(ToolbarButton::Bold, Some(&picker), Rect::new(0, 0, 4, 1))
            .is_none());
        editor.refresh_images();
        let _ = editor.has_pending_images();
        assert_eq!(char_to_byte("éx", 1), 2);
        assert_eq!(next_grapheme_boundary("", 0, 0), 0);
        assert_eq!(grapheme_width(""), 1);
    }

    #[kramli_test_macros::test]
    fn rendering_handles_conflicts_statuses_small_areas_opaque_lines_and_scroll_positions() {
        let mut editor = plain_editor("text");
        editor
            .document
            .replace_quill_ops_json(concat!(
                "[{\"insert\":\"plain\"},{\"insert\":\"\\n\",\"attributes\":{\"heading\":3}},",
                "{\"insert\":\"bullet\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"ul\"}},",
                "{\"insert\":\"ordered\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"ol\"}},",
                "{\"insert\":\"quote\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"quote\"}},",
                "{\"insert\":{\"image\":\"future\"}},{\"insert\":\"\\n\"}]"
            ))
            .unwrap();
        editor.anchor = Some(0);
        editor.cursor = 5;
        editor.view_scroll = 100;
        let content = text(&rendered(&mut editor));
        assert!(content.contains("Note") || content.contains("embed"));
        editor.view_scroll = 0;
        for state in ["link", "discard", "error", "saving"] {
            editor.link_editing = state == "link";
            editor.pending_discard = state == "discard";
            editor.status = (state == "error").then(|| "error".into());
            editor.saving = state == "saving";
            let _ = rendered(&mut editor);
        }
        editor.link_editing = false;
        editor.pending_discard = false;
        editor.status = None;
        editor.saving = false;
        editor.mode = NoteEditorMode::Conflict;
        editor.conflicts = vec![ConflictHunk {
            start_line: 0,
            end_line: 1,
            base: "base".into(),
            local: "local".into(),
            server: "server".into(),
        }];
        for choice in [
            ConflictChoice::Local,
            ConflictChoice::Server,
            ConflictChoice::Merged,
        ] {
            editor.conflict_choice = choice;
            assert!(text(&rendered(&mut editor)).contains("base"));
        }
        editor.view_scroll = 1;
        editor.link_editing = true;
        editor.document.replace_quill_ops_json(concat!(
            "[{\"insert\":\"flowchart LR\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},",
            "{\"insert\":\"A-->B\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}}]"
        )).unwrap();
        let picker = Picker::halfblocks();
        let mut renderer = MermaidRenderer::default();
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        editor.view_scroll = 100;
        terminal
            .draw(|frame| {
                draw_note_editor_with_images(
                    frame,
                    &mut editor,
                    "Notes",
                    Some((&picker, &mut renderer)),
                )
            })
            .unwrap();
        let backend = ratatui::backend::TestBackend::new(20, 1);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| draw_note_editor_with_images(frame, &mut editor, "Notes", None))
            .unwrap();
    }

    #[kramli_test_macros::test]
    fn rich_run_styles_and_mermaid_mapping_cover_non_diagram_and_out_of_range_rows() {
        let run = QuillRun {
            start: 0,
            end: 1,
            text: "x".into(),
            bold: true,
            italic: true,
            underline: true,
            strike: true,
            code: true,
            link: Some("https://example.com".into()),
        };
        let selected = run_style(&run, QuillBlockStyle::Heading(3), true);
        assert!(selected.add_modifier.contains(Modifier::BOLD));
        assert!(selected.add_modifier.contains(Modifier::ITALIC));
        assert!(selected.add_modifier.contains(Modifier::UNDERLINED));
        assert!(selected.add_modifier.contains(Modifier::CROSSED_OUT));
        assert_eq!(selected.bg, Some(SELECTED_BG()));
        for (level, color) in [(1, ACCENT()), (2, Color::Cyan), (3, Color::Magenta)] {
            assert_eq!(
                run_style(&run, QuillBlockStyle::Heading(level), false).fg,
                Some(color)
            );
        }
        let mut editor = plain_editor("plain");
        editor.document.replace_quill_ops_json(concat!(
            "[{\"insert\":\"not a diagram\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},",
            "{\"insert\":\"flowchart LR\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},",
            "{\"insert\":\"A-->B\"},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}},",
            "{\"insert\":{\"future\":\"opaque\"}},{\"insert\":\"\\n\",\"attributes\":{\"block\":\"code\"}}]"
        )).unwrap();
        let lines = editor.document.quill_lines();
        assert!(mermaid_ranges(&lines).is_empty());
        assert_eq!(source_row_for_visual_row(&lines, 3), 3);
        assert_eq!(
            source_row_for_visual_row(&lines, usize::MAX),
            lines.len() - 1
        );
        assert!(line_prefix(&lines[0]).is_none());
        let picker = Picker::halfblocks();
        let mut renderer = MermaidRenderer::default();
        let backend = ratatui::backend::TestBackend::new(40, 4);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                draw_note_editor_with_images(
                    frame,
                    &mut editor,
                    "Notes",
                    Some((&picker, &mut renderer)),
                )
            })
            .unwrap();
    }
}
