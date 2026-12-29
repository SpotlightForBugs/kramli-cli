//! Account-aware terminal colors shared with the web and mobile preferences.

use ratatui::style::Color;
use serde::{Deserialize, Serialize};
use std::sync::{LazyLock, RwLock};

use crate::models::Profile;

static ACTIVE_PALETTE: LazyLock<RwLock<TuiPalette>> =
    LazyLock::new(|| RwLock::new(TuiPalette::dark()));

pub(crate) fn set_preferences(preferences: &ThemePreferences) {
    let colorfgbg = std::env::var(super::COLORFGBG_ENV).ok();
    let environment_theme = std::env::var(super::KRAMLI_TUI_THEME_ENV)
        .ok()
        .map(|value| value.trim().to_ascii_lowercase());
    let explicit_icon_color = std::env::var(super::KRAMLI_TUI_ICON_COLOR_ENV).ok();
    let palette = TuiPalette::from_preferences(
        preferences,
        colorfgbg.as_deref(),
        environment_theme.as_deref(),
        explicit_icon_color.as_deref(),
    );
    *ACTIVE_PALETTE.write().expect("theme write lock poisoned") = palette;
}

pub(crate) fn accent() -> Color {
    ACTIVE_PALETTE
        .read()
        .expect("theme read lock poisoned")
        .accent
}

pub(crate) fn selected_bg() -> Color {
    ACTIVE_PALETTE
        .read()
        .expect("theme read lock poisoned")
        .selected_bg
}

pub(crate) fn selected_fg() -> Color {
    ACTIVE_PALETTE
        .read()
        .expect("theme read lock poisoned")
        .selected_fg
}

pub(crate) fn panel_border() -> Color {
    ACTIVE_PALETTE
        .read()
        .expect("theme read lock poisoned")
        .panel_border
}

pub(crate) fn surface_bg() -> Color {
    ACTIVE_PALETTE
        .read()
        .expect("theme read lock poisoned")
        .surface_bg
}

pub(crate) fn field_bg() -> Color {
    ACTIVE_PALETTE
        .read()
        .expect("theme read lock poisoned")
        .field_bg
}

pub(crate) fn muted_text() -> Color {
    ACTIVE_PALETTE
        .read()
        .expect("theme read lock poisoned")
        .muted_text
}

pub(crate) fn normal_text() -> Color {
    if is_light() {
        Color::Rgb(31, 47, 39)
    } else {
        Color::Rgb(220, 228, 237)
    }
}

pub(crate) fn hex_color_for_icon() -> String {
    ACTIVE_PALETTE
        .read()
        .expect("theme read lock poisoned")
        .icon_svg_color()
}

pub(crate) fn is_light() -> bool {
    let palette = ACTIVE_PALETTE.read().expect("theme read lock poisoned");
    relative_luminance(rgb_tuple(palette.surface_bg)) > 0.5
}

pub(crate) fn save_bg() -> Color {
    ACTIVE_PALETTE
        .read()
        .expect("theme read lock poisoned")
        .save_bg
}

