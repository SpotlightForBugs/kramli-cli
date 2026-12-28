//! Note-specific reconciliation for HTTP conflicts.
//!
//! Socket.IO transport stays in `crate::live_sync`; this module only builds a
//! list-shaped payload from the server's structured 409 response.

use serde_json::{json, Value};

pub(crate) fn note_conflict_payload(error: &Value) -> Option<Value> {
    (error.get("code").and_then(Value::as_str) == Some("note_conflict")).then(|| {
        json!({
            "list_type": "note",
            "note_content": error.get("server_content").cloned().unwrap_or(Value::String(String::new())),
            "note_delta": error.get("server_delta").cloned().unwrap_or(Value::String("[]".to_string())),
            "note_version": error.get("server_version").cloned().unwrap_or(Value::from(1)),
            "conflict_plan": error.get("conflict_plan").cloned(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[kramli_test_macros::test]
    fn conflict_payload_preserves_server_version_and_plan() {
        let payload = json!({
            "code": "note_conflict",
            "server_delta": "[{\"insert\":\"server\\n\"}]",
            "server_content": "server",
            "server_version": 9,
            "conflict_plan": {"version": 1, "hunks": []}
        });
        let result = note_conflict_payload(&payload).unwrap();
        assert_eq!(result["note_version"], 9);
        assert_eq!(result["note_delta"], "[{\"insert\":\"server\\n\"}]");
        assert_eq!(result["conflict_plan"]["version"], 1);
    }
}
