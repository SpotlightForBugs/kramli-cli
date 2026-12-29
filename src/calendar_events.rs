use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[cfg(test)]
use crate::api::ApiClient;
#[cfg(test)]
use crate::calendar::{fetch_calendar_range, RangeInput};

/// One typed entry returned by `/calendar/range`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct CalendarEvent {
    pub(crate) id: String,
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) item_id: Option<i64>,
    #[serde(default)]
    pub(crate) list_id: Option<i64>,
    #[serde(default)]
    pub(crate) feed_id: Option<i64>,
    #[serde(default)]
    pub(crate) focus_id: Option<i64>,
    #[serde(default)]
    pub(crate) phase: Option<String>,
    #[serde(default)]
    pub(crate) source: Option<String>,
    #[serde(default)]
    pub(crate) started_at: Option<String>,
    #[serde(default)]
    pub(crate) ended_at: Option<String>,
    #[serde(default)]
    pub(crate) completed_at: Option<String>,
    #[serde(default)]
    pub(crate) note: Option<String>,
    pub(crate) title: String,
    pub(crate) date: String,
    #[serde(default)]
    pub(crate) start_date: Option<String>,
    #[serde(default)]
    pub(crate) end_date: Option<String>,
    #[serde(default)]
    pub(crate) start_time: Option<String>,
    #[serde(default)]
    pub(crate) end_time: Option<String>,
    #[serde(default)]
    pub(crate) all_day: bool,
    #[serde(default)]
    pub(crate) color: Option<String>,
    #[serde(default)]
    pub(crate) list_name: Option<String>,
    #[serde(default)]
    pub(crate) is_done: bool,
    #[serde(default)]
    pub(crate) read_only: bool,
    #[serde(default)]
    pub(crate) date_role: Option<String>,
    #[serde(default)]
    pub(crate) repeat_type: Option<String>,
    #[serde(default)]
    pub(crate) repeat_start_date: Option<String>,
    #[serde(default)]
    pub(crate) revision: Option<i64>,
    #[serde(default)]
    pub(crate) duration_minutes: Option<i64>,
    #[serde(default)]
    pub(crate) end_open: bool,
    #[serde(default)]
    pub(crate) marker: bool,
}

impl CalendarEvent {
    /// Return the item schedule field represented by this calendar entry.
    pub(crate) fn schedule_field(&self) -> &'static str {
        if self.date_role.as_deref() == Some("planned") {
            "planned"
        } else {
            "due"
        }
    }

    /// Return whether this task placement belongs to a repeating series.
    pub(crate) fn is_recurring(&self) -> bool {
        self.item_id.is_some_and(|item_id| item_id > 0)
            && !self.read_only
            && (self.kind == "occurrence"
                || (self.kind == "item"
                    && self
                        .repeat_type
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())))
    }

    /// Return whether this entry identifies an editable task schedule.
    pub(crate) fn can_edit_task(&self) -> bool {
        self.item_id.is_some_and(|item_id| item_id > 0)
            && matches!(self.kind.as_str(), "item" | "occurrence")
            && !self.read_only
    }

    /// Return a positive optimistic-locking revision, including for older payloads.
    pub(crate) fn schedule_revision(&self) -> i64 {
        self.revision.filter(|revision| *revision > 0).unwrap_or(1)
    }

    /// Parse the start as minutes after midnight. All-day entries have no time slot.
    pub(crate) fn start_minutes(&self) -> Option<u16> {
        if self.all_day {
            None
        } else {
            self.start_time.as_deref().and_then(parse_minutes)
        }
    }

    /// Resolve an explicit, duration-based, or thirty-minute default end slot.
    pub(crate) fn end_minutes(&self) -> Option<u16> {
        if self.all_day {
            return None;
        }
        let start = self.start_minutes();
        let explicit_end = self.end_time.as_deref().and_then(parse_minutes);
        if let (Some(start), Some(end)) = (start, explicit_end) {
            let end = if end < start { end + 24 * 60 } else { end };
            return Some(end.min(24 * 60));
        }
        if let Some(end) = explicit_end {
            return Some(end);
        }
        let start = start?;
        let duration = self
            .duration_minutes
            .and_then(|duration| u16::try_from(duration).ok())
            .unwrap_or(30);
        Some(start.saturating_add(duration).min(24 * 60))
    }
}

