# Third-party notices

## Native rich-text editor

The terminal editor uses Ratatui, Unicode text layout, and Kramli's canonical
Parchment Delta storage. It does not embed a browser editor or a Vim-compatible
component.
## Bootstrap Icons and arboard

The terminal toolbar uses locally bundled Bootstrap SVG artwork and official
font codepoints from [`bootstrap-icons`](https://github.com/twbs/icons), under
the MIT License. [`arboard`](https://github.com/1Password/arboard) provides
system clipboard access and is distributed under the Apache-2.0 and MIT licenses.

## pulldown-cmark and syntect

Markdown parsing uses `pulldown-cmark`; code highlighting uses `syntect`.
Both are distributed under the MIT License. Their Rust packages retain the
original license information in the Cargo dependency sources.

## Merman

[`Merman`](https://github.com/Latias94/merman) parses, lays out, and renders
Mermaid diagrams in the Kramli process. It is distributed under the MIT or
Apache-2.0 licenses. No Node.js, Chromium, `mmdc`, or cloud rendering service
is used.

## ratatui-image and resvg

[`ratatui-image`](https://github.com/benjajaja/ratatui-image) prepares rendered
images for terminal protocols. [`resvg`](https://github.com/linebender/resvg)
rasterizes Mermaid SVG output locally using system fonts. These Rust packages
retain their original license information in the Cargo dependency sources.
