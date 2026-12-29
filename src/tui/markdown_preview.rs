//! Read-only rich-note and Markdown rendering for the note preview.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::i18n::tr;
use crate::note::{
    note_content, NoteDocument, NoteEmbedPreview, QuillBlockStyle, QuillLine, QuillRun,
};
use crate::tui::theme::{accent as ACCENT, muted_text as MUTED, normal_text as TEXT};
const LINK: Color = Color::Rgb(112, 214, 255);
const CODE: Color = Color::Rgb(152, 220, 166);
const CODE_BG: Color = Color::Rgb(28, 45, 48);
const EMBED: Color = Color::Magenta;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NoteLineEmbed {
    pub(crate) line: usize,
    pub(crate) count: usize,
}

/// Render a note payload, preferring its lossless rich-text representation.
pub(crate) fn note_lines_with_embeds(payload: &Value) -> (Vec<Line<'static>>, Vec<NoteLineEmbed>) {
    let document = NoteDocument::from_payload(payload)
        .ok()
        .or_else(|| rich_document_without_list_type(payload));
    if let Some(document) = document {
        return rich_lines(document.quill_lines(), &document.embed_previews());
    }
    (
        note_content(payload).map_or_else(Vec::new, markdown_lines),
        Vec::new(),
    )
}

#[cfg(test)]
pub(crate) fn note_lines(payload: &Value) -> Vec<Line<'static>> {
    note_lines_with_embeds(payload).0
}

fn rich_document_without_list_type(payload: &Value) -> Option<NoteDocument> {
    let delta = payload.get("note_delta")?.as_str()?;
    let version = payload.get("note_version")?.as_i64()?;
    NoteDocument::from_delta(delta, version).ok()
}

/// Render Markdown without exposing its source markers as preview UI.
pub(crate) fn markdown_lines(markdown: &str) -> Vec<Line<'static>> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);

    let mut renderer = MarkdownRenderer::default();
    for event in Parser::new_ext(markdown, options) {
        renderer.event(event);
    }
    renderer.finish()
}

fn rich_lines(
    document: Vec<QuillLine>,
    embeds: &[NoteEmbedPreview],
) -> (Vec<Line<'static>>, Vec<NoteLineEmbed>) {
    let mut lines = Vec::with_capacity(document.len());
    let mut embed_lines = Vec::new();
    let mut ordered_number = 0_u64;
    let mut embed_index = 0_usize;
    for line in document {
        let (prefix, is_ordered) = match line.block {
            QuillBlockStyle::Plain => (String::default(), false),
            QuillBlockStyle::Heading(_) => (String::default(), false),
            QuillBlockStyle::Bullet => ("• ".to_string(), false),
            QuillBlockStyle::Ordered => {
                ordered_number += 1;
                (format!("{ordered_number}. "), true)
            }
            QuillBlockStyle::Quote => ("│ ".to_string(), false),
            QuillBlockStyle::Code => ("▏ ".to_string(), false),
        };
        if !is_ordered {
            ordered_number = 0;
        }

        let mut spans = Vec::new();
        if !prefix.is_empty() {
            spans.push(Span::styled(prefix, Style::default().fg(MUTED())));
        }
        if line.opaque {
            let embed_start = lines.len();
            match embeds.get(embed_index).unwrap_or(&NoteEmbedPreview::Other) {
                NoteEmbedPreview::HorizontalRule => {
                    if !spans.is_empty() {
                        lines.push(Line::from(spans));
                    }
                    lines.push(Line::from("────────────────────────"));
                    embed_lines.push(NoteLineEmbed {
                        line: embed_start,
                        count: lines.len() - embed_start,
                    });
                    embed_index += 1;
                    continue;
                }
                NoteEmbedPreview::MarkdownTable(markdown) => {
                    if !spans.is_empty() {
                        lines.push(Line::from(spans));
                    }
                    lines.extend(markdown_lines(markdown));
                    embed_lines.push(NoteLineEmbed {
                        line: embed_start,
                        count: lines.len() - embed_start,
                    });
                    embed_index += 1;
                    continue;
                }
                NoteEmbedPreview::Image { source, alt } => {
                    spans.push(Span::styled(
                        format!(
                            "{}: {} ({source})",
                            tr("label-image"),
                            alt.as_deref().unwrap_or(source)
                        ),
                        Style::default().fg(LINK).add_modifier(Modifier::UNDERLINED),
                    ));
                }
                NoteEmbedPreview::Video { source, title } => {
                    spans.push(Span::styled(
                        format!(
                            "{}: {} ({source})",
                            tr("label-video"),
                            title.as_deref().unwrap_or(source)
                        ),
                        Style::default().fg(LINK).add_modifier(Modifier::UNDERLINED),
                    ));
                }
                NoteEmbedPreview::Other => spans.push(Span::styled(
                    format!("[{}]", tr("note-editor-embed")),
                    Style::default().fg(EMBED),
                )),
            }
            embed_lines.push(NoteLineEmbed {
                line: embed_start,
                count: lines.len() - embed_start + 1,
            });
            embed_index += 1;
        } else {
            for run in &line.runs {
                let style = rich_run_style(run, line.block);
                spans.push(Span::styled(run.text.clone(), style));
                if let Some(destination) = run.link.as_deref().filter(|url| !url.is_empty()) {
                    if run.text.trim() != destination {
                        spans.push(Span::styled(
                            format!(" ({destination})"),
                            Style::default().fg(LINK).add_modifier(Modifier::UNDERLINED),
                        ));
                    }
                }
            }
        }
        lines.push(Line::from(spans));
    }
    (lines, embed_lines)
}