/// Typed response returned by `/calendar/range`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct CalendarRange {
    pub(crate) start: String,
    pub(crate) end: String,
    #[serde(default)]
    pub(crate) today: Option<String>,
    #[serde(default)]
    pub(crate) personal_list_id: Option<i64>,
    #[serde(default)]
    pub(crate) sources: Vec<CalendarSource>,
    #[serde(default)]
    pub(crate) events: Vec<CalendarEvent>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct CalendarSource {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) read_only: bool,
    #[serde(default)]
    pub(crate) can_edit: bool,
    #[serde(default)]
    pub(crate) personal: bool,
    #[serde(default)]
    pub(crate) list_id: Option<i64>,
    #[serde(default)]
    pub(crate) feed_id: Option<i64>,
}

/// A schedule move derived from a calendar entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScheduleMove {
    pub(crate) item_id: i64,
    pub(crate) role: String,
    pub(crate) occurrence_date: Option<String>,
    pub(crate) target_date: String,
    pub(crate) target_time: Option<String>,
    pub(crate) revision: i64,
    pub(crate) series_scope: String,
    pub(crate) repeat_start_date: Option<String>,
    pub(crate) source_repeat_start_date: Option<String>,
    pub(crate) duration_minutes: Option<i64>,
    pub(crate) end_date: Option<String>,
    pub(crate) end_time: Option<String>,
    source_date: String,
    source_start_date: Option<String>,
    all_day: bool,
    marker: bool,
}

impl ScheduleMove {
    /// Build a move while retaining the occurrence's time and span metadata.
    pub(crate) fn from_event(
        event: &CalendarEvent,
        target_date: String,
        target_time: Option<String>,
        series_scope: String,
    ) -> Self {
        let recurring = event.is_recurring();
        let recurring_segment = recurring
            && event
                .start_date
                .as_deref()
                .is_some_and(|start| start != event.date);
        let target_time = if event.all_day {
            Some(String::new())
        } else if recurring_segment {
            target_time
        } else {
            target_time.or_else(|| event.start_time.clone())
        };

        let recurrence_offset = recurring
            .then(|| crate::calendar_events::days_between(&event.date, &target_date).unwrap_or(0));
        let occurrence_date = recurring.then(|| event.date.clone());
        let repeat_start_date =
            (recurring && series_scope == "series" && target_date != event.date)
                .then(|| target_date.clone());
        let target_date = if recurring && series_scope == "series" {
            recurrence_offset
                .and_then(|offset| {
                    event
                        .start_date
                        .as_deref()
                        .and_then(|date| shift_iso_date(date, offset))
                })
                .unwrap_or(target_date)
        } else {
            target_date
        };
        let source_anchor = if recurring {
            event.date.clone()
        } else {
            event
                .start_date
                .clone()
                .unwrap_or_else(|| event.date.clone())
        };
        Self {
            item_id: event.item_id.unwrap_or_default(),
            role: event.schedule_field().to_string(),
            occurrence_date,
            target_date: target_date.clone(),
            target_time,
            revision: event.schedule_revision(),
            repeat_start_date,
            source_repeat_start_date: event.repeat_start_date.clone(),
            duration_minutes: event.duration_minutes,
            series_scope,
            end_date: event.end_date.clone(),
            end_time: event.end_time.clone(),
            source_date: source_anchor,
            source_start_date: event.start_date.clone(),
            all_day: event.all_day,
            marker: event.marker,
        }
    }

    /// Build the minimal schedule PATCH body without leaking the other role's fields.
    pub(crate) fn body(&self) -> Value {
        let mut body = Map::new();
        body.insert(
            "base_revision".to_string(),
            Value::from(self.revision.max(1)),
        );
        body.insert(
            format!("{}_date", self.role),
            Value::String(self.target_date.clone()),
        );
        if let Some(target_time) = &self.target_time {
            let time = if self.all_day { "" } else { target_time };
            body.insert(
                format!("{}_time", self.role),
                Value::String(time.to_string()),
            );
        }
        if let Some(occurrence_date) = &self.occurrence_date {
            body.insert(
                "occurrence_date".to_string(),
                Value::String(occurrence_date.clone()),
            );
            let series_scope = if self.series_scope == "series" {
                "series"
            } else {
                "one"
            };
            body.insert(
                "series_scope".to_string(),
                Value::String(series_scope.to_string()),
            );
        }
        if self.series_scope == "series" && self.occurrence_date.is_some() {
            let repeat_start = self
                .repeat_start_date
                .as_ref()
                .or(self.source_repeat_start_date.as_ref());
            if let Some(repeat_start_date) = repeat_start {
                let anchor = self.source_date.as_str();
                let target = self.target_date.as_str();
                if anchor != target {
                    body.insert(
                        "repeat_start_date".to_string(),
                        Value::String(repeat_start_date.clone()),
                    );
                }
            }
        }
        // Range entries paint synthetic segment clocks. Only the first segment
        // of a multi-day block carries the original end clock; other segments
        // must not write that clock back into the stored schedule.
        let multi_day = self
            .source_start_date
            .as_deref()
            .zip(self.end_date.as_deref())
            .is_some_and(|(start, end)| days_between(start, end).is_some_and(|days| days > 0));
        let owns_end =
            self.occurrence_date.is_none() && (!self.marker || self.duration_minutes.is_some());
        let valid_duration = (!multi_day && !self.all_day)
            .then_some(self.duration_minutes)
            .flatten()
            .filter(|duration| (15..=14 * 24 * 60).contains(duration) && duration % 15 == 0);
        if owns_end {
            if let Some(duration) = valid_duration {
                body.insert("duration_minutes".to_string(), Value::from(duration));
            }
        }
        if owns_end && valid_duration.is_none() {
            if let Some(end_date) = &self.end_date {
                let shifted_end = days_between(&self.source_date, &self.target_date)
                    .and_then(|offset| shift_iso_date(end_date, offset))
                    .unwrap_or_else(|| end_date.clone());
                body.insert("end_date".to_string(), Value::String(shifted_end));
                if !self.all_day && self.duration_minutes.is_none() {
                    if let Some(end_time) = &self.end_time {
                        body.insert("end_time".to_string(), Value::String(end_time.clone()));
                    }
                }
            }
        }
        Value::Object(body)
    }
}

