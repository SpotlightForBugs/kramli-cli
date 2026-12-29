use std::collections::HashMap;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::calendar::{fetch_calendar_range, RangeInput};
use crate::calendar_events::{days_between, CalendarEvent, ScheduleMove};
use crate::i18n::{current_locale, tr, tr_args};

use super::interaction::fit_display_cell;
use super::operations::OperationResult;
use super::*;

pub(crate) type CalendarRangeData = crate::calendar_events::CalendarRange;

const MIN_WEEK_COLUMN_WIDTH: u16 = 15;
const TIME_GUTTER_WIDTH: u16 = 6;
const FIRST_TIME_SLOT: u16 = 0;
const LAST_TIME_SLOT: u16 = 23 * 60 + 30;
pub(crate) const WORKDAY_SCROLL: u16 = 6 * 60 / SLOT_MINUTES;
const MINI_MONTH_WEEKDAY_WIDTH: u16 = 3;
const MINI_MONTH_ROW_HEIGHT: u16 = 2;
const WEEK_MINI_MONTH_WIDTH: u16 = MONTH_NAVIGATOR_WIDTH + 2;
const WEEK_MINI_MONTH_HEIGHT: u16 = 3 + 6 * MINI_MONTH_ROW_HEIGHT;
const WEEK_ALL_DAY_HEIGHT: u16 = 3;
const WEEK_OVERLAY_LANES_HEIGHT: u16 = 3;
const WEEK_DEADLINE_HEIGHT: u16 = 2;
const SLOT_MINUTES: u16 = 30;
const MONTH_NAVIGATOR_WIDTH: u16 = 27;
const EVENT_BG: Color = Color::Rgb(24, 66, 91);
const EVENT_SELECTED_BG: Color = Color::Rgb(42, 112, 143);
const EVENT_FOCUS_BG: Color = Color::Rgb(91, 69, 36);
const EVENT_READ_ONLY_BG: Color = Color::Rgb(46, 53, 65);
const CALENDAR_TODAY: Color = Color::Rgb(126, 200, 255);
const CALENDAR_WEEKEND: Color = Color::Rgb(198, 146, 255);
const CALENDAR_OUTSIDE: Color = Color::Rgb(105, 119, 133);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum CalendarViewKind {
    #[default]
    Week,
    Month,
    Day,
}

