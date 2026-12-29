//! Read-only rich-note embed layout, links and cached image loading.

use ratatui::prelude::*;
use ratatui::widgets::{Block, Paragraph, Wrap};
use ratatui_image::{Resize, StatefulImage};

use crate::internal_links::{
    InternalLinkKind, LinkPreview, LinkPreviewAction, LinkPreviewActionKind,
};
use crate::note::{NoteDocument, NoteEmbedPreview};

#[cfg(test)]
use super::markdown_preview::note_lines_with_embeds;
use super::markdown_preview::NoteLineEmbed;
use super::*;

pub(crate) const NOTE_IMAGE_ROWS: u16 = 8;

pub(crate) fn document_embeds(payload: &Value) -> Vec<NoteEmbedPreview> {
    NoteDocument::from_payload(payload)
        .ok()
        .or_else(|| {
            NoteDocument::from_delta(
                payload.get("note_delta")?.as_str()?,
                payload.get("note_version")?.as_i64()?,
            )
            .ok()
        })
        .map_or_else(Vec::new, |document| document.embed_previews())
}

pub(crate) fn media_previews(list_id: i64, payload: &Value) -> Vec<LinkPreview> {
    document_embeds(payload)
        .into_iter()
        .filter_map(|embed| {
            let (source, title, list_type) = match embed {
                NoteEmbedPreview::Image { source, alt } => (source, alt, "image"),
                NoteEmbedPreview::Video { source, title } => (source, title, "video"),
                _ => return None,
            };
            Some(LinkPreview {
                kind: InternalLinkKind::Page,
                canonical_url: source.clone(),
                display_url: source.clone(),
                resolved: true,
                list_id: Some(list_id as u64),
                item_id: None,
                list_name: title,
                list_icon: None,
                list_color: None,
                list_type: Some(list_type.to_string()),
                item_text: None,
                folder_name: None,
                folder_icon: None,
                folder_color: None,
                role: None,
                invited_by: None,
                action: Some(LinkPreviewAction {
                    kind: LinkPreviewActionKind::Open,
                    target_url: source,
                    requires_confirmation: false,
                }),
            })
        })
        .collect()
}

impl App {
    pub(crate) fn note_media_previews(&self, list_id: i64) -> Vec<LinkPreview> {
        self.note_detail_cache
            .get(&list_id)
            .map_or_else(Vec::new, |payload| media_previews(list_id, payload))
    }

    pub(crate) fn reconcile_note_embed_images(&mut self, list_id: i64) {
        let sources = self
            .note_detail_cache
            .get(&list_id)
            .map_or_else(HashSet::new, |payload| {
                document_embeds(payload)
                    .into_iter()
                    .filter_map(|embed| match embed {
                        NoteEmbedPreview::Image { source, .. } => Some(source),
                        _ => None,
                    })
                    .collect::<HashSet<_>>()
            });
        self.note_embed_images
            .retain(|(cached_list, source), _| *cached_list != list_id || sources.contains(source));
        for (key, generation) in self.note_embed_image_generations.iter_mut() {
            if key.0 == list_id && !sources.contains(&key.1) {
                *generation = generation.wrapping_add(1);
            }
        }
    }

