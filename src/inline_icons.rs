//! Inline Bootstrap icon images for plain (non-TUI) terminal output.
//!
//! The TUI draws list and folder icons through the terminal image protocol.
//! This module gives commands such as `lists list` the same icons on terminals
//! that speak the iTerm2 or Kitty graphics protocol. Icons are fetched ahead of
//! printing (the print functions are synchronous) and stored as ready-to-print
//! escape sequences.

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, IsTerminal};
use std::sync::{LazyLock, Mutex};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use image::{DynamicImage, ImageFormat};
use ratatui_image::picker::ProtocolType;
use tokio::task::JoinSet;

use crate::models::{Folder, SearchListHit, ShoppingList};
use crate::tui::{self, ImageProtocolPreference};

const KRAMLI_ICON_STYLE_ENV: &str = "KRAMLI_ICON_STYLE";
const TMUX_ENV: &str = "TMUX";
const STY_ENV: &str = "STY";
const ICON_CELLS: u16 = 2;
const KITTY_CHUNK_BYTES: usize = 4096;
pub(crate) const FOLDER_ICON_ASSET: &str = "folder2";
pub(crate) const DEFAULT_LIST_ICON_ASSET: &str = "tag";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InlineProtocol {
    Iterm2,
    Kitty,
    Sixel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IconKind {
    List,
    Folder,
}

static SEQUENCES: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Bootstrap asset name the TUI would draw for a list or folder icon value.
pub(crate) fn asset_for(raw_icon: Option<&str>, kind: IconKind) -> Option<String> {
    let trimmed = raw_icon.map(str::trim).filter(|value| !value.is_empty());
    match trimmed {
        None => Some(default_asset(kind).to_string()),
        Some(raw) => tui::bootstrap_icon_asset_name(Some(raw)),
    }
}

fn default_asset(kind: IconKind) -> &'static str {
    match kind {
        IconKind::List => DEFAULT_LIST_ICON_ASSET,
        IconKind::Folder => FOLDER_ICON_ASSET,
    }
}

/// Ready-to-print escape sequence for a prepared icon, if one is available.
pub(crate) fn sequence_for(raw_icon: Option<&str>, kind: IconKind) -> Option<String> {
    let asset = asset_for(raw_icon, kind)?;
    SEQUENCES
        .lock()
        .ok()
        .and_then(|sequences| sequences.get(&asset).cloned())
}

pub(crate) fn select_protocol(
    preference: ImageProtocolPreference,
    detected: Option<ProtocolType>,
) -> Option<InlineProtocol> {
    let protocol = match preference {
        ImageProtocolPreference::Off => return None,
        ImageProtocolPreference::Forced(protocol) => protocol,
        ImageProtocolPreference::Auto => detected?,
    };
    match protocol {
        ProtocolType::Iterm2 => Some(InlineProtocol::Iterm2),
        ProtocolType::Kitty => Some(InlineProtocol::Kitty),
        ProtocolType::Sixel => Some(InlineProtocol::Sixel),
        ProtocolType::Halfblocks => None,
    }
}

fn environment_allows_inline_icons(
    stdout_is_terminal: bool,
    explicit_icon_style: Option<&str>,
    multiplexed: bool,
) -> bool {
    stdout_is_terminal
        && !multiplexed
        && explicit_icon_style
            .map(str::trim)
            .is_none_or(|value| value.is_empty() || value.eq_ignore_ascii_case("auto"))
}

fn active_protocol() -> Option<InlineProtocol> {
    let style = std::env::var(KRAMLI_ICON_STYLE_ENV).ok();
    let multiplexed = std::env::var_os(TMUX_ENV).is_some() || std::env::var_os(STY_ENV).is_some();
    if !environment_allows_inline_icons(
        std::io::stdout().is_terminal(),
        style.as_deref(),
        multiplexed,
    ) {
        return None;
    }
    select_protocol(
        tui::image_protocol_preference(),
        tui::autodetect_protocol_fallback(),
    )
}

pub(crate) fn encode_png(image: &DynamicImage) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

pub(crate) fn encode_sequence(protocol: InlineProtocol, png: &[u8]) -> String {
    let payload = STANDARD.encode(png);
    match protocol {
        InlineProtocol::Iterm2 => format!(
            "\x1b]1337;File=inline=1;size={};width={ICON_CELLS};height=1;preserveAspectRatio=1:{payload}\x07",
            png.len()
        ),
        InlineProtocol::Kitty => encode_kitty(&payload),
        InlineProtocol::Sixel => encode_sixel(png),
    }
}

fn encode_sixel(png: &[u8]) -> String {
    let image = image::load_from_memory(png).unwrap_or_else(|_| DynamicImage::new_rgba8(1, 1));
    ratatui_image::protocol::sixel::Sixel::new(image, (ICON_CELLS, 1).into(), false)
        .map(|protocol| protocol.data)
        .unwrap_or_default()
}