impl CalendarViewKind {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Week => Self::Month,
            Self::Month => Self::Day,
            Self::Day => Self::Week,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) enum CalendarScope {
    #[default]
    SelectedList,
    Unified,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CalendarRequestIdentity {
    pub(crate) generation: u64,
    pub(crate) scope: CalendarScope,
    pub(crate) list_id: Option<i64>,
    pub(crate) start: String,
    pub(crate) end: String,
    pub(crate) include_done: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct CalendarState {
    pub(crate) view: CalendarViewKind,
    pub(crate) scope: CalendarScope,
    pub(crate) selected_date: Option<SimpleDate>,
    pub(crate) visible_month: Option<SimpleDate>,
    pub(crate) selected_event_id: Option<String>,
    pub(crate) time_scroll: u16,
    pub(crate) agenda_scroll: usize,
    pub(crate) range: Option<CalendarRangeData>,
    pub(crate) range_cache: HashMap<String, CalendarRangeData>,
    pub(crate) loading: Option<CalendarRequestIdentity>,
    pub(crate) refresh_after_load: bool,
    pub(crate) requested: Option<CalendarRequestIdentity>,
    pub(crate) generation: u64,
    pub(crate) error: Option<String>,
    pub(crate) pending_series_move: Option<PendingSeriesMove>,
    pub(crate) last_click: Option<(String, Instant)>,
}

impl Default for CalendarState {
    fn default() -> Self {
        Self {
            view: CalendarViewKind::default(),
            scope: CalendarScope::default(),
            selected_date: None,
            visible_month: None,
            selected_event_id: None,
            time_scroll: WORKDAY_SCROLL,
            agenda_scroll: 0,
            range: None,
            range_cache: HashMap::new(),
            loading: None,
            refresh_after_load: false,
            requested: None,
            generation: 0,
            error: None,
            pending_series_move: None,
            last_click: None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PendingSeriesMove {
    pub(crate) event: CalendarEvent,
    pub(crate) target_date: SimpleDate,
    pub(crate) target_time: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum CalendarHit {
    Date {
        date: SimpleDate,
        rect: Rect,
    },
    Event {
        event_id: String,
        date: SimpleDate,
        rect: Rect,
    },
    TimeSlot {
        date: SimpleDate,
        minutes: u16,
        rect: Rect,
    },
    View(CalendarViewKind, Rect),
    Scope(CalendarScope, Rect),
    Today(Rect),
    Previous(Rect),
    Next(Rect),
    More {
        date: SimpleDate,
        rect: Rect,
    },
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CalendarLayout {
    pub(crate) hits: Vec<CalendarHit>,
    pub(crate) title: String,
    pub(crate) area: Rect,
    week: bool,
    mini_month: Option<Rect>,
    time_scroll: u16,
    time_body_y: u16,
    visible_slots: u16,
    agenda_start: usize,
    agenda_visible: usize,
}

impl CalendarLayout {
    pub(crate) fn hit(&self, column: u16, row: u16) -> Option<&CalendarHit> {
        self.hits.iter().rev().find(|hit| {
            let rect = match hit {
                CalendarHit::Date { rect, .. }
                | CalendarHit::Event { rect, .. }
                | CalendarHit::TimeSlot { rect, .. }
                | CalendarHit::More { rect, .. } => *rect,
                CalendarHit::View(_, rect)
                | CalendarHit::Scope(_, rect)
                | CalendarHit::Today(rect)
                | CalendarHit::Previous(rect)
                | CalendarHit::Next(rect) => *rect,
            };
            rect_contains(rect, column, row)
        })
    }
}

impl App {
    pub(crate) fn calendar_today(&self) -> SimpleDate {
        self.calendar_view
            .range
            .as_ref()
            .and_then(|range| range.today.as_deref())
            .and_then(parse_iso_date)
            .unwrap_or_else(today_utc)
    }

    pub(crate) fn calendar_selected_or_today(&self) -> SimpleDate {
        self.calendar_view
            .selected_date
            .unwrap_or_else(|| self.calendar_today())
    }

    pub(crate) fn calendar_range_bounds(&self) -> (SimpleDate, SimpleDate) {
        let anchor = self.calendar_selected_or_today();
        let first_weekday = calendar_first_weekday();
        match self.calendar_view.view {
            CalendarViewKind::Week => {
                let start = start_of_week(anchor, first_weekday);
                (shifted_date(start, -7), shifted_date(start, 20))
            }
            CalendarViewKind::Month => {
                let start = month_grid_start(anchor, first_weekday);
                (start, shifted_date(start, 41))
            }
            CalendarViewKind::Day => (shifted_date(anchor, -2), shifted_date(anchor, 9)),
        }
    }

    pub(crate) fn ensure_calendar_range(&mut self, force: bool) {
        if !matches!(self.mode, ViewMode::Calendar | ViewMode::UnifiedCalendar) {
            return;
        }
        let (start, end) = self.calendar_range_bounds();
        let scope = self.calendar_view.scope;
        let list_id = match scope {
            CalendarScope::SelectedList => self.selected_list_id(),
            CalendarScope::Unified => None,
        };
        if scope == CalendarScope::SelectedList && list_id.is_none() {
            self.calendar_view.range = None;
            self.calendar_view.requested = None;
            self.calendar_view.loading = None;
            self.calendar_view.error = None;
            return;
        }
        if scope == CalendarScope::SelectedList
            && self.selected_list().is_some_and(ShoppingList::is_note)
        {
            self.calendar_view.range = None;
            self.calendar_view.requested = None;
            self.calendar_view.loading = None;
            self.calendar_view.error = None;
            return;
        }
        let include_done = !self.item_filter.trim().is_empty();
        let cache_key = calendar_cache_key(
            scope,
            list_id,
            &format_iso_date(start),
            &format_iso_date(end),
            include_done,
        );
        let request = CalendarRequestIdentity {
            generation: 0,
            scope,
            list_id,
            start: format_iso_date(start),
            end: format_iso_date(end),
            include_done,
        };
        let same_request = self
            .calendar_view
            .requested
            .as_ref()
            .is_some_and(|current| calendar_request_matches(current, &request));
        if !force {
            if let Some(range) = self.calendar_view.range_cache.get(&cache_key).cloned() {
                self.calendar_view.range = Some(range);
                self.ensure_calendar_selection();
                if same_request && self.calendar_view.loading.is_none() {
                    return;
                }
            }
        }
        if self
            .calendar_view
            .loading
            .as_ref()
            .is_some_and(|loading| calendar_request_matches(loading, &request))
        {
            self.calendar_view.refresh_after_load |= force;
            return;
        }
        self.calendar_view.refresh_after_load = false;
        self.calendar_view.generation = self.calendar_view.generation.wrapping_add(1);
        let identity = CalendarRequestIdentity {
            generation: self.calendar_view.generation,
            ..request
        };
        self.calendar_view.requested = Some(identity.clone());
        self.calendar_view.loading = Some(identity.clone());
        if let Some(range) = self.calendar_view.range_cache.get(&cache_key).cloned() {
            self.calendar_view.range = Some(range);
        }
        let api = self.api.clone();
        self.spawn_load(async move {
            let result = fetch_calendar_range(
                &api,
                RangeInput {
                    start: identity.start.clone(),
                    end: identity.end.clone(),
                    list_ids: identity.list_id.map(|id| vec![id]),
                    include_done: Some(identity.include_done),
                    include_feeds: Some(identity.scope == CalendarScope::Unified),
                    include_overdue: identity.scope == CalendarScope::Unified,
                },
            )
            .await
            .and_then(|payload| {
                serde_json::from_value::<CalendarRangeData>(payload).map_err(|error| {
                    tr_args(
                        "api-parse-response-error",
                        &[
                            ("error", error.to_string()),
                            ("body", "[calendar range]".into()),
                        ],
                    )
                })
            });
            LoadMessage::CalendarRange { identity, result }
        });
    }

    pub(crate) fn apply_calendar_range_result(
        &mut self,
        identity: CalendarRequestIdentity,
        mut result: Result<CalendarRangeData, String>,
    ) {
        let Some(loading) = self.calendar_view.loading.as_ref() else {
            return;
        };
        if loading.generation != identity.generation
            || !calendar_request_matches(loading, &identity)
        {
            return;
        }
        self.calendar_view.loading = None;
        let refresh = std::mem::take(&mut self.calendar_view.refresh_after_load);
        match result {
            Ok(ref mut range) => {
                let mut ids = std::collections::HashSet::new();
                range.events.retain(|event| ids.insert(event.id.clone()));
                let cache_key = calendar_cache_key(
                    identity.scope,
                    identity.list_id,
                    &identity.start,
                    &identity.end,
                    identity.include_done,
                );
                self.calendar_view.range = Some(range.clone());
                self.calendar_view
                    .range_cache
                    .insert(cache_key, range.clone());
                self.calendar_view.error = None;
                self.ensure_calendar_selection();
                self.mark_cache_dirty();
            }
            Err(error) => {
                self.calendar_view.error = Some(error);
            }
        }
        if refresh {
            self.ensure_calendar_range(true);
        }
    }

    pub(crate) fn ensure_calendar_selection(&mut self) {
        if self.calendar_view.selected_date.is_none() {
            self.calendar_view.selected_date = Some(self.calendar_today());
        }
        if self.calendar_view.visible_month.is_none() {
            self.calendar_view.visible_month =
                Some(start_of_month(self.calendar_selected_or_today()));
        }
        let selected_date = self.calendar_selected_or_today();
        let Some(range) = self.calendar_view.range.as_ref() else {
            return;
        };
        if self
            .calendar_view
            .selected_event_id
            .as_ref()
            .is_some_and(|id| !range.events.iter().any(|event| &event.id == id))
        {
            self.calendar_view.selected_event_id = None;
        }
        if self.calendar_view.selected_event_id.is_none() {
            self.calendar_view.selected_event_id = range
                .events
                .iter()
                .find(|event| parse_iso_date(&event.date) == Some(selected_date))
                .map(|event| event.id.clone());
        }
    }

    pub(crate) fn selected_calendar_event(&self) -> Option<&CalendarEvent> {
        self.calendar_view
            .selected_event_id
            .as_deref()
            .and_then(|id| {
                self.calendar_view
                    .range
                    .as_ref()?
                    .events
                    .iter()
                    .find(|event| event.id == id)
            })
    }

    fn calendar_event_can_edit(&self, event: &CalendarEvent) -> bool {
        event.can_edit_task()
            && self.calendar_view.range.as_ref().is_none_or(|range| {
                event.list_id.is_none_or(|list_id| {
                    !range.sources.iter().any(|source| source.kind == "list")
                        || range.sources.iter().any(|source| {
                            source.kind == "list"
                                && source.list_id == Some(list_id)
                                && source.can_edit
                        })
                })
            })
    }

    pub(crate) fn set_calendar_date(&mut self, date: SimpleDate, ensure: bool) {
        self.calendar_view.selected_date = Some(date);
        self.calendar_view.visible_month = Some(start_of_month(date));
        self.calendar_view.agenda_scroll = 0;
        self.clear_calendar_drag_state();
        if ensure {
            self.ensure_calendar_range(false);
        }
    }

    pub(crate) fn move_calendar_period(&mut self, delta: i32) {
        let next = if self.calendar_view.view == CalendarViewKind::Month {
            shifted_month(self.calendar_selected_or_today(), delta)
        } else {
            let step = if self.calendar_view.view == CalendarViewKind::Week {
                7
            } else {
                1
            };
            shifted_date(self.calendar_selected_or_today(), i64::from(delta * step))
        };
        self.set_calendar_date(next, true);
    }

    fn reset_calendar_scroll(&mut self) {
        self.calendar_view.time_scroll = WORKDAY_SCROLL;
        self.calendar_view.agenda_scroll = 0;
    }

    fn calendar_week_area(&self, area: Rect) -> Rect {
        if self.calendar_view.view == CalendarViewKind::Week
            && area.width >= TIME_GUTTER_WIDTH + 7 * MIN_WEEK_COLUMN_WIDTH + WEEK_MINI_MONTH_WIDTH
            && area.height >= WEEK_MINI_MONTH_HEIGHT
        {
            Rect::new(
                area.x + WEEK_MINI_MONTH_WIDTH + 1,
                area.y,
                area.width.saturating_sub(WEEK_MINI_MONTH_WIDTH + 1),
                area.height,
            )
        } else {
            area
        }
    }

    fn max_calendar_time_scroll(&self, area: Rect) -> u16 {
        let week = self.calendar_week_area(area);
        let visible_slots = week
            .height
            .saturating_sub(
                2 + WEEK_ALL_DAY_HEIGHT + WEEK_OVERLAY_LANES_HEIGHT + WEEK_DEADLINE_HEIGHT,
            )
            .max(1);
        ((LAST_TIME_SLOT - FIRST_TIME_SLOT) / SLOT_MINUTES + 1).saturating_sub(visible_slots)
    }

    pub(crate) fn cycle_calendar_view(&mut self) {
        self.calendar_view.view = self.calendar_view.view.next();
        self.reset_calendar_scroll();
        self.ensure_calendar_range(false);
    }

    pub(crate) fn toggle_calendar_scope(&mut self) {
        if self.mode == ViewMode::UnifiedCalendar {
            self.switch_mode(self.content_mode);
            return;
        }
        self.calendar_view.scope = match self.calendar_view.scope {
            CalendarScope::SelectedList => CalendarScope::Unified,
            CalendarScope::Unified => CalendarScope::SelectedList,
        };
        self.calendar_view.selected_event_id = None;
        self.calendar_view.error = None;
        self.ensure_calendar_range(false);
    }

    pub(crate) fn calendar_go_today(&mut self) {
        self.set_calendar_date(self.calendar_today(), true);
    }

    pub(crate) fn calendar_select_event(&mut self, event_id: &str) {
        let Some(event) = self
            .calendar_view
            .range
            .as_ref()
            .and_then(|range| range.events.iter().find(|event| event.id == event_id))
            .cloned()
        else {
            return;
        };
        self.calendar_view.selected_event_id = Some(event.id.clone());
        if let Some(date) = parse_iso_date(&event.date) {
            self.calendar_view.selected_date = Some(date);
            self.calendar_view.visible_month = Some(start_of_month(date));
        }
    }

    pub(crate) fn calendar_destination_list_id(&self) -> Option<i64> {
        if self.calendar_view.scope == CalendarScope::Unified {
            self.calendar_view.range.as_ref().and_then(|range| {
                range
                    .personal_list_id
                    .filter(|personal_id| {
                        !range.sources.iter().any(|source| source.kind == "list")
                            || range.sources.iter().any(|source| {
                                source.list_id == Some(*personal_id) && source.can_edit
                            })
                    })
                    .or_else(|| {
                        range.sources.iter().find_map(|source| {
                            (source.personal && source.can_edit).then_some(source.list_id)?
                        })
                    })
            })
        } else {
            self.selected_list_id()
        }
    }

    pub(crate) fn cycle_calendar_event(&mut self, delta: isize) {
        let selected_id = {
            let Some(range) = self.calendar_view.range.as_ref() else {
                return;
            };
            let date = self.calendar_selected_or_today();
            let events: Vec<&CalendarEvent> = range
                .events
                .iter()
                .filter(|event| parse_iso_date(&event.date) == Some(date))
                .collect();
            if events.is_empty() {
                return;
            }
            let position = self
                .calendar_view
                .selected_event_id
                .as_deref()
                .and_then(|id| events.iter().position(|event| event.id == id))
                .unwrap_or(0);
            events[wrapped_index(position, delta, events.len())]
                .id
                .clone()
        };
        self.calendar_select_event(&selected_id);
        self.scroll_calendar_to_event(&selected_id, false);
    }

    pub(crate) fn open_calendar_event(&mut self) -> Result<(), String> {
        let Some(event) = self.selected_calendar_event().cloned() else {
            self.status = Some(tr("calendar-no-events"));
            return Ok(());
        };
        if event.kind == "focus" {
            if let Some(session_id) = event.focus_id.filter(|id| *id > 0) {
                self.loading_focus_session = Some(event.id.clone());
                self.status = Some(tr("tui-focus-loading"));
                let api = self.api.clone();
                let event_id = event.id.clone();
                let date = event.date.clone();
                self.spawn_load(async move {
                    let result = api
                        .get_query::<Value>(
                            "/focus/sessions",
                            &[("from", date.as_str()), ("to", date.as_str())],
                        )
                        .await
                        .and_then(|payload| {
                            payload
                                .get("sessions")
                                .and_then(Value::as_array)
                                .and_then(|sessions| {
                                    sessions.iter().find(|session| {
                                        session.get("id").and_then(Value::as_i64)
                                            == Some(session_id)
                                    })
                                })
                                .cloned()
                                .ok_or_else(|| tr("calendar-no-events"))
                        });
                    LoadMessage::FocusSessionDetail { event_id, result }
                });
            } else {
                self.status = Some(tr("tui-calendar-read-only"));
            }
            return Ok(());
        }
        if !self.calendar_event_can_edit(&event) {
            self.status = Some(tr("tui-calendar-read-only"));
            return Ok(());
        }
        if let Some(list_id) = event.list_id {
            if self.selected_list_id() != Some(list_id) {
                self.open_list_from_preview(list_id, event.item_id);
                self.status = Some(tr("tui-calendar-open-item"));
                return Ok(());
            }
            if self
                .items
                .iter()
                .position(|item| Some(item.id) == event.item_id)
                .is_some_and(|index| {
                    self.selected_item = index;
                    true
                })
            {
                return self.open_editor();
            }
        }
        self.status = Some(tr("tui-calendar-open-item"));
        Ok(())
    }

    pub(crate) fn calendar_schedule_move(
        &mut self,
        target_date: SimpleDate,
        target_time: Option<String>,
        series_scope: &str,
    ) {
        let Some(event) = self.selected_calendar_event().cloned() else {
            return;
        };
        if !self.calendar_event_can_edit(&event) {
            self.status = Some(tr("tui-calendar-read-only"));
            return;
        }
        let Some(item_id) = event.item_id else {
            return;
        };
        let schedule_move = ScheduleMove::from_event(
            &event,
            format_iso_date(target_date),
            target_time,
            series_scope.to_string(),
        );
        let body = schedule_move.body();
        let api = self.api.clone();
        self.spawn_operation(None, async move {
            let result = crate::calendar::update_calendar_item_schedule(&api, item_id, body).await;
            OperationResult::CalendarScheduleUpdated { item_id, result }
        });
        self.status = Some(tr("tui-saving"));
    }

    pub(crate) fn apply_calendar_schedule_updated(&mut self, item_id: i64, updated: Value) {
        let returned_id = updated.get("id").and_then(Value::as_i64).unwrap_or(item_id);
        if returned_id != item_id {
            if let Some(parent) = self.items.iter().find(|item| item.id == item_id).cloned() {
                let mut detached = parent.clone();
                merge_schedule_response(&mut detached, &updated);
                detached.id = returned_id;
                detached.repeat_type = None;
                detached.repeat_days = None;
                detached.repeat_interval_value = None;
                detached.repeat_interval_unit = None;
                detached.repeat_cron = None;
                detached.repeat_label = None;
                detached.repeat_start_date = None;
                detached.repeat_end_date = None;
                if !self.items.iter().any(|item| item.id == returned_id) {
                    self.items.push(detached);
                }
            }
        }
        if let Some(item) = self.items.iter_mut().find(|item| item.id == returned_id) {
            merge_schedule_response(item, &updated);
        }
        if let Some(list_id) = self.selected_list_id() {
            self.items_cache.insert(list_id, self.items.clone());
        }
        // The slim response contains schedule fields only. Do not rewrite
        // recurring or detached event identities; the next range is canonical.
        self.calendar_view.range_cache.clear();
        self.calendar_view.selected_event_id = None;
        self.mark_cache_dirty();
        self.set_status_text(tr("cli-calendar-schedule-updated"));
        self.invalidate_item_link_previews(item_id);
        self.invalidate_item_link_previews(returned_id);
        self.reload_items_force_background();
    }

    pub(crate) fn request_calendar_move(&mut self, date: SimpleDate, time: Option<String>) {
        let Some(event) = self.selected_calendar_event().cloned() else {
            return;
        };
        if !self.calendar_event_can_edit(&event) {
            self.status = Some(tr("tui-calendar-read-only"));
            return;
        }
        if event.is_recurring() {
            self.calendar_view.pending_series_move = Some(PendingSeriesMove {
                event,
                target_date: date,
                target_time: time,
            });
            return;
        }
        self.calendar_schedule_move(date, time, "series");
    }

    pub(crate) fn confirm_calendar_series_move(&mut self, scope: &str) {
        let Some(pending) = self.calendar_view.pending_series_move.take() else {
            return;
        };
        self.calendar_view.selected_event_id = Some(pending.event.id.clone());
        self.calendar_schedule_move(pending.target_date, pending.target_time, scope);
    }

    pub(crate) fn handle_calendar_series_move_key(&mut self, key: KeyEvent) -> bool {
        if self.calendar_view.pending_series_move.is_none() {
            return false;
        }
        match key.code {
            KeyCode::Char('1') => self.confirm_calendar_series_move("one"),
            KeyCode::Char('2') => self.confirm_calendar_series_move("series"),
            KeyCode::Esc => self.calendar_view.pending_series_move = None,
            _ => {}
        }
        true
    }

    pub(crate) fn calendar_mouse(&mut self, mouse: MouseEvent, area: Rect) -> Result<(), String> {
        let layout = self.calendar_workspace_layout(area);
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            let delta: i16 = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                -1
            } else {
                1
            };
            if self.calendar_view.view == CalendarViewKind::Week
                && self
                    .calendar_week_area(layout.area)
                    .contains(Position::new(mouse.column, mouse.row))
            {
                let max = self.max_calendar_time_scroll(layout.area);
                self.calendar_view.time_scroll = self
                    .calendar_view
                    .time_scroll
                    .saturating_add_signed(delta)
                    .min(max);
            } else {
                let max = self.max_calendar_agenda_scroll(layout.area);
                self.calendar_view.agenda_scroll = self
                    .calendar_view
                    .agenda_scroll
                    .saturating_add_signed(delta.into())
                    .min(max);
            }
            return Ok(());
        }
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return Ok(());
        }
        let Some(hit) = layout.hit(mouse.column, mouse.row).cloned() else {
            return Ok(());
        };
        match hit {
            CalendarHit::Date { date, .. } => self.set_calendar_date(date, true),
            CalendarHit::Event { event_id, date, .. } => {
                let double_click =
                    self.calendar_view
                        .last_click
                        .as_ref()
                        .is_some_and(|(id, when)| {
                            id == &event_id && when.elapsed() < Duration::from_millis(450)
                        });
                self.calendar_select_event(&event_id);
                if double_click {
                    self.open_calendar_event()?;
                    self.calendar_view.last_click = None;
                } else {
                    self.calendar_view.last_click = Some((event_id, Instant::now()));
                }
                let _ = date;
            }
            CalendarHit::TimeSlot { date, minutes, .. } => {
                if let Some(event_id) = self
                    .selected_calendar_event()
                    .filter(|event| {
                        self.calendar_event_can_edit(event)
                            && parse_iso_date(&event.date) == Some(date)
                            && event.kind != "focus"
                    })
                    .map(|event| event.id.clone())
                {
                    self.calendar_select_event(&event_id);
                    self.request_calendar_move(date, Some(format_minutes(minutes)));
                } else {
                    self.set_calendar_date(date, false);
                }
            }
            CalendarHit::View(view, _) => {
                self.calendar_view.view = view;
                self.reset_calendar_scroll();
                self.ensure_calendar_range(false);
            }
            CalendarHit::Scope(scope, _) => {
                if self.calendar_view.scope != scope {
                    self.toggle_calendar_scope();
                }
            }
            CalendarHit::Today(_) => self.calendar_go_today(),
            CalendarHit::Previous(_) => self.move_calendar_period(-1),
            CalendarHit::Next(_) => self.move_calendar_period(1),
            CalendarHit::More { date, .. } => {
                self.calendar_view.view = CalendarViewKind::Day;
                self.set_calendar_date(date, true);
            }
        }
        Ok(())
    }

    pub(crate) fn calendar_workspace_layout(&self, area: Rect) -> CalendarLayout {
        let mut layout = CalendarLayout {
            title: self.calendar_title(),
            area,
            ..CalendarLayout::default()
        };
        if area.width < 2 || area.height < 3 {
            return layout;
        }
        let content = area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        if content.width == 0 || content.height == 0 {
            return layout;
        }
        let controls_height: u16 = 2;
        let body = Rect::new(
            content.x,
            content.y + controls_height,
            content.width,
            content.height.saturating_sub(controls_height),
        );
        self.build_calendar_controls(content, &mut layout);
        let narrow = body.width < TIME_GUTTER_WIDTH + 3 * MIN_WEEK_COLUMN_WIDTH || body.height < 12;
        if narrow || self.calendar_view.view == CalendarViewKind::Day {
            self.build_day_agenda(body, &mut layout);
        } else {
            match self.calendar_view.view {
                CalendarViewKind::Week => self.build_week_grid(body, &mut layout),
                CalendarViewKind::Month => self.build_month_grid(body, &mut layout),
                CalendarViewKind::Day => unreachable!(),
            }
        }
        layout
    }

    fn calendar_title(&self) -> String {
        let scope = match self.calendar_view.scope {
            CalendarScope::SelectedList => self.selected_list_display_name(),
            CalendarScope::Unified => tr("tui-calendar-unified"),
        };
        format!("{} · {}", tr("view-calendar"), scope)
    }

    fn build_calendar_controls(&self, area: Rect, layout: &mut CalendarLayout) {
        let controls = calendar_control_layout(self, area);
        for (hit, _) in controls {
            layout.hits.push(hit);
        }
    }

    fn calendar_period_title(&self) -> String {
        let date = self.calendar_selected_or_today();
        match self.calendar_view.view {
            CalendarViewKind::Week => {
                let start = start_of_week(date, calendar_first_weekday());
                let end = shifted_date(start, 6);
                format!("{} – {}", format_short_date(start), format_short_date(end))
            }
            CalendarViewKind::Month => tr_args(
                "tui-calendar-month-title",
                &[
                    ("month", month_name(date.month)),
                    ("year", date.year.to_string()),
                ],
            ),
            CalendarViewKind::Day => format_full_date(date),
        }
    }

    fn build_week_grid(&self, area: Rect, layout: &mut CalendarLayout) {
        let week_area = self.calendar_week_area(area);
        if week_area.x > area.x && week_area.height >= WEEK_MINI_MONTH_HEIGHT {
            let mini = Rect::new(
                area.x,
                area.y,
                MONTH_NAVIGATOR_WIDTH,
                WEEK_MINI_MONTH_HEIGHT,
            );
            self.build_mini_month(mini, layout);
            layout.mini_month = Some(mini);
        }
        let area = week_area;
        let first = start_of_week(self.calendar_selected_or_today(), calendar_first_weekday());
        let columns = week_columns(
            area.x + TIME_GUTTER_WIDTH,
            area.width.saturating_sub(TIME_GUTTER_WIDTH),
            7,
        );
        let header_y = area.y;
        let all_day_y = header_y + 2;
        let span_y = all_day_y + WEEK_ALL_DAY_HEIGHT;
        let deadline_y = span_y + WEEK_OVERLAY_LANES_HEIGHT;
        let body_y = deadline_y + WEEK_DEADLINE_HEIGHT;
        let visible_slots = area.height.saturating_sub(body_y - area.y).max(1);
        let max_scroll =
            ((LAST_TIME_SLOT - FIRST_TIME_SLOT) / SLOT_MINUTES + 1).saturating_sub(visible_slots);
        let scroll = self.calendar_view.time_scroll.min(max_scroll);
        layout.week = true;
        layout.time_scroll = scroll;
        layout.time_body_y = body_y;
        layout.visible_slots = visible_slots;
        for (index, rect) in columns.iter().enumerate() {
            let date = shifted_date(first, index as i64);
            layout.hits.push(CalendarHit::Date {
                date,
                rect: Rect::new(rect.x, header_y, rect.width, 2),
            });
            for row in 0..WEEK_ALL_DAY_HEIGHT {
                let y = all_day_y + row;
                if let Some(event) = self.all_day_event_at(date, row as usize) {
                    layout.hits.push(CalendarHit::Event {
                        event_id: event.id.clone(),
                        date,
                        rect: Rect::new(rect.x, y, rect.width, 1),
                    });
                } else {
                    layout.hits.push(CalendarHit::Date {
                        date,
                        rect: Rect::new(rect.x, y, rect.width, 1),
                    });
                }
            }
        }
        for block in self.week_span_blocks(span_y, &columns) {
            layout.hits.push(CalendarHit::Event {
                event_id: block.event.id.clone(),
                date: block.date,
                rect: block.rect,
            });
        }
        for block in self.week_deadline_blocks(deadline_y, &columns) {
            layout.hits.push(CalendarHit::Event {
                event_id: block.event.id.clone(),
                date: block.date,
                rect: block.rect,
            });
        }
        for (index, rect) in columns.iter().enumerate() {
            let date = shifted_date(first, index as i64);
            for row in 0..WEEK_DEADLINE_HEIGHT {
                let y = deadline_y + row;
                if !layout.hits.iter().any(|hit| {
                    matches!(hit, CalendarHit::Event { rect: event_rect, .. }
                        if rect_contains(*event_rect, rect.x, y))
                }) {
                    layout.hits.push(CalendarHit::Date {
                        date,
                        rect: Rect::new(rect.x, y, rect.width, 1),
                    });
                }
            }
        }
        for row in 0..visible_slots {
            let minutes = FIRST_TIME_SLOT + (scroll + row) * SLOT_MINUTES;
            for (day_index, rect) in columns.iter().enumerate() {
                let date = shifted_date(first, day_index as i64);
                layout.hits.push(CalendarHit::TimeSlot {
                    date,
                    minutes,
                    rect: Rect::new(rect.x, body_y + row, rect.width, 1),
                });
            }
        }
        for block in self.week_event_blocks(first, body_y, scroll, visible_slots, &columns) {
            layout.hits.push(CalendarHit::Event {
                event_id: block.event.id.clone(),
                date: block.date,
                rect: block.rect,
            });
        }
    }

    fn all_day_event_at(&self, date: SimpleDate, index: usize) -> Option<&CalendarEvent> {
        self.calendar_view
            .range
            .as_ref()?
            .events
            .iter()
            .filter(|event| {
                parse_iso_date(&event.date) == Some(date)
                    && (event.all_day || (event.marker && event.start_minutes().is_none()))
                    && !self.event_is_multi_day(event)
            })
            .nth(index)
    }

    fn event_is_multi_day(&self, event: &CalendarEvent) -> bool {
        event
            .start_date
            .as_deref()
            .zip(event.end_date.as_deref())
            .is_some_and(|(start, end)| days_between(start, end).is_some_and(|days| days > 0))
    }

    fn max_calendar_agenda_scroll(&self, area: Rect) -> usize {
        let content = area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let body = Rect::new(
            content.x,
            content.y + 2,
            content.width,
            content.height.saturating_sub(2),
        );
        self.events_on(self.calendar_selected_or_today())
            .len()
            .saturating_sub(body.height.saturating_sub(u16::from(body.height > 2)) as usize)
    }

    fn scroll_calendar_to_event(&mut self, event_id: &str, reveal: bool) {
        let date = self.calendar_selected_or_today();
        if let Some(index) = self
            .events_on(date)
            .iter()
            .position(|event| event.id == event_id)
        {
            if reveal {
                self.calendar_view.agenda_scroll = index;
            } else {
                let area = self.last_terminal_content_area();
                let layout = self.calendar_workspace_layout(area);
                let visible = layout.agenda_visible.max(1);
                if index < self.calendar_view.agenda_scroll {
                    self.calendar_view.agenda_scroll = index;
                } else if index >= self.calendar_view.agenda_scroll + visible {
                    self.calendar_view.agenda_scroll = index + 1 - visible;
                }
            }
        }
        if self.calendar_view.view == CalendarViewKind::Week {
            if let Some(minutes) = self
                .selected_calendar_event()
                .and_then(CalendarEvent::start_minutes)
            {
                let slot = minutes.saturating_sub(FIRST_TIME_SLOT) / SLOT_MINUTES;
                let area = self.last_terminal_content_area();
                let layout = self.calendar_workspace_layout(area);
                let visible = layout.visible_slots.max(1);
                let first_visible = self.calendar_view.time_scroll;
                if slot < first_visible || slot >= first_visible + visible {
                    self.calendar_view.time_scroll = slot
                        .saturating_sub(visible / 2)
                        .min(self.max_calendar_time_scroll(area));
                }
            }
        }
    }

    fn last_terminal_content_area(&self) -> Rect {
        let area = Rect::new(
            0,
            0,
            self.last_terminal_width.max(20),
            self.last_terminal_height.max(8),
        );
        selected_detail_layout(ui_layout(area, shows_list_mode_tabs(self)).content)[0]
    }

    fn week_span_blocks(&self, y: u16, columns: &[Rect]) -> Vec<EventBlock> {
        let mut blocks = Vec::new();
        let Some(range) = self.calendar_view.range.as_ref() else {
            return blocks;
        };
        for event in &range.events {
            if !self.event_is_multi_day(event) || event.schedule_field() != "planned" {
                continue;
            }
            for (day_index, column) in columns.iter().enumerate() {
                let Some(date) = parse_iso_date(&event.date) else {
                    continue;
                };
                if date
                    != shifted_date(
                        start_of_week(self.calendar_selected_or_today(), calendar_first_weekday()),
                        day_index as i64,
                    )
                {
                    continue;
                }
                let lane = range
                    .events
                    .iter()
                    .filter(|candidate| {
                        self.event_is_multi_day(candidate)
                            && candidate.schedule_field() == "planned"
                            && candidate.date <= event.date
                            && candidate
                                .end_date
                                .as_deref()
                                .is_some_and(|end| end >= event.date.as_str())
                    })
                    .count()
                    .saturating_sub(1);
                if lane < WEEK_OVERLAY_LANES_HEIGHT as usize {
                    blocks.push(EventBlock {
                        event: event.clone(),
                        date,
                        rect: Rect::new(column.x, y + lane as u16, column.width, 1),
                    });
                }
            }
        }
        blocks
    }

    fn week_deadline_blocks(&self, y: u16, columns: &[Rect]) -> Vec<EventBlock> {
        let mut blocks = Vec::new();
        let Some(range) = self.calendar_view.range.as_ref() else {
            return blocks;
        };
        for (day_index, column) in columns.iter().enumerate() {
            let date = shifted_date(
                start_of_week(self.calendar_selected_or_today(), calendar_first_weekday()),
                day_index as i64,
            );
            let mut events: Vec<&CalendarEvent> = range
                .events
                .iter()
                .filter(|event| {
                    parse_iso_date(&event.date) == Some(date)
                        && event.marker
                        && event.start_minutes().is_some()
                })
                .collect();
            events.sort_by_key(|event| event.start_minutes());
            for (index, event) in events
                .into_iter()
                .take(WEEK_DEADLINE_HEIGHT as usize)
                .enumerate()
            {
                blocks.push(EventBlock {
                    event: event.clone(),
                    date,
                    rect: Rect::new(column.x, y + index as u16, column.width, 1),
                });
            }
        }
        blocks
    }

    fn week_event_blocks(
        &self,
        first: SimpleDate,
        body_y: u16,
        scroll: u16,
        visible_slots: u16,
        columns: &[Rect],
    ) -> Vec<EventBlock> {
        let mut blocks = Vec::new();
        let Some(range) = self.calendar_view.range.as_ref() else {
            return blocks;
        };
        for (day_index, column) in columns.iter().enumerate() {
            let date = shifted_date(first, day_index as i64);
            let mut events: Vec<&CalendarEvent> = range
                .events
                .iter()
                .filter(|event| {
                    parse_iso_date(&event.date) == Some(date)
                        && !event.all_day
                        && !event.marker
                        && !self.event_is_multi_day(event)
                        && event.start_minutes().is_some()
                })
                .collect();
            events.sort_by_key(|event| (event.start_minutes().unwrap_or(0), event.end_minutes()));
            let first_visible = scroll * SLOT_MINUTES + FIRST_TIME_SLOT;
            let last_visible = first_visible + visible_slots * SLOT_MINUTES;
            let mut lane_ends: Vec<u16> = Vec::new();
            let mut placements = Vec::new();
            for event in &events {
                let start = event.start_minutes().unwrap_or(FIRST_TIME_SLOT);
                let end = event
                    .end_minutes()
                    .unwrap_or(start.saturating_add(30))
                    .min(24 * 60);
                if end <= first_visible || start >= last_visible {
                    continue;
                }
                let lane = lane_ends
                    .iter()
                    .position(|end_time| *end_time <= start)
                    .unwrap_or_else(|| {
                        lane_ends.push(end);
                        lane_ends.len() - 1
                    });
                lane_ends[lane] = end;
                placements.push((event, lane));
            }
            let lanes = lane_ends.len().max(1) as u16;
            let width = column.width / lanes;
            for (event, lane) in placements {
                if event.end_minutes().unwrap_or(0) <= first_visible
                    || event.start_minutes().unwrap_or(0) >= last_visible
                {
                    continue;
                }
                if lane >= usize::from(column.width) {
                    continue;
                }
                let start = event.start_minutes().unwrap_or(FIRST_TIME_SLOT);
                let end = event
                    .end_minutes()
                    .unwrap_or(start.saturating_add(30))
                    .min(24 * 60);
                let first_slot = start.saturating_sub(FIRST_TIME_SLOT) / SLOT_MINUTES;
                let last_slot =
                    end.saturating_sub(FIRST_TIME_SLOT + SLOT_MINUTES - 1) / SLOT_MINUTES;
                let clipped_first = first_slot.max(scroll);
                let clipped_last = last_slot.min(scroll + visible_slots.saturating_sub(1));
                let y = body_y + clipped_first.saturating_sub(scroll);
                let bottom = body_y + clipped_last.saturating_sub(scroll) + 1;
                let x = column.x + lane as u16 * width;
                let available = (column.x + column.width).saturating_sub(x);
                blocks.push(EventBlock {
                    event: (*event).clone(),
                    date,
                    rect: Rect::new(x, y, width.min(available), bottom.saturating_sub(y).max(1)),
                });
            }
        }
        blocks
    }

    fn build_mini_month(&self, area: Rect, layout: &mut CalendarLayout) {
        let anchor = self.calendar_selected_or_today();
        let first = month_grid_start(anchor, calendar_first_weekday());
        for week in 0..6u16 {
            for weekday in 0..7u16 {
                let date = shifted_date(first, (week * 7 + weekday) as i64);
                layout.hits.push(CalendarHit::Date {
                    date,
                    rect: Rect::new(
                        area.x + weekday * MINI_MONTH_WEEKDAY_WIDTH,
                        area.y + 3 + week * MINI_MONTH_ROW_HEIGHT,
                        MINI_MONTH_WEEKDAY_WIDTH,
                        MINI_MONTH_ROW_HEIGHT,
                    ),
                });
            }
        }
    }

    fn build_month_grid(&self, area: Rect, layout: &mut CalendarLayout) {
        let first = month_grid_start(self.calendar_selected_or_today(), calendar_first_weekday());
        let columns = week_columns(area.x, area.width, 7);
        let rows = (area.height.saturating_sub(1) / 6).max(2);
        let event_rows = rows.saturating_sub(3) as usize;
        for week in 0..6u16 {
            for (weekday, column) in columns.iter().enumerate() {
                let date = shifted_date(first, (week * 7 + weekday as u16) as i64);
                let y = area.y + 1 + week * rows;
                let events = self.events_on(date);
                for (index, event) in events.iter().take(event_rows).enumerate() {
                    layout.hits.push(CalendarHit::Event {
                        event_id: event.id.clone(),
                        date,
                        rect: Rect::new(column.x, y + 2 + index as u16, column.width, 1),
                    });
                }
                let more = events.len() > event_rows;
                layout.hits.push(CalendarHit::Date {
                    date,
                    rect: Rect::new(column.x, y, column.width, rows),
                });
                if more {
                    layout.hits.push(CalendarHit::More {
                        date,
                        rect: Rect::new(column.x, y + rows - 1, column.width, 1),
                    });
                }
            }
        }
    }

    fn build_day_agenda(&self, area: Rect, layout: &mut CalendarLayout) {
        let date = self.calendar_selected_or_today();
        layout.hits.push(CalendarHit::Date {
            date,
            rect: Rect::new(area.x, area.y, area.width, 1),
        });
        let events = self.events_on(date);
        let header = u16::from(area.height > 2);
        let visible = area.height.saturating_sub(header) as usize;
        let start = self
            .calendar_view
            .agenda_scroll
            .min(events.len().saturating_sub(visible));
        layout.agenda_start = start;
        layout.agenda_visible = visible;
        for (row, event) in events.iter().skip(start).take(visible).enumerate() {
            layout.hits.push(CalendarHit::Event {
                event_id: event.id.clone(),
                date,
                rect: Rect::new(area.x, area.y + header + row as u16, area.width, 1),
            });
        }
    }

    fn events_on(&self, date: SimpleDate) -> Vec<&CalendarEvent> {
        self.calendar_view
            .range
            .as_ref()
            .map_or_else(Vec::new, |range| {
                let mut ids = std::collections::HashSet::new();
                let mut events: Vec<&CalendarEvent> = range
                    .events
                    .iter()
                    .filter(|event| {
                        parse_iso_date(&event.date) == Some(date) && ids.insert(&event.id)
                    })
                    .collect();
                events.sort_by(|first, second| {
                    let first_all_day = first.all_day || first.start_minutes().is_none();
                    let second_all_day = second.all_day || second.start_minutes().is_none();
                    (
                        first_all_day,
                        first.start_minutes().unwrap_or(0),
                        first.title.to_lowercase(),
                    )
                        .cmp(&(
                            second_all_day,
                            second.start_minutes().unwrap_or(0),
                            second.title.to_lowercase(),
                        ))
                });
                events
            })
    }

    pub(crate) fn draw_calendar(&self, frame: &mut Frame<'_>, area: Rect) {
        let layout = self.calendar_workspace_layout(area);
        let border = if self.focus == FocusPane::Items {
            ACCENT()
        } else {
            PANEL_BORDER()
        };
        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .title(layout.title.clone())
                .border_style(Style::default().fg(border)),
            area,
        );
        if area.width < 2 || area.height < 3 {
            return;
        }
        let content = area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        self.draw_calendar_controls(frame, content);
        let body = Rect::new(
            content.x,
            content.y + 2,
            content.width,
            content.height.saturating_sub(2),
        );
        if self.calendar_view.range.is_none() {
            frame.render_widget(
                Paragraph::new(if self.calendar_view.error.is_some() {
                    tr("tui-calendar-load-error")
                } else {
                    tr("tui-calendar-loading")
                })
                .style(Style::default().fg(MUTED_TEXT())),
                body,
            );
            return;
        }
        let narrow = body.width < TIME_GUTTER_WIDTH + 3 * MIN_WEEK_COLUMN_WIDTH || body.height < 12;
        if narrow || self.calendar_view.view == CalendarViewKind::Day {
            self.draw_day_agenda(frame, body);
        } else {
            match self.calendar_view.view {
                CalendarViewKind::Week => {
                    self.draw_week_grid(frame, body);
                    if let Some(mini) = layout.mini_month {
                        self.draw_mini_month(frame, mini);
                    }
                }
                CalendarViewKind::Month => self.draw_month_grid(frame, body),
                CalendarViewKind::Day => unreachable!(),
            }
        }
    }

    fn draw_calendar_controls(&self, frame: &mut Frame<'_>, area: Rect) {
        let selected = |active: bool| {
            if active {
                Style::default()
                    .fg(SELECTED_FG())
                    .bg(SELECTED_BG())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(MUTED_TEXT())
            }
        };
        for (hit, label) in calendar_control_layout(self, area) {
            let (rect, active) = match hit {
                CalendarHit::Previous(rect) | CalendarHit::Next(rect) => (rect, false),
                CalendarHit::Today(rect) => (rect, false),
                CalendarHit::Scope(scope, rect) => (rect, self.calendar_view.scope == scope),
                CalendarHit::View(view, rect) => (rect, self.calendar_view.view == view),
                _ => continue,
            };
            frame.render_widget(Paragraph::new(label).style(selected(active)), rect);
        }
        if area.width >= 100 {
            let period = self.calendar_period_title();
            let width = UnicodeWidthStr::width(period.as_str()).min(area.width as usize) as u16;
            frame.render_widget(
                Paragraph::new(period).style(
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
                Rect::new(area.right().saturating_sub(width), area.y, width, 1),
            );
        }
    }

    fn draw_week_grid(&self, frame: &mut Frame<'_>, area: Rect) {
        let layout = self.calendar_workspace_layout(Rect::new(
            area.x.saturating_sub(1),
            area.y.saturating_sub(3),
            area.width.saturating_add(2),
            area.height.saturating_add(3),
        ));
        let area = self.calendar_week_area(area);
        let first = start_of_week(self.calendar_selected_or_today(), calendar_first_weekday());
        let columns = week_columns(
            area.x + TIME_GUTTER_WIDTH,
            area.width.saturating_sub(TIME_GUTTER_WIDTH),
            7,
        );
        let today = self.calendar_today();
        let all_day_y = area.y + 2;
        let span_y = all_day_y + WEEK_ALL_DAY_HEIGHT;
        let deadline_y = span_y + WEEK_OVERLAY_LANES_HEIGHT;
        let body_y = deadline_y + WEEK_DEADLINE_HEIGHT;
        for (index, column) in columns.iter().enumerate() {
            let date = shifted_date(first, index as i64);
            let selected = date == self.calendar_selected_or_today();
            let weekend = weekday_monday0(date.year, date.month, date.day) >= 5;
            let style = if selected {
                Style::default()
                    .fg(SELECTED_FG())
                    .bg(SELECTED_BG())
                    .add_modifier(Modifier::BOLD)
            } else if date == today {
                Style::default()
                    .fg(CALENDAR_TODAY)
                    .add_modifier(Modifier::BOLD)
            } else if weekend {
                Style::default().fg(CALENDAR_WEEKEND)
            } else {
                Style::default().fg(MUTED_TEXT())
            };
            frame.render_widget(
                Paragraph::new(format!("{} {:02}", weekday_name(date, true), date.day))
                    .alignment(Alignment::Center)
                    .style(style),
                Rect::new(column.x, area.y, column.width, 1),
            );
            frame.render_widget(
                Paragraph::new(format_iso_date(date))
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(if date == today {
                        CALENDAR_TODAY
                    } else {
                        MUTED_TEXT()
                    })),
                Rect::new(column.x, area.y + 1, column.width, 1),
            );
            frame.render_widget(
                Paragraph::new("─".repeat(column.width as usize))
                    .style(Style::default().fg(PANEL_BORDER())),
                Rect::new(column.x, area.y + 2, column.width, 1),
            );
            for row in 0..WEEK_ALL_DAY_HEIGHT {
                if let Some(event) = self.all_day_event_at(date, row as usize) {
                    self.draw_event(
                        frame,
                        event,
                        Rect::new(column.x, all_day_y + row, column.width, 1),
                        EventDisplay::AllDay,
                    );
                }
            }
        }
        for block in self.week_span_blocks(span_y, &columns) {
            self.draw_event(frame, &block.event, block.rect, EventDisplay::AllDay);
        }
        for block in self.week_deadline_blocks(deadline_y, &columns) {
            self.draw_event(frame, &block.event, block.rect, EventDisplay::Deadline);
        }
        let scroll = layout.time_scroll;
        for row in 0..layout.visible_slots {
            let minutes = FIRST_TIME_SLOT + (scroll + row) * SLOT_MINUTES;
            frame.render_widget(
                Paragraph::new(format_minutes(minutes)).style(Style::default().fg(MUTED_TEXT())),
                Rect::new(area.x, body_y + row, TIME_GUTTER_WIDTH.saturating_sub(1), 1),
            );
            for column in &columns {
                let symbol = if minutes.is_multiple_of(60) {
                    "┄"
                } else {
                    "·"
                };
                frame.render_widget(
                    Paragraph::new(symbol.repeat(column.width as usize))
                        .style(Style::default().fg(Color::Rgb(38, 48, 59))),
                    Rect::new(column.x, body_y + row, column.width, 1),
                );
            }
        }
        for block in self.week_event_blocks(first, body_y, scroll, layout.visible_slots, &columns) {
            self.draw_event(frame, &block.event, block.rect, EventDisplay::Timed);
        }
    }

    fn draw_mini_month(&self, frame: &mut Frame<'_>, area: Rect) {
        let date = self.calendar_selected_or_today();
        let heading = tr_args(
            "tui-calendar-month-title",
            &[
                ("month", month_name(date.month)),
                ("year", date.year.to_string()),
            ],
        );
        frame.render_widget(
            Paragraph::new(fit_display_cell(&heading, area.width as usize))
                .alignment(Alignment::Center)
                .style(
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let first = month_grid_start(date, calendar_first_weekday());
        let today = self.calendar_today();
        for weekday in 0..7u16 {
            let weekday_date = shifted_date(first, i64::from(weekday));
            let label = fit_display_cell(&weekday_name(weekday_date, true), 2);
            frame.render_widget(
                Paragraph::new(label)
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(MUTED_TEXT())),
                Rect::new(
                    area.x + weekday * MINI_MONTH_WEEKDAY_WIDTH,
                    area.y + 2,
                    MINI_MONTH_WEEKDAY_WIDTH,
                    1,
                ),
            );
        }
        for week in 0..6u16 {
            for weekday in 0..7u16 {
                let cell = shifted_date(first, (week * 7 + weekday) as i64);
                let selected = cell == date;
                let in_month = cell.month == date.month;
                let weekend = weekday_monday0(cell.year, cell.month, cell.day) >= 5;
                let style = if selected {
                    Style::default()
                        .fg(Color::White)
                        .bg(SELECTED_BG())
                        .add_modifier(Modifier::BOLD)
                } else if cell == today {
                    Style::default()
                        .fg(CALENDAR_TODAY)
                        .add_modifier(Modifier::BOLD)
                } else if !in_month {
                    Style::default().fg(CALENDAR_OUTSIDE)
                } else if weekend {
                    Style::default().fg(CALENDAR_WEEKEND)
                } else {
                    Style::default().fg(Color::White)
                };
                let x = area.x + weekday * MINI_MONTH_WEEKDAY_WIDTH;
                let y = area.y + 3 + week * MINI_MONTH_ROW_HEIGHT;
                frame.render_widget(
                    Paragraph::new(format!("{:2}", cell.day)).style(style),
                    Rect::new(x, y, 2, 1),
                );
                let count = self.events_on(cell).len();
                if count > 0 {
                    frame.render_widget(
                        Paragraph::new("•").style(Style::default().fg(ACCENT())),
                        Rect::new(x + 1, y + 1, 1, 1),
                    );
                }
            }
        }
    }

    fn draw_month_grid(&self, frame: &mut Frame<'_>, area: Rect) {
        let first = month_grid_start(self.calendar_selected_or_today(), calendar_first_weekday());
        let columns = week_columns(area.x, area.width, 7);
        for (index, column) in columns.iter().enumerate() {
            let date = shifted_date(first, index as i64);
            frame.render_widget(
                Paragraph::new(weekday_name(date, true))
                    .alignment(Alignment::Center)
                    .style(
                        Style::default()
                            .fg(MUTED_TEXT())
                            .add_modifier(Modifier::BOLD),
                    ),
                Rect::new(column.x, area.y, column.width, 1),
            );
        }
        let rows = (area.height.saturating_sub(1) / 6).max(2);
        let today = self.calendar_today();
        for week in 0..6u16 {
            for (weekday, column) in columns.iter().enumerate() {
                let date = shifted_date(first, (week * 7 + weekday as u16) as i64);
                let y = area.y + 1 + week * rows;
                let selected = date == self.calendar_selected_or_today();
                let in_month = date.month == self.calendar_selected_or_today().month;
                let style = if selected {
                    Style::default()
                        .fg(Color::White)
                        .bg(SELECTED_BG())
                        .add_modifier(Modifier::BOLD)
                } else if date == today {
                    Style::default()
                        .fg(CALENDAR_TODAY)
                        .add_modifier(Modifier::BOLD)
                } else if in_month {
                    Style::default().fg(Color::White)
                } else {
                    Style::default().fg(CALENDAR_OUTSIDE)
                };
                frame.render_widget(
                    Paragraph::new(format!("{:02}", date.day)).style(style),
                    Rect::new(column.x, y, column.width, 1),
                );
                frame.render_widget(
                    Paragraph::new("─".repeat(column.width as usize))
                        .style(Style::default().fg(PANEL_BORDER())),
                    Rect::new(column.x, y + 1, column.width, 1),
                );
                let events = self.events_on(date);
                for (index, event) in events
                    .iter()
                    .take(rows.saturating_sub(3) as usize)
                    .enumerate()
                {
                    self.draw_event(
                        frame,
                        event,
                        Rect::new(column.x, y + 2 + index as u16, column.width, 1),
                        EventDisplay::Month,
                    );
                }
                if events.len() > rows.saturating_sub(3) as usize {
                    frame.render_widget(
                        Paragraph::new(tr_args(
                            "tui-calendar-more",
                            &[(
                                "count",
                                (events.len() - rows.saturating_sub(3) as usize).to_string(),
                            )],
                        ))
                        .style(Style::default().fg(ACCENT())),
                        Rect::new(column.x, y + rows - 1, column.width, 1),
                    );
                }
            }
        }
    }

    fn draw_day_agenda(&self, frame: &mut Frame<'_>, area: Rect) {
        let date = self.calendar_selected_or_today();
        frame.render_widget(
            Paragraph::new(format_full_date(date)).style(
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let header = u16::from(area.height > 2);
        let events = self.events_on(date);
        if events.is_empty() {
            frame.render_widget(
                Paragraph::new(tr("calendar-no-events")).style(Style::default().fg(MUTED_TEXT())),
                Rect::new(area.x, area.y + header, area.width, 1),
            );
            return;
        }
        let visible = area.height.saturating_sub(header) as usize;
        let start = self
            .calendar_view
            .agenda_scroll
            .min(events.len().saturating_sub(visible));
        for (row, event) in events.iter().skip(start).take(visible).enumerate() {
            self.draw_event(
                frame,
                event,
                Rect::new(area.x, area.y + header + row as u16, area.width, 1),
                EventDisplay::Agenda,
            );
        }
        if events.len() > visible {
            frame.render_widget(
                Paragraph::new(format!(
                    "{}–{} / {}",
                    start + 1,
                    (start + visible).min(events.len()),
                    events.len()
                ))
                .alignment(Alignment::Right)
                .style(Style::default().fg(MUTED_TEXT())),
                Rect::new(area.x, area.y, area.width, 1),
            );
        }
    }

    fn draw_event(
        &self,
        frame: &mut Frame<'_>,
        event: &CalendarEvent,
        rect: Rect,
        display: EventDisplay,
    ) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let selected = self.calendar_view.selected_event_id.as_deref() == Some(event.id.as_str());
        let background = if selected {
            EVENT_SELECTED_BG
        } else if event.kind == "focus" {
            EVENT_FOCUS_BG
        } else if event.read_only {
            EVENT_READ_ONLY_BG
        } else {
            EVENT_BG
        };
        let foreground = if selected {
            Color::White
        } else {
            calendar_event_color(event)
        };
        let base = Style::default().fg(foreground).bg(background);
        for row in 0..rect.height {
            for column in 0..rect.width {
                frame
                    .buffer_mut()
                    .set_string(rect.x + column, rect.y + row, " ", base);
            }
        }
        let mut title = event_display_title(
            event,
            display,
            self.calendar_view.scope == CalendarScope::Unified,
        );
        if matches!(display, EventDisplay::AllDay | EventDisplay::Agenda)
            && self.event_is_multi_day(event)
        {
            let anchor = event.start_date.as_deref().unwrap_or(event.date.as_str());
            if event.date.as_str() != anchor {
                title = format!("↳ {title}");
            }
        }
        frame.render_widget(
            Paragraph::new(fit_display_cell(&title, rect.width as usize)).style(base.add_modifier(
                if selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                },
            )),
            Rect::new(rect.x, rect.y, rect.width, 1),
        );
        if rect.height > 1 {
            let clipped = matches!(display, EventDisplay::Timed)
                && event.start_minutes().is_some_and(|minutes| {
                    minutes.saturating_sub(FIRST_TIME_SLOT) / SLOT_MINUTES
                        < self.calendar_view.time_scroll
                });
            let details = if clipped {
                tr("tui-calendar-continued")
            } else {
                event_display_details(event)
            };
            frame.render_widget(
                Paragraph::new(fit_display_cell(&details, rect.width as usize)).style(base),
                Rect::new(rect.x, rect.y + 1, rect.width, 1),
            );
        }
    }

    pub(crate) fn draw_calendar_series_move(&self, frame: &mut Frame<'_>) {
        let Some(pending) = self.calendar_view.pending_series_move.as_ref() else {
            return;
        };
        let (outer, inner) = centered_popup(frame.area(), 62, 74, 9, 13);
        frame.render_widget(Clear, outer);
        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .title(tr("tui-calendar-series-title"))
                .border_style(Style::default().fg(ACCENT())),
            outer,
        );
        let lines = vec![
            Line::from(fit_display_cell(&pending.event.title, inner.width as usize)),
            Line::from(""),
            Line::from(tr("tui-calendar-series-body")),
            Line::from(format!("1  {}", tr("tui-calendar-series-one"))),
            Line::from(format!("2  {}", tr("tui-calendar-series-all"))),
            Line::from(format!("Esc  {}", tr("tui-editor-back"))),
        ];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
    }
}

fn merge_schedule_response(item: &mut ListItem, response: &Value) {
    if let Some(id) = response.get("id").and_then(Value::as_i64) {
        item.id = id;
    }
    if let Some(list_id) = response.get("list_id").and_then(Value::as_i64) {
        item.list_id = Some(list_id);
    }
    for (field, target) in [
        ("due_date", &mut item.due_date),
        ("due_time", &mut item.due_time),
        ("planned_date", &mut item.planned_date),
        ("planned_time", &mut item.planned_time),
        ("end_date", &mut item.end_date),
        ("end_time", &mut item.end_time),
    ] {
        if let Some(value) = response.get(field) {
            *target = value.as_str().map(str::to_string);
        }
    }
    if let Some(value) = response.get("revision") {
        item.revision = value.as_i64();
    }
    if let Some(value) = response.get("duration_minutes") {
        item.duration_minutes = value.as_i64();
    }
}

fn calendar_request_matches(
    current: &CalendarRequestIdentity,
    other: &CalendarRequestIdentity,
) -> bool {
    current.scope == other.scope
        && current.list_id == other.list_id
        && current.start == other.start
        && current.end == other.end
        && current.include_done == other.include_done
}

fn calendar_cache_key(
    scope: CalendarScope,
    list_id: Option<i64>,
    start: &str,
    end: &str,
    include_done: bool,
) -> String {
    format!(
        "{scope:?}:{}:{start}:{end}:{include_done}",
        list_id.unwrap_or(0)
    )
}

#[derive(Clone)]
struct EventBlock {
    event: CalendarEvent,
    date: SimpleDate,
    rect: Rect,
}

#[derive(Clone, Copy)]
enum EventDisplay {
    Timed,
    Deadline,
    AllDay,
    Month,
    Agenda,
}

fn event_display_title(event: &CalendarEvent, display: EventDisplay, unified: bool) -> String {
    let marker = if event.marker {
        "◆ "
    } else if event.is_recurring() {
        "↻ "
    } else if event.kind == "focus" {
        "● "
    } else {
        ""
    };
    let time = match display {
        EventDisplay::Timed => String::new(),
        EventDisplay::Agenda | EventDisplay::Deadline => event
            .start_time
            .as_deref()
            .map(|value| format!("{value} "))
            .unwrap_or_default(),
        EventDisplay::AllDay | EventDisplay::Month => String::new(),
    };
    let suffix = if unified {
        event
            .list_name
            .as_deref()
            .map(|name| format!(" · {name}"))
            .unwrap_or_default()
    } else {
        String::new()
    };
    format!("{marker}{time}{}{suffix}", event.title)
}

fn calendar_control_layout(_app: &App, area: Rect) -> Vec<(CalendarHit, String)> {
    let compact = area.width < 100;
    if area.width < 48 {
        let mut controls = Vec::new();
        for (scope, y) in [
            (CalendarScope::SelectedList, area.y),
            (CalendarScope::Unified, area.y + 1),
        ] {
            let label = tr(if scope == CalendarScope::SelectedList {
                "tui-calendar-list-scope"
            } else {
                "tui-calendar-unified"
            });
            let label = format!(" {label} ");
            let width = UnicodeWidthStr::width(label.as_str()) as u16;
            controls.push((
                CalendarHit::Scope(scope, Rect::new(area.x, y, width.min(area.width), 1)),
                label,
            ));
        }
        return controls;
    }
    let mut controls = Vec::new();
    let mut push = |hit: CalendarHit, label: String, rect: Rect| {
        if rect.width > 0 && rect.x < area.right() {
            let right = rect.right().min(area.right());
            let rect = Rect::new(rect.x, rect.y, right.saturating_sub(rect.x), rect.height);
            let hit = match hit {
                CalendarHit::Previous(_) => CalendarHit::Previous(rect),
                CalendarHit::Today(_) => CalendarHit::Today(rect),
                CalendarHit::Next(_) => CalendarHit::Next(rect),
                CalendarHit::Scope(scope, _) => CalendarHit::Scope(scope, rect),
                CalendarHit::View(view, _) => CalendarHit::View(view, rect),
                other => other,
            };
            controls.push((hit, label));
        }
    };
    push(
        CalendarHit::Previous(Rect::default()),
        " ‹ ".into(),
        Rect::new(area.x, area.y, 3, 1),
    );
    let today = format!(" {} ", tr("tui-calendar-today"));
    let today_width = UnicodeWidthStr::width(today.as_str()) as u16;
    let mut x = area.x.saturating_add(4);
    push(
        CalendarHit::Today(Rect::default()),
        today,
        Rect::new(x, area.y, today_width, 1),
    );
    x = x.saturating_add(today_width + 1);
    push(
        CalendarHit::Next(Rect::default()),
        " › ".into(),
        Rect::new(x, area.y, 3, 1),
    );
    x = x.saturating_add(5);
    if !compact {
        for scope in [CalendarScope::SelectedList, CalendarScope::Unified] {
            let label = tr(if scope == CalendarScope::SelectedList {
                "tui-calendar-list-scope"
            } else {
                "tui-calendar-unified"
            });
            let width = UnicodeWidthStr::width(label.as_str()) as u16 + 2;
            push(
                CalendarHit::Scope(scope, Rect::default()),
                format!(" {label} "),
                Rect::new(x, area.y, width, 1),
            );
            x = x.saturating_add(width + 1);
        }
    }
    let views = [
        (CalendarViewKind::Week, tr("tui-calendar-week")),
        (CalendarViewKind::Month, tr("tui-calendar-month")),
        (CalendarViewKind::Day, tr("tui-calendar-day")),
    ];
    let widths = views
        .clone()
        .map(|(_, label)| UnicodeWidthStr::width(label.as_str()) as u16 + 2);
    let total_width: u16 = widths.iter().sum::<u16>() + 4;
    let mut view_x = if compact {
        area.right().saturating_sub(total_width).max(area.x)
    } else {
        area.x
    };
    if !compact || area.width >= 76 {
        for ((view, label), width) in views.into_iter().zip(widths) {
            push(
                CalendarHit::View(view, Rect::default()),
                format!(" {label} "),
                Rect::new(view_x, area.y + 1, width, 1),
            );
            view_x = view_x.saturating_add(width + 1);
        }
    }
    if compact {
        if area.width < 76 {
            let scopes = [
                (CalendarScope::SelectedList, tr("tui-calendar-list-scope")),
                (CalendarScope::Unified, tr("tui-calendar-unified")),
            ];
            let mut x = area.x;
            for (scope, label) in scopes {
                let label = format!(" {label} ");
                let width = UnicodeWidthStr::width(label.as_str()) as u16;
                push(
                    CalendarHit::Scope(scope, Rect::default()),
                    label,
                    Rect::new(x, area.y + 1, width, 1),
                );
                x = x.saturating_add(width + 1);
            }
            return controls;
        }
        let scopes = [
            (CalendarScope::SelectedList, tr("tui-calendar-list-scope")),
            (CalendarScope::Unified, tr("tui-calendar-unified")),
        ];
        let scope_widths = scopes
            .clone()
            .map(|(_, label)| UnicodeWidthStr::width(label.as_str()) as u16 + 2);
        let mut scope_x = if scope_widths.iter().sum::<u16>() + total_width + 2 <= area.width {
            area.x
        } else {
            area.right()
                .saturating_sub(scope_widths.iter().sum::<u16>() + 1)
                .max(area.x)
        };
        for ((scope, label), width) in scopes.into_iter().zip(scope_widths) {
            push(
                CalendarHit::Scope(scope, Rect::default()),
                format!(" {label} "),
                Rect::new(scope_x, area.y + 1, width, 1),
            );
            scope_x = scope_x.saturating_add(width + 1);
        }
    }
    controls
}

fn event_display_details(event: &CalendarEvent) -> String {
    match (
        event.start_time.as_deref(),
        event.end_time.as_deref(),
        event.end_open,
    ) {
        (Some(start), Some(end), _) => format!("│ {start}–{end}"),
        (Some(start), _, true) => format!("│ {start}–?"),
        (Some(start), _, _) => format!("│ {start}"),
        _ if event.kind == "focus" => tr("tui-calendar-focus"),
        _ => tr("tui-calendar-all-day"),
    }
}

fn calendar_event_color(event: &CalendarEvent) -> Color {
    if event.marker {
        return Color::Rgb(229, 192, 123);
    }
    if event.kind == "focus" {
        return Color::Rgb(229, 192, 123);
    }
    event
        .color
        .as_deref()
        .and_then(parse_hex_color)
        .unwrap_or(Color::Rgb(126, 200, 255))
}

fn parse_hex_color(raw: &str) -> Option<Color> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let red = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let green = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let blue = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::Rgb(red, green, blue))
}

fn week_columns(x: u16, width: u16, count: u16) -> Vec<Rect> {
    if count == 0 {
        return Vec::new();
    }
    let base = width / count;
    let remainder = width % count;
    (0..count)
        .map(|index| {
            let width = base + u16::from(index < remainder);
            let x = x + index * base + index.min(remainder);
            Rect::new(x, 0, width, 0)
        })
        .collect()
}

fn calendar_first_weekday() -> u32 {
    match current_locale().language.as_str() {
        "en" | "ja" | "ko" | "pt" | "zh" => 6,
        "ar" => 5,
        "fa" => 5,
        _ => 0,
    }
}

fn start_of_week(date: SimpleDate, first_weekday: u32) -> SimpleDate {
    let delta = (weekday_monday0(date.year, date.month, date.day) + 7 - first_weekday) % 7;
    shifted_date(date, -(delta as i64))
}

fn month_grid_start(date: SimpleDate, first_weekday: u32) -> SimpleDate {
    start_of_week(start_of_month(date), first_weekday)
}

fn weekday_name(date: SimpleDate, short: bool) -> String {
    let index = weekday_monday0(date.year, date.month, date.day);
    let key = if short {
        format!("tui-weekday-short-{index}")
    } else {
        format!("tui-weekday-{index}")
    };
    tr(&key)
}

fn month_name(month: u32) -> String {
    tr(&format!("tui-month-{month}"))
}

fn format_short_date(date: SimpleDate) -> String {
    tr_args(
        "tui-calendar-short-date",
        &[
            ("month", month_name(date.month)),
            ("day", date.day.to_string()),
        ],
    )
}

fn format_full_date(date: SimpleDate) -> String {
    tr_args(
        "tui-calendar-full-date",
        &[
            ("weekday", weekday_name(date, false)),
            ("month", month_name(date.month)),
            ("day", date.day.to_string()),
            ("year", date.year.to_string()),
        ],
    )
}

fn format_minutes(minutes: u16) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::interaction::ConfirmationKind;
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> SimpleDate {
        SimpleDate { year, month, day }
    }

    fn event(id: &str, day: &str, title: &str, start: Option<&str>) -> CalendarEvent {
        serde_json::from_value(json!({
            "id": id,
            "kind": "item",
            "item_id": 7,
            "list_id": 1,
            "title": title,
            "date": day,
            "start_date": day,
            "end_date": day,
            "start_time": start,
            "end_time": start.map(|_| "23:59"),
            "all_day": start.is_none(),
            "date_role": "planned",
            "revision": 3
        }))
        .expect("calendar fixture")
    }

    fn app_with(events: Vec<CalendarEvent>) -> App {
        let mut app = App::new(crate::api::ApiClient::for_tests("https://kramli.test"));
        app.beta_consent_pending = false;
        app.focus = FocusPane::Items;
        app.mode = ViewMode::Calendar;
        app.content_mode = ViewMode::Calendar;
        app.lists = vec![existing_tests::test_list()];
        app.calendar_view.selected_date = Some(date(2026, 7, 14));
        app.calendar_view.range = Some(CalendarRangeData {
            start: "2026-07-01".into(),
            end: "2026-07-31".into(),
            today: Some("2026-07-14".into()),
            personal_list_id: Some(1),
            sources: vec![],
            events,
        });
        app
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::empty(),
        }
    }

    fn text(terminal: &Terminal<ratatui::backend::TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_scroll_reaches_time_grid_and_clamps_agenda_without_changing_period() {
        let mut app = app_with(
            (0..12)
                .map(|index| {
                    event(
                        &format!("event:{index}"),
                        "2026-07-14",
                        &format!("Event {index}"),
                        Some("09:00"),
                    )
                })
                .collect(),
        );
        app.last_terminal_width = 120;
        app.last_terminal_height = 40;
        let area = Rect::new(0, 0, 120, 40);
        let before = app.calendar_view.selected_date;
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 50, 15), area)
            .await
            .unwrap();
        assert_eq!(app.calendar_view.time_scroll, WORKDAY_SCROLL + 1);
        assert_eq!(app.calendar_view.selected_date, before);

        app.calendar_view.view = CalendarViewKind::Day;
        for _ in 0..30 {
            app.handle_mouse(mouse(MouseEventKind::ScrollDown, 50, 15), area)
                .await
                .unwrap();
        }
        let max = app.max_calendar_agenda_scroll(ui_layout(area, true).content);
        assert_eq!(app.calendar_view.agenda_scroll, max);
        assert_eq!(app.calendar_view.selected_date, before);
    }

    #[kramli_test_macros::test]
    fn wide_week_renders_month_navigator_lanes_and_early_morning_events() {
        let mut long = event("long", "2026-07-14", "Conference", None);
        long.start_date = Some("2026-07-13".into());
        long.end_date = Some("2026-07-16".into());
        let mut continuation = long.clone();
        continuation.id = "long-next".into();
        continuation.date = "2026-07-15".into();
        let mut deadline = event("deadline", "2026-07-14", "Submit", Some("14:00"));
        deadline.marker = true;
        deadline.date_role = Some("due".into());
        let mut app = app_with(vec![
            long,
            continuation,
            deadline,
            event("early", "2026-07-14", "Early breakfast", Some("00:30")),
            event("overlap", "2026-07-14", "Overlap", Some("00:30")),
        ]);
        app.calendar_view.time_scroll = 0;
        let area = Rect::new(0, 0, 142, 38);
        let layout = app.calendar_workspace_layout(area);
        let app_view = app.calendar_view.view;
        assert_eq!(app_view, CalendarViewKind::Week);
        assert_eq!(layout.area, area);
        assert!(
            layout.mini_month.is_some(),
            "wide weeks include the month navigator; area={area:?}, view={app_view:?}"
        );
        let early: Vec<_> = layout
            .hits
            .iter()
            .filter_map(|hit| match hit {
                CalendarHit::TimeSlot {
                    minutes: 30, rect, ..
                } => Some(rect),
                _ => None,
            })
            .collect();
        assert_eq!(early.len(), 7, "all seven 00:30 slots remain reachable");
        let event_rects: Vec<_> = layout
            .hits
            .iter()
            .filter_map(|hit| match hit {
                CalendarHit::Event { event_id, rect, .. }
                    if event_id == "early" || event_id == "overlap" =>
                {
                    Some(rect)
                }
                _ => None,
            })
            .collect();
        assert_eq!(event_rects.len(), 2);
        assert_ne!(
            event_rects[0].x, event_rects[1].x,
            "overlapping events have separate lanes"
        );
        assert!(event_rects.iter().all(|rect| rect.width > 0));

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(142, 38)).unwrap();
        terminal
            .draw(|frame| app.draw_calendar(frame, area))
            .unwrap();
        let rendered = text(&terminal);
        let month_heading = tr_args(
            "tui-calendar-month-title",
            &[("month", month_name(7)), ("year", "2026".to_string())],
        );
        assert!(rendered.contains(&month_heading));
        assert!(rendered.contains("Conference"));
        assert!(rendered.contains("Submit"));
        let early_rect = layout
            .hits
            .iter()
            .find_map(|hit| match hit {
                CalendarHit::Event { event_id, rect, .. } if event_id == "early" => Some(*rect),
                _ => None,
            })
            .expect("early event hit");
        let lane_text: String = (0..early_rect.width)
            .map(|x| {
                terminal
                    .backend()
                    .buffer()
                    .cell((early_rect.x + x, early_rect.y))
                    .unwrap()
                    .symbol()
            })
            .collect();
        assert_eq!(lane_text.trim(), "Early b");
        assert!(rendered.contains("Overlap"));
        assert!(rendered.contains("00:30"));
        assert!(!rendered.contains("reconnect"));
    }

    #[kramli_test_macros::test]
    fn narrow_and_empty_calendar_views_render_a_bounded_scrollable_agenda() {
        let mut app = app_with(
            (0..20)
                .map(|index| {
                    event(
                        &format!("event:{index}"),
                        "2026-07-14",
                        &format!("Event {index}"),
                        Some("09:00"),
                    )
                })
                .collect(),
        );
        app.calendar_view.view = CalendarViewKind::Day;
        app.calendar_view.agenda_scroll = usize::MAX;
        let area = Rect::new(0, 0, 48, 14);
        let layout = app.calendar_workspace_layout(area);
        assert!(layout.agenda_start > 0);
        assert!(layout.agenda_start + layout.agenda_visible <= 20);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(48, 14)).unwrap();
        terminal
            .draw(|frame| app.draw_calendar(frame, area))
            .unwrap();
        assert!(text(&terminal).contains("Event 19"));

        app.calendar_view.range.as_mut().unwrap().events.clear();
        app.calendar_view.agenda_scroll = 0;
        terminal
            .draw(|frame| app.draw_calendar(frame, area))
            .unwrap();
        assert!(text(&terminal).contains(&tr("calendar-no-events")));
    }

    #[kramli_test_macros::test]
    fn duplicate_ids_are_not_duplicated_but_same_time_sessions_stay_separate() {
        let mut first = event("focus:7:2026-07-14", "2026-07-14", "First", Some("09:00"));
        first.kind = "focus".into();
        first.focus_id = Some(7);
        let mut second = first.clone();
        second.id = "focus:8:2026-07-14".into();
        second.focus_id = Some(8);
        let app = app_with(vec![first.clone(), first, second]);
        let events = app.events_on(date(2026, 7, 14));
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].focus_id, Some(7));
        assert_eq!(events[1].focus_id, Some(8));
    }

    #[kramli_test_macros::tokio_test]
    async fn global_calendar_is_directly_reachable_and_restores_the_previous_scope() {
        let mut app = app_with(vec![]);
        app.content_mode = ViewMode::List;
        app.calendar_view.scope = CalendarScope::SelectedList;
        app.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::empty()))
            .await
            .unwrap();
        assert_eq!(app.mode, ViewMode::UnifiedCalendar);
        assert_eq!(app.calendar_view.scope, CalendarScope::Unified);
        assert!(!app
            .pending_operations
            .values()
            .any(|operation| operation.editor.is_some()));
        app.switch_mode(ViewMode::List);
        assert_eq!(app.calendar_view.scope, CalendarScope::SelectedList);
    }

    #[kramli_test_macros::tokio_test]
    async fn focus_edit_and_delete_target_the_selected_session() {
        let mut focus = event("focus:8:2026-07-14", "2026-07-14", "Work", Some("09:00"));
        focus.kind = "focus".into();
        focus.focus_id = Some(8);
        let mut app = app_with(vec![focus]);
        app.calendar_view.selected_event_id = Some("focus:8:2026-07-14".into());
        app.open_calendar_event().unwrap();
        assert_eq!(
            app.loading_focus_session.as_deref(),
            Some("focus:8:2026-07-14")
        );
        app.apply_focus_session_detail(
            "focus:8:2026-07-14".into(),
            Ok(json!({"session": {"id": 8, "task_text": "Work", "start_time": "09:00", "end_time": "10:00", "note": "Original"}})),
        );
        let editor = app.focus_session_editor.as_ref().unwrap();
        assert_eq!(editor.session_id, 8);
        assert_eq!(editor.start_time, "09:00");
        assert_eq!(editor.end_time, "10:00");
        app.request_delete_focus_session();
        assert!(matches!(
            app.confirmation,
            Some(ConfirmationKind::DeleteFocusSession { session_id: 8, .. })
        ));
        app.handle_confirmation_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert_eq!(app.pending_operations.len(), 1);
        assert!(app.focus_session_editor.is_none());
    }

    #[kramli_test_macros::tokio_test]
    async fn range_identity_stale_responses_and_read_only_sources_are_enforced() {
        let mut app = app_with(vec![event(
            "current",
            "2026-07-14",
            "Current",
            Some("09:00"),
        )]);
        let old = CalendarRequestIdentity {
            generation: 1,
            scope: CalendarScope::SelectedList,
            list_id: Some(1),
            start: "2026-07-06".into(),
            end: "2026-08-02".into(),
            include_done: false,
        };
        app.calendar_view.generation = 2;
        app.calendar_view.loading = Some(CalendarRequestIdentity {
            generation: 2,
            ..old.clone()
        });
        app.calendar_view.requested = app.calendar_view.loading.clone();
        app.apply_calendar_range_result(old.clone(), Ok(app.calendar_view.range.clone().unwrap()));
        assert_eq!(
            app.calendar_view.loading.as_ref().map(|id| id.generation),
            Some(2)
        );

        let fresh = CalendarRangeData {
            events: vec![],
            ..app.calendar_view.range.clone().unwrap()
        };
        app.calendar_view.refresh_after_load = true;
        app.apply_calendar_range_result(
            CalendarRequestIdentity {
                generation: 2,
                ..old.clone()
            },
            Ok(fresh),
        );
        assert!(app.calendar_view.range.as_ref().unwrap().events.is_empty());
        assert!(
            app.calendar_view.loading.is_some(),
            "forced refresh follows the in-flight response"
        );
        assert!(app.calendar_view.selected_event_id.is_none());

        assert!(
            app.calendar_view.range.is_some(),
            "range should remain available after forced refresh: {:?}",
            app.calendar_view.error
        );
        app.calendar_view.range.as_mut().unwrap().sources = vec![serde_json::from_value(json!({
            "id": "list:1", "kind": "list", "list_id": 1, "can_edit": false
        }))
        .unwrap()];
        app.calendar_view.range.as_mut().unwrap().events =
            vec![event("locked", "2026-07-14", "Locked", Some("09:00"))];
        app.calendar_view.selected_event_id = Some("locked".into());
        app.request_calendar_move(date(2026, 7, 15), None);
        assert!(app.pending_operations.is_empty());
        assert_eq!(app.status, Some(tr("tui-calendar-read-only")));

        app.calendar_view.scope = CalendarScope::Unified;
        app.calendar_view.range.as_mut().unwrap().sources[0].can_edit = true;
        assert_eq!(app.calendar_destination_list_id(), Some(1));
        app.calendar_view.range.as_mut().unwrap().personal_list_id = None;
        app.calendar_view.range.as_mut().unwrap().sources[0].personal = false;
        assert_eq!(
            app.calendar_destination_list_id(),
            None,
            "an ordinary selected list is not a silent unified destination"
        );
    }

    #[kramli_test_macros::test]
    fn clipped_focus_event_shows_continuation_instead_of_repeated_times() {
        let mut focus = event(
            "focus:42:2026-07-14",
            "2026-07-14",
            "Deep work",
            Some("05:00"),
        );
        focus.kind = "focus".into();
        focus.focus_id = Some(42);
        focus.end_time = Some("14:00".into());
        let mut app = app_with(vec![focus]);
        app.calendar_view.time_scroll = 16;
        let area = Rect::new(0, 0, 120, 34);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 34)).unwrap();
        terminal
            .draw(|frame| app.draw_calendar(frame, area))
            .unwrap();
        let rendered = text(&terminal);
        assert_eq!(rendered.matches("05:00–14:00").count(), 0);
        assert!(rendered.contains(&tr("tui-calendar-continued")));
        assert_eq!(rendered.matches("Deep work").count(), 1);
    }

    #[kramli_test_macros::test]
    fn scrolling_preserves_event_lanes_and_does_not_move_selected_events() {
        let mut first = event("first", "2026-07-14", "First", Some("04:00"));
        first.end_time = Some("15:00".into());
        let mut second = event("second", "2026-07-14", "Second", Some("05:00"));
        second.end_time = Some("16:00".into());
        let mut app = app_with(vec![first, second]);
        let area = Rect::new(0, 0, 120, 32);
        let first_date = start_of_week(app.calendar_selected_or_today(), calendar_first_weekday());
        let columns = week_columns(7, 112, 7);
        let before = app.week_event_blocks(first_date, 14, 0, 20, &columns);
        let after = app.week_event_blocks(first_date, 14, 10, 20, &columns);
        for id in ["first", "second"] {
            let before_rect = before
                .iter()
                .find(|block| block.event.id == id)
                .unwrap()
                .rect;
            let after_rect = after
                .iter()
                .find(|block| block.event.id == id)
                .unwrap()
                .rect;
            assert_eq!(before_rect.x, after_rect.x);
            assert_eq!(before_rect.width, after_rect.width);
            assert!(after_rect.y >= 14);
        }
        app.calendar_view.selected_event_id = Some("first".into());
        app.calendar_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), columns[0].x, 20),
            area,
        )
        .unwrap();
        assert!(app.pending_operations.is_empty());
        assert_eq!(
            app.calendar_view.selected_event_id.as_deref(),
            Some("first")
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_double_click_survives_mouse_release_for_tasks_and_focus_sessions() {
        let mut focus = event(
            "focus:8:2026-07-14",
            "2026-07-14",
            "Focus work",
            Some("10:00"),
        );
        focus.kind = "focus".into();
        focus.focus_id = Some(8);
        let mut app = app_with(vec![
            event("event:7", "2026-07-14", "Task", Some("09:00")),
            focus,
        ]);
        app.items = vec![existing_tests::sample_item(7, "Task")];
        app.items_cache.insert(1, app.items.clone());
        let area = Rect::new(0, 0, 140, 50);
        let content = selected_detail_layout(ui_layout(area, true).content)[0];

        for event_id in ["event:7", "focus:8:2026-07-14"] {
            let rect = app
                .calendar_workspace_layout(content)
                .hits
                .iter()
                .find_map(|hit| match hit {
                    CalendarHit::Event {
                        event_id: id, rect, ..
                    } if id == event_id => Some(*rect),
                    _ => None,
                })
                .expect("event should have a clickable hit area");
            let x = rect.x + rect.width / 2;
            let y = rect.y + rect.height / 2;
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                app.handle_mouse(mouse(kind, x, y), area).await.unwrap();
            }
            if event_id == "event:7" {
                assert_eq!(
                    app.editor.as_ref().map(|editor| editor.item_id),
                    Some(Some(7)),
                    "release after the first click must preserve its timestamp"
                );
                app.editor = None;
            } else {
                assert_eq!(app.loading_focus_session.as_deref(), Some(event_id));
                assert!(
                    app.editor.is_none(),
                    "opening a focus session must not edit the previously selected task"
                );
            }
        }
    }

    #[kramli_test_macros::test]
    fn localized_calendar_controls_stay_measured_and_non_overlapping() {
        let app = app_with(vec![]);
        for width in [32, 48, 72, 96, 120] {
            let area = Rect::new(0, 0, width, 2);
            let controls = calendar_control_layout(&app, area);
            let mut previous: Vec<(&String, Rect)> = Vec::new();
            for (hit, label) in &controls {
                let rect = match hit {
                    CalendarHit::Previous(rect)
                    | CalendarHit::Today(rect)
                    | CalendarHit::Next(rect) => *rect,
                    CalendarHit::Scope(_, rect) | CalendarHit::View(_, rect) => *rect,
                    _ => unreachable!(),
                };
                assert!(rect.right() <= area.right());
                assert!(UnicodeWidthStr::width(label.as_str()) as u16 >= rect.width);
                for (_, other_rect) in &previous {
                    if rect.y == other_rect.y {
                        assert!(rect.right() <= other_rect.x || other_rect.right() <= rect.x);
                    }
                }
                previous.push((label, rect));
            }
            assert!(controls
                .iter()
                .any(|(hit, _)| matches!(hit, CalendarHit::Scope(CalendarScope::Unified, _))));
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn schedule_response_preserves_parent_and_merges_detached_item_without_losing_notes() {
        let mut app = app_with(vec![]);
        let mut parent = existing_tests::sample_item(7, "Series");
        parent.notes = Some("Keep notes".into());
        parent.repeat_type = Some("weekly".into());
        parent.repeat_start_date = Some("2026-07-01".into());
        app.items = vec![parent];
        app.calendar_view
            .range_cache
            .insert("stale".into(), app.calendar_view.range.clone().unwrap());
        app.apply_calendar_schedule_updated(
            7,
            json!({
                "id": 99,
                "list_id": 1,
                "revision": 1,
                "planned_date": "2026-07-15",
                "planned_time": "10:00",
                "end_date": "2026-07-15",
                "end_time": "11:00"
            }),
        );
        assert_eq!(app.items[0].id, 7);
        assert_eq!(app.items[0].repeat_type.as_deref(), Some("weekly"));
        assert_eq!(
            app.items[0].repeat_start_date.as_deref(),
            Some("2026-07-01")
        );
        let detached = app.items.iter().find(|item| item.id == 99).unwrap();
        assert_eq!(detached.notes.as_deref(), Some("Keep notes"));
        assert_eq!(detached.planned_date.as_deref(), Some("2026-07-15"));
        assert_eq!(detached.repeat_type, None);
        assert!(app.calendar_view.range_cache.is_empty());
        assert!(app.calendar_view.selected_event_id.is_none());
        for _ in 0..20 {
            app.drain_load_messages();
            tokio::task::yield_now().await;
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn recurring_date_move_requires_scope_and_arrow_steps_match_each_view() {
        let mut recurring = event("recurring", "2026-07-14", "Recurring", None);
        recurring.kind = "occurrence".into();
        recurring.repeat_type = Some("weekly".into());
        let mut app = app_with(vec![recurring]);
        app.calendar_view.selected_event_id = Some("recurring".into());
        app.request_calendar_move(date(2026, 7, 21), None);
        assert!(app.calendar_view.pending_series_move.is_some());
        assert!(app.pending_operations.is_empty());
        assert!(
            app.handle_calendar_series_move_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()))
        );
        assert!(app.calendar_view.pending_series_move.is_none());

        app.calendar_view.selected_date = Some(date(2026, 7, 14));
        app.calendar_view.view = CalendarViewKind::Week;
        app.move_calendar_selection_by_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), 1)
            .await
            .unwrap();
        assert_eq!(app.calendar_view.selected_date, Some(date(2026, 7, 21)));
        app.calendar_view.view = CalendarViewKind::Month;
        app.move_horizontal_or_focus(1, FocusPane::Lists);
        assert_eq!(app.calendar_view.selected_date, Some(date(2026, 7, 22)));
        app.calendar_view.view = CalendarViewKind::Day;
        app.move_horizontal_or_focus(1, FocusPane::Lists);
        assert_eq!(app.calendar_view.selected_date, Some(date(2026, 7, 23)));
        app.move_calendar_period(1);
        assert_eq!(app.calendar_view.selected_date, Some(date(2026, 7, 24)));
    }
}