pub(crate) fn readable_on_save() -> Color {
    let palette = ACTIVE_PALETTE.read().expect("theme read lock poisoned");
    match palette.save_bg {
        Color::Rgb(red, green, blue) => readable_text((red, green, blue)),
        _ => Color::White,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ThemePreferences {
    pub(crate) theme_preference: Option<String>,
    pub(crate) accent_color: Option<String>,
}

impl Default for ThemePreferences {
    fn default() -> Self {
        Self {
            theme_preference: Some("auto".to_string()),
            accent_color: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TuiPalette {
    pub(crate) accent: Color,
    pub(crate) selected_bg: Color,
    pub(crate) selected_fg: Color,
    pub(crate) panel_border: Color,
    pub(crate) surface_bg: Color,
    pub(crate) field_bg: Color,
    pub(crate) muted_text: Color,
    pub(crate) save_bg: Color,
}

impl TuiPalette {
    fn dark() -> Self {
        Self {
            accent: Color::Rgb(126, 200, 255),
            selected_bg: Color::Rgb(35, 103, 197),
            selected_fg: Color::White,
            panel_border: Color::Rgb(56, 75, 94),
            surface_bg: Color::Rgb(18, 28, 39),
            field_bg: Color::Rgb(26, 39, 53),
            muted_text: Color::Rgb(146, 160, 176),
            save_bg: Color::Rgb(38, 132, 78),
        }
    }

    fn light() -> Self {
        Self {
            accent: Color::Rgb(36, 93, 69),
            selected_bg: Color::Rgb(36, 93, 69),
            selected_fg: Color::White,
            panel_border: Color::Rgb(152, 165, 158),
            surface_bg: Color::Rgb(232, 245, 238),
            field_bg: Color::Rgb(218, 233, 224),
            muted_text: Color::Rgb(83, 101, 92),
            save_bg: Color::Rgb(36, 93, 69),
        }
    }

    pub(crate) fn from_preferences(
        preferences: &ThemePreferences,
        colorfgbg: Option<&str>,
        environment_theme: Option<&str>,
        explicit_icon_color: Option<&str>,
    ) -> Self {
        let light = resolve_light(preferences, colorfgbg, environment_theme);
        let mut palette = if light { Self::light() } else { Self::dark() };
        let Some(accent) = explicit_icon_color
            .and_then(normalize_hex_color)
            .or_else(|| {
                preferences
                    .accent_color
                    .as_deref()
                    .and_then(normalize_hex_color)
            })
        else {
            return palette;
        };
        let defaults = if light { Self::light() } else { Self::dark() };
        palette.accent = if light {
            shade(accent, 0.72)
        } else {
            tint(accent, 0.24)
        };
        palette.selected_bg = rgb(accent);
        palette.selected_fg = readable_text(accent);
        palette.save_bg = if light {
            rgb(accent)
        } else {
            shade(accent, 0.78)
        };
        palette.panel_border = mix(rgb_tuple(defaults.panel_border), accent, 0.45);
        palette.surface_bg = mix(rgb_tuple(defaults.surface_bg), accent, 0.08);
        palette.field_bg = mix(rgb_tuple(defaults.field_bg), accent, 0.08);
        palette.muted_text = mix(rgb_tuple(defaults.muted_text), accent, 0.12);
        palette
    }

    pub(crate) fn icon_svg_color(self) -> String {
        hex_color(self.accent)
    }
}

fn resolve_light(
    preferences: &ThemePreferences,
    colorfgbg: Option<&str>,
    environment_theme: Option<&str>,
) -> bool {
    match preferences
        .theme_preference
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("light") => return true,
        Some("dark") => return false,
        _ => {}
    }
    if matches!(environment_theme, Some("light")) {
        return true;
    }
    if matches!(environment_theme, Some("dark")) {
        return false;
    }
    colorfgbg_background_code(colorfgbg).is_some_and(terminal_color_code_is_light)
}

pub(crate) fn normalize_hex_color(value: &str) -> Option<(u8, u8, u8)> {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some((
        u8::from_str_radix(&hex[..2], 16).ok()?,
        u8::from_str_radix(&hex[2..4], 16).ok()?,
        u8::from_str_radix(&hex[4..], 16).ok()?,
    ))
}

fn colorfgbg_background_code(value: Option<&str>) -> Option<u16> {
    value?
        .split(';')
        .next_back()
        .and_then(|part| part.trim().parse::<u16>().ok())
}

fn terminal_color_code_is_light(code: u16) -> bool {
    matches!(code, 7 | 15) || (8..=15).contains(&code)
}

fn rgb(color: (u8, u8, u8)) -> Color {
    Color::Rgb(color.0, color.1, color.2)
}

fn rgb_tuple(color: Color) -> (u8, u8, u8) {
    match color {
        Color::Rgb(red, green, blue) => (red, green, blue),
        _ => (0, 0, 0),
    }
}

fn hex_color(color: Color) -> String {
    let color = rgb_tuple(color);
    format!("#{:02x}{:02x}{:02x}", color.0, color.1, color.2)
}

fn shade(color: (u8, u8, u8), factor: f32) -> Color {
    mix((0, 0, 0), color, factor)
}

fn tint(color: (u8, u8, u8), factor: f32) -> Color {
    mix((255, 255, 255), color, 1.0 - factor)
}

fn mix(first: (u8, u8, u8), second: (u8, u8, u8), second_weight: f32) -> Color {
    let weight = second_weight.clamp(0.0, 1.0);
    let channel = |a: u8, b: u8| {
        ((a as f32 * (1.0 - weight) + b as f32 * weight).round() as u16).min(255) as u8
    };
    rgb((
        channel(first.0, second.0),
        channel(first.1, second.1),
        channel(first.2, second.2),
    ))
}

fn relative_luminance(color: (u8, u8, u8)) -> f32 {
    fn linear(value: u8) -> f32 {
        let value = value as f32 / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(color.0) + 0.7152 * linear(color.1) + 0.0722 * linear(color.2)
}

fn readable_text(background: (u8, u8, u8)) -> Color {
    let luminance = relative_luminance(background);
    let white_contrast = 1.05 / (luminance + 0.05);
    let black_contrast = (luminance + 0.05) / 0.05;
    if black_contrast >= white_contrast {
        Color::Black
    } else {
        Color::White
    }
}

pub(crate) fn preferences_from_profile(profile: &Profile) -> ThemePreferences {
    ThemePreferences {
        theme_preference: profile.theme_preference.clone(),
        accent_color: profile.accent_color.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[kramli_test_macros::test]
    fn dark_custom_accent_drives_selection_and_preserves_readable_contrast() {
        let palette = TuiPalette::from_preferences(
            &ThemePreferences {
                theme_preference: Some("dark".into()),
                accent_color: Some("3B82F6".into()),
            },
            None,
            None,
            None,
        );
        assert_eq!(palette.selected_bg, Color::Rgb(0x3b, 0x82, 0xf6));
        let luminance = relative_luminance((0x3b, 0x82, 0xf6));
        assert!((luminance + 0.05) / 0.05 >= 1.05 / (luminance + 0.05));
        assert_eq!(palette.selected_fg, Color::Black);
        assert_eq!(palette.accent, tint((0x3b, 0x82, 0xf6), 0.24));
        assert_eq!(palette.icon_svg_color(), hex_color(palette.accent));
        assert_ne!(palette.surface_bg, TuiPalette::dark().surface_bg);
        assert_eq!(palette.save_bg, shade((0x3b, 0x82, 0xf6), 0.78));
    }

    #[kramli_test_macros::test]
    fn light_accent_and_auto_terminal_fallback_are_supported() {
        let light = TuiPalette::from_preferences(
            &ThemePreferences {
                theme_preference: Some("light".into()),
                accent_color: Some("#245d45".into()),
            },
            None,
            None,
            None,
        );
        assert_eq!(light.selected_fg, Color::White);
        assert_eq!(light.accent, shade((0x24, 0x5d, 0x45), 0.72));
        let auto_light =
            TuiPalette::from_preferences(&ThemePreferences::default(), Some("0;15"), None, None);
        assert_eq!(auto_light, TuiPalette::light());
        let auto_dark = TuiPalette::from_preferences(
            &ThemePreferences::default(),
            Some("15;0"),
            Some("dark"),
            None,
        );
        assert_eq!(auto_dark, TuiPalette::dark());
    }

    #[kramli_test_macros::test]
    fn explicit_icon_override_wins_and_invalid_colors_fall_back() {
        let palette = TuiPalette::from_preferences(
            &ThemePreferences {
                theme_preference: Some("dark".into()),
                accent_color: Some("not-a-color".into()),
            },
            Some("0;15"),
            Some("light"),
            Some("#ffffff"),
        );
        assert_eq!(palette.selected_bg, Color::Rgb(255, 255, 255));
        assert_eq!(palette.selected_fg, Color::Black);
        assert_eq!(normalize_hex_color("xyz"), None);
        assert_eq!(normalize_hex_color("3b82f6"), Some((0x3b, 0x82, 0xf6)));
    }

    #[kramli_test_macros::test]
    fn terminal_hints_and_explicit_icon_colors_keep_their_precedence() {
        let light = TuiPalette::from_preferences(
            &ThemePreferences {
                theme_preference: Some("light".into()),
                accent_color: None,
            },
            None,
            None,
            None,
        );
        assert_eq!(light.icon_svg_color(), "#245d45");
        let dark = TuiPalette::from_preferences(
            &ThemePreferences {
                theme_preference: Some("dark".into()),
                accent_color: None,
            },
            None,
            None,
            None,
        );
        assert_eq!(dark.icon_svg_color(), "#7ec8ff");
        assert_eq!(
            TuiPalette::from_preferences(&ThemePreferences::default(), Some("15;0"), None, None),
            dark
        );
        assert_eq!(
            TuiPalette::from_preferences(&ThemePreferences::default(), Some("0;15"), None, None),
            light
        );
        let explicit = TuiPalette::from_preferences(
            &ThemePreferences {
                theme_preference: Some("dark".into()),
                accent_color: None,
            },
            None,
            None,
            Some("ABCDEF"),
        );
        assert_eq!(explicit.selected_bg, Color::Rgb(0xab, 0xcd, 0xef));
        assert_eq!(explicit.icon_svg_color(), "#bfd9f3");
        assert_eq!(normalize_hex_color("not-a-color"), None);
        assert_eq!(
            TuiPalette::from_preferences(&ThemePreferences::default(), None, None, Some("bad")),
            TuiPalette::dark()
        );
    }
}
