//! Bootstrap icons embedded in the executable at compile time.
//!
//! Icons are vendored from the official `bootstrap-icons` npm package. See
//! `assets/bootstrap-icons/LICENSE` for their MIT license and
//! `assets/update-bootstrap-icons.sh` to update them.

include!(concat!(env!("OUT_DIR"), "/bootstrap_icons.rs"));
include!(concat!(env!("OUT_DIR"), "/bootstrap_icon_codepoints.rs"));

/// Rasterize a bundled SVG for a terminal toolbar without filesystem or network access.
pub(crate) fn svg_image(name: &str, color: &str) -> Option<image::DynamicImage> {
    crate::icon_images::render_bootstrap_svg_icon_with_color(bootstrap_svg(name)?, color).ok()
}

#[cfg(test)]
mod tests {
    #[kramli_test_macros::test]
    fn official_codepoints_match_the_bundled_svg_assets() {
        let manifest: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/bootstrap-icons/font/bootstrap-icons.json"
            )))
            .expect("official Bootstrap font map should parse");
        assert_eq!(manifest.len(), 2078);
        for (name, codepoint) in manifest {
            let expected = char::from_u32(codepoint.as_u64().expect("integer codepoint") as u32)
                .expect("valid Unicode codepoint");
            assert_eq!(super::bootstrap_codepoint(&name), Some(expected), "{name}");
            assert!(super::bootstrap_svg(&name).is_some(), "{name} needs an SVG");
        }
        assert_eq!(super::bootstrap_codepoint("not-an-icon"), None);
    }
}