fn rich_run_style(run: &QuillRun, block: QuillBlockStyle) -> Style {
    let mut style = block_style(block);
    if run.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if run.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if run.underline {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if run.strike {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    if run.code {
        style = style.fg(CODE).bg(CODE_BG);
    }
    if run.link.is_some() {
        style = style.fg(LINK).add_modifier(Modifier::UNDERLINED);
    }
    style
}

fn block_style(block: QuillBlockStyle) -> Style {
    match block {
        QuillBlockStyle::Heading(level) => Style::default()
            .fg(heading_color(level))
            .add_modifier(Modifier::BOLD),
        QuillBlockStyle::Code => Style::default().fg(CODE),
        _ => Style::default().fg(TEXT()),
    }
}

fn heading_color(level: u8) -> Color {
    match level {
        1 => ACCENT(),
        2 => Color::Cyan,
        _ => Color::Magenta,
    }
}

#[derive(Clone, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum LineKind {
    Normal,
    Heading(u8),
    Code,
}

struct PendingLine {
    spans: Vec<Span<'static>>,
    kind: LineKind,
}

struct ListContext {
    next_number: Option<u64>,
    marker: String,
    started: bool,
}

struct LinkContext {
    destination: String,
    label: String,
}

struct ImageContext {
    destination: String,
    alt: String,
}

#[derive(Default)]
struct MarkdownRenderer {
    lines: Vec<Line<'static>>,
    current: Option<PendingLine>,
    inline: Vec<InlineStyle>,
    links: Vec<LinkContext>,
    images: Vec<ImageContext>,
    lists: Vec<ListContext>,
    quote_depth: usize,
    heading: Option<u8>,
    code_block: bool,
}

impl MarkdownRenderer {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.push_text(&text),
            Event::Code(code) => {
                self.record_link_text(&code);
                self.record_image_text(&code);
                let mut inline = self.inline_style();
                inline.code = true;
                self.push_styled_text(&code, inline);
            }
            Event::InlineMath(math) => {
                let mut inline = self.inline_style();
                inline.code = true;
                self.push_styled_text(&format!("${math}$"), inline);
            }
            Event::DisplayMath(math) => {
                self.finish_line();
                let mut inline = self.inline_style();
                inline.code = true;
                self.push_styled_text(&format!("$${math}$$"), inline);
                self.finish_line();
            }
            Event::Html(html) | Event::InlineHtml(html) => self.push_text(&html),
            Event::FootnoteReference(label) => self.push_text(&format!("[^{label}]")),
            Event::SoftBreak => self.push_text(" "),
            Event::HardBreak => {
                self.begin_line();
                self.finish_line();
            }
            Event::Rule => {
                self.finish_line();
                self.begin_line();
                self.current
                    .as_mut()
                    .expect("line was just started")
                    .spans
                    .push(Span::styled("───", Style::default().fg(MUTED())));
                self.finish_line();
                self.separate_after_block();
            }
            Event::TaskListMarker(checked) => {
                let marker = if checked { "☑" } else { "☐" }.to_string();
                if let Some(list) = self.lists.last_mut() {
                    list.marker = marker.clone();
                }
                if let Some(span) = self
                    .current
                    .as_mut()
                    .and_then(|line| line.spans.last_mut())
                    .filter(|span| span.content.trim_end() == "•")
                {
                    span.content = format!("{marker} ").into();
                }
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.begin_line(),
            Tag::Heading { level, .. } => {
                self.finish_line();
                self.heading = Some(level as u8);
                self.begin_line();
            }
            Tag::BlockQuote(_) => {
                self.finish_line();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(_) => {
                self.finish_line();
                self.code_block = true;
                self.begin_line();
            }
            Tag::HtmlBlock => {
                self.finish_line();
                self.begin_line();
            }
            Tag::List(start) => {
                self.finish_line();
                self.lists.push(ListContext {
                    next_number: start,
                    marker: String::default(),
                    started: false,
                });
            }
            Tag::Item => {
                self.finish_line();
                if let Some(list) = self.lists.last_mut() {
                    list.marker = if let Some(number) = list.next_number.as_mut() {
                        let marker = format!("{number}.");
                        *number = number.saturating_add(1);
                        marker
                    } else {
                        "•".to_string()
                    };
                    list.started = false;
                }
                self.begin_line();
            }
            Tag::FootnoteDefinition(label) => {
                self.finish_line();
                self.push_text(&format!("[^{label}]: "));
            }
            Tag::Table(_) | Tag::TableHead | Tag::TableRow => self.finish_line(),
            Tag::TableCell => {
                self.begin_line();
                if self
                    .current
                    .as_ref()
                    .is_some_and(|line| line.spans.iter().any(|span| !span.content.is_empty()))
                {
                    self.current
                        .as_mut()
                        .expect("line was just started")
                        .spans
                        .push(Span::styled(" │ ", Style::default().fg(MUTED())));
                }
            }
            Tag::Emphasis | Tag::Strong | Tag::Strikethrough => {
                let mut inline = self.inline_style();
                match tag {
                    Tag::Emphasis => inline.italic = true,
                    Tag::Strong => inline.bold = true,
                    Tag::Strikethrough => inline.strike = true,
                    _ => unreachable!(),
                }
                self.inline.push(inline);
            }
            Tag::Superscript | Tag::Subscript => self.inline.push(self.inline_style()),
            Tag::Link { dest_url, .. } => {
                let destination = dest_url.to_string();
                let mut inline = self.inline_style();
                inline.link = Some(destination.clone());
                self.inline.push(inline);
                self.links.push(LinkContext {
                    destination,
                    label: String::default(),
                });
            }
            Tag::Image { dest_url, .. } => {
                self.begin_line();
                self.images.push(ImageContext {
                    destination: dest_url.to_string(),
                    alt: String::default(),
                });
            }
            Tag::MetadataBlock(_) => self.begin_line(),
            Tag::DefinitionList | Tag::DefinitionListTitle | Tag::DefinitionListDefinition => {
                self.begin_line();
            }
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::HtmlBlock => {
                self.finish_line();
                self.heading = None;
                self.separate_after_block();
            }
            TagEnd::BlockQuote(_) => {
                self.finish_line();
                self.quote_depth = self.quote_depth.saturating_sub(1);
                self.separate_after_block();
            }
            TagEnd::CodeBlock => {
                self.code_block = false;
                self.finish_line();
                self.separate_after_block();
            }
            TagEnd::List(_) => {
                self.finish_line();
                self.lists.pop();
                self.separate_after_block();
            }
            TagEnd::Item => self.finish_line(),
            TagEnd::FootnoteDefinition => {
                self.finish_line();
                self.separate_after_block();
            }
            TagEnd::Table | TagEnd::TableHead | TagEnd::TableRow => {
                self.finish_line();
                if matches!(tag, TagEnd::Table) {
                    self.separate_after_block();
                }
            }
            TagEnd::TableCell => {}
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.inline.pop();
            }
            TagEnd::Superscript | TagEnd::Subscript => {
                self.inline.pop();
            }
            TagEnd::Link => {
                self.inline.pop();
                if let Some(link) = self.links.pop() {
                    self.finish_link(link);
                }
            }
            TagEnd::Image => {
                if let Some(image) = self.images.pop() {
                    self.finish_image(image);
                }
            }
            TagEnd::MetadataBlock(_)
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition => {
                self.finish_line();
                self.separate_after_block();
            }
        }
    }

    fn finish_link(&mut self, link: LinkContext) {
        let label = link.label.trim();
        let destination = link.destination.trim();
        let destination_is_label = label == destination
            || link
                .destination
                .strip_prefix("mailto:")
                .is_some_and(|address| address == label);
        if !destination.is_empty() && !destination_is_label {
            let mut inline = self.inline_style();
            inline.link = Some(link.destination.clone());
            self.push_styled_text(&format!(" ({})", link.destination), inline);
        } else if label.is_empty() && !link.destination.is_empty() {
            let mut inline = self.inline_style();
            inline.link = Some(link.destination.clone());
            self.push_styled_text(&link.destination, inline);
        }
    }

    fn finish_image(&mut self, image: ImageContext) {
        if !image.alt.trim().is_empty() {
            self.push_styled_text(image.alt.trim(), self.inline_style());
        } else if image.destination.is_empty() {
            self.push_text(&format!("[{}]", tr("note-editor-embed")));
        }
        if !image.destination.is_empty() && image.alt.trim() != image.destination {
            let mut inline = self.inline_style();
            inline.link = Some(image.destination.clone());
            self.push_styled_text(&format!(" ({})", image.destination), inline);
        }
    }

    fn inline_style(&self) -> InlineStyle {
        self.inline.last().cloned().unwrap_or_default()
    }

    fn push_text(&mut self, text: &str) {
        self.record_link_text(text);
        self.record_image_text(text);
        let inline = self.inline_style();
        self.push_styled_text(text, inline);
    }

    fn record_link_text(&mut self, text: &str) {
        if let Some(link) = self.links.last_mut() {
            link.label.push_str(text);
        }
    }

    fn record_image_text(&mut self, text: &str) {
        if let Some(image) = self.images.last_mut() {
            image.alt.push_str(text);
        }
    }

    fn push_styled_text(&mut self, text: &str, inline: InlineStyle) {
        if !self.images.is_empty() {
            return;
        }
        let text = text.replace('\r', "");
        let parts = text.split('\n').collect::<Vec<_>>();
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                self.finish_line();
            }
            if !part.is_empty() || index + 1 < parts.len() {
                self.begin_line();
            }
            if part.is_empty() {
                continue;
            }
            let style = self.text_style(inline.clone());
            self.current
                .as_mut()
                .expect("line was just started")
                .spans
                .push(Span::styled((*part).to_string(), style));
        }
    }

    fn text_style(&self, inline: InlineStyle) -> Style {
        let kind = self
            .current
            .as_ref()
            .map_or(LineKind::Normal, |line| line.kind);
        let mut style = match kind {
            LineKind::Normal => Style::default().fg(TEXT()),
            LineKind::Heading(level) => Style::default()
                .fg(heading_color(level))
                .add_modifier(Modifier::BOLD),
            LineKind::Code => Style::default().fg(CODE),
        };
        if inline.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if inline.italic {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if inline.strike {
            style = style.add_modifier(Modifier::CROSSED_OUT);
        }
        if inline.code && kind != LineKind::Code {
            style = style.fg(CODE).bg(CODE_BG);
        }
        if inline.link.is_some() {
            style = style.fg(LINK).add_modifier(Modifier::UNDERLINED);
        }
        style
    }

    fn begin_line(&mut self) {
        if self.current.is_some() {
            return;
        }
        let kind = if self.code_block {
            LineKind::Code
        } else if let Some(level) = self.heading {
            LineKind::Heading(level)
        } else {
            LineKind::Normal
        };
        let mut spans = Vec::new();
        let mut prefix = "│ ".repeat(self.quote_depth);
        if kind == LineKind::Code {
            prefix.push_str("▏ ");
        }
        if !prefix.is_empty() {
            spans.push(Span::styled(prefix, Style::default().fg(MUTED())));
        }

        if let Some(list) = self.lists.last() {
            let indentation = "  ".repeat(self.lists.len().saturating_sub(1));
            let marker = if list.started {
                format!("{} ", " ".repeat(list.marker.chars().count()))
            } else {
                format!("{} ", list.marker)
            };
            spans.push(Span::styled(
                format!("{indentation}{marker}"),
                Style::default().fg(MUTED()),
            ));
        }
        if let Some(list) = self.lists.last_mut() {
            list.started = true;
        }
        self.current = Some(PendingLine { spans, kind });
    }

    fn finish_line(&mut self) {
        if let Some(line) = self.current.take() {
            self.lines.push(Line::from(line.spans));
        }
    }

    fn separate_after_block(&mut self) {
        if self.lists.is_empty() && self.lines.last().is_some_and(|line| !line.spans.is_empty()) {
            self.lines.push(Line::default());
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        self.finish_line();
        while self.lines.last().is_some_and(|line| {
            line.spans.is_empty() || line.spans.iter().all(|span| span.content.is_empty())
        }) {
            self.lines.pop();
        }
        self.lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rendered_text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    fn find_span<'a>(lines: &'a [Line<'_>], text: &str) -> &'a Span<'a> {
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content == text)
            .unwrap_or_else(|| panic!("missing span {text:?}"))
    }

    #[kramli_test_macros::test]
    fn markdown_heading_is_colored_without_source_marker() {
        let lines = markdown_lines("# Exchanges\n\n## Other");
        assert_eq!(rendered_text(&lines), ["Exchanges", "", "Other"]);
        let heading = find_span(&lines, "Exchanges");
        assert_eq!(heading.style.fg, Some(ACCENT()));
        assert!(heading.style.add_modifier.contains(Modifier::BOLD));
    }

    #[kramli_test_macros::test]
    fn markdown_inline_styles_and_links_keep_text_and_destination() {
        let lines = markdown_lines(
            "**bold** *italic* ~~gone~~ `code` [site](https://example.com) and <https://kram.li>",
        );
        assert!(find_span(&lines, "bold")
            .style
            .add_modifier
            .contains(Modifier::BOLD));
        assert!(find_span(&lines, "italic")
            .style
            .add_modifier
            .contains(Modifier::ITALIC));
        assert!(find_span(&lines, "gone")
            .style
            .add_modifier
            .contains(Modifier::CROSSED_OUT));
        assert_eq!(find_span(&lines, "code").style.fg, Some(CODE));
        let link = find_span(&lines, "site");
        assert_eq!(link.style.fg, Some(LINK));
        assert!(link.style.add_modifier.contains(Modifier::UNDERLINED));
        let text = rendered_text(&lines);
        assert!(text[0].contains("site (https://example.com)"));
        assert!(!text[0].contains("<https://kram.li>"));
        assert!(text[0].contains("https://kram.li"));
    }

    #[kramli_test_macros::test]
    fn markdown_lists_tasks_quotes_and_code_are_rendered() {
        let lines = markdown_lines(
            "- first\n- second\n\n3. third\n4. fourth\n\n- [ ] open\n- [x] done\n\n> quoted\n\n```rust\nlet answer = 42;\n```",
        );
        let text = rendered_text(&lines);
        assert!(text.contains(&"• first".to_string()));
        assert!(text.contains(&"• second".to_string()));
        assert!(text.contains(&"3. third".to_string()));
        assert!(text.contains(&"4. fourth".to_string()));
        assert!(text.contains(&"☐ open".to_string()));
        assert!(text.contains(&"☑ done".to_string()));
        assert!(text.contains(&"│ quoted".to_string()));
        assert!(text.contains(&"▏ let answer = 42;".to_string()));
        assert!(!text.iter().any(|line| line.contains("```")));
        assert_eq!(find_span(&lines, "let answer = 42;").style.fg, Some(CODE));
        assert_eq!(text.last().map(String::as_str), Some("▏ let answer = 42;"));
    }

    #[kramli_test_macros::test]
    fn multiline_code_keeps_content_and_intentional_blank_lines() {
        let lines = markdown_lines("```\nfirst\n\nsecond\n```");
        assert_eq!(rendered_text(&lines), ["▏ first", "▏ ", "▏ second"]);
    }

    #[kramli_test_macros::test]
    fn horizontal_rules_and_markdown_tables_render_instead_of_embed_placeholders() {
        let delta = json!([
            {"insert": "Heading"},
            {"insert": "\n", "attributes": {"heading": 1}},
            {"insert": {"_type": "horizontal-rule", "_inline": false}},
            {"insert": "\n"},
            {"insert": {"_type": "table", "_inline": false, "markdown": "| Fall | Konfliktart |\n|---|---|\n| A | Zielkonflikt |"}},
            {"insert": "\n"}
        ]);
        let payload = json!({
            "list_type": "note",
            "note_version": 1,
            "note_delta": delta.to_string(),
            "note_content": "fallback must not be used"
        });
        let text = rendered_text(&note_lines(&payload));
        assert!(text
            .iter()
            .any(|line| line.contains("────────────────────────")));
        assert!(text.iter().any(|line| line.contains("Fall")));
        assert!(text.iter().any(|line| line.contains("Zielkonflikt")));
        assert!(!text
            .iter()
            .any(|line| line.contains(&tr("note-editor-embed"))));
        assert!(!text.iter().any(|line| line.contains("fallback")));
    }

    #[kramli_test_macros::test]
    fn rich_delta_preserves_inline_blocks_and_opaque_embeds() {
        let delta = json!([
            {"insert": "Heading"},
            {"insert": "\n", "attributes": {"heading": 1}},
            {"insert": "bold", "attributes": {"b": true}},
            {"insert": " and "},
            {"insert": "link", "attributes": {"a": "https://example.com", "u": true}},
            {"insert": " "},
            {"insert": "mixed", "attributes": {"i": true, "s": true, "c": true}},
            {"insert": "\n"},
            {"insert": "one"},
            {"insert": "\n", "attributes": {"block": "ol"}},
            {"insert": "two"},
            {"insert": "\n", "attributes": {"block": "ol"}},
            {"insert": {"_type": "image", "source": "https://example.com/a.png"}},
            {"insert": "\n"},
            {"insert": {"_type": "future-embed", "payload": {"keep": true}}},
            {"insert": "\n"}
        ]);
        let payload = json!({
            "list_type": "note",
            "note_version": 7,
            "note_delta": delta.to_string(),
            "note_content": "fallback must not be used"
        });
        let lines = note_lines(&payload);
        let text = rendered_text(&lines);
        assert_eq!(text[0], "Heading");
        assert!(text[1].contains("bold"));
        assert!(text[1].contains("link (https://example.com)"));
        assert_eq!(text[2], "1. one");
        assert_eq!(text[3], "2. two");
        assert!(text[4].contains("https://example.com/a.png"));
        assert_eq!(text[5], format!("[{}]", tr("note-editor-embed")));
        assert!(!text.iter().any(|line| line.contains("fallback")));
        assert!(find_span(&lines, "bold")
            .style
            .add_modifier
            .contains(Modifier::BOLD));
        assert!(find_span(&lines, "link")
            .style
            .add_modifier
            .contains(Modifier::UNDERLINED));
        let mixed = find_span(&lines, "mixed");
        assert!(mixed.style.add_modifier.contains(Modifier::ITALIC));
        assert!(mixed.style.add_modifier.contains(Modifier::CROSSED_OUT));
        assert_eq!(mixed.style.fg, Some(CODE));
    }

    #[kramli_test_macros::test]
    fn valid_delta_without_list_type_still_uses_rich_rendering() {
        let payload = json!({
            "note_version": 2,
            "note_delta": "[{\"insert\":\"Rich\",\"attributes\":{\"b\":true}},{\"insert\":\"\\n\"}]",
            "note_content": "# Markdown fallback"
        });
        let lines = note_lines(&payload);
        assert_eq!(rendered_text(&lines), ["Rich"]);
        assert!(find_span(&lines, "Rich")
            .style
            .add_modifier
            .contains(Modifier::BOLD));
    }

    #[kramli_test_macros::test]
    fn invalid_delta_falls_back_to_markdown_content() {
        let payload = json!({
            "list_type": "note",
            "note_version": 1,
            "note_delta": "not-json",
            "note_content": "## Fallback\n\n**visible**"
        });
        let text = rendered_text(&note_lines(&payload));
        assert_eq!(text, ["Fallback", "", "visible"]);
    }

    #[kramli_test_macros::test]
    fn raw_html_breaks_and_images_remain_visible_text() {
        let lines = markdown_lines(
            "before <u>not a control</u>  \nafter\nsoft\n\n<div>raw block</div>\n\n![diagram](https://example.com/a.svg)",
        );
        let text = rendered_text(&lines).join("\n");
        assert!(text.contains("<u>not a control</u>"));
        assert!(text.contains("before <u>not a control</u>\nafter soft"));
        assert!(text.contains("<div>raw block</div>"));
        assert!(text.contains("diagram (https://example.com/a.svg)"));
    }

    #[kramli_test_macros::test]
    fn images_preserve_alt_text_and_show_the_destination_when_present() {
        assert_eq!(
            rendered_text(&markdown_lines("![diagram](https://example.com/a.svg)")),
            ["diagram (https://example.com/a.svg)"]
        );
        assert_eq!(rendered_text(&markdown_lines("![diagram]()")), ["diagram"]);
        assert_eq!(
            rendered_text(&markdown_lines("![](https://example.com/a.svg)")),
            [" (https://example.com/a.svg)"]
        );
        assert_eq!(
            rendered_text(&markdown_lines("![]()")),
            [format!("[{}]", tr("note-editor-embed"))]
        );
    }

    #[kramli_test_macros::test]
    fn nested_and_continued_list_lines_keep_their_prefixes() {
        let lines = markdown_lines("1. parent\n   continued\n   - child\n\nparagraph\nnext");
        let text = rendered_text(&lines);
        assert!(text.contains(&"1. parent continued".to_string()));
        assert!(text.iter().any(|line| line.contains("  • child")));
        assert!(text.contains(&"paragraph next".to_string()));
        assert!(!text
            .iter()
            .any(|line| line.trim().is_empty() && !line.is_empty()));
    }

    #[kramli_test_macros::test]
    fn loose_task_items_receive_checkboxes_after_paragraph_start() {
        let lines = markdown_lines("- [ ] first\n\n- [x] second");
        let text = rendered_text(&lines);
        assert!(text.contains(&"☐ first".to_string()));
        assert!(text.contains(&"☑ second".to_string()));
    }
}