    pub(crate) fn refresh_note_embed_images(&mut self) {
        if !self.inline_images_enabled {
            return;
        }
        let Some(list_id) = self.selected_list_id().filter(|_| self.is_note_view()) else {
            return;
        };
        let Some(payload) = self.note_detail_cache.get(&list_id).cloned() else {
            return;
        };
        for source in document_embeds(&payload)
            .into_iter()
            .filter_map(|embed| match embed {
                NoteEmbedPreview::Image { source, .. } => Some(source),
                _ => None,
            })
        {
            let key = (list_id, source.clone());
            if self.note_embed_images.contains_key(&key)
                || !self.loading_note_embed_images.insert(key.clone())
            {
                continue;
            }
            let api = self.api.clone();
            let cached = self.image_cache.get(&source).cloned();
            let generation = self
                .note_embed_image_generations
                .get(&key)
                .copied()
                .unwrap_or(0);
            let tx = self.tx.clone();
            self.spawn_load(async move {
                let result = match cached {
                    Some(bytes) => load_oriented_image(&bytes).map_err(|error| error.to_string()),
                    None => match api.get_bytes(&source).await {
                        Ok(bytes) => match load_oriented_image(&bytes) {
                            Ok(image) => {
                                let _ = tx.send(LoadMessage::NoteEmbedBytes {
                                    source: source.clone(),
                                    bytes,
                                });
                                Ok(image)
                            }
                            Err(error) => Err(error.to_string()),
                        },
                        Err(error) => Err(error),
                    },
                };
                LoadMessage::NoteEmbedImage {
                    list_id,
                    source,
                    generation,
                    result,
                }
            });
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NoteVisualBlock {
    Text {
        line: Line<'static>,
        height: usize,
    },
    Image {
        caption: Line<'static>,
        caption_height: usize,
        source: String,
        image_height: usize,
    },
    Mermaid {
        source: String,
        image_height: usize,
    },
}

impl NoteVisualBlock {
    fn height(&self) -> usize {
        match self {
            Self::Text { height, .. } => *height,
            Self::Image {
                caption_height,
                image_height,
                ..
            } => caption_height + image_height,
            Self::Mermaid { image_height, .. } => image_height + 1,
        }
    }

    fn source(&self) -> Option<&str> {
        match self {
            Self::Image { source, .. } => Some(source),
            Self::Text { .. } | Self::Mermaid { .. } => None,
        }
    }
}

pub(crate) struct NoteEmbedLayout {
    pub(crate) blocks: Vec<NoteVisualBlock>,
}

impl NoteEmbedLayout {
    pub(crate) fn total_height(&self) -> usize {
        self.blocks.iter().map(NoteVisualBlock::height).sum()
    }

    #[cfg(test)]
    pub(crate) fn source_at_visual_row(&self, row: usize) -> Option<&str> {
        let mut start = 0_usize;
        for block in &self.blocks {
            let end = start + block.height();
            if row >= start && row < end {
                return block.source();
            }
            start = end;
        }
        None
    }

    fn source_index_at_visual_row(&self, row: usize) -> Option<usize> {
        if row >= self.total_height() {
            return None;
        }
        let mut start = 0_usize;
        for (index, block) in self.blocks.iter().enumerate() {
            let end = start + block.height();
            if row >= start && row < end {
                return block.source().is_some().then_some(index);
            }
            start = end;
        }
        None
    }
}

fn quill_line_to_rendered_index(
    row: usize,
    lines: &[crate::note::QuillLine],
    embeds: &[NoteLineEmbed],
) -> usize {
    let opaque = lines.iter().take(row).filter(|line| line.opaque).count();
    let expanded = embeds
        .iter()
        .take(opaque)
        .map(|embed| embed.count.saturating_sub(1))
        .sum::<usize>();
    row + expanded
}

fn mermaid_rendered_index(
    range: &crate::mermaid::MermaidRange,
    lines: &[crate::note::QuillLine],
    embeds: &[NoteLineEmbed],
) -> usize {
    let opaque = lines
        .iter()
        .take(range.end_row)
        .filter(|line| line.opaque)
        .count();
    let expanded = embeds
        .iter()
        .take(opaque)
        .map(|embed| embed.count.saturating_sub(1))
        .sum::<usize>();
    range.start_row + (range.end_row - range.start_row) + expanded
}

#[cfg(test)]
pub(crate) fn note_embed_layout(
    payload: &Value,
    width: u16,
    include_images: bool,
) -> NoteEmbedLayout {
    let (lines, embed_lines) = note_lines_with_embeds(payload);
    let embeds = document_embeds(payload);
    let quill_lines = crate::note::NoteDocument::from_payload(payload)
        .map(|document| document.quill_lines())
        .unwrap_or_default();
    note_layout_for_lines(
        lines,
        embed_lines,
        embeds,
        quill_lines,
        width,
        include_images,
    )
}

pub(crate) fn note_layout_for_lines(
    lines: Vec<Line<'static>>,
    embed_lines: Vec<NoteLineEmbed>,
    embeds: Vec<NoteEmbedPreview>,
    quill_lines: Vec<crate::note::QuillLine>,
    width: u16,
    include_images: bool,
) -> NoteEmbedLayout {
    let mermaid_ranges = crate::mermaid::mermaid_ranges(&quill_lines);
    let mut blocks = lines
        .into_iter()
        .map(|line| {
            let height = note_visual_line_height(&line, width);
            NoteVisualBlock::Text { line, height }
        })
        .collect::<Vec<_>>();
    for range in mermaid_ranges.iter().rev() {
        let source = range.source.clone();
        let index = mermaid_rendered_index(range, &quill_lines, &embed_lines).min(blocks.len());
        blocks.insert(
            index,
            NoteVisualBlock::Mermaid {
                source,
                image_height: if include_images { 12 } else { 0 },
            },
        );
    }
    if include_images {
        for (embed, position) in embeds.into_iter().zip(embed_lines.iter()) {
            let NoteEmbedPreview::Image { source, .. } = embed else {
                continue;
            };
            let image_line =
                quill_line_to_rendered_index(position.line, &quill_lines, &embed_lines);
            let mermaids_before = mermaid_ranges
                .iter()
                .filter(|range| range.end_row <= position.line)
                .count();
            let block_index = (image_line + mermaids_before).min(blocks.len().saturating_sub(1));
            let Some(NoteVisualBlock::Text { line, height }) = blocks.get(block_index).cloned()
            else {
                continue;
            };
            blocks[block_index] = NoteVisualBlock::Image {
                caption: line,
                caption_height: height,
                source,
                image_height: NOTE_IMAGE_ROWS as usize,
            };
        }
    }
    NoteEmbedLayout { blocks }
}

pub(crate) fn draw_note_mode_with_embeds(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let Some(list_id) = app.selected_list_id() else {
        return;
    };
    let inner = area.inner(Margin {
        vertical: 1,
        horizontal: 1,
    });
    let title = app.selected_list_display_name();
    frame.render_widget(Block::default().borders(Borders::ALL).title(title), area);
    let Some(payload) = app.note_detail_cache.get(&list_id).cloned() else {
        frame.render_widget(Paragraph::new(tr("tui-note-loading")), inner);
        return;
    };
    let (lines, embed_lines) = super::note_mode_lines_with_embeds(app);
    let quill_lines = crate::note::NoteDocument::from_payload(&payload)
        .map(|document| document.quill_lines())
        .unwrap_or_default();
    let layout = note_layout_for_lines(
        lines,
        embed_lines,
        document_embeds(&payload),
        quill_lines,
        inner.width,
        app.inline_images_enabled,
    );
    app.detail_scroll = app
        .detail_scroll
        .min(layout.total_height().saturating_sub(inner.height as usize) as u16);
    let scroll = app.detail_scroll as usize;
    let mut row = 0_usize;
    for block in &layout.blocks {
        let height = block.height();
        let end = row + height;
        if end <= scroll || row >= scroll + inner.height as usize {
            row = end;
            continue;
        }
        let top = row.max(scroll);
        let skip = top.saturating_sub(row);
        let visible_height = end.min(scroll + inner.height as usize).saturating_sub(top);
        let rect = Rect::new(
            inner.x,
            inner.y + top.saturating_sub(scroll) as u16,
            inner.width,
            visible_height as u16,
        );
        match block {
            NoteVisualBlock::Text { line, .. } => {
                frame.render_widget(
                    Paragraph::new(line.clone())
                        .wrap(Wrap { trim: false })
                        .scroll((skip as u16, 0)),
                    rect,
                );
            }
            NoteVisualBlock::Image {
                caption,
                caption_height,
                source,
                image_height,
            } => {
                if skip < *caption_height {
                    let visible_caption = (*caption_height - skip).min(visible_height);
                    frame.render_widget(
                        Paragraph::new(caption.clone())
                            .wrap(Wrap { trim: false })
                            .scroll((skip as u16, 0)),
                        Rect::new(rect.x, rect.y, rect.width, visible_caption as u16),
                    );
                }
                if end > scroll + *caption_height && skip < height {
                    let image_top = row + *caption_height;
                    let image_y = inner.y + image_top.saturating_sub(scroll).max(skip) as u16;
                    let image_area = Rect::new(
                        inner.x,
                        image_y,
                        inner.width,
                        (*image_height as u16).min(inner.bottom().saturating_sub(image_y)),
                    );
                    if let Some(protocol) =
                        app.note_embed_images.get_mut(&(list_id, source.clone()))
                    {
                        frame.render_stateful_widget(
                            StatefulImage::default().resize(Resize::Fit(None)),
                            image_area,
                            protocol,
                        );
                    } else {
                        frame.render_widget(
                            Paragraph::new(tr("tui-note-image-loading"))
                                .style(Style::default().fg(MUTED_TEXT())),
                            image_area,
                        );
                    }
                }
            }
            NoteVisualBlock::Mermaid {
                source,
                image_height,
            } => {
                let image_y = rect.y + u16::from(skip < 1);
                let label_area = Rect::new(rect.x, rect.y, rect.width, u16::from(skip < 1));
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled("◇ ", Style::default().fg(ACCENT())),
                        Span::styled(
                            tr("note-editor-mermaid-preview"),
                            Style::default().fg(MUTED_TEXT()),
                        ),
                    ])),
                    label_area,
                );
                let image_area = Rect::new(
                    rect.x,
                    image_y,
                    rect.width,
                    (*image_height as u16).min(inner.bottom().saturating_sub(image_y)),
                );
                if let Some(protocol) = app.mermaid_renderer.image(source, &app.picker, image_area)
                {
                    frame.render_stateful_widget(
                        StatefulImage::default().resize(Resize::Fit(None)),
                        image_area,
                        protocol,
                    );
                }
            }
        }
        row = end;
    }
}

