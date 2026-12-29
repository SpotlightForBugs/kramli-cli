use serde::{Deserialize, Serialize};

use crate::i18n::{tr, tr_args};

// ── List ──

#[derive(Clone, Debug, Serialize, Deserialize)]
/// Shopping list returned by the Kramli API.
pub(crate) struct ShoppingList {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) icon: Option<String>,
    pub(crate) color: Option<String>,
    pub(crate) folder_id: Option<i64>,
    pub(crate) folder_name: Option<String>,
    pub(crate) archived: Option<bool>,
    pub(crate) archive_mode: Option<String>,
    pub(crate) view_mode: Option<String>,
    pub(crate) role: Option<String>,
    #[serde(default)]
    pub(crate) list_type: Option<String>,
    #[serde(default)]
    pub(crate) note_content: Option<String>,
    #[serde(default)]
    pub(crate) note_delta: Option<String>,
    #[serde(default)]
    pub(crate) note_version: Option<i64>,
    pub(crate) item_count: Option<i64>,
    pub(crate) done_count: Option<i64>,
    pub(crate) state_config: Option<String>,
    pub(crate) states: Option<Vec<ListState>>,
    pub(crate) created_at: Option<String>,
}

impl ShoppingList {
    pub(crate) fn is_note(&self) -> bool {
        matches!(
            self.list_type.as_deref(),
            Some("note" | "notes" | "notizzettel")
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Custom workflow state configured for a list.
pub(crate) struct ListState {
    pub(crate) name: Option<String>,
    pub(crate) color: Option<String>,
    pub(crate) is_done: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
/// Request payload for creating a list.
pub(crate) struct CreateList {
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) folder_id: Option<i64>,
}

// ── Item ──

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Item returned by the Kramli API.
pub(crate) struct ListItem {
    pub(crate) id: i64,
    pub(crate) list_id: Option<i64>,
    pub(crate) text: String,
    pub(crate) is_done: Option<bool>,
    pub(crate) notes: Option<String>,
    pub(crate) tldr: Option<String>,
    pub(crate) due_date: Option<String>,
    pub(crate) due_time: Option<String>,
    pub(crate) planned_date: Option<String>,
    pub(crate) planned_time: Option<String>,
    pub(crate) repeat_label: Option<String>,
    #[serde(default)]
    pub(crate) repeat_type: Option<String>,
    #[serde(default)]
    pub(crate) repeat_days: Option<Vec<i64>>,
    #[serde(default)]
    pub(crate) repeat_interval_value: Option<i64>,
    #[serde(default)]
    pub(crate) repeat_interval_unit: Option<String>,
    #[serde(default)]
    pub(crate) repeat_cron: Option<String>,
    #[serde(default)]
    pub(crate) repeat_start_date: Option<String>,
    #[serde(default)]
    pub(crate) repeat_end_date: Option<String>,
    pub(crate) reminder: Option<bool>,
    pub(crate) reminder_time: Option<String>,
    pub(crate) reminder_days_before: Option<i64>,
    pub(crate) reminder_offsets: Option<Vec<i64>>,
    pub(crate) travel_time_minutes: Option<i64>,
    pub(crate) priority: Option<String>,
    pub(crate) progress: Option<String>,
    pub(crate) tags: Option<Vec<String>>,
    pub(crate) parent_item_id: Option<i64>,
    pub(crate) depth: Option<i64>,
    pub(crate) position: Option<i64>,
    pub(crate) completed_at: Option<String>,
    pub(crate) created_at: Option<String>,
    pub(crate) updated_at: Option<String>,
    #[serde(default)]
    pub(crate) revision: Option<i64>,
    #[serde(default)]
    pub(crate) end_date: Option<String>,
    #[serde(default)]
    pub(crate) end_time: Option<String>,
    #[serde(default)]
    pub(crate) duration_minutes: Option<i64>,
    pub(crate) assigned_to: Option<Vec<i64>>,
    pub(crate) child_count: Option<i64>,
    pub(crate) done_child_count: Option<i64>,
    pub(crate) comment_count: Option<i64>,
    pub(crate) color: Option<String>,
    pub(crate) image_url: Option<String>,
    pub(crate) image_filename: Option<String>,
    pub(crate) attachments: Option<Vec<Attachment>>,
    /// User who created the item.
    #[serde(default)]
    pub(crate) user_id: Option<i64>,
    #[serde(default)]
    pub(crate) last_edited_by: Option<i64>,
    #[serde(default)]
    pub(crate) is_habit: Option<bool>,
    #[serde(default)]
    pub(crate) health_goal: Option<HealthGoal>,
    #[serde(default)]
    pub(crate) health_last_value: Option<f64>,
    #[serde(default)]
    pub(crate) health_last_sync_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// Health goal linked to an item (Apple Health / Health Connect).
pub(crate) struct HealthGoal {
    pub(crate) metric: String,
    #[serde(default)]
    pub(crate) threshold: Option<f64>,
    #[serde(default)]
    pub(crate) period: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) workout_type: Option<String>,
}

impl HealthGoal {
    pub(crate) fn new(
        metric: String,
        threshold: Option<f64>,
        workout_type: Option<String>,
    ) -> Self {
        Self {
            metric,
            threshold,
            period: Some("daily".to_string()),
            workout_type,
        }
    }

    pub(crate) fn display_label(&self) -> String {
        let threshold = self.threshold.map_or_else(
            || "?".to_string(),
            |value| {
                if (value - value.round()).abs() < f64::EPSILON {
                    format!("{}", value as i64)
                } else {
                    value.to_string()
                }
            },
        );
        match self
            .workout_type
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            Some(workout_type) => format!("{} / {workout_type} ≥ {threshold}", self.metric),
            None => format!("{} ≥ {threshold}", self.metric),
        }
    }
}

/// Metrics accepted by the Kramli API for Health goals.
pub(crate) const HEALTH_METRICS: &[&str] = &[
    "steps",
    "exercise_minutes",
    "workout",
    "active_calories",
    "distance_km",
    "sleep_hours",
    "flights_climbed",
    "water_liters",
];

/// Apple HKWorkoutActivityType names for TUI cycling. Android-only Health
/// Connect sports are omitted; empty means any workout.
pub(crate) const HEALTH_WORKOUT_TYPE_SUGGESTIONS: &[&str] = &[
    "AMERICAN_FOOTBALL",
    "ARCHERY",
    "AUSTRALIAN_FOOTBALL",
    "BADMINTON",
    "BARRE",
    "BASEBALL",
    "BASKETBALL",
    "BIKING",
    "BOWLING",
    "BOXING",
    "CARDIO_DANCE",
    "CLIMBING",
    "COOLDOWN",
    "CORE_TRAINING",
    "CRICKET",
    "CROSS_COUNTRY_SKIING",
    "CROSS_TRAINING",
    "CURLING",
    "DISC_SPORTS",
    "DOWNHILL_SKIING",
    "ELLIPTICAL",
    "EQUESTRIAN_SPORTS",
    "FENCING",
    "FISHING",
    "FITNESS_GAMING",
    "FLEXIBILITY",
    "FUNCTIONAL_STRENGTH_TRAINING",
    "GOLF",
    "GYMNASTICS",
    "HANDBALL",
    "HAND_CYCLING",
    "HIGH_INTENSITY_INTERVAL_TRAINING",
    "HIKING",
    "HOCKEY",
    "HUNTING",
    "JUMP_ROPE",
    "KICKBOXING",
    "LACROSSE",
    "MARTIAL_ARTS",
    "MIND_AND_BODY",
    "MIXED_CARDIO",
    "PADDLE_SPORTS",
    "PICKLEBALL",
    "PILATES",
    "PLAY",
    "PREPARATION_AND_RECOVERY",
    "RACQUETBALL",
    "ROWING",
    "RUGBY",
    "RUNNING",
    "SAILING",
    "SKATING",
    "SNOWBOARDING",
    "SNOW_SPORTS",
    "SOCCER",
    "SOCIAL_DANCE",
    "SOFTBALL",
    "SQUASH",
    "STAIRS",
    "STAIR_CLIMBING",
    "STEP_TRAINING",
    "SURFING",
    "SWIMMING",
    "TABLE_TENNIS",
    "TAI_CHI",
    "TENNIS",
    "TRACK_AND_FIELD",
    "TRADITIONAL_STRENGTH_TRAINING",
    "UNDERWATER_DIVING",
    "VOLLEYBALL",
    "WALKING",
    "WATER_FITNESS",
    "WATER_POLO",
    "WATER_SPORTS",
    "WHEELCHAIR_RUN_PACE",
    "WHEELCHAIR_WALK_PACE",
    "WRESTLING",
    "YOGA",
];

fn is_health_workout_type_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
}

pub(crate) fn parse_health_goal_parts(
    metric: Option<String>,
    threshold: Option<f64>,
    workout_type: Option<String>,
) -> Result<Option<HealthGoal>, String> {
    let Some(metric) = metric
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    else {
        if threshold.is_some()
            || workout_type
                .as_ref()
                .is_some_and(|value| !value.trim().is_empty())
        {
            return Err(tr("cli-health-metric-required"));
        }
        return Ok(None);
    };
    if !HEALTH_METRICS.contains(&metric.as_str()) {
        return Err(tr_args(
            "cli-health-metric-invalid",
            &[("metric", metric), ("allowed", HEALTH_METRICS.join(", "))],
        ));
    }
    let workout_type = workout_type
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let workout_type = match workout_type {
        Some(_) if metric != "workout" => {
            return Err(tr("cli-health-workout-type-requires-workout"));
        }
        Some(value) if value.eq_ignore_ascii_case("other") => None,
        Some(value) if is_health_workout_type_name(&value) => Some(value),
        Some(value) => {
            return Err(tr_args(
                "cli-health-workout-type-invalid",
                &[("workout_type", value)],
            ));
        }
        None => None,
    };
    let threshold = match threshold {
        Some(value) if value > 0.0 => Some(value),
        Some(_) => return Err(tr("cli-health-threshold-positive")),
        None if metric == "workout" => Some(1.0),
        None => return Err(tr("cli-health-threshold-required")),
    };
    Ok(Some(HealthGoal::new(metric, threshold, workout_type)))
}

impl ListItem {
    pub(crate) fn contains_text_or_notes(&self, query: &str) -> bool {
        let query = query.to_lowercase();
        self.text.to_lowercase().contains(&query)
            || self
                .notes
                .as_deref()
                .is_some_and(|notes| notes.to_lowercase().contains(&query))
    }
}

/// Attribute filters shared by `items list` and the MCP `list_items` tool.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ItemAttributeFilter {
    pub(crate) tag: Option<String>,
    pub(crate) untagged: bool,
    pub(crate) parent: Option<i64>,
    pub(crate) top_level: bool,
    pub(crate) assignee: Option<i64>,
    /// Lowercase priority; an empty string matches items without a priority.
    pub(crate) priority: Option<String>,
}

