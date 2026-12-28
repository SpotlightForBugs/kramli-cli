---
plan name: quill-terminal-editor
plan description: Replace Vim with Quill
plan status: active
---

## Idea
Replace the rejected Vim note editor with a terminal-native Quill-style rich text editor matching the existing mobile/web item-note and notepad controls. Preserve canonical Quill/Parchment Delta storage, opaque embeds, unknown attributes, versions, async saves, live rebasing and conflict handling. Keep live synchronization and bundled icon implementation invisible in the product UI. Use mouse selection and standard platform keyboard shortcuts. Verify behavioral tests and real product screenshots, with no Vim/status/bundle labels.

## Implementation
- Inspect existing item-note and notepad controls, delta attributes, and current editor/save integration.
- Implement a canonical rich-text editing model with lossless format toggles and protected embeds.
- Build the Quill-style terminal editor with mouse selection, toolbar controls, standard shortcuts and local history.
- Remove Vim/edtui dependency, hidden live-state presentation and obsolete documentation/locales.
- Add focused behavioral tests for editing, formatting, clipboard, mouse, asynchronous save races and conflicts.
- Run the full Rust suite, clippy and formatting; verify actual TUI screens and invisible live/bundle information.
- Capture review screenshots of the working Quill editor, workspace and settings and clean disposable test data.

## Required Specs
<!-- SPECS_START -->
<!-- SPECS_END -->