/// Expose the transport-neutral body needed by the conflict-preserving API helper.
#[cfg(test)]
pub(crate) fn schedule_request_body(schedule_move: &ScheduleMove) -> Value {
    schedule_move.body()
}

/// Fetch and decode an ISO calendar range without natural-language date resolution.
#[cfg(test)]
pub(crate) async fn fetch_events(
    api: &ApiClient,
    start: &str,
    end: &str,
    list_id: Option<i64>,
    include_done: bool,
) -> Result<CalendarRange, String> {
    let value = fetch_calendar_range(
        api,
        RangeInput {
            start: start.to_string(),
            end: end.to_string(),
            list_ids: list_id.map(|list_id| vec![list_id]),
            include_done: Some(include_done),
            include_feeds: Some(list_id.is_none()),
            include_overdue: list_id.is_none(),
        },
    )
    .await?;
    serde_json::from_value(value)
        .map_err(|error| format!("invalid calendar range response: {error}"))
}

/// Parse a strict, valid Gregorian `YYYY-MM-DD` date.
pub(crate) fn parse_iso_date(raw: &str) -> Option<(i32, u32, u32)> {
    let bytes = raw.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
    {
        return None;
    }
    let year = raw.get(..4)?.parse::<i32>().ok()?;
    let month = raw.get(5..7)?.parse::<u32>().ok()?;
    let day = raw.get(8..)?.parse::<u32>().ok()?;
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some((year, month, day))
}

