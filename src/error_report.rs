//! Structured error reporting for `--json` mode.
//!
//! API and configuration failures reach `main` as localized strings. The call
//! sites that know more (HTTP status, `Retry-After`, a server-supplied code)
//! record it here so JSON consumers get a stable machine-readable `code`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde_json::{json, Value};

use crate::i18n::tr_args;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ErrorInfo {
    pub code: String,
    pub status: Option<u16>,
    pub retry_after_seconds: Option<u64>,
    pub server_message: Option<String>,
    /// Exact error text returned to the caller; used to match the record to
    /// the error that finally reached `main`.
    pub rendered: String,
    /// Original JSON error response, retained for structured conflict UI.
    pub payload: Option<Value>,
}

static ALREADY_REPORTED: AtomicBool = AtomicBool::new(false);

/// Mark the failing command as already reported on stdout (batch summaries),
/// so `main` does not print a second JSON document.
pub(crate) fn mark_reported() {
    ALREADY_REPORTED.store(true, Ordering::SeqCst);
}

pub(crate) fn take_reported() -> bool {
    ALREADY_REPORTED.swap(false, Ordering::SeqCst)
}

/// Localized network failure text; also records the structured form.
pub(crate) fn network_error(detail: String) -> String {
    let rendered = tr_args("api-network-error", &[("error", detail)]);
    record(ErrorInfo {
        code: "network_error".to_string(),
        rendered: rendered.clone(),
        ..ErrorInfo::default()
    });
    rendered
}

static LAST_ERROR: Mutex<Option<ErrorInfo>> = Mutex::new(None);

fn last_error() -> std::sync::MutexGuard<'static, Option<ErrorInfo>> {
    LAST_ERROR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn record(info: ErrorInfo) {
    *last_error() = Some(info);
}

pub(crate) fn clear() {
    *last_error() = None;
}

fn take_matching(message: &str) -> Option<ErrorInfo> {
    let info = last_error().take()?;
    (!info.rendered.is_empty() && message.contains(&info.rendered)).then_some(info)
}

pub(crate) fn code_for_status(status: u16) -> &'static str {
    match status {
        400 => "bad_request",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        410 => "gone",
        413 => "payload_too_large",
        415 => "unsupported_media_type",
        422 => "unprocessable",
        429 => "rate_limited",
        500..=599 => "server_error",
        _ => "api_error",
    }
}

/// Remove the Unicode bidi isolation marks Fluent wraps around arguments so
/// machine consumers get plain text.
pub(crate) fn plain_text(message: &str) -> String {
    message.replace(['\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}'], "")
}

/// Build the JSON error object printed on stdout when `--json` is set.
pub(crate) fn json_error(message: &str) -> Value {
    let info = take_matching(message);
    let mut error = json!({
        "code": info.as_ref().map_or("error", |info| info.code.as_str()),
        "message": plain_text(message),
        "status": info.as_ref().and_then(|info| info.status),
    });
    if let Some(info) = info {
        if let Some(seconds) = info.retry_after_seconds {
            error["retry_after_seconds"] = json!(seconds);
        }
        if let Some(server) = info.server_message {
            error["server_message"] = json!(plain_text(&server));
        }
    }
    json!({"ok": false, "error": error})
}

pub(crate) fn json_usage_error(message: &str) -> Value {
    json!({
        "ok": false,
        "error": {"code": "usage_error", "message": plain_text(message), "status": null},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[kramli_test_macros::test]
    fn code_for_status_maps_common_http_statuses() {
        assert_eq!(code_for_status(401), "unauthorized");
        assert_eq!(code_for_status(403), "forbidden");
        assert_eq!(code_for_status(404), "not_found");
        assert_eq!(code_for_status(422), "unprocessable");
        assert_eq!(code_for_status(429), "rate_limited");
        assert_eq!(code_for_status(502), "server_error");
        assert_eq!(code_for_status(405), "method_not_allowed");
        assert_eq!(code_for_status(413), "payload_too_large");
        assert_eq!(code_for_status(415), "unsupported_media_type");
        assert_eq!(code_for_status(418), "api_error");
    }

    #[kramli_test_macros::test]
    fn plain_text_removes_bidi_isolation_marks() {
        assert_eq!(plain_text("API \u{2068}404\u{2069} gone"), "API 404 gone");
    }

    #[kramli_test_macros::test]
    fn json_error_ignores_records_for_other_errors() {
        record(ErrorInfo {
            code: "not_found".to_string(),
            status: Some(404),
            rendered: "API error (404)".to_string(),
            ..ErrorInfo::default()
        });
        let json = json_error("something unrelated failed");
        assert_eq!(json["error"]["code"], "error");
        assert!(json["error"]["status"].is_null());
        assert_eq!(json["ok"], Value::Bool(false));
    }

    #[kramli_test_macros::test]
    fn json_usage_error_has_stable_shape() {
        let json = json_usage_error("error: bad flag");
        assert_eq!(json["error"]["code"], "usage_error");
        assert_eq!(json["error"]["message"], "error: bad flag");
    }

    #[kramli_test_macros::test]
    fn reported_flag_is_consumed_once() {
        mark_reported();
        assert!(take_reported());
        assert!(!take_reported());
    }
}
