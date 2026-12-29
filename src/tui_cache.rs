//! Persistent, read-through snapshots used to render the TUI before refresh.
//!
//! This cache deliberately has no mutation queue. API calls remain the source
//! of truth; after startup renders a snapshot, the caller should refresh it in
//! the background and persist the new server snapshot.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::calendar_events::CalendarRange;
use crate::config::Config;
use crate::models::{ListItem, ShoppingList};

const CACHE_FILE_NAME: &str = "tui-cache.json";
#[allow(dead_code)]
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Last successfully fetched TUI data, suitable for immediate startup rendering.
///
/// All fields are defaulted for forwards/backwards-compatible JSON loading.
/// `items_by_list` distinguishes an uncached list (`None` from
/// [`Self::items_for_list`]) from a cached list with no items (`Some(&[])`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub(crate) struct TuiCache {
    /// Display name returned with the cached account profile, if available.
    pub(crate) profile_name: Option<String>,
    /// Account appearance choices shared with web and mobile.
    pub(crate) theme_preferences: crate::tui::theme::ThemePreferences,
    /// Most recently fetched list overview.
    pub(crate) lists: Vec<ShoppingList>,
    /// Item snapshots keyed by the API list id.
    pub(crate) items_by_list: BTreeMap<i64, Vec<ListItem>>,
    /// Complete note payloads keyed by the API list id.
    pub(crate) note_details: BTreeMap<i64, Value>,
    /// Last fetched calendar ranges, keyed by scope, list, dates and filter.
    pub(crate) calendar_ranges: BTreeMap<String, CalendarRange>,
    /// Downloaded image bytes keyed by their canonical URL.
    pub(crate) images: BTreeMap<String, Vec<u8>>,
    /// Snapshot creation time in seconds since the Unix epoch; zero for legacy data.
    pub(crate) saved_at: u64,
}

#[allow(dead_code)]
impl TuiCache {
    /// Construct a freshly fetched snapshot and stamp it with the current time.
    pub(crate) fn new(
        profile_name: Option<String>,
        theme_preferences: crate::tui::theme::ThemePreferences,
        lists: Vec<ShoppingList>,
        items_by_list: BTreeMap<i64, Vec<ListItem>>,
        note_details: BTreeMap<i64, Value>,
        calendar_ranges: BTreeMap<String, CalendarRange>,
        images: BTreeMap<String, Vec<u8>>,
    ) -> Self {
        let mut cache = Self {
            profile_name,
            theme_preferences,
            lists,
            items_by_list,
            note_details,
            calendar_ranges,
            images,
            saved_at: 0,
        };
        cache.touch();
        cache
    }

    /// Path beside the Kramli configuration file.
    pub(crate) fn path() -> PathBuf {
        Config::path().with_file_name(CACHE_FILE_NAME)
    }

    /// Load the last snapshot, returning an empty cache on any read/JSON error.
    ///
    /// Cache misses and corruption are intentionally non-fatal: a background
    /// API refresh can repopulate the UI without recovery UI or a panic.
    pub(crate) fn load() -> Self {
        fs::read(Self::path())
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    /// Persist this snapshot with owner-only permissions and atomic replacement.
    ///
    /// The write uses a uniquely created temporary sibling followed by rename,
    /// so readers see either the previous complete JSON or the new complete JSON.
    /// Errors are returned for optional best-effort reporting; no prior snapshot
    /// is removed on failure.
    pub(crate) fn save(&self) -> Result<(), String> {
        let path = Self::path();
        let data = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("could not serialize TUI cache: {error}"))?;

        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "could not create TUI cache directory {}: {error}",
                    parent.display()
                )
            })?;
        }

        let temporary = TemporaryCacheFile::create(&path)?;
        temporary.write_and_rename(&data, &path)
    }

    /// Cached items for a list, or `None` if that list was never cached.
    pub(crate) fn items_for_list(&self, list_id: i64) -> Option<&[ListItem]> {
        self.items_by_list.get(&list_id).map(Vec::as_slice)
    }

    /// Items for the current selection without waiting for a network response.
    pub(crate) fn items_for_selected_list(
        &self,
        selected_list_id: Option<i64>,
    ) -> Option<&[ListItem]> {
        selected_list_id.and_then(|list_id| self.items_for_list(list_id))
    }

    /// All cached item snapshots for callers pre-caching every known list.
    pub(crate) fn all_list_items(&self) -> &BTreeMap<i64, Vec<ListItem>> {
        &self.items_by_list
    }

    fn touch(&mut self) {
        self.saved_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
    }
}

#[allow(dead_code)]
struct TemporaryCacheFile {
    path: PathBuf,
    file: Option<File>,
}

