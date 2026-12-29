<p align="center">
  <img src=".github/assets/logo.svg" alt="Kramli" width="96" height="96">
</p>

<h1 align="center">kramli-cli</h1>

<p align="center">
  <strong>Command-line client for <a href="https://kramli.de">Kramli</a></strong><br>
  Shopping lists, todos, and shared lists <i>>_</i> managed from your terminal.
</p>
<p align="center">
  <a href="https://app.deepsource.com/gh/SpotlightForBugs/kramli-cli/">
    <img src="https://app.deepsource.com/gh/SpotlightForBugs/kramli-cli.svg/?label=code+coverage&show_trend=true&token=R3u8WNRSja7eRF8JiJrmNkUZ" alt="Code Coverage">
  </a>
  <a href="https://app.deepsource.com/gh/SpotlightForBugs/kramli-cli/">
    <img src="https://app.deepsource.com/gh/SpotlightForBugs/kramli-cli.svg/?label=resolved+issues&show_trend=true&token=R3u8WNRSja7eRF8JiJrmNkUZ" alt="Resolved Issues">
  </a>
  <a href="https://github.com/SpotlightForBugs/kramli-cli/releases/latest">
    <img src="https://img.shields.io/github/v/release/SpotlightForBugs/kramli-cli" alt="Latest Release">
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License">
  </a>
  <a href="https://deepwiki.com/SpotlightForBugs/kramli-cli">
    <img src="https://deepwiki.com/badge.svg" alt="Ask DeepWiki">
  </a>
</p>


<p align="center">
  <img src=".github/assets/og-image.jpg" alt="Kramli app preview" width="640">
</p>

<p align="center">
  <img src=".github/assets/cli-screenshot.png" alt="kramli CLI showing lists and items in a terminal" width="800">
</p>

## Install

**Homebrew (macOS and Linux)**

```bash
brew install SpotlightForBugs/tap/kramli
brew trust --formula spotlightforbugs/tap/kramli
```