fn encode_kitty(payload: &str) -> String {
    let chunks: Vec<&str> = payload
        .as_bytes()
        .chunks(KITTY_CHUNK_BYTES)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
        .collect();
    let last = chunks.len().saturating_sub(1);
    let mut out = String::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let more = u8::from(index != last);
        if index == 0 {
            out.push_str(&format!(
                "\x1b_Ga=T,f=100,c={ICON_CELLS},r=1,q=2,m={more};{chunk}\x1b\\"
            ));
        } else {
            out.push_str(&format!("\x1b_Gm={more};{chunk}\x1b\\"));
        }
    }
    out
}

async fn prepare(assets: Vec<String>) {
    let Some(protocol) = active_protocol() else {
        return;
    };
    let mut seen = HashSet::new();
    let mut tasks = JoinSet::new();
    for asset in assets {
        let already_prepared = SEQUENCES
            .lock()
            .map(|sequences| sequences.contains_key(&asset))
            .unwrap_or(false);
        if already_prepared || !seen.insert(asset.clone()) {
            continue;
        }
        tasks.spawn(async move {
            let image = tui::fetch_bootstrap_icon_image(&asset).await.ok()?;
            let png = encode_png(&image).ok()?;
            Some((asset, encode_sequence(protocol, &png)))
        });
    }
    while let Some(result) = tasks.join_next().await {
        if let Ok(Some((asset, sequence))) = result {
            if let Ok(mut sequences) = SEQUENCES.lock() {
                sequences.insert(asset, sequence);
            }
        }
    }
}

fn collect_assets<'a>(icons: impl IntoIterator<Item = (Option<&'a str>, IconKind)>) -> Vec<String> {
    icons
        .into_iter()
        .filter_map(|(raw, kind)| asset_for(raw, kind))
        .collect()
}

/// Fetch the icons `print_lists` and `print_list_detail` will draw.
pub(crate) async fn prepare_for_lists(lists: &[ShoppingList]) {
    let mut assets = collect_assets(
        lists
            .iter()
            .map(|list| (list.icon.as_deref(), IconKind::List)),
    );
    assets.push(FOLDER_ICON_ASSET.to_string());
    prepare(assets).await;
}

/// Fetch the icons `print_folders` will draw.
pub(crate) async fn prepare_for_folders(folders: &[Folder]) {
    prepare(collect_assets(
        folders
            .iter()
            .map(|folder| (folder.icon.as_deref(), IconKind::Folder)),
    ))
    .await;
}

/// Fetch the icons `print_search` will draw.
pub(crate) async fn prepare_for_search_lists(lists: &[SearchListHit]) {
    prepare(collect_assets(
        lists
            .iter()
            .map(|list| (list.icon.as_deref(), IconKind::List)),
    ))
    .await;
}