impl ItemAttributeFilter {
    pub(crate) fn matches(&self, item: &ListItem) -> bool {
        let has_tag = |wanted: &str| {
            item.tags
                .iter()
                .flatten()
                .any(|tag| tag.trim().to_lowercase() == wanted)
        };
        if let Some(tag) = self.tag.as_deref() {
            if !has_tag(&tag.trim().trim_start_matches('#').to_lowercase()) {
                return false;
            }
        }
        if self.untagged && item.tags.iter().flatten().any(|tag| !tag.trim().is_empty()) {
            return false;
        }
        if self.parent.is_some() && item.parent_item_id != self.parent {
            return false;
        }
        if self.top_level && item.parent_item_id.is_some() {
            return false;
        }
        if let Some(assignee) = self.assignee {
            if !item.assigned_to.iter().flatten().any(|id| *id == assignee) {
                return false;
            }
        }
        if let Some(priority) = self.priority.as_deref() {
            let actual = item
                .priority
                .as_deref()
                .map(|value| value.trim().to_lowercase())
                .unwrap_or_default();
            if actual != priority {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// File attachment metadata for a list item.
pub(crate) struct Attachment {
    pub(crate) id: i64,
    pub(crate) filename: Option<String>,
    pub(crate) original_filename: Option<String>,
    pub(crate) mime_type: Option<String>,
    pub(crate) file_size: Option<i64>,
    pub(crate) url: Option<String>,
    #[serde(default)]
    pub(crate) position: Option<i64>,
    #[serde(default)]
    pub(crate) sensitive: Option<bool>,
    #[serde(default)]
    pub(crate) context: Option<String>,
    #[serde(default)]
    pub(crate) alt_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Comment attached to a list item.
pub(crate) struct ItemComment {
    pub(crate) id: i64,
    pub(crate) text: Option<String>,
    pub(crate) user_id: Option<i64>,
    pub(crate) user_name: Option<String>,
    pub(crate) user_email: Option<String>,
    pub(crate) created_at: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
/// Request payload for creating an item.
pub(crate) struct CreateItem {
    pub(crate) text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) due_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) due_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) planned_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) planned_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reminder: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reminder_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reminder_days_before: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reminder_offsets: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) travel_time_minutes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parent_item_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) is_habit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) health_goal: Option<HealthGoal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) repeat_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) repeat_interval_value: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) repeat_interval_unit: Option<String>,
}