impl TemporaryCacheFile {
    fn create(destination: &Path) -> Result<Self, String> {
        let parent = destination.parent().unwrap_or_else(|| Path::new("."));
        let file_name = destination
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(CACHE_FILE_NAME);

        for _ in 0..16 {
            let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                ".{file_name}.{}.{}.tmp",
                std::process::id(),
                sequence
            ));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!(
                        "could not create temporary TUI cache {}: {error}",
                        path.display()
                    ));
                }
            }
        }

        Err(format!(
            "could not allocate a temporary TUI cache beside {}",
            destination.display()
        ))
    }

    fn write_and_rename(mut self, data: &[u8], destination: &Path) -> Result<(), String> {
        let result = (|| -> io::Result<()> {
            let file = self
                .file
                .as_mut()
                .ok_or_else(|| io::Error::other("temporary TUI cache is already closed"))?;
            file.write_all(data)?;
            file.sync_all()?;
            self.file = None;
            fs::rename(&self.path, destination)?;
            Ok(())
        })();

        result.map_err(|error| {
            format!(
                "could not atomically save TUI cache {}: {error}",
                destination.display()
            )
        })
    }
}

impl Drop for TemporaryCacheFile {
    fn drop(&mut self) {
        self.file = None;
        if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;
    use crate::test_env::with_env_vars_async;

    static TEST_DIRECTORY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let sequence = TEST_DIRECTORY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kramli-tui-cache-test-{}-{label}-{sequence}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create isolated cache test directory");
            Self(path)
        }