#[cfg(test)]
pub(crate) fn store_sequence_for_test(asset: &str, sequence: Option<&str>) {
    let mut sequences = SEQUENCES.lock().expect("sequence store");
    match sequence {
        Some(sequence) => {
            sequences.insert(asset.to_string(), sequence.to_string());
        }
        None => {
            sequences.remove(asset);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png() -> Vec<u8> {
        encode_png(&DynamicImage::new_rgba8(4, 4)).expect("png encodes")
    }

    #[kramli_test_macros::test]
    fn asset_for_falls_back_per_kind_and_parses_bootstrap_names() {
        assert_eq!(asset_for(None, IconKind::List), Some("tag".to_string()));
        assert_eq!(
            asset_for(Some("  "), IconKind::Folder),
            Some("folder2".to_string())
        );
        assert_eq!(
            asset_for(Some("bi bi-cart-fill"), IconKind::List),
            Some("cart-fill".to_string())
        );
        assert_eq!(asset_for(Some("bi-../x"), IconKind::List), None);
    }

    #[kramli_test_macros::test]
    fn select_protocol_maps_supported_protocols_only() {
        assert_eq!(
            select_protocol(ImageProtocolPreference::Auto, Some(ProtocolType::Iterm2)),
            Some(InlineProtocol::Iterm2)
        );
        assert_eq!(
            select_protocol(ImageProtocolPreference::Auto, Some(ProtocolType::Kitty)),
            Some(InlineProtocol::Kitty)
        );
        assert_eq!(
            select_protocol(ImageProtocolPreference::Auto, Some(ProtocolType::Sixel)),
            Some(InlineProtocol::Sixel)
        );
        assert_eq!(select_protocol(ImageProtocolPreference::Auto, None), None);
        assert_eq!(
            select_protocol(ImageProtocolPreference::Off, Some(ProtocolType::Iterm2)),
            None
        );
        assert_eq!(
            select_protocol(ImageProtocolPreference::Forced(ProtocolType::Kitty), None),
            Some(InlineProtocol::Kitty)
        );
        assert_eq!(
            select_protocol(
                ImageProtocolPreference::Forced(ProtocolType::Halfblocks),
                Some(ProtocolType::Iterm2)
            ),
            None
        );
    }

    #[kramli_test_macros::test]
    fn environment_gate_requires_terminal_and_no_explicit_text_style() {
        assert!(environment_allows_inline_icons(true, None, false));
        assert!(environment_allows_inline_icons(true, Some(""), false));
        assert!(environment_allows_inline_icons(true, Some("auto"), false));
        assert!(!environment_allows_inline_icons(false, None, false));
        assert!(!environment_allows_inline_icons(true, None, true));
        assert!(!environment_allows_inline_icons(true, Some("label"), false));
        assert!(!environment_allows_inline_icons(true, Some("emoji"), false));
        assert!(!environment_allows_inline_icons(true, Some("raw"), false));
    }

    #[kramli_test_macros::test]
    fn iterm2_sequence_embeds_png_with_two_cell_width() {
        let png = sample_png();
        let sequence = encode_sequence(InlineProtocol::Iterm2, &png);
        let prefix = format!(
            "\x1b]1337;File=inline=1;size={};width=2;height=1;preserveAspectRatio=1:",
            png.len()
        );
        assert!(sequence.starts_with(&prefix));
        assert!(sequence.ends_with('\x07'));
        let payload = &sequence[prefix.len()..sequence.len() - 1];
        assert_eq!(STANDARD.decode(payload).expect("base64"), png);
    }

    #[kramli_test_macros::test]
    fn kitty_sequence_chunks_large_payloads_and_roundtrips() {
        let png = vec![7u8; 10_000];
        let sequence = encode_sequence(InlineProtocol::Kitty, &png);
        let commands: Vec<&str> = sequence
            .split("\x1b\\")
            .filter(|part| !part.is_empty())
            .collect();
        assert!(commands.len() > 1);
        assert!(commands[0].starts_with("\x1b_Ga=T,f=100,c=2,r=1,q=2,m=1;"));
        assert!(commands[1].starts_with("\x1b_Gm=1;"));
        assert!(commands.last().expect("last").starts_with("\x1b_Gm=0;"));

        let mut payload = String::new();
        for command in &commands {
            let (_, data) = command.split_once(';').expect("payload separator");
            assert!(data.len() <= KITTY_CHUNK_BYTES);
            payload.push_str(data);
        }
        assert_eq!(STANDARD.decode(payload).expect("base64"), png);
    }

    #[kramli_test_macros::test]
    fn kitty_sequence_for_small_payload_is_a_single_final_chunk() {
        let sequence = encode_sequence(InlineProtocol::Kitty, &sample_png());
        assert!(sequence.starts_with("\x1b_Ga=T,f=100,c=2,r=1,q=2,m=0;"));
        assert_eq!(sequence.matches("\x1b\\").count(), 1);
    }

    #[kramli_test_macros::test]
    fn sixel_sequence_contains_actual_sixel_artwork() {
        let sequence = encode_sequence(InlineProtocol::Sixel, &sample_png());
        assert!(
            sequence.contains("\x1bP") && sequence.contains('q'),
            "{sequence:?}"
        );
        assert!(sequence.ends_with("\x1b\\"), "{sequence:?}");
        assert!(!sequence.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn prepared_sequences_deduplicate_assets_and_survive_invalid_images() {
        crate::test_env::with_env_vars_async(&[("KRAMLI_TUI_IMAGE_PROTOCOL", "off")], || async {
            prepare_for_folders(&[]).await;
            prepare_for_search_lists(&[]).await;
        })
        .await;
        assert!(encode_png(&DynamicImage::new_rgba8(4, 4)).is_ok());
        let fallback = encode_sixel(b"invalid");
        assert!(fallback.contains("\x1bP") && fallback.ends_with("\x1b\\"));
        store_sequence_for_test("inline-repeated", Some("cached"));
        assert_eq!(
            sequence_for(Some("bi-inline-repeated"), IconKind::List).as_deref(),
            Some("cached")
        );
        store_sequence_for_test("inline-repeated", None);
    }

    #[kramli_test_macros::test]
    fn sequence_for_uses_the_stored_asset() {
        store_sequence_for_test("inline-test-icon", Some("SEQ"));
        assert_eq!(
            sequence_for(Some("bi-inline-test-icon"), IconKind::List),
            Some("SEQ".to_string())
        );
        store_sequence_for_test("inline-test-icon", None);
        assert_eq!(
            sequence_for(Some("bi-inline-test-icon"), IconKind::List),
            None
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn legacy_opt_out_does_not_change_protocol_selection() {
        crate::test_env::with_env_vars_async(&[("KRAMLI_BOOTSTRAP_ICONS", "0")], || async {
            assert_eq!(
                select_protocol(ImageProtocolPreference::Forced(ProtocolType::Iterm2), None),
                Some(InlineProtocol::Iterm2)
            );
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn bundled_icons_are_prepared_even_with_legacy_opt_out_value() {
        store_sequence_for_test("inline-skip-icon", None);
        let lists = vec![serde_json::from_value::<ShoppingList>(serde_json::json!({
            "id": 1,
            "name": "Test",
            "icon": "bi-inline-skip-icon"
        }))
        .expect("list parses")];
        crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_BOOTSTRAP_ICONS", "0"),
                ("KRAMLI_TUI_IMAGE_PROTOCOL", "off"),
            ],
            || async {
                prepare_for_lists(&lists).await;
            },
        )
        .await;
        assert_eq!(
            sequence_for(Some("bi-inline-skip-icon"), IconKind::List),
            None
        );
    }
}