// ── Folder ──

#[derive(Debug, Serialize, Deserialize)]
/// Folder returned by the Kramli API.
pub(crate) struct Folder {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) icon: Option<String>,
    pub(crate) color: Option<String>,
    #[serde(default, alias = "parent_id", alias = "parentFolderId")]
    pub(crate) parent_folder_id: Option<i64>,
    #[serde(default, alias = "parent_name", alias = "parentFolderName")]
    pub(crate) parent_folder_name: Option<String>,
    pub(crate) position: Option<i64>,
    pub(crate) created_at: Option<String>,
}

/// Fill `folder_name` on lists from the user's folder tree.
///
/// The lists endpoint only returns `folder_id`. Names come from the folders endpoint, which
/// only contains folders the caller may see, so a folder the user cannot see stays unnamed.
/// Nested folders become a `Parent/Child` path.
pub(crate) fn fill_folder_names(lists: &mut [ShoppingList], folders: &[Folder]) {
    const MAX_DEPTH: usize = 16;
    let by_id: std::collections::HashMap<i64, &Folder> =
        folders.iter().map(|f| (f.id, f)).collect();
    let path_for = |folder_id: i64| -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        let mut current = by_id.get(&folder_id).copied();
        while let Some(folder) = current {
            if parts.len() >= MAX_DEPTH {
                break;
            }
            parts.push(folder.name.trim());
            current = folder
                .parent_folder_id
                .and_then(|parent| by_id.get(&parent).copied());
        }
        if parts.is_empty() {
            return None;
        }
        parts.reverse();
        Some(parts.join("/"))
    };
    for list in lists.iter_mut() {
        let named = list
            .folder_name
            .as_deref()
            .is_some_and(|name| !name.trim().is_empty());
        if named {
            continue;
        }
        if let Some(folder_id) = list.folder_id {
            list.folder_name = path_for(folder_id);
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Default)]
/// Request payload for creating a folder.
pub(crate) struct CreateFolder {
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parent_folder_id: Option<i64>,
}

// ── Member ──

