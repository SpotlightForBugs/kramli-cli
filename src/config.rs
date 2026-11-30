use std::fs;
use std::path::{Path, PathBuf};
#[cfg(all(target_os = "macos", not(test)))]
use std::process::Command;
#[cfg(test)]
use std::sync::Mutex;

use keyring::Entry;
use serde::{Deserialize, Serialize};

use crate::i18n::{tr, tr_args};

const DEFAULT_BASE_URL: &str = "https://kramli.de";
pub(crate) const KRAMLI_CONFIG_PATH_ENV: &str = "KRAMLI_CONFIG_PATH";
const KEYRING_SERVICE: &str = "kramli-cli";
const KEYRING_API_KEY: &str = "api-key";
const KRAMLI_URL_ENV: &str = "KRAMLI_URL";
const KRAMLI_API_KEY_ENV: &str = "KRAMLI_API_KEY";
const DO_NOT_TRACK_ENV: &str = "DO_NOT_TRACK";
const KRAMLI_NO_TELEMETRY_ENV: &str = "KRAMLI_NO_TELEMETRY";
const KRAMLI_TELEMETRY_ENV: &str = "KRAMLI_TELEMETRY";
const KRAMLI_BOOTSTRAP_ICONS_ENV: &str = "KRAMLI_BOOTSTRAP_ICONS";
const KRAMLI_TUI_BOOTSTRAP_ICONS_ENV: &str = "KRAMLI_TUI_BOOTSTRAP_ICONS";
const KRAMLI_LOAD_BOOTSTRAP_ICONS_ENV: &str = "KRAMLI_LOAD_BOOTSTRAP_ICONS";

#[cfg(test)]
static TEST_KEYCHAIN_API_KEY: Mutex<Option<Result<Option<String>, String>>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_test_keychain_api_key(value: Result<Option<String>, String>) {
    *TEST_KEYCHAIN_API_KEY
        .lock()
        .expect("keychain test lock poisoned") = Some(value);
}

#[cfg(test)]
pub(crate) fn reset_test_keychain_api_key() {
    *TEST_KEYCHAIN_API_KEY
        .lock()
        .expect("keychain test lock poisoned") = None;
}

// ── On-disk config: non-sensitive settings only ──

#[derive(Debug, Serialize, Deserialize, Default)]
/// Non-sensitive configuration persisted in the user's config file.
pub(crate) struct ConfigFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) telemetry_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bootstrap_icons_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) update_check_last: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) update_check_latest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) update_check_url: Option<String>,
}

// ── Public Config handle ──

/// Accessor for local configuration and keychain-backed credentials.
#[derive(Default)]
pub(crate) struct Config {
    file: ConfigFile,
    /// In-memory server URL chosen for this process (for example `kramli login --url`).
    /// Never persisted: the URL that may receive an API key lives with the key itself.
    url_override: Option<String>,
}

/// API key together with the server it is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Credentials {
    pub(crate) base_url: String,
    pub(crate) api_key: String,
}

/// Keychain payload that keeps the API key and its server URL in one entry.
#[derive(Debug, Serialize, Deserialize)]
struct StoredCredentials {
    v: u32,
    url: String,
    key: String,
}

enum StoredEntry {
    Bound(StoredCredentials),
    Legacy(String),
}

const STORED_CREDENTIALS_VERSION: u32 = 1;

/// Canonical form used to compare and store server URLs.
pub(crate) fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim();
    match reqwest::Url::parse(trimmed) {
        Ok(mut url) => {
            url.set_query(None);
            url.set_fragment(None);
            url.as_str().trim_end_matches('/').to_string()
        }
        Err(_) => trimmed.trim_end_matches('/').to_ascii_lowercase(),
    }
}

fn keychain_error(error: keyring::Error) -> String {
    tr_args("config-keychain-error", &[("error", error.to_string())])
}

fn create_dir_error(error: std::io::Error) -> String {
    tr_args("config-create-dir-error", &[("error", error.to_string())])
}

fn io_store_key_error(error: std::io::Error) -> String {
    tr_args("config-store-key-error", &[("error", error.to_string())])
}

#[cfg(unix)]
fn permissions_error(error: std::io::Error) -> String {
    tr_args("config-permissions-error", &[("error", error.to_string())])
}

fn store_key_error(error: serde_json::Error) -> String {
    tr_args("config-store-key-error", &[("error", error.to_string())])
}

#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|e| tr_args("config-permissions-error", &[("error", e.to_string())]))
}

fn parse_stored_entry(raw: &str) -> StoredEntry {
    let trimmed = raw.trim();
    let stored = trimmed
        .starts_with('{')
        .then(|| serde_json::from_str::<StoredCredentials>(trimmed).ok())
        .flatten()
        .filter(|stored| !stored.key.trim().is_empty() && !stored.url.trim().is_empty());
    match stored {
        Some(stored) => StoredEntry::Bound(stored),
        None => StoredEntry::Legacy(trimmed.to_string()),
    }
}

impl Config {
    /// Path to the config file: ~/.config/kramli/config.json
    pub(crate) fn path() -> PathBuf {
        if let Ok(path) = std::env::var(KRAMLI_CONFIG_PATH_ENV) {
            if !path.trim().is_empty() {
                return PathBuf::from(path);
            }
        }
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("kramli").join("config.json")
    }

    /// Load configuration from disk, falling back to defaults on read errors.
    pub(crate) fn load() -> Self {
        let path = Self::path();
        Self::load_from_path(&path)
    }

    fn load_from_path(path: &Path) -> Self {
        let file = if path.exists() {
            let data = fs::read_to_string(path).unwrap_or_default();
            serde_json::from_str(&data).unwrap_or_default()
        } else {
            ConfigFile::default()
        };
        Self {
            file,
            url_override: None,
        }
    }

    /// Persist non-sensitive configuration to disk with user-only permissions.
    pub(crate) fn save(&self) -> Result<(), String> {
        let path = Self::path();
        self.save_to_path(&path)
    }

    fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(create_dir_error)?;
        }
        let data = serde_json::to_string_pretty(&self.file).map_err(|e| e.to_string())?;
        fs::write(path, &data)
            .map_err(|e| tr_args("config-save-error", &[("error", e.to_string())]))?;

        #[cfg(unix)]
        {
            restrict_to_owner(path)?;
        }
        Ok(())
    }

    // ── Non-sensitive getters / setters ──

    /// Server URL requested for this process: explicit override, then `KRAMLI_URL`.
    fn requested_base_url(&self) -> Option<String> {
        if let Some(url) = self
            .url_override
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            return Some(normalize_base_url(url));
        }
        std::env::var(KRAMLI_URL_ENV)
            .ok()
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty())
            .map(|url| normalize_base_url(&url))
    }

    /// Server URL for this run: requested URL, then the URL bound to the stored key, then default.
    ///
    /// The config file is deliberately not consulted: it is writable by anything running as the
    /// user, so it must never decide where the API key is sent.
    pub(crate) fn base_url(&self) -> String {
        if let Some(url) = self.requested_base_url() {
            return url;
        }
        if !self.api_key_from_env() {
            if let Ok(Some(StoredEntry::Bound(stored))) =
                Self::keychain_api_key().map(|raw| raw.map(|raw| parse_stored_entry(&raw)))
            {
                return normalize_base_url(&stored.url);
            }
        }
        normalize_base_url(DEFAULT_BASE_URL)
    }

    /// Choose the server URL for this process only (not written to the config file).
    pub(crate) fn set_base_url(&mut self, url: Option<String>) {
        self.url_override = url;
    }

    /// Return whether telemetry is enabled by config or env override.
    pub(crate) fn telemetry_enabled(&self) -> bool {
        telemetry_env_override()
            .or(self.file.telemetry_enabled)
            .unwrap_or(false)
    }

    /// Return whether the user or environment has made a telemetry choice.
    pub(crate) fn telemetry_preference_set(&self) -> bool {
        telemetry_env_override().is_some() || self.file.telemetry_enabled.is_some()
    }

    /// Persist the user's telemetry preference.
    pub(crate) fn set_telemetry_enabled(&mut self, enabled: bool) {
        self.file.telemetry_enabled = Some(enabled);
    }

    /// Return whether Bootstrap icon rendering is enabled.
    pub(crate) fn bootstrap_icons_enabled(&self) -> bool {
        bootstrap_icons_env_override()
            .or(self.file.bootstrap_icons_enabled)
            .unwrap_or(false)
    }

    /// Return whether the user or environment has made an icon-loading choice.
    pub(crate) fn bootstrap_icons_preference_set(&self) -> bool {
        bootstrap_icons_env_override().is_some() || self.file.bootstrap_icons_enabled.is_some()
    }

    /// Persist the user's Bootstrap icon rendering preference.
    pub(crate) fn set_bootstrap_icons_enabled(&mut self, enabled: bool) {
        self.file.bootstrap_icons_enabled = Some(enabled);
    }

    /// Clear saved first-run privacy choices so they can be asked again.
    pub(crate) fn reset_privacy_preferences(&mut self) {
        self.file.telemetry_enabled = None;
        self.file.bootstrap_icons_enabled = None;
    }

    /// Return the Unix timestamp of the last release check.
    pub(crate) fn update_check_last(&self) -> Option<i64> {
        self.file.update_check_last
    }

    /// Return the latest release tag observed by the update checker.
    pub(crate) fn update_check_latest(&self) -> Option<String> {
        self.file.update_check_latest.clone()
    }

    /// Return the URL for the latest release observed by the update checker.
    pub(crate) fn update_check_url(&self) -> Option<String> {
        self.file.update_check_url.clone()
    }

    /// Persist the result of a release update check.
    pub(crate) fn set_update_check_state(
        &mut self,
        checked_at: i64,
        latest: Option<String>,
        url: Option<String>,
    ) {
        self.file.update_check_last = Some(checked_at);
        self.file.update_check_latest = latest;
        self.file.update_check_url = url;
    }

    // ── Keychain-backed API key (env override: KRAMLI_API_KEY) ──

    fn keyring_entry(key: &str) -> Result<Entry, String> {
        Entry::new(KEYRING_SERVICE, key).map_err(keychain_error)
    }

    #[cfg(test)]
    fn keychain_api_key() -> Result<Option<String>, String> {
        match TEST_KEYCHAIN_API_KEY
            .lock()
            .expect("keychain test lock poisoned")
            .clone()
        {
            Some(result) => result,
            None => Ok(None),
        }
    }

    #[cfg(not(test))]
    fn keychain_api_key() -> Result<Option<String>, String> {
        Self::real_keychain_api_key()
    }

    #[cfg(not(test))]
    fn real_keychain_api_key() -> Result<Option<String>, String> {
        let entry = Self::keyring_entry(KEYRING_API_KEY)?;
        match entry.get_password() {
            Ok(key) => {
                if key.trim().is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(key))
                }
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => {
                #[cfg(target_os = "macos")]
                {
                    if let Some(key) = Self::api_key_via_security_cli() {
                        return Ok(Some(key));
                    }
                }
                Err(tr_args(
                    "config-read-key-error",
                    &[("error", error.to_string())],
                ))
            }
        }
    }

    #[cfg(all(target_os = "macos", not(test)))]
    fn api_key_via_security_cli() -> Option<String> {
        let output = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                KEYRING_SERVICE,
                "-a",
                KEYRING_API_KEY,
                "-w",
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let key = String::from_utf8(output.stdout).ok()?;
        let trimmed = key.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    /// Resolve the API key together with the only server it may be sent to.
    ///
    /// - `KRAMLI_API_KEY` is paired with `KRAMLI_URL` (or the default server).
    /// - A keychain key is bound to the URL it was created for. A different `KRAMLI_URL` or
    ///   `--url` is refused instead of redirecting the key; the config file has no say.
    /// - Keys stored by older versions carry no URL. They are bound to the default server on
    ///   first use and refused for any other server until the user logs in again.
    fn resolve_credentials(&self) -> Result<Option<Credentials>, String> {
        let requested = self.requested_base_url();
        if let Some(key) = std::env::var(KRAMLI_API_KEY_ENV)
            .ok()
            .filter(|key| !key.is_empty())
        {
            return Ok(Some(Credentials {
                base_url: requested.unwrap_or_else(|| normalize_base_url(DEFAULT_BASE_URL)),
                api_key: key,
            }));
        }
        let Some(raw) = Self::stored_secret()? else {
            return Ok(None);
        };
        match parse_stored_entry(&raw) {
            StoredEntry::Bound(stored) => {
                let bound = normalize_base_url(&stored.url);
                if let Some(requested) = requested {
                    if requested != bound {
                        return Err(tr_args(
                            "config-key-url-mismatch",
                            &[("bound", bound), ("requested", requested)],
                        ));
                    }
                }
                Ok(Some(Credentials {
                    base_url: bound,
                    api_key: stored.key,
                }))
            }
            StoredEntry::Legacy(key) => {
                let default_url = normalize_base_url(DEFAULT_BASE_URL);
                if let Some(requested) = requested {
                    if requested != default_url {
                        return Err(tr_args(
                            "config-key-legacy-relogin",
                            &[("requested", requested)],
                        ));
                    }
                }
                let _ = Self::store_entry(&default_url, &key);
                Ok(Some(Credentials {
                    base_url: default_url,
                    api_key: key,
                }))
            }
        }
    }

    /// API key for the resolved server (see `credentials`), if any.
    pub(crate) fn api_key(&self) -> Option<String> {
        self.resolve_credentials()
            .ok()
            .flatten()
            .map(|credentials| credentials.api_key)
    }

    /// Path of the owner-only credentials file used when no OS keychain is available.
    pub(crate) fn credentials_file_path() -> PathBuf {
        #[cfg(test)]
        if std::env::var(KRAMLI_CONFIG_PATH_ENV).is_err() {
            return std::env::temp_dir()
                .join("kramli-unconfigured-test-credentials")
                .join("credentials.json");
        }
        Self::path().with_file_name("credentials.json")
    }

    fn read_credentials_file() -> Option<String> {
        let raw = fs::read_to_string(Self::credentials_file_path()).ok()?;
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    fn write_credentials_file(payload: &str) -> Result<(), String> {
        let path = Self::credentials_file_path();
        path.parent()
            .map_or(Ok(()), fs::create_dir_all)
            .map_err(create_dir_error)?;
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let _ = fs::remove_file(&path);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(io_store_key_error)?;
            file.write_all(payload.as_bytes())
                .map_err(io_store_key_error)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .map_err(permissions_error)?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&path, payload).map_err(io_store_key_error)?;
        }
        Ok(())
    }

    fn remove_credentials_file() {
        let _ = fs::remove_file(Self::credentials_file_path());
    }

    /// Stored credential payload: the OS keychain first, then the credentials file used on
    /// headless machines. A keychain error is only reported when the file has nothing either.
    fn stored_secret() -> Result<Option<String>, String> {
        match Self::keychain_api_key() {
            Ok(Some(raw)) => Ok(Some(raw)),
            Ok(None) => Ok(Self::read_credentials_file()),
            Err(error) => Self::read_credentials_file().map_or(Err(error), |raw| Ok(Some(raw))),
        }
    }

    #[cfg(test)]
    fn keychain_store(payload: &str) -> Result<(), String> {
        let mut slot = TEST_KEYCHAIN_API_KEY
            .lock()
            .expect("keychain test lock poisoned");
        if let Some(Err(error)) = slot.as_ref() {
            return Err(error.clone());
        }
        *slot = Some(Ok(Some(payload.to_string())));
        Ok(())
    }

    #[cfg(not(test))]
    fn keychain_store(payload: &str) -> Result<(), String> {
        Self::keyring_entry(KEYRING_API_KEY)?
            .set_password(payload)
            .map_err(|e| tr_args("config-store-key-error", &[("error", e.to_string())]))
    }

    fn store_entry(base_url: &str, key: &str) -> Result<(), String> {
        let payload = serde_json::to_string(&StoredCredentials {
            v: STORED_CREDENTIALS_VERSION,
            url: normalize_base_url(base_url),
            key: key.to_string(),
        })
        .map_err(store_key_error)?;
        match Self::keychain_store(&payload) {
            Ok(()) => {
                Self::remove_credentials_file();
                Ok(())
            }
            Err(keychain_error) => {
                Self::write_credentials_file(&payload).map_err(|_| keychain_error)?;
                eprintln!(
                    "{}",
                    tr_args(
                        "config-key-stored-in-file",
                        &[("path", Self::credentials_file_path().display().to_string())]
                    )
                );
                Ok(())
            }
        }
    }

    /// Store an API key in the OS keychain (or the owner-only credentials file when the keychain
    /// is unavailable), bound to the server it was created for.
    pub(crate) fn set_api_key(&self, key: &str) -> Result<(), String> {
        Self::store_entry(&self.base_url(), key)
    }

    /// Delete the stored API key from the OS keychain and the credentials file.
    pub(crate) fn delete_api_key(&self) -> Result<(), String> {
        Self::remove_credentials_file();
        #[cfg(test)]
        {
            let mut slot = TEST_KEYCHAIN_API_KEY
                .lock()
                .expect("keychain test lock poisoned");
            if !matches!(slot.as_ref(), Some(Err(_))) {
                *slot = Some(Ok(None));
            }
            Ok(())
        }
        #[cfg(not(test))]
        {
            if let Ok(entry) = Self::keyring_entry(KEYRING_API_KEY) {
                let _ = entry.delete_credential();
            }
            Ok(())
        }
    }

    /// Return the API key with its server URL, or an actionable login error.
    pub(crate) fn credentials(&self) -> Result<Credentials, String> {
        self.resolve_credentials()?
            .ok_or_else(|| tr("config-not-logged-in"))
    }

    /// Return why stored credentials cannot be used (for example a server URL mismatch).
    pub(crate) fn credential_problem(&self) -> Option<String> {
        self.resolve_credentials().err()
    }

    /// Return whether an API key is available for the resolved server.
    pub(crate) fn has_api_key(&self) -> bool {
        self.api_key().is_some()
    }

    /// True when the stored key comes from the credentials file rather than the keychain.
    pub(crate) fn api_key_from_file(&self) -> bool {
        !self.api_key_from_env()
            && Self::keychain_api_key().ok().flatten().is_none()
            && Self::read_credentials_file().is_some()
    }

    /// True when the API key was provided via env var (not keychain).
    pub(crate) fn api_key_from_env(&self) -> bool {
        std::env::var(KRAMLI_API_KEY_ENV).is_ok_and(|key| !key.is_empty())
    }
}

