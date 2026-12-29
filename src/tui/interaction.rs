use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::models::{HEALTH_METRICS, HEALTH_WORKOUT_TYPE_SUGGESTIONS};

use super::{
    active_editor_value, active_editor_value_mut, autocomplete_last_tag,
    due_date_input_prefix_allowed, editor_fields, tr, wrapped_index, EditorField, EditorMode,
    EditorState, FooterAction, KeyBindings, ListItem,
};

#[derive(Clone, Debug, Default)]
pub(crate) struct TextBuffer {
    pub(crate) value: String,
    pub(crate) cursor: usize,
}

impl TextBuffer {
    pub(crate) fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let cursor = value.len();
        Self { value, cursor }
    }

    pub(crate) fn value(&self) -> &str {
        &self.value
    }

    pub(crate) fn move_left(&mut self) {
        self.cursor = self.value[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(index, _)| index);
    }

    pub(crate) fn move_right(&mut self) {
        self.cursor = self.value[self.cursor..]
            .grapheme_indices(true)
            .nth(1)
            .map_or(self.value.len(), |(index, _)| self.cursor + index);
    }

    pub(crate) fn insert(&mut self, text: &str) {
        self.value.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    pub(crate) fn backspace(&mut self) {
        let Some((previous, _)) = self.value[..self.cursor].grapheme_indices(true).next_back()
        else {
            return;
        };
        self.value.replace_range(previous..self.cursor, "");
        self.cursor = previous;
    }

    pub(crate) fn delete(&mut self) {
        if self.cursor == self.value.len() {
            return;
        }
        let next = self.value[self.cursor..]
            .grapheme_indices(true)
            .nth(1)
            .map_or(self.value.len(), |(index, _)| self.cursor + index);
        self.value.replace_range(self.cursor..next, "");
    }

    pub(crate) fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    pub(crate) fn apply_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('a') => {
                    self.cursor = 0;
                    return true;
                }
                KeyCode::Char('e') => {
                    self.cursor = self.value.len();
                    return true;
                }
                KeyCode::Char('u') => {
                    self.clear();
                    return true;
                }
                _ => return false,
            }
        }
        match key.code {
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.value.len(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::ALT) => {
                self.insert(&ch.to_string());
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn rendered_value(&self) -> String {
        format!(
            "{}▏{}",
            &self.value[..self.cursor],
            &self.value[self.cursor..]
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConfirmationKind {
    DeleteItem {
        item_id: i64,
        text: String,
    },
    DeleteList {
        list_id: i64,
        name: String,
    },
    LeaveList {
        list_id: i64,
        name: String,
    },
    DeleteFolder {
        folder_id: i64,
        name: String,
    },
    DeleteFocusSession {
        session_id: i64,
        title: String,
    },
    DeleteComment {
        item_id: i64,
        comment_id: i64,
        text: String,
    },
    DiscardFocusSession,
    DiscardEditor,
    Quit,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CommandPalette {
    pub(crate) input: TextBuffer,
    pub(crate) selected: usize,
    pub(crate) scroll: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PaletteKey {
    Handled,
    Close,
    Run(Option<FooterAction>),
}

pub(crate) const ALL_ACTIONS: [FooterAction; 17] = [
    FooterAction::Add,
    FooterAction::Edit,
    FooterAction::ToggleDone,
    FooterAction::Delete,
    FooterAction::Filter,
    FooterAction::Refresh,
    FooterAction::Comment,
    FooterAction::OpenImage,
    FooterAction::Attach,
    FooterAction::Members,
    FooterAction::Invite,
    FooterAction::ListSettings,
    FooterAction::GlobalCalendar,
    FooterAction::Undo,
    FooterAction::LeaveList,
    FooterAction::Help,
    FooterAction::Quit,
];

pub(crate) const PRIMARY_ACTIONS: [FooterAction; 9] = [
    FooterAction::Add,
    FooterAction::Edit,
    FooterAction::ToggleDone,
    FooterAction::Filter,
    FooterAction::ListSettings,
    FooterAction::Refresh,
    FooterAction::Undo,
    FooterAction::Help,
    FooterAction::Quit,
];

impl CommandPalette {
    pub(crate) fn matching_actions(&self, bindings: &KeyBindings) -> Vec<FooterAction> {
        let query = self.input.value().trim().to_lowercase();
        ALL_ACTIONS
            .into_iter()
            .filter(|action| {
                query.is_empty()
                    || action.chip_label().to_lowercase().contains(&query)
                    || bindings.label_for(*action).to_lowercase() == query
            })
            .collect()
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent, bindings: &KeyBindings) -> PaletteKey {
        let count = self.matching_actions(bindings).len();
        match key.code {
            KeyCode::Esc => return PaletteKey::Close,
            KeyCode::Enter => {
                return PaletteKey::Run(
                    self.matching_actions(bindings).get(self.selected).copied(),
                );
            }
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(count.saturating_sub(1)),
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(8),
            KeyCode::PageDown => {
                self.selected = (self.selected + 8).min(count.saturating_sub(1));
            }
            _ => {
                if self.input.apply_key(key) {
                    self.selected = 0;
                    self.scroll = 0;
                }
            }
        }
        PaletteKey::Handled
    }

    pub(crate) fn ensure_visible(&mut self, height: usize) {
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if height > 0 && self.selected >= self.scroll + height {
            self.scroll = self.selected + 1 - height;
        }
    }
}

pub(crate) fn is_palette_shortcut(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char(':'))
        || (matches!(
            key.code,
            KeyCode::Char('p') | KeyCode::Char('P') | KeyCode::Char('s') | KeyCode::Char('S')
        ) && key.modifiers.contains(KeyModifiers::CONTROL))
}

pub(crate) fn handle_grouped_editor_key(
    editor: &mut EditorState,
    key: KeyEvent,
    choices: &[String],
) -> bool {
    if let Some(handled) = handle_suggestion_shortcut(editor, key, choices) {
        return handled;
    }
    if expand_active_editor_section(editor, key) || handle_editor_movement_key(editor, key) {
        return true;
    }
    if handle_editor_choice_key(editor, key, choices).is_some() {
        return true;
    }
    if key.code == KeyCode::Enter {
        if editor.active_field_allows_newline() {
            return insert_into_editor(editor, "\n");
        }
        if matches!(editor.mode, EditorMode::Create | EditorMode::Edit)
            && editor.active_field == EditorField::Text
        {
            return false;
        }
    }
    if select_editor_boundary(editor, key) {
        return true;
    }
    if is_editor_text_key(key.code) {
        return apply_editor_text_key(editor, key, choices);
    }
    false
}

fn handle_suggestion_shortcut(
    editor: &mut EditorState,
    key: KeyEvent,
    choices: &[String],
) -> Option<bool> {
    ((key.modifiers.contains(KeyModifiers::ALT) || key.modifiers.contains(KeyModifiers::CONTROL))
        && matches!(key.code, KeyCode::Up | KeyCode::Down))
    .then(|| {
        apply_suggestion(
            editor,
            if key.code == KeyCode::Up { -1 } else { 1 },
            choices,
            &[],
        )
    })
}

fn expand_active_editor_section(editor: &mut EditorState, key: KeyEvent) -> bool {
    let section = super::workspace::editor_group(editor.active_field);
    if key.code != KeyCode::Enter
        || !matches!(editor.mode, EditorMode::Create | EditorMode::Edit)
        || editor.expanded_sections.contains(&section)
    {
        return false;
    }
    editor.expanded_sections.insert(section);
    editor.scroll = 0;
    true
}

fn handle_editor_movement_key(editor: &mut EditorState, key: KeyEvent) -> bool {
    let (delta, steps) = match key.code {
        KeyCode::Up | KeyCode::BackTab => (-1, 1),
        KeyCode::Down | KeyCode::Tab => (1, 1),
        KeyCode::PageUp => (-1, 5),
        KeyCode::PageDown => (1, 5),
        _ => return false,
    };
    for _ in 0..steps {
        move_field(editor, delta);
    }
    true
}

fn handle_editor_choice_key(
    editor: &mut EditorState,
    key: KeyEvent,
    choices: &[String],
) -> Option<()> {
    match key.code {
        KeyCode::Left | KeyCode::Right if editor.active_field_is_choice() => cycle_choice(
            editor,
            choices,
            if key.code == KeyCode::Left { -1 } else { 1 },
        ),
        KeyCode::Char(' ') if editor.active_field_is_bool() => toggle_bool(editor),
        KeyCode::Enter if editor.active_field_is_choice() => {
            if editor.active_field_is_bool() {
                toggle_bool(editor);
            } else if choices.is_empty()
                && matches!(
                    editor.active_field,
                    EditorField::RepeatType | EditorField::RepeatIntervalUnit
                )
            {
                let values = if editor.active_field == EditorField::RepeatType {
                    super::workspace::repeat_type_choices()
                } else {
                    super::workspace::repeat_unit_choices()
                };
                cycle_choice(editor, &values, 1);
            } else if !choices.is_empty() {
                cycle_choice(editor, choices, 1);
            }
        }
        _ => return None,
    }
    Some(())
}

fn select_editor_boundary(editor: &mut EditorState, key: KeyEvent) -> bool {
    if !key.modifiers.contains(KeyModifiers::CONTROL) {
        return false;
    }
    let fields = editor_fields(editor.mode);
    let field = match key.code {
        KeyCode::Home => fields.first(),
        KeyCode::End => fields.last(),
        _ => return false,
    };
    if let Some(field) = field {
        editor.active_field = *field;
        editor.cursor = active_editor_value(editor).len();
    }
    true
}

fn is_editor_text_key(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::Left
            | KeyCode::Right
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Char(_)
    )
}

fn apply_editor_text_key(editor: &mut EditorState, key: KeyEvent, choices: &[String]) -> bool {
    let mut buffer = TextBuffer::new(active_editor_value(editor).clone());
    buffer.cursor = editor.cursor.min(buffer.value.len());
    if !buffer.apply_key(key) || !editor_input_allowed(editor, &buffer.value, choices) {
        return false;
    }
    editor.cursor = buffer.cursor;
    *active_editor_value_mut(editor) = buffer.value;
    true
}

pub(crate) fn cycle_suggestion_value(
    current: &str,
    suggestions: &[String],
    delta: isize,
) -> Option<String> {
    if delta == 0 || suggestions.is_empty() {
        return None;
    }
    let current = current.trim();
    if let Some(index) = suggestions
        .iter()
        .position(|value| value.eq_ignore_ascii_case(current))
    {
        return suggestions
            .get(wrapped_index(index, delta.signum(), suggestions.len()))
            .cloned();
    }
    let prefix = current.to_ascii_lowercase();
    let filtered = suggestions
        .iter()
        .filter(|value| {
            prefix.is_empty() || value.to_ascii_lowercase().starts_with(prefix.as_str())
        })
        .collect::<Vec<_>>();
    if filtered.is_empty() {
        return None;
    }
    if delta.is_negative() {
        filtered.last().cloned().cloned()
    } else {
        filtered.first().cloned().cloned()
    }
}

pub(crate) fn apply_suggestion(
    editor: &mut EditorState,
    delta: isize,
    choices: &[String],
    tags: &[String],
) -> bool {
    if delta == 0 {
        return false;
    }
    let on_off = vec![tr("label-off"), tr("label-on")];
    let metrics = HEALTH_METRICS
        .iter()
        .map(|value| (*value).to_string())
        .collect::<Vec<_>>();
    let workouts = HEALTH_WORKOUT_TYPE_SUGGESTIONS
        .iter()
        .map(|value| (*value).to_string())
        .collect::<Vec<_>>();
    let (suggestions, is_tags): (&[String], bool) = match editor.active_field {
        EditorField::Reminder | EditorField::Habit => (&on_off, false),
        EditorField::RepeatType | EditorField::RepeatIntervalUnit => {
            let values = if editor.active_field == EditorField::RepeatType {
                super::workspace::repeat_type_choices()
            } else {
                super::workspace::repeat_unit_choices()
            };
            let Some(next) = cycle_suggestion_value(active_editor_value(editor), &values, delta)
            else {
                return false;
            };
            *active_editor_value_mut(editor) = next;
            editor.cursor = active_editor_value(editor).len();
            return true;
        }
        EditorField::HealthMetric => (&metrics, false),
        EditorField::HealthWorkoutType => (&workouts, false),
        EditorField::Progress => (choices, false),
        EditorField::Tags => (tags, true),
        _ => return false,
    };
    let next = if is_tags {
        autocomplete_last_tag(active_editor_value(editor), suggestions, delta)
    } else {
        cycle_suggestion_value(active_editor_value(editor), suggestions, delta)
    };
    let Some(next) = next else {
        return false;
    };
    *active_editor_value_mut(editor) = next;
    editor.cursor = active_editor_value(editor).len();
    true
}

pub(crate) fn move_field(editor: &mut EditorState, delta: isize) {
    let fields = editor_fields(editor.mode);
    if fields.is_empty() {
        return;
    }
    let current = fields
        .iter()
        .position(|field| *field == editor.active_field)
        .unwrap_or(0) as isize;
    let next = (current + delta).clamp(0, fields.len() as isize - 1) as usize;
    editor.active_field = fields[next];
    editor.cursor = active_editor_value(editor).len();
}

fn cycle_choice(editor: &mut EditorState, choices: &[String], delta: isize) {
    if editor.active_field_is_bool() {
        toggle_bool(editor);
        return;
    }
    let choices = if matches!(
        editor.active_field,
        EditorField::RepeatType | EditorField::RepeatIntervalUnit
    ) {
        if editor.active_field == EditorField::RepeatType {
            super::workspace::repeat_type_choices()
        } else {
            super::workspace::repeat_unit_choices()
        }
    } else {
        choices.to_vec()
    };
    let choices = choices.as_slice();
    if choices.is_empty() {
        return;
    }
    let current = active_editor_value(editor).trim();
    let index = choices
        .iter()
        .position(|choice| choice.eq_ignore_ascii_case(current))
        .unwrap_or_else(|| if delta < 0 { 0 } else { choices.len() - 1 });
    let next = (index as isize + delta).rem_euclid(choices.len() as isize) as usize;
    active_editor_value_mut(editor).clone_from(&choices[next]);
    editor.cursor = active_editor_value(editor).len();
}

fn toggle_bool(editor: &mut EditorState) {
    let enabled = super::parse_editor_bool_input(active_editor_value(editor)).unwrap_or(false);
    *active_editor_value_mut(editor) = if enabled {
        tr("label-off")
    } else {
        tr("label-on")
    };
    editor.cursor = active_editor_value(editor).len();
}

fn insert_into_editor(editor: &mut EditorState, value: &str) -> bool {
    let mut buffer = TextBuffer::new(active_editor_value(editor).clone());
    buffer.cursor = editor.cursor.min(buffer.value.len());
    buffer.insert(value);
    editor.cursor = buffer.cursor;
    *active_editor_value_mut(editor) = buffer.value;
    true
}

pub(crate) fn paste_into_editor(editor: &mut EditorState, value: &str) -> bool {
    let value = if editor.mode == EditorMode::Note || editor.active_field_allows_newline() {
        value.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        value.split(['\r', '\n']).collect::<Vec<_>>().join(" ")
    };
    insert_into_editor(editor, &value)
}

fn editor_input_allowed(editor: &EditorState, value: &str, choices: &[String]) -> bool {
    match editor.active_field {
        EditorField::DueDate | EditorField::PlannedDate => due_date_input_prefix_allowed(value),
        EditorField::Progress => {
            let candidate = value.trim().to_lowercase();
            candidate.is_empty()
                || choices
                    .iter()
                    .any(|choice| choice.trim().to_lowercase().starts_with(&candidate))
        }
        _ => true,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WrappedRow {
    pub(crate) item_index: usize,
    pub(crate) first_row: usize,
    pub(crate) height: usize,
}

pub(crate) fn wrap_display_lines(value: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::default()];
    }
    let mut lines = Vec::new();
    let trailing_empty_line = (value.is_empty() || value.ends_with('\n')).then_some("");
    for logical_line in value.lines().chain(trailing_empty_line) {
        let mut line = String::default();
        let mut column = 0;
        for grapheme in logical_line.graphemes(true) {
            let grapheme_width = UnicodeWidthStr::width(grapheme);
            if column + grapheme_width > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                column = 0;
            }
            line.push_str(grapheme);
            column += grapheme_width;
        }
        lines.push(line);
    }
    lines
}

pub(crate) fn fit_display_cell(value: &str, width: usize) -> String {
    let mut result = String::default();
    let mut used = 0;
    for grapheme in value.graphemes(true) {
        let grapheme_width = UnicodeWidthStr::width(grapheme);
        if used + grapheme_width > width {
            break;
        }
        result.push_str(grapheme);
        used += grapheme_width;
    }
    result.push_str(&" ".repeat(width.saturating_sub(used)));
    result
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ItemViewportLayout {
    pub(crate) rows: Vec<WrappedRow>,
    pub(crate) start: usize,
    pub(crate) selected_position: usize,
}

/// Lay out only the selected item and enough rows to scroll it into view and
/// fill the terminal. `start` and every `first_row` are relative to `scroll`.
pub(crate) fn item_viewport_layout(
    items: &[ListItem],
    visible: &[usize],
    selected_item: usize,
    scroll: usize,
    height: usize,
    width: usize,
) -> ItemViewportLayout {
    let selected_position = visible
        .iter()
        .position(|item_index| *item_index == selected_item)
        .unwrap_or(0);
    if visible.is_empty() {
        return ItemViewportLayout {
            rows: Vec::new(),
            start: 0,
            selected_position,
        };
    }
    let mut rows = Vec::new();
    let push_row = |position: usize, first_row: usize, rows: &mut Vec<WrappedRow>| {
        let item_index = visible[position];
        let Some(item) = items.get(item_index) else {
            return;
        };
        let height = wrap_display_lines(&format!("  {}", super::item_row_text(item)), width).len();
        rows.push(WrappedRow {
            item_index,
            first_row,
            height,
        });
    };
    // Every row is at least one terminal cell high, so at most `height`
    // preceding items can remain visible with the selected item. This keeps
    // the exact wrapped layout without measuring an entire large list.
    let scroll = scroll.min(selected_position);
    let first_position = selected_position.saturating_sub(height).max(scroll);
    let mut used = 0;
    for position in first_position..=selected_position {
        push_row(position, used, &mut rows);
        used = rows.last().map_or(used, |row| row.first_row + row.height);
    }
    let mut start = first_position;
    while used > height && start < selected_position {
        used = used.saturating_sub(rows[0].height);
        rows.remove(0);
        start += 1;
    }
    let mut used = 0;
    for row in &mut rows {
        row.first_row = used;
        used += row.height;
    }
    let mut used: usize = rows.iter().map(|row| row.height).sum();
    let mut next = selected_position.saturating_add(1);
    while used < height.saturating_add(1) && next < visible.len() {
        push_row(next, used, &mut rows);
        used = rows.last().map_or(used, |row| row.first_row + row.height);
        next += 1;
    }
    ItemViewportLayout {
        rows,
        start,
        selected_position,
    }
}

pub(crate) fn item_viewport_hit(
    items: &[ListItem],
    visible: &[usize],
    selected_item: usize,
    scroll: usize,
    height: usize,
    width: usize,
    row: usize,
) -> Option<usize> {
    item_at_layout_row(
        &item_viewport_layout(items, visible, selected_item, scroll, height, width).rows,
        row,
    )
}

pub(crate) fn item_at_layout_row(rows: &[WrappedRow], row: usize) -> Option<usize> {
    rows.iter()
        .find(|entry| row >= entry.first_row && row < entry.first_row + entry.height)
        .map(|entry| entry.item_index)
}

#[cfg(test)]
pub(crate) fn scroll_item_into_view(
    rows: &[WrappedRow],
    selected: usize,
    current_scroll: usize,
    height: usize,
) -> usize {
    let Some(position) = rows.iter().position(|row| row.item_index == selected) else {
        return current_scroll.min(rows.len().saturating_sub(1));
    };
    if position < current_scroll {
        return position;
    }
    let mut scroll = current_scroll;
    while scroll < position {
        let used: usize = rows[scroll..=position].iter().map(|row| row.height).sum();
        if used <= height {
            break;
        }
        scroll += 1;
    }
    scroll
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::EditorSection;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::empty())
    }

    #[kramli_test_macros::test]
    fn text_buffer_edits_whole_graphemes_at_cursor() {
        let mut buffer = TextBuffer::new("a👩‍👩‍👧‍👧b");
        buffer.move_left();
        buffer.backspace();
        assert_eq!(buffer.value(), "ab");
        buffer.cursor = 0;
        buffer.insert("ü");
        buffer.cursor = buffer.value.len();
        buffer.move_left();
        buffer.delete();
        assert_eq!(buffer.value(), "üa");
        buffer.clear();
        assert_eq!(buffer.rendered_value(), "▏");
        buffer.backspace();
        assert_eq!(buffer.value(), "");
        assert_eq!(buffer.cursor, 0);
    }

    #[kramli_test_macros::test]
    fn text_buffer_shortcuts_and_boundaries_preserve_unicode() {
        let mut buffer = TextBuffer::new("ab");
        for (code, expected) in [
            (KeyCode::Char('a'), 0),
            (KeyCode::Char('e'), 2),
            (KeyCode::Char('u'), 0),
        ] {
            assert!(buffer.apply_key(KeyEvent::new(code, KeyModifiers::CONTROL)));
            assert_eq!(buffer.cursor, expected);
        }
        assert!(buffer.value.is_empty());
        assert!(!buffer.apply_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)));
        buffer.insert("é");
        assert!(buffer.apply_key(key(KeyCode::Home)));
        assert!(buffer.apply_key(key(KeyCode::End)));
        assert!(buffer.apply_key(key(KeyCode::Left)));
        assert!(buffer.apply_key(key(KeyCode::Right)));
        assert!(buffer.apply_key(key(KeyCode::Backspace)));
        buffer.insert("é");
        assert!(buffer.apply_key(key(KeyCode::Delete)));
        assert!(buffer.apply_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty())));
        assert!(!buffer.apply_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT)));
        assert_eq!(buffer.value, "éx");
        assert_eq!(buffer.rendered_value(), "éx▏");
    }

    #[kramli_test_macros::test]
    fn palette_navigation_and_empty_choices_stay_bounded() {
        let bindings = KeyBindings::from_sources(|_| None);
        let mut palette = CommandPalette::default();
        assert!(palette.handle_key(key(KeyCode::PageUp), &bindings) == PaletteKey::Handled);
        palette.handle_key(key(KeyCode::PageDown), &bindings);
        assert_eq!(palette.selected, 8);
        palette.handle_key(key(KeyCode::Down), &bindings);
        assert_eq!(palette.selected, 9);
        palette.ensure_visible(3);
        assert_eq!(palette.scroll, 7);
        palette.handle_key(key(KeyCode::Up), &bindings);
        palette.handle_key(key(KeyCode::PageUp), &bindings);
        assert_eq!(palette.selected, 0);
        palette.ensure_visible(0);
        assert!(palette.handle_key(key(KeyCode::Esc), &bindings) == PaletteKey::Close);
        palette.input = TextBuffer::new("delete");
        palette.selected = 4;
        palette.scroll = 3;
        palette.handle_key(key(KeyCode::Backspace), &bindings);
        assert_eq!(palette.input.value(), "delet");
        assert_eq!(palette.selected, 0);
        assert_eq!(palette.scroll, 0);
        palette.input = TextBuffer::new("no matching action");
        assert!(matches!(
            palette.handle_key(key(KeyCode::Enter), &bindings),
            PaletteKey::Run(None)
        ));
        palette.input = TextBuffer::new("delete");
        palette.handle_key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT),
            &bindings,
        );
        assert!(is_palette_shortcut(key(KeyCode::Char(':'))));
        assert!(!is_palette_shortcut(key(KeyCode::Char('p'))));
    }

    #[kramli_test_macros::test]
    fn grouped_editor_controls_cover_movement_choices_and_newlines() {
        let mut editor = EditorState::blank(EditorMode::Create, None);
        editor.active_field = EditorField::Notes;
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Enter),
            &[]
        ));
        assert!(editor.expanded_sections.contains(&EditorSection::Content));
        editor.mode = EditorMode::Note;
        editor.active_field = EditorField::Text;
        assert!(paste_into_editor(&mut editor, "\n"));
        assert_eq!(editor.text, "\n");
        editor.mode = EditorMode::Comment;
        assert!(paste_into_editor(&mut editor, "\n"));
        assert_eq!(editor.text, "\n ");
        editor.mode = EditorMode::Create;
        editor.expanded_sections.insert(EditorSection::Content);
        editor.expanded_sections.insert(EditorSection::Schedule);
        editor.expanded_sections.insert(EditorSection::Organization);
        editor.expanded_sections.insert(EditorSection::Health);
        editor.active_field = EditorField::Reminder;
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Enter),
            &[]
        ));
        assert_eq!(editor.reminder, tr("label-on"));
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Char(' ')),
            &[]
        ));
        assert_eq!(editor.reminder, tr("label-off"));
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Left),
            &[]
        ));
        assert_eq!(editor.reminder, tr("label-on"));
        editor.active_field = EditorField::RepeatType;
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Enter),
            &[]
        ));
        assert!(!editor.repeat_type.is_empty());
        editor.active_field = EditorField::RepeatIntervalUnit;
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Enter),
            &[]
        ));
        assert_eq!(editor.repeat_interval_unit, "day");
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Right),
            &["week".into()]
        ));
        assert_eq!(editor.repeat_interval_unit, "week");
        editor.active_field = EditorField::Progress;
        editor.progress = "Open".into();
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Enter),
            &["Open".into(), "Done".into()]
        ));
        assert_eq!(editor.progress, "Done");
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Tab),
            &[]
        ));
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::BackTab),
            &[]
        ));
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::PageDown),
            &[]
        ));
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::PageUp),
            &[]
        ));
        assert!(handle_grouped_editor_key(
            &mut editor,
            KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
            &[]
        ));
        assert_eq!(editor.active_field, EditorField::Notes);
        assert!(handle_grouped_editor_key(
            &mut editor,
            KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL),
            &[]
        ));
        assert_eq!(editor.active_field, EditorField::Text);
        assert!(!handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Enter),
            &[]
        ));
        editor.text.clear();
        editor.cursor = 0;
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Char('x')),
            &[]
        ));
        assert_eq!(editor.text, "x");
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Backspace),
            &[]
        ));
        assert!(editor.text.is_empty());
    }

    #[kramli_test_macros::test]
    fn suggestion_and_paste_rules_preserve_supported_fields() {
        let mut editor = EditorState::blank(EditorMode::Create, None);
        assert!(!apply_suggestion(&mut editor, 0, &[], &[]));
        editor.active_field = EditorField::Text;
        assert!(!apply_suggestion(&mut editor, 1, &[], &[]));
        for field in [EditorField::Reminder, EditorField::Habit] {
            editor.active_field = field;
            assert!(apply_suggestion(&mut editor, 1, &[], &[]));
        }
        editor.active_field = EditorField::RepeatType;
        assert!(apply_suggestion(&mut editor, 1, &[], &[]));
        editor.active_field = EditorField::RepeatIntervalUnit;
        assert!(apply_suggestion(&mut editor, 1, &[], &[]));
        editor.active_field = EditorField::HealthMetric;
        assert!(apply_suggestion(&mut editor, 1, &[], &[]));
        editor.active_field = EditorField::HealthWorkoutType;
        assert!(apply_suggestion(&mut editor, 1, &[], &[]));
        editor.active_field = EditorField::Progress;
        assert!(apply_suggestion(
            &mut editor,
            1,
            &["Open".into(), "Done".into()],
            &[]
        ));
        editor.active_field = EditorField::Tags;
        assert!(apply_suggestion(&mut editor, 1, &[], &["fruit".into()]));
        assert_eq!(editor.tags, "fruit");
        editor.active_field = EditorField::Notes;
        paste_into_editor(&mut editor, "a\r\nb\rc");
        assert_eq!(editor.notes, "a\nb\nc");
        editor.mode = EditorMode::QuickAdd;
        editor.active_field = EditorField::Text;
        paste_into_editor(&mut editor, "a\r\nb");
        assert_eq!(editor.text, "a  b");
        editor.mode = EditorMode::Create;
        editor.expanded_sections.insert(EditorSection::Content);
        editor.expanded_sections.insert(EditorSection::Schedule);
        editor.expanded_sections.insert(EditorSection::Organization);
        editor.expanded_sections.insert(EditorSection::Health);
        editor.active_field = EditorField::DueDate;
        editor.expanded_sections.insert(EditorSection::Schedule);
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Char('x')),
            &[]
        ));
        assert_eq!(editor.due_date, "x");
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Char('2')),
            &[]
        ));
        assert_eq!(editor.due_date, "x2");
        editor.active_field = EditorField::Progress;
        assert!(!handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Char('x')),
            &["Open".into()]
        ));
        editor.mode = EditorMode::Palette;
        editor.active_field = EditorField::Text;
        move_field(&mut editor, 1);
        editor.mode = EditorMode::Create;
        move_field(&mut editor, -1);
        assert_eq!(editor.active_field, EditorField::Text);
        move_field(&mut editor, 1);
        assert_eq!(editor.active_field, EditorField::DueDate);
        move_field(&mut editor, -1);
        assert_eq!(editor.active_field, EditorField::Text);
        assert!(handle_suggestion_shortcut(
            &mut editor,
            KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL),
            &[]
        )
        .is_some());
        assert_eq!(cycle_suggestion_value("x", &[], 1), None);
    }

    #[kramli_test_macros::test]
    fn grouped_editor_suggestions_and_control_boundaries_report_handled_keys() {
        let mut editor = EditorState::blank(EditorMode::Create, None);
        editor.active_field = EditorField::Text;
        assert_eq!(
            handle_suggestion_shortcut(
                &mut editor,
                KeyEvent::new(KeyCode::Down, KeyModifiers::ALT),
                &[]
            ),
            Some(false)
        );
        assert!(!handle_grouped_editor_key(
            &mut editor,
            KeyEvent::new(KeyCode::Down, KeyModifiers::ALT),
            &[]
        ));
        assert!(!handle_grouped_editor_key(
            &mut editor,
            KeyEvent::new(KeyCode::F(1), KeyModifiers::CONTROL),
            &[]
        ));

        editor.notes = "first line".into();
        editor.cursor = editor.notes.len();
        editor.active_field = EditorField::Notes;
        editor.expanded_sections.insert(EditorSection::Content);
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Enter),
            &[]
        ));
        assert_eq!(editor.notes, "first line\n");
        assert_eq!(editor.cursor, editor.notes.len());

        editor.active_field = EditorField::Progress;
        editor.progress = "Open".into();
        assert!(handle_grouped_editor_key(
            &mut editor,
            key(KeyCode::Right),
            &[]
        ));
        assert_eq!(editor.progress, "Open");

        editor.active_field = EditorField::RepeatType;
        editor.repeat_type = "not-a-repeat-type".into();
        assert!(!apply_suggestion(&mut editor, -1, &[], &[]));
        assert_eq!(editor.repeat_type, "not-a-repeat-type");
    }

    #[kramli_test_macros::test]
    fn scrolling_keeps_selected_rows_visible_when_they_fit() {
        let rows = vec![
            WrappedRow {
                item_index: 1,
                first_row: 0,
                height: 4,
            },
            WrappedRow {
                item_index: 2,
                first_row: 4,
                height: 4,
            },
        ];
        assert_eq!(scroll_item_into_view(&rows, 1, 0, 4), 0);
        assert_eq!(scroll_item_into_view(&rows, 2, 0, 8), 0);
        assert_eq!(scroll_item_into_view(&rows, 2, 0, 5), 1);
    }

    #[kramli_test_macros::test]
    fn unicode_wrapping_and_hit_rows_share_terminal_cells() {
        assert_eq!(fit_display_cell("界面", 4), "界面");
        assert_eq!(fit_display_cell("e\u{301}", 1), "e\u{301}");
        assert_eq!(wrap_display_lines("ab界面", 3), vec!["ab", "界", "面"]);
        assert_eq!(wrap_display_lines("abc", 0), vec![""]);
        let layout = [WrappedRow {
            item_index: 4,
            first_row: 0,
            height: 2,
        }];
        assert_eq!(item_at_layout_row(&layout, 1), Some(4));
        assert_eq!(item_at_layout_row(&layout, 2), None);
    }

    #[kramli_test_macros::test]
    fn wrapping_preserves_empty_and_trailing_logical_lines() {
        assert_eq!(wrap_display_lines("", 8), vec![""]);
        assert_eq!(wrap_display_lines("a\n", 8), vec!["a", ""]);
        assert_eq!(wrap_display_lines("\n\n", 8), vec!["", "", ""]);
    }

    #[kramli_test_macros::test]
    fn scroll_accounts_for_wrapped_rows_before_selection() {
        let rows = vec![
            WrappedRow {
                item_index: 1,
                first_row: 0,
                height: 4,
            },
            WrappedRow {
                item_index: 2,
                first_row: 4,
                height: 4,
            },
            WrappedRow {
                item_index: 3,
                first_row: 8,
                height: 2,
            },
        ];
        assert_eq!(scroll_item_into_view(&rows, 3, 0, 5), 2);
        assert_eq!(scroll_item_into_view(&rows, 1, 2, 5), 0);
        assert_eq!(scroll_item_into_view(&rows, 99, 5, 5), 2);
        let selected = item_viewport_layout(&[], &[], 0, 0, 8, 30);
        assert!(selected.rows.is_empty());
        let mut items = vec![minimal_item(1, "first"), minimal_item(2, "second")];
        let long = minimal_item(3, &"long ".repeat(30));
        items.push(long);
        let wrapped = item_viewport_layout(&items, &[0, 1, 2], 2, 0, 1, 12);
        assert_eq!(wrapped.selected_position, 2);
        assert!(wrapped.start <= 2);
        assert!(wrapped.rows.len() <= 3);
        assert_eq!(item_viewport_hit(&items, &[99], 99, 0, 2, 30, 0), None);
    }

    fn minimal_item(id: i64, text: &str) -> ListItem {
        serde_json::from_value(serde_json::json!({"id": id, "text": text}))
            .expect("minimal item JSON")
    }

    #[kramli_test_macros::test]
    fn large_list_layout_is_bounded_and_preserves_mouse_positions() {
        let items = (0..1000)
            .map(|index| minimal_item(index, "short"))
            .collect::<Vec<_>>();
        let visible = (0..items.len()).collect::<Vec<_>>();
        let selected = 995;
        let layout = item_viewport_layout(&items, &visible, selected, 0, 8, 30);
        assert_eq!(layout.selected_position, selected);
        assert!(layout.rows.len() <= 10);
        assert!(layout.start <= selected);
        assert_eq!(layout.rows[0].item_index, layout.start);
        let used: usize = layout.rows.iter().map(|row| row.height).sum();
        assert!(used >= 8);
        assert_eq!(item_at_layout_row(&layout.rows, 0), Some(layout.start));
        assert_eq!(layout.rows[0].first_row, 0);
        for pair in layout.rows.windows(2) {
            assert_eq!(pair[1].first_row, pair[0].first_row + pair[0].height);
        }
        assert_eq!(
            item_viewport_hit(&items, &visible, selected, 0, 8, 30, 0),
            Some(layout.start)
        );
        let above = item_viewport_layout(&items, &visible, 4, 50, 8, 30);
        assert_eq!(above.start, 4);
        assert_eq!(above.rows.len(), 9);
        assert_eq!(above.rows[0].item_index, 4);
        assert_eq!(item_at_layout_row(&above.rows, 0), Some(4));
    }

    #[kramli_test_macros::test]
    fn cycle_suggestion_value_handles_exact_and_prefix_matches() {
        let progress = vec![
            "Offen".to_string(),
            "In Arbeit".to_string(),
            "Erledigt".to_string(),
        ];
        assert_eq!(
            cycle_suggestion_value("In Arbeit", &progress, 1),
            Some("Erledigt".to_string())
        );
        assert_eq!(
            cycle_suggestion_value("erledigt", &progress, 1),
            Some("Offen".to_string())
        );

        let tags = vec!["Tag".to_string(), "Tasche".to_string(), "Test".to_string()];
        assert_eq!(
            cycle_suggestion_value("Ta", &tags, 1),
            Some("Tag".to_string())
        );
        assert_eq!(
            cycle_suggestion_value("Ta", &tags, -1),
            Some("Tasche".to_string())
        );
        assert_eq!(cycle_suggestion_value("xyz", &tags, 1), None);
        assert_eq!(cycle_suggestion_value("Ta", &tags, 0), None);
    }

    #[kramli_test_macros::test]
    fn palette_filters_and_uses_configured_shortcuts() {
        let bindings = KeyBindings::from_sources(|_| None);
        let mut palette = CommandPalette {
            input: TextBuffer::new("D"),
            ..CommandPalette::default()
        };
        let matches = palette.matching_actions(&bindings);
        assert!(matches.contains(&FooterAction::Delete));
        palette.selected = matches
            .iter()
            .position(|action| *action == FooterAction::Delete)
            .unwrap();
        assert_eq!(
            palette.handle_key(key(KeyCode::Enter), &bindings),
            PaletteKey::Run(Some(FooterAction::Delete))
        );
        palette.input = TextBuffer::new("SPC");
        assert_eq!(
            palette.matching_actions(&bindings),
            vec![FooterAction::ToggleDone]
        );
        assert!(is_palette_shortcut(KeyEvent::new(
            KeyCode::Char('p'),
            KeyModifiers::CONTROL
        )));
    }
}