#[derive(Clone, Debug, Serialize, Deserialize)]
/// List member or pending invite returned by the API.
pub(crate) struct Member {
    pub(crate) user_id: Option<i64>,
    pub(crate) display_name: Option<String>,
    pub(crate) email: Option<String>,
    pub(crate) role: Option<String>,
    #[serde(rename = "type")]
    pub(crate) member_type: Option<String>,
    #[serde(default)]
    pub(crate) kramli_id: Option<String>,
    #[serde(default)]
    pub(crate) nickname: Option<String>,
}

impl Member {
    fn matches_reference(&self, reference: &str) -> bool {
        let wanted = reference.trim().trim_start_matches('@').to_lowercase();
        if wanted.is_empty() {
            return false;
        }
        [
            self.kramli_id.as_deref(),
            self.email.as_deref(),
            self.display_name.as_deref(),
            self.nickname.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|value| value.trim().to_lowercase() == wanted)
    }

    /// Resolve `reference` (handle, email, display name or nickname) to exactly
    /// one member's user id.
    pub(crate) fn resolve_user_id(members: &[Member], reference: &str) -> Result<i64, String> {
        let mut matches = members
            .iter()
            .filter(|member| member.matches_reference(reference))
            .filter_map(|member| member.user_id);
        let first = matches.next();
        let rest: std::collections::BTreeSet<i64> = matches.collect();
        match first {
            None => Err(crate::i18n::tr_args(
                "cli-member-not-found",
                &[("name", reference.trim().to_string())],
            )),
            Some(id) if rest.iter().any(|other| *other != id) => Err(crate::i18n::tr_args(
                "cli-member-ambiguous",
                &[("name", reference.trim().to_string())],
            )),
            Some(id) => Ok(id),
        }
    }
}

// ── Profile ──

#[derive(Debug, Serialize, Deserialize)]
/// Current account profile returned by the API.
pub(crate) struct Profile {
    pub(crate) id: Option<i64>,
    pub(crate) display_name: Option<String>,
    pub(crate) email: Option<String>,
    pub(crate) photo_url: Option<String>,
    #[serde(default)]
    pub(crate) theme_preference: Option<String>,
    #[serde(default)]
    pub(crate) accent_color: Option<String>,
    #[serde(default, alias = "language", alias = "locale")]
    pub(crate) lang: Option<String>,
    pub(crate) is_anonymous: Option<bool>,
    pub(crate) created_at: Option<String>,
    #[serde(default)]
    pub(crate) legal: Option<ProfileLegalStatus>,
    #[serde(default)]
    pub(crate) terms_accepted: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Legal document acceptance state for the profile.
pub(crate) struct ProfileLegalStatus {
    #[serde(default)]
    pub(crate) pending: Vec<ProfilePendingLegalDoc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Pending legal document key for the profile.
pub(crate) struct ProfilePendingLegalDoc {
    pub(crate) key: Option<String>,
}

// ── Search ──

#[derive(Debug, Serialize, Deserialize, Default)]
/// Grouped search results.
pub(crate) struct SearchResults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lists: Option<Vec<SearchListHit>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) items: Option<Vec<SearchItemHit>>,
}

#[derive(Debug, Serialize, Deserialize)]
/// Flat search result hit used by legacy API responses.
pub(crate) struct SearchHit {
    #[serde(rename = "type")]
    pub(crate) hit_type: Option<String>,
    pub(crate) id: i64,
    pub(crate) name: Option<String>,
    pub(crate) icon: Option<String>,
    pub(crate) list_id: Option<i64>,
    pub(crate) list_name: Option<String>,
    pub(crate) list_icon: Option<String>,
    pub(crate) text: Option<String>,
    pub(crate) is_done: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
/// Search response in either grouped or flat API shape.
pub(crate) enum SearchResponse {
    Grouped(SearchResults),
    Flat(Vec<SearchHit>),
}

impl SearchResponse {
    /// Parse a flexible search response from raw JSON.
    pub(crate) fn from_value(value: serde_json::Value) -> Result<Self, String> {
        match value {
            serde_json::Value::Null => Ok(Self::Flat(Vec::new())),
            serde_json::Value::Array(array) => Self::from_array(array),
            serde_json::Value::Object(mut object) => {
                if let Some(nested) = object.remove("results").or_else(|| object.remove("data")) {
                    return Self::from_value(nested);
                }

                if object.is_empty() {
                    return Ok(Self::Grouped(SearchResults::default()));
                }

                let object_value = serde_json::Value::Object(object.clone());
                if let Ok(grouped) = serde_json::from_value::<SearchResults>(object_value.clone()) {
                    if grouped.lists.is_some() || grouped.items.is_some() {
                        return Ok(Self::Grouped(grouped));
                    }
                }

                if let Ok(hit) = serde_json::from_value::<SearchHit>(object_value) {
                    return Ok(Self::Flat(vec![hit]));
                }

                Err(tr("models-search-object-shape-unsupported"))
            }
            other => Err(format!(
                "{}: {}",
                tr("models-search-type-unsupported"),
                if other.is_boolean() {
                    "bool"
                } else if other.is_number() {
                    "number"
                } else {
                    "string"
                }
            )),
        }
    }

