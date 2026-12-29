//! Local, cache-backed item search across all known lists.

use std::collections::{HashMap, HashSet};

use crate::models::{ListItem, ShoppingList};

use super::note_text_for_display;

#[derive(Clone, Debug, Default)]
pub(crate) struct LocalSearchIndex {
    entries: Vec<LocalSearchEntry>,
}

#[derive(Clone, Debug)]
struct LocalSearchEntry {
    list_id: i64,
    item_id: i64,
    text: String,
}

impl LocalSearchIndex {
    pub(crate) fn rebuild(&mut self, lists: &[ShoppingList], items: &HashMap<i64, Vec<ListItem>>) {
        self.entries.clear();
        for list in lists {
            self.replace_list(
                list,
                items
                    .get(&list.id)
                    .map_or(&[] as &[ListItem], Vec::as_slice),
            );
        }
    }

    pub(crate) fn replace_list(&mut self, list: &ShoppingList, items: &[ListItem]) {
        self.entries.retain(|entry| entry.list_id != list.id);
        self.entries
            .extend(items.iter().map(|item| LocalSearchEntry::new(list, item)));
    }

    pub(crate) fn retain_lists(&mut self, list_ids: &HashSet<i64>) {
        self.entries
            .retain(|entry| list_ids.contains(&entry.list_id));
    }

    #[cfg(test)]
    pub(crate) fn replace_list_cost_for_bench(
        &mut self,
        list: &ShoppingList,
        items: &[ListItem],
        iterations: usize,
    ) -> std::time::Duration {
        let started = std::time::Instant::now();
        for _ in 0..iterations {
            self.replace_list(list, items);
        }
        started.elapsed()
    }

    #[cfg(test)]
    pub(crate) fn rebuild_cost_for_bench(
        &mut self,
        lists: &[ShoppingList],
        items: &HashMap<i64, Vec<ListItem>>,
        iterations: usize,
    ) -> std::time::Duration {
        let started = std::time::Instant::now();
        for _ in 0..iterations {
            self.rebuild(lists, items);
        }
        started.elapsed()
    }
    pub(crate) fn search(&self, query: &str) -> Vec<(i64, i64)> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|entry| entry.text.contains(&query))
            .map(|entry| (entry.list_id, entry.item_id))
            .collect()
    }
}

impl LocalSearchEntry {
    fn new(list: &ShoppingList, item: &ListItem) -> Self {
        let text = [
            item.text.clone(),
            item.notes
                .as_deref()
                .map(note_text_for_display)
                .unwrap_or_default(),
            item.tldr.clone().unwrap_or_default(),
            item.priority.clone().unwrap_or_default(),
            item.tags.clone().unwrap_or_default().join(" "),
            list.name.clone(),
            list.folder_name.clone().unwrap_or_default(),
        ]
        .join("\n")
        .to_lowercase();
        Self {
            list_id: list.id,
            item_id: item.id,
            text,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[kramli_test_macros::test]
    fn cached_items_match_notes_tags_and_list_names_case_insensitively() {
        let first: ShoppingList =
            serde_json::from_value(json!({"id": 1, "name": "Groceries"})).expect("list");
        let second: ShoppingList =
            serde_json::from_value(json!({"id": 2, "name": "Shared", "folder_name": "Team"}))
                .expect("shared list");
        let item: ListItem = serde_json::from_value(json!({
            "id": 7, "list_id": 2, "text": "Task", "notes": "Plan Ölmüller", "tags": ["Home"]
        }))
        .expect("item");
        let mut index = LocalSearchIndex::default();
        let items = HashMap::from([(2, vec![item])]);
        index.rebuild(&[first, second], &items);
        assert_eq!(index.search("ÖLMÜLLER"), [(2, 7)]);
        assert_eq!(index.search("home"), [(2, 7)]);
        assert_eq!(index.search("shared"), [(2, 7)]);
        assert_eq!(index.search("team"), [(2, 7)]);
        assert!(index.search("missing").is_empty());
        assert!(index.search(" ").is_empty());
        assert_eq!(index.entries.len(), 1);
    }

    #[kramli_test_macros::test]
    fn replacing_a_list_keeps_other_cached_items_and_stale_entries_are_removed() {
        let first: ShoppingList =
            serde_json::from_value(json!({"id": 1, "name": "Groceries"})).expect("list");
        let second: ShoppingList =
            serde_json::from_value(json!({"id": 2, "name": "Shared"})).expect("shared list");
        let old: ListItem =
            serde_json::from_value(json!({"id": 1, "text": "Old needle"})).expect("old item");
        let other: ListItem =
            serde_json::from_value(json!({"id": 2, "text": "Other needle"})).expect("other item");
        let new: ListItem =
            serde_json::from_value(json!({"id": 3, "text": "New text"})).expect("new item");
        let mut index = LocalSearchIndex::default();
        index.replace_list(&first, &[old]);
        index.replace_list(&second, &[other]);
        index.replace_list(&first, &[new]);
        assert!(index.search("old needle").is_empty());
        assert_eq!(index.search("other needle"), [(2, 2)]);
        assert_eq!(index.search("new text"), [(1, 3)]);
        index.retain_lists(&HashSet::from([2]));
        assert!(index.search("new text").is_empty());
        assert_eq!(index.search("other needle"), [(2, 2)]);
        index.replace_list(&second, &[]);
        assert!(index.search("other needle").is_empty());
    }

    #[kramli_test_macros::test]
    fn large_cache_updates_measure_incremental_indexing_instead_of_full_rebuilds() {
        let lists = (1..=50)
            .map(|id| {
                serde_json::from_value(json!({"id": id, "name": format!("List {id}")}))
                    .expect("benchmark list")
            })
            .collect::<Vec<ShoppingList>>();
        let items = lists
            .iter()
            .map(|list| {
                let items = (1..=200)
                    .map(|id| {
                        serde_json::from_value(json!({
                            "id": id,
                            "text": format!("Task {id}"),
                            "notes": "<p>Long cached note with &amp; markup</p>",
                            "tags": ["home"]
                        }))
                        .expect("benchmark item")
                    })
                    .collect::<Vec<ListItem>>();
                (list.id, items)
            })
            .collect::<HashMap<_, _>>();
        let mut index = LocalSearchIndex::default();
        index.rebuild(&lists, &items);
        let incremental = index.replace_list_cost_for_bench(&lists[0], &items[&1], 50);
        let full = index.rebuild_cost_for_bench(&lists, &items, 50);
        println!("50 incremental list refreshes: {incremental:?}; full rebuilds: {full:?}");
        assert_eq!(index.search("task 200").len(), 50);
        assert!(
            incremental < full,
            "incremental indexing must do less work than full rebuilds"
        );
    }
}