pub(crate) fn note_media_source_at_visual_row(
    layout: &NoteEmbedLayout,
    media: &[LinkPreview],
    visual_row: usize,
) -> Option<String> {
    let index = layout.source_index_at_visual_row(visual_row)?;
    let source = layout.blocks[index].source()?;
    media
        .iter()
        .find(|preview| preview.display_url == source)
        .map(|preview| preview.display_url.clone())
}

pub(crate) fn note_preview_index_at_visual_row(
    lines: &[Line<'static>],
    layout: &NoteEmbedLayout,
    visual_row: usize,
) -> Option<usize> {
    let preview_start = lines.len().checked_sub(note_preview_line_count(lines)?)?;
    let mut row = 0_usize;
    for (line_index, block) in layout.blocks.iter().enumerate() {
        let height = block.height();
        if line_index >= preview_start && visual_row >= row && visual_row < row + height {
            let offset = line_index - preview_start;
            return (offset % 3 != 0).then_some(offset / 3);
        }
        row += height;
        if row > visual_row {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload(delta: Value) -> Value {
        json!({"list_type": "note", "note_version": 1, "note_delta": delta.to_string()})
    }

    #[kramli_test_macros::test]
    fn layout_tracks_table_expansion_duplicate_sources_and_scrolling() {
        let payload = payload(json!([
            {"insert": "Before\n"},
            {"insert": {"_type": "table", "markdown": "| A | B |\n|---|---|\n| 1 | 2 |"}},
            {"insert": "\n"},
            {"insert": {"_type": "image", "source": "https://example.com/same.png", "alt": "First"}},
            {"insert": "\n"},
            {"insert": {"_type": "image", "source": "https://example.com/same.png", "alt": "Second"}},
            {"insert": "\nAfter\n"}
        ]));
        let layout = note_embed_layout(&payload, 40, true);
        let images = layout
            .blocks
            .iter()
            .filter(|block| matches!(block, NoteVisualBlock::Image { .. }))
            .collect::<Vec<_>>();
        assert_eq!(images.len(), 2);
        assert_ne!(images[0].caption_text(), images[1].caption_text());
        let mut row = 0;
        for block in &layout.blocks {
            if matches!(block, NoteVisualBlock::Image { .. }) {
                assert!(layout.source_at_visual_row(row).is_some());
            }
            row += block.height();
        }
        assert_eq!(layout.source_index_at_visual_row(row), None);
    }

    impl NoteVisualBlock {
        fn caption_text(&self) -> String {
            match self {
                Self::Image { caption, .. } => caption.to_string(),
                Self::Text { line, .. } => line.to_string(),
                Self::Mermaid { source, .. } => source.clone(),
            }
        }
    }

    #[kramli_test_macros::test]
    fn text_only_layout_does_not_reserve_image_rows() {
        let payload = payload(json!([
            {"insert": {"_type": "image", "source": "https://example.com/a.png", "alt": "Diagram"}},
            {"insert": "\nAfter\n"}
        ]));
        let layout = note_embed_layout(&payload, 40, false);
        assert!(layout.source_at_visual_row(0).is_none());
        assert_eq!(layout.blocks.len(), 2);
        assert_eq!(layout.total_height(), layout.blocks[0].height() + 1);
        assert_eq!(
            layout.blocks[0].height(),
            note_visual_line_height(&note_lines_with_embeds(&payload).0[0], 40)
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn cached_image_decode_deduplicates_and_stale_results_are_rejected() {
        let mut app = crate::tui::tests::test_app();
        let mut note = crate::tui::tests::test_list();
        note.list_type = Some("note".into());
        app.lists = vec![note];
        let source = "https://example.com/embed.png";
        app.note_detail_cache.insert(
            1,
            payload(json!([
                {"insert": {"_type": "image", "source": source}}, {"insert": "\n"}
            ])),
        );
        app.image_cache.insert(source.into(), vec![1, 2, 3]);
        app.inline_images_enabled = true;
        app.refresh_note_embed_images();
        let key = (1, source.to_string());
        assert!(app.loading_note_embed_images.contains(&key));
        app.refresh_note_embed_images();
        assert_eq!(app.loading_note_embed_images.len(), 1);
        app.note_embed_image_generations.insert(key.clone(), 1);
        app.tx
            .send(LoadMessage::NoteEmbedImage {
                list_id: 1,
                source: source.into(),
                generation: 0,
                result: Ok(DynamicImage::new_rgba8(1, 1)),
            })
            .unwrap();
        app.drain_load_messages();
        assert!(!app.note_embed_images.contains_key(&key));
        assert!(app.loading_note_embed_images.contains(&key));
        app.tx
            .send(LoadMessage::NoteEmbedImage {
                list_id: 1,
                source: source.into(),
                generation: 1,
                result: Ok(DynamicImage::new_rgba8(1, 1)),
            })
            .unwrap();
        app.drain_load_messages();
        assert!(app.note_embed_images.contains_key(&key));
        assert!(!app.loading_note_embed_images.contains(&key));
        app.tx
            .send(LoadMessage::NoteEmbedBytes {
                source: source.into(),
                bytes: vec![1, 2, 3],
            })
            .unwrap();
        app.drain_load_messages();
        assert_eq!(app.image_cache.get(source), Some(&vec![1, 2, 3]));
    }

    #[kramli_test_macros::test]
    fn mermaid_blocks_are_inline_after_their_source_and_reserve_preview_rows() {
        let payload = payload(json!([
            {"insert": "Before\n"},
            {"insert": "flowchart LR\nA-->B\n", "attributes": {"block": "code"}},
            {"insert": "After\n"}
        ]));
        let layout = note_embed_layout(&payload, 60, true);
        assert_eq!(layout.blocks.len(), 5);
        assert!(matches!(layout.blocks[3], NoteVisualBlock::Mermaid { .. }));
        let NoteVisualBlock::Mermaid {
            source,
            image_height,
        } = &layout.blocks[3]
        else {
            unreachable!()
        };
        assert_eq!(source, "flowchart LR\nA-->B\n");
        assert_eq!(*image_height, 12);
        assert_eq!(layout.total_height(), 17);
    }

    #[kramli_test_macros::test]
    fn mermaid_blocks_follow_expanded_tables_and_do_not_move_image_blocks() {
        let payload = payload(json!([
            {"insert": {"_type": "table", "markdown": "| A | B |\n|---|---|\n| 1 | 2 |"}},
            {"insert": "\n"},
            {"insert": "flowchart LR\nA-->B\n", "attributes": {"block": "code"}},
            {"insert": {"_type": "image", "source": "https://example.com/a.png", "alt": "Diagram"}},
            {"insert": "\n"}
        ]));
        let layout = note_embed_layout(&payload, 60, true);
        let mermaid = layout
            .blocks
            .iter()
            .position(|block| matches!(block, NoteVisualBlock::Mermaid { .. }))
            .unwrap();
        let image = layout
            .blocks
            .iter()
            .position(|block| matches!(block, NoteVisualBlock::Image { .. }))
            .unwrap();
        assert!(mermaid < image);
        assert!(matches!(
            layout.blocks[image - 1],
            NoteVisualBlock::Mermaid { .. }
        ));
        let NoteVisualBlock::Image { caption, .. } = &layout.blocks[image] else {
            unreachable!()
        };
        assert!(caption.to_string().contains("Diagram"));
    }

    #[kramli_test_macros::test]
    fn view_mode_renders_mermaid_preview_as_halfblocks_without_external_tools() {
        let mut app = crate::tui::tests::test_app();
        let mut note = crate::tui::tests::test_list();
        note.list_type = Some("note".into());
        app.lists = vec![note];
        app.note_detail_cache.insert(
            1,
            payload(json!([
                {"insert": "Diagram\n"},
                {"insert": "flowchart LR\nA-->B\n", "attributes": {"block": "code"}},
                {"insert": "After\n"}
            ])),
        );
        app.inline_images_enabled = true;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 28)).unwrap();
        terminal
            .draw(|frame| draw_note_mode_with_embeds(frame, &mut app, frame.area()))
            .unwrap();
        app.mermaid_renderer.wait_for_completion();
        app.mermaid_renderer.refresh();
        terminal
            .draw(|frame| draw_note_mode_with_embeds(frame, &mut app, frame.area()))
            .unwrap();
        let text = crate::tui::tests::terminal_text(&terminal);
        assert!(text.contains(&tr("note-editor-mermaid-preview")), "{text}");
        assert!(text.contains('▀'), "{text}");
        assert!(text.contains("After"), "{text}");
    }

    #[kramli_test_macros::test]
    fn media_links_include_only_safe_image_and_video_sources() {
        let payload = payload(json!([
            {"insert": {"_type": "image", "source": "https://example.com/a.png"}},
            {"insert": "\n"},
            {"insert": {"_type": "video", "source": "/uploads/demo.mp4", "title": "Demo"}},
            {"insert": "\n"},
            {"insert": {"_type": "image", "source": "javascript:alert(1)"}},
            {"insert": "\n"}
        ]));
        let media = media_previews(3, &payload);
        assert_eq!(media.len(), 2);
        assert_eq!(media[0].display_url, "https://example.com/a.png");
        assert_eq!(media[1].display_url, "/uploads/demo.mp4");
        assert!(media.iter().all(|preview| preview.resolved));
    }
}