    fn from_array(array: Vec<serde_json::Value>) -> Result<Self, String> {
        if array.is_empty() {
            return Ok(Self::Flat(Vec::new()));
        }

        let array_value = serde_json::Value::Array(array.clone());
        if let Ok(item_hits) = serde_json::from_value::<Vec<SearchItemHit>>(array_value.clone()) {
            let flat_hits = item_hits
                .into_iter()
                .map(|item| SearchHit {
                    hit_type: Some("item".to_string()),
                    id: item.id,
                    name: None,
                    icon: None,
                    list_id: item.list_id,
                    list_name: item.list_name,
                    list_icon: None,
                    text: Some(item.text),
                    is_done: item.is_done,
                })
                .collect();
            return Ok(Self::Flat(flat_hits));
        }

        if let Ok(list_hits) = serde_json::from_value::<Vec<SearchListHit>>(array_value.clone()) {
            let flat_hits = list_hits
                .into_iter()
                .map(|list| SearchHit {
                    hit_type: Some("list".to_string()),
                    id: list.id,
                    name: Some(list.name),
                    icon: list.icon,
                    list_id: None,
                    list_name: None,
                    list_icon: None,
                    text: None,
                    is_done: None,
                })
                .collect();
            return Ok(Self::Flat(flat_hits));
        }

        if let Ok(flat_hits) = serde_json::from_value::<Vec<SearchHit>>(array_value) {
            return Ok(Self::Flat(flat_hits));
        }

        Err(tr("models-search-array-shape-unsupported"))
    }

    /// Convert grouped or flat search responses into grouped results.
    pub(crate) fn into_grouped(self) -> SearchResults {
        match self {
            Self::Grouped(results) => results,
            Self::Flat(hits) => {
                let mut lists: Vec<SearchListHit> = Vec::new();
                let mut items: Vec<SearchItemHit> = Vec::new();

                for hit in hits {
                    match hit.hit_type.as_deref() {
                        Some("list") => lists.push(SearchListHit {
                            id: hit.id,
                            name: hit.name.unwrap_or_else(|| {
                                tr_args("models-list-fallback-name", &[("id", hit.id.to_string())])
                            }),
                            icon: hit.icon.or(hit.list_icon),
                            color: None,
                        }),
                        Some("item") => items.push(SearchItemHit {
                            id: hit.id,
                            text: hit.text.unwrap_or_else(|| {
                                tr_args("models-item-fallback-name", &[("id", hit.id.to_string())])
                            }),
                            list_id: hit.list_id,
                            list_name: hit.list_name,
                            is_done: hit.is_done,
                        }),
                        _ => {}
                    }
                }

                SearchResults {
                    lists: (!lists.is_empty()).then_some(lists),
                    items: (!items.is_empty()).then_some(items),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        fill_folder_names, parse_health_goal_parts, ApiKey, ApiKeyScopes, Folder,
        ItemAttributeFilter, ListItem, Member, Profile, SearchResponse, SearchResults,
        ShoppingList,
    };

    fn item(value: serde_json::Value) -> ListItem {
        serde_json::from_value(value).expect("item fixture should deserialize")
    }

    fn member(value: serde_json::Value) -> Member {
        serde_json::from_value(value).expect("member fixture should deserialize")
    }

    #[kramli_test_macros::test]
    fn attribute_filter_matches_tags_parents_assignees_and_priority() {
        let milk = item(serde_json::json!({
            "id": 1, "text": "Milk", "tags": ["Dairy", "#cold"], "priority": "HIGH",
            "assigned_to": [4, 5], "parent_item_id": null
        }));
        let child = item(serde_json::json!({
            "id": 2, "text": "Oat milk", "tags": [], "assigned_to": [], "parent_item_id": 1
        }));
        let cases: Vec<(ItemAttributeFilter, bool, bool)> = vec![
            (ItemAttributeFilter::default(), true, true),
            (
                ItemAttributeFilter {
                    tag: Some("dairy".into()),
                    ..Default::default()
                },
                true,
                false,
            ),
            (
                ItemAttributeFilter {
                    tag: Some("#Dairy".into()),
                    ..Default::default()
                },
                true,
                false,
            ),
            (
                ItemAttributeFilter {
                    untagged: true,
                    ..Default::default()
                },
                false,
                true,
            ),
            (
                ItemAttributeFilter {
                    parent: Some(1),
                    ..Default::default()
                },
                false,
                true,
            ),
            (
                ItemAttributeFilter {
                    top_level: true,
                    ..Default::default()
                },
                true,
                false,
            ),
            (
                ItemAttributeFilter {
                    assignee: Some(5),
                    ..Default::default()
                },
                true,
                false,
            ),
            (
                ItemAttributeFilter {
                    priority: Some("high".into()),
                    ..Default::default()
                },
                true,
                false,
            ),
            (
                ItemAttributeFilter {
                    priority: Some(String::new()),
                    ..Default::default()
                },
                false,
                true,
            ),
        ];
        for (index, (filter, expect_milk, expect_child)) in cases.iter().enumerate() {
            assert_eq!(filter.matches(&milk), *expect_milk, "case {index} milk");
            assert_eq!(filter.matches(&child), *expect_child, "case {index} child");
        }
    }

    #[kramli_test_macros::test]
    fn member_references_resolve_by_handle_email_name_and_nickname() {
        let members = vec![
            member(serde_json::json!({
                "user_id": 3, "display_name": "Ada Lovelace", "email": "ada@example.test",
                "kramli_id": "ada", "nickname": "Countess"
            })),
            member(serde_json::json!({
                "user_id": 4, "display_name": "Bob", "email": "bob@example.test"
            })),
            member(serde_json::json!({
                "user_id": 5, "display_name": "Bob", "email": "bob2@example.test"
            })),
            member(serde_json::json!({
                "user_id": null, "email": "pending@example.test", "type": "invite"
            })),
        ];
        assert_eq!(Member::resolve_user_id(&members, "@ada"), Ok(3));
        assert_eq!(Member::resolve_user_id(&members, "ADA@example.test"), Ok(3));
        assert_eq!(Member::resolve_user_id(&members, "ada lovelace"), Ok(3));
        assert_eq!(Member::resolve_user_id(&members, "countess"), Ok(3));
        assert_eq!(
            Member::resolve_user_id(&members, "bob2@example.test"),
            Ok(5)
        );
        let ambiguous = Member::resolve_user_id(&members, "Bob").expect_err("two Bobs");
        assert!(ambiguous.contains("Bob"), "{ambiguous}");
        let missing = Member::resolve_user_id(&members, "nobody").expect_err("unknown");
        assert!(missing.contains("nobody"), "{missing}");
        assert!(Member::resolve_user_id(&members, "pending@example.test").is_err());
        assert!(Member::resolve_user_id(&members, "  ").is_err());
    }

    fn folder(id: i64, name: &str, parent: Option<i64>) -> Folder {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": name,
            "parent_id": parent,
        }))
        .expect("folder fixture should deserialize")
    }

