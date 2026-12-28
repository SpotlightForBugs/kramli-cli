mod interaction;
mod list_settings;
mod live_sync;
mod operations;
mod workspace;

use std::cmp::Ordering;
use std::collections::{hash_map::DefaultHasher, BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use image::{load_from_memory, DynamicImage, ImageDecoder, ImageReader};
use ratatui::backend::CrosstermBackend;
use ratatui::prelude::*;
use ratatui::widgets::{
    Block, Borders, Clear, List as TuiList, ListItem as TuiListItem, ListState, Paragraph, Wrap,
};
use ratatui_image::{
    picker::{Picker, ProtocolType},
    protocol::{Protocol, StatefulProtocol},
    FilterType, Image as TuiImage, Resize, StatefulImage,
};
use sentry::{Hub, SentryFutureExt};
use serde_json::{Map, Value};
#[cfg(not(test))]
use tokio::process::Command as TokioCommand;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::api::ApiClient;
use crate::config::Config;
use crate::i18n::{tr, tr_args};
use crate::internal_links::{LinkPreview, LinkPreviewActionKind, LinkPreviewResolver};
use crate::mermaid::MermaidRenderer;
use crate::models::{
    parse_health_goal_parts, Attachment, ItemComment, ListItem, ListState as ApiListState, Profile,
    ShoppingList,
};
#[cfg(test)]
use crate::models::{HEALTH_METRICS, HEALTH_WORKOUT_TYPE_SUGGESTIONS};
use crate::note::{collect_note_link_sources, note_content, NoteDocument};
use crate::note_editor::{NoteEditorAction, NoteEditorState};

const ACCENT: Color = Color::Rgb(126, 200, 255);
const STATUS_COLOR: Color = Color::Rgb(126, 231, 155);
const SELECTED_BG: Color = Color::Rgb(35, 103, 197);
const PANEL_BORDER: Color = Color::Rgb(56, 75, 94);
const SURFACE_BG: Color = Color::Rgb(18, 28, 39);
const FIELD_BG: Color = Color::Rgb(26, 39, 53);
const MUTED_TEXT: Color = Color::Rgb(146, 160, 176);
const CANCEL_BG: Color = Color::Rgb(96, 104, 122);
const SAVE_BG: Color = Color::Rgb(38, 132, 78);
const DRAG_TARGET_COLOR: Color = Color::Yellow;
const MAX_ICON_PIXELS: u32 = 4096;
const DEFAULT_LIST_ICON: &str = "tag";
const ARCHIVED_LIST_ICON: &str = "archive";
const KRAMLI_DEVICE_LABEL_ENV: &str = "KRAMLI_DEVICE_LABEL";
const KRAMLI_LIST_ID_ENV: &str = "KRAMLI_LIST_ID";
const KRAMLI_AUTO_HANDOFF_ENV: &str = "KRAMLI_AUTO_HANDOFF";
const KRAMLI_TUI_IMAGE_PROTOCOL_ENV: &str = "KRAMLI_TUI_IMAGE_PROTOCOL";
const KRAMLI_TUI_IMAGES_ENV: &str = "KRAMLI_TUI_IMAGES";
const TERM_ENV: &str = "TERM";
const TERM_PROGRAM_ENV: &str = "TERM_PROGRAM";
const LC_TERMINAL_ENV: &str = "LC_TERMINAL";
const KITTY_WINDOW_ID_ENV: &str = "KITTY_WINDOW_ID";
const ITERM_SESSION_ID_ENV: &str = "ITERM_SESSION_ID";
const WT_SESSION_ENV: &str = "WT_SESSION";
const KRAMLI_ICON_STYLE_ENV: &str = "KRAMLI_ICON_STYLE";
const KRAMLI_TUI_THEME_ENV: &str = "KRAMLI_TUI_THEME";
const COLORFGBG_ENV: &str = "COLORFGBG";
const KRAMLI_TUI_ICON_COLOR_ENV: &str = "KRAMLI_TUI_ICON_COLOR";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ViewMode {
    List,
    Kanban,
    Calendar,
    Lists,
}

impl ViewMode {
    fn next(self) -> Self {
        match self {
            Self::List | Self::Lists => Self::Kanban,
            Self::Kanban => Self::Calendar,
            Self::Calendar => Self::List,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::List => Self::Calendar,
            Self::Kanban => Self::List,
            Self::Calendar => Self::Kanban,
            Self::Lists => Self::Calendar,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FocusPane {
    Lists,
    Items,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NavigationAction {
    NextMode,
    PreviousMode,
    SwitchMode(ViewMode),
    MoveMonth(i32),
    MoveHorizontal { delta: i64, fallback: FocusPane },
    MoveSelection(isize),
    Enter,
    Escape,
    Help,
    EdgeItem(bool),
    Ignore,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MouseButtons {
    left_down: bool,
    left_drag: bool,
    left_up: bool,
}

impl MouseButtons {
    fn from_kind(kind: MouseEventKind) -> Option<Self> {
        match kind {
            MouseEventKind::Down(MouseButton::Left) => Some(Self {
                left_down: true,
                left_drag: false,
                left_up: false,
            }),
            MouseEventKind::Drag(MouseButton::Left) => Some(Self {
                left_down: false,
                left_drag: true,
                left_up: false,
            }),
            MouseEventKind::Up(MouseButton::Left) => Some(Self {
                left_down: false,
                left_drag: false,
                left_up: true,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FooterAction {
    Add,
    Refresh,
    Filter,
    Edit,
    ToggleDone,
    Delete,
    OpenImage,
    Attach,
    Comment,
    Undo,
    Members,
    Invite,
    ListSettings,
    Help,
    Quit,
}

impl FooterAction {
    fn chip_shortcut(self) -> &'static str {
        match self {
            Self::Help => "?",
            Self::Add => "A",
            Self::Edit => "E",
            Self::ToggleDone => "SPC",
            Self::Delete => "D",
            Self::Filter => "/",
            Self::Refresh => "R",
            Self::Comment => "C",
            Self::OpenImage => "O",
            Self::Attach => "P",
            Self::Members => "M",
            Self::Invite => "I",
            Self::Undo => "U",
            Self::ListSettings => "S",
            Self::Quit => "Q",
        }
    }

    fn chip_label(self) -> String {
        match self {
            Self::Help => tr("tui-footer-help"),
            Self::Add => tr("tui-footer-add"),
            Self::Edit => tr("tui-footer-edit"),
            Self::ToggleDone => tr("tui-footer-done"),
            Self::Delete => tr("tui-footer-delete"),
            Self::Filter => tr("tui-footer-search"),
            Self::Refresh => tr("tui-footer-refresh"),
            Self::Comment => tr("tui-footer-comment"),
            Self::OpenImage => tr("tui-footer-image"),
            Self::Attach => tr("tui-footer-attach"),
            Self::Members => tr("tui-footer-members"),
            Self::Invite => tr("tui-footer-invite"),
            Self::Undo => tr("tui-footer-undo"),
            Self::ListSettings => tr("tui-footer-list-settings"),
            Self::Quit => tr("tui-footer-quit"),
        }
    }

    fn key_env_name(self) -> &'static str {
        match self {
            Self::Add => "KRAMLI_TUI_KEY_ADD",
            Self::Refresh => "KRAMLI_TUI_KEY_REFRESH",
            Self::Filter => "KRAMLI_TUI_KEY_FILTER",
            Self::Edit => "KRAMLI_TUI_KEY_EDIT",
            Self::ToggleDone => "KRAMLI_TUI_KEY_DONE",
            Self::Delete => "KRAMLI_TUI_KEY_DELETE",
            Self::OpenImage => "KRAMLI_TUI_KEY_IMAGE",
            Self::Attach => "KRAMLI_TUI_KEY_ATTACH",
            Self::Comment => "KRAMLI_TUI_KEY_COMMENT",
            Self::Undo => "KRAMLI_TUI_KEY_UNDO",
            Self::Members => "KRAMLI_TUI_KEY_MEMBERS",
            Self::Invite => "KRAMLI_TUI_KEY_INVITE",
            Self::Help => "KRAMLI_TUI_KEY_HELP",
            Self::ListSettings => "KRAMLI_TUI_KEY_LIST_SETTINGS",
            Self::Quit => "KRAMLI_TUI_KEY_QUIT",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct KeyBinding {
    code: KeyCode,
    modifiers: KeyModifiers,
    label: String,
}

impl KeyBinding {
    fn new(code: KeyCode, modifiers: KeyModifiers, label: &str) -> Self {
        Self {
            code,
            modifiers,
            label: label.to_string(),
        }
    }

    fn matches(&self, key: KeyEvent) -> bool {
        let mut key_modifiers = key
            .modifiers
            .intersection(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
        let expected_modifiers = self
            .modifiers
            .intersection(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
        if !expected_modifiers.contains(KeyModifiers::SHIFT) {
            key_modifiers.remove(KeyModifiers::SHIFT);
        }
        if expected_modifiers != key_modifiers {
            return false;
        }
        key_codes_match(&self.code, &key.code)
    }
}

#[derive(Clone, Debug)]
struct KeyBindings {
    bindings: Vec<(FooterAction, KeyBinding)>,
}

impl KeyBindings {
    fn from_env() -> Self {
        Self::from_sources(|action| std::env::var(action.key_env_name()).ok())
    }

    fn from_sources(mut source: impl FnMut(FooterAction) -> Option<String>) -> Self {
        let mut bindings = default_key_bindings();
        for (action, binding) in &mut bindings {
            let Some(raw) = source(*action) else {
                continue;
            };
            if let Some(parsed) = parse_key_binding(&raw) {
                *binding = parsed;
            }
        }
        Self { bindings }
    }

    fn action_for_key(&self, key: KeyEvent) -> Option<FooterAction> {
        self.bindings
            .iter()
            .find_map(|(action, binding)| binding.matches(key).then_some(*action))
    }

    fn label_for(&self, action: FooterAction) -> &str {
        self.bindings
            .iter()
            .find_map(|(candidate, binding)| {
                (*candidate == action).then_some(binding.label.as_str())
            })
            .unwrap_or_else(|| action.chip_shortcut())
    }
}

fn default_key_bindings() -> Vec<(FooterAction, KeyBinding)> {
    vec![
        (
            FooterAction::Help,
            KeyBinding::new(KeyCode::Char('?'), KeyModifiers::empty(), "?"),
        ),
        (
            FooterAction::Add,
            KeyBinding::new(KeyCode::Char('a'), KeyModifiers::empty(), "A"),
        ),
        (
            FooterAction::Edit,
            KeyBinding::new(KeyCode::Char('e'), KeyModifiers::empty(), "E"),
        ),
        (
            FooterAction::ToggleDone,
            KeyBinding::new(KeyCode::Char(' '), KeyModifiers::empty(), "SPC"),
        ),
        (
            FooterAction::Delete,
            KeyBinding::new(KeyCode::Char('d'), KeyModifiers::empty(), "D"),
        ),
        (
            FooterAction::Filter,
            KeyBinding::new(KeyCode::Char('/'), KeyModifiers::empty(), "/"),
        ),
        (
            FooterAction::Refresh,
            KeyBinding::new(KeyCode::Char('r'), KeyModifiers::empty(), "R"),
        ),
        (
            FooterAction::Comment,
            KeyBinding::new(KeyCode::Char('c'), KeyModifiers::empty(), "C"),
        ),
        (
            FooterAction::OpenImage,
            KeyBinding::new(KeyCode::Char('o'), KeyModifiers::empty(), "O"),
        ),
        (
            FooterAction::Attach,
            KeyBinding::new(KeyCode::Char('p'), KeyModifiers::empty(), "P"),
        ),
        (
            FooterAction::Members,
            KeyBinding::new(KeyCode::Char('m'), KeyModifiers::empty(), "M"),
        ),
        (
            FooterAction::Invite,
            KeyBinding::new(KeyCode::Char('i'), KeyModifiers::empty(), "I"),
        ),
        (
            FooterAction::Undo,
            KeyBinding::new(KeyCode::Char('u'), KeyModifiers::empty(), "U"),
        ),
        (
            FooterAction::ListSettings,
            KeyBinding::new(KeyCode::Char('s'), KeyModifiers::empty(), "S"),
        ),
        (
            FooterAction::Quit,
            KeyBinding::new(KeyCode::Char('q'), KeyModifiers::empty(), "Q"),
        ),
    ]
}

fn parse_key_binding(raw: &str) -> Option<KeyBinding> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (mut modifiers, key) = parse_key_binding_parts(trimmed)?;
    let (mut code, mut label) = key_code_label(&key)?;

    if code == KeyCode::Tab && modifiers.contains(KeyModifiers::SHIFT) {
        code = KeyCode::BackTab;
        modifiers.remove(KeyModifiers::SHIFT);
        label = "S+Tab".to_string();
    }

    let prefix = key_binding_modifier_label(modifiers);
    Some(KeyBinding::new(
        code,
        modifiers,
        &format!("{prefix}{label}"),
    ))
}

fn parse_key_binding_parts(trimmed: &str) -> Option<(KeyModifiers, String)> {
    let normalized = trimmed.to_ascii_lowercase().replace('-', "+");
    let mut modifiers = KeyModifiers::empty();
    let mut key_part: Option<&str> = None;
    for part in normalized
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        match part {
            "ctrl" | "control" | "strg" | "steuerung" => modifiers |= KeyModifiers::CONTROL,
            "alt" | "option" | "meta" | "opt" => modifiers |= KeyModifiers::ALT,
            "shift" | "umschalt" => modifiers |= KeyModifiers::SHIFT,
            "cmd" | "command" | "super" | "win" => modifiers |= KeyModifiers::CONTROL,
            key => key_part = Some(key),
        }
    }

    Some((modifiers, key_part?.to_string()))
}

fn key_code_label(key: &str) -> Option<(KeyCode, String)> {
    key_alias_code_label(key)
        .or_else(|| function_key_code_label(key))
        .or_else(|| single_char_key_code_label(key))
}

fn key_alias_code_label(key: &str) -> Option<(KeyCode, String)> {
    let aliases = [
        ("space", KeyCode::Char(' '), "SPC"),
        ("spc", KeyCode::Char(' '), "SPC"),
        ("esc", KeyCode::Esc, "Esc"),
        ("escape", KeyCode::Esc, "Esc"),
        ("enter", KeyCode::Enter, "Enter"),
        ("return", KeyCode::Enter, "Enter"),
        ("tab", KeyCode::Tab, "Tab"),
        ("backtab", KeyCode::BackTab, "S-Tab"),
        ("shift+tab", KeyCode::BackTab, "S-Tab"),
        ("up", KeyCode::Up, "↑"),
        ("down", KeyCode::Down, "↓"),
        ("left", KeyCode::Left, "←"),
        ("right", KeyCode::Right, "→"),
        ("home", KeyCode::Home, "Home"),
        ("end", KeyCode::End, "End"),
        ("pageup", KeyCode::PageUp, "PgUp"),
        ("pagedown", KeyCode::PageDown, "PgDn"),
        ("delete", KeyCode::Delete, "Del"),
        ("backspace", KeyCode::Backspace, "Bksp"),
        ("insert", KeyCode::Insert, "Ins"),
    ];

    aliases
        .iter()
        .find(|(name, _, _)| *name == key)
        .map(|(_, code, label)| (*code, (*label).to_string()))
}

fn function_key_code_label(key: &str) -> Option<(KeyCode, String)> {
    let number = key.strip_prefix('f')?.parse::<u8>().ok()?;
    (1..=12)
        .contains(&number)
        .then(|| (KeyCode::F(number), format!("F{number}")))
}

fn single_char_key_code_label(key: &str) -> Option<(KeyCode, String)> {
    let mut chars = key.chars();
    let ch = chars.next()?;
    chars
        .next()
        .is_none()
        .then(|| (KeyCode::Char(ch), ch.to_ascii_uppercase().to_string()))
}

fn key_binding_modifier_label(modifiers: KeyModifiers) -> String {
    let mut label = String::default();
    if modifiers.contains(KeyModifiers::CONTROL) {
        label.push_str(platform_control_label());
    }
    if modifiers.contains(KeyModifiers::ALT) {
        label.push_str(platform_alt_label());
    }
    if modifiers.contains(KeyModifiers::SHIFT) {
        label.push_str("S+");
    }
    label
}

fn platform_control_label() -> &'static str {
    if cfg!(target_os = "macos") {
        if std::env::var_os("KRAMLI_TUI_KEY_STYLE")
            .as_deref()
            .is_some_and(|v| v == "text")
        {
            "Ctrl+"
        } else {
            "⌃"
        }
    } else {
        platform_control_text_label()
    }
}

fn platform_control_text_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Ctrl+"
    } else if is_german_locale() {
        "Strg+"
    } else {
        "Ctrl+"
    }
}

fn platform_alt_label() -> &'static str {
    if cfg!(target_os = "macos") {
        if std::env::var_os("KRAMLI_TUI_KEY_STYLE")
            .as_deref()
            .is_some_and(|v| v == "text")
        {
            "Opt+"
        } else {
            "⌥"
        }
    } else {
        "Alt+"
    }
}

fn is_german_locale() -> bool {
    for key in ["KRAMLI_LANG", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            let lower = value.to_ascii_lowercase();
            return lower.starts_with("de");
        }
    }
    false
}

fn key_codes_match(expected: &KeyCode, actual: &KeyCode) -> bool {
    match (expected, actual) {
        (KeyCode::Char(expected), KeyCode::Char(actual)) => expected.eq_ignore_ascii_case(actual),
        _ => expected == actual,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EditorField {
    Text,
    RepeatType,
    RepeatDays,
    RepeatIntervalValue,
    RepeatIntervalUnit,
    RepeatCron,
    RepeatStartDate,
    RepeatEndDate,
    DueDate,
    DueTime,
    PlannedDate,
    PlannedTime,
    Reminder,
    ReminderTime,
    ReminderOffsets,
    ReminderDaysBefore,
    TravelTimeMinutes,
    Priority,
    Tags,
    Progress,
    Parent,
    Assignees,
    Color,
    Habit,
    HealthMetric,
    HealthThreshold,
    HealthWorkoutType,
    Notes,
}

impl EditorField {
    fn label(self) -> String {
        tr(self.translation_key())
    }

    fn translation_key(self) -> &'static str {
        match workspace::editor_group(self) {
            EditorSection::Content => self.content_translation_key(),
            EditorSection::Schedule => self.schedule_translation_key(),
            EditorSection::Organization => self.organization_translation_key(),
            EditorSection::Health => self.health_translation_key(),
        }
    }

    fn content_translation_key(self) -> &'static str {
        match self {
            Self::Text => "label-text",
            Self::Tags => "label-tags",
            Self::Notes => "label-notes",
            _ => unreachable!("content field has a content label"),
        }
    }

    fn schedule_translation_key(self) -> &'static str {
        match self {
            Self::RepeatType => "label-repeat",
            Self::RepeatDays => "tui-repeat-days",
            Self::RepeatIntervalValue => "tui-repeat-interval-value",
            Self::RepeatIntervalUnit => "tui-repeat-interval-unit",
            Self::RepeatCron => "tui-repeat-cron",
            Self::RepeatStartDate => "tui-repeat-start-date",
            Self::RepeatEndDate => "tui-repeat-end-date",
            Self::DueDate => "label-due",
            Self::DueTime => "label-due-time",
            Self::PlannedDate => "label-planned",
            Self::PlannedTime => "label-planned-time",
            Self::Reminder => "label-reminder",
            Self::ReminderTime => "label-reminder-time",
            Self::ReminderOffsets => "label-reminder-offsets",
            Self::ReminderDaysBefore => "tui-label-reminder-days-before",
            Self::TravelTimeMinutes => "label-travel-time",
            _ => unreachable!("schedule field has a schedule label"),
        }
    }

    fn organization_translation_key(self) -> &'static str {
        match self {
            Self::Priority => "tui-label-priority",
            Self::Progress => "label-state",
            Self::Parent => "tui-label-parent",
            Self::Assignees => "label-assigned",
            Self::Color => "label-color",
            _ => unreachable!("organization field has an organization label"),
        }
    }

    fn health_translation_key(self) -> &'static str {
        match self {
            Self::Habit => "label-habit",
            Self::HealthMetric => "label-health-metric",
            Self::HealthThreshold => "label-health-threshold",
            Self::HealthWorkoutType => "label-health-workout-type",
            _ => unreachable!("health field has a health label"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EditorMode {
    Create,
    Edit,
    Note,
    Comment,
    Filter,
    Attachment,
    QuickAdd,
    Palette,
    FolderName,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum EditorSection {
    Content,
    Schedule,
    Organization,
    Health,
}

impl EditorSection {
    const ALL: [Self; 4] = [
        Self::Content,
        Self::Schedule,
        Self::Organization,
        Self::Health,
    ];

    fn title(self) -> String {
        match self {
            Self::Content => tr("tui-group-content"),
            Self::Schedule => tr("tui-group-schedule"),
            Self::Organization => tr("tui-group-organization"),
            Self::Health => tr("tui-group-health"),
        }
    }
}

#[derive(Clone, Debug)]
struct KanbanColumn {
    name: String,
    is_done: bool,
}

#[derive(Clone, Debug)]
struct EditorState {
    mode: EditorMode,
    item_id: Option<i64>,
    text: String,
    repeat_type: String,
    repeat_days: String,
    repeat_interval_value: String,
    repeat_interval_unit: String,
    repeat_cron: String,
    repeat_start_date: String,
    repeat_end_date: String,
    due_date: String,
    due_time: String,
    planned_date: String,
    planned_time: String,
    reminder: String,
    reminder_time: String,
    reminder_offsets: String,
    reminder_days_before: String,
    travel_time_minutes: String,
    priority: String,
    tags: String,
    progress: String,
    parent: String,
    assignees: String,
    color: String,
    habit: String,
    health_metric: String,
    health_threshold: String,
    health_workout_type: String,
    notes: String,
    active_field: EditorField,
    cursor: usize,
    scroll: usize,
    expanded_sections: HashSet<EditorSection>,
    original: Option<Box<EditorState>>,
    palette: Option<interaction::CommandPalette>,
}

impl EditorState {
    fn blank(mode: EditorMode, item_id: Option<i64>) -> Self {
        Self {
            mode,
            item_id,
            text: String::default(),
            repeat_type: String::default(),
            repeat_days: String::default(),
            repeat_interval_value: String::default(),
            repeat_interval_unit: String::default(),
            repeat_cron: String::default(),
            repeat_start_date: String::default(),
            repeat_end_date: String::default(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            reminder_days_before: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            parent: String::default(),
            assignees: String::default(),
            color: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            cursor: 0,
            scroll: 0,
            expanded_sections: HashSet::new(),
            original: None,
            palette: None,
        }
    }

    fn finish(mut self) -> Self {
        self.cursor = active_editor_value(&self).len();
        if matches!(self.mode, EditorMode::Create | EditorMode::Edit) {
            let mut original = self.clone();
            original.original = None;
            self.original = Some(Box::new(original));
        }
        self
    }

    fn active_field_is_bool(&self) -> bool {
        matches!(
            self.active_field,
            EditorField::Reminder | EditorField::Habit
        )
    }

    fn active_field_is_choice(&self) -> bool {
        self.active_field_is_bool()
            || matches!(
                self.active_field,
                EditorField::Progress | EditorField::RepeatType | EditorField::RepeatIntervalUnit
            )
    }

    fn finish_sections(&mut self) {
        for section in EditorSection::ALL {
            if section != EditorSection::Content && workspace::section_has_content(self, section) {
                self.expanded_sections.insert(section);
            }
        }
    }

    fn active_field_allows_newline(&self) -> bool {
        self.active_field == EditorField::Notes
    }

    fn is_dirty(&self) -> bool {
        if matches!(self.mode, EditorMode::Filter | EditorMode::Palette) {
            return false;
        }
        self.original.as_ref().is_none_or(|original| {
            workspace::editor_values(self) != workspace::editor_values(original)
        })
    }
}

struct DetailImageState {
    source: String,
    protocol: StatefulProtocol,
}

#[derive(Clone, Debug)]
struct PendingInviteAcceptance {
    token: String,
    list_id: Option<i64>,
    list_name: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PreviewRequestIdentity {
    generation: u64,
    fingerprint: u64,
}

enum LoadMessage {
    Profile {
        generation: u64,
        result: Result<Profile, String>,
    },
    Lists {
        generation: u64,
        result: Result<Vec<ShoppingList>, String>,
    },
    Items {
        generation: u64,
        list_id: i64,
        result: Result<Vec<ListItem>, String>,
    },
    Comments {
        item_id: i64,
        result: Result<Vec<ItemComment>, String>,
    },
    NoteDetail {
        list_id: i64,
        result: Result<Value, String>,
    },
    LinkPreviews {
        owner: String,
        identity: PreviewRequestIdentity,
        previews: Vec<LinkPreview>,
    },
    AcceptInvite {
        list_id: Option<i64>,
        result: Result<Value, String>,
    },
    DetailImage {
        source: String,
        result: Result<Vec<u8>, String>,
    },
    ProfileImage {
        source: String,
        result: Result<Vec<u8>, String>,
    },
    ListIcon {
        icon: String,
        result: Result<DynamicImage, String>,
    },
    OpenImage {
        source: String,
        result: Result<String, String>,
    },
    AcceptTerms {
        result: Result<Value, String>,
    },
    AutoHandoffDue {
        list_id: i64,
        list_name: String,
    },
    AutoHandoffSent,
    Operation {
        operation_id: u64,
        result: Box<operations::OperationResult>,
    },
    #[cfg_attr(test, allow(dead_code))]
    Live {
        event: crate::live_sync::LiveEvent,
    },
    CacheSaved {
        error: Option<String>,
    },
}

struct App {
    api: ApiClient,
    tx: UnboundedSender<LoadMessage>,
    rx: UnboundedReceiver<LoadMessage>,
    picker: Picker,
    lists: Vec<ShoppingList>,
    items: Vec<ListItem>,
    items_cache: HashMap<i64, Vec<ListItem>>,
    comments_cache: HashMap<i64, Vec<ItemComment>>,
    note_detail_cache: HashMap<i64, Value>,
    link_previews: HashMap<String, Vec<LinkPreview>>,
    link_preview_fingerprints: HashMap<String, u64>,
    pending_link_previews: HashMap<String, PreviewRequestIdentity>,
    preview_generation: u64,
    selected_link_preview: usize,
    detail_scroll: u16,
    invite_confirmation: Option<PendingInviteAcceptance>,
    accepting_invite: bool,
    pending_open_list_id: Option<i64>,
    pending_open_item_id: Option<i64>,
    selected_list: usize,
    selected_item: usize,
    list_scroll: usize,
    item_scroll: usize,
    item_filter: String,
    mode: ViewMode,
    content_mode: ViewMode,
    last_terminal_width: u16,
    focus: FocusPane,
    status: Option<String>,
    status_is_error: bool,
    confirmation: Option<interaction::ConfirmationKind>,
    help_scroll: u16,
    saving_editor: bool,
    pending_operations: HashMap<u64, operations::PendingOperation>,
    next_operation_id: u64,
    items_generations: HashMap<i64, u64>,
    lists_generation: u64,
    profile_generation: u64,
    editor_status: Option<String>,
    inline_images_enabled: bool,
    loading_lists: bool,
    loading_items_for: Option<i64>,
    pending_detail_image: Option<String>,
    pending_profile_image: Option<String>,
    pending_open_image: Option<String>,
    pending_list_icons: HashSet<String>,
    failed_list_icons: HashSet<String>,
    last_item_click: Option<(ViewMode, usize, Instant)>,
    kanban_drag_item: Option<usize>,
    kanban_drag_source_column: Option<usize>,
    kanban_drag_target_column: Option<usize>,
    kanban_drag_started: bool,
    calendar_drag_item: Option<usize>,
    calendar_drag_source_date: Option<SimpleDate>,
    calendar_drag_target_date: Option<SimpleDate>,
    calendar_drag_started: bool,
    calendar_selected_date: Option<SimpleDate>,
    calendar_visible_month: Option<SimpleDate>,
    beta_consent_pending: bool,
    legal_consent_pending: bool,
    legal_accepting: bool,
    legal_pending_docs: Vec<String>,
    initial_load_started: bool,
    should_quit: bool,
    show_help: bool,
    editor: Option<EditorState>,
    note_editor: Option<NoteEditorState>,
    mermaid_renderer: MermaidRenderer,
    folders: Vec<crate::models::Folder>,
    folders_loaded: bool,
    list_settings: Option<list_settings::ListSettingsState>,
    live_sync: Option<crate::live_sync::LiveSyncClient>,
    live_subscription: Option<i64>,
    live_refresh_after: Option<Instant>,
    cache_save_pending: bool,
    cache_dirty: bool,
    status_set_at: Instant,
    last_cache_save: Option<Instant>,
    detail_image: Option<DetailImageState>,
    detail_image_note: Option<String>,
    profile_name: Option<String>,
    profile_photo_url: Option<String>,
    profile_image: Option<DetailImageState>,
    list_icon_images: HashMap<String, Protocol>,
    key_bindings: KeyBindings,
    pending_auto_handoff_list_id: Option<i64>,
    #[cfg(test)]
    block_task_mutations: bool,
    #[cfg(test)]
    simulate_missing_deleted_item: bool,
    #[cfg(test)]
    force_list_icon_protocol_failure: bool,
    #[cfg(test)]
    force_empty_kanban_columns: bool,
}

#[derive(Clone, Copy, Debug)]
struct UiLayout {
    lists: Rect,
    content: Rect,
    footer: Rect,
    #[cfg(test)]
    tab_chunks: [Rect; 3],
}

#[derive(Clone, Copy, Debug)]
struct EditorLayout {
    outer: Rect,
    progress: Rect,
    field: Rect,
    hint: Rect,
    prev: Rect,
    next: Rect,
    save: Rect,
    cancel: Rect,
}

#[derive(Clone, Copy, Debug)]
struct BetaConsentLayout {
    outer: Rect,
    body: Rect,
    hint: Rect,
    accept: Rect,
    decline: Rect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct SimpleDate {
    year: i32,
    month: u32,
    day: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CalendarDateHit {
    rect: Rect,
    date: SimpleDate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CalendarItemHit {
    rect: Rect,
    item_index: usize,
}

#[derive(Debug)]
struct CalendarLayout {
    title: String,
    month_title: String,
    agenda_title: String,
    month_area: Rect,
    agenda_area: Rect,
    month_lines: Vec<Line<'static>>,
    agenda_lines: Vec<Line<'static>>,
    date_hits: Vec<CalendarDateHit>,
    item_hits: Vec<CalendarItemHit>,
}

#[derive(Debug)]
struct ListPanelRow {
    list_index: Option<usize>,
    depth: usize,
    label: String,
}

#[derive(Clone, Copy, Debug, Default)]
struct WorkspaceHeaderLayout {
    brand: Rect,
    list: Rect,
    kanban: Rect,
    calendar: Rect,
    status: Rect,
}

const ITEM_EDITOR_FIELDS: [EditorField; 28] = [
    EditorField::Text,
    EditorField::DueDate,
    EditorField::DueTime,
    EditorField::PlannedDate,
    EditorField::PlannedTime,
    EditorField::Reminder,
    EditorField::ReminderTime,
    EditorField::ReminderOffsets,
    EditorField::ReminderDaysBefore,
    EditorField::TravelTimeMinutes,
    EditorField::RepeatType,
    EditorField::RepeatDays,
    EditorField::RepeatIntervalValue,
    EditorField::RepeatIntervalUnit,
    EditorField::RepeatCron,
    EditorField::RepeatStartDate,
    EditorField::RepeatEndDate,
    EditorField::Priority,
    EditorField::Tags,
    EditorField::Progress,
    EditorField::Parent,
    EditorField::Assignees,
    EditorField::Color,
    EditorField::Habit,
    EditorField::HealthMetric,
    EditorField::HealthThreshold,
    EditorField::HealthWorkoutType,
    EditorField::Notes,
];
const SIMPLE_EDITOR_FIELDS: [EditorField; 1] = [EditorField::Text];

/// Run the full-screen terminal UI.
pub(crate) async fn run_tui() -> Result<(), String> {
    let cfg = Config::load();
    let api = ApiClient::new(&cfg)?;
    run_tui_with_terminal_factory(api, init_terminal, restore_terminal, |_| {}).await
}

async fn run_tui_with_terminal_factory<B, Init, Restore, Prepare>(
    api: ApiClient,
    init_terminal_fn: Init,
    restore_terminal_fn: Restore,
    prepare_app: Prepare,
) -> Result<(), String>
where
    B: Backend,
    Init: FnOnce() -> Result<Terminal<B>, String>,
    Restore: FnOnce(&mut Terminal<B>) -> Result<(), String>,
    Prepare: FnOnce(&mut App),
{
    let mut terminal = init_terminal_fn()?;
    let mut terminal_guard = TerminalCleanupGuard::new();
    let outcome =
        run_tui_session_internal(&mut terminal, api, restore_terminal_fn, prepare_app).await;
    if outcome.restore_succeeded {
        terminal_guard.dismiss();
    }
    outcome.result
}

struct TuiSessionOutcome {
    result: Result<(), String>,
    restore_succeeded: bool,
}

async fn run_tui_session_internal<B, Restore, Prepare>(
    terminal: &mut Terminal<B>,
    api: ApiClient,
    restore_terminal_fn: Restore,
    prepare_app: Prepare,
) -> TuiSessionOutcome
where
    B: Backend,
    Restore: FnOnce(&mut Terminal<B>) -> Result<(), String>,
    Prepare: FnOnce(&mut App),
{
    let transaction = crate::telemetry::TraceTransaction::start("tui.session", "ui");
    transaction.set_tag("mode", "interactive");
    let mut app = App::new(api);
    prepare_app(&mut app);
    let init_draw = terminal
        .draw(|frame| draw_ui(frame, &mut app))
        .map_err(|e| e.to_string());

    let session_result = match init_draw {
        Ok(_) => {
            let image_pref = image_protocol_preference();
            if image_pref.shows_inline_images() {
                app.status = Some(format!("{}...", tr("label-image")));
                if let Err(error) = terminal.draw(|frame| draw_ui(frame, &mut app)) {
                    Err(error.to_string())
                } else {
                    let (picker, inline_images_enabled) = build_image_picker(image_pref);
                    app.set_picker(picker);
                    app.set_inline_images_enabled(inline_images_enabled);
                    if !app.initial_load_started {
                        app.initial_load_started = true;
                        app.start_initial_load();
                    }
                    app.status = Some(tr("cli-interactive-beta-notice"));
                    run_event_loop(terminal, &mut app).await
                }
            } else {
                let (picker, inline_images_enabled) = build_image_picker(image_pref);
                app.set_picker(picker);
                app.set_inline_images_enabled(inline_images_enabled);
                if !app.initial_load_started {
                    app.initial_load_started = true;
                    app.start_initial_load();
                }
                app.status = Some(tr("cli-interactive-beta-notice"));
                run_event_loop(terminal, &mut app).await
            }
        }
        Err(error) => Err(error),
    };

    let restore_result = restore_terminal_fn(terminal);
    let restore_succeeded = restore_result.is_ok();
    let ok = session_result.is_ok() && restore_succeeded;
    transaction.set_tag("outcome", if ok { "ok" } else { "error" });
    transaction.finish(ok);

    let result = match restore_result {
        Ok(()) => session_result,
        Err(error) => Err(error),
    };

    TuiSessionOutcome {
        result,
        restore_succeeded,
    }
}

#[cfg(test)]
async fn run_tui_session<B, Restore, Prepare>(
    terminal: &mut Terminal<B>,
    api: ApiClient,
    restore_terminal_fn: Restore,
    prepare_app: Prepare,
) -> Result<(), String>
where
    B: Backend,
    Restore: FnOnce(&mut Terminal<B>) -> Result<(), String>,
    Prepare: FnOnce(&mut App),
{
    run_tui_session_internal(terminal, api, restore_terminal_fn, prepare_app)
        .await
        .result
}

fn init_terminal() -> Result<Terminal<CrosstermBackend<io::Stdout>>, String> {
    init_terminal_with_hooks(
        enable_raw_mode,
        disable_raw_mode,
        enter_interactive_stdout,
        leave_interactive_stdout,
        |stdout| Terminal::new(CrosstermBackend::new(stdout)),
    )
}

fn enter_interactive_stdout(stdout: &mut io::Stdout) -> io::Result<()> {
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)
}

fn leave_interactive_stdout(stdout: &mut io::Stdout) -> io::Result<()> {
    execute!(
        stdout,
        LeaveAlternateScreen,
        DisableMouseCapture,
        crossterm::cursor::Show
    )
}

fn init_terminal_with_hooks<E, D, En, Le, N>(
    enable_raw_mode_fn: E,
    disable_raw_mode_fn: D,
    enter_interactive_fn: En,
    leave_interactive_fn: Le,
    new_terminal: N,
) -> Result<Terminal<CrosstermBackend<io::Stdout>>, String>
where
    E: FnOnce() -> io::Result<()>,
    D: FnOnce() -> io::Result<()>,
    En: FnOnce(&mut io::Stdout) -> io::Result<()>,
    Le: FnOnce(&mut io::Stdout) -> io::Result<()>,
    N: FnOnce(io::Stdout) -> Result<Terminal<CrosstermBackend<io::Stdout>>, io::Error>,
{
    enable_raw_mode_fn().map_err(|e| e.to_string())?;
    let mut stdout = io::stdout();
    if let Err(error) = enter_interactive_fn(&mut stdout) {
        let _ = disable_raw_mode_fn();
        return Err(error.to_string());
    }
    new_terminal(stdout).map_err(|error| {
        let _ = disable_raw_mode_fn();
        let mut stdout = io::stdout();
        let _ = leave_interactive_fn(&mut stdout);
        error.to_string()
    })
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<(), String> {
    restore_terminal_with_hooks(terminal, disable_raw_mode, |backend| {
        execute!(backend, LeaveAlternateScreen, DisableMouseCapture)
    })
}

fn restore_terminal_with_hooks<B, D, Leave>(
    terminal: &mut Terminal<B>,
    disable_raw_mode_fn: D,
    leave_screen_fn: Leave,
) -> Result<(), String>
where
    B: Backend,
    B::Error: std::fmt::Display,
    D: FnOnce() -> io::Result<()>,
    Leave: FnOnce(&mut B) -> io::Result<()>,
{
    let mut first_error = None;
    if let Err(error) = disable_raw_mode_fn() {
        first_error.get_or_insert_with(|| error.to_string());
    }
    if let Err(error) = leave_screen_fn(terminal.backend_mut()) {
        first_error.get_or_insert_with(|| error.to_string());
    }
    if let Err(error) = terminal.show_cursor() {
        first_error.get_or_insert_with(|| error.to_string());
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

struct TerminalCleanupGuard {
    active: bool,
}

impl TerminalCleanupGuard {
    fn new() -> Self {
        Self { active: true }
    }

    fn dismiss(&mut self) {
        self.active = false;
    }
}

impl Drop for TerminalCleanupGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(
            stdout,
            LeaveAlternateScreen,
            DisableMouseCapture,
            crossterm::cursor::Show
        );
    }
}

fn is_global_quit_key(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn navigation_action_for_key(code: KeyCode) -> NavigationAction {
    match code {
        KeyCode::Tab => NavigationAction::NextMode,
        KeyCode::BackTab => NavigationAction::PreviousMode,
        KeyCode::Char('1') => NavigationAction::SwitchMode(ViewMode::List),
        KeyCode::Char('2') => NavigationAction::SwitchMode(ViewMode::Kanban),
        KeyCode::Char('l') | KeyCode::Char('L') => NavigationAction::SwitchMode(ViewMode::Lists),
        KeyCode::Char('3') => NavigationAction::SwitchMode(ViewMode::Calendar),
        KeyCode::PageUp | KeyCode::Char('[') => NavigationAction::MoveMonth(-1),
        KeyCode::PageDown | KeyCode::Char(']') => NavigationAction::MoveMonth(1),
        KeyCode::Left => NavigationAction::MoveHorizontal {
            delta: -1,
            fallback: FocusPane::Lists,
        },
        KeyCode::Right => NavigationAction::MoveHorizontal {
            delta: 1,
            fallback: FocusPane::Items,
        },
        KeyCode::Up => NavigationAction::MoveSelection(-1),
        KeyCode::Down => NavigationAction::MoveSelection(1),
        KeyCode::Enter => NavigationAction::Enter,
        KeyCode::Esc => NavigationAction::Escape,
        KeyCode::Char('?') | KeyCode::F(1) => NavigationAction::Help,
        KeyCode::Home => NavigationAction::EdgeItem(true),
        KeyCode::End => NavigationAction::EdgeItem(false),
        _ => NavigationAction::Ignore,
    }
}

async fn handle_runtime_event<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    event: Event,
) -> Result<bool, String> {
    match event {
        Event::Key(key) => handle_runtime_key_event(app, key).await,
        Event::Mouse(mouse) => handle_runtime_mouse_event(terminal, app, mouse).await,
        Event::Resize(_, _) => Ok(true),
        Event::Paste(value) => handle_runtime_paste(app, &value),
        Event::FocusGained | Event::FocusLost => Ok(false),
    }
}

async fn handle_runtime_key_event(app: &mut App, key: KeyEvent) -> Result<bool, String> {
    if key.kind != KeyEventKind::Press {
        return Ok(false);
    }
    if is_global_quit_key(key) && app.note_editor.is_none() {
        app.request_quit();
        return Ok(true);
    }
    let result = if app.handle_confirmation_key(key) {
        Ok(())
    } else if app.requires_beta_consent() {
        app.handle_beta_consent_key(key);
        Ok(())
    } else if app.requires_legal_consent() {
        app.handle_legal_consent_key(key);
        Ok(())
    } else if app.list_settings.is_some() {
        app.handle_list_settings_key(key);
        Ok(())
    } else if app.note_editor.is_some() {
        app.handle_note_editor_key(key);
        Ok(())
    } else if app.editor.is_some() {
        app.handle_grouped_editor_key(key).await
    } else {
        app.handle_key(key).await
    };
    if let Err(error) = result {
        app.status = Some(error);
    }
    Ok(true)
}

async fn handle_runtime_mouse_event<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    mouse: MouseEvent,
) -> Result<bool, String> {
    let size = terminal.size().map_err(|e| e.to_string())?;
    let area = Rect::new(0, 0, size.width, size.height);
    let result = if app.confirmation.is_some() {
        app.handle_editor_mouse(mouse, area).await
    } else if app.requires_beta_consent() {
        app.handle_beta_consent_mouse(mouse, area);
        Ok(())
    } else if app.requires_legal_consent() {
        app.handle_legal_consent_mouse(mouse, area);
        Ok(())
    } else if app.list_settings.is_some() {
        list_settings::handle_list_settings_mouse(app, mouse, area);
        Ok(())
    } else if app.note_editor.is_some() {
        app.handle_note_editor_mouse(mouse, area);
        Ok(())
    } else if app.editor.is_some() {
        app.handle_editor_mouse(mouse, area).await
    } else {
        app.handle_mouse(mouse, area).await
    };
    if let Err(error) = result {
        app.status = Some(error);
    }
    Ok(true)
}

fn handle_runtime_paste(app: &mut App, value: &str) -> Result<bool, String> {
    if app.confirmation.is_some() {
        return Ok(false);
    }
    if let Some(editor) = app.note_editor.as_mut() {
        editor.paste(value);
        return Ok(true);
    }
    let submits_quick_capture = app
        .editor
        .as_ref()
        .is_some_and(|editor| editor.mode == EditorMode::QuickAdd)
        && value.contains(['\r', '\n']);
    if let Some(editor) = app.editor.as_mut() {
        if editor.mode == EditorMode::Palette {
            if let Some(palette) = editor.palette.as_mut() {
                palette.input.insert(&value.replace(['\r', '\n'], " "));
                palette.selected = 0;
            }
        } else {
            interaction::paste_into_editor(editor, value);
        }
        if submits_quick_capture {
            if let Err(error) = app.start_save_editor() {
                app.status = Some(error);
            }
        }
        return Ok(true);
    }
    Ok(false)
}

async fn run_event_loop<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
) -> Result<(), String> {
    run_event_loop_with_io(
        terminal,
        app,
        |timeout| event::poll(timeout).map_err(|e| e.to_string()),
        || event::read().map_err(|e| e.to_string()),
    )
    .await
}

async fn run_event_loop_with_io<B, P, R>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    poll_event: P,
    read_event: R,
) -> Result<(), String>
where
    B: Backend,
    P: Fn(Duration) -> Result<bool, String>,
    R: Fn() -> Result<Event, String>,
{
    let mut dirty = true;
    loop {
        if app.drain_load_messages() {
            dirty = true;
        }
        if dirty || app.has_pending_images() {
            app.refresh_image_workers();
            terminal
                .draw(|frame| draw_ui(frame, app))
                .map_err(|e| e.to_string())?;
            dirty = false;
        }

        if app.should_quit {
            return Ok(());
        }

        app.flush_live_refreshes();
        if !poll_event(Duration::from_millis(80))? {
            continue;
        }

        loop {
            if handle_runtime_event(terminal, app, read_event()?).await? {
                dirty = true;
            }

            if !poll_event(Duration::from_millis(0))? {
                break;
            }
        }
    }
}

impl App {
    fn new(api: ApiClient) -> Self {
        let (tx, rx) = unbounded_channel();
        #[allow(unused_mut)]
        let mut app = Self {
            api,
            tx,
            rx,
            picker: Picker::halfblocks(),
            lists: Vec::new(),
            items: Vec::new(),
            items_cache: HashMap::new(),
            comments_cache: HashMap::new(),
            note_detail_cache: HashMap::new(),
            link_previews: HashMap::new(),
            link_preview_fingerprints: HashMap::new(),
            pending_link_previews: HashMap::new(),
            preview_generation: 0,
            selected_link_preview: 0,
            detail_scroll: 0,
            invite_confirmation: None,
            accepting_invite: false,
            pending_open_list_id: std::env::var(KRAMLI_LIST_ID_ENV)
                .ok()
                .and_then(|value| value.trim().parse::<i64>().ok()),
            pending_open_item_id: None,
            selected_list: 0,
            selected_item: 0,
            list_scroll: 0,
            item_scroll: 0,
            item_filter: String::default(),
            mode: ViewMode::List,
            content_mode: ViewMode::List,
            last_terminal_width: 120,
            focus: FocusPane::Lists,
            status: Some(tr("cli-interactive-beta-notice")),
            status_is_error: false,
            confirmation: None,
            help_scroll: 0,
            saving_editor: false,
            pending_operations: HashMap::new(),
            next_operation_id: 0,
            items_generations: HashMap::new(),
            lists_generation: 0,
            profile_generation: 0,
            editor_status: None,
            inline_images_enabled: false,
            loading_lists: false,
            loading_items_for: None,
            pending_detail_image: None,
            pending_profile_image: None,
            pending_open_image: None,
            pending_list_icons: HashSet::new(),
            failed_list_icons: HashSet::new(),
            last_item_click: None,
            kanban_drag_item: None,
            kanban_drag_source_column: None,
            kanban_drag_target_column: None,
            kanban_drag_started: false,
            calendar_drag_item: None,
            calendar_drag_source_date: None,
            calendar_drag_target_date: None,
            calendar_drag_started: false,
            calendar_selected_date: None,
            calendar_visible_month: None,
            beta_consent_pending: true,
            legal_consent_pending: false,
            legal_accepting: false,
            legal_pending_docs: Vec::new(),
            initial_load_started: false,
            should_quit: false,
            show_help: false,
            editor: None,
            note_editor: None,
            mermaid_renderer: MermaidRenderer::default(),
            folders: Vec::new(),
            folders_loaded: false,
            list_settings: None,
            live_sync: None,
            live_subscription: None,
            live_refresh_after: None,
            cache_save_pending: false,
            cache_dirty: false,
            status_set_at: Instant::now(),
            last_cache_save: None,
            detail_image: None,
            detail_image_note: None,
            profile_name: None,
            profile_photo_url: None,
            profile_image: None,
            list_icon_images: HashMap::new(),
            key_bindings: KeyBindings::from_env(),
            pending_auto_handoff_list_id: None,
            #[cfg(test)]
            block_task_mutations: false,
            #[cfg(test)]
            simulate_missing_deleted_item: false,
            #[cfg(test)]
            force_list_icon_protocol_failure: false,
            #[cfg(test)]
            force_empty_kanban_columns: false,
        };
        #[cfg(not(test))]
        app.restore_cache();
        #[cfg(not(test))]
        app.start_live_sync();
        app
    }

    fn refresh_image_workers(&mut self) {
        self.mermaid_renderer.refresh();
        if let Some(editor) = self.note_editor.as_mut() {
            editor.refresh_images();
        }
    }

    fn has_pending_images(&mut self) -> bool {
        let mermaid = self.mermaid_renderer.needs_redraw();
        let toolbar = self
            .note_editor
            .as_mut()
            .is_some_and(crate::note_editor::NoteEditorState::has_pending_images);
        mermaid || toolbar
    }

    fn set_picker(&mut self, picker: Picker) {
        self.picker = picker;
    }

    fn should_reject_list_icon_protocol(&self) -> bool {
        #[cfg(test)]
        {
            self.force_list_icon_protocol_failure
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    fn set_inline_images_enabled(&mut self, enabled: bool) {
        self.inline_images_enabled = enabled;
        if !enabled {
            self.detail_image = None;
            self.detail_image_note = None;
            self.pending_detail_image = None;
            self.profile_image = None;
            self.pending_profile_image = None;
            self.list_icon_images.clear();
            self.pending_list_icons.clear();
        }
    }

    fn start_initial_load(&mut self) {
        self.load_profile_background();
    }

    fn requires_beta_consent(&self) -> bool {
        self.beta_consent_pending
    }

    fn requires_legal_consent(&self) -> bool {
        self.legal_consent_pending
    }

    fn accept_beta_consent(&mut self) {
        if !self.beta_consent_pending {
            return;
        }

        self.beta_consent_pending = false;
        if self.legal_consent_pending {
            self.status = Some(tr_args(
                "tui-legal-consent-pending",
                &[("docs", self.legal_pending_docs.join(", "))],
            ));
        } else {
            self.status = Some(tr("label-lists"));
            self.reload_lists_background();
        }

        if !self.initial_load_started {
            self.initial_load_started = true;
            self.start_initial_load();
        }
    }

    fn decline_beta_consent(&mut self) {
        self.should_quit = true;
    }

    fn accept_legal_consent(&mut self) {
        if !self.legal_consent_pending || self.legal_accepting {
            return;
        }

        self.legal_accepting = true;
        self.status = Some(tr("tui-legal-consent-submitting"));
        let api = self.api.clone();
        self.spawn_load(async move {
            LoadMessage::AcceptTerms {
                result: api
                    .post::<Value, Value>("/accept-terms", &Value::Object(Map::new()))
                    .await,
            }
        });
    }

    fn decline_legal_consent(&mut self) {
        self.should_quit = true;
    }

    fn handle_beta_consent_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => self.accept_beta_consent(),
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.decline_beta_consent();
            }
            _ => {}
        }
    }

    fn handle_beta_consent_mouse(&mut self, mouse: MouseEvent, area: Rect) {
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return;
        }

        let layout = beta_consent_layout(area);
        if rect_contains(layout.accept, mouse.column, mouse.row) {
            self.accept_beta_consent();
        } else if rect_contains(layout.decline, mouse.column, mouse.row) {
            self.decline_beta_consent();
        }
    }

    fn handle_legal_consent_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => self.accept_legal_consent(),
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('n') | KeyCode::Char('N')
                if !self.legal_accepting =>
            {
                self.decline_legal_consent();
            }
            _ => {}
        }
    }

    fn handle_legal_consent_mouse(&mut self, mouse: MouseEvent, area: Rect) {
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return;
        }

        let layout = beta_consent_layout(area);
        if rect_contains(layout.accept, mouse.column, mouse.row) {
            self.accept_legal_consent();
        } else if rect_contains(layout.decline, mouse.column, mouse.row) && !self.legal_accepting {
            self.decline_legal_consent();
        }
    }

    fn spawn_load<F>(&self, task: F)
    where
        F: std::future::Future<Output = LoadMessage> + Send + 'static,
    {
        let tx = self.tx.clone();
        let hub = Hub::current();
        tokio::spawn(
            async move {
                let _ = tx.send(task.await);
            }
            .bind_hub(hub),
        );
    }

    fn load_profile_background(&mut self) {
        self.profile_generation = self.profile_generation.wrapping_add(1);
        let generation = self.profile_generation;
        let api = self.api.clone();
        self.spawn_load(async move {
            let span = crate::telemetry::TraceSpan::child("tui.load", "profile");
            span.set_tag("operation", "profile");
            let result = api.get::<Profile>("/profile").await;
            span.set_status(result.is_ok());
            span.finish();
            LoadMessage::Profile { generation, result }
        });
    }

    fn reload_lists_background(&mut self) {
        self.lists_generation = self.lists_generation.wrapping_add(1);
        let generation = self.lists_generation;
        self.loading_lists = true;
        self.status = Some(format!("{}...", tr("label-lists")));
        let api = self.api.clone();
        self.spawn_load(async move {
            let span = crate::telemetry::TraceSpan::child("tui.load", "lists");
            span.set_tag("operation", "lists");
            let result = api.lists_with_folder_names().await;
            if let Ok(lists) = &result {
                span.set_data_i64("result.count", lists.len() as i64);
            }
            span.set_status(result.is_ok());
            span.finish();
            LoadMessage::Lists { generation, result }
        });
    }

    fn drain_load_messages(&mut self) -> bool {
        let mut changed = false;
        while let Ok(message) = self.rx.try_recv() {
            changed = true;
            match message {
                LoadMessage::Profile { generation, result } => {
                    self.apply_profile_result(generation, result)
                }
                LoadMessage::Lists { generation, result } => {
                    self.apply_lists_result(generation, result)
                }
                LoadMessage::Items {
                    generation,
                    list_id,
                    result,
                } => self.apply_items_result(generation, list_id, result),
                LoadMessage::Comments { item_id, result } => {
                    self.apply_comments_result(item_id, result)
                }
                LoadMessage::NoteDetail { list_id, result } => {
                    self.apply_note_detail_result(list_id, result)
                }
                LoadMessage::LinkPreviews {
                    owner,
                    identity,
                    previews,
                } => {
                    if self.pending_link_previews.get(&owner) != Some(&identity) {
                        continue;
                    }
                    self.pending_link_previews.remove(&owner);
                    if previews.iter().all(|preview| preview.resolved) {
                        self.link_preview_fingerprints
                            .insert(owner.clone(), identity.fingerprint);
                        self.link_previews.insert(owner, previews);
                        self.selected_link_preview = 0;
                    }
                }
                LoadMessage::AcceptInvite { list_id, result } => {
                    self.apply_accept_invite_result(list_id, result)
                }
                LoadMessage::DetailImage { source, result } => {
                    self.apply_detail_image_result(source, result)
                }
                LoadMessage::ProfileImage { source, result } => {
                    self.apply_profile_image_result(source, result)
                }
                LoadMessage::ListIcon { icon, result } => self.apply_list_icon_result(icon, result),
                LoadMessage::OpenImage { source, result } => {
                    self.apply_open_image_result(source, result)
                }
                LoadMessage::AcceptTerms { result } => self.apply_accept_terms_result(result),
                LoadMessage::AutoHandoffDue { list_id, list_name } => {
                    if should_send_auto_handoff(
                        self.selected_list_id(),
                        self.pending_auto_handoff_list_id,
                        list_id,
                    ) {
                        self.send_auto_handoff_now_background(list_id, list_name);
                    }
                }
                LoadMessage::AutoHandoffSent => {}
                LoadMessage::Operation {
                    operation_id,
                    result,
                } => {
                    self.apply_operation_result(operation_id, *result);
                }
                LoadMessage::Live { event } => self.apply_live_event(event),
                LoadMessage::CacheSaved { error } => {
                    self.cache_save_pending = false;
                    let _ = error;
                }
            }
        }
        self.flush_live_refreshes();
        changed
    }

    #[cfg_attr(test, allow(dead_code))]
    fn start_live_sync(&mut self) {
        let (base_url, api_key) = self.api.live_connection_details();
        let Ok((client, events)) =
            crate::live_sync::LiveSyncClient::spawn(base_url, api_key, Vec::new())
        else {
            return;
        };
        self.live_sync = Some(client);
        let tx = self.tx.clone();
        self.spawn_load(async move {
            let mut events = events;
            while let Some(event) = events.recv().await {
                let _ = tx.send(LoadMessage::Live { event });
            }
            LoadMessage::AutoHandoffSent
        });
    }

    fn restore_cache(&mut self) {
        let cache = crate::tui_cache::TuiCache::load();
        if cache.lists.is_empty() && cache.all_list_items().is_empty() {
            return;
        }
        self.profile_name = cache.profile_name;
        self.items_cache = cache.items_by_list.into_iter().collect();
        self.lists = cache.lists;
        sort_lists_for_tui(&mut self.lists);
        if let Some(target_list_id) = self.pending_open_list_id {
            if let Some(index) = self.lists.iter().position(|list| list.id == target_list_id) {
                self.selected_list = index;
                self.pending_open_list_id = None;
            }
        }
        if let Some(mode) = self
            .selected_list()
            .map(|list| ViewMode::from_api(list.view_mode.as_deref()))
        {
            self.content_mode = mode;
            if self.mode != ViewMode::Lists {
                self.mode = mode;
            }
        }
        self.load_items_for_selected_list(false);
    }

    fn mark_cache_dirty(&mut self) {
        self.cache_dirty = true;
    }

    fn save_cache_background(&mut self) {
        if !self.cache_dirty {
            return;
        }
        if self.cache_save_pending
            || self
                .last_cache_save
                .is_some_and(|last| last.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        self.cache_dirty = false;
        self.cache_save_pending = true;
        self.last_cache_save = Some(Instant::now());
        let snapshot = crate::tui_cache::TuiCache::new(
            self.profile_name.clone(),
            self.lists.clone(),
            self.items_cache
                .iter()
                .map(|(id, items)| (*id, items.clone()))
                .collect(),
        );
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let error = snapshot.save().err();
            let _ = tx.send(LoadMessage::CacheSaved { error });
        });
    }

    fn apply_live_event(&mut self, event: crate::live_sync::LiveEvent) {
        use crate::live_sync::LiveEvent;
        match event {
            LiveEvent::Connected { list_ids } => {
                self.subscribe_to_selected_list();
                if !list_ids.is_empty() {
                    self.schedule_live_reconciliation();
                }
            }
            LiveEvent::Disconnected { .. } => {}
            LiveEvent::ItemsChanged {
                list_id: Some(list_id),
                item,
                item_id,
                item_ids,
                event_type,
                payload,
                ..
            } => {
                self.apply_live_items(list_id, item, item_id, item_ids, &event_type, &payload);
                self.schedule_live_reconciliation();
            }
            LiveEvent::ItemsChanged { .. } => self.schedule_live_reconciliation(),
            LiveEvent::ListsChanged {
                list,
                list_id,
                payload,
                event_type,
                ..
            } => self.apply_live_list(list_id, list, &event_type, &payload),
            LiveEvent::NoteChanged {
                list_id: Some(list_id),
                note_content,
                note_delta,
                note_version,
                payload,
                ..
            } => self.apply_live_note(list_id, note_content, note_delta, note_version, &payload),
            LiveEvent::Other { .. } | LiveEvent::NoteChanged { list_id: None, .. } => {}
        }
        self.subscribe_to_selected_list();
    }

    fn apply_live_list(
        &mut self,
        list_id: Option<i64>,
        list: Option<Value>,
        event_type: &str,
        payload: &Value,
    ) {
        if event_type == "list:deleted" {
            if let Some(list_id) = list_id {
                self.lists.retain(|list| list.id != list_id);
                self.items_cache.remove(&list_id);
            }
        } else if let Some(list_id) = list_id {
            self.merge_live_list(list_id, list, payload);
            sort_lists_for_tui(&mut self.lists);
        }
        self.schedule_live_reconciliation();
    }

    fn merge_live_list(&mut self, list_id: i64, list: Option<Value>, payload: &Value) {
        if let Some(existing) = self.lists.iter_mut().find(|list| list.id == list_id) {
            merge_list_json(existing, list.as_ref().unwrap_or(payload));
            self.content_mode = ViewMode::from_api(existing.view_mode.as_deref());
            if self.mode != ViewMode::Lists {
                self.mode = self.content_mode;
            }
        } else if let Some(updated) =
            list.and_then(|value| serde_json::from_value::<ShoppingList>(value).ok())
        {
            self.lists.push(updated);
        }
    }

    fn apply_live_note(
        &mut self,
        list_id: i64,
        note_content: Option<Value>,
        note_delta: Option<Value>,
        note_version: Option<i64>,
        payload: &Value,
    ) {
        let incoming = note_version.or_else(|| payload.get("note_version").and_then(Value::as_i64));
        let cached_version = self
            .note_detail_cache
            .get(&list_id)
            .and_then(|cached| cached.get("note_version"))
            .and_then(Value::as_i64);
        if incoming.is_some_and(|version| cached_version.is_some_and(|cached| version <= cached)) {
            self.schedule_live_reconciliation();
            self.subscribe_to_selected_list();
            return;
        }
        let complete_delta = note_delta.is_some();
        if complete_delta {
            self.update_live_note_cache(list_id, note_content, note_delta, incoming);
        } else {
            self.reload_note_detail_background(list_id);
            self.schedule_live_reconciliation();
            self.subscribe_to_selected_list();
            return;
        }
        if let Some(snapshot) = self.note_detail_cache.get(&list_id).cloned() {
            if self.apply_live_note_snapshot(list_id, incoming, snapshot) {
                return;
            }
        }
        self.schedule_live_reconciliation();
    }

    fn update_live_note_cache(
        &mut self,
        list_id: i64,
        note_content: Option<Value>,
        note_delta: Option<Value>,
        incoming: Option<i64>,
    ) {
        let Some(object) = self
            .note_detail_cache
            .get_mut(&list_id)
            .and_then(Value::as_object_mut)
        else {
            return;
        };
        if let Some(content) = note_content {
            object.insert("note_content".to_string(), content);
        }
        if let Some(delta) = note_delta {
            object.insert("note_delta".to_string(), delta);
        }
        if let Some(version) = incoming {
            object.insert("note_version".to_string(), Value::from(version));
        }
    }

    /// Returns whether reconciliation and subscription were already completed.
    fn apply_live_note_snapshot(
        &mut self,
        list_id: i64,
        incoming: Option<i64>,
        snapshot: Value,
    ) -> bool {
        let stale_or_saving = self.note_editor.as_ref().is_some_and(|editor| {
            editor.list_id == list_id
                && (editor.saving
                    || incoming.is_some_and(|version| version <= editor.document.base_version))
        });
        if stale_or_saving {
            // The in-flight request's base is authoritative. A 409 response or
            // the next save reconciles a newer snapshot without double-rebasing.
            self.schedule_live_reconciliation();
            self.subscribe_to_selected_list();
            return true;
        }
        let Some(editor) = self
            .note_editor
            .as_mut()
            .filter(|editor| editor.list_id == list_id)
        else {
            return false;
        };
        if !editor.document.is_dirty() {
            match NoteDocument::from_payload(&snapshot) {
                Ok(document) => {
                    editor.document = document;
                    editor.refresh_from_document();
                }
                Err(error) => editor.status = Some(error),
            }
        } else {
            match editor.document.rebase_remote(&snapshot) {
                Ok(outcome) => {
                    editor.acknowledgement_failed = false;
                    editor.apply_merge_outcome(outcome, snapshot);
                }
                Err(error) => editor.status = Some(error),
            }
        }
        false
    }

    fn apply_live_items(
        &mut self,
        list_id: i64,
        item: Option<Value>,
        item_id: Option<i64>,
        item_ids: Vec<i64>,
        event_type: &str,
        payload: &Value,
    ) {
        let items = self.items_cache.entry(list_id).or_default();
        match event_type {
            "item:created" | "item:updated" | "comment:created" | "comment:deleted" => {
                if let Some(item) =
                    item.and_then(|value| serde_json::from_value::<ListItem>(value).ok())
                {
                    if let Some(existing) = items.iter_mut().find(|existing| existing.id == item.id)
                    {
                        *existing = item;
                    } else {
                        items.push(item);
                    }
                }
            }
            "item:deleted" => {
                items.retain(|item| item_id != Some(item.id) && !item_ids.contains(&item.id));
            }
            "item:toggled" | "item:progress" => {
                if let Some(item) = items.iter_mut().find(|item| Some(item.id) == item_id) {
                    if let Some(done) = payload.get("is_done").and_then(Value::as_bool) {
                        item.is_done = Some(done);
                    }
                    if let Some(progress) = payload.get("progress").and_then(Value::as_str) {
                        item.progress = Some(progress.to_string());
                    }
                }
            }
            "items:reordered" => {
                if let Some(order) = payload.get("order").and_then(Value::as_array) {
                    let positions = order
                        .iter()
                        .filter_map(|value| value.as_i64())
                        .enumerate()
                        .map(|(position, id)| (id, position))
                        .collect::<HashMap<_, _>>();
                    items
                        .sort_by_key(|item| positions.get(&item.id).copied().unwrap_or(usize::MAX));
                }
            }
            "items:checked_all" => {
                for item in items.iter_mut().filter(|item| item_ids.contains(&item.id)) {
                    item.is_done = Some(true);
                    if let Some(progress) = payload.get("progress").and_then(Value::as_str) {
                        item.progress = Some(progress.to_string());
                    }
                }
            }
            "items:cleared" => items.retain(|item| !item_ids.contains(&item.id)),
            _ => {}
        }
        let count = items.len() as i64;
        let done = items
            .iter()
            .filter(|item| item.is_done.unwrap_or(false))
            .count() as i64;
        if self.selected_list_id() == Some(list_id) {
            let selected = self.selected_item().map(|item| item.id);
            if let Some(cached) = self.items_cache.get(&list_id).cloned() {
                self.items = cached;
            }
            self.apply_item_selection(selected);
        }
        if let Some(list) = self.lists.iter_mut().find(|list| list.id == list_id) {
            list.item_count = Some(count);
            list.done_count = Some(done);
        }
    }

    fn schedule_live_reconciliation(&mut self) {
        self.live_refresh_after = Some(Instant::now() + Duration::from_millis(150));
    }

    fn subscribe_to_selected_list(&mut self) {
        let list_id = self.selected_list_id();
        if list_id == self.live_subscription {
            return;
        }
        if let Some(client) = self.live_sync.as_ref() {
            if let Some(list_id) = list_id {
                let _ = client.subscribe(list_id);
            }
        }
        self.live_subscription = list_id;
    }

    fn flush_live_refreshes(&mut self) {
        if self
            .live_refresh_after
            .is_some_and(|deadline| deadline <= Instant::now())
            && self.pending_operations.is_empty()
        {
            self.live_refresh_after = None;
            if let Some(list_id) = self.selected_list_id() {
                if self.selected_list().is_some_and(ShoppingList::is_note) {
                    self.reload_note_detail_background(list_id);
                } else {
                    self.fetch_items_background(list_id);
                }
            }
        }
        self.save_cache_background();
    }

    fn apply_profile_result(&mut self, generation: u64, result: Result<Profile, String>) {
        if generation != self.profile_generation {
            return;
        }
        if let Ok(profile) = result {
            let pending_docs = profile_pending_legal_docs(&profile);
            self.legal_pending_docs.clone_from(&pending_docs);
            self.legal_consent_pending = !pending_docs.is_empty();
            self.legal_accepting = false;
            self.profile_name = profile.display_name.or(profile.email);
            self.profile_photo_url = profile
                .photo_url
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            self.refresh_profile_image_background();

            if self.beta_consent_pending {
                return;
            }

            if self.legal_consent_pending {
                self.status = Some(tr_args(
                    "tui-legal-consent-pending",
                    &[("docs", self.legal_pending_docs.join(", "))],
                ));
            } else {
                self.reload_lists_background();
            }
        } else if let Err(error) = result {
            self.status = Some(error);
        }
    }

    fn apply_accept_terms_result(&mut self, result: Result<Value, String>) {
        self.legal_accepting = false;
        match result {
            Ok(value) => {
                let pending_docs = pending_legal_docs_from_value(&value);
                self.legal_pending_docs.clone_from(&pending_docs);
                self.legal_consent_pending = !pending_docs.is_empty();
                if self.legal_consent_pending {
                    self.status = Some(tr_args(
                        "tui-legal-consent-pending",
                        &[("docs", pending_docs.join(", "))],
                    ));
                } else {
                    self.status = Some(tr("cli-accepted-terms-all"));
                    self.reload_lists_background();
                }
            }
            Err(error) => {
                self.status = Some(error);
            }
        }
    }

    fn selected_list(&self) -> Option<&ShoppingList> {
        self.lists.get(self.selected_list)
    }

    fn selected_list_id(&self) -> Option<i64> {
        self.selected_list().map(|list| list.id)
    }

    fn task_mutation_allowed(&mut self) -> bool {
        #[cfg(test)]
        if self.block_task_mutations {
            self.status = Some(tr("note-task-mutation-blocked"));
            return false;
        }
        if self.selected_list().is_some_and(ShoppingList::is_note) {
            self.status = Some(tr("note-task-mutation-blocked"));
            return false;
        }
        true
    }

    fn selected_list_name(&self) -> String {
        self.selected_list()
            .map_or_else(|| tr("common-unknown"), |list| list.name.clone())
    }

    fn selected_list_display_name(&self) -> String {
        self.selected_list()
            .map_or_else(|| tr("common-unknown"), list_display_name_for_tui)
    }

    fn selected_item(&self) -> Option<&ListItem> {
        self.items.get(self.selected_item)
    }

    fn visible_item_indices(&self) -> Vec<usize> {
        let query = self.item_filter.trim().to_ascii_lowercase();
        if query.is_empty() {
            return (0..self.items.len()).collect();
        }
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| item_matches_filter(item, &query))
            .map(|(idx, _)| idx)
            .collect()
    }

    fn selected_visible_position(&self, visible: &[usize]) -> usize {
        visible
            .iter()
            .position(|idx| *idx == self.selected_item)
            .unwrap_or(0)
    }

    fn set_selected_item_by_id(&mut self, id: i64) {
        if let Some(index) = self.items.iter().position(|item| item.id == id) {
            self.selected_item = index;
        }
    }

    fn apply_lists_result(&mut self, generation: u64, result: Result<Vec<ShoppingList>, String>) {
        if generation != self.lists_generation {
            return;
        }
        self.loading_lists = false;
        let previous_list_id = self.selected_list_id();
        let mut lists = match result {
            Ok(lists) => lists,
            Err(error) => {
                self.status = Some(error);
                return;
            }
        };
        if lists.is_empty() {
            self.status = Some(tr("output-no-lists"));
            self.lists.clear();
            self.items.clear();
            return;
        }
        sort_lists_for_tui(&mut lists);
        self.lists = lists;
        self.items_cache
            .retain(|id, _| self.lists.iter().any(|list| list.id == *id));

        let target_list_id = self.pending_open_list_id.take().or(previous_list_id);
        self.selected_list = target_list_id
            .and_then(|id| self.lists.iter().position(|list| list.id == id))
            .unwrap_or(0);
        if let Some(mode) = self
            .selected_list()
            .map(|list| ViewMode::from_api(list.view_mode.as_deref()))
        {
            self.content_mode = mode;
            if self.mode != ViewMode::Lists {
                self.mode = mode;
            }
        }

        self.clamp_scrolls();
        if self.selected_list().is_none() {
            self.selected_list = 0;
        }
        self.load_items_for_selected_list(false);
        self.subscribe_to_selected_list();
        self.mark_cache_dirty();
        self.send_auto_handoff_viewing_background();
    }

    fn send_auto_handoff_viewing_background(&mut self) {
        if !auto_handoff_enabled() {
            return;
        }
        let Some(list_id) = self.selected_list_id() else {
            return;
        };

        let list_name = self.selected_list_name();
        self.pending_auto_handoff_list_id = Some(list_id);
        self.spawn_load(async move {
            tokio::time::sleep(Duration::from_millis(350)).await;
            LoadMessage::AutoHandoffDue { list_id, list_name }
        });
    }

    fn send_auto_handoff_now_background(&mut self, list_id: i64, list_name: String) {
        let api = self.api.clone();
        self.spawn_load(async move {
            let mut body = Map::new();
            body.insert("list_id".to_string(), Value::from(list_id));
            body.insert("list_name".to_string(), Value::String(list_name));
            body.insert(
                "device_label".to_string(),
                Value::String(default_handoff_device_label()),
            );
            let _: Result<Value, String> =
                api.post("/activity/viewing", &Value::Object(body)).await;
            LoadMessage::AutoHandoffSent
        });
    }

    fn clear_kanban_drag_state(&mut self) {
        self.kanban_drag_item = None;
        self.kanban_drag_source_column = None;
        self.kanban_drag_target_column = None;
        self.kanban_drag_started = false;
    }

    fn clear_calendar_drag_state(&mut self) {
        self.calendar_drag_item = None;
        self.calendar_drag_source_date = None;
        self.calendar_drag_target_date = None;
        self.calendar_drag_started = false;
    }

    fn clear_drag_state(&mut self) {
        self.clear_kanban_drag_state();
        self.clear_calendar_drag_state();
    }

    fn sync_calendar_date_to_selected_item(&mut self) {
        let date = self.default_calendar_date();
        self.calendar_selected_date = Some(date);
        self.calendar_visible_month = Some(start_of_month(date));
    }

    fn default_calendar_date(&self) -> SimpleDate {
        if let Some(date) = self
            .selected_item()
            .and_then(|item| item.due_date.as_deref())
            .and_then(parse_iso_date)
        {
            return date;
        }
        if let Some(date) = self.calendar_selected_date {
            return date;
        }
        for index in self.visible_item_indices() {
            if let Some(date) = self.items[index]
                .due_date
                .as_deref()
                .and_then(parse_iso_date)
            {
                return date;
            }
        }
        today_utc()
    }

    fn move_calendar_date_selection(&mut self, delta_days: i64) {
        let base = self
            .calendar_selected_date
            .or_else(|| {
                self.selected_item()
                    .and_then(|item| item.due_date.as_deref())
                    .and_then(parse_iso_date)
            })
            .unwrap_or_else(today_utc);
        let next = shifted_date(base, delta_days);
        self.calendar_selected_date = Some(next);
        self.calendar_visible_month = Some(start_of_month(next));
        if let Some(index) = self
            .items
            .iter()
            .position(|item| item.due_date.as_deref().and_then(parse_iso_date) == Some(next))
        {
            self.selected_item = index;
        }
        self.clear_calendar_drag_state();
    }

    fn move_calendar_month_selection(&mut self, delta_months: i32) {
        let base = self
            .calendar_selected_date
            .or(self.calendar_visible_month)
            .unwrap_or_else(|| start_of_month(self.default_calendar_date()));
        let next = shifted_month(base, delta_months);
        self.calendar_selected_date = Some(next);
        self.calendar_visible_month = Some(start_of_month(next));
        if let Some(index) = self
            .items
            .iter()
            .position(|item| item.due_date.as_deref().and_then(parse_iso_date) == Some(next))
        {
            self.selected_item = index;
        }
        self.clear_calendar_drag_state();
    }

    fn pointer_calendar_month(&self) -> SimpleDate {
        self.calendar_visible_month
            .or_else(|| self.calendar_selected_date.map(start_of_month))
            .unwrap_or_else(|| start_of_month(self.default_calendar_date()))
    }

    fn load_items_for_selected_list(&mut self, preserve_visible_items: bool) {
        let previous_item_id = if preserve_visible_items {
            self.selected_item().map(|item| item.id)
        } else {
            None
        };
        let Some(list_id) = self.selected_list_id() else {
            self.items.clear();
            self.selected_item = 0;
            self.detail_image = None;
            self.detail_image_note = None;
            return;
        };

        if self.selected_list().is_some_and(ShoppingList::is_note) {
            self.items.clear();
            self.selected_item = 0;
            self.pending_open_item_id = None;
            self.detail_scroll = 0;
            self.focus = FocusPane::Items;
            self.loading_items_for = Some(list_id);
            self.load_note_detail_background(list_id);
            return;
        }

        if let Some(cached) = self.items_cache.get(&list_id) {
            self.items.clone_from(cached);
            self.loading_items_for = None;
            let target_item_id = self.pending_open_item_id.take().or(previous_item_id);
            self.apply_item_selection(target_item_id);
            self.status = Some(format!(
                "{} | {} {}",
                self.selected_list_display_name(),
                self.items.len(),
                tr("label-items")
            ));
            self.refresh_selected_image_background();
            self.load_comments_for_selected_item();
            self.load_link_previews_for_selected_item();
            self.fetch_items_background(list_id);
            return;
        }

        self.items_generations.insert(
            list_id,
            self.items_generations
                .get(&list_id)
                .copied()
                .unwrap_or(0)
                .wrapping_add(1),
        );
        self.loading_items_for = Some(list_id);
        if !preserve_visible_items {
            self.items.clear();
            self.selected_item = 0;
            self.item_scroll = 0;
            self.detail_image = None;
            self.detail_image_note = None;
        }
        self.status = Some(tr_args(
            "tui-items-loading",
            &[("list", self.selected_list_display_name())],
        ));
        self.fetch_items_background(list_id);
    }

    fn fetch_items_background(&mut self, list_id: i64) {
        self.items_generations.insert(
            list_id,
            self.items_generations
                .get(&list_id)
                .copied()
                .unwrap_or(0)
                .wrapping_add(1),
        );
        let generation = self.items_generations[&list_id];
        self.loading_items_for = Some(list_id);
        let api = self.api.clone();
        self.spawn_load(async move {
            let span = crate::telemetry::TraceSpan::child("tui.load", "items");
            span.set_tag("operation", "items");
            let result = api
                .get::<Vec<ListItem>>(&format!("/lists/{list_id}/items"))
                .await;
            if let Ok(items) = &result {
                span.set_data_i64("result.count", items.len() as i64);
            }
            span.set_status(result.is_ok());
            span.finish();
            LoadMessage::Items {
                generation,
                list_id,
                result,
            }
        });
    }

    fn apply_items_result(
        &mut self,
        generation: u64,
        list_id: i64,
        result: Result<Vec<ListItem>, String>,
    ) {
        if self.items_generations.get(&list_id) != Some(&generation) {
            return;
        }
        if self.selected_list_id() != Some(list_id) {
            if let Ok(mut items) = result {
                apply_item_depths(&mut items);
                self.items_cache.insert(list_id, items);
                self.mark_cache_dirty();
            }
            return;
        }

        self.loading_items_for = None;
        match result {
            Ok(mut items) => {
                let previous_item_id = self
                    .pending_open_item_id
                    .take()
                    .or_else(|| self.selected_item().map(|item| item.id));
                apply_item_depths(&mut items);
                self.items = items;
                self.items_cache.insert(list_id, self.items.clone());
                self.mark_cache_dirty();
                self.apply_item_selection(previous_item_id);
                if self.status_set_at.elapsed() >= Duration::from_secs(2) {
                    self.status = Some(format!(
                        "{} | {} {}",
                        self.selected_list_display_name(),
                        self.items.len(),
                        tr("label-items")
                    ));
                }
                self.refresh_selected_image_background();
                self.load_comments_for_selected_item();
                self.load_link_previews_for_selected_item();
            }
            Err(error) => {
                if self.items.is_empty() {
                    if let Some(cached) = self.items_cache.get(&list_id).cloned() {
                        self.items = cached;
                        self.apply_item_selection(None);
                    }
                }
                self.clamp_scrolls();
                self.status = Some(error);
            }
        }
    }

    fn apply_item_selection(&mut self, previous_item_id: Option<i64>) {
        self.selected_item = previous_item_id
            .and_then(|id| self.items.iter().position(|item| item.id == id))
            .unwrap_or(0)
            .min(self.items.len().saturating_sub(1));
        self.clamp_scrolls();
    }

    fn reload_items_force_background(&mut self) {
        if let Some(list_id) = self.selected_list_id() {
            self.items_cache.remove(&list_id);
            self.load_items_for_selected_list(true);
        }
    }

    fn refresh_lists_force_background(&mut self) {
        self.items_cache.clear();
        self.comments_cache.clear();
        self.note_detail_cache.clear();
        self.invalidate_all_link_previews();
        self.reload_lists_background();
    }

    fn load_comments_for_selected_item(&mut self) {
        let Some(item_id) = self.selected_item().map(|item| item.id) else {
            return;
        };
        if self.comments_cache.contains_key(&item_id) {
            return;
        }
        let api = self.api.clone();
        self.spawn_load(async move {
            let span = crate::telemetry::TraceSpan::child("tui.load", "comments");
            span.set_tag("operation", "comments");
            LoadMessage::Comments {
                item_id,
                result: {
                    let result = api
                        .get::<Vec<ItemComment>>(&format!("/items/{item_id}/comments"))
                        .await;
                    if let Ok(comments) = &result {
                        span.set_data_i64("result.count", comments.len() as i64);
                    }
                    span.set_status(result.is_ok());
                    span.finish();
                    result
                },
            }
        });
    }

    fn apply_comments_result(&mut self, item_id: i64, result: Result<Vec<ItemComment>, String>) {
        if let Ok(comments) = result {
            self.comments_cache.insert(item_id, comments);
            self.invalidate_item_link_previews(item_id);
            if self.selected_item().is_some_and(|item| item.id == item_id) {
                self.load_link_previews_for_selected_item();
            }
        }
    }

    fn reload_note_detail_background(&mut self, list_id: i64) {
        let api = self.api.clone();
        self.spawn_load(async move {
            LoadMessage::NoteDetail {
                list_id,
                result: api.get(&format!("/lists/{list_id}")).await,
            }
        });
    }

    fn load_note_detail_background(&mut self, list_id: i64) {
        if self.note_detail_cache.contains_key(&list_id) {
            self.loading_items_for = None;
            self.load_link_previews_for_note(list_id);
            return;
        }
        let api = self.api.clone();
        self.spawn_load(async move {
            LoadMessage::NoteDetail {
                list_id,
                result: api.get(&format!("/lists/{list_id}")).await,
            }
        });
    }

    fn apply_note_detail_result(&mut self, list_id: i64, result: Result<Value, String>) {
        if self.selected_list_id() == Some(list_id) {
            self.loading_items_for = None;
        }
        match result {
            Ok(value) => {
                let incoming = value.get("note_version").and_then(Value::as_i64);
                let cached = self
                    .note_detail_cache
                    .get(&list_id)
                    .and_then(|cached| cached.get("note_version"))
                    .and_then(Value::as_i64);
                if incoming.is_some_and(|version| cached.is_some_and(|cached| version < cached)) {
                    return;
                }
                self.note_detail_cache.insert(list_id, value.clone());
                if let Some(editor) = self
                    .note_editor
                    .as_mut()
                    .filter(|editor| editor.list_id == list_id && !editor.saving)
                {
                    if incoming.is_some_and(|version| version > editor.document.base_version) {
                        if !editor.document.is_dirty() {
                            match NoteDocument::from_payload(&value) {
                                Ok(document) => {
                                    editor.document = document;
                                    editor.refresh_from_document();
                                }
                                Err(error) => editor.status = Some(error),
                            }
                        } else {
                            match editor.document.rebase_remote(&value) {
                                Ok(outcome) => {
                                    editor.acknowledgement_failed = false;
                                    editor.apply_merge_outcome(outcome, value);
                                }
                                Err(error) => editor.status = Some(error),
                            }
                        }
                    }
                }
                if self.selected_list_id() == Some(list_id) {
                    self.status = Some(self.selected_list_display_name());
                    self.load_link_previews_for_note(list_id);
                }
            }
            Err(error) if self.selected_list_id() == Some(list_id) => self.status = Some(error),
            Err(_) => {}
        }
    }

    fn load_link_previews(&mut self, owner: String, texts: Vec<String>) {
        let fingerprint = preview_content_fingerprint(&texts);
        if self.link_preview_fingerprints.get(&owner) == Some(&fingerprint) {
            return;
        }
        let identity = PreviewRequestIdentity {
            generation: self.preview_generation,
            fingerprint,
        };
        if self.pending_link_previews.get(&owner) == Some(&identity) {
            return;
        }
        self.link_previews.remove(&owner);
        self.link_preview_fingerprints.remove(&owner);
        self.pending_link_previews.insert(owner.clone(), identity);
        let api = self.api.clone();
        self.spawn_load(async move {
            let mut resolver = LinkPreviewResolver::new(api);
            let previews = resolver
                .resolve_texts(texts.iter().map(String::as_str))
                .await;
            LoadMessage::LinkPreviews {
                owner,
                identity,
                previews,
            }
        });
    }

    fn invalidate_link_preview_owner(&mut self, owner: &str) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.pending_link_previews.clear();
        self.link_previews.remove(owner);
        self.link_preview_fingerprints.remove(owner);
    }

    fn invalidate_item_link_previews(&mut self, item_id: i64) {
        self.invalidate_link_preview_owner(&item_preview_owner(item_id));
    }

    fn invalidate_all_link_previews(&mut self) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.pending_link_previews.clear();
        self.link_previews.clear();
        self.link_preview_fingerprints.clear();
    }

    fn load_link_previews_for_note(&mut self, list_id: i64) {
        let mut texts = Vec::new();
        if let Some(list) = self.lists.iter().find(|list| list.id == list_id) {
            texts.push(list.name.clone());
        }
        if let Some(detail) = self.note_detail_cache.get(&list_id) {
            texts.extend(collect_note_link_sources(detail));
        }
        self.load_link_previews(note_preview_owner(list_id), texts);
    }

    fn load_link_previews_for_selected_item(&mut self) {
        let Some(item) = self.selected_item().cloned() else {
            return;
        };
        let mut texts = vec![item.text];
        if let Some(notes) = item.notes {
            texts.push(notes);
        }
        if let Some(tldr) = item.tldr {
            texts.push(tldr);
        }
        if let Some(attachments) = item.attachments {
            for attachment in attachments {
                if let Some(context) = attachment.context {
                    texts.push(context);
                }
                if let Some(alt_text) = attachment.alt_text {
                    texts.push(alt_text);
                }
            }
        }
        if let Some(comments) = self.comments_cache.get(&item.id) {
            texts.extend(comments.iter().filter_map(|comment| comment.text.clone()));
        }
        self.load_link_previews(item_preview_owner(item.id), texts);
    }

    fn current_link_previews(&self) -> &[LinkPreview] {
        let owner = if self.selected_list().is_some_and(ShoppingList::is_note) {
            self.selected_list_id().map(note_preview_owner)
        } else {
            self.selected_item().map(|item| item_preview_owner(item.id))
        };
        owner
            .as_deref()
            .and_then(|owner| self.link_previews.get(owner))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn cycle_link_preview(&mut self) {
        self.select_link_preview(1);
    }

    fn select_link_preview(&mut self, delta: isize) {
        let count = self.current_link_previews().len();
        if count == 0 {
            return;
        }
        let next = if delta < 0 {
            (self.selected_link_preview + count - 1) % count
        } else {
            (self.selected_link_preview + 1) % count
        };
        self.selected_link_preview = next;
        self.status = Some(tr_args(
            "tui-link-preview-selected",
            &[
                ("index", (self.selected_link_preview + 1).to_string()),
                ("count", count.to_string()),
            ],
        ));
    }

    fn is_note_view(&self) -> bool {
        self.selected_list().is_some_and(ShoppingList::is_note)
    }

    fn scroll_note_detail(&mut self, delta: isize) {
        if delta < 0 {
            self.detail_scroll = self.detail_scroll.saturating_sub((-delta) as u16);
        } else if delta > 0 {
            self.detail_scroll = self.detail_scroll.saturating_add(delta as u16);
        }
    }

    async fn activate_link_preview(&mut self) -> Result<(), String> {
        let Some(preview) = self
            .current_link_previews()
            .get(self.selected_link_preview)
            .cloned()
        else {
            self.status = Some(tr("link-preview-unresolved"));
            return Ok(());
        };
        let Some(action) = preview.action else {
            self.status = Some(tr("link-preview-unresolved"));
            return Ok(());
        };
        if !preview.resolved {
            self.status = Some(tr("link-preview-unresolved"));
            return Ok(());
        }
        match action.kind {
            LinkPreviewActionKind::Open => {
                if let Some(list_id) = preview.list_id.and_then(|id| i64::try_from(id).ok()) {
                    self.open_list_from_preview(
                        list_id,
                        preview.item_id.and_then(|id| i64::try_from(id).ok()),
                    );
                } else {
                    open_url(&action.target_url).await?;
                    self.status = Some(tr("link-preview-open"));
                }
            }
            LinkPreviewActionKind::Accept => {
                let (token, _) = crate::internal_links::parse_invite_link(&preview.canonical_url)
                    .ok_or_else(|| tr("cli-invite-link-invalid"))?;
                self.invite_confirmation = Some(PendingInviteAcceptance {
                    token,
                    list_id: preview.list_id.and_then(|id| i64::try_from(id).ok()),
                    list_name: preview.list_name,
                });
            }
        }
        Ok(())
    }

    fn open_list_from_preview(&mut self, list_id: i64, item_id: Option<i64>) {
        self.pending_open_item_id = item_id;
        if let Some(index) = self.lists.iter().position(|list| list.id == list_id) {
            self.selected_list = index;
            self.focus = FocusPane::Items;
            self.load_items_for_selected_list(false);
            self.send_auto_handoff_viewing_background();
        } else {
            self.pending_open_list_id = Some(list_id);
            self.reload_lists_background();
        }
    }

    fn handle_invite_confirmation_key(&mut self, key: KeyEvent) -> bool {
        if self.invite_confirmation.is_none() {
            return false;
        }
        match key.code {
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') if !self.accepting_invite => {
                self.accept_pending_invite();
            }
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') if !self.accepting_invite => {
                self.invite_confirmation = None;
            }
            _ => {}
        }
        true
    }

    fn accept_pending_invite(&mut self) {
        let Some(pending) = self.invite_confirmation.clone() else {
            return;
        };
        self.accepting_invite = true;
        let api = self.api.clone();
        self.spawn_load(async move {
            LoadMessage::AcceptInvite {
                list_id: pending.list_id,
                result: api.accept_invite_link(&pending.token).await,
            }
        });
    }

    fn apply_accept_invite_result(&mut self, list_id: Option<i64>, result: Result<Value, String>) {
        self.accepting_invite = false;
        match result {
            Ok(value) => {
                self.invite_confirmation = None;
                self.pending_open_list_id =
                    value.get("list_id").and_then(Value::as_i64).or(list_id);
                self.status = Some(tr("cli-invite-accepted"));
                self.refresh_lists_force_background();
            }
            Err(error) => self.status = Some(error),
        }
    }

    fn clamp_scrolls(&mut self) {
        self.selected_list = self.selected_list.min(self.lists.len().saturating_sub(1));
        self.selected_item = self.selected_item.min(self.items.len().saturating_sub(1));
        let rows = list_panel_rows(&self.lists);
        let selected_row = selected_list_panel_row(&rows, self.selected_list);
        self.list_scroll = self
            .list_scroll
            .min(selected_row)
            .min(rows.len().saturating_sub(1));
        self.item_scroll = self
            .item_scroll
            .min(self.selected_item.saturating_sub(0))
            .min(self.items.len().saturating_sub(1));
    }

    fn reload_items(&mut self) {
        self.load_items_for_selected_list(false);
    }

    fn scroll_active(&mut self, delta: isize) {
        match self.focus {
            FocusPane::Lists => {
                if self.lists.is_empty() {
                    return;
                }
                self.selected_list = shifted_index(self.selected_list, delta, self.lists.len());
                self.subscribe_to_selected_list();
                let rows = list_panel_rows(&self.lists);
                let selected_row = selected_list_panel_row(&rows, self.selected_list);
                self.list_scroll = scroll_to_visible(self.list_scroll, selected_row, 8);
                self.load_items_for_selected_list(false);
            }
            FocusPane::Items => {
                if self.is_note_view() {
                    self.scroll_note_detail(delta);
                    return;
                }
                if self.mode == ViewMode::Kanban {
                    let step = delta.signum();
                    if step != 0 {
                        let _ = self.move_kanban_selection(step);
                    }
                    return;
                }
                let visible = self.visible_item_indices();
                if visible.is_empty() {
                    return;
                }
                let pos = self.selected_visible_position(&visible);
                let next_pos = if visible.contains(&self.selected_item) {
                    shifted_index(pos, delta, visible.len())
                } else if delta < 0 {
                    visible.len() - 1
                } else {
                    0
                };
                self.selected_item = visible[next_pos];
                self.item_scroll = scroll_to_visible(self.item_scroll, next_pos, 12);
                if self.mode == ViewMode::List {
                    self.refresh_selected_image_background();
                    self.load_comments_for_selected_item();
                }
            }
        }
    }

    fn apply_detail_image_result(&mut self, source: String, result: Result<Vec<u8>, String>) {
        if self.pending_detail_image.as_deref() != Some(source.as_str()) {
            return;
        }
        self.pending_detail_image = None;

        let Ok(bytes) = result else {
            self.detail_image = None;
            self.detail_image_note = Some("—".to_string());
            return;
        };
        let Ok(image) = load_oriented_image(&bytes) else {
            self.detail_image = None;
            self.detail_image_note = Some("—".to_string());
            return;
        };
        let protocol = self.picker.new_resize_protocol(image);
        self.detail_image = Some(DetailImageState { source, protocol });
        self.detail_image_note = None;
    }

    fn apply_profile_image_result(&mut self, source: String, result: Result<Vec<u8>, String>) {
        if self.pending_profile_image.as_deref() != Some(source.as_str()) {
            return;
        }
        self.pending_profile_image = None;

        let Ok(bytes) = result else {
            self.profile_image = None;
            return;
        };
        let Ok(image) = load_oriented_image(&bytes) else {
            self.profile_image = None;
            return;
        };
        let protocol = self.picker.new_resize_protocol(image);
        self.profile_image = Some(DetailImageState { source, protocol });
    }

    fn apply_list_icon_result(&mut self, icon: String, result: Result<DynamicImage, String>) {
        self.pending_list_icons.remove(&icon);
        let Ok(image) = result else {
            self.failed_list_icons.insert(icon);
            return;
        };
        if image.width() == 0 || image.height() == 0 {
            self.failed_list_icons.insert(icon);
            return;
        }
        match self.picker.new_protocol(
            image,
            Size::new(2, 1),
            Resize::Fit(Some(FilterType::Lanczos3)),
        ) {
            Ok(protocol) if !self.should_reject_list_icon_protocol() => {
                self.failed_list_icons.remove(&icon);
                self.list_icon_images.insert(icon, protocol);
            }
            _ => {
                self.failed_list_icons.insert(icon);
            }
        }
    }

    fn refresh_selected_image_background(&mut self) {
        if !self.inline_images_enabled {
            self.detail_image = None;
            self.detail_image_note = None;
            self.pending_detail_image = None;
            return;
        }

        let Some(item) = self.selected_item().cloned() else {
            self.detail_image = None;
            self.detail_image_note = None;
            self.pending_detail_image = None;
            return;
        };

        let Some(source) = Self::selected_image_source(&item) else {
            self.detail_image = None;
            self.detail_image_note = None;
            self.pending_detail_image = None;
            return;
        };

        if self
            .detail_image
            .as_ref()
            .is_some_and(|state| state.source == source)
            || self.pending_detail_image.as_deref() == Some(source.as_str())
        {
            return;
        }

        self.detail_image = None;
        self.detail_image_note = Some(format!("{}...", tr("label-image")));
        self.pending_detail_image = Some(source.clone());
        let api = self.api.clone();
        self.spawn_load(async move {
            let span = crate::telemetry::TraceSpan::child("tui.image", "detail_image");
            span.set_tag("operation", "detail_image");
            let result = api.get_bytes(&source).await;
            if let Ok(bytes) = &result {
                span.set_data_i64("image.bytes", bytes.len() as i64);
            }
            span.set_status(result.is_ok());
            span.finish();
            LoadMessage::DetailImage {
                source: source.clone(),
                result,
            }
        });
    }

    fn refresh_profile_image_background(&mut self) {
        if !self.inline_images_enabled {
            self.profile_image = None;
            self.pending_profile_image = None;
            return;
        }
        let Some(source) = self.profile_photo_url.clone() else {
            self.profile_image = None;
            self.pending_profile_image = None;
            return;
        };
        if self
            .profile_image
            .as_ref()
            .is_some_and(|state| state.source == source)
            || self.pending_profile_image.as_deref() == Some(source.as_str())
        {
            return;
        }

        self.pending_profile_image = Some(source.clone());
        let api = self.api.clone();
        self.spawn_load(async move {
            let span = crate::telemetry::TraceSpan::child("tui.image", "profile_image");
            span.set_tag("operation", "profile_image");
            let result = api.get_bytes(&source).await;
            if let Ok(bytes) = &result {
                span.set_data_i64("image.bytes", bytes.len() as i64);
            }
            span.set_status(result.is_ok());
            span.finish();
            LoadMessage::ProfileImage { source, result }
        });
    }

    fn ensure_list_icon_background(&mut self, icon: &str) {
        if !self.inline_images_enabled
            || self.list_icon_images.contains_key(icon)
            || self.pending_list_icons.contains(icon)
            || self.failed_list_icons.contains(icon)
        {
            return;
        }

        let icon_name = icon.to_string();
        self.pending_list_icons.insert(icon_name.clone());
        self.spawn_load(async move {
            let result = fetch_bootstrap_icon_image(&icon_name).await;
            LoadMessage::ListIcon {
                icon: icon_name,
                result,
            }
        });
    }

    fn selected_image_source(item: &ListItem) -> Option<String> {
        if let Some(url) = item
            .image_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(url.to_string());
        }

        if let Some(url) = item
            .attachments
            .as_ref()
            .and_then(|attachments| {
                attachments
                    .iter()
                    .find(|attachment| is_image_attachment(attachment))
            })
            .and_then(|attachment| attachment.url.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
        {
            return Some(url);
        }

        item.notes.as_deref().and_then(extract_note_image_source)
    }

    fn open_selected_image_background(&mut self) -> Result<(), String> {
        let Some(item) = self.selected_item().cloned() else {
            self.status = Some(tr("output-no-items"));
            return Ok(());
        };
        let Some(source) = Self::selected_image_source(&item) else {
            self.status = Some(format!("{} —", tr("label-image")));
            return Ok(());
        };

        if self.inline_images_enabled {
            self.refresh_selected_image_background();
            self.status = Some(if self.detail_image.is_some() {
                tr("label-image")
            } else {
                format!("{}...", tr("label-image"))
            });
            return Ok(());
        }

        if self.pending_open_image.as_deref() == Some(source.as_str()) {
            return Ok(());
        }

        self.pending_open_image = Some(source.clone());
        self.status = Some(format!("{}...", tr("label-image")));
        let api = self.api.clone();
        self.spawn_load(async move {
            let span = crate::telemetry::TraceSpan::child("tui.image", "open_external");
            span.set_tag("operation", "open_external");
            let result = fetch_and_open_image(api, source.clone()).await;
            span.set_status(result.is_ok());
            span.finish();
            LoadMessage::OpenImage {
                source: source.clone(),
                result,
            }
        });
        Ok(())
    }

    fn apply_open_image_result(&mut self, source: String, result: Result<String, String>) {
        if self.pending_open_image.as_deref() != Some(source.as_str()) {
            return;
        }
        self.pending_open_image = None;
        self.status = Some(match result {
            Ok(path) => format!("{}: {path}", tr("label-image")),
            Err(error) => error,
        });
    }

    fn open_editor(&mut self) -> Result<(), String> {
        if self.selected_list().is_some_and(ShoppingList::is_note) {
            return self.open_note_editor();
        }
        if !self.task_mutation_allowed() {
            return Ok(());
        }
        let Some(item) = self.selected_item() else {
            self.status = Some(tr("output-no-items"));
            return Ok(());
        };

        self.editor = Some(
            EditorState {
                mode: EditorMode::Edit,
                item_id: Some(item.id),
                text: item.text.clone(),
                repeat_type: item.repeat_type.clone().unwrap_or_default(),
                repeat_days: item
                    .repeat_days
                    .clone()
                    .unwrap_or_default()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
                repeat_interval_value: item
                    .repeat_interval_value
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                repeat_interval_unit: item.repeat_interval_unit.clone().unwrap_or_default(),
                repeat_cron: item.repeat_cron.clone().unwrap_or_default(),
                repeat_start_date: item.repeat_start_date.clone().unwrap_or_default(),
                repeat_end_date: item.repeat_end_date.clone().unwrap_or_default(),
                due_date: item.due_date.clone().unwrap_or_default(),
                due_time: item.due_time.clone().unwrap_or_default(),
                planned_date: item.planned_date.clone().unwrap_or_default(),
                planned_time: item.planned_time.clone().unwrap_or_default(),
                reminder: editor_bool_label(item.reminder),
                reminder_time: item.reminder_time.clone().unwrap_or_default(),
                reminder_offsets: item
                    .reminder_offsets
                    .clone()
                    .unwrap_or_default()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
                reminder_days_before: item
                    .reminder_days_before
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                travel_time_minutes: item
                    .travel_time_minutes
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                priority: item.priority.clone().unwrap_or_default(),
                tags: item.tags.clone().unwrap_or_default().join(", "),
                progress: item.progress.clone().unwrap_or_default(),
                parent: item
                    .parent_item_id
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                assignees: item
                    .assigned_to
                    .clone()
                    .unwrap_or_default()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
                color: item.color.clone().unwrap_or_default(),
                habit: editor_bool_label(item.is_habit),
                health_metric: item
                    .health_goal
                    .as_ref()
                    .map(|goal| goal.metric.clone())
                    .unwrap_or_default(),
                health_threshold: item
                    .health_goal
                    .as_ref()
                    .and_then(|goal| goal.threshold)
                    .map(|value| {
                        if (value - value.round()).abs() < f64::EPSILON {
                            format!("{}", value as i64)
                        } else {
                            value.to_string()
                        }
                    })
                    .unwrap_or_default(),
                health_workout_type: item
                    .health_goal
                    .as_ref()
                    .and_then(|goal| goal.workout_type.clone())
                    .unwrap_or_default(),
                notes: item
                    .notes
                    .as_deref()
                    .map(note_text_for_editor)
                    .unwrap_or_default(),
                active_field: EditorField::Text,
                ..EditorState::blank(EditorMode::Edit, Some(item.id))
            }
            .finish(),
        );
        if let Some(editor) = self.editor.as_mut() {
            editor.finish_sections();
        }
        Ok(())
    }

    fn open_note_editor(&mut self) -> Result<(), String> {
        let Some(list_id) = self.selected_list_id() else {
            return Ok(());
        };
        let Some(detail) = self.note_detail_cache.get(&list_id) else {
            self.status = Some(tr("tui-note-loading"));
            return Ok(());
        };
        match NoteDocument::from_payload(detail) {
            Ok(document) => {
                self.note_editor = Some(NoteEditorState::new(list_id, document));
                self.status = None;
            }
            Err(error) => self.status = Some(error),
        }
        Ok(())
    }

    fn handle_note_editor_key(&mut self, key: KeyEvent) {
        let Some(action) = self
            .note_editor
            .as_mut()
            .map(|editor| editor.handle_key(key))
        else {
            return;
        };
        self.apply_note_editor_action(action);
    }

    fn handle_note_editor_mouse(&mut self, mouse: MouseEvent, area: Rect) {
        let Some(action) = self
            .note_editor
            .as_mut()
            .map(|editor| editor.handle_mouse(mouse, area))
        else {
            return;
        };
        self.apply_note_editor_action(action);
    }

    fn apply_note_editor_action(&mut self, action: NoteEditorAction) {
        match action {
            NoteEditorAction::None => {}
            NoteEditorAction::Save => self.save_rich_note_editor(),
            NoteEditorAction::SaveAndClose => self.save_rich_note_editor_with_close(true),
            NoteEditorAction::Close => self.note_editor = None,
            NoteEditorAction::Quit => self.request_quit(),
        }
    }

    fn open_add_editor(&mut self) -> Result<(), String> {
        if !self.task_mutation_allowed() {
            return Ok(());
        }
        if self.selected_list_id().is_none() {
            self.status = Some(tr("output-no-lists"));
            return Ok(());
        }
        let due_date = if self.mode == ViewMode::Calendar {
            self.calendar_selected_date
                .map(format_iso_date)
                .unwrap_or_default()
        } else {
            String::default()
        };
        self.editor = Some(
            EditorState {
                mode: EditorMode::Create,
                item_id: None,
                text: String::default(),
                due_date,
                due_time: String::default(),
                planned_date: String::default(),
                planned_time: String::default(),
                reminder: String::default(),
                reminder_time: String::default(),
                reminder_offsets: String::default(),
                travel_time_minutes: String::default(),
                priority: String::default(),
                tags: String::default(),
                progress: self.default_progress_value(),
                habit: String::default(),
                health_metric: String::default(),
                health_threshold: String::default(),
                health_workout_type: String::default(),
                notes: String::default(),
                active_field: EditorField::Text,
                ..EditorState::blank(EditorMode::Create, None)
            }
            .finish(),
        );
        if let Some(editor) = self.editor.as_mut() {
            editor.finish_sections();
        }
        Ok(())
    }

    fn open_comment_editor(&mut self) -> Result<(), String> {
        if !self.task_mutation_allowed() {
            return Ok(());
        }
        let Some(item_id) = self.selected_item().map(|item| item.id) else {
            self.status = Some(tr("output-no-items"));
            return Ok(());
        };
        self.editor = Some(EditorState {
            mode: EditorMode::Comment,
            item_id: Some(item_id),
            text: String::default(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Comment, Some(1))
        });
        Ok(())
    }

    fn open_filter_editor(&mut self) -> Result<(), String> {
        self.editor = Some(EditorState {
            mode: EditorMode::Filter,
            item_id: None,
            text: self.item_filter.clone(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Filter, None)
        });
        Ok(())
    }

    fn open_attachment_editor(&mut self) -> Result<(), String> {
        if !self.task_mutation_allowed() {
            return Ok(());
        }
        let Some(item_id) = self.selected_item().map(|item| item.id) else {
            self.status = Some(tr("output-no-items"));
            return Ok(());
        };
        self.editor = Some(EditorState {
            mode: EditorMode::Attachment,
            item_id: Some(item_id),
            text: String::default(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Attachment, Some(1))
        });
        Ok(())
    }

    fn validate_editor_schedule_and_progress(
        &mut self,
        editor: &EditorState,
    ) -> Option<(String, String, String)> {
        let due_date = editor.due_date.trim().to_string();
        if !valid_due_date_input(&due_date) {
            self.status = Some(format!(
                "{}: YYYY-MM-DD",
                tr("label-due").trim_end_matches(':')
            ));
            return None;
        }

        let current_progress = editor
            .item_id
            .and_then(|item_id| self.items.iter().find(|item| item.id == item_id))
            .and_then(|item| item.progress.as_deref())
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let progress_raw = editor.progress.trim();
        let Some(progress) = self.normalize_progress_input(progress_raw).or_else(|| {
            (editor.mode == EditorMode::Edit
                && !progress_raw.is_empty()
                && current_progress.eq_ignore_ascii_case(progress_raw))
            .then(|| current_progress.clone())
        }) else {
            self.status = Some(format!(
                "{}: {}",
                tr("label-state").trim_end_matches(':'),
                self.progress_choices().join(" | ")
            ));
            return None;
        };
        Some((due_date, progress, current_progress))
    }

    fn save_filter_editor(&mut self, editor: &EditorState) -> Result<(), String> {
        self.item_filter = editor.text.trim().to_string();
        self.selected_item = 0;
        self.item_scroll = 0;
        self.editor = None;
        if let Some(first) = self.visible_item_indices().first().copied() {
            self.selected_item = first;
        }
        self.status = if self.item_filter.is_empty() {
            Some(tr("label-items"))
        } else {
            Some(tr_args(
                "tui-filter-status",
                &[("query", self.item_filter.clone())],
            ))
        };
        self.refresh_selected_image_background();
        self.load_comments_for_selected_item();
        Ok(())
    }

    async fn trigger_footer_action(&mut self, action: FooterAction) -> Result<(), String> {
        if matches!(
            action,
            FooterAction::Refresh
                | FooterAction::ToggleDone
                | FooterAction::Delete
                | FooterAction::OpenImage
                | FooterAction::Attach
                | FooterAction::Undo
                | FooterAction::Members
                | FooterAction::Invite
        ) {
            self.status = Some(format!(
                "{}...",
                action_chip_text(action, &self.key_bindings)
            ));
        }

        match action {
            FooterAction::Add => self.open_quick_add(),
            FooterAction::Refresh => {
                self.refresh_lists_force_background();
                Ok(())
            }
            FooterAction::Filter => self.open_filter_editor(),
            FooterAction::Edit => self.open_editor(),
            FooterAction::ToggleDone => {
                self.start_toggle_done();
                Ok(())
            }
            FooterAction::Delete => {
                self.request_delete_item();
                Ok(())
            }
            FooterAction::OpenImage => self.open_selected_image_background(),
            FooterAction::Attach => self.open_attachment_editor(),
            FooterAction::Comment => self.open_comment_editor(),
            FooterAction::Undo => {
                self.start_undo();
                Ok(())
            }
            FooterAction::Members => {
                self.start_members_summary();
                Ok(())
            }
            FooterAction::Invite => {
                self.start_invite_link();
                Ok(())
            }
            FooterAction::ListSettings => {
                if self.focus == FocusPane::Lists {
                    self.open_list_settings();
                }
                Ok(())
            }
            FooterAction::Help => {
                self.show_help = true;
                Ok(())
            }
            FooterAction::Quit => {
                self.request_quit();
                Ok(())
            }
        }
    }

    async fn handle_key(&mut self, key: KeyEvent) -> Result<(), String> {
        if self.handle_workspace_key(key)? {
            return Ok(());
        }
        if self.handle_invite_confirmation_key(key) {
            return Ok(());
        }
        if self.handle_help_key(key) {
            return Ok(());
        }

        if self.editor.is_none()
            && !self.current_link_previews().is_empty()
            && matches!(key.code, KeyCode::Char('v'))
        {
            self.activate_link_preview().await?;
            return Ok(());
        }
        if self.editor.is_none()
            && !self.current_link_previews().is_empty()
            && matches!(key.code, KeyCode::Char('V'))
        {
            self.cycle_link_preview();
            return Ok(());
        }
        if self.editor.is_none() && key.modifiers.contains(KeyModifiers::ALT) {
            match key.code {
                KeyCode::Up => {
                    self.detail_scroll = self.detail_scroll.saturating_sub(1);
                    return Ok(());
                }
                KeyCode::Down => {
                    self.detail_scroll = self.detail_scroll.saturating_add(1);
                    return Ok(());
                }
                _ => {}
            }
        }

        if let Some(action) = self.key_bindings.action_for_key(key) {
            self.trigger_footer_action(action).await?;
            return Ok(());
        }

        let (list_changed, item_changed) = self.handle_navigation_key(key).await?;
        self.apply_key_change_effects(list_changed, item_changed);
        Ok(())
    }

    fn handle_help_key(&mut self, key: KeyEvent) -> bool {
        if !self.show_help {
            return false;
        }

        match key.code {
            KeyCode::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
            KeyCode::Down => self.help_scroll = self.help_scroll.saturating_add(1),
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::F(1) => {
                self.show_help = false;
                self.help_scroll = 0;
            }
            _ => {}
        }
        true
    }

    async fn handle_navigation_key(&mut self, key: KeyEvent) -> Result<(bool, bool), String> {
        let mut list_changed = false;
        let mut item_changed = false;

        match navigation_action_for_key(key.code) {
            NavigationAction::NextMode if shows_list_mode_tabs(self) => {
                self.switch_mode(self.mode.next())
            }
            NavigationAction::PreviousMode if shows_list_mode_tabs(self) => {
                self.switch_mode(self.mode.prev())
            }
            NavigationAction::SwitchMode(mode) if shows_list_mode_tabs(self) => {
                self.switch_mode(mode)
            }
            NavigationAction::NextMode
            | NavigationAction::PreviousMode
            | NavigationAction::SwitchMode(_) => {}
            NavigationAction::MoveMonth(delta) => self.move_month_if_calendar_items(delta),
            NavigationAction::MoveHorizontal { delta, fallback } => {
                self.move_horizontal_or_focus(delta, fallback);
            }
            NavigationAction::MoveSelection(delta) => {
                if self.is_note_view() && self.focus == FocusPane::Items && self.editor.is_none() {
                    self.scroll_note_detail(delta);
                } else {
                    self.move_selection_by_key(key, delta, &mut list_changed, &mut item_changed)
                        .await?;
                }
            }
            NavigationAction::Enter => list_changed = self.handle_enter_key(key)?,
            NavigationAction::Escape => self.handle_escape_key(),
            NavigationAction::Help => self.show_help = true,
            NavigationAction::EdgeItem(first) => {
                item_changed = self.select_visible_edge_item(first)
            }
            NavigationAction::Ignore => {}
        }

        Ok((list_changed, item_changed))
    }

    fn switch_mode(&mut self, mode: ViewMode) {
        if mode == ViewMode::Lists {
            self.mode = ViewMode::Lists;
            self.focus = FocusPane::Lists;
            return;
        }
        self.content_mode = mode;
        self.mode = mode;
        self.focus = FocusPane::Items;
        if self.selected_list().is_some_and(|list| {
            list.view_mode.as_deref() != Some(mode.api_value()) && !list.is_note()
        }) {
            if let Some(list_id) = self.selected_list_id() {
                self.start_view_mode(list_id, mode.api_value().to_string());
            }
        }
        self.clear_kanban_drag_state();
        self.clear_calendar_drag_state();
        if self.mode == ViewMode::Calendar {
            self.sync_calendar_date_to_selected_item();
        }
    }

    fn move_month_if_calendar_items(&mut self, delta: i32) {
        if self.mode == ViewMode::Calendar && self.focus == FocusPane::Items {
            self.move_calendar_month_selection(delta);
        }
    }

    fn move_horizontal_or_focus(&mut self, delta: i64, fallback: FocusPane) {
        if self.mode == ViewMode::Calendar && self.focus == FocusPane::Items {
            self.move_calendar_date_selection(delta);
        } else {
            self.focus = fallback;
        }
    }

    async fn move_selection_by_key(
        &mut self,
        key: KeyEvent,
        delta: isize,
        list_changed: &mut bool,
        item_changed: &mut bool,
    ) -> Result<(), String> {
        match self.focus {
            FocusPane::Lists => *list_changed = self.move_selected_list(delta),
            FocusPane::Items => {
                *item_changed = self.move_selected_item_by_key(key, delta).await?;
            }
        }
        Ok(())
    }

    fn move_selected_list(&mut self, delta: isize) -> bool {
        if self.lists.is_empty() {
            return false;
        }
        let new_index = wrapped_index(self.selected_list, delta, self.lists.len());
        if new_index == self.selected_list {
            return false;
        }
        self.selected_list = new_index;
        true
    }

    async fn move_selected_item_by_key(
        &mut self,
        key: KeyEvent,
        delta: isize,
    ) -> Result<bool, String> {
        if self.mode == ViewMode::Calendar {
            return self.move_calendar_selection_by_key(key, delta).await;
        }
        if self.mode == ViewMode::Kanban {
            return Ok(self.move_kanban_selection_wrapped(delta));
        }
        Ok(self.move_visible_list_selection(delta))
    }

    async fn move_calendar_selection_by_key(
        &mut self,
        key: KeyEvent,
        delta: isize,
    ) -> Result<bool, String> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return self.move_selected_item_calendar_hours(delta as i32).await;
        }
        self.move_calendar_date_selection(delta as i64 * 7);
        Ok(false)
    }

    fn move_visible_list_selection(&mut self, delta: isize) -> bool {
        let visible = self.visible_item_indices();
        if visible.is_empty() {
            return false;
        }
        let next_pos = if let Some(pos) = visible.iter().position(|idx| *idx == self.selected_item)
        {
            wrapped_index(pos, delta, visible.len())
        } else if delta < 0 {
            visible.len() - 1
        } else {
            0
        };
        let next_item = visible[next_pos];
        if next_item == self.selected_item {
            return false;
        }
        self.selected_item = next_item;
        true
    }

    fn handle_enter_key(&mut self, key: KeyEvent) -> Result<bool, String> {
        if matches!(self.focus, FocusPane::Lists) {
            if self.mode == ViewMode::Lists || self.last_terminal_width < 88 {
                self.switch_mode(self.content_mode);
            } else {
                self.focus = FocusPane::Items;
            }
            return Ok(true);
        }
        if self.mode == ViewMode::Calendar && self.calendar_selected_date.is_some() {
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                self.open_editor()?;
            } else {
                self.open_add_editor()?;
            }
            return Ok(false);
        }
        self.open_editor()?;
        Ok(false)
    }

    fn handle_escape_key(&mut self) {
        if self.mode == ViewMode::Calendar && self.calendar_drag_item.is_some() {
            self.clear_calendar_drag_state();
        } else if self.mode == ViewMode::Calendar && self.calendar_selected_date.is_some() {
            self.calendar_selected_date = None;
            self.clear_calendar_drag_state();
        }
    }

    fn select_visible_edge_item(&mut self, first: bool) -> bool {
        let visible = self.visible_item_indices();
        let target = if first {
            visible.first().copied()
        } else {
            visible.last().copied()
        };
        let Some(target) = target else {
            return false;
        };
        if self.selected_item == target {
            return false;
        }
        self.selected_item = target;
        true
    }

    fn apply_key_change_effects(&mut self, list_changed: bool, item_changed: bool) {
        if list_changed {
            self.calendar_selected_date = None;
            self.calendar_visible_month = None;
            self.subscribe_to_selected_list();
            self.reload_items();
            self.send_auto_handoff_viewing_background();
        } else if item_changed {
            self.detail_scroll = 0;
            if self.mode == ViewMode::List {
                self.refresh_selected_image_background();
            }
            if self.mode == ViewMode::Calendar {
                self.sync_calendar_date_to_selected_item();
            }
            self.load_comments_for_selected_item();
            self.load_link_previews_for_selected_item();
        }
    }

    async fn handle_mouse(&mut self, mouse: MouseEvent, area: Rect) -> Result<(), String> {
        if self.handle_help_mouse(mouse) {
            return Ok(());
        }

        if self.handle_mouse_scroll(mouse) {
            return Ok(());
        }

        let Some(buttons) = MouseButtons::from_kind(mouse.kind) else {
            return Ok(());
        };
        let previous_item = self.selected_item;
        let layout = ui_layout(area, shows_list_mode_tabs(self));

        if buttons.left_up && !rect_contains(layout.content, mouse.column, mouse.row) {
            self.clear_drag_state();
        }

        if self.handle_tab_mouse(mouse, &layout, buttons.left_down) {
            return Ok(());
        }
        if self
            .handle_footer_mouse(mouse, layout.footer, buttons.left_down)
            .await?
        {
            return Ok(());
        }

        let list_area = if self.mode == ViewMode::Lists {
            layout.content
        } else {
            layout.lists
        };
        if self.handle_list_panel_mouse(mouse, list_area, buttons.left_down) {
            return Ok(());
        }

        if self.handle_non_content_mouse(mouse, &layout, buttons.left_up) {
            return Ok(());
        }

        self.focus = FocusPane::Items;
        if self.handle_empty_items_mouse(buttons.left_up) {
            return Ok(());
        }

        self.handle_mode_mouse(mouse, layout.content, buttons)
            .await?;

        if buttons.left_up {
            self.clear_drag_state();
        }

        if self.selected_item != previous_item {
            self.detail_scroll = 0;
            if self.mode == ViewMode::List {
                self.refresh_selected_image_background();
            }
            self.load_comments_for_selected_item();
            self.load_link_previews_for_selected_item();
        }

        Ok(())
    }

    fn handle_help_mouse(&mut self, mouse: MouseEvent) -> bool {
        if !self.show_help {
            return false;
        }
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            self.show_help = false;
        }
        true
    }

    fn handle_mouse_scroll(&mut self, mouse: MouseEvent) -> bool {
        let delta = match mouse.kind {
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::ScrollDown => 1,
            _ => return false,
        };
        self.apply_mouse_scroll(delta, mouse.modifiers);
        true
    }

    fn apply_mouse_scroll(&mut self, delta: i32, modifiers: KeyModifiers) {
        if self.focus == FocusPane::Items && self.mode == ViewMode::Calendar {
            self.move_calendar_month_selection(delta);
        } else if self.focus == FocusPane::Items
            && self.mode == ViewMode::Kanban
            && modifiers.contains(KeyModifiers::SHIFT)
        {
            let _ = self.move_kanban_column_selection(delta as isize);
        } else {
            self.scroll_active((delta * 3) as isize);
        }
    }

    fn handle_tab_mouse(&mut self, mouse: MouseEvent, layout: &UiLayout, left_down: bool) -> bool {
        if !shows_list_mode_tabs(self) || self.mode == ViewMode::Lists || !left_down {
            return false;
        }
        let width = layout.content.x + layout.content.width;
        let header = workspace_header_layout(Rect::new(0, 0, width, 3), layout.lists.width);
        let Some(mode) = [
            (header.list, ViewMode::List),
            (header.kanban, ViewMode::Kanban),
            (header.calendar, ViewMode::Calendar),
        ]
        .into_iter()
        .find_map(|(rect, mode)| rect_contains(rect, mouse.column, mouse.row).then_some(mode)) else {
            return false;
        };

        self.switch_mode(mode);
        self.clear_drag_state();
        true
    }

    async fn handle_footer_mouse(
        &mut self,
        mouse: MouseEvent,
        footer: Rect,
        left_down: bool,
    ) -> Result<bool, String> {
        if !left_down {
            return Ok(false);
        }
        if rect_contains(palette_button_rect(footer), mouse.column, mouse.row) {
            self.open_palette();
            return Ok(true);
        }
        let Some(action) = footer_buttons(footer, &self.key_bindings)
            .into_iter()
            .find_map(|(action, rect)| {
                rect_contains(rect, mouse.column, mouse.row).then_some(action)
            })
        else {
            return Ok(false);
        };

        self.trigger_footer_action(action).await?;
        Ok(true)
    }

    fn handle_list_panel_mouse(&mut self, mouse: MouseEvent, lists: Rect, left_down: bool) -> bool {
        let list_rows_area = item_rows_area(list_panel_rows_area(lists));
        if left_down && rect_contains(list_rows_area, mouse.column, mouse.row) {
            self.select_list_panel_row(mouse, list_rows_area);
            self.clear_drag_state();
            return true;
        }
        false
    }

    fn select_list_panel_row(&mut self, mouse: MouseEvent, list_rows_area: Rect) {
        self.focus = FocusPane::Lists;
        let panel_rows = list_panel_rows(&self.lists);
        let row = self.list_scroll + mouse.row.saturating_sub(list_rows_area.y) as usize;
        let Some(list_index) = panel_rows.get(row).and_then(|row| row.list_index) else {
            return;
        };

        self.selected_list = list_index;
        self.calendar_selected_date = None;
        self.calendar_visible_month = None;
        self.reload_items();
        self.send_auto_handoff_viewing_background();
        if self.mode == ViewMode::Lists || self.last_terminal_width < 88 {
            self.switch_mode(self.content_mode);
        } else {
            self.focus = FocusPane::Items;
        }
    }

    fn handle_non_content_mouse(
        &mut self,
        mouse: MouseEvent,
        layout: &UiLayout,
        left_up: bool,
    ) -> bool {
        let in_lists = rect_contains(layout.lists, mouse.column, mouse.row);
        let in_content = rect_contains(layout.content, mouse.column, mouse.row);
        if !in_lists && in_content {
            return false;
        }
        if left_up {
            self.clear_drag_state();
        }
        true
    }

    fn handle_empty_items_mouse(&mut self, left_up: bool) -> bool {
        if !self.items.is_empty() || self.is_note_view() {
            return false;
        }
        if left_up {
            self.clear_drag_state();
        }
        self.status = Some(item_placeholder(self));
        true
    }

    async fn handle_mode_mouse(
        &mut self,
        mouse: MouseEvent,
        content: Rect,
        buttons: MouseButtons,
    ) -> Result<(), String> {
        if self.is_note_view() {
            return self
                .handle_note_mode_mouse(mouse, content, buttons.left_down)
                .await;
        }
        match self.mode {
            ViewMode::List | ViewMode::Lists => {
                self.handle_list_mode_mouse(mouse, content, buttons.left_down)
            }
            ViewMode::Kanban => {
                self.handle_kanban_mode_mouse(
                    mouse,
                    content,
                    buttons.left_down,
                    buttons.left_drag,
                    buttons.left_up,
                )
                .await
            }
            ViewMode::Calendar => {
                self.handle_calendar_mode_mouse(
                    mouse,
                    content,
                    buttons.left_down,
                    buttons.left_drag,
                    buttons.left_up,
                )
                .await
            }
        }
    }

    async fn handle_note_mode_mouse(
        &mut self,
        mouse: MouseEvent,
        content: Rect,
        left_down: bool,
    ) -> Result<(), String> {
        if !left_down || !rect_contains(content, mouse.column, mouse.row) {
            return Ok(());
        }
        let inner = content.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let logical_row = self.detail_scroll as usize + mouse.row.saturating_sub(inner.y) as usize;
        let lines = note_mode_lines(self);
        if logical_row >= lines.len() {
            return Ok(());
        }
        let Some(index) = note_link_preview_index_at_line(&lines, logical_row) else {
            return Ok(());
        };
        if index >= self.current_link_previews().len() {
            return Ok(());
        }
        self.selected_link_preview = index;
        self.activate_link_preview().await
    }

    fn handle_list_mode_mouse(
        &mut self,
        mouse: MouseEvent,
        content: Rect,
        left_down: bool,
    ) -> Result<(), String> {
        let (list_rect, detail_rect) = list_mode_layout(content);
        if left_down && rect_contains(detail_rect, mouse.column, mouse.row) {
            self.open_selected_image_background()?;
            return Ok(());
        }

        let list_items_area = item_rows_area(list_rect);
        if left_down && rect_contains(list_items_area, mouse.column, mouse.row) {
            self.select_list_mode_item_at(mouse, list_rect, list_items_area)?;
        }

        Ok(())
    }

    fn select_list_mode_item_at(
        &mut self,
        mouse: MouseEvent,
        list_rect: Rect,
        list_items_area: Rect,
    ) -> Result<(), String> {
        let visible = self.visible_item_indices();
        let row = mouse.row.saturating_sub(list_items_area.y) as usize;
        let row_width = list_rect.width.saturating_sub(2) as usize;
        let visible_rows = list_items_area.height as usize;
        let Some(clicked) = interaction::item_viewport_hit(
            &self.items,
            &visible,
            self.selected_item,
            self.item_scroll,
            visible_rows,
            row_width,
            row,
        ) else {
            return Ok(());
        };

        self.selected_item = clicked;
        if self.register_item_click(clicked) {
            self.open_editor()?;
        }

        Ok(())
    }

    async fn handle_kanban_mode_mouse(
        &mut self,
        mouse: MouseEvent,
        content: Rect,
        left_down: bool,
        left_drag: bool,
        left_up: bool,
    ) -> Result<(), String> {
        let (columns, buckets) = self.kanban_buckets();
        if columns.is_empty() {
            return Ok(());
        }

        let selected_column = buckets
            .iter()
            .position(|bucket| bucket.contains(&self.selected_item))
            .unwrap_or(0);
        let (start_col, visible_count) =
            kanban_visible_range(content, columns.len(), selected_column);
        let chunks = kanban_chunks(content, visible_count);
        let hovered_column =
            kanban_column_at(&chunks, mouse.column, mouse.row).map(|index| index + start_col);

        if left_drag {
            self.update_kanban_drag_target(hovered_column);
            return Ok(());
        }

        if left_up && self.finish_kanban_drag(hovered_column).await? {
            return Ok(());
        }

        if left_down {
            self.start_kanban_mouse_selection(mouse, start_col, &chunks, &buckets)?;
        }

        Ok(())
    }

    fn update_kanban_drag_target(&mut self, hovered_column: Option<usize>) {
        if self.kanban_drag_item.is_some() {
            self.kanban_drag_started = true;
            self.kanban_drag_target_column = hovered_column;
        }
    }

    async fn finish_kanban_drag(&mut self, hovered_column: Option<usize>) -> Result<bool, String> {
        let Some(item_index) = self.kanban_drag_item.take() else {
            return Ok(false);
        };

        let source_column = self.kanban_drag_source_column.take();
        let drag_started = self.kanban_drag_started;
        self.kanban_drag_started = false;
        let target_column = self.kanban_drag_target_column.take().or(hovered_column);

        if drag_started {
            if let Some(target_column) = target_column {
                if source_column != Some(target_column) {
                    self.move_item_to_kanban_column(item_index, target_column)
                        .await?;
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }

    fn start_kanban_mouse_selection(
        &mut self,
        mouse: MouseEvent,
        start_col: usize,
        chunks: &[Rect],
        buckets: &[Vec<usize>],
    ) -> Result<(), String> {
        for (local_index, rect) in chunks.iter().enumerate() {
            let col_index = start_col + local_index;
            let column_items_area = item_rows_area(*rect);
            if !rect_contains(column_items_area, mouse.column, mouse.row) {
                continue;
            }

            self.select_kanban_column_item(mouse, *rect, column_items_area, col_index, buckets)?;
            break;
        }

        Ok(())
    }

    fn select_kanban_column_item(
        &mut self,
        mouse: MouseEvent,
        column_rect: Rect,
        column_items_area: Rect,
        col_index: usize,
        buckets: &[Vec<usize>],
    ) -> Result<(), String> {
        let row = mouse.row.saturating_sub(column_items_area.y) as usize;
        let max_rows = column_rect.height.saturating_sub(2) as usize;
        let total = buckets[col_index].len();
        let (start, item_count, show_top, _show_bottom) =
            kanban_window(&buckets[col_index], self.selected_item, max_rows);
        let item_row_offset = if show_top { 1 } else { 0 };

        if row >= item_row_offset && row < item_row_offset + item_count {
            let clicked_item = buckets[col_index][start + row - item_row_offset];
            self.selected_item = clicked_item;
            if self.register_item_click(clicked_item) {
                self.open_editor()?;
                return Ok(());
            }
            self.kanban_drag_item = Some(clicked_item);
            self.kanban_drag_source_column = Some(col_index);
            self.kanban_drag_target_column = Some(col_index);
            self.kanban_drag_started = false;
        } else if total > start + item_count {
            self.clear_kanban_drag_state();
            self.kanban_drag_target_column = Some(col_index);
        }

        Ok(())
    }

    async fn handle_calendar_mode_mouse(
        &mut self,
        mouse: MouseEvent,
        content: Rect,
        left_down: bool,
        left_drag: bool,
        left_up: bool,
    ) -> Result<(), String> {
        if left_drag {
            self.update_calendar_drag_target(content, mouse);
            return Ok(());
        }

        if left_up {
            self.finish_calendar_drag(content, mouse).await?;
            return Ok(());
        }

        if left_down {
            self.handle_calendar_click(content, mouse).await?;
        }

        Ok(())
    }

    fn update_calendar_drag_target(&mut self, content: Rect, mouse: MouseEvent) {
        if self.calendar_drag_item.is_some() {
            let month = self.pointer_calendar_month();
            self.calendar_drag_started = true;
            self.calendar_drag_target_date =
                calendar_pointer_date(content, mouse.column, mouse.row, month);
        }
    }

    async fn finish_calendar_drag(
        &mut self,
        content: Rect,
        mouse: MouseEvent,
    ) -> Result<(), String> {
        if self.calendar_drag_started {
            self.finish_started_calendar_drag(content, mouse).await?;
        } else if self.calendar_drag_item.is_some() {
            self.status = Some(tr("tui-help-calendar-3"));
        }

        Ok(())
    }

    async fn finish_started_calendar_drag(
        &mut self,
        content: Rect,
        mouse: MouseEvent,
    ) -> Result<(), String> {
        if let Some(item_index) = self.calendar_drag_item.take() {
            let source_date = self.calendar_drag_source_date.take();
            self.calendar_drag_started = false;
            let month = self.pointer_calendar_month();
            let hovered_date = calendar_pointer_date(content, mouse.column, mouse.row, month);
            let target_date = self.calendar_drag_target_date.take().or(hovered_date);

            if let Some(target_date) = target_date {
                self.calendar_selected_date = Some(target_date);
                self.calendar_visible_month = Some(start_of_month(target_date));
                if source_date != Some(target_date) {
                    self.move_item_to_calendar_date(item_index, target_date)
                        .await?;
                    self.clear_calendar_drag_state();
                    return Ok(());
                }
            }
        }

        self.clear_calendar_drag_state();
        Ok(())
    }

    async fn handle_calendar_click(
        &mut self,
        content: Rect,
        mouse: MouseEvent,
    ) -> Result<(), String> {
        let calendar = self.calendar_layout(content);
        if self.handle_calendar_agenda_header_click(&calendar, mouse) {
            return Ok(());
        }

        if let Some(item_index) = calendar_item_at(&calendar, mouse.column, mouse.row) {
            let clicked_agenda = rect_contains(calendar.agenda_area, mouse.column, mouse.row);
            self.handle_calendar_item_click(item_index, clicked_agenda)?;
        } else if let Some(date) = calendar_date_at(&calendar, mouse.column, mouse.row) {
            self.handle_calendar_date_click(date).await?;
        } else if self.calendar_clicked_empty_agenda(&calendar, mouse) {
            self.clear_calendar_drag_state();
            self.open_add_editor()?;
        }

        Ok(())
    }

    fn handle_calendar_agenda_header_click(
        &mut self,
        calendar: &CalendarLayout,
        mouse: MouseEvent,
    ) -> bool {
        let clicked_agenda = rect_contains(calendar.agenda_area, mouse.column, mouse.row);
        let clicked_header = clicked_agenda && mouse.row == calendar.agenda_area.y;
        if !clicked_header || self.calendar_selected_date.is_none() {
            return false;
        }

        self.calendar_selected_date = None;
        self.clear_calendar_drag_state();
        self.status = Some(tr("tui-help-calendar-2"));
        true
    }

    fn handle_calendar_item_click(
        &mut self,
        item_index: usize,
        clicked_agenda: bool,
    ) -> Result<(), String> {
        self.selected_item = item_index;
        if self.register_item_click(item_index) {
            self.clear_calendar_drag_state();
            self.open_editor()?;
            return Ok(());
        }

        if clicked_agenda {
            self.start_calendar_item_drag(item_index);
        } else {
            self.select_calendar_item_date(item_index);
        }

        Ok(())
    }

    fn start_calendar_item_drag(&mut self, item_index: usize) {
        self.calendar_drag_item = Some(item_index);
        self.calendar_drag_source_date = self.items[item_index]
            .due_date
            .as_deref()
            .and_then(parse_iso_date);
        self.calendar_drag_target_date = None;
        self.calendar_drag_started = false;
        self.status = Some(tr("tui-help-calendar-3"));
    }

    fn select_calendar_item_date(&mut self, item_index: usize) {
        if let Some(date) = self.items[item_index]
            .due_date
            .as_deref()
            .and_then(parse_iso_date)
        {
            self.calendar_selected_date = Some(date);
            self.calendar_visible_month = Some(start_of_month(date));
        }
        self.clear_calendar_drag_state();
    }

    async fn handle_calendar_date_click(&mut self, date: SimpleDate) -> Result<(), String> {
        if let Some(item_index) = self.calendar_drag_item {
            self.selected_item = item_index;
            self.calendar_selected_date = Some(date);
            self.calendar_visible_month = Some(start_of_month(date));
            if self.calendar_drag_source_date != Some(date) {
                self.move_item_to_calendar_date(item_index, date).await?;
            }
            self.clear_calendar_drag_state();
            return Ok(());
        }

        if self.calendar_selected_date == Some(date) {
            self.calendar_selected_date = None;
            self.status = Some(tr("tui-help-calendar-2"));
        } else {
            self.calendar_selected_date = Some(date);
            self.status = Some(tr("tui-help-calendar-3"));
        }

        self.calendar_visible_month = Some(start_of_month(date));
        self.clear_calendar_drag_state();
        Ok(())
    }

    fn calendar_clicked_empty_agenda(&self, calendar: &CalendarLayout, mouse: MouseEvent) -> bool {
        let agenda_inner = calendar.agenda_area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });

        self.calendar_selected_date.is_some()
            && rect_contains(agenda_inner, mouse.column, mouse.row)
            && mouse.row.saturating_sub(agenda_inner.y) as usize >= calendar.agenda_lines.len()
    }

    async fn handle_editor_mouse(&mut self, mouse: MouseEvent, area: Rect) -> Result<(), String> {
        if self.confirmation.is_some() {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                let layout = workspace::confirmation_layout(area);
                let key = if rect_contains(layout.accept, mouse.column, mouse.row) {
                    Some(KeyCode::Enter)
                } else if rect_contains(layout.cancel, mouse.column, mouse.row)
                    || !rect_contains(layout.outer, mouse.column, mouse.row)
                {
                    Some(KeyCode::Esc)
                } else {
                    None
                };
                if let Some(code) = key {
                    self.handle_confirmation_key(KeyEvent::new(code, KeyModifiers::empty()));
                }
            }
            return Ok(());
        }
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return Ok(());
        }
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.mode == EditorMode::Palette)
        {
            let Some(selected) = workspace::palette_action_at_mouse(self, area, mouse) else {
                return Ok(());
            };
            self.editor = None;
            self.trigger_footer_action(selected).await?;
            return Ok(());
        }
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.mode == EditorMode::QuickAdd)
        {
            let (outer, input, save) = workspace::quick_add_layout(area);
            if rect_contains(save, mouse.column, mouse.row) {
                return self.start_save_editor();
            }
            if !rect_contains(outer, mouse.column, mouse.row) {
                self.request_editor_close();
            } else if rect_contains(input, mouse.column, mouse.row) {
                if let Some(editor) = self.editor.as_mut() {
                    editor.cursor = editor.text.len();
                }
            }
            return Ok(());
        }
        let layout = editor_layout(area);
        if rect_contains(layout.save, mouse.column, mouse.row) {
            return self.start_save_editor();
        }
        if rect_contains(layout.cancel, mouse.column, mouse.row) {
            self.request_editor_close();
            return Ok(());
        }
        if let Some(editor) = self.editor.as_mut() {
            if rect_contains(layout.prev, mouse.column, mouse.row) {
                interaction::move_field(editor, -1);
            } else if rect_contains(layout.next, mouse.column, mouse.row) {
                interaction::move_field(editor, 1);
            } else if let Some(section) =
                workspace::editor_section_at_mouse(editor, layout.field, mouse)
            {
                if editor.expanded_sections.contains(&section) {
                    editor.expanded_sections.remove(&section);
                    editor.active_field = editor_fields(editor.mode)
                        .iter()
                        .copied()
                        .find(|field| workspace::editor_group(*field) == section)
                        .unwrap_or(EditorField::Text);
                } else {
                    editor.expanded_sections.insert(section);
                }
            } else if let Some(field) =
                workspace::editor_field_at_mouse(editor, layout.field, mouse)
            {
                editor.active_field = field;
                editor.cursor = active_editor_value(editor).len();
            }
        }
        Ok(())
    }

    fn kanban_columns(&self) -> Vec<KanbanColumn> {
        #[cfg(test)]
        if self.force_empty_kanban_columns {
            return Vec::new();
        }

        let Some(list) = self.selected_list() else {
            return vec![
                KanbanColumn {
                    name: tr("tui-kanban-open"),
                    is_done: false,
                },
                KanbanColumn {
                    name: tr("tui-kanban-done"),
                    is_done: true,
                },
            ];
        };

        let mut columns = list_states_to_columns(list.states.as_deref());
        if columns.is_empty() {
            columns = parse_state_config_columns(list.state_config.as_deref());
        }

        if columns.is_empty() {
            columns.push(KanbanColumn {
                name: tr("tui-kanban-open"),
                is_done: false,
            });
            columns.push(KanbanColumn {
                name: tr("tui-kanban-in-progress"),
                is_done: false,
            });
            columns.push(KanbanColumn {
                name: tr("tui-kanban-done"),
                is_done: true,
            });
        }

        columns
    }

    fn kanban_buckets(&self) -> (Vec<KanbanColumn>, Vec<Vec<usize>>) {
        let columns = self.kanban_columns();
        if columns.is_empty() {
            return (columns, Vec::new());
        }
        let mut buckets = vec![Vec::new(); columns.len()];

        let fallback_column = columns
            .iter()
            .position(|column| !column.is_done)
            .unwrap_or(0);
        let last_column = columns.len().saturating_sub(1);
        let done_column = columns
            .iter()
            .position(|column| column.is_done)
            .unwrap_or(last_column);

        let visible_indices = self.visible_item_indices();
        for idx in visible_indices {
            let item = &self.items[idx];
            let target = if item.is_done.unwrap_or(false) {
                done_column
            } else if let Some(progress) = item.progress.as_ref() {
                columns
                    .iter()
                    .position(|column| column.name.eq_ignore_ascii_case(progress.trim()))
                    .unwrap_or(fallback_column)
            } else {
                fallback_column
            };
            buckets[target].push(idx);
        }

        (columns, buckets)
    }

    fn move_kanban_selection(&mut self, delta: isize) -> bool {
        if delta == 0 {
            return false;
        }
        let (_, buckets) = self.kanban_buckets();
        let Some(next_item) = stepped_kanban_selection(&buckets, self.selected_item, delta) else {
            return false;
        };
        if next_item == self.selected_item {
            return false;
        }
        self.selected_item = next_item;
        true
    }

    fn move_kanban_selection_wrapped(&mut self, delta: isize) -> bool {
        if delta == 0 {
            return false;
        }
        let (_, buckets) = self.kanban_buckets();
        let Some(next_item) = stepped_kanban_selection_wrapped(&buckets, self.selected_item, delta)
        else {
            return false;
        };
        if next_item == self.selected_item {
            return false;
        }
        self.selected_item = next_item;
        true
    }

    fn default_progress_value(&self) -> String {
        let columns = self.kanban_columns();
        if let Some(value) = columns
            .iter()
            .find(|column| !column.is_done)
            .map(|column| column.name.trim())
            .filter(|name| !name.is_empty())
        {
            return value.to_string();
        }
        if let Some(value) = columns
            .iter()
            .map(|column| column.name.trim())
            .find(|name| !name.is_empty())
        {
            return value.to_string();
        }

        tr("tui-kanban-open")
    }

    #[cfg(test)]
    fn progress_suggestions(&self) -> Vec<String> {
        self.progress_choices()
    }

    fn progress_choices(&self) -> Vec<String> {
        let mut out = Vec::new();

        for column in self.kanban_columns() {
            let name = column.name.trim();
            if !name.is_empty() {
                push_unique_case_insensitive(&mut out, name);
            }
        }

        if out.is_empty() {
            out.push(tr("tui-kanban-open"));
            out.push(tr("tui-kanban-in-progress"));
            out.push(tr("tui-kanban-done"));
        }

        out
    }

    fn normalize_progress_input(&self, raw: &str) -> Option<String> {
        let value = raw.trim();
        if value.is_empty() {
            return Some(String::default());
        }

        self.progress_choices()
            .into_iter()
            .find(|choice| choice.trim().eq_ignore_ascii_case(value))
    }

    fn tag_suggestions(&self) -> Vec<String> {
        let mut out = Vec::new();
        for item in &self.items {
            if let Some(tags) = item.tags.as_ref() {
                for tag in tags {
                    let tag = tag.trim();
                    if !tag.is_empty() {
                        push_unique_case_insensitive(&mut out, tag);
                    }
                }
            }
        }

        out.sort_by_key(|value| value.to_ascii_lowercase());
        out
    }

    #[cfg(test)]
    fn apply_editor_suggestion(&mut self, delta: isize) -> bool {
        if delta == 0 {
            return false;
        }

        let on_off = vec![tr("label-off"), tr("label-on")];
        let metrics: Vec<String> = HEALTH_METRICS.iter().map(|v| (*v).to_string()).collect();
        let workouts: Vec<String> = HEALTH_WORKOUT_TYPE_SUGGESTIONS
            .iter()
            .map(|v| (*v).to_string())
            .collect();
        let progress = self.progress_suggestions();
        let tags = self.tag_suggestions();
        let Some(editor) = self.editor.as_mut() else {
            return false;
        };
        let (slot, suggestions, is_tags) = match editor.active_field {
            EditorField::Reminder => (&mut editor.reminder, &on_off, false),
            EditorField::Habit => (&mut editor.habit, &on_off, false),
            EditorField::HealthMetric => (&mut editor.health_metric, &metrics, false),
            EditorField::HealthWorkoutType => (&mut editor.health_workout_type, &workouts, false),
            EditorField::Progress => (&mut editor.progress, &progress, false),
            EditorField::Tags => (&mut editor.tags, &tags, true),
            _ => return false,
        };
        let next = if is_tags {
            autocomplete_last_tag(slot, suggestions, delta)
        } else {
            cycle_suggestion_value(slot, suggestions, delta)
        };
        let Some(next) = next else {
            return false;
        };
        *slot = next;
        true
    }

    fn move_kanban_column_selection(&mut self, delta: isize) -> bool {
        if delta == 0 {
            return false;
        }
        let (_, buckets) = self.kanban_buckets();
        let Some(next_item) = next_kanban_column_selection(&buckets, self.selected_item, delta)
        else {
            return false;
        };
        if next_item == self.selected_item {
            return false;
        }
        self.selected_item = next_item;
        true
    }

    fn register_item_click(&mut self, item_index: usize) -> bool {
        let now = Instant::now();
        if let Some((mode, last_item, at)) = self.last_item_click {
            if mode == self.mode
                && last_item == item_index
                && now.duration_since(at) <= Duration::from_millis(360)
            {
                self.last_item_click = None;
                return true;
            }
        }
        self.last_item_click = Some((self.mode, item_index, now));
        false
    }

    async fn move_item_to_kanban_column(
        &mut self,
        item_index: usize,
        target_column: usize,
    ) -> Result<(), String> {
        if !self.task_mutation_allowed() {
            return Ok(());
        }
        let (columns, _) = self.kanban_buckets();
        let Some(column) = columns.get(target_column) else {
            return Ok(());
        };
        let Some(item) = self.items.get(item_index).cloned() else {
            return Ok(());
        };

        let progress_name = column.name.trim().to_string();
        if item.progress.as_deref().map_or("", str::trim) != progress_name {
            let mut body = Map::new();
            body.insert("progress".to_string(), Value::String(progress_name));
            let updated: ListItem = self
                .api
                .put(&format!("/items/{}", item.id), &Value::Object(body))
                .await?;
            if let Some(slot) = self.items.get_mut(item_index) {
                *slot = updated;
            }
        }

        let current_done = self
            .items
            .get(item_index)
            .and_then(|it| it.is_done)
            .unwrap_or(false);
        if current_done != column.is_done {
            let mut body = Map::new();
            body.insert("done".to_string(), Value::Bool(column.is_done));
            let updated: ListItem = self
                .api
                .patch_json(&format!("/items/{}/done", item.id), &Value::Object(body))
                .await?;
            if let Some(slot) = self.items.get_mut(item_index) {
                *slot = updated;
            }
        }

        self.selected_item = item_index;
        if let Some(list_id) = self.selected_list_id() {
            self.items_cache.insert(list_id, self.items.clone());
        }
        self.invalidate_item_link_previews(item.id);
        self.status = Some(tr("cli-item-updated"));
        if self.mode == ViewMode::List {
            self.refresh_selected_image_background();
            self.load_comments_for_selected_item();
        }
        self.load_link_previews_for_selected_item();
        Ok(())
    }

    async fn move_item_to_calendar_date(
        &mut self,
        item_index: usize,
        target_date: SimpleDate,
    ) -> Result<(), String> {
        let Some(item) = self.items.get(item_index).cloned() else {
            return Ok(());
        };
        if item.due_date.as_deref().and_then(parse_iso_date) == Some(target_date) {
            return Ok(());
        }

        let due_date = due_date_with_preserved_time(item.due_date.as_deref(), target_date);
        self.update_item_due_date(item_index, due_date).await
    }

    async fn move_selected_item_calendar_hours(
        &mut self,
        delta_hours: i32,
    ) -> Result<bool, String> {
        if delta_hours == 0 || self.mode != ViewMode::Calendar {
            return Ok(false);
        }
        let Some(item) = self.items.get(self.selected_item).cloned() else {
            return Ok(false);
        };

        let fallback_date = self
            .calendar_selected_date
            .or_else(|| item.due_date.as_deref().and_then(parse_iso_date))
            .unwrap_or_else(today_utc);
        let due_date =
            due_date_with_hour_delta(item.due_date.as_deref(), fallback_date, delta_hours);
        if item.due_date.as_deref() == Some(due_date.as_str()) {
            return Ok(false);
        }

        self.update_item_due_date(self.selected_item, due_date)
            .await?;
        Ok(true)
    }

    async fn update_item_due_date(
        &mut self,
        item_index: usize,
        due_date: String,
    ) -> Result<(), String> {
        if !self.task_mutation_allowed() {
            return Ok(());
        }
        let Some(item) = self.items.get(item_index).cloned() else {
            return Ok(());
        };
        if item.due_date.as_deref() == Some(due_date.as_str()) {
            return Ok(());
        }

        let span = crate::telemetry::TraceSpan::child("tui.calendar", "due_date_update");
        span.set_tag("operation", "due_date_update");
        span.set_tag("mode", "calendar");
        let mut body = Map::new();
        body.insert("due_date".to_string(), Value::String(due_date.clone()));
        let updated_result: Result<ListItem, String> = self
            .api
            .put(&format!("/items/{}", item.id), &Value::Object(body))
            .await;
        span.set_status(updated_result.is_ok());
        span.finish();
        let updated = updated_result?;

        if let Some(slot) = self.items.get_mut(item_index) {
            *slot = updated;
        }
        self.selected_item = item_index;
        if let Some(target_date) = parse_iso_date(&due_date) {
            self.calendar_selected_date = Some(target_date);
            self.calendar_visible_month = Some(start_of_month(target_date));
        }
        if let Some(list_id) = self.selected_list_id() {
            self.items_cache.insert(list_id, self.items.clone());
        }
        self.invalidate_item_link_previews(item.id);
        self.status = Some(tr("cli-item-updated"));
        self.load_link_previews_for_selected_item();
        Ok(())
    }

    fn calendar_layout(&self, area: Rect) -> CalendarLayout {
        let inner = area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let (month_area, agenda_area) = calendar_panel_layout(inner);
        let visible_indices = self.visible_item_indices();
        let month = self.calendar_month(&visible_indices);
        let mut dated: BTreeMap<SimpleDate, Vec<usize>> = BTreeMap::new();
        let mut undated = Vec::new();

        for idx in visible_indices {
            let item = &self.items[idx];
            if let Some(date) = item.due_date.as_deref().and_then(parse_iso_date) {
                if same_calendar_month(date, month) {
                    dated.entry(date).or_default().push(idx);
                }
            } else {
                undated.push(idx);
            }
        }

        let mut month_lines = Vec::new();
        let mut agenda_lines = Vec::new();
        let mut date_hits = Vec::new();
        let mut item_hits = Vec::new();
        let title = format!(
            "{}: {}",
            tr("view-calendar"),
            self.selected_list_display_name()
        );

        if inner.height == 0 || inner.width == 0 {
            return CalendarLayout {
                title,
                month_title: format!("{:04}-{:02}", month.year, month.month),
                agenda_title: tr("label-items"),
                month_area,
                agenda_area,
                month_lines,
                agenda_lines,
                date_hits,
                item_hits,
            };
        }

        let selected_date_in_month = self
            .calendar_selected_date
            .filter(|date| same_calendar_month(*date, month));
        let drag_target_date = self
            .calendar_drag_target_date
            .filter(|_| self.calendar_drag_started);

        let month_inner = month_area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        if month_inner.width > 0 && month_inner.height > 0 {
            let widths = calendar_cell_widths(month_inner.width.saturating_sub(6));
            let today = today_utc();
            month_lines.push(Line::styled(
                calendar_row(["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"], &widths),
                Style::default().add_modifier(Modifier::BOLD),
            ));

            let first_day = start_of_month(month);
            let first_weekday = weekday_monday0(first_day.year, first_day.month, first_day.day);
            let grid_start = shifted_date(first_day, -(first_weekday as i64));
            let week_rows = month_inner.height.saturating_sub(1).min(6) as usize;

            for week in 0..week_rows {
                let mut day_cells = Vec::with_capacity(7);
                let day_row_y = month_inner.y.saturating_add(month_lines.len() as u16);
                let mut x = month_inner.x;

                for (weekday, width) in widths.iter().enumerate() {
                    let date = shifted_date(grid_start, (week * 7 + weekday) as i64);
                    let in_month = same_calendar_month(date, month);
                    let indexes: &[usize] = if in_month {
                        dated.get(&date).map_or(&[][..], Vec::as_slice)
                    } else {
                        &[]
                    };
                    let selected_here = calendar_day_is_selected(
                        date,
                        selected_date_in_month,
                        indexes.contains(&self.selected_item),
                        drag_target_date,
                    );

                    day_cells.push(calendar_day_cell_label(
                        date,
                        in_month,
                        indexes.len(),
                        selected_here,
                        date == today,
                    ));

                    if in_month {
                        date_hits.push(CalendarDateHit {
                            rect: Rect::new(x, day_row_y, *width, 1),
                            date,
                        });
                        if let Some(item_index) = calendar_hit_item(indexes, self.selected_item) {
                            item_hits.push(CalendarItemHit {
                                rect: Rect::new(x, day_row_y, *width, 1),
                                item_index,
                            });
                        }
                    }

                    x = x.saturating_add(width.saturating_add(1));
                }

                month_lines.push(Line::from(calendar_row(day_cells, &widths)));
            }
        }

        if month_lines.is_empty() {
            month_lines.push(Line::from(tr("output-no-items")));
        }

        let agenda_inner = agenda_area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        if agenda_inner.width > 0 && agenda_inner.height > 0 {
            let agenda =
                self.calendar_agenda_entries(&dated, &undated, month, agenda_inner.height as usize);
            for (row, (text, item_index)) in agenda.into_iter().enumerate() {
                let y = agenda_inner.y.saturating_add(row as u16);
                agenda_lines.push(Line::from(fit_cell(&text, agenda_inner.width as usize)));
                if let Some(item_index) = item_index {
                    item_hits.push(CalendarItemHit {
                        rect: Rect::new(agenda_inner.x, y, agenda_inner.width, 1),
                        item_index,
                    });
                }
            }
        }

        if agenda_lines.is_empty() {
            agenda_lines.push(Line::from(tr("output-no-items")));
        }

        let month_title = format!("{:04}-{:02}", month.year, month.month);
        let agenda_title = selected_date_in_month.map_or_else(
            || format!("{} {:04}-{:02}", tr("label-items"), month.year, month.month),
            |date| format!("{} {}", tr("label-items"), format_iso_date(date)),
        );

        CalendarLayout {
            title,
            month_title,
            agenda_title,
            month_area,
            agenda_area,
            month_lines,
            agenda_lines,
            date_hits,
            item_hits,
        }
    }

    fn calendar_agenda_entries(
        &self,
        dated: &BTreeMap<SimpleDate, Vec<usize>>,
        undated: &[usize],
        month: SimpleDate,
        max_rows: usize,
    ) -> Vec<(String, Option<usize>)> {
        if max_rows == 0 {
            return Vec::new();
        }

        let selected_date = self
            .calendar_selected_date
            .filter(|date| same_calendar_month(*date, month));

        let mut out = Vec::new();
        match selected_date {
            Some(date) => {
                out.push((
                    tr_args(
                        "tui-calendar-selected-date",
                        &[("date", format_iso_date(date))],
                    ),
                    None,
                ));
                if let Some(indexes) = dated.get(&date) {
                    push_calendar_agenda_items(
                        &mut out,
                        indexes,
                        &self.items,
                        self.selected_item,
                        max_rows,
                    );
                }
            }
            None => push_calendar_month_agenda_entries(
                &mut out,
                dated,
                undated,
                &self.items,
                self.selected_item,
                max_rows,
            ),
        }

        if out.is_empty() {
            out.push((tr("output-no-items"), None));
        }
        out.truncate(max_rows);
        out
    }

    fn calendar_month(&self, visible_indices: &[usize]) -> SimpleDate {
        if let Some(date) = self.calendar_visible_month {
            return start_of_month(date);
        }

        if let Some(date) = self.calendar_selected_date {
            return start_of_month(date);
        }

        if let Some(date) = self
            .selected_item()
            .and_then(|item| item.due_date.as_deref())
            .and_then(parse_iso_date)
        {
            return start_of_month(date);
        }

        for idx in visible_indices {
            if let Some(date) = self.items[*idx]
                .due_date
                .as_deref()
                .and_then(parse_iso_date)
            {
                return start_of_month(date);
            }
        }

        let today = today_utc();
        start_of_month(today)
    }
}

fn calendar_panel_layout(area: Rect) -> (Rect, Rect) {
    if area.width >= 72 && area.height >= 10 {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(area);
        return (chunks[0], chunks[1]);
    }

    let month_height = area.height.saturating_sub(5).clamp(4, 9);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(month_height), Constraint::Min(3)])
        .split(area);
    (chunks[0], chunks[1])
}

fn calendar_day_cell_label(
    date: SimpleDate,
    in_month: bool,
    item_count: usize,
    selected: bool,
    is_today: bool,
) -> String {
    if !in_month {
        return format!("({:02})", date.day);
    }

    let marker = match item_count {
        0 => ' ',
        1..=9 => char::from_digit(item_count as u32, 10).unwrap_or('+'),
        _ => '+',
    };

    if selected {
        format!("[{:02}{marker}]", date.day)
    } else if is_today {
        format!("*{:02}{marker}", date.day)
    } else {
        format!(" {:02}{marker}", date.day)
    }
}

fn parse_iso_date(raw: &str) -> Option<SimpleDate> {
    let date = raw.get(0..10)?;
    let mut parts = date.split('-');
    let year = parts.next()?.parse::<i32>().ok()?;
    let month = parts.next()?.parse::<u32>().ok()?;
    let day = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) {
        return None;
    }
    if day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some(SimpleDate { year, month, day })
}

fn valid_due_date_input(raw: &str) -> bool {
    let value = raw.trim();
    if value.is_empty() {
        return true;
    }
    if due_date_input_looks_iso(value) {
        if parse_iso_date(value).is_none() {
            return false;
        }
        if value.len() == 10 {
            return true;
        }
        if parse_due_time(value).is_none() {
            return false;
        }
        return value
            .get(16..)
            .unwrap_or_default()
            .chars()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, ':' | 'Z' | 'z' | '+' | '-'));
    }
    due_date_localized_text_allowed(value)
}

fn due_date_input_prefix_allowed(raw: &str) -> bool {
    let value = raw.trim();
    value.len() <= 48
        && (value.is_empty()
            || value.chars().all(|ch| {
                ch.is_ascii_digit() || matches!(ch, '-' | 'T' | 't' | ':' | 'Z' | 'z' | '+' | ' ')
            })
            || due_date_localized_text_allowed(value))
}

fn due_date_input_looks_iso(value: &str) -> bool {
    value.starts_with(|ch: char| ch.is_ascii_digit()) && value.contains('-')
}

fn due_date_localized_text_allowed(value: &str) -> bool {
    value.len() <= 48
        && value.chars().all(|ch| {
            ch.is_alphanumeric()
                || matches!(
                    ch,
                    ' ' | '-' | '_' | '/' | '.' | ':' | '+' | ',' | '(' | ')'
                )
        })
}

fn due_date_time_suffix(raw: &str) -> Option<&str> {
    if raw.len() <= 10 {
        return None;
    }
    let suffix = raw.get(10..)?;
    if suffix.starts_with('T') || suffix.starts_with(' ') {
        Some(suffix)
    } else {
        None
    }
}

fn due_date_with_preserved_time(
    existing_due_date: Option<&str>,
    target_date: SimpleDate,
) -> String {
    let base = format_iso_date(target_date);
    if let Some(suffix) = existing_due_date.and_then(due_date_time_suffix) {
        format!("{base}{suffix}")
    } else {
        base
    }
}

fn parse_due_time(raw: &str) -> Option<(u32, u32)> {
    let bytes = raw.as_bytes();
    if bytes.get(10).copied()? != b'T' && bytes.get(10).copied()? != b' ' {
        return None;
    }
    if bytes.get(13).copied()? != b':' {
        return None;
    }
    let hour = raw.get(11..13)?.parse::<u32>().ok()?;
    let minute = raw.get(14..16)?.parse::<u32>().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some((hour, minute))
}

fn due_date_with_hour_delta(
    existing_due_date: Option<&str>,
    fallback_date: SimpleDate,
    delta_hours: i32,
) -> String {
    let mut date = existing_due_date
        .and_then(parse_iso_date)
        .unwrap_or(fallback_date);
    let (hour, minute) = existing_due_date.and_then(parse_due_time).unwrap_or((9, 0));
    let mut next_hour = hour as i32 + delta_hours;

    while next_hour < 0 {
        date = shifted_date(date, -1);
        next_hour += 24;
    }
    while next_hour >= 24 {
        date = shifted_date(date, 1);
        next_hour -= 24;
    }

    format!("{}T{:02}:{:02}", format_iso_date(date), next_hour, minute)
}

fn format_iso_date(date: SimpleDate) -> String {
    format!("{:04}-{:02}-{:02}", date.year, date.month, date.day)
}

fn start_of_month(date: SimpleDate) -> SimpleDate {
    SimpleDate {
        year: date.year,
        month: date.month,
        day: 1,
    }
}

fn shifted_date(date: SimpleDate, delta_days: i64) -> SimpleDate {
    civil_from_days(days_from_civil(date.year, date.month, date.day) + delta_days)
}

fn shifted_month(date: SimpleDate, delta_months: i32) -> SimpleDate {
    let zero_based_month = date.month as i32 - 1;
    let total_months = date
        .year
        .saturating_mul(12)
        .saturating_add(zero_based_month)
        .saturating_add(delta_months);
    let year = total_months.div_euclid(12);
    let month = total_months.rem_euclid(12) as u32 + 1;
    let day = date.day.min(days_in_month(year, month));
    SimpleDate { year, month, day }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 30,
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn weekday_monday0(year: i32, month: u32, day: u32) -> u32 {
    (days_from_civil(year, month, day) + 3).rem_euclid(7) as u32
}

fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = year as i64 - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month as i64;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(days: i64) -> SimpleDate {
    let days = days + 719468;
    let era = if days >= 0 { days } else { days - 146096 } / 146097;
    let doe = days - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    SimpleDate {
        year: (year + i64::from(month <= 2)) as i32,
        month: month as u32,
        day: day as u32,
    }
}

fn today_utc() -> SimpleDate {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| (duration.as_secs() / 86_400) as i64);
    civil_from_days(days)
}

fn calendar_cell_widths(width: u16) -> [u16; 7] {
    if width == 0 {
        return [0; 7];
    }
    let base = width / 7;
    let mut widths = [base; 7];
    let used = base.saturating_mul(7);
    let mut rest = width.saturating_sub(used);
    let mut index = 0;
    while rest > 0 && index < widths.len() {
        widths[index] = widths[index].saturating_add(1);
        rest -= 1;
        index += 1;
    }
    widths
}

fn calendar_row<I, S>(cells: I, widths: &[u16; 7]) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    cells
        .into_iter()
        .zip(widths.iter())
        .map(|(cell, width)| fit_cell(cell.as_ref(), *width as usize))
        .collect::<Vec<_>>()
        .join("│")
}

fn fit_cell(value: &str, width: usize) -> String {
    if width == 0 {
        return String::default();
    }
    let mut text: String = value.chars().take(width).collect();
    let len = text.chars().count();
    if len < width {
        text.push_str(&" ".repeat(width - len));
    }
    text
}

#[cfg(test)]
fn wrap_plain_row(first_prefix: &str, next_prefix: &str, value: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![format!("{first_prefix}{value}")];
    }

    let next_width = next_prefix.chars().count();
    if width <= next_width.saturating_add(4) {
        return vec![format!("{first_prefix}{value}")];
    }

    let mut lines = Vec::new();
    let mut line = first_prefix.to_string();
    let mut col = first_prefix.chars().count();
    for ch in value.chars() {
        let ch_width = 1;
        if col + ch_width > width && col > next_width {
            lines.push(line);
            line = next_prefix.to_string();
            col = next_width;
            if ch == ' ' {
                continue;
            }
        }
        line.push(ch);
        col += ch_width;
    }
    lines.push(line);
    lines
}

#[cfg(test)]
fn wrapped_item_row_height(item: &ListItem, width: usize) -> usize {
    wrap_plain_row("  ", "  ", &item_row_text(item), width).len()
}

#[cfg(test)]
fn visible_item_at_wrapped_row(
    items: &[ListItem],
    visible: &[usize],
    start: usize,
    target_row: usize,
    width: usize,
) -> Option<usize> {
    let mut row = 0;
    for item_index in visible.iter().copied().skip(start) {
        let item = items.get(item_index)?;
        let height = wrapped_item_row_height(item, width);
        if target_row < row + height {
            return Some(item_index);
        }
        row += height;
    }
    None
}

fn calendar_hit_item(indexes: &[usize], selected_item: usize) -> Option<usize> {
    indexes
        .iter()
        .copied()
        .find(|idx| *idx == selected_item)
        .or_else(|| indexes.first().copied())
}

fn same_calendar_month(date: SimpleDate, month: SimpleDate) -> bool {
    date.year == month.year && date.month == month.month
}

fn calendar_day_is_selected(
    date: SimpleDate,
    selected_date: Option<SimpleDate>,
    selected_item_on_day: bool,
    drag_target_date: Option<SimpleDate>,
) -> bool {
    drag_target_date == Some(date)
        || selected_date == Some(date)
        || (selected_date.is_none() && selected_item_on_day)
}

fn calendar_date_at(layout: &CalendarLayout, column: u16, row: u16) -> Option<SimpleDate> {
    layout
        .date_hits
        .iter()
        .find(|hit| rect_contains(hit.rect, column, row))
        .map(|hit| hit.date)
}

fn calendar_pointer_date(
    area: Rect,
    column: u16,
    row: u16,
    month: SimpleDate,
) -> Option<SimpleDate> {
    let inner = area.inner(Margin {
        vertical: 1,
        horizontal: 1,
    });
    if inner.width == 0 || inner.height == 0 {
        return None;
    }

    let (month_area, _) = calendar_panel_layout(inner);
    let month_inner = month_area.inner(Margin {
        vertical: 1,
        horizontal: 1,
    });
    if month_inner.width == 0 || month_inner.height == 0 {
        return None;
    }

    let day_rows_start = month_inner.y.saturating_add(1);
    let week_rows = month_inner.height.saturating_sub(1).min(6);
    if week_rows == 0 || row < day_rows_start || row >= day_rows_start.saturating_add(week_rows) {
        return None;
    }

    let widths = calendar_cell_widths(month_inner.width.saturating_sub(6));
    let mut x = month_inner.x;
    let mut weekday_index = None;
    for (idx, width) in widths.iter().enumerate() {
        if *width > 0 && column >= x && column < x.saturating_add(*width) {
            weekday_index = Some(idx);
            break;
        }

        x = x.saturating_add(*width);
        if idx + 1 < widths.len() {
            if column == x {
                return None;
            }
            x = x.saturating_add(1);
        }
    }

    let weekday_index = weekday_index?;
    let week_index = row.saturating_sub(day_rows_start) as usize;
    let first_day = start_of_month(month);
    let first_weekday = weekday_monday0(first_day.year, first_day.month, first_day.day);
    let grid_start = shifted_date(first_day, -(first_weekday as i64));
    let date = shifted_date(grid_start, (week_index * 7 + weekday_index) as i64);
    same_calendar_month(date, month).then_some(date)
}

fn calendar_item_at(layout: &CalendarLayout, column: u16, row: u16) -> Option<usize> {
    layout
        .item_hits
        .iter()
        .find(|hit| rect_contains(hit.rect, column, row))
        .map(|hit| hit.item_index)
}

fn push_calendar_agenda_items(
    out: &mut Vec<(String, Option<usize>)>,
    indexes: &[usize],
    items: &[ListItem],
    selected_item: usize,
    max_rows: usize,
) {
    let available = max_rows.saturating_sub(out.len());
    if available == 0 {
        return;
    }
    let visible_items = available.saturating_sub(1).clamp(1, indexes.len());
    for item_index in indexes.iter().copied().take(visible_items) {
        let marker = if item_index == selected_item {
            ">"
        } else {
            " "
        };
        out.push((
            format!("{marker} {}", item_short_text(&items[item_index])),
            Some(item_index),
        ));
    }
    let remaining = indexes.len().saturating_sub(visible_items);
    if remaining > 0 && out.len() < max_rows {
        out.push((
            tr_args("tui-calendar-more", &[("count", remaining.to_string())]),
            None,
        ));
    }
}

fn push_calendar_month_agenda_entries(
    out: &mut Vec<(String, Option<usize>)>,
    dated: &BTreeMap<SimpleDate, Vec<usize>>,
    undated: &[usize],
    items: &[ListItem],
    selected_item: usize,
    max_rows: usize,
) {
    if max_rows == 0 {
        return;
    }

    for (date, indexes) in dated {
        if out.len() >= max_rows {
            return;
        }
        out.push((format_iso_date(*date), None));
        push_calendar_agenda_items(out, indexes, items, selected_item, max_rows);
    }

    if !undated.is_empty() && out.len() < max_rows {
        out.push((
            tr_args(
                "tui-calendar-undated",
                &[("count", undated.len().to_string())],
            ),
            None,
        ));
        push_calendar_agenda_items(out, undated, items, selected_item, max_rows);
    }
}

fn editor_field_value(editor: &EditorState, field: EditorField) -> &String {
    match workspace::editor_group(field) {
        EditorSection::Content => editor_content_field_value(editor, field),
        EditorSection::Schedule => editor_schedule_field_value(editor, field),
        EditorSection::Organization => editor_organization_field_value(editor, field),
        EditorSection::Health => editor_health_field_value(editor, field),
    }
}

fn editor_content_field_value(editor: &EditorState, field: EditorField) -> &String {
    match field {
        EditorField::Text => &editor.text,
        EditorField::Tags => &editor.tags,
        EditorField::Notes => &editor.notes,
        _ => unreachable!("content field has a content value"),
    }
}

fn editor_schedule_field_value(editor: &EditorState, field: EditorField) -> &String {
    match field {
        EditorField::RepeatType => &editor.repeat_type,
        EditorField::RepeatDays => &editor.repeat_days,
        EditorField::RepeatIntervalValue => &editor.repeat_interval_value,
        EditorField::RepeatIntervalUnit => &editor.repeat_interval_unit,
        EditorField::RepeatCron => &editor.repeat_cron,
        EditorField::RepeatStartDate => &editor.repeat_start_date,
        EditorField::RepeatEndDate => &editor.repeat_end_date,
        EditorField::DueDate => &editor.due_date,
        EditorField::DueTime => &editor.due_time,
        EditorField::PlannedDate => &editor.planned_date,
        EditorField::PlannedTime => &editor.planned_time,
        EditorField::Reminder => &editor.reminder,
        EditorField::ReminderTime => &editor.reminder_time,
        EditorField::ReminderOffsets => &editor.reminder_offsets,
        EditorField::ReminderDaysBefore => &editor.reminder_days_before,
        EditorField::TravelTimeMinutes => &editor.travel_time_minutes,
        _ => unreachable!("schedule field has a schedule value"),
    }
}

fn editor_organization_field_value(editor: &EditorState, field: EditorField) -> &String {
    match field {
        EditorField::Priority => &editor.priority,
        EditorField::Progress => &editor.progress,
        EditorField::Parent => &editor.parent,
        EditorField::Assignees => &editor.assignees,
        EditorField::Color => &editor.color,
        _ => unreachable!("organization field has an organization value"),
    }
}

fn editor_health_field_value(editor: &EditorState, field: EditorField) -> &String {
    match field {
        EditorField::Habit => &editor.habit,
        EditorField::HealthMetric => &editor.health_metric,
        EditorField::HealthThreshold => &editor.health_threshold,
        EditorField::HealthWorkoutType => &editor.health_workout_type,
        _ => unreachable!("health field has a health value"),
    }
}

fn active_editor_value_mut(editor: &mut EditorState) -> &mut String {
    match workspace::editor_group(editor.active_field) {
        EditorSection::Content => editor_content_field_value_mut(editor),
        EditorSection::Schedule => editor_schedule_field_value_mut(editor),
        EditorSection::Organization => editor_organization_field_value_mut(editor),
        EditorSection::Health => editor_health_field_value_mut(editor),
    }
}

fn editor_content_field_value_mut(editor: &mut EditorState) -> &mut String {
    match editor.active_field {
        EditorField::Text => &mut editor.text,
        EditorField::Tags => &mut editor.tags,
        EditorField::Notes => &mut editor.notes,
        _ => unreachable!("content field has a mutable content value"),
    }
}

fn editor_schedule_field_value_mut(editor: &mut EditorState) -> &mut String {
    match editor.active_field {
        EditorField::RepeatType => &mut editor.repeat_type,
        EditorField::RepeatDays => &mut editor.repeat_days,
        EditorField::RepeatIntervalValue => &mut editor.repeat_interval_value,
        EditorField::RepeatIntervalUnit => &mut editor.repeat_interval_unit,
        EditorField::RepeatCron => &mut editor.repeat_cron,
        EditorField::RepeatStartDate => &mut editor.repeat_start_date,
        EditorField::RepeatEndDate => &mut editor.repeat_end_date,
        EditorField::DueDate => &mut editor.due_date,
        EditorField::DueTime => &mut editor.due_time,
        EditorField::PlannedDate => &mut editor.planned_date,
        EditorField::PlannedTime => &mut editor.planned_time,
        EditorField::Reminder => &mut editor.reminder,
        EditorField::ReminderTime => &mut editor.reminder_time,
        EditorField::ReminderOffsets => &mut editor.reminder_offsets,
        EditorField::ReminderDaysBefore => &mut editor.reminder_days_before,
        EditorField::TravelTimeMinutes => &mut editor.travel_time_minutes,
        _ => unreachable!("schedule field has a mutable schedule value"),
    }
}

fn editor_organization_field_value_mut(editor: &mut EditorState) -> &mut String {
    match editor.active_field {
        EditorField::Priority => &mut editor.priority,
        EditorField::Progress => &mut editor.progress,
        EditorField::Parent => &mut editor.parent,
        EditorField::Assignees => &mut editor.assignees,
        EditorField::Color => &mut editor.color,
        _ => unreachable!("organization field has a mutable organization value"),
    }
}

fn editor_health_field_value_mut(editor: &mut EditorState) -> &mut String {
    match editor.active_field {
        EditorField::Habit => &mut editor.habit,
        EditorField::HealthMetric => &mut editor.health_metric,
        EditorField::HealthThreshold => &mut editor.health_threshold,
        EditorField::HealthWorkoutType => &mut editor.health_workout_type,
        _ => unreachable!("health field has a mutable health value"),
    }
}

fn active_editor_value(editor: &EditorState) -> &String {
    editor_field_value(editor, editor.active_field)
}
fn editor_bool_label(value: Option<bool>) -> String {
    match value {
        Some(true) => tr("label-on"),
        Some(false) => tr("label-off"),
        None => String::default(),
    }
}

fn parse_editor_bool_input(raw: &str) -> Option<bool> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    let normalized = value.to_ascii_lowercase();
    match normalized.as_str() {
        "1" | "true" | "yes" | "y" | "on" => return Some(true),
        "0" | "false" | "no" | "n" | "off" => return Some(false),
        _ => {}
    }

    let localized = value.to_lowercase();
    if localized == tr("label-on").to_lowercase() {
        return Some(true);
    }
    if localized == tr("label-off").to_lowercase() {
        return Some(false);
    }
    None
}

fn tags_value(raw: &str) -> Value {
    Value::Array(
        raw.split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(|tag| Value::String(tag.to_string()))
            .collect(),
    )
}

fn parse_i64_csv(raw: &str) -> Vec<i64> {
    raw.split(',')
        .filter_map(|part| part.trim().parse::<i64>().ok())
        .collect()
}

fn editor_reminder_details_provided(reminder_time: &str, reminder_offsets: &[i64]) -> bool {
    !reminder_time.trim().is_empty() || !reminder_offsets.is_empty()
}

fn invite_url_from_response(resp: &Value) -> Option<String> {
    resp.get("invite_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            resp.get("invite_token")
                .and_then(Value::as_str)
                .map(|token| format!("https://kram.li/i/{token}"))
        })
        .or_else(|| {
            resp.get("token")
                .and_then(Value::as_str)
                .map(|token| format!("https://kram.li/i/{token}"))
        })
}

fn default_handoff_device_label() -> String {
    std::env::var(KRAMLI_DEVICE_LABEL_ENV)
        .ok()
        .map(|value| value.trim().chars().take(80).collect::<String>())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "Kramli CLI".to_string())
}

fn should_send_auto_handoff(
    selected_list_id: Option<i64>,
    pending_list_id: Option<i64>,
    due_list_id: i64,
) -> bool {
    selected_list_id == Some(due_list_id) && pending_list_id == Some(due_list_id)
}

fn auto_handoff_enabled() -> bool {
    auto_handoff_enabled_from_value(std::env::var(KRAMLI_AUTO_HANDOFF_ENV).ok().as_deref())
}

fn auto_handoff_enabled_from_value(raw: Option<&str>) -> bool {
    raw.and_then(|value| match value.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    })
    .unwrap_or(true)
}

fn editor_fields(mode: EditorMode) -> &'static [EditorField] {
    match mode {
        EditorMode::Create | EditorMode::Edit => &ITEM_EDITOR_FIELDS,
        EditorMode::Note
        | EditorMode::Comment
        | EditorMode::Filter
        | EditorMode::Attachment
        | EditorMode::QuickAdd
        | EditorMode::Palette
        | EditorMode::FolderName => &SIMPLE_EDITOR_FIELDS,
    }
}

#[cfg(test)]
#[cfg(test)]
fn editor_step_index(editor: &EditorState) -> usize {
    editor_fields(editor.mode)
        .iter()
        .position(|field| *field == editor.active_field)
        .unwrap_or(0)
}

#[cfg(test)]
fn editor_field_hint(field: EditorField, mode: EditorMode) -> String {
    match mode {
        EditorMode::Filter => tr("label-text"),
        EditorMode::Note => tr("label-notes"),
        EditorMode::Comment => tr("label-comments"),
        EditorMode::Attachment => tr("attachment-path"),
        EditorMode::QuickAdd => tr("tui-quick-add-title"),
        EditorMode::Palette => tr("tui-palette-title"),
        EditorMode::FolderName => tr("tui-folder-name-title"),
        EditorMode::Create | EditorMode::Edit => field.label(),
    }
}

fn shows_list_mode_tabs(app: &App) -> bool {
    !app.selected_list().is_some_and(ShoppingList::is_note)
}

fn ui_layout(area: Rect, show_mode_tabs: bool) -> UiLayout {
    ui_layout_for_width(area, show_mode_tabs, area.width)
}

fn ui_layout_for_width(area: Rect, show_mode_tabs: bool, width: u16) -> UiLayout {
    let tab_height = if show_mode_tabs { 3 } else { 0 };
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(tab_height),
            Constraint::Min(6),
            Constraint::Length(5),
        ])
        .split(area);

    #[cfg(test)]
    let tab_chunks = if show_mode_tabs {
        let header = workspace_header_layout(area, 30);
        [header.brand, header.list, header.kanban]
    } else {
        [Rect::default(), Rect::default(), Rect::default()]
    };

    let (lists, content) = if width < 88 {
        (Rect::default(), vertical[1])
    } else {
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(30), Constraint::Min(48)])
            .split(vertical[1]);
        (body[0], body[1])
    };

    UiLayout {
        lists,
        content,
        footer: vertical[2],
        #[cfg(test)]
        tab_chunks,
    }
}

fn list_mode_layout(area: Rect) -> (Rect, Rect) {
    if area.width >= 90 && area.height >= 18 {
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
            .split(area);
        return (split[0], split[1]);
    }

    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(area);
    (split[0], split[1])
}

fn kanban_chunks(area: Rect, count: usize) -> Vec<Rect> {
    if count == 0 {
        return Vec::new();
    }
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints(vec![Constraint::Ratio(1, count as u32); count])
        .split(area)
        .to_vec()
}

fn kanban_visible_range(
    area: Rect,
    total_columns: usize,
    selected_column: usize,
) -> (usize, usize) {
    const MIN_COL_WIDTH: u16 = 28;
    if total_columns == 0 {
        return (0, 0);
    }

    let max_cols = ((area.width.saturating_sub(2)) / MIN_COL_WIDTH).max(1) as usize;
    if total_columns <= max_cols {
        return (0, total_columns);
    }

    let mut start = selected_column.saturating_sub(max_cols / 2);
    if start + max_cols > total_columns {
        start = total_columns - max_cols;
    }
    (start, max_cols)
}

fn footer_buttons(area: Rect, key_bindings: &KeyBindings) -> Vec<(FooterAction, Rect)> {
    let content = area.inner(Margin {
        vertical: 1,
        horizontal: 1,
    });
    if content.width == 0 || content.height <= 1 {
        return Vec::new();
    }
    let actions = interaction::PRIMARY_ACTIONS;
    let palette_width = if content.width >= 38 { 15_u16 } else { 0 };

    let mut out = Vec::new();
    let mut row: u16 = 0;
    let mut x = content.x;
    let button_rows = content.height.saturating_sub(1);
    let action_width = content.width.saturating_sub(palette_width);
    for action in actions {
        let chip = action_chip_text(action, key_bindings);
        let width = (chip.chars().count() as u16).saturating_add(1);

        if width > action_width {
            continue;
        }

        if x.saturating_add(width) > content.x.saturating_add(action_width) {
            row = row.saturating_add(1);
            if row >= button_rows {
                break;
            }
            x = content.x;
        }

        let y = content.y.saturating_add(row);
        out.push((action, Rect::new(x, y, width, 1)));
        x = x.saturating_add(width.saturating_add(1));
    }
    out
}

fn editor_layout(area: Rect) -> EditorLayout {
    let (outer, inner) = centered_popup(area, 76, 110, 17, 30);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let button_row = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Length(10),
            Constraint::Length(8),
            Constraint::Min(1),
        ])
        .split(rows[3]);

    EditorLayout {
        outer,
        progress: rows[0],
        field: rows[1],
        hint: rows[2],
        prev: button_row[0],
        next: button_row[1],
        save: button_row[2],
        cancel: button_row[3],
    }
}

fn beta_consent_layout(area: Rect) -> BetaConsentLayout {
    let (outer, inner) = centered_popup(area, 56, 88, 10, 14);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let button_row = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(48),
            Constraint::Percentage(4),
            Constraint::Percentage(48),
        ])
        .split(rows[2]);

    BetaConsentLayout {
        outer,
        body: rows[0],
        hint: rows[1],
        accept: button_row[0],
        decline: button_row[2],
    }
}

fn centered_popup(
    area: Rect,
    min_width: u16,
    max_width: u16,
    min_height: u16,
    max_height: u16,
) -> (Rect, Rect) {
    let available_width = area.width.saturating_sub(2).max(1);
    let available_height = area.height.saturating_sub(2).max(1);
    let preferred_width = area.width.saturating_sub(8).min(max_width);
    let preferred_height = area.height.saturating_sub(4).min(max_height);
    let width = if available_width < min_width {
        available_width
    } else {
        preferred_width
            .clamp(min_width, max_width)
            .min(available_width)
    };
    let height = if available_height < min_height {
        available_height
    } else {
        preferred_height
            .clamp(min_height, max_height)
            .min(available_height)
    };
    let x = area.x.saturating_add(area.width.saturating_sub(width) / 2);
    let y = area
        .y
        .saturating_add(area.height.saturating_sub(height) / 2);
    let outer = Rect::new(x, y, width, height);
    let inner = outer.inner(Margin {
        vertical: 1,
        horizontal: 2,
    });
    (outer, inner)
}

fn draw_ui(frame: &mut Frame<'_>, app: &mut App) {
    if app.note_editor.is_some() {
        let title = app.selected_list_display_name();
        if let Some(editor) = app.note_editor.as_mut() {
            app.mermaid_renderer.set_owner(Some(editor.instance_id));
            crate::note_editor::draw_note_editor_with_images(
                frame,
                editor,
                &title,
                Some((&app.picker, &mut app.mermaid_renderer)),
            );
        }
        draw_dialog_overlays(frame, app);
        return;
    }
    app.last_terminal_width = frame.area().width;
    if app.last_terminal_width < 88 && app.focus == FocusPane::Lists {
        app.mode = ViewMode::Lists;
    } else if app.last_terminal_width >= 88 && app.mode == ViewMode::Lists {
        app.mode = app.content_mode;
    }
    let show_mode_tabs = shows_list_mode_tabs(app) && app.mode != ViewMode::Lists;
    let layout = ui_layout(frame.area(), show_mode_tabs);

    if show_mode_tabs {
        draw_mode_tabs(frame, app, &layout);
    }

    let list_area = if app.mode == ViewMode::Lists {
        layout.content
    } else {
        layout.lists
    };
    if list_area.width > 0 {
        draw_lists_panel(frame, app, list_area);
    }

    if app.mode == ViewMode::Lists {
        draw_footer(frame, app, layout.footer);
        draw_dialog_overlays(frame, app);
        return;
    }
    if app.selected_list().is_some_and(ShoppingList::is_note) {
        draw_note_mode(frame, app, layout.content);
    } else {
        match app.mode {
            ViewMode::List | ViewMode::Lists => draw_list_mode(frame, app, layout.content),
            ViewMode::Kanban => {
                let areas = selected_detail_layout(layout.content);
                draw_kanban_mode(frame, app, areas[0]);
                draw_item_detail(frame, app, areas[1]);
            }
            ViewMode::Calendar => {
                let areas = selected_detail_layout(layout.content);
                draw_calendar_mode(frame, app, areas[0]);
                draw_item_detail(frame, app, areas[1]);
            }
        }
    }

    draw_footer(frame, app, layout.footer);
    draw_dialog_overlays(frame, app);
}

fn draw_dialog_overlays(frame: &mut Frame<'_>, app: &mut App) {
    if app.requires_beta_consent() {
        draw_beta_consent_overlay(frame, app);
        return;
    }

    if app.requires_legal_consent() {
        draw_legal_consent_overlay(frame, app);
        return;
    }

    if app.list_settings.is_some() {
        list_settings::draw_list_settings(frame, app);
    }

    if app.editor.is_some() {
        workspace::draw_workspace_editor(frame, app);
    }

    if app.invite_confirmation.is_some() {
        draw_invite_confirmation_overlay(frame, app);
    }

    if app.confirmation.is_some() {
        workspace::draw_confirmation(frame, app);
    }

    if app.show_help {
        draw_help_overlay(frame, app.help_scroll);
    }
}

fn selected_detail_layout(area: Rect) -> std::rc::Rc<[Rect]> {
    let detail_height = if area.height < 10 {
        area.height.saturating_div(2).max(3)
    } else {
        (area.height / 3).clamp(5, 12)
    };
    Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(detail_height)])
        .split(area)
}

fn item_preview_owner(item_id: i64) -> String {
    format!("item:{item_id}")
}

fn note_preview_owner(list_id: i64) -> String {
    format!("note:{list_id}")
}

fn preview_content_fingerprint(texts: &[String]) -> u64 {
    let mut hasher = DefaultHasher::default();
    texts.hash(&mut hasher);
    hasher.finish()
}

fn note_mode_lines(app: &App) -> Vec<Line<'static>> {
    let list_id = app.selected_list_id();
    let mut lines = Vec::new();
    if let Some(content) = list_id
        .and_then(|id| app.note_detail_cache.get(&id))
        .and_then(note_content)
    {
        lines.extend(content.lines().map(|line| Line::from(line.to_string())));
    } else {
        lines.push(Line::from(tr("tui-note-loading")));
    }
    if let Some(previews) = list_id
        .map(note_preview_owner)
        .as_deref()
        .and_then(|owner| app.link_previews.get(owner))
    {
        if !previews.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::styled(
                tr("link-preview-section"),
                Style::default().add_modifier(Modifier::BOLD),
            ));
            lines.extend(link_preview_lines(previews, app.selected_link_preview));
        }
    }
    lines
}

fn note_link_preview_index_at_line(lines: &[Line<'_>], line_index: usize) -> Option<usize> {
    let section = tr("link-preview-section");
    let header_idx = lines.iter().position(|line| {
        line.spans
            .iter()
            .any(|span| span.content.as_ref() == section)
    })?;
    if line_index <= header_idx {
        return None;
    }
    let offset = line_index - header_idx - 1;
    let preview_count = lines.len().saturating_sub(header_idx + 1) / 3;
    let index = offset / 3;
    (index < preview_count).then_some(index)
}

fn link_preview_lines(previews: &[LinkPreview], selected: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (index, preview) in previews.iter().enumerate() {
        let marker = if index == selected { ">" } else { " " };
        let title = preview
            .item_text
            .as_deref()
            .or(preview.list_name.as_deref())
            .or(preview.folder_name.as_deref())
            .unwrap_or(&preview.display_url);
        lines.push(Line::styled(
            format!("{marker} ┌─ {title}"),
            if index == selected {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            },
        ));
        lines.push(Line::from(format!("  │ {}", preview.display_url)));
        let action = match preview.action.as_ref().map(|action| action.kind) {
            Some(LinkPreviewActionKind::Open) => tr("link-preview-open"),
            Some(LinkPreviewActionKind::Accept) => tr("link-preview-accept"),
            None => tr("link-preview-unresolved"),
        };
        lines.push(Line::from(format!("  └─ {action}")));
    }
    lines
}

fn draw_note_mode(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let lines = note_mode_lines(app);
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(app.selected_list_display_name()),
            )
            .wrap(Wrap { trim: false })
            .scroll((app.detail_scroll, 0)),
        area,
    );
}

fn draw_invite_confirmation_overlay(frame: &mut Frame<'_>, app: &App) {
    let Some(pending) = app.invite_confirmation.as_ref() else {
        return;
    };
    let (outer, inner) = centered_popup(frame.area(), 28, 64, 7, 11);
    frame.render_widget(Clear, outer);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(tr("tui-invite-confirm-title")),
        outer,
    );
    let list = pending.list_name.as_deref().unwrap_or("?");
    let state = if app.accepting_invite {
        tr("tui-invite-accepting")
    } else {
        tr_args("tui-invite-confirm-body", &[("list", list.to_string())])
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(state),
            Line::from(""),
            Line::from(tr("tui-invite-confirm-hint")),
        ])
        .wrap(Wrap { trim: true }),
        inner,
    );
}

fn workspace_header_layout(area: Rect, sidebar_width: u16) -> WorkspaceHeaderLayout {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(sidebar_width), Constraint::Min(48)])
        .split(area);
    let tabs = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(15),
            Constraint::Length(15),
            Constraint::Length(15),
            Constraint::Min(1),
        ])
        .split(columns[1]);
    WorkspaceHeaderLayout {
        brand: columns[0],
        list: tabs[0],
        kanban: tabs[1],
        calendar: tabs[2],
        status: tabs[3],
    }
}

fn draw_mode_tabs(frame: &mut Frame<'_>, app: &App, layout: &UiLayout) {
    let header = workspace_header_layout(frame.area(), layout.lists.width);
    let brand = header.brand;
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![Span::styled(
                "kramli",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            )]),
            Line::from(Span::styled(
                interaction::fit_display_cell(
                    &app.profile_name
                        .clone()
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or_else(|| tr("common-unknown")),
                    brand.width.saturating_sub(1) as usize,
                ),
                Style::default().fg(MUTED_TEXT),
            )),
        ]),
        brand,
    );
    for (index, mode) in [ViewMode::List, ViewMode::Kanban, ViewMode::Calendar]
        .into_iter()
        .enumerate()
    {
        let rect = [header.list, header.kanban, header.calendar][index];
        let title = match mode {
            ViewMode::List => tr("view-list"),
            ViewMode::Kanban => tr("view-board"),
            ViewMode::Calendar => tr("view-calendar"),
            ViewMode::Lists => tr("label-lists"),
        };
        let selected = app.mode == mode;
        let text = if selected {
            format!("▸ {title}")
        } else {
            format!("  {title}")
        };
        frame.render_widget(
            Paragraph::new(text)
                .alignment(Alignment::Center)
                .style(if selected {
                    Style::default()
                        .fg(Color::White)
                        .bg(SELECTED_BG)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(MUTED_TEXT)
                }),
            Rect::new(rect.x, rect.y, rect.width, 1),
        );
        if selected {
            frame.render_widget(
                Paragraph::new("─".repeat(rect.width as usize)).style(Style::default().fg(ACCENT)),
                Rect::new(rect.x, rect.y + 1, rect.width, 1),
            );
        }
    }
    if header.status.width > 0 {
        let right = Rect::new(header.status.x, header.status.y, header.status.width, 1);
        if right.width > 0 {
            frame.render_widget(
                Paragraph::new(Line::from(vec![Span::styled(
                    format!("{}", app.lists.len()),
                    Style::default().fg(MUTED_TEXT),
                )]))
                .alignment(Alignment::Right),
                right,
            );
        }
    }
}

fn draw_lists_panel(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let (profile_area, list_area) = if area.height >= 9 {
        let split = list_panel_layout(area);
        (Some(split[0]), split[1])
    } else {
        (None, area)
    };

    if let Some(profile_area) = profile_area {
        let selected = app.selected_list_name();
        let selected_label = if app.selected_list().is_some_and(ShoppingList::is_note) {
            tr("view-note")
        } else {
            tr("view-list")
        };
        let info = vec![
            Line::from(vec![
                Span::styled(
                    format!("{}  ", tr("label-lists")),
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    interaction::fit_display_cell(
                        &selected,
                        area.width.saturating_sub(11) as usize,
                    ),
                    Style::default().fg(MUTED_TEXT),
                ),
            ]),
            Line::from(Span::styled(
                format!("{selected_label} · {}", app.lists.len()),
                Style::default().fg(MUTED_TEXT),
            )),
        ];
        let inner = profile_area.inner(Margin {
            vertical: 0,
            horizontal: 1,
        });
        let text_area = if app.profile_image.is_some() && inner.width >= 14 && inner.height >= 3 {
            let image_width = inner.height.clamp(4, 8).min(inner.width.saturating_sub(8));
            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(image_width),
                    Constraint::Length(2),
                    Constraint::Min(6),
                ])
                .split(inner);
            if let Some(profile_image) = app.profile_image.as_mut() {
                frame.render_stateful_widget(
                    StatefulImage::default().resize(Resize::Fit(Some(FilterType::Lanczos3))),
                    chunks[0],
                    &mut profile_image.protocol,
                );
            }
            chunks[2]
        } else {
            inner
        };
        frame.render_widget(
            Paragraph::new(info)
                .style(Style::default().fg(Color::Reset))
                .wrap(Wrap { trim: true }),
            text_area,
        );
    }

    let panel_rows = list_panel_rows(&app.lists);
    let selected_row = selected_list_panel_row(&panel_rows, app.selected_list);
    let visible_rows = list_area.height as usize;
    app.list_scroll = scroll_to_visible(app.list_scroll, selected_row, visible_rows);
    let start = app.list_scroll.min(panel_rows.len());
    let end = start.saturating_add(visible_rows).min(panel_rows.len());

    let mut icon_targets: Vec<(String, Rect)> = Vec::new();
    let mut list_items: Vec<TuiListItem> = Vec::new();
    for (row_idx, panel_row) in panel_rows.iter().enumerate().take(end).skip(start) {
        if panel_row.list_index.is_none() {
            let indent = "  ".repeat(panel_row.depth);
            let folder_asset = "folder2";
            let use_image_icon = list_icon_image_enabled(
                app.inline_images_enabled,
                app.picker.protocol_type(),
                Some(folder_asset),
            );
            if use_image_icon {
                app.ensure_list_icon_background(folder_asset);
                icon_targets.push((
                    folder_asset.to_string(),
                    Rect::new(
                        list_area
                            .x
                            .saturating_add(3)
                            .saturating_add((panel_row.depth * 2) as u16),
                        list_area.y.saturating_add((row_idx - start) as u16),
                        2,
                        1,
                    ),
                ));
            }
            list_items.push(TuiListItem::new(Line::styled(
                format!("  {indent}▾ {}", panel_row.label),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            )));
            continue;
        }

        let idx = panel_row.list_index.unwrap_or(0);
        let list = &app.lists[idx];
        let raw_icon = list.icon.clone();
        let name = panel_row.label.clone();
        let total = list.item_count.unwrap_or(0);
        let done = list.done_count.unwrap_or(0);
        let is_archived = list.archived.unwrap_or(false);
        let row = list_area.y.saturating_add(1 + (row_idx - start) as u16);

        let icon_asset = list_icon_asset_name(raw_icon.as_deref())
            .filter(|asset| crate::bundled_icons::bootstrap_svg(asset).is_some());
        let use_image_icon = list_icon_image_enabled(
            app.inline_images_enabled,
            app.picker.protocol_type(),
            icon_asset.as_deref(),
        );
        if let Some(asset) = icon_asset.as_deref() {
            if use_image_icon {
                app.ensure_list_icon_background(asset);
                icon_targets.push((
                    asset.to_string(),
                    Rect::new(
                        list_area
                            .x
                            .saturating_add(3)
                            .saturating_add((panel_row.depth * 2) as u16),
                        row,
                        2,
                        1,
                    ),
                ));
            }
        }

        let icon = if use_image_icon {
            "  ".to_string()
        } else {
            list_icon_for_tui(raw_icon.as_deref())
        };
        let icon = if icon.is_empty() {
            "·".to_string()
        } else {
            icon
        };
        let indent = "  ".repeat(panel_row.depth);
        let trailing_base_x = list_area
            .x
            .saturating_add(7)
            .saturating_add(indent.chars().count() as u16)
            .saturating_add(name.chars().count() as u16);
        let mut trailing_cells = 0;
        let archive_marker = if is_archived {
            trailing_list_icon_marker(
                app,
                &mut icon_targets,
                ARCHIVED_LIST_ICON,
                row,
                trailing_base_x,
                &mut trailing_cells,
            )
        } else {
            String::default()
        };
        let open = (total - done).max(0);
        let marker = if idx == app.selected_list { "›" } else { " " };
        let icon = if icon.is_empty() {
            "·".to_string()
        } else {
            icon
        };
        let counts = if total == 0 {
            "–".to_string()
        } else {
            format!("{open}/{total}")
        };
        list_items.push(TuiListItem::new(Line::from(vec![
            Span::styled(
                format!("{marker} "),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{indent}{icon} {name}{archive_marker}"),
                if idx == app.selected_list {
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Rgb(218, 226, 235))
                },
            ),
            Span::styled(format!("  {counts}"), Style::default().fg(MUTED_TEXT)),
        ])));
    }

    let mut state = ListState::default();
    if !list_items.is_empty() {
        state.select(Some(selected_row.saturating_sub(start)));
    }

    let border_style = if app.focus == FocusPane::Lists {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(PANEL_BORDER)
    };

    let widget = TuiList::new(list_items)
        .block(
            Block::default()
                .borders(Borders::RIGHT)
                .border_style(border_style),
        )
        .highlight_style(
            Style::default()
                .bg(SELECTED_BG)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("");

    frame.render_stateful_widget(widget, list_area, &mut state);
    for (icon, rect) in icon_targets {
        if let Some(protocol) = app.list_icon_images.get(&icon) {
            frame.render_widget(TuiImage::new(protocol).allow_clipping(true), rect);
        }
    }
}

fn list_panel_layout(area: Rect) -> std::rc::Rc<[Rect]> {
    Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(profile_panel_height()),
            Constraint::Min(6),
        ])
        .split(area)
}

fn profile_panel_height() -> u16 {
    5
}

fn list_panel_rows_area(area: Rect) -> Rect {
    if area.height >= 9 {
        list_panel_layout(area)[1]
    } else {
        area
    }
}

fn item_rows_area(area: Rect) -> Rect {
    area.inner(Margin {
        vertical: 1,
        horizontal: 1,
    })
}

fn draw_list_mode(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let open = app
        .selected_list()
        .map(|list| list.item_count.unwrap_or(0) - list.done_count.unwrap_or(0));
    let heading = Line::from(vec![
        Span::styled(
            app.selected_list_name(),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {} · {}", tr("label-items"), open.unwrap_or(0)),
            Style::default().fg(MUTED_TEXT),
        ),
    ]);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(1)])
        .split(area);
    frame.render_widget(
        Paragraph::new(heading),
        chunks[0].inner(Margin {
            vertical: 0,
            horizontal: 1,
        }),
    );
    let (list_rect, detail_rect) = list_mode_layout(chunks[1]);

    let visible_rows = list_rect.height as usize;
    let visible_indices = app.visible_item_indices();
    let row_width = list_rect.width.saturating_sub(2) as usize;
    let layout = interaction::item_viewport_layout(
        &app.items,
        &visible_indices,
        app.selected_item,
        app.item_scroll,
        visible_rows,
        row_width,
    );
    app.item_scroll = layout.start;
    let mut rows = Vec::new();
    let mut used_height = 0;
    for wrapped in &layout.rows {
        let item_idx = wrapped.item_index;
        let item = &app.items[item_idx];
        let selected = item_idx == app.selected_item;
        let done = item.is_done.unwrap_or(false);
        let status = if done { "✓" } else { " " };
        let marker = if selected { "›" } else { " " };
        let mut spans = vec![
            Span::styled(
                format!("{marker} "),
                Style::default().fg(if selected { ACCENT } else { PANEL_BORDER }),
            ),
            Span::styled(
                format!("[{status}] "),
                Style::default().fg(if done { STATUS_COLOR } else { MUTED_TEXT }),
            ),
            Span::styled(
                item.text.clone(),
                Style::default().fg(if done {
                    MUTED_TEXT
                } else if selected {
                    Color::White
                } else {
                    Color::Rgb(223, 231, 240)
                }),
            ),
        ];
        if item.id < 0 {
            spans.push(Span::styled(
                format!("  {}", tr("tui-saving")),
                Style::default().fg(STATUS_COLOR),
            ));
        }
        if let Some(metadata) = item_metadata_text(item) {
            spans.push(Span::styled(
                format!("  {metadata}"),
                Style::default().fg(if item.priority.as_deref() == Some("high") {
                    Color::Rgb(255, 186, 126)
                } else {
                    MUTED_TEXT
                }),
            ));
        }
        let line = Line::from(spans);
        let lines = interaction::wrap_display_lines(&line.to_string(), row_width);
        used_height += lines.len();
        if used_height > visible_rows && !rows.is_empty() {
            break;
        }
        rows.push(TuiListItem::new(Text::from(vec![line])));
    }

    if rows.is_empty() {
        rows.push(TuiListItem::new(item_placeholder(app)));
    }

    let mut state = ListState::default();
    if !visible_indices.is_empty() {
        state.select(Some(layout.selected_position.saturating_sub(layout.start)));
    }

    let border_style = if app.focus == FocusPane::Items {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(PANEL_BORDER)
    };

    let list_widget = TuiList::new(rows)
        .block(
            Block::default()
                .borders(Borders::NONE)
                .border_style(border_style),
        )
        .highlight_style(
            Style::default()
                .bg(SELECTED_BG)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("");
    frame.render_stateful_widget(list_widget, list_rect, &mut state);

    draw_item_detail(frame, app, detail_rect);
}

fn build_item_editor_body(
    editor: &EditorState,
    text: &str,
    due_date: &str,
    progress: &str,
    current_progress: &str,
) -> Result<Map<String, Value>, String> {
    let mut body = Map::new();
    body.insert("text".to_string(), Value::String(text.to_string()));
    body.insert("due_date".to_string(), Value::String(due_date.to_string()));
    body.insert(
        "due_time".to_string(),
        Value::String(editor.due_time.trim().to_string()),
    );
    body.insert(
        "planned_date".to_string(),
        Value::String(editor.planned_date.trim().to_string()),
    );
    body.insert(
        "planned_time".to_string(),
        Value::String(editor.planned_time.trim().to_string()),
    );
    insert_editor_reminder_fields(editor, &mut body)?;
    insert_editor_repeat_fields(editor, &mut body)?;
    body.insert(
        "priority".to_string(),
        Value::String(crate::cli::parse_priority(&editor.priority)?),
    );
    body.insert("tags".to_string(), tags_value(&editor.tags));
    body.insert(
        "assigned_to".to_string(),
        Value::Array(
            parse_i64_csv(&editor.assignees)
                .into_iter()
                .map(Value::from)
                .collect(),
        ),
    );
    body.insert(
        "color".to_string(),
        Value::String(editor.color.trim().to_string()),
    );
    if editor.parent.trim().is_empty() {
        body.insert("parent_item_id".to_string(), Value::Null);
    } else if let Ok(parent) = editor.parent.trim().parse::<i64>() {
        body.insert("parent_item_id".to_string(), Value::from(parent));
    } else {
        return Err(tr("tui-input-invalid"));
    }
    if editor.mode == EditorMode::Create || current_progress != progress {
        body.insert("progress".to_string(), Value::String(progress.to_string()));
    }
    insert_editor_habit_fields(editor, &mut body);
    insert_editor_health_fields(editor, &mut body)?;
    body.insert(
        "notes".to_string(),
        Value::String(editor.notes.trim().to_string()),
    );
    Ok(body)
}

fn insert_editor_reminder_fields(
    editor: &EditorState,
    body: &mut Map<String, Value>,
) -> Result<(), String> {
    let reminder = parse_editor_bool_input(&editor.reminder);
    let reminder_time = editor.reminder_time.trim();
    let reminder_offsets = parse_i64_csv(&editor.reminder_offsets);
    let days_before = optional_editor_i64(&editor.reminder_days_before)?;
    let travel_time_minutes = optional_editor_i64(&editor.travel_time_minutes)?;
    if let Some(reminder) = reminder.or_else(|| {
        (editor_reminder_details_provided(reminder_time, &reminder_offsets)
            || days_before.is_some())
        .then_some(true)
    }) {
        body.insert("reminder".to_string(), Value::Bool(reminder));
    }
    body.insert(
        "reminder_time".to_string(),
        Value::String(reminder_time.to_string()),
    );
    body.insert(
        "reminder_offsets".to_string(),
        Value::Array(reminder_offsets.into_iter().map(Value::from).collect()),
    );
    body.insert(
        "reminder_days_before".to_string(),
        days_before.map_or(Value::Null, Value::from),
    );
    body.insert(
        "travel_time_minutes".to_string(),
        travel_time_minutes.map_or(Value::Null, Value::from),
    );
    Ok(())
}

fn optional_editor_i64(value: &str) -> Result<Option<i64>, String> {
    let value = value.trim();
    if value.is_empty() {
        Ok(None)
    } else {
        value
            .parse::<i64>()
            .map(Some)
            .map_err(|_| tr("tui-input-invalid"))
    }
}

fn insert_editor_repeat_fields(
    editor: &EditorState,
    body: &mut Map<String, Value>,
) -> Result<(), String> {
    let repeat_type = editor.repeat_type.trim().to_ascii_lowercase();
    if repeat_type.is_empty() {
        return Ok(());
    }
    if matches!(repeat_type.as_str(), "none" | "null") {
        body.insert("repeat_type".to_string(), Value::Null);
        return Ok(());
    }
    if !matches!(repeat_type.as_str(), "weekly" | "interval" | "cron") {
        return Err(tr("tui-repeat-invalid"));
    }
    body.insert(
        "repeat_type".to_string(),
        Value::String(repeat_type.clone()),
    );
    match repeat_type.as_str() {
        "weekly" => {
            let days = parse_i64_csv(&editor.repeat_days);
            if days.is_empty() || days.iter().any(|day| !(0..=6).contains(day)) {
                return Err(tr("tui-repeat-days-invalid"));
            }
            body.insert(
                "repeat_days".to_string(),
                Value::Array(days.into_iter().map(Value::from).collect()),
            );
        }
        "interval" => {
            let interval = optional_editor_i64(&editor.repeat_interval_value)?.unwrap_or(1);
            if interval < 1 {
                return Err(tr("tui-repeat-interval-invalid"));
            }
            let unit = editor.repeat_interval_unit.trim().to_ascii_lowercase();
            let unit = if unit.is_empty() {
                "day".to_string()
            } else {
                unit
            };
            if !matches!(unit.as_str(), "day" | "week" | "month") {
                return Err(tr("tui-repeat-unit-invalid"));
            }
            body.insert("repeat_interval_value".to_string(), Value::from(interval));
            body.insert("repeat_interval_unit".to_string(), Value::String(unit));
        }
        "cron" => {
            let expression = editor.repeat_cron.trim();
            if expression.is_empty() {
                return Err(tr("tui-repeat-cron-required"));
            }
            body.insert(
                "repeat_cron".to_string(),
                Value::String(expression.to_string()),
            );
        }
        _ => unreachable!(),
    }
    for (field, value) in [
        ("repeat_start_date", &editor.repeat_start_date),
        ("repeat_end_date", &editor.repeat_end_date),
    ] {
        let value = value.trim();
        if !valid_due_date_input(value) {
            return Err(tr("tui-repeat-date-invalid"));
        }
        body.insert(field.to_string(), Value::String(value.to_string()));
    }
    Ok(())
}

fn insert_editor_habit_fields(editor: &EditorState, body: &mut Map<String, Value>) {
    let Some(habit) = parse_editor_bool_input(&editor.habit) else {
        return;
    };
    body.insert("is_habit".to_string(), Value::Bool(habit));
    if !habit || !editor.repeat_type.trim().is_empty() {
        return;
    }
    body.insert("repeat_type".to_string(), Value::String("interval".into()));
    body.insert("repeat_interval_value".to_string(), Value::from(1));
    body.insert(
        "repeat_interval_unit".to_string(),
        Value::String("day".into()),
    );
}

fn insert_editor_health_fields(
    editor: &EditorState,
    body: &mut Map<String, Value>,
) -> Result<(), String> {
    let health_metric = editor.health_metric.trim();
    let health_threshold = editor.health_threshold.trim();
    let health_workout_type = editor.health_workout_type.trim();
    let health_threshold = if health_threshold.is_empty() {
        None
    } else {
        Some(
            health_threshold
                .parse::<f64>()
                .map_err(|_| tr("cli-health-threshold-positive"))?,
        )
    };
    let health_goal = parse_health_goal_parts(
        (!health_metric.is_empty()).then(|| health_metric.to_string()),
        health_threshold,
        (!health_workout_type.is_empty()).then(|| health_workout_type.to_string()),
    )?;
    if let Some(goal) = health_goal {
        body.insert(
            "health_goal".to_string(),
            serde_json::to_value(goal).map_err(stringify_error)?,
        );
    } else if editor.mode == EditorMode::Edit {
        body.insert("health_goal".to_string(), Value::Null);
    }
    Ok(())
}

fn draw_item_detail_image(
    frame: &mut Frame<'_>,
    app: &mut App,
    area: Rect,
    item: Option<&ListItem>,
) -> (Rect, bool, Option<String>) {
    let image_source = item
        .and_then(App::selected_image_source)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    if image_source.is_some() && app.inline_images_enabled {
        app.refresh_selected_image_background();
    }

    let has_detail_image = image_source.as_ref().is_some_and(|source| {
        app.detail_image
            .as_ref()
            .is_some_and(|state| state.source == *source)
    });

    let detail_areas = if has_detail_image && area.height >= 12 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length((area.height * 4) / 5),
                Constraint::Min(4),
            ])
            .split(area);
        (Some(chunks[0]), chunks[1])
    } else {
        (None, area)
    };

    if let Some(image_area) = detail_areas.0 {
        let image_block = Block::default()
            .borders(Borders::ALL)
            .title(tr("label-image"));
        frame.render_widget(image_block, image_area);
        let inner = image_area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });

        if let Some(image_state) = app.detail_image.as_mut() {
            let image_widget =
                StatefulImage::default().resize(Resize::Fit(Some(FilterType::Lanczos3)));
            frame.render_stateful_widget(image_widget, inner, &mut image_state.protocol);
        }
    }
    (detail_areas.1, has_detail_image, image_source)
}

fn draw_item_detail(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let item = app.selected_item().cloned();
    let (text_area, has_detail_image, image_source) =
        draw_item_detail_image(frame, app, area, item.as_ref());
    let mut lines: Vec<Line<'static>> = Vec::new();

    if let Some(item) = item.as_ref() {
        lines.push(Line::styled(
            item.text.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::from(format!(
            "{}: {}",
            tr("label-state").trim_end_matches(':'),
            item.progress
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or("-")
        )));
        lines.push(Line::from(format!(
            "{}: {}",
            tr("label-due").trim_end_matches(':'),
            date_with_time_display(item.due_date.as_deref(), item.due_time.as_deref())
        )));
        if item.planned_date.is_some() {
            lines.push(Line::from(format!(
                "{}: {}",
                tr("label-planned").trim_end_matches(':'),
                date_with_time_display(item.planned_date.as_deref(), item.planned_time.as_deref())
            )));
        }
        if let Some(repeat) = item
            .repeat_label
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            lines.push(Line::from(format!(
                "{}: {repeat}",
                tr("label-repeat").trim_end_matches(':')
            )));
        }
        if let Some(reminder) = item.reminder {
            let state = if reminder {
                tr("label-on")
            } else {
                tr("label-off")
            };
            lines.push(Line::from(format!(
                "{}: {state}",
                tr("label-reminder").trim_end_matches(':')
            )));
            if reminder {
                if let Some(time) = item
                    .reminder_time
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    lines.push(Line::from(format!(
                        "{}: {time}",
                        tr("label-reminder-time").trim_end_matches(':')
                    )));
                }
                if let Some(offsets) = item
                    .reminder_offsets
                    .as_ref()
                    .filter(|offsets| !offsets.is_empty())
                {
                    lines.push(Line::from(format!(
                        "{}: {}",
                        tr("label-reminder-offsets").trim_end_matches(':'),
                        reminder_offsets_display(offsets)
                    )));
                }
            }
        }
        if let Some(minutes) = item.travel_time_minutes.filter(|minutes| *minutes > 0) {
            lines.push(Line::from(format!(
                "{}: {minutes} min",
                tr("label-travel-time").trim_end_matches(':')
            )));
        }
        if item.is_habit == Some(true) {
            lines.push(Line::from(format!(
                "{}: {}",
                tr("label-habit").trim_end_matches(':'),
                tr("label-on")
            )));
        }
        if let Some(goal) = item.health_goal.as_ref() {
            let mut label = goal.display_label();
            if let Some(value) = item.health_last_value {
                label = format!("{label} ({value})");
            }
            lines.push(Line::from(format!(
                "{}: {label}",
                tr("label-health-goal").trim_end_matches(':')
            )));
        }
        if let Some(priority) = item
            .priority
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            lines.push(Line::from(format!("!: {priority}")));
        }
        if let Some(tags) = item.tags.as_ref().filter(|tags| !tags.is_empty()) {
            lines.push(Line::from(format!(
                "{} {}",
                tr("label-tags").trim_end_matches(':'),
                tags.join(", ")
            )));
        }
        if has_detail_image || image_source.is_some() || app.detail_image_note.is_some() {
            let image_value = if has_detail_image {
                tr("tui-image-state-inline")
            } else if let Some(note) = app.detail_image_note.as_deref() {
                note.to_string()
            } else {
                tr("tui-image-state-available")
            };
            lines.push(Line::from(format!(
                "{}: {image_value}",
                tr("label-image").trim_end_matches(':')
            )));
        }
        if let Some(notes) = item
            .notes
            .as_deref()
            .map(note_text_for_display)
            .filter(|v| !v.is_empty())
        {
            lines.push(Line::from(tr("label-notes")));
            lines.push(Line::from(notes));
        }
        let comments = app.comments_cache.get(&item.id);
        let comment_count =
            comments.map_or_else(|| item.comment_count.unwrap_or(0) as usize, Vec::len);
        lines.push(Line::from(format!(
            "{} {}",
            tr("label-comments").trim_end_matches(':'),
            comment_count
        )));
        if let Some(comments) = comments {
            for comment in comments.iter().rev().take(3).rev() {
                let author = comment
                    .user_name
                    .as_deref()
                    .or(comment.user_email.as_deref())
                    .unwrap_or("?");
                let text = comment.text.as_deref().unwrap_or("");
                lines.push(Line::from(format!("- {author}: {text}")));
            }
        }
        if let Some(previews) = app.link_previews.get(&item_preview_owner(item.id)) {
            if !previews.is_empty() {
                lines.push(Line::from(""));
                lines.push(Line::styled(
                    tr("link-preview-section"),
                    Style::default().add_modifier(Modifier::BOLD),
                ));
                lines.extend(link_preview_lines(previews, app.selected_link_preview));
            }
        }
    } else {
        lines.push(Line::from(item_placeholder(app)));
    }

    let mut rich_lines = Vec::new();
    rich_lines.extend(lines);
    let inner = text_area.inner(Margin {
        vertical: 0,
        horizontal: 1,
    });
    let widget = Paragraph::new(rich_lines)
        .wrap(Wrap { trim: true })
        .scroll((app.detail_scroll, 0));
    frame.render_widget(widget, inner);
}

fn merge_list_json(list: &mut ShoppingList, value: &Value) {
    let Some(object) = value.as_object() else {
        return;
    };
    if let Some(name) = object.get("name").and_then(Value::as_str) {
        list.name = name.to_string();
    }
    if let Some(icon) = object.get("icon").and_then(Value::as_str) {
        list.icon = Some(icon.to_string());
    }
    if let Some(color) = object.get("color").and_then(Value::as_str) {
        list.color = Some(color.to_string());
    }
    if let Some(view_mode) = object.get("view_mode").and_then(Value::as_str) {
        list.view_mode = Some(view_mode.to_string());
    }
    if let Some(folder_id) = object.get("folder_id") {
        list.folder_id = folder_id.as_i64();
    }
    if let Some(folder_name) = object.get("folder_name").and_then(Value::as_str) {
        list.folder_name = Some(folder_name.to_string());
    }
    if let Some(archived) = object.get("archived").and_then(Value::as_bool) {
        list.archived = Some(archived);
    }
    if let Some(mode) = object.get("archive_mode").and_then(Value::as_str) {
        list.archive_mode = Some(mode.to_string());
    }
    if let Some(states) = object.get("states") {
        list.states = serde_json::from_value(states.clone()).ok();
    }
    if let Some(list_type) = object.get("list_type").and_then(Value::as_str) {
        list.list_type = Some(list_type.to_string());
    }
}

fn item_metadata_text(item: &ListItem) -> Option<String> {
    let mut metadata = Vec::new();
    if let Some(priority) = item
        .priority
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        metadata.push(format!("!{priority}"));
    }
    if let Some(due) = item
        .due_date
        .as_deref()
        .and_then(|value| value.get(5..10))
        .filter(|value| !value.is_empty())
    {
        metadata.push(due.to_string());
    }
    if has_image(item) {
        metadata.push("img".to_string());
    }
    (!metadata.is_empty()).then(|| metadata.join(" · "))
}

fn draw_kanban_mode(frame: &mut Frame<'_>, app: &App, area: Rect) {
    if app.items.is_empty() {
        draw_item_placeholder(frame, app, area, tr("view-board"));
        return;
    }

    let (columns, buckets) = app.kanban_buckets();
    if columns.is_empty() {
        return;
    }

    let selected_column = buckets
        .iter()
        .position(|bucket| bucket.contains(&app.selected_item));
    let selected_column_index = selected_column.unwrap_or(0);
    let (start_col, visible_count) =
        kanban_visible_range(area, columns.len(), selected_column_index);
    let chunks = kanban_chunks(area, visible_count);

    for (local_idx, chunk) in chunks.iter().enumerate().take(visible_count) {
        let col_idx = start_col + local_idx;
        let column = &columns[col_idx];
        let max_rows = chunk.height.saturating_sub(2) as usize;
        let total = buckets[col_idx].len();
        let selected_in_column = selected_column == Some(col_idx);
        let (start, item_count, show_top, show_bottom) =
            kanban_window(&buckets[col_idx], app.selected_item, max_rows);
        let end = start.saturating_add(item_count).min(total);

        let mut lines = Vec::new();
        if show_top {
            lines.push(Line::from(format!("↑{}", start)));
        }
        for item_index in buckets[col_idx].iter().skip(start).take(item_count) {
            let item = &app.items[*item_index];
            if *item_index == app.selected_item {
                lines.push(Line::styled(
                    format!(">> {}", kanban_card_text(item)),
                    Style::default()
                        .fg(Color::White)
                        .bg(SELECTED_BG)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                lines.push(Line::styled(
                    format!("   {}", kanban_card_text(item)),
                    Style::default().fg(MUTED_TEXT),
                ));
            }
        }
        if show_bottom {
            lines.push(Line::from(format!("↓{}", total - end)));
        }
        if lines.is_empty() {
            lines.push(Line::from("-"));
        }

        let border_style =
            if app.kanban_drag_item.is_some() && app.kanban_drag_target_column == Some(col_idx) {
                Style::default()
                    .fg(DRAG_TARGET_COLOR)
                    .add_modifier(Modifier::BOLD)
            } else if selected_in_column {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };

        let widget = Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style)
                    .title(format!(
                        "{}{}{} ({})",
                        if local_idx == 0 && start_col > 0 {
                            "← "
                        } else {
                            ""
                        },
                        column.name,
                        if local_idx + 1 == visible_count
                            && start_col + visible_count < columns.len()
                        {
                            " →"
                        } else {
                            ""
                        },
                        buckets[col_idx].len()
                    )),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(widget, *chunk);
    }
}

fn draw_calendar_mode(frame: &mut Frame<'_>, app: &App, area: Rect) {
    if app.items.is_empty() {
        draw_item_placeholder(frame, app, area, tr("view-calendar"));
        return;
    }

    let CalendarLayout {
        title,
        month_title,
        agenda_title,
        month_area,
        agenda_area,
        month_lines,
        agenda_lines,
        ..
    } = app.calendar_layout(area);
    let border_style = if app.focus == FocusPane::Items {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(PANEL_BORDER)
    };
    let calendar_dragging = app.calendar_drag_started && app.calendar_drag_item.is_some();
    let month_border_style = if calendar_dragging && app.calendar_drag_target_date.is_some() {
        Style::default()
            .fg(DRAG_TARGET_COLOR)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let agenda_border_style = if calendar_dragging && app.calendar_drag_target_date.is_none() {
        Style::default()
            .fg(DRAG_TARGET_COLOR)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(title)
            .border_style(border_style),
        area,
    );

    if month_area.width >= 2 && month_area.height >= 2 {
        frame.render_widget(
            Paragraph::new(month_lines).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(month_border_style)
                    .title(month_title),
            ),
            month_area,
        );
    }

    if agenda_area.width >= 2 && agenda_area.height >= 2 {
        frame.render_widget(
            Paragraph::new(agenda_lines)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(agenda_border_style)
                        .title(agenda_title),
                )
                .wrap(Wrap { trim: true }),
            agenda_area,
        );
    }
}

fn item_placeholder(app: &App) -> String {
    if app.loading_items_for == app.selected_list_id() {
        tr_args(
            "tui-items-loading",
            &[("list", app.selected_list_display_name())],
        )
    } else {
        tr("output-no-items")
    }
}

fn draw_item_placeholder(frame: &mut Frame<'_>, app: &App, area: Rect, title: String) {
    let widget = Paragraph::new(item_placeholder(app))
        .alignment(Alignment::Center)
        .block(Block::default().borders(Borders::ALL).title(title));
    frame.render_widget(widget, area);
}

fn palette_button_rect(area: Rect) -> Rect {
    let inner = area.inner(Margin {
        vertical: 1,
        horizontal: 1,
    });
    if inner.width < 38 {
        return Rect::default();
    }
    Rect::new(
        inner.x + inner.width.saturating_sub(15),
        inner.y,
        15.min(inner.width),
        1,
    )
}

fn draw_footer(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let inner = area.inner(Margin {
        vertical: 0,
        horizontal: 1,
    });
    frame.render_widget(
        Paragraph::new("─".repeat(inner.width as usize)).style(Style::default().fg(PANEL_BORDER)),
        inner,
    );
    frame.render_widget(
        Paragraph::new(format!(
            " {}P {} ",
            platform_control_label(),
            tr("tui-palette-title")
        ))
        .style(Style::default().fg(Color::White).bg(SURFACE_BG)),
        palette_button_rect(area),
    );

    for (action, rect) in footer_buttons(area, &app.key_bindings) {
        let widget = Paragraph::new(format!(" {} ", action_chip_text(action, &app.key_bindings)))
            .style(if action == FooterAction::Add {
                Style::default().fg(Color::White).bg(SELECTED_BG)
            } else {
                Style::default().fg(ACCENT).bg(SURFACE_BG)
            });
        frame.render_widget(widget, rect);
    }

    if let Some(status) = app.status.as_ref() {
        let status_widget = Paragraph::new(status.clone()).style(
            Style::default()
                .fg(STATUS_COLOR)
                .add_modifier(Modifier::BOLD),
        );
        let inner = area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let status_area = Rect::new(
            inner.x,
            inner.y.saturating_add(inner.height.saturating_sub(1)),
            inner.width,
            1,
        );
        frame.render_widget(status_widget, status_area);
    }
}

fn action_chip_text(action: FooterAction, key_bindings: &KeyBindings) -> String {
    format!(
        " {} {}",
        key_bindings.label_for(action),
        action.chip_label()
    )
}

fn draw_beta_consent_overlay(frame: &mut Frame<'_>, app: &mut App) {
    let layout = beta_consent_layout(frame.area());
    frame.render_widget(Clear, layout.outer);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(tr("tui-beta-consent-title"))
            .border_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
        layout.outer,
    );

    let profile_text = app
        .profile_name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| tr("common-unknown"));
    let body = vec![
        Line::styled(profile_text, Style::default().add_modifier(Modifier::BOLD)),
        Line::from(""),
        Line::from(tr("cli-interactive-beta-notice")),
        Line::from(""),
        Line::from(tr("tui-beta-consent-body")),
    ];
    let mut text_area = layout.body;
    if app.profile_image.is_some() && layout.body.width >= 44 && layout.body.height >= 4 {
        let image_width = layout.body.height.saturating_mul(2).clamp(8, 16);
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(image_width),
                Constraint::Length(2),
                Constraint::Min(20),
            ])
            .split(layout.body);
        if let Some(profile_image) = app.profile_image.as_mut() {
            frame.render_stateful_widget(
                StatefulImage::default().resize(Resize::Fit(Some(FilterType::Lanczos3))),
                chunks[0],
                &mut profile_image.protocol,
            );
        }
        text_area = chunks[2];
    }
    frame.render_widget(
        Paragraph::new(body)
            .alignment(if text_area == layout.body {
                Alignment::Center
            } else {
                Alignment::Left
            })
            .wrap(Wrap { trim: true })
            .style(Style::default().fg(Color::Reset)),
        text_area,
    );

    frame.render_widget(
        Paragraph::new(tr("tui-beta-consent-hint"))
            .alignment(Alignment::Center)
            .style(
                Style::default()
                    .fg(Color::Reset)
                    .add_modifier(Modifier::DIM),
            ),
        layout.hint,
    );

    let accept_label = format!("[Enter] {}", tr("tui-beta-consent-accept"));
    let decline_label = format!("[Esc] {}", tr("tui-beta-consent-decline"));
    frame.render_widget(
        Paragraph::new(accept_label)
            .alignment(Alignment::Center)
            .style(Style::default().fg(Color::White).bg(SAVE_BG)),
        layout.accept,
    );
    frame.render_widget(
        Paragraph::new(decline_label)
            .alignment(Alignment::Center)
            .style(Style::default().fg(Color::White).bg(CANCEL_BG)),
        layout.decline,
    );
}

fn draw_legal_consent_overlay(frame: &mut Frame<'_>, app: &App) {
    let layout = beta_consent_layout(frame.area());
    frame.render_widget(Clear, layout.outer);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(tr("tui-legal-consent-title"))
            .border_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
        layout.outer,
    );

    let docs = if app.legal_pending_docs.is_empty() {
        "-".to_string()
    } else {
        app.legal_pending_docs.join(", ")
    };
    let body = vec![
        Line::from(tr("tui-legal-consent-body")),
        Line::from(""),
        Line::from(tr_args("tui-legal-consent-pending", &[("docs", docs)])),
    ];
    frame.render_widget(
        Paragraph::new(body)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .style(Style::default().fg(Color::Reset)),
        layout.body,
    );

    let hint = if app.legal_accepting {
        tr("tui-legal-consent-submitting")
    } else {
        tr("tui-legal-consent-hint")
    };
    frame.render_widget(
        Paragraph::new(hint).alignment(Alignment::Center).style(
            Style::default()
                .fg(Color::Reset)
                .add_modifier(Modifier::DIM),
        ),
        layout.hint,
    );

    let accept_label = format!("[Enter] {}", tr("tui-legal-consent-accept"));
    let decline_label = format!("[Esc] {}", tr("tui-legal-consent-decline"));
    let accept_style = if app.legal_accepting {
        Style::default().fg(Color::White).bg(MUTED_TEXT)
    } else {
        Style::default().fg(Color::White).bg(SAVE_BG)
    };
    let decline_style = if app.legal_accepting {
        Style::default().fg(MUTED_TEXT)
    } else {
        Style::default().fg(Color::White).bg(CANCEL_BG)
    };
    frame.render_widget(
        Paragraph::new(accept_label)
            .alignment(Alignment::Center)
            .style(accept_style),
        layout.accept,
    );
    frame.render_widget(
        Paragraph::new(decline_label)
            .alignment(Alignment::Center)
            .style(decline_style),
        layout.decline,
    );
}

#[cfg(test)]
fn draw_editor(frame: &mut Frame<'_>, editor: &EditorState) {
    let area = frame.area();
    let layout = editor_layout(area);

    let fields = editor_fields(editor.mode);
    let step = editor_step_index(editor);

    frame.render_widget(Clear, layout.outer);
    let title = match editor.mode {
        EditorMode::Create => tr("label-items"),
        EditorMode::Edit => tr("label-changes"),
        EditorMode::Note => tr("label-notes"),
        EditorMode::Comment => tr("label-comments"),
        EditorMode::Filter => tr("label-text"),
        EditorMode::Attachment => tr("attachment-path"),
        EditorMode::QuickAdd => tr("tui-quick-add-title"),
        EditorMode::Palette => tr("tui-palette-title"),
        EditorMode::FolderName => tr("tui-folder-name-title"),
    };
    frame.render_widget(
        Block::default().borders(Borders::ALL).title(format!(
            "{} ({}/{})",
            title,
            step.saturating_add(1),
            fields.len()
        )),
        layout.outer,
    );

    let mut progress = String::default();
    for (index, _) in fields.iter().enumerate() {
        if index > 0 {
            progress.push(' ');
        }
        if index == step {
            progress.push('●');
        } else {
            progress.push('○');
        }
    }
    let progress_text = format!(
        "{} {}/{}  {}",
        tr("tui-editor-step"),
        step.saturating_add(1),
        fields.len(),
        progress
    );
    frame.render_widget(
        Paragraph::new(progress_text)
            .style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
            .alignment(Alignment::Center),
        layout.progress,
    );
    render_editor_field(frame, layout.field, editor.active_field, editor);
    let hint = if editor.mode == EditorMode::Note {
        tr("tui-note-editor-hint")
    } else {
        format!(
            "{}  ·  ← →  ·  [^S]  ·  [⎋]",
            editor_field_hint(editor.active_field, editor.mode).trim_end_matches(':')
        )
    };
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().fg(MUTED_TEXT)),
        layout.hint,
    );

    let save_style = Style::default().fg(Color::White).bg(SAVE_BG);
    let cancel_style = Style::default().fg(Color::White).bg(CANCEL_BG);
    let nav_style = Style::default().fg(Color::White).bg(SELECTED_BG);
    frame.render_widget(Paragraph::new(" [←] ").style(nav_style), layout.prev);
    frame.render_widget(Paragraph::new(" [→] ").style(nav_style), layout.next);
    frame.render_widget(Paragraph::new(" [✓] ").style(save_style), layout.save);
    frame.render_widget(Paragraph::new(" [✕] ").style(cancel_style), layout.cancel);
}

fn draw_help_overlay(frame: &mut Frame<'_>, scroll: u16) {
    let area = frame.area();
    let (popup, inner) = centered_popup(area, 54, 92, 18, 28);

    frame.render_widget(Clear, popup);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(tr("tui-help-title"))
            .border_style(Style::default().fg(ACCENT)),
        popup,
    );

    let text = vec![
        Line::from(vec![Span::styled(
            tr("tui-help-navigation"),
            Style::default().add_modifier(Modifier::BOLD),
        )]),
        Line::from(tr("tui-help-nav-1")),
        Line::from(tr("tui-help-nav-2")),
        Line::from(tr("tui-help-nav-3")),
        Line::from(tr("tui-help-nav-4")),
        Line::from(tr("tui-help-nav-5")),
        Line::from(""),
        Line::from(vec![Span::styled(
            tr("tui-help-calendar"),
            Style::default().add_modifier(Modifier::BOLD),
        )]),
        Line::from(tr("tui-help-calendar-1")),
        Line::from(tr("tui-help-calendar-2")),
        Line::from(tr("tui-help-calendar-3")),
        Line::from(""),
        Line::from(vec![Span::styled(
            tr("tui-help-actions"),
            Style::default().add_modifier(Modifier::BOLD),
        )]),
        Line::from(tr("tui-help-actions-1")),
        Line::from(tr("tui-help-actions-2")),
        Line::from(tr("tui-help-actions-3")),
        Line::from(tr("tui-help-actions-4")),
        Line::from(tr("tui-help-list-settings")),
        Line::from(tr("tui-help-actions-5")),
        Line::from(tr("tui-help-note-links")),
        Line::from(""),
        Line::from(vec![Span::styled(
            tr("tui-help-editor"),
            Style::default().add_modifier(Modifier::BOLD),
        )]),
        Line::from(tr("tui-help-editor-1")),
        Line::from(tr("tui-help-editor-2")),
        Line::from(tr("tui-help-editor-3")),
        Line::from(tr("tui-help-editor-4")),
        Line::from(""),
        Line::from(tr("tui-help-close")),
    ];

    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: true })
            .scroll((scroll, 0))
            .style(Style::default().fg(MUTED_TEXT)),
        inner,
    );
}

#[cfg(test)]
fn render_editor_field(
    frame: &mut Frame<'_>,
    rect: Rect,
    field: EditorField,
    editor: &EditorState,
) {
    let value = editor_field_value(editor, field);

    let label = field.label();
    let active = field == editor.active_field;
    let border_style = if active {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(MUTED_TEXT)
    };
    let text_style = if active {
        Style::default().fg(Color::White).bg(SELECTED_BG)
    } else {
        Style::default()
    };
    let text = if value.trim().is_empty() {
        "—".to_string()
    } else {
        value.to_string()
    };
    let widget = Paragraph::new(text)
        .style(text_style)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style)
                .title(label.trim_end_matches(':')),
        )
        .wrap(Wrap {
            trim: editor.mode != EditorMode::Note,
        });
    frame.render_widget(widget, rect);
}

fn rect_contains(rect: Rect, x: u16, y: u16) -> bool {
    x >= rect.x
        && x < rect.x.saturating_add(rect.width)
        && y >= rect.y
        && y < rect.y.saturating_add(rect.height)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ImageProtocolPreference {
    Off,
    Auto,
    Forced(ProtocolType),
}

impl ImageProtocolPreference {
    fn shows_inline_images(self) -> bool {
        !matches!(self, Self::Off)
    }
}

pub(crate) fn image_protocol_preference() -> ImageProtocolPreference {
    if let Ok(raw) = std::env::var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV) {
        let value = raw.trim().to_ascii_lowercase();
        return match value.as_str() {
            "off" | "none" | "disabled" | "0" => ImageProtocolPreference::Off,
            "auto" | "" => ImageProtocolPreference::Auto,
            "kitty" => ImageProtocolPreference::Forced(ProtocolType::Kitty),
            "sixel" => ImageProtocolPreference::Forced(ProtocolType::Sixel),
            "iterm2" | "iterm" | "imgcat" => ImageProtocolPreference::Forced(ProtocolType::Iterm2),
            "halfblocks" | "text" | "ascii" => {
                ImageProtocolPreference::Forced(ProtocolType::Halfblocks)
            }
            _ => ImageProtocolPreference::Auto,
        };
    }

    if std::env::var(KRAMLI_TUI_IMAGES_ENV).is_ok_and(|value| value == "0") {
        return ImageProtocolPreference::Off;
    }

    ImageProtocolPreference::Auto
}

pub(crate) fn autodetect_protocol_fallback() -> Option<ProtocolType> {
    let term = std::env::var(TERM_ENV)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let term_program = std::env::var(TERM_PROGRAM_ENV)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let lc_terminal = std::env::var(LC_TERMINAL_ENV)
        .unwrap_or_default()
        .to_ascii_lowercase();
    detected_protocol_from_env_values(
        &term,
        &term_program,
        &lc_terminal,
        std::env::var(KITTY_WINDOW_ID_ENV).is_ok(),
        std::env::var(ITERM_SESSION_ID_ENV).is_ok(),
        std::env::var(WT_SESSION_ENV).is_ok(),
    )
}

fn detected_protocol_from_env_values(
    term: &str,
    term_program: &str,
    lc_terminal: &str,
    has_kitty_window: bool,
    has_iterm_session: bool,
    has_windows_terminal: bool,
) -> Option<ProtocolType> {
    if terminal_mentions_any(&[term, term_program], &["alacritty"]) {
        return None;
    }
    if detected_kitty_protocol(term, term_program, has_kitty_window) {
        return Some(ProtocolType::Kitty);
    }
    if detected_sixel_protocol(term, term_program, has_windows_terminal) {
        return Some(ProtocolType::Sixel);
    }
    if detected_iterm_protocol(term, term_program, lc_terminal, has_iterm_session) {
        return Some(ProtocolType::Iterm2);
    }
    None
}

fn terminal_mentions_any(values: &[&str], needles: &[&str]) -> bool {
    values
        .iter()
        .any(|value| needles.iter().any(|needle| value.contains(needle)))
}

fn detected_kitty_protocol(term: &str, term_program: &str, has_kitty_window: bool) -> bool {
    has_kitty_window
        || terminal_mentions_any(&[term, term_program], &["kitty", "ghostty", "konsole"])
}

fn detected_sixel_protocol(term: &str, term_program: &str, has_windows_terminal: bool) -> bool {
    has_windows_terminal
        || term.contains("sixel")
        || terminal_mentions_any(&[term, term_program], &["foot", "blackbox"])
        || term.contains("zellij")
}

fn detected_iterm_protocol(
    term: &str,
    term_program: &str,
    lc_terminal: &str,
    has_iterm_session: bool,
) -> bool {
    has_iterm_session
        || lc_terminal.contains("iterm")
        || terminal_mentions_any(
            &[term, term_program],
            &[
                "iterm", "wezterm", "warp", "tabby", "vscode", "bobcat", "rio",
            ],
        )
}

fn build_image_picker(preference: ImageProtocolPreference) -> (Picker, bool) {
    match preference {
        ImageProtocolPreference::Off => (Picker::halfblocks(), false),
        ImageProtocolPreference::Auto => {
            if should_probe_terminal_images() {
                let mut picker =
                    Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
                if let Some(protocol) = env_override_for_probed_protocol(
                    picker.protocol_type(),
                    autodetect_protocol_fallback(),
                ) {
                    picker.set_protocol_type(protocol);
                }
                (picker, true)
            } else {
                // Probe can be skipped for known terminals, but inline images
                // should still work out of the box via halfblocks.
                (Picker::halfblocks(), true)
            }
        }
        ImageProtocolPreference::Forced(ProtocolType::Halfblocks) => (Picker::halfblocks(), true),
        ImageProtocolPreference::Forced(protocol) => {
            let mut picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
            picker.set_protocol_type(protocol);
            (picker, true)
        }
    }
}

fn env_override_for_probed_protocol(
    probed: ProtocolType,
    env_protocol: Option<ProtocolType>,
) -> Option<ProtocolType> {
    match (probed, env_protocol) {
        (ProtocolType::Halfblocks, Some(protocol)) => Some(protocol),
        (ProtocolType::Kitty, Some(ProtocolType::Iterm2)) => Some(ProtocolType::Iterm2),
        _ => None,
    }
}

fn should_probe_terminal_images() -> bool {
    if std::env::var(KRAMLI_TUI_IMAGES_ENV).is_ok_and(|value| value == "0") {
        return false;
    }
    if std::env::var(KRAMLI_TUI_IMAGES_ENV).is_ok_and(|value| value == "1") {
        return true;
    }

    let term = std::env::var(TERM_ENV)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let term_program = std::env::var(TERM_PROGRAM_ENV)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let lc_terminal = std::env::var(LC_TERMINAL_ENV)
        .unwrap_or_default()
        .to_ascii_lowercase();

    detected_protocol_from_env_values(
        &term,
        &term_program,
        &lc_terminal,
        std::env::var(KITTY_WINDOW_ID_ENV).is_ok(),
        std::env::var(ITERM_SESSION_ID_ENV).is_ok(),
        std::env::var(WT_SESSION_ENV).is_ok(),
    )
    .is_some()
}

fn profile_pending_legal_docs(profile: &Profile) -> Vec<String> {
    let mut docs = Vec::new();
    let pending = profile
        .legal
        .as_ref()
        .map_or(&[][..], |legal| legal.pending.as_slice());
    for doc in pending {
        if let Some(key) = doc
            .key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            push_unique_case_insensitive(&mut docs, key);
        }
    }
    docs
}

fn pending_legal_docs_from_value(value: &Value) -> Vec<String> {
    let mut docs = Vec::new();
    let pending = value
        .get("legal")
        .and_then(|legal| legal.get("pending"))
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for doc in pending {
        if let Some(key) = doc
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            push_unique_case_insensitive(&mut docs, key);
        }
    }
    docs
}

fn list_states_to_columns(states: Option<&[ApiListState]>) -> Vec<KanbanColumn> {
    let mut columns = Vec::new();
    if let Some(states) = states {
        for ApiListState { name, is_done, .. } in states {
            if let Some(name) = name
                .as_ref()
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
            {
                columns.push(KanbanColumn {
                    name: name.to_string(),
                    is_done: is_done.unwrap_or(false),
                });
            }
        }
    }
    normalize_kanban_columns(columns)
}

fn parse_state_config_columns(state_config: Option<&str>) -> Vec<KanbanColumn> {
    let Some(raw) = state_config
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Vec::new();
    };

    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(entries) = value.as_array() else {
        return Vec::new();
    };

    let mut columns = Vec::new();
    for entry in entries {
        match entry {
            Value::String(name) => {
                let name = name.trim();
                if !name.is_empty() {
                    columns.push(KanbanColumn {
                        name: name.to_string(),
                        is_done: false,
                    });
                }
            }
            Value::Object(map) => {
                let Some(name) = map
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                else {
                    continue;
                };
                let is_done = map
                    .get("is_done")
                    .or_else(|| map.get("isDone"))
                    .or_else(|| map.get("done"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                columns.push(KanbanColumn {
                    name: name.to_string(),
                    is_done,
                });
            }
            _ => {}
        }
    }

    normalize_kanban_columns(columns)
}

fn normalize_kanban_columns(columns: Vec<KanbanColumn>) -> Vec<KanbanColumn> {
    let mut deduped = Vec::new();
    for column in columns {
        if deduped
            .iter()
            .any(|existing: &KanbanColumn| existing.name.eq_ignore_ascii_case(&column.name))
        {
            continue;
        }
        deduped.push(column);
    }

    if !deduped.is_empty() && deduped.iter().all(|column| !column.is_done) {
        if let Some(last) = deduped.last_mut() {
            last.is_done = true;
        }
    }

    deduped
}

fn shifted_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    current
        .saturating_add_signed(delta)
        .min(len.saturating_sub(1))
}

fn wrapped_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let len_isize = len as isize;
    let current_isize = current.min(len.saturating_sub(1)) as isize;
    let wrapped = (current_isize + delta).rem_euclid(len_isize);
    wrapped as usize
}

fn push_unique_case_insensitive(target: &mut Vec<String>, value: &str) {
    if target.iter().any(|item| item.eq_ignore_ascii_case(value)) {
        return;
    }
    target.push(value.to_string());
}

fn cycle_suggestion_value(current: &str, suggestions: &[String], delta: isize) -> Option<String> {
    if delta == 0 || suggestions.is_empty() {
        return None;
    }

    let current = current.trim();
    if let Some(current_index) = suggestions
        .iter()
        .position(|value| value.eq_ignore_ascii_case(current))
    {
        let next_index = wrapped_index(current_index, delta.signum(), suggestions.len());
        return suggestions.get(next_index).cloned();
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

fn autocomplete_last_tag(raw: &str, suggestions: &[String], delta: isize) -> Option<String> {
    if delta == 0 || suggestions.is_empty() {
        return None;
    }

    let (prefix, tail) = if let Some((head, last)) = raw.rsplit_once(',') {
        (format!("{head},"), last)
    } else {
        (String::default(), raw)
    };

    let leading_ws = tail.chars().take_while(|ch| ch.is_whitespace()).count();
    let current_tag = tail.trim();
    let replacement = cycle_suggestion_value(current_tag, suggestions, delta)?;

    let spacer = if prefix.is_empty() {
        " ".repeat(leading_ws)
    } else if leading_ws == 0 {
        " ".to_string()
    } else {
        " ".repeat(leading_ws)
    };

    Some(format!("{prefix}{spacer}{replacement}"))
}

fn scroll_to_visible(scroll: usize, selected: usize, visible_rows: usize) -> usize {
    if visible_rows == 0 || selected < scroll {
        return selected;
    }
    let bottom = scroll.saturating_add(visible_rows);
    if selected >= bottom {
        selected.saturating_add(1).saturating_sub(visible_rows)
    } else {
        scroll
    }
}

fn next_kanban_selection(
    buckets: &[Vec<usize>],
    selected_item: usize,
    delta: isize,
) -> Option<usize> {
    let selected_column = buckets
        .iter()
        .position(|bucket| bucket.contains(&selected_item))
        .or_else(|| buckets.iter().position(|bucket| !bucket.is_empty()))?;
    let bucket = &buckets[selected_column];
    let current_row = bucket
        .iter()
        .position(|item_index| *item_index == selected_item)
        .unwrap_or(0);
    let next_row = shifted_index(current_row, delta, bucket.len());
    bucket.get(next_row).copied()
}

fn next_kanban_column_selection(
    buckets: &[Vec<usize>],
    selected_item: usize,
    delta: isize,
) -> Option<usize> {
    if delta == 0 || buckets.is_empty() {
        return Some(selected_item);
    }

    let selected_column = buckets
        .iter()
        .position(|bucket| bucket.contains(&selected_item))
        .or_else(|| buckets.iter().position(|bucket| !bucket.is_empty()))?;

    let current_row = buckets[selected_column]
        .iter()
        .position(|item_index| *item_index == selected_item)
        .unwrap_or(0);

    let step = delta.signum();
    let mut col = selected_column;
    loop {
        let next_col = shifted_index(col, step, buckets.len());
        if next_col == col {
            return None;
        }
        col = next_col;
        let bucket = &buckets[col];
        if bucket.is_empty() {
            continue;
        }
        let target_row = current_row.min(bucket.len().saturating_sub(1));
        return bucket.get(target_row).copied();
    }
}

fn stepped_kanban_selection(
    buckets: &[Vec<usize>],
    selected_item: usize,
    delta: isize,
) -> Option<usize> {
    if delta == 0 {
        return Some(selected_item);
    }

    let direction = if delta > 0 { 1 } else { -1 };
    let mut current = selected_item;
    let mut moved = false;
    for _ in 0..delta.unsigned_abs() {
        let Some(next) = next_kanban_selection(buckets, current, direction) else {
            break;
        };
        if next == current {
            break;
        }
        current = next;
        moved = true;
    }

    if moved {
        Some(current)
    } else {
        None
    }
}

fn stepped_kanban_selection_wrapped(
    buckets: &[Vec<usize>],
    selected_item: usize,
    delta: isize,
) -> Option<usize> {
    if delta == 0 {
        return Some(selected_item);
    }

    let selected_column = buckets
        .iter()
        .position(|bucket| bucket.contains(&selected_item))
        .or_else(|| buckets.iter().position(|bucket| !bucket.is_empty()))?;
    let bucket = &buckets[selected_column];
    if bucket.is_empty() {
        return None;
    }

    let mut row = bucket
        .iter()
        .position(|item_index| *item_index == selected_item)
        .unwrap_or(0);
    let direction = delta.signum();
    for _ in 0..delta.unsigned_abs() {
        row = wrapped_index(row, direction, bucket.len());
    }

    bucket.get(row).copied()
}

fn kanban_window(
    bucket: &[usize],
    selected_item: usize,
    max_rows: usize,
) -> (usize, usize, bool, bool) {
    if bucket.is_empty() || max_rows == 0 {
        return (0, 0, false, false);
    }

    let len = bucket.len();
    if len <= max_rows {
        return (0, len, false, false);
    }

    let selected_pos = bucket
        .iter()
        .position(|item| *item == selected_item)
        .unwrap_or(0);

    for count in (1..=max_rows.min(len)).rev() {
        let mut start = selected_pos.saturating_sub(count / 2);
        if start + count > len {
            start = len - count;
        }
        if selected_pos < start {
            start = selected_pos;
        }
        if selected_pos >= start + count {
            start = selected_pos + 1 - count;
        }

        let show_top = start > 0;
        let show_bottom = start + count < len;
        let rows_used = count + show_top as usize + show_bottom as usize;
        if rows_used <= max_rows {
            return (start, count, show_top, show_bottom);
        }
    }

    (0, 1, false, true)
}

fn kanban_column_at(chunks: &[Rect], x: u16, y: u16) -> Option<usize> {
    chunks.iter().position(|rect| rect_contains(*rect, x, y))
}

fn item_row_text(item: &ListItem) -> String {
    let mut out = String::default();
    let depth = item.depth.unwrap_or(0).max(0) as usize;
    if depth > 0 {
        out.push_str(&"  ".repeat(depth));
    }
    out.push_str(if item.is_done.unwrap_or(false) {
        "[x] "
    } else {
        "[ ] "
    });
    out.push_str(&item.text);

    if has_image(item) {
        out.push_str(" [img]");
    }

    if let Some(progress) = item
        .progress
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        out.push_str(" | ");
        out.push_str(progress);
    }

    if let Some(due) = item
        .due_date
        .as_deref()
        .and_then(|value| value.get(0..10))
        .filter(|value| !value.is_empty())
    {
        out.push_str(" | ");
        out.push_str(due);
        if let Some(time) = item
            .due_time
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            out.push(' ');
            out.push_str(time);
        }
    }

    out
}

fn apply_item_depths(items: &mut [ListItem]) {
    let parent_by_id: HashMap<i64, Option<i64>> = items
        .iter()
        .map(|item| (item.id, item.parent_item_id))
        .collect();

    for item in items {
        if item.depth.unwrap_or(0) > 0 {
            continue;
        }
        let mut depth = 0;
        let mut parent = item.parent_item_id;
        let mut seen = HashSet::new();
        while let Some(parent_id) = parent {
            if !seen.insert(parent_id) {
                break;
            }
            let Some(next_parent) = parent_by_id.get(&parent_id) else {
                break;
            };
            depth += 1;
            parent = *next_parent;
        }
        if depth > 0 {
            item.depth = Some(depth);
        }
    }
}

fn kanban_card_text(item: &ListItem) -> String {
    let mut out = String::default();
    out.push_str(if item.is_done.unwrap_or(false) {
        "[x] "
    } else {
        "[ ] "
    });
    out.push_str(&item.text);

    if let Some(due) = item
        .due_date
        .as_deref()
        .and_then(|value| value.get(0..10))
        .filter(|value| !value.is_empty())
    {
        out.push_str(" · ");
        out.push_str(due);
        if let Some(time) = item
            .due_time
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            out.push(' ');
            out.push_str(time);
        }
    }

    if let Some(count) = item.comment_count.filter(|count| *count > 0) {
        out.push_str(&format!(" · c{count}"));
    }

    if has_image(item) {
        out.push_str(" · [img]");
    }

    out
}

fn date_with_time_display(date: Option<&str>, time: Option<&str>) -> String {
    let Some(date) = date
        .and_then(|value| value.get(0..10))
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return "-".to_string();
    };
    match time.map(str::trim).filter(|value| !value.is_empty()) {
        Some(time) => format!("{date} {time}"),
        None => date.to_string(),
    }
}

fn reminder_offsets_display(offsets: &[i64]) -> String {
    offsets
        .iter()
        .map(|offset| {
            if *offset >= 1440 && offset % 1440 == 0 {
                format!("{}d", offset / 1440)
            } else if *offset >= 60 && offset % 60 == 0 {
                format!("{}h", offset / 60)
            } else {
                format!("{offset}m")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn item_matches_filter(item: &ListItem, query: &str) -> bool {
    item.text.to_ascii_lowercase().contains(query)
        || item.notes.as_deref().is_some_and(|value| {
            note_text_for_display(value)
                .to_ascii_lowercase()
                .contains(query)
        })
        || item
            .priority
            .as_deref()
            .is_some_and(|value| value.to_ascii_lowercase().contains(query))
        || item.tags.as_ref().is_some_and(|tags| {
            tags.iter()
                .any(|tag| tag.to_ascii_lowercase().contains(query))
        })
}

fn note_text_for_editor(raw: &str) -> String {
    note_text_for_display(raw)
}

fn note_text_for_display(raw: &str) -> String {
    let decoded_source = decode_html_entities(raw);
    let text_source = remove_html_non_text_blocks(&decoded_source);
    let with_breaks = html_breaks_to_newlines(&text_source);
    let without_tags = strip_html_tags(&with_breaks);
    decode_html_entities(&without_tags)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn remove_html_non_text_blocks(raw: &str) -> String {
    let mut text = raw.to_string();
    for tag in [
        "script", "style", "svg", "canvas", "math", "head", "noscript",
    ] {
        text = remove_html_block(&text, tag);
    }
    text
}

fn remove_html_block(raw: &str, tag_name: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut index = 0usize;
    let lower = raw.to_ascii_lowercase();
    let open = format!("<{tag_name}");
    let close = format!("</{tag_name}>");

    while let Some(relative_start) = lower[index..].find(&open) {
        let start = index + relative_start;
        out.push_str(&raw[index..start]);
        let after_open = lower[start..]
            .find('>')
            .map_or(raw.len(), |offset| start + offset + 1);
        if let Some(relative_close) = lower[after_open..].find(&close) {
            index = after_open + relative_close + close.len();
        } else {
            index = raw.len();
        }
    }

    out.push_str(&raw[index..]);
    out
}

fn html_breaks_to_newlines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut index = 0;
    let lower = raw.to_ascii_lowercase();
    while let Some(relative) = lower[index..].find('<') {
        let start = index + relative;
        out.push_str(&raw[index..start]);
        let Some(end) = lower[start..].find('>') else {
            out.push_str(&raw[start..]);
            return out;
        };
        let raw_tag = lower[start + 1..start + end].trim();
        let closing = raw_tag.starts_with('/');
        let tag = raw_tag.trim_start_matches('/').trim();
        let tag_name = tag
            .split(|ch: char| ch.is_whitespace() || ch == '/' || ch == '>')
            .next()
            .unwrap_or(tag);
        if tag_name == "br" || tag_name == "hr" {
            out.push('\n');
        } else if tag_name == "li" && !closing {
            out.push_str("\n- ");
        } else if matches!(
            tag_name,
            "p" | "div"
                | "section"
                | "article"
                | "header"
                | "footer"
                | "blockquote"
                | "tr"
                | "table"
                | "ul"
                | "ol"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
        ) {
            out.push('\n');
        } else if matches!(tag_name, "td" | "th") {
            out.push(' ');
        }
        out.push_str(&raw[start..=start + end]);
        index = start + end + 1;
    }
    out.push_str(&raw[index..]);
    out
}

fn strip_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn decode_html_entities(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let entity_start = pos + 1;
        let Some(end) = rest[entity_start..].find(';') else {
            out.push_str(&rest[pos..]);
            return out;
        };
        let entity = &rest[entity_start..entity_start + end];
        if let Some(ch) = decode_html_entity(entity) {
            out.push(ch);
        } else {
            out.push('&');
            out.push_str(entity);
            out.push(';');
        }
        rest = &rest[entity_start + end + 1..];
    }
    out.push_str(rest);
    out
}

fn decode_html_entity(entity: &str) -> Option<char> {
    match entity {
        "nbsp" => Some(' '),
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            u32::from_str_radix(&entity[2..], 16)
                .ok()
                .and_then(char::from_u32)
        }
        _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
        _ => None,
    }
}

fn item_short_text(item: &ListItem) -> String {
    let mut out = item.text.clone();
    if has_image(item) {
        out.push_str(" [img]");
    }
    out
}

fn sort_lists_for_tui(lists: &mut [ShoppingList]) {
    lists.sort_by(compare_lists_for_tui);
}

fn compare_lists_for_tui(a: &ShoppingList, b: &ShoppingList) -> Ordering {
    list_folder_sort_key(a)
        .cmp(&list_folder_sort_key(b))
        .then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
        .then_with(|| a.id.cmp(&b.id))
}

fn list_folder_sort_key(list: &ShoppingList) -> (u8, String) {
    if let Some(name) = list
        .folder_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return (0, name.to_ascii_lowercase());
    }

    if let Some(id) = list.folder_id {
        return (0, format!("#{id:020}"));
    }

    (1, String::default())
}

#[cfg(test)]
fn list_has_folder(list: &ShoppingList) -> bool {
    list.folder_id.is_some()
        || list
            .folder_name
            .as_deref()
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
}

fn list_folder_parts_for_tui(list: &ShoppingList) -> Vec<String> {
    if let Some(folder_name) = list
        .folder_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return folder_name
            .split('/')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect();
    }

    list.folder_id
        .map(|id| vec![format!("#{}", id)])
        .unwrap_or_default()
}

fn list_panel_rows(lists: &[ShoppingList]) -> Vec<ListPanelRow> {
    let mut rows = Vec::new();
    let mut current_folder: Vec<String> = Vec::new();

    for (list_index, list) in lists.iter().enumerate() {
        let folder = list_folder_parts_for_tui(list);
        let common = current_folder
            .iter()
            .zip(folder.iter())
            .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
            .count();
        for (depth, part) in folder.iter().enumerate().skip(common) {
            rows.push(ListPanelRow {
                list_index: None,
                depth,
                label: part.clone(),
            });
        }
        current_folder = folder;
        rows.push(ListPanelRow {
            list_index: Some(list_index),
            depth: current_folder.len(),
            label: list.name.clone(),
        });
    }

    rows
}

fn selected_list_panel_row(rows: &[ListPanelRow], selected_list: usize) -> usize {
    rows.iter()
        .position(|row| row.list_index == Some(selected_list))
        .unwrap_or(0)
}

fn list_display_name_for_tui(list: &ShoppingList) -> String {
    let name = list.name.trim();
    let folder = list
        .folder_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    match (folder, name.is_empty()) {
        (Some(folder_name), false) => format!("{folder_name} / {name}"),
        (Some(folder_name), true) => folder_name.to_string(),
        (None, false) => list.name.clone(),
        (None, true) => tr("common-unknown"),
    }
}

fn trailing_list_icon_marker(
    app: &mut App,
    icon_targets: &mut Vec<(String, Rect)>,
    asset: &str,
    row: u16,
    base_x: u16,
    used_cells: &mut u16,
) -> String {
    let marker = if list_icon_image_enabled(
        app.inline_images_enabled,
        app.picker.protocol_type(),
        Some(asset),
    ) {
        app.ensure_list_icon_background(asset);
        icon_targets.push((
            asset.to_string(),
            Rect::new(base_x.saturating_add(*used_cells), row, 2, 1),
        ));
        "   ".to_string()
    } else {
        format!(
            " {}",
            bootstrap_icon_for_tui(&format!("bi-{asset}"), tui_icon_style())
        )
    };
    *used_cells = (*used_cells).saturating_add(marker.chars().count() as u16);
    marker
}

#[cfg(test)]
fn normalize_list_icon(raw_icon: Option<&str>) -> String {
    list_icon_for_tui(raw_icon)
}

fn list_icon_for_tui(raw_icon: Option<&str>) -> String {
    let style = tui_icon_style();
    let icon = list_icon_asset_name(raw_icon);

    if style == TuiIconStyle::Raw {
        let Some(raw_icon) = raw_icon.map(str::trim).filter(|value| !value.is_empty()) else {
            return icon.map_or_else(empty_icon_slot, |icon| {
                bootstrap_icon_for_tui(&format!("bi-{icon}"), style)
            });
        };
        return raw_icon.to_string();
    }

    icon.map_or_else(empty_icon_slot, |icon| {
        bootstrap_icon_for_tui(&format!("bi-{icon}"), style)
    })
}

fn list_icon_asset_name(raw_icon: Option<&str>) -> Option<String> {
    bootstrap_icon_asset_name(raw_icon).or_else(|| Some(DEFAULT_LIST_ICON.to_string()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TuiIconStyle {
    Font,
    Label,
    Raw,
}

fn tui_icon_style() -> TuiIconStyle {
    match std::env::var(KRAMLI_ICON_STYLE_ENV)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "label" | "text" => TuiIconStyle::Label,
        "raw" => TuiIconStyle::Raw,
        _ => TuiIconStyle::Font,
    }
}

fn empty_icon_slot() -> String {
    "  ".to_string()
}

fn bootstrap_icon_for_tui(icon: &str, style: TuiIconStyle) -> String {
    match style {
        TuiIconStyle::Raw => icon.to_string(),
        TuiIconStyle::Font => format!(
            " {} ",
            compact_icon_symbol(icon.strip_prefix("bi-").unwrap_or(icon)).unwrap_or('·')
        ),
        TuiIconStyle::Label => format!("[{}]", bootstrap_icon_label(icon)),
    }
}

fn list_icon_images_supported(protocol: ProtocolType) -> bool {
    !matches!(protocol, ProtocolType::Halfblocks)
}

fn list_icon_image_enabled(
    inline_images_enabled: bool,
    protocol: ProtocolType,
    icon_asset: Option<&str>,
) -> bool {
    inline_images_enabled && list_icon_images_supported(protocol) && icon_asset.is_some()
}

pub(crate) fn bootstrap_icon_asset_name(raw_icon: Option<&str>) -> Option<String> {
    let raw_icon = raw_icon?.trim();
    if raw_icon.is_empty() {
        return None;
    }
    if raw_icon.contains("..") {
        return None;
    }

    if let Some(icon) = extract_bootstrap_class_icon(raw_icon) {
        return Some(icon);
    }

    let candidate = raw_icon
        .trim_matches(|ch: char| ch == '"' || ch == '\'' || ch == '`' || ch == '[' || ch == ']')
        .trim_end_matches(".svg")
        .rsplit(['/', '#', '?'])
        .next()
        .unwrap_or(raw_icon)
        .trim()
        .trim_start_matches("bootstrap-icons:")
        .trim_start_matches("bootstrap-icon:")
        .trim_start_matches("bi:")
        .trim_start_matches("bi_");
    let candidate = candidate
        .strip_prefix("bi-")
        .unwrap_or(candidate)
        .replace('_', "-")
        .to_ascii_lowercase();

    normalize_bootstrap_icon_name(&candidate)
}

fn extract_bootstrap_class_icon(raw_icon: &str) -> Option<String> {
    for (index, _) in raw_icon.match_indices("bi-") {
        let candidate: String = raw_icon[index + 3..]
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
            .collect();
        if let Some(icon) = normalize_bootstrap_icon_name(&candidate.replace('_', "-")) {
            return Some(icon);
        }
    }
    None
}

fn normalize_bootstrap_icon_name(candidate: &str) -> Option<String> {
    let icon = candidate.trim();
    (!icon.is_empty()
        && icon.len() <= 80
        && icon
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-'))
    .then(|| icon.to_string())
}

#[cfg(test)]
fn bootstrap_sprite_contains_icon(sprite: &str, icon: &str) -> bool {
    let Some(icon) = normalize_bootstrap_icon_name(icon) else {
        return false;
    };
    let needle = format!("id=\"{icon}\"");
    sprite.contains(&needle)
}

fn bootstrap_icon_label(icon: &str) -> &str {
    let name = icon.strip_prefix("bi-").unwrap_or(icon);
    if name.is_empty() {
        "·"
    } else {
        name
    }
}

fn compact_icon_symbol(name: &str) -> Option<char> {
    crate::bundled_icons::bootstrap_codepoint(name)
}

pub(crate) async fn fetch_bootstrap_icon_image(icon: &str) -> Result<DynamicImage, String> {
    let Some(icon) = bootstrap_icon_asset_name(Some(icon)) else {
        return Err("invalid bootstrap icon".to_string());
    };
    let bytes = crate::bundled_icons::bootstrap_svg(&icon)
        .ok_or_else(|| format!("bootstrap icon is not bundled: {icon}"))?;
    render_bootstrap_svg_icon(bytes)
}

fn render_bootstrap_svg_icon(svg: &[u8]) -> Result<DynamicImage, String> {
    render_bootstrap_svg_icon_with_color(svg, &icon_svg_color())
}

fn load_oriented_image(bytes: &[u8]) -> image::ImageResult<DynamicImage> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn render_bootstrap_svg_icon_with_color(svg: &[u8], color: &str) -> Result<DynamicImage, String> {
    let svg = String::from_utf8_lossy(svg).replace("currentColor", color);
    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(svg.as_bytes(), &options).map_err(stringify_error)?;
    let size = tree.size().to_int_size();
    let scale = 4.0;
    let width = size.width().saturating_mul(4).max(16);
    let height = size.height().saturating_mul(4).max(16);
    if width > MAX_ICON_PIXELS || height > MAX_ICON_PIXELS {
        return Err("icon is too large to render".to_string());
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .ok_or("cannot create icon pixmap".to_string())?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let png = pixmap.encode_png().map_err(stringify_error)?;
    load_from_memory(&png).map_err(stringify_error)
}

fn icon_svg_color() -> String {
    icon_svg_color_from_values(
        std::env::var(KRAMLI_TUI_THEME_ENV).ok().as_deref(),
        std::env::var(COLORFGBG_ENV).ok().as_deref(),
        std::env::var(KRAMLI_TUI_ICON_COLOR_ENV).ok().as_deref(),
    )
}

fn icon_svg_color_from_values(
    theme: Option<&str>,
    colorfgbg: Option<&str>,
    explicit_color: Option<&str>,
) -> String {
    if let Some(color) = explicit_color.and_then(normalize_hex_color) {
        return color;
    }

    match theme.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("light") => return "#1f4f8f".to_string(),
        Some("dark") => return "#7ec8ff".to_string(),
        _ => {}
    }

    if let Some(bg) = colorfgbg.and_then(colorfgbg_background_code) {
        return if terminal_color_code_is_light(bg) {
            "#1f4f8f".to_string()
        } else {
            "#7ec8ff".to_string()
        };
    }

    "#4f7db8".to_string()
}

fn normalize_hex_color(value: &str) -> Option<String> {
    let value = value.trim();
    let hex = value.strip_prefix('#').unwrap_or(value);
    (hex.len() == 6 && hex.chars().all(|ch| ch.is_ascii_hexdigit()))
        .then(|| format!("#{}", hex.to_ascii_lowercase()))
}

fn colorfgbg_background_code(value: &str) -> Option<u16> {
    value
        .split(';')
        .next_back()
        .and_then(|part| part.trim().parse::<u16>().ok())
}

fn terminal_color_code_is_light(code: u16) -> bool {
    matches!(code, 7 | 15) || (8..=15).contains(&code)
}

fn has_image(item: &ListItem) -> bool {
    item.image_url
        .as_deref()
        .is_some_and(|value| !value.is_empty())
        || item
            .attachments
            .as_ref()
            .is_some_and(|attachments| attachments.iter().any(is_image_attachment))
        || item
            .notes
            .as_deref()
            .and_then(extract_note_image_source)
            .is_some()
}

fn is_image_attachment(attachment: &Attachment) -> bool {
    if attachment
        .mime_type
        .as_deref()
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("image/"))
    {
        return true;
    }

    attachment
        .filename
        .as_deref()
        .or(attachment.original_filename.as_deref())
        .is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            lower.ends_with(".png")
                || lower.ends_with(".jpg")
                || lower.ends_with(".jpeg")
                || lower.ends_with(".webp")
                || lower.ends_with(".gif")
                || lower.ends_with(".bmp")
                || lower.ends_with(".heic")
                || lower.ends_with(".avif")
        })
}

fn extract_note_image_source(notes: &str) -> Option<String> {
    extract_html_image_source(notes).or_else(|| extract_markdown_image_source(notes))
}

fn extract_html_image_source(notes: &str) -> Option<String> {
    let lower = notes.to_ascii_lowercase();
    let mut search_start = 0usize;
    while let Some(relative_pos) = lower[search_start..].find("<img") {
        let tag_start = search_start + relative_pos;
        let tag_end = lower[tag_start..]
            .find('>')
            .map_or(notes.len(), |offset| tag_start + offset);
        let tag = &notes[tag_start..tag_end];
        if let Some(source) = html_attr_value(tag, "src")
            .or_else(|| html_attr_value(tag, "data-src"))
            .and_then(valid_image_source)
        {
            return Some(source);
        }
        search_start = tag_end.saturating_add(1);
    }
    None
}

fn html_attr_value(tag: &str, attr: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut search_start = 0usize;
    let needle = format!("{attr}=");
    while let Some(relative_pos) = lower[search_start..].find(&needle) {
        let start = search_start + relative_pos;
        let before = lower[..start].chars().last();
        if before.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
            search_start = start.saturating_add(needle.len());
            continue;
        }

        let value_start = start + needle.len();
        let value_bytes = tag.as_bytes();
        if value_start >= value_bytes.len() {
            return None;
        }

        let quote = value_bytes[value_start];
        if quote == b'\'' || quote == b'"' {
            let content_start = value_start + 1;
            let rest = &tag[content_start..];
            let end = rest.find(quote as char)?;
            return Some(rest[..end].to_string());
        }

        let rest = &tag[value_start..];
        let end = match rest.find(|ch: char| ch.is_whitespace() || ch == '>') {
            Some(end) => end,
            None => rest.len(),
        };
        return Some(rest[..end].to_string());
    }
    None
}

fn extract_markdown_image_source(notes: &str) -> Option<String> {
    let mut search_start = 0usize;
    while let Some(relative_pos) = notes[search_start..].find("![") {
        let start = search_start + relative_pos;
        let Some(close_label) = notes[start..].find("](").map(|offset| start + offset) else {
            break;
        };
        let source_start = close_label + 2;
        let Some(close_url) = notes[source_start..]
            .find(')')
            .map(|offset| source_start + offset)
        else {
            break;
        };
        let raw = notes[source_start..close_url]
            .split_whitespace()
            .next()
            .unwrap_or("");
        if let Some(source) = valid_image_source(raw) {
            return Some(source);
        }
        search_start = close_url.saturating_add(1);
    }
    None
}

fn valid_image_source(raw: impl AsRef<str>) -> Option<String> {
    let source = raw
        .as_ref()
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim()
        .to_string();
    if source.is_empty() {
        return None;
    }
    let lower = source.to_ascii_lowercase();
    if lower.starts_with("data:")
        || lower.starts_with("javascript:")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
    {
        return None;
    }
    Some(source)
}

async fn fetch_and_open_image(api: ApiClient, source: String) -> Result<String, String> {
    let bytes = api.get_bytes(&source).await?;
    let path = temp_image_path(&source);
    tokio::fs::write(&path, bytes)
        .await
        .map_err(stringify_error)?;
    open_path(&path).await?;
    Ok(path.display().to_string())
}

fn stringify_error(error: impl ToString) -> String {
    error.to_string()
}

fn temp_image_path(source: &str) -> PathBuf {
    let mut hasher = DefaultHasher::default();
    source.hash(&mut hasher);
    let hash = hasher.finish();
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    std::env::temp_dir().join(format!(
        "kramli-cli-image-{millis}-{hash}.{}",
        image_extension_from_source(source)
    ))
}

fn image_extension_from_source(source: &str) -> &'static str {
    let path = source
        .split(['?', '#'])
        .next()
        .unwrap_or(source)
        .to_ascii_lowercase();
    if path.ends_with(".png") {
        "png"
    } else if path.ends_with(".jpeg") {
        "jpeg"
    } else if path.ends_with(".jpg") {
        "jpg"
    } else if path.ends_with(".webp") {
        "webp"
    } else if path.ends_with(".gif") {
        "gif"
    } else if path.ends_with(".bmp") {
        "bmp"
    } else if path.ends_with(".heic") {
        "heic"
    } else if path.ends_with(".avif") {
        "avif"
    } else {
        "jpg"
    }
}

#[cfg(test)]
async fn open_path(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(not(test))]
async fn open_path(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = TokioCommand::new("open");
        command.arg(path);
        command
    };

    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = TokioCommand::new("cmd");
        command.args(["/C", "start", ""]);
        command.arg(path);
        command
    };

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut command = {
        let mut command = TokioCommand::new("xdg-open");
        command.arg(path);
        command
    };

    command.spawn().map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
async fn open_url(_url: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(not(test))]
async fn open_url(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = TokioCommand::new("open");
        command.arg(url);
        command
    };

    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = TokioCommand::new("cmd");
        command.args(["/C", "start", "", url]);
        command
    };

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut command = {
        let mut command = TokioCommand::new("xdg-open");
        command.arg(url);
        command
    };

    command.spawn().map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
#[path = "tui/tests.rs"]
mod tests;

#[cfg(test)]
mod existing_tests {
    use super::*;
    use crate::api::ApiClient;
    use serde_json::json;
    use std::cell::Cell as DrawCounter;
    use std::fs;

    pub(crate) fn sample_item(id: i64, text: &str) -> ListItem {
        ListItem {
            id,
            list_id: Some(1),
            text: text.to_string(),
            is_done: Some(false),
            notes: None,
            tldr: None,
            due_date: None,
            due_time: None,
            reminder: None,
            reminder_time: None,
            reminder_days_before: None,
            reminder_offsets: None,
            travel_time_minutes: None,
            planned_date: None,
            planned_time: None,
            priority: None,
            progress: None,
            tags: None,
            parent_item_id: None,
            depth: None,
            position: None,
            completed_at: None,
            created_at: None,
            updated_at: None,
            assigned_to: None,
            child_count: None,
            done_child_count: None,
            comment_count: None,
            color: None,
            repeat_label: None,
            repeat_type: None,
            repeat_days: None,
            repeat_interval_value: None,
            repeat_interval_unit: None,
            repeat_cron: None,
            repeat_start_date: None,
            repeat_end_date: None,
            image_url: None,
            image_filename: None,
            attachments: None,
            user_id: None,
            last_edited_by: None,
            is_habit: None,
            health_goal: None,
            health_last_value: None,
            health_last_sync_at: None,
        }
    }

    pub(crate) fn test_app() -> App {
        App::new(ApiClient::for_tests("https://kramli.test"))
    }

    struct TerminalEnvGuard {
        previous: Vec<(String, Option<std::ffi::OsString>)>,
    }

    impl TerminalEnvGuard {
        fn clear() -> Self {
            let keys = [
                TERM_ENV,
                TERM_PROGRAM_ENV,
                LC_TERMINAL_ENV,
                KITTY_WINDOW_ID_ENV,
                ITERM_SESSION_ID_ENV,
                WT_SESSION_ENV,
            ];
            let previous = keys
                .iter()
                .map(|key| ((*key).to_string(), std::env::var_os(key)))
                .collect::<Vec<_>>();
            for key in keys {
                std::env::remove_var(key);
            }
            Self { previous }
        }
    }

    impl Drop for TerminalEnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.previous {
                restore_env_var(key, value.clone());
            }
        }
    }

    fn restore_env_var(key: &str, previous: Option<std::ffi::OsString>) {
        match previous {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    #[kramli_test_macros::test]
    fn restore_env_var_puts_back_previous_value_or_removes_key() {
        crate::test_env::with_env_lock(|| {
            let key = "KRAMLI_RESTORE_ENV_VAR_TEST";
            std::env::set_var(key, "present");
            restore_env_var(key, std::env::var_os(key));
            assert_eq!(std::env::var(key).unwrap(), "present");

            std::env::remove_var(key);
            restore_env_var(key, None);
            assert!(std::env::var_os(key).is_none());

            restore_env_var(key, Some("restored".into()));
            assert_eq!(std::env::var_os(key).unwrap(), "restored");
            std::env::remove_var(key);
        });
    }

    pub(crate) async fn api_with_responses(
        responses: Vec<String>,
    ) -> (ApiClient, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let addr = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{addr}");
        let ready = (!responses.is_empty())
            .then(|| crate::test_env::register_mock_server(base_url.clone()));
        let handle = tokio::spawn(async move {
            if let Some(ready) = ready {
                let _ = ready.await;
            }
            let mut requests = Vec::new();
            for body in responses {
                let (mut stream, _) =
                    tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
                        .await
                        .expect("test server accept timed out")
                        .expect("request should connect");
                let mut buffer = [0_u8; 4096];
                let read = stream.read(&mut buffer).await.expect("request should read");
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                requests.push(request.lines().next().unwrap_or_default().to_string());
                let header = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                stream
                    .write_all(header.as_bytes())
                    .await
                    .expect("response header should write");
                stream
                    .write_all(body.as_bytes())
                    .await
                    .expect("response body should write");
            }
            requests
        });

        (ApiClient::for_tests(&base_url), handle)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::empty(),
        }
    }

    pub(crate) fn test_list() -> ShoppingList {
        test_shopping_list(1, "Groceries", None, None, None, false)
    }

    #[kramli_test_macros::tokio_test]
    async fn text_enter_saves_without_opening_optional_sections() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        app.open_editor().unwrap();
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.active_field),
            Some(EditorField::Text)
        );
        assert!(app
            .editor
            .as_ref()
            .is_some_and(|editor| editor.expanded_sections.is_empty()));
        app.editor.as_mut().unwrap().text = "Oat milk".to_string();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.pending_operations.values().any(|operation| {
            operation.editor.as_ref().is_some_and(|editor| {
                editor.text == "Oat milk" && editor.expanded_sections.is_empty()
            })
        }));
    }

    #[kramli_test_macros::tokio_test]
    async fn collapsed_sections_open_without_iterating_optional_fields() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        app.open_editor().unwrap();
        app.editor.as_mut().unwrap().active_field = EditorField::RepeatType;
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app
            .editor
            .as_ref()
            .is_some_and(|editor| { editor.expanded_sections.contains(&EditorSection::Schedule) }));
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.active_field),
            Some(EditorField::RepeatDays)
        );
        assert!(!app.editor.as_ref().is_some_and(|editor| {
            editor
                .expanded_sections
                .contains(&EditorSection::Organization)
        }));
    }

    #[kramli_test_macros::test]
    fn collapsed_renderer_shows_summaries_and_mouse_toggles_sections() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        app.open_editor().unwrap();
        app.editor.as_mut().unwrap().repeat_type = "interval".to_string();
        app.editor.as_mut().unwrap().repeat_interval_value = "2".to_string();
        app.editor.as_mut().unwrap().repeat_interval_unit = "week".to_string();
        app.editor.as_mut().unwrap().expanded_sections.clear();
        let area = Rect::new(0, 0, 120, 30);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        terminal
            .draw(|frame| workspace::draw_workspace_editor(frame, &mut app))
            .unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains(&tr("tui-group-schedule")));
        assert!(text.contains("interval"));
        assert!(!text.contains(&tr("tui-repeat-days")));
        let editor = app.editor.as_ref().unwrap();
        let layout = editor_layout(area);
        let schedule_row = workspace::editor_display_rows(editor)
            .iter()
            .position(|row| {
                matches!(
                    row,
                    workspace::EditorDisplayRow::Section(EditorSection::Schedule)
                )
            })
            .unwrap() as u16;
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: layout.field.x + 1,
            row: layout.field.y + schedule_row,
            modifiers: KeyModifiers::empty(),
        };
        assert_eq!(
            workspace::editor_section_at_mouse(editor, layout.field, mouse),
            Some(EditorSection::Schedule)
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn list_settings_renders_saved_fields_and_controls() {
        let mut app = test_app();
        let list = test_list();
        app.lists = vec![list.clone()];
        app.list_settings = Some(list_settings::ListSettingsState::for_list(&list));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        terminal
            .draw(|frame| list_settings::draw_list_settings(frame, &app))
            .unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains(&tr("tui-list-settings-title")));
        assert!(text.contains(&tr("tui-list-settings-shortcuts")));
        assert!(text.contains("Esc"));
        assert!(text.contains("Groceries"));
    }

    async fn api_with_body_capture(
        responses: Vec<String>,
    ) -> (ApiClient, tokio::task::JoinHandle<Vec<(String, Value)>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let addr = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{addr}");
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().await.expect("request should connect");
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                loop {
                    let read = stream.read(&mut chunk).await.expect("request should read");
                    buffer.extend_from_slice(&chunk[..read]);
                    if read < chunk.len() {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buffer);
                let (head, body) = request.split_once("\r\n\r\n").unwrap_or((&request, ""));
                requests.push((
                    head.lines().next().unwrap_or_default().to_string(),
                    serde_json::from_str(body).unwrap_or(Value::Null),
                ));
                let header = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    response.len()
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        (ApiClient::for_tests(&base_url), handle)
    }

    #[kramli_test_macros::tokio_test]
    async fn recurrence_edit_posts_inline_repeat_fields() {
        let (api, requests) = api_with_body_capture(vec![
            json!({"id": 1, "list_id": 1, "text": "Task"}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Task")];
        app.open_editor().unwrap();
        app.editor.as_mut().unwrap().repeat_type = "interval".into();
        app.editor.as_mut().unwrap().repeat_interval_value = "2".into();
        app.editor.as_mut().unwrap().repeat_interval_unit = "week".into();
        app.save_editor().await.unwrap();
        let requests = requests.await.unwrap();
        assert_eq!(requests[0].0, "PUT /api/items/1 HTTP/1.1");
        assert_eq!(requests[0].1["repeat_type"], "interval");
        assert_eq!(requests[0].1["repeat_interval_value"], 2);
        assert_eq!(requests[0].1["repeat_interval_unit"], "week");
    }

    #[kramli_test_macros::tokio_test]
    async fn optimistic_quick_add_reconciles_and_failed_toggle_rolls_back() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 9, "list_id": 1, "text": "Oat milk", "is_done": false}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        app.open_quick_add().unwrap();
        app.editor.as_mut().unwrap().text = "Oat milk".into();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_none());
        assert!(app
            .items
            .iter()
            .any(|item| item.id < 0 && item.text == "Oat milk"));
        let operation_id = app.next_operation_id;
        app.settle_operation(operation_id).await.unwrap();
        assert!(app.items.iter().all(|item| item.id >= 0));
        assert!(app
            .items
            .iter()
            .any(|item| item.id == 9 && item.text == "Oat milk"));
        assert_eq!(
            requests.await.unwrap(),
            vec!["POST /api/lists/1/items HTTP/1.1"]
        );

        let (api, _) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        let original = app.items.clone();
        app.start_toggle_done();
        assert_eq!(app.items[0].is_done, Some(true));
        let operation_id = app.next_operation_id;
        app.apply_operation_result(
            operation_id,
            operations::OperationResult::ItemToggled {
                item_id: 1,
                result: Err("offline".into()),
            },
        );
        assert_eq!(app.items[0].text, original[0].text);
        assert_eq!(app.items[0].is_done, original[0].is_done);
        assert_eq!(app.status.as_deref(), Some("offline"));
    }

    #[kramli_test_macros::tokio_test]
    async fn live_item_and_bulk_events_update_selection_cache_and_counts() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        app.items_cache.insert(1, app.items.clone());
        app.apply_live_event(crate::live_sync::LiveEvent::ItemsChanged {
            list_id: Some(1),
            item_id: Some(2),
            item_ids: vec![2],
            item: Some(json!({"id": 2, "list_id": 1, "text": "Oat milk"})),
            event_type: "item:created".into(),
            action: "created".into(),
            payload: json!({"list_id": 1}),
            raw: json!([]),
        });
        assert_eq!(app.items.len(), 2);
        assert_eq!(app.lists[0].item_count, Some(2));
        app.apply_live_event(crate::live_sync::LiveEvent::ItemsChanged {
            list_id: Some(1),
            item_id: Some(2),
            item_ids: vec![1, 2],
            item: None,
            event_type: "items:checked_all".into(),
            action: "checked_all".into(),
            payload: json!({"list_id": 1, "is_done": true}),
            raw: json!([]),
        });
        assert!(app.items.iter().all(|item| item.is_done == Some(true)));
        assert_eq!(app.lists[0].done_count, Some(2));
        app.apply_live_event(crate::live_sync::LiveEvent::ItemsChanged {
            list_id: Some(1),
            item_id: Some(2),
            item_ids: vec![2],
            item: None,
            event_type: "item:deleted".into(),
            action: "deleted".into(),
            payload: json!({"list_id": 1, "item_id": 2}),
            raw: json!([]),
        });
        assert_eq!(app.items.len(), 1);
        assert_eq!(app.lists[0].item_count, Some(1));
    }

    #[kramli_test_macros::tokio_test]
    async fn list_settings_sends_create_update_view_and_archive_requests() {
        let (api, requests) = api_with_body_capture(vec![
            json!({"id": 7, "name": "New list"}).to_string(),
            json!({"id": 7, "name": "Renamed", "view_mode": "calendar"}).to_string(),
            json!([{"id": 7, "name": "New list", "view_mode": "list"}]).to_string(),
            json!({"archived": true, "archive_mode": "until_activity"}).to_string(),
            json!([{"id": 7, "name": "Renamed", "folder_id": 9, "view_mode": "calendar", "archived": true, "archive_mode": "until_activity"}]).to_string(),
            json!([{"id": 7, "name": "Renamed", "folder_id": 9, "view_mode": "calendar", "archived": true, "archive_mode": "until_activity"}]).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.open_create_list();
        app.list_settings.as_mut().unwrap().name = "New list".into();
        crate::test_env::with_env_vars_async(&[(KRAMLI_AUTO_HANDOFF_ENV, "false")], || async {
            app.save_list_settings();
            app.settle_operation(app.next_operation_id).await.unwrap();
            assert!(app.lists.iter().any(|list| list.id == 7));
        })
        .await;

        app.mode = ViewMode::List;
        app.content_mode = ViewMode::List;
        app.list_settings = Some(list_settings::ListSettingsState {
            list_id: Some(7),
            mode: list_settings::ListDialogMode::EditList,
            name: "Renamed".into(),
            folder_id: Some(9),
            view_mode: ViewMode::Calendar,
            archived: true,
            archive_mode: "until_activity".into(),
            cursor: 0,
            folder_index: 0,
        });
        crate::test_env::with_env_vars_async(&[(KRAMLI_AUTO_HANDOFF_ENV, "false")], || async {
            app.save_list_settings();
            let operation_id = app.next_operation_id;
            app.settle_operation(operation_id).await.unwrap();
        })
        .await;
        assert_eq!(app.mode, ViewMode::Calendar);
        assert_eq!(app.lists[0].view_mode.as_deref(), Some("calendar"));
        assert_eq!(app.lists[0].archived, Some(true));
        app.switch_mode(ViewMode::Calendar);
        assert_eq!(app.mode, ViewMode::Calendar);
        app.drain_load_messages();

        let requests = requests.await.unwrap();
        assert_eq!(requests[0].0, "POST /api/lists HTTP/1.1");
        assert_eq!(requests[0].1["name"], "New list");
        assert_eq!(requests[1].0, "PUT /api/lists/7 HTTP/1.1");
        assert_eq!(requests[1].1["folder_id"], 9);
        assert_eq!(requests[1].1["view_mode"], "calendar");
        assert_eq!(requests[2].0, "GET /api/lists HTTP/1.1");
        assert_eq!(requests[3].0, "POST /api/lists/7/archive HTTP/1.1");
        assert!(requests[3].1["archived"].as_bool().unwrap_or(false));
        assert_eq!(requests[3].1["archive_mode"], "until_activity");
        assert_eq!(requests[4].0, "GET /api/lists HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn list_and_folder_delete_requests_use_existing_routes() {
        let (api, requests) = api_with_responses(vec![
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.start_delete_list(7);
        app.settle_operation(app.next_operation_id).await.unwrap();
        app.start_delete_folder(9);
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert_eq!(
            requests.await.unwrap(),
            vec![
                "DELETE /api/lists/7 HTTP/1.1".to_string(),
                "DELETE /api/folders/9 HTTP/1.1".to_string(),
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn folder_name_save_posts_or_puts_folder_name() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 4, "name": "Household"}).to_string(),
            json!({"id": 4, "name": "Renamed"}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.editor = Some(EditorState {
            text: "Household".into(),
            ..EditorState::blank(EditorMode::FolderName, None)
        });
        app.save_editor().await.unwrap();
        app.editor = Some(EditorState {
            item_id: Some(4),
            text: "Renamed".into(),
            ..EditorState::blank(EditorMode::FolderName, Some(4))
        });
        app.save_editor().await.unwrap();
        assert_eq!(
            requests.await.unwrap(),
            vec![
                "POST /api/folders HTTP/1.1".to_string(),
                "PUT /api/folders/4 HTTP/1.1".to_string(),
            ]
        );
    }

    fn test_link_preview(
        url: &str,
        action_kind: Option<LinkPreviewActionKind>,
        list_id: Option<u64>,
    ) -> LinkPreview {
        LinkPreview {
            kind: crate::internal_links::InternalLinkKind::Invite,
            canonical_url: url.to_string(),
            display_url: url.to_string(),
            resolved: action_kind.is_some(),
            list_id,
            item_id: None,
            list_name: Some("Shared list".to_string()),
            list_icon: None,
            list_color: None,
            list_type: Some("tasks".to_string()),
            item_text: None,
            folder_name: None,
            folder_icon: None,
            folder_color: None,
            role: Some("editor".to_string()),
            invited_by: Some("Ada".to_string()),
            action: action_kind.map(|kind| crate::internal_links::LinkPreviewAction {
                kind,
                target_url: url.to_string(),
                requires_confirmation: matches!(kind, LinkPreviewActionKind::Accept),
            }),
        }
    }

    pub(crate) fn terminal_text(terminal: &Terminal<ratatui::backend::TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        let area = buffer.area;
        let mut output = String::default();
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                output.push_str(buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()));
            }
            output.push('\n');
        }
        output
    }

    #[kramli_test_macros::tokio_test]
    async fn note_lists_block_task_editors() {
        let (api, _) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];

        app.open_add_editor().expect("guard should not fail");
        assert!(app.editor.is_none());
        assert_eq!(app.status, Some(tr("note-task-mutation-blocked")));
    }

    #[kramli_test_macros::test]
    fn preview_cards_render_multiple_actions_and_unresolved_fallback() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Links")];
        app.link_previews.insert(
            item_preview_owner(1),
            vec![
                test_link_preview(
                    "https://kram.li/i/InviteToken_1",
                    Some(LinkPreviewActionKind::Accept),
                    Some(7),
                ),
                test_link_preview(
                    "https://kram.li/i/MemberToken_1",
                    Some(LinkPreviewActionKind::Open),
                    Some(8),
                ),
                test_link_preview("https://kram.li/i/UnknownToken_1", None, None),
            ],
        );
        app.detail_scroll = 8;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 36)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains(&tr("link-preview-accept")));
        assert!(text.contains(&tr("link-preview-open")));
        assert!(text.contains(&tr("link-preview-unresolved")));

        for (width, height) in [(34, 9), (24, 7)] {
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn note_detail_retains_content_and_renders_link_cards() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.focus = FocusPane::Items;
        app.lists = vec![note];
        app.apply_note_detail_result(
            1,
            Ok(json!({"note_content": "Plan https://kramli.de/privacy"})),
        );
        app.link_previews.insert(
            note_preview_owner(1),
            vec![test_link_preview(
                "https://kramli.de/privacy",
                Some(LinkPreviewActionKind::Open),
                None,
            )],
        );
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(60, 16)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains("Plan https://kramli.de/privacy"));
        assert!(text.contains(&tr("link-preview-open")));
        assert!(app.items.is_empty());
    }

    #[kramli_test_macros::test]
    fn note_lists_hide_view_mode_toolbar() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        assert!(!shows_list_mode_tabs(&app));

        app.note_detail_cache
            .insert(1, json!({"note_content": "Plain note"}));

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        let text = terminal_text(&terminal);
        assert!(!text.contains(&tr("view-board")));
        assert!(!text.contains(&tr("view-calendar")));
        assert!(text.contains(&tr("view-note")));
    }

    #[kramli_test_macros::tokio_test]
    async fn note_link_previews_are_keyboard_selectable() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.apply_note_detail_result(
            1,
            Ok(json!({
                "note_content": "One",
                "note_delta": "[{\"insert\":\"https://kram.li/PvxNDHrxliG3YtBaq-k1fg.json\\n\"}]"
            })),
        );
        app.link_previews.insert(
            note_preview_owner(1),
            vec![
                test_link_preview(
                    "https://kramli.de/lists/s/PvxNDHrxliG3YtBaq-k1fg",
                    Some(LinkPreviewActionKind::Open),
                    Some(46),
                ),
                test_link_preview(
                    "https://kramli.de/privacy",
                    Some(LinkPreviewActionKind::Open),
                    None,
                ),
            ],
        );

        app.handle_key(KeyEvent::new(KeyCode::Char('V'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.selected_link_preview, 1);
        app.handle_key(KeyEvent::new(KeyCode::Char('V'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.selected_link_preview, 0);
    }

    #[kramli_test_macros::test]
    fn note_view_scrolls_with_arrow_keys() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(
            1,
            json!({"note_content": (0..40).map(|i| format!("Line {i}")).collect::<Vec<_>>().join("\n")}),
        );
        app.focus = FocusPane::Items;
        app.detail_scroll = 0;

        app.scroll_note_detail(3);
        assert_eq!(app.detail_scroll, 3);
        app.scroll_note_detail(-1);
        assert_eq!(app.detail_scroll, 2);
    }

    #[kramli_test_macros::test]
    fn note_view_allows_content_mouse_and_auto_focuses_items() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache
            .insert(1, json!({"note_content": "Plain note"}));
        let owner = note_preview_owner(1);
        let mut texts = vec![app.lists[0].name.clone()];
        texts.extend(collect_note_link_sources(
            app.note_detail_cache.get(&1).unwrap(),
        ));
        app.link_preview_fingerprints
            .insert(owner, preview_content_fingerprint(&texts));
        app.focus = FocusPane::Lists;
        app.load_items_for_selected_list(false);
        assert_eq!(app.focus, FocusPane::Items);
        assert!(!app.handle_empty_items_mouse(false));
    }

    #[kramli_test_macros::tokio_test]
    async fn invite_preview_selection_is_get_only_until_confirmation() {
        let (api, requests) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Invite")];
        app.link_previews.insert(
            item_preview_owner(1),
            vec![test_link_preview(
                "https://kramli.de/lists/join/InviteToken_1",
                Some(LinkPreviewActionKind::Accept),
                Some(7),
            )],
        );

        app.activate_link_preview().await.unwrap();
        assert!(app.invite_confirmation.is_some());
        assert!(!app.accepting_invite);
        assert!(requests.await.unwrap().is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn confirmed_invite_acceptance_posts_and_refreshes_target_list() {
        let (api, requests) = api_with_responses(vec![json!({
            "ok": true,
            "list_id": 7,
            "already_member": false
        })
        .to_string()])
        .await;
        let mut app = App::new(api);
        app.invite_confirmation = Some(PendingInviteAcceptance {
            token: "InviteToken_1".to_string(),
            list_id: Some(7),
            list_name: Some("Shared".to_string()),
        });
        app.accept_pending_invite();
        let message = app.rx.recv().await.unwrap();
        let LoadMessage::AcceptInvite { list_id, result } = message else {
            panic!("acceptance message expected");
        };
        app.apply_accept_invite_result(list_id, result);
        assert_eq!(app.pending_open_list_id, Some(7));
        assert!(app.invite_confirmation.is_none());
        let requests = requests.await.unwrap();
        assert_eq!(
            requests[0].lines().next().unwrap_or_default(),
            "POST /api/invite-links/InviteToken_1/accept HTTP/1.1"
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn comments_refresh_replaces_item_previews_without_breaking_item_state() {
        let (api, requests) = api_with_responses(vec![
            json!({"resolved": true, "list_name": "Comment link"}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Item")];
        app.link_previews.insert(
            item_preview_owner(1),
            vec![test_link_preview(
                "https://kramli.de/privacy",
                Some(LinkPreviewActionKind::Open),
                None,
            )],
        );
        app.apply_comments_result(
            1,
            Ok(vec![ItemComment {
                id: 2,
                text: Some("See https://kramli.de/lists/42".to_string()),
                user_id: None,
                user_name: Some("Ada".to_string()),
                user_email: None,
                created_at: None,
            }]),
        );
        let message = app.rx.recv().await.unwrap();
        let LoadMessage::LinkPreviews {
            owner, previews, ..
        } = message
        else {
            panic!("preview message expected");
        };
        assert_eq!(owner, item_preview_owner(1));
        assert_eq!(previews.len(), 1);
        assert_eq!(app.items[0].text, "Item");
        assert!(requests.await.unwrap()[0].starts_with("GET /api/internal-links/preview?"));
    }

    #[kramli_test_macros::test]
    fn stale_preview_responses_are_discarded_by_generation_and_fingerprint() {
        let mut app = test_app();
        let owner = item_preview_owner(1);
        let stale = PreviewRequestIdentity {
            generation: 1,
            fingerprint: 11,
        };
        let current = PreviewRequestIdentity {
            generation: 2,
            fingerprint: 22,
        };
        app.preview_generation = current.generation;
        app.pending_link_previews.insert(owner.clone(), current);
        app.tx
            .send(LoadMessage::LinkPreviews {
                owner: owner.clone(),
                identity: stale,
                previews: vec![test_link_preview(
                    "https://kramli.de/privacy",
                    Some(LinkPreviewActionKind::Open),
                    None,
                )],
            })
            .unwrap();
        app.drain_load_messages();
        assert!(!app.link_previews.contains_key(&owner));
        assert_eq!(app.pending_link_previews.get(&owner), Some(&current));

        app.tx
            .send(LoadMessage::LinkPreviews {
                owner: owner.clone(),
                identity: current,
                previews: vec![test_link_preview(
                    "https://kramli.de/privacy",
                    Some(LinkPreviewActionKind::Open),
                    None,
                )],
            })
            .unwrap();
        app.drain_load_messages();
        assert_eq!(app.link_preview_fingerprints.get(&owner), Some(&22));
        assert_eq!(app.link_previews[&owner].len(), 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn failed_preview_results_are_retryable_and_content_changes_replace_pending_work() {
        let mut app = test_app();
        let owner = item_preview_owner(1);
        let texts = vec!["https://kramli.de/lists/42".to_string()];
        let fingerprint = preview_content_fingerprint(&texts);
        let identity = PreviewRequestIdentity {
            generation: app.preview_generation,
            fingerprint,
        };
        app.pending_link_previews.insert(owner.clone(), identity);
        app.tx
            .send(LoadMessage::LinkPreviews {
                owner: owner.clone(),
                identity,
                previews: vec![test_link_preview(
                    "https://kramli.de/lists/42",
                    None,
                    Some(42),
                )],
            })
            .unwrap();
        app.drain_load_messages();
        assert!(!app.link_previews.contains_key(&owner));
        assert!(!app.pending_link_previews.contains_key(&owner));

        app.load_link_previews(owner.clone(), texts);
        assert!(app.pending_link_previews.contains_key(&owner));
        let first_retry = app.pending_link_previews[&owner];
        app.load_link_previews(
            owner.clone(),
            vec!["https://kramli.de/lists/43".to_string()],
        );
        assert_ne!(app.pending_link_previews[&owner], first_retry);
    }

    #[kramli_test_macros::tokio_test]
    async fn preview_target_item_is_selected_after_target_list_items_load() {
        let mut app = test_app();
        app.pending_open_list_id = Some(7);
        app.pending_open_item_id = Some(55);
        app.apply_lists_result(
            app.lists_generation,
            Ok(vec![test_shopping_list(
                7, "Target", None, None, None, false,
            )]),
        );
        app.apply_items_result(
            *app.items_generations.get(&7).unwrap_or(&0),
            7,
            Ok(vec![
                sample_item(54, "First"),
                sample_item(55, "Target item"),
            ]),
        );
        assert_eq!(app.selected_list_id(), Some(7));
        assert_eq!(app.selected_item().map(|item| item.id), Some(55));
        assert_eq!(app.pending_open_item_id, None);
    }

    #[kramli_test_macros::tokio_test]
    async fn configured_v_binding_runs_when_no_preview_is_available() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Item")];
        app.key_bindings = KeyBindings::from_sources(|action| {
            (action == FooterAction::Edit).then(|| "v".to_string())
        });
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_some());
    }

    #[kramli_test_macros::tokio_test]
    async fn selecting_note_list_loads_detail_instead_of_items() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 1, "list_type": "note", "note_content": "Saved note"}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.load_items_for_selected_list(false);
        let (list_id, result) = loop {
            match app.rx.recv().await.unwrap() {
                LoadMessage::NoteDetail { list_id, result } => break (list_id, result),
                _ => continue,
            }
        };
        app.apply_note_detail_result(list_id, result);
        assert_eq!(
            app.note_detail_cache.get(&1).and_then(note_content),
            Some("Saved note")
        );
        assert!(app.items.is_empty());
        assert_eq!(
            requests.await.unwrap()[0].lines().next().unwrap(),
            "GET /api/lists/1 HTTP/1.1"
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn failed_invite_acceptance_keeps_confirmation_open() {
        let (api, requests) = api_with_responses(vec!["not-json".to_string()]).await;
        let mut app = App::new(api);
        app.invite_confirmation = Some(PendingInviteAcceptance {
            token: "InviteToken_1".to_string(),
            list_id: Some(7),
            list_name: Some("Shared".to_string()),
        });
        app.accept_pending_invite();
        let message = app.rx.recv().await.unwrap();
        let LoadMessage::AcceptInvite { list_id, result } = message else {
            panic!("acceptance message expected");
        };
        assert!(result.is_err());
        app.apply_accept_invite_result(list_id, result);
        assert!(app.invite_confirmation.is_some());
        assert!(!app.accepting_invite);
        assert_eq!(requests.await.unwrap().len(), 1);
    }

    #[kramli_test_macros::test]
    fn live_note_update_merges_local_lines_and_marks_overlap_conflict() {
        let mut app = test_app();
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(
            1,
            json!({
                "id":1, "list_type":"note", "note_content":"one\ntwo",
                "note_delta":"[{\"insert\":\"one\\ntwo\\n\"}]", "note_version":1
            }),
        );
        app.open_editor().unwrap();
        app.note_editor
            .as_mut()
            .unwrap()
            .document
            .apply_markdown_edit("ONE\ntwo")
            .unwrap();
        let remote = json!({
            "id":1, "list_type":"note", "note_content":"one\nTWO",
            "note_delta":"[{\"insert\":\"one\\nTWO\\n\"}]", "note_version":2
        });
        app.note_detail_cache.insert(1, remote.clone());
        let outcome = app
            .note_editor
            .as_mut()
            .unwrap()
            .document
            .rebase_remote(&remote)
            .unwrap();
        assert!(outcome.conflicts.is_empty());
        assert_eq!(
            app.note_editor.as_ref().unwrap().document.to_markdown(),
            "ONE\nTWO"
        );
        app.note_editor
            .as_mut()
            .unwrap()
            .document
            .apply_markdown_edit("LOCAL\nTWO")
            .unwrap();
        let newer = json!({
            "id":1, "list_type":"note", "note_content":"SERVER\nTWO",
            "note_delta":"[{\"insert\":\"SERVER\\nTWO\\n\"}]", "note_version":3
        });
        let conflict = app
            .note_editor
            .as_mut()
            .unwrap()
            .document
            .rebase_remote(&newer)
            .unwrap();
        assert_eq!(conflict.conflicts.len(), 1);
        assert_eq!(conflict.conflicts[0].local, "LOCAL");
        assert_eq!(conflict.conflicts[0].server, "SERVER");
        assert!(app
            .note_editor
            .as_ref()
            .unwrap()
            .document
            .to_markdown()
            .starts_with("LOCAL"));
    }

    #[kramli_test_macros::test]
    fn stale_live_note_event_does_not_regress_cache_or_editor() {
        let mut app = test_app();
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(1, json!({
            "id":1, "list_type":"note", "note_delta":"[{\"insert\":\"New\\n\"}]", "note_version":4
        }));
        app.open_editor().unwrap();
        app.apply_live_event(crate::live_sync::parse_socket_io_event(
            r#"["list:updated",{"list_id":1,"note_content":"Old","note_delta":"[{\"insert\":\"Old\\n\"}]","note_version":3}]"#,
        ).unwrap());
        assert_eq!(app.note_detail_cache[&1]["note_version"], 4);
        assert_eq!(
            app.note_editor.as_ref().unwrap().document.to_markdown(),
            "New"
        );
        app.apply_live_event(crate::live_sync::parse_socket_io_event(
            r#"["list:updated",{"list_id":1,"note_content":"Newest","note_delta":"[{\"insert\":\"Newest\\n\"}]","note_version":5}]"#,
        ).unwrap());
        assert_eq!(app.note_detail_cache[&1]["note_version"], 5);
        assert_eq!(
            app.note_editor.as_ref().unwrap().document.to_markdown(),
            "Newest"
        );
    }

    #[kramli_test_macros::test]
    fn rich_note_opens_full_screen_editor_with_opaque_formatting() {
        let mut app = test_app();
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(
            1,
            json!({
                "id": 1,
                "list_type": "note",
                "note_content": "Bold",
                "note_delta": "[{\"insert\":\"Bold\",\"attributes\":{\"b\":true}},{\"insert\":\"\\n\"},{\"insert\":{\"_type\":\"image\",\"source\":\"https://example.com/image.png\"}},{\"insert\":\"\\n\"}]",
                "note_version": 3
            }),
        );

        app.open_editor().expect("rich note should open");

        let editor = app.note_editor.as_ref().expect("full-screen note editor");
        assert!(editor.document.has_rich_content());
        assert!(editor.document.to_markdown().contains("kramli-embed:0"));
    }

    #[kramli_test_macros::tokio_test]
    async fn quick_capture_posts_trimmed_text_without_full_form_progress() {
        let (api, requests) = api_with_responses(vec![json!({
            "id": 81,
            "list_id": 1,
            "text": "Buy milk",
            "is_done": false
        })
        .to_string()])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.open_quick_add().unwrap();
        app.editor.as_mut().unwrap().text = "  Buy milk  ".to_string();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        app.save_editor().await.unwrap();
        assert_eq!(app.items.last().map(|item| item.id), Some(81));
        assert!(app.editor.is_none());
        assert_eq!(
            requests.await.unwrap(),
            vec!["POST /api/lists/1/items HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn confirmation_cancel_key_reaches_pending_editor_confirmation() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Original")];
        app.open_editor().unwrap();
        app.editor.as_mut().unwrap().text.push('X');
        app.request_editor_close();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::empty())),
        )
        .await
        .unwrap();
        assert!(app.confirmation.is_none());
        assert_eq!(app.editor.as_ref().unwrap().text, "OriginalX");
        assert_eq!(app.editor.as_ref().unwrap().mode, EditorMode::Edit);
    }

    #[kramli_test_macros::tokio_test]
    async fn pasted_quick_capture_with_newline_submits_once() {
        let (api, requests) = api_with_responses(vec![json!({
            "id": 82,
            "list_id": 1,
            "text": "Pasted task",
            "is_done": false
        })
        .to_string()])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.open_quick_add().unwrap();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Paste("Pasted task\r".to_string()),
        )
        .await
        .unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert_eq!(app.items.last().map(|item| item.id), Some(82));
        assert!(app.editor.is_none());
        assert_eq!(
            requests.await.unwrap(),
            vec!["POST /api/lists/1/items HTTP/1.1"]
        );
    }

    #[kramli_test_macros::test]
    fn dirty_editor_requires_confirmation_before_discard_or_quit() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Original")];
        app.open_editor().unwrap();
        assert!(!app.editor.as_ref().unwrap().is_dirty());
        app.editor.as_mut().unwrap().text = "Changed".to_string();
        app.request_editor_close();
        assert_eq!(
            app.confirmation,
            Some(interaction::ConfirmationKind::DiscardEditor)
        );
        assert_eq!(app.editor.as_ref().unwrap().text, "Changed");
        app.handle_confirmation_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
        assert!(app.editor.is_some());
        app.request_quit();
        assert_eq!(app.confirmation, Some(interaction::ConfirmationKind::Quit));
        assert!(!app.should_quit);
        app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert!(app.should_quit);
    }

    #[kramli_test_macros::test]
    fn stale_note_detail_result_does_not_replace_newer_cache() {
        let mut app = test_app();
        app.note_detail_cache
            .insert(1, json!({"note_version": 5, "note_delta": "new"}));
        app.apply_note_detail_result(1, Ok(json!({"note_version": 4, "note_delta": "old"})));
        assert_eq!(app.note_detail_cache[&1]["note_version"], 5);
    }

    #[kramli_test_macros::tokio_test]
    async fn live_note_update_during_save_is_reconciled_after_acknowledgement() {
        let (api, _requests) = api_with_responses(vec![json!({
            "id":1,"list_type":"note","note_delta":"[{\"insert\":\"Base\\nLocal\\n\"}]","note_version":5
        }).to_string()]).await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(1, json!({"id":1,"list_type":"note","note_delta":"[{\"insert\":\"Base\\n\"}]","note_version":4}));
        app.open_editor().unwrap();
        app.note_editor
            .as_mut()
            .unwrap()
            .handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::empty()));
        app.note_editor.as_mut().unwrap().paste("\nLocal");
        app.save_rich_note_editor();
        app.apply_live_event(crate::live_sync::parse_socket_io_event(
            r#"["list:updated",{"list_id":1,"note_delta":"[{\"insert\":\"Base\\nLocal\\nRemote\\n\"}]","note_version":6}]"#,
        ).unwrap());
        app.settle_operation(app.next_operation_id).await.unwrap();
        let editor = app.note_editor.as_ref().unwrap();
        assert_eq!(editor.document.base_version, 6);
        assert_eq!(app.note_detail_cache[&1]["note_version"], 6);
        assert!(editor.document.to_delta_json().unwrap().contains("Remote"));
        assert!(editor.conflicts.is_empty());
        assert_eq!(editor.mode, crate::note_editor::NoteEditorMode::Hybrid);
        assert_eq!(editor.server_payload.as_ref().unwrap()["note_version"], 6);
        assert_eq!(app.note_detail_cache[&1]["note_version"], 6);
    }

    #[kramli_test_macros::tokio_test]
    async fn partial_live_note_event_fetches_instead_of_inventing_delta() {
        let mut app = test_app();
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(1, json!({"id":1,"list_type":"note","note_delta":"[{\"insert\":\"Old\\n\"}]","note_version":4}));
        app.open_editor().unwrap();
        app.apply_live_event(
            crate::live_sync::parse_socket_io_event(
                r#"["list:updated",{"list_id":1,"note_content":"Changed","note_version":5}]"#,
            )
            .unwrap(),
        );
        assert_eq!(app.note_detail_cache[&1]["note_version"], 4);
        assert_eq!(
            app.note_editor.as_ref().unwrap().document.to_markdown(),
            "Old"
        );
        assert!(app.live_refresh_after.is_some());
    }

    #[kramli_test_macros::tokio_test]
    async fn second_save_after_typing_submits_latest_revision_before_close() {
        let (api, requests) = api_with_responses(vec![
            json!({"id":1,"list_type":"note","note_delta":"[{\"insert\":\"BaseLocal\\n\"}]","note_version":5}).to_string(),
            json!({"id":1,"list_type":"note","note_delta":"[{\"insert\":\"BaseLocal!\\n\"}]","note_version":6}).to_string(),
        ]).await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(1, json!({"id":1,"list_type":"note","note_delta":"[{\"insert\":\"Base\\n\"}]","note_version":4}));
        app.open_editor().unwrap();
        app.note_editor
            .as_mut()
            .unwrap()
            .handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::empty()));
        app.note_editor.as_mut().unwrap().paste("Local");
        app.save_rich_note_editor();
        let first_save = app.next_operation_id;
        app.note_editor.as_mut().unwrap().paste("!");
        app.save_rich_note_editor_with_close(true);
        app.settle_operation(first_save).await.unwrap();
        assert!(app.note_editor.as_ref().is_some_and(|editor| editor.saving));
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.note_editor.is_none());
        assert_eq!(requests.await.unwrap().len(), 2);
    }

    #[kramli_test_macros::tokio_test]
    async fn escape_during_clean_save_waits_and_failure_keeps_editor() {
        let (api, _requests) = api_with_responses(vec!["not-json".to_string()]).await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(1, json!({"id":1,"list_type":"note","note_delta":"[{\"insert\":\"Base\\n\"}]","note_version":4}));
        app.open_editor().unwrap();
        app.note_editor.as_mut().unwrap().paste("Local");
        app.save_rich_note_editor();
        app.handle_note_editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
        assert!(app
            .note_editor
            .as_ref()
            .is_some_and(|editor| editor.close_after_save));
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app
            .note_editor
            .as_ref()
            .is_some_and(|editor| editor.status.is_some()));
    }

    #[kramli_test_macros::tokio_test]
    async fn malformed_successful_note_save_is_an_error_and_not_closed() {
        let (api, _requests) = api_with_responses(vec![json!({"id":1}).to_string()]).await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(1, json!({"id":1,"list_type":"note","note_delta":"[{\"insert\":\"Base\\n\"}]","note_version":4}));
        app.open_editor().unwrap();
        app.note_editor.as_mut().unwrap().paste("Local");
        app.save_rich_note_editor_with_close(true);
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.status_is_error);
        assert!(app
            .note_editor
            .as_ref()
            .is_some_and(|editor| editor.status.is_some()));
        app.save_rich_note_editor();
        assert!(!app.note_editor.as_ref().unwrap().saving);
        assert_eq!(app.note_detail_cache[&1]["note_version"], 4);
        assert!(app.note_detail_cache[&1]["note_delta"]
            .as_str()
            .unwrap()
            .contains("Base"));
    }

    #[kramli_test_macros::test]
    fn dirty_note_quit_confirmation_is_visible() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.note_editor = Some(NoteEditorState::new(
            1,
            NoteDocument::from_delta("[{\"insert\":\"Base\\n\"}]", 4).unwrap(),
        ));
        app.note_editor.as_mut().unwrap().paste("dirty");
        app.request_quit();
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(rendered.contains(&tr("tui-footer-quit")));
        let body = tr("tui-confirm-discard-body");
        assert!(body.split_whitespace().all(|word| rendered.contains(word)));
    }

    #[kramli_test_macros::tokio_test]
    async fn stale_item_load_cannot_replace_newer_request_result() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items_generations.insert(1, 2);
        app.apply_items_result(1, 1, Ok(vec![sample_item(1, "Stale")]));
        assert!(app.items.is_empty());
        app.apply_items_result(2, 1, Ok(vec![sample_item(2, "Current")]));
        assert_eq!(app.items[0].text, "Current");
    }

    #[kramli_test_macros::test]
    fn responsive_layout_uses_list_menu_and_fixed_rail_at_expected_widths() {
        let area = Rect::new(0, 0, 80, 24);
        let narrow = ui_layout_for_width(area, true, area.width);
        assert_eq!(narrow.lists.width, 0);
        assert_eq!(narrow.content.width, 80);
        let wide = ui_layout_for_width(Rect::new(0, 0, 140, 40), true, 140);
        assert_eq!(wide.lists.width, 30);
        assert_eq!(wide.content.width, 110);
    }

    #[kramli_test_macros::tokio_test]
    async fn narrow_list_selection_returns_to_work_view() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.switch_mode(ViewMode::Lists);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.focus, FocusPane::Items);
        assert_eq!(app.mode, ViewMode::List);

        app.switch_mode(ViewMode::Lists);
        app.select_list_panel_row(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::empty(),
            },
            Rect::new(0, 0, 80, 1),
        );
        assert_eq!(app.focus, FocusPane::Items);
        assert_eq!(app.mode, ViewMode::List);
    }

    #[kramli_test_macros::tokio_test]
    async fn confirmation_mouse_requires_explicit_accept() {
        let area = Rect::new(0, 0, 80, 24);
        let layout = workspace::confirmation_layout(area);
        let mut app = test_app();
        app.confirmation = Some(interaction::ConfirmationKind::DeleteItem {
            item_id: 1,
            text: "Keep me".to_string(),
        });
        app.handle_editor_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.outer.x + 2,
                layout.outer.y + 1,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.confirmation.is_some());
        assert!(!app.should_quit);

        app.handle_editor_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.cancel.x + 1,
                layout.cancel.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.confirmation.is_none());
    }

    #[kramli_test_macros::tokio_test]
    async fn palette_mouse_selects_actions_and_only_outside_dismisses() {
        let area = Rect::new(0, 0, 100, 30);
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Task")];
        app.open_palette();
        let (outer, inner) = centered_popup(area, 44, 72, 10, 20);
        app.handle_editor_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                inner.x,
                inner.y + 2,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.editor.is_some());
        assert_eq!(app.editor.as_ref().unwrap().mode, EditorMode::QuickAdd);

        app.open_palette();
        app.handle_editor_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                outer.x + 2,
                inner.y + 1,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().mode, EditorMode::Palette);

        app.handle_editor_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0), area)
            .await
            .unwrap();
        assert!(app.editor.is_none());
    }

    #[kramli_test_macros::test]
    fn footer_hit_targets_do_not_overlap_palette_button() {
        let bindings = KeyBindings {
            bindings: default_key_bindings(),
        };
        for width in [40, 42, 72, 120] {
            let area = Rect::new(0, 0, width, 6);
            let palette = palette_button_rect(area);
            for (action, button) in footer_buttons(area, &bindings) {
                assert!(
                    button.x + button.width <= palette.x,
                    "width {width}, action {action:?}: {button:?} overlaps {palette:?}"
                );
            }
        }
        assert!(palette_button_rect(Rect::new(0, 0, 24, 6)).width == 0);
    }

    #[kramli_test_macros::tokio_test]
    async fn runtime_mouse_scroll_reaches_active_note_editor() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.note_editor = Some(NoteEditorState::new(
            1,
            NoteDocument::from_delta("[{\"insert\":\"First\\n\"}]", 4).unwrap(),
        ));
        app.editor = Some(EditorState::blank(EditorMode::Edit, Some(1)));

        assert!(handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Mouse(mouse(MouseEventKind::ScrollDown, 10, 10)),
        )
        .await
        .expect("note editor mouse event should be handled"));
        assert_eq!(app.note_editor.as_ref().unwrap().view_scroll, 3);
        assert!(app.editor.is_some());

        assert!(handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Mouse(mouse(MouseEventKind::ScrollUp, 10, 10)),
        )
        .await
        .expect("note editor mouse event should be handled"));
        assert_eq!(app.note_editor.as_ref().unwrap().view_scroll, 0);
    }

    #[kramli_test_macros::tokio_test]
    async fn note_editor_actions_use_existing_save_and_close_handlers() {
        fn click_for_action(
            list_id: i64,
            document: &NoteDocument,
            area: Rect,
            expected: NoteEditorAction,
        ) -> MouseEvent {
            for row in area.y..area.bottom() {
                for column in area.x..area.right() {
                    let candidate = mouse(MouseEventKind::Down(MouseButton::Left), column, row);
                    let mut probe = NoteEditorState::new(list_id, document.clone());
                    if probe.handle_mouse(candidate, area) == expected {
                        return candidate;
                    }
                }
            }
            panic!("no note editor mouse target produces {expected:?}");
        }

        let updated = json!({
            "id": 1,
            "list_type": "note",
            "note_content": "First",
            "note_delta": "[{\"insert\":\"First\\n\"}]",
            "note_version": 5
        });
        let (api, requests) =
            api_with_responses(vec![updated.to_string(), updated.to_string()]).await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        let document = NoteDocument::from_delta("[{\"insert\":\"First\\n\"}]", 4).unwrap();
        let area = Rect::new(0, 0, 80, 24);
        app.note_editor = Some(NoteEditorState::new(1, document.clone()));
        app.handle_note_editor_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        let save_operation = app.next_operation_id;
        assert!(app.note_editor.as_ref().unwrap().saving);
        assert!(!app.note_editor.as_ref().unwrap().close_after_save);
        app.settle_operation(save_operation).await.unwrap();
        assert!(app.note_editor.as_ref().is_some_and(|editor| {
            !editor.saving && !editor.close_after_save && !editor.document.is_dirty()
        }));

        let save_click = click_for_action(1, &document, area, NoteEditorAction::SaveAndClose);
        app.handle_note_editor_mouse(save_click, area);
        let save_and_close_operation = app.next_operation_id;
        assert!(app.note_editor.as_ref().unwrap().saving);
        assert!(app.note_editor.as_ref().unwrap().close_after_save);
        app.settle_operation(save_and_close_operation)
            .await
            .unwrap();
        assert!(app.note_editor.is_none());

        let document = NoteDocument::from_delta("[{\"insert\":\"First\\n\"}]", 5).unwrap();
        let close_click = click_for_action(1, &document, area, NoteEditorAction::Close);
        app.note_editor = Some(NoteEditorState::new(1, document));
        app.handle_note_editor_mouse(close_click, area);
        assert!(app.note_editor.is_none());
        assert_eq!(requests.await.unwrap().len(), 2);
    }

    #[kramli_test_macros::tokio_test]
    async fn plain_note_editor_saves_versioned_delta() {
        let updated = json!({
            "id": 1,
            "name": "Notes",
            "list_type": "note",
            "note_content": "First\nSecond",
            "note_delta": "[{\"insert\":\"First\\nSecond\\n\"}]",
            "note_version": 5
        });
        let (api, requests) = api_with_responses(vec![updated.to_string()]).await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(
            1,
            json!({
                "id": 1,
                "list_type": "note",
                "note_content": "First",
                "note_delta": "[{\"insert\":\"First\\n\"}]",
                "note_version": 4
            }),
        );
        app.open_editor().expect("plain note should open");
        app.handle_note_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        app.note_editor.as_mut().unwrap().paste("\nSecond");
        app.handle_note_editor_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        app.settle_operation(app.next_operation_id).await.unwrap();

        assert!(app.note_editor.is_some());
        assert!(!app.note_editor.as_ref().unwrap().document.is_dirty());
        assert_eq!(app.status, Some(tr("tui-note-saved")));
        assert_eq!(
            app.note_detail_cache.get(&1).and_then(note_content),
            Some("First\nSecond")
        );
        let requests = requests.await.unwrap();
        assert!(requests[0].starts_with("PUT /api/lists/1 HTTP/1.1"));
    }

    #[kramli_test_macros::tokio_test]
    async fn note_editor_save_and_close_closes_only_after_successful_save() {
        async fn app_for_save_and_close(
            response: String,
        ) -> (App, tokio::task::JoinHandle<Vec<String>>) {
            let (api, requests) = api_with_responses(vec![response]).await;
            let mut app = App::new(api);
            let mut note = test_list();
            note.list_type = Some("note".to_string());
            app.lists = vec![note];
            app.note_detail_cache.insert(
                1,
                json!({
                    "id": 1, "list_type": "note", "note_content": "Saved",
                    "note_delta": "[{\"insert\":\"Saved\\n\"}]", "note_version": 4
                }),
            );
            app.open_editor().unwrap();
            app.handle_note_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
            for ch in "Changed".chars() {
                app.handle_note_editor_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty()));
            }
            app.handle_note_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
            assert!(app.note_editor.is_some());
            assert!(app.note_editor.as_ref().unwrap().saving);
            (app, requests)
        }

        let updated = json!({
            "id": 1, "list_type": "note", "note_content": "ChangedSaved",
            "note_delta": "[{\"insert\":\"ChangedSaved\\n\"}]", "note_version": 5
        });
        let (mut app, requests) = app_for_save_and_close(updated.to_string()).await;
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(
            app.note_editor.is_none(),
            "editor status: {:?}; app status: {:?}",
            app.note_editor.as_ref().map(|editor| (
                &editor.status,
                editor.close_after_save,
                editor.document.to_markdown()
            )),
            app.status
        );
        assert_eq!(app.status, Some(tr("tui-note-saved")));
        assert_eq!(requests.await.unwrap().len(), 1);

        let (mut app, requests) = app_for_save_and_close("not-json".to_string()).await;
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.note_editor.is_some());
        assert!(!app.note_editor.as_ref().unwrap().saving);
        assert!(app.note_editor.as_ref().unwrap().close_after_save);
        assert!(app.status_is_error);
        assert_eq!(requests.await.unwrap().len(), 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn stale_note_save_never_closes_or_rebases_another_editor() {
        let updated = json!({
            "id": 1, "list_type": "note", "note_content": "Saved",
            "note_delta": "[{\"insert\":\"Saved\\n\"}]", "note_version": 5
        });
        let (api, requests) = api_with_responses(vec![updated.to_string()]).await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.save_rich_note_editor_with_close(true);
        assert!(app.note_editor.is_none());
        app.note_editor = Some(crate::note_editor::NoteEditorState::new(
            1,
            NoteDocument::from_delta("[{\"insert\":\"First\\n\"}]", 4).unwrap(),
        ));
        let first_instance = app.note_editor.as_ref().unwrap().instance_id;
        app.save_rich_note_editor_with_close(true);
        app.note_editor = Some(crate::note_editor::NoteEditorState::new(
            2,
            NoteDocument::from_delta("[{\"insert\":\"Other note\\n\"}]", 1).unwrap(),
        ));
        app.settle_operation(app.next_operation_id).await.unwrap();
        let editor = app.note_editor.as_ref().expect("other note must stay open");
        assert_eq!(editor.list_id, 2);
        assert_eq!(editor.document.to_markdown(), "Other note");
        assert_ne!(editor.instance_id, first_instance);
        assert_eq!(requests.await.unwrap().len(), 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn save_and_close_during_active_save_registers_close_for_the_submitted_revision() {
        let updated = json!({
            "id": 1, "list_type": "note", "note_content": "First",
            "note_delta": "[{\"insert\":\"First\\n\"}]", "note_version": 5
        });
        let (api, requests) = api_with_responses(vec![updated.to_string()]).await;
        let mut app = App::new(api);
        app.note_editor = Some(crate::note_editor::NoteEditorState::new(
            1,
            NoteDocument::from_delta("[{\"insert\":\"First\\n\"}]", 4).unwrap(),
        ));
        app.handle_note_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        app.save_rich_note_editor_with_close(false);
        assert!(app.note_editor.as_ref().unwrap().saving);
        app.save_rich_note_editor_with_close(true);
        assert!(app.note_editor.as_ref().unwrap().close_after_save);
        let operation_id = app
            .note_editor
            .as_ref()
            .and_then(|editor| editor.pending_operation_id)
            .expect("close upgrade retains the active save operation");
        let close_snapshot = app.pending_operations.get(&operation_id).map(|_| {
            let editor = app.note_editor.as_ref().unwrap();
            (editor.instance_id, editor.revision, editor.close_after_save)
        });
        app.settle_operation(operation_id).await.unwrap();
        assert!(
            app.note_editor.is_none(),
            "operation: {operation_id}, close snapshot: {close_snapshot:?}; editor: {:?}; app status: {:?}",
            app.note_editor.as_ref().map(|editor| (
                editor.instance_id,
                editor.revision,
                editor.close_after_save,
                editor.saving,
                &editor.status,
                editor.document.to_markdown(),
            )),
            app.status,
        );
        assert_eq!(requests.await.unwrap().len(), 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn editing_after_save_and_close_cancels_close_but_keeps_async_save_acknowledgement() {
        let updated = json!({
            "id": 1, "list_type": "note", "note_content": "ChangedSaved",
            "note_delta": "[{\"insert\":\"ChangedSaved\\n\"}]", "note_version": 5
        });
        let (api, requests) = api_with_responses(vec![updated.to_string()]).await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(
            1,
            json!({
                "id": 1, "list_type": "note", "note_content": "Saved",
                "note_delta": "[{\"insert\":\"Saved\\n\"}]", "note_version": 4
            }),
        );
        app.open_editor().unwrap();
        for ch in "Changed".chars() {
            app.handle_note_editor_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty()));
        }
        app.handle_note_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        app.handle_note_editor_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::empty()));
        app.settle_operation(app.next_operation_id).await.unwrap();
        let editor = app
            .note_editor
            .as_ref()
            .expect("continued editing keeps editor");
        assert_eq!(editor.document.to_markdown(), "Changed!Saved");
        assert!(!editor.close_after_save);
        assert!(!editor.saving);
        assert_eq!(requests.await.unwrap().len(), 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn failed_note_save_preserves_unsaved_text() {
        let (api, requests) = api_with_responses(vec!["not-json".to_string()]).await;
        let mut app = App::new(api);
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.insert(
            1,
            json!({
                "id": 1,
                "list_type": "note",
                "note_content": "Saved",
                "note_delta": "[{\"insert\":\"Saved\\n\"}]",
                "note_version": 4
            }),
        );
        app.open_editor().unwrap();
        app.note_editor
            .as_mut()
            .unwrap()
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        app.note_editor.as_mut().unwrap().paste("\nUnsaved\ntext");

        app.save_rich_note_editor();
        app.settle_operation(app.next_operation_id).await.unwrap();

        assert!(app
            .note_editor
            .as_ref()
            .is_some_and(|editor| editor.document.to_markdown().contains("Unsaved\ntext")));
        assert!(app
            .status
            .as_deref()
            .is_some_and(|status| !status.is_empty()));
        assert_eq!(requests.await.unwrap().len(), 1);
    }

    #[kramli_test_macros::test]
    fn open_attachment_editor_requires_selected_item() {
        let mut app = test_app();
        app.items.clear();
        app.open_attachment_editor().unwrap();
        assert!(app.editor.is_none());
        assert_eq!(app.status, Some(tr("output-no-items")));
    }

    #[kramli_test_macros::tokio_test]
    async fn attachment_editor_uploads_selected_item_file() {
        let cwd = std::env::current_dir().expect("cwd");
        let root = cwd.join(format!("kramli-tui-attach-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let png = root.join("item.png");
        fs::write(&png, [137, 80, 78, 71]).unwrap();

        let (api, requests) = api_with_responses(vec![json!({
            "attachment": {
                "id": 3,
                "filename": "item.png",
                "original_filename": "item.png"
            }
        })
        .to_string()])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(5, "Milk")];
        app.selected_item = 0;

        app.open_attachment_editor().unwrap();
        app.editor.as_mut().unwrap().text = png.to_str().expect("png path utf-8").to_string();
        app.save_editor().await.unwrap();

        assert!(app.editor.is_none());
        assert!(app.status.is_some());
        let requests = requests.await.unwrap();
        assert!(requests[0].contains("POST /api/items/5/attachments"));
        let _ = fs::remove_dir_all(root);
    }

    #[kramli_test_macros::tokio_test]
    async fn attachment_editor_requires_non_empty_path() {
        let mut app = test_app();
        app.items = vec![sample_item(5, "Milk")];
        app.selected_item = 0;
        app.open_attachment_editor().unwrap();
        app.save_editor().await.unwrap();
        assert!(app.editor.is_some());
        assert_eq!(app.status, Some(tr("attachment-path-required")));
    }

    #[kramli_test_macros::tokio_test]
    async fn save_editor_rejects_empty_text_invalid_due_and_progress() {
        let (api, requests) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        app.selected_item = 0;

        app.open_editor().unwrap();

        app.editor.as_mut().unwrap().text = "   ".to_string();
        app.save_editor().await.unwrap();
        assert!(app.editor.is_some());
        assert_eq!(app.status, Some(tr("label-text")));

        app.editor.as_mut().unwrap().text = "Milk".to_string();
        app.editor.as_mut().unwrap().due_date = "2026-02-29".to_string();
        app.save_editor().await.unwrap();
        assert!(app.editor.is_some());
        assert_eq!(
            app.status,
            Some(format!(
                "{}: YYYY-MM-DD",
                tr("label-due").trim_end_matches(':')
            ))
        );

        app.editor.as_mut().unwrap().due_date = "2026-08-01".to_string();
        app.editor.as_mut().unwrap().progress = "NotAValidState".to_string();
        app.save_editor().await.unwrap();
        assert!(app.editor.is_some());
        assert!(app.status.as_deref().is_some_and(|status| {
            status.contains(tr("label-state").trim_end_matches(':')) && status.contains(" | ")
        }));

        assert!(requests.await.unwrap().is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn footer_crud_actions_toggle_delete_members_invite_undo() {
        crate::test_env::with_env_lock_async(|| async {
            let previous_auto_handoff = std::env::var_os(KRAMLI_AUTO_HANDOFF_ENV);
            std::env::set_var(KRAMLI_AUTO_HANDOFF_ENV, "0");

            let (api, requests) = api_with_responses(vec![
                serde_json::json!({"id": 1, "list_id": 1, "text": "Milk", "is_done": true})
                    .to_string(),
                serde_json::json!({"ok": true}).to_string(),
                serde_json::json!([{"display_name": "Ada"}]).to_string(),
                serde_json::json!({"invite_url": "https://kram.li/i/from-test"}).to_string(),
                serde_json::json!({}).to_string(),
                serde_json::json!([{"id": 1, "list_id": 1, "text": "Milk", "is_done": false}])
                    .to_string(),
            ])
            .await;
            let mut app = App::new(api);
            app.lists = vec![test_list()];
            app.items = vec![sample_item(1, "Milk")];
            app.items_cache.insert(1, app.items.clone());
            app.comments_cache.insert(1, Vec::new());

            app.trigger_footer_action(FooterAction::ToggleDone)
                .await
                .unwrap();
            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            assert_eq!(app.items[0].is_done, Some(true));

            app.trigger_footer_action(FooterAction::Delete)
                .await
                .unwrap();
            assert!(!app.items.is_empty());
            app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            assert!(app.items.is_empty());

            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            app.trigger_footer_action(FooterAction::Members)
                .await
                .unwrap();
            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            assert!(app
                .status
                .as_deref()
                .is_some_and(|value| value.contains("Ada")));

            app.trigger_footer_action(FooterAction::Invite)
                .await
                .unwrap();
            let invite_operation = app.next_operation_id;
            app.settle_operation(invite_operation).await.unwrap();
            assert!(app
                .status
                .as_deref()
                .is_some_and(|value| value.contains("https://kram.li/i/from-test")));

            app.trigger_footer_action(FooterAction::Undo).await.unwrap();
            app.settle_next_operation().await.unwrap();
            let Some(LoadMessage::Items {
                generation,
                list_id,
                result,
            }) = app.rx.recv().await
            else {
                panic!("undo should refresh the selected list");
            };
            app.apply_items_result(generation, list_id, result);
            assert_eq!(app.items.len(), 1);

            let requests = requests.await.expect("test server should finish");
            assert_eq!(
                requests,
                vec![
                    "PATCH /api/items/1/done HTTP/1.1",
                    "DELETE /api/items/1 HTTP/1.1",
                    "GET /api/lists/1/members HTTP/1.1",
                    "POST /api/lists/1/invite-link HTTP/1.1",
                    "POST /api/lists/1/undo HTTP/1.1",
                    "GET /api/lists/1/items HTTP/1.1",
                ]
            );

            restore_env_var(KRAMLI_AUTO_HANDOFF_ENV, previous_auto_handoff);
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn legal_consent_keyboard_accepts_terms() {
        let (api, requests) = api_with_responses(vec![
            serde_json::json!({"legal": {"pending": []}}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.legal_consent_pending = true;
        app.legal_pending_docs = vec!["agb".to_string(), "privacy".to_string()];

        app.handle_legal_consent_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));

        assert!(app.legal_accepting);
        assert_eq!(app.status, Some(tr("tui-legal-consent-submitting")));

        let message = app.rx.recv().await.expect("accept terms should load");
        match message {
            LoadMessage::AcceptTerms { result } => app.apply_accept_terms_result(result),
            _ => panic!("accept terms message expected"),
        }

        assert!(!app.legal_consent_pending);
        assert!(!app.legal_accepting);
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["POST /api/accept-terms HTTP/1.1"]);
    }

    #[kramli_test_macros::test]
    fn beta_consent_decline_sets_should_quit() {
        let mut app = test_app();
        app.beta_consent_pending = true;
        app.should_quit = false;

        app.handle_beta_consent_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
        assert!(app.should_quit);

        app.should_quit = false;
        app.handle_beta_consent_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::empty()));
        assert!(app.should_quit);
    }

    #[kramli_test_macros::tokio_test]
    async fn link_preview_open_external_url_sets_status() {
        let (api, requests) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Link item")];
        app.link_previews.insert(
            item_preview_owner(1),
            vec![test_link_preview(
                "https://kramli.de/privacy",
                Some(LinkPreviewActionKind::Open),
                None,
            )],
        );

        app.activate_link_preview().await.unwrap();
        assert_eq!(app.status, Some(tr("link-preview-open")));
        assert!(requests.await.unwrap().is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_ctrl_arrow_shifts_due_hours() {
        let (api, requests) = api_with_responses(vec![serde_json::json!({
            "id": 1,
            "list_id": 1,
            "text": "Scheduled",
            "is_done": false,
            "due_date": "2026-07-15T08:00"
        })
        .to_string()])
        .await;
        let mut app = App::new(api);
        app.mode = ViewMode::Calendar;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Scheduled")];
        app.items[0].due_date = Some("2026-07-15T09:00".to_string());
        app.selected_item = 0;
        app.comments_cache.insert(1, Vec::new());
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 15,
        });

        let changed = app
            .move_calendar_selection_by_key(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL), -1)
            .await
            .unwrap();
        assert!(changed);
        assert_eq!(app.items[0].due_date.as_deref(), Some("2026-07-15T08:00"));
        assert_eq!(app.status, Some(tr("cli-item-updated")));

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["PUT /api/items/1 HTTP/1.1"]);
    }

    fn test_attachment(id: i64, filename: Option<&str>, mime_type: Option<&str>) -> Attachment {
        Attachment {
            id,
            filename: filename.map(str::to_string),
            original_filename: None,
            mime_type: mime_type.map(str::to_string),
            file_size: None,
            url: Some(format!("/uploads/{id}")),
            position: None,
            sensitive: None,
            context: None,
            alt_text: None,
        }
    }

    #[kramli_test_macros::test]
    fn extracts_html_note_image_sources() {
        assert_eq!(
            extract_note_image_source(r#"<p>Text</p><img class="x" src="/uploads/item.jpg">"#),
            Some("/uploads/item.jpg".to_string())
        );
        assert_eq!(
            extract_note_image_source(r#"<img data-src='https://example.test/a.webp'>"#),
            Some("https://example.test/a.webp".to_string())
        );
    }

    #[kramli_test_macros::test]
    fn extracts_markdown_note_image_sources() {
        assert_eq!(
            extract_note_image_source("before ![photo](https://example.test/p.png) after"),
            Some("https://example.test/p.png".to_string())
        );
    }

    #[kramli_test_macros::test]
    fn rejects_data_image_sources_for_external_opening() {
        assert_eq!(
            extract_note_image_source(r#"<img src="data:image/png;base64,abc">"#),
            None
        );
    }

    #[kramli_test_macros::test]
    fn image_source_helpers_cover_scheme_extension_and_temp_paths() {
        assert_eq!(valid_image_source(" javascript:alert(1) "), None);
        assert_eq!(valid_image_source("mailto:test@example.com"), None);
        assert_eq!(valid_image_source("tel:+410000000"), None);
        assert_eq!(
            valid_image_source(" 'https://example.test/photo.jpeg?size=large' "),
            Some("https://example.test/photo.jpeg?size=large".to_string())
        );
        assert_eq!(valid_image_source("  "), None);

        assert_eq!(image_extension_from_source("/a/photo.png?x=1"), "png");
        assert_eq!(image_extension_from_source("/a/photo.jpeg#frag"), "jpeg");
        assert_eq!(image_extension_from_source("/a/photo.jpg"), "jpg");
        assert_eq!(image_extension_from_source("/a/photo.webp"), "webp");
        assert_eq!(image_extension_from_source("/a/photo.gif"), "gif");
        assert_eq!(image_extension_from_source("/a/photo.bmp"), "bmp");
        assert_eq!(image_extension_from_source("/a/photo.heic"), "heic");
        assert_eq!(image_extension_from_source("/a/photo.avif"), "avif");
        assert_eq!(image_extension_from_source("/a/photo"), "jpg");

        let path = temp_image_path("https://example.test/photo.png?x=1");
        assert_eq!(
            path.extension().and_then(|value| value.to_str()),
            Some("png")
        );
        assert!(path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|name| name.starts_with("kramli-cli-image-")));
    }

    #[kramli_test_macros::test]
    fn image_source_helpers_cover_attachment_and_parser_edge_cases() {
        let mut attachment = test_attachment(1, None, Some("image/png"));
        assert!(is_image_attachment(&attachment));

        attachment.mime_type = None;
        attachment.filename = Some("photo.AVIF".to_string());
        assert!(is_image_attachment(&attachment));

        attachment.filename = Some("notes.txt".to_string());
        assert!(!is_image_attachment(&attachment));

        assert_eq!(
            html_attr_value(r#"<img src=https://example.test/plain.png>"#, "src"),
            Some("https://example.test/plain.png".to_string())
        );
        assert_eq!(html_attr_value("src=", "src"), None);

        assert_eq!(extract_markdown_image_source("![broken"), None);
        assert_eq!(
            extract_markdown_image_source("![alt](https://example.test/photo.png"),
            None
        );
        assert_eq!(
            extract_markdown_image_source(
                "![bad](javascript:alert) and ![ok](https://example.test/photo.png)",
            ),
            Some("https://example.test/photo.png".to_string())
        );
    }

    #[kramli_test_macros::test]
    fn item_display_helpers_cover_dates_reminders_and_filters() {
        assert_eq!(date_with_time_display(None, Some("08:00")), "-");
        assert_eq!(
            date_with_time_display(Some("2026-01-02T09:10:11Z"), None),
            "2026-01-02"
        );
        assert_eq!(
            date_with_time_display(Some("2026-01-02"), Some(" 08:00 ")),
            "2026-01-02 08:00"
        );
        assert_eq!(
            reminder_offsets_display(&[30, 60, 120, 1440, 2880]),
            "30m, 1h, 2h, 1d, 2d"
        );

        let mut item = sample_item(1, "Buy milk");
        item.notes = Some("<p>Remember bread</p>".to_string());
        item.priority = Some("High".to_string());
        item.tags = Some(vec!["Dairy".to_string(), "Weekend".to_string()]);

        assert!(item_matches_filter(&item, "milk"));
        assert!(item_matches_filter(&item, "bread"));
        assert!(item_matches_filter(&item, "high"));
        assert!(item_matches_filter(&item, "weekend"));
        assert!(!item_matches_filter(&item, "hardware"));
    }

    #[kramli_test_macros::test]
    fn render_helpers_cover_list_detail_footer_and_consent_overlays() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.profile_name = Some("Ada Lovelace".to_string());
        app.status = Some("ready".to_string());
        app.focus = FocusPane::Items;
        app.lists = vec![test_shopping_list(
            1,
            "Groceries",
            Some("bi-cart-fill"),
            Some(9),
            Some("Home / Weekly"),
            true,
        )];
        app.selected_list = 0;

        let mut item = sample_item(1, "Buy milk");
        item.due_date = Some("2026-01-02".to_string());
        item.due_time = Some("08:30".to_string());
        item.planned_date = Some("2026-01-01".to_string());
        item.planned_time = Some("18:00".to_string());
        item.repeat_label = Some("weekly".to_string());
        item.reminder = Some(true);
        item.reminder_time = Some("07:30".to_string());
        item.reminder_offsets = Some(vec![30, 60, 1440]);
        item.travel_time_minutes = Some(15);
        item.priority = Some("high".to_string());
        item.tags = Some(vec!["dairy".to_string()]);
        item.notes = Some("<p>Cold aisle</p>".to_string());
        item.comment_count = Some(2);
        item.image_url = Some("https://example.test/milk.jpg".to_string());
        app.items = vec![item];
        app.comments_cache.insert(
            1,
            vec![ItemComment {
                id: 1,
                text: Some("Fresh".to_string()),
                user_id: Some(2),
                user_name: Some("Grace".to_string()),
                user_email: None,
                created_at: Some("2026-01-01".to_string()),
            }],
        );
        app.detail_image_note = Some("inline images disabled".to_string());

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        app.beta_consent_pending = true;
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        app.beta_consent_pending = false;
        app.legal_consent_pending = true;
        app.legal_pending_docs = vec!["agb".to_string(), "privacy".to_string()];
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
    }

    #[kramli_test_macros::test]
    fn render_helpers_cover_image_editor_help_and_mode_branches() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.profile_name = Some("Ada Lovelace".to_string());
        app.lists = vec![test_shopping_list(
            1,
            "Groceries",
            Some("bi-cart-fill"),
            Some(9),
            Some("Home / Weekly"),
            true,
        )];
        app.selected_list = 0;

        let image_source = "https://example.test/milk.jpg".to_string();
        let mut item = sample_item(1, "Buy milk");
        item.image_url = Some(image_source.clone());
        app.items = vec![item];
        app.detail_image = Some(DetailImageState {
            source: image_source,
            protocol: app
                .picker
                .new_resize_protocol(DynamicImage::new_rgba8(2, 2)),
        });
        app.profile_image = Some(DetailImageState {
            source: "https://example.test/profile.png".to_string(),
            protocol: app
                .picker
                .new_resize_protocol(DynamicImage::new_rgba8(2, 2)),
        });
        app.show_help = true;
        app.open_filter_editor().expect("filter editor should open");

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        app.show_help = false;
        app.editor = None;
        app.mode = ViewMode::Kanban;
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        app.mode = ViewMode::Calendar;
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        app.legal_consent_pending = true;
        app.legal_accepting = true;
        app.legal_pending_docs.clear();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
    }

    #[kramli_test_macros::test]
    fn render_helpers_cover_kanban_calendar_drag_and_editor_variants() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.lists[0].states = Some(vec![
            ApiListState {
                name: Some("Inbox".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Doing".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Review".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Blocked".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Done".to_string()),
                color: None,
                is_done: Some(true),
            },
        ]);
        app.items = (0..24)
            .map(|index| {
                let mut item = sample_item(index + 1, &format!("Task {index}"));
                item.progress = Some(if index % 2 == 0 {
                    "Review".to_string()
                } else {
                    "Doing".to_string()
                });
                item
            })
            .collect();
        app.selected_item = 18;
        app.mode = ViewMode::Kanban;
        app.focus = FocusPane::Items;
        app.kanban_drag_item = Some(3);
        app.kanban_drag_started = true;
        app.kanban_drag_target_column = Some(2);

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(48, 12)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        app.mode = ViewMode::Calendar;
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 15,
        });
        app.calendar_drag_item = Some(0);
        app.calendar_drag_started = true;
        app.calendar_drag_target_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 16,
        });
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        app.calendar_drag_target_date = None;
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        fn editor_for_mode(mode: EditorMode) -> EditorState {
            EditorState {
                mode,
                item_id: Some(1),
                text: "Alpha".to_string(),
                due_date: "2026-07-15".to_string(),
                due_time: "09:00".to_string(),
                planned_date: "2026-07-14".to_string(),
                planned_time: "18:00".to_string(),
                reminder: "on".to_string(),
                reminder_time: "08:30".to_string(),
                reminder_offsets: "30".to_string(),
                travel_time_minutes: "15".to_string(),
                priority: "high".to_string(),
                tags: "x,y".to_string(),
                progress: "Review".to_string(),
                habit: String::default(),
                health_metric: String::default(),
                health_threshold: String::default(),
                health_workout_type: String::default(),
                notes: "note".to_string(),
                active_field: EditorField::Progress,
                ..EditorState::blank(EditorMode::Edit, Some(1))
            }
        }

        app.mode = ViewMode::List;
        app.calendar_drag_item = None;
        app.calendar_drag_started = false;
        app.editor = Some(editor_for_mode(EditorMode::Create));
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        app.editor = Some(editor_for_mode(EditorMode::Edit));
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();

        let mut comment_editor = editor_for_mode(EditorMode::Comment);
        comment_editor.active_field = EditorField::Text;
        app.editor = Some(comment_editor);
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
    }

    #[kramli_test_macros::test]
    fn footer_action_metadata_covers_shortcuts_labels_and_env_names() {
        let actions = [
            FooterAction::Add,
            FooterAction::Refresh,
            FooterAction::Filter,
            FooterAction::Edit,
            FooterAction::ToggleDone,
            FooterAction::Delete,
            FooterAction::OpenImage,
            FooterAction::Comment,
            FooterAction::Undo,
            FooterAction::Members,
            FooterAction::Invite,
            FooterAction::Help,
            FooterAction::Quit,
        ];
        for action in actions {
            assert!(!action.chip_shortcut().is_empty());
            assert!(!action.chip_label().is_empty());
            assert!(action.key_env_name().starts_with("KRAMLI_TUI_KEY_"));
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn editor_save_helpers_cover_progress_and_reminder_body_paths() {
        let (api, requests) = api_with_responses(vec![
            serde_json::json!({
                "id": 1,
                "list_id": 1,
                "text": "Edited",
                "is_done": false,
                "progress": "CustomState"
            })
            .to_string(),
            serde_json::json!({
                "id": 2,
                "list_id": 1,
                "text": "Created",
                "is_done": false,
                "progress": "Open"
            })
            .to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Original")];
        app.items[0].progress = Some("CustomState".to_string());
        app.comments_cache.insert(1, Vec::new());
        app.comments_cache.insert(2, Vec::new());

        app.open_comment_editor().unwrap();
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.mode),
            Some(EditorMode::Comment)
        );
        app.editor = None;

        app.editor = Some(EditorState {
            mode: EditorMode::Edit,
            item_id: Some(1),
            text: "Edited".to_string(),
            due_date: "2026-08-01".to_string(),
            due_time: "08:00".to_string(),
            planned_date: "2026-07-31".to_string(),
            planned_time: "19:00".to_string(),
            reminder: String::default(),
            reminder_time: "07:30".to_string(),
            reminder_offsets: "15, 60".to_string(),
            travel_time_minutes: "20".to_string(),
            priority: "high".to_string(),
            tags: "x, y".to_string(),
            progress: "customstate".to_string(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: "memo".to_string(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Edit, Some(1))
        });
        app.save_editor().await.unwrap();

        app.editor = Some(EditorState {
            mode: EditorMode::Create,
            item_id: None,
            text: "Created".to_string(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: "off".to_string(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: app.default_progress_value(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Create, None)
        });
        app.save_editor().await.unwrap();

        let requests = requests.await.expect("test server should finish");
        assert_eq!(
            requests
                .iter()
                .map(|request| request.lines().next().unwrap_or_default().to_string())
                .collect::<Vec<_>>(),
            vec![
                "PUT /api/items/1 HTTP/1.1",
                "POST /api/lists/1/items HTTP/1.1"
            ]
        );
        assert_eq!(app.items.len(), 2);
        assert_eq!(app.selected_item, 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn move_helpers_cover_kanban_and_calendar_update_paths() {
        let (api, requests) = api_with_responses(vec![
            serde_json::json!({
                "id": 1,
                "list_id": 1,
                "text": "Alpha",
                "is_done": false,
                "progress": "Done"
            })
            .to_string(),
            serde_json::json!({
                "id": 1,
                "list_id": 1,
                "text": "Alpha",
                "is_done": true,
                "progress": "Done"
            })
            .to_string(),
            serde_json::json!({
                "id": 1,
                "list_id": 1,
                "text": "Alpha",
                "is_done": true,
                "progress": "Done",
                "due_date": "2026-09-10"
            })
            .to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.mode = ViewMode::List;
        app.lists = vec![test_list()];
        app.lists[0].states = Some(vec![
            ApiListState {
                name: Some("Inbox".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Done".to_string()),
                color: None,
                is_done: Some(true),
            },
        ]);
        app.items = vec![sample_item(1, "Alpha")];
        app.items[0].progress = Some("Inbox".to_string());
        app.items[0].is_done = Some(false);
        app.comments_cache.insert(1, Vec::new());

        app.move_item_to_kanban_column(0, 1).await.unwrap();
        assert_eq!(app.items[0].is_done, Some(true));
        assert_eq!(app.items[0].progress.as_deref(), Some("Done"));

        app.update_item_due_date(0, "2026-09-10".to_string())
            .await
            .unwrap();
        assert_eq!(app.calendar_selected_date.map(|date| date.day), Some(10));
        assert!(app.calendar_visible_month.is_some());

        let requests = requests.await.expect("test server should finish");
        assert_eq!(
            requests
                .iter()
                .map(|request| request.lines().next().unwrap_or_default().to_string())
                .collect::<Vec<_>>(),
            vec![
                "PUT /api/items/1 HTTP/1.1",
                "PATCH /api/items/1/done HTTP/1.1",
                "PUT /api/items/1 HTTP/1.1"
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn image_background_helpers_cover_spawn_and_error_paths() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Image item");
        item.image_url = Some("::bad-source".to_string());
        app.items = vec![item];
        app.selected_item = 0;

        app.set_inline_images_enabled(true);
        app.refresh_selected_image_background();
        assert_eq!(app.pending_detail_image.as_deref(), Some("::bad-source"));
        assert!(app.detail_image.is_none());

        app.profile_photo_url = Some("::bad-profile".to_string());
        app.refresh_profile_image_background();
        assert_eq!(app.pending_profile_image.as_deref(), Some("::bad-profile"));
        assert!(app.profile_image.is_none());

        app.set_inline_images_enabled(false);
        assert!(app.pending_detail_image.is_none());
        assert!(app.pending_profile_image.is_none());

        app.set_inline_images_enabled(true);
        app.pending_open_image = Some("::bad-source".to_string());
        app.apply_open_image_result("::bad-source".to_string(), Err("open failed".to_string()));
        assert!(app.pending_open_image.is_none());
        assert_eq!(app.status.as_deref(), Some("open failed"));

        app.set_inline_images_enabled(false);
        app.open_selected_image_background().unwrap();
        assert_eq!(app.pending_open_image.as_deref(), Some("::bad-source"));
        assert!(app.status.is_some());
    }

    #[kramli_test_macros::tokio_test]
    async fn profile_and_image_background_loaders_cover_success_paths() {
        let (api, requests) = api_with_responses(vec![
            serde_json::json!({"display_name": "Ada"}).to_string(),
            "detail-bytes".to_string(),
            "profile-bytes".to_string(),
        ])
        .await;

        let mut app = App::new(api);
        app.load_profile_background();

        for _ in 0..120 {
            let _ = app.drain_load_messages();
            if app.profile_name.as_deref() == Some("Ada") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(app.profile_name.as_deref(), Some("Ada"));

        app.set_inline_images_enabled(true);
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Image item");
        item.image_url = Some("/img/detail.png".to_string());
        app.items = vec![item];
        app.selected_item = 0;
        app.profile_photo_url = Some("/img/profile.png".to_string());

        app.refresh_selected_image_background();
        app.refresh_profile_image_background();

        for _ in 0..120 {
            let _ = app.drain_load_messages();
            if app.pending_detail_image.is_none() && app.pending_profile_image.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        assert!(app.pending_detail_image.is_none());
        assert!(app.pending_profile_image.is_none());

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests.len(), 3);
        assert!(requests.contains(&"GET /api/profile HTTP/1.1".to_string()));
        assert!(requests.contains(&"GET /img/detail.png HTTP/1.1".to_string()));
        assert!(requests.contains(&"GET /img/profile.png HTTP/1.1".to_string()));
    }

    #[kramli_test_macros::tokio_test]
    async fn external_image_loader_fetches_without_launching_os_app_in_tests() {
        let (api, requests) = api_with_responses(vec!["bytes".to_string()]).await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Open image");
        item.image_url = Some("/img/open.png".to_string());
        app.items = vec![item];
        app.selected_item = 0;

        app.open_selected_image_background()
            .expect("open image background should queue a load message");
        assert_eq!(app.pending_open_image.as_deref(), Some("/img/open.png"));

        for _ in 0..200 {
            let _ = app.drain_load_messages();
            if app.pending_open_image.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        assert!(app.pending_open_image.is_none());

        let downloaded_path = app
            .status
            .as_deref()
            .and_then(|status| status.strip_prefix(&format!("{}: ", tr("label-image"))))
            .map(PathBuf::from)
            .expect("successful image load should report its temporary path");
        assert!(downloaded_path.exists());
        tokio::fs::remove_file(&downloaded_path)
            .await
            .expect("temporary test image should be removable");

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /img/open.png HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn test_build_external_openers_never_launch_desktop_apps() {
        assert!(open_path(Path::new("/does/not/exist.png")).await.is_ok());
        assert!(open_url("https://example.test/").await.is_ok());
    }

    #[kramli_test_macros::tokio_test]
    async fn event_loop_and_runtime_event_helpers_cover_input_branches() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut app = test_app();
        app.should_quit = true;
        run_event_loop(&mut terminal, &mut app)
            .await
            .expect("event loop should exit immediately when quit is already set");

        let mut app = test_app();
        let release_key = KeyEvent {
            code: KeyCode::Char('x'),
            modifiers: KeyModifiers::empty(),
            kind: KeyEventKind::Release,
            state: crossterm::event::KeyEventState::empty(),
        };
        assert!(
            !handle_runtime_event(&mut terminal, &mut app, Event::Key(release_key))
                .await
                .expect("release key should be ignored")
        );

        assert!(handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        )
        .await
        .expect("global quit key should be handled"));
        assert!(app.should_quit);

        app.should_quit = false;
        app.beta_consent_pending = true;
        assert!(handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 2)),
        )
        .await
        .expect("beta consent mouse event should be handled"));

        app.beta_consent_pending = false;
        app.editor = Some(EditorState {
            mode: EditorMode::Create,
            item_id: None,
            text: String::default(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Create, Some(1))
        });
        assert!(handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())),
        )
        .await
        .expect("editor key event should be handled"));
        assert!(handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0)),
        )
        .await
        .expect("editor mouse event should be handled"));

        assert!(
            handle_runtime_event(&mut terminal, &mut app, Event::Resize(100, 40))
                .await
                .expect("resize event should be handled")
        );
        assert!(
            !handle_runtime_event(&mut terminal, &mut app, Event::FocusGained)
                .await
                .expect("focus-gained event should be ignored")
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn run_tui_session_helper_covers_success_and_restore_error_paths() {
        crate::test_env::with_env_lock_async(|| async {
            let previous_protocol = std::env::var_os(KRAMLI_TUI_IMAGE_PROTOCOL_ENV);

            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "off");
            let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            run_tui_session(
                &mut terminal,
                ApiClient::for_tests("https://kramli.test"),
                |_| Ok(()),
                |app| {
                    app.request_quit();
                },
            )
            .await
            .expect("session helper should succeed when restore succeeds");

            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "auto");
            let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            let result = run_tui_session(
                &mut terminal,
                ApiClient::for_tests("https://kramli.test"),
                |_| Err("restore failed".to_string()),
                |app| {
                    app.request_quit();
                },
            )
            .await;
            assert!(result.is_err());

            restore_env_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, previous_protocol);
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_tui_terminal_factory_covers_init_error_and_success_paths() {
        let err = run_tui_with_terminal_factory::<ratatui::backend::TestBackend, _, _, _>(
            ApiClient::for_tests("https://kramli.test"),
            || Err("init failed".to_string()),
            |_| Ok(()),
            |_| {},
        )
        .await;
        assert!(err.is_err());

        run_tui_with_terminal_factory(
            ApiClient::for_tests("https://kramli.test"),
            || Ok(Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap()),
            |_| Ok(()),
            |app| {
                app.request_quit();
            },
        )
        .await
        .expect("terminal factory helper should succeed with a test backend");
    }

    #[kramli_test_macros::test]
    fn restore_terminal_function_is_reachable() {
        if !std::io::IsTerminal::is_terminal(&io::stdout()) {
            return;
        }
        let backend = CrosstermBackend::new(io::stdout());
        let mut terminal = Terminal::new(backend).expect("stdout terminal should construct");
        let _ = restore_terminal(&mut terminal);
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_drag_helpers_cover_started_and_date_click_paths() {
        let responses = vec![
            serde_json::json!({"id": 1, "list_id": 1, "text": "Milk", "is_done": false, "due_date": "2026-07-11"})
                .to_string(),
            serde_json::json!({"id": 1, "list_id": 1, "text": "Milk", "is_done": false, "due_date": "2026-07-12"})
                .to_string(),
        ];
        let (api, requests) = api_with_responses(responses).await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Milk");
        item.due_date = Some("2026-07-10".to_string());
        app.items = vec![item];
        app.selected_item = 0;

        app.start_calendar_item_drag(0);
        assert_eq!(app.calendar_drag_item, Some(0));

        app.calendar_drag_item = Some(0);
        app.calendar_drag_source_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 10,
        });
        app.calendar_drag_started = true;
        app.calendar_drag_target_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 11,
        });
        app.finish_started_calendar_drag(
            Rect::new(0, 0, 60, 20),
            mouse(MouseEventKind::Up(MouseButton::Left), 0, 0),
        )
        .await
        .expect("started drag should move item when target date differs");
        assert_eq!(app.calendar_selected_date.map(|date| date.day), Some(11));

        app.calendar_drag_item = Some(0);
        app.calendar_drag_started = false;
        app.finish_calendar_drag(
            Rect::new(0, 0, 60, 20),
            mouse(MouseEventKind::Up(MouseButton::Left), 0, 0),
        )
        .await
        .expect("non-started drag should only update status");
        assert_eq!(
            app.status.as_deref(),
            Some(tr("tui-help-calendar-3").as_str())
        );

        app.calendar_drag_item = Some(0);
        app.calendar_drag_source_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 11,
        });
        app.handle_calendar_date_click(SimpleDate {
            year: 2026,
            month: 7,
            day: 12,
        })
        .await
        .expect("calendar date click should move dragged item");
        assert_eq!(app.calendar_selected_date.map(|date| date.day), Some(12));

        app.handle_calendar_date_click(SimpleDate {
            year: 2026,
            month: 7,
            day: 12,
        })
        .await
        .expect("calendar date click should toggle selected date");
        assert!(app.calendar_selected_date.is_none());

        let requests = requests.await.expect("test server should finish");
        assert_eq!(
            requests,
            vec!["PUT /api/items/1 HTTP/1.1", "PUT /api/items/1 HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn accept_beta_consent_reloads_lists_when_legal_is_clear() {
        let (api, requests) = api_with_responses(vec![serde_json::json!([]).to_string()]).await;
        let mut app = App::new(api);
        app.beta_consent_pending = true;
        app.legal_consent_pending = false;
        app.initial_load_started = true;

        app.accept_beta_consent();

        for _ in 0..80 {
            let _ = app.drain_load_messages();
            if !app.loading_lists {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        assert!(!app.beta_consent_pending);
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/lists HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn draw_list_panel_uses_image_icon_targets_for_folder_and_lists() {
        let mut app = test_app();
        app.set_inline_images_enabled(true);
        app.picker.set_protocol_type(ProtocolType::Sixel);
        app.failed_list_icons.insert("folder2".to_string());
        app.failed_list_icons.insert("cart-fill".to_string());
        app.lists = vec![test_shopping_list(
            1,
            "Groceries",
            Some("bi-cart-fill"),
            Some(6),
            Some("Home / Weekly"),
            true,
        )];

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
    }

    #[kramli_test_macros::tokio_test]
    async fn ensure_list_icon_background_queues_and_applies_error_results() {
        let mut app = test_app();
        app.set_inline_images_enabled(true);
        app.ensure_list_icon_background("bad..icon");
        assert!(app.pending_list_icons.contains("bad..icon"));

        for _ in 0..80 {
            let _ = app.drain_load_messages();
            if !app.pending_list_icons.contains("bad..icon") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        assert!(!app.pending_list_icons.contains("bad..icon"));
        assert!(app.failed_list_icons.contains("bad..icon"));
    }

    #[kramli_test_macros::test]
    fn beta_overlay_renders_profile_image_when_available() {
        let mut app = test_app();
        app.beta_consent_pending = true;
        app.profile_name = Some("Ada".to_string());
        app.profile_image = Some(DetailImageState {
            source: "https://example.test/p.png".to_string(),
            protocol: app
                .picker
                .new_resize_protocol(DynamicImage::new_rgba8(2, 2)),
        });

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
    }

    #[kramli_test_macros::test]
    fn draw_editor_and_protocol_fallback_helpers_cover_remaining_paths() {
        crate::test_env::with_env_lock(|| {
            let previous_term = std::env::var_os(TERM_ENV);
            let previous_program = std::env::var_os(TERM_PROGRAM_ENV);
            let previous_lc_terminal = std::env::var_os(LC_TERMINAL_ENV);
            let previous_kitty = std::env::var_os(KITTY_WINDOW_ID_ENV);
            let previous_iterm = std::env::var_os(ITERM_SESSION_ID_ENV);
            let previous_wt = std::env::var_os(WT_SESSION_ENV);

            std::env::set_var(TERM_ENV, "xterm-kitty");
            std::env::set_var(KITTY_WINDOW_ID_ENV, "1");
            assert_eq!(autodetect_protocol_fallback(), Some(ProtocolType::Kitty));
            std::env::remove_var(KITTY_WINDOW_ID_ENV);
            std::env::set_var(TERM_ENV, "xterm-256color");
            std::env::set_var(TERM_PROGRAM_ENV, "iTerm.app");
            std::env::set_var(LC_TERMINAL_ENV, "iTerm2");
            std::env::set_var(ITERM_SESSION_ID_ENV, "abc");
            std::env::remove_var(WT_SESSION_ENV);
            assert_eq!(autodetect_protocol_fallback(), Some(ProtocolType::Iterm2));
            std::env::remove_var(ITERM_SESSION_ID_ENV);
            std::env::remove_var(LC_TERMINAL_ENV);
            std::env::set_var(TERM_PROGRAM_ENV, "Windows_Terminal");
            std::env::set_var(WT_SESSION_ENV, "xyz");
            assert_eq!(autodetect_protocol_fallback(), Some(ProtocolType::Sixel));

            restore_env_var(TERM_ENV, previous_term);
            restore_env_var(TERM_PROGRAM_ENV, previous_program);
            restore_env_var(LC_TERMINAL_ENV, previous_lc_terminal);
            restore_env_var(KITTY_WINDOW_ID_ENV, previous_kitty);
            restore_env_var(ITERM_SESSION_ID_ENV, previous_iterm);
            restore_env_var(WT_SESSION_ENV, previous_wt);

            let mut editor = EditorState {
                mode: EditorMode::Edit,
                item_id: Some(1),
                text: "Text".to_string(),
                due_date: "2026-10-01".to_string(),
                due_time: "08:00".to_string(),
                planned_date: "2026-09-30".to_string(),
                planned_time: "19:00".to_string(),
                reminder: "on".to_string(),
                reminder_time: "07:30".to_string(),
                reminder_offsets: "30".to_string(),
                travel_time_minutes: "10".to_string(),
                priority: "high".to_string(),
                tags: "a,b".to_string(),
                progress: "Open".to_string(),
                habit: String::default(),
                health_metric: String::default(),
                health_threshold: String::default(),
                health_workout_type: String::default(),
                notes: "notes".to_string(),
                active_field: EditorField::Text,
                ..EditorState::blank(EditorMode::Edit, Some(1))
            };

            let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
            for field in ITEM_EDITOR_FIELDS {
                editor.active_field = field;
                terminal.draw(|frame| draw_editor(frame, &editor)).unwrap();
            }
            for mode in [
                EditorMode::Create,
                EditorMode::Note,
                EditorMode::Comment,
                EditorMode::Filter,
                EditorMode::Attachment,
                EditorMode::QuickAdd,
                EditorMode::Palette,
                EditorMode::FolderName,
            ] {
                editor.mode = mode;
                terminal.draw(|frame| draw_editor(frame, &editor)).unwrap();
            }
            editor.mode = EditorMode::Edit;
            render_editor_field(
                &mut terminal.get_frame(),
                Rect::new(0, 0, 20, 3),
                EditorField::Text,
                &editor,
            );
            let link_lines = link_preview_lines(&[], 0);
            assert_eq!(note_link_preview_index_at_line(&link_lines, 0), None);
            ..EditorState::blank(EditorMode::Edit, Some(1))
        });
    }

    #[kramli_test_macros::test]
    fn empty_selection_helpers_are_inert() {
        assert_eq!(shifted_index(0, 3, 0), 0);
        assert_eq!(shifted_index(99, -3, 0), 0);
        assert_eq!(scroll_to_visible(0, 0, 0), 0);
        assert_eq!(scroll_to_visible(12, 0, 4), 0);
    }

    #[kramli_test_macros::test]
    fn list_panel_rows_skip_profile_area() {
        let area = Rect::new(0, 0, 30, 20);
        let rows = list_panel_rows_area(area);
        assert_eq!(rows.y, profile_panel_height());
        assert_eq!(
            rows.height,
            area.height.saturating_sub(profile_panel_height())
        );

        let small = Rect::new(0, 0, 30, 8);
        assert_eq!(list_panel_rows_area(small), small);
    }

    #[kramli_test_macros::test]
    fn html_notes_are_rendered_as_plain_text() {
        assert_eq!(
            note_text_for_display("<p>Milk &amp; bread</p><br><strong>Today</strong>"),
            "Milk & bread\nToday"
        );
        assert_eq!(
            note_text_for_editor("<div>Line&nbsp;one</div><br />Line two"),
            "Line one\nLine two"
        );
        assert_eq!(
            note_text_for_display(
                "<style>.x{color:red}</style><p>Plan</p><svg><text>chart label</text></svg><ul><li>One</li><li>Two</li></ul>&#x2713;"
            ),
            "Plan\n- One\n- Two\n✓"
        );
        assert_eq!(
            note_text_for_display("&lt;p&gt;Milk&lt;/p&gt;&lt;p&gt;Bread&lt;/p&gt;"),
            "Milk\nBread"
        );
        assert_eq!(
            note_text_for_display(
                "&lt;style&gt;.x{color:red}&lt;/style&gt;&lt;p&gt;Plan&lt;/p&gt;"
            ),
            "Plan"
        );
    }

    fn test_shopping_list(
        id: i64,
        name: &str,
        icon: Option<&str>,
        folder_id: Option<i64>,
        folder_name: Option<&str>,
        archived: bool,
    ) -> ShoppingList {
        ShoppingList {
            id,
            name: name.to_string(),
            icon: icon.map(str::to_string),
            color: None,
            folder_id,
            folder_name: folder_name.map(str::to_string),
            archived: Some(archived),
            archive_mode: None,
            view_mode: None,
            role: None,
            list_type: Some("tasks".to_string()),
            item_count: None,
            done_count: None,
            state_config: None,
            states: None,
            created_at: None,
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn cached_failed_refresh_preserves_visible_items_and_selection() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        let mut first = sample_item(1, "Cached item");
        first.list_id = Some(1);
        let mut second = sample_item(2, "Selected cached item");
        second.list_id = Some(1);
        app.items = vec![first, second];
        app.items_cache.insert(1, app.items.clone());
        app.selected_item = 1;
        app.items_generations.insert(1, 3);
        app.apply_items_result(3, 1, Err("offline".to_string()));
        assert_eq!(app.items.len(), 2);
        assert_eq!(app.selected_item, 1);
        assert_eq!(app.items_cache.get(&1).map(Vec::len), Some(2));
        assert_eq!(app.status.as_deref(), Some("offline"));
    }

    #[kramli_test_macros::tokio_test]
    async fn cached_failed_refresh_restores_items_when_only_cache_is_present() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        let mut cached = sample_item(4, "Offline cached item");
        cached.list_id = Some(1);
        app.items_cache.insert(1, vec![cached]);
        app.items_generations.insert(1, 1);
        app.apply_items_result(1, 1, Err("offline".to_string()));
        assert_eq!(app.items.len(), 1);
        assert_eq!(app.items[0].text, "Offline cached item");
        assert_eq!(app.selected_item, 0);
    }

    #[kramli_test_macros::tokio_test]
    async fn restore_cache_applies_requested_list_and_cached_items() {
        let root =
            std::env::temp_dir().join(format!("kramli-cache-selection-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("cache fixture directory");
        let config_path = root.join("config.json");
        let config_path_text = config_path.to_string_lossy().into_owned();
        crate::test_env::with_env_vars_async(
            &[(crate::config::KRAMLI_CONFIG_PATH_ENV, &config_path_text)],
            || async {
                let first = test_shopping_list(1, "Alpha", None, None, None, false);
                let requested = test_shopping_list(2, "Requested", None, None, None, false);
                let mut item = sample_item(20, "Requested item");
                item.list_id = Some(2);
                crate::tui_cache::TuiCache::new(
                    Some("Ada".to_string()),
                    vec![requested, first],
                    BTreeMap::from([(2, vec![item])]),
                )
                .save()
                .expect("write cache fixture");
                let (api, requests) = api_with_responses(Vec::new()).await;
                let mut app = App::new(api);
                app.pending_open_list_id = Some(2);
                app.restore_cache();
                assert_eq!(app.selected_list_id(), Some(2));
                assert_eq!(app.pending_open_list_id, None);
                assert_eq!(app.items.len(), 1);
                assert_eq!(app.items[0].text, "Requested item");
                assert_eq!(app.profile_name.as_deref(), Some("Ada"));

                app.beta_consent_pending = false;
                app.focus = FocusPane::Items;
                app.apply_live_event(crate::live_sync::LiveEvent::Connected { list_ids: vec![2] });
                app.apply_live_event(crate::live_sync::LiveEvent::Disconnected {
                    reason: "reconnecting".to_string(),
                });
                let generation = app.items_generations[&2];
                app.apply_items_result(generation, 2, Err("unreachable".to_string()));
                let mut terminal =
                    Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
                terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
                let rendered = terminal_text(&terminal);
                assert!(rendered.contains("Requested"));
                assert!(rendered.contains("Requested item"));
                for presentation in [
                    "cached",
                    "connecting",
                    "reconnecting",
                    "offline",
                    "live",
                    "probe:",
                    "img pref=",
                    "img protocol=",
                    "img term=",
                    "img lc_terminal=",
                ] {
                    assert!(
                        !rendered.contains(presentation),
                        "unexpected live/cache/image presentation {presentation:?} in {rendered}"
                    );
                }
                drop(requests);
            },
        )
        .await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[kramli_test_macros::test]
    fn foldered_lists_keep_list_icon_slot_and_render_folder_rows() {
        let folder_id_only = test_shopping_list(1, "Groceries", None, Some(83), None, false);
        assert!(list_has_folder(&folder_id_only));
        assert_eq!(list_icon_asset_name(None), Some("tag".to_string()));
        crate::test_env::with_env_vars(&[(KRAMLI_ICON_STYLE_ENV, "font")], || {
            assert_eq!(list_icon_for_tui(None), " \u{f5b0} ");
        });
        let rows = list_panel_rows(&[folder_id_only]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].list_index, None);
        assert_eq!(rows[0].label, "#83");
        assert_eq!(rows[1].list_index, Some(0));

        let named_folder = test_shopping_list(
            2,
            "Milk",
            Some("bi bi-cart-fill"),
            Some(83),
            Some("Home"),
            true,
        );
        assert!(list_has_folder(&named_folder));
        assert_eq!(
            list_icon_asset_name(named_folder.icon.as_deref()),
            Some("cart-fill".to_string())
        );
    }

    #[kramli_test_macros::test]
    fn list_panel_rows_expand_nested_folder_paths() {
        let lists = vec![
            test_shopping_list(1, "Roadmap", None, Some(10), Some("Work/Backend"), false),
            test_shopping_list(2, "Groceries", None, None, None, false),
        ];
        let rows = list_panel_rows(&lists);

        assert_eq!(rows[0].label, "Work");
        assert_eq!(rows[0].depth, 0);
        assert_eq!(rows[1].label, "Backend");
        assert_eq!(rows[1].depth, 1);
        assert_eq!(rows[2].list_index, Some(0));
        assert_eq!(rows[2].depth, 2);
        assert_eq!(rows[3].list_index, Some(1));
        assert_eq!(selected_list_panel_row(&rows, 1), 3);
    }

    #[kramli_test_macros::test]
    fn list_display_name_for_tui_includes_folder_path() {
        let nested = test_shopping_list(7, "Roadmap", None, Some(11), Some("Work/Backend"), false);
        assert_eq!(list_display_name_for_tui(&nested), "Work/Backend / Roadmap");

        let plain = test_shopping_list(8, "Groceries", None, None, None, false);
        assert_eq!(list_display_name_for_tui(&plain), "Groceries");
    }

    #[kramli_test_macros::test]
    fn item_row_text_keeps_subitem_indent() {
        let mut item = sample_item(42, "Child task");
        item.depth = Some(2);

        assert_eq!(item_row_text(&item), "    [ ] Child task");
    }

    #[kramli_test_macros::test]
    fn item_depths_are_derived_from_parent_ids() {
        let mut items = vec![sample_item(1, "Parent"), sample_item(2, "Child")];
        items[1].parent_item_id = Some(1);

        apply_item_depths(&mut items);

        assert_eq!(items[0].depth, None);
        assert_eq!(items[1].depth, Some(1));
    }

    #[kramli_test_macros::test]
    #[cfg(test)]
    fn wrap_plain_row_keeps_hanging_indent() {
        assert_eq!(
            wrap_plain_row("> ", "  ", "[ ] abcdefgh", 8),
            vec!["> [ ] ab".to_string(), "  cdefgh".to_string()]
        );
    }

    #[kramli_test_macros::test]
    fn wrapped_item_hit_test_accounts_for_visual_height() {
        let items = vec![sample_item(1, "abcdefghijkl"), sample_item(2, "short")];
        let visible = vec![0, 1];

        assert_eq!(
            visible_item_at_wrapped_row(&items, &visible, 0, 0, 8),
            Some(0)
        );
        assert_eq!(
            visible_item_at_wrapped_row(&items, &visible, 0, 1, 8),
            Some(0)
        );
        assert_eq!(
            visible_item_at_wrapped_row(&items, &visible, 0, 2, 8),
            Some(0)
        );
        assert_eq!(
            visible_item_at_wrapped_row(&items, &visible, 0, 3, 8),
            Some(1)
        );
    }

    #[kramli_test_macros::test]
    fn mouse_buttons_track_left_button_only() {
        assert_eq!(
            MouseButtons::from_kind(MouseEventKind::Down(MouseButton::Left)),
            Some(MouseButtons {
                left_down: true,
                left_drag: false,
                left_up: false,
            })
        );
        assert_eq!(
            MouseButtons::from_kind(MouseEventKind::Drag(MouseButton::Left)),
            Some(MouseButtons {
                left_down: false,
                left_drag: true,
                left_up: false,
            })
        );
        assert_eq!(
            MouseButtons::from_kind(MouseEventKind::Up(MouseButton::Left)),
            Some(MouseButtons {
                left_down: false,
                left_drag: false,
                left_up: true,
            })
        );
        assert_eq!(
            MouseButtons::from_kind(MouseEventKind::Down(MouseButton::Right)),
            None
        );
    }

    #[kramli_test_macros::test]
    fn navigation_action_maps_all_global_keys() {
        assert_eq!(
            navigation_action_for_key(KeyCode::Tab),
            NavigationAction::NextMode
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::BackTab),
            NavigationAction::PreviousMode
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Char('1')),
            NavigationAction::SwitchMode(ViewMode::List)
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Char('2')),
            NavigationAction::SwitchMode(ViewMode::Kanban)
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Char('3')),
            NavigationAction::SwitchMode(ViewMode::Calendar)
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::PageUp),
            NavigationAction::MoveMonth(-1)
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Char(']')),
            NavigationAction::MoveMonth(1)
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Left),
            NavigationAction::MoveHorizontal {
                delta: -1,
                fallback: FocusPane::Lists,
            }
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Right),
            NavigationAction::MoveHorizontal {
                delta: 1,
                fallback: FocusPane::Items,
            }
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Up),
            NavigationAction::MoveSelection(-1)
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Down),
            NavigationAction::MoveSelection(1)
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Enter),
            NavigationAction::Enter
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Esc),
            NavigationAction::Escape
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::F(1)),
            NavigationAction::Help
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Home),
            NavigationAction::EdgeItem(true)
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::End),
            NavigationAction::EdgeItem(false)
        );
        assert_eq!(
            navigation_action_for_key(KeyCode::Char('x')),
            NavigationAction::Ignore
        );
    }

    #[kramli_test_macros::test]
    fn view_modes_and_key_binding_sources_cover_branch_variants() {
        assert_eq!(ViewMode::List.next(), ViewMode::Kanban);
        assert_eq!(ViewMode::Kanban.next(), ViewMode::Calendar);
        assert_eq!(ViewMode::Calendar.next(), ViewMode::List);
        assert_eq!(ViewMode::List.prev(), ViewMode::Calendar);
        assert_eq!(ViewMode::Kanban.prev(), ViewMode::List);
        assert_eq!(ViewMode::Calendar.prev(), ViewMode::Kanban);

        let bindings = KeyBindings::from_sources(|action| match action {
            FooterAction::Edit => Some("ctrl+x".to_string()),
            FooterAction::Add => Some("not-a-valid-key".to_string()),
            _ => None,
        });

        assert_eq!(
            bindings.action_for_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Some(FooterAction::Edit)
        );
        assert_eq!(
            bindings.action_for_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty())),
            Some(FooterAction::Add)
        );
    }

    #[kramli_test_macros::test]
    fn key_binding_parser_covers_alias_function_and_invalid_paths() {
        let shifted_tab = parse_key_binding("shift+tab").expect("shift tab should parse");
        assert_eq!(shifted_tab.code, KeyCode::BackTab);
        assert_eq!(shifted_tab.label, "S+Tab");

        let backtab = parse_key_binding("backtab").expect("backtab should parse");
        assert_eq!(backtab.code, KeyCode::BackTab);
        assert_eq!(backtab.label, "S-Tab");

        let function = parse_key_binding("alt-f12").expect("function key should parse");
        assert_eq!(function.code, KeyCode::F(12));
        assert!(function.label.contains("F12"));

        assert!(parse_key_binding("f13").is_none());
        assert!(parse_key_binding("not-a-key").is_none());
        assert!(parse_key_binding("   ").is_none());
    }

    #[kramli_test_macros::test]
    fn layout_and_column_helpers_cover_edge_branches() {
        let state_columns = list_states_to_columns(Some(&[
            ApiListState {
                name: Some(" Open ".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("".to_string()),
                color: None,
                is_done: Some(true),
            },
            ApiListState {
                name: Some("Done".to_string()),
                color: None,
                is_done: Some(true),
            },
        ]));
        assert_eq!(state_columns.len(), 2);
        assert_eq!(state_columns[0].name, "Open");
        assert!(state_columns[1].is_done);
        assert!(list_states_to_columns(None).is_empty());

        let (wide_list, wide_detail) = list_mode_layout(Rect::new(0, 0, 120, 24));
        assert_eq!(wide_list.y, wide_detail.y);
        assert!(wide_list.width > wide_detail.width);
        assert!(kanban_chunks(Rect::new(0, 0, 80, 20), 0).is_empty());
        assert_eq!(kanban_visible_range(Rect::new(0, 0, 80, 20), 0, 0), (0, 0));
        assert_eq!(kanban_visible_range(Rect::new(0, 0, 120, 20), 2, 1), (0, 2));
        assert_eq!(kanban_visible_range(Rect::new(0, 0, 58, 20), 5, 4), (3, 2));

        let bindings = KeyBindings {
            bindings: default_key_bindings(),
        };
        assert!(footer_buttons(Rect::new(0, 0, 10, 1), &bindings).is_empty());
        assert!(footer_buttons(Rect::new(0, 0, 1, 5), &bindings).is_empty());
        assert!(!footer_buttons(Rect::new(0, 0, 24, 6), &bindings).is_empty());

        assert_eq!(scroll_to_visible(5, 3, 4), 3);
        assert_eq!(scroll_to_visible(2, 8, 4), 5);
        assert_eq!(scroll_to_visible(2, 3, 4), 2);
    }

    #[kramli_test_macros::test]
    fn calendar_layout_helpers_cover_empty_and_agenda_branches() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "No date")];
        app.calendar_visible_month = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 1,
        });

        let tiny = app.calendar_layout(Rect::new(0, 0, 1, 1));
        assert!(tiny.month_lines.is_empty());
        assert!(tiny.agenda_lines.is_empty());

        let dated = BTreeMap::new();
        let selected_date = SimpleDate {
            year: 2026,
            month: 7,
            day: 20,
        };
        app.calendar_selected_date = Some(selected_date);
        assert!(app
            .calendar_agenda_entries(&dated, &[], selected_date, 0)
            .is_empty());
        let selected_empty = app.calendar_agenda_entries(&dated, &[], selected_date, 4);
        assert!(selected_empty[0].0.contains("2026-07-20"));

        app.calendar_selected_date = None;
        let month_empty = app.calendar_agenda_entries(&dated, &[], selected_date, 4);
        assert!(!month_empty.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn app_navigation_helpers_update_mode_focus_and_selection() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "One"), sample_item(2, "Two")];
        app.focus = FocusPane::Items;

        let (list_changed, item_changed) = app
            .handle_navigation_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(!list_changed);
        assert!(item_changed);
        assert_eq!(app.selected_item, 1);

        app.handle_navigation_key(KeyEvent::new(KeyCode::Home, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.selected_item, 0);

        app.handle_navigation_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.mode, ViewMode::Kanban);

        app.handle_navigation_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.mode, ViewMode::Calendar);
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 20,
        });
        app.handle_navigation_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::empty()))
            .await
            .unwrap();
        app.handle_navigation_key(KeyEvent::new(KeyCode::Right, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.calendar_selected_date.is_some());

        app.handle_navigation_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.calendar_selected_date.is_none());

        app.focus = FocusPane::Lists;
        let (list_changed, _) = app
            .handle_navigation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(list_changed);
        assert_eq!(app.focus, FocusPane::Items);
    }

    #[kramli_test_macros::tokio_test]
    async fn app_state_helpers_cover_calendar_scroll_and_comment_branches() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Alpha"), sample_item(2, "Beta")];
        app.items[1].due_date = Some("2026-07-21".to_string());
        app.item_filter = "beta".to_string();
        assert_eq!(app.visible_item_indices(), vec![1]);
        assert_eq!(
            app.default_calendar_date(),
            SimpleDate {
                year: 2026,
                month: 7,
                day: 21
            }
        );

        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 1,
        });
        app.item_filter.clear();
        app.move_calendar_date_selection(20);
        assert_eq!(app.selected_item, 1);
        assert_eq!(
            app.calendar_visible_month,
            Some(SimpleDate {
                year: 2026,
                month: 7,
                day: 1
            })
        );
        app.move_calendar_month_selection(1);
        assert_eq!(
            app.calendar_visible_month,
            Some(SimpleDate {
                year: 2026,
                month: 8,
                day: 1
            })
        );

        let mut no_item_app = test_app();
        no_item_app.load_comments_for_selected_item();
        assert!(no_item_app.comments_cache.is_empty());
        app.comments_cache.insert(1, Vec::new());
        app.selected_item = 0;
        app.load_comments_for_selected_item();
        assert!(app.comments_cache.contains_key(&1));

        app.focus = FocusPane::Lists;
        app.lists
            .push(test_shopping_list(2, "Second", None, None, None, false));
        app.items_cache.insert(2, vec![sample_item(3, "Cached")]);
        app.scroll_active(1);
        assert_eq!(app.selected_list, 1);

        app.focus = FocusPane::Items;
        app.mode = ViewMode::Kanban;
        app.selected_item = 0;
        app.scroll_active(1);
        assert_eq!(app.selected_item, 0);

        app.mode = ViewMode::List;
        app.item_filter = "missing".to_string();
        app.scroll_active(1);
        assert_eq!(app.selected_item, 0);
    }

    #[kramli_test_macros::tokio_test]
    async fn app_apply_helpers_cover_profile_lists_images_and_load_messages() {
        let mut app = test_app();

        app.apply_profile_result(app.profile_generation, Err("profile failed".to_string()));
        assert_eq!(app.status.as_deref(), Some("profile failed"));

        app.beta_consent_pending = true;
        app.apply_profile_result(
            app.profile_generation,
            Ok(Profile {
                id: Some(1),
                display_name: Some("Ada".to_string()),
                email: Some("ada@example.test".to_string()),
                photo_url: Some(" https://example.test/ada.png ".to_string()),
                lang: Some("en".to_string()),
                is_anonymous: Some(false),
                created_at: None,
                legal: Some(crate::models::ProfileLegalStatus {
                    pending: vec![crate::models::ProfilePendingLegalDoc {
                        key: Some("privacy".to_string()),
                    }],
                }),
                terms_accepted: Some(false),
            }),
        );
        assert_eq!(app.profile_name.as_deref(), Some("Ada"));
        assert_eq!(
            app.profile_photo_url.as_deref(),
            Some("https://example.test/ada.png")
        );
        assert!(app.legal_consent_pending);

        app.beta_consent_pending = false;
        app.apply_profile_result(
            app.profile_generation,
            Ok(Profile {
                id: Some(2),
                display_name: None,
                email: Some("grace@example.test".to_string()),
                photo_url: None,
                lang: None,
                is_anonymous: Some(false),
                created_at: None,
                legal: Some(crate::models::ProfileLegalStatus {
                    pending: vec![crate::models::ProfilePendingLegalDoc {
                        key: Some("agb".to_string()),
                    }],
                }),
                terms_accepted: Some(false),
            }),
        );
        assert!(app
            .status
            .as_deref()
            .is_some_and(|value| value.contains("agb")));

        let (reload_api, reload_requests) = api_with_responses(vec![serde_json::json!([
            {"id": 1, "name": "Groceries"}
        ])
        .to_string()])
        .await;
        let mut reload_app = App::new(reload_api);
        reload_app.reload_lists_background();
        let reload_message = reload_app.rx.recv().await.expect("lists should load");
        match reload_message {
            LoadMessage::Lists {
                generation,
                result: Ok(lists),
            } => {
                assert_eq!(generation, 1);
                assert_eq!(lists.len(), 1);
            }
            _ => panic!("unexpected reload message"),
        }
        assert_eq!(reload_requests.await.unwrap()[0], "GET /api/lists HTTP/1.1");

        app.apply_accept_terms_result(Err("accept failed".to_string()));
        assert_eq!(app.status.as_deref(), Some("accept failed"));
        app.apply_accept_terms_result(Ok(
            serde_json::json!({"legal": {"pending": [{"key": "agb"}]}}),
        ));
        assert!(app.legal_consent_pending);
        app.apply_accept_terms_result(Ok(serde_json::json!({"legal": {"pending": []}})));
        assert!(!app.legal_consent_pending);

        app.apply_lists_result(app.lists_generation, Err("lists failed".to_string()));
        assert_eq!(app.status.as_deref(), Some("lists failed"));
        app.apply_lists_result(app.lists_generation, Ok(Vec::new()));
        assert_eq!(app.status.as_deref(), Some(tr("output-no-lists").as_str()));
        app.apply_lists_result(app.lists_generation, Ok(vec![test_list()]));
        assert_eq!(app.selected_list_id(), Some(1));

        let mut no_handoff_app = test_app();
        no_handoff_app.send_auto_handoff_viewing_background();
        assert!(no_handoff_app.pending_auto_handoff_list_id.is_none());
        while app.rx.try_recv().is_ok() {}
        app.send_auto_handoff_viewing_background();
        loop {
            if let LoadMessage::AutoHandoffDue { list_id, list_name } =
                app.rx.recv().await.expect("handoff should be scheduled")
            {
                assert_eq!(list_id, 1);
                assert_eq!(list_name, "Groceries");
                break;
            }
        }

        let (items_api, item_requests) = api_with_responses(vec![serde_json::json!([
            {"id": 1, "list_id": 1, "text": "Loaded", "is_done": false}
        ])
        .to_string()])
        .await;
        let mut loading_app = App::new(items_api);
        loading_app.lists = vec![test_list()];
        loading_app.load_items_for_selected_list(false);
        let items_message = loading_app.rx.recv().await.expect("items should load");
        match items_message {
            LoadMessage::Items {
                generation,
                list_id,
                result,
            } => {
                assert_eq!(generation, 2);
                assert_eq!(list_id, 1);
                assert_eq!(result.unwrap().len(), 1);
            }
            _ => panic!("unexpected items message"),
        }
        assert_eq!(
            item_requests.await.unwrap()[0],
            "GET /api/lists/1/items HTTP/1.1"
        );

        app.items_generations.insert(2, 1);
        app.apply_items_result(1, 2, Ok(vec![sample_item(20, "Cached")]));
        assert!(app.items_cache.contains_key(&2));
        assert!(app.items.is_empty());
        app.items_generations.insert(1, 1);
        app.apply_items_result(1, 1, Err("items failed".to_string()));
        assert_eq!(app.status.as_deref(), Some("items failed"));
        assert!(app.items.is_empty(), "an uncached failed list stays empty");
        app.items_generations.insert(1, 1);
        app.apply_items_result(
            1,
            1,
            Ok(vec![sample_item(1, "Alpha"), sample_item(2, "Beta")]),
        );
        assert_eq!(app.items.len(), 2);

        app.apply_comments_result(
            1,
            Ok(vec![ItemComment {
                id: 7,
                text: Some("Nice".to_string()),
                user_id: Some(3),
                user_name: Some("Ada".to_string()),
                user_email: None,
                created_at: Some("2026-01-01".to_string()),
            }]),
        );
        assert_eq!(app.comments_cache.get(&1).map(Vec::len), Some(1));

        let mut image_bytes = std::io::Cursor::new(Vec::new());
        DynamicImage::new_rgba8(1, 1)
            .write_to(&mut image_bytes, image::ImageFormat::Png)
            .expect("test image should encode");
        let bytes = image_bytes.into_inner();

        app.pending_detail_image = Some("detail.png".to_string());
        app.apply_detail_image_result("other.png".to_string(), Ok(bytes.clone()));
        assert_eq!(app.pending_detail_image.as_deref(), Some("detail.png"));
        app.apply_detail_image_result("detail.png".to_string(), Err("no image".to_string()));
        assert_eq!(app.detail_image_note.as_deref(), Some("—"));
        app.pending_detail_image = Some("detail.png".to_string());
        app.apply_detail_image_result("detail.png".to_string(), Ok(Vec::new()));
        assert_eq!(app.detail_image_note.as_deref(), Some("—"));
        app.pending_detail_image = Some("detail.png".to_string());
        app.apply_detail_image_result("detail.png".to_string(), Ok(bytes.clone()));
        assert!(app.detail_image.is_some());

        app.pending_profile_image = Some("profile.png".to_string());
        app.apply_profile_image_result("other.png".to_string(), Ok(bytes.clone()));
        assert_eq!(app.pending_profile_image.as_deref(), Some("profile.png"));
        app.apply_profile_image_result("profile.png".to_string(), Err("no image".to_string()));
        assert!(app.profile_image.is_none());
        app.pending_profile_image = Some("profile.png".to_string());
        app.apply_profile_image_result("profile.png".to_string(), Ok(Vec::new()));
        assert!(app.profile_image.is_none());
        app.pending_profile_image = Some("profile.png".to_string());
        app.apply_profile_image_result("profile.png".to_string(), Ok(bytes));
        assert!(app.profile_image.is_some());

        app.pending_profile_image = Some("profile.png".to_string());
        app.apply_profile_image_result("profile.png".to_string(), Ok(vec![1, 2, 3]));
        assert!(app.profile_image.is_none());

        app.set_inline_images_enabled(true);
        app.pending_profile_image = Some("stale.png".to_string());
        app.profile_photo_url = None;
        app.refresh_profile_image_background();
        assert!(app.pending_profile_image.is_none());

        app.pending_list_icons.insert("cart".to_string());
        app.apply_list_icon_result("cart".to_string(), Err("missing".to_string()));
        assert!(app.failed_list_icons.contains("cart"));
        app.pending_list_icons.insert("empty".to_string());
        app.apply_list_icon_result("empty".to_string(), Ok(DynamicImage::new_rgba8(0, 0)));
        assert!(app.failed_list_icons.contains("empty"));
        app.pending_list_icons.insert("tag".to_string());
        app.apply_list_icon_result("tag".to_string(), Ok(DynamicImage::new_rgba8(2, 2)));
        assert!(!app.pending_list_icons.contains("tag"));

        app.pending_open_image = Some("expected.png".to_string());
        app.status = Some("unchanged".to_string());
        app.apply_open_image_result("other.png".to_string(), Ok("ignored".to_string()));
        assert_eq!(app.pending_open_image.as_deref(), Some("expected.png"));
        assert_eq!(app.status.as_deref(), Some("unchanged"));
        app.pending_open_image = Some("bad.png".to_string());
        app.apply_open_image_result("bad.png".to_string(), Err("open failed".to_string()));
        assert_eq!(app.status.as_deref(), Some("open failed"));
        app.pending_open_image = Some("ok.png".to_string());
        app.apply_open_image_result("ok.png".to_string(), Ok("opened".to_string()));
        assert!(app
            .status
            .as_deref()
            .is_some_and(|value| value.contains("opened")));

        app.tx
            .send(LoadMessage::Comments {
                item_id: 2,
                result: Ok(Vec::new()),
            })
            .expect("load message should send");
        app.tx
            .send(LoadMessage::AutoHandoffSent)
            .expect("load message should send");
        assert!(app.drain_load_messages());
        assert!(app.comments_cache.contains_key(&2));
        assert!(!app.drain_load_messages());
    }

    #[kramli_test_macros::tokio_test]
    async fn background_load_helpers_cover_reload_and_auto_handoff_paths() {
        crate::test_env::with_env_lock_async(|| async {
            let previous_auto_handoff = std::env::var_os(KRAMLI_AUTO_HANDOFF_ENV);

            std::env::set_var(KRAMLI_AUTO_HANDOFF_ENV, "0");
            let (api, requests) = api_with_responses(vec![
                serde_json::json!([{"id": 1, "name": "Groceries"}]).to_string(),
                serde_json::json!([{"id": 11, "list_id": 1, "text": "Milk", "is_done": false}])
                    .to_string(),
            ])
            .await;
            let mut app = App::new(api);
            app.reload_lists_background();

            let Some(LoadMessage::Lists { generation, result }) = app.rx.recv().await else {
                panic!("list response should arrive");
            };
            app.apply_lists_result(generation, result);
            let Some(LoadMessage::Items {
                generation,
                list_id,
                result,
            }) = app.rx.recv().await
            else {
                panic!("item response should arrive");
            };
            app.apply_items_result(generation, list_id, result);

            assert_eq!(app.lists.len(), 1);
            assert_eq!(app.items.len(), 1);
            let list_requests = requests.await.expect("test server should finish");
            assert_eq!(
                list_requests,
                vec!["GET /api/lists HTTP/1.1", "GET /api/lists/1/items HTTP/1.1"]
            );

            std::env::set_var(KRAMLI_AUTO_HANDOFF_ENV, "1");
            let (api, requests) =
                api_with_responses(vec![serde_json::json!({"ok": true}).to_string()]).await;
            let mut app = App::new(api);

            app.send_auto_handoff_viewing_background();
            assert_eq!(app.pending_auto_handoff_list_id, None);

            app.lists = vec![test_list()];
            app.selected_list = 0;
            app.send_auto_handoff_viewing_background();
            assert_eq!(app.pending_auto_handoff_list_id, Some(1));

            let Some(LoadMessage::AutoHandoffDue { list_id, list_name }) = app.rx.recv().await
            else {
                panic!("handoff should be scheduled");
            };
            if should_send_auto_handoff(
                app.selected_list_id(),
                app.pending_auto_handoff_list_id,
                list_id,
            ) {
                app.send_auto_handoff_now_background(list_id, list_name);
            }
            assert!(matches!(
                app.rx.recv().await,
                Some(LoadMessage::AutoHandoffSent)
            ));

            let handoff_requests = requests.await.expect("test server should finish");
            assert_eq!(
                handoff_requests,
                vec!["POST /api/activity/viewing HTTP/1.1"]
            );

            restore_env_var(KRAMLI_AUTO_HANDOFF_ENV, previous_auto_handoff);
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn footer_actions_cover_item_member_invite_and_undo_paths() {
        crate::test_env::with_env_lock_async(|| async {
            let previous_auto_handoff = std::env::var_os(KRAMLI_AUTO_HANDOFF_ENV);
            std::env::set_var(KRAMLI_AUTO_HANDOFF_ENV, "0");

            let (api, requests) = api_with_responses(vec![
                serde_json::json!({"id": 1, "list_id": 1, "text": "Milk", "is_done": true})
                    .to_string(),
                serde_json::json!({"ok": true}).to_string(),
                serde_json::json!([
                    {"display_name": "Ada"},
                    {"display_name": "Grace"},
                    {"display_name": "Linus"},
                    {"display_name": "Ken"}
                ])
                .to_string(),
                serde_json::json!({"invite_url": "https://kram.li/i/from-test"}).to_string(),
                serde_json::json!({}).to_string(),
                serde_json::json!({"ok": true}).to_string(),
                serde_json::json!([{"id": 1, "list_id": 1, "text": "Reloaded", "is_done": false}])
                    .to_string(),
                serde_json::json!([]).to_string(),
            ])
            .await;
            let mut app = App::new(api);
            app.lists = vec![test_list()];
            app.items = vec![sample_item(1, "Milk")];
            app.items_cache.insert(1, app.items.clone());

            app.trigger_footer_action(FooterAction::ToggleDone)
                .await
                .unwrap();
            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            assert_eq!(app.items[0].is_done, Some(true));

            app.trigger_footer_action(FooterAction::Delete)
                .await
                .unwrap();
            assert!(!app.items.is_empty());
            app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            assert!(app.items.is_empty());

            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            app.trigger_footer_action(FooterAction::Members)
                .await
                .unwrap();
            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            assert!(app
                .status
                .as_deref()
                .is_some_and(|value| value.contains("4")));

            app.trigger_footer_action(FooterAction::Invite)
                .await
                .unwrap();
            let invite_operation = app.next_operation_id;
            app.settle_operation(invite_operation).await.unwrap();
            assert!(app
                .status
                .as_deref()
                .is_some_and(|value| value.contains("https://kram.li/i/from-test")));

            app.trigger_footer_action(FooterAction::Invite)
                .await
                .unwrap();
            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            assert!(app
                .status
                .as_deref()
                .is_some_and(|value| value.contains("-")));

            app.comments_cache.insert(1, Vec::new());
            app.trigger_footer_action(FooterAction::Undo).await.unwrap();
            for _ in 0..120 {
                let _ = app.drain_load_messages();
                if app.loading_items_for.is_none() && !app.items.is_empty() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert_eq!(app.items.len(), 1);

            app.trigger_footer_action(FooterAction::Members)
                .await
                .unwrap();
            while !app.pending_operations.is_empty() {
                app.settle_next_operation().await.unwrap();
            }
            assert_eq!(app.status, Some(tr("output-no-members")));

            app.trigger_footer_action(FooterAction::Help).await.unwrap();
            assert!(app.show_help);
            app.trigger_footer_action(FooterAction::Quit).await.unwrap();
            assert!(app.should_quit);

            app.lists.clear();
            app.items.clear();
            app.trigger_footer_action(FooterAction::ToggleDone)
                .await
                .unwrap();
            app.trigger_footer_action(FooterAction::Delete)
                .await
                .unwrap();
            app.trigger_footer_action(FooterAction::Members)
                .await
                .unwrap();
            app.trigger_footer_action(FooterAction::Invite)
                .await
                .unwrap();
            app.trigger_footer_action(FooterAction::Undo).await.unwrap();

            let requests = requests.await.expect("test server should finish");
            assert_eq!(
                requests,
                vec![
                    "PATCH /api/items/1/done HTTP/1.1",
                    "DELETE /api/items/1 HTTP/1.1",
                    "GET /api/lists/1/members HTTP/1.1",
                    "POST /api/lists/1/invite-link HTTP/1.1",
                    "POST /api/lists/1/invite-link HTTP/1.1",
                    "POST /api/lists/1/undo HTTP/1.1",
                    "GET /api/lists/1/items HTTP/1.1",
                    "GET /api/lists/1/members HTTP/1.1"
                ]
            );

            restore_env_var(KRAMLI_AUTO_HANDOFF_ENV, previous_auto_handoff);
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn navigation_and_key_helpers_cover_remaining_mode_paths() {
        let mut app = test_app();
        app.lists = vec![
            test_list(),
            test_shopping_list(2, "Second", None, None, None, false),
        ];
        app.items = vec![sample_item(1, "Alpha"), sample_item(2, "Beta")];
        app.items[0].due_date = Some("2026-07-01".to_string());
        app.selected_item = 0;

        app.switch_mode(ViewMode::Calendar);
        assert_eq!(app.mode, ViewMode::Calendar);
        assert!(app.calendar_selected_date.is_some());

        let month_before = app.calendar_visible_month;
        app.focus = FocusPane::Lists;
        app.move_month_if_calendar_items(1);
        assert_eq!(app.calendar_visible_month, month_before);

        app.focus = FocusPane::Items;
        app.move_month_if_calendar_items(1);
        assert_ne!(app.calendar_visible_month, month_before);

        app.focus = FocusPane::Lists;
        app.move_horizontal_or_focus(1, FocusPane::Items);
        assert_eq!(app.focus, FocusPane::Items);

        let date_before = app.calendar_selected_date;
        app.move_horizontal_or_focus(1, FocusPane::Lists);
        assert_ne!(app.calendar_selected_date, date_before);

        let mut list_changed = false;
        let mut item_changed = false;
        app.focus = FocusPane::Lists;
        app.move_selection_by_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::empty()),
            1,
            &mut list_changed,
            &mut item_changed,
        )
        .await
        .unwrap();
        assert!(list_changed);

        app.mode = ViewMode::List;
        app.focus = FocusPane::Items;
        assert!(app.move_visible_list_selection(1));

        app.mode = ViewMode::Calendar;
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 2,
        });
        assert!(!app
            .move_selected_item_by_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), 1)
            .await
            .unwrap());

        app.mode = ViewMode::Kanban;
        let _ = app
            .move_selected_item_by_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), 1)
            .await
            .unwrap();

        app.mode = ViewMode::List;
        app.focus = FocusPane::Lists;
        assert!(app
            .handle_enter_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .unwrap());

        app.mode = ViewMode::Calendar;
        app.focus = FocusPane::Items;
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 3,
        });
        assert!(!app
            .handle_enter_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL))
            .unwrap());
        assert!(app.editor.is_some());
        app.editor = None;

        assert!(!app
            .handle_enter_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .unwrap());
        assert!(app.editor.is_some());
        app.editor = None;

        app.calendar_drag_item = Some(0);
        app.handle_escape_key();
        assert!(app.calendar_drag_item.is_none());
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 3,
        });
        app.handle_escape_key();
        assert!(app.calendar_selected_date.is_none());

        app.item_filter = "missing".to_string();
        assert!(!app.select_visible_edge_item(true));
        app.item_filter.clear();
        app.selected_item = 1;
        assert!(app.select_visible_edge_item(true));
        assert_eq!(app.selected_item, 0);
        assert!(app.select_visible_edge_item(false));
        assert_eq!(app.selected_item, 1);

        app.lists.clear();
        app.items.clear();
        app.apply_key_change_effects(true, false);
        assert!(app.calendar_selected_date.is_none());

        app.lists = vec![test_list()];
        app.items = vec![sample_item(5, "Five")];
        app.selected_item = 0;
        app.comments_cache.insert(5, Vec::new());
        app.mode = ViewMode::List;
        app.apply_key_change_effects(false, true);

        app.mode = ViewMode::Calendar;
        app.apply_key_change_effects(false, true);
        assert!(app.calendar_selected_date.is_some());

        app.show_help = true;
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(!app.show_help);

        app.mode = ViewMode::List;
        app.focus = FocusPane::Items;
        app.comments_cache.insert(5, Vec::new());
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
            .await
            .unwrap();
    }

    #[kramli_test_macros::tokio_test]
    async fn editor_key_and_save_helpers_cover_refactored_branches() {
        let (api, save_requests) = api_with_responses(vec![
            json!({"id": 9, "list_id": 1, "text": "Buy milk"}).to_string(),
            json!([]).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Alpha"), sample_item(2, "Beta")];

        app.open_add_editor().unwrap();
        assert_eq!(app.editor.as_ref().unwrap().active_field, EditorField::Text);
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(
            app.editor.as_ref().unwrap().active_field,
            EditorField::DueDate
        );
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().active_field, EditorField::Text);
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(
            app.editor.as_ref().unwrap().active_field,
            EditorField::DueDate
        );
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().active_field, EditorField::Text);
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().text, "x");
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().text, "");
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::empty()))
            .await
            .unwrap();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()))
            .await
            .unwrap();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().text, "");
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(
            app.editor.as_ref().unwrap().active_field,
            EditorField::DueDate
        );
        app.editor.as_mut().unwrap().text = "Buy milk".into();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().active_field, EditorField::Text);
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app
            .editor
            .as_ref()
            .is_some_and(|editor| editor.mode == EditorMode::Create));
        let operation_id = app.next_operation_id;
        app.settle_operation(operation_id).await.unwrap();
        assert!(app
            .items
            .iter()
            .any(|item| item.id == 9 && item.text == "Buy milk"));
        assert_eq!(
            save_requests.await.unwrap(),
            vec![
                "POST /api/lists/1/items HTTP/1.1".to_string(),
                "GET /api/items/9/comments HTTP/1.1".to_string(),
            ]
        );

        app.open_filter_editor().unwrap();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().active_field, EditorField::Text);
        app.editor.as_mut().unwrap().text = "beta".to_string();
        let editor = app.editor.as_ref().unwrap().clone();
        app.save_filter_editor(&editor).unwrap();
        assert_eq!(app.item_filter, "beta");
        assert_eq!(app.selected_item, 1);
        assert!(app.status.as_deref().unwrap_or_default().contains("beta"));

        app.open_filter_editor().unwrap();
        app.editor.as_mut().unwrap().text.clear();
        let editor = app.editor.as_ref().unwrap().clone();
        app.save_filter_editor(&editor).unwrap();
        assert!(app.item_filter.is_empty());
        assert_eq!(app.status, Some(tr("label-items")));

        let editor = EditorState {
            mode: EditorMode::Comment,
            item_id: None,
            text: String::default(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Comment, None)
        };
        app.save_comment_editor(&editor, "Hello");
        assert!(app.comments_cache.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn comment_editor_save_posts_and_updates_cache() {
        let (api, requests) = api_with_responses(vec![
            serde_json::json!({"id": 9, "text": "Hello"}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        let editor = EditorState {
            mode: EditorMode::Comment,
            item_id: Some(7),
            text: String::default(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Comment, Some(7))
        };

        app.save_comment_editor(&editor, "Hello");
        app.settle_next_operation().await.unwrap();

        assert_eq!(app.comments_cache.get(&7).map(Vec::len), Some(1));
        assert!(app.editor.is_none());
        assert_eq!(app.status, Some(tr("label-comments")));
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["POST /api/items/7/comments HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn save_editor_delegates_filter_and_comment_modes() {
        let (api, requests) = api_with_responses(vec![
            serde_json::json!({"id": 11, "text": "Posted"}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(7, "Alpha"), sample_item(8, "Beta")];

        app.editor = Some(EditorState {
            mode: EditorMode::Filter,
            item_id: None,
            text: "beta".to_string(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Filter, None)
        });
        app.save_editor().await.unwrap();
        assert_eq!(app.item_filter, "beta");
        assert_eq!(app.selected_item, 1);

        app.editor = Some(EditorState {
            mode: EditorMode::Comment,
            item_id: Some(7),
            text: "Posted".to_string(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Comment, Some(7))
        });
        app.save_editor().await.unwrap();
        assert_eq!(app.comments_cache.get(&7).map(Vec::len), Some(1));
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["POST /api/items/7/comments HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn editor_key_helpers_cover_remaining_motion_paths() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Alpha")];

        app.open_filter_editor().unwrap();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()))
            .await
            .unwrap();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().active_field, EditorField::Text);

        app.open_add_editor().unwrap();
        app.editor.as_mut().unwrap().active_field = EditorField::Text;
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(
            app.editor.as_ref().unwrap().active_field,
            EditorField::DueDate
        );

        app.editor.as_mut().unwrap().active_field = EditorField::DueDate;
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().active_field, EditorField::Text);

        app.editor.as_mut().unwrap().active_field = EditorField::Progress;
        let progress_seed = app
            .progress_suggestions()
            .into_iter()
            .next()
            .unwrap_or_default();
        app.editor.as_mut().unwrap().progress = progress_seed;
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_ne!(
            app.editor.as_ref().unwrap().active_field,
            EditorField::Progress
        );

        app.open_filter_editor().unwrap();
        app.editor.as_mut().unwrap().text = "Alpha".to_string();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_none());
    }

    #[kramli_test_macros::test]
    fn empty_state_and_progress_helpers_cover_remaining_branches() {
        assert_eq!(editor_bool_label(Some(true)), tr("label-on"));
        assert_eq!(editor_bool_label(Some(false)), tr("label-off"));

        let mut app = test_app();
        app.items = vec![sample_item(1, "Orphan")];
        app.selected_item = 0;
        app.load_items_for_selected_list(true);
        assert!(app.items.is_empty());
        assert_eq!(app.selected_item, 0);
        assert!(app.detail_image.is_none());
        assert!(app.detail_image_note.is_none());

        app.focus = FocusPane::Lists;
        app.scroll_active(1);
        assert_eq!(app.selected_list, 0);
        assert!(!app.move_selected_list(1));

        app.lists = vec![
            test_list(),
            test_shopping_list(2, "Second", None, None, None, false),
        ];
        assert!(app.move_selected_list(1));
        assert_eq!(app.selected_list, 1);

        let mut done_only = test_list();
        done_only.states = Some(vec![ApiListState {
            name: Some("Done".to_string()),
            color: None,
            is_done: Some(true),
        }]);
        app.lists = vec![done_only];
        app.selected_list = 0;
        assert_eq!(app.default_progress_value(), "Done");
        assert!(!app.move_kanban_selection(0));
    }

    #[kramli_test_macros::test]
    fn editor_opening_helpers_handle_empty_and_default_paths() {
        let mut app = test_app();

        app.open_editor().unwrap();
        assert_eq!(app.status, Some(tr("output-no-items")));

        app.status = None;
        app.open_add_editor().unwrap();
        assert_eq!(app.status, Some(tr("output-no-lists")));

        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "One")];
        app.focus = FocusPane::Items;
        app.mode = ViewMode::List;
        assert!(!app
            .handle_enter_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .unwrap());
        assert!(app.editor.is_some());
    }

    #[kramli_test_macros::tokio_test]
    async fn app_navigation_and_mouse_helpers_cover_false_and_editor_branches() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "One")];
        app.items_cache.insert(1, app.items.clone());

        app.handle_navigation_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.mode, ViewMode::Calendar);
        app.handle_navigation_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.show_help);
        app.show_help = false;

        app.mode = ViewMode::List;
        app.focus = FocusPane::Items;
        app.handle_navigation_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.focus, FocusPane::Lists);

        let (changed, _) = app
            .handle_navigation_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(!changed);

        app.mode = ViewMode::Calendar;
        app.focus = FocusPane::Items;
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 20,
        });
        app.handle_navigation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.is_some());
        app.editor = None;

        app.handle_navigation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL))
            .await
            .unwrap();
        assert!(app.editor.is_some());
        app.editor = None;

        app.calendar_drag_item = Some(0);
        app.handle_navigation_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.calendar_drag_item.is_none());

        app.item_filter = "missing".to_string();
        let (_, item_changed) = app
            .handle_navigation_key(KeyEvent::new(KeyCode::Home, KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(!item_changed);

        app.item_filter.clear();
        assert!(!app.handle_help_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 1, 1)));
        assert!(!app.handle_mouse_scroll(mouse(MouseEventKind::Down(MouseButton::Left), 1, 1)));

        let area = Rect::new(0, 0, 120, 40);
        let layout = ui_layout(area, shows_list_mode_tabs(&app));
        assert!(!app.handle_tab_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.footer.x,
                layout.footer.y
            ),
            &layout,
            false,
        ));
        assert!(!app.handle_tab_mouse(
            mouse(
                MouseEventKind::Up(MouseButton::Left),
                layout.tab_chunks[0].x,
                layout.tab_chunks[0].y
            ),
            &layout,
            false,
        ));
        assert!(!app
            .handle_footer_mouse(
                mouse(MouseEventKind::Up(MouseButton::Left), 0, 0),
                layout.footer,
                false
            )
            .await
            .unwrap());
        assert!(!app.handle_list_panel_mouse(
            mouse(
                MouseEventKind::Up(MouseButton::Left),
                layout.lists.x,
                layout.lists.y
            ),
            layout.lists,
            false,
        ));
        assert!(!app.handle_non_content_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.content.x,
                layout.content.y
            ),
            &layout,
            false,
        ));
        assert!(!app.handle_empty_items_mouse(false));

        app.trigger_footer_action(FooterAction::Add).await.unwrap();
        assert!(app.editor.is_some());
    }

    #[kramli_test_macros::tokio_test]
    async fn app_mouse_helpers_cover_tabs_footer_lists_and_modes() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "One"), sample_item(2, "Two")];
        app.items_cache.insert(1, app.items.clone());
        let area = Rect::new(0, 0, 120, 40);
        let layout = ui_layout(area, shows_list_mode_tabs(&app));

        app.show_help = true;
        assert!(app.handle_help_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 1, 1)));
        assert!(!app.show_help);

        app.focus = FocusPane::Items;
        app.mode = ViewMode::List;
        assert!(app.handle_mouse_scroll(MouseEvent {
            modifiers: KeyModifiers::empty(),
            ..mouse(MouseEventKind::ScrollDown, 1, 1)
        }));

        let tab = workspace_header_layout(area, layout.lists.width).kanban;
        assert!(app.handle_tab_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                tab.x + 1,
                tab.y + 1
            ),
            &layout,
            true,
        ));
        assert_eq!(app.mode, ViewMode::Kanban);

        let help_button = footer_buttons(layout.footer, &app.key_bindings)
            .into_iter()
            .find(|(action, _)| *action == FooterAction::Help)
            .unwrap()
            .1;
        assert!(app
            .handle_footer_mouse(
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    help_button.x,
                    help_button.y
                ),
                layout.footer,
                true,
            )
            .await
            .unwrap());
        assert!(app.show_help);
        app.show_help = false;

        let list_rows = item_rows_area(list_panel_rows_area(layout.lists));
        assert!(app.handle_list_panel_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                list_rows.x,
                list_rows.y + 1,
            ),
            layout.lists,
            true,
        ));
        assert_eq!(app.selected_list, 0);

        assert!(app.handle_non_content_mouse(
            mouse(
                MouseEventKind::Up(MouseButton::Left),
                layout.footer.x,
                layout.footer.y
            ),
            &layout,
            false,
        ));

        let mut empty_app = test_app();
        assert!(empty_app.handle_empty_items_mouse(true));
        assert!(empty_app.status.is_some());

        app.mode = ViewMode::List;
        let (list_rect, _) = list_mode_layout(layout.content);
        let list_items_area = item_rows_area(list_rect);
        app.handle_mode_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                list_items_area.x,
                list_items_area.y,
            ),
            layout.content,
            MouseButtons {
                left_down: true,
                left_drag: false,
                left_up: false,
            },
        )
        .await
        .unwrap();

        app.mode = ViewMode::Kanban;
        app.last_item_click = None;
        let (columns, buckets) = app.kanban_buckets();
        app.items[0].progress = Some(columns[0].name.clone());
        let (_, visible_count) = kanban_visible_range(layout.content, columns.len(), 0);
        let chunks = kanban_chunks(layout.content, visible_count);
        let column_area = item_rows_area(chunks[0]);
        assert!(rect_contains(
            column_area,
            column_area.x + 1,
            column_area.y + 1
        ));
        assert!(!buckets[0].is_empty());
        app.handle_kanban_mode_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                column_area.x + 1,
                column_area.y + 1,
            ),
            layout.content,
            true,
            false,
            false,
        )
        .await
        .unwrap();
        assert!(
            app.kanban_drag_item.is_some(),
            "columns={columns:?} buckets={buckets:?} chunks={chunks:?} column_area={column_area:?} selected_item={} editor={} last_click={:?}",
            app.selected_item,
            app.editor.is_some(),
            app.last_item_click
        );
        app.handle_kanban_mode_mouse(
            mouse(
                MouseEventKind::Drag(MouseButton::Left),
                column_area.x + 1,
                column_area.y + 1,
            ),
            layout.content,
            false,
            true,
            false,
        )
        .await
        .unwrap();
        app.handle_kanban_mode_mouse(
            mouse(
                MouseEventKind::Up(MouseButton::Left),
                column_area.x + 1,
                column_area.y + 1,
            ),
            layout.content,
            false,
            false,
            true,
        )
        .await
        .unwrap();

        app.mode = ViewMode::Calendar;
        app.items[0].due_date = Some("2026-07-20".to_string());
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 20,
        });
        app.calendar_visible_month = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 1,
        });
        let calendar = app.calendar_layout(layout.content);
        let item_hit = calendar.item_hits[0].rect;
        app.handle_calendar_mode_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                item_hit.x,
                item_hit.y,
            ),
            layout.content,
            true,
            false,
            false,
        )
        .await
        .unwrap();
        app.handle_calendar_mode_mouse(
            mouse(
                MouseEventKind::Drag(MouseButton::Left),
                item_hit.x,
                item_hit.y,
            ),
            layout.content,
            false,
            true,
            false,
        )
        .await
        .unwrap();
        app.handle_calendar_mode_mouse(
            mouse(
                MouseEventKind::Up(MouseButton::Left),
                item_hit.x,
                item_hit.y,
            ),
            layout.content,
            false,
            false,
            true,
        )
        .await
        .unwrap();
    }

    #[kramli_test_macros::test]
    fn sort_lists_for_tui_groups_by_folder_then_name() {
        let mut lists = vec![
            test_shopping_list(1, "Zed", None, None, None, false),
            test_shopping_list(2, "Bananas", None, Some(20), Some("Work"), false),
            test_shopping_list(3, "Apples", None, Some(10), Some("Home"), false),
            test_shopping_list(4, "Avocado", None, Some(20), Some("Work"), false),
            test_shopping_list(5, "Alpha", None, None, None, false),
        ];

        sort_lists_for_tui(&mut lists);
        let ordered_names = lists
            .iter()
            .map(|list| list.name.as_str())
            .collect::<Vec<_>>();

        assert_eq!(
            ordered_names,
            vec!["Apples", "Avocado", "Bananas", "Alpha", "Zed"]
        );
    }

    #[kramli_test_macros::test]
    fn bootstrap_icons_use_asset_names_and_text_fallbacks_without_emoji() {
        crate::test_env::with_env_vars(&[(KRAMLI_ICON_STYLE_ENV, "font")], || {
            assert_eq!(
                bootstrap_icon_asset_name(Some("bi bi-cart-fill")),
                Some("cart-fill".to_string())
            );
            assert_eq!(
                bootstrap_icon_asset_name(Some("bi-0-circle")),
                Some("0-circle".to_string())
            );
            assert_eq!(
                bootstrap_icon_asset_name(Some(r#"<i class="bi bi-basket-fill"></i>"#)),
                Some("basket-fill".to_string())
            );
            assert_eq!(
                bootstrap_icon_asset_name(Some(
                    "https://icons.getbootstrap.com/assets/icons/0-circle.svg"
                )),
                Some("0-circle".to_string())
            );
            assert_eq!(
                bootstrap_icon_asset_name(Some("bootstrap-icons:calendar_check")),
                Some("calendar-check".to_string())
            );
            assert_eq!(
                bootstrap_icon_asset_name(Some("basket")),
                Some("basket".to_string())
            );
            assert_eq!(bootstrap_icon_asset_name(Some("bi-../../secret")), None);
            assert_eq!(
                bootstrap_icon_for_tui("bi-book-fill", TuiIconStyle::Label),
                "[book-fill]"
            );
            assert_eq!(
                bootstrap_icon_for_tui("bi-book-fill", TuiIconStyle::Font),
                " \u{f192} "
            );
            assert_eq!(
                bootstrap_icon_for_tui("bi-unknown-icon", TuiIconStyle::Raw),
                "bi-unknown-icon"
            );
            assert_eq!(list_icon_asset_name(None), Some("tag".to_string()));
            assert_eq!(
                list_icon_asset_name(Some(r#"<i class="bi bi-basket-fill"></i>"#)),
                Some("basket-fill".to_string())
            );
            assert_eq!(
                list_icon_asset_name(Some("bi bi-cart-fill")),
                Some("cart-fill".to_string())
            );
            assert_eq!(normalize_list_icon(Some("bi bi-cart-fill")), " \u{f23d} ");
            assert_eq!(normalize_list_icon(None), " \u{f5b0} ");
            assert_eq!(normalize_list_icon(Some("not an icon?")), " \u{f5b0} ");
            assert_eq!(list_icon_for_tui(Some("bi bi-cart-fill")), " \u{f23d} ");
            assert_eq!(
                bootstrap_icon_for_tui(&format!("bi-{ARCHIVED_LIST_ICON}"), TuiIconStyle::Label),
                "[archive]"
            );
            assert!(!list_icon_images_supported(ProtocolType::Halfblocks));
            assert!(list_icon_images_supported(ProtocolType::Kitty));
            assert!(list_icon_image_enabled(
                true,
                ProtocolType::Kitty,
                Some("cart-fill")
            ));
            assert!(!list_icon_image_enabled(
                false,
                ProtocolType::Kitty,
                Some("cart-fill")
            ));
            assert!(!list_icon_image_enabled(
                false,
                ProtocolType::Kitty,
                Some("cart-fill")
            ));
            assert!(!list_icon_image_enabled(
                true,
                ProtocolType::Halfblocks,
                Some("cart-fill")
            ));
            assert!(!list_icon_image_enabled(true, ProtocolType::Kitty, None));
        });
    }

    #[kramli_test_macros::test]
    fn tui_icon_style_reads_raw_environment_value() {
        crate::test_env::with_env_lock(|| {
            std::env::set_var(KRAMLI_ICON_STYLE_ENV, "raw");
            assert_eq!(tui_icon_style(), TuiIconStyle::Raw);
            std::env::set_var(KRAMLI_ICON_STYLE_ENV, "unexpected");
            assert_eq!(tui_icon_style(), TuiIconStyle::Font);
            std::env::remove_var(KRAMLI_ICON_STYLE_ENV);
            assert_eq!(tui_icon_style(), TuiIconStyle::Font);
        });
    }

    #[kramli_test_macros::test]
    fn bootstrap_sprite_contains_icons_from_official_symbol_ids() {
        let sprite = r#"
            <svg xmlns="http://www.w3.org/2000/svg">
              <symbol id="basket-fill" viewBox="0 0 16 16"></symbol>
              <symbol id="0-circle" viewBox="0 0 16 16"></symbol>
            </svg>
        "#;
        let parsed = bootstrap_icon_asset_name(Some(r#"<i class="bi bi-basket-fill"></i>"#))
            .expect("class icon should parse");
        assert!(bootstrap_sprite_contains_icon(sprite, &parsed));
        assert!(bootstrap_sprite_contains_icon(sprite, "0-circle"));
        assert!(!bootstrap_sprite_contains_icon(sprite, "missing-icon"));
        assert!(!bootstrap_sprite_contains_icon(sprite, "../secret"));
    }

    #[kramli_test_macros::test]
    fn bootstrap_icon_color_follows_theme_and_env_hints() {
        assert_eq!(
            icon_svg_color_from_values(Some("light"), None, None),
            "#1f4f8f"
        );
        assert_eq!(
            icon_svg_color_from_values(Some("dark"), None, None),
            "#7ec8ff"
        );
        assert_eq!(
            icon_svg_color_from_values(None, Some("15;0"), None),
            "#7ec8ff"
        );
        assert_eq!(
            icon_svg_color_from_values(None, Some("0;15"), None),
            "#1f4f8f"
        );
        assert_eq!(
            icon_svg_color_from_values(Some("dark"), None, Some("ABCDEF")),
            "#abcdef"
        );
        assert_eq!(
            icon_svg_color_from_values(Some("dark"), None, Some("not-a-color")),
            "#7ec8ff"
        );
    }

    #[kramli_test_macros::test]
    fn bootstrap_svg_icons_render_to_images() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16"><path d="M8 1a7 7 0 1 0 0 14A7 7 0 0 0 8 1"/></svg>"##;
        let image =
            render_bootstrap_svg_icon_with_color(svg, "#1f4f8f").expect("svg should render");
        assert!(image.width() >= 16);
        assert!(image.height() >= 16);
    }

    #[kramli_test_macros::test]
    fn item_filter_matches_text_notes_priority_and_tags() {
        let item = ListItem {
            id: 1,
            list_id: Some(1),
            text: "Replace batteries".to_string(),
            is_done: Some(false),
            notes: Some("AA size".to_string()),
            tldr: None,
            due_date: None,
            due_time: None,
            reminder: None,
            reminder_time: None,
            reminder_days_before: None,
            reminder_offsets: None,
            travel_time_minutes: None,
            planned_date: None,
            planned_time: None,
            priority: Some("high".to_string()),
            progress: None,
            tags: Some(vec!["hardware".to_string()]),
            parent_item_id: None,
            depth: None,
            position: None,
            completed_at: None,
            created_at: None,
            updated_at: None,
            assigned_to: None,
            child_count: None,
            done_child_count: None,
            comment_count: None,
            color: None,
            repeat_label: None,
            repeat_type: None,
            repeat_days: None,
            repeat_interval_value: None,
            repeat_interval_unit: None,
            repeat_cron: None,
            repeat_start_date: None,
            repeat_end_date: None,
            image_url: None,
            image_filename: None,
            attachments: None,
            user_id: None,
            last_edited_by: None,
            is_habit: None,
            health_goal: None,
            health_last_value: None,
            health_last_sync_at: None,
        };

        assert!(item_matches_filter(&item, "batteries"));
        assert!(item_matches_filter(&item, "aa"));
        assert!(item_matches_filter(&item, "high"));
        assert!(item_matches_filter(&item, "hardware"));
        assert!(!item_matches_filter(&item, "groceries"));
    }

    #[kramli_test_macros::test]
    fn tags_value_trims_and_drops_empty_tags() {
        assert_eq!(
            tags_value("foo, , bar"),
            Value::Array(vec![
                Value::String("foo".to_string()),
                Value::String("bar".to_string())
            ])
        );
    }

    #[kramli_test_macros::test]
    fn editor_reminder_details_enable_reminders_by_default() {
        assert!(editor_reminder_details_provided("09:00", &[]));
        assert!(editor_reminder_details_provided("", &[0, 60]));
        assert!(!editor_reminder_details_provided("  ", &[]));
    }

    #[kramli_test_macros::test]
    fn parses_iso_dates_and_rejects_invalid_dates() {
        assert_eq!(
            parse_iso_date("2026-06-14T10:00:00Z"),
            Some(SimpleDate {
                year: 2026,
                month: 6,
                day: 14,
            })
        );
        assert_eq!(parse_iso_date("2026-02-29"), None);
        assert_eq!(
            parse_iso_date("2024-02-29"),
            Some(SimpleDate {
                year: 2024,
                month: 2,
                day: 29,
            })
        );
        assert_eq!(parse_iso_date("2026-13-01"), None);
    }

    #[kramli_test_macros::test]
    fn validates_due_date_editor_input() {
        assert!(valid_due_date_input(""));
        assert!(valid_due_date_input("2026-06-17"));
        assert!(valid_due_date_input("2026-06-17T09:30"));
        assert!(valid_due_date_input("2026-06-17T09:30:00Z"));
        assert!(valid_due_date_input("morgen"));
        assert!(valid_due_date_input("tomorrow 09:30"));
        assert!(valid_due_date_input("mañana"));
        assert!(!valid_due_date_input("2026-02-29"));
        assert!(!valid_due_date_input("2026-06-17 later"));
        assert!(due_date_input_prefix_allowed("2026-06-"));
        assert!(due_date_input_prefix_allowed("morgen"));
        assert!(due_date_input_prefix_allowed("mañana"));
    }

    #[kramli_test_macros::test]
    fn preserves_due_time_suffix_when_moving_dates() {
        let target = SimpleDate {
            year: 2026,
            month: 6,
            day: 20,
        };
        assert_eq!(
            due_date_with_preserved_time(Some("2026-06-14T08:30:00Z"), target),
            "2026-06-20T08:30:00Z"
        );
        assert_eq!(
            due_date_with_preserved_time(Some("2026-06-14 08:30"), target),
            "2026-06-20 08:30"
        );
        assert_eq!(
            due_date_with_preserved_time(Some("2026-06-14"), target),
            "2026-06-20"
        );
    }

    #[kramli_test_macros::test]
    fn due_date_with_hour_delta_wraps_across_days() {
        let fallback = SimpleDate {
            year: 2026,
            month: 6,
            day: 14,
        };
        assert_eq!(
            due_date_with_hour_delta(Some("2026-06-14T23:15"), fallback, 2),
            "2026-06-15T01:15"
        );
        assert_eq!(
            due_date_with_hour_delta(Some("2026-06-14T00:15"), fallback, -2),
            "2026-06-13T22:15"
        );
        assert_eq!(
            due_date_with_hour_delta(None, fallback, 0),
            "2026-06-14T09:00"
        );
    }

    #[kramli_test_macros::test]
    fn calendar_date_helpers_use_monday_first_weeks() {
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(weekday_monday0(2026, 6, 1), 0);
        assert_eq!(weekday_monday0(2026, 6, 7), 6);
        assert_eq!(
            civil_from_days(days_from_civil(2026, 6, 14)),
            SimpleDate {
                year: 2026,
                month: 6,
                day: 14,
            }
        );
    }

    #[kramli_test_macros::test]
    fn calendar_cell_widths_fit_available_width() {
        assert_eq!(calendar_cell_widths(0), [0; 7]);
        assert_eq!(calendar_cell_widths(7), [1, 1, 1, 1, 1, 1, 1]);
        assert_eq!(calendar_cell_widths(10), [2, 2, 2, 1, 1, 1, 1]);
    }

    #[kramli_test_macros::test]
    fn calendar_rows_use_visible_separators() {
        assert_eq!(
            calendar_row(["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"], &[2; 7]),
            "Mo│Di│Mi│Do│Fr│Sa│So"
        );
    }

    #[kramli_test_macros::test]
    fn calendar_panel_layout_switches_between_wide_and_stacked_modes() {
        let (month_wide, agenda_wide) = calendar_panel_layout(Rect::new(0, 0, 100, 20));
        assert_eq!(month_wide.y, agenda_wide.y);
        assert!(month_wide.width > agenda_wide.width);

        let (month_narrow, agenda_narrow) = calendar_panel_layout(Rect::new(0, 0, 60, 20));
        assert!(month_narrow.y < agenda_narrow.y);
        assert_eq!(month_narrow.x, agenda_narrow.x);
    }

    #[kramli_test_macros::test]
    fn calendar_day_cell_labels_show_selection_today_and_overflow() {
        let date = SimpleDate {
            year: 2026,
            month: 6,
            day: 14,
        };
        assert_eq!(calendar_day_cell_label(date, true, 0, false, false), " 14 ");
        assert_eq!(calendar_day_cell_label(date, true, 3, false, true), "*143");
        assert_eq!(
            calendar_day_cell_label(date, true, 12, true, false),
            "[14+]"
        );
        assert_eq!(
            calendar_day_cell_label(date, false, 0, false, false),
            "(14)"
        );
    }

    #[kramli_test_macros::test]
    fn calendar_day_selection_prefers_drag_target_and_selected_day() {
        let date = SimpleDate {
            year: 2026,
            month: 6,
            day: 14,
        };
        let other = SimpleDate {
            year: 2026,
            month: 6,
            day: 15,
        };

        assert!(calendar_day_is_selected(date, None, true, None));
        assert!(!calendar_day_is_selected(other, None, false, None));

        assert!(calendar_day_is_selected(other, Some(other), false, None));
        assert!(!calendar_day_is_selected(date, Some(other), true, None));

        assert!(calendar_day_is_selected(
            date,
            Some(other),
            false,
            Some(date)
        ));
    }

    #[kramli_test_macros::test]
    fn format_iso_date_zero_pads_month_and_day() {
        assert_eq!(
            format_iso_date(SimpleDate {
                year: 2026,
                month: 6,
                day: 4,
            }),
            "2026-06-04"
        );
    }

    #[kramli_test_macros::test]
    fn shifted_date_moves_across_month_boundaries() {
        assert_eq!(
            shifted_date(
                SimpleDate {
                    year: 2026,
                    month: 6,
                    day: 1,
                },
                -1,
            ),
            SimpleDate {
                year: 2026,
                month: 5,
                day: 31,
            }
        );
        assert_eq!(
            shifted_date(
                SimpleDate {
                    year: 2026,
                    month: 6,
                    day: 30,
                },
                1,
            ),
            SimpleDate {
                year: 2026,
                month: 7,
                day: 1,
            }
        );
    }

    #[kramli_test_macros::test]
    fn shifted_month_preserves_day_and_clamps_month_end() {
        assert_eq!(
            shifted_month(
                SimpleDate {
                    year: 2026,
                    month: 1,
                    day: 31,
                },
                1,
            ),
            SimpleDate {
                year: 2026,
                month: 2,
                day: 28,
            }
        );
        assert_eq!(
            shifted_month(
                SimpleDate {
                    year: 2026,
                    month: 1,
                    day: 15,
                },
                -1,
            ),
            SimpleDate {
                year: 2025,
                month: 12,
                day: 15,
            }
        );
    }

    #[kramli_test_macros::test]
    fn start_of_month_keeps_year_and_month() {
        assert_eq!(
            start_of_month(SimpleDate {
                year: 2026,
                month: 6,
                day: 14,
            }),
            SimpleDate {
                year: 2026,
                month: 6,
                day: 1,
            }
        );
    }

    #[kramli_test_macros::test]
    fn calendar_hit_helpers_return_dates_and_items() {
        let date = SimpleDate {
            year: 2026,
            month: 6,
            day: 14,
        };
        let layout = CalendarLayout {
            title: "test".to_string(),
            month_title: "month".to_string(),
            agenda_title: "agenda".to_string(),
            month_area: Rect::new(0, 0, 40, 10),
            agenda_area: Rect::new(41, 0, 20, 10),
            month_lines: Vec::new(),
            agenda_lines: Vec::new(),
            date_hits: vec![CalendarDateHit {
                rect: Rect::new(4, 5, 8, 1),
                date,
            }],
            item_hits: vec![CalendarItemHit {
                rect: Rect::new(4, 8, 40, 1),
                item_index: 7,
            }],
        };

        assert_eq!(calendar_date_at(&layout, 6, 5), Some(date));
        assert_eq!(calendar_date_at(&layout, 20, 5), None);
        assert_eq!(calendar_item_at(&layout, 10, 8), Some(7));
        assert_eq!(calendar_item_at(&layout, 10, 9), None);
    }

    #[kramli_test_macros::test]
    fn calendar_pointer_date_matches_rendered_grid_cells() {
        let content = Rect::new(0, 0, 80, 20);
        let month = SimpleDate {
            year: 2026,
            month: 6,
            day: 1,
        };

        let inner = content.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let (month_area, _) = calendar_panel_layout(inner);
        let month_inner = month_area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let widths = calendar_cell_widths(month_inner.width.saturating_sub(6));
        let monday_row = month_inner.y.saturating_add(1);

        assert_eq!(
            calendar_pointer_date(content, month_inner.x, monday_row, month),
            Some(SimpleDate {
                year: 2026,
                month: 6,
                day: 1,
            })
        );
        assert_eq!(
            calendar_pointer_date(
                content,
                month_inner.x.saturating_add(widths[0]),
                monday_row,
                month
            ),
            None
        );
    }

    #[kramli_test_macros::test]
    fn calendar_month_filter_keeps_only_visible_month_dates() {
        let month = SimpleDate {
            year: 2026,
            month: 6,
            day: 1,
        };

        assert!(same_calendar_month(
            SimpleDate {
                year: 2026,
                month: 6,
                day: 30,
            },
            month
        ));
        assert!(!same_calendar_month(
            SimpleDate {
                year: 2026,
                month: 7,
                day: 1,
            },
            month
        ));
    }

    #[kramli_test_macros::test]
    fn calendar_month_agenda_groups_dates_and_undated_items() {
        let mut items = vec![
            sample_item(1, "Milk"),
            sample_item(2, "Bread"),
            sample_item(3, "Apples"),
            sample_item(4, "No date"),
        ];
        items[0].due_date = Some("2026-06-04".to_string());
        items[1].due_date = Some("2026-06-04".to_string());
        items[2].due_date = Some("2026-06-14".to_string());

        let mut dated = BTreeMap::new();
        dated.insert(
            SimpleDate {
                year: 2026,
                month: 6,
                day: 4,
            },
            vec![0, 1],
        );
        dated.insert(
            SimpleDate {
                year: 2026,
                month: 6,
                day: 14,
            },
            vec![2],
        );

        let mut out = Vec::new();
        push_calendar_month_agenda_entries(&mut out, &dated, &[3], &items, 2, 20);

        assert_eq!(out[0], ("2026-06-04".to_string(), None));
        assert_eq!(out[1], ("  Milk".to_string(), Some(0)));
        assert_eq!(out[2], ("  Bread".to_string(), Some(1)));
        assert_eq!(out[3], ("2026-06-14".to_string(), None));
        assert_eq!(out[4], ("> Apples".to_string(), Some(2)));
        assert_eq!(
            out[5],
            (
                tr_args("tui-calendar-undated", &[("count", "1".to_string())]),
                None
            )
        );
        assert_eq!(out[6], ("  No date".to_string(), Some(3)));
    }

    #[kramli_test_macros::test]
    fn calendar_month_agenda_respects_max_rows() {
        let mut items = vec![sample_item(1, "Milk"), sample_item(2, "Bread")];
        items[0].due_date = Some("2026-06-04".to_string());
        items[1].due_date = Some("2026-06-04".to_string());

        let mut dated = BTreeMap::new();
        dated.insert(
            SimpleDate {
                year: 2026,
                month: 6,
                day: 4,
            },
            vec![0, 1],
        );

        let mut out = Vec::new();
        push_calendar_month_agenda_entries(&mut out, &dated, &[], &items, 0, 3);

        assert_eq!(out.len(), 3);
        assert_eq!(out[0], ("2026-06-04".to_string(), None));
        assert_eq!(out[1], ("> Milk".to_string(), Some(0)));
        assert_eq!(
            out[2],
            (
                tr_args("tui-calendar-more", &[("count", "1".to_string())]),
                None
            )
        );
    }

    #[kramli_test_macros::test]
    fn centered_popup_stays_inside_small_terminals() {
        let area = Rect::new(0, 0, 20, 8);
        let (outer, inner) = centered_popup(area, 56, 94, 16, 24);

        assert!(outer.width <= area.width);
        assert!(outer.height <= area.height);
        assert!(outer.x >= area.x);
        assert!(outer.y >= area.y);
        assert!(outer.x + outer.width <= area.x + area.width);
        assert!(outer.y + outer.height <= area.y + area.height);
        assert!(inner.x >= outer.x);
        assert!(inner.y >= outer.y);
        assert!(inner.x + inner.width <= outer.x + outer.width);
        assert!(inner.y + inner.height <= outer.y + outer.height);
    }

    #[kramli_test_macros::test]
    fn centered_popup_uses_requested_bounds_when_space_allows() {
        let area = Rect::new(0, 0, 120, 40);
        let (outer, _) = centered_popup(area, 56, 94, 16, 24);

        assert_eq!(outer.width, 94);
        assert_eq!(outer.height, 24);
        assert_eq!(outer.x, 13);
        assert_eq!(outer.y, 8);
    }

    #[kramli_test_macros::test]
    fn editor_layout_stays_inside_small_terminals() {
        let area = Rect::new(0, 0, 40, 10);
        let layout = editor_layout(area);

        assert!(layout.outer.width <= area.width);
        assert!(layout.outer.height <= area.height);
        assert!(layout.outer.x + layout.outer.width <= area.x + area.width);
        assert!(layout.outer.y + layout.outer.height <= area.y + area.height);
    }

    #[kramli_test_macros::test]
    fn beta_consent_layout_stays_inside_small_terminals() {
        let area = Rect::new(0, 0, 32, 8);
        let layout = beta_consent_layout(area);

        assert!(layout.outer.width <= area.width);
        assert!(layout.outer.height <= area.height);
        assert!(layout.outer.x + layout.outer.width <= area.x + area.width);
        assert!(layout.outer.y + layout.outer.height <= area.y + area.height);
    }

    #[kramli_test_macros::test]
    fn item_rows_area_rejects_block_borders() {
        let block = Rect::new(10, 5, 20, 8);
        let rows = item_rows_area(block);

        assert!(!rect_contains(rows, 11, 5));
        assert!(!rect_contains(rows, 10, 6));
        assert!(rect_contains(rows, 11, 6));
    }

    #[kramli_test_macros::test]
    fn detects_supported_image_protocols_from_terminal_env() {
        assert!(
            detected_protocol_from_env_values("alacritty", "", "", false, false, false).is_none()
        );
        assert!(matches!(
            detected_protocol_from_env_values("xterm-kitty", "", "", false, false, false),
            Some(ProtocolType::Kitty)
        ));
        assert!(matches!(
            detected_protocol_from_env_values("xterm-256color", "ghostty", "", false, false, false),
            Some(ProtocolType::Kitty)
        ));
        assert!(matches!(
            detected_protocol_from_env_values("konsole", "", "", false, false, false),
            Some(ProtocolType::Kitty)
        ));
        assert!(matches!(
            detected_protocol_from_env_values("xterm-256color", "", "", true, false, false),
            Some(ProtocolType::Kitty)
        ));
        assert!(matches!(
            detected_protocol_from_env_values("foot", "", "", false, false, false),
            Some(ProtocolType::Sixel)
        ));
        assert!(matches!(
            detected_protocol_from_env_values("xterm-sixel", "", "", false, false, false),
            Some(ProtocolType::Sixel)
        ));
        assert!(matches!(
            detected_protocol_from_env_values("xterm-256color", "", "", false, false, true),
            Some(ProtocolType::Sixel)
        ));
        assert!(matches!(
            detected_protocol_from_env_values("xterm-256color", "wezterm", "", false, false, false),
            Some(ProtocolType::Iterm2)
        ));
        assert!(matches!(
            detected_protocol_from_env_values(
                "xterm-256color",
                "iterm.app",
                "",
                false,
                false,
                false
            ),
            Some(ProtocolType::Iterm2)
        ));
        assert!(matches!(
            detected_protocol_from_env_values("xterm-256color", "", "", false, true, false),
            Some(ProtocolType::Iterm2)
        ));
        assert!(matches!(
            detected_protocol_from_env_values("vscode", "", "", false, false, false),
            Some(ProtocolType::Iterm2)
        ));
    }

    #[kramli_test_macros::test]
    fn image_preference_covers_env_overrides() {
        crate::test_env::with_env_lock(|| {
            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "kitty");
            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
            std::env::set_var(TERM_ENV, "xterm-256color");
            std::env::set_var(TERM_PROGRAM_ENV, "WezTerm");
            std::env::set_var(LC_TERMINAL_ENV, "iTerm2");
            std::env::set_var(ITERM_SESSION_ID_ENV, "seed-session");
            let previous_protocol = std::env::var_os(KRAMLI_TUI_IMAGE_PROTOCOL_ENV);
            let previous_images = std::env::var_os(KRAMLI_TUI_IMAGES_ENV);
            let previous_term = std::env::var_os(TERM_ENV);
            let previous_program = std::env::var_os(TERM_PROGRAM_ENV);
            let previous_lc_terminal = std::env::var_os(LC_TERMINAL_ENV);
            let previous_iterm = std::env::var_os(ITERM_SESSION_ID_ENV);

            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "none");
            assert!(matches!(
                image_protocol_preference(),
                ImageProtocolPreference::Off
            ));

            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "kitty");
            assert!(matches!(
                image_protocol_preference(),
                ImageProtocolPreference::Forced(ProtocolType::Kitty)
            ));
            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "sixel");
            assert!(matches!(
                image_protocol_preference(),
                ImageProtocolPreference::Forced(ProtocolType::Sixel)
            ));
            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "imgcat");
            assert!(matches!(
                image_protocol_preference(),
                ImageProtocolPreference::Forced(ProtocolType::Iterm2)
            ));
            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "halfblocks");
            assert!(matches!(
                image_protocol_preference(),
                ImageProtocolPreference::Forced(ProtocolType::Halfblocks)
            ));
            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "unknown");
            assert!(matches!(
                image_protocol_preference(),
                ImageProtocolPreference::Auto
            ));

            std::env::remove_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV);
            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "0");
            assert!(matches!(
                image_protocol_preference(),
                ImageProtocolPreference::Off
            ));

            restore_env_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, previous_protocol);
            restore_env_var(KRAMLI_TUI_IMAGES_ENV, previous_images);
            restore_env_var(TERM_ENV, previous_term);
            restore_env_var(TERM_PROGRAM_ENV, previous_program);
            restore_env_var(LC_TERMINAL_ENV, previous_lc_terminal);
            restore_env_var(ITERM_SESSION_ID_ENV, previous_iterm);
        });
    }

    #[kramli_test_macros::test]
    fn build_picker_and_probe_detection_cover_auto_probe_paths() {
        crate::test_env::with_env_lock(|| {
            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
            std::env::set_var(TERM_ENV, "xterm-kitty");
            std::env::set_var(TERM_PROGRAM_ENV, "kitty");
            std::env::set_var(LC_TERMINAL_ENV, "kitty");
            std::env::set_var(KITTY_WINDOW_ID_ENV, "1");
            std::env::set_var(ITERM_SESSION_ID_ENV, "seed-session");
            std::env::set_var(WT_SESSION_ENV, "seed-session");
            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
            let previous_images = std::env::var_os(KRAMLI_TUI_IMAGES_ENV);
            let previous_term = std::env::var_os(TERM_ENV);
            let previous_program = std::env::var_os(TERM_PROGRAM_ENV);
            let previous_lc_terminal = std::env::var_os(LC_TERMINAL_ENV);
            let previous_kitty = std::env::var_os(KITTY_WINDOW_ID_ENV);
            let previous_iterm = std::env::var_os(ITERM_SESSION_ID_ENV);
            let previous_wt = std::env::var_os(WT_SESSION_ENV);

            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
            std::env::set_var(TERM_ENV, "xterm-256color");
            std::env::set_var(TERM_PROGRAM_ENV, "iTerm.app");
            std::env::set_var(LC_TERMINAL_ENV, "iTerm2");
            std::env::remove_var(KITTY_WINDOW_ID_ENV);
            std::env::remove_var(WT_SESSION_ENV);

            let (picker, inline_enabled) = build_image_picker(ImageProtocolPreference::Auto);
            assert!(inline_enabled);
            assert_eq!(picker.protocol_type(), ProtocolType::Iterm2);

            std::env::remove_var(KRAMLI_TUI_IMAGES_ENV);
            std::env::set_var(TERM_ENV, "xterm-256color");
            std::env::set_var(TERM_PROGRAM_ENV, "wezterm");
            std::env::set_var(LC_TERMINAL_ENV, "");
            std::env::remove_var(KITTY_WINDOW_ID_ENV);
            std::env::remove_var(ITERM_SESSION_ID_ENV);
            std::env::remove_var(WT_SESSION_ENV);
            assert!(should_probe_terminal_images());

            std::env::set_var(TERM_ENV, "dumb");
            std::env::set_var(TERM_PROGRAM_ENV, "");
            std::env::remove_var(KITTY_WINDOW_ID_ENV);
            std::env::remove_var(ITERM_SESSION_ID_ENV);
            std::env::remove_var(WT_SESSION_ENV);
            assert!(!should_probe_terminal_images());

            restore_env_var(KRAMLI_TUI_IMAGES_ENV, previous_images);
            restore_env_var(TERM_ENV, previous_term);
            restore_env_var(TERM_PROGRAM_ENV, previous_program);
            restore_env_var(LC_TERMINAL_ENV, previous_lc_terminal);
            restore_env_var(KITTY_WINDOW_ID_ENV, previous_kitty);
            restore_env_var(ITERM_SESSION_ID_ENV, previous_iterm);
            restore_env_var(WT_SESSION_ENV, previous_wt);
        });
    }

    #[kramli_test_macros::test]
    fn platform_modifier_labels_respect_text_style_and_locale_fallbacks() {
        crate::test_env::with_env_vars(&[("KRAMLI_TUI_KEY_STYLE", "text")], || {
            if cfg!(target_os = "macos") {
                assert_eq!(platform_control_label(), "Ctrl+");
                assert_eq!(platform_alt_label(), "Opt+");
            } else {
                assert_eq!(platform_control_label(), platform_control_text_label());
                assert_eq!(platform_alt_label(), "Alt+");
            }
        });
        crate::test_env::with_env_vars(&[("KRAMLI_TUI_KEY_STYLE", "symbols")], || {
            if cfg!(target_os = "macos") {
                assert_eq!(platform_control_label(), "⌃");
                assert_eq!(platform_alt_label(), "⌥");
            }
        });
        crate::test_env::with_env_vars(
            &[("KRAMLI_LANG", "de_DE.UTF-8"), ("LC_ALL", "de_DE.UTF-8")],
            || {
                if cfg!(not(target_os = "macos")) {
                    assert_eq!(platform_control_text_label(), "Strg+");
                }
                assert!(is_german_locale());
            },
        );
        crate::test_env::with_env_vars(&[("KRAMLI_LANG", "en_US.UTF-8")], || {
            assert!(!is_german_locale());
        });
    }

    #[kramli_test_macros::test]
    fn editor_value_helpers_cover_all_fields() {
        let mut editor = EditorState {
            mode: EditorMode::Edit,
            item_id: Some(1),
            text: "text".to_string(),
            due_date: "due_date".to_string(),
            due_time: "due_time".to_string(),
            planned_date: "planned_date".to_string(),
            planned_time: "planned_time".to_string(),
            reminder: "reminder".to_string(),
            reminder_time: "reminder_time".to_string(),
            reminder_offsets: "reminder_offsets".to_string(),
            travel_time_minutes: "travel_time_minutes".to_string(),
            priority: "priority".to_string(),
            tags: "tags".to_string(),
            progress: "progress".to_string(),
            habit: "habit".to_string(),
            health_metric: "health_metric".to_string(),
            health_threshold: "health_threshold".to_string(),
            health_workout_type: "health_workout_type".to_string(),
            notes: "notes".to_string(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Edit, Some(1))
        };

        let cases = vec![
            (EditorField::Text, "text"),
            (EditorField::DueDate, "due_date"),
            (EditorField::DueTime, "due_time"),
            (EditorField::PlannedDate, "planned_date"),
            (EditorField::PlannedTime, "planned_time"),
            (EditorField::Reminder, "reminder"),
            (EditorField::ReminderTime, "reminder_time"),
            (EditorField::ReminderOffsets, "reminder_offsets"),
            (EditorField::TravelTimeMinutes, "travel_time_minutes"),
            (EditorField::Priority, "priority"),
            (EditorField::Tags, "tags"),
            (EditorField::Progress, "progress"),
            (EditorField::Habit, "habit"),
            (EditorField::HealthMetric, "health_metric"),
            (EditorField::HealthThreshold, "health_threshold"),
            (EditorField::HealthWorkoutType, "health_workout_type"),
            (EditorField::Notes, "notes"),
        ];

        for (field, expected) in cases {
            editor.active_field = field;
            assert_eq!(active_editor_value(&editor), expected);
            *active_editor_value_mut(&mut editor) = format!("{expected}+");
            assert_eq!(active_editor_value(&editor), &format!("{expected}+"));
        }
    }

    #[kramli_test_macros::test]
    fn kanban_defaults_and_editor_suggestion_helpers_cover_remaining_branches() {
        let mut app = test_app();
        app.lists.clear();
        let columns = app.kanban_columns();
        assert_eq!(columns.len(), 2);
        assert!(!columns[0].is_done);
        assert!(columns[1].is_done);
        assert_eq!(app.progress_choices().len(), 2);

        let mut item = sample_item(1, "Task");
        item.tags = Some(vec![
            "Milk".to_string(),
            " milk ".to_string(),
            "Bread".to_string(),
        ]);
        app.items = vec![item];
        assert_eq!(
            app.tag_suggestions(),
            vec!["Bread".to_string(), "Milk".to_string()]
        );

        app.editor = Some(EditorState {
            mode: EditorMode::Edit,
            item_id: Some(1),
            text: "Task".to_string(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: tr("label-off"),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: "Br".to_string(),
            progress: tr("tui-kanban-open"),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Reminder,
            ..EditorState::blank(EditorMode::Edit, Some(1))
        });
        assert!(app.apply_editor_suggestion(1));
        if let Some(editor) = app.editor.as_mut() {
            editor.active_field = EditorField::Progress;
        }
        assert!(app.apply_editor_suggestion(1));
        if let Some(editor) = app.editor.as_mut() {
            editor.active_field = EditorField::Tags;
        }
        assert!(app.apply_editor_suggestion(1));
    }

    #[kramli_test_macros::tokio_test]
    async fn profile_result_mode_mouse_and_calendar_hour_false_paths_are_covered() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        let profile = Profile {
            id: Some(1),
            display_name: Some("Ada".to_string()),
            email: None,
            photo_url: None,
            lang: None,
            is_anonymous: Some(false),
            created_at: None,
            legal: Some(crate::models::ProfileLegalStatus {
                pending: vec![crate::models::ProfilePendingLegalDoc {
                    key: Some("privacy".to_string()),
                }],
            }),
            terms_accepted: Some(false),
        };
        app.apply_profile_result(app.profile_generation, Ok(profile));
        assert!(app
            .status
            .as_deref()
            .is_some_and(|value| value.contains("privacy")));
        app.apply_profile_result(app.profile_generation, Err("profile failed".to_string()));
        assert_eq!(app.status.as_deref(), Some("profile failed"));

        app.mode = ViewMode::Kanban;
        app.handle_mode_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 1, 1),
            Rect::new(0, 0, 80, 24),
            MouseButtons {
                left_down: true,
                left_drag: false,
                left_up: false,
            },
        )
        .await
        .expect("kanban mode mouse branch should be reachable");

        app.mode = ViewMode::Calendar;
        app.handle_mode_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 1, 1),
            Rect::new(0, 0, 80, 24),
            MouseButtons {
                left_down: true,
                left_drag: false,
                left_up: false,
            },
        )
        .await
        .expect("calendar mode mouse branch should be reachable");

        app.mode = ViewMode::List;
        assert!(!app
            .move_selected_item_calendar_hours(0)
            .await
            .expect("zero delta should return false"));
        app.mode = ViewMode::Calendar;
        app.items.clear();
        assert!(!app
            .move_selected_item_calendar_hours(2)
            .await
            .expect("missing selected item should return false"));
    }

    #[kramli_test_macros::tokio_test]
    async fn localized_bool_input_and_icon_marker_helpers_cover_remaining_branches() {
        crate::i18n::set_locale("de");
        assert_eq!(parse_editor_bool_input(&tr("label-on")), Some(true));
        assert_eq!(parse_editor_bool_input(&tr("label-off")), Some(false));
        crate::i18n::set_locale("en");

        let mut app = test_app();
        app.set_inline_images_enabled(true);
        app.picker.set_protocol_type(ProtocolType::Sixel);
        let mut icon_targets = Vec::new();
        let mut used_cells = 0;
        let marker = trailing_list_icon_marker(
            &mut app,
            &mut icon_targets,
            ARCHIVED_LIST_ICON,
            3,
            5,
            &mut used_cells,
        );
        assert_eq!(marker, "   ");
        assert_eq!(icon_targets.len(), 1);

        let (picker, inline_enabled) =
            build_image_picker(ImageProtocolPreference::Forced(ProtocolType::Kitty));
        assert!(inline_enabled);
        assert_eq!(picker.protocol_type(), ProtocolType::Kitty);

        tokio::task::yield_now().await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_tui_entrypoint_is_reachable_under_cfg_test() {
        crate::test_env::with_env_lock_async(|| async {
            let _ = run_tui().await;
        })
        .await;
    }

    #[kramli_test_macros::test]
    fn iterm_env_overrides_bad_kitty_probe_result() {
        assert!(matches!(
            env_override_for_probed_protocol(ProtocolType::Kitty, Some(ProtocolType::Iterm2)),
            Some(ProtocolType::Iterm2)
        ));
        assert!(matches!(
            env_override_for_probed_protocol(ProtocolType::Halfblocks, Some(ProtocolType::Iterm2)),
            Some(ProtocolType::Iterm2)
        ));
        assert!(
            env_override_for_probed_protocol(ProtocolType::Kitty, Some(ProtocolType::Kitty))
                .is_none()
        );
        assert!(
            env_override_for_probed_protocol(ProtocolType::Sixel, Some(ProtocolType::Iterm2))
                .is_none()
        );
    }

    #[kramli_test_macros::test]
    fn kanban_down_moves_within_same_column() {
        let buckets = vec![vec![0, 2, 4], vec![1, 3], vec![]];

        assert_eq!(next_kanban_selection(&buckets, 0, 1), Some(2));
        assert_eq!(next_kanban_selection(&buckets, 2, 1), Some(4));
        assert_eq!(next_kanban_selection(&buckets, 4, 1), Some(4));
        assert_eq!(next_kanban_selection(&buckets, 4, -1), Some(2));
        assert_eq!(next_kanban_selection(&buckets, 999, 1), Some(2));
    }

    #[kramli_test_macros::test]
    fn stepped_kanban_selection_applies_multi_step_delta_in_column() {
        let buckets = vec![vec![10, 11, 12, 13], vec![20, 21]];

        assert_eq!(stepped_kanban_selection(&buckets, 10, 3), Some(13));
        assert_eq!(stepped_kanban_selection(&buckets, 13, -2), Some(11));
        assert_eq!(stepped_kanban_selection(&buckets, 13, 99), None);
        assert_eq!(stepped_kanban_selection(&buckets, 20, 1), Some(21));
    }

    #[kramli_test_macros::test]
    fn kanban_window_reserves_hint_rows_without_losing_selection() {
        let bucket = vec![0, 1, 2, 3, 4, 5, 6, 7];
        let (start, item_count, show_top, show_bottom) = kanban_window(&bucket, 6, 5);
        assert!(show_top);
        assert!(!show_bottom);
        assert_eq!(item_count, 4);
        assert!(start <= 6 && 6 < start + item_count);
    }

    #[kramli_test_macros::test]
    fn next_kanban_column_selection_keeps_row_position() {
        let buckets = vec![vec![10, 11, 12], vec![20, 21], vec![], vec![30, 31, 32, 33]];

        assert_eq!(next_kanban_column_selection(&buckets, 11, 1), Some(21));
        assert_eq!(next_kanban_column_selection(&buckets, 12, 1), Some(21));
        assert_eq!(next_kanban_column_selection(&buckets, 21, 1), Some(31));
        assert_eq!(next_kanban_column_selection(&buckets, 31, -1), Some(21));
        assert_eq!(next_kanban_column_selection(&buckets, 10, -1), None);
    }

    #[kramli_test_macros::test]
    fn wrapped_index_wraps_in_both_directions() {
        assert_eq!(wrapped_index(0, 1, 3), 1);
        assert_eq!(wrapped_index(2, 1, 3), 0);
        assert_eq!(wrapped_index(0, -1, 3), 2);
        assert_eq!(wrapped_index(99, 1, 3), 0);
        assert_eq!(wrapped_index(3, 2, 0), 0);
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
    fn autocomplete_last_tag_replaces_only_last_segment() {
        let suggestions = vec![
            "Brot".to_string(),
            "Milch".to_string(),
            "Butter".to_string(),
        ];

        assert_eq!(
            autocomplete_last_tag("bro", &suggestions, 1),
            Some("Brot".to_string())
        );
        assert_eq!(
            autocomplete_last_tag("Brot, mi", &suggestions, 1),
            Some("Brot, Milch".to_string())
        );
        assert_eq!(
            autocomplete_last_tag("Brot,  mi", &suggestions, 1),
            Some("Brot,  Milch".to_string())
        );
        assert_eq!(
            autocomplete_last_tag("Brot, Milch", &suggestions, 1),
            Some("Brot, Butter".to_string())
        );
        assert_eq!(autocomplete_last_tag("Brot, xyz", &suggestions, 1), None);
    }

    #[kramli_test_macros::test]
    fn wrapped_kanban_selection_cycles_within_column() {
        let buckets = vec![vec![10, 11, 12], vec![20, 21]];

        assert_eq!(stepped_kanban_selection_wrapped(&buckets, 12, 1), Some(10));
        assert_eq!(stepped_kanban_selection_wrapped(&buckets, 10, -1), Some(12));
        assert_eq!(stepped_kanban_selection_wrapped(&buckets, 10, 4), Some(11));
        assert_eq!(stepped_kanban_selection_wrapped(&buckets, 999, 1), Some(11));
        assert_eq!(
            stepped_kanban_selection_wrapped(&buckets, 999, 0),
            Some(999)
        );
        assert_eq!(stepped_kanban_selection_wrapped(&[], 0, 1), None);
    }

    #[kramli_test_macros::test]
    fn key_bindings_match_shifted_default_letters() {
        let bindings = KeyBindings {
            bindings: default_key_bindings(),
        };
        let action =
            bindings.action_for_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT));
        assert_eq!(action, Some(FooterAction::Add));
    }

    #[kramli_test_macros::test]
    fn key_binding_parser_supports_remap_tokens() {
        let binding = parse_key_binding("ctrl+x").expect("valid key binding");
        assert!(binding.label.ends_with("X"));
        assert!(binding.matches(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)));
        assert!(!binding.matches(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty())));

        let space = parse_key_binding("space").expect("space binding");
        assert_eq!(space.label, "SPC");
        assert!(space.matches(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty())));
    }

    #[kramli_test_macros::test]
    fn key_binding_parser_accepts_platform_modifier_aliases() {
        let strg = parse_key_binding("strg+s").expect("German Strg alias");
        assert!(strg.matches(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)));

        let cmd = parse_key_binding("cmd+s").expect("macOS Cmd alias");
        assert!(cmd.matches(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)));

        let command = parse_key_binding("command+p").expect("Command alias");
        assert!(command.matches(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)));

        let super_key = parse_key_binding("super+x").expect("Super alias");
        assert!(super_key.matches(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)));

        let win = parse_key_binding("win+r").expect("Win alias");
        assert!(win.matches(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)));

        let opt = parse_key_binding("opt+up").expect("Opt alias");
        assert!(opt.matches(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT)));

        assert!(parse_key_binding("umschalt+tab").is_some());
    }

    #[kramli_test_macros::test]
    fn auto_handoff_only_sends_current_pending_list() {
        assert!(should_send_auto_handoff(Some(42), Some(42), 42));
        assert!(!should_send_auto_handoff(Some(43), Some(42), 42));
        assert!(!should_send_auto_handoff(Some(42), Some(43), 42));
        assert!(!should_send_auto_handoff(None, Some(42), 42));
    }

    #[kramli_test_macros::test]
    fn auto_handoff_env_flag_defaults_on_and_can_disable() {
        assert!(auto_handoff_enabled_from_value(None));
        assert!(auto_handoff_enabled_from_value(Some("invalid")));
        assert!(!auto_handoff_enabled_from_value(Some("0")));
        assert!(!auto_handoff_enabled_from_value(Some("no")));
        assert!(auto_handoff_enabled_from_value(Some("yes")));
    }

    #[kramli_test_macros::test]
    fn parse_state_config_columns_supports_strings_and_objects() {
        let columns = parse_state_config_columns(Some(
            r#"["My day", {"name":"Done","is_done":true}, {"name":"My day"}, {"name":"Review","done":false}]"#,
        ));
        assert_eq!(columns.len(), 3);
        assert_eq!(columns[0].name, "My day");
        assert!(!columns[0].is_done);
        assert_eq!(columns[1].name, "Done");
        assert!(columns[1].is_done);
        assert_eq!(columns[2].name, "Review");
        assert!(!columns[2].is_done);
    }

    #[kramli_test_macros::test]
    fn parse_state_config_columns_marks_last_done_when_missing() {
        let columns = parse_state_config_columns(Some(r#"["Open", "My day"]"#));
        assert_eq!(columns.len(), 2);
        assert!(!columns[0].is_done);
        assert!(columns[1].is_done);
    }

    #[kramli_test_macros::test]
    fn legal_pending_doc_helpers_extract_profile_and_response_keys() {
        let profile = Profile {
            id: Some(1),
            display_name: None,
            email: None,
            photo_url: None,
            lang: None,
            is_anonymous: Some(false),
            created_at: None,
            legal: Some(crate::models::ProfileLegalStatus {
                pending: vec![
                    crate::models::ProfilePendingLegalDoc {
                        key: Some("agb".to_string()),
                    },
                    crate::models::ProfilePendingLegalDoc {
                        key: Some("privacy".to_string()),
                    },
                ],
            }),
            terms_accepted: Some(false),
        };
        assert_eq!(profile_pending_legal_docs(&profile), vec!["agb", "privacy"]);

        let value = serde_json::json!({
            "legal": {
                "pending": [
                    {"key": "agb"},
                    {"key": "privacy"}
                ]
            }
        });
        assert_eq!(
            pending_legal_docs_from_value(&value),
            vec!["agb", "privacy"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn handle_mouse_item_change_reloads_comments_and_previews() {
        let (api, requests) = api_with_responses(vec![json!([]).to_string()]).await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "First"), sample_item(2, "Second")];
        app.items_cache.insert(1, app.items.clone());
        app.comments_cache.insert(1, Vec::new());
        app.selected_item = 0;
        app.mode = ViewMode::List;
        app.focus = FocusPane::Items;

        let area = Rect::new(0, 0, 160, 40);
        let layout = ui_layout(area, shows_list_mode_tabs(&app));
        let (list_rect, _) = list_mode_layout(layout.content);
        let list_items_area = item_rows_area(list_rect);
        app.handle_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                list_items_area.x,
                list_items_area.y + 1,
            ),
            area,
        )
        .await
        .unwrap();

        assert_eq!(app.selected_item, 1);
        assert!(app
            .pending_link_previews
            .contains_key(&item_preview_owner(2)));

        let mut saw_comments = false;
        for _ in 0..80 {
            while let Ok(message) = app.rx.try_recv() {
                if let LoadMessage::Comments { item_id, .. } = message {
                    assert_eq!(item_id, 2);
                    saw_comments = true;
                }
            }
            if saw_comments {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(saw_comments);

        let requests = requests.await.unwrap();
        assert_eq!(requests, vec!["GET /api/items/2/comments HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn note_link_preview_mouse_click_activates_preview() {
        let (api, requests) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.apply_note_detail_result(
            1,
            Ok(json!({"note_content": "See https://kramli.de/privacy"})),
        );
        app.link_previews.insert(
            note_preview_owner(1),
            vec![test_link_preview(
                "https://kramli.de/privacy",
                Some(LinkPreviewActionKind::Open),
                None,
            )],
        );

        let area = Rect::new(0, 0, 80, 24);
        let layout = ui_layout(area, shows_list_mode_tabs(&app));
        let inner = layout.content.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let lines = note_mode_lines(&app);
        let section = tr("link-preview-section");
        let header_idx = lines
            .iter()
            .position(|line| {
                line.spans
                    .iter()
                    .any(|span| span.content.as_ref() == section)
            })
            .expect("preview section should render");
        let action_line = header_idx + 3;
        app.handle_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                inner.x + 2,
                inner.y + action_line as u16,
            ),
            area,
        )
        .await
        .unwrap();

        assert_eq!(app.status, Some(tr("link-preview-open")));
        assert!(requests.await.unwrap().is_empty());
    }

    #[kramli_test_macros::test]
    fn invite_confirmation_decline_and_accepting_overlay_render() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.invite_confirmation = Some(PendingInviteAcceptance {
            token: "InviteToken_1".to_string(),
            list_id: Some(7),
            list_name: Some("Shared".to_string()),
        });

        app.handle_invite_confirmation_key(KeyEvent::new(
            KeyCode::Char('n'),
            KeyModifiers::empty(),
        ));
        assert!(app.invite_confirmation.is_none());

        app.invite_confirmation = Some(PendingInviteAcceptance {
            token: "InviteToken_1".to_string(),
            list_id: Some(7),
            list_name: Some("Shared".to_string()),
        });
        app.accepting_invite = true;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        let accepting_text = terminal_text(&terminal);
        assert!(accepting_text.contains(&tr("tui-invite-accepting")));

        app.accepting_invite = false;
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        let confirm_text = terminal_text(&terminal);
        assert!(confirm_text.contains(&tr("tui-invite-confirm-title")));
        assert!(confirm_text.contains("Shared"));
    }

    #[kramli_test_macros::tokio_test]
    async fn editor_suggestion_and_mouse_save_cancel_navigate_fields() {
        let (api, requests) = api_with_responses(vec![json!({
            "id": 1,
            "list_id": 1,
            "text": "Milk",
            "is_done": false
        })
        .to_string()])
        .await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Milk");
        item.tags = Some(vec!["Bread".to_string(), "Butter".to_string()]);
        app.items = vec![item];
        app.selected_item = 0;
        app.open_editor().unwrap();

        if let Some(editor) = app.editor.as_mut() {
            editor.active_field = EditorField::Progress;
            editor.progress = tr("tui-kanban-open");
        }
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT))
            .await
            .unwrap();
        assert_ne!(app.editor.as_ref().unwrap().progress, tr("tui-kanban-open"));

        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()))
            .await
            .unwrap();
        assert_ne!(
            app.editor.as_ref().unwrap().active_field,
            EditorField::Progress
        );

        let area = Rect::new(0, 0, 100, 30);
        let layout = editor_layout(area);
        app.handle_editor_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.prev.x + 1,
                layout.prev.y,
            ),
            area,
        )
        .await
        .unwrap();
        app.handle_editor_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.next.x + 1,
                layout.next.y,
            ),
            area,
        )
        .await
        .unwrap();

        app.handle_editor_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.save.x + 1,
                layout.save.y,
            ),
            area,
        )
        .await
        .unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.editor.is_none());
        assert_eq!(app.status, Some(tr("cli-item-updated")));

        app.open_editor().unwrap();
        app.handle_editor_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.cancel.x + 1,
                layout.cancel.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.editor.is_none());

        let requests = requests.await.unwrap();
        assert_eq!(requests, vec!["PUT /api/items/1 HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn auto_handoff_and_stale_link_preview_drain() {
        crate::test_env::with_env_lock_async(|| async {
            let previous_auto_handoff = std::env::var_os(KRAMLI_AUTO_HANDOFF_ENV);
            std::env::set_var(KRAMLI_AUTO_HANDOFF_ENV, "1");

            let (api, requests) = api_with_responses(vec![json!({"ok": true}).to_string()]).await;
            let mut app = App::new(api);
            app.lists = vec![test_list()];
            app.selected_list = 0;
            app.pending_auto_handoff_list_id = Some(1);

            let owner = item_preview_owner(1);
            let stale = PreviewRequestIdentity {
                generation: 1,
                fingerprint: 11,
            };
            let current = PreviewRequestIdentity {
                generation: 2,
                fingerprint: 22,
            };
            app.preview_generation = current.generation;
            app.pending_link_previews.insert(owner.clone(), current);
            app.tx
                .send(LoadMessage::LinkPreviews {
                    owner: owner.clone(),
                    identity: stale,
                    previews: vec![test_link_preview(
                        "https://kramli.de/privacy",
                        Some(LinkPreviewActionKind::Open),
                        None,
                    )],
                })
                .unwrap();
            app.tx
                .send(LoadMessage::AutoHandoffDue {
                    list_id: 1,
                    list_name: "Groceries".to_string(),
                })
                .unwrap();

            assert!(app.drain_load_messages());
            assert!(!app.link_previews.contains_key(&owner));
            assert_eq!(app.pending_link_previews.get(&owner), Some(&current));

            for _ in 0..120 {
                let _ = app.drain_load_messages();
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }

            let requests = requests.await.expect("test server should finish");
            assert_eq!(requests, vec!["POST /api/activity/viewing HTTP/1.1"]);

            restore_env_var(KRAMLI_AUTO_HANDOFF_ENV, previous_auto_handoff);
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn double_click_list_item_opens_editor() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "One"), sample_item(2, "Two")];
        app.items_cache.insert(1, app.items.clone());
        app.selected_item = 0;
        app.mode = ViewMode::List;
        app.focus = FocusPane::Items;

        let area = Rect::new(0, 0, 160, 40);
        let layout = ui_layout(area, shows_list_mode_tabs(&app));
        let (list_rect, _) = list_mode_layout(layout.content);
        let list_items_area = item_rows_area(list_rect);
        let click = mouse(
            MouseEventKind::Down(MouseButton::Left),
            list_items_area.x,
            list_items_area.y + 1,
        );

        app.handle_mouse(click, area).await.unwrap();
        assert!(app.editor.is_none());
        assert_eq!(app.selected_item, 1);

        app.handle_mouse(click, area).await.unwrap();
        assert!(app.editor.is_some());
    }

    #[kramli_test_macros::test]
    fn kanban_card_text_renders_due_and_comments() {
        let mut item = sample_item(1, "Milk");
        item.due_date = Some("2026-08-01".to_string());
        item.due_time = Some("09:00".to_string());
        item.comment_count = Some(3);

        let card = kanban_card_text(&item);
        assert!(card.contains("Milk"));
        assert!(card.contains("2026-08-01"));
        assert!(card.contains("09:00"));
        assert!(card.contains("c3"));

        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![item];
        app.mode = ViewMode::Kanban;
        app.focus = FocusPane::Items;
        app.selected_item = 0;

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        let rendered = terminal_text(&terminal);
        assert!(rendered.contains("2026-08-01"));
        assert!(rendered.contains("c3"));
    }

    #[kramli_test_macros::tokio_test]
    async fn runtime_event_routes_legal_consent_keys() {
        let (api, requests) =
            api_with_responses(vec![json!({"legal": {"pending": []}}).to_string()]).await;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.legal_consent_pending = true;
        app.legal_pending_docs = vec!["agb".to_string(), "privacy".to_string()];

        handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::empty())),
        )
        .await
        .unwrap();
        assert!(app.should_quit);

        app.should_quit = false;
        app.legal_consent_pending = true;
        handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())),
        )
        .await
        .unwrap();
        assert!(app.legal_accepting);
        assert_eq!(app.status, Some(tr("tui-legal-consent-submitting")));

        handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::empty())),
        )
        .await
        .unwrap();
        assert!(!app.show_help);

        let message = app.rx.recv().await.expect("accept terms should load");
        assert!(matches!(message, LoadMessage::AcceptTerms { .. }));
        if let LoadMessage::AcceptTerms { result } = message {
            app.apply_accept_terms_result(result);
        }
        assert!(!app.legal_consent_pending);
        assert!(!app.legal_accepting);

        app.legal_consent_pending = true;
        handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty())),
        )
        .await
        .unwrap();
        assert!(app.should_quit);

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["POST /api/accept-terms HTTP/1.1"]);
    }

    #[kramli_test_macros::test]
    #[should_panic(expected = "accept terms message expected")]
    fn accept_terms_load_message_guard_rejects_unexpected_variants() {
        let message = LoadMessage::Lists {
            generation: 0,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::AcceptTerms { .. } => {}
            _ => panic!("accept terms message expected"),
        }
    }

    #[kramli_test_macros::test]
    fn accept_terms_load_message_guard_accepts_expected_variant() {
        let message = LoadMessage::AcceptTerms {
            result: Ok(json!({"legal": {"pending": []}})),
        };
        match message {
            LoadMessage::AcceptTerms { .. } => {}
            _ => panic!("accept terms message expected"),
        }
    }

    #[kramli_test_macros::test]
    fn list_display_and_sort_helpers_cover_empty_and_id_only_branches() {
        let folder_only = test_shopping_list(1, "   ", None, Some(83), None, false);
        assert_eq!(
            list_display_name_for_tui(&folder_only),
            tr("common-unknown")
        );
        assert_eq!(
            list_folder_sort_key(&folder_only),
            (0, format!("#{id:020}", id = 83))
        );

        let folder_named = test_shopping_list(2, "   ", None, Some(83), Some("Home"), false);
        assert_eq!(list_display_name_for_tui(&folder_named), "Home");

        let unnamed = test_shopping_list(3, "   ", None, None, None, false);
        assert_eq!(list_display_name_for_tui(&unnamed), tr("common-unknown"));
        assert_eq!(list_folder_sort_key(&unnamed), (1, String::default()));

        assert_eq!(empty_icon_slot(), "  ");
    }

    #[kramli_test_macros::test]
    fn font_icons_use_official_codepoints_and_text_labels_stay_readable() {
        crate::test_env::with_env_vars(&[(KRAMLI_ICON_STYLE_ENV, "label")], || {
            assert_eq!(tui_icon_style(), TuiIconStyle::Label);
            assert_eq!(normalize_list_icon(Some("bi bi-cart-fill")), "[cart-fill]");
            assert_eq!(normalize_list_icon(None), "[tag]");
            assert_eq!(normalize_list_icon(Some("not an icon?")), "[tag]");
            assert_eq!(
                bootstrap_icon_for_tui(&format!("bi-{ARCHIVED_LIST_ICON}"), TuiIconStyle::Label),
                "[archive]"
            );
        });
        crate::test_env::with_env_vars(&[(KRAMLI_ICON_STYLE_ENV, "font")], || {
            assert_eq!(tui_icon_style(), TuiIconStyle::Font);
            assert_eq!(compact_icon_symbol("cart-fill"), Some('\u{f23d}'));
            assert_eq!(compact_icon_symbol("anthropic"), Some('\u{f912}'));
            assert_eq!(compact_icon_symbol("not-an-icon"), None);
        });
    }

    #[kramli_test_macros::test]
    fn normalize_list_icon_raw_style_preserves_custom_and_fallback_values() {
        crate::test_env::with_env_lock(|| {
            std::env::set_var(KRAMLI_ICON_STYLE_ENV, "raw");
            assert_eq!(normalize_list_icon(Some("  custom  ")), "custom");
            assert_eq!(normalize_list_icon(None), "bi-tag");
            assert_eq!(normalize_list_icon(Some("   ")), "bi-tag");
            std::env::remove_var(KRAMLI_ICON_STYLE_ENV);
        });
    }

    #[kramli_test_macros::test]
    fn terminal_cleanup_guard_drop_runs_without_panic_when_not_dismissed() {
        drop(TerminalCleanupGuard::new());
    }

    #[kramli_test_macros::tokio_test]
    async fn footer_refresh_filter_image_attach_and_comment_actions_are_covered() {
        let (api, requests) =
            api_with_responses(vec![json!([{"id": 1, "name": "Groceries"}]).to_string()]).await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        app.items[0].image_url = Some("https://example.test/milk.png".to_string());
        app.selected_item = 0;

        app.trigger_footer_action(FooterAction::Refresh)
            .await
            .unwrap();
        app.trigger_footer_action(FooterAction::Filter)
            .await
            .unwrap();
        assert!(app.editor.is_some());
        app.editor = None;

        app.trigger_footer_action(FooterAction::OpenImage)
            .await
            .unwrap();
        app.trigger_footer_action(FooterAction::Attach)
            .await
            .unwrap();
        assert!(app.editor.is_some());
        app.editor = None;

        app.trigger_footer_action(FooterAction::Comment)
            .await
            .unwrap();
        assert!(app.editor.is_some());

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/lists HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn reload_item_link_previews_collects_notes_tldr_attachments_and_comments() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Main");
        item.notes = Some("See https://kramli.de/privacy".to_string());
        item.tldr = Some("Summary".to_string());
        item.attachments = Some(vec![Attachment {
            id: 1,
            filename: Some("photo.png".to_string()),
            original_filename: None,
            mime_type: Some("image/png".to_string()),
            file_size: None,
            url: Some("/uploads/1".to_string()),
            position: None,
            sensitive: None,
            context: Some("Receipt".to_string()),
            alt_text: Some("Milk photo".to_string()),
        }]);
        app.items = vec![item];
        app.selected_item = 0;
        app.comments_cache.insert(
            1,
            vec![ItemComment {
                id: 2,
                text: Some("Comment https://kramli.de/lists/42".to_string()),
                user_id: None,
                user_name: None,
                user_email: None,
                created_at: None,
            }],
        );

        app.load_link_previews_for_selected_item();
        let message = app.rx.recv().await.expect("preview load should enqueue");
        match message {
            LoadMessage::LinkPreviews { owner, .. } => {
                assert_eq!(owner, item_preview_owner(1));
            }
            _ => panic!("unexpected load message"),
        }
    }

    #[kramli_test_macros::test]
    fn select_link_preview_cycles_backward_and_skips_when_empty() {
        let mut app = test_app();
        app.link_previews.insert(
            item_preview_owner(1),
            vec![
                test_link_preview(
                    "https://kramli.de/privacy",
                    Some(LinkPreviewActionKind::Open),
                    None,
                ),
                test_link_preview(
                    "https://kramli.de/lists/42",
                    Some(LinkPreviewActionKind::Open),
                    Some(42),
                ),
            ],
        );
        app.items = vec![sample_item(1, "One")];
        app.selected_item = 0;
        app.selected_link_preview = 0;

        app.select_link_preview(-1);
        assert_eq!(app.selected_link_preview, 1);

        app.link_previews.clear();
        app.select_link_preview(1);
        assert_eq!(app.selected_link_preview, 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn runtime_event_routes_beta_consent_and_editor_branches() {
        let (api, _requests) = api_with_responses(Vec::new()).await;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut app = App::new(api);
        app.beta_consent_pending = true;

        handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::empty())),
        )
        .await
        .unwrap();
        assert!(app.should_quit);

        app.should_quit = false;
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        app.selected_item = 0;
        app.open_editor().unwrap();

        handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty())),
        )
        .await
        .unwrap();
        assert!(app.editor.is_none());

        handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0)),
        )
        .await
        .unwrap();

        handle_runtime_event(&mut terminal, &mut app, Event::Resize(100, 40))
            .await
            .unwrap();
    }

    #[kramli_test_macros::tokio_test]
    async fn run_tui_session_internal_covers_restore_failure_path() {
        let outcome = run_tui_session_internal(
            &mut Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap(),
            ApiClient::for_tests("https://kramli.test"),
            |_| Err("restore failed".to_string()),
            |app| {
                app.beta_consent_pending = false;
                app.request_quit();
            },
        )
        .await;
        assert!(!outcome.restore_succeeded);
    }

    #[kramli_test_macros::test]
    fn compare_lists_for_tui_orders_by_folder_id_when_names_missing() {
        let a = test_shopping_list(1, "B", None, Some(5), None, false);
        let b = test_shopping_list(2, "A", None, Some(4), None, false);
        assert_eq!(compare_lists_for_tui(&a, &b), Ordering::Greater);
    }

    #[kramli_test_macros::test]
    fn init_terminal_function_is_reachable_on_real_stdout() {
        let _ = init_terminal().map(|mut terminal| restore_terminal(&mut terminal));

        let backend = CrosstermBackend::new(io::stdout());
        if let Ok(mut terminal) = Terminal::new(backend) {
            let _ = restore_terminal(&mut terminal);
        }
    }

    #[kramli_test_macros::test]
    fn build_image_picker_auto_probe_applies_iterm_env_override() {
        crate::test_env::with_env_lock(|| {
            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "auto");
            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
            std::env::set_var(TERM_ENV, "xterm-256color");
            std::env::set_var(TERM_PROGRAM_ENV, "WezTerm");
            std::env::set_var(LC_TERMINAL_ENV, "iTerm2");
            std::env::set_var(ITERM_SESSION_ID_ENV, "seed-session");
            let previous_protocol = std::env::var_os(KRAMLI_TUI_IMAGE_PROTOCOL_ENV);
            let previous_term = std::env::var_os(TERM_ENV);
            let previous_program = std::env::var_os(TERM_PROGRAM_ENV);
            let previous_lc_terminal = std::env::var_os(LC_TERMINAL_ENV);
            let previous_iterm = std::env::var_os(ITERM_SESSION_ID_ENV);
            let previous_images = std::env::var_os(KRAMLI_TUI_IMAGES_ENV);

            std::env::remove_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV);
            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
            std::env::set_var(TERM_ENV, "xterm-256color");
            std::env::set_var(TERM_PROGRAM_ENV, "WezTerm");
            std::env::set_var(LC_TERMINAL_ENV, "iTerm2");
            std::env::set_var(ITERM_SESSION_ID_ENV, "abc");

            let (picker, enabled) = build_image_picker(ImageProtocolPreference::Auto);
            assert!(enabled);
            assert_eq!(picker.protocol_type(), ProtocolType::Iterm2);

            restore_env_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, previous_protocol);
            restore_env_var(TERM_ENV, previous_term);
            restore_env_var(TERM_PROGRAM_ENV, previous_program);
            restore_env_var(LC_TERMINAL_ENV, previous_lc_terminal);
            restore_env_var(ITERM_SESSION_ID_ENV, previous_iterm);
            restore_env_var(KRAMLI_TUI_IMAGES_ENV, previous_images);
        });
    }

    #[kramli_test_macros::tokio_test]
    async fn save_editor_attachment_upload_error_keeps_editor_open() {
        let (api, _) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Item")];
        app.editor = Some(EditorState {
            mode: EditorMode::Attachment,
            item_id: Some(1),
            text: "/does/not/exist.png".to_string(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Create, Some(1))
        });
        app.save_editor().await.unwrap();
        assert!(app.editor.is_some());
        assert!(app.status.as_ref().is_some_and(|status| !status.is_empty()));
    }

    #[kramli_test_macros::tokio_test]
    async fn handle_mouse_help_dismisses_overlay_without_changing_selection() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.show_help = true;
        app.selected_item = 0;
        let area = Rect::new(0, 0, 80, 24);
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, 10), area)
            .await
            .unwrap();
        assert!(!app.show_help);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_event_loop_redraws_after_load_messages_without_input() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.should_quit = true;
        app.tx
            .send(LoadMessage::Lists {
                generation: 0,
                result: Ok(Vec::new()),
            })
            .expect("load message should enqueue");
        run_event_loop(&mut terminal, &mut app)
            .await
            .expect("event loop should exit after redraw");
    }

    #[kramli_test_macros::test]
    fn init_terminal_factory_uses_real_stdout_when_available() {
        if !std::io::IsTerminal::is_terminal(&io::stdout()) {
            return;
        }
        init_terminal_factory_tty_case();
    }

    #[kramli_test_macros::test]
    fn init_terminal_factory_runs_under_pseudo_terminal() {
        run_tui_test_in_pseudo_terminal("init_terminal_factory_tty_case");
    }

    #[kramli_test_macros::test]
    fn init_terminal_factory_guard_runs_under_pseudo_terminal() {
        run_tui_test_in_pseudo_terminal("init_terminal_factory_guard_tty_case");
    }

    #[kramli_test_macros::test]
    #[ignore = "runs in a pseudo-terminal subprocess"]
    fn init_terminal_factory_guard_tty_case() {
        init_terminal_factory_uses_real_stdout_when_available();
    }

    #[kramli_test_macros::tokio_test]
    #[ignore = "runs in a pseudo-terminal subprocess"]
    async fn init_terminal_factory_tty_case() {
        run_tui_with_terminal_factory(
            ApiClient::for_tests("https://kramli.test"),
            init_terminal,
            restore_terminal,
            |app| {
                app.beta_consent_pending = false;
                app.request_quit();
            },
        )
        .await
        .expect("injected init_terminal factory should succeed on a real stdout tty");
    }

    #[kramli_test_macros::test]
    fn footer_attach_shortcut_and_shift_modifier_labels_are_exposed() {
        assert_eq!(FooterAction::Attach.chip_shortcut(), "P");
        assert_eq!(key_binding_modifier_label(KeyModifiers::SHIFT), "S+");
        let combined = key_binding_modifier_label(
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT,
        );
        if cfg!(target_os = "macos") {
            assert!(combined.contains('⌃') || combined.contains("Ctrl+"));
            assert!(combined.contains('⌥') || combined.contains("Opt+"));
        } else {
            assert!(combined.contains("Ctrl+") || combined.contains("Strg+"));
            assert!(combined.contains("Alt+"));
        }
        assert!(combined.contains("S+"));
    }

    #[kramli_test_macros::tokio_test]
    async fn accept_beta_consent_shows_legal_pending_and_starts_initial_load() {
        let mut app = test_app();
        app.beta_consent_pending = true;
        app.legal_consent_pending = true;
        app.legal_pending_docs = vec!["agb".to_string(), "privacy".to_string()];
        app.initial_load_started = false;

        app.accept_beta_consent();

        assert!(!app.beta_consent_pending);
        assert!(app
            .status
            .as_deref()
            .is_some_and(|status| status.contains("agb")));
        assert!(app.initial_load_started);
    }

    #[kramli_test_macros::test]
    fn legal_consent_mouse_decline_is_ignored_while_submitting() {
        let mut app = test_app();
        app.legal_consent_pending = true;
        app.legal_accepting = true;
        app.should_quit = false;
        let area = Rect::new(0, 0, 80, 24);
        let layout = beta_consent_layout(area);
        app.handle_legal_consent_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.decline.x + 1,
                layout.decline.y + 1,
            ),
            area,
        );
        assert!(!app.should_quit);
    }

    #[kramli_test_macros::tokio_test]
    async fn drain_load_messages_applies_note_detail_and_stale_link_previews() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.selected_list = 0;
        app.preview_generation = 1;
        let owner = note_preview_owner(1);
        let stale_identity = PreviewRequestIdentity {
            generation: 0,
            fingerprint: 1,
        };
        app.pending_link_previews
            .insert(owner.clone(), stale_identity);

        app.tx
            .send(LoadMessage::NoteDetail {
                list_id: 1,
                result: Ok(json!({"note_content": "Loaded note"})),
            })
            .expect("note detail message should enqueue");
        app.tx
            .send(LoadMessage::LinkPreviews {
                owner: owner.clone(),
                identity: stale_identity,
                previews: vec![test_link_preview(
                    "https://kramli.de/privacy",
                    Some(LinkPreviewActionKind::Open),
                    None,
                )],
            })
            .expect("stale preview message should enqueue");

        assert!(app.drain_load_messages());
        assert_eq!(
            app.note_detail_cache.get(&1).and_then(note_content),
            Some("Loaded note")
        );
        assert!(!app.link_previews.contains_key(&owner));
    }

    #[kramli_test_macros::test]
    fn calendar_defaults_and_navigation_sync_selected_items() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 8,
            day: 3,
        });
        assert_eq!(
            app.default_calendar_date(),
            SimpleDate {
                year: 2026,
                month: 8,
                day: 3,
            }
        );

        app.calendar_selected_date = None;
        app.items = vec![sample_item(1, "Due soon")];
        app.items[0].due_date = Some("2026-09-12".to_string());
        app.selected_item = 0;
        app.move_calendar_date_selection(1);
        assert_eq!(app.calendar_selected_date.map(|date| date.day), Some(13));
        assert_eq!(app.selected_item, 0);

        app.calendar_selected_date = None;
        app.calendar_visible_month = None;
        app.move_calendar_month_selection(1);
        assert!(app.calendar_visible_month.is_some());
    }

    #[kramli_test_macros::tokio_test]
    async fn save_editor_create_note_and_blocked_paths_cover_remaining_modes() {
        let (api, create_requests) = api_with_responses(vec![serde_json::json!({
            "id": 42,
            "list_id": 1,
            "text": "New task",
            "is_done": false,
            "progress": "Open"
        })
        .to_string()])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Existing")];
        app.selected_list = 0;
        app.open_add_editor().unwrap();
        app.editor.as_mut().unwrap().text = "New task".to_string();
        app.editor.as_mut().unwrap().due_date = "2026-08-01".to_string();
        app.editor.as_mut().unwrap().progress = tr("tui-kanban-open");
        app.save_editor().await.unwrap();
        assert!(app.editor.is_none());
        assert_eq!(app.items.last().map(|item| item.id), Some(42));

        app.editor = Some(EditorState {
            mode: EditorMode::Note,
            item_id: Some(1),
            text: "Draft".to_string(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Note, Some(1))
        });
        app.note_detail_cache.clear();
        app.save_editor().await.unwrap();
        assert_eq!(app.status, Some(tr("tui-note-loading")));

        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note.clone()];
        app.editor = Some(EditorState {
            mode: EditorMode::Create,
            item_id: None,
            text: "Blocked".to_string(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Note, Some(1))
        });
        app.save_editor().await.unwrap();
        assert!(app.editor.is_none());

        let requests = create_requests.await.expect("create save should request");
        assert_eq!(requests, vec!["POST /api/lists/1/items HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn show_members_summary_truncates_long_member_lists() {
        let (api, requests) = api_with_responses(vec![serde_json::json!([
            {"display_name": "Ada"},
            {"display_name": "Ben"},
            {"display_name": "Cy"},
            {"display_name": "Dee"},
            {"email": "eve@example.test"}
        ])
        .to_string()])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.show_members_summary().await.unwrap();
        assert!(app
            .status
            .as_deref()
            .is_some_and(|status| status.contains("+2")));
        let requests = requests.await.expect("members request should finish");
        assert_eq!(requests, vec!["GET /api/lists/1/members HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn handle_key_alt_scroll_and_link_preview_activation_cover_branches() {
        let (api, requests) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Preview host")];
        app.link_previews.insert(
            item_preview_owner(1),
            vec![test_link_preview(
                "https://kramli.de/privacy",
                Some(LinkPreviewActionKind::Open),
                None,
            )],
        );
        app.detail_scroll = 4;

        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT))
            .await
            .unwrap();
        assert_eq!(app.detail_scroll, 3);
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT))
            .await
            .unwrap();
        assert_eq!(app.detail_scroll, 4);

        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.status, Some(tr("link-preview-open")));

        app.link_previews.clear();
        app.activate_link_preview().await.unwrap();
        assert_eq!(app.status, Some(tr("link-preview-unresolved")));

        assert!(requests.await.unwrap().is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn open_list_from_preview_selects_known_list_or_queues_reload() {
        let mut app = test_app();
        app.lists = vec![
            test_list(),
            test_shopping_list(9, "Other", None, None, None, false),
        ];
        app.selected_list = 1;

        app.open_list_from_preview(1, Some(3));
        assert_eq!(app.selected_list, 0);
        assert_eq!(app.pending_open_item_id, Some(3));

        app.open_list_from_preview(99, None);
        assert_eq!(app.pending_open_list_id, Some(99));
    }

    #[kramli_test_macros::tokio_test]
    async fn push_editor_char_rejects_invalid_due_date_and_progress_prefixes() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk")];
        app.open_editor().unwrap();
        app.editor.as_mut().unwrap().active_field = EditorField::DueDate;
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.as_ref().unwrap().due_date.is_empty());
        assert_eq!(
            app.editor_status.as_deref(),
            Some(tr("tui-input-invalid").as_str())
        );

        app.editor.as_mut().unwrap().active_field = EditorField::Progress;
        app.editor.as_mut().unwrap().progress.clear();
        app.handle_grouped_editor_key(KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert!(app.editor.as_ref().unwrap().progress.is_empty());
        assert_eq!(
            app.editor_status.as_deref(),
            Some(tr("tui-input-invalid").as_str())
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn handle_mouse_routes_scroll_tabs_footer_and_clears_drag_outside_content() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.lists[0].states = Some(vec![
            ApiListState {
                name: Some("Inbox".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Done".to_string()),
                color: None,
                is_done: Some(true),
            },
        ]);
        app.items = vec![sample_item(1, "Drag me")];
        app.items[0].progress = Some("Inbox".to_string());
        app.mode = ViewMode::Kanban;
        app.focus = FocusPane::Items;
        app.kanban_drag_item = Some(0);
        let area = Rect::new(0, 0, 120, 40);

        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, 0), area)
            .await
            .unwrap();
        assert!(app.kanban_drag_item.is_none());

        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 10), area)
            .await
            .unwrap();

        app.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 10,
                row: 10,
                modifiers: KeyModifiers::SHIFT,
            },
            area,
        )
        .await
        .unwrap();

        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Right), 10, 10),
            area,
        )
        .await
        .unwrap();
    }

    #[kramli_test_macros::test]
    fn note_mode_lines_without_cache_shows_loading_placeholder() {
        let mut app = test_app();
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.note_detail_cache.clear();
        let lines = note_mode_lines(&app);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].spans[0].content.as_ref(), tr("tui-note-loading"));
    }

    #[kramli_test_macros::test]
    fn calendar_pointer_date_treats_column_separators_as_misses() {
        let month = SimpleDate {
            year: 2026,
            month: 7,
            day: 1,
        };
        let content = Rect::new(0, 0, 80, 20);
        let inner = content.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let (month_area, _) = calendar_panel_layout(inner);
        let month_inner = month_area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let widths = calendar_cell_widths(month_inner.width.saturating_sub(6));
        let monday_row = month_inner.y.saturating_add(1);
        let mut x = month_inner.x;
        for (idx, width) in widths.iter().enumerate() {
            if *width > 0 {
                x = x.saturating_add(*width);
                if idx + 1 < widths.len() && x < month_inner.x + month_inner.width {
                    assert_eq!(calendar_pointer_date(content, x, monday_row, month), None);
                    x = x.saturating_add(1);
                }
            }
        }
    }

    #[kramli_test_macros::test]
    fn list_panel_renders_text_icons_when_inline_images_are_disabled() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.set_inline_images_enabled(false);
        app.lists = vec![test_shopping_list(
            1,
            "Groceries",
            Some("bi-cart-fill"),
            None,
            None,
            true,
        )];
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        assert!(terminal_text(&terminal).contains("Groceries"));
    }

    #[kramli_test_macros::test]
    fn draw_kanban_mode_returns_when_progress_columns_are_empty() {
        let mut app = test_app();
        app.lists.clear();
        app.items = vec![sample_item(1, "Uncategorized")];
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 16)).unwrap();
        terminal
            .draw(|frame| draw_kanban_mode(frame, &app, frame.area()))
            .unwrap();
    }

    #[kramli_test_macros::test]
    fn editor_field_renders_inactive_field_styles() {
        let editor = EditorState {
            mode: EditorMode::Edit,
            item_id: Some(1),
            text: String::default(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field: EditorField::Text,
            ..EditorState::blank(EditorMode::Edit, Some(1))
        };
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|frame| {
                render_editor_field(frame, Rect::new(0, 0, 20, 5), EditorField::Notes, &editor)
            })
            .unwrap();
    }

    #[kramli_test_macros::test]
    fn build_image_picker_auto_probe_applies_sixel_env_override_on_foot() {
        crate::test_env::with_env_lock(|| {
            let _terminal_env = TerminalEnvGuard::clear();
            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
            std::env::set_var(TERM_ENV, "foot");
            std::env::remove_var(TERM_PROGRAM_ENV);
            std::env::remove_var(KITTY_WINDOW_ID_ENV);
            let (picker, enabled) = build_image_picker(ImageProtocolPreference::Auto);
            assert!(enabled);
            assert_eq!(picker.protocol_type(), ProtocolType::Sixel);
        });
    }

    #[kramli_test_macros::test]
    fn stepped_kanban_wrapped_selection_returns_none_for_missing_columns() {
        assert_eq!(stepped_kanban_selection_wrapped(&[], 0, 1), None);
        assert_eq!(
            stepped_kanban_selection_wrapped(&[Vec::new(), Vec::new()], 0, 1),
            None
        );
    }

    #[kramli_test_macros::test]
    fn move_kanban_selection_stops_at_last_item_in_column() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "First"), sample_item(2, "Second")];
        app.selected_item = 1;
        assert!(!app.move_kanban_selection(1));
    }

    #[kramli_test_macros::tokio_test]
    async fn move_selected_item_calendar_hours_skips_unchanged_due_dates() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut app = test_app();
            app.lists = vec![test_list()];
            app.mode = ViewMode::Calendar;
            app.items = vec![sample_item(1, "Scheduled")];
            app.items[0].due_date = Some("2026-07-21T12:00".to_string());
            app.selected_item = 0;
            app.calendar_selected_date = Some(SimpleDate {
                year: 2026,
                month: 7,
                day: 21,
            });
            assert!(!app
                .move_selected_item_calendar_hours(0)
                .await
                .expect("zero-hour move should noop"));
            let unchanged = app.items[0].due_date.clone().unwrap();
            for delta in 1..=23 {
                if due_date_with_hour_delta(
                    Some(unchanged.as_str()),
                    SimpleDate {
                        year: 2026,
                        month: 7,
                        day: 21,
                    },
                    delta,
                ) == unchanged
                {
                    assert!(!app
                        .move_selected_item_calendar_hours(delta)
                        .await
                        .expect("unchanged due date should noop"));
                    break;
                }
            }
        })
        .await
        .expect("test timed out after 20s");
    }

    #[kramli_test_macros::test]
    fn kanban_window_realigns_selected_row_when_it_falls_outside_window() {
        let bucket: Vec<usize> = (0..30).collect();
        let (start, _count, _top, _bottom) = kanban_window(&bucket, 0, 4);
        assert_eq!(start, 0);
        let (start_high, count_high, _top_high, _bottom_high) = kanban_window(&bucket, 29, 4);
        assert!(start_high + count_high >= 30);
        let (adjust_start, _adjust_count, _adjust_top, _adjust_bottom) =
            kanban_window(&bucket, 25, 3);
        assert!(adjust_start <= 25 && 25 < adjust_start + 3);
    }

    #[kramli_test_macros::test]
    fn extract_bootstrap_class_icon_skips_invalid_candidates_before_matching() {
        assert_eq!(
            extract_bootstrap_class_icon(r#"<i class="bi bi-Bad_Name bi-cart-fill"></i>"#),
            Some("cart-fill".to_string())
        );
    }

    #[kramli_test_macros::test]
    fn html_attr_value_reads_unquoted_attribute_values() {
        assert_eq!(
            html_attr_value(r#"<img src=/uploads/photo.jpg alt=pic>"#, "src"),
            Some("/uploads/photo.jpg".to_string())
        );
    }

    #[kramli_test_macros::test]
    #[should_panic(expected = "acceptance message expected")]
    fn accept_invite_load_message_guard_rejects_unexpected_variants() {
        let message = LoadMessage::Lists {
            generation: 0,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::AcceptInvite { .. } => {}
            _ => panic!("acceptance message expected"),
        }
    }

    #[kramli_test_macros::test]
    #[should_panic(expected = "preview message expected")]
    fn comments_preview_load_message_guard_rejects_unexpected_variants() {
        let message = LoadMessage::Lists {
            generation: 0,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::LinkPreviews { .. } => {}
            _ => panic!("preview message expected"),
        }
    }

    #[kramli_test_macros::test]
    #[should_panic(expected = "note detail message expected")]
    fn note_detail_load_message_guard_rejects_unexpected_variants() {
        let message = LoadMessage::Lists {
            generation: 0,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::NoteDetail { .. } => {}
            _ => panic!("note detail message expected"),
        }
    }

    #[kramli_test_macros::test]
    #[should_panic(expected = "acceptance message expected")]
    fn failed_invite_message_guard_rejects_unexpected_variants() {
        let message = LoadMessage::Lists {
            generation: 0,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::AcceptInvite { .. } => {}
            _ => panic!("acceptance message expected"),
        }
    }

    #[kramli_test_macros::test]
    #[should_panic(expected = "accept terms message expected")]
    fn legal_consent_message_guard_rejects_unexpected_variants() {
        let message = LoadMessage::Lists {
            generation: 0,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::AcceptTerms { .. } => {}
            _ => panic!("accept terms message expected"),
        }
    }

    #[kramli_test_macros::test]
    #[should_panic(expected = "unexpected reload message")]
    fn reload_lists_message_guard_rejects_unexpected_variants() {
        let message = LoadMessage::Items {
            generation: 0,
            list_id: 1,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::Lists { .. } => {}
            _ => panic!("unexpected reload message"),
        }
    }

    #[kramli_test_macros::test]
    #[should_panic(expected = "unexpected items message")]
    fn reload_items_message_guard_rejects_unexpected_variants() {
        let message = LoadMessage::Lists {
            generation: 0,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::Items { .. } => {}
            _ => panic!("unexpected items message"),
        }
    }

    struct FailOnDrawBackend {
        inner: ratatui::backend::TestBackend,
        draws: DrawCounter<usize>,
        fail_on: usize,
    }

    impl ratatui::backend::Backend for FailOnDrawBackend {
        type Error = io::Error;

        fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
        where
            I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
        {
            let next = self.draws.get() + 1;
            self.draws.set(next);
            if next == self.fail_on {
                return Err(io::Error::other("draw failed"));
            }
            self.inner.draw(content).map_err(|never| match never {})
        }

        fn hide_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.hide_cursor().map_err(|never| match never {})
        }

        fn show_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.show_cursor().map_err(|never| match never {})
        }

        fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
            self.inner
                .get_cursor_position()
                .map_err(|never| match never {})
        }

        fn set_cursor_position<P: Into<Position>>(
            &mut self,
            position: P,
        ) -> Result<(), Self::Error> {
            self.inner
                .set_cursor_position(position)
                .map_err(|never| match never {})
        }

        fn clear(&mut self) -> Result<(), Self::Error> {
            self.inner.clear().map_err(|never| match never {})
        }

        fn clear_region(
            &mut self,
            clear_type: ratatui::backend::ClearType,
        ) -> Result<(), Self::Error> {
            self.inner
                .clear_region(clear_type)
                .map_err(|never| match never {})
        }

        fn size(&self) -> Result<Size, Self::Error> {
            self.inner.size().map_err(|never| match never {})
        }

        fn window_size(&mut self) -> Result<ratatui::backend::WindowSize, Self::Error> {
            self.inner.window_size().map_err(|never| match never {})
        }

        fn flush(&mut self) -> Result<(), Self::Error> {
            self.inner.flush().map_err(|never| match never {})
        }
    }

    fn fail_on_draw_terminal(fail_on: usize) -> Terminal<FailOnDrawBackend> {
        Terminal::new(FailOnDrawBackend {
            inner: ratatui::backend::TestBackend::new(80, 24),
            draws: DrawCounter::new(0),
            fail_on,
        })
        .expect("fail-on-draw terminal should construct")
    }

    #[kramli_test_macros::test]
    fn fail_on_draw_backend_forwards_cursor_layout_and_size_queries() {
        let mut terminal = fail_on_draw_terminal(usize::MAX);
        let backend = terminal.backend_mut();
        backend.hide_cursor().expect("hide_cursor should succeed");
        backend.show_cursor().expect("show_cursor should succeed");
        backend
            .get_cursor_position()
            .expect("get_cursor_position should succeed");
        backend
            .set_cursor_position((0_u16, 0_u16))
            .expect("set_cursor_position should succeed");
        backend.clear().expect("clear should succeed");
        backend
            .clear_region(ratatui::backend::ClearType::All)
            .expect("clear_region should succeed");
        backend.size().expect("size should succeed");
        backend.window_size().expect("window_size should succeed");
        backend.flush().expect("flush should succeed");
        terminal.draw(|_| {}).expect("draw should succeed");
    }

    fn run_tui_test_in_pseudo_terminal(test_name: &str) {
        crate::test_env::run_test_in_pseudo_terminal(&format!("tui::existing_tests::{test_name}"));
    }

    fn seed_terminal_env_for_restoration_coverage() {
        std::env::set_var(TERM_ENV, "seed-term");
        std::env::set_var(TERM_PROGRAM_ENV, "seed-program");
        std::env::set_var(LC_TERMINAL_ENV, "seed-lc-terminal");
        std::env::set_var(KITTY_WINDOW_ID_ENV, "seed-kitty");
        std::env::set_var(ITERM_SESSION_ID_ENV, "seed-iterm");
        std::env::set_var(WT_SESSION_ENV, "seed-wt");
        std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "seed-images");
        std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "seed-protocol");
    }

    #[kramli_test_macros::test]
    fn image_env_restoration_tests_cover_seeded_previous_values() {
        crate::test_env::with_env_lock(|| {
            seed_terminal_env_for_restoration_coverage();
            let previous_term = std::env::var_os(TERM_ENV);
            let previous_program = std::env::var_os(TERM_PROGRAM_ENV);
            let previous_lc_terminal = std::env::var_os(LC_TERMINAL_ENV);
            let previous_kitty = std::env::var_os(KITTY_WINDOW_ID_ENV);
            let previous_iterm = std::env::var_os(ITERM_SESSION_ID_ENV);
            let previous_wt = std::env::var_os(WT_SESSION_ENV);

            std::env::set_var(TERM_ENV, "xterm-kitty");
            std::env::set_var(KITTY_WINDOW_ID_ENV, "1");
            assert_eq!(autodetect_protocol_fallback(), Some(ProtocolType::Kitty));

            restore_env_var(TERM_ENV, previous_term);
            restore_env_var(TERM_PROGRAM_ENV, previous_program);
            restore_env_var(LC_TERMINAL_ENV, previous_lc_terminal);
            restore_env_var(KITTY_WINDOW_ID_ENV, previous_kitty);
            restore_env_var(ITERM_SESSION_ID_ENV, previous_iterm);
            restore_env_var(WT_SESSION_ENV, previous_wt);
        });
    }

    #[kramli_test_macros::test]
    fn build_image_picker_restores_seeded_env_after_auto_probe() {
        crate::test_env::with_env_lock(|| {
            seed_terminal_env_for_restoration_coverage();
            let previous_images = std::env::var_os(KRAMLI_TUI_IMAGES_ENV);
            let previous_term = std::env::var_os(TERM_ENV);
            let previous_program = std::env::var_os(TERM_PROGRAM_ENV);
            let previous_lc_terminal = std::env::var_os(LC_TERMINAL_ENV);
            let previous_iterm = std::env::var_os(ITERM_SESSION_ID_ENV);

            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
            std::env::set_var(TERM_ENV, "xterm-256color");
            std::env::set_var(TERM_PROGRAM_ENV, "iTerm.app");
            std::env::set_var(LC_TERMINAL_ENV, "iTerm2");
            std::env::set_var(ITERM_SESSION_ID_ENV, "session");
            let (_picker, enabled) = build_image_picker(ImageProtocolPreference::Auto);
            assert!(enabled);

            restore_env_var(KRAMLI_TUI_IMAGES_ENV, previous_images);
            restore_env_var(TERM_ENV, previous_term);
            restore_env_var(TERM_PROGRAM_ENV, previous_program);
            restore_env_var(LC_TERMINAL_ENV, previous_lc_terminal);
            restore_env_var(ITERM_SESSION_ID_ENV, previous_iterm);
        });
    }

    #[kramli_test_macros::test]
    fn image_protocol_preference_restores_seeded_env_overrides() {
        crate::test_env::with_env_lock(|| {
            seed_terminal_env_for_restoration_coverage();
            let previous_images = std::env::var_os(KRAMLI_TUI_IMAGES_ENV);
            let previous_protocol = std::env::var_os(KRAMLI_TUI_IMAGE_PROTOCOL_ENV);
            std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "sixel");
            assert!(matches!(
                image_protocol_preference(),
                ImageProtocolPreference::Forced(ProtocolType::Sixel)
            ));
            restore_env_var(KRAMLI_TUI_IMAGES_ENV, previous_images);
            restore_env_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, previous_protocol);
        });
    }

    #[kramli_test_macros::tokio_test]
    async fn lists_panel_cached_icon_rendering_restores_seeded_image_env() {
        tokio::time::timeout(Duration::from_secs(20), async {
            crate::test_env::with_env_lock_async(|| async {
                seed_terminal_env_for_restoration_coverage();
                let _terminal_env = TerminalEnvGuard::clear();
                let previous_images = std::env::var_os(KRAMLI_TUI_IMAGES_ENV);
                let previous_protocol = std::env::var_os(KRAMLI_TUI_IMAGE_PROTOCOL_ENV);
                std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
                std::env::set_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, "kitty");
                let mut app = App::new(ApiClient::for_tests("https://kramli.test"));
                app.set_inline_images_enabled(true);
                app.picker.set_protocol_type(ProtocolType::Kitty);
                app.apply_list_icon_result(
                    "folder2".to_string(),
                    Ok(DynamicImage::new_rgba8(2, 2)),
                );
                app.lists = vec![test_shopping_list(
                    1,
                    "Groceries",
                    None,
                    Some(9),
                    Some("Home"),
                    true,
                )];
                let mut terminal =
                    Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
                terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
                restore_env_var(KRAMLI_TUI_IMAGES_ENV, previous_images);
                restore_env_var(KRAMLI_TUI_IMAGE_PROTOCOL_ENV, previous_protocol);
            })
            .await;
        })
        .await
        .expect("test timed out after 20s");
    }

    fn injected_terminal_io_error(message: &str) -> io::Error {
        io::Error::other(message)
    }

    #[kramli_test_macros::test]
    fn init_terminal_hooks_return_error_when_raw_mode_setup_fails() {
        let result = init_terminal_with_hooks(
            || Err(injected_terminal_io_error("enable raw failed")),
            || Ok(()),
            |_| Ok(()),
            |_| Ok(()),
            |stdout| Terminal::new(CrosstermBackend::new(stdout)),
        );
        assert_eq!(result.unwrap_err(), "enable raw failed");
    }

    #[kramli_test_macros::test]
    fn init_terminal_hooks_cleanup_raw_mode_when_alternate_screen_fails() {
        let disable_calls = std::cell::Cell::new(0);
        let result = init_terminal_with_hooks(
            || Ok(()),
            || {
                disable_calls.set(disable_calls.get() + 1);
                Ok(())
            },
            |_| Err(injected_terminal_io_error("enter screen failed")),
            |_| Ok(()),
            |stdout| Terminal::new(CrosstermBackend::new(stdout)),
        );
        assert_eq!(result.unwrap_err(), "enter screen failed");
        assert_eq!(disable_calls.get(), 1);
    }

    #[kramli_test_macros::test]
    fn init_terminal_hooks_cleanup_when_terminal_construction_fails() {
        let disable_calls = std::cell::Cell::new(0);
        let leave_calls = std::cell::Cell::new(0);
        let result = init_terminal_with_hooks(
            || Ok(()),
            || {
                disable_calls.set(disable_calls.get() + 1);
                Ok(())
            },
            |_| Ok(()),
            |_| {
                leave_calls.set(leave_calls.get() + 1);
                Ok(())
            },
            |_| Err(injected_terminal_io_error("terminal new failed")),
        );
        assert_eq!(result.unwrap_err(), "terminal new failed");
        assert_eq!(disable_calls.get(), 1);
        assert_eq!(leave_calls.get(), 1);
    }

    struct FailShowCursorBackend {
        inner: ratatui::backend::TestBackend,
    }

    impl ratatui::backend::Backend for FailShowCursorBackend {
        type Error = io::Error;

        fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
        where
            I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
        {
            self.inner.draw(content).unwrap();
            Ok(())
        }

        fn hide_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.hide_cursor().unwrap();
            Ok(())
        }

        fn show_cursor(&mut self) -> Result<(), Self::Error> {
            Err(injected_terminal_io_error("show cursor failed"))
        }

        fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
            Ok(self.inner.get_cursor_position().unwrap())
        }

        fn set_cursor_position<P: Into<Position>>(
            &mut self,
            position: P,
        ) -> Result<(), Self::Error> {
            self.inner.set_cursor_position(position).unwrap();
            Ok(())
        }

        fn clear(&mut self) -> Result<(), Self::Error> {
            self.inner.clear().unwrap();
            Ok(())
        }

        fn clear_region(
            &mut self,
            clear_type: ratatui::backend::ClearType,
        ) -> Result<(), Self::Error> {
            self.inner.clear_region(clear_type).unwrap();
            Ok(())
        }

        fn size(&self) -> Result<Size, Self::Error> {
            Ok(self.inner.size().unwrap())
        }

        fn window_size(&mut self) -> Result<ratatui::backend::WindowSize, Self::Error> {
            Ok(self.inner.window_size().unwrap())
        }

        fn flush(&mut self) -> Result<(), Self::Error> {
            self.inner.flush().unwrap();
            Ok(())
        }
    }

    #[kramli_test_macros::test]
    fn restore_terminal_hooks_collect_disable_raw_mode_failure() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let result = restore_terminal_with_hooks(
            &mut terminal,
            || Err(injected_terminal_io_error("disable raw failed")),
            |_| Ok(()),
        );
        assert_eq!(result.unwrap_err(), "disable raw failed");
    }

    #[kramli_test_macros::test]
    fn restore_terminal_hooks_collect_leave_screen_failure() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let result = restore_terminal_with_hooks(
            &mut terminal,
            || Ok(()),
            |_| Err(injected_terminal_io_error("leave screen failed")),
        );
        assert_eq!(result.unwrap_err(), "leave screen failed");
    }

    #[kramli_test_macros::test]
    fn restore_terminal_hooks_collect_show_cursor_failure() {
        let mut terminal = Terminal::new(FailShowCursorBackend {
            inner: ratatui::backend::TestBackend::new(80, 24),
        })
        .unwrap();
        let result = restore_terminal_with_hooks(&mut terminal, || Ok(()), |_| Ok(()));
        assert_eq!(result.unwrap_err(), "show cursor failed");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_tui_entrypoint_invokes_default_prepare_closure() {
        tokio::time::timeout(Duration::from_secs(20), async {
            crate::test_env::with_env_lock_async(|| async {
                const URL_ENV: &str = "KRAMLI_URL";
                const KEY_ENV: &str = "KRAMLI_API_KEY";
                std::env::set_var(URL_ENV, "http://127.0.0.1:9");
                std::env::set_var(KEY_ENV, "kramli_test");
                let outcome = run_tui_with_terminal_factory(
                    ApiClient::for_tests("http://127.0.0.1:9"),
                    || Ok(Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap()),
                    |_| Ok(()),
                    |app| {
                        app.beta_consent_pending = false;
                        app.request_quit();
                    },
                )
                .await;
                assert!(outcome.is_ok());
            })
            .await;
        })
        .await
        .expect("test timed out after 20s");
    }

    fn run_tui_entrypoint_under_pseudo_terminal() {
        run_tui_test_in_pseudo_terminal("run_tui_entrypoint_tty_case");
    }

    #[kramli_test_macros::tokio_test]
    #[ignore = "requires pseudo-terminal for real init_terminal coverage"]
    async fn run_tui_entrypoint_tty_case() {
        if !std::io::IsTerminal::is_terminal(&io::stdout()) {
            return;
        }
        let api = ApiClient::for_tests("http://127.0.0.1:9");
        let runtime = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            runtime.block_on(run_tui_with_terminal_factory(
                api,
                init_terminal,
                restore_terminal,
                |app| {
                    app.beta_consent_pending = false;
                    app.request_quit();
                },
            ))
        })
        .join()
        .expect("real terminal entrypoint thread")
        .expect("real terminal entrypoint should initialize, run, and restore");
    }

    #[kramli_test_macros::test]
    fn run_tui_entrypoint_runs_under_pseudo_terminal() {
        run_tui_entrypoint_under_pseudo_terminal();
    }

    #[kramli_test_macros::tokio_test]
    async fn note_link_preview_click_ignores_out_of_range_index() {
        let mut app = test_app();
        let mut note = test_list();
        note.list_type = Some("note".to_string());
        app.lists = vec![note];
        app.apply_note_detail_result(
            1,
            Ok(json!({"note_content": "See https://example.test/link for details"})),
        );
        app.link_previews.insert(note_preview_owner(1), Vec::new());
        let content = Rect::new(10, 5, 60, 20);
        let inner = content.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        app.handle_note_mode_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                inner.x + 1,
                inner.y,
            ),
            content,
            true,
        )
        .await
        .expect("out-of-range preview click should be ignored");
    }

    #[kramli_test_macros::tokio_test]
    async fn kanban_mouse_handler_returns_when_progress_columns_are_empty() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Orphan")];
        app.mode = ViewMode::Kanban;
        app.force_empty_kanban_columns = true;
        app.handle_kanban_mode_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 5, 5),
            Rect::new(0, 0, 80, 24),
            true,
            false,
            false,
        )
        .await
        .expect("empty kanban columns should no-op");
    }

    #[kramli_test_macros::tokio_test]
    async fn kanban_drag_release_on_same_column_does_not_move_item() {
        let (api, requests) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Stay")];
        app.mode = ViewMode::Kanban;
        app.selected_item = 0;
        app.kanban_drag_item = Some(0);
        app.kanban_drag_started = true;
        app.kanban_drag_source_column = Some(0);
        app.kanban_drag_target_column = Some(0);
        let moved = app
            .finish_kanban_drag(Some(0))
            .await
            .expect("same-column release should succeed");
        assert!(!moved);
        let requests = requests.await.expect("test server should finish");
        assert!(requests.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_left_down_click_opens_add_editor_from_empty_agenda() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.mode = ViewMode::Calendar;
        app.calendar_visible_month = Some(today_utc());
        let content = Rect::new(0, 0, 80, 24);
        app.handle_calendar_mode_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 70, 20),
            content,
            true,
            false,
            false,
        )
        .await
        .expect("empty agenda click should succeed");
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_drag_to_same_date_skips_network_update() {
        let (api, requests) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Same day");
        item.due_date = Some("2026-07-10".to_string());
        app.items = vec![item];
        app.mode = ViewMode::Calendar;
        app.calendar_visible_month = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 1,
        });
        app.calendar_drag_item = Some(0);
        app.calendar_drag_started = true;
        app.calendar_drag_source_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 10,
        });
        app.calendar_drag_target_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 10,
        });
        app.finish_started_calendar_drag(
            Rect::new(0, 0, 80, 24),
            mouse(MouseEventKind::Up(MouseButton::Left), 0, 0),
        )
        .await
        .expect("same-date drag should clear without update");
        assert!(requests
            .await
            .expect("test server should finish")
            .is_empty());
    }

    #[kramli_test_macros::test]
    fn move_kanban_selection_is_inert_when_target_matches_current_item() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Only")];
        app.selected_item = 0;
        app.mode = ViewMode::Kanban;
        assert!(!app.move_kanban_selection(1));
    }

    #[kramli_test_macros::test]
    fn default_progress_value_falls_back_when_every_column_name_is_blank() {
        let mut app = test_app();
        let mut blank_columns = test_list();
        blank_columns.states = Some(vec![ApiListState {
            name: Some("   ".to_string()),
            color: None,
            is_done: Some(false),
        }]);
        app.lists = vec![blank_columns];
        assert_eq!(app.default_progress_value(), tr("tui-kanban-open"));
    }

    #[kramli_test_macros::test]
    fn progress_suggestions_use_defaults_when_columns_are_blank() {
        let mut app = test_app();
        let mut blank_columns = test_list();
        blank_columns.states = Some(vec![ApiListState {
            name: Some("   ".to_string()),
            color: None,
            is_done: Some(false),
        }]);
        app.lists = vec![blank_columns];
        let suggestions = app.progress_suggestions();
        assert_eq!(suggestions.len(), 3);
        assert!(suggestions.contains(&tr("tui-kanban-open")));
    }

    #[kramli_test_macros::test]
    fn apply_editor_suggestion_returns_false_when_editor_is_missing() {
        let mut app = test_app();
        app.editor = None;
        assert!(!app.apply_editor_suggestion(1));
    }

    #[kramli_test_macros::test]
    fn move_kanban_column_selection_is_inert_when_selection_is_unchanged() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Only")];
        app.selected_item = 0;
        app.mode = ViewMode::Kanban;
        assert!(!app.move_kanban_column_selection(0));
    }

    #[kramli_test_macros::tokio_test]
    async fn move_selected_item_calendar_hours_is_inert_when_due_date_is_unchanged() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Fixed");
        item.due_date = Some("2026-07-10".to_string());
        app.items = vec![item];
        app.mode = ViewMode::Calendar;
        app.selected_item = 0;
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 10,
        });
        assert!(!app
            .move_selected_item_calendar_hours(0)
            .await
            .expect("unchanged hour delta should succeed"));
    }

    #[kramli_test_macros::test]
    fn calendar_pointer_date_returns_none_for_column_gutter() {
        let month = SimpleDate {
            year: 2026,
            month: 7,
            day: 1,
        };
        let content = Rect::new(0, 0, 40, 20);
        let (_, month_area) = calendar_panel_layout(content.inner(Margin {
            vertical: 1,
            horizontal: 1,
        }));
        let inner = month_area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let widths = calendar_cell_widths(inner.width.saturating_sub(6));
        let monday_row = inner.y.saturating_add(1);
        let gutter_x = inner.x + widths.iter().take(1).sum::<u16>() + 1;
        assert_eq!(
            calendar_pointer_date(content, gutter_x, monday_row, month),
            None
        );
    }

    #[kramli_test_macros::test]
    fn draw_kanban_mode_returns_when_progress_columns_are_missing() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "No columns")];
        app.mode = ViewMode::Kanban;
        app.force_empty_kanban_columns = true;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
    }

    #[kramli_test_macros::test]
    fn list_panel_renders_bootstrap_icon_targets_for_nested_folders() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.set_inline_images_enabled(true);
        app.picker.set_protocol_type(ProtocolType::Halfblocks);
        app.lists = vec![
            test_shopping_list(1, "Root", Some("folder2"), None, None, false),
            test_shopping_list(2, "Child", Some("cart-fill"), Some(1), Some("Root"), false),
        ];
        app.apply_list_icon_result("folder2".to_string(), Ok(DynamicImage::new_rgba8(2, 2)));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        assert!(terminal_text(&terminal).contains("Root"));
    }

    #[kramli_test_macros::test]
    fn build_image_picker_auto_probe_preserves_iterm_env_override() {
        crate::test_env::with_env_lock(|| {
            let _terminal_env = TerminalEnvGuard::clear();
            let previous_images = std::env::var_os(KRAMLI_TUI_IMAGES_ENV);
            std::env::set_var(KRAMLI_TUI_IMAGES_ENV, "1");
            std::env::set_var(TERM_ENV, "xterm-256color");
            std::env::set_var(TERM_PROGRAM_ENV, "WezTerm");
            std::env::set_var(LC_TERMINAL_ENV, "iTerm2");
            std::env::set_var(ITERM_SESSION_ID_ENV, "session");
            let (picker, enabled) = build_image_picker(ImageProtocolPreference::Auto);
            assert!(enabled);
            assert_eq!(picker.protocol_type(), ProtocolType::Iterm2);
            restore_env_var(KRAMLI_TUI_IMAGES_ENV, previous_images);
        });
    }

    #[kramli_test_macros::test]
    fn stepped_kanban_selection_returns_none_for_empty_bucket() {
        let buckets = vec![vec![1], vec![]];
        assert_eq!(stepped_kanban_selection(&buckets, 1, 1), None);
    }

    #[kramli_test_macros::test]
    fn extract_html_image_source_reads_data_src_attribute() {
        assert_eq!(
            extract_html_image_source(r#"<img data-src="/uploads/note.png">"#).as_deref(),
            Some("/uploads/note.png")
        );
    }

    #[kramli_test_macros::test]
    fn accept_invite_load_message_guard_accepts_expected_variant() {
        let message = LoadMessage::AcceptInvite {
            list_id: Some(7),
            result: Ok(json!({"list_id": 7})),
        };
        match message {
            LoadMessage::AcceptInvite { .. } => {}
            _ => panic!("acceptance message expected"),
        }
    }

    #[kramli_test_macros::test]
    fn link_previews_load_message_guard_accepts_expected_variant() {
        let message = LoadMessage::LinkPreviews {
            owner: item_preview_owner(1),
            identity: PreviewRequestIdentity {
                generation: 1,
                fingerprint: 1,
            },
            previews: vec![],
        };
        match message {
            LoadMessage::LinkPreviews { .. } => {}
            _ => panic!("preview message expected"),
        }
    }

    #[kramli_test_macros::test]
    fn note_detail_load_message_guard_accepts_expected_variant() {
        let message = LoadMessage::NoteDetail {
            list_id: 1,
            result: Ok(json!({"note_content": "Plain"})),
        };
        match message {
            LoadMessage::NoteDetail { .. } => {}
            _ => panic!("note detail message expected"),
        }
    }

    #[kramli_test_macros::test]
    fn reload_lists_load_message_guard_accepts_expected_variant() {
        let message = LoadMessage::Lists {
            generation: 0,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::Lists { .. } => {}
            _ => panic!("unexpected reload message"),
        }
    }

    #[kramli_test_macros::test]
    fn reload_items_load_message_guard_accepts_expected_variant() {
        let message = LoadMessage::Items {
            generation: 0,
            list_id: 1,
            result: Ok(vec![]),
        };
        match message {
            LoadMessage::Items { .. } => {}
            _ => panic!("unexpected items message"),
        }
    }

    #[kramli_test_macros::test]
    fn legal_consent_load_message_guard_accepts_expected_variant() {
        let message = LoadMessage::AcceptTerms {
            result: Ok(json!({"legal": {"pending": []}})),
        };
        match message {
            LoadMessage::AcceptTerms { .. } => {}
            _ => panic!("accept terms message expected"),
        }
    }

    #[kramli_test_macros::test]
    fn restore_terminal_on_real_stdout_when_available() {
        if !std::io::IsTerminal::is_terminal(&io::stdout()) {
            return;
        }
        let backend = CrosstermBackend::new(io::stdout());
        if let Ok(mut terminal) = Terminal::new(backend) {
            restore_terminal(&mut terminal).expect("restore should succeed on stdout tty");
        }
    }

    #[kramli_test_macros::test]
    fn init_terminal_on_real_stdout_when_available() {
        if !std::io::IsTerminal::is_terminal(&io::stdout()) {
            return;
        }
        let mut terminal = init_terminal().expect("init should succeed on stdout tty");
        restore_terminal(&mut terminal).expect("restore should succeed on stdout tty");
    }

    fn blank_editor(active_field: EditorField) -> EditorState {
        EditorState {
            mode: EditorMode::Edit,
            item_id: Some(1),
            text: "Task".to_string(),
            due_date: String::default(),
            due_time: String::default(),
            planned_date: String::default(),
            planned_time: String::default(),
            reminder: String::default(),
            reminder_time: String::default(),
            reminder_offsets: String::default(),
            travel_time_minutes: String::default(),
            priority: String::default(),
            tags: String::default(),
            progress: String::default(),
            habit: String::default(),
            health_metric: String::default(),
            health_threshold: String::default(),
            health_workout_type: String::default(),
            notes: String::default(),
            active_field,
            ..EditorState::blank(EditorMode::Edit, Some(1))
        }
    }

    fn rendered_text(terminal: &Terminal<ratatui::backend::TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[kramli_test_macros::test]
    fn key_bindings_label_falls_back_to_chip_shortcut_when_unbound() {
        let bindings = KeyBindings {
            bindings: Vec::new(),
        };
        assert_eq!(
            bindings.label_for(FooterAction::Attach),
            FooterAction::Attach.chip_shortcut()
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn run_event_loop_reports_draw_failures_from_the_redraw_step() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut terminal = fail_on_draw_terminal(1);
            let mut app = test_app();
            app.beta_consent_pending = false;
            let poll = |_: Duration| Ok(false);
            let read = || -> Result<Event, String> { Err("read must not be called".to_string()) };
            assert_eq!(poll(Duration::ZERO), Ok(false));
            assert!(read().is_err());
            let outcome = run_event_loop_with_io(&mut terminal, &mut app, poll, read).await;
            assert_eq!(outcome.unwrap_err(), "draw failed");
        })
        .await
        .expect("test timed out after 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn activate_link_preview_rejects_accept_action_for_non_invite_links() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut app = test_app();
            app.lists = vec![test_list()];
            app.items = vec![sample_item(1, "Links")];
            app.link_previews.insert(
                item_preview_owner(1),
                vec![test_link_preview(
                    "https://kramli.de/privacy",
                    Some(LinkPreviewActionKind::Accept),
                    None,
                )],
            );
            let error = app
                .activate_link_preview()
                .await
                .expect_err("accepting a non-invite link must fail");
            assert_eq!(error, tr("cli-invite-link-invalid"));
            assert!(app.invite_confirmation.is_none());
        })
        .await
        .expect("test timed out after 20s");
    }

    #[kramli_test_macros::test]
    fn open_editor_prefills_travel_time_reminder_offsets_and_health_goal() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Run");
        item.travel_time_minutes = Some(15);
        item.reminder_offsets = Some(vec![30, 60]);
        item.health_goal = Some(crate::models::HealthGoal::new(
            "steps".to_string(),
            Some(8000.0),
            None,
        ));
        app.items = vec![item];
        app.open_editor().unwrap();
        let editor = app.editor.as_ref().expect("editor should open");
        assert_eq!(editor.travel_time_minutes, "15");
        assert_eq!(editor.reminder_offsets, "30, 60");
        assert_eq!(editor.health_metric, "steps");
        assert_eq!(editor.health_threshold, "8000");

        let mut fractional = sample_item(2, "Swim");
        fractional.health_goal = Some(crate::models::HealthGoal::new(
            "workout_minutes".to_string(),
            Some(7.5),
            Some("swimming".to_string()),
        ));
        app.items = vec![fractional];
        app.selected_item = 0;
        app.open_editor().unwrap();
        let editor = app.editor.as_ref().expect("editor should open");
        assert_eq!(editor.health_threshold, "7.5");
        assert_eq!(editor.health_workout_type, "swimming");
    }

    #[kramli_test_macros::test]
    fn apply_editor_suggestion_cycles_habit_and_health_fields() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Task")];

        app.editor = Some(blank_editor(EditorField::Habit));
        assert!(app.apply_editor_suggestion(1));
        assert_eq!(app.editor.as_ref().unwrap().habit, tr("label-off"));
        app.editor.as_mut().unwrap().habit = "not-a-label".to_string();
        assert!(!app.apply_editor_suggestion(1));

        app.editor = Some(blank_editor(EditorField::HealthMetric));
        assert!(app.apply_editor_suggestion(1));
        assert_eq!(app.editor.as_ref().unwrap().health_metric, "steps");
        app.editor.as_mut().unwrap().health_metric = "zzz".to_string();
        assert!(!app.apply_editor_suggestion(1));

        app.editor = Some(blank_editor(EditorField::HealthWorkoutType));
        assert!(app.apply_editor_suggestion(1));
        assert!(!app.editor.as_ref().unwrap().health_workout_type.is_empty());
        app.editor.as_mut().unwrap().health_workout_type = "zzz".to_string();
        assert!(!app.apply_editor_suggestion(1));
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_hour_move_uses_today_when_no_date_is_known() {
        let mut app = test_app();
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Undated")];
        app.mode = ViewMode::Calendar;
        app.calendar_selected_date = None;
        app.block_task_mutations = true;
        assert!(app.move_selected_item_calendar_hours(2).await.unwrap());
    }

    #[kramli_test_macros::test]
    fn editor_body_sets_daily_habit_repeat_only_for_enabled_habits() {
        let mut editor = blank_editor(EditorField::Habit);
        editor.habit = "yes".to_string();
        let mut body = Map::new();
        insert_editor_habit_fields(&editor, &mut body);
        assert_eq!(body["is_habit"], Value::Bool(true));
        assert_eq!(body["repeat_type"], "interval");
        assert_eq!(body["repeat_interval_value"], 1);
        assert_eq!(body["repeat_interval_unit"], "day");

        editor.habit = "no".to_string();
        let mut body = Map::new();
        insert_editor_habit_fields(&editor, &mut body);
        assert_eq!(body["is_habit"], Value::Bool(false));
        assert!(!body.contains_key("repeat_type"));
    }

    #[kramli_test_macros::test]
    fn repeat_payload_round_trips_supported_schedules_and_clears_repeat() {
        let mut editor = blank_editor(EditorField::RepeatType);
        editor.repeat_type = "weekly".to_string();
        editor.repeat_days = "0, 2, 6".to_string();
        editor.repeat_start_date = "2026-12-26".to_string();
        editor.repeat_end_date = "2027-01-31".to_string();
        let body = build_item_editor_body(&editor, "Task", "", "Open", "Open").unwrap();
        assert_eq!(body["repeat_type"], "weekly");
        assert_eq!(body["repeat_days"], json!([0, 2, 6]));
        assert_eq!(body["repeat_start_date"], "2026-12-26");
        assert_eq!(body["repeat_end_date"], "2027-01-31");

        editor.repeat_type = "interval".to_string();
        editor.repeat_interval_value = "3".to_string();
        editor.repeat_interval_unit = "month".to_string();
        let body = build_item_editor_body(&editor, "Task", "", "Open", "Open").unwrap();
        assert_eq!(body["repeat_interval_value"], 3);
        assert_eq!(body["repeat_interval_unit"], "month");

        editor.repeat_type = "cron".to_string();
        editor.repeat_cron = "0 8 * * 1".to_string();
        let body = build_item_editor_body(&editor, "Task", "", "Open", "Open").unwrap();
        assert_eq!(body["repeat_cron"], "0 8 * * 1");

        editor.repeat_type = "none".to_string();
        let body = build_item_editor_body(&editor, "Task", "", "Open", "Open").unwrap();
        assert!(body["repeat_type"].is_null());

        editor.repeat_type = "weekly".to_string();
        editor.repeat_days.clear();
        assert!(build_item_editor_body(&editor, "Task", "", "Open", "Open").is_err());
        editor.repeat_type = "interval".to_string();
        editor.repeat_interval_value = "0".to_string();
        assert!(build_item_editor_body(&editor, "Task", "", "Open", "Open").is_err());
        editor.repeat_type = "cron".to_string();
        editor.repeat_cron.clear();
        assert!(build_item_editor_body(&editor, "Task", "", "Open", "Open").is_err());
    }

    #[kramli_test_macros::test]
    fn enabled_habit_does_not_overwrite_existing_repeat_schedule() {
        let mut editor = blank_editor(EditorField::Habit);
        editor.habit = "yes".to_string();
        editor.repeat_type = "interval".to_string();
        editor.repeat_interval_value = "2".to_string();
        editor.repeat_interval_unit = "week".to_string();
        let body = build_item_editor_body(&editor, "Task", "", "Open", "Open").unwrap();
        assert!(body["is_habit"].as_bool().unwrap_or(false));
        assert_eq!(body["repeat_interval_value"], 2);
        assert_eq!(body["repeat_interval_unit"], "week");
    }

    #[kramli_test_macros::test]
    fn editor_body_health_goal_requires_a_numeric_threshold() {
        let mut editor = blank_editor(EditorField::HealthMetric);
        editor.health_metric = "steps".to_string();
        editor.health_threshold = "lots".to_string();
        let mut body = Map::new();
        assert!(insert_editor_health_fields(&editor, &mut body).is_err());

        editor.health_threshold = "8000".to_string();
        editor.health_metric = "not-a-metric".to_string();
        assert!(insert_editor_health_fields(&editor, &mut body).is_err());

        editor.health_metric = "steps".to_string();
        insert_editor_health_fields(&editor, &mut body).expect("valid goal");
        assert_eq!(body["health_goal"]["metric"], "steps");
        assert_eq!(body["health_goal"]["threshold"], 8000.0);
    }

    #[kramli_test_macros::test]
    fn parse_editor_bool_input_accepts_words_and_rejects_unknown_values() {
        assert_eq!(parse_editor_bool_input("yes"), Some(true));
        assert_eq!(parse_editor_bool_input("OFF"), Some(false));
        assert_eq!(parse_editor_bool_input(&tr("label-on")), Some(true));
        assert_eq!(parse_editor_bool_input(&tr("label-off")), Some(false));
        assert_eq!(parse_editor_bool_input("maybe"), None);
        assert_eq!(parse_editor_bool_input("  "), None);
    }

    #[kramli_test_macros::test]
    fn invite_url_from_response_reads_url_then_invite_token_then_token() {
        assert_eq!(
            invite_url_from_response(&json!({"invite_url": "https://kram.li/i/a"})),
            Some("https://kram.li/i/a".to_string())
        );
        assert_eq!(
            invite_url_from_response(&json!({"invite_token": "b"})),
            Some("https://kram.li/i/b".to_string())
        );
        assert_eq!(
            invite_url_from_response(&json!({"token": "c"})),
            Some("https://kram.li/i/c".to_string())
        );
        assert_eq!(invite_url_from_response(&json!({})), None);
    }

    #[kramli_test_macros::test]
    fn default_handoff_device_label_trims_truncates_and_falls_back() {
        crate::test_env::with_env_vars(&[(KRAMLI_DEVICE_LABEL_ENV, "  My CLI  ")], || {
            assert_eq!(default_handoff_device_label(), "My CLI");
        });
        let long = "x".repeat(120);
        crate::test_env::with_env_vars(&[(KRAMLI_DEVICE_LABEL_ENV, long.as_str())], || {
            assert_eq!(default_handoff_device_label().chars().count(), 80);
        });
        crate::test_env::with_env_vars(&[(KRAMLI_DEVICE_LABEL_ENV, "   ")], || {
            assert_eq!(default_handoff_device_label(), "Kramli CLI");
        });
    }

    #[kramli_test_macros::test]
    fn item_detail_lists_habit_and_health_goal_with_last_value() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        let mut item = sample_item(1, "Walk");
        item.is_habit = Some(true);
        item.health_goal = Some(crate::models::HealthGoal::new(
            "steps".to_string(),
            Some(8000.0),
            None,
        ));
        item.health_last_value = Some(1234.0);
        app.items = vec![item];

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(160, 50)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        let text = rendered_text(&terminal);
        assert!(text.contains("steps"), "health goal label is rendered");
        assert!(text.contains("(1234)"), "last health value is rendered");
    }

    #[kramli_test_macros::test]
    fn decode_html_entity_maps_quotes_and_unknown_names() {
        assert_eq!(decode_html_entity("quot"), Some('"'));
        assert_eq!(decode_html_entity("apos"), Some('\''));
        assert_eq!(decode_html_entity("bogus"), None);
    }

    #[kramli_test_macros::test]
    fn list_sorting_breaks_ties_by_name_then_id_and_panel_groups_folders() {
        let mut first = test_shopping_list(2, "Same", None, Some(1), Some("Home"), false);
        let mut second = test_shopping_list(1, "same", None, Some(1), Some("Home"), false);
        first.name = "Same".to_string();
        second.name = "same".to_string();
        assert_eq!(compare_lists_for_tui(&first, &second), Ordering::Greater);

        let mut lists = vec![first, second];
        sort_lists_for_tui(&mut lists);
        assert_eq!(lists[0].id, 1);

        let rows = list_panel_rows(&lists);
        assert!(rows.len() >= lists.len());
    }

    #[kramli_test_macros::test]
    fn list_folder_parts_fall_back_to_folder_id_label() {
        let list = test_shopping_list(1, "Loose", None, Some(7), None, false);
        assert_eq!(list_folder_parts_for_tui(&list), vec!["#7".to_string()]);
    }

    #[kramli_test_macros::tokio_test]
    async fn bundled_icons_render_without_network_requests() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener should bind");
        let address = listener.local_addr().expect("listener address");
        let image = fetch_bootstrap_icon_image("cart-fill")
            .await
            .expect("embedded icon should rasterize");
        assert!(image.width() > 0);
        assert!(image.height() > 0);
        assert!(fetch_bootstrap_icon_image("missing-icon").await.is_err());
        listener
            .set_nonblocking(true)
            .expect("listener should become nonblocking");
        assert!(
            listener.accept().is_err(),
            "unexpected request to {address}"
        );
    }

    #[kramli_test_macros::test]
    fn stringify_error_renders_display_text() {
        assert_eq!(stringify_error("boom"), "boom");
        assert_eq!(stringify_error(io::Error::other("disk")), "disk");
    }

    #[kramli_test_macros::test]
    fn render_bootstrap_svg_icon_rejects_invalid_and_oversized_svgs() {
        assert!(render_bootstrap_svg_icon_with_color(b"not svg", "#fff").is_err());
        let huge = br#"<svg xmlns="http://www.w3.org/2000/svg" width="900000" height="900000"/>"#;
        let error = render_bootstrap_svg_icon_with_color(huge, "#fff")
            .expect_err("oversized icon must not allocate a pixmap");
        assert_eq!(error, "icon is too large to render");
    }

    #[kramli_test_macros::test]
    fn has_image_detects_attachments_and_inline_note_images() {
        let mut item = sample_item(1, "Pic");
        item.attachments = Some(vec![crate::models::Attachment {
            id: 1,
            filename: Some("photo.png".to_string()),
            original_filename: None,
            mime_type: None,
            file_size: None,
            url: Some("https://example.test/photo.png".to_string()),
            position: None,
            sensitive: None,
            context: None,
            alt_text: None,
        }]);
        assert!(has_image(&item));

        let mut noted = sample_item(2, "Noted");
        noted.notes = Some("<img src=\"https://example.test/a.png\">".to_string());
        assert!(has_image(&noted));
        assert!(!has_image(&sample_item(3, "Plain")));
    }

    #[kramli_test_macros::test]
    fn fail_show_cursor_backend_forwards_everything_except_show_cursor() {
        let mut terminal = Terminal::new(FailShowCursorBackend {
            inner: ratatui::backend::TestBackend::new(80, 24),
        })
        .unwrap();
        terminal.draw(|_| {}).unwrap();
        let backend = terminal.backend_mut();
        backend.hide_cursor().unwrap();
        assert!(backend.show_cursor().is_err());
        backend.set_cursor_position(Position::new(1, 1)).unwrap();
        assert_eq!(backend.get_cursor_position().unwrap(), Position::new(1, 1));
        backend.clear().unwrap();
        backend
            .clear_region(ratatui::backend::ClearType::All)
            .unwrap();
        assert_eq!(backend.size().unwrap(), Size::new(80, 24));
        backend.window_size().unwrap();
        backend.flush().unwrap();
    }

    fn ui_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::empty())
    }

    fn ui_key_with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn ui_mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::empty(),
        }
    }

    fn ui_workspace_app() -> App {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.focus = FocusPane::Items;
        app.mode = ViewMode::List;
        app.content_mode = ViewMode::List;
        app.items_cache.insert(1, Vec::new());
        app
    }

    #[kramli_test_macros::test]
    fn item_details_render_optional_fields_and_scroll_back_to_them() {
        let mut app = ui_workspace_app();
        let mut item = sample_item(1, "Prepare the trip");
        item.progress = Some("In Progress".to_string());
        item.due_date = Some("2026-12-30T10:00".to_string());
        item.due_time = Some("10:00".to_string());
        item.planned_date = Some("2026-12-29".to_string());
        item.planned_time = Some("09:15".to_string());
        item.repeat_label = Some("Every week".to_string());
        item.reminder = Some(false);
        item.travel_time_minutes = Some(45);
        item.tags = Some(vec!["travel".to_string(), "packing".to_string()]);
        item.notes = Some("<p>Bring the travel adapter.</p>".to_string());
        item.comment_count = Some(1);
        item.image_url = Some("https://example.test/trip.png".to_string());
        app.items = vec![item];

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(160, 36)).unwrap();
        terminal
            .draw(|frame| draw_item_detail(frame, &mut app, frame.area()))
            .unwrap();
        let top = terminal_text(&terminal);
        assert!(top.contains("Prepare the trip"));
        assert!(top.contains("In Progress"));
        assert!(top.contains("2026-12-30 10:00"));
        assert!(top.contains("2026-12-29 09:15"));
        assert!(top.contains("Every week"));
        assert!(top.contains(&tr("label-off")));
        assert!(top.contains("45 min"));
        assert!(top.contains("travel, packing"));
        assert!(top.contains("Bring the travel adapter."));
        assert!(top.contains(&tr("tui-image-state-available")));
        assert!(!top.contains(&tr("label-reminder-time")));

        app.items[0].reminder = Some(true);
        app.items[0].reminder_time = Some("08:45".to_string());
        app.items[0].reminder_offsets = Some(vec![15, 60]);
        app.comments_cache.insert(
            1,
            vec![
                ItemComment {
                    id: 1,
                    text: Some("Oldest".to_string()),
                    user_id: Some(1),
                    user_name: Some("Ada".to_string()),
                    user_email: None,
                    created_at: None,
                },
                ItemComment {
                    id: 2,
                    text: Some("Middle".to_string()),
                    user_id: Some(2),
                    user_name: None,
                    user_email: Some("grace@example.test".to_string()),
                    created_at: None,
                },
                ItemComment {
                    id: 3,
                    text: Some("Newest".to_string()),
                    user_id: Some(3),
                    user_name: None,
                    user_email: None,
                    created_at: None,
                },
                ItemComment {
                    id: 4,
                    text: Some("Latest".to_string()),
                    user_id: Some(4),
                    user_name: Some("Linus".to_string()),
                    user_email: None,
                    created_at: None,
                },
            ],
        );
        app.detail_scroll = 5;
        terminal
            .draw(|frame| draw_item_detail(frame, &mut app, frame.area()))
            .unwrap();
        let details = terminal_text(&terminal);
        assert!(details.contains("08:45"));
        assert!(details.contains(&reminder_offsets_display(&[15, 60])));
        assert!(details.contains(&format!("{} 4", tr("label-comments").trim_end_matches(':'))));
        assert!(details.contains("Grace") || details.contains("grace@example.test"));
        assert!(details.contains("Linus: Latest"));
        assert!(!details.contains("Ada: Oldest"));
    }

    #[kramli_test_macros::test]
    fn list_rows_show_completion_pending_saves_and_metadata() {
        let mut app = ui_workspace_app();
        let mut pending = sample_item(-1, "Saving groceries");
        pending.priority = Some("high".to_string());
        pending.due_date = Some("2026-12-30".to_string());
        pending.image_url = Some("https://example.test/groceries.png".to_string());
        let mut done = sample_item(2, "Packed");
        done.is_done = Some(true);
        app.items = vec![pending, done];
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| draw_list_mode(frame, &mut app, Rect::new(0, 0, 100, 20)))
            .unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains("Saving groceries"));
        assert!(text.contains(&tr("tui-saving")));
        assert!(text.contains("high"));
        assert!(text.contains("2026-12-30"));
        assert!(text.contains("[✓] Packed"));
    }

    #[kramli_test_macros::test]
    fn board_view_and_shift_scroll_track_visible_cards_and_overflow() {
        let mut app = ui_workspace_app();
        app.mode = ViewMode::Kanban;
        app.lists[0].states = Some(vec![
            ApiListState {
                name: Some("Backlog".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Done".to_string()),
                color: None,
                is_done: Some(true),
            },
        ]);
        app.items = (0..12)
            .map(|index| {
                let mut item = sample_item(index + 1, &format!("Card {index}"));
                item.progress = Some("Backlog".to_string());
                item
            })
            .collect();
        app.selected_item = 8;
        app.apply_mouse_scroll(1, KeyModifiers::SHIFT);
        assert_eq!(app.selected_item, 8);
        app.items[0].progress = Some("Done".to_string());
        app.items[0].is_done = Some(true);
        app.selected_item = 0;
        app.apply_mouse_scroll(-1, KeyModifiers::SHIFT);
        assert_eq!(app.selected_item, 1);

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(72, 10)).unwrap();
        terminal
            .draw(|frame| draw_kanban_mode(frame, &app, Rect::new(0, 0, 72, 10)))
            .unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains("Backlog"));
        assert!(text.contains("Done"));
        assert!(text.contains("↑") || text.contains("↓"));
        assert!(text.contains(">>"));

        app.items.clear();
        app.loading_items_for = Some(1);
        terminal
            .draw(|frame| draw_kanban_mode(frame, &app, Rect::new(0, 0, 72, 10)))
            .unwrap();
        let empty = terminal_text(&terminal);
        assert!(empty.contains(&tr_args(
            "tui-items-loading",
            &[("list", app.selected_list_display_name())]
        )));
    }

    #[kramli_test_macros::tokio_test]
    async fn help_keys_scroll_isolate_navigation_and_dismiss() {
        let mut app = ui_workspace_app();
        app.handle_key(ui_key(KeyCode::Char('?'))).await.unwrap();
        assert!(app.show_help);
        app.handle_key(ui_key(KeyCode::Down)).await.unwrap();
        app.handle_key(ui_key(KeyCode::Down)).await.unwrap();
        assert_eq!(app.help_scroll, 2);
        app.handle_key(ui_key(KeyCode::Up)).await.unwrap();
        assert_eq!(app.help_scroll, 1);
        let selected = app.selected_item;
        app.handle_key(ui_key(KeyCode::Left)).await.unwrap();
        assert_eq!(app.selected_item, selected);
        assert_eq!(app.focus, FocusPane::Items);

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(54, 14)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        assert!(terminal_text(&terminal).contains(&tr("tui-help-title")));

        for key in [
            KeyCode::Esc,
            KeyCode::Char('q'),
            KeyCode::Char('?'),
            KeyCode::F(1),
        ] {
            app.show_help = true;
            app.help_scroll = 1;
            app.handle_key(ui_key(key)).await.unwrap();
            assert!(!app.show_help);
            assert_eq!(app.help_scroll, 0);
        }

        app.show_help = true;
        app.handle_key(ui_key_with(KeyCode::Down, KeyModifiers::CONTROL))
            .await
            .unwrap();
        assert!(app.show_help);
        app.handle_key(ui_key(KeyCode::Up)).await.unwrap();
        assert_eq!(app.help_scroll, 0);
    }

    #[kramli_test_macros::tokio_test]
    async fn missing_items_and_lists_report_editor_and_image_guards() {
        let (api, _) = api_with_responses(Vec::new()).await;
        let mut app = App::new(api);
        app.open_selected_image_background().unwrap();
        assert_eq!(app.status, Some(tr("output-no-items")));
        app.open_editor().unwrap();
        assert!(app.editor.is_none());
        assert_eq!(app.status, Some(tr("output-no-items")));
        app.open_comment_editor().unwrap();
        assert!(app.editor.is_none());
        assert_eq!(app.status, Some(tr("output-no-items")));
        app.open_attachment_editor().unwrap();
        assert!(app.editor.is_none());
        assert_eq!(app.status, Some(tr("output-no-items")));

        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "No picture")];
        app.open_selected_image_background().unwrap();
        assert_eq!(app.status, Some(format!("{} —", tr("label-image"))));
        assert!(app.pending_open_image.is_none());
        app.open_comment_editor().unwrap();
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.mode),
            Some(EditorMode::Comment)
        );
        assert_eq!(
            app.editor.as_ref().and_then(|editor| editor.item_id),
            Some(1)
        );
        app.editor = None;
        app.open_attachment_editor().unwrap();
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.mode),
            Some(EditorMode::Attachment)
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn note_editors_use_cached_documents_and_route_keyboard_and_mouse_actions() {
        let mut app = ui_workspace_app();
        app.lists[0].list_type = Some("note".to_string());
        app.open_note_editor().unwrap();
        assert!(app.note_editor.is_none());
        assert_eq!(app.status, Some(tr("tui-note-loading")));

        app.note_detail_cache.insert(
            1,
            json!({"id": 1, "list_type": "note", "note_version": 1, "note_delta": "[]"}),
        );
        app.status = Some("stale".to_string());
        app.open_note_editor().unwrap();
        assert!(app.note_editor.is_some());
        assert!(app.status.is_none());

        let (api, requests) = api_with_responses(vec![
            json!({"id": 1, "list_type": "note", "note_version": 2, "note_delta": "[{\"insert\":\"Base\\n\"}]"}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.lists = vec![test_list()];
        app.lists[0].list_type = Some("note".to_string());
        app.note_detail_cache.insert(
            1,
            json!({"id": 1, "list_type": "note", "note_version": 1, "note_delta": "[{\"insert\":\"Base\\n\"}]"}),
        );
        app.open_note_editor().unwrap();
        app.handle_note_editor_mouse(
            ui_mouse(MouseEventKind::Down(MouseButton::Left), 79, 1),
            Rect::new(0, 0, 80, 24),
        );
        assert!(app.note_editor.as_ref().unwrap().saving);
        assert!(app.note_editor.as_ref().unwrap().close_after_save);
        assert_eq!(app.note_detail_cache[&1]["note_version"], 1);

        app.should_quit = false;
        app.handle_note_editor_mouse(
            ui_mouse(MouseEventKind::ScrollDown, 1, 1),
            Rect::new(0, 0, 80, 24),
        );
        assert_eq!(app.note_editor.as_ref().unwrap().view_scroll, 3);
        app.handle_note_editor_key(ui_key(KeyCode::Esc));
        assert!(app.note_editor.is_some());
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.note_editor.is_none());
        assert_eq!(requests.await.unwrap(), vec!["PUT /api/lists/1 HTTP/1.1"]);

        let mut invalid = ui_workspace_app();
        invalid.lists[0].list_type = Some("note".to_string());
        invalid
            .note_detail_cache
            .insert(1, json!({"id": 1, "list_type": "note", "note_version": 1}));
        invalid.open_note_editor().unwrap();
        assert_eq!(invalid.status, Some(tr("cli-note-metadata-required")));
        invalid.note_editor = None;
        invalid.handle_note_editor_key(ui_key(KeyCode::Esc));
        invalid.handle_note_editor_mouse(
            ui_mouse(MouseEventKind::ScrollUp, 1, 1),
            Rect::new(0, 0, 80, 24),
        );
        assert!(invalid.note_editor.is_none());
    }

    #[kramli_test_macros::tokio_test]
    async fn list_settings_footer_only_opens_for_the_lists_pane() {
        let mut app = ui_workspace_app();
        app.trigger_footer_action(FooterAction::ListSettings)
            .await
            .unwrap();
        assert!(app.list_settings.is_none());
        app.focus = FocusPane::Lists;
        app.trigger_footer_action(FooterAction::ListSettings)
            .await
            .unwrap();
        assert!(app.list_settings.is_some());
        app.list_settings = None;
        app.lists.clear();
        app.trigger_footer_action(FooterAction::ListSettings)
            .await
            .unwrap();
        assert!(app.list_settings.is_none());
        assert_eq!(app.status, Some(tr("output-no-lists")));
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_keyboard_and_mouse_navigation_updates_visible_agendas() {
        let mut app = ui_workspace_app();
        app.mode = ViewMode::Calendar;
        let mut first = sample_item(1, "First appointment");
        first.due_date = Some("2026-07-14T09:00".to_string());
        let mut second = sample_item(2, "Second appointment");
        second.due_date = Some("2026-07-14T11:00".to_string());
        let mut undated = sample_item(3, "Someday");
        undated.due_date = None;
        app.items = vec![first, second, undated];
        app.selected_item = 0;

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|frame| draw_calendar_mode(frame, &app, Rect::new(0, 0, 100, 20)))
            .unwrap();
        let month = terminal_text(&terminal);
        assert!(month.contains("2026-07"));
        assert!(month.contains("First appointment"));
        assert!(month.contains("Second appointment"));
        assert!(month.contains("Someday"));

        app.handle_key(ui_key(KeyCode::Char('3'))).await.unwrap();
        assert_eq!(app.calendar_selected_date.map(|date| date.day), Some(14));
        app.handle_key(ui_key(KeyCode::Right)).await.unwrap();
        assert_eq!(app.calendar_selected_date.map(|date| date.day), Some(15));
        app.handle_key(ui_key(KeyCode::Down)).await.unwrap();
        assert_eq!(app.calendar_selected_date.map(|date| date.day), Some(22));
        app.handle_key(ui_key(KeyCode::PageDown)).await.unwrap();
        assert_eq!(app.calendar_selected_date.map(|date| date.month), Some(8));
        app.handle_mouse(
            ui_mouse(MouseEventKind::ScrollUp, 50, 10),
            Rect::new(0, 0, 100, 20),
        )
        .await
        .unwrap();
        assert_eq!(app.calendar_selected_date.map(|date| date.month), Some(7));
        app.handle_key(ui_key(KeyCode::Esc)).await.unwrap();
        assert!(app.calendar_selected_date.is_none());
        app.mode = ViewMode::Calendar;
        app.content_mode = ViewMode::Calendar;
        app.focus = FocusPane::Lists;
        app.handle_key(ui_key(KeyCode::Right)).await.unwrap();
        assert_eq!(app.focus, FocusPane::Items);
        app.handle_key(ui_key(KeyCode::Char('['))).await.unwrap();
        assert!(app.calendar_visible_month.is_some());

        app.mode = ViewMode::List;
        app.content_mode = ViewMode::List;
        app.last_terminal_width = 100;
        app.handle_key(ui_key(KeyCode::Enter)).await.unwrap();
        assert_eq!(app.mode, ViewMode::List);
        assert_eq!(app.focus, FocusPane::Items);
        app.last_terminal_width = 80;
        app.focus = FocusPane::Lists;
        app.mode = ViewMode::Kanban;
        app.content_mode = ViewMode::List;
        app.handle_key(ui_key(KeyCode::Enter)).await.unwrap();
        assert_eq!(app.mode, ViewMode::List);
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_day_and_agenda_clicks_filter_drag_and_open_add_editor() {
        let (api, requests) = api_with_responses(vec![json!({
            "id": 1, "list_id": 1, "text": "Appointments", "due_date": "2026-07-16"
        })
        .to_string()])
        .await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.focus = FocusPane::Items;
        app.lists = vec![test_list()];
        app.mode = ViewMode::Calendar;
        let mut item = sample_item(1, "Appointments");
        item.due_date = Some("2026-07-14".to_string());
        app.items = vec![item];
        app.items_cache.insert(1, app.items.clone());
        app.selected_item = 0;
        let area = Rect::new(0, 0, 120, 40);
        let layout = ui_layout(area, true);
        let content = selected_detail_layout(layout.content)[0];
        app.calendar_visible_month = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 1,
        });
        let calendar = app.calendar_layout(content);
        let day = calendar
            .date_hits
            .iter()
            .find(|hit| hit.date.day == 16 && hit.date.month == 7)
            .unwrap();
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                day.rect.x,
                day.rect.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.calendar_selected_date.map(|date| date.day), Some(16));
        assert_eq!(app.status, Some(tr("tui-help-calendar-3")));
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                day.rect.x,
                day.rect.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.calendar_selected_date.is_none());
        assert_eq!(app.status, Some(tr("tui-help-calendar-2")));

        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 16,
        });
        let calendar = app.calendar_layout(content);
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                calendar.agenda_area.x + 1,
                calendar.agenda_area.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.calendar_selected_date.is_none());
        assert_eq!(app.status, Some(tr("tui-help-calendar-2")));

        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 14,
        });
        let calendar = app.calendar_layout(content);
        let hit = calendar
            .item_hits
            .iter()
            .find(|hit| {
                hit.item_index == 0 && rect_contains(calendar.agenda_area, hit.rect.x, hit.rect.y)
            })
            .unwrap();
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                hit.rect.x,
                hit.rect.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.selected_item, 0);
        assert!(app.calendar_drag_item.is_some());
        app.calendar_drag_target_date = None;
        assert_eq!(app.status, Some(tr("tui-help-calendar-3")));
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Drag(MouseButton::Left),
                day.rect.x,
                day.rect.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.calendar_drag_started);
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Up(MouseButton::Left),
                day.rect.x,
                day.rect.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.calendar_drag_item.is_none());
        app.calendar_selected_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 14,
        });
        let calendar = app.calendar_layout(content);
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                calendar.agenda_area.x + 1,
                calendar.agenda_area.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.calendar_selected_date.is_none());
        assert_eq!(requests.await.unwrap(), vec!["PUT /api/items/1 HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn board_clicks_double_clicks_drag_release_and_scroll_change_selection() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 2, "list_id": 1, "text": "Second", "progress": "Doing", "is_done": false})
                .to_string(),
            json!({"id": 1, "list_id": 1, "text": "First", "progress": "Done", "is_done": true})
                .to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.mode = ViewMode::Kanban;
        app.focus = FocusPane::Items;
        app.lists = vec![test_list()];
        app.lists[0].states = Some(vec![
            ApiListState {
                name: Some("Backlog".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Doing".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Done".to_string()),
                color: None,
                is_done: Some(true),
            },
        ]);
        let mut first = sample_item(1, "First");
        first.progress = Some("Backlog".to_string());
        let mut second = sample_item(2, "Second");
        second.progress = Some("Backlog".to_string());
        app.items = vec![first, second];
        app.items_cache.insert(1, app.items.clone());
        app.selected_item = 0;
        let area = Rect::new(0, 0, 120, 30);
        let content = ui_layout(area, true).content;
        let (_, visible_count) = kanban_visible_range(content, 3, 0);
        let columns = kanban_chunks(content, visible_count);

        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                columns[0].x + 2,
                columns[0].y + 2,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.selected_item, 1);
        assert_eq!(app.kanban_drag_item, Some(1));
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Up(MouseButton::Left),
                columns[0].x + 2,
                columns[0].y + 2,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.kanban_drag_item.is_none());
        assert!(app.editor.is_none());
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                columns[0].x + 2,
                columns[0].y + 2,
            ),
            area,
        )
        .await
        .unwrap();
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                columns[0].x + 2,
                columns[0].y + 2,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.editor.is_some());
        app.editor = None;
        app.last_item_click = None;

        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                columns[0].x + 2,
                columns[0].y + 2,
            ),
            area,
        )
        .await
        .unwrap();
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Drag(MouseButton::Left),
                columns[1].x + 2,
                columns[1].y + 2,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.kanban_drag_started);
        assert_eq!(app.kanban_drag_target_column, Some(1));
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Up(MouseButton::Left),
                columns[1].x + 2,
                columns[1].y + 2,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.items[1].progress.as_deref(), Some("Doing"));
        assert_eq!(
            app.items_cache[&1][1].progress.as_deref(),
            Some("Doing"),
            "move must refresh the cache"
        );
        assert!(app.kanban_drag_item.is_none());

        app.handle_mouse(
            ui_mouse(
                MouseEventKind::ScrollDown,
                columns[1].x + 2,
                columns[1].y + 2,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.selected_item, 1);
        assert_eq!(requests.await.unwrap().len(), 2);
    }

    #[kramli_test_macros::tokio_test]
    async fn list_mouse_selection_and_footer_palette_have_distinct_targets() {
        let mut app = ui_workspace_app();
        app.items = vec![sample_item(1, "First"), sample_item(2, "Second")];
        app.items_cache.insert(1, app.items.clone());
        app.lists
            .push(test_shopping_list(2, "Household", None, None, None, false));
        app.items_cache.insert(2, Vec::new());
        let area = Rect::new(0, 0, 120, 40);
        let layout = ui_layout(area, true);
        let (list_rect, _) = list_mode_layout(layout.content);
        let rows = item_rows_area(list_rect);
        app.detail_scroll = 2;
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                rows.x + 1,
                rows.y + 1,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.selected_item, 1);
        assert_eq!(app.detail_scroll, 0);
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                rows.x + 1,
                rows.y + 80,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.selected_item, 1);
        app.handle_mouse(ui_mouse(MouseEventKind::Up(MouseButton::Left), 0, 0), area)
            .await
            .unwrap();

        let palette = palette_button_rect(layout.footer);
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                palette.x + 1,
                palette.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(
            app.editor.as_ref().map(|editor| editor.mode),
            Some(EditorMode::Palette)
        );
        app.editor = None;
        app.focus = FocusPane::Lists;
        let list_rows = item_rows_area(list_panel_rows_area(layout.lists));
        let panel_rows = list_panel_rows(&app.lists);
        let row = panel_rows
            .iter()
            .position(|row| row.list_index == Some(1))
            .unwrap();
        app.handle_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                list_rows.x + 1,
                list_rows.y + row as u16,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.selected_list, 1);
        assert_eq!(app.mode, ViewMode::List);
        assert_eq!(app.focus, FocusPane::Items);
        assert!(app.items.is_empty());

        let mut empty = ui_workspace_app();
        empty
            .handle_mouse(
                ui_mouse(
                    MouseEventKind::Up(MouseButton::Left),
                    layout.content.x + 1,
                    layout.content.y + 1,
                ),
                area,
            )
            .await
            .unwrap();
        assert_eq!(empty.status, Some(tr("output-no-items")));
    }

    #[kramli_test_macros::tokio_test]
    async fn mouse_clicks_expand_collapse_and_focus_grouped_editor_fields() {
        let mut app = ui_workspace_app();
        app.items = vec![sample_item(1, "Milk")];
        app.items_cache.insert(1, app.items.clone());
        app.open_editor().unwrap();
        app.editor.as_mut().unwrap().expanded_sections.clear();
        let area = Rect::new(0, 0, 120, 30);
        let layout = editor_layout(area);
        let schedule = workspace::editor_display_rows(app.editor.as_ref().unwrap())
            .iter()
            .position(|row| {
                matches!(
                    row,
                    workspace::EditorDisplayRow::Section(EditorSection::Schedule)
                )
            })
            .unwrap() as u16;
        app.handle_editor_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.field.x + 1,
                layout.field.y + schedule,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app
            .editor
            .as_ref()
            .unwrap()
            .expanded_sections
            .contains(&EditorSection::Schedule));
        assert_eq!(app.editor.as_ref().unwrap().active_field, EditorField::Text);

        let repeat = workspace::editor_display_rows(app.editor.as_ref().unwrap())
            .iter()
            .position(|row| {
                matches!(
                    row,
                    workspace::EditorDisplayRow::Field(EditorField::RepeatType)
                )
            })
            .unwrap() as u16;
        app.handle_editor_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.field.x + 1,
                layout.field.y + repeat,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(
            app.editor.as_ref().unwrap().cursor,
            app.editor.as_ref().unwrap().repeat_type.len()
        );
        app.handle_editor_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                layout.field.x + 1,
                layout.field.y + schedule,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(!app
            .editor
            .as_ref()
            .unwrap()
            .expanded_sections
            .contains(&EditorSection::Schedule));
        app.handle_editor_mouse(
            ui_mouse(MouseEventKind::Moved, layout.field.x, layout.field.y),
            area,
        )
        .await
        .unwrap();
        assert!(app.editor.is_some());
    }

    #[kramli_test_macros::tokio_test]
    async fn quick_add_mouse_places_cursor_cancels_outside_and_saves_from_button() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 2, "list_id": 1, "text": "Milk", "is_done": false}).to_string(),
        ])
        .await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.open_quick_add().unwrap();
        app.editor.as_mut().unwrap().text = "Milk".to_string();
        app.editor.as_mut().unwrap().cursor = 0;
        let area = Rect::new(0, 0, 100, 24);
        let (outer, input, save) = workspace::quick_add_layout(area);
        app.handle_editor_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                input.x + 1,
                input.y,
            ),
            area,
        )
        .await
        .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().cursor, 4);
        app.handle_editor_mouse(
            ui_mouse(MouseEventKind::Down(MouseButton::Left), save.x + 1, save.y),
            area,
        )
        .await
        .unwrap();
        app.settle_operation(app.next_operation_id).await.unwrap();
        assert!(app.editor.is_none());
        assert_eq!(app.items[0].id, 2);
        assert_eq!(
            requests.await.unwrap(),
            vec!["POST /api/lists/1/items HTTP/1.1"]
        );

        app.open_quick_add().unwrap();
        app.handle_editor_mouse(
            ui_mouse(
                MouseEventKind::Down(MouseButton::Left),
                outer.right() + 1,
                outer.bottom() + 1,
            ),
            area,
        )
        .await
        .unwrap();
        assert!(app.confirmation.is_some());
        app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert!(app.editor.is_none());
    }

    #[kramli_test_macros::tokio_test]
    async fn editor_navigation_and_choices_use_visible_state_names_and_saved_defaults() {
        let mut app = ui_workspace_app();
        app.items = vec![sample_item(1, "Milk")];
        app.open_editor().unwrap();
        for code in [
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Home,
        ] {
            app.handle_navigation_key(ui_key(code)).await.unwrap();
        }
        assert!(app.editor.is_some());

        app.lists[0].states = Some(vec![
            ApiListState {
                name: Some(" Todo ".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Doing".to_string()),
                color: None,
                is_done: Some(false),
            },
            ApiListState {
                name: Some("Complete".to_string()),
                color: None,
                is_done: Some(true),
            },
        ]);
        app.open_add_editor().unwrap();
        let editor = app.editor.as_mut().unwrap();
        assert_eq!(editor.progress, "Todo");
        editor.active_field = EditorField::Progress;
        editor.expanded_sections.insert(EditorSection::Organization);
        app.handle_grouped_editor_key(ui_key(KeyCode::Right))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().progress, "Doing");
        app.handle_grouped_editor_key(ui_key(KeyCode::Right))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().progress, "Complete");
        app.handle_grouped_editor_key(ui_key(KeyCode::Left))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().progress, "Doing");

        app.editor.as_mut().unwrap().active_field = EditorField::RepeatType;
        app.editor
            .as_mut()
            .unwrap()
            .expanded_sections
            .insert(EditorSection::Schedule);
        app.handle_grouped_editor_key(ui_key(KeyCode::Right))
            .await
            .unwrap();
        assert_eq!(
            app.editor.as_ref().unwrap().repeat_type,
            tr("tui-repeat-none")
        );
        app.handle_grouped_editor_key(ui_key(KeyCode::Right))
            .await
            .unwrap();
        assert_eq!(
            app.editor.as_ref().unwrap().repeat_type,
            tr("tui-repeat-weekly")
        );
        app.handle_grouped_editor_key(ui_key(KeyCode::Enter))
            .await
            .unwrap();
        assert_eq!(
            app.editor.as_ref().unwrap().repeat_type,
            tr("tui-repeat-interval")
        );
        app.editor.as_mut().unwrap().active_field = EditorField::RepeatIntervalUnit;
        app.handle_grouped_editor_key(ui_key(KeyCode::Right))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().repeat_interval_unit, "day");

        app.editor.as_mut().unwrap().active_field = EditorField::Habit;
        app.editor
            .as_mut()
            .unwrap()
            .expanded_sections
            .insert(EditorSection::Health);
        app.handle_grouped_editor_key(ui_key(KeyCode::Char(' ')))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().habit, tr("label-on"));
        app.handle_grouped_editor_key(ui_key(KeyCode::Enter))
            .await
            .unwrap();
        assert_eq!(app.editor.as_ref().unwrap().habit, tr("label-off"));
        assert_eq!(editor_bool_label(None), "");
    }

    #[kramli_test_macros::tokio_test]
    async fn runtime_editor_validation_errors_stay_in_status_and_preserve_input() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Original")];
        app.open_editor().unwrap();
        app.editor.as_mut().unwrap().parent = "not-a-number".into();

        assert!(handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
        )
        .await
        .expect("validation failures are shown, not returned as runtime failures"));
        assert_eq!(app.status, Some(tr("tui-input-invalid")));
        assert_eq!(app.editor.as_ref().unwrap().text, "Original");
        assert_eq!(app.editor.as_ref().unwrap().parent, "not-a-number");
        assert!(app.pending_operations.is_empty());

        app.open_quick_add().unwrap();
        app.editor.as_mut().unwrap().text = "Valid".into();
        app.editor.as_mut().unwrap().parent = "invalid".into();
        assert!(
            handle_runtime_event(&mut terminal, &mut app, Event::Paste("Valid\r".into()),)
                .await
                .expect("quick-add paste failures are shown in status")
        );
        assert_eq!(app.status, Some(tr("tui-input-invalid")));
        assert_eq!(app.editor.as_ref().unwrap().text, "Valid Valid");
        assert!(app.pending_operations.is_empty());

        assert!(
            handle_runtime_event(&mut terminal, &mut app, Event::Paste("ignored".into()),)
                .await
                .expect("paste is handled without a runtime failure")
        );
        app.editor = None;
        assert!(!handle_runtime_paste(&mut app, "ignored").unwrap());
    }

    #[kramli_test_macros::tokio_test]
    async fn runtime_mouse_reports_server_errors_without_losing_selected_item() {
        let (api, requests) = api_with_responses(vec!["not-json".to_string()]).await;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        let mut app = App::new(api);
        app.last_terminal_width = 120;
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.lists[0].view_mode = Some("calendar".into());
        app.mode = ViewMode::Calendar;
        app.content_mode = ViewMode::Calendar;
        app.focus = FocusPane::Items;
        app.items = vec![sample_item(7, "Keep selected")];
        app.items[0].due_date = Some("2026-07-10".into());
        app.items_cache.insert(1, app.items.clone());
        app.selected_item = 0;
        app.calendar_drag_item = Some(0);
        app.calendar_drag_source_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 10,
        });
        app.calendar_drag_target_date = Some(SimpleDate {
            year: 2026,
            month: 7,
            day: 11,
        });
        app.calendar_drag_started = true;
        let layout = ui_layout(Rect::new(0, 0, 120, 40), shows_list_mode_tabs(&app));
        let content = selected_detail_layout(layout.content)[0];
        let calendar = app.calendar_layout(content);
        let target = calendar
            .date_hits
            .iter()
            .find(|hit| hit.date.day == 11 && hit.date.month == 7)
            .expect("calendar should expose the drag target");

        assert!(handle_runtime_event(
            &mut terminal,
            &mut app,
            Event::Mouse(mouse(
                MouseEventKind::Up(MouseButton::Left),
                target.rect.x,
                target.rect.y,
            )),
        )
        .await
        .expect("a rejected move is reported to the user"));
        assert!(
            app.status.as_deref().is_some_and(|status| {
                status.contains("response") || status.contains("JSON") || status.contains("json")
            }),
            "unexpected status: {:?}",
            app.status
        );
        assert_eq!(app.items[0].text, "Keep selected");
        assert_eq!(app.items[0].due_date.as_deref(), Some("2026-07-10"));
        assert_eq!(requests.await.unwrap(), vec!["PUT /api/items/7 HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn event_loop_propagates_polling_reading_and_drawing_failures() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut app = test_app();
        app.beta_consent_pending = false;
        let error = run_event_loop_with_io(
            &mut terminal,
            &mut app,
            |_| Err("poll failed".to_string()),
            || panic!("read must not run after a poll failure"),
        )
        .await
        .expect_err("poll errors must terminate the event loop");
        assert_eq!(error, "poll failed");

        let error = run_event_loop_with_io(
            &mut terminal,
            &mut app,
            |_| Ok(true),
            || Err("read failed".to_string()),
        )
        .await
        .expect_err("read errors must terminate the event loop");
        assert_eq!(error, "read failed");

        let error = run_event_loop_with_io(
            &mut fail_on_draw_terminal(1),
            &mut app,
            |_| panic!("poll must not run after an initial draw failure"),
            || panic!("read must not run after an initial draw failure"),
        )
        .await
        .expect_err("draw errors must terminate the event loop");
        assert_eq!(error, "draw failed");
    }

    #[kramli_test_macros::test]
    fn live_item_updates_reconcile_order_selection_counts_and_unlisted_ids() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "One"), sample_item(2, "Two")];
        app.items_cache.insert(1, app.items.clone());
        app.selected_item = 1;

        app.apply_live_event(
            crate::live_sync::parse_socket_io_event(
                r#"["items:reordered",{"list_id":1,"order":[2,1]}]"#,
            )
            .unwrap(),
        );
        assert_eq!(
            app.items.iter().map(|item| item.id).collect::<Vec<_>>(),
            vec![2, 1]
        );
        assert_eq!(
            app.selected_item, 0,
            "selection follows the same item after reordering"
        );

        app.apply_live_event(
            crate::live_sync::parse_socket_io_event(
                r#"["item:progress",{"list_id":1,"item_id":2,"progress":"Doing"}]"#,
            )
            .unwrap(),
        );
        assert_eq!(app.items[0].progress.as_deref(), Some("Doing"));
        assert_eq!(app.lists[0].item_count, Some(2));

        app.apply_live_event(
            crate::live_sync::parse_socket_io_event(
                r#"["items:checked_all",{"list_id":1,"item_ids":[2],"progress":"Done"}]"#,
            )
            .unwrap(),
        );
        assert_eq!(app.items[0].is_done, Some(true));
        assert_eq!(app.items[0].progress.as_deref(), Some("Done"));
        assert_eq!(app.lists[0].done_count, Some(1));

        app.apply_live_event(
            crate::live_sync::parse_socket_io_event(
                r#"["items:cleared",{"list_id":1,"item_ids":[2]}]"#,
            )
            .unwrap(),
        );
        assert_eq!(
            app.items.iter().map(|item| item.id).collect::<Vec<_>>(),
            vec![1]
        );
        assert_eq!(app.selected_item, 0);
        assert_eq!(
            app.items_cache[&1]
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            vec![1]
        );
    }

    #[kramli_test_macros::test]
    fn live_list_deletion_clears_cached_items_and_reconciles_remaining_lists() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![
            test_shopping_list(2, "Delete me", None, None, None, false),
            test_list(),
        ];
        app.items_cache.insert(2, vec![sample_item(20, "Deleted")]);

        app.apply_live_event(
            crate::live_sync::parse_socket_io_event(r#"["list:deleted",{"list_id":2}]"#).unwrap(),
        );

        assert_eq!(
            app.lists.iter().map(|list| list.id).collect::<Vec<_>>(),
            vec![1]
        );
        assert!(!app.items_cache.contains_key(&2));
        assert_eq!(app.selected_list_id(), Some(1));
        assert!(app.live_refresh_after.is_some());
    }

    #[kramli_test_macros::test]
    fn malformed_live_note_snapshots_keep_local_text_and_report_errors() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        let mut note = test_list();
        note.list_type = Some("note".into());
        app.lists = vec![note];
        app.note_detail_cache.insert(1, json!({
            "id": 1, "list_type": "note", "note_delta": "[{\"insert\":\"Local\\n\"}]", "note_version": 4
        }));
        app.open_editor().unwrap();

        app.apply_live_event(
            crate::live_sync::parse_socket_io_event(
                r#"["list:updated",{"list_id":1,"note_delta":{},"note_version":5}]"#,
            )
            .unwrap(),
        );

        assert_eq!(app.note_detail_cache[&1]["note_version"], 5);
        assert_eq!(
            app.note_editor.as_ref().unwrap().document.to_markdown(),
            "Local"
        );
        assert!(app.note_editor.as_ref().unwrap().status.is_some());
    }

    #[kramli_test_macros::tokio_test]
    async fn live_sync_start_forwards_events_and_shuts_down_cleanly() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local live-sync server");
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            use futures_util::{SinkExt, StreamExt};
            let (stream, _) = listener.accept().await.expect("accept local live sync");
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket
                .send(tokio_tungstenite::tungstenite::Message::text(
                    r#"0{"sid":"test"}"#,
                ))
                .await
                .unwrap();
            let _ = socket.next().await;
            socket
                .send(tokio_tungstenite::tungstenite::Message::text(
                    r#"40{"sid":"test"}"#,
                ))
                .await
                .unwrap();
            socket
                .send(tokio_tungstenite::tungstenite::Message::text(
                    r#"42["item:created",{"list_id":1,"item":{"id":1,"text":"Live"}}]"#,
                ))
                .await
                .unwrap();
            let _ = socket.next().await;
        });
        let mut app = App::new(ApiClient::for_tests(&format!("http://{address}")));
        app.start_live_sync();
        assert!(app.live_sync.is_some());
        let event = tokio::time::timeout(Duration::from_secs(2), app.rx.recv())
            .await
            .expect("forwarded live event should arrive")
            .unwrap();
        assert!(matches!(
            event,
            LoadMessage::Live {
                event: crate::live_sync::LiveEvent::Connected { .. }
            }
        ));
        let event = tokio::time::timeout(Duration::from_secs(2), app.rx.recv())
            .await
            .expect("forwarded item event should arrive")
            .unwrap();
        assert!(matches!(
            event,
            LoadMessage::Live {
                event: crate::live_sync::LiveEvent::ItemsChanged {
                    item_id: Some(1),
                    ..
                }
            }
        ));
        app.live_sync.take().unwrap().shutdown().await;
        server.await.expect("local live-sync server should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn live_subscription_and_note_reconciliation_follow_selected_list() {
        let (api, requests) = api_with_responses(vec![
            json!([{"id": 1, "list_id": 1, "text": "Refreshed"}]).to_string(),
            json!({"id": 1, "list_type": "note", "note_delta": "[{\"insert\":\"Remote\\n\"}]", "note_version": 2}).to_string(),
        ]).await;
        let mut app = App::new(api);
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        let (client, mut events) = crate::live_sync::LiveSyncClient::spawn(
            "https://kramli.test",
            "kramli_test",
            Vec::new(),
        )
        .unwrap();
        app.live_sync = Some(client);

        app.subscribe_to_selected_list();
        assert_eq!(app.live_subscription, Some(1));
        app.apply_live_event(
            crate::live_sync::parse_socket_io_event(r#"["future:event",{"list_id":99}]"#).unwrap(),
        );
        assert_eq!(
            events.try_recv().ok().and_then(|event| match event {
                crate::live_sync::LiveEvent::Disconnected { reason } => Some(reason),
                _ => None,
            }),
            None,
            "an unrelated live event must not invent a transport failure"
        );

        app.live_refresh_after = Instant::now().checked_sub(Duration::from_millis(1));
        app.flush_live_refreshes();
        let Some(LoadMessage::Items { result, .. }) = app.rx.recv().await else {
            panic!("item refresh should be requested after reconciliation");
        };
        assert_eq!(result.unwrap()[0].text, "Refreshed");

        app.lists[0].list_type = Some("note".into());
        app.live_refresh_after = Instant::now().checked_sub(Duration::from_millis(1));
        app.flush_live_refreshes();
        let Some(LoadMessage::NoteDetail { result, .. }) = app.rx.recv().await else {
            panic!("note refresh should be requested after reconciliation");
        };
        assert_eq!(result.unwrap()["note_version"], 2);
        assert_eq!(requests.await.unwrap().len(), 2);
        app.live_sync.take().unwrap().shutdown().await;
    }

    #[kramli_test_macros::test]
    fn note_and_selection_guards_keep_navigation_safe_without_content() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.detail_scroll = 2;
        app.scroll_note_detail(-1);
        assert_eq!(app.detail_scroll, 1);
        app.scroll_note_detail(1);
        assert_eq!(app.detail_scroll, 2);
        app.scroll_note_detail(0);
        assert_eq!(app.detail_scroll, 2);

        app.open_note_editor().unwrap();
        assert!(app.note_editor.is_none());
        assert!(!app.move_visible_list_selection(1));
        app.detail_scroll = 0;
        app.scroll_active(1);
        assert_eq!(app.detail_scroll, 0);

        assert_eq!(
            navigation_action_for_key(KeyCode::Char('L')),
            NavigationAction::SwitchMode(ViewMode::Lists)
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn inline_image_errors_are_visible_and_clear_pending_state() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "No attachment")];
        app.set_inline_images_enabled(true);

        app.refresh_selected_image_background();
        assert!(app.pending_detail_image.is_none());
        assert!(app.detail_image_note.is_none());
        app.open_selected_image_background().unwrap();
        assert_eq!(app.status, Some(format!("{} —", tr("label-image"))));

        app.items[0].image_url = Some("http://127.0.0.1:9/blocked.png".into());
        app.pending_detail_image = Some("previous.png".into());
        app.refresh_selected_image_background();
        assert_eq!(
            app.pending_detail_image.as_deref(),
            Some("http://127.0.0.1:9/blocked.png")
        );
        app.items[0].image_url = None;
        app.items[0].notes = Some("![receipt](data:image/png;base64,AAAA)".into());
        app.refresh_selected_image_background();
        assert!(app.pending_detail_image.is_none());
        assert!(app.detail_image_note.is_none());

        app.items.clear();
        app.pending_detail_image = Some("orphaned.png".into());
        app.refresh_selected_image_background();
        assert!(app.pending_detail_image.is_none());
        assert!(!app.has_pending_images());
        app.refresh_image_workers();
    }

    #[kramli_test_macros::tokio_test]
    async fn navigation_covers_filtered_items_notes_and_calendar_fallbacks() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_list()];
        app.items = vec![sample_item(1, "Milk"), sample_item(2, "Bread")];
        app.item_filter = "bread".into();
        app.focus = FocusPane::Items;
        app.detail_scroll = 4;
        assert!(app
            .move_selected_item_by_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), -1)
            .await
            .unwrap());
        assert_eq!(app.selected_item, 1);
        assert!(!app
            .move_selected_item_by_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), 1)
            .await
            .unwrap());
        assert_eq!(
            app.selected_item, 1,
            "a single visible match wraps to itself"
        );

        app.items.clear();
        assert!(!app.select_visible_edge_item(false));
        assert!(!app
            .move_selected_item_by_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), 1)
            .await
            .unwrap());

        app.lists[0].list_type = Some("note".into());
        app.detail_scroll = 1;
        app.scroll_active(-1);
        assert_eq!(app.detail_scroll, 0);
        app.scroll_active(1);
        assert_eq!(app.detail_scroll, 1);

        app.lists[0].list_type = Some("tasks".into());
        app.mode = ViewMode::Calendar;
        app.focus = FocusPane::Items;
        let selected_date = app.calendar_selected_date.unwrap_or_else(today_utc);
        app.move_horizontal_or_focus(1, FocusPane::Lists);
        assert_eq!(
            app.calendar_selected_date,
            Some(shifted_date(selected_date, 1))
        );
        app.move_horizontal_or_focus(-1, FocusPane::Lists);
        assert_eq!(app.calendar_selected_date, Some(selected_date));
        assert_eq!(app.focus, FocusPane::Items);

        assert!(!app.move_selected_item_calendar_hours(1).await.unwrap());
    }

    #[kramli_test_macros::tokio_test]
    async fn rendering_reports_image_metadata_and_empty_states() {
        let mut app = test_app();
        app.beta_consent_pending = false;
        app.lists = vec![test_shopping_list(1, "Groceries", None, None, None, false)];
        app.lists[0].item_count = Some(3);
        app.lists[0].done_count = Some(2);
        let mut item = sample_item(1, "Photo");
        item.attachments = Some(vec![Attachment {
            id: 1,
            filename: Some("receipt.png".into()),
            original_filename: None,
            mime_type: Some("image/png".into()),
            file_size: None,
            url: Some("/receipt.png".into()),
            position: None,
            sensitive: None,
            context: None,
            alt_text: None,
        }]);
        app.items = vec![item];
        app.mode = ViewMode::List;
        app.focus = FocusPane::Items;

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(140, 40)).unwrap();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        let rendered = terminal_text(&terminal);
        assert!(rendered.contains("1/3"));
        assert!(rendered.contains("Photo"));
        assert!(rendered.contains(&tr("tui-image-state-available")));

        app.items.clear();
        terminal.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        assert!(terminal_text(&terminal).contains(&tr("output-no-items")));

        app.mode = ViewMode::Lists;
        app.focus = FocusPane::Lists;
        let mut narrow = Terminal::new(ratatui::backend::TestBackend::new(70, 24)).unwrap();
        app.content_mode = ViewMode::Kanban;
        narrow.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        assert_eq!(app.mode, ViewMode::Lists);
        let mut wide = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        wide.draw(|frame| draw_ui(frame, &mut app)).unwrap();
        assert_eq!(app.mode, ViewMode::Kanban);
    }

    #[kramli_test_macros::test]
    fn list_json_merging_applies_list_panel_data_without_resetting_unknown_fields() {
        let mut list = test_list();
        merge_list_json(
            &mut list,
            &json!({
                "name": "Updated groceries",
                "icon": "basket",
                "color": "#abcdef",
                "view_mode": "board",
                "folder_id": 4,
                "folder_name": "Home",
                "archived": true,
                "archive_mode": "until_activity",
                "states": [{"name": "Open", "is_done": false}],
                "list_type": "note"
            }),
        );
        assert_eq!(list.name, "Updated groceries");
        assert_eq!(list.icon.as_deref(), Some("basket"));
        assert_eq!(list.color.as_deref(), Some("#abcdef"));
        assert_eq!(list.view_mode.as_deref(), Some("board"));
        assert_eq!(list.folder_id, Some(4));
        assert_eq!(list.folder_name.as_deref(), Some("Home"));
        assert_eq!(list.archived, Some(true));
        assert_eq!(list.archive_mode.as_deref(), Some("until_activity"));
        assert_eq!(list.states.as_ref().unwrap().len(), 1);
        assert!(list.is_note());
        merge_list_json(&mut list, &Value::Null);
        merge_list_json(&mut list, &json!([]));
        assert_eq!(list.name, "Updated groceries");
    }
}
