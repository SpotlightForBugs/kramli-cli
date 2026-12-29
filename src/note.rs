use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::i18n::tr;

static MUTATION_ID_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const EMBED_PREFIX: &str = "<!--kramli-embed:";
const EMBED_SUFFIX: &str = "-->";
const MAX_DIFF_LINES: usize = 4096;

/// A canonical Parchment insert operation. Unknown attributes and embeds are
/// deliberately retained as JSON: Markdown is only an editing projection.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DeltaOp {
    pub(crate) insert: Value,
    pub(crate) attributes: Map<String, Value>,
}

impl DeltaOp {
    fn new(insert: Value, attributes: Map<String, Value>) -> Self {
        Self { insert, attributes }
    }

    fn text(text: impl Into<String>, attributes: Map<String, Value>) -> Self {
        Self::new(Value::String(text.into()), attributes)
    }

    fn from_value(value: Value) -> Option<Self> {
        let mut object = value.as_object()?.clone();
        let insert = object.remove("insert")?;
        let attributes = match object.remove("attributes") {
            None => Map::new(),
            Some(Value::Object(attributes)) => attributes,
            _ => return None,
        };
        Some(Self::new(insert, attributes))
    }

    fn to_value(&self) -> Value {
        let mut object = Map::new();
        object.insert("insert".to_string(), self.insert.clone());
        if !self.attributes.is_empty() {
            object.insert(
                "attributes".to_string(),
                Value::Object(self.attributes.clone()),
            );
        }
        Value::Object(object)
    }