    fn list_in_folder(id: i64, folder_id: Option<i64>, folder_name: Option<&str>) -> ShoppingList {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": format!("List {id}"),
            "folder_id": folder_id,
            "folder_name": folder_name,
        }))
        .expect("list fixture should deserialize")
    }

    #[kramli_test_macros::test]
    fn parse_health_goal_parts_requires_a_metric_for_workout_type() {
        assert!(parse_health_goal_parts(None, None, Some("running".to_string())).is_err());
        assert!(parse_health_goal_parts(None, Some(3.0), None).is_err());
        assert!(
            parse_health_goal_parts(Some("  ".to_string()), None, Some("  ".to_string()))
                .unwrap()
                .is_none()
        );
    }

    #[kramli_test_macros::test]
    fn fill_folder_names_builds_nested_paths_and_skips_unknown_folders() {
        let folders = vec![
            folder(1, "Home", None),
            folder(2, " Kitchen ", Some(1)),
            folder(3, "Loop A", Some(4)),
            folder(4, "Loop B", Some(3)),
        ];
        let mut lists = vec![
            list_in_folder(10, Some(1), None),
            list_in_folder(11, Some(2), None),
            list_in_folder(12, Some(99), None),
            list_in_folder(13, None, None),
            list_in_folder(14, Some(1), Some("Server name")),
            list_in_folder(15, Some(3), Some("  ")),
        ];

        fill_folder_names(&mut lists, &folders);

        let names: Vec<Option<&str>> = lists.iter().map(|l| l.folder_name.as_deref()).collect();
        assert_eq!(names[0], Some("Home"));
        assert_eq!(names[1], Some("Home/Kitchen"));
        assert_eq!(names[2], None);
        assert_eq!(names[3], None);
        assert_eq!(names[4], Some("Server name"));
        assert!(names[5].is_some_and(|name| name.ends_with("Loop A")));
    }

    fn expect_flat_hits(parsed: SearchResponse) -> Vec<super::SearchHit> {
        match parsed {
            SearchResponse::Flat(hits) => hits,
            SearchResponse::Grouped(_) => panic!("expected flat search response"),
        }
    }

    #[kramli_test_macros::test]
    fn parse_search_response_accepts_empty_array() {
        let value = serde_json::json!([]);
        let parsed = SearchResponse::from_value(value).expect("should parse empty array");
        let grouped = parsed.into_grouped();
        assert!(grouped.lists.is_none());
        assert!(grouped.items.is_none());
    }

    #[kramli_test_macros::test]
    fn parse_search_response_covers_object_null_and_error_shapes() {
        let null = SearchResponse::from_value(serde_json::Value::Null)
            .expect("null should parse as empty flat response")
            .into_grouped();
        assert!(null.lists.is_none());
        assert!(null.items.is_none());

        let empty_object = SearchResponse::from_value(serde_json::json!({}))
            .expect("empty object should parse as empty grouped response")
            .into_grouped();
        assert!(empty_object.lists.is_none());
        assert!(empty_object.items.is_none());

        let nested = SearchResponse::from_value(serde_json::json!({
            "data": {"lists": [{"id": 8, "name": "Nested"}]}
        }))
        .expect("nested grouped response should parse")
        .into_grouped();
        assert_eq!(nested.lists.expect("nested list")[0].name, "Nested");

        let flat_object = SearchResponse::from_value(serde_json::json!({
            "type": "list",
            "id": 9,
            "name": "Flat object"
        }))
        .expect("single flat object should parse")
        .into_grouped();
        assert_eq!(flat_object.lists.expect("flat list")[0].name, "Flat object");

        let object_hit_without_type = SearchResponse::from_value(serde_json::json!({
            "id": 10,
            "unexpected": true
        }))
        .expect("object hit without type should still parse")
        .into_grouped();
        assert!(object_hit_without_type.lists.is_none());
        assert!(object_hit_without_type.items.is_none());

        assert!(SearchResponse::from_value(serde_json::json!({"unexpected": true})).is_err());
        assert!(SearchResponse::from_value(serde_json::json!(true)).is_err());
        assert!(SearchResponse::from_value(serde_json::json!(7)).is_err());
        assert!(SearchResponse::from_value(serde_json::json!("search")).is_err());
        assert!(SearchResponse::from_value(serde_json::json!([null])).is_err());
    }

    #[kramli_test_macros::test]
    fn parse_search_response_object_with_null_lists_is_rejected() {
        assert!(SearchResponse::from_value(serde_json::json!({"lists": null})).is_err());
    }

    #[kramli_test_macros::test]
    fn parse_search_response_prefers_flat_after_empty_grouped() {
        let parsed = SearchResponse::from_value(serde_json::json!({
            "unexpected_grouped_field": true,
            "type": "item",
            "id": 12,
            "text": "Fallback"
        }))
        .expect("non-grouped object should fall back to flat hit");
        let hits = expect_flat_hits(parsed);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, 12);
    }

    #[kramli_test_macros::test]
    fn parse_search_response_uses_flat_when_grouped_missing() {
        let parsed = SearchResponse::from_value(serde_json::json!({
            "type": "list",
            "id": 5,
            "name": "Weekend"
        }))
        .expect("flat object hit should parse");
        let hits = expect_flat_hits(parsed);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, 5);
    }

    #[kramli_test_macros::test]
    fn parse_search_response_flat_fallback_for_empty_grouped() {
        let parsed = SearchResponse::from_value(serde_json::json!({
            "lists": null,
            "items": null,
            "type": "list",
            "id": 5,
            "name": "Weekend"
        }))
        .expect("empty grouped wrapper should fall back to flat hit");
        let hits = expect_flat_hits(parsed);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, 5);
    }

    #[kramli_test_macros::test]
    fn parse_search_response_rejects_invalid_grouped_lists_field() {
        assert!(SearchResponse::from_value(serde_json::json!({"lists": "bad"})).is_err());
    }

    #[kramli_test_macros::test]
    fn parse_search_response_falls_back_to_flat_after_empty_grouped_fields() {
        let parsed = SearchResponse::from_value(serde_json::json!({
            "lists": null,
            "items": null,
            "type": "item",
            "id": 99,
            "text": "Grouped wrapper"
        }))
        .expect("empty grouped wrapper should fall back to flat hit");
        let hits = expect_flat_hits(parsed);
        assert_eq!(hits[0].id, 99);
        assert_eq!(hits[0].text.as_deref(), Some("Grouped wrapper"));
    }

    #[kramli_test_macros::test]
    #[should_panic(expected = "expected flat search response")]
    fn flat_search_response_guard_rejects_grouped_variant() {
        expect_flat_hits(SearchResponse::Grouped(SearchResults::default()));
    }

    #[kramli_test_macros::test]
    fn parse_search_response_accepts_flat_hits() {
        let value = serde_json::json!([
            {
                "type": "item",
                "id": 42,
                "text": "Sample",
                "list_id": 7,
                "list_name": "Inbox",
                "is_done": false
            }
        ]);
        let parsed = SearchResponse::from_value(value).expect("should parse flat hits");
        let grouped = parsed.into_grouped();
        let items = grouped.items.expect("items expected");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, 42);
        assert_eq!(items[0].text, "Sample");
    }

    #[kramli_test_macros::test]
    fn parse_search_response_infers_list_arrays_without_type() {
        let value = serde_json::json!([
            {
                "id": 7,
                "name": "Groceries",
                "icon": "basket"
            }
        ]);

        let parsed = SearchResponse::from_value(value).expect("should parse list hit array");
        let grouped = parsed.into_grouped();
        let lists = grouped.lists.expect("lists expected");
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].id, 7);
        assert_eq!(lists[0].name, "Groceries");
    }

    #[kramli_test_macros::test]
    fn parse_search_response_infers_item_arrays_without_type() {
        let value = serde_json::json!([
            {
                "id": 42,
                "text": "Milk",
                "list_id": 7,
                "list_name": "Groceries",
                "is_done": false
            }
        ]);

        let parsed = SearchResponse::from_value(value).expect("should parse item hit array");
        let grouped = parsed.into_grouped();
        let items = grouped.items.expect("items expected");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, 42);
        assert_eq!(items[0].text, "Milk");
    }

    #[kramli_test_macros::test]
    fn parse_search_response_covers_fallback_names_and_unknown_hits() {
        let value = serde_json::json!([
            {"type": "list", "id": 10},
            {"type": "item", "id": 11},
            {"type": "ignored", "id": 12}
        ]);

        let grouped = SearchResponse::from_value(value)
            .expect("flat hits should parse")
            .into_grouped();
        let lists = grouped.lists.expect("list fallback expected");
        let items = grouped.items.expect("item fallback expected");
        assert_eq!(lists.len(), 1);
        assert!(lists[0].name.contains("10"));
        assert_eq!(items.len(), 1);
        assert!(items[0].text.contains("11"));

        assert!(SearchResponse::from_value(serde_json::json!([{"id": true}])).is_err());
    }

    #[kramli_test_macros::test]
    fn parse_profile_lang_aliases() {
        let from_lang: Profile = serde_json::from_value(serde_json::json!({"lang": "fr"}))
            .expect("profile with lang should parse");
        assert_eq!(from_lang.lang.as_deref(), Some("fr"));

        let from_language: Profile =
            serde_json::from_value(serde_json::json!({"language": "pt-BR"}))
                .expect("profile with language should parse");
        assert_eq!(from_language.lang.as_deref(), Some("pt-BR"));

        let from_locale: Profile = serde_json::from_value(serde_json::json!({"locale": "de_DE"}))
            .expect("profile with locale should parse");
        assert_eq!(from_locale.lang.as_deref(), Some("de_DE"));
    }

    #[kramli_test_macros::test]
    fn parse_api_key_scopes_array() {
        let key: ApiKey = serde_json::from_value(serde_json::json!({
            "id": 1,
            "name": "CLI",
            "scopes": ["all", "lists:read"],
            "is_active": true
        }))
        .expect("api key with array scopes should parse");

        assert!(matches!(
            key.scopes,
            Some(ApiKeyScopes::Multiple(values)) if values == vec!["all", "lists:read"]
        ));
    }

    #[kramli_test_macros::test]
    fn parse_api_key_scopes_string() {
        let key: ApiKey = serde_json::from_value(serde_json::json!({
            "id": 2,
            "name": "Legacy",
            "scopes": "all",
            "is_active": true
        }))
        .expect("api key with string scopes should parse");

        assert!(matches!(key.scopes, Some(ApiKeyScopes::Single(value)) if value == "all"));
    }

    #[kramli_test_macros::test]
    fn shopping_list_is_note_recognizes_note_type_aliases() {
        use super::ShoppingList;

        for list_type in ["note", "notes", "notizzettel"] {
            let list = ShoppingList {
                id: 1,
                name: "Notes".to_string(),
                icon: None,
                color: None,
                folder_id: None,
                folder_name: None,
                archived: None,
                archive_mode: None,
                view_mode: None,
                role: None,
                list_type: Some(list_type.to_string()),
                note_content: None,
                note_delta: None,
                note_version: None,
                item_count: None,
                done_count: None,
                state_config: None,
                states: None,
                created_at: None,
            };
            assert!(
                list.is_note(),
                "expected {list_type} to count as a note list"
            );
        }
    }

    #[kramli_test_macros::test]
    fn health_goal_label_handles_missing_threshold_and_workout_type() {
        let no_threshold = super::HealthGoal::new("steps".to_string(), None, None);
        assert_eq!(no_threshold.display_label(), "steps ≥ ?");
        let empty_workout = super::HealthGoal::new(
            "workout_minutes".to_string(),
            Some(30.0),
            Some(String::default()),
        );
        assert_eq!(empty_workout.display_label(), "workout_minutes ≥ 30");
        let with_workout = super::HealthGoal::new(
            "workout_minutes".to_string(),
            Some(30.0),
            Some("running".to_string()),
        );
        assert_eq!(
            with_workout.display_label(),
            "workout_minutes / running ≥ 30"
        );
    }
}