/// Convert a civil date to days since 1970-01-01 using Howard Hinnant's algorithm.
pub(crate) fn date_to_ordinal(year: i32, month: u32, day: u32) -> i64 {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Convert days since 1970-01-01 back to a civil date.
pub(crate) fn date_from_ordinal(ordinal: i64) -> (i32, u32, u32) {
    let days = ordinal + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    (
        (year + i64::from(month <= 2)) as i32,
        month as u32,
        day as u32,
    )
}

/// Shift an ISO date by a signed number of days, staying within four-digit years.
pub(crate) fn shift_iso_date(raw: &str, offset: i64) -> Option<String> {
    let (year, month, day) = parse_iso_date(raw)?;
    let ordinal = date_to_ordinal(year, month, day).checked_add(offset)?;
    let (year, month, day) = date_from_ordinal(ordinal);
    if !(1..=9999).contains(&year) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// Return the signed day count from `start` to `end`.
pub(crate) fn days_between(start: &str, end: &str) -> Option<i64> {
    let (start_year, start_month, start_day) = parse_iso_date(start)?;
    let (end_year, end_month, end_day) = parse_iso_date(end)?;
    Some(
        date_to_ordinal(end_year, end_month, end_day)
            - date_to_ordinal(start_year, start_month, start_day),
    )
}

/// Parse strict `HH:MM` as minutes after midnight.
pub(crate) fn parse_minutes(raw: &str) -> Option<u16> {
    let bytes = raw.as_bytes();
    if bytes.len() != 5
        || bytes[2] != b':'
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 2 || byte.is_ascii_digit())
    {
        return None;
    }
    let hour = raw.get(..2)?.parse::<u16>().ok()?;
    let minute = raw.get(3..)?.parse::<u16>().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(hour * 60 + minute)
}

/// Format minutes after midnight, allowing 24:00 as an exclusive end boundary.
#[cfg(test)]
pub(crate) fn format_minutes(minutes: i32) -> Option<String> {
    if !(0..=24 * 60).contains(&minutes) {
        return None;
    }
    Some(format!("{:02}:{:02}", minutes / 60, minutes % 60))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
        2 => 28,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::test_env::register_mock_server;

    fn event(date_role: Option<&str>) -> CalendarEvent {
        CalendarEvent {
            id: "item:42:2027-01-10".to_string(),
            kind: "item".to_string(),
            item_id: Some(42),
            list_id: Some(7),
            feed_id: None,
            focus_id: None,
            phase: None,
            source: None,
            started_at: None,
            ended_at: None,
            completed_at: None,
            note: None,
            title: "Example".to_string(),
            date: "2027-01-10".to_string(),
            start_date: Some("2027-01-10".to_string()),
            end_date: None,
            start_time: Some("09:15".to_string()),
            end_time: None,
            all_day: false,
            color: None,
            list_name: Some("Tasks".to_string()),
            is_done: false,
            read_only: false,
            date_role: date_role.map(str::to_string),
            repeat_type: None,
            repeat_start_date: None,
            revision: Some(4),
            duration_minutes: None,
            end_open: false,
            marker: false,
        }
    }

    async fn api_with_responses(
        responses: Vec<(u16, Value)>,
    ) -> (ApiClient, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let address = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{address}");
        let ready = register_mock_server(base_url.clone());
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let mut requests = Vec::new();
            for (status, response) in responses {
                let (mut stream, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .expect("test server accept timed out")
                        .expect("request should connect");
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                let expected_length = loop {
                    let read = stream.read(&mut chunk).await.expect("request should read");
                    assert!(read > 0, "request should end after complete headers");
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(header_end) = buffer.windows(4).position(|part| part == b"\r\n\r\n")
                    {
                        let headers = String::from_utf8_lossy(&buffer[..header_end]);
                        let content_length = headers
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|value| value.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        break header_end + 4 + content_length;
                    }
                };
                while buffer.len() < expected_length {
                    let read = stream
                        .read(&mut chunk)
                        .await
                        .expect("request body should read");
                    assert!(read > 0, "request should contain its complete body");
                    buffer.extend_from_slice(&chunk[..read]);
                }
                requests.push(String::from_utf8(buffer).expect("request should be UTF-8"));
                let payload = response.to_string();
                let headers = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                stream
                    .write_all(headers.as_bytes())
                    .await
                    .expect("response headers should write");
                stream
                    .write_all(payload.as_bytes())
                    .await
                    .expect("response body should write");
            }
            requests
        });
        (ApiClient::for_tests(&base_url), handle)
    }

    fn query_values(request: &str) -> Vec<(String, String)> {
        let target = request
            .split_whitespace()
            .nth(1)
            .expect("request should contain a target");
        reqwest::Url::parse(&format!("http://calendar.test{target}"))
            .expect("request target should be a URL")
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    }

    #[kramli_test_macros::test]
    fn sparse_range_fixture_deserializes_with_safe_defaults() {
        let range: CalendarRange = serde_json::from_value(json!({
            "start": "2027-01-01",
            "end": "2027-01-31",
            "events": [{
                "id": "item:42:2027-01-10",
                "kind": "item",
                "title": "Example",
                "date": "2027-01-10"
            }]
        }))
        .expect("sparse range should deserialize");

        assert_eq!(range.today, None);
        assert_eq!(range.events.len(), 1);
        let event = &range.events[0];
        assert_eq!(event.item_id, None);
        assert_eq!(event.start_time, None);
        assert!(!event.all_day);
        assert!(!event.is_done);
        assert!(!event.read_only);
        assert!(!event.end_open);
        assert!(!event.marker);
        assert_eq!(event.schedule_revision(), 1);
    }

    #[kramli_test_macros::test]
    fn complete_range_fixture_preserves_all_event_fields() {
        let payload = json!({
            "start": "2027-01-01",
            "end": "2027-01-31",
            "today": "2027-01-11",
            "events": [{
                "id": "occurrence:42:2027-01-10",
                "kind": "occurrence",
                "item_id": 42,
                "list_id": 7,
                "feed_id": 8,
                "focus_id": 9,
                "title": "Example",
                "date": "2027-01-10",
                "start_date": "2027-01-10",
                "end_date": "2027-01-12",
                "start_time": "10:00",
                "end_time": "11:30",
                "all_day": false,
                "color": "#abcdef",
                "list_name": "Tasks",
                "is_done": true,
                "read_only": true,
                "date_role": "planned",
                "repeat_type": "weekly",
                "revision": 6,
                "duration_minutes": 90,
                "end_open": true,
                "marker": true
            }]
        });
        let range: CalendarRange =
            serde_json::from_value(payload.clone()).expect("complete range should deserialize");

        let event = &range.events[0];
        assert_eq!(range.today.as_deref(), Some("2027-01-11"));
        assert_eq!(range.start, "2027-01-01");
        assert_eq!(range.end, "2027-01-31");
        assert_eq!(event.id, "occurrence:42:2027-01-10");
        assert_eq!(event.kind, "occurrence");
        assert_eq!(event.title, "Example");
        assert_eq!(event.date, "2027-01-10");
        assert_eq!(event.item_id, Some(42));
        assert_eq!(event.list_id, Some(7));
        assert_eq!(event.feed_id, Some(8));
        assert_eq!(event.focus_id, Some(9));
        assert_eq!(event.start_date.as_deref(), Some("2027-01-10"));
        assert_eq!(event.end_date.as_deref(), Some("2027-01-12"));
        assert_eq!(event.start_time.as_deref(), Some("10:00"));
        assert_eq!(event.end_time.as_deref(), Some("11:30"));
        assert_eq!(event.color.as_deref(), Some("#abcdef"));
        assert_eq!(event.list_name.as_deref(), Some("Tasks"));
        assert_eq!(event.date_role.as_deref(), Some("planned"));
        assert_eq!(event.repeat_type.as_deref(), Some("weekly"));
        assert_eq!(event.duration_minutes, Some(90));
        assert!(!event.all_day);
        assert_eq!(event.start_minutes(), Some(600));
        assert_eq!(event.end_minutes(), Some(690));
        assert!(event.is_done && event.read_only && event.end_open && event.marker);
        assert_eq!(event.schedule_revision(), 6);
    }

    #[kramli_test_macros::test]
    fn event_roles_recurrence_editability_and_revisions_follow_schedule_rules() {
        let mut planned = event(Some("planned"));
        assert_eq!(planned.schedule_field(), "planned");
        assert!(planned.can_edit_task());
        assert!(!planned.is_recurring());

        planned.kind = "occurrence".to_string();
        assert!(planned.is_recurring());
        planned.kind = "feed".to_string();
        planned.repeat_type = Some("weekly".to_string());
        assert!(!planned.is_recurring());
        assert!(!planned.can_edit_task());
        planned.kind = "item".to_string();
        assert!(
            planned.is_recurring(),
            "supplemental placements retain series identity"
        );
        planned.item_id = Some(0);
        assert!(!planned.can_edit_task());
        planned.item_id = Some(42);
        planned.read_only = true;
        assert!(!planned.can_edit_task());
        planned.repeat_type = Some(" ".to_string());
        assert!(!planned.is_recurring());

        let mut due = event(None);
        assert_eq!(due.schedule_field(), "due");
        due.date_role = Some("other".to_string());
        assert_eq!(due.schedule_field(), "due");
        due.revision = Some(0);
        assert_eq!(due.schedule_revision(), 1);
        due.revision = Some(-3);
        assert_eq!(due.schedule_revision(), 1);
        due.revision = Some(8);
        assert_eq!(due.schedule_revision(), 8);
    }

    #[kramli_test_macros::test]
    fn due_move_preserves_role_time_and_span_without_touching_planned_fields() {
        let mut event = event(Some("due"));
        event.end_date = Some("2027-01-12".to_string());
        event.end_time = Some("11:00".to_string());
        let schedule_move =
            ScheduleMove::from_event(&event, "2027-01-20".to_string(), None, "series".to_string());

        assert_eq!(schedule_move.occurrence_date, None);
        assert_eq!(schedule_move.end_date.as_deref(), Some("2027-01-12"));
        assert_eq!(schedule_move.revision, 4);
        assert_eq!(
            schedule_request_body(&schedule_move),
            json!({
                "base_revision": 4,
                "due_date": "2027-01-20",
                "due_time": "09:15",
                "end_date": "2027-01-22",
                "end_time": "11:00"
            })
        );
        let body = schedule_move.body();
        assert!(body.get("planned_date").is_none());
        assert!(body.get("planned_time").is_none());
        assert!(body.get("occurrence_date").is_none());
        assert!(body.get("series_scope").is_none());
    }

    #[kramli_test_macros::test]
    fn planned_move_shifts_span_across_month_and_preserves_end_time() {
        let mut event = event(Some("planned"));
        event.end_date = Some("2028-03-01".to_string());
        event.end_time = Some("10:45".to_string());
        event.date = "2028-02-28".to_string();
        event.start_date = Some("2028-02-28".to_string());
        let schedule_move = ScheduleMove::from_event(
            &event,
            "2028-03-02".to_string(),
            Some("14:20".to_string()),
            "one".to_string(),
        );

        assert_eq!(schedule_move.end_date.as_deref(), Some("2028-03-01"));
        assert_eq!(
            schedule_move.body(),
            json!({
                "base_revision": 4,
                "planned_date": "2028-03-02",
                "planned_time": "14:20",
                "end_date": "2028-03-04",
                "end_time": "10:45"
            })
        );
        let body = schedule_move.body();
        assert!(body.get("due_date").is_none());
        assert!(body.get("due_time").is_none());
    }

    #[kramli_test_macros::test]
    fn planned_move_without_end_date_does_not_invent_a_span() {
        let mut event = event(Some("planned"));
        event.end_time = Some("10:45".to_string());
        let schedule_move =
            ScheduleMove::from_event(&event, "2027-01-11".to_string(), None, "one".to_string());
        let body = schedule_move.body();
        assert_eq!(body["planned_time"], "09:15");
        assert!(body.get("end_date").is_none());
        assert!(body.get("end_time").is_none());
    }

    #[kramli_test_macros::test]
    fn recurring_moves_include_original_occurrence_and_selected_scope() {
        let mut event = event(Some("planned"));
        event.kind = "occurrence".to_string();
        event.repeat_type = Some("daily".to_string());
        event.end_date = Some("2027-01-11".to_string());
        event.end_time = Some("10:15".to_string());

        let one =
            ScheduleMove::from_event(&event, "2027-01-12".to_string(), None, "one".to_string());
        assert_eq!(one.occurrence_date.as_deref(), Some("2027-01-10"));
        assert_eq!(
            one.body(),
            json!({
                "base_revision": 4,
                "planned_date": "2027-01-12",
                "planned_time": "09:15",
                "occurrence_date": "2027-01-10",
                "series_scope": "one"
            })
        );

        let series = ScheduleMove::from_event(
            &event,
            "2027-01-12".to_string(),
            Some("16:00".to_string()),
            "series".to_string(),
        );
        assert_eq!(series.body()["occurrence_date"], "2027-01-10");
        assert_eq!(series.body()["series_scope"], "series");
        assert_eq!(series.body()["planned_time"], "16:00");
        assert_eq!(series.body()["repeat_start_date"], "2027-01-12");
        assert!(series.body().get("end_date").is_none());
        assert!(series.body().get("end_time").is_none());
    }

    #[kramli_test_macros::test]
    fn moving_an_occurrence_anchors_the_series_and_preserves_multi_day_spans() {
        let mut event = event(Some("planned"));
        event.kind = "occurrence".to_string();
        event.repeat_type = Some("weekly".to_string());
        event.start_date = Some("2027-01-03".to_string());
        event.end_date = Some("2027-01-05".to_string());
        event.start_time = Some("00:00".to_string());
        event.end_time = Some("10:15".to_string());
        event.duration_minutes = Some(615);

        let one =
            ScheduleMove::from_event(&event, "2027-01-12".to_string(), None, "one".to_string());
        assert_eq!(one.target_date, "2027-01-12");
        assert_eq!(one.body()["occurrence_date"], "2027-01-10");
        assert_eq!(one.body()["planned_date"], "2027-01-12");
        assert!(one.body().get("planned_time").is_none());
        assert!(one.body().get("end_date").is_none());
        assert!(one.body().get("duration_minutes").is_none());
        assert!(one.body().get("end_time").is_none());

        let series =
            ScheduleMove::from_event(&event, "2027-01-12".to_string(), None, "series".to_string());
        assert_eq!(series.target_date, "2027-01-05");
        assert_eq!(series.body()["repeat_start_date"], "2027-01-12");
        assert!(series.body().get("end_date").is_none());
        assert!(series.body().get("end_time").is_none());
    }

    #[kramli_test_macros::test]
    fn same_day_span_keeps_its_duration_instead_of_a_painted_end_clock() {
        let mut event = event(Some("planned"));
        event.start_time = Some("23:30".to_string());
        event.end_date = Some("2027-01-10".to_string());
        event.end_time = Some("23:59".to_string());
        event.duration_minutes = Some(90);
        let moved =
            ScheduleMove::from_event(&event, "2027-01-20".to_string(), None, "series".to_string());
        assert_eq!(moved.body()["duration_minutes"], 90);
        assert!(moved.body().get("end_date").is_none());
        assert!(moved.body().get("end_time").is_none());
    }

    #[kramli_test_macros::test]
    fn all_day_move_clears_role_time_and_has_no_minute_slots() {
        let mut event = event(Some("planned"));
        event.all_day = true;
        event.end_date = Some("2027-01-11".to_string());
        let schedule_move =
            ScheduleMove::from_event(&event, "2027-01-12".to_string(), None, "one".to_string());

        assert_eq!(event.start_minutes(), None);
        assert_eq!(event.end_minutes(), None);
        assert_eq!(schedule_move.target_time.as_deref(), Some(""));
        assert_eq!(schedule_move.body()["planned_time"], "");
        assert_eq!(schedule_move.body()["end_date"], "2027-01-13");
        assert!(schedule_move.body().get("end_time").is_none());
    }

    #[kramli_test_macros::test]
    fn supplemental_due_marker_does_not_move_shared_appointment_end() {
        let mut event = event(Some("due"));
        event.marker = true;
        event.start_date = Some("2027-01-09".to_string());
        event.end_date = Some("2027-01-12".to_string());
        event.end_time = Some("18:00".to_string());
        let schedule_move =
            ScheduleMove::from_event(&event, "2027-01-20".to_string(), None, "series".to_string());
        assert_eq!(
            schedule_move.body(),
            json!({
                "base_revision": 4,
                "due_date": "2027-01-20",
                "due_time": "09:15"
            })
        );
    }

    #[kramli_test_macros::test]
    fn valid_duration_wins_over_painted_segment_end_clocks() {
        let mut event = event(Some("planned"));
        event.duration_minutes = Some(90);
        event.end_date = Some("2027-01-10".to_string());
        event.end_time = Some("23:59".to_string());
        let schedule_move = ScheduleMove::from_event(
            &event,
            "2027-01-20".to_string(),
            Some("14:00".to_string()),
            "one".to_string(),
        );
        assert_eq!(
            schedule_move.body(),
            json!({
                "base_revision": 4,
                "planned_date": "2027-01-20",
                "planned_time": "14:00",
                "duration_minutes": 90
            })
        );
    }

    #[kramli_test_macros::test]
    fn minute_slots_use_explicit_end_duration_default_and_midnight_cap() {
        let mut event = event(None);
        event.end_time = Some("10:05".to_string());
        event.duration_minutes = Some(120);
        assert_eq!(event.start_minutes(), Some(555));
        assert_eq!(event.end_minutes(), Some(605));

        event.end_time = None;
        assert_eq!(event.end_minutes(), Some(675));
        event.duration_minutes = None;
        assert_eq!(event.end_minutes(), Some(585));

        event.start_time = Some("23:50".to_string());
        assert_eq!(event.end_minutes(), Some(1440));
        event.end_time = Some("00:10".to_string());
        assert_eq!(event.end_minutes(), Some(1440));

        event.start_time = Some("not-a-time".to_string());
        event.end_time = None;
        assert_eq!(event.end_minutes(), None);
        event.start_time = None;
        event.end_time = Some("08:30".to_string());
        assert_eq!(event.end_minutes(), Some(510));
    }

    #[kramli_test_macros::test]
    fn strict_time_parser_and_formatter_cover_boundaries() {
        assert_eq!(parse_minutes("00:00"), Some(0));
        assert_eq!(parse_minutes("09:15"), Some(555));
        assert_eq!(parse_minutes("23:59"), Some(1439));
        assert_eq!(parse_minutes("24:00"), None);
        assert_eq!(parse_minutes("12:60"), None);
        assert_eq!(parse_minutes("9:15"), None);
        assert_eq!(parse_minutes("09:15:00"), None);
        assert_eq!(parse_minutes("09-15"), None);
        assert_eq!(format_minutes(0).as_deref(), Some("00:00"));
        assert_eq!(format_minutes(555).as_deref(), Some("09:15"));
        assert_eq!(format_minutes(1440).as_deref(), Some("24:00"));
        assert_eq!(format_minutes(-1), None);
        assert_eq!(format_minutes(1441), None);
    }

    #[kramli_test_macros::test]
    fn civil_date_helpers_round_trip_leap_days_and_boundaries() {
        for date in [
            "0001-01-01",
            "1970-01-01",
            "2000-02-29",
            "2028-02-29",
            "9999-12-31",
        ] {
            let (year, month, day) = parse_iso_date(date).expect("fixture date should be valid");
            let ordinal = date_to_ordinal(year, month, day);
            assert_eq!(date_from_ordinal(ordinal), (year, month, day));
            assert_eq!(shift_iso_date(date, 0).as_deref(), Some(date));
        }
        assert_eq!(date_to_ordinal(1970, 1, 1), 0);
        assert_eq!(date_from_ordinal(0), (1970, 1, 1));
        assert_eq!(
            shift_iso_date("2028-02-28", 1).as_deref(),
            Some("2028-02-29")
        );
        assert_eq!(
            shift_iso_date("2028-02-29", 1).as_deref(),
            Some("2028-03-01")
        );
        assert_eq!(
            shift_iso_date("2027-12-31", 1).as_deref(),
            Some("2028-01-01")
        );
        assert_eq!(
            shift_iso_date("2028-01-01", -1).as_deref(),
            Some("2027-12-31")
        );
        assert_eq!(days_between("2028-02-28", "2028-03-01"), Some(2));
        assert_eq!(days_between("2027-01-10", "2027-01-05"), Some(-5));
        assert_eq!(days_between("2027-01-10", "2027-01-12"), Some(2));
        assert_eq!(days_between("2028-03-01", "2028-02-28"), Some(-2));
    }

    #[kramli_test_macros::test]
    fn iso_date_parser_rejects_invalid_gregorian_and_non_iso_values() {
        for invalid in [
            "",
            "2027-1-01",
            "2027-01-1",
            "2027/01/01",
            "2027-01-01T10:00:00Z",
            "0000-01-01",
            "2027-00-01",
            "2027-13-01",
            "2027-04-31",
            "2027-02-29",
            "1900-02-29",
            "2027-01-00",
        ] {
            assert_eq!(
                parse_iso_date(invalid),
                None,
                "accepted invalid date {invalid}"
            );
        }
        assert_eq!(parse_iso_date("2000-02-29"), Some((2000, 2, 29)));
        assert_eq!(shift_iso_date("2027-02-29", 1), None);
        assert_eq!(shift_iso_date("9999-12-31", 1), None);
        assert_eq!(days_between("not-a-date", "2027-01-01"), None);
    }

    #[kramli_test_macros::tokio_test]
    async fn typed_fetch_uses_one_iso_range_request_and_decodes_sparse_events() {
        let (api, requests) = api_with_responses(vec![(
            200,
            json!({
                "start": "2027-01-01",
                "end": "2027-01-31",
                "today": "2027-01-11",
                "events": [{
                    "id": "item:42:2027-01-10",
                    "kind": "item",
                    "item_id": 42,
                    "title": "Example",
                    "date": "2027-01-10"
                }]
            }),
        )])
        .await;

        let range = fetch_events(&api, "2027-01-01", "2027-01-31", None, true)
            .await
            .expect("ISO range should fetch successfully");
        assert_eq!(range.events.len(), 1);
        assert_eq!(range.events[0].item_id, Some(42));
        assert!(!range.events[0].all_day);

        let requests = requests.await.expect("test server should finish");
        assert_eq!(
            requests.len(),
            1,
            "ISO dates must not invoke schedule preview"
        );
        assert!(requests[0].starts_with("GET /api/calendar/range?"));
        assert_eq!(
            query_values(&requests[0]),
            vec![
                ("from".to_string(), "2027-01-01".to_string()),
                ("to".to_string(), "2027-01-31".to_string()),
                ("include_done".to_string(), "true".to_string()),
                ("include_feeds".to_string(), "true".to_string()),
                ("include_overdue".to_string(), "1".to_string()),
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn typed_fetch_scopes_to_a_list_and_disables_feeds() {
        let (api, requests) = api_with_responses(vec![(
            200,
            json!({"start": "2027-02-01", "end": "2027-02-02", "events": []}),
        )])
        .await;

        let range = fetch_events(&api, "2027-02-01", "2027-02-02", Some(7), false)
            .await
            .expect("list range should fetch successfully");
        assert!(range.events.is_empty());
        assert_eq!(range.today, None);

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests.len(), 1);
        assert_eq!(
            query_values(&requests[0]),
            vec![
                ("from".to_string(), "2027-02-01".to_string()),
                ("to".to_string(), "2027-02-02".to_string()),
                ("list_ids".to_string(), "7".to_string()),
                ("include_done".to_string(), "false".to_string()),
                ("include_feeds".to_string(), "false".to_string()),
                ("include_overdue".to_string(), "0".to_string()),
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn typed_fetch_reports_http_and_deserialization_errors() {
        let (api, requests) = api_with_responses(vec![
            (409, json!({"error": "revision conflict", "revision": 9})),
            (
                200,
                json!({"start": "2027-02-01", "end": "2027-02-02", "events": {}}),
            ),
        ])
        .await;

        let http_error = fetch_events(&api, "2027-02-01", "2027-02-02", None, false)
            .await
            .expect_err("HTTP errors should not deserialize as a range");
        assert!(!http_error.is_empty());
        let decode_error = fetch_events(&api, "2027-02-01", "2027-02-02", None, false)
            .await
            .expect_err("an object instead of an event list should fail to decode");
        assert!(decode_error.contains("invalid calendar range response"));

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests.len(), 2);
        assert!(requests
            .iter()
            .all(|request| request.starts_with("GET /api/calendar/range?")));
    }
}