    fn as_text(&self) -> Option<&str> {
        self.insert.as_str()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OpaqueEmbed {
    pub(crate) ops: Vec<DeltaOp>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NoteEmbedPreview {
    HorizontalRule,
    MarkdownTable(String),
    Image {
        source: String,
        alt: Option<String>,
    },
    Video {
        source: String,
        title: Option<String>,
    },
    Other,
}

fn note_embed_preview(ops: &[DeltaOp]) -> NoteEmbedPreview {
    let objects = ops
        .iter()
        .filter(|op| !op.insert.is_string())
        .map(|op| &op.insert)
        .collect::<Vec<_>>();
    if objects.len() != 1 {
        return NoteEmbedPreview::Other;
    }
    match objects[0].get("_type").and_then(Value::as_str) {
        Some("horizontal-rule") => NoteEmbedPreview::HorizontalRule,
        Some("table") => objects[0]
            .get("markdown")
            .and_then(Value::as_str)
            .filter(|markdown| !markdown.trim().is_empty())
            .map_or(NoteEmbedPreview::Other, |markdown| {
                NoteEmbedPreview::MarkdownTable(markdown.to_string())
            }),
        Some("image") => embed_source(objects[0]).map_or(NoteEmbedPreview::Other, |source| {
            NoteEmbedPreview::Image {
                source,
                alt: objects[0]
                    .get("alt")
                    .or_else(|| objects[0].get("title"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }
        }),
        Some("video") => embed_source(objects[0]).map_or(NoteEmbedPreview::Other, |source| {
            NoteEmbedPreview::Video {
                source,
                title: objects[0]
                    .get("title")
                    .or_else(|| objects[0].get("alt"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }
        }),
        _ => NoteEmbedPreview::Other,
    }
}

fn embed_source(embed: &Value) -> Option<String> {
    embed
        .get("source")
        .or_else(|| embed.get("src"))
        .or_else(|| embed.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|source| {
            !source.is_empty()
                && (source.starts_with('/')
                    || reqwest::Url::parse(source)
                        .is_ok_and(|url| matches!(url.scheme(), "http" | "https")))
        })
        .map(str::to_string)
}

#[derive(Clone, Debug, PartialEq)]
enum Segment {
    Text {
        text: String,
        attributes: Map<String, Value>,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum LineKind {
    Plain,
    Opaque(usize),
}

#[derive(Clone, Debug, PartialEq)]
struct DocumentLine {
    markdown: String,
    /// Original operations, including the terminating newline. These are
    /// reused verbatim whenever this line was not edited.
    ops: Vec<DeltaOp>,
    segments: Vec<Segment>,
    kind: LineKind,
}

/// Inline text run in a Quill-oriented, character-indexed document snapshot.
/// `start` and `end` are absolute Rust `char` offsets; `end` is exclusive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QuillRun {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) text: String,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strike: bool,
    pub(crate) code: bool,
    pub(crate) link: Option<String>,
}

impl QuillRun {
    fn new(text: String, attributes: &Map<String, Value>, start: usize) -> Self {
        let end = start + text.chars().count();
        Self {
            start,
            end,
            text,
            bold: truthy_attribute(attributes, "b"),
            italic: truthy_attribute(attributes, "i"),
            underline: truthy_attribute(attributes, "u"),
            strike: truthy_attribute(attributes, "s"),
            code: truthy_attribute(attributes, "c"),
            link: attributes
                .get("a")
                .or_else(|| attributes.get("link"))
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    }

    fn same_style(&self, other: &Self) -> bool {
        self.bold == other.bold
            && self.italic == other.italic
            && self.underline == other.underline
            && self.strike == other.strike
            && self.code == other.code
            && self.link == other.link
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QuillBlockStyle {
    Plain,
    Heading(u8),
    Bullet,
    Ordered,
    Quote,
    Code,
}

/// One logical Delta line. `start..end` excludes its terminating newline.
/// Opaque lines retain visible text where possible, but reject every edit that
/// touches them. Object embeds occupy one character in these offsets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QuillLine {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) has_newline: bool,
    pub(crate) runs: Vec<QuillRun>,
    pub(crate) block: QuillBlockStyle,
    pub(crate) opaque: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConflictHunk {
    pub(crate) start_line: usize,
    pub(crate) end_line: usize,
    pub(crate) base: String,
    pub(crate) local: String,
    pub(crate) server: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MergeOutcome {
    pub(crate) markdown: String,
    pub(crate) merged_delta: Option<String>,
    pub(crate) conflicts: Vec<ConflictHunk>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NoteDocument {
    pub(crate) base_delta: Vec<DeltaOp>,
    pub(crate) base_version: i64,
    pub(crate) markdown: String,
    lines: Vec<DocumentLine>,
    embeds: Vec<OpaqueEmbed>,
    saved_markdown: String,
    /// Rich operations are kept separately so `base_delta` remains the server
    /// merge baseline until a save is acknowledged.
    rich_ops: Option<Vec<DeltaOp>>,
    /// Format selected at a collapsed cursor and applied to subsequently typed
    /// text. It is deliberately not a document mutation until text is inserted.
    insertion_attributes: Option<Map<String, Value>>,
}

impl NoteDocument {
    /// Parse every valid Delta insert array, not only plain text. An empty
    /// stored delta remains empty as the base, but gets a newline when edited.
    pub(crate) fn from_payload(payload: &Value) -> Result<Self, String> {
        if !is_note_payload(payload) {
            return Err(tr("cli-note-metadata-required"));
        }
        let delta = payload
            .get("note_delta")
            .and_then(Value::as_str)
            .ok_or_else(|| tr("cli-note-metadata-required"))?;
        let base_version = payload
            .get("note_version")
            .and_then(Value::as_i64)
            .ok_or_else(|| tr("cli-note-metadata-required"))?;
        Self::from_delta(delta, base_version)
    }

    pub(crate) fn from_delta(delta: &str, base_version: i64) -> Result<Self, String> {
        let base_delta = parse_delta(delta)?;
        Ok(Self::from_ops(base_delta, base_version))
    }

    pub(crate) fn from_ops(base_delta: Vec<DeltaOp>, base_version: i64) -> Self {
        let (lines, embeds) = project_lines(&base_delta);
        let markdown = render_lines(&lines);
        Self {
            base_delta,
            base_version,
            saved_markdown: markdown.clone(),
            markdown,
            lines,
            embeds,
            rich_ops: None,
            insertion_attributes: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn to_markdown(&self) -> &str {
        &self.markdown
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.rich_ops.as_ref().is_some_and(|ops| {
            let canonical = delta_json(ops);
            canonical != delta_json(&self.base_delta)
        }) || (self.rich_ops.is_none() && self.markdown != self.saved_markdown)
    }

    #[allow(dead_code)]
    pub(crate) fn has_rich_content(&self) -> bool {
        !self.embeds.is_empty()
            || self.base_delta.iter().any(|op| {
                !op.insert.is_string()
                    || op.attributes.keys().any(|key| {
                        matches!(
                            key.as_str(),
                            "b" | "i"
                                | "u"
                                | "s"
                                | "c"
                                | "a"
                                | "link"
                                | "fg"
                                | "bg"
                                | "heading"
                                | "block"
                                | "checked"
                                | "indent"
                        )
                    })
            })
    }

    pub(crate) fn base_delta_json(&self) -> String {
        delta_json(&self.base_delta)
    }

    pub(crate) fn to_delta_json(&self) -> Result<String, String> {
        if let Some(ops) = &self.rich_ops {
            return Ok(delta_json(ops));
        }
        if !self.is_dirty() {
            return Ok(delta_json(&self.base_delta));
        }
        let base = Self::from_ops(self.base_delta.clone(), self.base_version);
        let ops = merge_markdown_lines(&base.lines, &self.markdown, &base.embeds, true)?;
        let mut canonical = Vec::new();
        for op in ops {
            push_op(&mut canonical, op);
        }
        Ok(delta_json(&canonical))
    }

    /// Apply a Markdown edit without rebuilding unaffected operations. A
    /// protected region must be present exactly once in the edited projection.
    pub(crate) fn collapsed_insertion_attributes(&self) -> Option<&Map<String, Value>> {
        self.insertion_attributes.as_ref()
    }

    pub(crate) fn set_insertion_attributes(&mut self, attributes: Option<Map<String, Value>>) {
        self.insertion_attributes = attributes;
    }

    pub(crate) fn apply_markdown_edit(&mut self, new_markdown: &str) -> Result<(), String> {
        let new_markdown = normalize_markdown(new_markdown);
        self.ensure_rich_ops()?;
        let current = Self::from_ops(self.rich_ops.clone().unwrap_or_default(), self.base_version);
        let ops = merge_markdown_lines(&current.lines, &new_markdown, &current.embeds, true)?;
        let (lines, embeds) = project_lines(&ops);
        self.markdown = new_markdown;
        self.lines = lines;
        self.embeds = embeds;
        self.insertion_attributes = None;
        self.rich_ops = Some(ops);
        Ok(())
    }

    /// Return visible rich text rather than the Markdown projection. Positions
    /// are absolute Rust `char` offsets; line-feed characters separate entries.
    pub(crate) fn quill_ops_json(&self) -> String {
        self.to_delta_json()
            .unwrap_or_else(|_| self.base_delta_json())
    }

    pub(crate) fn replace_quill_ops_json(&mut self, delta: &str) -> Result<(), String> {
        let operations = parse_delta(delta)?;
        let (lines, embeds) = project_lines(&operations);
        self.markdown = render_lines(&lines);
        self.lines = lines;
        self.embeds = embeds;
        self.rich_ops = Some(operations);
        self.insertion_attributes = None;
        Ok(())
    }

    pub(crate) fn quill_lines(&self) -> Vec<QuillLine> {
        quill_snapshot(self.rich_ops.as_deref().unwrap_or(&self.base_delta))
    }

    /// Read-only previews for the original embeds, in their document order.
    /// Unsupported content remains opaque and is never reinterpreted for edits.
    pub(crate) fn embed_previews(&self) -> Vec<NoteEmbedPreview> {
        self.embeds
            .iter()
            .map(|embed| note_embed_preview(&embed.ops))
            .collect()
    }

    /// Insert a member mention with the existing server-side link format.
    /// `start` and `end` are character offsets into the visible Quill text.
    pub(crate) fn insert_mention(
        &mut self,
        start: usize,
        end: usize,
        handle: &str,
        user_id: i64,
    ) -> Result<usize, String> {
        let source = self
            .rich_ops
            .clone()
            .unwrap_or_else(|| self.base_delta.clone());
        let mut attributes = Map::new();
        attributes.insert("a".to_string(), Value::String(format!("mention:{user_id}")));
        let replacement = format!("@{handle}");
        let chars = flatten_quill_chars(&source);
        if start > end || end > chars.len() {
            return Err(tr("cli-note-formatting-unsafe"));
        }
        if quill_line_ranges(&chars)
            .into_iter()
            .filter(|(line_start, line_end)| range_touches_line(start, end, *line_start, *line_end))
            .any(|(line_start, line_end)| quill_line_is_opaque(&chars, line_start, line_end))
        {
            return Err(tr("note-embed-edit-blocked"));
        }
        let edited = replace_quill_chars(
            &chars,
            start,
            end,
            &replacement,
            &attributes,
            &Map::new(),
            None,
        );
        let (lines, embeds) = project_lines(&rebuild_quill_ops(&edited));
        self.markdown = render_lines(&lines);
        self.lines = lines;
        self.embeds = embeds;
        self.rich_ops = Some(rebuild_quill_ops(&edited));
        self.insertion_attributes = None;
        Ok(start + replacement.chars().count())
    }

    /// Replace `start..end` using character offsets from `quill_lines`.
    /// Optional inline styles toggle on the non-empty selection (and its
    /// insertion format), while `None` inherits existing styles. The link
    /// argument is `Some(url)` to set a link and `Some("")` to remove it.
    /// A block style applies to every logical line touched by the replacement.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_quill_edit(
        &mut self,
        start: usize,
        end: usize,
        replacement: &str,
        bold: Option<bool>,
        italic: Option<bool>,
        underline: Option<bool>,
        strike: Option<bool>,
        code: Option<bool>,
        link: Option<String>,
        block: Option<QuillBlockStyle>,
    ) -> Result<(), String> {
        let source = if let Some(ops) = &self.rich_ops {
            ops.clone()
        } else if self.is_dirty() {
            let base = Self::from_ops(self.base_delta.clone(), self.base_version);
            merge_markdown_lines(&base.lines, &self.markdown, &base.embeds, true)?
        } else {
            self.base_delta.clone()
        };
        let formatting_requested = bold.is_some()
            || italic.is_some()
            || underline.is_some()
            || strike.is_some()
            || code.is_some()
            || link.is_some();
        if start == end
            && replacement.is_empty()
            && block.is_none()
            && (formatting_requested || self.insertion_attributes.is_some())
        {
            return self.select_insertion_attributes(
                &source, start, bold, italic, underline, strike, code, link,
            );
        }
        let character_count = flatten_quill_chars(&source).len();
        if start > end || end > character_count {
            return Err(tr("cli-note-formatting-unsafe"));
        }
        let pending_attributes = self.insertion_attributes.take();
        let ops = apply_quill_ops(
            &source,
            start,
            end,
            replacement,
            bold,
            italic,
            underline,
            strike,
            code,
            link,
            block,
            pending_attributes,
        )?;
        let (lines, embeds) = project_lines(&ops);
        self.markdown = render_lines(&lines);
        self.lines = lines;
        self.embeds = embeds;
        self.rich_ops = Some(ops);
        if start != end {
            self.insertion_attributes = None;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn select_insertion_attributes(
        &mut self,
        source: &[DeltaOp],
        start: usize,
        bold: Option<bool>,
        italic: Option<bool>,
        underline: Option<bool>,
        strike: Option<bool>,
        code: Option<bool>,
        link: Option<String>,
    ) -> Result<(), String> {
        let chars = flatten_quill_chars(source);
        if start > chars.len()
            || link
                .as_deref()
                .is_some_and(|url| !url.is_empty() && !safe_link(url))
        {
            return Err(tr("cli-note-formatting-unsafe"));
        }
        if quill_line_ranges(&chars)
            .into_iter()
            .filter(|(line_start, line_end)| {
                range_touches_line(start, start, *line_start, *line_end)
            })
            .any(|(line_start, line_end)| quill_line_is_opaque(&chars, line_start, line_end))
        {
            return Err(tr("note-embed-edit-blocked"));
        }
        let left = start.checked_sub(1).and_then(|index| chars.get(index));
        let right = chars.get(start);
        let source_attributes = [right, left]
            .into_iter()
            .flatten()
            .find(|character| character.ch != '\n' && character.embed.is_none())
            .map(|character| character.attributes.clone());
        let mut attributes = self
            .insertion_attributes
            .clone()
            .or(source_attributes)
            .unwrap_or_default();
        let style = InlineStyle {
            bold: bold.unwrap_or_else(|| truthy_attribute(&attributes, "b")),
            italic: italic.unwrap_or_else(|| truthy_attribute(&attributes, "i")),
            underline: underline.unwrap_or_else(|| truthy_attribute(&attributes, "u")),
            strike: strike.unwrap_or_else(|| truthy_attribute(&attributes, "s")),
            code: code.unwrap_or_else(|| truthy_attribute(&attributes, "c")),
            link: match link {
                Some(url) if url.is_empty() => None,
                Some(url) => Some(url),
                None => InlineStyle::from_attributes(&attributes).link,
            },
        };
        attributes
            .retain(|key, _| !matches!(key.as_str(), "b" | "i" | "u" | "s" | "c" | "a" | "link"));
        style.apply_to(&mut attributes);
        self.insertion_attributes = Some(attributes);
        Ok(())
    }

    /// Update the server base after a successful save while retaining edits
    /// typed after the request snapshot was taken.
    pub(crate) fn acknowledge_save(
        &mut self,
        response: &Value,
        submitted: &NoteDocument,
    ) -> Result<MergeOutcome, String> {
        let mut rebased = self.clone();
        rebased.ensure_rich_ops()?;
        let server = Self::from_payload(response)?;
        let submitted_delta = submitted.to_delta_json()?;
        let old_base = Self::from_ops(parse_delta(&submitted_delta)?, submitted.base_version);
        if rebased.quill_ops_json() == submitted_delta {
            let merged_delta = delta_json(&server.base_delta);
            *self = server;
            return Ok(MergeOutcome {
                markdown: self.markdown.clone(),
                merged_delta: Some(merged_delta),
                conflicts: Vec::new(),
            });
        }
        let local = self.markdown.clone();
        let outcome = rebased.merge_remote(server, old_base, &local)?;
        rebased.saved_markdown.clone_from(&submitted.markdown);
        *self = rebased;
        Ok(outcome)
    }

    /// Three-way merge used for live updates and save conflicts. Non-overlapping
    /// line edits merge silently. Overlapping edits remain visible for a choice.
    pub(crate) fn rebase_remote(&mut self, remote: &Value) -> Result<MergeOutcome, String> {
        let mut rebased = self.clone();
        rebased.ensure_rich_ops()?;
        let server = Self::from_payload(remote)?;
        let local = rebased.markdown.clone();
        let old_base = Self::from_ops(rebased.base_delta.clone(), rebased.base_version);
        let outcome = rebased.merge_remote(server, old_base, &local)?;
        *self = rebased;
        Ok(outcome)
    }

    fn ensure_rich_ops(&mut self) -> Result<(), String> {
        if self.rich_ops.is_some() {
            return Ok(());
        }
        if self.is_dirty() {
            let base = Self::from_ops(self.base_delta.clone(), self.base_version);
            self.rich_ops = Some(merge_markdown_lines(
                &base.lines,
                &self.markdown,
                &base.embeds,
                true,
            )?);
        } else {
            self.rich_ops = Some(self.base_delta.clone());
        }
        Ok(())
    }

    fn merge_remote(
        &mut self,
        server: Self,
        old_base: Self,
        local: &str,
    ) -> Result<MergeOutcome, String> {
        let local = normalize_markdown(local);
        let local_plain = self
            .rich_ops
            .as_deref()
            .map_or_else(|| local.clone(), quill_plain_text);
        let old_base_plain = quill_plain_text(&old_base.base_delta);
        let old_base_merge = old_base_plain.clone();
        let server_plain = quill_plain_text(&server.base_delta);
        let mut conflicts = if embeds_changed(&old_base.base_delta, &server.base_delta)
            && self.rich_ops.as_deref() != Some(old_base.base_delta.as_slice())
        {
            vec![ConflictHunk {
                start_line: 0,
                end_line: 1,
                base: old_base_plain.clone(),
                local: local_plain.clone(),
                server: server_plain.clone(),
            }]
        } else {
            Vec::new()
        };
        let outcome = if !conflicts.is_empty() {
            MergeOutcome {
                markdown: local_plain.clone(),
                merged_delta: None,
                conflicts: std::mem::take(&mut conflicts),
            }
        } else if self.rich_ops.is_some()
            && self.rich_ops.as_deref() == Some(old_base.base_delta.as_slice())
            && server_plain == local_plain
        {
            // The local document only carried the old baseline. The remote
            // Delta may change formatting without changing visible text.
            MergeOutcome {
                markdown: server_plain.clone(),
                merged_delta: None,
                conflicts: Vec::new(),
            }
        } else if self.rich_ops.is_some()
            && quill_plain_text(self.rich_ops.as_deref().unwrap_or_default()) == local_plain
            && server_plain == local_plain
        {
            // Keep locally changed attributes when the visible text matches.
            MergeOutcome {
                markdown: local_plain.clone(),
                merged_delta: None,
                conflicts: Vec::new(),
            }
        } else if self.rich_ops.is_some() && local_plain == old_base_plain {
            MergeOutcome {
                markdown: server_plain.clone(),
                merged_delta: None,
                conflicts: Vec::new(),
            }
        } else {
            three_way_merge(&old_base_merge, &local_plain, &server_plain)
        };
        if !outcome.conflicts.is_empty() {
            self.base_delta = server.base_delta;
            self.base_version = server.base_version;
            self.saved_markdown = server.markdown;
            self.markdown = local;
            return Ok(outcome);
        }
        let old_base_ops = old_base.base_delta.clone();
        let local_ops = self.rich_ops.clone();
        let ops = if self.rich_ops.as_deref() == Some(old_base.base_delta.as_slice()) {
            server.base_delta.clone()
        } else if let Some(local_ops) = self.rich_ops.clone() {
            merge_quill_visible_lines(&local_ops, &outcome.markdown)?
        } else {
            server.base_delta.clone()
        };
        let (ops, format_conflicts) = merge_quill_attributes(
            &old_base_ops,
            local_ops.as_deref(),
            &server.base_delta,
            &ops,
        )?;
        if format_conflicts {
            self.base_delta = server.base_delta;
            self.base_version = server.base_version;
            self.saved_markdown = server.markdown;
            self.markdown = local;
            return Ok(MergeOutcome {
                markdown: local_plain.clone(),
                merged_delta: None,
                conflicts: vec![ConflictHunk {
                    start_line: 0,
                    end_line: 1,
                    base: old_base_plain,
                    local: local_plain,
                    server: server_plain,
                }],
            });
        }
        let (lines, embeds) = project_lines(&ops);
        self.lines = lines;
        self.embeds = embeds;
        self.rich_ops = Some(ops);
        self.markdown = render_lines(&self.lines);
        self.base_delta = server.base_delta;
        self.base_version = server.base_version;
        self.saved_markdown = server.markdown;
        Ok(MergeOutcome {
            markdown: self.markdown.clone(),
            merged_delta: Some(delta_json(self.rich_ops.as_deref().unwrap_or_default())),
            conflicts: Vec::new(),
        })
    }

    pub(crate) fn choose_server(&mut self, remote: &Value) -> Result<(), String> {
        *self = Self::from_payload(remote)?;
        Ok(())
    }

    pub(crate) fn update_payload(&self) -> Result<Value, String> {
        self.update_payload_with_fields(Map::new())
    }

    pub(crate) fn update_payload_with_fields(
        &self,
        mut fields: Map<String, Value>,
    ) -> Result<Value, String> {
        fields.remove("list_type");
        fields.insert(
            "note_delta".to_string(),
            Value::String(self.to_delta_json()?),
        );
        fields.insert(
            "base_delta".to_string(),
            Value::String(self.base_delta_json()),
        );
        fields.insert("base_version".to_string(), Value::from(self.base_version));
        fields.insert(
            "client_mutation_id".to_string(),
            Value::String(mutation_id()),
        );
        Ok(Value::Object(fields))
    }
}

fn merge_quill_attributes(
    base: &[DeltaOp],
    local: Option<&[DeltaOp]>,
    remote: &[DeltaOp],
    merged_text: &[DeltaOp],
) -> Result<(Vec<DeltaOp>, bool), String> {
    let Some(local) = local else {
        return Ok((merged_text.to_vec(), false));
    };
    if local == base {
        return Ok((merged_text.to_vec(), false));
    }
    let base_chars = flatten_quill_chars(base);
    let local_chars = flatten_quill_chars(local);
    let remote_chars = flatten_quill_chars(remote);
    if can_merge_aligned_attributes(&base_chars, &local_chars, &remote_chars) {
        let mut output = Vec::with_capacity(base_chars.len());
        for (base, (local, remote)) in base_chars
            .iter()
            .zip(local_chars.iter().zip(remote_chars.iter()))
        {
            let mut character = if base.ch == local.ch { remote } else { local }.clone();
            let Some(attributes) =
                merge_attributes(&base.attributes, &local.attributes, &remote.attributes)
            else {
                return Ok((merged_text.to_vec(), true));
            };
            character.attributes = attributes;
            output.push(character);
        }
        return Ok((rebuild_quill_ops(&output), false));
    }
    if base_chars.len() != local_chars.len() || base_chars.len() != remote_chars.len() {
        return merge_quill_newline_only(base, local, remote, merged_text);
    }
    let mut output = Vec::with_capacity(base_chars.len());
    for index in 0..base_chars.len() {
        let base_char = &base_chars[index];
        let local_char = &local_chars[index];
        let remote_char = &remote_chars[index];
        if base_char.embed.is_some() || local_char.embed.is_some() || remote_char.embed.is_some() {
            if base_char.embed != local_char.embed && base_char.embed != remote_char.embed {
                return Ok((merged_text.to_vec(), true));
            }
            let character = if base_char.embed == local_char.embed {
                remote_char
            } else {
                local_char
            };
            output.push(character.clone());
            continue;
        }
        if local_char.ch != remote_char.ch
            && base_char.ch != local_char.ch
            && base_char.ch != remote_char.ch
        {
            return Ok((merged_text.to_vec(), true));
        }
        let mut character = if base_char.ch == local_char.ch {
            remote_char.clone()
        } else {
            local_char.clone()
        };
        let Some(attributes) = merge_attributes(
            &base_char.attributes,
            &local_char.attributes,
            &remote_char.attributes,
        ) else {
            return Ok((merged_text.to_vec(), true));
        };
        character.attributes = attributes;
        output.push(character);
    }
    Ok((rebuild_quill_ops(&output), false))
}

fn can_merge_aligned_attributes(
    base: &[QuillChar],
    local: &[QuillChar],
    remote: &[QuillChar],
) -> bool {
    base.len() == local.len()
        && base.len() == remote.len()
        && base_chars_match_visible_text(base, remote)
        && base
            .iter()
            .chain(local.iter())
            .chain(remote.iter())
            .all(|character| character.embed.is_none())
}

fn base_chars_match_visible_text(base: &[QuillChar], edited: &[QuillChar]) -> bool {
    base.len() == edited.len()
        && base
            .iter()
            .zip(edited)
            .all(|(base, edited)| base.ch == edited.ch && base.embed == edited.embed)
}

fn merge_differing_quill_text(
    base: &[DeltaOp],
    local: &[DeltaOp],
    remote: &[DeltaOp],
    merged_text: &[DeltaOp],
    base_has_newline: bool,
    remote_has_newline: bool,
) -> Result<(Vec<DeltaOp>, bool), String> {
    let base_chars = flatten_quill_chars(base);
    let remote_chars = flatten_quill_chars(remote);
    let mut merged_chars = flatten_quill_chars(merged_text);
    if quill_plain_text(base) == quill_plain_text(remote)
        && base_chars.iter().all(|ch| ch.embed.is_none())
        && remote_chars.iter().all(|ch| ch.embed.is_none())
        && merged_chars.iter().all(|ch| ch.embed.is_none())
        && merge_matching_inline_attributes(
            &base_chars,
            &flatten_quill_chars(local),
            &remote_chars,
            &mut merged_chars,
        )
        .is_err()
    {
        return Ok((merged_text.to_vec(), true));
    }
    let formatting_changed = remote_chars.len() == base_chars.len()
        && remote_chars.iter().zip(&base_chars).any(|(remote, base)| {
            remote.attributes != base.attributes || remote.embed != base.embed
        })
        && (remote_chars.len() != merged_chars.len()
            || remote_chars
                .iter()
                .zip(&merged_chars)
                .any(|(remote, merged)| {
                    remote.attributes != merged.attributes || remote.embed != merged.embed
                }));
    if remote_has_newline && !base_has_newline && merged_chars.last().is_none_or(|ch| ch.ch != '\n')
    {
        merged_chars.push(QuillChar::text('\n', Map::new()));
    }
    Ok((rebuild_quill_ops(&merged_chars), formatting_changed))
}

fn merge_matching_inline_attributes(
    base: &[QuillChar],
    local: &[QuillChar],
    remote: &[QuillChar],
    merged: &mut [QuillChar],
) -> Result<(), String> {
    let base_text = base.iter().filter(|ch| ch.ch != '\n');
    let remote_text = remote.iter().filter(|ch| ch.ch != '\n');
    let local_text = local.iter().filter(|ch| ch.ch != '\n');
    let mut merged_text = merged.iter_mut().filter(|ch| ch.ch != '\n');
    for ((base, remote), local) in base_text.zip(remote_text).zip(local_text) {
        let Some(merged) = merged_text.next() else {
            break;
        };
        if base.ch != remote.ch {
            return Err(tr("cli-note-formatting-unsafe"));
        }
        let Some(attributes) =
            merge_attributes(&base.attributes, &local.attributes, &remote.attributes)
        else {
            return Err(tr("cli-note-formatting-unsafe"));
        };
        merged.attributes = attributes;
    }
    Ok(())
}

fn merge_quill_newline_only(
    base: &[DeltaOp],
    local: &[DeltaOp],
    remote: &[DeltaOp],
    merged_text: &[DeltaOp],
) -> Result<(Vec<DeltaOp>, bool), String> {
    let local_has_newline = local
        .last()
        .and_then(DeltaOp::as_text)
        .is_some_and(|text| text.ends_with('\n'));
    let base_has_newline = base
        .last()
        .and_then(DeltaOp::as_text)
        .is_some_and(|text| text.ends_with('\n'));
    let remote_has_newline = remote
        .last()
        .and_then(DeltaOp::as_text)
        .is_some_and(|text| text.ends_with('\n'));
    let has_newline = if local_has_newline != base_has_newline {
        local_has_newline
    } else {
        remote_has_newline
    };
    let base_chars = flatten_quill_chars(base);
    let local_chars = flatten_quill_chars(local);
    let remote_chars = flatten_quill_chars(remote);
    if quill_plain_text(local) != quill_plain_text(remote) {
        return merge_differing_quill_text(
            base,
            local,
            remote,
            merged_text,
            base_has_newline,
            remote_has_newline,
        );
    }
    if local_has_newline != base_has_newline
        && remote_has_newline != base_has_newline
        && local_has_newline != remote_has_newline
    {
        return Ok((merged_text.to_vec(), true));
    }
    let mut chars = flatten_quill_chars(local);
    if base_chars_match_visible_text(&base_chars, &remote_chars)
        && base_chars.iter().all(|ch| ch.embed.is_none())
        && remote_chars.iter().all(|ch| ch.embed.is_none())
        && local_chars.iter().all(|ch| ch.embed.is_none())
    {
        for (index, character) in chars.iter_mut().enumerate() {
            if character.ch == '\n' {
                continue;
            }
            let Some(attributes) = merge_attributes(
                &base_chars[index].attributes,
                &character.attributes,
                &remote_chars[index].attributes,
            ) else {
                return Ok((merged_text.to_vec(), true));
            };
            character.attributes = attributes;
        }
    }
    if has_newline {
        if chars.last().is_none_or(|character| character.ch != '\n') {
            chars.push(QuillChar::text('\n', Map::new()));
        }
    } else if chars.last().is_some_and(|character| character.ch == '\n') {
        chars.pop();
    }
    Ok((rebuild_quill_ops(&chars), false))
}

fn merge_attributes(
    base: &Map<String, Value>,
    local: &Map<String, Value>,
    remote: &Map<String, Value>,
) -> Option<Map<String, Value>> {
    let mut merged = base.clone();
    let keys = base
        .keys()
        .chain(local.keys())
        .chain(remote.keys())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    for key in keys {
        let base_value = base.get(&key);
        let local_value = local.get(&key);
        let remote_value = remote.get(&key);
        if local_value != base_value && remote_value != base_value && local_value != remote_value {
            return None;
        }
        let value = if local_value != base_value {
            local_value
        } else {
            remote_value
        };
        match value {
            Some(value) => merged.insert(key, value.clone()),
            None => merged.remove(&key),
        };
    }
    Some(merged)
}

#[derive(Clone, Debug, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
}

impl InlineStyle {
    fn from_attributes(attributes: &Map<String, Value>) -> Self {
        Self {
            bold: truthy_attribute(attributes, "b"),
            italic: truthy_attribute(attributes, "i"),
            underline: truthy_attribute(attributes, "u"),
            strike: truthy_attribute(attributes, "s"),
            code: truthy_attribute(attributes, "c"),
            link: attributes
                .get("a")
                .or_else(|| attributes.get("link"))
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    }

    fn apply_to(&self, attributes: &mut Map<String, Value>) {
        for (key, enabled) in [
            ("b", self.bold),
            ("i", self.italic),
            ("u", self.underline),
            ("s", self.strike),
            ("c", self.code),
        ] {
            if enabled {
                attributes.insert(key.to_string(), Value::Bool(true));
            } else {
                attributes.remove(key);
            }
        }
        attributes.remove("a");
        attributes.remove("link");
        if let Some(url) = &self.link {
            attributes.insert("a".to_string(), Value::String(url.to_string()));
        }
    }
}

fn quill_block(attributes: &Map<String, Value>) -> QuillBlockStyle {
    match attributes.get("block").and_then(Value::as_str) {
        Some("ul" | "cl") => QuillBlockStyle::Bullet,
        Some("ol") => QuillBlockStyle::Ordered,
        Some("quote") => QuillBlockStyle::Quote,
        Some("code") => QuillBlockStyle::Code,
        _ => attributes
            .get("heading")
            .and_then(Value::as_u64)
            .map_or(QuillBlockStyle::Plain, |level| {
                QuillBlockStyle::Heading(level as u8)
            }),
    }
}

fn quill_snapshot(ops: &[DeltaOp]) -> Vec<QuillLine> {
    let chars = flatten_quill_chars(ops);
    quill_line_ranges(&chars)
        .into_iter()
        .map(|(line_start, line_end)| {
            let has_newline = line_end > line_start
                && chars[line_end - 1].ch == '\n'
                && chars[line_end - 1].embed.is_none();
            let end = if has_newline { line_end - 1 } else { line_end };
            let attributes = if has_newline {
                chars[line_end - 1].attributes.clone()
            } else {
                Map::new()
            };
            let mut runs = Vec::new();
            for (index, character) in chars[line_start..end].iter().enumerate() {
                let run = QuillRun::new(
                    character.ch.to_string(),
                    &character.attributes,
                    line_start + index,
                );
                if runs.last().is_some_and(|previous: &QuillRun| {
                    previous.same_style(&run) && previous.end == run.start
                }) {
                    if let Some(previous) = runs.last_mut() {
                        previous.text.push(character.ch);
                        previous.end = run.end;
                        continue;
                    }
                }
                runs.push(run);
            }
            QuillLine {
                start: line_start,
                end,
                has_newline,
                runs,
                block: quill_block(&attributes),
                opaque: quill_line_is_opaque(&chars, line_start, line_end),
            }
        })
        .collect()
}

#[derive(Clone, Debug)]
struct QuillChar {
    ch: char,
    attributes: Map<String, Value>,
    embed: Option<DeltaOp>,
}

impl QuillChar {
    fn text(ch: char, attributes: Map<String, Value>) -> Self {
        Self {
            ch,
            attributes,
            embed: None,
        }
    }

    fn embed(op: DeltaOp) -> Self {
        Self {
            ch: '\u{fffc}',
            attributes: Map::new(),
            embed: Some(op),
        }
    }
}

fn flatten_quill_chars(ops: &[DeltaOp]) -> Vec<QuillChar> {
    let mut chars = Vec::new();
    for op in ops {
        if let Some(text) = op.as_text() {
            chars.extend(
                text.chars()
                    .map(|ch| QuillChar::text(ch, op.attributes.clone())),
            );
        } else {
            chars.push(QuillChar::embed(op.clone()));
        }
    }
    chars
}

fn quill_plain_text(ops: &[DeltaOp]) -> String {
    let mut text = flatten_quill_chars(ops)
        .into_iter()
        .map(|character| character.ch)
        .collect::<String>();
    if text.ends_with('\n') {
        text.pop();
    }
    text
}

fn embeds_changed(base: &[DeltaOp], remote: &[DeltaOp]) -> bool {
    let base_embeds = base
        .iter()
        .filter(|op| !op.insert.is_string())
        .collect::<Vec<_>>();
    let remote_embeds = remote
        .iter()
        .filter(|op| !op.insert.is_string())
        .collect::<Vec<_>>();
    base_embeds != remote_embeds
}

fn literal_line_ops(line: &QuillVisibleLine, text: &str) -> Result<Vec<DeltaOp>, String> {
    if text == line.text {
        return Ok(line.ops.clone());
    }
    let mut ops = Vec::new();
    let newline = line
        .ops
        .iter()
        .find(|op| op.insert.as_str() == Some("\n"))
        .map(|op| op.attributes.clone())
        .unwrap_or_default();
    let mut chars = flatten_quill_chars(&line.ops);
    chars.retain(|character| character.ch != '\n' && character.embed.is_none());
    if chars.is_empty() {
        push_op(&mut ops, DeltaOp::text(text.to_string(), Map::new()));
    } else {
        for (index, character) in text.chars().enumerate() {
            let source = if text.chars().count() == chars.len() {
                &chars[index]
            } else {
                let scaled = index * chars.len() / text.chars().count().max(1);
                &chars[scaled.min(chars.len() - 1)]
            };
            push_op(
                &mut ops,
                DeltaOp::text(character.to_string(), source.attributes.clone()),
            );
        }
    }
    if line.ops.iter().any(|op| op.as_text() == Some("\n")) {
        push_op(&mut ops, DeltaOp::text("\n", newline));
    }
    Ok(ops)
}

fn merge_quill_visible_lines(local_ops: &[DeltaOp], merged: &str) -> Result<Vec<DeltaOp>, String> {
    let local_lines = quill_lines_from_ops(local_ops);
    let local_text = local_lines
        .iter()
        .map(|line| line.text.clone())
        .collect::<Vec<_>>();
    let merged_text = source_lines(merged)
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let local_has_terminal_newline = local_ops
        .last()
        .and_then(DeltaOp::as_text)
        .is_some_and(|text| text.ends_with('\n'));
    let mut ops = Vec::new();
    let mut seen_opaque = vec![0usize; local_lines.iter().filter(|line| line.opaque).count()];
    for change in line_diff(&local_text, &merged_text) {
        if change.tag == DiffTag::Equal {
            for (offset, line) in local_lines[change.old_start..change.old_end]
                .iter()
                .enumerate()
            {
                let has_more = change.new_start + offset + 1 < merged_text.len();
                for op in line_ops_at_merged_position(line, &line.text, has_more)? {
                    push_op(&mut ops, op);
                }
                if let Some(index) = line.opaque_index {
                    seen_opaque[index] += 1;
                }
            }
            continue;
        }
        for line in &local_lines[change.old_start..change.old_end] {
            if line.opaque {
                return Err(tr("note-embed-edit-blocked"));
            }
        }
        let is_insertion = change.old_start == change.old_end;
        for (new_index, text) in merged_text[change.new_start..change.new_end]
            .iter()
            .enumerate()
        {
            let line = (!is_insertion)
                .then(|| local_lines.get(change.old_start + new_index))
                .flatten();
            let has_more = change.new_start + new_index + 1 < merged_text.len();
            if let Some(line) = line {
                for op in line_ops_at_merged_position(line, text, has_more)? {
                    push_op(&mut ops, op);
                }
            } else {
                if new_index > 0
                    && !ops
                        .last()
                        .is_some_and(|op| op.as_text().is_some_and(|text| text.ends_with('\n')))
                {
                    push_op(&mut ops, DeltaOp::text("\n", Map::new()));
                }
                push_op(&mut ops, DeltaOp::text(text.clone(), Map::new()));
                push_op(&mut ops, DeltaOp::text("\n", Map::new()));
            }
        }
    }
    if seen_opaque.iter().any(|count| *count != 1) {
        return Err(tr("note-embed-edit-blocked"));
    }
    if !ops
        .last()
        .is_some_and(|op| op.as_text().is_some_and(|text| text.ends_with('\n')))
        && (local_has_terminal_newline || merged.ends_with('\n'))
    {
        push_op(&mut ops, DeltaOp::text("\n", Map::new()));
    }
    Ok(ops)
}

fn line_ops_at_merged_position(
    line: &QuillVisibleLine,
    text: &str,
    has_more: bool,
) -> Result<Vec<DeltaOp>, String> {
    let mut ops = literal_line_ops(line, text)?;
    if has_more
        && !ops
            .last()
            .is_some_and(|op| op.as_text().is_some_and(|text| text.ends_with('\n')))
    {
        let attributes = ops
            .last()
            .map(|op| op.attributes.clone())
            .unwrap_or_default();
        push_op(&mut ops, DeltaOp::text("\n", attributes));
    }
    Ok(ops)
}

#[derive(Clone, Debug)]
struct QuillVisibleLine {
    text: String,
    ops: Vec<DeltaOp>,
    opaque: bool,
    opaque_index: Option<usize>,
}

fn quill_lines_from_ops(ops: &[DeltaOp]) -> Vec<QuillVisibleLine> {
    let mut result = Vec::new();
    let mut current = Vec::new();
    let mut text = String::default();
    let mut opaque = false;
    for op in ops {
        if let Some(value) = op.as_text() {
            for part in value.split_inclusive('\n') {
                let has_newline = part.ends_with('\n');
                let body = part.strip_suffix('\n').unwrap_or(part);
                text.push_str(body);
                if !body.is_empty() {
                    current.push(DeltaOp::text(body, op.attributes.clone()));
                }
                if has_newline {
                    current.push(DeltaOp::text("\n", op.attributes.clone()));
                    if op.attributes.contains_key("block")
                        || op.attributes.contains_key("heading")
                        || op.attributes.contains_key("checked")
                        || op.attributes.contains_key("indent")
                    {
                        opaque |= quill_line_is_opaque(
                            &flatten_quill_chars(std::slice::from_ref(op)),
                            0,
                            1,
                        );
                    } else {
                        opaque |= !supported_inline(&op.attributes);
                    }
                    result.push(QuillVisibleLine {
                        text: std::mem::take(&mut text),
                        ops: std::mem::take(&mut current),
                        opaque,
                        opaque_index: None,
                    });
                    opaque = false;
                }
            }
        } else {
            text.push('\u{fffc}');
            current.push(op.clone());
            opaque = true;
        }
    }
    if !current.is_empty() || !text.is_empty() || result.is_empty() {
        result.push(QuillVisibleLine {
            text,
            ops: current,
            opaque,
            opaque_index: None,
        });
    }
    let mut index = 0;
    for line in &mut result {
        if line.opaque {
            line.opaque_index = Some(index);
            index += 1;
        }
    }
    result
}

fn quill_line_ranges(chars: &[QuillChar]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (index, character) in chars.iter().enumerate() {
        if character.ch == '\n' && character.embed.is_none() {
            ranges.push((start, index + 1));
            start = index + 1;
        }
    }
    if start < chars.len() || ranges.is_empty() {
        ranges.push((start, chars.len()));
    }
    ranges
}

fn range_touches_line(start: usize, end: usize, line_start: usize, line_end: usize) -> bool {
    if start == end {
        (line_start..line_end).contains(&start) || (line_start == line_end && start == line_start)
    } else {
        start < line_end && end > line_start
    }
}

fn quill_line_is_opaque(chars: &[QuillChar], start: usize, end: usize) -> bool {
    chars[start..end].iter().any(|character| {
        if character.embed.is_some() {
            return true;
        }
        if character.ch != '\n' && !supported_inline(&inline_attributes(&character.attributes)) {
            return true;
        }
        if character.ch == '\n' {
            return character
                .attributes
                .get("block")
                .and_then(Value::as_str)
                .is_some_and(|block| !matches!(block, "ul" | "ol" | "cl" | "quote" | "code"))
                || character
                    .attributes
                    .get("heading")
                    .and_then(Value::as_u64)
                    .is_some_and(|level| !(1..=6).contains(&level));
        }
        false
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_quill_ops(
    source: &[DeltaOp],
    start: usize,
    end: usize,
    replacement: &str,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    strike: Option<bool>,
    code: Option<bool>,
    link: Option<String>,
    block: Option<QuillBlockStyle>,
    insertion_override: Option<Map<String, Value>>,
) -> Result<Vec<DeltaOp>, String> {
    if start > end
        || link
            .as_deref()
            .is_some_and(|url| !url.is_empty() && !safe_link(url))
    {
        return Err(tr("cli-note-formatting-unsafe"));
    }
    let format = QuillInlineFormat {
        bold,
        italic,
        underline,
        strike,
        code,
        link,
    };
    let mut chars = flatten_quill_chars(source);
    if end > chars.len() {
        return Err(tr("cli-note-formatting-unsafe"));
    }
    let affected = affected_quill_lines(&chars, start, end)?;
    set_affected_quill_blocks(&mut chars, &affected, block);
    let insertion_attributes =
        quill_insertion_attributes(&chars, start, end, replacement, &format, insertion_override);
    let newline_attributes = chars[start..end]
        .iter()
        .chain(chars[end..].iter())
        .find(|character| character.ch == '\n' && character.embed.is_none())
        .map(|character| character.attributes.clone())
        .unwrap_or_default();
    let mut edited = replace_quill_chars(
        &chars,
        start,
        end,
        replacement,
        &insertion_attributes,
        &newline_attributes,
        block,
    );
    let replacement_end = start + replacement.chars().count();
    apply_quill_inline_format(&mut edited[start..replacement_end], &format);
    let removes_terminal_newline = end == chars.len()
        && end > start
        && chars[end - 1].ch == '\n'
        && chars[end - 1].embed.is_none()
        && !replacement.ends_with('\n');
    let preserve_unterminated =
        chars.last().is_some_and(|character| character.ch != '\n') && !replacement.contains('\n');
    if !removes_terminal_newline
        && !preserve_unterminated
        && (!edited.is_empty() || block.is_some())
    {
        ensure_quill_newline(&mut edited, block);
    }
    Ok(rebuild_quill_ops(&edited))
}

#[derive(Clone, Debug, Default)]
struct QuillInlineFormat {
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    strike: Option<bool>,
    code: Option<bool>,
    link: Option<String>,
}

fn affected_quill_lines(
    chars: &[QuillChar],
    start: usize,
    end: usize,
) -> Result<Vec<(usize, usize)>, String> {
    let affected = quill_line_ranges(chars)
        .into_iter()
        .filter(|(line_start, line_end)| range_touches_line(start, end, *line_start, *line_end))
        .collect::<Vec<_>>();
    if affected
        .iter()
        .any(|(line_start, line_end)| quill_line_is_opaque(chars, *line_start, *line_end))
    {
        return Err(tr("note-embed-edit-blocked"));
    }
    Ok(affected)
}

fn set_affected_quill_blocks(
    chars: &mut [QuillChar],
    affected: &[(usize, usize)],
    block: Option<QuillBlockStyle>,
) {
    // Retain all unrelated attributes on newline operations. A requested block
    // style changes only the canonical block keys.
    if let Some(style) = block {
        for (line_start, line_end) in affected {
            if let Some(newline) = chars[*line_start..*line_end]
                .iter_mut()
                .find(|character| character.ch == '\n' && character.embed.is_none())
            {
                set_quill_block(&mut newline.attributes, style);
            }
        }
    }
}

fn quill_inline_style_at(chars: &[QuillChar], position: usize) -> Option<InlineStyle> {
    chars
        .get(position)
        .filter(|character| character.ch != '\n' && character.embed.is_none())
        .map(|character| InlineStyle::from_attributes(&character.attributes))
}

fn quill_selected_style(
    chars: &[QuillChar],
    start: usize,
    end: usize,
    replacement: &str,
) -> InlineStyle {
    let left_style = start
        .checked_sub(1)
        .and_then(|position| quill_inline_style_at(chars, position));
    let right_style = quill_inline_style_at(chars, start);
    if start == end && !replacement.is_empty() {
        right_style.or(left_style).unwrap_or_default()
    } else {
        chars[start..end]
            .iter()
            .find(|character| character.ch != '\n' && character.embed.is_none())
            .map(|character| InlineStyle::from_attributes(&character.attributes))
            .or(left_style)
            .or(right_style)
            .unwrap_or_default()
    }
}

fn quill_insertion_attributes(
    chars: &[QuillChar],
    start: usize,
    end: usize,
    replacement: &str,
    format: &QuillInlineFormat,
    insertion_override: Option<Map<String, Value>>,
) -> Map<String, Value> {
    let selected_style = quill_selected_style(chars, start, end, replacement);
    let insertion_style = InlineStyle {
        bold: format.bold.unwrap_or(selected_style.bold),
        italic: format.italic.unwrap_or(selected_style.italic),
        underline: format.underline.unwrap_or(selected_style.underline),
        strike: format.strike.unwrap_or(selected_style.strike),
        code: format.code.unwrap_or(selected_style.code),
        link: match format.link.as_deref() {
            None => selected_style.link.clone(),
            Some("") => None,
            Some(url) => Some(url.to_string()),
        },
    };
    let has_insertion_override = insertion_override.is_some();
    let mut attributes = insertion_override.unwrap_or_default();
    if start == end && !replacement.is_empty() && !has_insertion_override {
        let mut inherited = Map::new();
        insertion_style.apply_to(&mut inherited);
        for (key, value) in inherited {
            attributes.entry(key).or_insert(value);
        }
    } else if start != end || replacement.is_empty() {
        insertion_style.apply_to(&mut attributes);
    }
    attributes
}

fn replace_quill_chars(
    chars: &[QuillChar],
    start: usize,
    end: usize,
    replacement: &str,
    insertion_attributes: &Map<String, Value>,
    newline_attributes: &Map<String, Value>,
    block: Option<QuillBlockStyle>,
) -> Vec<QuillChar> {
    // Sending the selected text unchanged is the explicit format-selection
    // operation. An empty replacement remains a normal deletion.
    let selected_text: String = chars[start..end]
        .iter()
        .map(|character| character.ch)
        .collect();
    let replacement_is_same_text = start != end && replacement == selected_text;
    let mut edited = chars[..start].to_vec();
    if replacement_is_same_text {
        edited.extend_from_slice(&chars[start..end]);
    } else {
        for ch in replacement.chars() {
            let mut attributes = if ch == '\n' {
                newline_attributes.clone()
            } else {
                insertion_attributes.clone()
            };
            if ch == '\n' {
                if let Some(style) = block {
                    set_quill_block(&mut attributes, style);
                }
            }
            edited.push(QuillChar::text(ch, attributes));
        }
    }
    edited.extend_from_slice(&chars[end..]);
    edited
}

fn apply_quill_inline_format(chars: &mut [QuillChar], format: &QuillInlineFormat) {
    // Only explicitly supplied styles change existing characters. Unspecified
    // styles (including mixed-style selections) remain exactly as they were.
    for character in chars {
        if character.ch == '\n' || character.embed.is_some() {
            continue;
        }
        for (toggle, key) in [
            (format.bold, "b"),
            (format.italic, "i"),
            (format.underline, "u"),
            (format.strike, "s"),
            (format.code, "c"),
        ] {
            if let Some(enabled) = toggle {
                if enabled {
                    character
                        .attributes
                        .insert(key.to_string(), Value::Bool(true));
                } else {
                    character.attributes.remove(key);
                }
            }
        }
        if let Some(url) = format.link.as_deref() {
            character.attributes.remove("a");
            character.attributes.remove("link");
            if !url.is_empty() {
                character
                    .attributes
                    .insert("a".to_string(), Value::String(url.to_string()));
            }
        }
    }
}

fn ensure_quill_newline(chars: &mut Vec<QuillChar>, block: Option<QuillBlockStyle>) {
    if chars
        .last()
        .is_some_and(|character| character.ch == '\n' && character.embed.is_none())
    {
        return;
    }
    let mut attributes = Map::new();
    if let Some(style) = block {
        set_quill_block(&mut attributes, style);
    }
    chars.push(QuillChar::text('\n', attributes));
}

fn set_quill_block(attributes: &mut Map<String, Value>, block: QuillBlockStyle) {
    attributes.remove("heading");
    attributes.remove("block");
    attributes.remove("checked");
    match block {
        QuillBlockStyle::Plain => {}
        QuillBlockStyle::Heading(level) => {
            attributes.insert("heading".to_string(), Value::from(level.clamp(1, 6)));
        }
        QuillBlockStyle::Bullet => {
            attributes.insert("block".to_string(), Value::String("ul".to_string()));
        }
        QuillBlockStyle::Ordered => {
            attributes.insert("block".to_string(), Value::String("ol".to_string()));
        }
        QuillBlockStyle::Quote => {
            attributes.insert("block".to_string(), Value::String("quote".to_string()));
        }
        QuillBlockStyle::Code => {
            attributes.insert("block".to_string(), Value::String("code".to_string()));
        }
    }
}

fn rebuild_quill_ops(chars: &[QuillChar]) -> Vec<DeltaOp> {
    let mut ops = Vec::new();
    for character in chars {
        if let Some(embed) = &character.embed {
            ops.push(embed.clone());
        } else {
            push_op(
                &mut ops,
                DeltaOp::text(character.ch.to_string(), character.attributes.clone()),
            );
        }
    }
    ops
}

fn parse_delta(delta: &str) -> Result<Vec<DeltaOp>, String> {
    if delta.is_empty() {
        return Ok(Vec::new());
    }
    let values: Vec<Value> =
        serde_json::from_str(delta).map_err(|_| tr("cli-note-formatting-unsafe"))?;
    values
        .into_iter()
        .map(|value| DeltaOp::from_value(value).ok_or_else(|| tr("cli-note-formatting-unsafe")))
        .collect()
}

fn delta_json(ops: &[DeltaOp]) -> String {
    serde_json::to_string(&ops.iter().map(DeltaOp::to_value).collect::<Vec<_>>())
        .unwrap_or_else(|_| "[]".to_string())
}

fn normalize_markdown(markdown: &str) -> String {
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    normalized.trim_end_matches('\n').to_string()
}

/// Split only on LF, including the final empty field. Unlike `str::lines`,
/// this preserves CR bytes and trailing empty lines in canonical Delta text.
fn source_lines(markdown: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (end, _) in markdown.match_indices('\n') {
        lines.push(&markdown[start..end]);
        start = end + 1;
    }
    lines.push(&markdown[start..]);
    lines
}

fn render_lines(lines: &[DocumentLine]) -> String {
    lines
        .iter()
        .map(|line| line.markdown.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn push_op(ops: &mut Vec<DeltaOp>, op: DeltaOp) {
    let Some(text) = op.as_text() else {
        ops.push(op);
        return;
    };
    if text.is_empty() {
        return;
    }
    if let Some(last) = ops.last_mut() {
        if last.attributes == op.attributes {
            if let Some(previous) = last.insert.as_str() {
                let joined = format!("{previous}{text}");
                last.insert = Value::String(joined);
                return;
            }
        }
    }
    ops.push(op);
}

fn inline_attributes(attributes: &Map<String, Value>) -> Map<String, Value> {
    attributes
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "heading" | "block" | "checked" | "indent"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn supported_inline(attributes: &Map<String, Value>) -> bool {
    attributes.iter().all(|(key, value)| match key.as_str() {
        "b" | "i" | "u" | "s" | "c" => value == &Value::Bool(true),
        "a" | "link" => value.as_str().is_some_and(safe_link),
        _ => false,
    })
}

fn safe_link(url: &str) -> bool {
    ["https:", "http:", "mailto:", "tel:", "sms:"]
        .iter()
        .any(|prefix| {
            url.get(..prefix.len())
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case(prefix))
        })
}

fn markdown_escape(text: &str) -> String {
    let mut result = String::default();
    for ch in text.chars() {
        if matches!(
            ch,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '~' | '|'
        ) {
            result.push('\\');
        }
        result.push(ch);
    }
    result
}

fn code_span(text: &str) -> String {
    let mut longest = 0;
    let mut current = 0;
    for ch in text.chars() {
        if ch == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    let delimiter = "`".repeat(longest + 1);
    let padding = if text.starts_with(['`', ' ']) || text.ends_with(['`', ' ']) {
        " "
    } else {
        ""
    };
    format!("{delimiter}{padding}{text}{padding}{delimiter}")
}

fn project_segments(segments: &[Segment]) -> Option<String> {
    let mut result = String::default();
    let mut index = 0;
    while index < segments.len() {
        let Segment::Text { text, attributes } = &segments[index];
        if !supported_inline(attributes) {
            return None;
        }
        let mut run = text.clone();
        let mut next = index + 1;
        while next < segments.len() {
            let Segment::Text {
                text,
                attributes: next_attributes,
            } = &segments[next];
            if next_attributes != attributes {
                break;
            }
            run.push_str(text);
            next += 1;
        }
        result.push_str(&inline_markdown(&run, attributes));
        index = next;
    }
    Some(result)
}

fn inline_markdown(text: &str, attributes: &Map<String, Value>) -> String {
    let escaped = if truthy_attribute(attributes, "c") {
        code_span(text)
    } else {
        markdown_escape(text)
    };
    let mut result = escaped;
    for (key, delimiter) in [("s", "~~"), ("b", "**"), ("i", "*")] {
        if truthy_attribute(attributes, key) {
            result = format!("{delimiter}{result}{delimiter}");
        }
    }
    if truthy_attribute(attributes, "u") {
        result = format!("<u>{result}</u>");
    }
    if let Some(url) = attributes
        .get("a")
        .or_else(|| attributes.get("link"))
        .and_then(Value::as_str)
    {
        result = format!(
            "[{result}]({})",
            url.replace(' ', "%20").replace(')', "%29")
        );
    }
    result
}

fn truthy_attribute(attributes: &Map<String, Value>, key: &str) -> bool {
    attributes.get(key) == Some(&Value::Bool(true))
}

fn indent(attributes: &Map<String, Value>) -> usize {
    attributes
        .get("indent")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(16) as usize
}

fn line_prefix(attributes: &Map<String, Value>, continuation: bool) -> String {
    let indentation = "  ".repeat(indent(attributes));
    if continuation {
        return indentation;
    }
    let prefix = match attributes.get("block").and_then(Value::as_str) {
        Some("ul") => "- ".to_string(),
        Some("ol") => "1. ".to_string(),
        Some("cl") => {
            if truthy_attribute(attributes, "checked") {
                "- [x] ".to_string()
            } else {
                "- [ ] ".to_string()
            }
        }
        Some("quote") => "> ".to_string(),
        _ => String::default(),
    };
    format!("{indentation}{prefix}")
}

fn newline_for(attributes: &Map<String, Value>, force_plain: bool) -> DeltaOp {
    let attrs = if force_plain {
        Map::new()
    } else {
        attributes
            .iter()
            .filter(|(key, _)| matches!(key.as_str(), "heading" | "block" | "checked" | "indent"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    };
    DeltaOp::text("\n", attrs)
}

fn project_lines(ops: &[DeltaOp]) -> (Vec<DocumentLine>, Vec<OpaqueEmbed>) {
    let mut lines = Vec::new();
    let mut embeds = Vec::new();
    let mut pending = Vec::new();
    let mut code: Option<DocumentLine> = None;
    let flush_code = |code: &mut Option<DocumentLine>, lines: &mut Vec<DocumentLine>| {
        if let Some(mut line) = code.take() {
            line.markdown.push_str("```");
            lines.push(line);
        }
    };
    for op in ops {
        if let Some(text) = op.as_text() {
            let parts = source_lines(text);
            for (index, part) in parts.iter().enumerate() {
                if !part.is_empty() {
                    pending.push(DeltaOp::text(*part, op.attributes.clone()));
                }
                if index + 1 == parts.len() {
                    continue;
                }
                pending.push(DeltaOp::text("\n", op.attributes.clone()));
                if op.attributes.get("block").and_then(Value::as_str) == Some("code")
                    && !pending.iter().any(|pending| !pending.insert.is_string())
                    && pending.iter().all(|pending| {
                        pending.insert.as_str() == Some("\n")
                            || supported_inline(&inline_attributes(&pending.attributes))
                    })
                {
                    let content = pending
                        .iter()
                        .filter(|pending| pending.insert != "\n")
                        .filter_map(DeltaOp::as_text)
                        .collect::<String>();
                    let line = code.get_or_insert_with(|| DocumentLine {
                        markdown: "```\n".to_string(),
                        ops: Vec::new(),
                        segments: Vec::new(),
                        kind: LineKind::Plain,
                    });
                    line.ops.extend(pending.clone());
                    line.markdown.push_str(&content);
                    line.markdown.push('\n');
                    pending.clear();
                    continue;
                }
                flush_code(&mut code, &mut lines);
                if pending.is_empty() {
                    continue;
                }
                let has_embed = pending.iter().any(|pending| pending.insert.is_object());
                let has_unknown_inline = pending.iter().any(|pending| {
                    pending.insert.as_str() != Some("\n")
                        && !supported_inline(&inline_attributes(&pending.attributes))
                });
                let newline = pending.last().expect("line has newline");
                let has_unknown_line =
                    newline.attributes.keys().any(|key| {
                        !matches!(key.as_str(), "heading" | "block" | "checked" | "indent")
                    }) || newline
                        .attributes
                        .get("block")
                        .and_then(Value::as_str)
                        .is_some_and(|block| {
                            !matches!(block, "ul" | "ol" | "cl" | "quote" | "code")
                        })
                        || newline
                            .attributes
                            .get("heading")
                            .and_then(Value::as_u64)
                            .is_some_and(|level| !(1..=6).contains(&level));
                if has_embed || has_unknown_inline || has_unknown_line {
                    let index = embeds.len();
                    embeds.push(OpaqueEmbed {
                        ops: pending.clone(),
                    });
                    lines.push(DocumentLine {
                        markdown: format!("{EMBED_PREFIX}{index}{EMBED_SUFFIX}"),
                        ops: pending.clone(),
                        segments: Vec::new(),
                        kind: LineKind::Opaque(index),
                    });
                } else {
                    let segments = pending
                        .iter()
                        .filter(|pending| pending.insert.as_str() != Some("\n"))
                        .map(|pending| Segment::Text {
                            text: pending.as_text().unwrap_or_default().to_string(),
                            attributes: inline_attributes(&pending.attributes),
                        })
                        .collect::<Vec<_>>();
                    let mut prefix = line_prefix(&newline.attributes, false);
                    if let Some(level) = newline.attributes.get("heading").and_then(Value::as_u64) {
                        prefix = format!(
                            "{}{} ",
                            "  ".repeat(indent(&newline.attributes)),
                            "#".repeat(level as usize)
                        );
                    }
                    let text = project_segments(&segments).unwrap_or_default();
                    lines.push(DocumentLine {
                        markdown: format!("{prefix}{text}"),
                        ops: pending.clone(),
                        segments,
                        kind: LineKind::Plain,
                    });
                }
                pending.clear();
            }
        } else {
            flush_code(&mut code, &mut lines);
            pending.push(op.clone());
        }
    }
    flush_code(&mut code, &mut lines);
    if !pending.is_empty() {
        let index = embeds.len();
        let text_only = pending.iter().all(|op| op.insert.is_string());
        let supported = pending.iter().all(|op| {
            supported_inline(&inline_attributes(&op.attributes))
                && op
                    .attributes
                    .keys()
                    .all(|key| !matches!(key.as_str(), "heading" | "block" | "checked" | "indent"))
        });
        if text_only && supported {
            let segments = pending
                .iter()
                .map(|op| Segment::Text {
                    text: op.as_text().unwrap_or_default().to_string(),
                    attributes: inline_attributes(&op.attributes),
                })
                .collect::<Vec<_>>();
            lines.push(DocumentLine {
                markdown: project_segments(&segments).unwrap_or_default(),
                ops: pending,
                segments,
                kind: LineKind::Plain,
            });
        } else {
            embeds.push(OpaqueEmbed {
                ops: pending.clone(),
            });
            lines.push(DocumentLine {
                markdown: format!("{EMBED_PREFIX}{index}{EMBED_SUFFIX}"),
                ops: pending,
                segments: Vec::new(),
                kind: LineKind::Opaque(index),
            });
        }
    }
    if lines.is_empty() {
        lines.push(DocumentLine {
            markdown: String::default(),
            ops: Vec::new(),
            segments: Vec::new(),
            kind: LineKind::Plain,
        });
    }
    (lines, embeds)
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum DiffTag {
    Equal,
    Delete,
    Insert,
    Replace,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DiffOp {
    tag: DiffTag,
    old_start: usize,
    old_end: usize,
    new_start: usize,
    new_end: usize,
}

fn line_diff(old: &[String], new: &[String]) -> Vec<DiffOp> {
    if old.len().saturating_mul(new.len()) > MAX_DIFF_LINES * MAX_DIFF_LINES {
        return vec![DiffOp {
            tag: DiffTag::Replace,
            old_start: 0,
            old_end: old.len(),
            new_start: 0,
            new_end: new.len(),
        }];
    }
    let mut dp = vec![vec![0_u32; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            dp[i][j] = if old[i] == new[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut raw: Vec<DiffOp> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            raw.push(DiffOp {
                tag: DiffTag::Equal,
                old_start: i,
                old_end: i + 1,
                new_start: j,
                new_end: j + 1,
            });
            i += 1;
            j += 1;
        } else if j < new.len() && (i == old.len() || dp[i][j + 1] >= dp[i + 1][j]) {
            raw.push(DiffOp {
                tag: DiffTag::Insert,
                old_start: i,
                old_end: i,
                new_start: j,
                new_end: j + 1,
            });
            j += 1;
        } else {
            raw.push(DiffOp {
                tag: DiffTag::Delete,
                old_start: i,
                old_end: i + 1,
                new_start: j,
                new_end: j,
            });
            i += 1;
        }
    }
    let mut grouped: Vec<DiffOp> = Vec::new();
    let mut index = 0;
    while index < raw.len() {
        if raw[index].tag == DiffTag::Equal {
            grouped.push(raw[index].clone());
            index += 1;
            continue;
        }
        let start = index;
        while index < raw.len() && raw[index].tag != DiffTag::Equal {
            index += 1;
        }
        grouped.push(DiffOp {
            tag: DiffTag::Replace,
            old_start: raw[start].old_start,
            old_end: raw[index - 1].old_end,
            new_start: raw[start].new_start,
            new_end: raw[index - 1].new_end,
        });
    }
    grouped
}

fn strings(value: &[String], range: std::ops::Range<usize>) -> Vec<String> {
    value.get(range).unwrap_or_default().to_vec()
}

fn merge_markdown_projection_lines(edited: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut fenced = Vec::new();
    for line in source_lines(edited) {
        if line.trim_start().starts_with("```") {
            if fenced.is_empty() {
                fenced.push(line.to_string());
            } else {
                fenced.push(line.to_string());
                lines.push(fenced.join("\n"));
                fenced.clear();
            }
        } else if fenced.is_empty() {
            lines.push(line.to_string());
        } else {
            fenced.push(line.to_string());
        }
    }
    if !fenced.is_empty() {
        lines.extend(fenced);
    }
    lines
}

fn merge_markdown_lines(
    base_lines: &[DocumentLine],
    edited_markdown: &str,
    embeds: &[OpaqueEmbed],
    protect: bool,
) -> Result<Vec<DeltaOp>, String> {
    let old = base_lines
        .iter()
        .map(|line| line.markdown.clone())
        .collect::<Vec<_>>();
    let new = merge_markdown_projection_lines(edited_markdown);
    let mut seen_embeds = vec![0_usize; embeds.len()];
    let mut ops = Vec::new();
    for change in line_diff(&old, &new) {
        if change.tag == DiffTag::Equal {
            for line in &base_lines[change.old_start..change.old_end] {
                for op in &line.ops {
                    push_op(&mut ops, op.clone());
                }
                if let LineKind::Opaque(index) = line.kind {
                    if let Some(count) = seen_embeds.get_mut(index) {
                        *count += 1;
                    }
                }
            }
            continue;
        }
        // Unchanged opaque lines inside a broad replace remain protected.
        for line in &base_lines[change.old_start..change.old_end] {
            if let LineKind::Opaque(index) = line.kind {
                let replacement_matches = new[change.new_start..change.new_end]
                    .iter()
                    .filter(|text| placeholder_index(text) == Some(index))
                    .count();
                if replacement_matches == 1 {
                    continue;
                }
                if protect {
                    return Err(tr("note-embed-edit-blocked"));
                }
                if let Some(count) = seen_embeds.get_mut(index) {
                    *count += 1;
                }
            }
        }
        for markdown in strings(&new, change.new_start..change.new_end) {
            if let Some(index) = placeholder_index(&markdown) {
                if let Some(embed) = embeds.get(index) {
                    if let Some(count) = seen_embeds.get_mut(index) {
                        *count += 1;
                    }
                    for op in &embed.ops {
                        push_op(&mut ops, op.clone());
                    }
                    continue;
                }
            }
            for op in markdown_line_ops(&markdown)? {
                push_op(&mut ops, op);
            }
        }
    }
    if protect && seen_embeds.iter().any(|count| *count != 1) {
        return Err(tr("note-embed-edit-blocked"));
    }
    if !ops
        .last()
        .is_some_and(|op| op.as_text().is_some_and(|text| text.ends_with('\n')))
    {
        push_op(&mut ops, newline_for(&Map::new(), true));
    }
    Ok(ops)
}

fn placeholder_index(line: &str) -> Option<usize> {
    let trimmed = line.trim();
    let number = trimmed
        .strip_prefix(EMBED_PREFIX)?
        .strip_suffix(EMBED_SUFFIX)?
        .trim();
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

fn markdown_line_ops(line: &str) -> Result<Vec<DeltaOp>, String> {
    if line.trim().is_empty() {
        return Ok(vec![newline_for(&Map::new(), true)]);
    }
    let trimmed = line.trim_start();
    let indent = line.len().saturating_sub(trimmed.len()) / 2;
    let mut attrs = Map::new();
    if indent > 0 {
        attrs.insert("indent".to_string(), Value::from(indent));
    }
    if let Some(rest) = fence_open(trimmed) {
        let _ = rest;
        // A single malformed fence is literal, not an instruction to delete code.
        return plain_line_ops(line, attrs);
    }
    let (content, kind) = if let Some((content, level)) = strip_heading(trimmed) {
        attrs.insert("heading".to_string(), Value::from(level));
        (content, "heading")
    } else if let Some(content) = trimmed.strip_prefix("> ") {
        attrs.insert("block".to_string(), Value::String("quote".to_string()));
        (content, "quote")
    } else if trimmed == ">" {
        attrs.insert("block".to_string(), Value::String("quote".to_string()));
        ("", "quote")
    } else if let Some(content) = strip_task(trimmed) {
        attrs.insert("block".to_string(), Value::String("cl".to_string()));
        if kind_is_checked(trimmed) {
            attrs.insert("checked".to_string(), Value::Bool(true));
        }
        (content, "cl")
    } else if let Some(content) = strip_bullet(trimmed) {
        attrs.insert("block".to_string(), Value::String("ul".to_string()));
        (content, "ul")
    } else if let Some(content) = strip_ordered(trimmed) {
        attrs.insert("block".to_string(), Value::String("ol".to_string()));
        (content, "ol")
    } else {
        (trimmed, "plain")
    };
    let _ = kind;
    let mut ops = parse_inline(content, &Map::new())?;
    ops.push(newline_for(&attrs, false));
    Ok(ops)
}

fn plain_line_ops(line: &str, attrs: Map<String, Value>) -> Result<Vec<DeltaOp>, String> {
    let mut ops = parse_inline(line, &Map::new())?;
    ops.push(newline_for(&attrs, false));
    Ok(ops)
}

fn fence_open(line: &str) -> Option<&str> {
    (line.starts_with("```") || line.starts_with("~~~")).then_some(line)
}

fn strip_heading(line: &str) -> Option<(&str, usize)> {
    let count = line.bytes().take_while(|byte| *byte == b'#').count();
    if (1..=6).contains(&count) {
        return line[count..].strip_prefix(' ').map(|text| (text, count));
    }
    None
}

fn strip_bullet(line: &str) -> Option<&str> {
    ["- ", "* ", "+ "]
        .iter()
        .find_map(|prefix| line.strip_prefix(prefix))
}

fn strip_task(line: &str) -> Option<&str> {
    let rest = strip_bullet(line).unwrap_or(line);
    for marker in ["[ ] ", "[x] ", "[X] "] {
        if let Some(text) = rest.strip_prefix(marker) {
            return Some(text);
        }
    }
    None
}

fn kind_is_checked(line: &str) -> bool {
    let rest = strip_bullet(line).unwrap_or(line);
    rest.starts_with("[x] ") || rest.starts_with("[X] ")
}

fn strip_ordered(line: &str) -> Option<&str> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    line[digits..]
        .strip_prefix(". ")
        .or_else(|| line[digits..].strip_prefix(") "))
}

#[derive(Clone, Debug)]
struct InlineParser<'a> {
    source: &'a [char],
    position: usize,
}

fn parse_inline(source: &str, inherited: &Map<String, Value>) -> Result<Vec<DeltaOp>, String> {
    let chars = source.chars().collect::<Vec<_>>();
    let mut parser = InlineParser {
        source: &chars,
        position: 0,
    };
    parser.parse(inherited)
}

impl InlineParser<'_> {
    fn parse(&mut self, inherited: &Map<String, Value>) -> Result<Vec<DeltaOp>, String> {
        let mut ops = Vec::new();
        let mut plain = String::default();
        while self.position < self.source.len() {
            let rest = self.remaining();
            if rest.starts_with('\\') && self.position + 1 < self.source.len() {
                plain.push(self.source[self.position + 1]);
                self.position += 2;
                continue;
            }
            if self.parse_code_span(&rest, inherited, &mut plain, &mut ops)?
                || self.parse_emphasis(&rest, inherited, &mut plain, &mut ops)?
                || self.parse_underline(&rest, inherited, &mut plain, &mut ops)?
                || self.parse_inline_link(&rest, inherited, &mut plain, &mut ops)?
            {
                continue;
            }
            plain.push(self.source[self.position]);
            self.position += 1;
        }
        flush_plain_inline(&mut ops, &mut plain, inherited);
        Ok(ops)
    }

    fn parse_code_span(
        &mut self,
        rest: &str,
        inherited: &Map<String, Value>,
        plain: &mut String,
        ops: &mut Vec<DeltaOp>,
    ) -> Result<bool, String> {
        if !rest.starts_with('`') {
            return Ok(false);
        }
        let count = rest.chars().take_while(|ch| *ch == '`').count();
        let delimiter = "`".repeat(count);
        let Some(end) = self.find_from(self.position + count, &delimiter) else {
            return Ok(false);
        };
        flush_plain_inline(ops, plain, inherited);
        let text = self.slice(self.position + count, end);
        let mut attrs = inherited.clone();
        attrs.insert("c".to_string(), Value::Bool(true));
        push_op(ops, DeltaOp::text(text, attrs));
        self.position = end + count;
        Ok(true)
    }

    fn parse_emphasis(
        &mut self,
        rest: &str,
        inherited: &Map<String, Value>,
        plain: &mut String,
        ops: &mut Vec<DeltaOp>,
    ) -> Result<bool, String> {
        let Some(delimiter) = ["***", "___", "~~", "**", "__", "*", "_"]
            .into_iter()
            .find(|delimiter| rest.starts_with(delimiter))
        else {
            return Ok(false);
        };
        let count = delimiter.chars().count();
        let Some(end) = self.find_from(self.position + count, delimiter) else {
            return Ok(false);
        };
        if end == self.position + count {
            return Ok(false);
        }
        flush_plain_inline(ops, plain, inherited);
        let inner = self.slice(self.position + count, end);
        let mut attrs = inherited.clone();
        match delimiter {
            "**" | "__" | "***" | "___" => {
                attrs.insert("b".to_string(), Value::Bool(true));
            }
            "~~" => {
                attrs.insert("s".to_string(), Value::Bool(true));
            }
            _ => {
                attrs.insert("i".to_string(), Value::Bool(true));
            }
        }
        if delimiter.len() == 3 {
            attrs.insert("i".to_string(), Value::Bool(true));
        }
        for op in parse_inline(&inner, &attrs)? {
            push_op(ops, op);
        }
        self.position = end + count;
        Ok(true)
    }

    fn parse_underline(
        &mut self,
        rest: &str,
        inherited: &Map<String, Value>,
        plain: &mut String,
        ops: &mut Vec<DeltaOp>,
    ) -> Result<bool, String> {
        if !rest.starts_with("<u>") {
            return Ok(false);
        }
        let Some(end) = self.find_from(self.position + 3, "</u>") else {
            return Ok(false);
        };
        flush_plain_inline(ops, plain, inherited);
        let inner = self.slice(self.position + 3, end);
        let mut attrs = inherited.clone();
        attrs.insert("u".to_string(), Value::Bool(true));
        for op in parse_inline(&inner, &attrs)? {
            push_op(ops, op);
        }
        self.position = end + 4;
        Ok(true)
    }

    fn parse_inline_link(
        &mut self,
        rest: &str,
        inherited: &Map<String, Value>,
        plain: &mut String,
        ops: &mut Vec<DeltaOp>,
    ) -> Result<bool, String> {
        if !rest.starts_with('[') {
            return Ok(false);
        }
        let Some((label, url, end)) = parse_link(self.source, self.position) else {
            return Ok(false);
        };
        if !safe_link(&url) {
            return Ok(false);
        }
        flush_plain_inline(ops, plain, inherited);
        let mut attrs = inherited.clone();
        attrs.insert("a".to_string(), Value::String(url));
        for op in parse_inline(&label, &attrs)? {
            push_op(ops, op);
        }
        self.position = end;
        Ok(true)
    }

    fn remaining(&self) -> String {
        self.source[self.position..].iter().collect()
    }

    fn find_from(&self, start: usize, needle: &str) -> Option<usize> {
        let haystack = self.source.get(start..)?.iter().collect::<String>();
        let offset = haystack.find(needle)?;
        let chars = haystack[..offset].chars().count();
        Some(start + chars)
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.source[start..end].iter().collect()
    }
}

fn flush_plain_inline(ops: &mut Vec<DeltaOp>, plain: &mut String, inherited: &Map<String, Value>) {
    if !plain.is_empty() {
        push_op(ops, DeltaOp::text(std::mem::take(plain), inherited.clone()));
    }
}

fn parse_link(source: &[char], start: usize) -> Option<(String, String, usize)> {
    let close_label = source.get(start + 1..)?.iter().position(|ch| *ch == ']')? + start + 1;
    if source.get(close_label + 1) != Some(&'(') {
        return None;
    }
    let close_url = source
        .get(close_label + 2..)?
        .iter()
        .position(|ch| *ch == ')')?
        + close_label
        + 2;
    let label = source[start + 1..close_label].iter().collect();
    let url = source[close_label + 2..close_url]
        .iter()
        .collect::<String>()
        .replace("%20", " ")
        .replace("%29", ")");
    Some((label, url, close_url + 1))
}

fn three_way_merge(base: &str, local: &str, remote: &str) -> MergeOutcome {
    if local == base {
        return MergeOutcome {
            markdown: remote.to_string(),
            merged_delta: None,
            conflicts: Vec::new(),
        };
    }
    if remote == base || remote == local {
        return MergeOutcome {
            markdown: local.to_string(),
            merged_delta: None,
            conflicts: Vec::new(),
        };
    }
    let base = source_lines(base)
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let local = source_lines(local)
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let remote = source_lines(remote)
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let local_changes = changed_diff_ops(line_diff(&base, &local));
    let remote_changes = changed_diff_ops(line_diff(&base, &remote));
    let mut conflicts = merge_conflict_ranges(&local_changes, &remote_changes, &local, &remote);
    fill_conflict_bases(&mut conflicts, &base);
    let merged = merge_changed_lines(
        &base,
        &local,
        &remote,
        &local_changes,
        &remote_changes,
        &conflicts,
    );
    fill_conflict_sides(
        &mut conflicts,
        &base,
        &local,
        &remote,
        &local_changes,
        &remote_changes,
    );
    MergeOutcome {
        markdown: merged,
        merged_delta: None,
        conflicts,
    }
}

fn changed_diff_ops(changes: Vec<DiffOp>) -> Vec<DiffOp> {
    changes
        .into_iter()
        .filter(|change| change.tag != DiffTag::Equal)
        .collect()
}

fn duplicate_diff(left: &DiffOp, right: &DiffOp, local: &[String], remote: &[String]) -> bool {
    left == right
        && strings(local, left.new_start..left.new_end)
            == strings(remote, right.new_start..right.new_end)
}

fn merge_conflict_ranges(
    local_changes: &[DiffOp],
    remote_changes: &[DiffOp],
    local: &[String],
    remote: &[String],
) -> Vec<ConflictHunk> {
    let mut conflicts: Vec<ConflictHunk> = Vec::new();
    for left in local_changes {
        for right in remote_changes {
            if duplicate_diff(left, right, local, remote) || !diff_ops_overlap(left, right) {
                continue;
            }
            let start = left.old_start.min(right.old_start);
            let end = left.old_end.max(right.old_end);
            if let Some(last) = conflicts.last_mut() {
                if start <= last.end_line {
                    last.end_line = last.end_line.max(end);
                    continue;
                }
            }
            conflicts.push(ConflictHunk {
                start_line: start,
                end_line: end,
                base: String::default(),
                local: String::default(),
                server: String::default(),
            });
        }
    }
    conflicts
}

fn diff_ops_overlap(left: &DiffOp, right: &DiffOp) -> bool {
    let left_insert = left.old_start == left.old_end;
    let right_insert = right.old_start == right.old_end;
    (left_insert && right_insert && left.old_start == right.old_start)
        || (left_insert && right.old_start < left.old_start && left.old_start < right.old_end)
        || (right_insert && left.old_start < right.old_start && right.old_start < left.old_end)
        || (!left_insert
            && !right_insert
            && left.old_start.max(right.old_start) < left.old_end.min(right.old_end))
}

fn fill_conflict_bases(conflicts: &mut [ConflictHunk], base: &[String]) {
    for hunk in conflicts {
        hunk.base = strings(base, hunk.start_line..hunk.end_line).join("\n");
    }
}

fn skip_conflicted_changes(changes: &[DiffOp], index: &mut usize, hunk: &ConflictHunk) {
    while changes
        .get(*index)
        .is_some_and(|change| change.old_start < hunk.end_line && change.old_end >= hunk.start_line)
    {
        *index += 1;
    }
}

fn merge_changed_lines(
    base: &[String],
    local: &[String],
    remote: &[String],
    local_changes: &[DiffOp],
    remote_changes: &[DiffOp],
    conflicts: &[ConflictHunk],
) -> String {
    let mut merged = Vec::new();
    let mut cursor = 0;
    let mut local_index = 0;
    let mut remote_index = 0;
    let mut conflict_index = 0;
    while cursor <= base.len() {
        if let Some(hunk) = conflicts.get(conflict_index) {
            if cursor == hunk.start_line {
                merged.extend(strings(base, hunk.start_line..hunk.end_line));
                cursor = hunk.end_line;
                conflict_index += 1;
                skip_conflicted_changes(local_changes, &mut local_index, hunk);
                skip_conflicted_changes(remote_changes, &mut remote_index, hunk);
                continue;
            }
        }
        let next_local = local_changes.get(local_index);
        let next_remote = remote_changes.get(remote_index);
        let Some(next_start) = next_local
            .map(|change| change.old_start)
            .into_iter()
            .chain(next_remote.map(|change| change.old_start))
            .chain(conflicts.get(conflict_index).map(|hunk| hunk.start_line))
            .min()
        else {
            merged.extend(strings(base, cursor..base.len()));
            break;
        };
        if cursor < next_start {
            merged.push(base[cursor].clone());
            cursor += 1;
            continue;
        }
        let duplicate = next_local.is_some_and(|left| {
            next_remote.is_some_and(|right| duplicate_diff(left, right, local, remote))
        });
        let prefer_local = next_local.is_some_and(|left| {
            next_remote.is_none_or(|right| {
                left.old_start < right.old_start
                    || (left.old_start == right.old_start && left.old_start == left.old_end)
            })
        });
        let change = if prefer_local {
            next_local
        } else {
            next_remote
        };
        if let Some(change) = change {
            let source = if prefer_local { local } else { remote };
            if !duplicate || prefer_local {
                merged.extend(strings(source, change.new_start..change.new_end));
            }
            cursor = change.old_end.max(cursor);
            if prefer_local {
                local_index += 1;
                if duplicate {
                    remote_index += 1;
                }
            } else {
                remote_index += 1;
            }
        }
    }
    merged.join("\n")
}

fn fill_conflict_sides(
    conflicts: &mut [ConflictHunk],
    base: &[String],
    local: &[String],
    remote: &[String],
    local_changes: &[DiffOp],
    remote_changes: &[DiffOp],
) {
    for hunk in conflicts {
        hunk.local = apply_fragment(base, local, local_changes, hunk.start_line, hunk.end_line);
        hunk.server = apply_fragment(base, remote, remote_changes, hunk.start_line, hunk.end_line);
    }
}

fn apply_fragment(
    base: &[String],
    edited: &[String],
    changes: &[DiffOp],
    start: usize,
    end: usize,
) -> String {
    let mut result = strings(base, start..end);
    let relevant = changes
        .iter()
        .filter(|change| {
            (change.old_start < end && change.old_end > start)
                || (change.old_start == change.old_end
                    && change.old_start >= start
                    && change.old_start <= end)
        })
        .collect::<Vec<_>>();
    for change in relevant.into_iter().rev() {
        let from = change.old_start.max(start) - start;
        let to = change.old_end.min(end) - start;
        result.splice(from..to, strings(edited, change.new_start..change.new_end));
    }
    result.join("\n")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PlainNote {
    pub(crate) content: String,
    pub(crate) delta: String,
    pub(crate) version: i64,
}

pub(crate) fn normalize_list_type(list_type: Option<String>) -> Option<String> {
    let normalized = list_type?.trim().to_ascii_lowercase().trim().to_string();
    if normalized.is_empty() {
        return None;
    }

    let canonical = match normalized.as_str() {
        "task" | "tasks" | "todo" | "todos" | "list" | "items" => "tasks",
        "note" | "notes" | "markdown" | "notizzettel" => "note",
        _ => normalized.as_str(),
    };
    Some(canonical.to_string())
}

pub(crate) fn is_note_list_type(list_type: Option<&str>) -> bool {
    normalize_list_type(list_type.map(str::to_string)).as_deref() == Some("note")
}

pub(crate) fn is_note_payload(payload: &Value) -> bool {
    is_note_list_type(payload.get("list_type").and_then(Value::as_str))
}

pub(crate) fn ensure_task_list(payload: &Value) -> Result<(), String> {
    if is_note_payload(payload) {
        Err(tr("note-task-mutation-blocked"))
    } else {
        Ok(())
    }
}

pub(crate) fn note_content(payload: &Value) -> Option<&str> {
    payload.get("note_content").and_then(Value::as_str)
}

const KRAMLI_LINK_PREVIEW_TYPE: &str = "kramli-link-preview";

fn push_insert_texts(insert: &Value, texts: &mut Vec<String>) {
    if let Some(text) = insert.as_str() {
        if !text.trim().is_empty() {
            texts.push(text.to_string());
        }
    } else if let Some(embed) = insert.as_object() {
        if embed.get("_type").and_then(Value::as_str) == Some(KRAMLI_LINK_PREVIEW_TYPE) {
            if let Some(source) = embed.get("source").and_then(Value::as_str) {
                texts.push(source.to_string());
            }
            if let Some(uri) = embed.get("uri").and_then(Value::as_str) {
                texts.push(uri.to_string());
            }
        }
    }
}

/// Collect note text fragments that may contain Kramli URLs for link-preview resolution.
pub(crate) fn collect_note_link_sources(payload: &Value) -> Vec<String> {
    let mut texts = Vec::new();
    if let Some(content) = note_content(payload) {
        if !content.trim().is_empty() {
            texts.push(content.to_string());
        }
    }
    let Some(delta) = payload.get("note_delta").and_then(Value::as_str) else {
        return texts;
    };
    if delta.is_empty() {
        return texts;
    }
    let Ok(operations) = serde_json::from_str::<Vec<Value>>(delta) else {
        return texts;
    };
    for operation in operations {
        let Some(object) = operation.as_object() else {
            continue;
        };
        if let Some(insert) = object.get("insert") {
            push_insert_texts(insert, &mut texts);
        }
        if let Some(attrs) = object.get("attributes").and_then(Value::as_object) {
            for key in ["a", "link"] {
                if let Some(url) = attrs.get(key).and_then(Value::as_str) {
                    if url.starts_with("http://") || url.starts_with("https://") {
                        texts.push(url.to_string());
                    }
                }
            }
        }
    }
    texts
}

/// Compatibility guard for the deliberately plain-text CLI/MCP commands.
pub(crate) fn validate_plain_note(payload: &Value) -> Result<PlainNote, String> {
    if !is_note_payload(payload) {
        return Err(tr("cli-note-metadata-required"));
    }
    let delta = payload
        .get("note_delta")
        .and_then(Value::as_str)
        .ok_or_else(|| tr("cli-note-metadata-required"))?;
    let version = payload
        .get("note_version")
        .and_then(Value::as_i64)
        .ok_or_else(|| tr("cli-note-metadata-required"))?;
    let expected = note_content(payload).ok_or_else(|| tr("cli-note-metadata-required"))?;
    let operations = parse_delta(delta)?;
    let mut delta_text = String::default();
    for operation in operations {
        if !operation.attributes.is_empty() {
            return Err(tr("cli-note-formatting-unsafe"));
        }
        let insert = operation
            .insert
            .as_str()
            .ok_or_else(|| tr("cli-note-formatting-unsafe"))?;
        delta_text.push_str(insert);
    }

    let terminal_newline_is_unambiguous = !expected.chars().last().is_some_and(char::is_whitespace)
        && delta_text == format!("{expected}\n");
    if delta_text != expected && !terminal_newline_is_unambiguous {
        return Err(tr("cli-note-formatting-unsafe"));
    }

    Ok(PlainNote {
        content: expected.to_string(),
        delta: delta.to_string(),
        version,
    })
}

pub(crate) fn plain_text_delta(content: &str) -> Result<String, String> {
    let mut canonical = content.replace("\r\n", "\n").replace('\r', "\n");
    if !canonical.ends_with('\n') {
        canonical.push('\n');
    }
    serde_json::to_string(&vec![json!({"insert": canonical})]).map_err(|error| error.to_string())
}

/// Plain-note payload used by existing non-interactive interfaces. The rich
/// editor uses `NoteDocument::update_payload_with_fields` directly.
pub(crate) fn safe_update_payload(
    current: &Value,
    content: &str,
    mut fields: Map<String, Value>,
) -> Result<Value, String> {
    let plain = validate_plain_note(current)?;
    fields.remove("list_type");
    fields.insert(
        "note_delta".to_string(),
        Value::String(plain_text_delta(content)?),
    );
    fields.insert("base_delta".to_string(), Value::String(plain.delta));
    fields.insert("base_version".to_string(), Value::from(plain.version));
    fields.insert(
        "client_mutation_id".to_string(),
        Value::String(mutation_id()),
    );
    Ok(Value::Object(fields))
}

pub(crate) fn mutation_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = MUTATION_ID_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("cli-{}-{nanos}-{sequence}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(delta: Value) -> Value {
        json!({
            "list_type": "note",
            "note_content": "projection",
            "note_delta": serde_json::to_string(&delta).unwrap(),
            "note_version": 7
        })
    }

    fn document(delta: Value) -> NoteDocument {
        NoteDocument::from_payload(&payload(delta)).expect("valid document")
    }

    #[kramli_test_macros::test]
    fn web_mobile_rich_fixtures_round_trip_exactly() {
        let fixtures = [
            json!([
                {"insert":"Titel"},{"insert":"\n","attributes":{"heading":1}},
                {"insert":"Text "},{"insert":"fett","attributes":{"b":true}},
                {"insert":" "},{"insert":"kursiv","attributes":{"i":true}},
                {"insert":" "},{"insert":"weg","attributes":{"s":true}},
                {"insert":" "},{"insert":"code","attributes":{"c":true}},
                {"insert":" und "},{"insert":"https://example.com/foo","attributes":{"a":"https://example.com/foo"}},
                {"insert":". Ende\n\n"}
            ]),
            json!([
                {"insert":{"_type":"image","_inline":false,"source":"https://example.com/bild.png","alt":"Alt"}},
                {"insert":"\nnach dem Bild\n"}
            ]),
            json!([{"insert":"farbig","attributes":{"fg":4281166415_u64,"bg":1509545564_u64,"b":true}},{"insert":"\n"}]),
            json!([{"insert":"offen"},{"insert":"\n","attributes":{"block":"radio","checked":false}},{"insert":"zwei"},{"insert":"\n\n","attributes":{"block":"radio","checked":false}}]),
            json!([{"insert":"Hallo "},{"insert":"@Anna Beispiel","attributes":{"a":"mention:11111111111111111111111111111111"}},{"insert":" weiter\n"}]),
            json!([{"insert":"code zeile"},{"insert":"\n\n","attributes":{"block":"code"}}]),
        ];
        for fixture in fixtures {
            let doc = document(fixture.clone());
            assert_eq!(
                doc.to_delta_json().unwrap(),
                serde_json::to_string(&fixture).unwrap()
            );
        }
    }

    #[kramli_test_macros::test]
    fn clean_save_acknowledges_server_version_and_clears_dirty_state() {
        let mut doc = document(json!([{"insert":"one\n"}]));
        doc.apply_markdown_edit("two").unwrap();
        let submitted = doc.clone();
        let response = json!({
            "list_type":"note", "note_content":"two", "note_version":8,
            "note_delta":serde_json::to_string(&json!([{"insert":"two\n"}])).unwrap(),
        });
        doc.acknowledge_save(&response, &submitted).unwrap();
        assert!(!doc.is_dirty());
        assert_eq!(doc.to_markdown(), "two");
        assert_eq!(doc.base_version, 8);
        assert_eq!(doc.to_delta_json().unwrap(), "[{\"insert\":\"two\\n\"}]");
    }

    #[kramli_test_macros::test]
    fn acknowledge_save_keeps_text_typed_during_request() {
        let mut doc = document(json!([{"insert":"one\ntwo\n"}]));
        doc.apply_markdown_edit("ONE\ntwo").unwrap();
        let submitted = doc.clone();
        doc.apply_markdown_edit("ONE\ntwo\nthree").unwrap();
        let response = json!({
            "list_type":"note", "note_content":"ONE\ntwo", "note_version":8,
            "note_delta":serde_json::to_string(&json!([{"insert":"ONE\ntwo\n"}])).unwrap(),
        });
        let result = doc.acknowledge_save(&response, &submitted).unwrap();
        assert!(result.conflicts.is_empty());
        assert_eq!(doc.to_markdown(), "ONE\ntwo\nthree");
        assert!(doc.is_dirty());
        assert_eq!(doc.base_version, 8);
        assert_eq!(doc.saved_markdown, submitted.markdown);
    }

    #[kramli_test_macros::test]
    fn supported_markdown_constructs_round_trip_without_delta_loss() {
        let delta = json!([
            {"insert":"Title"},{"insert":"\n","attributes":{"heading":1}},
            {"insert":"Bold","attributes":{"b":true}},
            {"insert":" and "},{"insert":"italic","attributes":{"i":true}},
            {"insert":" "},{"insert":"gone","attributes":{"s":true}},
            {"insert":" "},{"insert":"x()","attributes":{"c":true}},
            {"insert":" "},{"insert":"docs","attributes":{"a":"https://example.com"}},
            {"insert":"\n"},
            {"insert":"item"},{"insert":"\n","attributes":{"block":"ul"}},
            {"insert":"number"},{"insert":"\n","attributes":{"block":"ol"}},
            {"insert":"task"},{"insert":"\n","attributes":{"block":"cl","checked":true}},
            {"insert":"open"},{"insert":"\n","attributes":{"block":"cl"}},
            {"insert":"quote"},{"insert":"\n","attributes":{"block":"quote"}},
            {"insert":"fn main() {}"},{"insert":"\n","attributes":{"block":"code"}}
        ]);
        let doc = document(delta.clone());
        for expected in [
            "# Title",
            "**Bold**",
            "*italic*",
            "~~gone~~",
            "`x()`",
            "- item",
            "1. number",
            "- [x] task",
            "- [ ] open",
            "> quote",
            "```\nfn main() {}\n```",
        ] {
            assert!(
                doc.to_markdown().contains(expected),
                "{} missing in {}",
                expected,
                doc.to_markdown()
            );
        }
        assert_eq!(
            doc.to_delta_json().unwrap(),
            serde_json::to_string(&delta).unwrap()
        );
        assert!(doc.has_rich_content());
    }

    #[kramli_test_macros::test]
    fn edit_reuses_unchanged_bold_operations_and_embeds() {
        let delta = json!([
            {"insert":"keep","attributes":{"b":true,"fg":4281166415_u64}},
            {"insert":"\n","attributes":{"heading":1}},
            {"insert":{"_type":"image","source":"https://example.com/a.png","extra":{"x":1}}},
            {"insert":"\n","attributes":{"future":"line"}},
            {"insert":"old\n"}
        ]);
        let mut doc = document(delta);
        assert!(doc.to_markdown().contains("<!--kramli-embed:0-->"));
        assert!(doc.to_markdown().contains("<!--kramli-embed:1-->"));
        let edited = doc.to_markdown().replace("old", "new");
        doc.apply_markdown_edit(&edited).unwrap();
        let ops: Vec<Value> = serde_json::from_str(&doc.to_delta_json().unwrap()).unwrap();
        assert_eq!(ops[0]["attributes"]["fg"], 4281166415_u64);
        assert_eq!(ops[0]["insert"], "keep");
        assert_eq!(ops[1]["attributes"]["heading"], 1);
        assert_eq!(ops[2]["insert"]["extra"]["x"], 1);
        assert_eq!(ops[3]["attributes"]["future"], "line");
        assert!(ops.iter().any(|op| op["insert"]
            .as_str()
            .is_some_and(|text| text.starts_with("new"))));
    }

    #[kramli_test_macros::test]
    fn opaque_placeholder_cannot_be_removed_or_rewritten() {
        let mut doc = document(json!([
            {"insert":"before\n"},
            {"insert":{"_type":"table","markdown":"|a|\n|-|"}},{"insert":"\n"},
            {"insert":"after\n"}
        ]));
        let original = doc.to_markdown().to_string();
        let removed = original
            .lines()
            .filter(|line| !line.contains("kramli-embed"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(doc.apply_markdown_edit(&removed).is_err());
        assert_eq!(doc.to_markdown(), original);
        assert!(doc
            .apply_markdown_edit(&original.replace("<!--kramli-embed:0-->", "changed"))
            .is_err());
        assert_eq!(doc.to_markdown(), original);
    }

    #[kramli_test_macros::test]
    fn clear_empty_unicode_and_crlf_are_safe() {
        let mut doc = document(json!([{"insert":"hello\n"}]));
        doc.apply_markdown_edit("").unwrap();
        assert_eq!(doc.to_delta_json().unwrap(), "[{\"insert\":\"\\n\"}]");
        doc.apply_markdown_edit("Grüße 👩‍👩‍👧‍👧\r\n二行目\r\n").unwrap();
        assert_eq!(doc.to_markdown(), "Grüße 👩‍👩‍👧‍👧\n二行目");
        let decoded: Vec<Value> = serde_json::from_str(&doc.to_delta_json().unwrap()).unwrap();
        assert!(decoded.last().unwrap()["insert"]
            .as_str()
            .unwrap()
            .ends_with('\n'));
        let empty = document(json!([]));
        assert_eq!(empty.to_delta_json().unwrap(), "[]");
        let mut empty_edit = document(json!([]));
        empty_edit.apply_markdown_edit("new").unwrap();
        assert!(empty_edit.to_delta_json().unwrap().contains("\\n"));
    }

    #[kramli_test_macros::test]
    fn unchanged_missing_newline_is_not_silently_rewritten() {
        let doc = document(json!([{"insert":"no newline"}]));
        assert_eq!(
            doc.to_delta_json().unwrap(),
            "[{\"insert\":\"no newline\"}]"
        );
    }

    #[kramli_test_macros::test]
    fn non_overlapping_remote_edits_merge_and_overlaps_are_explicit() {
        let base = "one\ntwo\nthree";
        let merged = three_way_merge(base, "ONE\ntwo\nthree", "one\ntwo\nTHREE");
        assert!(merged.conflicts.is_empty());
        assert_eq!(merged.markdown, "ONE\ntwo\nTHREE");
        let conflict = three_way_merge(base, "ONE\ntwo\nthree", "uno\ntwo\nthree");
        assert_eq!(conflict.conflicts.len(), 1);
        assert_eq!(conflict.conflicts[0].base, "one");
        assert_eq!(conflict.conflicts[0].local, "ONE");
        assert_eq!(conflict.conflicts[0].server, "uno");
    }

    #[kramli_test_macros::test]
    fn remote_rebase_retains_local_edit_and_new_base_version() {
        let mut doc = document(json!([{"insert":"one\ntwo\nthree\n"}]));
        doc.apply_markdown_edit("ONE\ntwo\nthree").unwrap();
        let remote = json!({
            "list_type":"note", "note_content":"", "note_version":8,
            "note_delta":serde_json::to_string(&json!([{"insert":"one\ntwo\nTHREE\n"}])).unwrap()
        });
        let outcome = doc.rebase_remote(&remote).unwrap();
        assert!(outcome.conflicts.is_empty());
        assert_eq!(doc.base_version, 8);
        assert_eq!(doc.to_markdown(), "ONE\ntwo\nTHREE");
        assert!(doc.is_dirty());
    }

    #[kramli_test_macros::test]
    fn update_payload_contains_canonical_base_and_mutation_id() {
        let mut doc = document(json!([{"insert":"Old\n"}]));
        doc.apply_markdown_edit("New").unwrap();
        let update = doc.update_payload().unwrap();
        assert_eq!(update["note_delta"], "[{\"insert\":\"New\\n\"}]");
        assert_eq!(update["base_delta"], "[{\"insert\":\"Old\\n\"}]");
        assert_eq!(update["base_version"], 7);
        assert!(update["client_mutation_id"]
            .as_str()
            .unwrap()
            .starts_with("cli-"));
    }

    #[kramli_test_macros::test]
    fn quill_plain_edit_inserts_newlines_and_deletes_ranges() {
        let mut doc = document(json!([{"insert":"hello\n"}]));
        doc.apply_quill_edit(
            5,
            5,
            "\nworld",
            None,
            None,
            None,
            None,
            None,
            None,
            Some(QuillBlockStyle::Bullet),
        )
        .unwrap();
        let lines = doc.quill_lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].block, QuillBlockStyle::Bullet);
        assert_eq!(lines[1].block, QuillBlockStyle::Bullet);
        assert_eq!(lines[0].runs[0].text, "hello");
        assert_eq!(lines[1].runs[0].text, "world");
        doc.apply_quill_edit(5, 6, "", None, None, None, None, None, None, None)
            .unwrap();
        let lines = doc.quill_lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].runs[0].text, "helloworld");
        assert_eq!(lines[0].block, QuillBlockStyle::Bullet);
        assert!(doc.to_delta_json().unwrap().contains("helloworld"));
    }

    #[kramli_test_macros::test]
    fn quill_snapshot_exposes_styled_char_runs_and_blocks() {
        let doc = document(json!([
            {"insert":"Grüße "},
            {"insert":"bold","attributes":{"b":true}},
            {"insert":" "},
            {"insert":"mix","attributes":{"i":true,"u":true,"s":true,"c":true,"link":"https://example.com"}},
            {"insert":"\n","attributes":{"heading":2}},
            {"insert":"item"},{"insert":"\n","attributes":{"block":"ul"}},
            {"insert":"number"},{"insert":"\n","attributes":{"block":"ol"}},
            {"insert":"quote"},{"insert":"\n","attributes":{"block":"quote"}},
            {"insert":"code"},{"insert":"\n","attributes":{"block":"code"}}
        ]));
        let lines = doc.quill_lines();
        assert_eq!(lines[0].start, 0);
        assert_eq!(lines[0].end, 14);
        assert_eq!(lines[0].block, QuillBlockStyle::Heading(2));
        assert_eq!(lines[0].runs[0].text, "Grüße ");
        assert_eq!(lines[0].runs[1].start, 6);
        assert_eq!(lines[0].runs[1].end, 10);
        assert!(lines[0].runs[1].bold);
        let mixed = &lines[0].runs[3];
        assert_eq!(mixed.text, "mix");
        assert_eq!((mixed.start, mixed.end), (11, 14));
        assert!(mixed.italic && mixed.underline && mixed.strike && mixed.code);
        assert_eq!(mixed.link.as_deref(), Some("https://example.com"));
        assert_eq!(lines[1].block, QuillBlockStyle::Bullet);
        assert_eq!(lines[2].block, QuillBlockStyle::Ordered);
        assert_eq!(lines[3].block, QuillBlockStyle::Quote);
        assert_eq!(lines[4].block, QuillBlockStyle::Code);
        assert_eq!(lines[1].start, 15);
    }

    #[kramli_test_macros::test]
    fn quill_edit_replaces_unicode_text_and_toggles_styles_without_losing_baseline() {
        let original = json!([{"insert":"A👩‍👩‍👧‍👧bc\nnext\n"}]);
        let base = serde_json::to_string(&original).unwrap();
        let mut doc = document(original);
        doc.apply_quill_edit(
            2,
            4,
            "Z",
            Some(true),
            Some(true),
            Some(true),
            Some(true),
            Some(true),
            Some("https://example.com".to_string()),
            None,
        )
        .unwrap();
        let text = doc.quill_lines()[0]
            .runs
            .iter()
            .map(|run| run.text.as_str())
            .collect::<String>();
        assert_eq!(text, "A👩Z\u{200d}👧\u{200d}👧bc");
        let lines = doc.quill_lines();
        let styled = lines[0].runs.iter().find(|run| run.text == "Z").unwrap();
        assert!(styled.bold && styled.italic && styled.underline && styled.strike && styled.code);
        assert_eq!(styled.link.as_deref(), Some("https://example.com"));
        assert_eq!(doc.base_delta_json(), base);
        assert_eq!(doc.base_version, 7);
        assert!(doc.is_dirty());
        let z_start = styled.start;
        let z_end = styled.end;
        doc.apply_quill_edit(
            z_start,
            z_end,
            "Z",
            Some(false),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let lines = doc.quill_lines();
        let text = lines[0]
            .runs
            .iter()
            .map(|run| run.text.as_str())
            .collect::<String>();
        assert!(text.contains('Z'));
        assert!(lines[0]
            .runs
            .iter()
            .any(|run| run.text.contains('Z') && !run.bold));
    }

    #[kramli_test_macros::test]
    fn quill_edit_preserves_embed_and_unknown_attributes_outside_edit() {
        let delta = json!([
            {"insert":"before\n"},
            {"insert":{"_type":"image","source":"https://example.com/a.png","extra":{"x":1}}},
            {"insert":"\n","attributes":{"future":"line"}},
            {"insert":"old\n"}
        ]);
        let original = serde_json::to_string(&delta).unwrap();
        let mut doc = document(delta);
        let lines = doc.quill_lines();
        assert!(lines[1].opaque);
        assert_eq!(lines[1].runs[0].text, "\u{fffc}");
        assert!(doc
            .apply_quill_edit(7, 8, "x", None, None, None, None, None, None, None)
            .is_err());
        assert_eq!(doc.to_delta_json().unwrap(), original);
        let after_start = lines[2].start;
        doc.apply_quill_edit(
            after_start,
            after_start + 3,
            "new",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let result: Value = serde_json::from_str(&doc.to_delta_json().unwrap()).unwrap();
        let ops = result.as_array().unwrap();
        assert_eq!(ops[1]["insert"]["extra"]["x"], 1);
        assert_eq!(ops[2]["attributes"]["future"], "line");
        assert!(ops.iter().any(|op| op["insert"]
            .as_str()
            .is_some_and(|text| text.contains("new"))));
        assert_eq!(doc.base_delta_json(), original);
    }

    #[kramli_test_macros::test]
    fn quill_block_edits_keep_indent_and_unrelated_newline_attributes() {
        let mut doc = document(json!([
            {"insert":"one"},{"insert":"\n","attributes":{"heading":1,"indent":2,"future":42}},
            {"insert":"two\n"}
        ]));
        doc.apply_quill_edit(
            0,
            0,
            "",
            None,
            None,
            None,
            None,
            None,
            None,
            Some(QuillBlockStyle::Quote),
        )
        .unwrap();
        let ops: Vec<Value> = serde_json::from_str(&doc.to_delta_json().unwrap()).unwrap();
        assert_eq!(ops[1]["attributes"]["block"], "quote");
        assert_eq!(ops[1]["attributes"]["indent"], 2);
        assert_eq!(ops[1]["attributes"]["future"], 42);
        assert_eq!(doc.quill_lines()[0].block, QuillBlockStyle::Quote);
    }

    #[kramli_test_macros::test]
    fn quill_rich_edits_survive_non_overlapping_remote_rebase() {
        let mut doc = document(json!([{"insert":"one\ntwo\n"}]));
        doc.apply_quill_edit(0, 3, "ONE", Some(true), None, None, None, None, None, None)
            .unwrap();
        let remote = json!({
            "list_type":"note", "note_content":"", "note_version":8,
            "note_delta":serde_json::to_string(&json!([{"insert":"one\nTWO\n"}])).unwrap()
        });
        let result = doc.rebase_remote(&remote).unwrap();
        assert!(result.conflicts.is_empty());
        assert_eq!(doc.base_version, 8);
        assert!(doc.quill_lines()[0].runs.iter().any(|run| run.bold));
        let delta = doc.to_delta_json().unwrap();
        assert!(delta.contains("ONE"));
        assert!(delta.contains("TWO"));
        assert!(delta.contains("\"b\":true"));
    }

    #[kramli_test_macros::test]
    fn rich_remote_rebase_compares_visible_text_not_markdown_markup() {
        let mut doc = document(json!([{"insert":"Title\nbody\n"}]));
        doc.apply_quill_edit(
            0,
            0,
            "",
            None,
            None,
            None,
            None,
            None,
            None,
            Some(QuillBlockStyle::Heading(1)),
        )
        .unwrap();
        let remote = json!({
            "list_type":"note", "note_content":"", "note_version":8,
            "note_delta":serde_json::to_string(&json!([{"insert":"Title\nchanged\n"}])).unwrap()
        });
        assert!(doc.to_delta_json().unwrap().contains("\"heading\":1"));
        let result = doc.rebase_remote(&remote).unwrap();
        assert!(result.conflicts.is_empty());
        let delta = doc.to_delta_json().unwrap();
        assert!(delta.contains("\"heading\":1"), "{delta}");
        let lines = doc.quill_lines();
        assert_eq!(lines[0].block, QuillBlockStyle::Heading(1));
        assert_eq!(lines[0].runs[0].text, "Title");
        assert_eq!(lines[1].runs[0].text, "changed");
    }

    #[kramli_test_macros::test]
    fn visible_merge_does_not_swap_distinct_adjacent_embeds() {
        let first = DeltaOp::new(
            json!({"_type":"image","source":"first.png","future":1}),
            Map::new(),
        );
        let second = DeltaOp::new(
            json!({"_type":"image","source":"second.png","future":2}),
            Map::new(),
        );
        let local = vec![
            first.clone(),
            DeltaOp::text("\n", Map::new()),
            second.clone(),
            DeltaOp::text("\n", Map::new()),
            DeltaOp::text("local\n", Map::new()),
        ];
        let ops = merge_quill_visible_lines(&local, "\u{fffc}\n\u{fffc}\nlocal\n").unwrap();
        let values = ops.iter().map(DeltaOp::to_value).collect::<Vec<_>>();
        assert_eq!(values[0]["insert"]["source"], "first.png");
        assert_eq!(values[2]["insert"]["source"], "second.png");
        assert_eq!(values[0]["insert"]["future"], 1);
        assert_eq!(values[2]["insert"]["future"], 2);
    }

    #[kramli_test_macros::test]
    fn failed_rebase_keeps_the_whole_local_document_unchanged() {
        let mut doc = document(json!([{"insert":"Title\nbody\n"}]));
        doc.apply_quill_edit(
            0,
            0,
            "",
            None,
            None,
            None,
            None,
            None,
            None,
            Some(QuillBlockStyle::Heading(1)),
        )
        .unwrap();
        let before = doc.clone();
        let remote = json!({
            "list_type":"note", "note_version":8, "note_delta":"not-json"
        });
        assert!(doc.rebase_remote(&remote).is_err());
        assert_eq!(doc, before);
    }

    #[kramli_test_macros::test]
    fn save_acknowledgement_keeps_formatting_added_during_the_request() {
        let mut doc = document(json!([{"insert":"one\ntwo\n"}]));
        doc.apply_quill_edit(0, 3, "ONE", None, None, None, None, None, None, None)
            .unwrap();
        let submitted = doc.clone();
        doc.apply_quill_edit(0, 3, "ONE", Some(true), None, None, None, None, None, None)
            .unwrap();
        let response = json!({
            "list_type":"note", "note_content":"ONE\ntwo", "note_version":8,
            "note_delta":serde_json::to_string(&json!([{"insert":"ONE\ntwo\n"}])).unwrap(),
        });
        let result = doc.acknowledge_save(&response, &submitted).unwrap();
        assert!(result.conflicts.is_empty());
        assert!(doc.is_dirty());
        assert_eq!(doc.base_version, 8);
        assert!(doc.quill_lines()[0].runs.iter().any(|run| run.bold));
        assert!(doc.to_delta_json().unwrap().contains("\"b\":true"));
    }

    #[kramli_test_macros::test]
    fn non_string_embeds_round_trip_and_reject_rich_edits() {
        let delta = json!([
            {"insert": 42, "attributes": {"future": {"nested": true}}},
            {"insert": "\n"},
            {"insert": null},
            {"insert": true},
            {"insert": [{"future": "array"}]},
            {"insert": "\n"},
            {"insert": "after\n"}
        ]);
        let original = serde_json::to_string(&delta).unwrap();
        let mut doc = document(delta);
        assert_eq!(doc.to_delta_json().unwrap(), original);
        assert!(doc.quill_lines()[0].opaque);
        assert!(doc
            .apply_quill_edit(0, 1, "x", None, None, None, None, None, None, None)
            .is_err());
        let after_start = doc
            .quill_lines()
            .iter()
            .find(|line| !line.opaque && line.runs.iter().any(|run| run.text.contains("after")))
            .expect("editable line")
            .start;
        doc.apply_quill_edit(
            after_start,
            after_start + 5,
            "new",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let result = doc.to_delta_json().unwrap();
        assert!(result.contains("42"));
        assert!(result.contains("null"));
        assert!(result.contains("true"));
        assert!(result.contains("future"));
        assert!(result.contains("new"));
        assert_eq!(doc.base_delta_json(), original);
    }

    #[kramli_test_macros::test]
    fn unknown_inline_and_block_attributes_make_the_whole_line_opaque() {
        for original in [
            json!([
                {"insert":"protected","attributes":{"future":"inline"}},
                {"insert":"\n","attributes":{"heading":1}},
                {"insert":"editable\n"}
            ]),
            json!([
                {"insert":"protected"},
                {"insert":"\n","attributes":{"block":"future","heading":1}},
                {"insert":"editable\n"}
            ]),
        ] {
            let mut doc = document(original);
            let lines = doc.quill_lines();
            assert!(lines[0].opaque);
            assert!(!lines[1].opaque);
            assert!(doc
                .apply_quill_edit(
                    9,
                    9,
                    "",
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(QuillBlockStyle::Plain)
                )
                .is_err());
            doc.apply_quill_edit(11, 19, "changed", None, None, None, None, None, None, None)
                .unwrap();
            let delta = doc.to_delta_json().unwrap();
            assert!(delta.contains("future"));
            assert!(delta.contains("changed"));
        }
    }

    #[kramli_test_macros::test]
    fn formatting_only_remote_changes_are_accepted_with_local_rich_edits() {
        let mut doc = document(json!([{"insert":"one\ntwo\n"}]));
        doc.apply_quill_edit(0, 3, "ONE", Some(true), None, None, None, None, None, None)
            .unwrap();
        let remote = payload(json!([
            {"insert":"one","attributes":{"i":true}},
            {"insert":"\ntwo\n"}
        ]));
        let outcome = doc.rebase_remote(&remote).unwrap();
        assert!(outcome.conflicts.is_empty());
        assert!(doc.quill_lines()[0].runs.iter().any(|run| run.bold));
        assert_eq!(
            doc.quill_lines()[0]
                .runs
                .iter()
                .map(|run| run.text.as_str())
                .collect::<String>(),
            "ONE"
        );
        assert!(doc.is_dirty());

        let remote = payload(json!([
            {"insert":"one","attributes":{"i":true}},
            {"insert":"\ntwo\n"}
        ]));
        doc.apply_quill_edit(4, 7, "two", None, None, Some(true), None, None, None, None)
            .unwrap();
        let before = doc.to_delta_json().unwrap();
        doc.rebase_remote(&remote).unwrap();
        assert_eq!(doc.to_delta_json().unwrap(), before);
    }

    #[kramli_test_macros::test]
    fn mixed_selection_toggles_only_the_requested_attribute() {
        let mut doc = document(json!([
            {"insert":"bold","attributes":{"b":true}},
            {"insert":"plain\n"}
        ]));
        doc.apply_quill_edit(
            0,
            9,
            "boldplain",
            Some(false),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let ops: Value = serde_json::from_str(&doc.to_delta_json().unwrap()).unwrap();
        assert!(ops
            .as_array()
            .unwrap()
            .iter()
            .all(|op| { op["attributes"]["b"] != true }));
        assert_eq!(
            doc.quill_lines()[0]
                .runs
                .iter()
                .map(|run| run.text.as_str())
                .collect::<String>(),
            "boldplain"
        );

        doc.apply_quill_edit(
            0,
            9,
            "boldplain",
            Some(true),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(doc.quill_lines()[0].runs.iter().all(|run| run.bold));
    }

    #[kramli_test_macros::test]
    fn markdown_edit_uses_current_rich_projection_and_updates_offsets() {
        let mut doc = document(json!([{"insert":"old\n"}]));
        doc.apply_markdown_edit("new-longer-text").unwrap();
        assert_eq!(doc.quill_lines()[0].runs[0].text, "new-longer-text");
        doc.replace_quill_ops_json("[{\"insert\":{\"future\":42}},{\"insert\":\"\\n\"}]")
            .unwrap();
        let projection = doc.to_markdown().to_string();
        doc.apply_markdown_edit(&projection).unwrap();
        assert_eq!(
            doc.to_delta_json().unwrap(),
            "[{\"insert\":{\"future\":42}},{\"insert\":\"\\n\"}]"
        );
    }

    #[kramli_test_macros::test]
    fn duplicate_opaque_placeholder_is_rejected() {
        let mut doc = document(json!([
            {"insert":{"future":42}},{"insert":"\n"},{"insert":"old\n"}
        ]));
        let edited = format!("{}\n<!--kramli-embed:0-->", doc.to_markdown());
        assert!(doc.apply_markdown_edit(&edited).is_err());
    }

    #[kramli_test_macros::test]
    fn code_block_and_unknown_attributes_survive_unrelated_markdown_edit() {
        let mut doc = document(json!([
            {"insert":"code","attributes":{"future":{"nested":true}}},
            {"insert":"\n","attributes":{"block":"code"}},
            {"insert":"old\n"}
        ]));
        doc.apply_markdown_edit(&doc.to_markdown().replace("old", "new"))
            .unwrap();
        let delta = doc.to_delta_json().unwrap();
        assert!(delta.contains("nested"));
        assert!(delta.contains("code"));
        assert!(delta.contains("new"));
    }

    #[kramli_test_macros::test]
    fn remote_embed_changes_with_local_edits_require_explicit_choice() {
        let mut doc = document(json!([
            {"insert":{"image":"a.png"}},{"insert":"\n"},{"insert":"one\n"}
        ]));
        doc.apply_quill_edit(2, 5, "ONE", None, None, None, None, None, None, None)
            .unwrap();
        let outcome = doc
            .rebase_remote(&payload(json!([
                {"insert":{"image":"b.png","nested":{"x":1}}},{"insert":"\n"},{"insert":"one\n"}
            ])))
            .unwrap();
        assert!(!outcome.conflicts.is_empty());
        assert!(doc.to_delta_json().unwrap().contains("a.png"));
    }

    #[kramli_test_macros::test]
    fn terminal_blank_line_removal_is_not_lost_during_merge() {
        let mut doc = document(json!([{"insert":"one\n\n"}]));
        doc.apply_quill_edit(0, 3, "one", Some(true), None, None, None, None, None, None)
            .unwrap();
        let outcome = doc
            .rebase_remote(&payload(json!([{"insert":"one\n"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty());
        assert!(doc.quill_lines()[0].runs.iter().all(|run| run.bold));
        let delta: Value = serde_json::from_str(&doc.to_delta_json().unwrap()).unwrap();
        assert_eq!(delta[0]["insert"], "one");
        assert!(delta[0]["attributes"]["b"].as_bool().unwrap_or_default());
        assert_eq!(delta[1]["insert"], "\n");
    }

    #[kramli_test_macros::test]
    fn changed_lines_remain_literal_and_inherit_local_style() {
        let mut doc = document(json!([{"insert":"one\n"}]));
        doc.apply_quill_edit(0, 3, "one", Some(true), None, None, None, None, None, None)
            .unwrap();
        let outcome = doc
            .rebase_remote(&payload(json!([{"insert":"**two**\n"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty());
        assert_eq!(doc.quill_lines()[0].runs[0].text, "**two**");
        assert!(doc.quill_lines()[0].runs[0].bold);
    }

    #[kramli_test_macros::test]
    fn disjoint_remote_formatting_merges_with_local_text_edits() {
        let mut doc = document(json!([{"insert":"one\ntwo\n"}]));
        doc.apply_quill_edit(0, 3, "ONE", None, None, None, None, None, None, None)
            .unwrap();
        let outcome = doc.rebase_remote(&payload(json!([
            {"insert":"one\n"},{"insert":"two","attributes":{"b":true,"future":{"x":1}}},{"insert":"\n"}
        ]))).unwrap();
        assert!(
            outcome.conflicts.is_empty(),
            "{outcome:?}; {}",
            doc.to_delta_json().unwrap()
        );
        let delta = doc.to_delta_json().unwrap();
        assert!(delta.contains("ONE"));
        assert!(delta.contains("future"), "{delta}");
        assert!(delta.contains("b"), "{delta}");
    }

    #[kramli_test_macros::test]
    fn merge_preserves_mixed_inline_runs() {
        let mut doc = document(json!([
            {"insert":"one","attributes":{"b":true}},
            {"insert":" two","attributes":{"i":true}},
            {"insert":"\nplain\n"}
        ]));
        doc.apply_quill_edit(8, 13, "PLAIN", None, None, None, None, None, None, None)
            .unwrap();
        let outcome = doc
            .rebase_remote(&payload(json!([
                {"insert":"one","attributes":{"b":true,"u":true}},
                {"insert":" two","attributes":{"i":true}},
                {"insert":"\nplain\n"}
            ])))
            .unwrap();
        assert!(outcome.conflicts.is_empty());
        let lines = doc.quill_lines();
        assert_eq!(lines[0].runs[0].text, "one");
        assert!(lines[0].runs[0].bold && lines[0].runs[0].underline);
        assert!(lines[0]
            .runs
            .iter()
            .any(|run| run.text == " two" && run.italic && !run.bold));
    }

    #[kramli_test_macros::test]
    fn terminal_newline_presence_is_merged() {
        let mut doc = document(json!([{"insert":"one\n"}]));
        doc.apply_quill_edit(0, 3, "one", Some(true), None, None, None, None, None, None)
            .unwrap();
        let outcome = doc
            .rebase_remote(&payload(json!([{"insert":"one"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty());
        assert!(!doc.quill_lines()[0].has_newline);
        assert!(doc.quill_lines()[0].runs[0].bold);
    }

    #[kramli_test_macros::test]
    fn validates_only_lossless_plain_deltas_for_legacy_commands() {
        let plain = json!({
            "list_type": "note", "note_content": "first\nsecond",
            "note_delta": "[{\"insert\":\"first\"},{\"insert\":\"\\nsecond\\n\"}]", "note_version": 7
        });
        let parsed = validate_plain_note(&plain).expect("plain Delta should be editable");
        assert_eq!(parsed.content, "first\nsecond");
        assert_eq!(parsed.version, 7);
        for unsafe_note in [
            json!({"list_type":"note","note_content":"bold","note_delta":"[{\"insert\":\"bold\",\"attributes\":{\"bold\":true}}]","note_version":8}),
            json!({"list_type":"note","note_content":"","note_delta":"[{\"insert\":{\"image\":\"x\"}},{\"insert\":\"\\n\"}]","note_version":9}),
            json!({"list_type":"note","note_content":"Old","note_delta":"[{\"insert\":\"Old \\n\"}]","note_version":10}),
        ] {
            assert!(validate_plain_note(&unsafe_note).is_err());
        }
        assert!(NoteDocument::from_payload(&plain).is_ok());
    }

    #[kramli_test_macros::test]
    fn collects_link_sources_from_note_delta() {
        let payload = json!({
            "list_type": "note", "note_content": "Visible https://kramli.de/privacy",
            "note_delta": "[{\"insert\":\"Title\\n\"},{\"insert\":\"Link\",\"attributes\":{\"a\":\"https://kram.li/i/InviteToken_1\"}},{\"insert\":{\"_type\":\"kramli-link-preview\",\"source\":\"https://kram.li/PvxNDHrxliG3YtBaq-k1fg.json\"}}]", "note_version": 1
        });
        let sources = collect_note_link_sources(&payload);
        assert!(sources
            .iter()
            .any(|text| text.contains("kramli.de/privacy")));
        assert!(sources
            .iter()
            .any(|text| text.contains("kram.li/i/InviteToken_1")));
        assert!(sources
            .iter()
            .any(|text| text.contains("PvxNDHrxliG3YtBaq-k1fg.json")));
    }

    #[kramli_test_macros::test]
    fn normalize_list_type_handles_whitespace_and_unknown_aliases() {
        assert_eq!(normalize_list_type(Some("  ".to_string())), None);
        assert_eq!(
            normalize_list_type(Some("shopping".to_string())).as_deref(),
            Some("shopping")
        );
        assert_eq!(
            normalize_list_type(Some("NOTIZZETTEL".to_string())).as_deref(),
            Some("note")
        );
    }

    #[kramli_test_macros::test]
    fn collect_note_link_sources_handles_delta_edge_cases() {
        assert!(collect_note_link_sources(
            &json!({"list_type":"note","note_content":"  ","note_delta":"not-json"})
        )
        .is_empty());
        assert_eq!(
            collect_note_link_sources(
                &json!({"list_type":"note","note_content":"Hello","note_delta":""})
            ),
            vec!["Hello".to_string()]
        );
        let sources = collect_note_link_sources(
            &json!({"list_type":"note","note_delta":"[42,{\"insert\":\" \"},{\"insert\":{\"_type\":\"kramli-link-preview\",\"uri\":\"https://kramli.de/lists/1\"}},{\"insert\":\"x\",\"attributes\":{\"link\":\"https://kramli.de/privacy\"}}]"}),
        );
        assert!(sources.contains(&"https://kramli.de/lists/1".to_string()));
        assert!(sources.contains(&"https://kramli.de/privacy".to_string()));
    }

    #[kramli_test_macros::test]
    fn collect_note_link_sources_reads_embed_uri_without_source() {
        assert_eq!(
            collect_note_link_sources(
                &json!({"list_type":"note","note_delta":"[{\"insert\":{\"_type\":\"kramli-link-preview\",\"uri\":\"https://kramli.de/uri-only\"}}]"})
            ),
            vec!["https://kramli.de/uri-only".to_string()]
        );
    }

    #[kramli_test_macros::test]
    fn collect_note_link_sources_reads_embed_source_and_uri() {
        let sources = collect_note_link_sources(
            &json!({"list_type":"note","note_delta":"[{\"insert\":{\"_type\":\"kramli-link-preview\",\"source\":\"https://kramli.de/source\",\"uri\":\"https://kramli.de/uri\"}}]"}),
        );
        assert!(sources.contains(&"https://kramli.de/source".to_string()));
        assert!(sources.contains(&"https://kramli.de/uri".to_string()));
    }

    #[kramli_test_macros::test]
    fn collect_note_link_sources_skips_whitespace_only_insert_text() {
        assert!(collect_note_link_sources(
            &json!({"list_type":"note","note_delta":"[{\"insert\":\" \"}]"})
        )
        .is_empty());
    }

    #[kramli_test_macros::test]
    fn collect_note_link_sources_skips_numeric_insert_operations() {
        assert!(collect_note_link_sources(
            &json!({"list_type":"note","note_delta":"[{\"insert\":42}]"})
        )
        .is_empty());
    }

    #[kramli_test_macros::test]
    fn collect_note_link_sources_skips_non_preview_embeds_and_non_text_inserts() {
        assert!(collect_note_link_sources(&json!({"list_type":"note","note_delta":"[{\"insert\":{\"other\":true}},{\"insert\":42},{\"insert\":{\"_type\":\"image\",\"source\":\"https://kramli.de/image.png\"}}]"})).is_empty());
    }

    #[kramli_test_macros::test]
    fn collect_note_link_sources_reads_anchor_attributes() {
        assert_eq!(
            collect_note_link_sources(
                &json!({"list_type":"note","note_delta":"[{\"insert\":\"docs\",\"attributes\":{\"a\":\"https://kramli.de/docs\"}}]"})
            ),
            vec!["docs".to_string(), "https://kramli.de/docs".to_string()]
        );
    }

    #[kramli_test_macros::test]
    fn validate_plain_note_accepts_empty_delta_operations() {
        let parsed = validate_plain_note(
            &json!({"list_type":"note","note_content":"","note_delta":"","note_version":1}),
        )
        .unwrap();
        assert_eq!(parsed.content, "");
        assert_eq!(parsed.delta, "");
    }

    #[kramli_test_macros::test]
    fn builds_versioned_payload_and_preserves_clear() {
        let payload = safe_update_payload(&json!({"list_type":"note","note_content":"Old","note_delta":"[{\"insert\":\"Old\\n\"}]","note_version":4}), "", Map::new()).unwrap();
        assert_eq!(payload["note_delta"], "[{\"insert\":\"\\n\"}]");
        assert_eq!(payload["base_delta"], "[{\"insert\":\"Old\\n\"}]");
        assert_eq!(payload["base_version"], 4);
        assert!(payload["client_mutation_id"]
            .as_str()
            .unwrap()
            .starts_with("cli-"));
    }

    #[kramli_test_macros::test]
    fn payload_validation_rejects_missing_metadata_and_invalid_operation_attributes() {
        assert!(NoteDocument::from_payload(&json!({
            "list_type": "note", "note_delta": "[]"
        }))
        .is_err());
        assert!(NoteDocument::from_payload(&json!({
            "list_type": "note", "note_version": 1
        }))
        .is_err());
        assert!(NoteDocument::from_payload(&json!({"list_type":"tasks"})).is_err());
        for delta in [
            "[{\"insert\":\"text\",\"attributes\":true}]",
            "[{\"insert\":\"text\",\"attributes\":null}]",
        ] {
            assert!(NoteDocument::from_delta(delta, 1).is_err(), "{delta}");
        }
        let rich = document(json!([
            {"insert":"colored","attributes":{"fg":1,"bg":2}},
            {"insert":"\n","attributes":{"block":"cl","checked":true,"indent":1}},
            {"insert":"heading"},{"insert":"\n","attributes":{"heading":1}}
        ]));
        assert!(rich.has_rich_content());
        assert!(!document(json!([{"insert":"plain\n"}])).has_rich_content());
    }

    #[kramli_test_macros::test]
    fn markdown_conversion_uses_dirty_projection_and_quill_export_never_drops_the_base() {
        let mut doc = document(json!([{"insert":"base\n"}]));
        doc.markdown = "edited".to_string();
        assert_eq!(doc.to_delta_json().unwrap(), "[{\"insert\":\"edited\\n\"}]");
        let mut protected = document(json!([{"insert":{"image":"kept"}},{"insert":"\n"}]));
        let base = protected.base_delta_json();
        protected.markdown.clear();
        assert_eq!(protected.quill_ops_json(), base);
    }

    #[kramli_test_macros::test]
    fn collapsed_formatting_inherits_styles_and_rejects_unsafe_input() {
        let mut doc = document(json!([
            {"insert":"left","attributes":{"b":true,"i":true,"u":true,"s":true,"c":true,"a":"https://example.com"}},
            {"insert":"right\n"}
        ]));
        doc.apply_quill_edit(0, 0, "", Some(true), None, None, None, None, None, None)
            .unwrap();
        let attributes = doc.collapsed_insertion_attributes().unwrap();
        assert_eq!(attributes["a"], "https://example.com");
        for key in ["b", "i", "u", "s", "c"] {
            assert!(attributes[key].as_bool().unwrap_or_default(), "{key}");
        }
        doc.apply_quill_edit(
            0,
            0,
            "",
            None,
            None,
            None,
            None,
            None,
            Some(String::default()),
            None,
        )
        .unwrap();
        assert!(!doc
            .collapsed_insertion_attributes()
            .unwrap()
            .contains_key("a"));
        doc.apply_quill_edit(0, 0, "X", None, None, None, None, None, None, None)
            .unwrap();
        assert!(doc.quill_lines()[0].runs[0].link.is_none());
        doc.apply_quill_edit(
            0,
            0,
            "",
            None,
            None,
            None,
            None,
            None,
            Some("HTTPS://example.com".to_string()),
            None,
        )
        .unwrap();
        assert_eq!(
            doc.collapsed_insertion_attributes().unwrap()["a"],
            "HTTPS://example.com"
        );
        doc.apply_quill_edit(0, 0, "", Some(true), None, None, None, None, None, None)
            .unwrap();
        doc.apply_quill_edit(0, 0, "", None, None, None, None, None, None, None)
            .unwrap();
        let before = doc.to_delta_json().unwrap();
        let current = doc.to_delta_json().unwrap();
        for (start, end, replacement, url, collapsed) in [
            (0, 0, "", Some("javascript:alert(1)".to_string()), true),
            (0, 0, "", Some("javascript:alert(1)".to_string()), false),
        ] {
            if collapsed {
                doc.set_insertion_attributes(Some(Map::new()));
            }
            assert!(doc
                .apply_quill_edit(
                    start,
                    end,
                    replacement,
                    None,
                    None,
                    None,
                    None,
                    None,
                    url,
                    None
                )
                .is_err());
            assert_eq!(doc.to_delta_json().unwrap(), current);
        }
        for (start, end, replacement, url, collapsed) in [
            (usize::MAX, usize::MAX, "", None, true),
            (2, 1, "", None, false),
            (0, usize::MAX, "", None, false),
            (0, 0, "", Some("javascript:alert(1)".to_string()), true),
            (0, 0, "", Some("javascript:alert(1)".to_string()), false),
        ] {
            if collapsed {
                doc.set_insertion_attributes(Some(Map::new()));
            }
            assert!(doc
                .apply_quill_edit(
                    start,
                    end,
                    replacement,
                    Some(true),
                    None,
                    None,
                    None,
                    None,
                    url,
                    None,
                )
                .is_err());
            assert_eq!(doc.to_delta_json().unwrap(), before);
        }
        let mut embed = document(json!([{"insert":{"image":"x"}},{"insert":"\n"}]));
        assert!(embed
            .apply_quill_edit(0, 0, "", Some(true), None, None, None, None, None, None)
            .is_err());
        assert!(apply_quill_ops(
            &[],
            0,
            1,
            "",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .is_err());
        doc.apply_quill_edit(0, 0, "", Some(true), None, None, None, None, None, None)
            .unwrap();
        doc.apply_quill_edit(0, 0, "B", None, None, None, None, None, None, None)
            .unwrap();
        assert!(doc.quill_lines()[0].runs[0].bold);
        for (replacement, expected_text) in [("ordered", "ordered"), ("", "")] {
            let mut blocks = document(json!([]));
            blocks
                .apply_quill_edit(
                    0,
                    0,
                    replacement,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(QuillBlockStyle::Ordered),
                )
                .unwrap();
            assert_eq!(blocks.quill_lines()[0].block, QuillBlockStyle::Ordered);
            assert_eq!(blocks.to_markdown(), format!("1. {expected_text}"));
        }
        assert!(project_segments(&[Segment::Text {
            text: "protected".into(),
            attributes: Map::from_iter([("future".to_string(), json!(true))]),
        }])
        .is_none());
        assert_eq!(
            line_prefix(&Map::from_iter([("indent".to_string(), json!(2))]), true),
            "    "
        );
        let (opaque_lines, _) = project_lines(&[
            DeltaOp::new(json!({"image":"x"}), Map::new()),
            DeltaOp::text("\n", Map::new()),
        ]);
        let embed = OpaqueEmbed {
            ops: vec![DeltaOp::new(json!({"image":"x"}), Map::new())],
        };
        assert!(merge_markdown_lines(
            &opaque_lines,
            "<!--kramli-embed:0-->\n<!--kramli-embed:0-->",
            std::slice::from_ref(&embed),
            true,
        )
        .is_err());
        let protected = merge_quill_visible_lines(
            &opaque_lines
                .iter()
                .flat_map(|line| line.ops.clone())
                .collect::<Vec<_>>(),
            "",
        );
        assert!(protected.is_err());
        assert!(merge_markdown_lines(&opaque_lines, "", &[embed], false).is_ok());
        let mut unterminated = document(json!([{"insert":"no newline"}]));
        unterminated.apply_markdown_edit("no newline").unwrap();
        assert_eq!(
            unterminated.to_delta_json().unwrap(),
            "[{\"insert\":\"no newline\\n\"}]"
        );
    }

    #[kramli_test_macros::test]
    fn save_rebase_and_server_choice_update_baselines_without_losing_pending_edits() {
        let mut doc = document(json!([{"insert":"base\n"}]));
        doc.markdown = "pending".to_string();
        let submitted = doc.clone();
        doc.markdown = "later".to_string();
        let outcome = doc
            .acknowledge_save(&payload(json!([{"insert":"pending\n"}])), &submitted)
            .unwrap();
        assert!(outcome.conflicts.is_empty(), "{outcome:?}");
        assert_eq!(doc.to_markdown(), "later");
        assert_eq!(doc.base_delta_json(), "[{\"insert\":\"pending\\n\"}]");

        let mut local_only = document(json!([{"insert":"same\n"}]));
        let remote = payload(json!([{"insert":"same","attributes":{"b":true}},{"insert":"\n"}]));
        let outcome = local_only.rebase_remote(&remote).unwrap();
        assert!(outcome.conflicts.is_empty());
        assert_eq!(local_only.to_markdown(), "**same**");
        assert!(local_only.quill_lines()[0].runs[0].bold);

        let mut dirty_quill = document(json!([{"insert":"one\ntwo\n"}]));
        dirty_quill.markdown = "ONE\ntwo".to_string();
        dirty_quill
            .apply_quill_edit(0, 3, "ONE", Some(true), None, None, None, None, None, None)
            .unwrap();
        assert!(dirty_quill
            .apply_quill_edit(4, 7, "TWO", None, None, None, None, None, None, None)
            .is_ok());
        let mut dirty_noop = document(json!([{"insert":"one\ntwo\n"}]));
        dirty_noop.markdown = "one\nTWO".to_string();
        assert!(dirty_noop
            .apply_quill_edit(0, 3, "ONE", None, None, None, None, None, None, None)
            .is_ok());
        assert_eq!(dirty_noop.to_markdown(), "ONE\nTWO");
        let mut dirty_conflict = document(json!([{"insert":"base\n"}]));
        dirty_conflict.markdown = "local".to_string();
        assert_eq!(
            dirty_conflict
                .rebase_remote(&payload(json!([{"insert":"server\n"}])))
                .unwrap()
                .conflicts
                .len(),
            1
        );
        let mut local_attribute = document(json!([{"insert":"one\n"}]));
        let outcome = local_attribute
            .rebase_remote(&payload(json!([{"insert":"changed\n"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty());
        assert_eq!(local_attribute.to_markdown(), "changed");
        let mut pending = document(json!([{"insert":"base\n"}]));
        pending.markdown = "pending".to_string();
        let outcome = pending
            .rebase_remote(&payload(json!([{"insert":"pending\n"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty());
        assert_eq!(pending.to_markdown(), "pending");

        let mut conflict = document(json!([{"insert":"base\n"}]));
        conflict
            .apply_quill_edit(0, 4, "local", None, None, None, None, None, None, None)
            .unwrap();
        let outcome = conflict
            .rebase_remote(&payload(json!([{"insert":"server\n"}])))
            .unwrap();
        assert_eq!(outcome.conflicts.len(), 1);
        assert_eq!(conflict.to_markdown(), "local");
        conflict
            .choose_server(&payload(json!([{"insert":"chosen\n"}])))
            .unwrap();
        assert_eq!(conflict.to_markdown(), "chosen");

        let fields = Map::from_iter([("list_type".to_string(), json!("note"))]);
        let update = conflict.update_payload_with_fields(fields).unwrap();
        assert!(update.get("list_type").is_none());
        assert_eq!(update["note_delta"], "[{\"insert\":\"chosen\\n\"}]");
    }

    #[kramli_test_macros::test]
    fn attribute_merge_rejects_conflicting_changes_and_combines_disjoint_embed_changes() {
        let merged = vec![DeltaOp::text("abc\n", Map::new())];
        let embed_ops = |name: &str| {
            vec![
                DeltaOp::text("a", Map::new()),
                DeltaOp::new(json!({"image":name}), Map::new()),
                DeltaOp::text("c\n", Map::new()),
            ]
        };
        let base = embed_ops("base");
        let local = embed_ops("local");
        let remote = embed_ops("remote");
        let (_, conflict) = merge_quill_attributes(&base, Some(&local), &remote, &merged).unwrap();
        assert!(conflict);
        let (_, conflict) = merge_quill_attributes(&base, Some(&base), &base, &merged).unwrap();
        assert!(!conflict);

        let base = embed_ops("base");
        let local = vec![DeltaOp::text(
            "abc\n",
            Map::from_iter([("b".to_string(), json!(true))]),
        )];
        let remote = vec![DeltaOp::text(
            "abc\n",
            Map::from_iter([("b".to_string(), json!(false))]),
        )];
        let (_, conflict) = merge_quill_attributes(&base, Some(&local), &remote, &merged).unwrap();
        assert!(conflict);

        let local = embed_ops("local");
        let (ops, conflict) = merge_quill_attributes(&base, Some(&local), &base, &merged).unwrap();
        assert!(!conflict);
        assert_eq!(ops[1].insert, json!({"image":"local"}));
        let (ops, conflict) =
            merge_quill_attributes(&base, Some(&base), &embed_ops("remote"), &merged).unwrap();
        assert!(!conflict);
        assert_eq!(ops, merged);
        let base = embed_ops("base");
        let local = embed_ops("local");
        let (ops, conflict) = merge_quill_attributes(&base, Some(&local), &base, &merged).unwrap();
        assert!(!conflict);
        assert_eq!(ops[1].insert, json!({"image":"local"}));
        let base = vec![DeltaOp::text("one\n", Map::new())];
        let remote = vec![DeltaOp::text("two\n", Map::new())];
        let (ops, conflict) = merge_quill_attributes(&base, None, &remote, &remote).unwrap();
        assert!(!conflict);
        assert_eq!(ops, remote);
        let local = vec![DeltaOp::text("xne\n", Map::new())];
        let (_, conflict) = merge_quill_attributes(&base, Some(&local), &remote, &remote).unwrap();
        assert!(conflict);
        let remote = vec![DeltaOp::text("one\n", Map::new())];
        let local = vec![DeltaOp::text("one", Map::new())];
        let (_, conflict) = merge_quill_newline_only(&base, &local, &remote, &base).unwrap();
        assert!(!conflict);
        let base = vec![DeltaOp::text("one", Map::new())];
        let local = vec![DeltaOp::text("local", Map::new())];
        let remote = vec![DeltaOp::text("remote", Map::new())];
        let merged = vec![DeltaOp::text("merged", Map::new())];
        let (ops, conflict) = merge_quill_newline_only(&base, &local, &remote, &merged).unwrap();
        assert!(!conflict);
        assert_eq!(quill_plain_text(&ops), "merged");
        assert!(!ops.last().unwrap().as_text().unwrap().ends_with('\n'));
        let base = Map::from_iter([
            ("a".to_string(), json!(1)),
            ("remove".to_string(), json!(true)),
        ]);
        let local = Map::from_iter([("a".to_string(), json!(2))]);
        let remote = base.clone();
        let merged = merge_attributes(&base, &local, &remote).unwrap();
        assert_eq!(merged["a"], 2);
        assert!(!merged.contains_key("remove"));
    }

    #[kramli_test_macros::test]
    fn terminal_newline_rebase_preserves_only_the_changed_side() {
        let mut local_without = document(json!([{"insert":"one\n"}]));
        local_without
            .apply_quill_edit(3, 4, "", None, None, None, None, None, None, None)
            .unwrap();
        let outcome = local_without
            .rebase_remote(&payload(json!([{"insert":"one\n"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty());
        assert!(!local_without.quill_lines()[0].has_newline);

        let outcome = local_without
            .rebase_remote(&payload(json!([{"insert":"one"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty(), "{outcome:?}");
        assert!(!local_without.quill_lines()[0].has_newline);

        let mut unterminated_multiline = document(json!([{"insert":"one\ntwo\nthree"}]));
        unterminated_multiline
            .apply_quill_edit(8, 13, "THREE", None, None, None, None, None, None, None)
            .unwrap();
        let outcome = unterminated_multiline
            .rebase_remote(&payload(json!([{"insert":"one\ntwo\nthree\n"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty(), "{outcome:?}");
        assert_eq!(
            unterminated_multiline.to_delta_json().unwrap(),
            "[{\"insert\":\"one\\ntwo\\nTHREE\\n\"}]"
        );

        let mut unterminated = document(json!([{"insert":"one"}]));
        unterminated
            .apply_quill_edit(0, 3, "ONE", None, None, None, None, None, None, None)
            .unwrap();
        let outcome = unterminated
            .rebase_remote(&payload(json!([{"insert":"one\ntwo\n"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty(), "{outcome:?}");
        assert_eq!(
            unterminated.to_delta_json().unwrap(),
            "[{\"insert\":\"ONE\\ntwo\\n\"}]"
        );

        for (base, local_edit, remote, expected) in [
            (
                json!([{"insert":"one"}]),
                Some((0, 3, "ONE")),
                json!([{"insert":"zero\none"}]),
                "zero\nONE",
            ),
            (
                json!([{"insert":"one\ntwo\n"}]),
                Some((4, 7, "TWO")),
                json!([{"insert":"one\nnew\ntwo\n"}]),
                "one\nnew\nTWO\n",
            ),
            (
                json!([{"insert":"one\ntwo\n"}]),
                Some((0, 3, "ONE")),
                json!([{"insert":"one\nnew\ntwo\n"}]),
                "ONE\nnew\ntwo\n",
            ),
            (
                json!([{"insert":"one\ntwo\n"}]),
                Some((0, 3, "ONE")),
                json!([{"insert":"one\nnew\ntwo\n"}]),
                "ONE\nnew\ntwo\n",
            ),
        ] {
            let mut doc = document(base);
            if let Some((start, end, replacement)) = local_edit {
                doc.apply_quill_edit(
                    start,
                    end,
                    replacement,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
            }
            let outcome = doc.rebase_remote(&payload(remote.clone())).unwrap();
            assert_eq!(
                outcome.markdown,
                expected.trim_end_matches('\n'),
                "text merge remote={remote}"
            );
            assert!(outcome.conflicts.is_empty(), "{outcome:?}");
            assert_eq!(
                flatten_quill_chars(doc.rich_ops.as_deref().unwrap())
                    .into_iter()
                    .map(|character| character.ch)
                    .collect::<String>(),
                expected,
                "remote={remote}"
            );
        }

        let mut formatting = document(json!([{"insert":"one","attributes":{"i":true}}]));
        formatting
            .apply_quill_edit(0, 3, "ONE", None, None, None, None, None, None, None)
            .unwrap();
        let outcome = formatting
            .rebase_remote(&payload(json!([
                {"insert":"one","attributes":{"i":true,"u":true}},{"insert":"\n"}
            ])))
            .unwrap();
        assert!(outcome.conflicts.is_empty(), "{outcome:?}");
        assert!(formatting
            .quill_lines()
            .iter()
            .flat_map(|line| &line.runs)
            .any(|run| run.underline));
        assert!(formatting
            .quill_lines()
            .iter()
            .flat_map(|line| &line.runs)
            .any(|run| run.italic));
        assert!(formatting
            .quill_lines()
            .iter()
            .flat_map(|line| &line.runs)
            .any(|run| run.italic));

        let mut local_with = document(json!([{"insert":"one"}]));
        local_with
            .apply_quill_edit(0, 0, "prefix\n", None, None, None, None, None, None, None)
            .unwrap();
        local_with
            .apply_quill_edit(6, 9, "one", Some(true), None, None, None, None, None, None)
            .unwrap();
        let outcome = local_with
            .rebase_remote(&payload(json!([{"insert":"prefix\none"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty(), "{outcome:?}");
        assert!(local_with.quill_lines().last().unwrap().has_newline);

        let mut local = document(json!([{"insert":"one\n"}]));
        local
            .apply_quill_edit(0, 3, "one", Some(true), None, None, None, None, None, None)
            .unwrap();
        let outcome = local
            .rebase_remote(&payload(json!([
                {"insert":"one","attributes":{"b":false,"i":true}},{"insert":"\n"}
            ])))
            .unwrap();
        assert_eq!(outcome.conflicts.len(), 1);
        let mut local = document(json!([{"insert":"one\ntwo\n"}]));
        local.markdown = "ONE\ntwo".to_string();
        let outcome = local
            .rebase_remote(&payload(json!([{"insert":"one\nTWO\n"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty());
        assert_eq!(local.to_markdown(), "ONE\nTWO");

        let mut local = document(json!([{"insert":"one"}]));
        local
            .apply_quill_edit(0, 0, "prefix\n", None, None, None, None, None, None, None)
            .unwrap();
        local
            .apply_quill_edit(6, 9, "one", Some(true), None, None, None, None, None, None)
            .unwrap();
        let outcome = local
            .rebase_remote(&payload(json!([{"insert":"prefix\none"}])))
            .unwrap();
        assert!(outcome.conflicts.is_empty(), "{outcome:?}");
        assert!(local.quill_lines().last().unwrap().has_newline);

        let base = vec![
            DeltaOp::text("one", Map::new()),
            DeltaOp::text("\n", Map::from_iter([("b".to_string(), json!(true))])),
        ];
        let local = vec![DeltaOp::text("local", Map::new())];
        let remote = vec![
            DeltaOp::text("remote", Map::new()),
            DeltaOp::text("\n", Map::new()),
        ];
        let (ops, conflict) = merge_quill_newline_only(&base, &local, &remote, &base).unwrap();
        assert!(!conflict, "visible text merges independently; {ops:?}");
        assert_eq!(ops, base);
        let remote = vec![
            DeltaOp::text("one", Map::new()),
            DeltaOp::text("\n", Map::new()),
        ];
        let (_, formatting_changed) =
            merge_quill_newline_only(&base, &local, &remote, &base).unwrap();
        assert!(formatting_changed);
    }

    #[kramli_test_macros::test]
    fn visible_line_rebase_retains_newline_styles_and_rejects_changed_opaque_lines() {
        let local = vec![
            DeltaOp::text("bold", Map::from_iter([("b".to_string(), json!(true))])),
            DeltaOp::text(
                "\n",
                Map::from_iter([("block".to_string(), json!("quote"))]),
            ),
        ];
        let ops = merge_quill_visible_lines(&local, "plain-long").unwrap();
        assert_eq!(ops.last().unwrap().attributes["block"], "quote");
        assert!(ops[0].attributes["b"].as_bool().unwrap());
        let same = merge_quill_visible_lines(&local, "bold").unwrap();
        assert_eq!(same, local);
        let added = merge_quill_visible_lines(&local, "bold\nnew").unwrap();
        assert!(delta_json(&added).contains("new"));
        assert!(merge_quill_visible_lines(&local, "").is_ok());
        let unterminated =
            merge_quill_visible_lines(&[DeltaOp::text("plain", Map::new())], "changed").unwrap();
        assert_eq!(quill_plain_text(&unterminated), "changed");
        let opaque = vec![
            DeltaOp::new(json!({"image":"x"}), Map::new()),
            DeltaOp::text("\n", Map::new()),
        ];
        assert!(merge_quill_visible_lines(&opaque, "changed").is_err());
        assert!(merge_quill_visible_lines(&opaque, "").is_err());
        assert_eq!(quill_lines_from_ops(&[]).len(), 1);
    }

    #[kramli_test_macros::test]
    fn canonical_projection_preserves_unknown_unterminated_ops_and_does_not_invent_placeholders() {
        let mut doc = document(json!([{"insert":"protected","attributes":{"future":1}}]));
        assert!(doc.to_markdown().contains("kramli-embed:0"));
        assert!(doc.apply_markdown_edit("").is_err());
        let mut doc = document(json!([{"insert":"text"}]));
        doc.markdown = "prefix\n<!--kramli-embed:0-->\nsuffix".to_string();
        assert_eq!(
            doc.to_delta_json().unwrap(),
            "[{\"insert\":\"prefix\\n<!--kramli-embed:0-->\\nsuffix\\n\"}]"
        );
        let lines = project_lines(&[
            DeltaOp::text("\n", Map::new()),
            DeltaOp::new(json!({"image":"x"}), Map::new()),
        ]);
        assert_eq!(lines.0.len(), 2);
        assert_eq!(lines.1.len(), 1);
        let (plain, _) = project_lines(&[DeltaOp::text("a\nb", Map::new())]);
        assert_eq!(render_lines(&plain), "a\nb");
    }

    #[kramli_test_macros::test]
    fn markdown_line_parser_handles_malformed_fences_block_markers_and_literal_fallbacks() {
        let mut doc = document(json!([{"insert":"old\n"}]));
        let markdown = [
            "  indented",
            "> quote",
            "~~~",
            "## heading",
            ">",
            "- [X] done",
            "+ bullet",
            "2) ordered",
            "not a heading",
            "[x](javascript:alert(1))",
            "[unclosed",
            "****",
            "~~",
            "<u>unclosed",
            "`unclosed",
            "escaped \\*literal\\*",
        ]
        .join("\n");
        doc.apply_markdown_edit(&markdown).unwrap();
        let delta = doc.to_delta_json().unwrap();
        assert!(delta.contains("\"heading\":2"));
        assert!(delta.contains("\"block\":\"cl\""));
        assert!(delta.contains("\"checked\":true"));
        assert!(delta.contains("\"block\":\"ul\""));
        assert!(delta.contains("\"block\":\"ol\""));
        assert!(delta.contains("javascript:alert"));
        assert!(delta.contains("*literal*"));
        assert!(!delta.contains("\"a\":\"javascript:"));
        let mut fenced = document(json!([{"insert":"old\n"}]));
        fenced
            .apply_markdown_edit("before\n```\nunterminated")
            .unwrap();
        assert_eq!(fenced.to_markdown(), "before\n```\nunterminated");
        let mut terminated = document(json!([{"insert":"old\n"}]));
        terminated
            .apply_markdown_edit("before\n```\nbody\n```")
            .unwrap();
        assert!(terminated.to_delta_json().unwrap().contains("body"));
        assert_eq!(merge_markdown_projection_lines(""), vec![""]);
        assert_eq!(
            merge_markdown_projection_lines("```\nbody"),
            vec!["```", "body"]
        );
        assert_eq!(
            merge_markdown_projection_lines("```\nbody\n```"),
            vec!["```\nbody\n```"]
        );
        assert!(fence_open("~~~").is_some());
        let base_lines = project_lines(&[
            DeltaOp::text("first\n", Map::new()),
            DeltaOp::text("second\n", Map::new()),
            DeltaOp::text("third\n", Map::new()),
        ])
        .0;
        let embedded = merge_markdown_lines(
            &base_lines,
            "changed\n<!--kramli-embed:0-->\nthird",
            &[],
            false,
        );
        assert!(embedded.is_ok());
        let removed = merge_markdown_lines(&base_lines, "first", &[], false);
        assert!(removed
            .unwrap()
            .last()
            .unwrap()
            .as_text()
            .unwrap()
            .ends_with('\n'));
        assert!(merge_markdown_lines(&[], "before\n<!--kramli-embed:bad-->", &[], true).is_ok());
        assert!(placeholder_index("<!--kramli-embed:-->").is_none());
    }

    #[kramli_test_macros::test]
    fn inline_markdown_parser_round_trips_nested_styles_links_escapes_and_backtick_runs() {
        let source = [
            r#"***both*** ___also___ ~~strike~~"#,
            r#"[**bold label**](https://example.com/a%20b%29c)"#,
            r#"<u>**underlined bold**</u>"#,
            r#"`` `code` ``"#,
            r#"literal ** [x](not-a-link"#,
            r#"_italic_"#,
        ]
        .join("\n");
        let mut doc = document(json!([{"insert":"old\n"}]));
        doc.apply_markdown_edit(&source).unwrap();
        let delta = doc.to_delta_json().unwrap();
        assert!(delta.contains("\"b\":true"));
        assert!(delta.contains("\"i\":true"));
        assert!(delta.contains("\"s\":true"));
        assert!(delta.contains("\"u\":true"));
        assert!(delta.contains("\"c\":true"));
        assert!(delta.contains("https://example.com/a b)c"));
        assert_eq!(
            inline_markdown("`x`", &Map::from_iter([("c".to_string(), json!(true))])),
            "`` `x` ``"
        );
        assert_eq!(code_span("no-backticks"), "`no-backticks`");
        assert_eq!(
            markdown_escape("\\`*_[]<>~|"),
            "\\\\\\`\\*\\_\\[\\]\\<\\>\\~\\|"
        );
        let mut runs = document(json!([
            {"insert":"same","attributes":{"b":true}},
            {"insert":" run","attributes":{"b":true}},
            {"insert":"\n"}
        ]));
        runs.apply_markdown_edit(&runs.to_markdown().replace("same run", "changed"))
            .unwrap();
        assert!(runs.to_delta_json().unwrap().contains("changed"));
        let parsed = parse_inline("x", &Map::from_iter([("i".to_string(), json!(true))])).unwrap();
        assert!(parsed[0].attributes["i"].as_bool().unwrap());
        assert_eq!(three_way_merge("base", "base", "remote").markdown, "remote");
        assert_eq!(three_way_merge("base", "local", "base").markdown, "local");
        assert_eq!(three_way_merge("base", "same", "same").markdown, "same");
    }

    #[kramli_test_macros::test]
    fn large_diff_and_overlap_helpers_preserve_insertions_and_conflict_fragments() {
        let old = vec!["old".to_string(); MAX_DIFF_LINES + 1];
        let new = vec!["new".to_string(); MAX_DIFF_LINES + 1];
        let changes = line_diff(&old, &new);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].tag, DiffTag::Replace);
        let base = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let local_change = DiffOp {
            tag: DiffTag::Replace,
            old_start: 0,
            old_end: 1,
            new_start: 0,
            new_end: 1,
        };
        let remote_change = DiffOp {
            old_start: 0,
            old_end: 2,
            ..local_change.clone()
        };
        assert!(diff_ops_overlap(&local_change, &remote_change));
        let conflict = merge_conflict_ranges(
            &[local_change.clone(), local_change.clone()],
            &[remote_change.clone(), remote_change],
            &base,
            &base,
        );
        assert_eq!(conflict.len(), 1);
        assert_eq!((conflict[0].start_line, conflict[0].end_line), (0, 2));
        let insert = DiffOp {
            tag: DiffTag::Insert,
            old_start: 1,
            old_end: 1,
            new_start: 1,
            new_end: 2,
        };
        assert!(diff_ops_overlap(&insert, &insert));
        assert!(!diff_ops_overlap(
            &insert,
            &DiffOp {
                old_start: 2,
                old_end: 2,
                ..insert.clone()
            }
        ));
        assert_eq!(apply_fragment(&base, &base, &[], 0, 2), "a\nb");
        let outcome = three_way_merge("a\nb\nc", "a\nlocal\nc", "a\nb\nremote");
        assert!(outcome.conflicts.is_empty());
        assert_eq!(outcome.markdown, "a\nlocal\nremote");
        let duplicate = three_way_merge("a\nb", "a\nnew\nb", "a\nnew\nb");
        assert_eq!(duplicate.markdown, "a\nnew\nb");
        let insert_conflict = three_way_merge("a\nb", "a\nlocal\nb", "a\nremote\nb");
        assert_eq!(insert_conflict.conflicts.len(), 1);
        assert_eq!(insert_conflict.conflicts[0].local, "local");
        assert_eq!(insert_conflict.conflicts[0].server, "remote");
        assert_eq!(
            merge_changed_lines(&base, &base, &base, &[], &[], &[]),
            "a\nb\nc"
        );
        let remote_insert = DiffOp {
            tag: DiffTag::Insert,
            old_start: 1,
            old_end: 1,
            new_start: 1,
            new_end: 2,
        };
        let remote = vec![
            "a".to_string(),
            "inserted".to_string(),
            "b".to_string(),
            "c".to_string(),
        ];
        assert_eq!(
            merge_changed_lines(&base, &base, &remote, &[], &[remote_insert], &[]),
            "a\ninserted\nb\nc"
        );
        assert_eq!(apply_fragment(&base, &base, &[], 0, 0), "");
        assert_eq!(
            apply_fragment(
                &base,
                &["a".into(), "inserted".into(), "b".into()],
                &[DiffOp {
                    tag: DiffTag::Insert,
                    old_start: 1,
                    old_end: 1,
                    new_start: 1,
                    new_end: 2,
                }],
                0,
                2,
            ),
            "a\ninserted\nb"
        );
        assert!(ensure_task_list(&json!({"list_type":"note"})).is_err());
        assert!(ensure_task_list(&json!({"list_type":"tasks"})).is_ok());
        assert_eq!(
            collect_note_link_sources(&json!({"note_delta":"["})),
            Vec::<String>::new()
        );
        assert!(validate_plain_note(&json!({"list_type":"note","note_delta":"[]"})).is_err());
    }

    #[kramli_test_macros::test]
    fn plain_payload_validation_requires_delta_version_and_rejects_mismatched_content() {
        for invalid in [
            json!({"list_type":"note","note_content":"x","note_version":1}),
            json!({"list_type":"note","note_content":"x","note_delta":"[{\"insert\":\"x\\n\"}]"}),
            json!({"list_type":"note","note_content":"different","note_delta":"[{\"insert\":\"x\\n\"}]","note_version":1}),
        ] {
            assert!(validate_plain_note(&invalid).is_err());
        }
    }

    #[kramli_test_macros::test]
    fn block_variants_and_unsafe_collapsed_cursor_inputs_leave_canonical_delta_valid() {
        for (style, key, value) in [
            (QuillBlockStyle::Heading(0), "heading", json!(1)),
            (QuillBlockStyle::Heading(9), "heading", json!(6)),
            (QuillBlockStyle::Bullet, "block", json!("ul")),
            (QuillBlockStyle::Ordered, "block", json!("ol")),
            (QuillBlockStyle::Quote, "block", json!("quote")),
            (QuillBlockStyle::Code, "block", json!("code")),
        ] {
            let mut doc = document(json!([]));
            doc.apply_quill_edit(
                0,
                0,
                "body",
                None,
                None,
                None,
                None,
                None,
                None,
                Some(style),
            )
            .unwrap();
            let ops: Vec<Value> = serde_json::from_str(&doc.to_delta_json().unwrap()).unwrap();
            assert_eq!(ops.last().unwrap()["attributes"][key], value);
            doc.apply_quill_edit(
                0,
                4,
                "",
                None,
                None,
                None,
                None,
                None,
                None,
                Some(QuillBlockStyle::Plain),
            )
            .unwrap();
            assert_eq!(doc.quill_lines()[0].block, QuillBlockStyle::Plain);
        }
        let source = vec![DeltaOp::text("x\n", Map::new())];
        assert!(apply_quill_ops(
            &source, 1, 0, "", None, None, None, None, None, None, None, None,
        )
        .is_err());
        for (end, url) in [
            (usize::MAX, None),
            (0, Some("javascript:alert(1)".to_string())),
        ] {
            assert!(apply_quill_ops(
                &source, 0, end, "", None, None, None, None, None, url, None, None,
            )
            .is_err());
        }
    }

    #[kramli_test_macros::test]
    fn rebase_covers_format_conflicts_unterminated_text_and_opaque_line_integrity() {
        let mut local = document(json!([{"insert":"one\n"}]));
        local
            .apply_quill_edit(0, 3, "one", Some(true), None, None, None, None, None, None)
            .unwrap();
        let outcome = local
            .rebase_remote(&payload(json!([
                {"insert":"one","attributes":{"b":false,"i":true}},
                {"insert":"\n"}
            ])))
            .unwrap();
        assert_eq!(outcome.conflicts.len(), 1);

        let base = vec![DeltaOp::text("one\n", Map::new())];
        let local = vec![DeltaOp::text("one", Map::new())];
        let remote = vec![DeltaOp::text("two\n", Map::new())];
        let merged = vec![DeltaOp::text("merged", Map::new())];
        let (ops, conflict) = merge_quill_newline_only(&base, &local, &remote, &merged).unwrap();
        assert!(!conflict);
        assert_eq!(quill_plain_text(&ops), "merged");
        assert!(!ops.last().unwrap().as_text().unwrap().ends_with('\n'));

        let line = QuillVisibleLine {
            text: "plain".into(),
            ops: vec![DeltaOp::text("plain", Map::new())],
            opaque: false,
            opaque_index: None,
        };
        assert_eq!(literal_line_ops(&line, "plain").unwrap(), line.ops);
        let changed = literal_line_ops(&line, "longer replacement").unwrap();
        assert_eq!(changed.len(), 1);
        assert!(merge_quill_visible_lines(
            &[
                DeltaOp::new(json!({"image":"protected"}), Map::new()),
                DeltaOp::text("\n", Map::new()),
            ],
            "changed",
        )
        .is_err());
        assert!(merge_markdown_lines(
            &project_lines(&[
                DeltaOp::new(json!({"image":"protected"}), Map::new()),
                DeltaOp::text("\n", Map::new()),
            ])
            .0,
            "first\n<!--kramli-embed:0-->\nsecond",
            &[OpaqueEmbed {
                ops: vec![
                    DeltaOp::new(json!({"image":"protected"}), Map::new()),
                    DeltaOp::text("\n", Map::new()),
                ],
            }],
            true,
        )
        .is_ok());
    }

    #[kramli_test_macros::test]
    fn diff_and_inline_parser_cover_empty_emphasis_link_boundaries_and_remote_insertions() {
        assert!(parse_inline("**", &Map::new()).unwrap()[0].insert == json!("**"));
        assert!(parse_inline("*", &Map::new()).unwrap()[0].insert == json!("*"));
        assert_eq!(
            parse_link(&"[x] not-a-link".chars().collect::<Vec<_>>(), 0),
            None
        );
        let source = r#"_"#;
        assert_eq!(
            parse_inline(source, &Map::new()).unwrap()[0].insert,
            json!("_")
        );
        let base = vec!["a".to_string(), "b".to_string()];
        let remote = vec!["a".to_string(), "new".to_string(), "b".to_string()];
        let remote_changes = vec![DiffOp {
            tag: DiffTag::Insert,
            old_start: 1,
            old_end: 1,
            new_start: 1,
            new_end: 2,
        }];
        assert_eq!(
            merge_changed_lines(&base, &base, &remote, &[], &remote_changes, &[]),
            "a\nnew\nb"
        );
        let conflicting = merge_conflict_ranges(
            &[DiffOp {
                tag: DiffTag::Replace,
                old_start: 0,
                old_end: 1,
                new_start: 0,
                new_end: 1,
            }],
            &[DiffOp {
                tag: DiffTag::Replace,
                old_start: 0,
                old_end: 2,
                new_start: 0,
                new_end: 1,
            }],
            &base,
            &base,
        );
        assert_eq!(conflicting.len(), 1);
        assert_eq!(
            collect_note_link_sources(&json!({"note_delta":null})),
            Vec::<String>::new()
        );
        assert!(validate_plain_note(&json!({"list_type":"note","note_delta":"[]"})).is_err());
    }

    #[kramli_test_macros::test]
    fn collapsed_cursor_after_newline_inherits_the_right_hand_run_before_typing() {
        let mut doc = document(json!([
            {"insert":"\n"},
            {"insert":"left","attributes":{"b":true,"i":true,"u":true,"s":true,"c":true,"link":"https://example.com"}},
            {"insert":"\n"}
        ]));
        doc.apply_quill_edit(1, 1, "", Some(true), None, None, None, None, None, None)
            .unwrap();
        let attributes = doc.collapsed_insertion_attributes().unwrap();
        for key in ["b", "i", "u", "s", "c"] {
            assert_eq!(attributes[key], json!(true), "{key}");
        }
        assert_eq!(attributes["a"], "https://example.com");
        assert!(!attributes.contains_key("link"));

        doc.apply_quill_edit(1, 1, "X", None, None, None, None, None, None, None)
            .unwrap();
        let run = &doc.quill_lines()[1].runs[0];
        assert_eq!(run.text, "Xleft");
        assert!(run.bold && run.italic && run.underline && run.strike && run.code);
        assert_eq!(run.link.as_deref(), Some("https://example.com"));
    }

    #[kramli_test_macros::test]
    fn collapsed_typing_inside_a_styled_run_inherits_its_attributes() {
        let mut doc = document(json!([
            {"insert":"bold","attributes":{"b":true,"a":"https://example.com"}},
            {"insert":"\n"}
        ]));
        doc.apply_quill_edit(2, 2, "X", None, None, None, None, None, None, None)
            .unwrap();
        let ops = parse_delta(&doc.to_delta_json().unwrap()).unwrap();
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].insert, "boXld");
        assert_eq!(ops[0].attributes["b"], json!(true));
        assert_eq!(ops[0].attributes["a"], "https://example.com");
        assert_eq!(ops[1].insert, "\n");
        assert!(ops[1].attributes.is_empty());
    }

    #[kramli_test_macros::test]
    fn delta_parsing_retains_embeds_and_unknown_attributes_but_rejects_bad_shapes() {
        let delta = r#"[{"insert":{"_type":"future","payload":[1,true,null]},"attributes":{"future":{"nested":true}}},{"insert":"tail"}]"#;
        let doc = NoteDocument::from_delta(delta, 3).unwrap();
        let expected: Value = serde_json::from_str(delta).unwrap();
        let actual: Value = serde_json::from_str(&doc.to_delta_json().unwrap()).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(doc.base_version, 3);

        for invalid in [
            "not-json",
            "{}",
            "[null]",
            "[{}]",
            r#"[{"insert":"text","attributes":[]}]"#,
        ] {
            assert!(NoteDocument::from_delta(invalid, 1).is_err(), "{invalid}");
        }
    }

    #[kramli_test_macros::test]
    fn matching_attribute_merge_handles_short_targets_and_rejects_inconsistent_inputs() {
        let base_attributes = Map::from_iter([("b".to_string(), json!(true))]);
        let local_attributes = Map::from_iter([
            ("b".to_string(), json!(true)),
            ("i".to_string(), json!(true)),
        ]);
        let remote_attributes = Map::from_iter([
            ("b".to_string(), json!(true)),
            ("u".to_string(), json!(true)),
        ]);
        let base = vec![
            QuillChar::text('a', base_attributes.clone()),
            QuillChar::text('b', Map::new()),
        ];
        let local = vec![
            QuillChar::text('a', local_attributes),
            QuillChar::text('b', Map::new()),
        ];
        let remote = vec![
            QuillChar::text('a', remote_attributes),
            QuillChar::text('b', Map::new()),
        ];
        let mut merged = vec![QuillChar::text('a', Map::new())];
        merge_matching_inline_attributes(&base, &local, &remote, &mut merged).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].attributes["b"], json!(true));
        assert_eq!(merged[0].attributes["i"], json!(true));
        assert_eq!(merged[0].attributes["u"], json!(true));

        let mut mismatched_target = vec![QuillChar::text('a', Map::new())];
        let mismatched_remote = vec![QuillChar::text('x', base_attributes.clone())];
        assert!(merge_matching_inline_attributes(
            &base[..1],
            &local[..1],
            &mismatched_remote,
            &mut mismatched_target,
        )
        .is_err());
        assert!(mismatched_target[0].attributes.is_empty());

        let conflicting_base = vec![QuillChar::text(
            'a',
            Map::from_iter([("future".to_string(), json!(1))]),
        )];
        let conflicting_local = vec![QuillChar::text(
            'a',
            Map::from_iter([("future".to_string(), json!(2))]),
        )];
        let conflicting_remote = vec![QuillChar::text(
            'a',
            Map::from_iter([("future".to_string(), json!(3))]),
        )];
        assert!(merge_matching_inline_attributes(
            &conflicting_base,
            &conflicting_local,
            &conflicting_remote,
            &mut mismatched_target,
        )
        .is_err());
    }

    #[kramli_test_macros::test]
    fn remote_embed_replacement_combines_with_a_local_text_only_change() {
        let embed_ops = |name: &str| {
            vec![
                DeltaOp::text("a", Map::new()),
                DeltaOp::new(json!({"image":name,"future":{"keep":true}}), Map::new()),
                DeltaOp::text("c\n", Map::new()),
            ]
        };
        let base = embed_ops("base");
        let mut local = base.clone();
        local[0]
            .attributes
            .insert("b".to_string(), Value::Bool(true));
        let remote = embed_ops("remote");
        let merged_text = vec![DeltaOp::text("ac\n", Map::new())];
        let (ops, conflict) =
            merge_quill_attributes(&base, Some(&local), &remote, &merged_text).unwrap();
        assert!(!conflict);
        assert_eq!(ops[0].attributes["b"], json!(true));
        assert_eq!(
            ops[1].insert,
            json!({"image":"remote","future":{"keep":true}})
        );
        assert_eq!(ops[2].insert, "c\n");
    }

    #[kramli_test_macros::test]
    fn newline_only_merges_retain_styles_and_report_unknown_attribute_conflicts() {
        let quote = || Map::from_iter([("block".to_string(), json!("quote"))]);
        let future = |value| Map::from_iter([("future".to_string(), json!(value))]);
        let base = vec![
            DeltaOp::text("one", Map::new()),
            DeltaOp::text("\n", quote()),
            DeltaOp::text("two", future(1)),
            DeltaOp::text("\n", quote()),
        ];
        let local = base[..3].to_vec();
        let remote = vec![
            DeltaOp::text("one", Map::new()),
            DeltaOp::text("\n", quote()),
            DeltaOp::text("two", future(2)),
            DeltaOp::text("\n", quote()),
        ];
        let fallback = vec![DeltaOp::text("fallback\n", Map::new())];
        let (ops, conflict) = merge_quill_newline_only(&base, &local, &remote, &fallback).unwrap();
        assert!(!conflict);
        assert_eq!(quill_plain_text(&ops), "one\ntwo");
        let chars = flatten_quill_chars(&ops);
        assert_eq!(chars[3].ch, '\n');
        assert_eq!(chars[3].attributes["block"], "quote");
        assert_eq!(chars[4].attributes["future"], 2);
        assert!(!ops.last().unwrap().as_text().unwrap().ends_with('\n'));

        let conflicting_local = vec![
            DeltaOp::text("one", Map::new()),
            DeltaOp::text("\n", quote()),
            DeltaOp::text("two", future(2)),
        ];
        let conflicting_remote = vec![
            DeltaOp::text("one", Map::new()),
            DeltaOp::text("\n", quote()),
            DeltaOp::text("two", future(3)),
            DeltaOp::text("\n", quote()),
        ];
        let (ops, conflict) =
            merge_quill_newline_only(&base, &conflicting_local, &conflicting_remote, &fallback)
                .unwrap();
        assert!(conflict);
        assert_eq!(ops, fallback);

        let base = vec![DeltaOp::text("one", Map::new())];
        let local = vec![DeltaOp::text(
            "one",
            Map::from_iter([("b".to_string(), json!(true))]),
        )];
        let remote = vec![DeltaOp::text("one\n", Map::new())];
        let (ops, conflict) = merge_quill_newline_only(&base, &local, &remote, &fallback).unwrap();
        assert!(!conflict);
        assert_eq!(ops[0].attributes["b"], json!(true));
        assert_eq!(quill_plain_text(&ops), "one");
        assert!(ops.last().unwrap().as_text().unwrap().ends_with('\n'));
    }

    #[kramli_test_macros::test]
    fn conflicting_format_during_text_rebase_becomes_a_conflict_not_an_error() {
        let mut doc = document(json!([{"insert":"one"}]));
        doc.apply_quill_edit(0, 3, "ONE", Some(true), None, None, None, None, None, None)
            .unwrap();
        let outcome = doc
            .rebase_remote(&payload(json!([
                {"insert":"one","attributes":{"b":false}},
                {"insert":"\n"}
            ])))
            .unwrap();
        assert_eq!(outcome.conflicts.len(), 1);
        assert_eq!(outcome.conflicts[0].local, "ONE");
        let ops = parse_delta(&doc.to_delta_json().unwrap()).unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].insert, "ONE");
        assert_eq!(ops[0].attributes["b"], json!(true));
        assert_eq!(doc.base_version, 7);
    }

    #[kramli_test_macros::test]
    fn blank_visible_line_replacement_preserves_its_newline_style() {
        let newline_attributes = Map::from_iter([("block".to_string(), json!("quote"))]);
        let line = QuillVisibleLine {
            text: String::default(),
            ops: vec![DeltaOp::text("\n", newline_attributes.clone())],
            opaque: false,
            opaque_index: None,
        };
        let ops = literal_line_ops(&line, "inserted").unwrap();
        assert_eq!(
            ops,
            vec![
                DeltaOp::text("inserted", Map::new()),
                DeltaOp::text("\n", newline_attributes),
            ]
        );
    }

    #[kramli_test_macros::test]
    fn unchanged_visible_merge_does_not_add_a_newline_after_a_trailing_embed() {
        let local = vec![
            DeltaOp::text("before\n", Map::new()),
            DeltaOp::new(
                json!({"image":"kept.png","future":{"nested":true}}),
                Map::from_iter([("future".to_string(), json!(1))]),
            ),
        ];
        let ops = merge_quill_visible_lines(&local, "before\n\u{fffc}").unwrap();
        assert_eq!(ops, local);
    }

    #[kramli_test_macros::test]
    fn large_diff_fallback_counts_an_unchanged_opaque_placeholder_once() {
        let embed = OpaqueEmbed {
            ops: vec![
                DeltaOp::new(json!({"image":"kept.png","future":1}), Map::new()),
                DeltaOp::text("\n", Map::new()),
            ],
        };
        let plain = DocumentLine {
            markdown: "unchanged".to_string(),
            ops: Vec::new(),
            segments: Vec::new(),
            kind: LineKind::Plain,
        };
        let mut lines = vec![plain; MAX_DIFF_LINES + 1];
        lines[0] = DocumentLine {
            markdown: format!("{EMBED_PREFIX}0{EMBED_SUFFIX}"),
            ops: embed.ops.clone(),
            segments: Vec::new(),
            kind: LineKind::Opaque(0),
        };
        let edited = lines
            .iter()
            .map(|line| line.markdown.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let ops = merge_markdown_lines(&lines, &edited, std::slice::from_ref(&embed), true)
            .expect("an unchanged embed must survive the large-diff fallback");
        assert_eq!(ops.iter().filter(|op| !op.insert.is_string()).count(), 1);
        assert_eq!(ops[0].insert, json!({"image":"kept.png","future":1}));
    }

    #[kramli_test_macros::test]
    fn empty_emphasis_delimiters_remain_literal_text() {
        for source in ["****", "____", "~~~~", "left****right"] {
            let ops = parse_inline(source, &Map::new()).unwrap();
            let text = ops.iter().filter_map(DeltaOp::as_text).collect::<String>();
            assert_eq!(text, source);
            assert!(
                ops.iter().all(|op| op.attributes.is_empty()),
                "{source}: {ops:?}"
            );
        }
    }

    #[kramli_test_macros::test]
    fn duplicate_insertions_are_consumed_once_without_skipping_later_remote_edits() {
        let base = vec!["a".into(), "b".into(), "c".into(), "d".into()];
        let local = vec![
            "a".into(),
            "shared".into(),
            "b".into(),
            "c".into(),
            "d".into(),
        ];
        let remote = vec![
            "a".into(),
            "shared".into(),
            "b".into(),
            "c".into(),
            "D".into(),
        ];
        let local_changes = changed_diff_ops(line_diff(&base, &local));
        let remote_changes = changed_diff_ops(line_diff(&base, &remote));
        assert_eq!(local_changes.len(), 1);
        assert_eq!(remote_changes.len(), 2);
        assert_eq!(
            merge_changed_lines(&base, &local, &remote, &local_changes, &remote_changes, &[],),
            "a\nshared\nb\nc\nD"
        );
    }
}
