use serde_json::{json, Value};

use crate::api::ApiClient;
use crate::i18n::{tr, tr_args};

const MAX_SCHEDULE_PHRASE_CHARS: usize = 180;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ResolvedDay {
    pub(crate) date: Option<String>,
    pub(crate) time: Option<String>,
    pub(crate) end_date: Option<String>,
    pub(crate) end_time: Option<String>,
}

impl ResolvedDay {
    fn cleared() -> Self {
        Self::default()
    }

    fn iso(date: String) -> Self {
        Self {
            date: Some(date),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SentenceSchedule {
    pub(crate) field: String,
    pub(crate) date: String,
    pub(crate) time: Option<String>,
    pub(crate) end_date: Option<String>,
    pub(crate) end_time: Option<String>,
    pub(crate) matched_text: Option<String>,
    pub(crate) matched_start: Option<usize>,
    pub(crate) matched_end: Option<usize>,
}

/// Return whether a value is an actual ISO calendar date, not just a date-shaped string.
pub(crate) fn is_iso_calendar_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
    {
        return false;
    }
    let Some(year) = value.get(..4).and_then(|part| part.parse::<u16>().ok()) else {
        return false;
    };
    let Some(month) = value.get(5..7).and_then(|part| part.parse::<u8>().ok()) else {
        return false;
    };
    let Some(day) = value.get(8..).and_then(|part| part.parse::<u8>().ok()) else {
        return false;
    };
    if year == 0 || month == 0 {
        return false;
    }
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days_in_month).contains(&day)
}

/// Resolve one schedule phrase through the account-aware server parser.
pub(crate) async fn resolve_calendar_day(
    api: &ApiClient,
    phrase: &str,
) -> Result<ResolvedDay, String> {
    let phrase = phrase.trim();
    if phrase.is_empty() {
        return Ok(ResolvedDay::cleared());
    }
    if is_iso_calendar_date(phrase) {
        return Ok(ResolvedDay::iso(phrase.to_string()));
    }
    validate_phrase_length(phrase)?;
    let response: Value = api
        .post("/schedule/preview", &json!({"phrases": [phrase]}))
        .await?;
    let result = response
        .get("results")
        .and_then(Value::as_array)
        .and_then(|results| results.first());
    if result
        .and_then(|result| result.get("unavailable"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Err(schedule_parse_error("schedule-parse-unavailable", phrase));
    }
    let Some(date) = result
        .and_then(|result| result.get("date"))
        .and_then(Value::as_str)
        .filter(|date| is_iso_calendar_date(date))
    else {
        return Err(schedule_parse_error("schedule-parse-unreadable", phrase));
    };
    Ok(ResolvedDay {
        date: Some(date.to_string()),
        time: optional_response_string(result, "time"),
        end_date: optional_response_string(result, "end_date"),
        end_time: optional_response_string(result, "end_time"),
    })
}

/// Resolve dates embedded in quick-add text without changing the text itself.
///
/// Parsing is best-effort here: a parser outage must not prevent item creation.
pub(crate) async fn resolve_sentence_schedule(
    api: &ApiClient,
    sentence: &str,
) -> Result<Option<SentenceSchedule>, String> {
    resolve_sentence_schedule_with_context(api, sentence, "due", None).await
}

pub(crate) async fn resolve_sentence_schedule_with_context(
    api: &ApiClient,
    sentence: &str,
    default_field: &str,
    reference_date: Option<&str>,
) -> Result<Option<SentenceSchedule>, String> {
    let sentence = sentence.trim();
    if sentence.is_empty() {
        return Ok(None);
    }
    let mut request = json!({"sentence": sentence, "default_field": default_field});
    if let Some(date) = reference_date {
        request["reference_date"] = Value::String(date.to_string());
    }
    let Ok(response) = api.post::<_, Value>("/schedule/preview", &request).await else {
        return Ok(None);
    };
    if response
        .get("match")
        .and_then(|candidate| candidate.get("unavailable"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Ok(None);
    }
    let candidates = response.get("matches").and_then(Value::as_array);
    let candidate = response
        .get("match")
        .filter(|candidate| !candidate.is_null())
        .or_else(|| candidates.and_then(|matches| matches.first()));
    let Some(candidate) = candidate else {
        return Ok(None);
    };
    let Some(date) = candidate.get("date").and_then(Value::as_str) else {
        return Ok(None);
    };
    // The server's condensed `match` object omits `field`; its first detailed
    // match carries the selected field. Without this fallback, valid relative
    // dates such as "tomorrow at 12 PM" disappear from quick add.
    let Some(field) = candidate
        .get("field")
        .and_then(Value::as_str)
        .or_else(|| {
            candidates
                .and_then(|matches| matches.first())
                .and_then(|first| first.get("field"))
                .and_then(Value::as_str)
        })
        .or_else(|| candidates.is_some().then_some(default_field))
    else {
        return Ok(None);
    };
    let matched_text = optional_response_string(Some(candidate), "span").or_else(|| {
        match (
            optional_response_index(candidate, "start"),
            optional_response_index(candidate, "end"),
        ) {
            (Some(start), Some(end)) => slice_response_span(sentence, start, end),
            _ => None,
        }
    });
    Ok(Some(SentenceSchedule {
        field: field.to_string(),
        date: date.to_string(),
        time: optional_response_string(Some(candidate), "time"),
        end_date: optional_response_string(Some(candidate), "end_date"),
        end_time: optional_response_string(Some(candidate), "end_time"),
        matched_text,
        matched_start: optional_response_index(candidate, "start"),
        matched_end: optional_response_index(candidate, "end"),
    }))
}

fn optional_response_index(value: &Value, key: &str) -> Option<usize> {
    value
        .get(key)?
        .as_u64()
        .and_then(|index| usize::try_from(index).ok())
}

/// The server indexes sentence spans by Unicode scalar value, not UTF-8 bytes.
pub(crate) fn remove_sentence_schedule_span(
    sentence: &str,
    start: usize,
    end: usize,
) -> Option<String> {
    if start >= end || end > sentence.chars().count() {
        return None;
    }
    let byte_start = sentence
        .char_indices()
        .nth(start)
        .map(|(index, _)| index)
        .unwrap_or(sentence.len());
    let byte_end = sentence
        .char_indices()
        .nth(end)
        .map(|(index, _)| index)
        .unwrap_or(sentence.len());
    let remaining = format!("{}{}", &sentence[..byte_start], &sentence[byte_end..]);
    let remaining = remaining.split_whitespace().collect::<Vec<_>>().join(" ");
    (!remaining.is_empty()).then_some(remaining)
}

fn slice_response_span(sentence: &str, start: usize, end: usize) -> Option<String> {
    if start >= end || end > sentence.chars().count() {
        return None;
    }
    Some(sentence.chars().skip(start).take(end - start).collect())
}

fn validate_phrase_length(phrase: &str) -> Result<(), String> {
    if phrase.chars().count() > MAX_SCHEDULE_PHRASE_CHARS {
        return Err(tr("schedule-phrase-too-long"));
    }
    Ok(())
}

fn schedule_parse_error(key: &str, phrase: &str) -> String {
    tr_args(key, &[("phrase", phrase.to_string())])
}

fn optional_response_string(value: Option<&Value>, key: &str) -> Option<String> {
    value?
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::test_env::register_mock_server;

    async fn api_with_response(
        status: u16,
        response: Value,
    ) -> (ApiClient, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let address = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{address}");
        let ready = register_mock_server(base_url.clone());
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("test server accept timed out")
                .expect("request should connect");
            let mut buffer = Vec::new();
            let mut chunk = [0_u8; 4096];
            let expected_length = loop {
                let read = stream.read(&mut chunk).await.expect("request should read");
                assert!(read > 0, "request should not end before its body");
                buffer.extend_from_slice(&chunk[..read]);
                if let Some(header_end) = buffer.windows(4).position(|part| part == b"\r\n\r\n") {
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
                assert!(read > 0, "request should contain its full JSON body");
                buffer.extend_from_slice(&chunk[..read]);
            }
            let payload = response.to_string();
            let headers = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(payload.as_bytes()).await.unwrap();
            String::from_utf8(buffer).expect("request should be UTF-8")
        });
        (ApiClient::for_tests(&base_url), handle)
    }

    fn request_body(request: &str) -> Value {
        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
    }

    #[kramli_test_macros::test]
    fn iso_calendar_dates_validate_month_lengths_and_leap_years() {
        for valid in ["2026-12-26", "2024-02-29", "2000-02-29"] {
            assert!(is_iso_calendar_date(valid), "{valid} should be valid");
        }
        for invalid in [
            "today",
            "2026-99-99",
            "2025-02-29",
            "1900-02-29",
            "2026-00-10",
            "2026-01-00",
            "2026-04-31",
            "2026-02-30",
            "2026-13-01",
            "0000-01-01",
            "٢٠٢٦-١٢-٢٦",
            "abcd-ef-gh",
            " 2026-12-26",
        ] {
            assert!(
                !is_iso_calendar_date(invalid),
                "{invalid} should be invalid"
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn iso_day_and_empty_input_resolve_without_network_requests() {
        let api = ApiClient::for_tests("http://127.0.0.1:9");
        assert_eq!(
            resolve_calendar_day(&api, " 2026-12-26 ").await.unwrap(),
            ResolvedDay::iso("2026-12-26".to_string())
        );
        assert_eq!(
            resolve_calendar_day(&api, " \t ").await.unwrap(),
            ResolvedDay::cleared()
        );
        assert!(resolve_sentence_schedule(&api, "").await.unwrap().is_none());
    }

    #[kramli_test_macros::tokio_test]
    async fn phrase_resolution_sends_preview_and_returns_schedule_fields() {
        let (api, request) = api_with_response(
            200,
            json!({"results": [{"text": "morgen 14:30", "date": "2026-12-27", "time": "14:30", "end_date": "2026-12-28", "end_time": "15:45"}]}),
        )
        .await;
        assert_eq!(
            resolve_calendar_day(&api, " morgen 14:30 ").await.unwrap(),
            ResolvedDay {
                date: Some("2026-12-27".to_string()),
                time: Some("14:30".to_string()),
                end_date: Some("2026-12-28".to_string()),
                end_time: Some("15:45".to_string()),
            }
        );
        let request = request.await.unwrap();
        assert!(request.starts_with("POST /api/schedule/preview HTTP/1.1"));
        assert_eq!(request_body(&request), json!({"phrases": ["morgen 14:30"]}));
    }

    #[kramli_test_macros::tokio_test]
    async fn phrase_resolution_reports_unavailable_and_unreadable_results() {
        let phrase = "nächsten Freitag";
        let (api, request) = api_with_response(
            200,
            json!({"results": [{"text": phrase, "date": null, "unavailable": true}]}),
        )
        .await;
        let error = resolve_calendar_day(&api, phrase).await.unwrap_err();
        assert_eq!(
            error,
            tr_args(
                "schedule-parse-unavailable",
                &[("phrase", phrase.to_string())]
            )
        );
        assert!(error.contains(phrase));
        request.await.unwrap();

        let (api, request) =
            api_with_response(200, json!({"results": [{"text": phrase, "date": null}]})).await;
        let error = resolve_calendar_day(&api, phrase).await.unwrap_err();
        assert_eq!(
            error,
            tr_args(
                "schedule-parse-unreadable",
                &[("phrase", phrase.to_string())]
            )
        );
        request.await.unwrap();
    }

    #[kramli_test_macros::tokio_test]
    async fn overlong_phrase_is_rejected_without_network_request() {
        let api = ApiClient::for_tests("http://127.0.0.1:9");
        let phrase = "morgen ".repeat(26);
        let error = resolve_calendar_day(&api, &phrase).await.unwrap_err();
        assert_eq!(error, tr("schedule-phrase-too-long"));
    }

    #[kramli_test_macros::tokio_test]
    async fn sentence_resolution_returns_first_match_and_original_request_text() {
        let sentence = "Zahnarzt morgen 14:30";
        let (api, request) = api_with_response(
            200,
            json!({
                "match": null,
                "matches": [
                    {"span": "morgen 14:30", "start": 9, "end": 21, "field": "planned", "date": "2026-12-27", "time": "14:30", "end_date": "2026-12-27", "end_time": "15:00"},
                    {"span": [0, 3], "field": "due", "date": "2027-01-01", "time": null}
                ]
            }),
        )
        .await;
        assert_eq!(
            resolve_sentence_schedule(&api, sentence).await.unwrap(),
            Some(SentenceSchedule {
                field: "planned".to_string(),
                date: "2026-12-27".to_string(),
                time: Some("14:30".to_string()),
                end_date: Some("2026-12-27".to_string()),
                end_time: Some("15:00".to_string()),
                matched_text: Some("morgen 14:30".to_string()),
                matched_start: Some(9),
                matched_end: Some(21),
            })
        );
        assert_eq!(
            request_body(&request.await.unwrap()),
            json!({"sentence": sentence, "default_field": "due"})
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn condensed_match_uses_requested_default_when_detailed_field_is_absent() {
        let (api, request) = api_with_response(
            200,
            json!({
                "match": {"date": "2026-12-30", "span": "tomorrow", "start": 0, "end": 8},
                "matches": [{"date": "2026-12-30", "span": "tomorrow", "start": 0, "end": 8}]
            }),
        )
        .await;
        let schedule = resolve_sentence_schedule(&api, "tomorrow")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(schedule.field, "due");
        assert_eq!(schedule.date, "2026-12-30");
        request.await.unwrap();
    }

    #[kramli_test_macros::tokio_test]
    async fn condensed_match_uses_detailed_match_field_for_relative_time() {
        let (api, request) = api_with_response(
            200,
            json!({
                "match": {"date": "2026-12-30", "end": 17, "end_date": null, "end_time": null,
                    "span": "tomorrow at 12 PM", "start": 0, "time": "12:00"},
                "matches": [{"canSwitch": true, "date": "2026-12-30", "end": 17,
                    "end_date": null, "end_time": null, "field": "due", "source": "relative",
                    "span": "tomorrow at 12 PM", "start": 0, "time": "12:00"}],
                "results": []
            }),
        )
        .await;
        assert_eq!(
            resolve_sentence_schedule(&api, "tomorrow at 12 PM")
                .await
                .unwrap(),
            Some(SentenceSchedule {
                field: "due".into(),
                date: "2026-12-30".into(),
                time: Some("12:00".into()),
                end_date: None,
                end_time: None,
                matched_text: Some("tomorrow at 12 PM".into()),
                matched_start: Some(0),
                matched_end: Some(17),
            })
        );
        request.await.unwrap();
    }

    #[kramli_test_macros::tokio_test]
    async fn sentence_resolution_falls_back_on_server_error_network_and_no_match() {
        let (api, request) = api_with_response(500, json!({"error": "offline"})).await;
        assert_eq!(
            resolve_sentence_schedule(&api, "Zahnarzt morgen")
                .await
                .unwrap(),
            None
        );
        request.await.unwrap();

        let offline = ApiClient::for_tests("http://127.0.0.1:9");
        assert_eq!(
            resolve_sentence_schedule(&offline, "Zahnarzt morgen")
                .await
                .unwrap(),
            None
        );

        let (api, request) = api_with_response(200, json!({"match": {"unavailable": true}})).await;
        assert_eq!(
            resolve_sentence_schedule(&api, "Zahnarzt morgen")
                .await
                .unwrap(),
            None
        );
        request.await.unwrap();

        let (api, request) = api_with_response(200, json!({"match": null, "matches": []})).await;
        assert_eq!(
            resolve_sentence_schedule(&api, "Buy milk").await.unwrap(),
            None
        );
        request.await.unwrap();
    }

    #[kramli_test_macros::test]
    fn schedule_span_removal_handles_unicode_and_repeated_phrases() {
        assert_eq!(
            remove_sentence_schedule_span("morgen morgen Zahnarzt", 7, 13).as_deref(),
            Some("morgen Zahnarzt")
        );
        assert_eq!(
            remove_sentence_schedule_span("Ärztin morgen 14:30", 7, 19).as_deref(),
            Some("Ärztin")
        );
        assert_eq!(
            remove_sentence_schedule_span("Dentist tomorrow", 0, 8).as_deref(),
            Some("tomorrow")
        );
        assert!(remove_sentence_schedule_span("morgen", 0, 99).is_none());
        assert!(remove_sentence_schedule_span("morgen", 4, 2).is_none());
        assert_eq!(
            slice_response_span("Ärztin morgen", 7, 13).as_deref(),
            Some("morgen")
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn sentence_resolution_rejects_incomplete_matches_and_preserves_blank_times() {
        for candidate in [json!({"field": "due"}), json!({"date": "2026-12-27"})] {
            let (api, request) = api_with_response(200, json!({"match": candidate})).await;
            assert_eq!(
                resolve_sentence_schedule(&api, "Dentist tomorrow")
                    .await
                    .unwrap(),
                None
            );
            request.await.unwrap();
        }
        let (api, request) = api_with_response(
            200,
            json!({"match": {"field": "due", "date": "2026-12-27", "time": " ", "end_time": null}}),
        )
        .await;
        let resolved = resolve_sentence_schedule(&api, "Dentist tomorrow")
            .await
            .unwrap()
            .expect("valid schedule");
        assert_eq!(resolved.date, "2026-12-27");
        assert!(resolved.time.is_none());
        assert!(resolved.end_time.is_none());
        request.await.unwrap();
    }
}