**Install script (macOS, Linux, Windows via WSL)**

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/SpotlightForBugs/kramli-cli/releases/latest/download/kramli-installer.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://github.com/SpotlightForBugs/kramli-cli/releases/latest/download/kramli-installer.ps1 | iex
```

Or download a build for your platform from [Releases](https://github.com/SpotlightForBugs/kramli-cli/releases), extract `kramli`, and put it on your `PATH`.

## Quick start

```bash
kramli login
kramli lists list
kramli items list <LIST_ID> --open
kramli items list <LIST_ID> --open --newest --limit 11
kramli items list <LIST_ID> --open --offset 20 --limit 10
kramli items reorder <ITEM_ID> --after <SIBLING_ID>
kramli items add <LIST_ID> "Milk" --priority high
kramli items attach <ITEM_ID> photo.jpg receipt.png --sensitive
kramli lists create "Notizzettel" --type note --note-content "# Ideen\n- [ ] Termin"
kramli lists update <LIST_ID> --note-content "# Notiz\nAktualisiert"
kramli lists update <LIST_ID> --note-content ""
kramli search "dark mode"
```

### Interactive mode

Use interactive mode if you want a terminal UI:

```bash
kramli -i
```

Controls:

```text
q              quit; confirm if the current editor has unsaved changes
Tab / Shift+Tab switch mode (list / board / calendar)
1, 2, 3        switch mode directly
4 or G         open the global calendar from any workspace
g              switch between list and global calendar scope
v              cycle week, month, and day in the calendar
Enter          open a task or edit the selected focus-time session
e              edit the selected task or focus-time session
d              delete the selected focus-time session after confirmation
l              open the full-width list menu; Enter returns to the work view
Arrow keys     move selection or the text cursor in the editor
Enter          load list (left pane) or open editor (right pane)
a              quick capture: enter text once, then save
e              grouped item editor with content, schedule, organization, and health fields
Ctrl+P or :    searchable action palette
Ctrl+S         save in the background; failed saves retain the editor text
Esc            close a dialog; confirm before discarding edits
Alt+Up/Down    cycle choices or complete tags (Ctrl+Up/Down also works)
Space          toggle done for selected item
r              refresh lists/items
Mouse click    tabs, lists, cards, calendar rows, action buttons, editor controls
```

The item editor includes parent item ID, assignee IDs, color, and reminder days before. Empty reminder fields are sent as cleared values. Recurrence, archive, and view-mode settings are editable from the list settings dialog (`s`). Deletes and discarded edits require confirmation. Narrow terminals use a list menu instead of a fixed side rail; wide terminals show the list rail, work queue, and inspector. Board, calendar, notes, comments, attachments, and terminal image fallbacks use the existing views. The TUI pre-caches list data for instant startup and refreshes in the background.

Notes:

- If an item has an image, the details pane renders an inline terminal preview when the terminal protocol supports it.
- On unsupported terminals, the app falls back gracefully and keeps item details fully usable.
- The TUI uses readable text labels for actions and list icons.
- The TUI footer shows the active shortcut for each action.
- Remap a TUI action with `KRAMLI_TUI_KEY_<ACTION>`, for example `KRAMLI_TUI_KEY_ADD=n kramli -i`.
- Supported key values include single characters, `space`, `enter`, `esc`, `tab`, `f1`, and modifiers such as `ctrl+x`.
- Viewing a list sends the cross-device handoff automatically. Manual handoff is also available with `kramli handoff`.
- Image protocol detection runs automatically; no user setup is required.
- Press `P` or choose `Attach` in the footer to upload an image to the selected item. Enter a local path in the attachment editor; the item list reloads after a successful upload.
- Select a note and press `e` or `Enter` to open the Quill-style rich-text editor. Click to place the cursor or drag to select. The bottom toolbar provides bold, italic, underline, `H1`, `H2`, bullet and numbered lists, quote, code block, and links.
- `Ctrl` or `Cmd` with `B`, `I`, or `U` formats text; `C`, `X`, and `V` use the system clipboard; `Z` and `Y` undo and redo. `Ctrl+S`/`Cmd+S` saves in the background without closing. `Ctrl+Enter`/`Cmd+Enter` saves and closes only after a successful, conflict-free response. `Esc` closes with confirmation for unsaved changes. `Tab` and arrow keys reach the toolbar.
- Rich notes with formatting and embedded content are fully editable; unknown Delta attributes and embeds are preserved.
- Mermaid code blocks render inline in read-only note view and in the full-screen editor. Merman parses and lays out diagrams inside Kramli, and resvg rasterizes them locally. No Node.js, Chromium, `mmdc`, cloud renderer, or downloads are required. Unsupported diagrams keep their source visible.
- Force a specific inline image protocol with `KRAMLI_TUI_IMAGE_PROTOCOL`:
  - `imgcat` / `iterm2`
  - `kitty`
  - `sixel`
  - `halfblocks`
  - `auto` (default) or `off`
- Inline Bootstrap icon color follows `KRAMLI_TUI_THEME=light|dark` or `KRAMLI_TUI_ICON_COLOR=#1f4f8f`.
- List and toolbar icons always use locally bundled SVG artwork. The toolbar uses readable text and Unicode symbols when the terminal cannot display inline graphics. No consent prompt, download, or icon opt-out is required.