#[derive(Debug, Serialize, Deserialize)]
/// Search hit representing a list.
pub(crate) struct SearchListHit {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) icon: Option<String>,
    pub(crate) color: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
/// Search hit representing an item.
pub(crate) struct SearchItemHit {
    pub(crate) id: i64,
    pub(crate) text: String,
    pub(crate) list_id: Option<i64>,
    pub(crate) list_name: Option<String>,
    pub(crate) is_done: Option<bool>,
}

// ── Activity ──

#[derive(Debug, Serialize, Deserialize)]
/// Activity feed entry returned by the API.
pub(crate) struct ActivityEntry {
    pub(crate) id: Option<i64>,
    pub(crate) list_id: Option<i64>,
    pub(crate) user_id: Option<i64>,
    pub(crate) action: Option<String>,
    pub(crate) detail: Option<serde_json::Value>,
    pub(crate) display_name: Option<String>,
    #[serde(alias = "user_name")]
    pub(crate) user_name: Option<String>,
    pub(crate) nickname: Option<String>,
    pub(crate) photo_url: Option<String>,
    pub(crate) item_id: Option<i64>,
    pub(crate) created_at: Option<String>,
}

// ── Generic OK ──

#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize)]
/// Generic success response returned by mutation endpoints.
pub(crate) struct OkResponse {
    pub(crate) ok: Option<bool>,
    pub(crate) undo_token: Option<String>,
}

// ── API Key ──

#[derive(Debug, Serialize, Deserialize)]
/// API key metadata returned by the account API.
pub(crate) struct ApiKey {
    pub(crate) id: i64,
    pub(crate) name: Option<String>,
    pub(crate) scopes: Option<ApiKeyScopes>,
    pub(crate) is_active: Option<bool>,
    pub(crate) last_used_at: Option<String>,
    pub(crate) usage_count: Option<i64>,
    pub(crate) created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
/// API key scopes returned as either a string or an array.
pub(crate) enum ApiKeyScopes {
    Single(String),
    Multiple(Vec<String>),
}