        fn config_path(&self) -> PathBuf {
            self.0.join("config.json")
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_list(id: i64, name: &str) -> ShoppingList {
        serde_json::from_value(json!({"id": id, "name": name}))
            .expect("sample list should deserialize")
    }

    fn sample_item(id: i64, list_id: i64, text: &str) -> ListItem {
        serde_json::from_value(json!({"id": id, "list_id": list_id, "text": text}))
            .expect("sample item should deserialize")
    }

    #[kramli_test_macros::tokio_test]
    async fn cache_round_trip_provides_selected_and_all_list_previews() {
        let directory = TestDirectory::new("round-trip");
        let config_path = directory.config_path();
        let config_path_text = config_path.to_string_lossy().into_owned();

        with_env_vars_async(&[("KRAMLI_CONFIG_PATH", &config_path_text)], || async {
            let items =
                BTreeMap::from([(7, vec![sample_item(70, 7, "Oat milk")]), (8, Vec::new())]);
            let cache = TuiCache::new(
                Some("Ada".to_string()),
                crate::tui::theme::ThemePreferences {
                    theme_preference: Some("dark".into()),
                    accent_color: Some("3b82f6".into()),
                },
                vec![sample_list(7, "Groceries"), sample_list(8, "Empty")],
                items,
                BTreeMap::from([(
                    8,
                    serde_json::json!({"list_type": "note", "note_version": 1, "note_content": "Cached"}),
                )]),
                BTreeMap::new(),
                BTreeMap::from([("https://example.test/image.png".into(), vec![1, 2, 3])]),
            );
            cache.save().expect("cache snapshot should save");

            assert_eq!(TuiCache::path(), directory.0.join(CACHE_FILE_NAME));
            let loaded = TuiCache::load();
            assert_eq!(loaded.profile_name.as_deref(), Some("Ada"));
            assert_eq!(loaded.theme_preferences, cache.theme_preferences);
            assert!(loaded.calendar_ranges.is_empty());
            assert_eq!(loaded.images["https://example.test/image.png"], [1, 2, 3]);
            assert_eq!(loaded.saved_at, cache.saved_at);
            assert_eq!(loaded.lists.len(), 2);
            assert_eq!(loaded.lists[0].name, "Groceries");
            assert_eq!(
                loaded.items_for_selected_list(Some(7)).unwrap()[0].text,
                "Oat milk"
            );
            assert!(loaded
                .items_for_selected_list(Some(8))
                .expect("empty list should have a cached snapshot")
                .is_empty());
            assert!(loaded.items_for_selected_list(None).is_none());
            assert!(loaded.items_for_list(999).is_none());
            assert_eq!(loaded.all_list_items().len(), 2);
            assert_eq!(
                loaded.note_details[&8]["note_content"].as_str(),
                Some("Cached")
            );

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(TuiCache::path())
                    .expect("saved cache metadata")
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o600);
            }

            let temporary_files = fs::read_dir(&directory.0)
                .expect("read cache directory")
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
                .count();
            assert_eq!(temporary_files, 0, "atomic save must clean temporary files");
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn corrupt_cache_falls_back_to_empty_snapshot() {
        let directory = TestDirectory::new("corrupt");
        let config_path_text = directory.config_path().to_string_lossy().into_owned();

        with_env_vars_async(&[("KRAMLI_CONFIG_PATH", &config_path_text)], || async {
            fs::write(directory.0.join(CACHE_FILE_NAME), b"{not valid JSON")
                .expect("write corrupt cache fixture");
            let loaded = TuiCache::load();
            assert!(loaded.profile_name.is_none());
            assert!(loaded.lists.is_empty());
            assert!(loaded.all_list_items().is_empty());
            assert_eq!(loaded.saved_at, 0);
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn partial_legacy_cache_uses_field_defaults() {
        let directory = TestDirectory::new("legacy");
        let config_path_text = directory.config_path().to_string_lossy().into_owned();

        with_env_vars_async(&[("KRAMLI_CONFIG_PATH", &config_path_text)], || async {
            fs::write(
                directory.0.join(CACHE_FILE_NAME),
                br#"{"profile_name":"Legacy","lists":[]}"#,
            )
            .expect("write partial legacy fixture");
            let loaded = TuiCache::load();
            assert_eq!(loaded.profile_name.as_deref(), Some("Legacy"));
            assert!(loaded.all_list_items().is_empty());
            assert_eq!(loaded.saved_at, 0);
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn temporary_cache_file_recovers_from_name_collisions() {
        let directory = TestDirectory::new("collision");
        let destination = directory.0.join(CACHE_FILE_NAME);
        TEMP_FILE_SEQUENCE.store(0, Ordering::Relaxed);
        let collision = directory
            .0
            .join(format!(".{CACHE_FILE_NAME}.{}.0.tmp", std::process::id()));
        fs::write(&collision, b"existing temporary file").expect("write collision fixture");
        let temporary = TemporaryCacheFile::create(&destination).expect("retry a collision");
        temporary
            .write_and_rename(b"new snapshot", &destination)
            .expect("write replacement");
        assert_eq!(fs::read(&destination).unwrap(), b"new snapshot");
        assert_eq!(fs::read(&collision).unwrap(), b"existing temporary file");
    }

    #[kramli_test_macros::tokio_test]
    async fn temporary_cache_file_errors_preserve_existing_data() {
        let directory = TestDirectory::new("temporary-errors");
        let destination = directory.0.join(CACHE_FILE_NAME);
        fs::write(&destination, b"old snapshot").expect("write old cache");
        TEMP_FILE_SEQUENCE.store(0, Ordering::Relaxed);
        for _ in 0..16 {
            let path = directory.0.join(format!(
                ".{CACHE_FILE_NAME}.{}.{}.tmp",
                std::process::id(),
                TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::write(path, b"collision").expect("write collision fixture");
        }
        TEMP_FILE_SEQUENCE.store(0, Ordering::Relaxed);
        let error = match TemporaryCacheFile::create(&destination) {
            Ok(_) => panic!("all temporary names should be occupied"),
            Err(error) => error,
        };
        assert!(error.contains("could not allocate a temporary TUI cache"));
        assert_eq!(fs::read(&destination).unwrap(), b"old snapshot");
    }

    #[kramli_test_macros::tokio_test]
    async fn closed_temporary_cache_file_reports_an_error_and_cleans_up() {
        let directory = TestDirectory::new("closed-file");
        let destination = directory.0.join(CACHE_FILE_NAME);
        let mut temporary =
            TemporaryCacheFile::create(&destination).expect("create temporary file");
        let temporary_path = temporary.path.clone();
        temporary.file = None;
        let error = temporary
            .write_and_rename(b"data", &destination)
            .expect_err("closed file should fail");
        assert!(error.contains("could not atomically save TUI cache"));
        assert!(!temporary_path.exists());
        assert!(!destination.exists());
    }

    #[kramli_test_macros::tokio_test]
    async fn temporary_file_creation_reports_permission_errors() {
        let directory = TestDirectory::new("create-error");
        let destination = directory.0.join("missing-parent").join(CACHE_FILE_NAME);
        let error = match TemporaryCacheFile::create(&destination) {
            Ok(_) => panic!("missing parent should not create a cache file"),
            Err(error) => error,
        };
        assert!(error.contains("could not create temporary TUI cache"));
        let temporary = TemporaryCacheFile::create(&directory.0.join("snapshot.json")).unwrap();
        let temporary_path = temporary.path.clone();
        drop(temporary);
        assert!(!temporary_path.exists());
    }

    #[kramli_test_macros::tokio_test]
    async fn save_returns_directory_errors_without_panicking() {
        let directory = TestDirectory::new("save-error");
        let blocked_parent = directory.0.join("not-a-directory");
        fs::write(&blocked_parent, b"file blocks cache parent").expect("write blocking file");
        let config_path_text = blocked_parent
            .join("config.json")
            .to_string_lossy()
            .into_owned();

        with_env_vars_async(&[("KRAMLI_CONFIG_PATH", &config_path_text)], || async {
            let error = TuiCache::default()
                .save()
                .expect_err("save must report failure");
            assert!(error.contains("could not create TUI cache directory"));
        })
        .await;
    }
}