Create an API key at [kramli.de/settings#api-keys](https://kramli.de/settings#api-keys) if you prefer `kramli login --api-key`.

## Credential storage

The API key and the server URL are stored together in one OS keychain entry, so the key is only ever sent to the server it was issued for. `config.json` holds no server URL and editing it cannot redirect the key.

- `kramli login --url <URL>` binds the key to that URL. Log in again to switch servers.
- `KRAMLI_URL` that differs from the bound URL is refused instead of sending the key there.
- `KRAMLI_API_KEY` is paired with `KRAMLI_URL` (or `https://kramli.de` when unset).
- Keys stored by older versions are bound to `https://kramli.de` on first use. Log in again to use them with another server.
- Redirects to a different origin are never followed.

### Servers and CI without a keychain

- Preferred: set `KRAMLI_API_KEY` (and `KRAMLI_URL` for a self-hosted server). Nothing is written to disk.
- When `kramli login` finds no usable OS keychain (for example a headless container), it stores the key and its server URL in `credentials.json` next to `config.json` with owner-only permissions (`0600`) and prints the path. With stdin piped, `kramli login` reads the key from the first line (`printf '%s\n' "$KEY" | kramli login --url <URL>`). Reads use the keychain first and the file second; `kramli logout` removes both. The URL binding applies to the file the same way.

## Dry runs and JSON output

- `--dry-run` previews every mutating command, including commands inside `batch` files and handoff side effects, and sends no write request. Read-only lookups that a preview needs (for example resolving `--assign @name`) may still run. `mcp` and interactive mode (`-i`) reject `--dry-run`.
- `--json` makes every command write JSON to stdout, including action results (`{"ok": true, ...}`) and failures. Errors look like `{"error": {"message": "...", "status": 403, "code": "...", "retry_after_seconds": 30}}`; `status`, `code` and `retry_after_seconds` appear only when the server or network layer provided them. Argument errors use exit code 2 and the same shape. MCP tool failures set `isError` and also return the same object as `structuredContent` (`{"ok": false, "error": {"code": "not_found", "status": 404, ...}}`), so agents can branch on `code` instead of parsing the message. Codes the server sends (for example `invalid_priority`, `assignee_not_found`, `invalid_filter`) take precedence over the status-derived ones (`bad_request`, `unauthorized`, `forbidden`, `not_found`, `conflict`, `rate_limited`, `server_error`).

## Item filters and references

- `items list` accepts `--tag`, `--untagged`, `--parent <ITEM_ID>`, `--top-level`, `--assignee <ID|@handle|email|name>` and `--priority <high|medium|low|none>` next to `--open`, `--state` and `--contains`. The MCP `list_items` tool takes the same filters.
- `items list --offset <N>` skips the first N matches after filtering and sorting, so `--offset` with `--limit` pages through a list. The MCP `list_items` tool takes `offset` and `limit` the same way.
- `items reorder <ITEM_ID>` moves an item among its siblings with exactly one of `--before <ITEM_ID>`, `--after <ITEM_ID>` or `--index <N>` (0-based). It keeps the item under its current parent. The MCP tool `reorder_item` takes `id` plus one of `before_id`, `after_id` or `index`.
- `--assign` and the MCP `assigned_to` argument accept user IDs, `@handles`, emails and display names. Names are matched against the list members; unknown or ambiguous names fail instead of being skipped.
- `items update <ID> --parent <ITEM_ID>` moves an item under another item; `--no-parent` moves it back to the top level.
- `--priority` accepts `high`, `medium` and `low`; `items update` also accepts `none` to clear it. Other values are rejected before any request.
- The MCP server also exposes `list_item_comments`, `add_item_comment`, `invite_member`, `list_item_attachments` and `get_item_attachment` (images up to 4 MiB are returned as image content; attachments marked sensitive need `include_sensitive`).

## Localization

- Default/fallback language is English (`en`).
- Locale priority: `KRAMLI_LANG` -> profile language (`/api/profile.lang`) -> `LC_ALL` -> `LC_MESSAGES` -> `LANG` -> `en`.
- Supported language codes: `en`, `de`, `fr`, `es`, `it`, `nl`, `pl`, `pt`, `ru`, `tr`, `uk`, `ar`, `ja`, `ko`, `zh`, `fa`.
- Icon style for terminal output: plain commands such as `lists list`, `lists show`, `folders list`, and `search` always draw the same locally bundled icons as the TUI when stdout is a terminal and speaks the iTerm2, Kitty, or Sixel image protocol (not inside tmux or screen). Text fallbacks use official vendored Bootstrap font codepoints, never emoji substitutes. Set `KRAMLI_ICON_STYLE=label` (or `text`) for bracketed names, `raw` for raw icon identifiers, or `font` (default) for font codepoints; legacy `emoji` also selects `font`. `KRAMLI_TUI_IMAGE_PROTOCOL=off` disables inline images and uses the text fallback. No runtime downloads are used.

Examples:

```bash
KRAMLI_LANG=de kramli status
KRAMLI_LANG=fr kramli lists list
KRAMLI_LANG=pt_BR kramli profile
KRAMLI_ICON_STYLE=label kramli lists list
```

Check for a new CLI release manually:

```bash
kramli update-check
```

Enable automatic daily update checks (disabled by default):

```bash
KRAMLI_AUTO_UPDATE_CHECK=1 kramli status
```

On first interactive use, Kramli asks whether to send anonymous crash and hang reports. Reports are scrubbed before sending and do not include OS usernames, IP addresses, hostnames, request bodies, or API credentials. This telemetry preference is independent of the always-on bundled icon artwork, which needs no consent or opt-out.

Sentry error reports and performance traces are scrubbed again at the transport boundary. This includes transaction and span fields, so metadata such as note content, Delta operations, links, headers, user details, and other free-form payload data is not sent. Only low-cardinality operation names, outcomes, versions, timings, and allow-listed numeric diagnostics are retained. Local icon artwork and Mermaid rendering remain entirely offline.

Your answer is saved locally. Machine-readable commands such as `--json`, `batch`, `mcp`, and completions never stop for prompts.

You can also override the saved choices with environment variables:

- Enable crash and hang reports: `KRAMLI_TELEMETRY=1`
- Disable crash and hang reports: `KRAMLI_TELEMETRY=0`, `KRAMLI_NO_TELEMETRY=1`, or `DO_NOT_TRACK=1`

Example:

```bash
KRAMLI_TELEMETRY=0 kramli status
```

Boolean env vars accept `1`, `true`, `on`, or `yes` to enable and `0`, `false`, `off`, or `no` to disable.

## Image attachments

`items attach` accepts PNG, JPG, JPEG, GIF, WebP, HEIC, and HEIF files. Every path is checked as a non-empty regular file before any network request. Use `--json` for an array of returned attachment metadata. The `upload` alias is also available.

The MCP tool `upload_item_attachment` is disabled by default. Enable it explicitly with `KRAMLI_MCP_ALLOW_FILE_UPLOADS=1`. Upload paths must be inside the MCP process startup directory or a configured root listed in `KRAMLI_MCP_FILE_ROOTS` (colon-separated on Unix). The MCP response contains the same attachment metadata as the CLI and never returns the local path.

## Note lists

`lists create --type note --note-content <TEXT>` creates a note. `lists show` returns or prints its content. `lists update --note-content <TEXT>` replaces a plain note, and an empty value clears it. A list's type is fixed when the list is created.

Before updating a note, the CLI reads its current Delta and version. The Quill-style editor edits the canonical Delta directly; Markdown is only a projection. Non-overlapping live edits merge automatically; overlapping changes show a conflict view with local, server, and merged choices.

MCP clients can use `create_list` and `update_list`. `create_list` accepts `list_type: "note"` and `note_content`. `update_list` omits `list_type` because list types are immutable. Note updates perform the same GET plus versioned PUT used by the raw CLI and TUI.

## Invite links

Inspect an invite before accepting it:

```bash
kramli invite inspect https://kram.li/i/<TOKEN>
kramli invite accept https://kram.li/i/<TOKEN> --confirm
```

Inspection performs a read only. Acceptance proceeds only when inspection resolves to an explicit `accept` action; an unresolved or invalid invite is never posted.

MCP clients must call `inspect_invite` first. Call `accept_invite` only when the inspection result is resolved and its action is `accept`, passing the same token with `confirmed: true`. Confirmation is mandatory and the token must come from the inspected invite; `accept_invite` rechecks the invite before sending the mutation.

## Natural-language dates

`--due` and `--planned` accept ISO dates (`2026-12-31`), day words (`today`, `morgen`, `übermorgen`), and natural-language phrases in the account's locale:

```bash
kramli items add <LIST_ID> "Zahnarzt" --planned "nächsten Freitag um 14:30"
kramli items add <LIST_ID> "Milch" --due "morgen"
kramli items update <ID> --due "in zwei Wochen"
```

Phrases are resolved by the server through Duckling. ISO dates and day words are fast and work offline. If Duckling is unavailable or cannot read a phrase, the command fails without saving a different date.

## Calendar

```bash
kramli calendar range --from today --to tomorrow
kramli calendar sources
kramli calendar feeds list
kramli calendar feeds create "https://example.com/cal.ics" --name "Feiertage"
kramli calendar feeds update <ID> --enabled false
kramli calendar feeds delete <ID> --yes
kramli calendar schedule <ITEM_ID> --due 2027-01-15 --due-time 09:00
```

`calendar range` returns items and external feed events in the date window. `calendar sources` lists toggleable calendar sources. `calendar schedule` moves an item's due or planned date with optimistic locking (`--revision`).

## Keyboard shortcuts

The TUI shows platform-native modifier labels:

| Platform | Control | Alt | Example |
|---|---|---|---|
| macOS | ⌃ | ⌥ | ⌃S, ⌃P |
| Linux (de) | Strg+ | Alt+ | Strg+S |
| Linux/Windows | Ctrl+ | Alt+ | Ctrl+S |

Remap any action with `KRAMLI_TUI_KEY_<ACTION>`, for example `KRAMLI_TUI_KEY_ADD=n kramli -i`. The parser accepts `ctrl`, `strg`, `cmd`, `command`, `super`, `win`, `opt`, `option`, `meta`, `alt`, `shift`, `umschalt`, and arrow keys (`up`, `down`, `left`, `right`). Set `KRAMLI_TUI_KEY_STYLE=text` on macOS to prefer `Ctrl+` over `⌃`.

## License

MIT
