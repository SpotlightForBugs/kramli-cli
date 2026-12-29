use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::{generate, Shell};
use colored::control::set_override;
use colored::Colorize;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command as TokioCommand;

use crate::api::ApiClient;
use crate::attachments::{upload_item_attachment, validate_image_path, AttachmentUpload};
use crate::config::Config;
#[cfg(test)]
use crate::config::KRAMLI_CONFIG_PATH_ENV;
use crate::i18n::{apply_profile_locale, current_locale_code, is_explicit_lang_set, tr, tr_args};
use crate::internal_links::{LinkPreviewActionKind, LinkPreviewResolver};
use crate::models::*;
use crate::note::{
    ensure_task_list, is_note_list_type, normalize_list_type as normalize_list_type_arg,
    safe_update_payload,
};
#[cfg(test)]
use crate::note::{plain_text_delta as plain_note_delta, validate_plain_note};
use crate::output;
use crate::telemetry;

mod activity;
mod list_commands;

use activity::{activity_dry_run_request, run_activity, ActivityArgs};
use list_commands::run_lists;
#[cfg(test)]
use list_commands::{
    run_lists_create, run_lists_delete, run_lists_move, run_lists_show, run_lists_update,
    CreateListArgs, UpdateListArgs,
};

const NO_COLOR_ENV: &str = "NO_COLOR";
const KRAMLI_DEVICE_LABEL_ENV: &str = "KRAMLI_DEVICE_LABEL";
const KRAMLI_ACK_TOKEN_ENV: &str = "KRAMLI_ACK_TOKEN";
const KRAMLI_BATCH_EXECUTABLE_ENV: &str = "KRAMLI_BATCH_EXECUTABLE";
const KRAMLI_UPDATE_CHECK_URL_ENV: &str = "KRAMLI_UPDATE_CHECK_URL";
#[cfg(test)]
const KRAMLI_TEST_BATCH_STDIN_ENV: &str = "KRAMLI_TEST_BATCH_STDIN";
#[cfg(test)]
const KRAMLI_TEST_API_KEY_PROMPT_ENV: &str = "KRAMLI_TEST_API_KEY_PROMPT";

#[derive(Parser)]
#[command(
    name = "kramli",
    about = "Kramli - shopping list and todo CLI",
    version,
    propagate_version = true
)]
/// Parsed command-line interface for `kramli`.
pub(crate) struct Cli {
    /// Output machine-readable JSON instead of human-friendly text.
    #[arg(long, global = true)]
    pub(crate) json: bool,

    /// Start a full-screen terminal UI
    #[arg(short = 'i', long)]
    pub(crate) interactive: bool,

    /// Preview API requests without sending them
    #[arg(long, global = true)]
    pub(crate) dry_run: bool,

    #[command(subcommand)]
    pub(crate) command: Option<Commands>,
}

#[derive(Subcommand)]
/// Top-level CLI commands.
pub(crate) enum Commands {
    /// Log in with an API key (create one at kramli.de/settings#api-keys)
    Login {
        /// Server URL (default: https://kramli.de)
        #[arg(long)]
        url: Option<String>,
    },
    /// Log out and remove stored credentials
    Logout,
    /// Show login status and profile
    Status,
    /// Manage lists
    #[command(alias = "ls")]
    Lists {
        #[command(subcommand)]
        action: ListCmd,
    },
    /// Manage items in a list
    #[command(alias = "i")]
    Items {
        #[command(subcommand)]
        action: Box<ItemCmd>,
    },
    /// Manage folders
    Folders {
        #[command(subcommand)]
        action: FolderCmd,
    },
    /// Manage members and sharing
    #[command(alias = "share")]
    Members {
        #[command(subcommand)]
        action: MemberCmd,
    },
    /// Manage API keys (create, list, revoke)
    Keys {
        #[command(subcommand)]
        action: KeyCmd,
    },
    /// Search across all lists and items
    Search {
        /// Search query (minimum 2 characters)
        query: String,
    },
    /// Show activity feed for a list
    Activity {
        /// List ID
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
        /// Entries per page (must be greater than zero)
        #[arg(short, long, default_value = "20", value_parser = clap::value_parser!(u32).range(1..))]
        limit: u32,
        /// Return only entries older than this activity ID (must be positive)
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        before: Option<i64>,
        /// Follow cursor pages until the activity feed is complete
        #[arg(long)]
        all: bool,
    },
    /// Unified calendar, external feeds, and item scheduling
    Calendar {
        #[command(subcommand)]
        action: crate::calendar::CalendarCmd,
    },
    /// Track focus sessions, active timers, and recording settings
    #[command(alias = "timer", alias = "focus")]
    Time {
        #[command(subcommand)]
        action: crate::time_tracking::TimeCmd,
    },
    /// Inspect or accept a Kramli invite link
    Invite {
        #[command(subcommand)]
        action: InviteCmd,
    },
    /// Undo the last action on a list
    Undo {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
    },
    /// Redo the last undone action on a list
    Redo {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
    },
    /// Show profile
    Profile,
    /// Login-alert preference and login confirmation
    Security {
        #[command(subcommand)]
        action: SecurityCmd,
    },
    /// Accept pending terms/privacy documents
    #[command(name = "accept-terms")]
    AcceptTerms {
        /// Optional document keys (comma-separated): agb,privacy
        #[arg(long, value_delimiter = ',')]
        docs: Option<Vec<String>>,
    },
    /// Send or clear cross-device activity handoff state
    Handoff {
        #[command(subcommand)]
        action: HandoffCmd,
    },
    /// Check server connectivity
    Ping,
    /// Show CLI configuration
    Config,
    /// Check whether a newer kramli CLI release is available
    #[command(name = "update-check", alias = "update")]
    UpdateCheck,
    /// Manage local privacy preferences
    Privacy {
        #[command(subcommand)]
        action: PrivacyCmd,
    },
    /// Run a local stdio MCP server using the CLI login
    Mcp,
    /// Run multiple CLI commands from a file or stdin
    Batch {
        /// File path with one command per line (`-` reads stdin)
        #[arg(default_value = "-")]
        file: String,
        /// Continue after errors and report all failures
        #[arg(short = 'k', long)]
        keep_going: bool,
    },
    /// Generate shell completions
    Completions {
        /// Shell to generate for
        shell: Shell,
    },
}

const UPDATE_CHECK_URL: &str =
    "https://api.github.com/repos/SpotlightForBugs/kramli-cli/releases/latest";
const UPDATE_CHECK_INTERVAL_SECS: i64 = 60 * 60 * 24;

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct SemverTriplet {
    major: u64,
    minor: u64,
    patch: u64,
}

// ─── Subcommands ───

#[derive(Subcommand)]
/// List management subcommands.
pub(crate) enum ListCmd {
    /// List all lists
    #[command(alias = "ls")]
    List,
    /// Resolve a list reference (ID, /lists/l/<slug>, or full URL)
    Resolve { reference: String },
    /// Show list details
    Show {
        #[arg(value_parser = resolve_list_reference)]
        id: i64,
    },
    /// Create a list
    Create {
        name: String,
        #[arg(short, long)]
        icon: Option<String>,
        #[arg(short, long)]
        color: Option<String>,
        #[arg(short, long)]
        folder: Option<i64>,
        /// List type: tasks or note (aliases like todo/notizzettel are accepted)
        #[arg(long = "type")]
        list_type: Option<String>,
        /// Initial note content (for note lists)
        #[arg(long)]
        note_content: Option<String>,
        /// Custom states as CSV (e.g. "Open,In Progress,Review,Done")
        /// or as JSON array (e.g. '[{"name":"Review","color":"#7c3aed"}]').
        #[arg(long)]
        states: Option<String>,
    },
    /// Update a list
    Update {
        #[arg(value_parser = resolve_list_reference)]
        id: i64,
        #[arg(short, long)]
        name: Option<String>,
        #[arg(short, long)]
        icon: Option<String>,
        #[arg(short, long)]
        color: Option<String>,
        /// Full note content (for note lists)
        #[arg(long)]
        note_content: Option<String>,
        /// Custom states as CSV (e.g. "Open,In Progress,Review,Done")
        /// or as JSON array (e.g. '[{"name":"Review","color":"#7c3aed"}]').
        #[arg(long)]
        states: Option<String>,
        /// Turn list upvotes on or off (`true` or `false`)
        #[arg(long, value_parser = clap::builder::BoolishValueParser::new())]
        upvotes: Option<bool>,
    },
    /// Delete a list
    #[command(alias = "rm")]
    Delete {
        #[arg(value_parser = resolve_list_reference)]
        id: i64,
    },
    /// Move a list to a folder
    Move {
        #[arg(value_parser = resolve_list_reference)]
        id: i64,
        /// Folder ID (omit to remove the list from a folder)
        folder_id: Option<i64>,
    },
}

const LIST_ID_XOR_KEY: i64 = 0x5A3F_1D7E;
const B62_ALPHABET: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn decode_list_slug(slug: &str) -> Option<i64> {
    let mut n: i64 = 0;
    for ch in slug.chars() {
        let idx = B62_ALPHABET.find(ch)? as i64;
        n = n.checked_mul(62)?.checked_add(idx)?;
    }
    Some(n ^ LIST_ID_XOR_KEY)
}

fn numeric_list_id_from_reference(reference: &str) -> Option<i64> {
    let without_fragment = reference.split('#').next().unwrap_or(reference);
    let path = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment)
        .trim();
    let marker = "/lists/";
    let after = path.find(marker).map(|pos| &path[pos + marker.len()..])?;
    if after.starts_with("l/") || after.starts_with("s/") || after.starts_with("join/") {
        return None;
    }
    let digits: String = after.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &after[digits.len()..];
    if !rest.is_empty() && rest != "/" {
        return None;
    }
    digits.parse::<i64>().ok().filter(|id| *id > 0)
}

fn extract_slug_from_reference(reference: &str) -> Option<String> {
    let raw = reference.trim();
    if raw.is_empty() {
        return None;
    }

    // Full URL or path containing /lists/l/<slug>
    if let Some(pos) = raw.find("/lists/l/") {
        let after = &raw[(pos + 9)..];
        let slug: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if !slug.is_empty() {
            return Some(slug);
        }
    }

    // Bare slug
    if raw.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Some(raw.to_string());
    }

    None
}

fn resolve_list_reference(reference: &str) -> Result<i64, String> {
    let raw = reference.trim();
    if raw.is_empty() {
        return Err(tr("cli-list-reference-empty"));
    }

    if let Ok(id) = raw.parse::<i64>() {
        return Ok(id);
    }

    if let Some(id) = numeric_list_id_from_reference(raw) {
        return Ok(id);
    }

    if let Some(slug) = extract_slug_from_reference(raw) {
        if let Some(id) = decode_list_slug(&slug) {
            return Ok(id);
        }
    }

    Err(tr("cli-list-reference-invalid"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KRAMLI_LANG_ENV: &str = "KRAMLI_LANG";
    const TEST_ENV_FLAG_ENV: &str = "KRAMLI_TEST_FLAG";

    fn encode_list_slug(id: i64) -> String {
        let mut n = id ^ LIST_ID_XOR_KEY;
        if n == 0 {
            return "0".to_string();
        }
        let mut chars = Vec::new();
        while n > 0 {
            let idx = (n % 62) as usize;
            chars.push(B62_ALPHABET.as_bytes()[idx] as char);
            n /= 62;
        }
        chars.iter().rev().collect()
    }

    #[kramli_test_macros::test]
    fn resolves_numeric_list_references() {
        assert_eq!(resolve_list_reference("46"), Ok(46));
    }

    #[kramli_test_macros::test]
    fn encode_list_slug_zero_value_uses_single_zero_character() {
        assert_eq!(encode_list_slug(LIST_ID_XOR_KEY), "0");
    }

    #[kramli_test_macros::test]
    fn resolves_private_list_urls_with_hash_item_fragments() {
        let slug = encode_list_slug(46);

        assert_eq!(
            resolve_list_reference(&format!("https://kramli.de/lists/l/{slug}#item-123")),
            Ok(46)
        );
        assert_eq!(
            resolve_list_reference("https://kramli.de/lists/1078"),
            Ok(1078)
        );
        assert_eq!(resolve_list_reference("/lists/1078"), Ok(1078));
        assert!(resolve_list_reference("https://kramli.de/lists/join/abc").is_err());
    }

    #[kramli_test_macros::test]
    fn parses_items_list_with_private_url_reference() {
        let slug = encode_list_slug(46);
        let cli = Cli::try_parse_from([
            "kramli",
            "items",
            "list",
            &format!("https://kramli.de/lists/l/{slug}#item-5968"),
        ])
        .expect("items list with URL reference should parse");

        assert!(matches!(
            cli.command,
            Some(Commands::Items { action })
                if matches!(*action, ItemCmd::List { list_id: 46, .. })
        ));
    }

    #[kramli_test_macros::test]
    fn items_add_and_update_reject_the_removed_quantity_flag() {
        for args in [
            vec!["kramli", "items", "add", "5", "Milk", "-q", "2"],
            vec!["kramli", "items", "add", "5", "Milk", "--quantity", "2"],
            vec!["kramli", "items", "update", "9", "--quantity", "2"],
        ] {
            let result = Cli::try_parse_from(&args);
            assert!(result.is_err(), "{args:?} must be rejected");
        }
        Cli::try_parse_from(["kramli", "items", "add", "5", "Milk (2)"])
            .expect("amounts belong in the item text");
    }

    #[kramli_test_macros::test]
    fn parses_lists_show_with_private_url_reference() {
        let slug = encode_list_slug(46);
        let cli = Cli::try_parse_from([
            "kramli",
            "lists",
            "show",
            &format!("https://kramli.de/lists/l/{slug}#item-5968"),
        ])
        .expect("lists show with URL reference should parse");

        assert!(matches!(
            cli.command,
            Some(Commands::Lists {
                action: ListCmd::Show { id: 46 }
            })
        ));
    }

    #[kramli_test_macros::test]
    fn rejects_empty_list_references() {
        assert!(resolve_list_reference("  ").is_err());
    }

    #[kramli_test_macros::test]
    fn rejects_slug_references_that_overflow_decoding() {
        let overflowing = "a".repeat(200);
        assert!(resolve_list_reference(&overflowing).is_err());
    }

    #[kramli_test_macros::test]
    fn batch_child_args_strips_program_name() {
        assert_eq!(batch_child_args("kramli ping").unwrap(), vec!["ping"]);
    }

    #[kramli_test_macros::test]
    fn batch_child_args_forces_json_once() {
        assert_eq!(
            batch_child_args("kramli --json ping").unwrap(),
            vec!["ping"]
        );
    }

    #[kramli_test_macros::test]
    fn batch_child_args_rejects_nested_batch() {
        assert!(batch_child_args("batch -").is_err());
    }

    #[kramli_test_macros::test]
    fn parses_interactive_mode_without_command() {
        let cli = Cli::try_parse_from(["kramli", "-i"]).expect("interactive parse should work");
        assert!(cli.interactive);
        assert!(cli.command.is_none());
    }

    #[kramli_test_macros::test]
    fn parses_regular_mode_with_command() {
        let cli = Cli::try_parse_from(["kramli", "status"]).expect("status parse should work");
        assert!(!cli.interactive);
        assert!(matches!(cli.command, Some(Commands::Status)));
    }

    #[kramli_test_macros::test]
    fn rejects_interactive_flag_after_subcommand() {
        assert!(Cli::try_parse_from(["kramli", "status", "--interactive"]).is_err());
    }

    #[kramli_test_macros::test]
    fn parses_boxed_items_subcommand() {
        let cli = Cli::try_parse_from([
            "kramli",
            "items",
            "update",
            "123",
            "--reminder-time",
            "09:00",
        ])
        .expect("items update parse should work");

        assert!(matches!(
            cli.command,
            Some(Commands::Items { action })
                if matches!(
                    *action,
                    ItemCmd::Update {
                        id: 123,
                        reminder_time: Some(ref time),
                        ..
                    } if time == "09:00"
                )
        ));
    }

    #[kramli_test_macros::test]
    fn parses_update_check_command() {
        let cli = Cli::try_parse_from(["kramli", "update-check"])
            .expect("update-check parse should work");
        assert!(matches!(cli.command, Some(Commands::UpdateCheck)));
    }

    #[kramli_test_macros::test]
    fn parses_manual_handoff_command_for_compatibility() {
        let cli = Cli::try_parse_from(["kramli", "handoff", "clear"])
            .expect("handoff clear parse should work");
        assert!(matches!(
            cli.command,
            Some(Commands::Handoff {
                action: HandoffCmd::Clear
            })
        ));
    }

    #[kramli_test_macros::test]
    fn parses_privacy_reset_command() {
        let cli = Cli::try_parse_from(["kramli", "privacy", "reset"])
            .expect("privacy reset parse should work");
        assert!(matches!(
            cli.command,
            Some(Commands::Privacy {
                action: PrivacyCmd::Reset
            })
        ));
    }

    #[kramli_test_macros::test]
    fn handoff_payload_does_not_request_integration_open() {
        let body = handoff_body(42, Some("Groceries".to_string()), "Kramli CLI".to_string());
        assert_eq!(body.get("list_id"), Some(&Value::from(42)));
        assert_eq!(
            body.get("list_name"),
            Some(&Value::String("Groceries".to_string()))
        );
        assert_eq!(
            body.get("device_label"),
            Some(&Value::String("Kramli CLI".to_string()))
        );
        assert!(body.get("integration").is_none());
    }

    #[kramli_test_macros::test]
    fn compares_semver_triplets() {
        assert_eq!(
            parse_semver_triplet("v0.1.8"),
            Some(SemverTriplet {
                major: 0,
                minor: 1,
                patch: 8,
            })
        );
        assert_eq!(update_is_available("0.1.8", "v0.2.0"), Some(true));
        assert_eq!(update_is_available("0.1.8", "0.1.8"), Some(false));
        assert_eq!(update_is_available("0.1.8", "invalid"), None);
    }

    #[kramli_test_macros::test]
    fn invite_url_prefers_server_url_and_supports_tokens() {
        assert_eq!(
            invite_url_from_response(&json!({"invite_url": "https://kram.li/i/server"})),
            Some("https://kram.li/i/server".to_string())
        );
        assert_eq!(
            invite_url_from_response(&json!({"invite_token": "abc123"})),
            Some("https://kram.li/i/abc123".to_string())
        );
        assert_eq!(
            invite_url_from_response(&json!({"token": "legacy"})),
            Some("https://kram.li/i/legacy".to_string())
        );
        assert_eq!(invite_url_from_response(&json!({})), None);
    }

    #[kramli_test_macros::test]
    fn reminder_details_enable_reminders_by_default() {
        assert_eq!(effective_reminder_value(None, true), Some(true));
        assert_eq!(effective_reminder_value(Some(true), true), Some(true));
        assert_eq!(effective_reminder_value(Some(false), true), Some(false));
        assert_eq!(effective_reminder_value(None, false), None);
    }

    #[kramli_test_macros::test]
    fn reminder_details_exclude_travel_time_semantics() {
        assert!(!reminder_details_provided(&None, None, &None));
        assert_eq!(
            effective_reminder_value(None, reminder_details_provided(&None, None, &None)),
            None
        );
        assert!(reminder_details_provided(
            &Some("09:00".to_string()),
            None,
            &None
        ));
    }

    fn sample_profile(lang: Option<&str>) -> Profile {
        Profile {
            id: Some(7),
            display_name: Some("Ada".to_string()),
            email: Some("ada@example.test".to_string()),
            photo_url: None,
            theme_preference: None,
            accent_color: None,
            lang: lang.map(str::to_string),
            is_anonymous: Some(false),
            created_at: Some("2026-01-01T00:00:00Z".to_string()),
            legal: None,
            terms_accepted: Some(true),
        }
    }

    fn store_api_key(cfg: &Config, key: &str) -> Result<(), String> {
        cfg.set_api_key(key)
    }

    fn delete_api_key(cfg: &Config) -> Result<(), String> {
        cfg.delete_api_key()
    }

    fn noop_delete(_: &Config) -> Result<(), String> {
        Ok(())
    }

    #[kramli_test_macros::test]
    fn login_test_helpers_cover_delete_and_noop_callbacks() {
        crate::test_env::with_env_vars(&[("KRAMLI_URL", ""), ("KRAMLI_API_KEY", "")], || {
            let cfg = Config::load();
            assert!(noop_delete(&cfg).is_ok());
            let _ = delete_api_key(&cfg);
        });
    }

    #[kramli_test_macros::test]
    fn profile_json_with_lang_includes_profile_lang_and_source() {
        let json = profile_json_with_lang(&sample_profile(Some("fr-CA")));
        assert_eq!(
            json.get("profile_lang").and_then(Value::as_str),
            Some("fr-CA")
        );
        assert!(json.get("lang_source").and_then(Value::as_str).is_some());
    }

    fn command_samples() -> Vec<(Commands, &'static str)> {
        vec![
            (Commands::Login { url: None }, "login"),
            (Commands::Logout, "logout"),
            (Commands::Status, "status"),
            (
                Commands::Lists {
                    action: ListCmd::List,
                },
                "lists",
            ),
            (
                Commands::Items {
                    action: Box::new(ItemCmd::Done { id: 1 }),
                },
                "items",
            ),
            (
                Commands::Folders {
                    action: FolderCmd::List,
                },
                "folders",
            ),
            (
                Commands::Members {
                    action: MemberCmd::List { list_id: 1 },
                },
                "members",
            ),
            (
                Commands::Keys {
                    action: KeyCmd::List,
                },
                "keys",
            ),
            (
                Commands::Search {
                    query: "milk".to_string(),
                },
                "search",
            ),
            (
                Commands::Activity {
                    list_id: 1,
                    limit: 5,
                    before: None,
                    all: false,
                },
                "activity",
            ),
            (
                Commands::Invite {
                    action: InviteCmd::Inspect {
                        link: "https://kram.li/i/InviteToken_1".to_string(),
                    },
                },
                "invite",
            ),
            (Commands::Undo { list_id: 1 }, "undo"),
            (Commands::Redo { list_id: 1 }, "redo"),
            (Commands::Profile, "profile"),
            (
                Commands::Security {
                    action: SecurityCmd::Status,
                },
                "security",
            ),
            (Commands::AcceptTerms { docs: None }, "accept_terms"),
            (
                Commands::Handoff {
                    action: HandoffCmd::Clear,
                },
                "handoff",
            ),
            (Commands::Ping, "ping"),
            (Commands::Config, "config"),
            (Commands::UpdateCheck, "update_check"),
            (
                Commands::Privacy {
                    action: PrivacyCmd::Reset,
                },
                "privacy",
            ),
            (Commands::Mcp, "mcp"),
            (
                Commands::Batch {
                    file: "-".to_string(),
                    keep_going: false,
                },
                "batch",
            ),
            (Commands::Completions { shell: Shell::Bash }, "completions"),
        ]
    }

    #[kramli_test_macros::test]
    fn resource_trace_names_include_calendar_and_reject_non_resources() {
        let calendar = Commands::Calendar {
            action: crate::calendar::CalendarCmd::Sources,
        };
        assert_eq!(command_trace_name(&calendar), "calendar");
        assert_eq!(resource_command_trace_name(&calendar), "calendar");

        let panic = std::panic::catch_unwind(|| {
            resource_command_trace_name(&Commands::Status);
        });
        let message = panic
            .expect_err("session-only commands are not resource commands")
            .downcast_ref::<&str>()
            .copied()
            .unwrap_or_default();
        assert!(message.contains("top-level commands"), "{message}");
    }

    #[kramli_test_macros::test]
    fn command_classifiers_cover_all_top_level_variants() {
        for (command, label) in command_samples() {
            assert_eq!(command_trace_name(&command), label);
        }

        assert!(!command_supports_profile_locale(Some(&Commands::Login {
            url: None
        })));
        assert!(!command_supports_profile_locale(Some(
            &Commands::Completions { shell: Shell::Bash }
        )));
        assert!(!command_supports_profile_locale(Some(
            &Commands::UpdateCheck
        )));
        assert!(!command_supports_profile_locale(Some(&Commands::Privacy {
            action: PrivacyCmd::Reset,
        })));
        assert!(command_supports_profile_locale(None));
        assert!(command_supports_profile_locale(Some(&Commands::Status)));

        assert!(!command_supports_auto_update_check(&Commands::Login {
            url: None
        }));
        assert!(!command_supports_auto_update_check(
            &Commands::Completions { shell: Shell::Bash }
        ));
        assert!(!command_supports_auto_update_check(&Commands::UpdateCheck));
        assert!(!command_supports_auto_update_check(&Commands::Privacy {
            action: PrivacyCmd::Reset,
        }));
        assert!(command_supports_auto_update_check(&Commands::Status));
    }

    #[kramli_test_macros::tokio_test]
    async fn run_entrypoint_covers_help_and_conflict_paths() {
        with_env_vars_async(
            &[("KRAMLI_URL", ""), (TEST_KRAMLI_API_KEY_ENV, "")],
            || async {
                run_inner(Cli {
                    json: false,
                    interactive: false,
                    dry_run: false,
                    command: None,
                })
                .await
                .expect("missing command should print help");

                assert!(run_inner(Cli {
                    json: true,
                    interactive: true,
                    dry_run: false,
                    command: None,
                })
                .await
                .is_err());

                assert!(run_inner(Cli {
                    json: false,
                    interactive: true,
                    dry_run: false,
                    command: Some(Commands::Status),
                })
                .await
                .is_err());

                run_inner(Cli {
                    json: false,
                    interactive: true,
                    dry_run: false,
                    command: None,
                })
                .await
                .expect("test TUI wrapper should be inert");

                run_inner(Cli {
                    json: false,
                    interactive: false,
                    dry_run: false,
                    command: Some(Commands::Config),
                })
                .await
                .expect("human config should trigger auto-update notice guard");

                assert!(run(Cli {
                    json: true,
                    interactive: true,
                    dry_run: false,
                    command: None,
                })
                .await
                .is_err());

                run(Cli {
                    json: true,
                    interactive: false,
                    dry_run: false,
                    command: Some(Commands::Config),
                })
                .await
                .expect("config command should run through traced entrypoint");
            },
        )
        .await;
    }

    #[kramli_test_macros::test]
    fn profile_locale_helpers_cover_env_profile_and_resolved_sources() {
        crate::i18n::set_locale("en");
        let profile = sample_profile(Some(" en_US.UTF-8 "));
        assert_eq!(profile_lang(&profile).as_deref(), Some("en_US.UTF-8"));
        assert_eq!(effective_lang_source(&profile), "profile");

        let resolved_profile = sample_profile(Some("fr-FR"));
        assert_eq!(effective_lang_source(&resolved_profile), "resolved");

        crate::test_env::with_env_vars(&[(TEST_KRAMLI_LANG_ENV, "de")], || {
            assert_eq!(effective_lang_source(&resolved_profile), "env");
            apply_profile_locale_now(&sample_profile(Some("fr")));
        });

        let empty_profile = sample_profile(Some("   "));
        assert_eq!(profile_lang(&empty_profile), None);

        crate::i18n::set_locale("pt-BR");
        apply_profile_locale_now(&sample_profile(Some("fr-FR")));
        assert_eq!(current_locale_code(), "fr-FR");

        let json = profile_json_with_lang(&sample_profile(Some("fr-FR")));
        assert_eq!(
            json.get("profile_lang").and_then(Value::as_str),
            Some("fr-FR")
        );
        assert_eq!(json.get("lang").and_then(Value::as_str), Some("fr-FR"));
        assert_eq!(
            json.get("lang_source").and_then(Value::as_str),
            Some("profile")
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn profile_locale_auto_apply_covers_skip_guards() {
        with_env_vars_async(&[(TEST_KRAMLI_LANG_ENV, "en")], || async {
            maybe_apply_profile_locale(Some(&Commands::Status)).await;
        })
        .await;

        maybe_apply_profile_locale(Some(&Commands::Login { url: None })).await;
    }

    #[kramli_test_macros::tokio_test]
    async fn profile_locale_auto_apply_covers_api_failure_and_success_paths() {
        let command = Commands::Status;
        crate::i18n::set_locale("en");

        with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://::invalid-url"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                maybe_apply_profile_locale(Some(&command)).await;
            },
        )
        .await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                maybe_apply_profile_locale(Some(&command)).await;
            },
        )
        .await;

        let profile = serde_json::to_string(&sample_profile(Some("it-IT"))).unwrap();
        let (base_url, requests) = server_with_base_url(vec![profile]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                maybe_apply_profile_locale(Some(&command)).await;
            },
        )
        .await;
        assert_eq!(current_locale_code(), "it-IT");

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/profile HTTP/1.1"]);
    }

    #[kramli_test_macros::test]
    fn list_reference_and_state_parsers_cover_edge_branches() {
        assert_eq!(extract_slug_from_reference("  "), None);
        assert_eq!(
            extract_slug_from_reference("https://kramli.de/lists/l/###"),
            None
        );
        assert_eq!(extract_slug_from_reference("not/a/slug"), None);
        assert_eq!(
            extract_slug_from_reference("abc123"),
            Some("abc123".to_string())
        );
        assert!(resolve_list_reference("invalid!").is_err());

        assert_eq!(parse_states_arg("  ").unwrap(), Value::Array(Vec::new()));
        assert!(parse_states_arg("{}").is_err());
        assert!(parse_states_arg("[invalid").is_err());
        assert!(parse_states_arg(" , , ").is_err());
        let csv_states = parse_states_arg(" Open : #fff , Review , Done ").unwrap();
        let csv_array = csv_states.as_array().expect("csv states should be array");
        assert_eq!(csv_array.len(), 3);
        assert_eq!(
            csv_array[0].get("name").and_then(Value::as_str),
            Some("Open")
        );
        assert_eq!(
            csv_array[0].get("color").and_then(Value::as_str),
            Some("#fff")
        );
        assert_eq!(
            csv_array[1].get("name").and_then(Value::as_str),
            Some("Review")
        );
        let json_states = parse_states_arg(r#"[{"name":"Doing"}]"#).unwrap();
        assert!(json_states.is_array());
    }

    #[kramli_test_macros::test]
    fn item_value_helpers_cover_blank_invalid_and_valid_inputs() {
        assert_eq!(normalize_progress_value(None), None);
        assert_eq!(
            normalize_progress_value(Some("  ".to_string())),
            Some(Value::Null)
        );
        assert_eq!(
            normalize_progress_value(Some("Review".to_string())),
            Some(Value::String("Review".to_string()))
        );

        assert_eq!(parse_search_item_id(""), None);
        assert_eq!(parse_search_item_id("#"), None);
        assert_eq!(parse_search_item_id("#abc"), None);
        assert_eq!(parse_search_item_id("0"), None);
        assert_eq!(parse_search_item_id("#42"), Some(42));
        assert_eq!(parse_search_item_id(" 77 "), Some(77));
    }

    #[kramli_test_macros::test]
    fn item_filter_and_body_helpers_cover_branch_variants() {
        let mut item = ListItem {
            id: 5,
            list_id: Some(9),
            text: "Buy Milk".to_string(),
            is_done: Some(false),
            notes: None,
            tldr: None,
            due_date: None,
            due_time: None,
            planned_date: None,
            planned_time: None,
            repeat_label: None,
            repeat_type: None,
            repeat_days: None,
            repeat_interval_value: None,
            repeat_interval_unit: None,
            repeat_cron: None,
            repeat_start_date: None,
            repeat_end_date: None,
            reminder: None,
            reminder_time: None,
            reminder_days_before: None,
            reminder_offsets: None,
            travel_time_minutes: None,
            priority: None,
            progress: Some("Open".to_string()),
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
            image_url: None,
            image_filename: None,
            attachments: None,
            user_id: None,
            last_edited_by: None,
            is_habit: None,
            health_goal: None,
            health_last_value: None,
            health_last_sync_at: None,
            revision: None,
            end_date: None,
            end_time: None,
            duration_minutes: None,
        };

        assert!(item_matches_filters(
            &item,
            true,
            false,
            Some("open"),
            Some("milk")
        ));
        item.notes = Some("Frische ÄPFEL aus dem Hofladen".to_string());
        assert!(item_matches_filters(
            &item,
            false,
            false,
            None,
            Some("äpfel")
        ));
        assert!(!item_matches_filters(&item, false, true, None, None));
        assert!(!item_matches_filters(
            &item,
            false,
            false,
            Some("done"),
            None
        ));
        assert!(!item_matches_filters(
            &item,
            false,
            false,
            None,
            Some("bread")
        ));
        item.is_done = Some(true);
        assert!(!item_matches_filters(&item, true, false, None, None));
        assert!(item_matches_filters(&item, false, true, None, None));

        let mut body = serde_json::Map::new();
        insert_string(&mut body, "text", Some("Milk".to_string()));
        insert_string(&mut body, "missing", None);
        assert_eq!(body.get("text"), Some(&Value::String("Milk".to_string())));
        assert!(body.get("missing").is_none());
        assert_eq!(
            parse_id_values("1, nope, 2, , 3"),
            vec![Value::from(1), Value::from(2), Value::from(3)]
        );

        let handoff = handoff_body(4, Some("  ".to_string()), "Mac".to_string());
        assert!(handoff.get("list_name").is_none());
        assert_eq!(
            handoff.get("device_label"),
            Some(&Value::String("Mac".to_string()))
        );
    }

    #[kramli_test_macros::test]
    fn env_flags_cover_defaults_truthy_falsey_and_invalid_values() {
        crate::test_env::with_env_lock(|| {
            std::env::remove_var(TEST_ENV_FLAG_ENV);
            assert!(env_flag_enabled(TEST_ENV_FLAG_ENV, true));
            assert!(!env_flag_enabled(TEST_ENV_FLAG_ENV, false));

            for value in ["0", "false", "off", "no"] {
                std::env::set_var(TEST_ENV_FLAG_ENV, value);
                assert!(!env_flag_enabled(TEST_ENV_FLAG_ENV, true));
            }

            for value in ["1", "true", "on", "yes"] {
                std::env::set_var(TEST_ENV_FLAG_ENV, value);
                assert!(env_flag_enabled(TEST_ENV_FLAG_ENV, false));
            }

            std::env::set_var(TEST_ENV_FLAG_ENV, "  ");
            assert!(env_flag_enabled(TEST_ENV_FLAG_ENV, true));
            std::env::set_var(TEST_ENV_FLAG_ENV, "maybe");
            assert!(!env_flag_enabled(TEST_ENV_FLAG_ENV, false));
            std::env::remove_var(TEST_ENV_FLAG_ENV);
        });
    }

    fn list_response(id: i64, name: &str) -> String {
        json!({"id": id, "name": name}).to_string()
    }

    fn item_response(id: i64, text: &str) -> String {
        json!({"id": id, "list_id": 7, "text": text, "is_done": false}).to_string()
    }

    async fn api_with_responses(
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

    async fn server_with_base_url(
        responses: Vec<String>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let (api, handle) = api_with_responses(responses).await;
        (api.base_url_for_tests().to_string(), handle)
    }

    async fn server_with_status(
        status: u16,
        body: &str,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let addr = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{addr}");
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let body = body.to_string();
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let mut requests = Vec::new();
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
                "HTTP/1.1 {status} TEST\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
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
            requests
        });

        (base_url, handle)
    }

    async fn with_env_vars_async<T, Fut>(vars: &[(&str, &str)], f: impl FnOnce() -> Fut) -> T
    where
        Fut: std::future::Future<Output = T>,
    {
        crate::test_env::with_env_vars_async(vars, f).await
    }

    async fn with_env_vars_async_unlocked<T, Fut>(
        vars: &[(&str, &str)],
        f: impl FnOnce() -> Fut,
    ) -> T
    where
        Fut: std::future::Future<Output = T>,
    {
        let previous = vars
            .iter()
            .map(|(key, _)| ((*key).to_string(), std::env::var(key).ok()))
            .collect::<Vec<_>>();
        for (key, value) in vars {
            std::env::set_var(key, value);
        }

        let output = f().await;

        for (key, value) in previous {
            if let Some(value) = value {
                std::env::set_var(key, value);
            } else {
                std::env::remove_var(key);
            }
        }

        output
    }

    fn temp_batch_file(name: &str, content: &str) -> String {
        let path = std::env::temp_dir().join(format!(
            "kramli-cli-{name}-{}-{}.txt",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::write(&path, content).expect("batch file should write");
        path.to_string_lossy().into_owned()
    }

    fn temp_batch_executable(name: &str, script_body: &str) -> String {
        let path = std::env::temp_dir().join(format!(
            "kramli-cli-{name}-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::write(&path, script_body).expect("batch executable should write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&path, perms)
                .expect("batch executable should become executable");
        }
        path.to_string_lossy().into_owned()
    }

    const TEST_KRAMLI_API_KEY_ENV: &str = "KRAMLI_API_KEY";
    const TEST_KRAMLI_AUTO_HANDOFF_ENV: &str = "KRAMLI_AUTO_HANDOFF";

    #[kramli_test_macros::test]
    fn list_update_cannot_convert_note_and_task_types() {
        let body = update_list_body(Some("Renamed".to_string()), None, None, None, None, None)
            .expect("metadata-only update should build");
        assert!(!body.contains_key("list_type"));

        // Clap no longer exposes --type on lists update (create-only).
        let rejected = Cli::try_parse_from(["kramli", "lists", "update", "7", "--type", "note"]);
        assert!(rejected.is_err());

        let fields = safe_update_payload(
            &json!({
                "list_type": "note",
                "note_content": "Old",
                "note_delta": "[{\"insert\":\"Old\\n\"}]",
                "note_version": 1
            }),
            "New",
            {
                let mut map = serde_json::Map::new();
                map.insert("list_type".to_string(), Value::String("tasks".to_string()));
                map
            },
        )
        .expect("plain note update should succeed");
        assert!(
            fields.get("list_type").is_none(),
            "safe note updates must strip attempted type conversion"
        );
    }

    #[kramli_test_macros::test]
    fn list_update_and_batch_helpers_cover_branch_variants() {
        let body = update_list_body(
            Some("Groceries".to_string()),
            Some("cart".to_string()),
            Some("#ffffff".to_string()),
            Some("# Notiz".to_string()),
            Some("Open:#336699,Done".to_string()),
            Some(true),
        )
        .expect("list body should build");
        assert_eq!(
            body.get("name"),
            Some(&Value::String("Groceries".to_string()))
        );
        assert_eq!(body.get("icon"), Some(&Value::String("cart".to_string())));
        assert_eq!(
            body.get("color"),
            Some(&Value::String("#ffffff".to_string()))
        );
        assert!(!body.contains_key("list_type"));
        assert_eq!(
            body.get("note_content"),
            Some(&Value::String("# Notiz".to_string()))
        );
        assert!(body.get("states").is_some_and(Value::is_array));
        assert_eq!(body.get("upvotes_enabled"), Some(&Value::Bool(true)));
        assert!(update_list_body(None, None, None, None, None, None).is_err());

        assert_eq!(
            normalize_list_type_arg(Some("Notizzettel".to_string())).as_deref(),
            Some("note")
        );
        assert_eq!(
            normalize_list_type_arg(Some("TODO".to_string())).as_deref(),
            Some("tasks")
        );

        let mut failed = 0;
        let mut first_error = None;
        assert!(!record_batch_failure(
            &mut failed,
            &mut first_error,
            "line 1: bad".to_string(),
            false,
        ));
        assert_eq!(failed, 1);
        assert_eq!(first_error.as_deref(), Some("line 1: bad"));
        assert!(record_batch_failure(
            &mut failed,
            &mut first_error,
            "line 2: worse".to_string(),
            true,
        ));
        assert_eq!(failed, 2);
        assert_eq!(first_error.as_deref(), Some("line 1: bad"));

        let plain = json!({
            "list_type": "note",
            "note_content": "literal ** marker",
            "note_delta": "[{\"insert\":\"literal ** marker\\n\"}]",
            "note_version": 7
        });
        assert_eq!(validate_plain_note(&plain).unwrap().version, 7);
        assert_eq!(
            plain_note_delta("literal ** marker").unwrap(),
            "[{\"insert\":\"literal ** marker\\n\"}]"
        );
        let empty = json!({
            "list_type": "note",
            "note_content": "",
            "note_delta": "[{\"insert\":\"\\n\"}]",
            "note_version": 8
        });
        assert!(validate_plain_note(&empty).is_ok());
        assert_eq!(plain_note_delta("").unwrap(), "[{\"insert\":\"\\n\"}]");
        let formatted = json!({
            "note_content": "bold",
            "note_delta": "[{\"insert\":\"bold\",\"attributes\":{\"bold\":true}}]",
            "note_version": 8
        });
        assert!(validate_plain_note(&formatted).is_err());
        let embedded = json!({
            "note_content": "",
            "note_delta": "[{\"insert\":{\"_type\":\"horizontal-rule\"}},{\"insert\":\"\\n\"}]",
            "note_version": 9
        });
        assert!(validate_plain_note(&embedded).is_err());
        let whitespace_ambiguous = json!({
            "note_content": "Old",
            "note_delta": "[{\"insert\":\"Old \\n\"}]",
            "note_version": 10
        });
        assert!(validate_plain_note(&whitespace_ambiguous).is_err());
        let duplicate_terminal_newline = json!({
            "note_content": "Old\n",
            "note_delta": "[{\"insert\":\"Old\\n\\n\"}]",
            "note_version": 11
        });
        assert!(validate_plain_note(&duplicate_terminal_newline).is_err());

        let mut first = serde_json::Map::new();
        apply_safe_note_update(&mut first, &plain, "first").unwrap();
        let mut second = serde_json::Map::new();
        apply_safe_note_update(&mut second, &plain, "second").unwrap();
        assert_ne!(first["client_mutation_id"], second["client_mutation_id"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn list_mutation_helpers_cover_json_and_human_paths() {
        let responses = vec![
            list_response(7, "Created"),
            list_response(8, "Created JSON"),
            list_response(7, "Updated"),
            json!({"ok": true, "undo_token": "undo-1"}).to_string(),
            json!({"ok": true}).to_string(),
            list_response(7, "Moved"),
            list_response(7, "Moved Home"),
            list_response(7, "Moved JSON"),
        ];
        let (api, requests) = api_with_responses(responses).await;

        run_lists_create(
            &api,
            false,
            CreateListArgs {
                name: "Created".to_string(),
                icon: Some("cart".to_string()),
                color: Some("#ffffff".to_string()),
                folder: Some(3),
                list_type: Some("tasks".to_string()),
                note_content: None,
                states: Some("Open:#336699,Done".to_string()),
            },
        )
        .await
        .expect("create human should succeed");
        run_lists_create(
            &api,
            true,
            CreateListArgs {
                name: "Created JSON".to_string(),
                icon: None,
                color: None,
                folder: None,
                list_type: Some("notizzettel".to_string()),
                note_content: Some("# Einkauf\n- Milch".to_string()),
                states: None,
            },
        )
        .await
        .expect("create json should succeed");
        run_lists_update(
            &api,
            false,
            UpdateListArgs {
                id: 7,
                name: Some("Updated".to_string()),
                icon: None,
                color: None,
                note_content: None,
                states: None,
                upvotes: None,
            },
        )
        .await
        .expect("update human should succeed");
        run_lists_delete(&api, false, 7)
            .await
            .expect("delete human should succeed");
        run_lists_delete(&api, true, 7)
            .await
            .expect("delete json should succeed");
        run_lists_move(&api, false, 7, Some(3))
            .await
            .expect("move to folder should succeed");
        run_lists_move(&api, false, 7, None)
            .await
            .expect("move out of folder should succeed");
        run_lists_move(&api, true, 7, Some(4))
            .await
            .expect("move json should succeed");

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "POST /api/lists HTTP/1.1");
        assert_eq!(requests[1], "POST /api/lists HTTP/1.1");
        assert_eq!(requests[2], "PUT /api/lists/7 HTTP/1.1");
        assert_eq!(requests[3], "DELETE /api/lists/7 HTTP/1.1");
        assert_eq!(requests[4], "DELETE /api/lists/7 HTTP/1.1");
        assert_eq!(requests[5], "PUT /api/lists/7 HTTP/1.1");
        assert_eq!(requests[6], "PUT /api/lists/7 HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_list_create_contract_is_stable() {
        let command = Commands::Lists {
            action: ListCmd::Create {
                name: "Projektplan".to_string(),
                icon: Some("journal-text".to_string()),
                color: Some("#336699".to_string()),
                folder: Some(12),
                list_type: Some("notizzettel".to_string()),
                note_content: Some("# Ziele".to_string()),
                states: Some("Open,Done".to_string()),
            },
        };

        let requests = dry_run_requests_for_command(&command)
            .await
            .expect("dry-run preview should build")
            .expect("lists create should be dry-runnable");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/api/lists");
        let body = requests[0].body.as_ref().expect("body should exist");
        assert_eq!(
            body.get("name"),
            Some(&Value::String("Projektplan".to_string()))
        );
        assert_eq!(
            body.get("list_type"),
            Some(&Value::String("note".to_string()))
        );
        assert_eq!(
            body.get("note_content"),
            Some(&Value::String("# Ziele".to_string()))
        );
        assert!(body.get("states").is_some_and(Value::is_array));
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_item_update_contract_is_stable() {
        let command = Commands::Items {
            action: Box::new(ItemCmd::Update {
                id: 77,
                text: Some("Milch".to_string()),
                due: None,
                due_time: None,
                planned: None,
                planned_time: None,
                reminder: None,
                reminder_time: None,
                reminder_days_before: None,
                reminder_offsets: None,
                travel_time_minutes: Some(15),
                priority: Some("high".to_string()),
                tags: Some("frisch,bio".to_string()),
                notes: Some("2L".to_string()),
                assign: Some("1,2".to_string()),
                color: Some("#22aa66".to_string()),
                progress: Some("in progress".to_string()),
                habit: None,
                health_metric: None,
                health_threshold: None,
                health_workout_type: None,
                clear_health_goal: false,
                parent: None,
                no_parent: false,
            }),
        };

        let requests = dry_run_requests_for_command(&command)
            .await
            .expect("dry-run preview should build")
            .expect("item update should be dry-runnable");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "PUT");
        assert_eq!(requests[0].path, "/api/items/77");
        let body = requests[0].body.as_ref().expect("body should exist");
        assert_eq!(body.get("text"), Some(&Value::String("Milch".to_string())));
        assert_eq!(body.get("travel_time_minutes"), Some(&Value::from(15)));
        assert!(body.get("tags").is_some_and(Value::is_array));
        assert!(body.get("assigned_to").is_some_and(Value::is_array));
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_note_update_uses_current_safe_delta_contract() {
        let current = json!({
            "id": 7,
            "name": "Notes",
            "list_type": "note",
            "note_content": "Old",
            "note_delta": "[{\"insert\":\"Old\\n\"}]",
            "note_version": 4
        });
        let (base_url, requests) = server_with_base_url(vec![current.to_string()]).await;
        let command = Commands::Lists {
            action: ListCmd::Update {
                id: 7,
                name: None,
                icon: None,
                color: None,
                note_content: Some("New".to_string()),
                states: None,
                upvotes: None,
            },
        };

        let preview = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                dry_run_requests_for_command(&command)
                    .await
                    .expect("dry-run preview should build")
                    .expect("note update should be dry-runnable")
            },
        )
        .await;

        assert_eq!(preview.len(), 2);
        assert_eq!(preview[0].method, "GET");
        assert_eq!(preview[0].path, "/api/lists/7");
        let body = preview[1].body.as_ref().expect("body should exist");
        assert_eq!(body["note_delta"], "[{\"insert\":\"New\\n\"}]");
        assert_eq!(body["base_delta"], "[{\"insert\":\"Old\\n\"}]");
        assert_eq!(body["base_version"], 4);
        assert!(body["client_mutation_id"]
            .as_str()
            .is_some_and(|value| value.starts_with("cli-")));
        assert_eq!(
            requests.await.expect("test server should finish"),
            vec!["GET /api/lists/7 HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn raw_cli_note_clear_sends_versioned_empty_delta() {
        let current = json!({
            "id": 7,
            "name": "Notes",
            "list_type": "note",
            "note_content": "Old",
            "note_delta": "[{\"insert\":\"Old\\n\"}]",
            "note_version": 4
        });
        let (base_url, requests) = server_with_base_url(vec![current.to_string()]).await;
        let command = Commands::Lists {
            action: ListCmd::Update {
                id: 7,
                name: None,
                icon: None,
                color: None,
                note_content: Some(String::default()),
                states: None,
                upvotes: None,
            },
        };

        let preview = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                dry_run_requests_for_command(&command)
                    .await
                    .expect("dry-run preview should build")
                    .expect("note clear should be dry-runnable")
            },
        )
        .await;

        assert_eq!(preview.len(), 2);
        assert_eq!(preview[0].method, "GET");
        let body = preview[1].body.as_ref().expect("PUT body should exist");
        assert_eq!(body["note_delta"], "[{\"insert\":\"\\n\"}]");
        assert_eq!(body["base_version"], 4);
        assert_eq!(requests.await.unwrap(), vec!["GET /api/lists/7 HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_mutation_does_not_require_live_api() {
        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_command_with_context(
                    Commands::Lists {
                        action: ListCmd::Delete { id: 9 },
                    },
                    CommandContext {
                        as_json: true,
                        dry_run: true,
                    },
                )
                .await
            },
        )
        .await;

        assert!(result.is_ok());
    }

    #[kramli_test_macros::tokio_test]
    async fn invite_dry_run_requires_confirmation_and_reports_inspection_read() {
        let link = "https://kram.li/i/InviteToken_1".to_string();
        let rejected = dry_run_requests_for_command(&Commands::Invite {
            action: InviteCmd::Accept {
                link: link.clone(),
                confirm: false,
            },
        })
        .await;
        assert!(rejected.is_err());

        let requests = dry_run_requests_for_command(&Commands::Invite {
            action: InviteCmd::Accept {
                link,
                confirm: true,
            },
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/api/invite-links/InviteToken_1");
        assert_eq!(requests[1].method, "POST");
        assert_eq!(requests[1].path, "/api/invite-links/InviteToken_1/accept");
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_folder_member_key_handoff_and_undo_contracts_are_stable() {
        let folder_create = dry_run_requests_for_command(&Commands::Folders {
            action: FolderCmd::Create {
                name: "Work".to_string(),
                icon: Some("folder".to_string()),
                color: Some("#123456".to_string()),
                parent: Some(2),
            },
        })
        .await
        .expect("folder dry-run should build")
        .expect("folder create should be dry-runnable");
        assert_eq!(folder_create[0].method, "POST");
        assert_eq!(folder_create[0].path, "/api/folders");

        let folder_update = dry_run_requests_for_command(&Commands::Folders {
            action: FolderCmd::Update {
                id: 3,
                name: Some("Renamed".to_string()),
                icon: None,
                color: None,
                parent: None,
            },
        })
        .await
        .expect("folder update dry-run should build")
        .expect("folder update should be dry-runnable");
        assert_eq!(folder_update[0].method, "PUT");
        assert_eq!(folder_update[0].path, "/api/folders/3");

        assert!(dry_run_requests_for_command(&Commands::Folders {
            action: FolderCmd::Update {
                id: 3,
                name: None,
                icon: None,
                color: None,
                parent: None,
            },
        })
        .await
        .is_err());

        let member_invite = dry_run_requests_for_command(&Commands::Members {
            action: MemberCmd::Invite {
                list_id: 7,
                email: "user@example.com".to_string(),
                role: "editor".to_string(),
            },
        })
        .await
        .expect("member dry-run should build")
        .expect("member invite should be dry-runnable");
        assert_eq!(member_invite[0].path, "/api/lists/7/invite");

        let key_create = dry_run_requests_for_command(&Commands::Keys {
            action: KeyCmd::Create {
                name: "CI".to_string(),
                scopes: "read,write".to_string(),
            },
        })
        .await
        .expect("key dry-run should build")
        .expect("key create should be dry-runnable");
        assert_eq!(key_create[0].path, "/api/api-keys");

        let handoff = dry_run_requests_for_command(&Commands::Handoff {
            action: HandoffCmd::Viewing {
                list_id: 5,
                list_name: Some("Groceries".to_string()),
                device: None,
            },
        })
        .await
        .expect("handoff dry-run should build")
        .expect("handoff viewing should be dry-runnable");
        assert_eq!(handoff[0].path, "/api/activity/viewing");

        let undo = dry_run_requests_for_command(&Commands::Undo { list_id: 9 })
            .await
            .expect("undo dry-run should build")
            .expect("undo should be dry-runnable");
        assert_eq!(undo[0].path, "/api/lists/9/undo");

        let redo = dry_run_requests_for_command(&Commands::Redo { list_id: 9 })
            .await
            .expect("redo dry-run should build")
            .expect("redo should be dry-runnable");
        assert_eq!(redo[0].path, "/api/lists/9/redo");

        let folder_delete = dry_run_requests_for_command(&Commands::Folders {
            action: FolderCmd::Delete { id: 4 },
        })
        .await
        .expect("folder delete dry-run should build")
        .expect("folder delete should be dry-runnable");
        assert_eq!(folder_delete[0].path, "/api/folders/4");

        let security = with_env_vars_async(&[("KRAMLI_ACK_TOKEN", "ack-test-token")], || async {
            dry_run_requests_for_command(&Commands::Security {
                action: SecurityCmd::Ack { token: None },
            })
            .await
            .expect("security dry-run should build")
            .expect("security ack should be dry-runnable")
        })
        .await;
        assert_eq!(security[0].path, "/api/security/login-ack");

        let accept_terms = dry_run_requests_for_command(&Commands::AcceptTerms { docs: None })
            .await
            .expect("accept terms dry-run should build")
            .expect("accept terms should be dry-runnable");
        assert_eq!(accept_terms[0].path, "/api/accept-terms");

        let privacy = dry_run_requests_for_command(&Commands::Privacy {
            action: PrivacyCmd::Reset,
        })
        .await
        .expect("privacy dry-run should build")
        .expect("privacy reset should be dry-runnable");
        assert_eq!(privacy[0].path, "config://privacy/reset");

        let logout = dry_run_requests_for_command(&Commands::Logout)
            .await
            .expect("logout dry-run should build")
            .expect("logout should be dry-runnable");
        assert_eq!(logout[0].path, "config://logout");

        let handoff_continue = dry_run_requests_for_command(&Commands::Handoff {
            action: HandoffCmd::Continue {
                list_id: 5,
                list_name: Some("Groceries".to_string()),
                device: Some("phone".to_string()),
            },
        })
        .await
        .expect("handoff continue dry-run should build")
        .expect("handoff continue should be dry-runnable");
        assert_eq!(handoff_continue[0].path, "/api/activity/continue-on-device");

        let handoff_clear = dry_run_requests_for_command(&Commands::Handoff {
            action: HandoffCmd::Clear,
        })
        .await
        .expect("handoff clear dry-run should build")
        .expect("handoff clear should be dry-runnable");
        assert_eq!(handoff_clear[0].path, "/api/activity/clear");

        let member_remove = dry_run_requests_for_command(&Commands::Members {
            action: MemberCmd::Remove {
                list_id: 7,
                user_id: 3,
            },
        })
        .await
        .expect("member remove dry-run should build")
        .expect("member remove should be dry-runnable");
        assert_eq!(member_remove[0].path, "/api/lists/7/members/3");

        let key_revoke = dry_run_requests_for_command(&Commands::Keys {
            action: KeyCmd::Revoke { key_id: 12 },
        })
        .await
        .expect("key revoke dry-run should build")
        .expect("key revoke should be dry-runnable");
        assert_eq!(key_revoke[0].path, "/api/api-keys/12");

        let list_update = dry_run_requests_for_command(&Commands::Lists {
            action: ListCmd::Update {
                id: 9,
                name: Some("Renamed".to_string()),
                icon: None,
                color: None,
                note_content: None,
                states: None,
                upvotes: None,
            },
        })
        .await
        .expect("list update dry-run should build")
        .expect("list update should be dry-runnable");
        assert_eq!(list_update[0].path, "/api/lists/9");
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_human_preview_prints_request_summary() {
        with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_command_with_context(
                    Commands::Undo { list_id: 3 },
                    CommandContext {
                        as_json: false,
                        dry_run: true,
                    },
                )
                .await
                .expect("human dry-run preview should succeed");
            },
        )
        .await;
    }

    #[kramli_test_macros::test]
    fn parse_priority_normalizes_clears_and_rejects_values() {
        assert_eq!(parse_priority(" HIGH "), Ok("high".to_string()));
        assert_eq!(parse_priority("Medium"), Ok("medium".to_string()));
        assert_eq!(parse_priority("low"), Ok("low".to_string()));
        assert_eq!(parse_priority("none"), Ok(String::default()));
        assert_eq!(parse_priority(""), Ok(String::default()));
        let error = parse_priority("urgent").expect_err("unknown priority must be rejected");
        assert!(
            error.contains("urgent") && error.contains("high"),
            "{error}"
        );
        assert!(
            Cli::try_parse_from(["kramli", "items", "add", "5", "Milk", "--priority", "max"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["kramli", "items", "update", "5", "--priority", "none"]).is_ok()
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn items_update_sends_parent_and_clears_it_with_no_parent() {
        let preview = |args: &[&str]| {
            let mut argv = vec!["kramli", "--dry-run", "items", "update", "9"];
            argv.extend_from_slice(args);
            let cli = Cli::try_parse_from(argv).expect("update flags should parse");
            async move {
                dry_run_requests_for_command(&cli.command.expect("command"))
                    .await
                    .expect("preview should succeed")
                    .expect("items update has a preview")
            }
        };
        let reparent = preview(&["--parent", "3"]).await;
        assert_eq!(reparent[0].method, "PUT");
        assert_eq!(reparent[0].path, "/api/items/9");
        assert_eq!(
            reparent[0]
                .body
                .as_ref()
                .and_then(|body| body.get("parent_item_id")),
            Some(&json!(3))
        );
        let detach = preview(&["--no-parent"]).await;
        assert_eq!(
            detach[0]
                .body
                .as_ref()
                .and_then(|body| body.get("parent_item_id")),
            Some(&Value::Null)
        );
        assert!(Cli::try_parse_from([
            "kramli",
            "items",
            "update",
            "9",
            "--parent",
            "3",
            "--no-parent"
        ])
        .is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn resolve_user_refs_skips_the_network_for_numeric_ids_and_resolves_names() {
        let closed = ApiClient::for_tests("http://127.0.0.1:9");
        assert_eq!(
            resolve_user_refs(
                &closed,
                Scope::List(7),
                &["4".to_string(), " 5 ".to_string(), String::default()]
            )
            .await,
            Ok(vec![4, 5])
        );

        let members = json!([
            {"user_id": 4, "display_name": "Ada", "email": "ada@example.test", "kramli_id": "ada"},
            {"user_id": 6, "display_name": "Bob", "email": "bob@example.test"},
            {"user_id": 7, "display_name": "Bob", "email": "bob2@example.test"}
        ])
        .to_string();
        let (api, requests) = api_with_responses(vec![members.clone()]).await;
        assert_eq!(
            resolve_user_refs(
                &api,
                Scope::List(7),
                &[
                    "@ada".to_string(),
                    "bob2@example.test".to_string(),
                    "3".to_string()
                ]
            )
            .await,
            Ok(vec![4, 7, 3])
        );
        assert_eq!(
            requests.await.expect("server should finish"),
            vec!["GET /api/lists/7/members HTTP/1.1"]
        );

        let (api, requests) = api_with_responses(vec![members.clone()]).await;
        let ambiguous = resolve_user_refs(&api, Scope::List(7), &["Bob".to_string()])
            .await
            .expect_err("two Bobs must be ambiguous");
        assert!(ambiguous.contains("Bob"), "{ambiguous}");
        requests.await.expect("server should finish");

        let (api, requests) = api_with_responses(vec![members]).await;
        let missing = resolve_user_refs(&api, Scope::List(7), &["Zed".to_string()])
            .await
            .expect_err("unknown member must fail instead of being dropped");
        assert!(missing.contains("Zed"), "{missing}");
        requests.await.expect("server should finish");

        let (api, requests) = api_with_responses(vec![
            json!({"id": 9, "list_id": 7, "text": "Milk"}).to_string(),
            json!([{"user_id": 4, "display_name": "Ada", "kramli_id": "ada"}]).to_string(),
        ])
        .await;
        assert_eq!(
            resolve_user_refs(&api, Scope::Item(9), &["ada".to_string()]).await,
            Ok(vec![4])
        );
        assert_eq!(
            requests.await.expect("server should finish"),
            vec![
                "GET /api/items/9 HTTP/1.1",
                "GET /api/lists/7/members HTTP/1.1"
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn explicit_invite_inspection_propagates_server_failures() {
        let (base_url, requests) = server_with_status(410, r#"{"error":"expired"}"#).await;
        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_invite(
                    InviteCmd::Inspect {
                        link: "https://kram.li/i/InviteToken_1".to_string(),
                    },
                    true,
                )
                .await
            },
        )
        .await;
        let error = result.expect_err("explicit inspection must not hide an expired invite");
        assert!(error.contains("expired") || error.contains("410"));
        assert_eq!(
            requests.await.unwrap(),
            vec!["GET /api/invite-links/InviteToken_1 HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn item_command_helpers_cover_api_paths_and_outputs() {
        let responses = vec![
            json!({"id": 5, "list_id": 7, "text": "Milk", "is_done": false, "tags": ["fresh"]})
                .to_string(),
            json!([{"id": 1, "text": "Nice"}]).to_string(),
            json!([
                {"id": 5, "list_id": 7, "text": "Milk", "is_done": false, "created_at": "2026-01-02"},
                {"id": 6, "list_id": 7, "text": "Bread", "is_done": true, "created_at": "2026-01-01"}
            ])
            .to_string(),
            list_response(7, "Groceries"),
            item_response(9, "Created"),
            item_response(9, "Updated"),
            json!([{"id": 9, "list_id": 7, "text": "Updated", "is_done": false, "tags": ["fresh"]}])
                .to_string(),
            json!({"id": 9, "list_id": 7, "text": "Done", "is_done": true, "tags": ["fresh"]})
                .to_string(),
            json!({"upvoted_by_me": true, "upvote_count": 3}).to_string(),
            json!({"ok": true, "undo_token": "undo-item"}).to_string(),
            json!([
                {"id": 1, "list_id": 7, "text": "Open", "is_done": false},
                {"id": 2, "list_id": 7, "text": "Done", "is_done": true}
            ])
            .to_string(),
            json!({"id": 4, "text": "Looks good"}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"count": 2}).to_string(),
        ];
        let (api, requests) = api_with_responses(responses).await;

        run_items_show(&api, true, 5)
            .await
            .expect("show should render json");
        run_items_list(
            &api,
            true,
            ItemListArgs {
                list_id: 7,
                open: true,
                completed: false,
                state: Some("open".to_string()),
                contains: Some("milk".to_string()),
                newest: true,
                oldest: false,
                offset: None,
                limit: Some(1),
                filters: ItemFilterArgs::default(),
            },
        )
        .await
        .expect("list should filter items");
        run_items_add(
            &api,
            true,
            ItemAddArgs {
                list_id: 7,
                text: "Created".to_string(),
                due: Some("2026-01-01".to_string()),
                due_time: Some("09:00".to_string()),
                planned: Some("2025-12-31".to_string()),
                planned_time: Some("18:00".to_string()),
                reminder: None,
                reminder_time: Some("08:30".to_string()),
                reminder_days_before: Some(1),
                reminder_offsets: Some(vec![60, 1440]),
                travel_time_minutes: Some(15),
                priority: Some("high".to_string()),
                tags: Some("fresh, dairy".to_string()),
                notes: Some("remember".to_string()),
                parent: Some(3),
                assign: Some("1, 2".to_string()),
                color: Some("#ffffff".to_string()),
                progress: Some("Open".to_string()),
                habit: None,
                health_metric: None,
                health_threshold: None,
                health_workout_type: None,
            },
        )
        .await
        .expect("add should post item");
        run_items_update(
            &api,
            true,
            ItemUpdateArgs {
                id: 9,
                text: Some("Updated".to_string()),
                due: Some("2026-01-02".to_string()),
                due_time: Some("10:00".to_string()),
                planned: Some("2026-01-01".to_string()),
                planned_time: Some("19:00".to_string()),
                reminder: Some(false),
                reminder_time: Some("09:15".to_string()),
                reminder_days_before: Some(2),
                reminder_offsets: Some(vec![30]),
                travel_time_minutes: Some(20),
                priority: Some("medium".to_string()),
                tags: Some("done".to_string()),
                notes: Some("updated".to_string()),
                assign: Some("2,3".to_string()),
                color: Some("#000000".to_string()),
                progress: Some("Done".to_string()),
                habit: None,
                health_metric: None,
                health_threshold: None,
                health_workout_type: None,
                clear_health_goal: false,
                parent: None,
                no_parent: false,
            },
        )
        .await
        .expect("update should put item");
        run_items_done(&api, true, 9)
            .await
            .expect("done should patch item");
        run_items_vote(&api, false, 9)
            .await
            .expect("vote should render human output");
        run_items_delete(&api, false, 9)
            .await
            .expect("delete should render human output");
        run_items_done_list(&api, true, 7)
            .await
            .expect("done list should filter completed items");
        run_items_comment(&api, false, 9, "Looks good".to_string())
            .await
            .expect("comment should post text");
        run_items_check_all(&api, true, 7)
            .await
            .expect("check all should post");
        run_items_clear_done(&api, false, 7)
            .await
            .expect("clear done should post");

        assert!(run_items_update(
            &api,
            true,
            ItemUpdateArgs {
                id: 10,
                text: None,
                due: None,
                due_time: None,
                planned: None,
                planned_time: None,
                reminder: None,
                reminder_time: None,
                reminder_days_before: None,
                reminder_offsets: None,
                travel_time_minutes: None,
                priority: None,
                tags: None,
                notes: None,
                assign: None,
                color: None,
                progress: None,
                habit: None,
                health_metric: None,
                health_threshold: None,
                health_workout_type: None,
                clear_health_goal: false,
                parent: None,
                no_parent: false,
            },
        )
        .await
        .is_err());

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "GET /api/items/5 HTTP/1.1");
        assert_eq!(requests[1], "GET /api/items/5/comments HTTP/1.1");
        assert_eq!(requests[2], "GET /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[3], "GET /api/lists/7 HTTP/1.1");
        assert_eq!(requests[4], "POST /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[5], "PUT /api/items/9 HTTP/1.1");
        assert_eq!(requests[6], "GET /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[7], "PATCH /api/items/9/done HTTP/1.1");
        assert_eq!(requests[8], "PATCH /api/items/9/upvote HTTP/1.1");
        assert_eq!(requests[9], "DELETE /api/items/9 HTTP/1.1");
        assert_eq!(requests[10], "GET /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[11], "POST /api/items/9/comments HTTP/1.1");
        assert_eq!(requests[12], "POST /api/lists/7/check-all HTTP/1.1");
        assert_eq!(requests[13], "POST /api/lists/7/clear-done HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn item_command_helpers_cover_alternate_output_branches() {
        let responses = vec![
            json!({"id": 5, "list_id": 7, "text": "Milk", "is_done": false}).to_string(),
            json!([{"id": 1, "text": "Nice"}]).to_string(),
            list_response(7, "Groceries"),
            item_response(10, "Created Human"),
            json!({"id": 11, "list_id": 7, "text": "Updated Without Tags", "is_done": false, "tags": ["kept"]}).to_string(),
            json!({"id": 12, "list_id": 7, "text": "Done Human", "tags": []}).to_string(),
            json!({"upvoted_by_me": false, "upvote_count": 0}).to_string(),
            json!({"ok": true}).to_string(),
            list_response(7, "Groceries"),
            json!([{"id": 1, "list_id": 7, "text": "Open", "is_done": false}]).to_string(),
            json!({"id": 13, "text": "Json comment"}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"count": 0}).to_string(),
            json!([{"id": 1, "text": "Other"}]).to_string(),
            list_response(7, "Groceries"),
            json!([{"id": 2, "list_id": 7, "text": "Done", "is_done": true}]).to_string(),
        ];
        let (api, requests) = api_with_responses(responses).await;

        with_env_vars_async(&[(TEST_KRAMLI_AUTO_HANDOFF_ENV, "false")], || async {
            run_items_show(&api, false, 5)
                .await
                .expect("show should render human output");
            run_items_add(
                &api,
                false,
                ItemAddArgs {
                    list_id: 7,
                    text: "Created Human".to_string(),
                    due: None,
                    due_time: None,
                    planned: None,
                    planned_time: None,
                    reminder: Some(true),
                    reminder_time: None,
                    reminder_days_before: None,
                    reminder_offsets: None,
                    travel_time_minutes: None,
                    priority: None,
                    tags: None,
                    notes: None,
                    parent: None,
                    assign: None,
                    color: None,
                    progress: None,
                    habit: None,
                    health_metric: None,
                    health_threshold: None,
                    health_workout_type: None,
                },
            )
            .await
            .expect("add should render human output");
            run_items_update(
                &api,
                false,
                ItemUpdateArgs {
                    id: 11,
                    text: Some("Updated Without Tags".to_string()),
                    due: None,
                    due_time: None,
                    planned: None,
                    planned_time: None,
                    reminder: None,
                    reminder_time: None,
                    reminder_days_before: None,
                    reminder_offsets: None,
                    travel_time_minutes: None,
                    priority: None,
                    tags: None,
                    notes: None,
                    assign: None,
                    color: None,
                    progress: None,
                    habit: None,
                    health_metric: None,
                    health_threshold: None,
                    health_workout_type: None,
                    clear_health_goal: false,
                    parent: None,
                    no_parent: false,
                },
            )
            .await
            .expect("update without tags should enrich from list");
            run_items_done(&api, false, 12)
                .await
                .expect("done should render human output");
            run_items_vote(&api, true, 12)
                .await
                .expect("vote should render json output");
            run_items_delete(&api, true, 12)
                .await
                .expect("delete should render json output");
            run_items_done_list(&api, false, 7)
                .await
                .expect("done list should render empty human output");
            run_items_comment(&api, true, 12, "Json comment".to_string())
                .await
                .expect("comment should render json output");
            run_items_check_all(&api, false, 7)
                .await
                .expect("check all should render human output");
            run_items_clear_done(&api, true, 7)
                .await
                .expect("clear done should render json output");
            assert!(fetch_item_from_list(&api, 7, 999).await.is_err());
            let mut item_without_list = ListItem {
                id: 99,
                list_id: None,
                text: "No list".to_string(),
                is_done: None,
                notes: None,
                tldr: None,
                due_date: None,
                due_time: None,
                planned_date: None,
                planned_time: None,
                repeat_label: None,
                repeat_type: None,
                repeat_days: None,
                repeat_interval_value: None,
                repeat_interval_unit: None,
                repeat_cron: None,
                repeat_start_date: None,
                repeat_end_date: None,
                reminder: None,
                reminder_time: None,
                reminder_days_before: None,
                reminder_offsets: None,
                travel_time_minutes: None,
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
                image_url: None,
                image_filename: None,
                attachments: None,
                user_id: None,
                last_edited_by: None,
                is_habit: None,
                health_goal: None,
                health_last_value: None,
                health_last_sync_at: None,
                revision: None,
                end_date: None,
                end_time: None,
                duration_minutes: None,
            };
            enrich_item_tags_from_list(&api, &mut item_without_list).await;
            assert!(item_without_list.tags.is_none());
            run_items_done_list(&api, false, 7)
                .await
                .expect("done list should render completed human output");
        })
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "GET /api/items/5 HTTP/1.1");
        assert_eq!(requests[1], "GET /api/items/5/comments HTTP/1.1");
        assert_eq!(requests[2], "GET /api/lists/7 HTTP/1.1");
        assert_eq!(requests[3], "POST /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[4], "PUT /api/items/11 HTTP/1.1");
        assert_eq!(requests[5], "PATCH /api/items/12/done HTTP/1.1");
        assert_eq!(requests[6], "PATCH /api/items/12/upvote HTTP/1.1");
        assert_eq!(requests[7], "DELETE /api/items/12 HTTP/1.1");
        assert_eq!(requests[8], "GET /api/lists/7 HTTP/1.1");
        assert_eq!(requests[9], "GET /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[10], "POST /api/items/12/comments HTTP/1.1");
        assert_eq!(requests[11], "POST /api/lists/7/check-all HTTP/1.1");
        assert_eq!(requests[12], "POST /api/lists/7/clear-done HTTP/1.1");
        assert_eq!(requests[13], "GET /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[14], "GET /api/lists/7 HTTP/1.1");
        assert_eq!(requests[15], "GET /api/lists/7/items HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn items_list_uses_note_content_for_note_lists() {
        let responses = vec![json!({
            "id": 7,
            "name": "Notizzettel",
            "list_type": "notizzettel",
            "note_content": "# Einkauf\n- [ ] Milch"
        })
        .to_string()];
        let (api, requests) = api_with_responses(responses).await;

        with_env_vars_async(&[(TEST_KRAMLI_AUTO_HANDOFF_ENV, "false")], || async {
            run_items_list(
                &api,
                false,
                ItemListArgs {
                    list_id: 7,
                    open: false,
                    completed: false,
                    state: None,
                    contains: None,
                    newest: false,
                    oldest: false,
                    offset: None,
                    limit: None,
                    filters: ItemFilterArgs::default(),
                },
            )
            .await
            .expect("note list should render note content");
        })
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/lists/7 HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn raw_cli_blocks_item_creation_in_note_lists() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 7, "name": "Notes", "list_type": "note"}).to_string(),
        ])
        .await;

        let result = run_items_add(
            &api,
            true,
            ItemAddArgs {
                list_id: 7,
                text: "Not a note item".to_string(),
                due: None,
                due_time: None,
                planned: None,
                planned_time: None,
                reminder: None,
                reminder_time: None,
                reminder_days_before: None,
                reminder_offsets: None,
                travel_time_minutes: None,
                priority: None,
                tags: None,
                notes: None,
                parent: None,
                assign: None,
                color: None,
                progress: None,
                habit: None,
                health_metric: None,
                health_threshold: None,
                health_workout_type: None,
            },
        )
        .await;

        assert_eq!(result, Err(tr("note-task-mutation-blocked")));
        assert_eq!(requests.await.unwrap(), vec!["GET /api/lists/7 HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_items_dispatches_all_subcommands() {
        let responses = vec![
            json!([{"id": 1, "list_id": 7, "text": "Milk", "is_done": false}]).to_string(),
            json!({"id": 5, "list_id": 7, "text": "Shown", "is_done": false}).to_string(),
            json!([]).to_string(),
            list_response(7, "Groceries"),
            item_response(9, "Created"),
            item_response(9, "Updated"),
            json!([{"id": 9, "list_id": 7, "text": "Updated", "is_done": false, "tags": ["done"]}])
                .to_string(),
            json!({"id": 9, "list_id": 7, "text": "Done", "is_done": true, "tags": []}).to_string(),
            json!({"upvoted_by_me": true, "upvote_count": 1}).to_string(),
            json!({"ok": true}).to_string(),
            json!([{"id": 2, "list_id": 7, "text": "Done", "is_done": true}]).to_string(),
            json!({"id": 3, "text": "Comment"}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"count": 1}).to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (TEST_KRAMLI_AUTO_HANDOFF_ENV, "false"),
            ],
            || async {
                run_items(
                    ItemCmd::List {
                        list_id: 7,
                        open: false,
                        completed: false,
                        state: None,
                        contains: None,
                        newest: false,
                        oldest: false,
                        offset: None,
                        limit: None,
                        filters: ItemFilterArgs::default(),
                    },
                    true,
                )
                .await
                .expect("items list should dispatch");
                run_items(ItemCmd::Show { id: 5 }, true)
                    .await
                    .expect("items show should dispatch");
                run_items(
                    ItemCmd::Add {
                        list_id: 7,
                        text: "Created".to_string(),
                        due: None,
                        due_time: None,
                        planned: None,
                        planned_time: None,
                        reminder: None,
                        reminder_time: None,
                        reminder_days_before: None,
                        reminder_offsets: None,
                        travel_time_minutes: None,
                        priority: None,
                        tags: None,
                        notes: None,
                        parent: None,
                        assign: None,
                        color: None,
                        progress: None,
                        habit: None,
                        health_metric: None,
                        health_threshold: None,
                        health_workout_type: None,
                    },
                    true,
                )
                .await
                .expect("items add should dispatch");
                run_items(
                    ItemCmd::Update {
                        id: 9,
                        text: Some("Updated".to_string()),
                        due: None,
                        due_time: None,
                        planned: None,
                        planned_time: None,
                        reminder: None,
                        reminder_time: None,
                        reminder_days_before: None,
                        reminder_offsets: None,
                        travel_time_minutes: None,
                        priority: None,
                        tags: Some("done".to_string()),
                        notes: None,
                        assign: None,
                        color: None,
                        progress: None,
                        habit: None,
                        health_metric: None,
                        health_threshold: None,
                        health_workout_type: None,
                        clear_health_goal: false,
                        parent: None,
                        no_parent: false,
                    },
                    true,
                )
                .await
                .expect("items update should dispatch");
                run_items(ItemCmd::Done { id: 9 }, true)
                    .await
                    .expect("items done should dispatch");
                run_items(ItemCmd::Vote { id: 9 }, true)
                    .await
                    .expect("items vote should dispatch");
                run_items(ItemCmd::Delete { id: 9 }, true)
                    .await
                    .expect("items delete should dispatch");
                run_items(ItemCmd::DoneList { list_id: 7 }, true)
                    .await
                    .expect("items done-list should dispatch");
                run_items(
                    ItemCmd::Comment {
                        id: 9,
                        text: "Comment".to_string(),
                    },
                    true,
                )
                .await
                .expect("items comment should dispatch");
                run_items(ItemCmd::CheckAll { list_id: 7 }, true)
                    .await
                    .expect("items check-all should dispatch");
                run_items(ItemCmd::ClearDone { list_id: 7 }, true)
                    .await
                    .expect("items clear-done should dispatch");
            },
        )
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "GET /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[1], "GET /api/items/5 HTTP/1.1");
        assert_eq!(requests[2], "GET /api/items/5/comments HTTP/1.1");
        assert_eq!(requests[3], "GET /api/lists/7 HTTP/1.1");
        assert_eq!(requests[4], "POST /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[5], "PUT /api/items/9 HTTP/1.1");
        assert_eq!(requests[6], "GET /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[7], "PATCH /api/items/9/done HTTP/1.1");
        assert_eq!(requests[8], "PATCH /api/items/9/upvote HTTP/1.1");
        assert_eq!(requests[9], "DELETE /api/items/9 HTTP/1.1");
        assert_eq!(requests[10], "GET /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[11], "POST /api/items/9/comments HTTP/1.1");
        assert_eq!(requests[12], "POST /api/lists/7/check-all HTTP/1.1");
        assert_eq!(requests[13], "POST /api/lists/7/clear-done HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn folder_member_and_key_commands_cover_api_paths() {
        let responses = vec![
            json!([{"id": 3, "name": "House", "icon": "folder", "color": "#fff"}])
                .to_string(),
            json!({"id": 4, "name": "Created", "parent_folder_id": 3}).to_string(),
            json!({"id": 4, "name": "Updated", "color": "#000"}).to_string(),
            json!({"ok": true}).to_string(),
            json!([{"user_id": 2, "display_name": "Ada", "email": "ada@example.test", "role": "editor", "type": "member"}]).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"invite_url": "https://kram.li/i/server"}).to_string(),
            json!({"invite_url": "https://kram.li/i/json"}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
            json!([
                {"id": 1, "name": "Full", "scopes": "all", "is_active": true, "last_used_at": "2026-01-01"},
                {"id": 2, "name": null, "scopes": ["lists:read", "items:write"], "is_active": false, "last_used_at": null}
            ]).to_string(),
            json!([]).to_string(),
            json!({"key": "kramli_new"}).to_string(),
            json!({"key": "kramli_json"}).to_string(),
            json!({"ok": true}).to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_folders(FolderCmd::List, true)
                    .await
                    .expect("folder list json should succeed");
                run_folders(
                    FolderCmd::Create {
                        name: "Created".to_string(),
                        icon: Some("folder".to_string()),
                        color: Some("#fff".to_string()),
                        parent: Some(3),
                    },
                    false,
                )
                .await
                .expect("folder create should succeed");
                run_folders(
                    FolderCmd::Update {
                        id: 4,
                        name: Some("Updated".to_string()),
                        icon: None,
                        color: Some("#000".to_string()),
                        parent: None,
                    },
                    true,
                )
                .await
                .expect("folder update json should succeed");
                assert!(run_folders(
                    FolderCmd::Update {
                        id: 4,
                        name: None,
                        icon: None,
                        color: None,
                        parent: None,
                    },
                    false,
                )
                .await
                .is_err());
                run_folders(FolderCmd::Delete { id: 4 }, false)
                    .await
                    .expect("folder delete should succeed");

                run_members(MemberCmd::List { list_id: 7 }, true)
                    .await
                    .expect("member list json should succeed");
                run_members(
                    MemberCmd::Invite {
                        list_id: 7,
                        email: "ada@example.test".to_string(),
                        role: "editor".to_string(),
                    },
                    false,
                )
                .await
                .expect("member invite should succeed");
                run_members(
                    MemberCmd::Remove {
                        list_id: 7,
                        user_id: 2,
                    },
                    false,
                )
                .await
                .expect("member remove should succeed");
                run_members(
                    MemberCmd::Role {
                        list_id: 7,
                        user_id: 2,
                        role: "viewer".to_string(),
                    },
                    false,
                )
                .await
                .expect("member role should succeed");
                run_members(MemberCmd::InviteLink { list_id: 7 }, false)
                    .await
                    .expect("invite link human should succeed");
                run_members(MemberCmd::InviteLink { list_id: 7 }, true)
                    .await
                    .expect("invite link json should succeed");
                run_members(MemberCmd::Unshare { list_id: 7 }, false)
                    .await
                    .expect("unshare should succeed");
                run_members(MemberCmd::Leave { list_id: 7 }, false)
                    .await
                    .expect("leave should succeed");

                run_keys(KeyCmd::List, false)
                    .await
                    .expect("key list human should succeed");
                run_keys(KeyCmd::List, false)
                    .await
                    .expect("empty key list should succeed");
                run_keys(
                    KeyCmd::Create {
                        name: "CLI".to_string(),
                        scopes: "all, lists:read".to_string(),
                    },
                    false,
                )
                .await
                .expect("key create human should succeed");
                run_keys(
                    KeyCmd::Create {
                        name: "JSON".to_string(),
                        scopes: "items:write".to_string(),
                    },
                    true,
                )
                .await
                .expect("key create json should succeed");
                run_keys(KeyCmd::Revoke { key_id: 2 }, false)
                    .await
                    .expect("key revoke should succeed");
            },
        )
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "GET /api/folders HTTP/1.1");
        assert_eq!(requests[1], "POST /api/folders HTTP/1.1");
        assert_eq!(requests[2], "PUT /api/folders/4 HTTP/1.1");
        assert_eq!(requests[3], "DELETE /api/folders/4 HTTP/1.1");
        assert_eq!(requests[4], "GET /api/lists/7/members HTTP/1.1");
        assert_eq!(requests[5], "POST /api/lists/7/invite HTTP/1.1");
        assert_eq!(requests[6], "DELETE /api/lists/7/members/2 HTTP/1.1");
        assert_eq!(requests[7], "PATCH /api/lists/7/members/2 HTTP/1.1");
        assert_eq!(requests[8], "POST /api/lists/7/invite-link HTTP/1.1");
        assert_eq!(requests[9], "POST /api/lists/7/invite-link HTTP/1.1");
        assert_eq!(requests[10], "DELETE /api/lists/7/share HTTP/1.1");
        assert_eq!(requests[11], "POST /api/lists/7/leave HTTP/1.1");
        assert_eq!(requests[12], "GET /api/api-keys HTTP/1.1");
        assert_eq!(requests[13], "GET /api/api-keys HTTP/1.1");
        assert_eq!(requests[14], "POST /api/api-keys HTTP/1.1");
        assert_eq!(requests[15], "POST /api/api-keys HTTP/1.1");
        assert_eq!(requests[16], "DELETE /api/api-keys/2 HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn account_security_handoff_ping_and_config_commands_cover_api_paths() {
        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let security = json!({
            "security_email_login_alerts": false
        })
        .to_string();
        let responses = vec![
            profile.clone(),
            profile,
            security.clone(),
            security,
            json!({"ok": true, "message": "confirmed"}).to_string(),
            json!({"ok": false, "error": "bad token"}).to_string(),
            json!({"legal": {"pending": []}}).to_string(),
            json!({"legal": {"pending": [{"key": "privacy"}]}}).to_string(),
            json!({"ok": true, "viewing": true}).to_string(),
            json!({"ok": true, "continued": true}).to_string(),
            json!({"ok": true, "cleared": true}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_profile(false)
                    .await
                    .expect("profile human should fetch profile");
                run_profile(true)
                    .await
                    .expect("profile json should fetch profile");
                run_security(SecurityCmd::Status, false)
                    .await
                    .expect("security human should fetch status");
                run_security(SecurityCmd::Status, true)
                    .await
                    .expect("security json should fetch status");
                run_security(
                    SecurityCmd::Ack {
                        token: Some(" token-1 ".to_string()),
                    },
                    false,
                )
                .await
                .expect("security ack should confirm");
                assert!(run_security(
                    SecurityCmd::Ack {
                        token: Some("token-2".to_string()),
                    },
                    false,
                )
                .await
                .is_err());
                assert!(run_security(SecurityCmd::Ack { token: None }, false)
                    .await
                    .is_err());

                run_accept_terms(Some(vec!["agb".to_string()]), false)
                    .await
                    .expect("accept terms human should post");
                run_accept_terms(Some(vec!["privacy".to_string()]), true)
                    .await
                    .expect("accept terms json should post");
                assert!(run_accept_terms(Some(vec!["unknown".to_string()]), false)
                    .await
                    .is_err());

                run_handoff(
                    HandoffCmd::Viewing {
                        list_id: 7,
                        list_name: Some("Groceries".to_string()),
                        device: Some("Laptop".to_string()),
                    },
                    false,
                )
                .await
                .expect("handoff viewing should post");
                run_handoff(
                    HandoffCmd::Continue {
                        list_id: 7,
                        list_name: None,
                        device: None,
                    },
                    true,
                )
                .await
                .expect("handoff continue json should post");
                run_handoff(HandoffCmd::Clear, false)
                    .await
                    .expect("handoff clear should post");

                run_ping(true).await.expect("ping json should succeed");
                run_ping(false).await.expect("ping human should succeed");
                run_config(true).expect("config json should render");
                run_config(false).expect("config human should render");
            },
        )
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "GET /api/profile HTTP/1.1");
        assert_eq!(requests[1], "GET /api/profile HTTP/1.1");
        assert_eq!(requests[2], "GET /api/security HTTP/1.1");
        assert_eq!(requests[3], "GET /api/security HTTP/1.1");
        assert_eq!(requests[4], "POST /api/security/login-ack HTTP/1.1");
        assert_eq!(requests[5], "POST /api/security/login-ack HTTP/1.1");
        assert_eq!(requests[6], "POST /api/accept-terms HTTP/1.1");
        assert_eq!(requests[7], "POST /api/accept-terms HTTP/1.1");
        assert_eq!(requests[8], "POST /api/activity/viewing HTTP/1.1");
        assert_eq!(
            requests[9],
            "POST /api/activity/continue-on-device HTTP/1.1"
        );
        assert_eq!(requests[10], "POST /api/activity/clear HTTP/1.1");
        assert_eq!(requests[11], "GET /api/ping HTTP/1.1");
        assert_eq!(requests[12], "GET /api/ping HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn ping_privacy_and_update_output_cover_remaining_branches() {
        let (base_url, requests) = server_with_status(500, "{}").await;
        with_env_vars_async(&[("KRAMLI_URL", base_url.as_str())], || async {
            run_ping(false)
                .await
                .expect("ping human should handle non-success status");
        })
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/ping HTTP/1.1"]);

        let temp_config_root = std::env::temp_dir().join(format!(
            "kramli-cli-privacy-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&temp_config_root).expect("temp config dir should be created");
        with_env_vars_async(
            &[
                (
                    "HOME",
                    temp_config_root
                        .to_str()
                        .expect("temp config dir should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    temp_config_root
                        .to_str()
                        .expect("temp config dir should be valid utf-8"),
                ),
            ],
            || async {
                run_privacy(PrivacyCmd::Reset, true).expect("privacy reset json should succeed");
                run_privacy(PrivacyCmd::Reset, false).expect("privacy reset human should succeed");
            },
        )
        .await;

        print_update_check_result(
            "1.2.3".to_string(),
            GitHubRelease {
                tag_name: "1.2.3".to_string(),
                html_url: None,
            },
            false,
        )
        .expect("up-to-date output should succeed");
        print_update_check_result(
            "1.2.3".to_string(),
            GitHubRelease {
                tag_name: "not-a-semver".to_string(),
                html_url: None,
            },
            false,
        )
        .expect("unknown-version output should succeed");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_command_dispatches_safe_api_backed_commands() {
        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let responses = vec![
            profile.clone(),
            profile.clone(),
            json!([{"id": 7, "name": "Groceries"}]).to_string(),
            json!([{"id": 9, "list_id": 7, "text": "Milk", "is_done": false}]).to_string(),
            json!([{"id": 4, "name": "House"}]).to_string(),
            json!([{"user_id": 2, "display_name": "Ada", "role": "viewer", "type": "member"}])
                .to_string(),
            json!([{"id": 1, "name": "Read", "scopes": "all", "is_active": true}]).to_string(),
            json!({"lists": [], "items": []}).to_string(),
            json!([{"id": 1, "action": "created", "created_at": "2026-01-01"}]).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
            profile,
            json!({"security_email_login_alerts": true}).to_string(),
            json!({"legal": {"pending": []}}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"lists": [], "items": []}).to_string(),
            json!({"id": 5, "list_id": 7, "text": "Fallback", "is_done": false}).to_string(),
            json!({"id": 7, "name": "Groceries"}).to_string(),
            json!({"lists": [], "items": []}).to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (TEST_KRAMLI_AUTO_HANDOFF_ENV, "false"),
            ],
            || async {
                run_command(Commands::Status, true)
                    .await
                    .expect("status dispatch should succeed");
                run_status(false)
                    .await
                    .expect("human status should succeed");
                run_command(
                    Commands::Lists {
                        action: ListCmd::List,
                    },
                    true,
                )
                .await
                .expect("lists dispatch should succeed");
                run_command(
                    Commands::Items {
                        action: Box::new(ItemCmd::List {
                            list_id: 7,
                            open: false,
                            completed: false,
                            state: None,
                            contains: None,
                            newest: false,
                            oldest: true,
                            offset: None,
                            limit: None,
                            filters: ItemFilterArgs::default(),
                        }),
                    },
                    true,
                )
                .await
                .expect("items dispatch should succeed");
                run_command(
                    Commands::Folders {
                        action: FolderCmd::List,
                    },
                    true,
                )
                .await
                .expect("folders dispatch should succeed");
                run_command(
                    Commands::Members {
                        action: MemberCmd::List { list_id: 7 },
                    },
                    true,
                )
                .await
                .expect("members dispatch should succeed");
                run_command(
                    Commands::Keys {
                        action: KeyCmd::List,
                    },
                    true,
                )
                .await
                .expect("keys dispatch should succeed");
                run_command(
                    Commands::Search {
                        query: "milk".to_string(),
                    },
                    true,
                )
                .await
                .expect("search dispatch should succeed");
                run_command(
                    Commands::Activity {
                        list_id: 7,
                        limit: 1,
                        before: None,
                        all: false,
                    },
                    true,
                )
                .await
                .expect("activity dispatch should succeed");
                run_command(Commands::Undo { list_id: 7 }, true)
                    .await
                    .expect("undo dispatch should succeed");
                run_command(Commands::Redo { list_id: 7 }, true)
                    .await
                    .expect("redo dispatch should succeed");
                run_command(Commands::Profile, true)
                    .await
                    .expect("profile dispatch should succeed");
                run_command(
                    Commands::Security {
                        action: SecurityCmd::Status,
                    },
                    true,
                )
                .await
                .expect("security dispatch should succeed");
                run_command(
                    Commands::AcceptTerms {
                        docs: Some(vec!["agb".to_string(), "privacy".to_string()]),
                    },
                    true,
                )
                .await
                .expect("accept terms dispatch should succeed");
                run_command(
                    Commands::Handoff {
                        action: HandoffCmd::Clear,
                    },
                    true,
                )
                .await
                .expect("handoff dispatch should succeed");
                run_command(Commands::Ping, true)
                    .await
                    .expect("ping dispatch should succeed");
                run_search("#5", true)
                    .await
                    .expect("fallback search should succeed");
                run_search("milk", false)
                    .await
                    .expect("human search should succeed");
                run_command(Commands::Config, true)
                    .await
                    .expect("config dispatch should render");
                run_command(
                    Commands::Login {
                        url: Some("https://example.test".to_string()),
                    },
                    false,
                )
                .await
                .expect("test login dispatch should be inert");
                run_command(Commands::Logout, false)
                    .await
                    .expect("test logout dispatch should be inert");
                run_command(Commands::UpdateCheck, true)
                    .await
                    .expect("test update dispatch should be inert");
                run_command(
                    Commands::Privacy {
                        action: PrivacyCmd::Reset,
                    },
                    true,
                )
                .await
                .expect("test privacy dispatch should be inert");
                run_command(Commands::Mcp, true)
                    .await
                    .expect("test mcp dispatch should be inert");
                run_command(Commands::Completions { shell: Shell::Bash }, true)
                    .await
                    .expect("completions dispatch should render");
                assert!(run_command(
                    Commands::Batch {
                        file: temp_batch_file("dispatch-batch", "not-a-command\n"),
                        keep_going: false,
                    },
                    false,
                )
                .await
                .is_err());
            },
        )
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "GET /api/profile HTTP/1.1");
        assert_eq!(requests[1], "GET /api/profile HTTP/1.1");
        assert_eq!(requests[2], "GET /api/lists HTTP/1.1");
        assert_eq!(requests[3], "GET /api/lists/7/items HTTP/1.1");
        assert_eq!(requests[4], "GET /api/folders HTTP/1.1");
        assert_eq!(requests[5], "GET /api/lists/7/members HTTP/1.1");
        assert_eq!(requests[6], "GET /api/api-keys HTTP/1.1");
        assert!(requests[7].starts_with("GET /api/search?"));
        let activity_url = reqwest::Url::parse(&format!(
            "http://localhost{}",
            requests[8]
                .split_whitespace()
                .nth(1)
                .expect("activity path")
        ))
        .expect("activity URL");
        assert_eq!(activity_url.path(), "/api/lists/7/activity");
        let activity_params: std::collections::HashMap<_, _> =
            activity_url.query_pairs().into_owned().collect();
        assert_eq!(activity_params.get("limit").map(String::as_str), Some("1"));
        assert_eq!(
            activity_params.get("envelope").map(String::as_str),
            Some("1")
        );
        assert_eq!(requests[9], "POST /api/lists/7/undo HTTP/1.1");
        assert_eq!(requests[10], "POST /api/lists/7/redo HTTP/1.1");
        assert_eq!(requests[11], "GET /api/profile HTTP/1.1");
        assert_eq!(requests[12], "GET /api/security HTTP/1.1");
        assert_eq!(requests[13], "POST /api/accept-terms HTTP/1.1");
        assert_eq!(requests[14], "POST /api/activity/clear HTTP/1.1");
        assert_eq!(requests[15], "GET /api/ping HTTP/1.1");
        assert!(requests[16].starts_with("GET /api/search?"));
        assert_eq!(requests[17], "GET /api/items/5 HTTP/1.1");
        assert_eq!(requests[18], "GET /api/lists/7 HTTP/1.1");
        assert!(requests[19].starts_with("GET /api/search?"));
    }

    #[kramli_test_macros::tokio_test]
    async fn status_human_output_covers_logged_out_branch() {
        with_env_vars_async(&[(TEST_KRAMLI_API_KEY_ENV, "")], || async {
            run_status(false)
                .await
                .expect("logged out status should render");
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn env_var_helper_restores_existing_values() {
        // Use a unique probe var never touched by other tests or prod code, to avoid
        // cross-test pollution on the global process environment (KRAMLI_API_KEY etc).
        let probe = format!(
            "{TEST_ENV_FLAG_ENV}_restore_existing_{}_{}",
            std::process::id(),
            unix_timestamp_secs()
        );
        std::env::remove_var(&probe);

        let prior = std::env::var(&probe).ok(); // None
        with_env_vars_async(&[(&probe, "before")], || async {
            with_env_vars_async_unlocked(&[(&probe, "during")], || async {
                assert_eq!(std::env::var(&probe).as_deref(), Ok("during"));
            })
            .await;

            assert_eq!(std::env::var(&probe).as_deref(), Ok("before"));
        })
        .await;

        assert_eq!(std::env::var(&probe).ok(), prior);

        // Explicitly test restoration of a pre-existing value (not just absent).
        std::env::set_var(&probe, "original_prior");
        with_env_vars_async(&[(&probe, "temporary")], || async {
            assert_eq!(std::env::var(&probe).as_deref(), Ok("temporary"));
        })
        .await;
        assert_eq!(
            std::env::var(&probe).ok(),
            Some("original_prior".to_string())
        );

        std::env::remove_var(&probe);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_lists_dispatches_mutation_subcommands() {
        let responses = vec![
            list_response(7, "Created"),
            list_response(7, "Updated"),
            json!({"ok": true}).to_string(),
            list_response(7, "Moved"),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;

        with_env_vars_async(
            &[("KRAMLI_URL", &base_url), ("KRAMLI_API_KEY", "test")],
            || async {
                run_lists(
                    ListCmd::Create {
                        name: "Created".to_string(),
                        icon: None,
                        color: None,
                        folder: None,
                        list_type: Some("notizzettel".to_string()),
                        note_content: Some("# Start".to_string()),
                        states: None,
                    },
                    true,
                )
                .await
                .expect("create should dispatch");
                run_lists(
                    ListCmd::Update {
                        id: 7,
                        name: Some("Updated".to_string()),
                        icon: None,
                        color: None,
                        note_content: None,
                        states: None,
                        upvotes: None,
                    },
                    true,
                )
                .await
                .expect("update should dispatch");
                run_lists(ListCmd::Delete { id: 7 }, true)
                    .await
                    .expect("delete should dispatch");
                run_lists(
                    ListCmd::Move {
                        id: 7,
                        folder_id: Some(3),
                    },
                    true,
                )
                .await
                .expect("move should dispatch");
            },
        )
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "POST /api/lists HTTP/1.1");
        assert_eq!(requests[1], "PUT /api/lists/7 HTTP/1.1");
        assert_eq!(requests[2], "DELETE /api/lists/7 HTTP/1.1");
        assert_eq!(requests[3], "PUT /api/lists/7 HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_batch_reports_parse_and_nested_command_errors() {
        let shell_error = temp_batch_file("shell-error", "\"unterminated\n");
        assert!(run_batch(&shell_error, false, false).await.is_err());

        let cli_error = temp_batch_file("cli-error", "not-a-command\n");
        assert!(run_batch(&cli_error, false, false).await.is_err());

        let nested_error = temp_batch_file("nested-error", "batch -\n");
        assert!(run_batch(&nested_error, false, false).await.is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn run_batch_json_reports_parse_nested_and_child_failures() {
        let file = temp_batch_file(
            "json-batch",
            "# ignored\n\n\"unterminated\nnot-a-command\nbatch -\n",
        );

        assert!(run_batch_json(&file, true).await.is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn run_batch_json_covers_read_break_and_success_branches() {
        let missing = std::env::temp_dir().join(format!(
            "kramli-cli-missing-json-batch-{}-{}.txt",
            std::process::id(),
            unix_timestamp_secs()
        ));
        assert!(run_batch_json(&missing.to_string_lossy(), true)
            .await
            .is_err());

        let parse_break = temp_batch_file("json-batch-break", "\"unterminated\nstatus\n");
        assert!(run_batch_json(&parse_break, false).await.is_err());

        let child_failure = temp_batch_file("json-batch-child", "status\n");
        // Clear a sibling test's custom batch executable so `status` cannot
        // succeed via a stub script under parallel execution.
        with_env_vars_async(&[(KRAMLI_BATCH_EXECUTABLE_ENV, "")], || async {
            assert!(run_batch_json(&child_failure, false).await.is_err());
        })
        .await;

        let empty = temp_batch_file("json-batch-empty", "# comment\n\n");
        run_batch_json(&empty, false)
            .await
            .expect("empty JSON batch should succeed");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_batch_json_covers_custom_executable_json_and_spawn_error_paths() {
        let batch_file = temp_batch_file("json-batch-custom-exe", "status\n");
        let ok_script = temp_batch_executable(
            "json-batch-ok-script",
            "#!/bin/sh\nprintf '{\"ok\":true}\\n'\n",
        );

        with_env_vars_async(
            &[(KRAMLI_BATCH_EXECUTABLE_ENV, ok_script.as_str())],
            || async {
                run_batch_json(&batch_file, false)
                    .await
                    .expect("custom executable should allow successful JSON parse");
            },
        )
        .await;

        with_env_vars_async(
            &[(
                KRAMLI_BATCH_EXECUTABLE_ENV,
                "/definitely/missing-kramli-executable",
            )],
            || async {
                let err = run_batch_json(&batch_file, false)
                    .await
                    .expect_err("missing executable should produce spawn error");
                assert!(err.contains("line 1:"));
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_batch_non_json_covers_success_and_runtime_failure_paths() {
        let ok_file = temp_batch_file("batch-non-json-ok", "# comment\n\nconfig\n");
        run_batch(&ok_file, false, false)
            .await
            .expect("non-json batch with config should succeed");

        let fail_file = temp_batch_file("batch-non-json-fail", "lists resolve '   '\n");
        assert!(run_batch(&fail_file, false, false).await.is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn status_logged_in_and_profile_error_branches_are_covered() {
        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (base_url, requests) = server_with_base_url(vec![profile.clone(), profile]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_status(true)
                    .await
                    .expect("status json logged-in branch should succeed");
                run_status(false)
                    .await
                    .expect("status human logged-in branch should succeed");
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(
            requests,
            vec!["GET /api/profile HTTP/1.1", "GET /api/profile HTTP/1.1"]
        );

        let (error_base_url, error_requests) = server_with_status(500, "{}").await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", error_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_status(false)
                    .await
                    .expect("status human should tolerate profile endpoint errors");
            },
        )
        .await;
        let error_requests = error_requests.await.expect("test server should finish");
        assert_eq!(error_requests, vec!["GET /api/profile HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn invite_link_and_key_create_fallback_outputs_are_covered() {
        let responses = vec![
            json!({"ok": true}).to_string(),
            json!({"id": 1}).to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_members(MemberCmd::InviteLink { list_id: 7 }, false)
                    .await
                    .expect("invite-link fallback output should succeed");
                run_keys(
                    KeyCmd::Create {
                        name: "fallback".to_string(),
                        scopes: "all".to_string(),
                    },
                    false,
                )
                .await
                .expect("key-create fallback output should succeed");
            },
        )
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "POST /api/lists/7/invite-link HTTP/1.1");
        assert_eq!(requests[1], "POST /api/api-keys HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn list_resolve_and_accept_terms_pending_human_branch_are_covered() {
        with_env_vars_async(&[(TEST_KRAMLI_API_KEY_ENV, "kramli_test")], || async {
            run_lists(
                ListCmd::Resolve {
                    reference: "7".to_string(),
                },
                false,
            )
            .await
            .expect("list resolve should render human output");
        })
        .await;

        let (base_url, requests) = server_with_base_url(vec![
            json!({"legal": {"pending": [{"key": "agb"}, {"key": "privacy"}]}}).to_string(),
        ])
        .await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_accept_terms(None, false)
                    .await
                    .expect("accept terms should render pending-doc human branch");
            },
        )
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["POST /api/accept-terms HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn handoff_device_label_prefers_env_and_truncates_values() {
        let long_label = "X".repeat(120);
        with_env_vars_async(
            &[(KRAMLI_DEVICE_LABEL_ENV, long_label.as_str())],
            || async {
                let label = default_handoff_device_label(None);
                assert_eq!(label.len(), 80);
                assert!(label.chars().all(|ch| ch == 'X'));
            },
        )
        .await;
    }

    #[kramli_test_macros::test]
    fn update_check_human_output_available_branch_is_covered() {
        print_update_check_result(
            "1.0.0".to_string(),
            GitHubRelease {
                tag_name: "1.1.0".to_string(),
                html_url: Some("https://example.invalid/release".to_string()),
            },
            false,
        )
        .expect("update-available output should succeed");
    }

    #[kramli_test_macros::test]
    fn run_logout_is_inert_without_credentials() {
        let config_path = std::env::temp_dir()
            .join("kramli-cli-logout-test")
            .join(format!("{}-config.json", std::process::id()));
        crate::test_env::with_env_vars(
            &[(
                KRAMLI_CONFIG_PATH_ENV,
                config_path
                    .to_str()
                    .expect("temp config path should be valid utf-8"),
            )],
            || {
                let cfg = Config::load();
                run_logout_with(&cfg, |_| Ok(()))
                    .expect("logout should succeed without touching keychain");
            },
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_with_covers_invalid_success_and_profile_error_paths() {
        assert!(
            run_login_with(None, || Ok("bad".to_string()), |_, _| Ok(()), |_| Ok(()))
                .await
                .is_err()
        );

        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-login-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");

        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (error_base_url, error_requests) = server_with_status(500, "{}").await;
        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                ("KRAMLI_URL", error_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                assert!(run_login_with(
                    None,
                    || Ok("kramli_test".to_string()),
                    |_, _| Ok(()),
                    delete_api_key,
                )
                .await
                .is_err());
            },
        )
        .await;
        let error_requests = error_requests.await.expect("test server should finish");
        assert_eq!(error_requests, vec!["GET /api/profile HTTP/1.1"]);

        let (base_url, requests) = server_with_base_url(vec![profile.clone()]).await;
        let (second_error_base_url, second_error_requests) = server_with_status(500, "{}").await;
        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                ("KRAMLI_URL", second_error_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                assert!(run_login_with(
                    None,
                    || Ok("kramli_test".to_string()),
                    |_, _| Ok(()),
                    |_| Ok(()),
                )
                .await
                .is_err());
            },
        )
        .await;
        let second_error_requests = second_error_requests
            .await
            .expect("second error test server should finish");
        assert_eq!(second_error_requests, vec!["GET /api/profile HTTP/1.1"]);

        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_login_with(
                    None,
                    || Ok("kramli_test".to_string()),
                    store_api_key,
                    noop_delete,
                )
                .await
                .expect("login helper should succeed for valid profile response");
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/profile HTTP/1.1"]);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_with_invokes_noop_delete_callback_on_profile_error() {
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-login-noop-delete-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");
        let (error_base_url, error_requests) = server_with_status(500, "{}").await;
        let delete_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let delete_called_for_login = delete_called.clone();
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            with_env_vars_async(
                &[
                    (
                        "HOME",
                        config_root
                            .to_str()
                            .expect("temp config root should be valid utf-8"),
                    ),
                    (
                        "XDG_CONFIG_HOME",
                        config_root
                            .to_str()
                            .expect("temp config root should be valid utf-8"),
                    ),
                    ("KRAMLI_URL", error_base_url.as_str()),
                    (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                ],
                || async {
                    assert!(run_login_with(
                        None,
                        || Ok("kramli_test".to_string()),
                        |_, _| Ok(()),
                        move |_| {
                            delete_called_for_login
                                .store(true, std::sync::atomic::Ordering::SeqCst);
                            Ok(())
                        },
                    )
                    .await
                    .is_err());
                },
            )
            .await;
        })
        .await;
        result.expect("noop delete callback login test should finish within 20s");
        assert!(
            delete_called.load(std::sync::atomic::Ordering::SeqCst),
            "failed login should invoke delete callback"
        );
        let error_requests = error_requests.await.expect("test server should finish");
        assert_eq!(error_requests, vec!["GET /api/profile HTTP/1.1"]);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_rolls_back_keychain_when_profile_fetch_fails() {
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-login-rollback-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");
        let (error_base_url, error_requests) = server_with_status(500, "{}").await;

        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                ("KRAMLI_URL", error_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, ""),
            ],
            || async {
                crate::config::reset_test_keychain_api_key();
                assert!(run_login_with(
                    None,
                    || Ok("kramli_rollback_test_key".to_string()),
                    |cfg, key| cfg.set_api_key(key),
                    |cfg| cfg.delete_api_key(),
                )
                .await
                .is_err());
                let cfg = Config::load();
                assert!(!cfg.has_api_key());
            },
        )
        .await;

        let error_requests = error_requests.await.expect("test server should finish");
        assert_eq!(error_requests, vec!["GET /api/profile HTTP/1.1"]);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_wrapper_is_reachable_under_cfg_test() {
        with_env_vars_async(
            &[("KRAMLI_URL", ""), (TEST_KRAMLI_API_KEY_ENV, "")],
            || async {
                assert!(run_login(None).await.is_err());
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_with_url_override_and_prompt_error_branches_are_covered() {
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-login-url-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");

        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_root
                        .join("config.json")
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
            ],
            || async {
                assert!(run_login_with(
                    Some("http://127.0.0.1:65535".to_string()),
                    || Err("prompt failed".to_string()),
                    |_, _| Ok(()),
                    |_| Ok(()),
                )
                .await
                .is_err());
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn update_fetch_and_notice_cover_http_parse_success_and_cache_paths() {
        let (http_error_url, http_error_requests) = server_with_status(503, "{}").await;
        with_env_vars_async(
            &[(
                KRAMLI_UPDATE_CHECK_URL_ENV,
                &format!("{http_error_url}/latest"),
            )],
            || async {
                assert!(fetch_latest_release().await.is_err());
            },
        )
        .await;
        let http_error_requests = http_error_requests
            .await
            .expect("test server should finish");
        assert_eq!(http_error_requests, vec!["GET /latest HTTP/1.1"]);

        let (invalid_json_url, invalid_json_requests) = server_with_status(200, "not-json").await;
        with_env_vars_async(
            &[(
                KRAMLI_UPDATE_CHECK_URL_ENV,
                &format!("{invalid_json_url}/latest"),
            )],
            || async {
                assert!(fetch_latest_release().await.is_err());
            },
        )
        .await;
        let invalid_json_requests = invalid_json_requests
            .await
            .expect("test server should finish");
        assert_eq!(invalid_json_requests, vec!["GET /latest HTTP/1.1"]);

        let release =
            json!({"tag_name": "9.9.9", "html_url": "https://example.invalid/v9.9.9"}).to_string();
        let (update_api, ok_requests) =
            api_with_responses(vec![release.clone(), release.clone(), release]).await;
        let ok_url = update_api.base_url_for_tests().to_string();
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-update-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");

        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_root
                        .join("config.json")
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                (KRAMLI_UPDATE_CHECK_URL_ENV, &format!("{ok_url}/latest")),
                ("KRAMLI_AUTO_UPDATE_CHECK", "1"),
                ("DO_NOT_TRACK", "0"),
                ("KRAMLI_NO_TELEMETRY", "0"),
            ],
            || async {
                let fetched = fetch_latest_release()
                    .await
                    .expect("fetch_latest_release should parse a valid response");
                assert_eq!(fetched.tag_name, "9.9.9");

                maybe_auto_update_notice().await;
                run_update_check(true)
                    .await
                    .expect("run_update_check should update cached release metadata");

                let cfg = Config::load();
                assert_eq!(cfg.update_check_latest().as_deref(), Some("9.9.9"));
                assert_eq!(
                    cfg.update_check_url().as_deref(),
                    Some("https://example.invalid/v9.9.9")
                );
            },
        )
        .await;

        ok_requests.abort();
    }

    #[kramli_test_macros::tokio_test]
    async fn fetch_latest_release_covers_transport_and_body_read_errors() {
        with_env_vars_async(
            &[(KRAMLI_UPDATE_CHECK_URL_ENV, "http://::invalid-url")],
            || async {
                assert!(fetch_latest_release().await.is_err());
            },
        )
        .await;

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let addr = listener.local_addr().expect("test server should have addr");
        let base_url = format!("http://{addr}");
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let (mut stream, _) =
                tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
                    .await
                    .expect("test server accept timed out")
                    .expect("request should connect");
            let mut buffer = [0_u8; 4096];
            let _ = stream.read(&mut buffer).await.expect("request should read");
            let header =
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 99\r\nconnection: close\r\n\r\n";
            stream
                .write_all(header.as_bytes())
                .await
                .expect("response header should write");
            stream
                .write_all(b"{")
                .await
                .expect("partial response body should write");
        });

        with_env_vars_async(
            &[(KRAMLI_UPDATE_CHECK_URL_ENV, &format!("{base_url}/latest"))],
            || async {
                assert!(fetch_latest_release().await.is_err());
            },
        )
        .await;
        handle.await.expect("test server should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn maybe_auto_update_notice_available_branch_is_covered() {
        let release = json!({"tag_name": "99.0.0", "html_url": null}).to_string();
        let (base_url, requests) = server_with_status(200, &release).await;

        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-update-notice-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");
        let config_path = config_root.join("config.json");

        with_env_vars_async(
            &[
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_path
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                (KRAMLI_UPDATE_CHECK_URL_ENV, &format!("{base_url}/latest")),
                ("KRAMLI_AUTO_UPDATE_CHECK", "1"),
                ("DO_NOT_TRACK", "0"),
                ("KRAMLI_NO_TELEMETRY", "0"),
            ],
            || async {
                let mut cfg = Config::load();
                cfg.set_update_check_state(0, None, None);
                cfg.save().expect("test config should save");
                maybe_auto_update_notice().await;
            },
        )
        .await;

        requests.abort();
    }

    #[kramli_test_macros::tokio_test]
    async fn list_show_auto_handoff_and_tag_enrichment_paths_are_covered() {
        let responses = vec![
            json!({"id": 7, "name": "Groceries"}).to_string(),
            json!({"ok": true}).to_string(),
            json!([{"id": 9, "list_id": 7, "text": "Milk", "is_done": false, "tags": ["fresh"]}])
                .to_string(),
        ];
        let (api, requests) = api_with_responses(responses).await;

        with_env_vars_async(&[(TEST_KRAMLI_AUTO_HANDOFF_ENV, "1")], || async {
            run_lists_show(&api, 7, false)
                .await
                .expect("list show should render human output and auto-handoff");

            let mut done_response = json!({"list_id": 7});
            enrich_done_response_tags(&api, 9, &mut done_response).await;
            assert_eq!(done_response["tags"], json!(["fresh"]));
        })
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "GET /api/lists/7 HTTP/1.1");
        assert_eq!(requests[1], "POST /api/activity/viewing HTTP/1.1");
        assert_eq!(requests[2], "GET /api/lists/7/items HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_batch_parse_error_branches_are_covered() {
        let bad = temp_batch_file("batch-parse-error", "items add \"unterminated\n");
        assert!(run_batch(&bad, false, false).await.is_err());
        assert!(run_batch_json(&bad, false).await.is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn human_item_list_resolves_displayed_links_with_get_only_requests() {
        let responses = vec![
            json!({"id": 7, "name": "Tasks", "list_type": "tasks"}).to_string(),
            json!([
                {
                    "id": 1,
                    "list_id": 7,
                    "text": "Open https://kramli.de/lists/42",
                    "is_done": false
                },
                {
                    "id": 2,
                    "list_id": 7,
                    "text": "Invite https://kram.li/i/InviteToken_1",
                    "is_done": false
                }
            ])
            .to_string(),
            json!({"resolved": true, "list_name": "Linked"}).to_string(),
            json!({
                "list_id": 42,
                "list_name": "Shared",
                "already_member": false,
                "invite_url": "https://kram.li/i/InviteToken_1"
            })
            .to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (TEST_KRAMLI_AUTO_HANDOFF_ENV, "0"),
            ],
            || async {
                run_items(
                    ItemCmd::List {
                        list_id: 7,
                        open: false,
                        completed: false,
                        state: None,
                        contains: None,
                        newest: false,
                        oldest: false,
                        offset: None,
                        limit: None,
                        filters: ItemFilterArgs::default(),
                    },
                    false,
                )
                .await
                .unwrap();
            },
        )
        .await;
        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 4);
        assert!(requests.iter().all(|request| request.starts_with("GET ")));
        assert!(requests
            .iter()
            .any(|request| request.starts_with("GET /api/internal-links/preview?")));
        assert!(requests.contains(&"GET /api/invite-links/InviteToken_1 HTTP/1.1".to_string()));
    }

    #[kramli_test_macros::tokio_test]
    async fn json_item_list_does_not_resolve_or_change_payload_requests() {
        let responses = vec![json!([{
            "id": 1,
            "list_id": 7,
            "text": "https://kramli.de/lists/42",
            "is_done": false
        }])
        .to_string()];
        let (base_url, requests) = server_with_base_url(responses).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (TEST_KRAMLI_AUTO_HANDOFF_ENV, "0"),
            ],
            || async {
                run_items(
                    ItemCmd::List {
                        list_id: 7,
                        open: false,
                        completed: false,
                        state: None,
                        contains: None,
                        newest: false,
                        oldest: false,
                        offset: None,
                        limit: None,
                        filters: ItemFilterArgs::default(),
                    },
                    true,
                )
                .await
                .unwrap();
            },
        )
        .await;
        assert_eq!(
            requests.await.unwrap(),
            vec!["GET /api/lists/7/items HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn human_preview_surfaces_resolve_only_rendered_user_text() {
        let linked = "https://kramli.de/lists/42";
        let list_payload = |id: i64, name: &str| {
            json!({
                "id": id,
                "name": name,
                "list_type": "note",
                "note_content": format!("Note {linked}")
            })
            .to_string()
        };
        let preview = || json!({"resolved": true, "list_name": "Linked"}).to_string();
        let responses = vec![
            list_payload(7, "Shown"),
            preview(),
            list_payload(8, "Created"),
            list_payload(7, "Updated"),
            json!({
                "id": 5,
                "list_id": 7,
                "text": format!("Item {linked}"),
                "notes": format!("Notes {linked}"),
                "tldr": format!("TLDR {linked}"),
                "attachments": [{
                    "id": 9,
                    "context": format!("Context {linked}"),
                    "alt_text": format!("Alt {linked}")
                }]
            })
            .to_string(),
            json!([{"id": 1, "text": format!("Comment {linked}")}]).to_string(),
            preview(),
            json!({"items": [{"id": 5, "text": format!("Search {linked}")}]}).to_string(),
            preview(),
            json!([{"id": 3, "detail": {"text": format!("Activity {linked}")}}]).to_string(),
            preview(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (TEST_KRAMLI_AUTO_HANDOFF_ENV, "0"),
            ],
            || async {
                run_lists(ListCmd::Show { id: 7 }, false).await.unwrap();
                let api = get_api().unwrap();
                run_lists_create(
                    &api,
                    false,
                    CreateListArgs {
                        name: "Created".to_string(),
                        icon: None,
                        color: None,
                        folder: None,
                        list_type: Some("note".to_string()),
                        note_content: Some(format!("Note {linked}")),
                        states: None,
                    },
                )
                .await
                .unwrap();
                run_lists_update(
                    &api,
                    false,
                    UpdateListArgs {
                        id: 7,
                        name: Some("Updated".to_string()),
                        icon: None,
                        color: None,
                        note_content: None,
                        states: None,
                        upvotes: None,
                    },
                )
                .await
                .unwrap();
                run_items_show(&api, false, 5).await.unwrap();
                run_search("link", false).await.unwrap();
                run_activity(
                    ActivityArgs {
                        list_id: 7,
                        limit: 20,
                        before: None,
                        all: false,
                    },
                    false,
                )
                .await
                .unwrap();
            },
        )
        .await;
        let requests = requests.await.unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.starts_with("GET /api/internal-links/preview?"))
                .count(),
            4
        );
        assert!(requests
            .iter()
            .all(|request| !request.starts_with("POST /api/invite-links/")));
    }

    fn temp_attachment_png(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "kramli-cli-{name}-{}-{}.png",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::write(&path, [137, 80, 78, 71]).expect("attachment png should write");
        path
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_item_mutation_contracts_cover_remaining_branches() {
        let add = dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::Add {
                list_id: 7,
                text: "Bread".to_string(),
                due: Some("2026-12-31".to_string()),
                due_time: Some("09:00".to_string()),
                planned: Some("2026-12-30".to_string()),
                planned_time: Some("08:00".to_string()),
                reminder: Some(true),
                reminder_time: Some("08:30".to_string()),
                reminder_days_before: Some(1),
                reminder_offsets: Some(vec![30, 60]),
                travel_time_minutes: Some(20),
                priority: Some("high".to_string()),
                tags: Some("bakery,fresh".to_string()),
                notes: Some("whole grain".to_string()),
                parent: Some(3),
                assign: Some("1,2".to_string()),
                color: Some("#aabbcc".to_string()),
                progress: Some("planned".to_string()),
                habit: None,
                health_metric: None,
                health_threshold: None,
                health_workout_type: None,
            }),
        })
        .await
        .expect("item add dry-run should build")
        .expect("item add should be dry-runnable");
        assert_eq!(add[0].method, "POST");
        assert_eq!(add[0].path, "/api/lists/7/items");
        assert!(add[0]
            .body
            .as_ref()
            .is_some_and(|body| body.get("text").is_some()));

        let done = dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::Done { id: 11 }),
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(done[0].path, "/api/items/11/done");

        let vote = dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::Vote { id: 11 }),
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(vote[0].path, "/api/items/11/upvote");

        let delete = dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::Delete { id: 11 }),
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(delete[0].method, "DELETE");
        assert_eq!(delete[0].path, "/api/items/11");

        let comment = dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::Comment {
                id: 11,
                text: "Needs salt".to_string(),
            }),
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(comment[0].path, "/api/items/11/comments");
        assert_eq!(
            comment[0].body.as_ref().and_then(|body| body.get("text")),
            Some(&Value::String("Needs salt".to_string()))
        );

        let check_all = dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::CheckAll { list_id: 7 }),
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(check_all[0].path, "/api/lists/7/check-all");

        let clear_done = dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::ClearDone { list_id: 7 }),
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(clear_done[0].path, "/api/lists/7/clear-done");

        assert!(dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::List {
                list_id: 7,
                open: false,
                completed: false,
                state: None,
                contains: None,
                newest: false,
                oldest: false,
                offset: None,
                limit: None,
                filters: ItemFilterArgs::default(),
            }),
        })
        .await
        .unwrap()
        .is_none());
        assert!(dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::Show { id: 5 }),
        })
        .await
        .unwrap()
        .is_none());
        assert!(dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::DoneList { list_id: 7 }),
        })
        .await
        .unwrap()
        .is_none());
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_json_preview_prints_structured_request_payload() {
        with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_command_with_context(
                    Commands::Items {
                        action: Box::new(ItemCmd::Add {
                            list_id: 7,
                            text: "Preview".to_string(),
                            due: None,
                            due_time: None,
                            planned: None,
                            planned_time: None,
                            reminder: None,
                            reminder_time: None,
                            reminder_days_before: None,
                            reminder_offsets: None,
                            travel_time_minutes: None,
                            priority: None,
                            tags: None,
                            notes: Some("dry-run body".to_string()),
                            parent: None,
                            assign: None,
                            color: None,
                            progress: None,
                            habit: None,
                            health_metric: None,
                            health_threshold: None,
                            health_workout_type: None,
                        }),
                    },
                    CommandContext {
                        as_json: true,
                        dry_run: true,
                    },
                )
                .await
                .expect("json dry-run preview should succeed");
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_human_preview_prints_request_body_summary() {
        with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_command_with_context(
                    Commands::Items {
                        action: Box::new(ItemCmd::Comment {
                            id: 4,
                            text: "human preview".to_string(),
                        }),
                    },
                    CommandContext {
                        as_json: false,
                        dry_run: true,
                    },
                )
                .await
                .expect("human dry-run preview with body should succeed");
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_without_preview_rejects_unsupported_mutation_without_network() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base_url = format!("http://{}", listener.local_addr().expect("addr"));
        let expected = Err(tr("cli-dry-run-unsupported-command"));
        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                assert!(!command_is_mutating(&Commands::Status));
                assert!(!command_is_mutating(&Commands::Lists {
                    action: ListCmd::Show { id: 7 },
                }));
                assert!(!command_is_mutating(&Commands::Items {
                    action: Box::new(ItemCmd::Show { id: 7 }),
                }));
                assert!(command_is_mutating(&Commands::Items {
                    action: Box::new(ItemCmd::CommentDelete {
                        id: 7,
                        comment_id: 8,
                    }),
                }));
                run_command_with_context(
                    Commands::UpdateCheck,
                    CommandContext {
                        as_json: true,
                        dry_run: true,
                    },
                )
                .await
            },
        )
        .await;
        assert_eq!(result, expected);
        let accepted = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await;
        assert!(accepted.is_err(), "no HTTP request may be sent");
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_local_commands_do_not_fetch_profile_or_persist_configuration() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base_url = format!("http://{}", listener.local_addr().expect("addr"));
        let root = std::env::temp_dir().join(format!(
            "kramli-cli-dry-run-local-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&root).expect("config root should exist");
        let config_path = root.join("config.json");
        std::fs::write(&config_path, "{}").expect("initial config");
        let before = std::fs::read(&config_path).expect("initial config bytes");
        with_env_vars_async(
            &[
                ("HOME", root.to_str().expect("UTF-8 root")),
                ("XDG_CONFIG_HOME", root.to_str().expect("UTF-8 root")),
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_path.to_str().expect("UTF-8 path"),
                ),
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                for command in [
                    Commands::Login {
                        url: Some("https://example.test".to_string()),
                    },
                    Commands::Logout,
                    Commands::Privacy {
                        action: PrivacyCmd::Reset,
                    },
                ] {
                    run_inner(Cli {
                        json: true,
                        interactive: false,
                        dry_run: true,
                        command: Some(command),
                    })
                    .await
                    .expect("local dry-run should preview without dispatch");
                }
            },
        )
        .await;
        let accepted = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await;
        assert!(accepted.is_err(), "no profile request may be sent");
        assert_eq!(
            std::fs::read(&config_path).expect("config after dry-run"),
            before,
            "dry-run must not persist config changes"
        );
        assert!(!Config::credentials_file_path().exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_without_preview_still_dispatches_other_read_only_commands() {
        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (base_url, requests) = server_with_base_url(vec![profile, json!([]).to_string()]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (TEST_KRAMLI_AUTO_HANDOFF_ENV, "false"),
            ],
            || async {
                for command in [
                    Commands::Status,
                    Commands::Items {
                        action: Box::new(ItemCmd::List {
                            list_id: 7,
                            open: false,
                            completed: false,
                            state: None,
                            contains: None,
                            newest: false,
                            oldest: false,
                            offset: None,
                            limit: None,
                            filters: ItemFilterArgs::default(),
                        }),
                    },
                ] {
                    run_command_with_context(
                        command,
                        CommandContext {
                            as_json: true,
                            dry_run: true,
                        },
                    )
                    .await
                    .expect("unpreviewed read-only dry-run should still dispatch");
                }
            },
        )
        .await;
        let requests = requests.await.expect("server should finish");
        assert_eq!(requests[0], "GET /api/profile HTTP/1.1");
        assert_eq!(requests[1], "GET /api/lists/7/items HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn read_only_dry_run_previews_cover_five_families_without_connections() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let base_url = format!("http://{}", listener.local_addr().expect("addr"));
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                let commands = [
                    Commands::Search {
                        // Numeric search would fetch an item after the initial
                        // search during execution; its preview must stop at GET.
                        query: "#42".to_string(),
                    },
                    Commands::Activity {
                        list_id: 7,
                        limit: 25,
                        before: Some(41),
                        // Even --all previews only the initial request.
                        all: true,
                    },
                    Commands::Calendar {
                        action: crate::calendar::CalendarCmd::Range {
                            from: Some("next Monday + tea".to_string()),
                            to: Some("2026-12-31".to_string()),
                            start: None,
                            end: None,
                            list_ids: Some(vec![4, 8]),
                            include_done: Some(true),
                            include_feeds: Some(false),
                        },
                    },
                    Commands::Calendar {
                        action: crate::calendar::CalendarCmd::Sources,
                    },
                    Commands::Calendar {
                        action: crate::calendar::CalendarCmd::Feeds {
                            action: crate::calendar::CalendarFeedCmd::List,
                        },
                    },
                ];
                for command in commands {
                    run_inner(Cli {
                        json: true,
                        interactive: false,
                        dry_run: true,
                        command: Some(command),
                    })
                    .await
                    .expect("read-only dry-run should print its preview");
                }
            },
        )
        .await;
        let accepted = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await;
        assert!(
            accepted.is_err(),
            "no read-only preview may open a connection"
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn read_only_dry_run_paths_encode_queries_and_validate_required_input() {
        assert_eq!(
            dry_run_query_path("/api/search", &[("q", "milk & bread/100%? #5 + café")]),
            "/api/search?q=milk+%26+bread%2F100%25%3F+%235+%2B+caf%C3%A9"
        );
        let search = dry_run_requests_for_command(&Commands::Search {
            query: "#42".to_string(),
        })
        .await
        .expect("search preview should build")
        .expect("search should have a preview");
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].method, "GET");
        assert_eq!(search[0].path, "/api/search?q=%2342");
        assert!(search[0].body.is_none());
        assert!(dry_run_requests_for_command(&Commands::Search {
            query: " \t ".to_string(),
        })
        .await
        .is_err());

        let activity = dry_run_requests_for_command(&Commands::Activity {
            list_id: 7,
            limit: 25,
            before: Some(41),
            all: true,
        })
        .await
        .expect("activity preview should build")
        .expect("activity should have a preview");
        assert_eq!(activity.len(), 1);
        assert_eq!(
            activity[0].path,
            "/api/lists/7/activity?limit=25&envelope=1&before=41"
        );

        let range = dry_run_requests_for_command(&Commands::Calendar {
            action: crate::calendar::CalendarCmd::Range {
                from: Some("next Monday + tea".to_string()),
                to: Some("2026-12-31".to_string()),
                start: None,
                end: None,
                list_ids: Some(vec![4, 8]),
                include_done: Some(true),
                include_feeds: Some(false),
            },
        })
        .await
        .expect("range preview should build")
        .expect("range should have a preview");
        assert_eq!(range.len(), 1);
        assert_eq!(range[0].method, "GET");
        assert_eq!(
            range[0].path,
            "/api/calendar/range?from=next+Monday+%2B+tea&to=2026-12-31&list_ids=4%2C8&include_done=true&include_feeds=false&include_overdue=0"
        );
        assert!(!range[0].path.contains("schedule/preview"));
    }

    #[kramli_test_macros::test]
    fn dry_run_mutation_classifier_separates_reads_from_writes() {
        let read_commands = vec![
            Commands::Folders {
                action: FolderCmd::List,
            },
            Commands::Members {
                action: MemberCmd::List { list_id: 7 },
            },
            Commands::Keys {
                action: KeyCmd::List,
            },
            Commands::Invite {
                action: InviteCmd::Inspect {
                    link: "https://kram.li/i/token".to_string(),
                },
            },
            Commands::Security {
                action: SecurityCmd::Status,
            },
            Commands::Calendar {
                action: crate::calendar::CalendarCmd::Range {
                    from: Some("2026-12-28".to_string()),
                    to: Some("2026-12-29".to_string()),
                    start: None,
                    end: None,
                    list_ids: None,
                    include_done: None,
                    include_feeds: None,
                },
            },
            Commands::Calendar {
                action: crate::calendar::CalendarCmd::Sources,
            },
            Commands::Calendar {
                action: crate::calendar::CalendarCmd::Feeds {
                    action: crate::calendar::CalendarFeedCmd::List,
                },
            },
        ];
        for command in read_commands {
            assert!(
                !command_is_mutating(&command),
                "{} must remain executable during dry-run",
                command_trace_name(&command)
            );
        }

        let mutating_commands = vec![
            Commands::Folders {
                action: FolderCmd::Delete { id: 3 },
            },
            Commands::Members {
                action: MemberCmd::Leave { list_id: 7 },
            },
            Commands::Keys {
                action: KeyCmd::Revoke { key_id: 4 },
            },
            Commands::Invite {
                action: InviteCmd::Accept {
                    link: "https://kram.li/i/token".to_string(),
                    confirm: true,
                },
            },
            Commands::Security {
                action: SecurityCmd::Ack { token: None },
            },
            Commands::Calendar {
                action: crate::calendar::CalendarCmd::Schedule {
                    item_id: 9,
                    due: Some("2026-12-28".to_string()),
                    due_date: None,
                    planned: None,
                    planned_date: None,
                    due_time: None,
                    planned_time: None,
                    revision: None,
                },
            },
        ];
        for command in mutating_commands {
            assert!(
                command_is_mutating(&command),
                "{} must not silently execute during dry-run",
                command_trace_name(&command)
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn comment_delete_dispatch_uses_the_exact_nested_endpoint() {
        let (base_url, requests) =
            server_with_base_url(vec![json!({"ok": true}).to_string()]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_command(
                    Commands::Items {
                        action: Box::new(ItemCmd::CommentDelete {
                            id: 11,
                            comment_id: 4,
                        }),
                    },
                    true,
                )
                .await
                .expect("comment-delete should pass through command dispatch");
            },
        )
        .await;
        assert_eq!(
            requests.await.expect("server should finish"),
            vec!["DELETE /api/items/11/comments/4 HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn calendar_sources_dispatch_uses_the_configured_api() {
        let (base_url, requests) =
            server_with_base_url(vec![json!({"sources": []}).to_string()]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_command(
                    Commands::Calendar {
                        action: crate::calendar::CalendarCmd::Sources,
                    },
                    true,
                )
                .await
                .expect("calendar should be handled by resource dispatch");
            },
        )
        .await;
        assert_eq!(
            requests.await.expect("server should finish"),
            vec!["GET /api/calendar/sources HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn fetch_item_by_id_accepts_legacy_single_item_arrays() {
        let (api, requests) = api_with_responses(vec![json!([{
            "id": 5,
            "list_id": 7,
            "text": "Legacy item",
            "is_done": false
        }])
        .to_string()])
        .await;
        let item = fetch_item_by_id(&api, 5)
            .await
            .expect("a one-element legacy array should decode as an item");
        assert_eq!(item.id, 5);
        assert_eq!(item.list_id, Some(7));
        assert_eq!(item.text, "Legacy item");
        assert_eq!(
            requests.await.expect("server should finish"),
            vec!["GET /api/items/5 HTTP/1.1"]
        );

        let (api, requests) = api_with_responses(vec![json!([]).to_string()]).await;
        assert!(fetch_item_by_id(&api, 5).await.is_err());
        assert_eq!(
            requests.await.expect("server should finish"),
            vec!["GET /api/items/5 HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn fetch_item_by_id_reports_invalid_object_and_array_payloads() {
        for payload in [
            json!({"id": "not-a-number", "text": 5}),
            json!([{"id": 5, "text": "first"}, {"id": 6, "text": "second"}]),
        ] {
            let (api, requests) = api_with_responses(vec![payload.to_string()]).await;
            let error = fetch_item_by_id(&api, 5)
                .await
                .expect_err("only an item object or a one-item array is valid");
            assert!(error.contains("item"), "{error}");
            assert_eq!(
                requests.await.expect("server should finish"),
                vec!["GET /api/items/5 HTTP/1.1"]
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn numeric_search_scans_lists_when_direct_item_lookup_fails() {
        let (base_url, requests) = server_with_base_url(vec![
            json!({"lists": [], "items": []}).to_string(),
            json!({"error": "malformed item", "id": "not-a-number"}).to_string(),
            json!([{"id": 7, "name": "Groceries"}]).to_string(),
            json!([{"id": 5, "list_id": 7, "text": "Found", "is_done": false}]).to_string(),
        ])
        .await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_search("#5", true)
                    .await
                    .expect("list scan should recover from a malformed direct response");
            },
        )
        .await;
        assert_eq!(
            requests.await.expect("server should finish"),
            vec![
                "GET /api/search?q=%235 HTTP/1.1",
                "GET /api/items/5 HTTP/1.1",
                "GET /api/lists HTTP/1.1",
                "GET /api/lists/7/items HTTP/1.1",
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn comment_delete_parses_previews_and_deletes_exact_endpoint() {
        let parsed = Cli::try_parse_from(["kramli", "items", "comment-delete", "11", "4"])
            .expect("comment-delete should parse");
        assert!(matches!(
            parsed.command,
            Some(Commands::Items { action })
                if matches!(*action, ItemCmd::CommentDelete { id: 11, comment_id: 4 })
        ));

        let preview = dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::CommentDelete {
                id: 11,
                comment_id: 4,
            }),
        })
        .await
        .expect("preview should build")
        .expect("comment deletion should have a preview");
        assert_eq!(preview[0].method, "DELETE");
        assert_eq!(preview[0].path, "/api/items/11/comments/4");

        let (api, requests) = api_with_responses(vec![
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
        ])
        .await;
        run_items_comment_delete(&api, true, 11, 4)
            .await
            .expect("JSON comment deletion should succeed");
        run_items_comment_delete(&api, false, 11, 4)
            .await
            .expect("human comment deletion should succeed");
        let requests = requests.await.expect("server should finish");
        assert_eq!(
            requests,
            vec![
                "DELETE /api/items/11/comments/4 HTTP/1.1",
                "DELETE /api/items/11/comments/4 HTTP/1.1",
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn item_list_zero_limit_is_empty_and_sort_conflicts_are_rejected() {
        let (api, requests) = api_with_responses(vec![
            json!([{"id": 1, "list_id": 7, "text": "Milk", "is_done": false}]).to_string(),
        ])
        .await;
        run_items_list(
            &api,
            true,
            ItemListArgs {
                list_id: 7,
                open: false,
                completed: false,
                state: None,
                contains: None,
                newest: false,
                oldest: false,
                offset: None,
                limit: Some(0),
                filters: ItemFilterArgs::default(),
            },
        )
        .await
        .expect("zero limit should produce an empty result");
        assert_eq!(
            requests.await.expect("server should finish"),
            vec!["GET /api/lists/7/items HTTP/1.1"]
        );
        assert!(
            Cli::try_parse_from(["kramli", "items", "list", "7", "--newest", "--oldest"]).is_err()
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn direct_item_lookup_precedes_numeric_search_list_scan() {
        let responses = vec![
            json!({"lists": [], "items": []}).to_string(),
            json!({"id": 5, "list_id": 7, "text": "Direct", "is_done": false}).to_string(),
            json!({"id": 7, "name": "Groceries"}).to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_search("#5", true)
                    .await
                    .expect("direct item search should succeed");
            },
        )
        .await;
        assert_eq!(
            requests.await.expect("server should finish"),
            vec![
                "GET /api/search?q=%235 HTTP/1.1",
                "GET /api/items/5 HTTP/1.1",
                "GET /api/lists/7 HTTP/1.1",
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_item_attach_previews_validated_files_without_uploading() {
        let png = temp_attachment_png("dry-run-attach");
        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                let requests = dry_run_requests_for_command(&Commands::Items {
                    action: Box::new(ItemCmd::Attach {
                        id: 9,
                        files: vec![png.clone()],
                        sensitive: true,
                    }),
                })
                .await
                .expect("valid attachment should preview")
                .expect("attach should have a dry-run preview");
                assert_eq!(requests.len(), 1);
                assert_eq!(requests[0].method, "POST");
                assert_eq!(requests[0].path, "/api/items/9/attachments");
                let body = requests[0].body.as_ref().expect("preview body");
                assert_eq!(body["sensitive"], json!(true));
                assert_eq!(body["mime_type"], json!("image/png"));

                run_command_with_context(
                    Commands::Items {
                        action: Box::new(ItemCmd::Attach {
                            id: 9,
                            files: vec![png.clone()],
                            sensitive: true,
                        }),
                    },
                    CommandContext {
                        as_json: true,
                        dry_run: true,
                    },
                )
                .await
            },
        )
        .await;
        assert!(result.is_ok(), "attach dry-run must not touch the network");

        let missing = dry_run_requests_for_command(&Commands::Items {
            action: Box::new(ItemCmd::Attach {
                id: 9,
                files: vec![PathBuf::from("/definitely/missing.png")],
                sensitive: false,
            }),
        })
        .await;
        assert!(missing.is_err(), "dry-run must validate attachment paths");
    }

    #[kramli_test_macros::test]
    fn action_result_json_merges_fields_with_ok_and_action() {
        let out = action_result_json("member_removed", &json!({"list_id": 4, "user_id": 9}));
        assert_eq!(
            out,
            json!({"ok": true, "action": "member_removed", "list_id": 4, "user_id": 9})
        );
        assert_eq!(
            action_result_json("undo", &Value::Null),
            json!({"ok": true, "action": "undo"})
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn json_output_scope_is_active_only_inside_json_commands() {
        assert!(!json_output_active());
        let seen = JSON_OUTPUT_ACTIVE
            .scope(true, async { json_output_active() })
            .await;
        assert!(seen);
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_login_previews_without_prompting_or_storing_credentials() {
        let requests = dry_run_requests_for_command(&Commands::Login {
            url: Some("https://example.test".to_string()),
        })
        .await
        .expect("login should preview")
        .expect("login should have a dry-run preview");
        assert_eq!(requests[0].method, "LOCAL");
        assert_eq!(requests[0].path, "config://login");
        assert_eq!(
            requests[0].body.as_ref().expect("body")["server"],
            json!("https://example.test")
        );
        assert_eq!(requests[1].path, "/api/profile");
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_rejects_interactive_and_mcp_modes() {
        let mcp = run_command_with_context(
            Commands::Mcp,
            CommandContext {
                as_json: false,
                dry_run: true,
            },
        )
        .await;
        assert_eq!(mcp, Err(tr("cli-dry-run-unsupported-mcp")));

        let interactive = run(Cli {
            command: None,
            interactive: true,
            json: false,
            dry_run: true,
        })
        .await;
        assert_eq!(interactive, Err(tr("cli-dry-run-unsupported-interactive")));
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_suppresses_auto_handoff_but_normal_runs_send_it() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base_url = format!("http://{}", listener.local_addr().expect("addr"));
        let api = ApiClient::for_tests(&base_url);

        with_env_vars_async(&[(TEST_KRAMLI_AUTO_HANDOFF_ENV, "true")], || async {
            DRY_RUN_ACTIVE
                .scope(true, maybe_auto_handoff(&api, 7, Some("Groceries"), false))
                .await;
            let idle = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
            assert!(idle.is_err(), "dry-run must not post a handoff event");

            let accepted = tokio::select! {
                _ = maybe_auto_handoff(&api, 7, Some("Groceries"), false) => false,
                result = tokio::time::timeout(Duration::from_secs(5), listener.accept()) => {
                    result.is_ok()
                }
            };
            assert!(accepted, "normal runs still send the handoff event");
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_batch_applies_to_every_line_and_nested_scope() {
        let file = temp_batch_file("dry-run-batch", "items add 2 FromBatch\nitems done 20\n");
        let result = with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_command_with_context(
                    Commands::Batch {
                        file,
                        keep_going: false,
                    },
                    CommandContext {
                        as_json: false,
                        dry_run: true,
                    },
                )
                .await
            },
        )
        .await;
        assert!(
            result.is_ok(),
            "batch under --dry-run must not execute lines"
        );
        assert!(!dry_run_active(), "scope must not leak past the command");
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_member_and_folder_partial_update_contracts_are_stable() {
        let role = dry_run_requests_for_command(&Commands::Members {
            action: MemberCmd::Role {
                list_id: 7,
                user_id: 2,
                role: "viewer".to_string(),
            },
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(role[0].path, "/api/lists/7/members/2");

        let unshare = dry_run_requests_for_command(&Commands::Members {
            action: MemberCmd::Unshare { list_id: 7 },
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(unshare[0].path, "/api/lists/7/share");

        let leave = dry_run_requests_for_command(&Commands::Members {
            action: MemberCmd::Leave { list_id: 7 },
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(leave[0].path, "/api/lists/7/leave");

        let folder_update = dry_run_requests_for_command(&Commands::Folders {
            action: FolderCmd::Update {
                id: 5,
                name: None,
                icon: Some("archive".to_string()),
                color: Some("#112233".to_string()),
                parent: Some(2),
            },
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(folder_update[0].path, "/api/folders/5");
        let body = folder_update[0].body.as_ref().expect("body should exist");
        assert_eq!(
            body.get("icon"),
            Some(&Value::String("archive".to_string()))
        );
        assert_eq!(
            body.get("color"),
            Some(&Value::String("#112233".to_string()))
        );
        assert_eq!(body.get("parent_folder_id"), Some(&Value::from(2)));

        let accept_docs = dry_run_requests_for_command(&Commands::AcceptTerms {
            docs: Some(vec!["agb".to_string(), "privacy".to_string()]),
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(accept_docs[0].path, "/api/accept-terms");
        assert!(accept_docs[0]
            .body
            .as_ref()
            .and_then(|body| body.get("docs"))
            .is_some_and(Value::is_array));
    }

    #[kramli_test_macros::tokio_test]
    async fn api_with_responses_waits_for_mock_registration_before_accepting() {
        let (api, requests) = api_with_responses(vec![json!({"ok": true}).to_string()]).await;
        api.get::<Value>("/ping")
            .await
            .expect("mock server should respond");
        let captured = requests.await.expect("test server should finish");
        assert_eq!(captured, vec!["GET /api/ping HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn with_env_vars_async_unlocked_removes_vars_that_were_unset() {
        let probe = format!(
            "{TEST_ENV_FLAG_ENV}_{}_{}",
            std::process::id(),
            unix_timestamp_secs()
        );
        std::env::remove_var(&probe);
        with_env_vars_async_unlocked(&[(probe.as_str(), "temporary")], || async {
            assert_eq!(std::env::var(&probe).ok(), Some("temporary".to_string()));
        })
        .await;
        assert!(std::env::var(&probe).is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn run_batch_keep_going_executes_remaining_lines_after_failure() {
        let file = temp_batch_file("batch-keep-going", "not-a-command\nconfig\n");
        assert!(run_batch(&file, true, false).await.is_err());

        let empty_argv = temp_batch_file("batch-empty-argv", "kramli\nconfig\n");
        run_batch(&empty_argv, false, false)
            .await
            .expect("empty argv line should be skipped and config should succeed");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_batch_json_keep_going_continues_after_child_and_parse_errors() {
        let batch_file = temp_batch_file("json-batch-keep-going", "batch -\nstatus\n");
        let ok_script = temp_batch_executable(
            "json-batch-keep-script",
            "#!/bin/sh\nif [ \"$1\" = \"status\" ]; then printf '{\"logged_in\":true}\\n'; exit 0; fi\nprintf 'not-json\\n'; exit 1\n",
        );

        with_env_vars_async(
            &[(KRAMLI_BATCH_EXECUTABLE_ENV, ok_script.as_str())],
            || async {
                assert!(run_batch_json(&batch_file, false).await.is_err());
                assert!(
                    run_batch_json(&batch_file, true).await.is_err(),
                    "keep-going should still report failure after continuing"
                );
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_command_dispatch_paths_are_covered_under_cfg_test() {
        with_env_vars_async(
            &[("KRAMLI_URL", ""), (TEST_KRAMLI_API_KEY_ENV, "")],
            || async {
                run_login_command(None)
                    .await
                    .expect("test login command stub should succeed");
                run_logout_command().expect("test logout command stub should succeed");
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_items_attach_dispatches_multipart_upload() {
        let png = temp_attachment_png("attach-dispatch");
        let upload_response = json!({"attachment": {"id": 3, "filename": "photo.png"}}).to_string();
        let (base_url, requests) = server_with_base_url(vec![upload_response]).await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_items(
                    ItemCmd::Attach {
                        id: 9,
                        files: vec![png],
                        sensitive: false,
                    },
                    true,
                )
                .await
                .expect("items attach should dispatch");
            },
        )
        .await;

        let request = requests.await.expect("test server should finish");
        assert_eq!(request.len(), 1);
        assert!(request[0].starts_with("POST /api/items/9/attachments"));
    }

    #[kramli_test_macros::tokio_test]
    async fn invite_undo_redo_and_dispatch_cover_remaining_branches() {
        let invite_preview = json!({
            "list_id": 7,
            "list_name": "Shared",
            "already_member": false,
            "invite_url": "https://kram.li/i/InviteToken_1"
        })
        .to_string();
        let member_preview = json!({
            "list_id": 8,
            "list_name": "Member",
            "already_member": true,
            "invite_url": "https://kram.li/i/MemberToken_1"
        })
        .to_string();
        let accept_result = json!({"ok": true, "list_id": 7}).to_string();
        let (base_url, requests) = server_with_base_url(vec![
            invite_preview.clone(),
            member_preview,
            invite_preview.clone(),
            accept_result,
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
        ])
        .await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_invite(
                    InviteCmd::Inspect {
                        link: "https://kram.li/i/InviteToken_1".to_string(),
                    },
                    false,
                )
                .await
                .expect("invite inspect human output should succeed");
                run_invite(
                    InviteCmd::Inspect {
                        link: "https://kram.li/i/MemberToken_1".to_string(),
                    },
                    true,
                )
                .await
                .expect("already-member invite inspect json should succeed");
                assert!(run_invite(
                    InviteCmd::Accept {
                        link: "https://kram.li/i/InviteToken_1".to_string(),
                        confirm: false,
                    },
                    false,
                )
                .await
                .is_err());
                run_invite(
                    InviteCmd::Accept {
                        link: "https://kram.li/i/InviteToken_1".to_string(),
                        confirm: true,
                    },
                    true,
                )
                .await
                .expect("confirmed invite accept should succeed");
                run_command(Commands::Undo { list_id: 9 }, false)
                    .await
                    .expect("undo dispatch should succeed");
                run_command(Commands::Redo { list_id: 9 }, false)
                    .await
                    .expect("redo dispatch should succeed");
            },
        )
        .await;

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests.len(), 7);
        assert!(requests
            .iter()
            .any(|request| { request == "POST /api/invite-links/InviteToken_1/accept HTTP/1.1" }));
        assert_eq!(requests[5], "POST /api/lists/9/undo HTTP/1.1");
        assert_eq!(requests[6], "POST /api/lists/9/redo HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_member_invite_and_list_move_contracts_are_stable() {
        let invite = dry_run_requests_for_command(&Commands::Members {
            action: MemberCmd::Invite {
                list_id: 7,
                email: "ada@example.test".to_string(),
                role: "viewer".to_string(),
            },
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(invite[0].path, "/api/lists/7/invite");

        let invite_link = dry_run_requests_for_command(&Commands::Members {
            action: MemberCmd::InviteLink { list_id: 7 },
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(invite_link[0].path, "/api/lists/7/invite-link");

        let list_move = dry_run_requests_for_command(&Commands::Lists {
            action: ListCmd::Move {
                id: 9,
                folder_id: Some(3),
            },
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(list_move[0].path, "/api/lists/9");
        assert_eq!(
            list_move[0]
                .body
                .as_ref()
                .and_then(|body| body.get("folder_id")),
            Some(&Value::from(3))
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn item_vote_removed_attach_human_and_empty_done_list_outputs_are_covered() {
        let png = temp_attachment_png("vote-attach-empty");
        let responses = vec![
            json!({"upvoted_by_me": false, "upvote_count": 0}).to_string(),
            json!({"attachment": {"id": 1, "filename": "photo.png"}}).to_string(),
            list_response(7, "Groceries"),
            json!([]).to_string(),
        ];
        let (api, requests) = api_with_responses(responses).await;

        run_items_vote(&api, false, 9)
            .await
            .expect("vote removed human output should succeed");
        run_items_attach(&api, false, 9, vec![png], false)
            .await
            .expect("attach human output should succeed");
        run_items_done_list(&api, false, 7)
            .await
            .expect("empty done list human output should succeed");

        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests[0], "PATCH /api/items/9/upvote HTTP/1.1");
        assert!(requests[1].starts_with("POST /api/items/9/attachments"));
        assert_eq!(requests[2], "GET /api/lists/7 HTTP/1.1");
        assert_eq!(requests[3], "GET /api/lists/7/items HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_config_recognizes_file_stored_credentials_without_network() {
        let root = std::env::temp_dir().join(format!(
            "kramli-cli-config-file-key-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&root).expect("config dir should be created");
        let config_path = root.join("config.json");
        std::fs::write(
            root.join("credentials.json"),
            json!({"v": 1, "url": "https://kramli.de", "key": "kramli_file"}).to_string(),
        )
        .expect("credentials fixture should be written");
        with_env_vars_async(
            &[
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_path.to_str().expect("UTF-8 path"),
                ),
                ("KRAMLI_URL", "https://kramli.de"),
                (TEST_KRAMLI_API_KEY_ENV, ""),
            ],
            || async {
                crate::config::set_test_keychain_api_key(Ok(None));
                let cfg = Config::load();
                assert!(cfg.api_key_from_file());
                assert!(!cfg.api_key_from_env());
                run_config(false).expect("human config should describe the file key source");
                run_config(true).expect("JSON config should expose the file key source");
                crate::config::reset_test_keychain_api_key();
            },
        )
        .await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_config_human_output_covers_disabled_setting_branches() {
        let temp_config_root = std::env::temp_dir().join(format!(
            "kramli-cli-config-human-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&temp_config_root).expect("temp config dir should be created");
        with_env_vars_async(
            &[
                (
                    "HOME",
                    temp_config_root
                        .to_str()
                        .expect("temp config dir should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    temp_config_root
                        .to_str()
                        .expect("temp config dir should be valid utf-8"),
                ),
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                ("KRAMLI_TELEMETRY", "0"),
                ("KRAMLI_BOOTSTRAP_ICONS", "0"),
                ("KRAMLI_AUTO_UPDATE_CHECK", "0"),
            ],
            || async {
                run_config(false).expect("human config should render disabled branches");
                run_config(true).expect("json config should render");
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn api_with_responses_skips_registration_gate_for_empty_response_list() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let (_api, requests) = api_with_responses(vec![]).await;
            let captured = requests.await.expect("empty-response server should finish");
            assert!(captured.is_empty());
        })
        .await;
        result.expect("empty-response registration gate test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn api_with_responses_without_mock_registration_still_serves() {
        let (api, requests) = api_with_responses(vec![json!({"ok": true}).to_string()]).await;
        api.get::<Value>("/ready")
            .await
            .expect("server should accept without registration delay");
        let captured = requests.await.expect("test server should finish");
        assert_eq!(captured, vec!["GET /api/ready HTTP/1.1"]);
    }

    #[kramli_test_macros::test]
    fn batch_child_args_rejects_empty_command_after_json_strip() {
        assert!(batch_child_args("--json").is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn run_traced_entrypoint_covers_missing_command_branch() {
        with_env_vars_async(
            &[("KRAMLI_URL", ""), (TEST_KRAMLI_API_KEY_ENV, "")],
            || async {
                run(Cli {
                    json: false,
                    interactive: false,
                    dry_run: false,
                    command: None,
                })
                .await
                .expect("missing command should print help through traced entrypoint");
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_update_check_and_privacy_command_stubs_are_reachable() {
        with_env_vars_async(
            &[("KRAMLI_URL", ""), (TEST_KRAMLI_API_KEY_ENV, "")],
            || async {
                run_update_check_command(true)
                    .await
                    .expect("test update-check stub should succeed");
                run_privacy_command(PrivacyCmd::Reset, false)
                    .expect("test privacy stub should succeed");
                run_mcp_command()
                    .await
                    .expect("test mcp stub should succeed");
                run_tui_command()
                    .await
                    .expect("test tui stub should succeed");
            },
        )
        .await;
    }

    #[kramli_test_macros::test]
    fn default_handoff_device_label_uses_explicit_and_env_values() {
        assert_eq!(
            default_handoff_device_label(Some("  Phone  ".to_string())),
            "Phone"
        );
        crate::test_env::with_env_vars(&[(KRAMLI_DEVICE_LABEL_ENV, "Desk")], || {
            assert_eq!(default_handoff_device_label(None), "Desk");
        });
    }

    #[kramli_test_macros::tokio_test]
    async fn security_status_human_output_covers_disabled_login_alerts() {
        let (base_url, requests) = server_with_base_url(vec![json!({
            "security_email_login_alerts": false
        })
        .to_string()])
        .await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_security(SecurityCmd::Status, false)
                    .await
                    .expect("security human output with disabled login alerts should succeed");
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/security HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_config_human_output_covers_enabled_setting_branches() {
        let temp_config_root = std::env::temp_dir().join(format!(
            "kramli-cli-config-enabled-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&temp_config_root).expect("temp config dir should be created");
        with_env_vars_async(
            &[
                (
                    "HOME",
                    temp_config_root
                        .to_str()
                        .expect("temp config dir should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    temp_config_root
                        .to_str()
                        .expect("temp config dir should be valid utf-8"),
                ),
                ("KRAMLI_URL", "http://127.0.0.1:9"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                ("KRAMLI_TELEMETRY", "true"),
                ("KRAMLI_BOOTSTRAP_ICONS", "true"),
                ("KRAMLI_AUTO_UPDATE_CHECK", "true"),
            ],
            || async {
                run_config(false).expect("human config should render enabled branches");
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_folder_list_returns_none_and_create_renders_human_output() {
        assert!(dry_run_requests_for_command(&Commands::Folders {
            action: FolderCmd::List,
        })
        .await
        .unwrap()
        .is_none());

        let (base_url, requests) = server_with_base_url(vec![json!({
            "id": 3,
            "name": "Home",
            "icon": "folder2",
            "color": "#112233"
        })
        .to_string()])
        .await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_folders(
                    FolderCmd::Create {
                        name: "Home".to_string(),
                        icon: Some("folder2".to_string()),
                        color: Some("#112233".to_string()),
                        parent: None,
                    },
                    false,
                )
                .await
                .expect("folder create human output should succeed");
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["POST /api/folders HTTP/1.1"]);
    }

    #[kramli_test_macros::test]
    fn profile_json_helpers_cover_profile_lang_source_branches() {
        crate::test_env::with_env_vars(&[(TEST_KRAMLI_LANG_ENV, "")], || {
            crate::i18n::set_locale("de-DE");
            let profile = sample_profile(Some("de-DE"));
            let value = profile_json_with_lang(&profile);
            assert_eq!(value["lang_source"], "profile");
            assert_eq!(value["profile_lang"], "de-DE");
            assert_eq!(value["lang"].as_str(), Some("de-DE"));
        });

        crate::test_env::with_env_vars(&[(TEST_KRAMLI_LANG_ENV, "")], || {
            let profile = sample_profile(Some("fr-FR"));
            crate::i18n::set_locale("en");
            let value = profile_json_with_lang(&profile);
            assert_eq!(value["lang_source"], "resolved");
            assert!(value.get("profile_lang").is_some());
        });

        crate::test_env::with_env_vars(&[(TEST_KRAMLI_LANG_ENV, "")], || {
            crate::i18n::set_locale("en");
            let profile = Profile {
                display_name: Some("Ada".to_string()),
                email: Some("ada@example.test".to_string()),
                lang: None,
                ..sample_profile(None)
            };
            assert_eq!(effective_lang_source(&profile), "resolved");
            let value = profile_json_with_lang(&profile);
            assert_eq!(value["lang_source"], "resolved");
            assert!(value.get("profile_lang").is_none());
        });
    }

    #[kramli_test_macros::tokio_test]
    async fn run_status_json_includes_profile_lang_source_metadata() {
        let profile = serde_json::to_string(&sample_profile(Some("de-DE"))).unwrap();
        let (base_url, requests) = server_with_base_url(vec![profile]).await;
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            with_env_vars_async(
                &[
                    ("KRAMLI_URL", base_url.as_str()),
                    (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                    (TEST_KRAMLI_LANG_ENV, ""),
                ],
                || async {
                    crate::i18n::set_locale("en");
                    run_status(true)
                        .await
                        .expect("json status should include profile metadata");
                },
            )
            .await;
        })
        .await;
        result.expect("json status profile metadata test should finish within 20s");
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/profile HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_security_status_human_output_lists_factor_checkmarks() {
        let (base_url, requests) = server_with_base_url(vec![json!({
            "security_email_login_alerts": true
        })
        .to_string()])
        .await;
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            with_env_vars_async(
                &[
                    ("KRAMLI_URL", base_url.as_str()),
                    (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                ],
                || async {
                    run_security(SecurityCmd::Status, false)
                        .await
                        .expect("security status should print factor checklist");
                },
            )
            .await;
        })
        .await;
        result.expect("security factor checklist test should finish within 20s");
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/security HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn batch_stdin_json_redirect_and_keep_going_branches_are_covered() {
        let keep_going_parse =
            temp_batch_file("batch-keep-going-parse", "\"unterminated\nconfig\n");
        assert!(run_batch(&keep_going_parse, true, false).await.is_err());

        let keep_going_nested = temp_batch_file("batch-keep-going-nested", "batch -\nconfig\n");
        assert!(run_batch(&keep_going_nested, true, false).await.is_err());

        let keep_going_runtime =
            temp_batch_file("batch-keep-going-runtime", "lists resolve '   '\nconfig\n");
        assert!(run_batch(&keep_going_runtime, true, false).await.is_err());

        let batch_file = temp_batch_file("json-batch-spawn-keep-going", "status\nstatus\n");
        with_env_vars_async(
            &[(
                KRAMLI_BATCH_EXECUTABLE_ENV,
                "/definitely/missing-kramli-executable",
            )],
            || async {
                assert!(run_batch_json(&batch_file, true).await.is_err());
            },
        )
        .await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", ""),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (KRAMLI_TEST_BATCH_STDIN_ENV, "# comment\nconfig\n"),
            ],
            || async {
                run_batch("-", false, false)
                    .await
                    .expect("non-json batch stdin should execute config");
            },
        )
        .await;

        let ok_script = temp_batch_executable(
            "json-redirect-stdin-script",
            "#!/bin/sh\nprintf '{\"server\":\"http://127.0.0.1:9\"}\\n'\n",
        );
        with_env_vars_async(
            &[
                ("KRAMLI_URL", ""),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (KRAMLI_TEST_BATCH_STDIN_ENV, "config\n"),
                (KRAMLI_BATCH_EXECUTABLE_ENV, ok_script.as_str()),
            ],
            || async {
                run_batch("-", false, true)
                    .await
                    .expect("json redirect batch stdin should succeed");
            },
        )
        .await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", ""),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (KRAMLI_TEST_BATCH_STDIN_ENV, "not-a-command\nconfig\n"),
            ],
            || async {
                assert!(run_batch("-", true, false).await.is_err());
            },
        )
        .await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", ""),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (KRAMLI_TEST_BATCH_STDIN_ENV, "\"unterminated\nconfig\n"),
            ],
            || async {
                assert!(run_batch("-", true, false).await.is_err());
            },
        )
        .await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", ""),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (KRAMLI_TEST_BATCH_STDIN_ENV, "lists resolve '   '\nconfig\n"),
            ],
            || async {
                assert!(run_batch("-", true, false).await.is_err());
            },
        )
        .await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", ""),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (KRAMLI_TEST_BATCH_STDIN_ENV, "# only comments\n\n"),
                (KRAMLI_BATCH_EXECUTABLE_ENV, ""),
            ],
            || async {
                run_batch_json("-", false)
                    .await
                    .expect("json batch stdin with only comments should succeed");
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_list_member_key_and_item_update_branches_are_covered() {
        let create = dry_run_requests_for_list_cmd(&ListCmd::Create {
            name: "Minimal".to_string(),
            icon: None,
            color: None,
            folder: None,
            list_type: None,
            note_content: None,
            states: None,
        })
        .await
        .expect("list create dry-run should build")
        .expect("list create should be dry-runnable");
        assert_eq!(create[0].path, "/api/lists");

        let update = dry_run_requests_for_list_cmd(&ListCmd::Update {
            id: 7,
            name: Some("Renamed".to_string()),
            icon: None,
            color: None,
            note_content: None,
            states: None,
            upvotes: None,
        })
        .await
        .expect("list update dry-run should build")
        .expect("list update should be dry-runnable");
        assert_eq!(update[0].method, "PUT");
        assert_eq!(update[0].path, "/api/lists/7");

        assert!(dry_run_requests_for_list_cmd(&ListCmd::List)
            .await
            .unwrap()
            .is_none());
        assert!(dry_run_requests_for_list_cmd(&ListCmd::Show { id: 7 })
            .await
            .unwrap()
            .is_none());
        assert!(dry_run_requests_for_list_cmd(&ListCmd::Resolve {
            reference: "7".to_string(),
        })
        .await
        .unwrap()
        .is_none());

        assert!(dry_run_requests_for_member_cmd(&MemberCmd::List { list_id: 7 }).is_none());
        assert!(dry_run_requests_for_key_cmd(&KeyCmd::List).is_none());

        let update_item = dry_run_requests_for_item_cmd(&ItemCmd::Update {
            id: 42,
            text: Some("Renamed".to_string()),
            due: None,
            due_time: None,
            planned: None,
            planned_time: None,
            reminder: None,
            reminder_time: None,
            reminder_days_before: None,
            reminder_offsets: None,
            travel_time_minutes: None,
            priority: None,
            tags: None,
            notes: None,
            assign: None,
            color: None,
            progress: None,
            habit: None,
            health_metric: None,
            health_threshold: None,
            health_workout_type: None,
            clear_health_goal: false,
            parent: None,
            no_parent: false,
        })
        .expect("item update dry-run should build")
        .expect("item update should be dry-runnable");
        assert_eq!(update_item[0].path, "/api/items/42");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_logout_status_and_profile_branches_are_covered() {
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-login-logout-status-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");
        let config_path = config_root.join("config.json");

        let anonymous_profile = json!({
            "id": 9,
            "display_name": null,
            "email": null,
            "is_anonymous": true
        })
        .to_string();
        let status_profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (base_url, login_requests) = server_with_base_url(vec![
            anonymous_profile.clone(),
            status_profile.clone(),
            status_profile.clone(),
            anonymous_profile,
        ])
        .await;

        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_path
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, ""),
            ],
            || async {
                crate::config::reset_test_keychain_api_key();

                let (failed_login_base_url, failed_login_requests) =
                    server_with_status(500, "{}").await;
                with_env_vars_async_unlocked(
                    &[("KRAMLI_URL", failed_login_base_url.as_str())],
                    || async {
                        let delete_called =
                            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                        let delete_called_for_login = delete_called.clone();
                        assert!(run_login_with(
                            None,
                            || Ok("kramli_login_test_key".to_string()),
                            |cfg, key| cfg.set_api_key(key),
                            move |_| {
                                delete_called_for_login
                                    .store(true, std::sync::atomic::Ordering::SeqCst);
                                Ok(())
                            },
                        )
                        .await
                        .is_err());
                        assert!(
                            delete_called.load(std::sync::atomic::Ordering::SeqCst),
                            "failed keychain login should invoke noop delete callback"
                        );
                    },
                )
                .await;
                failed_login_requests.abort();

                run_login_with(
                    None,
                    || Ok("kramli_login_test_key".to_string()),
                    store_api_key,
                    noop_delete,
                )
                .await
                .expect("login with keychain storage should succeed");

                let (bad_login_base_url, bad_login_requests) = server_with_status(500, "{}").await;
                with_env_vars_async_unlocked(
                    &[
                        (
                            "HOME",
                            config_root
                                .to_str()
                                .expect("temp config root should be valid utf-8"),
                        ),
                        (
                            "XDG_CONFIG_HOME",
                            config_root
                                .to_str()
                                .expect("temp config root should be valid utf-8"),
                        ),
                        (
                            KRAMLI_CONFIG_PATH_ENV,
                            config_path
                                .to_str()
                                .expect("temp config path should be valid utf-8"),
                        ),
                        ("KRAMLI_URL", bad_login_base_url.as_str()),
                        (TEST_KRAMLI_API_KEY_ENV, ""),
                    ],
                    || async {
                        assert!(run_login_with(
                            None,
                            || Ok("kramli_login_test_key".to_string()),
                            |cfg, key| cfg.set_api_key(key),
                            |cfg| cfg.delete_api_key(),
                        )
                        .await
                        .is_err());
                    },
                )
                .await;
                bad_login_requests.abort();

                run_logout().expect("run_logout wrapper should remove stored credentials");

                let cfg = Config::load();
                cfg.set_api_key("kramli_test")
                    .expect("keychain store should succeed for status test");
                run_status(true)
                    .await
                    .expect("json status should include fetched profile");
                run_status(false)
                    .await
                    .expect("human status should report keychain key source");

                run_profile(false)
                    .await
                    .expect("anonymous profile human output should succeed");
            },
        )
        .await;

        let login_requests = login_requests.await.expect("test server should finish");
        assert_eq!(login_requests.len(), 4);
        assert!(login_requests
            .iter()
            .all(|request| request == "GET /api/profile HTTP/1.1"));
    }

    #[kramli_test_macros::tokio_test]
    async fn maybe_auto_update_notice_skip_cache_and_error_branches_are_covered() {
        assert!(!auto_update_check_enabled());

        with_env_vars_async(&[("DO_NOT_TRACK", "1")], || async {
            assert!(!auto_update_check_enabled());
        })
        .await;

        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-update-cache-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");
        let config_path = config_root.join("config.json");

        with_env_vars_async(
            &[
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_path
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                ("KRAMLI_AUTO_UPDATE_CHECK", "1"),
                ("DO_NOT_TRACK", "0"),
                ("KRAMLI_NO_TELEMETRY", "0"),
            ],
            || async {
                let mut cfg = Config::load();
                cfg.set_update_check_state(unix_timestamp_secs(), Some("9.9.9".to_string()), None);
                cfg.save().expect("test config should save");
                maybe_auto_update_notice().await;
            },
        )
        .await;

        let (error_url, error_requests) = server_with_status(503, "{}").await;
        with_env_vars_async(
            &[
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_path
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                (KRAMLI_UPDATE_CHECK_URL_ENV, &format!("{error_url}/latest")),
                ("KRAMLI_AUTO_UPDATE_CHECK", "1"),
                ("DO_NOT_TRACK", "0"),
                ("KRAMLI_NO_TELEMETRY", "0"),
            ],
            || async {
                let mut cfg = Config::load();
                cfg.set_update_check_state(0, None, None);
                cfg.save().expect("test config should save");
                maybe_auto_update_notice().await;
            },
        )
        .await;
        error_requests.abort();

        let current = env!("CARGO_PKG_VERSION");
        let release = json!({"tag_name": current, "html_url": null}).to_string();
        let (same_version_url, same_version_requests) = server_with_status(200, &release).await;
        with_env_vars_async(
            &[
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_path
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                (
                    KRAMLI_UPDATE_CHECK_URL_ENV,
                    &format!("{same_version_url}/latest"),
                ),
                ("KRAMLI_AUTO_UPDATE_CHECK", "1"),
                ("DO_NOT_TRACK", "0"),
                ("KRAMLI_NO_TELEMETRY", "0"),
            ],
            || async {
                let mut cfg = Config::load();
                cfg.set_update_check_state(0, None, None);
                cfg.save().expect("test config should save");
                maybe_auto_update_notice().await;
            },
        )
        .await;
        same_version_requests.abort();
    }

    #[kramli_test_macros::tokio_test]
    async fn human_folder_security_invite_and_handoff_branches_are_covered() {
        let security_on = json!({
            "security_email_login_alerts": true
        })
        .to_string();
        let ack_ok = json!({"ok": true}).to_string();
        let ack_message = json!({"ok": true, "message": "custom ack"}).to_string();
        let ack_failed = json!({"ok": false, "message": "custom failure"}).to_string();
        let ack_default_fail = json!({"ok": false}).to_string();
        let invite_preview = json!({
            "list_id": 7,
            "list_name": "Shared",
            "already_member": false,
            "invite_url": "https://kram.li/i/InviteToken_1"
        })
        .to_string();
        let accept_result = json!({"ok": true, "list_id": 7}).to_string();
        let responses = vec![
            security_on,
            ack_ok.clone(),
            ack_ok,
            ack_message,
            ack_failed,
            ack_default_fail,
            invite_preview.clone(),
            accept_result,
            json!({"ok": true, "continued": true}).to_string(),
            json!({"id": 4, "name": "Work"}).to_string(),
            json!({"id": 5, "name": "Updated"}).to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (KRAMLI_DEVICE_LABEL_ENV, ""),
            ],
            || async {
                run_security(SecurityCmd::Status, false)
                    .await
                    .expect("security human output with login alerts enabled should succeed");
                run_security(
                    SecurityCmd::Ack {
                        token: Some("token-json".to_string()),
                    },
                    true,
                )
                .await
                .expect("security ack json output should succeed");
                run_security(
                    SecurityCmd::Ack {
                        token: Some("token-human".to_string()),
                    },
                    false,
                )
                .await
                .expect("security ack default success message should succeed");
                run_security(
                    SecurityCmd::Ack {
                        token: Some("token-custom".to_string()),
                    },
                    false,
                )
                .await
                .expect("security ack custom success message should succeed");
                assert!(run_security(
                    SecurityCmd::Ack {
                        token: Some("token-fail".to_string()),
                    },
                    false,
                )
                .await
                .is_err());
                assert!(run_security(
                    SecurityCmd::Ack {
                        token: Some("token-default-fail".to_string()),
                    },
                    false,
                )
                .await
                .is_err());

                run_invite(
                    InviteCmd::Accept {
                        link: "https://kram.li/i/InviteToken_1".to_string(),
                        confirm: true,
                    },
                    false,
                )
                .await
                .expect("confirmed invite accept human output should succeed");

                assert_eq!(default_handoff_device_label(None), "Kramli CLI");
                run_handoff(
                    HandoffCmd::Continue {
                        list_id: 7,
                        list_name: Some("Groceries".to_string()),
                        device: None,
                    },
                    false,
                )
                .await
                .expect("handoff continue human output should succeed");

                run_folders(
                    FolderCmd::Create {
                        name: "JSON".to_string(),
                        icon: None,
                        color: None,
                        parent: None,
                    },
                    true,
                )
                .await
                .expect("folder create json output should succeed");
                run_folders(
                    FolderCmd::Update {
                        id: 5,
                        name: None,
                        icon: Some("folder2".to_string()),
                        color: None,
                        parent: Some(3),
                    },
                    false,
                )
                .await
                .expect("folder update human output should succeed");
            },
        )
        .await;

        let requests = requests.await.expect("test server should finish");
        assert!(requests
            .iter()
            .any(|request| request.starts_with("GET /api/security")));
        assert!(requests
            .iter()
            .any(|request| { request.starts_with("POST /api/invite-links/InviteToken_1/accept") }));
        assert_eq!(
            requests.last(),
            Some(&"PUT /api/folders/5 HTTP/1.1".to_string())
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn helper_search_invite_dispatch_and_no_color_branches_are_covered() {
        assert!(parse_states_arg("Open,,Done").is_ok());

        let (api, find_requests) = api_with_responses(vec![
            json!([{"id": 7, "name": "Groceries"}]).to_string(),
            json!([{"id": 55, "list_id": 7, "text": "Hidden", "is_done": false}]).to_string(),
        ])
        .await;
        let found = find_item_across_lists(&api, 55)
            .await
            .expect("find item should succeed")
            .expect("item should exist");
        assert_eq!(found.0.id, 55);
        let find_requests = find_requests.await.expect("test server should finish");
        assert_eq!(find_requests.len(), 2);

        let mut scalar_done = Value::String("not-an-object".to_string());
        enrich_done_response_tags(&api, 55, &mut scalar_done).await;

        let (empty_api, empty_requests) =
            api_with_responses(vec![json!({"ok": true}).to_string()]).await;
        empty_api
            .get::<Value>("/registered")
            .await
            .expect("mock server with registration gate should serve");
        let _ = empty_requests.await.expect("test server should finish");

        let unresolved_preview = json!({
            "list_id": 7,
            "list_name": "Shared",
            "resolved": false,
            "action": null
        })
        .to_string();
        let search_responses = vec![
            json!({"lists": [], "items": []}).to_string(),
            json!({"id": 5, "list_id": 7, "text": "Fallback", "is_done": false}).to_string(),
            json!({"id": 7, "name": "Groceries"}).to_string(),
            json!({
                "list_id": 7,
                "list_name": "Shared",
                "already_member": false,
                "invite_url": "https://kram.li/i/InviteToken_1"
            })
            .to_string(),
            unresolved_preview,
        ];
        let (search_base_url, search_requests) = server_with_base_url(search_responses).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", search_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_search("#5", true)
                    .await
                    .expect("search fallback json output should succeed");
                run_command(
                    Commands::Invite {
                        action: InviteCmd::Inspect {
                            link: "https://kram.li/i/InviteToken_1".to_string(),
                        },
                    },
                    false,
                )
                .await
                .expect("invite command dispatch should succeed");
                assert!(run_invite(
                    InviteCmd::Accept {
                        link: "https://kram.li/i/InviteToken_2".to_string(),
                        confirm: true,
                    },
                    false,
                )
                .await
                .is_err());
            },
        )
        .await;
        let search_requests = search_requests.await.expect("test server should finish");
        assert!(search_requests
            .iter()
            .any(|request| request.starts_with("GET /api/search?")));
        assert_eq!(search_requests[1], "GET /api/items/5 HTTP/1.1");
        assert_eq!(search_requests[2], "GET /api/lists/7 HTTP/1.1");
        assert!(search_requests
            .iter()
            .any(|request| { request.starts_with("GET /api/invite-links/InviteToken_2") }));

        with_env_vars_async(
            &[
                (NO_COLOR_ENV, "1"),
                ("KRAMLI_URL", ""),
                (TEST_KRAMLI_API_KEY_ENV, ""),
            ],
            || async {
                run_inner(Cli {
                    json: false,
                    interactive: false,
                    dry_run: false,
                    command: Some(Commands::Config),
                })
                .await
                .expect("NO_COLOR should disable styling without breaking config output");
            },
        )
        .await;
    }

    #[kramli_test_macros::test]
    fn final_cli_coverage_sync_gaps_are_closed() {
        crate::test_env::with_env_vars(&[(TEST_KRAMLI_LANG_ENV, "")], || {
            crate::i18n::set_locale("en");
            let profile = sample_profile(Some("en"));
            let value = profile_json_with_lang(&profile);
            assert_eq!(value["lang_source"], "profile");
        });
        assert!(parse_states_arg("Open,:,Done").is_ok());

        let anonymous = Profile {
            display_name: None,
            email: None,
            lang: Some("en".to_string()),
            ..sample_profile(None)
        };
        let value = profile_json_with_lang(&anonymous);
        assert_eq!(value["lang_source"], "profile");
    }

    #[kramli_test_macros::tokio_test]
    async fn final_cli_coverage_gaps_are_closed() {
        let (note_base_url, note_requests) = server_with_base_url(vec![json!({
            "id": 7,
            "name": "Notes",
            "list_type": "note",
            "note_content": "Old",
            "note_delta": "[{\"insert\":\"Old\\n\"}]",
            "note_version": 1
        })
        .to_string()])
        .await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", note_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                let note_update = dry_run_requests_for_list_cmd(&ListCmd::Update {
                    id: 7,
                    name: None,
                    icon: None,
                    color: None,
                    note_content: Some("Updated note".to_string()),
                    states: None,
                    upvotes: None,
                })
                .await
                .expect("note update dry-run should build")
                .expect("note update with note content should be dry-runnable");
                assert_eq!(note_update.len(), 2);
                assert_eq!(note_update[0].method, "GET");
            },
        )
        .await;
        note_requests.abort();

        let create = dry_run_requests_for_command(&Commands::Lists {
            action: ListCmd::Create {
                name: "Tasks".to_string(),
                icon: None,
                color: None,
                folder: None,
                list_type: Some("tasks".to_string()),
                note_content: None,
                states: None,
            },
        })
        .await
        .expect("list create dry-run command should build")
        .expect("list create command should be dry-runnable");
        assert_eq!(create[0].path, "/api/lists");

        let (missing_api, missing_requests) = api_with_responses(vec![
            json!([{"id": 99, "name": "Other"}]).to_string(),
            json!([]).to_string(),
        ])
        .await;
        assert!(find_item_across_lists(&missing_api, 404)
            .await
            .expect("lookup should succeed")
            .is_none());
        missing_requests.abort();

        let (handoff_base_url, handoff_requests) =
            server_with_base_url(vec![json!({"ok": true, "viewing": true}).to_string()]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", handoff_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_handoff(
                    HandoffCmd::Viewing {
                        list_id: 7,
                        list_name: Some("Groceries".to_string()),
                        device: Some("Laptop".to_string()),
                    },
                    false,
                )
                .await
                .expect("handoff viewing human output should succeed");
            },
        )
        .await;
        assert_eq!(
            handoff_requests.await.expect("test server should finish"),
            vec!["POST /api/activity/viewing HTTP/1.1"]
        );

        let missing_batch = std::env::temp_dir().join(format!(
            "kramli-cli-missing-batch-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        assert!(run_batch(&missing_batch.to_string_lossy(), false, false)
            .await
            .is_err());

        let login_profile = json!({"display_name": null, "email": null}).to_string();
        let (login_base_url, login_requests) =
            server_with_base_url(vec![login_profile.clone(), login_profile]).await;
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-run-login-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");
        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_root
                        .join("config.json")
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                ("KRAMLI_URL", login_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (KRAMLI_TEST_API_KEY_PROMPT_ENV, "kramli_login_test_key"),
            ],
            || async {
                crate::config::reset_test_keychain_api_key();
                run_login(None)
                    .await
                    .expect("run_login wrapper should succeed with test prompt override");
                run_status(true)
                    .await
                    .expect("status json should include profile after run_login");
            },
        )
        .await;
        let login_requests = login_requests.await.expect("test server should finish");
        assert_eq!(login_requests.len(), 2);

        let (api, handle) = api_with_responses(vec![json!({"ok": true}).to_string()]).await;
        api.get::<Value>("/ready-check")
            .await
            .expect("registered mock server should accept request");
        let captured = handle.await.expect("mock server task should finish");
        assert_eq!(captured, vec!["GET /api/ready-check HTTP/1.1"]);

        let create_with_states = dry_run_requests_for_list_cmd(&ListCmd::Create {
            name: "States".to_string(),
            icon: None,
            color: None,
            folder: None,
            list_type: None,
            note_content: None,
            states: Some("Open,Done".to_string()),
        })
        .await
        .expect("list create with states should build")
        .expect("list create with states should be dry-runnable");
        assert!(create_with_states[0]
            .body
            .as_ref()
            .is_some_and(|body| body.get("states").is_some_and(Value::is_array)));

        let update_with_states = dry_run_requests_for_list_cmd(&ListCmd::Update {
            id: 3,
            name: None,
            icon: None,
            color: None,
            note_content: None,
            states: Some("Review".to_string()),
            upvotes: None,
        })
        .await
        .expect("list update with states should build")
        .expect("list update with states should be dry-runnable");
        assert!(update_with_states[0]
            .body
            .as_ref()
            .is_some_and(|body| body.get("states").is_some_and(Value::is_array)));

        let (viewing_base_url, viewing_requests) =
            server_with_base_url(vec![json!({"ok": true, "viewing": true}).to_string()]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", viewing_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_handoff(
                    HandoffCmd::Viewing {
                        list_id: 8,
                        list_name: None,
                        device: Some("Tablet".to_string()),
                    },
                    true,
                )
                .await
                .expect("handoff viewing json output should succeed");
            },
        )
        .await;
        assert_eq!(
            viewing_requests.await.expect("test server should finish"),
            vec!["POST /api/activity/viewing HTTP/1.1"]
        );

        let (bad_login_base_url, bad_login_requests) = server_with_status(500, "{}").await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", bad_login_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (KRAMLI_TEST_API_KEY_PROMPT_ENV, "kramli_bad_login_key"),
            ],
            || async {
                crate::config::reset_test_keychain_api_key();
                assert!(run_login(None).await.is_err());
            },
        )
        .await;
        bad_login_requests.abort();

        let mut missing_list_id = json!({"text": "done"});
        enrich_done_response_tags(&missing_api, 404, &mut missing_list_id).await;
        let mut non_object = Value::Array(vec![]);
        enrich_done_response_tags(&missing_api, 404, &mut non_object).await;

        let (multi_api, multi_handle) = api_with_responses(vec![
            json!({"ok": true}).to_string(),
            json!({"ok": true}).to_string(),
        ])
        .await;
        multi_api
            .get::<Value>("/one")
            .await
            .expect("first mock response should succeed");
        multi_api
            .get::<Value>("/two")
            .await
            .expect("second mock response should succeed");
        let multi_captured = multi_handle.await.expect("multi mock server should finish");
        assert_eq!(multi_captured.len(), 2);

        let (search_base_url, search_requests) = server_with_base_url(vec![
            json!({"lists": [], "items": [{"id": 5, "text": "Existing", "list_id": 7}]})
                .to_string(),
        ])
        .await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", search_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_search("#5", true)
                    .await
                    .expect("search json should reuse existing item hit");
            },
        )
        .await;
        assert_eq!(
            search_requests.await.expect("test server should finish"),
            vec!["GET /api/search?q=%235 HTTP/1.1"]
        );

        let (security_base_url, security_requests) = server_with_base_url(vec![json!({
            "security_email_login_alerts": true
        })
        .to_string()])
        .await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", security_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_security(SecurityCmd::Status, false)
                    .await
                    .expect("security human output with met factor should succeed");
            },
        )
        .await;
        assert_eq!(
            security_requests.await.expect("test server should finish"),
            vec!["GET /api/security HTTP/1.1"]
        );

        assert!(dry_run_requests_for_list_cmd(&ListCmd::Create {
            name: "Bad states".to_string(),
            icon: None,
            color: None,
            folder: None,
            list_type: None,
            note_content: None,
            states: Some("{}".to_string()),
        })
        .await
        .is_err());
        assert!(dry_run_requests_for_list_cmd(&ListCmd::Update {
            id: 1,
            name: None,
            icon: None,
            color: None,
            note_content: None,
            states: None,
            upvotes: None,
        })
        .await
        .is_err());

        let status_profile = serde_json::to_string(&sample_profile(Some("en-US"))).unwrap();
        let (status_base_url, status_requests) = server_with_base_url(vec![status_profile]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", status_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (TEST_KRAMLI_LANG_ENV, "de-DE"),
            ],
            || async {
                run_status(true)
                    .await
                    .expect("json status with env lang should include profile metadata");
            },
        )
        .await;
        assert_eq!(
            status_requests.await.expect("test server should finish"),
            vec!["GET /api/profile HTTP/1.1"]
        );

        let (registration_api, registration_handle) =
            api_with_responses(vec![json!({"registered": true}).to_string()]).await;
        registration_api
            .get::<Value>("/registration-gate")
            .await
            .expect("mock server registration gate should allow request");
        assert_eq!(
            registration_handle
                .await
                .expect("registration gate server should finish"),
            vec!["GET /api/registration-gate HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn api_with_responses_waits_for_mock_server_before_requests() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let (api, requests) = api_with_responses(vec![json!({"ok": true}).to_string()]).await;
            tokio::task::yield_now().await;
            api.get::<Value>("/mock-ready")
                .await
                .expect("mock server should respond after registration");
            let captured = requests.await.expect("test server should finish");
            assert_eq!(captured, vec!["GET /api/mock-ready HTTP/1.1"]);
        })
        .await;
        result.expect("mock server registration test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_with_deletes_stored_key_on_profile_error() {
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-login-delete-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");

        let (error_base_url, error_requests) = server_with_status(500, "{}").await;
        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                ("KRAMLI_URL", error_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                assert!(run_login_with(
                    None,
                    || Ok("kramli_test".to_string()),
                    |_, _| Ok(()),
                    |cfg| cfg.delete_api_key(),
                )
                .await
                .is_err());
            },
        )
        .await;
        let error_requests = error_requests.await.expect("test server should finish");
        assert_eq!(error_requests, vec!["GET /api/profile HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_fails_again_when_server_returns_error() {
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-cov-login-nested-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");
        let config_path = config_root.join("config.json");

        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (base_url, _login_requests) = server_with_base_url(vec![profile]).await;

        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    config_path
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, ""),
            ],
            || async {
                crate::config::reset_test_keychain_api_key();

                run_login_with(
                    None,
                    || Ok("kramli_login_test_key".to_string()),
                    |cfg, key| cfg.set_api_key(key),
                    |cfg| cfg.delete_api_key(),
                )
                .await
                .expect("login with keychain storage should succeed");

                let (bad_login_base_url, bad_login_requests) = server_with_status(500, "{}").await;
                with_env_vars_async_unlocked(
                    &[
                        (
                            "HOME",
                            config_root
                                .to_str()
                                .expect("temp config root should be valid utf-8"),
                        ),
                        (
                            "XDG_CONFIG_HOME",
                            config_root
                                .to_str()
                                .expect("temp config root should be valid utf-8"),
                        ),
                        (
                            KRAMLI_CONFIG_PATH_ENV,
                            config_path
                                .to_str()
                                .expect("temp config path should be valid utf-8"),
                        ),
                        ("KRAMLI_URL", bad_login_base_url.as_str()),
                        (TEST_KRAMLI_API_KEY_ENV, ""),
                    ],
                    || async {
                        assert!(run_login_with(
                            None,
                            || Ok("kramli_login_test_key".to_string()),
                            |cfg, key| cfg.set_api_key(key),
                            |cfg| cfg.delete_api_key(),
                        )
                        .await
                        .is_err());
                    },
                )
                .await;
                bad_login_requests.abort();
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_prompt_wrapper_stores_key_and_updates_profile() {
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-cov-run-login-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");

        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (base_url, requests) = server_with_base_url(vec![profile]).await;
        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (KRAMLI_TEST_API_KEY_PROMPT_ENV, "kramli_cov_login_key"),
            ],
            || async {
                crate::config::reset_test_keychain_api_key();
                run_login(None)
                    .await
                    .expect("run_login wrapper should succeed with test prompt key");
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/profile HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_status_human_output_includes_server_label() {
        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (base_url, requests) = server_with_base_url(vec![profile]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_status(false)
                    .await
                    .expect("human status with api key should print server label");
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/profile HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_invite_accept_rejects_unresolved_invite_preview() {
        let invite_preview = json!({
            "list_id": 7,
            "list_name": "Shared",
            "already_member": false,
            "resolved": false,
            "invite_url": "https://kram.li/i/InviteToken_unresolved"
        })
        .to_string();
        let (base_url, requests) = server_with_base_url(vec![invite_preview]).await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                assert!(run_invite(
                    InviteCmd::Accept {
                        link: "https://kram.li/i/InviteToken_unresolved".to_string(),
                        confirm: true,
                    },
                    false,
                )
                .await
                .is_err());
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(
            requests,
            vec!["GET /api/invite-links/InviteToken_unresolved HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn run_invite_accept_requires_confirm_flag() {
        let invite_preview = json!({
            "list_id": 7,
            "list_name": "Shared",
            "already_member": false,
            "invite_url": "https://kram.li/i/InviteToken_cov"
        })
        .to_string();
        let (base_url, requests) = server_with_base_url(vec![invite_preview]).await;

        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                assert!(run_invite(
                    InviteCmd::Accept {
                        link: "https://kram.li/i/InviteToken_cov".to_string(),
                        confirm: false,
                    },
                    false,
                )
                .await
                .is_err());
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(
            requests,
            vec!["GET /api/invite-links/InviteToken_cov HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn run_security_status_human_output_lists_security_factors() {
        let (base_url, requests) = server_with_base_url(vec![json!({
            "security_email_login_alerts": true
        })
        .to_string()])
        .await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_security(SecurityCmd::Status, false)
                    .await
                    .expect("security status should print factor checklist");
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/security HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_status_json_includes_profile_document() {
        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (base_url, requests) = server_with_base_url(vec![profile]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_status(true)
                    .await
                    .expect("json status should embed fetched profile");
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["GET /api/profile HTTP/1.1"]);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_security_ack_sends_token_in_request_body() {
        let ack_ok = json!({"ok": true}).to_string();
        let (base_url, requests) = server_with_base_url(vec![ack_ok]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_security(
                    SecurityCmd::Ack {
                        token: Some("cov-ack-token".to_string()),
                    },
                    false,
                )
                .await
                .expect("security ack should post token body");
            },
        )
        .await;
        let requests = requests.await.expect("test server should finish");
        assert_eq!(requests, vec!["POST /api/security/login-ack HTTP/1.1"]);
    }

    #[kramli_test_macros::test]
    fn resolve_list_reference_rejects_invalid_slug_characters_and_overflow() {
        assert!(resolve_list_reference("slug-with-dash").is_err());
        let overflowing = "z".repeat(24);
        assert!(resolve_list_reference(&overflowing).is_err());
    }

    #[kramli_test_macros::test]
    fn parses_members_and_handoff_commands_with_list_references() {
        let slug = encode_list_slug(46);
        let cli = Cli::try_parse_from([
            "kramli",
            "members",
            "list",
            &format!("https://kramli.de/lists/l/{slug}"),
        ])
        .expect("members list with slug reference should parse");
        assert!(matches!(
            cli.command,
            Some(Commands::Members {
                action: MemberCmd::List { list_id: 46 }
            })
        ));

        let cli = Cli::try_parse_from([
            "kramli",
            "handoff",
            "viewing",
            &format!("https://kramli.de/lists/l/{slug}"),
            "--list-name",
            "Groceries",
        ])
        .expect("handoff viewing with slug reference should parse");
        assert!(matches!(
            cli.command,
            Some(Commands::Handoff {
                action: HandoffCmd::Viewing {
                    list_id: 46,
                    list_name: Some(name),
                    ..
                }
            }) if name == "Groceries"
        ));
    }

    #[kramli_test_macros::tokio_test]
    async fn login_success_and_status_branches_cover_remaining_human_output() {
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-login-success-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");

        let profile = serde_json::to_string(&sample_profile(Some("de"))).unwrap();
        let (base_url, login_requests) = server_with_base_url(vec![profile.clone()]).await;
        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_login_with(
                    None,
                    || Ok("kramli_test".to_string()),
                    store_api_key,
                    noop_delete,
                )
                .await
                .expect("login should succeed with mocked profile");
            },
        )
        .await;
        assert_eq!(
            login_requests.await.expect("login server should finish"),
            vec!["GET /api/profile HTTP/1.1"]
        );

        let (status_base_url, status_requests) = server_with_status(500, "{}").await;
        with_env_vars_async(
            &[
                (
                    "HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                (
                    "XDG_CONFIG_HOME",
                    config_root
                        .to_str()
                        .expect("temp config root should be valid utf-8"),
                ),
                ("KRAMLI_URL", status_base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_status(false)
                    .await
                    .expect("human status should tolerate profile fetch errors");
            },
        )
        .await;
        assert_eq!(
            status_requests.await.expect("status server should finish"),
            vec!["GET /api/profile HTTP/1.1"]
        );

        let _ = std::fs::remove_dir_all(config_root);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_security_status_human_output_handles_missing_factor_fields() {
        let (base_url, requests) = server_with_base_url(vec![json!({
            "security_email_login_alerts": false
        })
        .to_string()])
        .await;
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            with_env_vars_async(
                &[
                    ("KRAMLI_URL", base_url.as_str()),
                    (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                ],
                || async {
                    run_security(SecurityCmd::Status, false)
                        .await
                        .expect("security status should tolerate sparse factor objects");
                },
            )
            .await;
        })
        .await;
        result.expect("security sparse factors test should finish within 20s");
        assert_eq!(
            requests.await.expect("test server should finish"),
            vec!["GET /api/security HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn api_with_responses_waits_for_registration_before_accepting_connections() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let (api, requests) =
                api_with_responses(vec![json!({"ready": true}).to_string()]).await;
            tokio::task::yield_now().await;
            api.get::<Value>("/registration-check")
                .await
                .expect("mock server should accept request after registration gate");
            let captured = requests.await.expect("test server should finish");
            assert_eq!(captured, vec!["GET /api/registration-check HTTP/1.1"]);
        })
        .await;
        result.expect("api_with_responses registration gate test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_status_shows_unknown_name_when_profile_has_no_display_name() {
        let mut profile = sample_profile(Some("en"));
        profile.display_name = None;
        let (base_url, requests) =
            server_with_base_url(vec![serde_json::to_string(&profile).unwrap()]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_status(false)
                    .await
                    .expect("status should fall back to the unknown label");
            },
        )
        .await;
        assert_eq!(
            requests.await.expect("test server should finish"),
            vec!["GET /api/profile HTTP/1.1"]
        );
    }

    #[kramli_test_macros::test]
    fn reminder_details_are_provided_by_non_empty_offsets() {
        assert!(reminder_details_provided(&None, None, &Some(vec![15])));
        assert!(!reminder_details_provided(&None, None, &Some(Vec::new())));
        assert!(!reminder_details_provided(&None, None, &None));
    }

    #[kramli_test_macros::test]
    fn update_check_url_defaults_when_override_is_unset_or_blank() {
        crate::test_env::with_env_vars(&[(KRAMLI_UPDATE_CHECK_URL_ENV, "  ")], || {
            assert_eq!(update_check_url(), UPDATE_CHECK_URL);
        });
        crate::test_env::with_env_vars(
            &[(KRAMLI_UPDATE_CHECK_URL_ENV, " http://updates.test/x ")],
            || {
                assert_eq!(update_check_url(), "http://updates.test/x");
            },
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn items_show_direct_get_uses_returned_tags_without_list_scan() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 5, "list_id": 7, "text": "Milk", "tags": ["fresh"]}).to_string(),
            json!([]).to_string(),
        ])
        .await;
        run_items_show(&api, true, 5)
            .await
            .expect("direct item should render");
        assert_eq!(
            requests.await.expect("server should finish"),
            vec![
                "GET /api/items/5 HTTP/1.1",
                "GET /api/items/5/comments HTTP/1.1",
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn done_and_update_keep_legacy_tag_fallback_only_when_tags_are_missing() {
        let (api, requests) = api_with_responses(vec![
            json!({"id": 9, "list_id": 7, "text": "Done", "tags": []}).to_string(),
            json!({"id": 9, "list_id": 7, "text": "Legacy"}).to_string(),
            json!([{"id": 9, "list_id": 7, "text": "Legacy", "tags": ["kept"]}]).to_string(),
            json!({"id": 10, "list_id": 7, "text": "Updated", "tags": ["new"]}).to_string(),
            json!({"id": 10, "list_id": 7, "text": "Legacy update"}).to_string(),
            json!([{"id": 10, "list_id": 7, "text": "Legacy update", "tags": ["kept"]}])
                .to_string(),
        ])
        .await;
        run_items_done(&api, true, 9)
            .await
            .expect("tags in done response need no read");
        run_items_done(&api, true, 9)
            .await
            .expect("legacy done response should recover tags");
        for id in [10, 10] {
            run_items_update(
                &api,
                true,
                ItemUpdateArgs {
                    id,
                    text: Some("Updated".to_string()),
                    due: None,
                    due_time: None,
                    planned: None,
                    planned_time: None,
                    reminder: None,
                    reminder_time: None,
                    reminder_days_before: None,
                    reminder_offsets: None,
                    travel_time_minutes: None,
                    priority: None,
                    tags: None,
                    notes: None,
                    assign: None,
                    color: None,
                    progress: None,
                    habit: None,
                    health_metric: None,
                    health_threshold: None,
                    health_workout_type: None,
                    clear_health_goal: false,
                    parent: None,
                    no_parent: false,
                },
            )
            .await
            .expect("update should preserve response tags");
        }
        assert_eq!(
            requests.await.expect("server should finish"),
            vec![
                "PATCH /api/items/9/done HTTP/1.1",
                "PATCH /api/items/9/done HTTP/1.1",
                "GET /api/lists/7/items HTTP/1.1",
                "PUT /api/items/10 HTTP/1.1",
                "PUT /api/items/10 HTTP/1.1",
                "GET /api/lists/7/items HTTP/1.1",
            ]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn run_items_show_reports_unknown_item_ids() {
        let (base_url, requests) = server_with_status(404, r#"{"error":"Item not found"}"#).await;
        let api = ApiClient::for_tests(&base_url);
        let error = run_items_show(&api, true, 404)
            .await
            .expect_err("unknown item must fail directly");
        assert!(error.contains("Item not found") || error.contains("404"));
        assert_eq!(
            requests.await.expect("server should finish"),
            vec!["GET /api/items/404 HTTP/1.1"]
        );
    }

    #[kramli_test_macros::test]
    fn error_helpers_name_the_failing_step() {
        assert_eq!(
            create_payload_shape_error(),
            "create payload must be an object"
        );
        let io_error = std::io::Error::other("stdin closed");
        assert!(batch_stdin_error(io_error).contains("stdin closed"));
    }

    #[kramli_test_macros::tokio_test]
    async fn run_search_reports_unparseable_search_responses() {
        for as_json in [true, false] {
            let (base_url, _requests) =
                server_with_base_url(vec![json!({"unexpected": 1}).to_string()]).await;
            let result = with_env_vars_async(
                &[
                    ("KRAMLI_URL", base_url.as_str()),
                    (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                ],
                || async { run_search("milk", as_json).await },
            )
            .await;
            assert!(result.is_err(), "as_json={as_json}");
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn run_search_human_output_lists_matching_lists() {
        let (base_url, _requests) = server_with_base_url(vec![json!({
            "lists": [{"id": 7, "name": "Groceries"}],
            "items": []
        })
        .to_string()])
        .await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_search("gro", false)
                    .await
                    .expect("search should print matching lists");
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_ping_reports_unreachable_servers() {
        with_env_vars_async(
            &[
                ("KRAMLI_URL", "http://127.0.0.1:1"),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                let error = run_ping(false)
                    .await
                    .expect_err("unreachable server must fail");
                assert!(!error.is_empty());
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn dispatchers_refuse_commands_that_belong_to_another_dispatcher() {
        let keys = Commands::Keys {
            action: KeyCmd::List,
        };
        assert!(run_session_command(keys, false).await.is_err());

        let parsed = <Cli as clap::Parser>::try_parse_from(["kramli", "items", "list", "7"])
            .expect("items list should parse");
        assert!(matches!(parsed.command, Some(Commands::Items { .. })));
        if let Some(Commands::Items { action }) = parsed.command {
            let api = ApiClient::for_tests("http://127.0.0.1:9");
            let error = run_items_mutate(&api, *action, false)
                .await
                .expect_err("query commands are not mutations");
            assert!(error.contains("query command"), "{error}");
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn login_prints_json_or_text_profile_depending_on_output_mode() {
        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (base_url, requests) =
            server_with_base_url(vec![profile.clone(), profile.clone(), profile]).await;
        let dir = std::env::temp_dir().join(format!(
            "kramli-cli-login-modes-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&dir).expect("config dir");
        let config_path = dir.join("config.json");
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (
                    "KRAMLI_CONFIG_PATH",
                    config_path.to_str().expect("utf-8 path"),
                ),
            ],
            || async {
                JSON_OUTPUT_ACTIVE
                    .scope(true, async {
                        run_login_with(
                            None,
                            || Ok("kramli_test".to_string()),
                            |_, _| Ok(()),
                            noop_delete,
                        )
                        .await
                        .expect("json login should succeed");
                    })
                    .await;
                run_login_with(
                    None,
                    || Ok("kramli_test".to_string()),
                    |_, _| Ok(()),
                    noop_delete,
                )
                .await
                .expect("text login should succeed");
                std::fs::write(dir.join("credentials.json"), "{}").expect("credentials file");
                run_login_with(
                    None,
                    || Ok("kramli_test".to_string()),
                    |_, _| Ok(()),
                    noop_delete,
                )
                .await
                .expect("login with a credentials file should succeed");
            },
        )
        .await;
        requests.await.expect("server should finish");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[kramli_test_macros::tokio_test]
    async fn status_labels_a_key_stored_in_the_credentials_file() {
        let profile = serde_json::to_string(&sample_profile(Some("en"))).unwrap();
        let (base_url, requests) =
            server_with_base_url(vec![profile.clone(), profile.clone()]).await;
        let dir = std::env::temp_dir().join(format!(
            "kramli-cli-status-file-key-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&dir).expect("config dir");
        let config_path = dir.join("config.json");
        let stored = json!({"v": 1, "url": base_url, "key": "kramli_file"}).to_string();
        std::fs::write(dir.join("credentials.json"), stored).expect("credentials file");
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, ""),
                (
                    "KRAMLI_CONFIG_PATH",
                    config_path.to_str().expect("utf-8 path"),
                ),
            ],
            || async {
                crate::config::set_test_keychain_api_key(Ok(None));
                let cfg = Config::load();
                assert!(cfg.api_key_from_file());
                assert!(!cfg.api_key_from_env());
                run_status(true)
                    .await
                    .expect("JSON status should identify the file key source");
                run_status(false)
                    .await
                    .expect("status should work with a file-stored key");
                crate::config::reset_test_keychain_api_key();
            },
        )
        .await;
        requests.await.expect("server should finish");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[kramli_test_macros::tokio_test]
    async fn assignee_filters_and_assign_previews_resolve_member_names() {
        let members =
            json!([{"user_id": 4, "display_name": "Ada", "kramli_id": "ada"}]).to_string();
        let (base_url, requests) = server_with_base_url(vec![members.clone(), members]).await;
        let api = ApiClient::for_tests(&base_url);
        let filter = ItemFilterArgs {
            assignee: Some("@ada".to_string()),
            ..ItemFilterArgs::default()
        }
        .into_filter(&api, 7)
        .await
        .expect("assignee should resolve");
        assert_eq!(filter.assignee, Some(4));

        let preview = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async { preview_assign_arg(Scope::List(7), Some("@ada".to_string())).await },
        )
        .await;
        assert_eq!(preview, Ok(Some("4".to_string())));
        requests.await.expect("server should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn resolving_names_for_an_item_without_a_list_reports_item_not_found() {
        let (base_url, requests) =
            server_with_base_url(vec![json!({"id": 5, "text": "Orphan"}).to_string()]).await;
        let api = ApiClient::for_tests(&base_url);
        let error = resolve_user_refs(&api, Scope::Item(5), &["ada".to_string()])
            .await
            .expect_err("an item without a list cannot resolve names");
        assert!(error.contains('5'), "{error}");
        requests.await.expect("server should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_batch_children_receive_the_dry_run_flag() {
        let batch_file = temp_batch_file("dry-run-child-flag", "status\n");
        let script = temp_batch_executable(
            "dry-run-child-flag-script",
            "#!/bin/sh\ncase \"$*\" in *--dry-run*) printf '{\"ok\":true}\\n';; *) printf 'missing flag\\n' >&2; exit 1;; esac\n",
        );
        with_env_vars_async(
            &[(KRAMLI_BATCH_EXECUTABLE_ENV, script.as_str())],
            || async {
                DRY_RUN_ACTIVE
                    .scope(true, async {
                        run_batch_json(&batch_file, false)
                            .await
                            .expect("child must be launched with --dry-run");
                    })
                    .await;
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn api_client_reports_unusable_credentials_with_their_own_error_code() {
        with_env_vars_async(
            &[
                (TEST_KRAMLI_API_KEY_ENV, ""),
                ("KRAMLI_URL", "https://other.example"),
            ],
            || async {
                crate::config::set_test_keychain_api_key(Ok(Some(
                    r#"{"v":1,"url":"https://kramli.de","key":"kramli_bound"}"#.to_string(),
                )));
                let cfg = Config::load();
                let message = ApiClient::new(&cfg)
                    .err()
                    .expect("mismatched server must be refused");
                let error = crate::error_report::json_error(&message);
                assert_eq!(error["error"]["code"], "credential_error");

                crate::config::set_test_keychain_api_key(Ok(None));
                let message = ApiClient::new(&cfg)
                    .err()
                    .expect("missing key must be refused");
                let error = crate::error_report::json_error(&message);
                assert_eq!(error["error"]["code"], "not_authenticated");
                crate::config::reset_test_keychain_api_key();
            },
        )
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn run_status_reports_credential_problems_in_json_and_text() {
        tokio::time::timeout(Duration::from_secs(20), async {
            with_env_vars_async(&[(TEST_KRAMLI_API_KEY_ENV, "")], || async {
                crate::config::set_test_keychain_api_key(Err("keychain unavailable".to_string()));
                run_status(true)
                    .await
                    .expect("json status should report the credential problem");
                run_status(false)
                    .await
                    .expect("text status should report the credential problem");
                crate::config::reset_test_keychain_api_key();
            })
            .await;
        })
        .await
        .expect("credential problem status test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_login_with_removes_the_stored_key_when_the_client_cannot_be_built() {
        let config_root = std::env::temp_dir().join(format!(
            "kramli-cli-login-insecure-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        std::fs::create_dir_all(&config_root).expect("temp config root should exist");
        let root = config_root
            .to_str()
            .expect("temp config root should be valid utf-8")
            .to_string();
        let delete_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let delete_flag = delete_called.clone();
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            with_env_vars_async(
                &[
                    ("HOME", root.as_str()),
                    ("XDG_CONFIG_HOME", root.as_str()),
                    ("KRAMLI_URL", "http://insecure.example"),
                    (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                ],
                || async {
                    run_login_with(
                        None,
                        || Ok("kramli_test".to_string()),
                        |_, _| Ok(()),
                        move |_| {
                            delete_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                            Ok(())
                        },
                    )
                    .await
                },
            )
            .await
        })
        .await
        .expect("insecure login test should finish within 20s");
        assert!(result.is_err());
        assert!(delete_called.load(std::sync::atomic::Ordering::SeqCst));
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[kramli_test_macros::tokio_test]
    async fn run_status_json_reports_logged_out_state_without_profile() {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            with_env_vars_async(&[(TEST_KRAMLI_API_KEY_ENV, "")], || async {
                run_status(true)
                    .await
                    .expect("json status should succeed when logged out");
            })
            .await;
        })
        .await;
        result.expect("logged out json status test should finish within 20s");
    }

    #[kramli_test_macros::tokio_test]
    async fn run_security_status_human_output_omits_factors_when_absent() {
        let (base_url, requests) = server_with_base_url(vec![json!({
            "security_email_login_alerts": true
        })
        .to_string()])
        .await;
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            with_env_vars_async(
                &[
                    ("KRAMLI_URL", base_url.as_str()),
                    (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                ],
                || async {
                    run_security(SecurityCmd::Status, false)
                        .await
                        .expect("security status should omit factors when absent");
                },
            )
            .await;
        })
        .await;
        result.expect("security without factors test should finish within 20s");
        assert_eq!(
            requests.await.expect("test server should finish"),
            vec!["GET /api/security HTTP/1.1"]
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn run_status_json_embeds_profile_lang_metadata() {
        let profile = serde_json::to_string(&sample_profile(Some("fr-CA"))).unwrap();
        let (base_url, requests) = server_with_base_url(vec![profile]).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_status(true)
                    .await
                    .expect("json status should include localized profile metadata");
            },
        )
        .await;
        assert_eq!(
            requests.await.expect("test server should finish"),
            vec!["GET /api/profile HTTP/1.1"]
        );
    }

    #[cfg(unix)]
    #[kramli_test_macros::test]
    fn read_batch_stdin_content_reads_eof_without_test_override() {
        use std::os::unix::io::AsRawFd;

        extern "C" {
            fn dup(oldfd: i32) -> i32;
            fn dup2(oldfd: i32, newfd: i32) -> i32;
            fn close(fd: i32) -> i32;
        }

        crate::test_env::with_env_lock(|| {
            std::env::remove_var(KRAMLI_TEST_BATCH_STDIN_ENV);
            std::env::set_var(KRAMLI_TEST_API_KEY_PROMPT_ENV, "   ");
            assert!(prompt_api_key().is_err());
            std::env::remove_var(KRAMLI_TEST_API_KEY_PROMPT_ENV);

            let (read_end, write_end) = std::io::pipe().expect("pipe should open");
            drop(write_end);

            let saved = unsafe { dup(0) };
            assert!(saved >= 0);
            let read_fd = read_end.as_raw_fd();
            assert_eq!(unsafe { dup2(read_fd, 0) }, 0);
            drop(read_end);

            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime should build");
            let content = runtime
                .block_on(read_batch_stdin_content())
                .expect("eof stdin read should succeed");
            assert!(content.is_empty());

            assert_eq!(unsafe { dup2(saved, 0) }, 0);
            unsafe {
                close(saved);
            }
        });
    }

    #[kramli_test_macros::test]
    fn page_items_applies_offset_before_limit() {
        let mut items = vec![1, 2, 3, 4, 5];
        page_items(&mut items, Some(1), Some(2));
        assert_eq!(items, vec![2, 3]);
        let mut items = vec![1, 2, 3];
        page_items(&mut items, Some(10), None);
        assert!(items.is_empty());
        let mut items = vec![1, 2, 3];
        page_items(&mut items, None, Some(2));
        assert_eq!(items, vec![1, 2]);
    }

    #[kramli_test_macros::test]
    fn reorder_target_requires_exactly_one_position() {
        assert_eq!(
            reorder_target(Some(4), None, None),
            Ok(ReorderTarget::Before(4))
        );
        assert_eq!(
            reorder_target(None, Some(4), None),
            Ok(ReorderTarget::After(4))
        );
        assert_eq!(
            reorder_target(None, None, Some(0)),
            Ok(ReorderTarget::Index(0))
        );
        assert!(reorder_target(None, None, None).is_err());
        assert!(reorder_target(Some(1), Some(2), None).is_err());
        assert!(reorder_target(None, None, Some(-1)).is_err());
    }

    #[kramli_test_macros::test]
    fn items_reorder_parses_one_target_and_rejects_none_or_many() {
        let cli = Cli::try_parse_from(["kramli", "items", "reorder", "5", "--after", "9"])
            .expect("reorder with a single target should parse");
        assert!(matches!(
            cli.command,
            Some(Commands::Items { action }) if matches!(
                *action,
                ItemCmd::Reorder { id: 5, after: Some(9), before: None, index: None }
            )
        ));
        assert!(Cli::try_parse_from(["kramli", "items", "reorder", "5"]).is_err());
        assert!(Cli::try_parse_from([
            "kramli", "items", "reorder", "5", "--before", "1", "--index", "0"
        ])
        .is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn items_reorder_dry_run_previews_put_without_sending_it() {
        let responses = vec![json!({
            "id": 5, "list_id": 7, "text": "Child", "parent_item_id": 3
        })
        .to_string()];
        let (base_url, requests) = server_with_base_url(responses).await;
        let previewed = with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                dry_run_requests_for_command(&Commands::Items {
                    action: Box::new(ItemCmd::Reorder {
                        id: 5,
                        before: None,
                        after: Some(9),
                        index: None,
                    }),
                })
                .await
                .expect("preview should resolve")
                .expect("reorder has a preview")
            },
        )
        .await;
        assert_eq!(requests.await.unwrap(), vec!["GET /api/items/5 HTTP/1.1"]);
        assert_eq!(previewed.len(), 1);
        assert_eq!(previewed[0].method, "PUT");
        assert_eq!(previewed[0].path, "/api/lists/7/reorder");
        assert_eq!(
            previewed[0].body,
            Some(json!({"item_id": 5, "parent_item_id": 3, "after_id": 9}))
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn items_reorder_puts_the_target_for_the_items_parent() {
        let responses = vec![
            json!({"id": 5, "list_id": 7, "text": "Child", "parent_item_id": 3}).to_string(),
            json!({"ok": true}).to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (TEST_KRAMLI_AUTO_HANDOFF_ENV, "0"),
            ],
            || async {
                run_items(
                    ItemCmd::Reorder {
                        id: 5,
                        before: Some(8),
                        after: None,
                        index: None,
                    },
                    true,
                )
                .await
                .expect("reorder should succeed");
            },
        )
        .await;
        let requests = requests.await.unwrap();
        assert_eq!(requests[0], "GET /api/items/5 HTTP/1.1");
        assert_eq!(requests[1], "PUT /api/lists/7/reorder HTTP/1.1");
    }

    #[kramli_test_macros::test]
    fn reorder_request_requires_the_item_to_know_its_list() {
        let item = ListItem {
            id: 5,
            list_id: None,
            parent_item_id: Some(3),
            ..serde_json::from_value(json!({"id": 5, "text": "Loose"})).unwrap()
        };
        assert!(reorder_request(&item, ReorderTarget::Index(0)).is_err());
        let item = ListItem {
            list_id: Some(7),
            ..item
        };
        let (path, body) = reorder_request(&item, ReorderTarget::Before(9)).unwrap();
        assert_eq!(path, "/lists/7/reorder");
        assert_eq!(
            body,
            json!({"item_id": 5, "parent_item_id": 3, "before_id": 9})
        );
        let (_, body) = reorder_request(&item, ReorderTarget::Index(2)).unwrap();
        assert_eq!(body["index"], 2);
    }

    #[kramli_test_macros::test]
    fn reorder_preview_is_never_built_without_resolving_the_item() {
        let error = dry_run_requests_for_item_cmd(&ItemCmd::Reorder {
            id: 5,
            before: Some(1),
            after: None,
            index: None,
        })
        .expect_err("an unresolved reorder must not produce a request");
        assert!(error.contains("reorder"));
    }

    #[kramli_test_macros::tokio_test]
    async fn items_reorder_human_output_confirms_the_move() {
        let responses = vec![
            json!({"id": 5, "list_id": 7, "text": "Child"}).to_string(),
            json!({"ok": true}).to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
                (TEST_KRAMLI_AUTO_HANDOFF_ENV, "0"),
            ],
            || async {
                run_items(
                    ItemCmd::Reorder {
                        id: 5,
                        before: None,
                        after: None,
                        index: Some(0),
                    },
                    false,
                )
                .await
                .expect("human reorder should succeed");
            },
        )
        .await;
        assert_eq!(requests.await.unwrap().len(), 2);
    }

    #[kramli_test_macros::test]
    fn habit_and_health_fields_reject_clearing_a_goal_while_setting_one() {
        let mut body = serde_json::Map::new();
        let error = apply_habit_and_health_fields(
            &mut body,
            None,
            Some("steps".to_string()),
            Some(1000.0),
            None,
            true,
        )
        .expect_err("setting and clearing a goal together must fail");
        assert_eq!(error, tr("cli-health-clear-conflict"));
    }

    #[kramli_test_macros::tokio_test]
    async fn folders_list_human_output_prints_each_folder() {
        let responses = vec![json!([
            {"id": 3, "name": "Home", "icon": "bi-house"},
            {"id": 4, "name": "Work", "parent_id": 3}
        ])
        .to_string()];
        let (base_url, requests) = server_with_base_url(responses).await;
        with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                (TEST_KRAMLI_API_KEY_ENV, "kramli_test"),
            ],
            || async {
                run_folders(FolderCmd::List, false)
                    .await
                    .expect("human folder list should succeed");
            },
        )
        .await;
        assert_eq!(requests.await.unwrap(), vec!["GET /api/folders HTTP/1.1"]);
    }
}

#[derive(Subcommand, Clone)]
/// Item management subcommands.
pub(crate) enum ItemCmd {
    /// List all items in a list
    #[command(alias = "ls")]
    List {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
        /// Show only open (not done) items
        #[arg(long, conflicts_with = "completed")]
        open: bool,
        /// Show only completed items
        #[arg(long, conflicts_with = "open")]
        completed: bool,
        /// Filter by custom state
        #[arg(long)]
        state: Option<String>,
        /// Filter by title or notes text (case-insensitive)
        #[arg(long)]
        contains: Option<String>,
        /// Sort by creation date (newest first)
        #[arg(long, conflicts_with = "oldest")]
        newest: bool,
        /// Sort by creation date (oldest first)
        #[arg(long, conflicts_with = "newest")]
        oldest: bool,
        /// Skip this many items after filtering/sorting (use with --limit to page)
        #[arg(long)]
        offset: Option<usize>,
        /// Limit number of returned items after filtering/sorting
        #[arg(long)]
        limit: Option<usize>,
        #[command(flatten)]
        filters: ItemFilterArgs,
    },
    /// Show item details (notes, images, comments)
    Show { id: i64 },
    /// Add a new item
    Add {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
        text: String,
        /// Due date (ISO like 2026-12-31 or localized text such as "morgen")
        #[arg(short, long)]
        due: Option<String>,
        #[arg(long)]
        due_time: Option<String>,
        /// Planned date (ISO like 2026-12-31 or localized text)
        #[arg(long, alias = "planned-date")]
        planned: Option<String>,
        #[arg(long)]
        planned_time: Option<String>,
        #[arg(long)]
        reminder: Option<bool>,
        #[arg(long)]
        reminder_time: Option<String>,
        #[arg(long)]
        reminder_days_before: Option<i64>,
        #[arg(long, value_delimiter = ',')]
        reminder_offsets: Option<Vec<i64>>,
        /// Travel time in minutes (independent from reminders)
        #[arg(long, alias = "travel-time", alias = "wegzeit")]
        travel_time_minutes: Option<i64>,
        /// Priority: high, medium, low (update: none clears it)
        #[arg(short, long, value_parser = parse_priority)]
        priority: Option<String>,
        #[arg(short, long)]
        tags: Option<String>,
        #[arg(short, long)]
        notes: Option<String>,
        #[arg(long)]
        parent: Option<i64>,
        /// Assign user IDs (comma-separated)
        #[arg(short, long)]
        assign: Option<String>,
        /// Item color (hex, e.g. #ff4d4f)
        #[arg(long)]
        color: Option<String>,
        /// Item state (e.g. "In Progress", "Review")
        #[arg(long, alias = "state")]
        progress: Option<String>,
        /// Mark as habit (streak tracking; implies a daily repeat if none set)
        #[arg(long)]
        habit: Option<bool>,
        /// Health metric (steps, exercise_minutes, workout, …)
        #[arg(long)]
        health_metric: Option<String>,
        /// Health goal threshold for the metric
        #[arg(long)]
        health_threshold: Option<f64>,
        /// Workout type when --health-metric workout
        #[arg(long)]
        health_workout_type: Option<String>,
    },
    /// Update an item
    Update {
        id: i64,
        #[arg(short, long)]
        text: Option<String>,
        /// Due date (ISO like 2026-12-31 or localized text such as "morgen")
        #[arg(short, long)]
        due: Option<String>,
        #[arg(long)]
        due_time: Option<String>,
        /// Planned date (ISO like 2026-12-31 or localized text)
        #[arg(long, alias = "planned-date")]
        planned: Option<String>,
        #[arg(long)]
        planned_time: Option<String>,
        #[arg(long)]
        reminder: Option<bool>,
        #[arg(long)]
        reminder_time: Option<String>,
        #[arg(long)]
        reminder_days_before: Option<i64>,
        #[arg(long, value_delimiter = ',')]
        reminder_offsets: Option<Vec<i64>>,
        /// Travel time in minutes (independent from reminders)
        #[arg(long, alias = "travel-time", alias = "wegzeit")]
        travel_time_minutes: Option<i64>,
        /// Priority: high, medium, low (none clears it)
        #[arg(short, long, value_parser = parse_priority)]
        priority: Option<String>,
        #[arg(long)]
        tags: Option<String>,
        #[arg(short, long)]
        notes: Option<String>,
        /// Assign user IDs (comma-separated)
        #[arg(short, long)]
        assign: Option<String>,
        /// Item color (hex)
        #[arg(long)]
        color: Option<String>,
        /// Item state (e.g. "In Progress", "Review")
        #[arg(long, alias = "state")]
        progress: Option<String>,
        /// Mark as habit (streak tracking; implies a daily repeat if none set)
        #[arg(long)]
        habit: Option<bool>,
        /// Health metric (steps, exercise_minutes, workout, …)
        #[arg(long)]
        health_metric: Option<String>,
        /// Health goal threshold for the metric
        #[arg(long)]
        health_threshold: Option<f64>,
        /// Workout type when --health-metric workout
        #[arg(long)]
        health_workout_type: Option<String>,
        /// Clear any Health goal on the item
        #[arg(long)]
        clear_health_goal: bool,
        /// Move the item under this parent item (same list)
        #[arg(long, conflicts_with = "no_parent")]
        parent: Option<i64>,
        /// Move the item back to the top level
        #[arg(long)]
        no_parent: bool,
    },
    /// Move an item among its siblings
    #[command(group = clap::ArgGroup::new("target").required(true).multiple(false).args(["before", "after", "index"]))]
    Reorder {
        id: i64,
        /// Place the item directly before this sibling item ID
        #[arg(long)]
        before: Option<i64>,
        /// Place the item directly after this sibling item ID
        #[arg(long)]
        after: Option<i64>,
        /// Place the item at this 0-based position among its siblings
        #[arg(long)]
        index: Option<i64>,
    },
    /// Toggle an item between done and not done
    #[command(alias = "check")]
    Done { id: i64 },
    /// Add or remove your vote on an item
    #[command(alias = "upvote")]
    Vote { id: i64 },
    /// Delete an item
    #[command(alias = "rm")]
    Delete { id: i64 },
    /// Show only completed items
    #[command(name = "done-list")]
    DoneList {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
    },
    /// Add a comment to an item
    Comment { id: i64, text: String },
    /// Delete one of your comments (list admins can delete any comment)
    #[command(name = "comment-delete")]
    CommentDelete { id: i64, comment_id: i64 },
    /// Upload one or more image attachments to an item
    #[command(alias = "upload")]
    Attach {
        id: i64,
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(long)]
        sensitive: bool,
    },
    /// Mark all items as done
    #[command(name = "check-all")]
    CheckAll {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
    },
    /// Delete all completed items
    #[command(name = "clear-done")]
    ClearDone {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
    },
}

#[derive(Subcommand)]
/// Folder management subcommands.
pub(crate) enum FolderCmd {
    #[command(alias = "ls")]
    List,
    Create {
        name: String,
        #[arg(short, long)]
        icon: Option<String>,
        #[arg(short, long)]
        color: Option<String>,
        /// Parent folder ID for nested folders
        #[arg(short, long)]
        parent: Option<i64>,
    },
    Update {
        id: i64,
        #[arg(short, long)]
        name: Option<String>,
        #[arg(short, long)]
        icon: Option<String>,
        #[arg(short, long)]
        color: Option<String>,
        /// Parent folder ID (omit to leave unchanged)
        #[arg(short, long)]
        parent: Option<i64>,
    },
    #[command(alias = "rm")]
    Delete { id: i64 },
}

#[derive(Subcommand)]
/// Sharing and membership subcommands.
pub(crate) enum MemberCmd {
    #[command(alias = "ls")]
    List {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
    },
    Invite {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
        email: String,
        #[arg(short, long, default_value = "editor")]
        role: String,
    },
    Remove {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
        user_id: i64,
    },
    Role {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
        user_id: i64,
        role: String,
    },
    /// Create a reusable invite link
    #[command(name = "invite-link")]
    InviteLink {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
    },
    /// Revoke public share link
    Unshare {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
    },
    Leave {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
    },
}

#[derive(Subcommand)]
/// API key management subcommands.
pub(crate) enum KeyCmd {
    /// List API keys
    #[command(alias = "ls")]
    List,
    /// Create a new API key
    Create {
        /// Human-readable key name
        name: String,
        /// Scopes (comma-separated). Available: lists:read, lists:write,
        /// folders:read, folders:write, sharing, profile:read, profile:write,
        /// search, all
        #[arg(short, long, default_value = "all")]
        scopes: String,
    },
    /// Revoke an API key
    Revoke { key_id: i64 },
}

#[derive(Subcommand)]
/// Account security subcommands.
pub(crate) enum SecurityCmd {
    /// Login alert emails preference
    Status,
    /// Confirm an unusual login (token from email/security notice)
    Ack {
        /// Signed ack token (or set KRAMLI_ACK_TOKEN)
        token: Option<String>,
    },
}

#[derive(Subcommand)]
/// Local privacy preference subcommands.
pub(crate) enum PrivacyCmd {
    /// Reset the telemetry preference so Kramli asks again
    Reset,
}

#[derive(Subcommand)]
/// Cross-device handoff subcommands.
pub(crate) enum HandoffCmd {
    /// Mark a list as currently viewed on this device
    Viewing {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
        #[arg(long)]
        list_name: Option<String>,
        #[arg(long)]
        device: Option<String>,
    },
    /// Ask another device to continue with this list
    Continue {
        #[arg(value_parser = resolve_list_reference)]
        list_id: i64,
        #[arg(long)]
        list_name: Option<String>,
        #[arg(long)]
        device: Option<String>,
    },
    /// Clear current handoff state
    Clear,
}

#[derive(Subcommand)]
/// Invite-link subcommands.
pub(crate) enum InviteCmd {
    /// Inspect an invite without accepting it
    Inspect { link: String },
    /// Accept an invite after explicit confirmation
    Accept {
        link: String,
        /// Confirm acceptance in non-interactive use
        #[arg(long)]
        confirm: bool,
    },
}

// ─── Dispatch ───

/// Execute a parsed CLI invocation.
pub(crate) async fn run(cli: Cli) -> Result<(), String> {
    let command_label = if cli.interactive {
        "interactive"
    } else {
        cli.command.as_ref().map_or("missing", command_trace_name)
    };
    let mode_label = if cli.interactive {
        "interactive"
    } else if cli.json {
        "json"
    } else {
        "human"
    };
    let transaction = telemetry::TraceTransaction::start("cli.command", "cli.command");
    transaction.set_tag("command", command_label);
    transaction.set_tag("mode", mode_label);
    transaction.set_data_i64(
        "cli.has_command",
        if cli.command.is_some() || cli.interactive {
            1
        } else {
            0
        },
    );

    let result = run_inner(cli).await;
    transaction.set_tag("outcome", if result.is_ok() { "ok" } else { "error" });
    if result.is_err() {
        transaction.set_tag("error.category", "command_error");
    }
    transaction.finish(result.is_ok() || !telemetry::should_capture_command_error(""));
    result
}

async fn run_inner(cli: Cli) -> Result<(), String> {
    // Honour NO_COLOR convention (https://no-color.org/)
    if std::env::var(NO_COLOR_ENV).is_ok() || cli.json {
        set_override(false);
    }

    if cli.interactive {
        if cli.json {
            return Err(tr("cli-interactive-json-conflict"));
        }
        if cli.dry_run {
            return Err(tr("cli-dry-run-unsupported-interactive"));
        }
        if cli.command.is_some() {
            return Err(tr("cli-interactive-subcommand-conflict"));
        }
        return run_tui_command().await;
    }

    let should_auto_update_check = cli
        .command
        .as_ref()
        .is_some_and(command_supports_auto_update_check)
        && !cli.json
        && !cli.dry_run;

    let Some(command) = cli.command else {
        let mut cmd = Cli::command();
        cmd.print_help().map_err(|error| error.to_string())?;
        println!();
        return Ok(());
    };

    if !cli.dry_run && !dry_run_active() {
        maybe_apply_profile_locale(Some(&command)).await;
    }

    let context = CommandContext {
        as_json: cli.json,
        dry_run: cli.dry_run || dry_run_active(),
    };
    let result = run_command_with_context(command, context).await;
    if result.is_ok() && should_auto_update_check {
        maybe_auto_update_notice().await;
    }
    result
}

fn command_trace_name(command: &Commands) -> &'static str {
    match command {
        Commands::Login { .. } => "login",
        Commands::Logout => "logout",
        Commands::Status => "status",
        Commands::Profile => "profile",
        Commands::Ping => "ping",
        Commands::Config => "config",
        Commands::UpdateCheck => "update_check",
        Commands::Mcp => "mcp",
        _ => resource_command_trace_name(command),
    }
}

fn resource_command_trace_name(command: &Commands) -> &'static str {
    match command {
        Commands::Lists { .. } => "lists",
        Commands::Items { .. } => "items",
        Commands::Folders { .. } => "folders",
        Commands::Members { .. } => "members",
        Commands::Keys { .. } => "keys",
        Commands::Search { .. } => "search",
        Commands::Activity { .. } => "activity",
        Commands::Calendar { .. } => "calendar",
        Commands::Time { .. } => "time",
        Commands::Invite { .. } => "invite",
        Commands::Undo { .. } => "undo",
        Commands::Redo { .. } => "redo",
        Commands::Security { .. } => "security",
        Commands::AcceptTerms { .. } => "accept_terms",
        Commands::Handoff { .. } => "handoff",
        Commands::Privacy { .. } => "privacy",
        Commands::Batch { .. } => "batch",
        Commands::Completions { .. } => "completions",
        _ => unreachable!("top-level commands are handled by command_trace_name"),
    }
}

#[derive(Clone, Copy)]
struct CommandContext {
    as_json: bool,
    dry_run: bool,
}

tokio::task_local! {
    static DRY_RUN_ACTIVE: bool;
    static JSON_OUTPUT_ACTIVE: bool;
}

fn json_output_active() -> bool {
    JSON_OUTPUT_ACTIVE
        .try_with(|active| *active)
        .unwrap_or(false)
}

/// Print a machine-readable success object (`--json`) or the human `✓` line.
fn action_result_json(action: &str, fields: &Value) -> Value {
    let mut out = json!({"ok": true, "action": action});
    if let (Some(target), Some(extra)) = (out.as_object_mut(), fields.as_object()) {
        target.extend(extra.clone());
    }
    out
}

fn print_action_result(as_json: bool, action: &str, fields: Value, human: String) {
    if as_json {
        let out = action_result_json(action, &fields);
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    } else {
        println!("{} {}", "✓".green(), human);
    }
}

/// True while the current command (or a batch line it spawned) runs under `--dry-run`.
pub(crate) fn dry_run_active() -> bool {
    DRY_RUN_ACTIVE.try_with(|active| *active).unwrap_or(false)
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct DryRunRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) body: Option<Value>,
}

#[cfg(test)]
async fn run_command(command: Commands, as_json: bool) -> Result<(), String> {
    run_command_with_context(
        command,
        CommandContext {
            as_json,
            dry_run: false,
        },
    )
    .await
}

async fn run_command_with_context(
    command: Commands,
    context: CommandContext,
) -> Result<(), String> {
    JSON_OUTPUT_ACTIVE
        .scope(
            context.as_json,
            DRY_RUN_ACTIVE.scope(context.dry_run, run_command_scoped(command, context)),
        )
        .await
}

/// Print the dry-run preview when one applies; returns true when the command is fully handled.
async fn try_dry_run_preview(command: &Commands, context: CommandContext) -> Result<bool, String> {
    if !context.dry_run {
        return Ok(false);
    }
    // Batches expand to arbitrary child commands. Classify each child rather
    // than treating the container itself as a previewable mutation.
    if matches!(command, Commands::Batch { .. }) {
        return Ok(false);
    }
    if matches!(command, Commands::Mcp) {
        return Err(tr("cli-dry-run-unsupported-mcp"));
    }
    let Some(requests) = dry_run_requests_for_command(command).await? else {
        if command_is_mutating(command) {
            return Err(tr("cli-dry-run-unsupported-command"));
        }
        return Ok(false);
    };
    print_dry_run_preview(command_trace_name(command), &requests, context.as_json);
    Ok(true)
}

/// Classify commands independently from preview support so dry-run never
/// falls through to an unknown or future mutation.
fn command_is_mutating(command: &Commands) -> bool {
    match command {
        Commands::Lists { action } => !matches!(
            action,
            ListCmd::List | ListCmd::Resolve { .. } | ListCmd::Show { .. }
        ),
        Commands::Items { action } => !matches!(
            **action,
            ItemCmd::List { .. } | ItemCmd::Show { .. } | ItemCmd::DoneList { .. }
        ),
        Commands::Folders { action } => !matches!(action, FolderCmd::List),
        Commands::Members { action } => !matches!(action, MemberCmd::List { .. }),
        Commands::Keys { action } => !matches!(action, KeyCmd::List),
        Commands::Invite { action } => matches!(action, InviteCmd::Accept { .. }),
        Commands::Security { action } => matches!(action, SecurityCmd::Ack { .. }),
        Commands::Login { .. }
        | Commands::Logout
        | Commands::Undo { .. }
        | Commands::Redo { .. }
        | Commands::AcceptTerms { .. }
        | Commands::Handoff { .. }
        | Commands::UpdateCheck
        | Commands::Privacy { .. }
        | Commands::Mcp
        | Commands::Batch { .. } => true,
        Commands::Calendar { action } => !matches!(
            action,
            crate::calendar::CalendarCmd::Range { .. }
                | crate::calendar::CalendarCmd::Sources
                | crate::calendar::CalendarCmd::Feeds {
                    action: crate::calendar::CalendarFeedCmd::List,
                }
        ),
        Commands::Time { action } => !matches!(
            action,
            crate::time_tracking::TimeCmd::Sessions { .. }
                | crate::time_tracking::TimeCmd::Item { .. }
                | crate::time_tracking::TimeCmd::Active
                | crate::time_tracking::TimeCmd::Settings { .. }
                | crate::time_tracking::TimeCmd::Suggestions { .. }
        ),
        Commands::Status
        | Commands::Search { .. }
        | Commands::Activity { .. }
        | Commands::Profile
        | Commands::Ping
        | Commands::Config
        | Commands::Completions { .. } => false,
    }
}

async fn run_command_scoped(command: Commands, context: CommandContext) -> Result<(), String> {
    if try_dry_run_preview(&command, context).await? {
        return Ok(());
    }
    match run_resource_command(command, context.as_json).await? {
        None => Ok(()),
        Some(other) => run_session_command(other, context.as_json).await,
    }
}

/// Commands on lists, items, folders, members and keys. Returns `Ok(Some(command))`
/// when the command belongs to `run_session_command` instead.
async fn run_resource_command(
    command: Commands,
    as_json: bool,
) -> Result<Option<Commands>, String> {
    match command {
        Commands::Lists { action } => run_lists(action, as_json).await,
        Commands::Items { action } => run_items(*action, as_json).await,
        Commands::Folders { action } => run_folders(action, as_json).await,
        Commands::Members { action } => run_members(action, as_json).await,
        Commands::Keys { action } => run_keys(action, as_json).await,
        Commands::Search { query } => run_search(&query, as_json).await,
        Commands::Activity {
            list_id,
            limit,
            before,
            all,
        } => {
            run_activity(
                ActivityArgs {
                    list_id,
                    limit,
                    before,
                    all,
                },
                as_json,
            )
            .await
        }
        Commands::Calendar { action } => crate::calendar::run_calendar(action, as_json).await,
        Commands::Time { action } => crate::time_tracking::run_time(action, as_json).await,
        Commands::Invite { action } => run_invite(action, as_json).await,
        Commands::Undo { list_id } => run_undo(list_id).await,
        Commands::Redo { list_id } => run_redo(list_id).await,
        other => return Ok(Some(other)),
    }?;
    Ok(None)
}

/// Account, session, tooling and batch commands.
async fn run_session_command(command: Commands, as_json: bool) -> Result<(), String> {
    match command {
        Commands::Login { url } => run_login_command(url).await,
        Commands::Logout => run_logout_command(),
        Commands::Status => run_status(as_json).await,
        Commands::Profile => run_profile(as_json).await,
        Commands::Security { action } => run_security(action, as_json).await,
        Commands::AcceptTerms { docs } => run_accept_terms(docs, as_json).await,
        Commands::Handoff { action } => run_handoff(action, as_json).await,
        Commands::Ping => run_ping(as_json).await,
        Commands::Config => run_config(as_json),
        Commands::UpdateCheck => run_update_check_command(as_json).await,
        Commands::Privacy { action } => run_privacy_command(action, as_json),
        Commands::Mcp => run_mcp_command().await,
        Commands::Batch { file, keep_going } => run_batch(&file, keep_going, as_json).await,
        Commands::Completions { shell } => {
            write_shell_completions(shell);
            Ok(())
        }
        Commands::Lists { .. }
        | Commands::Items { .. }
        | Commands::Folders { .. }
        | Commands::Members { .. }
        | Commands::Keys { .. }
        | Commands::Search { .. }
        | Commands::Activity { .. }
        | Commands::Calendar { .. }
        | Commands::Time { .. }
        | Commands::Invite { .. }
        | Commands::Undo { .. }
        | Commands::Redo { .. } => {
            Err("resource command routed to the session dispatcher".to_string())
        }
    }
}

fn write_shell_completions(shell: Shell) {
    // `source <(kramli completions zsh)` closes the pipe as soon as the shell
    // finishes reading. clap_complete writes straight to stdout and panics on
    // SIGPIPE, which aborts the script before compdef runs.
    let mut script = Vec::new();
    let mut cmd = Cli::command();
    generate(shell, &mut cmd, "kramli", &mut script);
    let mut stdout = std::io::stdout();
    let _ = std::io::Write::write_all(&mut stdout, &script);
    let _ = std::io::Write::flush(&mut stdout);
}

fn print_dry_run_preview(command: &str, requests: &[DryRunRequest], as_json: bool) {
    if as_json {
        let payload = json!({
            "dry_run": true,
            "command": command,
            "requests": requests,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        return;
    }

    println!("{} dry-run ({command})", "!".yellow());
    for request in requests {
        println!("  {} {}", request.method.bold(), request.path);
        if let Some(body) = &request.body {
            println!(
                "    {}",
                serde_json::to_string_pretty(body).unwrap_or_else(|_| body.to_string())
            );
        }
    }
}

fn dry_run_request(method: &str, path: impl Into<String>, body: Option<Value>) -> DryRunRequest {
    DryRunRequest {
        method: method.to_string(),
        path: path.into(),
        body,
    }
}

async fn dry_run_requests_for_item_command(
    action: &ItemCmd,
) -> Result<Option<Vec<DryRunRequest>>, String> {
    let mut resolved = action.clone();
    match &mut resolved {
        ItemCmd::Add {
            list_id, assign, ..
        } => {
            *assign = preview_assign_arg(Scope::List(*list_id), assign.take()).await?;
        }
        ItemCmd::Update { id, assign, .. } => {
            *assign = preview_assign_arg(Scope::Item(*id), assign.take()).await?;
        }
        ItemCmd::Reorder {
            id,
            before,
            after,
            index,
        } => {
            let target = reorder_target(*before, *after, *index)?;
            let item: ListItem = get_api()?.get(&format!("/items/{id}")).await?;
            let (path, body) = reorder_request(&item, target)?;
            return Ok(Some(vec![dry_run_request(
                "PUT",
                format!("/api{path}"),
                Some(body),
            )]));
        }
        _ => {}
    }
    dry_run_requests_for_item_cmd(&resolved)
}

/// Encode query values exactly as reqwest's request builder does. The returned
/// path remains relative so it cannot trigger URL resolution or a connection.
pub(crate) fn dry_run_query_path(path: &str, query: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse("http://dry-run.invalid")
        .expect("the static dry-run base URL should be valid");
    url.set_path(path);
    url.query_pairs_mut().extend_pairs(query.iter().copied());
    url.query()
        .map_or_else(|| path.to_string(), |query| format!("{path}?{query}"))
}

async fn dry_run_requests_for_command(
    command: &Commands,
) -> Result<Option<Vec<DryRunRequest>>, String> {
    match command {
        Commands::Lists { action } => dry_run_requests_for_list_cmd(action).await,
        Commands::Items { action } => dry_run_requests_for_item_command(action).await,
        Commands::Folders { action } => dry_run_requests_for_folder_cmd(action),
        Commands::Members { action } => Ok(dry_run_requests_for_member_cmd(action)),
        Commands::Keys { action } => Ok(dry_run_requests_for_key_cmd(action)),
        Commands::Search { query } => {
            if query.trim().is_empty() {
                return Err(tr_args(
                    "mcp-required-argument",
                    &[("name", "query".to_string())],
                ));
            }
            Ok(Some(vec![dry_run_request(
                "GET",
                dry_run_query_path("/api/search", &[("q", query)]),
                None,
            )]))
        }
        Commands::Activity {
            list_id,
            limit,
            before,
            all,
        } => Ok(Some(vec![activity_dry_run_request(ActivityArgs {
            list_id: *list_id,
            limit: *limit,
            before: *before,
            all: *all,
        })?])),
        Commands::Calendar { action } => {
            let requests = crate::calendar::calendar_dry_run(action)?.map(|requests| {
                requests
                    .into_iter()
                    .map(|request| dry_run_request(request.method, request.path, request.body))
                    .collect::<Vec<_>>()
            });
            Ok(requests)
        }
        Commands::Time { action } => Ok(Some(crate::time_tracking::time_dry_run(
            action,
            dry_run_request,
        )?)),
        Commands::Undo { list_id } => Ok(Some(vec![dry_run_request(
            "POST",
            format!("/api/lists/{list_id}/undo"),
            Some(empty_json_object()),
        )])),
        Commands::Redo { list_id } => Ok(Some(vec![dry_run_request(
            "POST",
            format!("/api/lists/{list_id}/redo"),
            Some(empty_json_object()),
        )])),
        Commands::Security {
            action: SecurityCmd::Ack { token },
        } => {
            let token = resolve_ack_token(token.as_deref())?;
            Ok(Some(vec![dry_run_request(
                "POST",
                "/api/security/login-ack",
                Some(json!({ "token": token })),
            )]))
        }
        Commands::AcceptTerms { docs } => {
            let body = build_accept_terms_body(docs.clone())?;
            Ok(Some(vec![dry_run_request(
                "POST",
                "/api/accept-terms",
                Some(body),
            )]))
        }
        Commands::Handoff { action } => Ok(dry_run_requests_for_handoff_cmd(action)),
        Commands::Invite {
            action: InviteCmd::Accept { link, confirm },
        } => {
            if !confirm {
                return Err(tr("cli-invite-confirmation-required"));
            }
            let token = invite_token(link)?;
            Ok(Some(vec![
                dry_run_request("GET", format!("/api/invite-links/{token}"), None),
                dry_run_request(
                    "POST",
                    format!("/api/invite-links/{token}/accept"),
                    Some(empty_json_object()),
                ),
            ]))
        }
        Commands::Privacy {
            action: PrivacyCmd::Reset,
        } => Ok(Some(vec![dry_run_request(
            "LOCAL",
            "config://privacy/reset",
            None,
        )])),
        Commands::Logout => Ok(Some(vec![dry_run_request(
            "LOCAL",
            "config://logout",
            None,
        )])),
        Commands::Login { url } => {
            let mut cfg = Config::load();
            if let Some(url) = url {
                cfg.set_base_url(Some(url.clone()));
            }
            Ok(Some(vec![
                dry_run_request(
                    "LOCAL",
                    "config://login",
                    Some(json!({ "server": cfg.base_url() })),
                ),
                dry_run_request("GET", "/api/profile", None),
            ]))
        }
        _ => Ok(None),
    }
}

async fn dry_run_requests_for_list_cmd(
    cmd: &ListCmd,
) -> Result<Option<Vec<DryRunRequest>>, String> {
    match cmd {
        ListCmd::Create {
            name,
            icon,
            color,
            folder,
            list_type,
            note_content,
            states,
        } => {
            let body = build_list_create_payload(
                name.clone(),
                icon.clone(),
                color.clone(),
                *folder,
                list_type.clone(),
                note_content.clone(),
                states.clone(),
            )?;
            Ok(Some(vec![dry_run_request(
                "POST",
                "/api/lists",
                Some(body),
            )]))
        }
        ListCmd::Update {
            id,
            name,
            icon,
            color,
            note_content,
            states,
            upvotes,
        } => {
            let mut body = update_list_body(
                name.clone(),
                icon.clone(),
                color.clone(),
                note_content.clone(),
                states.clone(),
                *upvotes,
            )?;
            body.remove("note_content");
            if let Some(note_content) = note_content {
                let api = get_api()?;
                let current: Value = api.get(&format!("/lists/{id}")).await?;
                apply_safe_note_update(&mut body, &current, note_content)?;
                return Ok(Some(vec![
                    dry_run_request("GET", format!("/api/lists/{id}"), None),
                    dry_run_request("PUT", format!("/api/lists/{id}"), Some(Value::Object(body))),
                ]));
            }
            Ok(Some(vec![dry_run_request(
                "PUT",
                format!("/api/lists/{id}"),
                Some(Value::Object(body)),
            )]))
        }
        ListCmd::Delete { id } => Ok(Some(vec![dry_run_request(
            "DELETE",
            format!("/api/lists/{id}"),
            None,
        )])),
        ListCmd::Move { id, folder_id } => Ok(Some(vec![dry_run_request(
            "PUT",
            format!("/api/lists/{id}"),
            Some(json!({ "folder_id": folder_id })),
        )])),
        _ => Ok(None),
    }
}

fn dry_run_requests_for_item_cmd(cmd: &ItemCmd) -> Result<Option<Vec<DryRunRequest>>, String> {
    match cmd {
        ItemCmd::Add {
            list_id,
            text,
            due,
            due_time,
            planned,
            planned_time,
            reminder,
            reminder_time,
            reminder_days_before,
            reminder_offsets,
            travel_time_minutes,
            priority,
            tags,
            notes,
            parent,
            assign,
            color,
            progress,
            habit,
            health_metric,
            health_threshold,
            health_workout_type,
        } => {
            let body = build_item_add_payload(ItemAddArgs {
                list_id: *list_id,
                text: text.clone(),
                due: due.clone(),
                due_time: due_time.clone(),
                planned: planned.clone(),
                planned_time: planned_time.clone(),
                reminder: *reminder,
                reminder_time: reminder_time.clone(),
                reminder_days_before: *reminder_days_before,
                reminder_offsets: reminder_offsets.clone(),
                travel_time_minutes: *travel_time_minutes,
                priority: priority.clone(),
                tags: tags.clone(),
                notes: notes.clone(),
                parent: *parent,
                assign: assign.clone(),
                color: color.clone(),
                progress: progress.clone(),
                habit: *habit,
                health_metric: health_metric.clone(),
                health_threshold: *health_threshold,
                health_workout_type: health_workout_type.clone(),
            })?;
            Ok(Some(vec![dry_run_request(
                "POST",
                format!("/api/lists/{list_id}/items"),
                Some(body),
            )]))
        }
        ItemCmd::Update {
            id,
            text,
            due,
            due_time,
            planned,
            planned_time,
            reminder,
            reminder_time,
            reminder_days_before,
            reminder_offsets,
            travel_time_minutes,
            priority,
            tags,
            notes,
            assign,
            color,
            progress,
            habit,
            health_metric,
            health_threshold,
            health_workout_type,
            clear_health_goal,
            parent,
            no_parent,
        } => {
            let body = build_item_update_payload(ItemUpdateArgs {
                id: *id,
                text: text.clone(),
                due: due.clone(),
                due_time: due_time.clone(),
                planned: planned.clone(),
                planned_time: planned_time.clone(),
                reminder: *reminder,
                reminder_time: reminder_time.clone(),
                reminder_days_before: *reminder_days_before,
                reminder_offsets: reminder_offsets.clone(),
                travel_time_minutes: *travel_time_minutes,
                priority: priority.clone(),
                tags: tags.clone(),
                notes: notes.clone(),
                assign: assign.clone(),
                color: color.clone(),
                progress: progress.clone(),
                habit: *habit,
                health_metric: health_metric.clone(),
                health_threshold: *health_threshold,
                health_workout_type: health_workout_type.clone(),
                clear_health_goal: *clear_health_goal,
                parent: *parent,
                no_parent: *no_parent,
            })?;
            Ok(Some(vec![dry_run_request(
                "PUT",
                format!("/api/items/{id}"),
                Some(Value::Object(body)),
            )]))
        }
        ItemCmd::Reorder { .. } => {
            Err("reorder preview must be resolved against the item first".to_string())
        }
        ItemCmd::Done { id } => Ok(Some(vec![dry_run_request(
            "PATCH",
            format!("/api/items/{id}/done"),
            Some(empty_json_object()),
        )])),
        ItemCmd::Vote { id } => Ok(Some(vec![dry_run_request(
            "PATCH",
            format!("/api/items/{id}/upvote"),
            Some(empty_json_object()),
        )])),
        ItemCmd::Delete { id } => Ok(Some(vec![dry_run_request(
            "DELETE",
            format!("/api/items/{id}"),
            None,
        )])),
        ItemCmd::Comment { id, text } => Ok(Some(vec![dry_run_request(
            "POST",
            format!("/api/items/{id}/comments"),
            Some(json!({ "text": text })),
        )])),
        ItemCmd::CommentDelete { id, comment_id } => Ok(Some(vec![dry_run_request(
            "DELETE",
            format!("/api/items/{id}/comments/{comment_id}"),
            None,
        )])),
        ItemCmd::Attach {
            id,
            files,
            sensitive,
        } => {
            let mut requests = Vec::with_capacity(files.len());
            for path in files {
                let image = validate_image_path(path)?;
                requests.push(dry_run_request(
                    "POST",
                    format!("/api/items/{id}/attachments"),
                    Some(json!({
                        "file_name": image.file_name,
                        "mime_type": image.mime_type,
                        "bytes": image.bytes.len(),
                        "sensitive": sensitive,
                    })),
                ));
            }
            Ok(Some(requests))
        }
        ItemCmd::CheckAll { list_id } => Ok(Some(vec![dry_run_request(
            "POST",
            format!("/api/lists/{list_id}/check-all"),
            Some(empty_json_object()),
        )])),
        ItemCmd::ClearDone { list_id } => Ok(Some(vec![dry_run_request(
            "POST",
            format!("/api/lists/{list_id}/clear-done"),
            Some(empty_json_object()),
        )])),
        _ => Ok(None),
    }
}

fn dry_run_requests_for_folder_cmd(cmd: &FolderCmd) -> Result<Option<Vec<DryRunRequest>>, String> {
    match cmd {
        FolderCmd::Create {
            name,
            icon,
            color,
            parent,
        } => {
            let body = CreateFolder {
                name: name.clone(),
                icon: icon.clone(),
                color: color.clone(),
                parent_folder_id: *parent,
            };
            Ok(Some(vec![dry_run_request(
                "POST",
                "/api/folders",
                Some(serde_json::to_value(body).unwrap_or_default()),
            )]))
        }
        FolderCmd::Update {
            id,
            name,
            icon,
            color,
            parent,
        } => {
            let mut body = serde_json::Map::new();
            if let Some(value) = name {
                body.insert("name".into(), Value::String(value.clone()));
            }
            if let Some(value) = icon {
                body.insert("icon".into(), Value::String(value.clone()));
            }
            if let Some(value) = color {
                body.insert("color".into(), Value::String(value.clone()));
            }
            if let Some(value) = parent {
                body.insert("parent_folder_id".into(), Value::from(*value));
            }
            if body.is_empty() {
                return Err(tr("cli-no-changes"));
            }
            Ok(Some(vec![dry_run_request(
                "PUT",
                format!("/api/folders/{id}"),
                Some(Value::Object(body)),
            )]))
        }
        FolderCmd::Delete { id } => Ok(Some(vec![dry_run_request(
            "DELETE",
            format!("/api/folders/{id}"),
            None,
        )])),
        FolderCmd::List => Ok(None),
    }
}

fn dry_run_requests_for_member_cmd(cmd: &MemberCmd) -> Option<Vec<DryRunRequest>> {
    match cmd {
        MemberCmd::Invite {
            list_id,
            email,
            role,
        } => Some(vec![dry_run_request(
            "POST",
            format!("/api/lists/{list_id}/invite"),
            Some(json!({ "email": email, "role": role })),
        )]),
        MemberCmd::Remove { list_id, user_id } => Some(vec![dry_run_request(
            "DELETE",
            format!("/api/lists/{list_id}/members/{user_id}"),
            None,
        )]),
        MemberCmd::Role {
            list_id,
            user_id,
            role,
        } => Some(vec![dry_run_request(
            "PATCH",
            format!("/api/lists/{list_id}/members/{user_id}"),
            Some(json!({ "role": role })),
        )]),
        MemberCmd::InviteLink { list_id } => Some(vec![dry_run_request(
            "POST",
            format!("/api/lists/{list_id}/invite-link"),
            Some(empty_json_object()),
        )]),
        MemberCmd::Unshare { list_id } => Some(vec![dry_run_request(
            "DELETE",
            format!("/api/lists/{list_id}/share"),
            None,
        )]),
        MemberCmd::Leave { list_id } => Some(vec![dry_run_request(
            "POST",
            format!("/api/lists/{list_id}/leave"),
            Some(empty_json_object()),
        )]),
        MemberCmd::List { .. } => None,
    }
}

fn dry_run_requests_for_key_cmd(cmd: &KeyCmd) -> Option<Vec<DryRunRequest>> {
    match cmd {
        KeyCmd::Create { name, scopes } => {
            let scope_list: Vec<String> = scopes.split(',').map(|s| s.trim().to_string()).collect();
            Some(vec![dry_run_request(
                "POST",
                "/api/api-keys",
                Some(json!({
                    "name": name,
                    "scopes": scope_list,
                })),
            )])
        }
        KeyCmd::Revoke { key_id } => Some(vec![dry_run_request(
            "DELETE",
            format!("/api/api-keys/{key_id}"),
            None,
        )]),
        KeyCmd::List => None,
    }
}

fn dry_run_requests_for_handoff_cmd(cmd: &HandoffCmd) -> Option<Vec<DryRunRequest>> {
    match cmd {
        HandoffCmd::Viewing {
            list_id,
            list_name,
            device,
        } => {
            let body = handoff_body(
                *list_id,
                list_name.clone(),
                default_handoff_device_label(device.clone()),
            );
            Some(vec![dry_run_request(
                "POST",
                "/api/activity/viewing",
                Some(Value::Object(body)),
            )])
        }
        HandoffCmd::Continue {
            list_id,
            list_name,
            device,
        } => {
            let body = handoff_body(
                *list_id,
                list_name.clone(),
                default_handoff_device_label(device.clone()),
            );
            Some(vec![dry_run_request(
                "POST",
                "/api/activity/continue-on-device",
                Some(Value::Object(body)),
            )])
        }
        HandoffCmd::Clear => Some(vec![dry_run_request(
            "POST",
            "/api/activity/clear",
            Some(empty_json_object()),
        )]),
    }
}

async fn run_login_command(url: Option<String>) -> Result<(), String> {
    #[cfg(test)]
    {
        let _ = run_login;
        let _ = url;
        Ok(())
    }
    #[cfg(not(test))]
    {
        run_login(url).await
    }
}

fn run_logout_command() -> Result<(), String> {
    #[cfg(test)]
    {
        let _ = run_logout;
        Ok(())
    }
    #[cfg(not(test))]
    {
        run_logout()
    }
}

async fn run_update_check_command(as_json: bool) -> Result<(), String> {
    #[cfg(test)]
    {
        let _ = run_update_check;
        let _ = as_json;
        Ok(())
    }
    #[cfg(not(test))]
    {
        run_update_check(as_json).await
    }
}

fn run_privacy_command(action: PrivacyCmd, as_json: bool) -> Result<(), String> {
    #[cfg(test)]
    {
        let _ = run_privacy;
        let _ = (action, as_json);
        Ok(())
    }
    #[cfg(not(test))]
    {
        run_privacy(action, as_json)
    }
}

async fn run_mcp_command() -> Result<(), String> {
    #[cfg(test)]
    {
        let _ = crate::mcp::run_stdio;
        Ok(())
    }
    #[cfg(not(test))]
    {
        crate::mcp::run_stdio().await
    }
}

async fn run_tui_command() -> Result<(), String> {
    #[cfg(test)]
    {
        let _ = crate::tui::run_tui;
        Ok(())
    }
    #[cfg(not(test))]
    {
        crate::tui::run_tui().await
    }
}

fn command_supports_profile_locale(command: Option<&Commands>) -> bool {
    !matches!(
        command,
        Some(Commands::Login { .. })
            | Some(Commands::Completions { .. })
            | Some(Commands::UpdateCheck)
            | Some(Commands::Privacy { .. })
    )
}

fn command_supports_auto_update_check(command: &Commands) -> bool {
    !matches!(
        command,
        Commands::Login { .. }
            | Commands::Completions { .. }
            | Commands::UpdateCheck
            | Commands::Privacy { .. }
    )
}

async fn maybe_apply_profile_locale(command: Option<&Commands>) {
    if dry_run_active() || is_explicit_lang_set() || !command_supports_profile_locale(command) {
        return;
    }

    let cfg = Config::load();
    if !cfg.has_api_key() {
        return;
    }

    let Ok(api) = ApiClient::new(&cfg) else {
        return;
    };

    let Ok(profile) = api.get::<Profile>("/profile").await else {
        return;
    };

    apply_profile_locale(profile.lang.as_deref());
}

fn profile_lang(profile: &Profile) -> Option<String> {
    profile
        .lang
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn effective_lang_source(profile: &Profile) -> &'static str {
    if is_explicit_lang_set() {
        return "env";
    }

    fn primary_lang(raw: &str) -> String {
        raw.trim()
            .split(',')
            .next()
            .unwrap_or("")
            .split('.')
            .next()
            .unwrap_or("")
            .split('@')
            .next()
            .unwrap_or("")
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    }

    if let Some(profile_lang) = profile_lang(profile) {
        let profile_primary = primary_lang(&profile_lang);
        let current_primary = primary_lang(&current_locale_code());
        if !profile_primary.is_empty() && profile_primary == current_primary {
            return "profile";
        }
    }

    "resolved"
}

fn apply_profile_locale_now(profile: &Profile) {
    if !is_explicit_lang_set() {
        apply_profile_locale(profile.lang.as_deref());
    }
}

fn profile_json_with_lang(profile: &Profile) -> Value {
    let mut out = serde_json::to_value(profile).unwrap_or_else(|_| empty_json_object());
    let _ = out.as_object_mut().map(|obj| {
        let source = effective_lang_source(profile);
        let profile_lang = profile_lang(profile);
        obj.insert("lang".to_string(), Value::String(current_locale_code()));
        if let Some(lang) = profile_lang {
            obj.insert("profile_lang".to_string(), Value::String(lang));
        }
        obj.insert("lang_source".to_string(), Value::String(source.to_string()));
    });
    out
}

// ─── Login ───

async fn run_login(url: Option<String>) -> Result<(), String> {
    run_login_with(
        url,
        prompt_api_key,
        |cfg, key| cfg.set_api_key(key),
        |cfg| cfg.delete_api_key(),
    )
    .await
}

#[cfg(not(test))]
fn prompt_api_key() -> Result<String, String> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        let mut line = String::default();
        std::io::stdin()
            .read_line(&mut line)
            .map_err(|e| tr_args("cli-input-error", &[("error", e.to_string())]))?;
        return Ok(line.trim().to_string());
    }
    dialoguer::Password::new()
        .with_prompt(tr("cli-api-key-label"))
        .interact()
        .map_err(|e| tr_args("cli-input-error", &[("error", e.to_string())]))
}

#[cfg(test)]
fn prompt_api_key() -> Result<String, String> {
    if let Ok(key) = std::env::var(KRAMLI_TEST_API_KEY_PROMPT_ENV) {
        if !key.trim().is_empty() {
            return Ok(key);
        }
    }
    Err("prompt unavailable in test context".to_string())
}

async fn run_login_with<Prompt, SetKey, DeleteKey>(
    url: Option<String>,
    prompt_key: Prompt,
    set_api_key: SetKey,
    delete_api_key: DeleteKey,
) -> Result<(), String>
where
    Prompt: FnOnce() -> Result<String, String>,
    SetKey: Fn(&Config, &str) -> Result<(), String>,
    DeleteKey: Fn(&Config) -> Result<(), String>,
{
    let mut cfg = Config::load();
    if let Some(ref u) = url {
        cfg.set_base_url(Some(u.clone()));
    }

    let instructions = tr_args(
        "cli-login-generate-api-key",
        &[(
            "url",
            format!("{}/settings#api-keys", cfg.base_url().trim_end_matches('/')),
        )],
    );
    if json_output_active() {
        eprintln!("{instructions}");
    } else {
        println!("{instructions}");
    }

    let key: String = prompt_key()?;

    let key = key.trim().to_string();
    if !key.starts_with("kramli_") {
        return Err(tr("cli-api-key-invalid-format"));
    }

    set_api_key(&cfg, &key)?;
    cfg.save()?;

    let api = match ApiClient::new(&cfg) {
        Ok(api) => api,
        Err(error) => {
            delete_api_key(&cfg)?;
            return Err(error);
        }
    };
    match api.get::<Profile>("/profile").await {
        Ok(p) => {
            apply_profile_locale_now(&p);
            let name = p
                .display_name
                .clone()
                .or_else(|| p.email.clone())
                .unwrap_or_else(|| tr("common-unknown"));
            if json_output_active() {
                let out = json!({
                    "ok": true,
                    "action": "login",
                    "server": cfg.base_url(),
                    "logged_in": true,
                    "profile": profile_json_with_lang(&p),
                });
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            } else {
                println!("{} {} {}", "✓".green(), tr("cli-logged-in-as"), name.bold());
                if !Config::credentials_file_path().exists() {
                    println!("  {}", tr("cli-api-key-stored"));
                }
            }
        }
        Err(e) => {
            delete_api_key(&cfg)?;
            return Err(tr_args("cli-api-key-invalid", &[("error", e)]));
        }
    }
    Ok(())
}

fn run_logout() -> Result<(), String> {
    let cfg = Config::load();
    run_logout_with(&cfg, |config| config.delete_api_key())
}

fn run_logout_with<DeleteKey>(cfg: &Config, delete_api_key: DeleteKey) -> Result<(), String>
where
    DeleteKey: FnOnce(&Config) -> Result<(), String>,
{
    delete_api_key(cfg)?;
    print_action_result(
        json_output_active(),
        "logout",
        json!({"server": cfg.base_url(), "logged_in": false}),
        tr("cli-logged-out"),
    );
    Ok(())
}

async fn run_status(as_json: bool) -> Result<(), String> {
    let cfg = Config::load();
    if as_json {
        let key_source = if cfg.api_key_from_env() {
            "env"
        } else if cfg.api_key_from_file() {
            "file"
        } else {
            "keychain"
        };
        let mut out = json!({
            "server": cfg.base_url(),
            "logged_in": cfg.has_api_key(),
            "key_source": key_source,
        });
        if let Some(problem) = cfg.credential_problem() {
            out["credential_error"] = Value::String(problem);
        }
        if cfg.has_api_key() {
            let api = ApiClient::new(&cfg)?;
            if let Ok(p) = api.get::<Profile>("/profile").await {
                out["profile"] = profile_json_with_lang(&p);
            }
        }
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        return Ok(());
    }
    if cfg.has_api_key() {
        println!("{}        {}", tr("label-server"), cfg.base_url());
        let src = if cfg.api_key_from_env() {
            tr("cli-key-source-env")
        } else if cfg.api_key_from_file() {
            tr("cli-key-source-file")
        } else {
            tr("cli-key-source-keychain")
        };
        println!(
            "{} {} ({})",
            tr("label-api-key"),
            tr("label-stored").green(),
            src
        );
        let api = ApiClient::new(&cfg)?;
        match api.get::<Profile>("/profile").await {
            Ok(p) => {
                let display_name = p
                    .display_name
                    .clone()
                    .unwrap_or_else(|| tr("common-unknown"));
                println!("{}          {}", tr("label-name"), display_name);
                println!(
                    "{}        {}",
                    tr("label-email"),
                    p.email.as_deref().unwrap_or("-")
                );
            }
            Err(e) => println!("{} {e}", tr("cli-profile-unavailable").yellow()),
        }
    } else if let Some(problem) = cfg.credential_problem() {
        println!("{}        {}", tr("label-status"), problem.red());
    } else {
        println!(
            "{}        {}",
            tr("label-status"),
            tr("cli-not-logged-in").red()
        );
        println!("  {}", tr("cli-login-hint"));
    }
    Ok(())
}

/// Attribute filters for `items list`.
#[derive(clap::Args, Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ItemFilterArgs {
    /// Only items with this tag
    #[arg(long, conflicts_with = "untagged")]
    pub(crate) tag: Option<String>,
    /// Only items without tags
    #[arg(long)]
    pub(crate) untagged: bool,
    /// Only direct children of this item
    #[arg(long, conflicts_with = "top_level")]
    pub(crate) parent: Option<i64>,
    /// Only top-level items
    #[arg(long)]
    pub(crate) top_level: bool,
    /// Only items assigned to this member (ID, @handle, email or name)
    #[arg(long)]
    pub(crate) assignee: Option<String>,
    /// Only items with this priority (high, medium, low, none)
    #[arg(long, value_parser = parse_priority)]
    pub(crate) priority: Option<String>,
}

impl ItemFilterArgs {
    async fn into_filter(
        self,
        api: &ApiClient,
        list_id: i64,
    ) -> Result<crate::models::ItemAttributeFilter, String> {
        let assignee = match self.assignee.as_deref() {
            Some(reference) => {
                let ids =
                    resolve_user_refs(api, Scope::List(list_id), &[reference.to_string()]).await?;
                ids.first().copied()
            }
            None => None,
        };
        Ok(crate::models::ItemAttributeFilter {
            tag: self.tag,
            untagged: self.untagged,
            parent: self.parent,
            top_level: self.top_level,
            assignee,
            priority: self.priority,
        })
    }
}

/// What the member lookup for user references is scoped to.
pub(crate) enum Scope {
    List(i64),
    Item(i64),
}

/// Resolve user references (numeric ids, `@handle`, email, display name) to ids.
///
/// All-numeric input never touches the network. Anything else is matched
/// against the members of the list so an unknown or ambiguous name fails
/// instead of being dropped.
pub(crate) async fn resolve_user_refs(
    api: &ApiClient,
    scope: Scope,
    references: &[String],
) -> Result<Vec<i64>, String> {
    let mut members: Option<Vec<Member>> = None;
    let mut ids = Vec::with_capacity(references.len());
    for reference in references {
        let reference = reference.trim();
        if reference.is_empty() {
            continue;
        }
        if let Ok(id) = reference.parse::<i64>() {
            ids.push(id);
            continue;
        }
        if members.is_none() {
            let list_id = match scope {
                Scope::List(id) => id,
                Scope::Item(item_id) => {
                    let item: ListItem = api.get(&format!("/items/{item_id}")).await?;
                    item.list_id.ok_or_else(|| {
                        tr_args("cli-item-not-found", &[("id", item_id.to_string())])
                    })?
                }
            };
            members = Some(api.get(&format!("/lists/{list_id}/members")).await?);
        }
        ids.push(Member::resolve_user_id(
            members.as_deref().unwrap_or_default(),
            reference,
        )?);
    }
    Ok(ids)
}

/// Dry-run variant: numeric-only input needs no lookup, names need a read-only
/// member fetch so the preview shows the ids that would be sent.
async fn preview_assign_arg(scope: Scope, raw: Option<String>) -> Result<Option<String>, String> {
    let needs_lookup = raw.as_deref().is_some_and(|value| {
        value
            .split(',')
            .map(str::trim)
            .any(|part| !part.is_empty() && part.parse::<i64>().is_err())
    });
    if !needs_lookup {
        return Ok(raw);
    }
    let api = get_api()?;
    normalize_assign_arg(&api, scope, raw).await
}

/// Turn a comma-separated `--assign` value into numeric ids, resolving names.
async fn normalize_assign_arg(
    api: &ApiClient,
    scope: Scope,
    raw: Option<String>,
) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let references: Vec<String> = raw.split(',').map(|part| part.trim().to_string()).collect();
    let ids = resolve_user_refs(api, scope, &references).await?;
    Ok(Some(
        ids.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
    ))
}

pub(crate) const ITEM_PRIORITIES: [&str; 3] = ["high", "medium", "low"];

/// Normalize a priority argument. `none` and empty input yield an empty string,
/// which clears the priority on update and is omitted on create.
pub(crate) fn parse_priority(raw: &str) -> Result<String, String> {
    let value = raw.trim().to_lowercase();
    if value.is_empty() || value == "none" {
        return Ok(String::default());
    }
    if ITEM_PRIORITIES.contains(&value.as_str()) {
        return Ok(value);
    }
    Err(tr_args(
        "cli-priority-invalid",
        &[
            ("value", raw.trim().to_string()),
            ("allowed", ITEM_PRIORITIES.join(", ")),
        ],
    ))
}

fn get_api() -> Result<ApiClient, String> {
    let cfg = Config::load();
    ApiClient::new(&cfg)
}

fn parse_states_arg(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Value::Array(Vec::new()));
    }

    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        let parsed: Value = serde_json::from_str(trimmed)
            .map_err(|e| tr_args("cli-states-invalid-json", &[("error", e.to_string())]))?;
        if !parsed.is_array() {
            return Err(tr("cli-states-json-must-array"));
        }
        return Ok(parsed);
    }

    let mut states = Vec::new();
    for chunk in trimmed.split(',') {
        let part = chunk.trim();
        if part.is_empty() {
            continue;
        }
        let (name, color) = part.split_once(':').unwrap_or((part, ""));
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let mut state = serde_json::Map::new();
        state.insert("name".into(), Value::String(name.to_string()));
        let color = color.trim();
        if !color.is_empty() {
            state.insert("color".into(), Value::String(color.to_string()));
        }
        states.push(Value::Object(state));
    }

    if states.is_empty() {
        return Err(tr("cli-states-empty"));
    }

    Ok(Value::Array(states))
}

fn list_note_content(payload: &Value) -> Option<&str> {
    payload
        .get("note_content")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn list_type_value(payload: &Value) -> Option<&str> {
    payload.get("list_type").and_then(Value::as_str)
}

fn list_from_payload(payload: Value) -> Result<ShoppingList, String> {
    serde_json::from_value(payload).map_err(|e| e.to_string())
}

fn normalize_progress_value(progress: Option<String>) -> Option<Value> {
    progress.map(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            Value::Null
        } else {
            Value::String(trimmed.to_string())
        }
    })
}

fn reminder_details_provided(
    reminder_time: &Option<String>,
    reminder_days_before: Option<i64>,
    reminder_offsets: &Option<Vec<i64>>,
) -> bool {
    reminder_time
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        || reminder_days_before.is_some()
        || reminder_offsets
            .as_ref()
            .is_some_and(|offsets| !offsets.is_empty())
}

fn effective_reminder_value(reminder: Option<bool>, has_reminder_details: bool) -> Option<bool> {
    reminder.or_else(|| has_reminder_details.then_some(true))
}

async fn fetch_item_from_list(
    api: &ApiClient,
    list_id: i64,
    item_id: i64,
) -> Result<ListItem, String> {
    let items: Vec<ListItem> = api.get(&format!("/lists/{list_id}/items")).await?;
    items
        .into_iter()
        .find(|item| item.id == item_id)
        .ok_or_else(|| {
            tr_args(
                "cli-item-not-found-in-list",
                &[
                    ("item_id", item_id.to_string()),
                    ("list_id", list_id.to_string()),
                ],
            )
        })
}

async fn find_item_across_lists(
    api: &ApiClient,
    item_id: i64,
) -> Result<Option<(ListItem, ShoppingList)>, String> {
    let lists: Vec<ShoppingList> = api.get("/lists").await?;
    for list in lists {
        let items: Vec<ListItem> = api.get(&format!("/lists/{}/items", list.id)).await?;
        if let Some(item) = items.into_iter().find(|candidate| candidate.id == item_id) {
            return Ok(Some((item, list)));
        }
    }
    Ok(None)
}

pub(crate) fn search_query_error(query: &str) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.chars().count() >= 2 || parse_search_item_id(trimmed).is_some() {
        None
    } else {
        Some(tr("cli-search-query-too-short"))
    }
}

fn parse_search_item_id(query: &str) -> Option<i64> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if candidate.is_empty() || !candidate.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    candidate.parse::<i64>().ok().filter(|id| *id > 0)
}

async fn enrich_item_tags_from_list(api: &ApiClient, item: &mut ListItem) {
    let Some(list_id) = item.list_id else {
        return;
    };
    if let Ok(full_item) = fetch_item_from_list(api, list_id, item.id).await {
        item.tags = full_item.tags;
    }
}

async fn enrich_done_response_tags(api: &ApiClient, item_id: i64, response: &mut Value) {
    let Some(response_object) = response.as_object_mut() else {
        return;
    };
    let Some(list_id) = response_object.get("list_id").and_then(Value::as_i64) else {
        return;
    };
    if let Ok(full_item) = fetch_item_from_list(api, list_id, item_id).await {
        let tags = full_item
            .tags
            .unwrap_or_default()
            .into_iter()
            .map(Value::String)
            .collect::<Vec<Value>>();
        response_object.insert("tags".into(), Value::Array(tags));
    }
}

fn env_flag_enabled(name: &str, default_value: bool) -> bool {
    let Ok(raw) = std::env::var(name) else {
        return default_value;
    };
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return default_value;
    }
    match normalized.as_str() {
        "0" | "false" | "off" | "no" => false,
        "1" | "true" | "on" | "yes" => true,
        _ => default_value,
    }
}

fn auto_update_check_enabled() -> bool {
    if env_flag_enabled("DO_NOT_TRACK", false) || env_flag_enabled("KRAMLI_NO_TELEMETRY", false) {
        return false;
    }
    env_flag_enabled("KRAMLI_AUTO_UPDATE_CHECK", false)
}

fn auto_handoff_enabled() -> bool {
    env_flag_enabled("KRAMLI_AUTO_HANDOFF", true)
}

fn handoff_body(
    list_id: i64,
    list_name: Option<String>,
    device_label: String,
) -> serde_json::Map<String, Value> {
    let mut body = serde_json::Map::new();
    body.insert("list_id".into(), Value::from(list_id));
    body.insert("device_label".into(), Value::String(device_label));
    if let Some(name) = normalize_optional_text(list_name) {
        body.insert("list_name".into(), Value::String(name));
    }
    body
}

fn unix_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

fn parse_semver_triplet(raw: &str) -> Option<SemverTriplet> {
    fn parse_segment(segment: &str) -> Option<u64> {
        let digits: String = segment
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            None
        } else {
            digits.parse::<u64>().ok()
        }
    }

    let normalized = raw.trim().trim_start_matches(['v', 'V']);
    let mut parts = normalized.split('.');
    let major = parse_segment(parts.next()?)?;
    let minor = parse_segment(parts.next()?)?;
    let patch = parse_segment(parts.next()?)?;
    Some(SemverTriplet {
        major,
        minor,
        patch,
    })
}

fn update_is_available(current: &str, latest: &str) -> Option<bool> {
    let current = parse_semver_triplet(current)?;
    let latest = parse_semver_triplet(latest)?;
    Some(latest > current)
}

fn update_check_url() -> String {
    std::env::var(KRAMLI_UPDATE_CHECK_URL_ENV)
        .ok()
        .map(|raw| raw.trim().to_string())
        .filter(|raw| !raw.is_empty())
        .unwrap_or_else(|| UPDATE_CHECK_URL.to_string())
}

async fn fetch_latest_release() -> Result<GitHubRelease, String> {
    let span = telemetry::TraceSpan::child("http.client", "update_check");
    span.set_tag("operation", "update_check");
    span.set_tag("api.method", "GET");
    span.set_tag("api.route", "external_release");
    let response = match reqwest::Client::new()
        .get(update_check_url())
        .header(
            reqwest::header::USER_AGENT,
            format!("kramli-cli/{}", env!("CARGO_PKG_VERSION")),
        )
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            span.set_status(false);
            span.finish();
            return Err(crate::error_report::network_error(error.to_string()));
        }
    };

    span.set_tag(
        "api.status_class",
        telemetry::status_class(response.status().as_u16()),
    );
    if !response.status().is_success() {
        span.set_status(false);
        span.finish();
        return Err(tr_args(
            "cli-update-check-http",
            &[("status", response.status().as_u16().to_string())],
        ));
    }

    let text = match response.text().await {
        Ok(text) => text,
        Err(error) => {
            span.set_status(false);
            span.finish();
            return Err(crate::error_report::network_error(error.to_string()));
        }
    };
    span.set_data_i64("api.response_bytes", text.len() as i64);
    let result = serde_json::from_str::<GitHubRelease>(&text)
        .map_err(|e| crate::error_report::network_error(e.to_string()));
    span.set_status(result.is_ok());
    span.finish();
    result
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

async fn maybe_auto_update_notice() {
    if !auto_update_check_enabled() {
        return;
    }

    let mut cfg = Config::load();
    let now = unix_timestamp_secs();
    if let Some(last) = cfg.update_check_last() {
        if now.saturating_sub(last) < UPDATE_CHECK_INTERVAL_SECS {
            return;
        }
    }

    let release = match fetch_latest_release().await {
        Ok(release) => release,
        Err(_) => {
            cfg.set_update_check_state(now, None, None);
            let _ = cfg.save();
            return;
        }
    };

    cfg.set_update_check_state(
        now,
        Some(release.tag_name.clone()),
        release.html_url.clone(),
    );
    let _ = cfg.save();

    if update_is_available(env!("CARGO_PKG_VERSION"), &release.tag_name) != Some(true) {
        return;
    }

    let url = release.html_url.unwrap_or_else(|| {
        "https://github.com/SpotlightForBugs/kramli-cli/releases/latest".to_string()
    });
    eprintln!(
        "{} {}",
        "↑".cyan(),
        tr_args(
            "cli-update-auto-available",
            &[
                ("current", env!("CARGO_PKG_VERSION").to_string()),
                ("latest", release.tag_name),
                ("url", url),
            ],
        )
    );
}

async fn maybe_auto_handoff(api: &ApiClient, list_id: i64, list_name: Option<&str>, as_json: bool) {
    if as_json || dry_run_active() || !auto_handoff_enabled() {
        return;
    }

    let body = handoff_body(
        list_id,
        list_name.map(str::to_string),
        default_handoff_device_label(None),
    );

    let _: Result<Value, String> = api.post("/activity/viewing", &body).await;
}

/// Print JSON if --json flag is set, otherwise call the human-friendly formatter.
macro_rules! json_or {
    ($as_json:expr, $data:expr, $fmt:expr) => {
        if $as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&$data).unwrap_or_default()
            );
        } else {
            $fmt;
        }
    };
}

// ─── Lists ───

fn build_list_create_payload(
    name: String,
    icon: Option<String>,
    color: Option<String>,
    folder: Option<i64>,
    list_type: Option<String>,
    note_content: Option<String>,
    states: Option<String>,
) -> Result<Value, String> {
    let body = CreateList {
        name,
        icon,
        color,
        folder_id: folder,
    };
    let mut payload = serde_json::to_value(&body).map_err(|e| e.to_string())?;
    if let Some(list_type) = normalize_list_type_arg(list_type) {
        payload["list_type"] = Value::String(list_type);
    }
    if let Some(note_content) = note_content {
        payload["note_content"] = Value::String(note_content);
    }
    if let Some(states_raw) = states {
        payload["states"] = parse_states_arg(&states_raw)?;
    }
    Ok(payload)
}

fn update_list_body(
    name: Option<String>,
    icon: Option<String>,
    color: Option<String>,
    note_content: Option<String>,
    states: Option<String>,
    upvotes: Option<bool>,
) -> Result<serde_json::Map<String, Value>, String> {
    let mut body = serde_json::Map::new();
    insert_string(&mut body, "name", name);
    insert_string(&mut body, "icon", icon);
    insert_string(&mut body, "color", color);
    insert_string(&mut body, "note_content", note_content);
    if let Some(states_raw) = states {
        body.insert("states".into(), parse_states_arg(&states_raw)?);
    }
    if let Some(enabled) = upvotes {
        body.insert("upvotes_enabled".into(), Value::Bool(enabled));
    }
    if body.is_empty() {
        return Err(tr("cli-no-changes"));
    }
    Ok(body)
}

fn apply_safe_note_update(
    body: &mut serde_json::Map<String, Value>,
    current: &Value,
    note_content: &str,
) -> Result<(), String> {
    let payload = safe_update_payload(current, note_content, std::mem::take(body))?;
    *body = payload.as_object().cloned().unwrap_or_default();
    Ok(())
}

// ─── Items ───

async fn run_items(cmd: ItemCmd, as_json: bool) -> Result<(), String> {
    let api = get_api()?;
    if run_items_query(&api, &cmd, as_json).await?.is_some() {
        return Ok(());
    }
    run_items_mutate(&api, cmd, as_json).await
}

async fn run_items_query(
    api: &ApiClient,
    cmd: &ItemCmd,
    as_json: bool,
) -> Result<Option<()>, String> {
    match cmd {
        ItemCmd::List {
            list_id,
            open,
            completed,
            state,
            contains,
            newest,
            oldest,
            offset,
            limit,
            filters,
        } => {
            run_items_list(
                api,
                as_json,
                ItemListArgs {
                    list_id: *list_id,
                    open: *open,
                    completed: *completed,
                    state: state.clone(),
                    contains: contains.clone(),
                    newest: *newest,
                    oldest: *oldest,
                    offset: *offset,
                    limit: *limit,
                    filters: filters.clone(),
                },
            )
            .await?;
            Ok(Some(()))
        }
        ItemCmd::Show { id } => {
            run_items_show(api, as_json, *id).await?;
            Ok(Some(()))
        }
        ItemCmd::DoneList { list_id } => {
            run_items_done_list(api, as_json, *list_id).await?;
            Ok(Some(()))
        }
        _ => Ok(None),
    }
}

async fn run_items_mutate(api: &ApiClient, cmd: ItemCmd, as_json: bool) -> Result<(), String> {
    match cmd {
        ItemCmd::List { .. } | ItemCmd::Show { .. } | ItemCmd::DoneList { .. } => {
            return Err("query command routed to the item mutation dispatcher".to_string());
        }
        ItemCmd::Add {
            list_id,
            text,
            due,
            due_time,
            planned,
            planned_time,
            reminder,
            reminder_time,
            reminder_days_before,
            reminder_offsets,
            travel_time_minutes,
            priority,
            tags,
            notes,
            parent,
            assign,
            color,
            progress,
            habit,
            health_metric,
            health_threshold,
            health_workout_type,
        } => {
            run_items_add(
                api,
                as_json,
                ItemAddArgs {
                    list_id,
                    text,
                    due,
                    due_time,
                    planned,
                    planned_time,
                    reminder,
                    reminder_time,
                    reminder_days_before,
                    reminder_offsets,
                    travel_time_minutes,
                    priority,
                    tags,
                    notes,
                    parent,
                    assign,
                    color,
                    progress,
                    habit,
                    health_metric,
                    health_threshold,
                    health_workout_type,
                },
            )
            .await?
        }
        ItemCmd::Update {
            id,
            text,
            due,
            due_time,
            planned,
            planned_time,
            reminder,
            reminder_time,
            reminder_days_before,
            reminder_offsets,
            travel_time_minutes,
            priority,
            tags,
            notes,
            assign,
            color,
            progress,
            habit,
            health_metric,
            health_threshold,
            health_workout_type,
            clear_health_goal,
            parent,
            no_parent,
        } => {
            run_items_update(
                api,
                as_json,
                ItemUpdateArgs {
                    id,
                    text,
                    due,
                    due_time,
                    planned,
                    planned_time,
                    reminder,
                    reminder_time,
                    reminder_days_before,
                    reminder_offsets,
                    travel_time_minutes,
                    priority,
                    tags,
                    notes,
                    assign,
                    color,
                    progress,
                    habit,
                    health_metric,
                    health_threshold,
                    health_workout_type,
                    clear_health_goal,
                    parent,
                    no_parent,
                },
            )
            .await?
        }
        ItemCmd::Reorder {
            id,
            before,
            after,
            index,
        } => {
            let target = reorder_target(before, after, index)?;
            run_items_reorder(api, as_json, id, target).await?
        }
        ItemCmd::Done { id } => run_items_done(api, as_json, id).await?,
        ItemCmd::Vote { id } => run_items_vote(api, as_json, id).await?,
        ItemCmd::Delete { id } => run_items_delete(api, as_json, id).await?,
        ItemCmd::Comment { id, text } => run_items_comment(api, as_json, id, text).await?,
        ItemCmd::CommentDelete { id, comment_id } => {
            run_items_comment_delete(api, as_json, id, comment_id).await?
        }
        ItemCmd::Attach {
            id,
            files,
            sensitive,
        } => run_items_attach(api, as_json, id, files, sensitive).await?,
        ItemCmd::CheckAll { list_id } => run_items_check_all(api, as_json, list_id).await?,
        ItemCmd::ClearDone { list_id } => run_items_clear_done(api, as_json, list_id).await?,
    }
    Ok(())
}

struct ItemListArgs {
    list_id: i64,
    open: bool,
    completed: bool,
    state: Option<String>,
    contains: Option<String>,
    newest: bool,
    oldest: bool,
    offset: Option<usize>,
    limit: Option<usize>,
    filters: ItemFilterArgs,
}

async fn run_items_list(api: &ApiClient, as_json: bool, args: ItemListArgs) -> Result<(), String> {
    let ItemListArgs {
        list_id,
        open,
        completed,
        state,
        contains,
        newest,
        oldest,
        offset,
        limit,
        filters,
    } = args;
    let attribute_filter = filters.into_filter(api, list_id).await?;
    let list = if as_json {
        None
    } else {
        api.get::<Value>(&format!("/lists/{list_id}")).await.ok()
    };
    let list_model = list
        .as_ref()
        .and_then(|value| list_from_payload(value.clone()).ok());
    if !as_json
        && list
            .as_ref()
            .is_some_and(|value| is_note_list_type(list_type_value(value)))
    {
        output::print_note_for_list(
            list_model.as_ref(),
            list.as_ref().and_then(list_note_content),
        );
        let mut texts = Vec::new();
        if let Some(name) = list_model.as_ref().map(|list| list.name.as_str()) {
            texts.push(name);
        }
        if let Some(content) = list.as_ref().and_then(list_note_content) {
            texts.push(content);
        }
        print_link_previews_for_texts(api, texts).await;
        maybe_auto_handoff(
            api,
            list_id,
            list_model.as_ref().map(|l| l.name.as_str()),
            as_json,
        )
        .await;
        return Ok(());
    }
    let items: Vec<ListItem> = api.get(&format!("/lists/{list_id}/items")).await?;
    let state_filter = state
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    let contains_filter = contains
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty());
    let mut filtered: Vec<ListItem> = items
        .into_iter()
        .filter(|item| {
            item_matches_filters(
                item,
                open,
                completed,
                state_filter.as_deref(),
                contains_filter.as_deref(),
            ) && attribute_filter.matches(item)
        })
        .collect();

    if newest {
        filtered.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    } else if oldest {
        filtered.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    }

    page_items(&mut filtered, offset, limit);

    json_or!(
        as_json,
        filtered,
        output::print_items_for_list(list_model.as_ref(), &filtered)
    );
    if !as_json {
        let mut texts: Vec<&str> = filtered.iter().map(|item| item.text.as_str()).collect();
        if let Some(name) = list_model.as_ref().map(|list| list.name.as_str()) {
            texts.insert(0, name);
        }
        print_link_previews_for_texts(api, texts).await;
    }
    maybe_auto_handoff(
        api,
        list_id,
        list_model.as_ref().map(|l| l.name.as_str()),
        as_json,
    )
    .await;
    Ok(())
}

fn item_matches_filters(
    item: &ListItem,
    open: bool,
    completed: bool,
    state_filter: Option<&str>,
    contains_filter: Option<&str>,
) -> bool {
    let is_done = item.is_done.unwrap_or(false);
    if open && is_done {
        return false;
    }
    if completed && !is_done {
        return false;
    }

    if let Some(state_value) = state_filter {
        let item_state = item
            .progress
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if item_state != state_value {
            return false;
        }
    }

    if let Some(query) = contains_filter {
        if !item.contains_text_or_notes(query) {
            return false;
        }
    }

    true
}

fn create_payload_shape_error() -> String {
    "create payload must be an object".to_string()
}

async fn item_assignee_members(api: &ApiClient, item: &ListItem) -> Vec<crate::models::Member> {
    let has_assignees = item.assigned_to.as_ref().is_some_and(|ids| !ids.is_empty());
    let Some(list_id) = item.list_id.filter(|_| has_assignees) else {
        return Vec::new();
    };
    api.get(&format!("/lists/{list_id}/members"))
        .await
        .unwrap_or_default()
}

/// Fetch one item directly. The legacy array fallback covers servers that
/// still return `[item]` rather than a single object without reintroducing a
/// scan over every list.
async fn fetch_item_by_id(api: &ApiClient, id: i64) -> Result<ListItem, String> {
    let payload: Value = api.get(&format!("/items/{id}")).await?;
    match payload {
        Value::Array(mut items) if items.len() == 1 => serde_json::from_value(items.remove(0))
            .map_err(|error| {
                tr_args(
                    "api-parse-response-error",
                    &[("error", error.to_string()), ("body", "item".to_string())],
                )
            }),
        payload => serde_json::from_value(payload).map_err(|error| {
            tr_args(
                "api-parse-response-error",
                &[("error", error.to_string()), ("body", "item".to_string())],
            )
        }),
    }
}

async fn run_items_show(api: &ApiClient, as_json: bool, id: i64) -> Result<(), String> {
    let item: ListItem = fetch_item_by_id(api, id).await?;
    let members = item_assignee_members(api, &item).await;
    let comments: Vec<crate::models::ItemComment> =
        api.get(&format!("/items/{id}/comments")).await?;
    if as_json {
        let mut val = serde_json::to_value(&item).unwrap_or_default();
        val["comments"] = serde_json::to_value(&comments).unwrap_or_default();
        println!("{}", serde_json::to_string_pretty(&val).unwrap_or_default());
    } else {
        output::print_item_detail(&item, &comments, &members);
        let mut texts = vec![item.text.as_str()];
        if let Some(notes) = item.notes.as_deref() {
            texts.push(notes);
        }
        if let Some(tldr) = item.tldr.as_deref() {
            texts.push(tldr);
        }
        if let Some(attachments) = item.attachments.as_ref() {
            for attachment in attachments {
                if let Some(context) = attachment.context.as_deref() {
                    texts.push(context);
                }
                if let Some(alt_text) = attachment.alt_text.as_deref() {
                    texts.push(alt_text);
                }
            }
        }
        for comment in &comments {
            if let Some(text) = comment.text.as_deref() {
                texts.push(text);
            }
        }
        print_link_previews_for_texts(api, texts).await;
    }
    if let Some(list_id) = item.list_id {
        maybe_auto_handoff(api, list_id, None, as_json).await;
    }
    Ok(())
}

struct ItemAddArgs {
    list_id: i64,
    text: String,
    due: Option<String>,
    due_time: Option<String>,
    planned: Option<String>,
    planned_time: Option<String>,
    reminder: Option<bool>,
    reminder_time: Option<String>,
    reminder_days_before: Option<i64>,
    reminder_offsets: Option<Vec<i64>>,
    travel_time_minutes: Option<i64>,
    priority: Option<String>,
    tags: Option<String>,
    notes: Option<String>,
    parent: Option<i64>,
    assign: Option<String>,
    color: Option<String>,
    progress: Option<String>,
    habit: Option<bool>,
    health_metric: Option<String>,
    health_threshold: Option<f64>,
    health_workout_type: Option<String>,
}

async fn run_items_add(
    api: &ApiClient,
    as_json: bool,
    mut args: ItemAddArgs,
) -> Result<(), String> {
    let list_id = args.list_id;
    let list: Value = api.get(&format!("/lists/{list_id}")).await?;
    ensure_task_list(&list)?;
    args.assign = normalize_assign_arg(api, Scope::List(list_id), args.assign.take()).await?;
    let val = build_item_add_payload(args)?;
    let item: ListItem = api.post(&format!("/lists/{list_id}/items"), &val).await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&item).unwrap_or_default()
        );
    } else {
        println!(
            "{} {}",
            "✓".green(),
            tr_args("cli-item-created", &[("id", item.id.to_string())])
        );
    }
    Ok(())
}

fn apply_habit_and_health_fields(
    body: &mut serde_json::Map<String, Value>,
    habit: Option<bool>,
    health_metric: Option<String>,
    health_threshold: Option<f64>,
    health_workout_type: Option<String>,
    clear_health_goal: bool,
) -> Result<(), String> {
    let health_goal =
        parse_health_goal_parts(health_metric, health_threshold, health_workout_type)?;
    if clear_health_goal && health_goal.is_some() {
        return Err(tr("cli-health-clear-conflict"));
    }
    if let Some(habit) = habit {
        body.insert("is_habit".into(), Value::Bool(habit));
        if habit && body.get("repeat_type").is_none() {
            body.insert("repeat_type".into(), Value::String("interval".into()));
            body.insert("repeat_interval_value".into(), Value::from(1));
            body.insert("repeat_interval_unit".into(), Value::String("day".into()));
        }
    }
    if clear_health_goal {
        body.insert("health_goal".into(), Value::Null);
    } else if let Some(goal) = health_goal {
        body.insert(
            "health_goal".into(),
            serde_json::to_value(goal).map_err(|e| e.to_string())?,
        );
    }
    Ok(())
}

fn build_item_add_payload(args: ItemAddArgs) -> Result<Value, String> {
    let ItemAddArgs {
        text,
        due,
        due_time,
        planned,
        planned_time,
        reminder,
        reminder_time,
        reminder_days_before,
        reminder_offsets,
        travel_time_minutes,
        priority,
        tags,
        notes,
        parent,
        assign,
        color,
        progress,
        habit,
        health_metric,
        health_threshold,
        health_workout_type,
        ..
    } = args;
    let tag_vec = tags.map(|t| t.split(',').map(|s| s.trim().to_string()).collect());
    let reminder = effective_reminder_value(
        reminder,
        reminder_details_provided(&reminder_time, reminder_days_before, &reminder_offsets),
    );
    let body = CreateItem {
        text,
        notes,
        due_date: due,
        due_time,
        planned_date: planned,
        planned_time,
        reminder,
        reminder_time,
        reminder_days_before,
        reminder_offsets,
        travel_time_minutes,
        priority: priority.filter(|value| !value.is_empty()),
        tags: tag_vec,
        parent_item_id: parent,
        is_habit: None,
        health_goal: None,
        repeat_type: None,
        repeat_interval_value: None,
        repeat_interval_unit: None,
    };
    let mut payload = serde_json::to_value(&body).map_err(|e| e.to_string())?;
    let map = payload
        .as_object_mut()
        .ok_or_else(create_payload_shape_error)?;
    if let Some(a) = assign {
        map.insert("assigned_to".into(), Value::Array(parse_id_values(&a)));
    }
    if let Some(c) = color {
        map.insert("color".into(), Value::String(c));
    }
    if let Some(progress_value) = normalize_progress_value(progress) {
        map.insert("progress".into(), progress_value);
    }
    apply_habit_and_health_fields(
        map,
        habit,
        health_metric,
        health_threshold,
        health_workout_type,
        false,
    )?;
    Ok(payload)
}

struct ItemUpdateArgs {
    id: i64,
    text: Option<String>,
    due: Option<String>,
    due_time: Option<String>,
    planned: Option<String>,
    planned_time: Option<String>,
    reminder: Option<bool>,
    reminder_time: Option<String>,
    reminder_days_before: Option<i64>,
    reminder_offsets: Option<Vec<i64>>,
    travel_time_minutes: Option<i64>,
    priority: Option<String>,
    tags: Option<String>,
    notes: Option<String>,
    assign: Option<String>,
    color: Option<String>,
    progress: Option<String>,
    habit: Option<bool>,
    health_metric: Option<String>,
    health_threshold: Option<f64>,
    health_workout_type: Option<String>,
    clear_health_goal: bool,
    parent: Option<i64>,
    no_parent: bool,
}

async fn run_items_update(
    api: &ApiClient,
    as_json: bool,
    mut args: ItemUpdateArgs,
) -> Result<(), String> {
    let id = args.id;
    args.assign = normalize_assign_arg(api, Scope::Item(id), args.assign.take()).await?;
    let body = build_item_update_payload(args)?;
    let mut item: ListItem = api.put(&format!("/items/{id}"), &body).await?;
    if item.tags.is_none() {
        enrich_item_tags_from_list(api, &mut item).await;
    }
    json_or!(
        as_json,
        item,
        println!("{} {}", "✓".green(), tr("cli-item-updated"))
    );
    Ok(())
}

fn build_item_update_payload(
    args: ItemUpdateArgs,
) -> Result<serde_json::Map<String, Value>, String> {
    let ItemUpdateArgs {
        text,
        due,
        due_time,
        planned,
        planned_time,
        reminder,
        reminder_time,
        reminder_days_before,
        reminder_offsets,
        travel_time_minutes,
        priority,
        tags,
        notes,
        assign,
        color,
        progress,
        habit,
        health_metric,
        health_threshold,
        health_workout_type,
        clear_health_goal,
        parent,
        no_parent,
        ..
    } = args;
    let mut body = serde_json::Map::new();
    if no_parent {
        body.insert("parent_item_id".into(), Value::Null);
    } else if let Some(parent_id) = parent {
        body.insert("parent_item_id".into(), Value::from(parent_id));
    }
    let reminder = effective_reminder_value(
        reminder,
        reminder_details_provided(&reminder_time, reminder_days_before, &reminder_offsets),
    );
    insert_string(&mut body, "text", text);
    insert_string(&mut body, "due_date", due);
    insert_string(&mut body, "due_time", due_time);
    insert_string(&mut body, "planned_date", planned);
    insert_string(&mut body, "planned_time", planned_time);
    if let Some(r) = reminder {
        body.insert("reminder".into(), Value::Bool(r));
    }
    insert_string(&mut body, "reminder_time", reminder_time);
    if let Some(days) = reminder_days_before {
        body.insert("reminder_days_before".into(), Value::from(days));
    }
    if let Some(offsets) = reminder_offsets {
        body.insert(
            "reminder_offsets".into(),
            Value::Array(offsets.into_iter().map(Value::from).collect()),
        );
    }
    if let Some(minutes) = travel_time_minutes {
        body.insert("travel_time_minutes".into(), Value::from(minutes));
    }
    insert_string(&mut body, "priority", priority);
    insert_string(&mut body, "notes", notes);
    insert_string(&mut body, "color", color);
    if let Some(progress_value) = normalize_progress_value(progress) {
        body.insert("progress".into(), progress_value);
    }
    if let Some(t) = tags {
        let arr: Vec<Value> = t
            .split(',')
            .map(|s| Value::String(s.trim().to_string()))
            .collect();
        body.insert("tags".into(), Value::Array(arr));
    }
    if let Some(a) = assign {
        body.insert("assigned_to".into(), Value::Array(parse_id_values(&a)));
    }
    apply_habit_and_health_fields(
        &mut body,
        habit,
        health_metric,
        health_threshold,
        health_workout_type,
        clear_health_goal,
    )?;
    if body.is_empty() {
        return Err(tr("cli-no-changes"));
    }
    Ok(body)
}

fn insert_string(body: &mut serde_json::Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(value) = value {
        body.insert(key.into(), Value::String(value));
    }
}

fn parse_id_values(raw: &str) -> Vec<Value> {
    raw.split(',')
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .map(Value::from)
        .collect()
}

fn empty_json_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// Drop the first `offset` items, then keep at most `limit` of the rest.
pub(crate) fn page_items<T>(items: &mut Vec<T>, offset: Option<usize>, limit: Option<usize>) {
    if let Some(skip) = offset {
        items.drain(..skip.min(items.len()));
    }
    if let Some(max) = limit {
        items.truncate(max);
    }
}

/// Where to place a reordered item among its siblings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReorderTarget {
    Before(i64),
    After(i64),
    Index(i64),
}

/// Require exactly one of before/after/index.
pub(crate) fn reorder_target(
    before: Option<i64>,
    after: Option<i64>,
    index: Option<i64>,
) -> Result<ReorderTarget, String> {
    reorder_target_or(before, after, index, "cli-reorder-target-exactly-one")
}

pub(crate) fn reorder_target_or(
    before: Option<i64>,
    after: Option<i64>,
    index: Option<i64>,
    message: &str,
) -> Result<ReorderTarget, String> {
    match (before, after, index) {
        (Some(id), None, None) => Ok(ReorderTarget::Before(id)),
        (None, Some(id), None) => Ok(ReorderTarget::After(id)),
        (None, None, Some(position)) if position >= 0 => Ok(ReorderTarget::Index(position)),
        _ => Err(tr(message)),
    }
}

/// Build the `PUT /lists/<id>/reorder` path and body that move `item` to `target`.
fn reorder_request(item: &ListItem, target: ReorderTarget) -> Result<(String, Value), String> {
    let list_id = item
        .list_id
        .ok_or_else(|| tr_args("cli-item-not-found", &[("id", item.id.to_string())]))?;
    let mut body = json!({"item_id": item.id, "parent_item_id": item.parent_item_id});
    let (key, value) = match target {
        ReorderTarget::Before(sibling) => ("before_id", sibling),
        ReorderTarget::After(sibling) => ("after_id", sibling),
        ReorderTarget::Index(position) => ("index", position),
    };
    body[key] = json!(value);
    Ok((format!("/lists/{list_id}/reorder"), body))
}

/// Move an item within its sibling group via `PUT /lists/<id>/reorder`.
pub(crate) async fn reorder_item(
    api: &ApiClient,
    id: i64,
    target: ReorderTarget,
) -> Result<Value, String> {
    let item: ListItem = api.get(&format!("/items/{id}")).await?;
    let (path, body) = reorder_request(&item, target)?;
    api.put(&path, &body).await
}

async fn run_items_reorder(
    api: &ApiClient,
    as_json: bool,
    id: i64,
    target: ReorderTarget,
) -> Result<(), String> {
    let resp: Value = reorder_item(api, id, target).await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).unwrap_or_default()
        );
    } else {
        println!("{} {}", "✓".green(), tr("cli-item-reordered"));
    }
    Ok(())
}

async fn run_items_done(api: &ApiClient, as_json: bool, id: i64) -> Result<(), String> {
    let mut resp: Value = api
        .patch_json(&format!("/items/{id}/done"), &empty_json_object())
        .await?;
    // Older servers omitted tags from this response; only then recover them
    // with the legacy list read. Current responses need no follow-up request.
    if resp.get("tags").is_none() {
        enrich_done_response_tags(api, id, &mut resp).await;
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).unwrap_or_default()
        );
    } else {
        println!("{} {}", "✓".green(), tr("cli-item-toggled"));
    }
    Ok(())
}

async fn run_items_vote(api: &ApiClient, as_json: bool, id: i64) -> Result<(), String> {
    let resp: Value = api
        .patch_json(&format!("/items/{id}/upvote"), &empty_json_object())
        .await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).unwrap_or_default()
        );
        return Ok(());
    }

    let upvoted_by_me = resp
        .get("upvoted_by_me")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let upvote_count = resp
        .get("upvote_count")
        .and_then(|value| value.as_i64())
        .unwrap_or(0);
    let key = if upvoted_by_me {
        "cli-item-upvoted"
    } else {
        "cli-item-vote-removed"
    };
    println!(
        "{} {}",
        "✓".green(),
        tr_args(
            key,
            &[("id", id.to_string()), ("count", upvote_count.to_string())],
        )
    );
    Ok(())
}

async fn run_items_delete(api: &ApiClient, as_json: bool, id: i64) -> Result<(), String> {
    let resp: OkResponse = api.delete(&format!("/items/{id}")).await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).unwrap_or_default()
        );
    } else {
        println!("{} {}", "✓".green(), tr("cli-item-deleted"));
        if let Some(t) = resp.undo_token {
            println!("  {}: {t}", tr("label-undo-token"));
        }
    }
    Ok(())
}

async fn run_items_done_list(api: &ApiClient, as_json: bool, list_id: i64) -> Result<(), String> {
    let list = if as_json {
        None
    } else {
        api.get::<ShoppingList>(&format!("/lists/{list_id}"))
            .await
            .ok()
    };
    let items: Vec<ListItem> = api.get(&format!("/lists/{list_id}/items")).await?;
    let done: Vec<ListItem> = items
        .into_iter()
        .filter(|i| i.is_done.unwrap_or(false))
        .collect();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&done).unwrap_or_default()
        );
    } else if done.is_empty() {
        println!("{}", tr("cli-no-completed-items").dimmed());
    } else {
        output::print_items_for_list(list.as_ref(), &done);
        let mut texts: Vec<&str> = done.iter().map(|item| item.text.as_str()).collect();
        if let Some(name) = list.as_ref().map(|list| list.name.as_str()) {
            texts.insert(0, name);
        }
        print_link_previews_for_texts(api, texts).await;
    }
    maybe_auto_handoff(
        api,
        list_id,
        list.as_ref().map(|l| l.name.as_str()),
        as_json,
    )
    .await;
    Ok(())
}

async fn run_items_comment(
    api: &ApiClient,
    as_json: bool,
    id: i64,
    text: String,
) -> Result<(), String> {
    let resp: Value = api
        .post(&format!("/items/{id}/comments"), &json!({"text": text}))
        .await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).unwrap_or_default()
        );
    } else {
        println!("{} {}", "✓".green(), tr("cli-comment-added"));
    }
    Ok(())
}

async fn run_items_comment_delete(
    api: &ApiClient,
    as_json: bool,
    id: i64,
    comment_id: i64,
) -> Result<(), String> {
    let response: Value = api
        .delete(&format!("/items/{id}/comments/{comment_id}"))
        .await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&response).unwrap_or_default()
        );
    } else {
        println!("{} {}", "✓".green(), tr("cli-comment-deleted"));
    }
    Ok(())
}

async fn run_items_attach(
    api: &ApiClient,
    as_json: bool,
    id: i64,
    files: Vec<PathBuf>,
    sensitive: bool,
) -> Result<(), String> {
    // Validate every path before the first request so a bad later path cannot
    // leave a partial upload behind.
    for path in &files {
        validate_image_path(path)?;
    }
    let mut uploaded = Vec::with_capacity(files.len());
    for path in files {
        uploaded.push(
            upload_item_attachment(
                api,
                id,
                &AttachmentUpload {
                    path,
                    sensitive,
                    context: None,
                    alt_text: None,
                },
            )
            .await?,
        );
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&uploaded).unwrap_or_default()
        );
    } else {
        println!(
            "{} {}",
            "✓".green(),
            tr_args(
                "cli-attachments-uploaded",
                &[
                    ("count", uploaded.len().to_string()),
                    ("id", id.to_string())
                ],
            )
        );
    }
    Ok(())
}

async fn run_items_check_all(api: &ApiClient, as_json: bool, list_id: i64) -> Result<(), String> {
    let resp: Value = api
        .post(&format!("/lists/{list_id}/check-all"), &empty_json_object())
        .await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).unwrap_or_default()
        );
    } else {
        println!("{} {}", "✓".green(), tr("cli-check-all-done"));
    }
    Ok(())
}

async fn run_items_clear_done(api: &ApiClient, as_json: bool, list_id: i64) -> Result<(), String> {
    let resp: Value = api
        .post(
            &format!("/lists/{list_id}/clear-done"),
            &empty_json_object(),
        )
        .await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).unwrap_or_default()
        );
    } else {
        let count = resp.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        println!(
            "{} {}",
            "✓".green(),
            tr_args("cli-clear-done", &[("count", count.to_string())])
        );
    }
    Ok(())
}

// ─── Folders ───

async fn run_folders(cmd: FolderCmd, as_json: bool) -> Result<(), String> {
    let api = get_api()?;
    match cmd {
        FolderCmd::List => {
            let f: Vec<Folder> = api.get("/folders").await?;
            if !as_json {
                crate::inline_icons::prepare_for_folders(&f).await;
            }
            json_or!(as_json, f, output::print_folders(&f));
        }
        FolderCmd::Create {
            name,
            icon,
            color,
            parent,
        } => {
            let body = CreateFolder {
                name,
                icon,
                color,
                parent_folder_id: parent,
            };
            let f: Folder = api.post("/folders", &body).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&f).unwrap_or_default());
            } else {
                println!(
                    "{} {}",
                    "✓".green(),
                    tr_args("cli-folder-created", &[("id", f.id.to_string())])
                );
            }
        }
        FolderCmd::Update {
            id,
            name,
            icon,
            color,
            parent,
        } => {
            let mut body = serde_json::Map::new();
            if let Some(n) = name {
                body.insert("name".into(), Value::String(n));
            }
            if let Some(i) = icon {
                body.insert("icon".into(), Value::String(i));
            }
            if let Some(c) = color {
                body.insert("color".into(), Value::String(c));
            }
            if let Some(parent_id) = parent {
                body.insert("parent_folder_id".into(), Value::from(parent_id));
            }
            if body.is_empty() {
                return Err(tr("cli-no-changes"));
            }
            let f: Folder = api.put(&format!("/folders/{id}"), &body).await?;
            json_or!(
                as_json,
                f,
                println!("{} {}", "✓".green(), tr("cli-folder-updated"))
            );
        }
        FolderCmd::Delete { id } => {
            let _: OkResponse = api.delete(&format!("/folders/{id}")).await?;
            print_action_result(
                as_json,
                "folder_deleted",
                json!({"folder_id": id}),
                tr("cli-folder-deleted"),
            );
        }
    }
    Ok(())
}

// ─── Members ───

async fn run_members(cmd: MemberCmd, as_json: bool) -> Result<(), String> {
    let api = get_api()?;
    match cmd {
        MemberCmd::List { list_id } => {
            let m: Vec<Member> = api.get(&format!("/lists/{list_id}/members")).await?;
            json_or!(as_json, m, output::print_members(&m));
        }
        MemberCmd::Invite {
            list_id,
            email,
            role,
        } => {
            let _: Value = api
                .post(
                    &format!("/lists/{list_id}/invite"),
                    &json!({"email": email, "role": role}),
                )
                .await?;
            print_action_result(
                as_json,
                "member_invited",
                json!({"list_id": list_id, "email": email, "role": role}),
                tr_args("cli-member-invited", &[("email", email.clone())]),
            );
        }
        MemberCmd::Remove { list_id, user_id } => {
            api.delete_ok(&format!("/lists/{list_id}/members/{user_id}"))
                .await?;
            print_action_result(
                as_json,
                "member_removed",
                json!({"list_id": list_id, "user_id": user_id}),
                tr("cli-member-removed"),
            );
        }
        MemberCmd::Role {
            list_id,
            user_id,
            role,
        } => {
            let _: Value = api
                .patch_json(
                    &format!("/lists/{list_id}/members/{user_id}"),
                    &json!({"role": role}),
                )
                .await?;
            print_action_result(
                as_json,
                "member_role_updated",
                json!({"list_id": list_id, "user_id": user_id, "role": role}),
                tr("cli-member-role-updated"),
            );
        }
        MemberCmd::InviteLink { list_id } => {
            let resp: Value = api
                .post(
                    &format!("/lists/{list_id}/invite-link"),
                    &empty_json_object(),
                )
                .await?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_default()
                );
            } else if let Some(url) = invite_url_from_response(&resp) {
                println!("{}", tr_args("cli-invite-link", &[("url", url)]),);
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_default()
                );
            }
        }
        MemberCmd::Unshare { list_id } => {
            api.delete_ok(&format!("/lists/{list_id}/share")).await?;
            print_action_result(
                as_json,
                "public_link_removed",
                json!({"list_id": list_id}),
                tr("cli-public-link-removed"),
            );
        }
        MemberCmd::Leave { list_id } => {
            let _: Value = api
                .post(&format!("/lists/{list_id}/leave"), &empty_json_object())
                .await?;
            print_action_result(
                as_json,
                "list_left",
                json!({"list_id": list_id}),
                tr("cli-list-left"),
            );
        }
    }
    Ok(())
}

// ─── API Keys ───

fn display_api_key_scopes(scopes: &ApiKeyScopes) -> String {
    let map_scope = |scope: &str| {
        if scope.trim().eq_ignore_ascii_case("all") {
            tr("label-all")
        } else {
            scope.trim().to_string()
        }
    };

    match scopes {
        ApiKeyScopes::Single(value) => map_scope(value),
        ApiKeyScopes::Multiple(values) => values
            .iter()
            .map(|value| map_scope(value))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

async fn run_keys(cmd: KeyCmd, as_json: bool) -> Result<(), String> {
    let api = get_api()?;
    match cmd {
        KeyCmd::List => {
            let keys: Vec<ApiKey> = api.get("/api-keys").await?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&keys).unwrap_or_default()
                );
            } else if keys.is_empty() {
                println!("{}", tr("cli-no-api-keys").dimmed());
            } else {
                for k in &keys {
                    let active = if k.is_active.unwrap_or(true) {
                        tr("label-active").green().to_string()
                    } else {
                        tr("label-revoked").red().to_string()
                    };
                    let scopes = k
                        .scopes
                        .as_ref()
                        .map_or_else(|| tr("label-all"), display_api_key_scopes);
                    let label = k.name.clone().unwrap_or_else(|| tr("label-no-name"));
                    let last = k.last_used_at.clone().unwrap_or_else(|| tr("label-never"));
                    println!(
                        "  #{:<4} {:<20} [{active}]  {}: {scopes}  {}: {last}",
                        k.id,
                        label.bold(),
                        tr("label-scopes"),
                        tr("label-last-used"),
                    );
                }
            }
        }
        KeyCmd::Create { name, scopes } => {
            let scope_list: Vec<String> = scopes.split(',').map(|s| s.trim().to_string()).collect();
            let resp: Value = api
                .post(
                    "/api-keys",
                    &json!({
                        "name": name,
                        "scopes": scope_list,
                    }),
                )
                .await?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_default()
                );
            } else {
                if let Some(raw) = resp.get("key").and_then(|v| v.as_str()) {
                    println!("{} {}", "✓".green(), tr("cli-api-key-created"));
                    println!();
                    println!("  {}", raw.bold());
                    println!();
                    println!("  {} {}", "!".yellow(), tr("cli-api-key-save-warning"));
                } else {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&resp).unwrap_or_default()
                    );
                }
            }
        }
        KeyCmd::Revoke { key_id } => {
            let _: Value = api.delete(&format!("/api-keys/{key_id}")).await?;
            print_action_result(
                as_json,
                "api_key_revoked",
                json!({"key_id": key_id}),
                tr_args("cli-api-key-revoked", &[("id", key_id.to_string())]),
            );
        }
    }
    Ok(())
}

// ─── Search / Activity / Undo / Redo / Profile / Ping / Config ───

async fn run_search(query: &str, as_json: bool) -> Result<(), String> {
    if let Some(error) = search_query_error(query) {
        return Err(error);
    }
    let api = get_api()?;
    let raw: Value = api.get_query("/search", &[("q", query)]).await?;
    let response_for_json = if as_json {
        Some(
            SearchResponse::from_value(raw.clone())
                .map_err(|e| tr_args("cli-search-parse-error", &[("error", e)]))?,
        )
    } else {
        None
    };
    let grouped = SearchResponse::from_value(raw)
        .map_err(|e| tr_args("cli-search-parse-error", &[("error", e)]))?;

    let mut grouped = grouped.into_grouped();
    let mut fallback_applied = false;

    if let Some(item_id) = parse_search_item_id(query) {
        let item_already_present = grouped
            .items
            .as_ref()
            .is_some_and(|items| items.iter().any(|item| item.id == item_id));

        if !item_already_present {
            let direct_item: Option<ListItem> = fetch_item_by_id(&api, item_id).await.ok();
            let resolved = match direct_item {
                Some(item) => {
                    let list = match item.list_id {
                        Some(list_id) => api
                            .get::<ShoppingList>(&format!("/lists/{list_id}"))
                            .await
                            .ok(),
                        None => None,
                    };
                    Some((item, list))
                }
                None => find_item_across_lists(&api, item_id)
                    .await?
                    .map(|(item, list)| (item, Some(list))),
            };
            if let Some((item, list)) = resolved {
                let fallback_hit = SearchItemHit {
                    id: item.id,
                    text: item.text,
                    list_id: item.list_id.or_else(|| list.as_ref().map(|list| list.id)),
                    list_name: list.as_ref().map(|list| list.name.clone()),
                    is_done: item.is_done,
                };
                grouped
                    .items
                    .get_or_insert_with(Vec::new)
                    .push(fallback_hit);
                fallback_applied = true;
            }
        }
    }

    if as_json {
        if fallback_applied {
            println!(
                "{}",
                serde_json::to_string_pretty(&grouped).unwrap_or_default()
            );
        } else if let Some(response) = response_for_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&response).unwrap_or_default()
            );
        }
    } else {
        if let Some(lists) = grouped.lists.as_deref() {
            crate::inline_icons::prepare_for_search_lists(lists).await;
        }
        output::print_search(&grouped);
        let texts = grouped
            .lists
            .iter()
            .flatten()
            .map(|list| list.name.as_str())
            .chain(
                grouped
                    .items
                    .iter()
                    .flatten()
                    .map(|item| item.text.as_str()),
            )
            .collect::<Vec<_>>();
        print_link_previews_for_texts(&api, texts).await;
    }
    Ok(())
}

async fn print_link_previews_for_texts<'a>(
    api: &ApiClient,
    texts: impl IntoIterator<Item = &'a str>,
) {
    let mut resolver = LinkPreviewResolver::new(api.clone());
    let previews = resolver.resolve_texts(texts).await;
    output::print_link_previews(&previews);
}

fn parse_invite(link: &str) -> Result<(String, crate::internal_links::InternalKramliLink), String> {
    crate::internal_links::parse_invite_link(link).ok_or_else(|| tr("cli-invite-link-invalid"))
}

fn invite_token(link: &str) -> Result<String, String> {
    parse_invite(link).map(|(token, _)| token)
}

#[cfg(not(test))]
fn confirm_invite_acceptance() -> Result<bool, String> {
    use std::io::IsTerminal;

    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Ok(false);
    }
    dialoguer::Confirm::new()
        .with_prompt(tr("cli-invite-accept-confirm"))
        .default(false)
        .interact()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
fn confirm_invite_acceptance() -> Result<bool, String> {
    Ok(false)
}

async fn run_invite(action: InviteCmd, as_json: bool) -> Result<(), String> {
    let api = get_api()?;
    let (link, accept, confirmed) = match action {
        InviteCmd::Inspect { link } => (link, false, false),
        InviteCmd::Accept { link, confirm } => (link, true, confirm),
    };
    let (token, parsed) = parse_invite(&link)?;
    let mut resolver = LinkPreviewResolver::new(api.clone());
    let preview = resolver.resolve_strict(&parsed).await?;

    let already_member = preview
        .action
        .as_ref()
        .is_some_and(|action| matches!(action.kind, LinkPreviewActionKind::Open));
    let can_accept = preview.resolved
        && preview
            .action
            .as_ref()
            .is_some_and(|action| matches!(action.kind, LinkPreviewActionKind::Accept));
    if !accept || already_member {
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&preview).unwrap_or_default()
            );
        } else {
            output::print_link_previews(&[preview]);
        }
        return Ok(());
    }
    if !can_accept {
        return Err(tr("link-preview-unresolved"));
    }

    if !confirmed && !confirm_invite_acceptance()? {
        return Err(tr("cli-invite-confirmation-required"));
    }
    let result: Value = api.accept_invite_link(&token).await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).unwrap_or_default()
        );
    } else {
        println!("{} {}", "✓".green(), tr("cli-invite-accepted"));
    }
    Ok(())
}

async fn run_undo(list_id: i64) -> Result<(), String> {
    let api = get_api()?;
    let _: Value = api
        .post(&format!("/lists/{list_id}/undo"), &empty_json_object())
        .await?;
    print_action_result(
        json_output_active(),
        "undo",
        json!({"list_id": list_id}),
        tr("cli-undo-done"),
    );
    Ok(())
}

async fn run_redo(list_id: i64) -> Result<(), String> {
    let api = get_api()?;
    let _: Value = api
        .post(&format!("/lists/{list_id}/redo"), &empty_json_object())
        .await?;
    print_action_result(
        json_output_active(),
        "redo",
        json!({"list_id": list_id}),
        tr("cli-redo-done"),
    );
    Ok(())
}

fn normalize_optional_text(raw: Option<String>) -> Option<String> {
    raw.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn default_handoff_device_label(raw: Option<String>) -> String {
    if let Some(value) = normalize_optional_text(raw) {
        return value.chars().take(80).collect();
    }
    if let Ok(value) = std::env::var(KRAMLI_DEVICE_LABEL_ENV) {
        if !value.trim().is_empty() {
            return value.trim().chars().take(80).collect();
        }
    }
    "Kramli CLI".to_string()
}

async fn run_handoff(cmd: HandoffCmd, as_json: bool) -> Result<(), String> {
    let api = get_api()?;

    match cmd {
        HandoffCmd::Viewing {
            list_id,
            list_name,
            device,
        } => {
            let body = handoff_body(list_id, list_name, default_handoff_device_label(device));
            let resp: Value = api.post("/activity/viewing", &body).await?;
            json_or!(
                as_json,
                resp,
                println!("{} {}", "✓".green(), tr("cli-handoff-viewing-sent"))
            );
        }
        HandoffCmd::Continue {
            list_id,
            list_name,
            device,
        } => {
            let body = handoff_body(list_id, list_name, default_handoff_device_label(device));
            let resp: Value = api.post("/activity/continue-on-device", &body).await?;
            json_or!(
                as_json,
                resp,
                println!("{} {}", "✓".green(), tr("cli-handoff-continue-sent"))
            );
        }
        HandoffCmd::Clear => {
            let resp: Value = api.post("/activity/clear", &empty_json_object()).await?;
            json_or!(
                as_json,
                resp,
                println!("{} {}", "✓".green(), tr("cli-handoff-cleared"))
            );
        }
    }

    Ok(())
}

async fn read_batch_stdin_content() -> Result<String, String> {
    #[cfg(test)]
    if let Ok(content) = std::env::var(KRAMLI_TEST_BATCH_STDIN_ENV) {
        return Ok(content);
    }

    use tokio::io::AsyncReadExt;
    let mut buffer = String::default();
    tokio::io::stdin()
        .read_to_string(&mut buffer)
        .await
        .map_err(batch_stdin_error)?;
    Ok(buffer)
}

fn batch_stdin_error(error: std::io::Error) -> String {
    tr_args(
        "cli-batch-read-stdin-error",
        &[("error", error.to_string())],
    )
}

async fn run_batch(file: &str, keep_going: bool, as_json: bool) -> Result<(), String> {
    if as_json {
        return run_batch_json(file, keep_going).await;
    }

    let source = if file == "-" { "stdin" } else { file }.to_string();

    let content = if file == "-" {
        read_batch_stdin_content().await?
    } else {
        fs::read_to_string(file).map_err(|e| {
            tr_args(
                "cli-batch-read-file-error",
                &[("file", file.to_string()), ("error", e.to_string())],
            )
        })?
    };

    let executable = batch_executable_count(&content);
    let mut executed = 0usize;
    let mut failed = 0usize;
    let mut first_error: Option<String> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        executed += 1;

        let mut args = match shell_words::split(line) {
            Ok(parsed) => parsed,
            Err(e) => {
                let err = tr_args(
                    "cli-batch-parse-error",
                    &[
                        ("source", source.clone()),
                        ("line", line_no.to_string()),
                        ("error", e.to_string()),
                    ],
                );
                if !record_batch_failure(&mut failed, &mut first_error, err, keep_going) {
                    break;
                }
                continue;
            }
        };

        if args.first().is_some_and(|arg| arg == "kramli") {
            args.remove(0);
        }
        if args.is_empty() {
            continue;
        }

        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push("kramli".to_string());
        argv.extend(args);

        let mut nested_cli = match Cli::try_parse_from(&argv) {
            Ok(parsed) => parsed,
            Err(e) => {
                let err = tr_args(
                    "cli-batch-parse-error",
                    &[
                        ("source", source.clone()),
                        ("line", line_no.to_string()),
                        ("error", e.to_string()),
                    ],
                );
                if !record_batch_failure(&mut failed, &mut first_error, err, keep_going) {
                    break;
                }
                continue;
            }
        };

        if matches!(nested_cli.command, Some(Commands::Batch { .. })) {
            let err = tr_args(
                "cli-batch-nested-not-supported",
                &[("source", source.clone()), ("line", line_no.to_string())],
            );
            if !record_batch_failure(&mut failed, &mut first_error, err, keep_going) {
                break;
            }
            continue;
        }

        nested_cli.json = false;
        println!("{} {line}", "→".cyan());

        if let Err(err) = Box::pin(run(nested_cli)).await {
            failed += 1;
            if first_error.is_none() {
                first_error = Some(format!("line {line_no}: {err}"));
            }
            eprintln!("{} line {line_no}: {err}", "✗".red());
            if !keep_going {
                break;
            }
        }
    }

    let succeeded = executed.saturating_sub(failed);
    if failed == 0 {
        println!(
            "{} {}",
            "✓".green(),
            tr_args(
                "cli-batch-complete-success",
                &[("count", succeeded.to_string())]
            )
        );
        return Ok(());
    }

    println!(
        "{} {}",
        "!".yellow(),
        tr_args(
            "cli-batch-complete-partial",
            &[
                ("success", succeeded.to_string()),
                ("failed", failed.to_string()),
                ("skipped", executable.saturating_sub(executed).to_string(),),
            ],
        )
    );

    Err(first_error.unwrap_or_else(|| tr("cli-batch-failed")))
}

fn record_batch_failure(
    failed: &mut usize,
    first_error: &mut Option<String>,
    err: String,
    keep_going: bool,
) -> bool {
    *failed += 1;
    if first_error.is_none() {
        *first_error = Some(err.clone());
    }
    eprintln!("{} {err}", "✗".red());
    keep_going
}

async fn run_batch_json(file: &str, keep_going: bool) -> Result<(), String> {
    let source = if file == "-" {
        "stdin".to_string()
    } else {
        file.to_string()
    };

    let content = if file == "-" {
        read_batch_stdin_content().await?
    } else {
        fs::read_to_string(file).map_err(|e| {
            tr_args(
                "cli-batch-read-file-error",
                &[("file", file.to_string()), ("error", e.to_string())],
            )
        })?
    };

    let exe = batch_child_executable()?;
    let executable = batch_executable_count(&content);
    let mut results = Vec::new();
    let mut executed = 0usize;
    let mut failed = 0usize;
    let mut first_error: Option<String> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        executed += 1;

        let args = match batch_child_args(line) {
            Ok(args) => args,
            Err(error) => {
                let err = tr_args(
                    "cli-batch-parse-error",
                    &[
                        ("source", source.clone()),
                        ("line", line_no.to_string()),
                        ("error", error),
                    ],
                );
                failed += 1;
                if first_error.is_none() {
                    first_error = Some(err.clone());
                }
                results.push(json!({
                    "line": line_no,
                    "command": line,
                    "ok": false,
                    "exit_code": null,
                    "error": err,
                }));
                if !keep_going {
                    break;
                }
                continue;
            }
        };

        let mut child = TokioCommand::new(&exe);
        #[cfg(test)]
        child.env("KRAMLI_NO_TELEMETRY", "1");
        child.arg("--json");
        if dry_run_active() {
            child.arg("--dry-run");
        }
        let output = child.args(&args).output().await;

        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let ok = output.status.success();
                if !ok {
                    failed += 1;
                }
                let mut result = json!({
                    "line": line_no,
                    "command": line,
                    "ok": ok,
                    "exit_code": output.status.code(),
                    "stdout": stdout,
                    "stderr": stderr,
                });
                if let Ok(parsed) = serde_json::from_str::<Value>(stdout.trim()) {
                    result["json"] = parsed;
                }
                if !ok && first_error.is_none() {
                    first_error = Some(format!("line {line_no}: command failed"));
                }
                results.push(result);
                if !ok && !keep_going {
                    break;
                }
            }
            Err(error) => {
                failed += 1;
                let err = format!("line {line_no}: {error}");
                if first_error.is_none() {
                    first_error = Some(err.clone());
                }
                results.push(json!({
                    "line": line_no,
                    "command": line,
                    "ok": false,
                    "exit_code": null,
                    "error": err,
                }));
                if !keep_going {
                    break;
                }
            }
        }
    }

    let succeeded = executed.saturating_sub(failed);
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "ok": failed == 0,
            "source": source,
            "executed": executed,
            "succeeded": succeeded,
            "failed": failed,
            "skipped": executable.saturating_sub(executed),
            "results": results,
        }))
        .unwrap_or_default()
    );

    if failed == 0 {
        Ok(())
    } else {
        crate::error_report::mark_reported();
        Err(first_error.unwrap_or_else(|| tr("cli-batch-failed")))
    }
}

fn batch_executable_count(content: &str) -> usize {
    content
        .lines()
        .filter(|raw| {
            let line = raw.trim();
            !line.is_empty() && !line.starts_with('#')
        })
        .count()
}

fn batch_child_executable() -> Result<std::path::PathBuf, String> {
    if let Ok(raw) = std::env::var(KRAMLI_BATCH_EXECUTABLE_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(std::path::PathBuf::from(trimmed));
        }
    }
    std::env::current_exe().map_err(|e| e.to_string())
}

fn batch_child_args(line: &str) -> Result<Vec<String>, String> {
    let mut args = shell_words::split(line).map_err(|e| e.to_string())?;
    if args.first().is_some_and(|arg| arg == "kramli") {
        args.remove(0);
    }
    args.retain(|arg| arg != "--json");
    if args.is_empty() {
        return Err(tr("cli-batch-failed"));
    }

    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push("kramli".to_string());
    argv.extend(args.iter().cloned());
    let nested_cli = Cli::try_parse_from(&argv).map_err(|e| e.to_string())?;
    if matches!(nested_cli.command, Some(Commands::Batch { .. })) {
        return Err(tr("cli-batch-nested-not-supported"));
    }
    Ok(args)
}

fn resolve_ack_token(token: Option<&str>) -> Result<String, String> {
    token
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| std::env::var(KRAMLI_ACK_TOKEN_ENV).ok())
        .ok_or_else(|| tr("cli-security-ack-token-missing"))
}

fn build_accept_terms_body(docs: Option<Vec<String>>) -> Result<Value, String> {
    let normalized_docs = docs.map(|values| {
        values
            .into_iter()
            .map(|value| value.trim().to_lowercase())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
    });

    if let Some(ref values) = normalized_docs {
        for value in values {
            if value != "agb" && value != "privacy" {
                return Err(tr_args(
                    "cli-invalid-doc-key",
                    &[("value", value.to_string())],
                ));
            }
        }
    }

    Ok(match normalized_docs {
        Some(values) if !values.is_empty() => json!({ "docs": values }),
        _ => Value::Object(serde_json::Map::new()),
    })
}

async fn run_security(cmd: SecurityCmd, as_json: bool) -> Result<(), String> {
    let api = get_api()?;
    match cmd {
        SecurityCmd::Status => {
            let data: Value = api.get("/security").await?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&data).unwrap_or_default()
                );
                return Ok(());
            }
            let login_alerts = data
                .get("security_email_login_alerts")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            println!(
                "{}   {}",
                tr("label-login-emails"),
                if login_alerts {
                    tr("label-on")
                } else {
                    tr("label-off")
                }
            );
            Ok(())
        }
        SecurityCmd::Ack { token } => {
            let token = resolve_ack_token(token.as_deref())?;
            let body = json!({ "token": token });
            let data: Value = api.post("/security/login-ack", &body).await?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&data).unwrap_or_default()
                );
                return Ok(());
            }
            if data.get("ok").and_then(Value::as_bool) == Some(true) {
                let default_message = tr("cli-security-ack-confirmed");
                let message = match data.get("message").and_then(Value::as_str) {
                    Some(message) => message,
                    None => default_message.as_str(),
                };
                println!("{} {}", "✓".green(), message);
                Ok(())
            } else {
                let default_message = tr("cli-security-ack-failed");
                let message = match data
                    .get("error")
                    .or_else(|| data.get("message"))
                    .and_then(Value::as_str)
                {
                    Some(message) => message,
                    None => default_message.as_str(),
                };
                Err(message.to_string())
            }
        }
    }
}

async fn run_profile(as_json: bool) -> Result<(), String> {
    let api = get_api()?;
    let p: Profile = api.get("/profile").await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&profile_json_with_lang(&p)).unwrap_or_default()
        );
        return Ok(());
    }
    println!(
        "{}   {}",
        tr("label-name"),
        p.display_name
            .clone()
            .unwrap_or_else(|| tr("common-unknown"))
            .bold()
    );
    println!(
        "{} {}",
        tr("label-email"),
        p.email.as_deref().unwrap_or("-")
    );
    if let Some(id) = p.id {
        println!("{}     {id}", tr("label-id"));
    }
    if p.is_anonymous.unwrap_or(false) {
        println!("        {}", tr("label-guest-account"));
    }
    Ok(())
}

async fn run_accept_terms(docs: Option<Vec<String>>, as_json: bool) -> Result<(), String> {
    let api = get_api()?;

    let body = build_accept_terms_body(docs)?;

    let resp: Value = api.post("/accept-terms", &body).await?;
    if as_json {
        let pretty = serde_json::to_string_pretty(&resp).unwrap_or_default();
        println!("{pretty}");
        return Ok(());
    }

    let pending_count = resp
        .get("legal")
        .and_then(|legal| legal.get("pending"))
        .and_then(Value::as_array)
        .map_or(0, |pending| pending.len());

    if pending_count == 0 {
        println!("{} {}", "✓".green(), tr("cli-accepted-terms-all"));
    } else {
        println!(
            "{} {}",
            "✓".green(),
            tr_args(
                "cli-accepted-terms-pending",
                &[("count", pending_count.to_string())],
            )
        );
    }

    Ok(())
}

async fn run_update_check(as_json: bool) -> Result<(), String> {
    let release = fetch_latest_release().await?;
    let now = unix_timestamp_secs();

    let mut cfg = Config::load();
    cfg.set_update_check_state(
        now,
        Some(release.tag_name.clone()),
        release.html_url.clone(),
    );
    let _ = cfg.save();

    print_update_check_result(env!("CARGO_PKG_VERSION").to_string(), release, as_json)
}

fn print_update_check_result(
    current_version: String,
    release: GitHubRelease,
    as_json: bool,
) -> Result<(), String> {
    let latest_version = release.tag_name.clone();
    let update_available = update_is_available(&current_version, &latest_version);

    if as_json {
        let out = json!({
            "current_version": current_version,
            "latest_version": latest_version,
            "update_available": update_available,
            "url": release.html_url,
        });
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        return Ok(());
    }

    match update_available {
        Some(true) => {
            println!(
                "{} {}",
                "↑".cyan(),
                tr_args(
                    "cli-update-available",
                    &[
                        ("current", current_version),
                        ("latest", latest_version.clone()),
                    ],
                )
            );
            if let Some(url) = release.html_url {
                println!("  {}", tr_args("cli-update-open-url", &[("url", url)]));
            }
            println!("  {}", tr("cli-update-auto-hint"));
        }
        Some(false) => {
            println!(
                "{} {}",
                "✓".green(),
                tr_args(
                    "cli-update-up-to-date",
                    &[("current", current_version), ("latest", latest_version)],
                )
            );
        }
        None => {
            println!(
                "{} {}",
                "!".yellow(),
                tr_args(
                    "cli-update-version-unknown",
                    &[("current", current_version), ("latest", latest_version),],
                )
            );
        }
    }

    Ok(())
}

fn ping_network_error(error: reqwest::Error) -> String {
    crate::error_report::network_error(error.to_string())
}

async fn run_ping(as_json: bool) -> Result<(), String> {
    let cfg = Config::load();
    let url = format!("{}/api/ping", cfg.base_url().trim_end_matches('/'));
    let start = std::time::Instant::now();
    let resp = reqwest::Client::new()
        .get(&url)
        .send()
        .await
        .map_err(ping_network_error)?;
    let ms = start.elapsed().as_millis();
    let ok = resp.status().is_success();
    if as_json {
        println!(
            "{}",
            json!({"ok": ok, "ms": ms, "status": resp.status().as_u16()})
        );
        return Ok(());
    }
    if ok {
        println!(
            "{} {}",
            "✓".green(),
            tr_args("cli-ping-ok", &[("ms", ms.to_string())])
        );
    } else {
        println!(
            "{} {}",
            "✗".red(),
            tr_args(
                "cli-ping-failed",
                &[("status", resp.status().as_u16().to_string())]
            )
        );
    }
    Ok(())
}

fn run_config(as_json: bool) -> Result<(), String> {
    let cfg = Config::load();
    let telemetry_enabled = telemetry::is_enabled();
    let auto_update_enabled = auto_update_check_enabled();
    if as_json {
        let out = json!({
            "config_path": Config::path().display().to_string(),
            "server": cfg.base_url(),
            "api_key_stored": cfg.has_api_key(),
            "api_key_source": if cfg.api_key_from_env() {
                "env"
            } else if cfg.api_key_from_file() {
                "file"
            } else {
                "keychain"
            },
            "telemetry_enabled": telemetry_enabled,
            "auto_update_check": auto_update_enabled,
            "last_update_check": cfg.update_check_last(),
            "last_update_version": cfg.update_check_latest(),
            "last_update_url": cfg.update_check_url(),
        });
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        return Ok(());
    }
    println!(
        "{}  {}",
        tr("label-configuration"),
        Config::path().display()
    );
    println!("{}         {}", tr("label-server"), cfg.base_url());
    let src = if cfg.api_key_from_env() {
        format!(" ({})", tr("label-environment"))
    } else if cfg.api_key_from_file() {
        format!(" ({})", tr("cli-key-source-file"))
    } else {
        format!(" ({})", tr("label-keychain"))
    };
    println!(
        "{} {}{}",
        tr("label-api-key"),
        if cfg.has_api_key() {
            tr("label-stored").green().to_string()
        } else {
            tr("label-not-set").red().to_string()
        },
        src
    );
    println!(
        "{} {}",
        tr("label-telemetry"),
        if telemetry_enabled {
            tr("label-enabled").green().to_string()
        } else {
            tr("label-disabled").yellow().to_string()
        }
    );
    println!(
        "{} {}",
        tr("label-update-check"),
        if auto_update_enabled {
            tr("label-on").green().to_string()
        } else {
            tr("label-off").yellow().to_string()
        }
    );
    let last_check = cfg
        .update_check_last()
        .map_or_else(|| tr("label-never"), |value| value.to_string());
    println!("{}    {}", tr("label-last-check"), last_check);
    Ok(())
}

fn run_privacy(cmd: PrivacyCmd, as_json: bool) -> Result<(), String> {
    match cmd {
        PrivacyCmd::Reset => {
            let mut cfg = Config::load();
            cfg.reset_privacy_preferences();
            cfg.save()?;
            let out = json!({
                "ok": true,
                "config_path": Config::path().display().to_string(),
                "reset": ["telemetry_enabled"],
            });
            if as_json {
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            } else {
                println!("{} Privacy preferences reset.", "✓".green());
                println!("  {}", Config::path().display());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod health_goal_cli_tests {
    use super::*;
    use serde_json::json;

    #[kramli_test_macros::test]
    fn add_payload_includes_habit_health_and_default_daily_repeat() {
        let payload = build_item_add_payload(ItemAddArgs {
            list_id: 1,
            text: "10k Schritte".into(),
            due: None,
            due_time: None,
            planned: None,
            planned_time: None,
            reminder: None,
            reminder_time: None,
            reminder_days_before: None,
            reminder_offsets: None,
            travel_time_minutes: None,
            priority: None,
            tags: None,
            notes: None,
            parent: None,
            assign: None,
            color: None,
            progress: None,
            habit: Some(true),
            health_metric: Some("steps".into()),
            health_threshold: Some(10000.0),
            health_workout_type: None,
        })
        .expect("payload");
        assert_eq!(payload["is_habit"], json!(true));
        assert_eq!(payload["repeat_type"], json!("interval"));
        assert_eq!(payload["repeat_interval_value"], json!(1));
        assert_eq!(payload["repeat_interval_unit"], json!("day"));
        assert_eq!(payload["health_goal"]["metric"], json!("steps"));
        assert_eq!(payload["health_goal"]["threshold"], json!(10000.0));
    }

    #[kramli_test_macros::test]
    fn update_payload_can_clear_health_goal() {
        let body = build_item_update_payload(ItemUpdateArgs {
            id: 9,
            text: None,
            due: None,
            due_time: None,
            planned: None,
            planned_time: None,
            reminder: None,
            reminder_time: None,
            reminder_days_before: None,
            reminder_offsets: None,
            travel_time_minutes: None,
            priority: None,
            tags: None,
            notes: None,
            assign: None,
            color: None,
            progress: None,
            habit: None,
            health_metric: None,
            health_threshold: None,
            health_workout_type: None,
            clear_health_goal: true,
            parent: None,
            no_parent: false,
        })
        .expect("payload");
        assert_eq!(body.get("health_goal"), Some(&Value::Null));
    }

    #[kramli_test_macros::test]
    fn add_rejects_health_threshold_without_metric() {
        let err = build_item_add_payload(ItemAddArgs {
            list_id: 1,
            text: "x".into(),
            due: None,
            due_time: None,
            planned: None,
            planned_time: None,
            reminder: None,
            reminder_time: None,
            reminder_days_before: None,
            reminder_offsets: None,
            travel_time_minutes: None,
            priority: None,
            tags: None,
            notes: None,
            parent: None,
            assign: None,
            color: None,
            progress: None,
            habit: None,
            health_metric: None,
            health_threshold: Some(10.0),
            health_workout_type: None,
        })
        .expect_err("threshold alone should fail");
        assert!(!err.is_empty());
    }

    #[kramli_test_macros::test]
    fn add_payload_accepts_pilates_workout_type() {
        let payload = build_item_add_payload(ItemAddArgs {
            list_id: 1,
            text: "Pilates".into(),
            due: None,
            due_time: None,
            planned: None,
            planned_time: None,
            reminder: None,
            reminder_time: None,
            reminder_days_before: None,
            reminder_offsets: None,
            travel_time_minutes: None,
            priority: None,
            tags: None,
            notes: None,
            parent: None,
            assign: None,
            color: None,
            progress: None,
            habit: Some(true),
            health_metric: Some("workout".into()),
            health_threshold: None,
            health_workout_type: Some("PILATES".into()),
        })
        .expect("payload");
        assert_eq!(payload["health_goal"]["metric"], json!("workout"));
        assert_eq!(payload["health_goal"]["workout_type"], json!("PILATES"));
        assert_eq!(payload["health_goal"]["threshold"], json!(1.0));
    }

    #[kramli_test_macros::test]
    fn add_rejects_garbage_workout_type() {
        let err = build_item_add_payload(ItemAddArgs {
            list_id: 1,
            text: "x".into(),
            due: None,
            due_time: None,
            planned: None,
            planned_time: None,
            reminder: None,
            reminder_time: None,
            reminder_days_before: None,
            reminder_offsets: None,
            travel_time_minutes: None,
            priority: None,
            tags: None,
            notes: None,
            parent: None,
            assign: None,
            color: None,
            progress: None,
            habit: None,
            health_metric: Some("workout".into()),
            health_threshold: None,
            health_workout_type: Some("not-a-type".into()),
        })
        .expect_err("garbage workout type should fail");
        assert!(!err.is_empty());
    }
}