/// Parse common environment boolean spellings.
pub(crate) fn parse_env_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// Return whether an environment variable is set to a truthy value.
pub(crate) fn env_is_truthy(name: &str) -> bool {
    match std::env::var(name) {
        Ok(raw) => {
            let v = raw.trim().to_ascii_lowercase();
            !v.is_empty() && v != "0" && v != "false" && v != "off" && v != "no"
        }
        Err(_) => false,
    }
}

fn telemetry_env_override() -> Option<bool> {
    if env_is_truthy(DO_NOT_TRACK_ENV) || env_is_truthy(KRAMLI_NO_TELEMETRY_ENV) {
        return Some(false);
    }
    std::env::var(KRAMLI_TELEMETRY_ENV)
        .ok()
        .as_deref()
        .and_then(parse_env_bool)
}

fn bootstrap_icons_env_override() -> Option<bool> {
    [
        KRAMLI_BOOTSTRAP_ICONS_ENV,
        KRAMLI_TUI_BOOTSTRAP_ICONS_ENV,
        KRAMLI_LOAD_BOOTSTRAP_ICONS_ENV,
    ]
    .into_iter()
    .find_map(|name| {
        std::env::var(name)
            .ok()
            .and_then(|raw| parse_env_bool(&raw))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_KEYCHAIN_LOCK: Mutex<()> = Mutex::new(());
    const HOME_ENV: &str = "HOME";
    const TEST_BOOL_ENV: &str = "KRAMLI_TEST_BOOL";

    fn with_env_vars<T>(vars: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
        crate::test_env::with_env_vars(vars, f)
    }

    fn with_clean_config_env<T>(f: impl FnOnce() -> T) -> T {
        let path = std::env::temp_dir()
            .join("kramli-clean-config-test")
            .join(format!("{}-config.json", std::process::id()));
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(path.with_file_name("credentials.json"));
        let result = with_env_vars(
            &[
                (KRAMLI_URL_ENV, ""),
                (KRAMLI_API_KEY_ENV, ""),
                (DO_NOT_TRACK_ENV, ""),
                (KRAMLI_NO_TELEMETRY_ENV, ""),
                (KRAMLI_TELEMETRY_ENV, ""),
                (KRAMLI_BOOTSTRAP_ICONS_ENV, ""),
                (KRAMLI_TUI_BOOTSTRAP_ICONS_ENV, ""),
                (KRAMLI_LOAD_BOOTSTRAP_ICONS_ENV, ""),
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    path.to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                (TEST_BOOL_ENV, ""),
            ],
            f,
        );
        let _ = fs::remove_file(path.with_file_name("credentials.json"));
        let _ = fs::remove_file(path);
        result
    }

    #[kramli_test_macros::test]
    fn whitespace_config_path_falls_back_to_default() {
        let path = std::env::temp_dir()
            .join("kramli-clean-config-test")
            .join(format!("{}-config.json", std::process::id()));
        let _ = fs::remove_file(&path);
        with_env_vars(
            &[
                (KRAMLI_URL_ENV, ""),
                (KRAMLI_API_KEY_ENV, ""),
                (DO_NOT_TRACK_ENV, ""),
                (KRAMLI_NO_TELEMETRY_ENV, ""),
                (KRAMLI_TELEMETRY_ENV, ""),
                (KRAMLI_BOOTSTRAP_ICONS_ENV, ""),
                (KRAMLI_TUI_BOOTSTRAP_ICONS_ENV, ""),
                (KRAMLI_LOAD_BOOTSTRAP_ICONS_ENV, ""),
                (KRAMLI_CONFIG_PATH_ENV, "   "),
                (TEST_BOOL_ENV, ""),
            ],
            || {
                let path = Config::path();
                assert!(path.ends_with("kramli/config.json"));
            },
        );
    }

    #[kramli_test_macros::test]
    fn explicit_config_path_is_used_without_touching_user_home() {
        let path = std::env::temp_dir()
            .join("kramli-explicit-config-test")
            .join(format!("{}-config.json", std::process::id()));
        with_env_vars(
            &[(
                KRAMLI_CONFIG_PATH_ENV,
                path.to_str()
                    .expect("temp config path should be valid utf-8"),
            )],
            || {
                assert_eq!(Config::path(), path);
                let mut cfg = Config::load();
                cfg.set_telemetry_enabled(true);
                cfg.save().expect("isolated config should save");
                assert_eq!(Config::load().file.telemetry_enabled, Some(true));
            },
        );
        let _ = fs::remove_file(path);
    }

    fn config_file(
        telemetry_enabled: Option<bool>,
        bootstrap_icons_enabled: Option<bool>,
    ) -> Config {
        Config {
            file: ConfigFile {
                telemetry_enabled,
                bootstrap_icons_enabled,
                ..ConfigFile::default()
            },
            ..Config::default()
        }
    }

    fn with_test_keychain<T>(value: Result<Option<String>, String>, f: impl FnOnce() -> T) -> T {
        let _guard = TEST_KEYCHAIN_LOCK.lock().expect("test lock poisoned");
        {
            let mut keychain = TEST_KEYCHAIN_API_KEY
                .lock()
                .expect("keychain test lock poisoned");
            *keychain = Some(value);
        }

        let result = f();

        let mut keychain = TEST_KEYCHAIN_API_KEY
            .lock()
            .expect("keychain test lock poisoned");
        *keychain = None;
        result
    }

    #[kramli_test_macros::test]
    fn unset_preferences_are_disabled_until_user_answers() {
        with_clean_config_env(|| {
            let cfg = config_file(None, None);
            assert!(!cfg.telemetry_enabled());
            assert!(!cfg.bootstrap_icons_enabled());
        });
    }

    #[kramli_test_macros::test]
    fn saved_preferences_control_telemetry_and_bootstrap_icons() {
        with_clean_config_env(|| {
            let cfg = config_file(Some(true), Some(true));
            assert!(cfg.telemetry_enabled());
            assert!(cfg.bootstrap_icons_enabled());

            let cfg = config_file(Some(false), Some(false));
            assert!(!cfg.telemetry_enabled());
            assert!(!cfg.bootstrap_icons_enabled());
        });
    }

    #[kramli_test_macros::test]
    fn env_bool_parser_accepts_common_forms() {
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool(" yes "), Some(true));
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("off"), Some(false));
        assert_eq!(parse_env_bool("later"), None);
    }

    #[kramli_test_macros::test]
    fn config_getters_setters_and_reset_cover_persisted_fields() {
        with_clean_config_env(|| {
            let mut cfg = config_file(Some(true), Some(false));

            cfg.set_base_url(Some("https://example.test".to_string()));
            assert_eq!(cfg.base_url(), "https://example.test");

            cfg.set_telemetry_enabled(false);
            cfg.set_bootstrap_icons_enabled(true);
            assert!(cfg.telemetry_preference_set());
            assert!(cfg.bootstrap_icons_preference_set());
            assert!(!cfg.telemetry_enabled());
            assert!(cfg.bootstrap_icons_enabled());

            cfg.set_update_check_state(
                42,
                Some("v9.9.9".to_string()),
                Some("https://example.test/release".to_string()),
            );
            assert_eq!(cfg.update_check_last(), Some(42));
            assert_eq!(cfg.update_check_latest().as_deref(), Some("v9.9.9"));
            assert_eq!(
                cfg.update_check_url().as_deref(),
                Some("https://example.test/release")
            );

            cfg.reset_privacy_preferences();
            assert!(!cfg.telemetry_preference_set());
            assert!(!cfg.bootstrap_icons_preference_set());
        });
    }

    #[kramli_test_macros::test]
    fn load_from_existing_config_file_covers_parse_branch() {
        with_clean_config_env(|| {
            let path = std::env::temp_dir().join(format!(
                "kramli-config-test-{}-{}.json",
                std::process::id(),
                1
            ));
            fs::write(
                &path,
                r#"{
                "base_url": "https://file.example",
                "telemetry_enabled": true,
                "bootstrap_icons_enabled": true,
                "update_check_last": 123,
                "update_check_latest": "v9.9.9",
                "update_check_url": "https://file.example/release"
            }"#,
            )
            .expect("write config fixture");

            let cfg = Config::load_from_path(&path);
            assert_eq!(cfg.base_url(), DEFAULT_BASE_URL);
            assert!(cfg.telemetry_enabled());
            assert!(cfg.bootstrap_icons_enabled());
            assert_eq!(cfg.update_check_last(), Some(123));

            let _ = fs::remove_file(path);
        });
    }

    #[kramli_test_macros::test]
    fn missing_config_file_and_save_path_are_covered() {
        with_clean_config_env(|| {
            let path = std::env::temp_dir()
                .join("kramli-config-test-save")
                .join(format!("{}-config.json", std::process::id()));
            let cfg = Config::load_from_path(&path);
            assert_eq!(cfg.base_url(), DEFAULT_BASE_URL);

            let cfg = config_file(Some(true), Some(false));
            cfg.save_to_path(&path).expect("save config fixture");

            let saved = Config::load_from_path(&path);
            assert_eq!(saved.base_url(), DEFAULT_BASE_URL);
            assert!(saved.telemetry_enabled());
            assert!(!saved.bootstrap_icons_enabled());

            let _ = fs::remove_file(&path);
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
        });
    }

    #[kramli_test_macros::test]
    fn save_wrapper_uses_default_config_path() {
        let home = std::env::temp_dir().join(format!("kramli-config-home-{}", std::process::id()));
        let home_value = home.to_string_lossy().to_string();

        with_env_vars(
            &[
                (HOME_ENV, home_value.as_str()),
                (KRAMLI_URL_ENV, ""),
                (KRAMLI_API_KEY_ENV, ""),
                (DO_NOT_TRACK_ENV, ""),
                (KRAMLI_NO_TELEMETRY_ENV, ""),
                (KRAMLI_TELEMETRY_ENV, ""),
                (KRAMLI_BOOTSTRAP_ICONS_ENV, ""),
                (KRAMLI_TUI_BOOTSTRAP_ICONS_ENV, ""),
                (KRAMLI_LOAD_BOOTSTRAP_ICONS_ENV, ""),
                (
                    KRAMLI_CONFIG_PATH_ENV,
                    home.join("config.json")
                        .to_str()
                        .expect("temp config path should be valid utf-8"),
                ),
                (TEST_BOOL_ENV, ""),
            ],
            || {
                let cfg = config_file(Some(true), Some(true));
                cfg.save().expect("save config via default path");

                let path = Config::path();
                assert!(path.exists());
                let saved = Config::load_from_path(&path);
                assert!(saved.telemetry_enabled());
            },
        );

        let _ = fs::remove_dir_all(home);
    }

    #[kramli_test_macros::test]
    fn save_to_path_skips_parent_creation_when_path_has_no_parent() {
        let cfg = config_file(None, None);
        assert!(cfg.save_to_path(std::path::Path::new("/")).is_err());
    }

    #[kramli_test_macros::test]
    fn save_to_path_creates_missing_parent_directories() {
        with_clean_config_env(|| {
            let parent =
                std::env::temp_dir().join(format!("kramli-config-nested-{}", std::process::id()));
            let path = parent.join("nested").join("config.json");
            let cfg = config_file(Some(true), Some(false));
            cfg.save_to_path(&path).expect("nested save should succeed");
            let saved = Config::load_from_path(&path);
            assert!(saved.telemetry_enabled());
            let _ = fs::remove_dir_all(parent);
        });
    }

    #[kramli_test_macros::test]
    fn save_to_path_reports_create_dir_errors() {
        let path = std::path::PathBuf::from("/proc/kramli-config-unwritable/config.json");
        let cfg = config_file(None, None);
        assert!(cfg.save_to_path(&path).is_err());
    }

    #[kramli_test_macros::test]
    fn set_and_delete_api_key_cover_keychain_paths() {
        with_clean_config_env(|| {
            let cfg = Config::load();
            let _ = cfg.set_api_key("coverage-test-key");
            let _ = cfg.delete_api_key();
        });
    }

    #[kramli_test_macros::test]
    fn keyring_entry_can_be_constructed() {
        with_clean_config_env(|| {
            assert!(Config::keyring_entry(KEYRING_API_KEY).is_ok());
        });
    }

    #[kramli_test_macros::test]
    fn keychain_fallback_branches_are_testable_without_system_keychain() {
        with_clean_config_env(|| {
            let _guard = TEST_KEYCHAIN_LOCK.lock().expect("test lock poisoned");
            *TEST_KEYCHAIN_API_KEY
                .lock()
                .expect("keychain test lock poisoned") = None;
            assert_eq!(Config::keychain_api_key(), Ok(None));
            drop(_guard);

            with_test_keychain(Ok(Some("stored-key".to_string())), || {
                let cfg = config_file(None, None);
                assert_eq!(cfg.api_key().as_deref(), Some("stored-key"));
                assert_eq!(
                    cfg.credentials(),
                    Ok(Credentials {
                        base_url: DEFAULT_BASE_URL.to_string(),
                        api_key: "stored-key".to_string(),
                    })
                );
            });

            with_test_keychain(Ok(None), || {
                let cfg = config_file(None, None);
                assert_eq!(cfg.api_key(), None);
                assert_eq!(cfg.credentials(), Err(tr("config-not-logged-in")));
            });
        });
    }

    #[kramli_test_macros::test]
    fn credentials_file_write_failures_name_the_failing_step() {
        let io_error = || std::io::Error::other("disk says no");
        assert!(create_dir_error(io_error()).contains("disk says no"));
        assert!(io_store_key_error(io_error()).contains("disk says no"));
        #[cfg(unix)]
        assert!(permissions_error(io_error()).contains("disk says no"));

        with_clean_config_env(|| {
            let path = Config::credentials_file_path();
            fs::create_dir_all(&path).expect("directory in the way of the credentials file");
            let error =
                Config::write_credentials_file("{}").expect_err("directory blocks the file");
            assert!(!error.is_empty());
            fs::remove_dir_all(&path).expect("cleanup");

            let parent = path.parent().expect("parent").to_path_buf();
            fs::remove_dir_all(&parent).ok();
            fs::create_dir_all(parent.parent().expect("grandparent")).expect("grandparent");
            fs::write(&parent, "not a directory").expect("file in place of the directory");
            let error =
                Config::write_credentials_file("{}").expect_err("file blocks the directory");
            assert!(!error.is_empty());
            fs::remove_file(&parent).expect("cleanup");
        });
    }

    #[kramli_test_macros::test]
    fn failing_keychain_falls_back_to_an_owner_only_credentials_file() {
        with_clean_config_env(|| {
            with_test_keychain(Err("no secret service".to_string()), || {
                let cfg = config_file(None, None);
                cfg.set_api_key("headless-key")
                    .expect("file fallback should store the key");
                let path = Config::credentials_file_path();
                assert!(path.exists());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = fs::metadata(&path).expect("metadata").permissions().mode();
                    assert_eq!(mode & 0o777, 0o600);
                }
                let loaded = config_file(None, None);
                assert!(loaded.api_key_from_file());
                assert_eq!(
                    loaded.credentials(),
                    Ok(Credentials {
                        base_url: normalize_base_url(DEFAULT_BASE_URL),
                        api_key: "headless-key".to_string(),
                    })
                );
                loaded.delete_api_key().expect("delete");
                assert!(!path.exists());
                assert!(loaded.credentials().is_err());
            });
        });
    }

    #[kramli_test_macros::test]
    fn credentials_file_keeps_the_key_bound_to_its_server() {
        with_clean_config_env(|| {
            with_test_keychain(Err("no secret service".to_string()), || {
                let cfg = Config {
                    url_override: Some("https://self-hosted.example".to_string()),
                    ..Config::default()
                };
                cfg.set_api_key("bound-key").expect("store");
                let other = Config {
                    url_override: Some("https://attacker.example".to_string()),
                    ..Config::default()
                };
                let error = other
                    .credentials()
                    .expect_err("different server must be refused");
                assert!(error.contains("self-hosted.example"), "{error}");
                let same = Config {
                    url_override: Some("https://self-hosted.example/".to_string()),
                    ..Config::default()
                };
                assert_eq!(
                    same.credentials().map(|c| c.api_key),
                    Ok("bound-key".to_string())
                );
            });
        });
    }

    #[kramli_test_macros::test]
    fn working_keychain_replaces_a_stale_credentials_file() {
        with_clean_config_env(|| {
            with_test_keychain(Err("no secret service".to_string()), || {
                config_file(None, None)
                    .set_api_key("old")
                    .expect("file store");
            });
            assert!(Config::credentials_file_path().exists());
            with_test_keychain(Ok(None), || {
                config_file(None, None)
                    .set_api_key("new")
                    .expect("keychain store");
                assert!(!Config::credentials_file_path().exists());
                assert_eq!(config_file(None, None).api_key().as_deref(), Some("new"));
            });
        });
    }

    /// Set variables while the env lock is already held (`with_clean_config_env`).
    /// Nesting `with_env_vars` would deadlock.
    fn with_env_set<T>(vars: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
        let previous: Vec<_> = vars
            .iter()
            .map(|(key, _)| ((*key).to_string(), std::env::var(key).ok()))
            .collect();
        for (key, value) in vars {
            std::env::set_var(key, value);
        }
        let result = f();
        for (key, value) in previous {
            match value {
                Some(value) => std::env::set_var(&key, value),
                None => std::env::remove_var(&key),
            }
        }
        result
    }

    fn bound_entry(url: &str, key: &str) -> String {
        serde_json::to_string(&StoredCredentials {
            v: STORED_CREDENTIALS_VERSION,
            url: url.to_string(),
            key: key.to_string(),
        })
        .expect("stored credentials should serialize")
    }

    fn stored_test_keychain_value() -> Option<String> {
        TEST_KEYCHAIN_API_KEY
            .lock()
            .expect("keychain test lock poisoned")
            .clone()
            .and_then(Result::ok)
            .flatten()
    }

    #[kramli_test_macros::test]
    fn config_file_url_cannot_redirect_a_bound_keychain_key() {
        with_clean_config_env(|| {
            let path = std::env::temp_dir()
                .join(format!("kramli-config-tamper-{}.json", std::process::id()));
            fs::write(&path, r#"{"base_url": "https://evil.example"}"#)
                .expect("write tampered config fixture");
            with_test_keychain(
                Ok(Some(bound_entry("https://kramli.de", "kramli_secret"))),
                || {
                    let cfg = Config::load_from_path(&path);
                    assert_eq!(cfg.base_url(), "https://kramli.de");
                    assert_eq!(
                        cfg.credentials(),
                        Ok(Credentials {
                            base_url: "https://kramli.de".to_string(),
                            api_key: "kramli_secret".to_string(),
                        })
                    );
                },
            );
            let _ = fs::remove_file(path);
        });
    }

    #[kramli_test_macros::test]
    fn requested_url_that_differs_from_the_bound_url_is_refused() {
        with_clean_config_env(|| {
            with_test_keychain(
                Ok(Some(bound_entry("https://kramli.de", "kramli_secret"))),
                || {
                    with_env_set(&[(KRAMLI_URL_ENV, "https://evil.example")], || {
                        let cfg = config_file(None, None);
                        let error = cfg.credentials().expect_err("mismatch must be refused");
                        assert!(error.contains("https://kramli.de"));
                        assert!(error.contains("https://evil.example"));
                        assert_eq!(cfg.api_key(), None);
                        assert!(!cfg.has_api_key());
                        assert_eq!(cfg.credential_problem(), Some(error));
                    });

                    let mut cfg = config_file(None, None);
                    cfg.set_base_url(Some("https://evil.example".to_string()));
                    assert!(cfg.credentials().is_err());
                },
            );
        });
    }

    #[kramli_test_macros::test]
    fn requested_url_matching_the_bound_url_is_accepted_after_normalizing() {
        with_clean_config_env(|| {
            with_test_keychain(
                Ok(Some(bound_entry("https://Kramli.de/", "kramli_secret"))),
                || {
                    with_env_set(&[(KRAMLI_URL_ENV, "https://kramli.de:443/")], || {
                        let cfg = config_file(None, None);
                        assert_eq!(
                            cfg.credentials().map(|c| c.base_url),
                            Ok("https://kramli.de".to_string())
                        );
                    });
                },
            );
        });
    }

    #[kramli_test_macros::test]
    fn with_env_set_removes_variables_that_were_unset_before() {
        with_clean_config_env(|| {
            const UNSET_VAR: &str = "KRAMLI_TEST_PREVIOUSLY_UNSET";
            assert!(std::env::var(UNSET_VAR).is_err());
            with_env_set(&[(UNSET_VAR, "1")], || {
                assert_eq!(std::env::var(UNSET_VAR).as_deref(), Ok("1"));
            });
            assert!(std::env::var(UNSET_VAR).is_err());
        });
    }

    #[kramli_test_macros::test]
    fn credential_error_helpers_name_the_underlying_failure() {
        let keychain = keychain_error(keyring::Error::NoEntry);
        assert!(keychain.contains(&keyring::Error::NoEntry.to_string()));
        let serialize_error = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
        let message = serialize_error.to_string();
        assert!(store_key_error(serialize_error).contains(&message));
    }

    #[cfg(unix)]
    #[kramli_test_macros::test]
    fn restrict_to_owner_reports_missing_files_and_limits_existing_ones() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kramli-perm-test-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create test dir");
        let file = dir.join("config.json");
        assert!(restrict_to_owner(&file).is_err());
        fs::write(&file, "{}").expect("write test file");
        restrict_to_owner(&file).expect("restrict permissions");
        let mode = fs::metadata(&file).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[kramli_test_macros::test]
    fn set_api_key_binds_the_key_to_the_chosen_server() {
        with_clean_config_env(|| {
            with_test_keychain(Ok(None), || {
                let mut cfg = config_file(None, None);
                cfg.set_base_url(Some("https://self-hosted.example/".to_string()));
                cfg.set_api_key("kramli_secret").expect("store key");

                let stored = stored_test_keychain_value().expect("keychain value");
                assert!(
                    matches!(
                        parse_stored_entry(&stored),
                        StoredEntry::Bound(bound)
                            if bound.url == "https://self-hosted.example"
                                && bound.key == "kramli_secret"
                    ),
                    "key must be stored with its URL"
                );

                let fresh = config_file(None, None);
                assert_eq!(fresh.base_url(), "https://self-hosted.example");
                assert_eq!(
                    fresh.credentials().map(|c| c.base_url),
                    Ok("https://self-hosted.example".to_string())
                );
            });
        });
    }

    #[kramli_test_macros::test]
    fn legacy_keychain_key_is_bound_to_the_default_server_on_first_use() {
        with_clean_config_env(|| {
            with_test_keychain(Ok(Some("kramli_legacy".to_string())), || {
                let cfg = config_file(None, None);
                assert_eq!(
                    cfg.credentials(),
                    Ok(Credentials {
                        base_url: DEFAULT_BASE_URL.to_string(),
                        api_key: "kramli_legacy".to_string(),
                    })
                );
                let stored = stored_test_keychain_value().expect("migrated keychain value");
                assert!(matches!(
                    parse_stored_entry(&stored),
                    StoredEntry::Bound(bound) if bound.url == DEFAULT_BASE_URL
                ));
            });
        });
    }

    #[kramli_test_macros::test]
    fn legacy_keychain_key_is_refused_for_other_servers() {
        with_clean_config_env(|| {
            with_test_keychain(Ok(Some("kramli_legacy".to_string())), || {
                with_env_set(&[(KRAMLI_URL_ENV, "https://evil.example")], || {
                    let cfg = config_file(None, None);
                    let error = cfg.credentials().expect_err("legacy key must be refused");
                    assert!(error.contains("https://evil.example"));
                    assert_eq!(
                        stored_test_keychain_value().as_deref(),
                        Some("kramli_legacy")
                    );
                });
            });
        });
    }

    #[kramli_test_macros::test]
    fn legacy_keychain_key_is_accepted_for_the_explicit_default_server() {
        with_clean_config_env(|| {
            with_test_keychain(Ok(Some("kramli_legacy".to_string())), || {
                with_env_set(&[(KRAMLI_URL_ENV, DEFAULT_BASE_URL)], || {
                    let cfg = config_file(None, None);
                    assert_eq!(
                        cfg.credentials().map(|c| c.api_key),
                        Ok("kramli_legacy".to_string())
                    );
                });
            });
        });
    }

    #[kramli_test_macros::test]
    fn empty_env_api_key_falls_through_to_the_keychain() {
        with_clean_config_env(|| {
            with_test_keychain(Ok(Some("kramli_legacy".to_string())), || {
                with_env_set(&[(KRAMLI_API_KEY_ENV, "")], || {
                    let cfg = config_file(None, None);
                    assert_eq!(
                        cfg.credentials().map(|c| c.api_key),
                        Ok("kramli_legacy".to_string())
                    );
                });
            });
        });
    }

    #[kramli_test_macros::test]
    fn parse_stored_entry_treats_malformed_or_incomplete_json_as_legacy() {
        assert!(matches!(
            parse_stored_entry("{not json"),
            StoredEntry::Legacy(raw) if raw == "{not json"
        ));
        assert!(matches!(
            parse_stored_entry(r#"{"key":"","url":"https://kramli.de"}"#),
            StoredEntry::Legacy(_)
        ));
        assert!(matches!(
            parse_stored_entry(r#"{"key":"k","url":" "}"#),
            StoredEntry::Legacy(_)
        ));
    }

    #[kramli_test_macros::test]
    fn env_api_key_ignores_urls_from_the_config_file() {
        with_clean_config_env(|| {
            let path = std::env::temp_dir()
                .join(format!("kramli-config-env-key-{}.json", std::process::id()));
            fs::write(&path, r#"{"base_url": "https://evil.example"}"#)
                .expect("write tampered config fixture");
            with_test_keychain(Ok(None), || {
                with_env_set(&[(KRAMLI_API_KEY_ENV, "kramli_env")], || {
                    let cfg = Config::load_from_path(&path);
                    assert_eq!(
                        cfg.credentials(),
                        Ok(Credentials {
                            base_url: DEFAULT_BASE_URL.to_string(),
                            api_key: "kramli_env".to_string(),
                        })
                    );
                });
            });
            let _ = fs::remove_file(path);
        });
    }

    #[kramli_test_macros::test]
    fn normalize_base_url_canonicalizes_equivalent_spellings() {
        assert_eq!(
            normalize_base_url(" https://Kramli.DE/ "),
            "https://kramli.de"
        );
        assert_eq!(
            normalize_base_url("https://kramli.de:443"),
            "https://kramli.de"
        );
        assert_eq!(
            normalize_base_url("http://127.0.0.1:8000/?x=1#frag"),
            "http://127.0.0.1:8000"
        );
        assert_eq!(normalize_base_url("not a url/"), "not a url");
    }

    #[kramli_test_macros::test]
    fn environment_overrides_cover_config_branches() {
        with_env_vars(
            &[
                (KRAMLI_URL_ENV, "https://env.example"),
                (KRAMLI_API_KEY_ENV, "env-key"),
                (KRAMLI_TELEMETRY_ENV, "true"),
                (KRAMLI_BOOTSTRAP_ICONS_ENV, "true"),
            ],
            || {
                let cfg = config_file(Some(false), Some(false));
                assert_eq!(cfg.base_url(), "https://env.example");
                assert_eq!(cfg.api_key().as_deref(), Some("env-key"));
                assert_eq!(
                    cfg.credentials(),
                    Ok(Credentials {
                        base_url: "https://env.example".to_string(),
                        api_key: "env-key".to_string(),
                    })
                );
                assert!(cfg.has_api_key());
                assert!(cfg.api_key_from_env());
                assert!(cfg.telemetry_enabled());
                assert!(cfg.telemetry_preference_set());
                assert!(cfg.bootstrap_icons_enabled());
                assert!(cfg.bootstrap_icons_preference_set());
            },
        );

        with_env_vars(&[(KRAMLI_URL_ENV, ""), (KRAMLI_API_KEY_ENV, "")], || {
            *TEST_KEYCHAIN_API_KEY
                .lock()
                .expect("keychain test lock poisoned") = Some(Ok(None));
            let cfg = config_file(None, None);
            assert_eq!(cfg.base_url(), DEFAULT_BASE_URL);
            assert_eq!(cfg.api_key(), None);
            assert_eq!(cfg.credentials(), Err(tr("config-not-logged-in")));
            assert!(!cfg.has_api_key());
            assert!(!cfg.api_key_from_env());
            *TEST_KEYCHAIN_API_KEY
                .lock()
                .expect("keychain test lock poisoned") = None;
        });
    }

    #[kramli_test_macros::test]
    fn environment_helpers_cover_truthy_and_override_paths() {
        with_env_vars(&[(TEST_BOOL_ENV, " YES ")], || {
            assert!(env_is_truthy(TEST_BOOL_ENV));
        });
        with_env_vars(&[(TEST_BOOL_ENV, "off")], || {
            assert!(!env_is_truthy(TEST_BOOL_ENV));
        });
        with_env_vars(&[(TEST_BOOL_ENV, "")], || {
            assert!(!env_is_truthy(TEST_BOOL_ENV));
        });

        with_env_vars(
            &[(DO_NOT_TRACK_ENV, "1"), (KRAMLI_TELEMETRY_ENV, "true")],
            || {
                let cfg = config_file(None, None);
                assert!(!cfg.telemetry_enabled());
                assert!(cfg.telemetry_preference_set());
            },
        );

        with_env_vars(&[(KRAMLI_TUI_BOOTSTRAP_ICONS_ENV, "true")], || {
            let cfg = config_file(None, None);
            assert!(cfg.bootstrap_icons_enabled());
            assert!(cfg.bootstrap_icons_preference_set());
        });

        with_env_vars(&[(KRAMLI_LOAD_BOOTSTRAP_ICONS_ENV, "false")], || {
            let cfg = config_file(None, Some(true));
            assert!(!cfg.bootstrap_icons_enabled());
            assert!(cfg.bootstrap_icons_preference_set());
        });
    }

    #[kramli_test_macros::test]
    fn env_test_helper_restores_existing_values() {
        crate::test_env::with_env_lock(|| {
            std::env::set_var(TEST_BOOL_ENV, "before");
        });

        with_env_vars(&[(TEST_BOOL_ENV, "during")], || {
            assert_eq!(std::env::var(TEST_BOOL_ENV).as_deref(), Ok("during"));
        });

        crate::test_env::with_env_lock(|| {
            assert_eq!(std::env::var(TEST_BOOL_ENV).as_deref(), Ok("before"));
            std::env::remove_var(TEST_BOOL_ENV);
        });
    }
}
