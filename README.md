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
q              quit
Tab / Shift+Tab switch mode (list / board / calendar)
1, 2, 3        switch mode directly
Arrow keys     move selection
Enter          load list (left pane) or open editor (right pane)
e              open item editor
Ctrl+S         save in editor
Space          toggle done for selected item
r              refresh lists/items
Mouse click    tabs, lists, cards, calendar rows, action buttons, editor controls
```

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
- Select a plain-text note and press `e` or `Enter` to edit it. `Enter` adds a line and `Ctrl+S` saves. If saving fails, the editor keeps the unsaved text.
- Notes with formatting or embedded content remain visible but read-only in the TUI. Edit those notes in the web or mobile app.
- Force a specific inline image protocol with `KRAMLI_TUI_IMAGE_PROTOCOL`:
  - `imgcat` / `iterm2`
  - `kitty`
  - `sixel`
  - `halfblocks`
  - `auto` (default) or `off`
- Inline Bootstrap icon color follows `KRAMLI_TUI_THEME=light|dark` or `KRAMLI_TUI_ICON_COLOR=#1f4f8f`.
- Bootstrap list icons, in the TUI and in plain command output, are loaded only after you approve the first-run prompt. Override with `KRAMLI_BOOTSTRAP_ICONS=1` or `KRAMLI_BOOTSTRAP_ICONS=0`.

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
- Supported language codes: `en`, `de`, `fr`, `es`, `it`, `nl`, `pl`, `pt`, `ru`, `tr`, `uk`, `ar`, `ja`, `ko`, `zh`.
- Icon style for terminal output: plain commands such as `lists list`, `lists show`, `folders list`, and `search` draw the same Bootstrap icon images as the TUI when Bootstrap icons are enabled, stdout is a terminal, and the terminal speaks the iTerm2 or Kitty image protocol (not inside tmux or screen). Otherwise they print text labels. Set `KRAMLI_ICON_STYLE=label`, `emoji`, or `raw` to force a text style; `KRAMLI_TUI_IMAGE_PROTOCOL=off` also disables the images.

Examples:

```bash
KRAMLI_LANG=de kramli status
KRAMLI_LANG=fr kramli lists list
KRAMLI_LANG=pt_BR kramli profile
KRAMLI_ICON_STYLE=emoji kramli lists list
```

Check for a new CLI release manually:

```bash
kramli update-check
```

Enable automatic daily update checks (disabled by default):

```bash
KRAMLI_AUTO_UPDATE_CHECK=1 kramli status
```

On first interactive use, Kramli asks two quick questions:

- Send anonymous crash and hang reports? This helps catch broken releases. Reports are scrubbed before sending and do not include OS usernames, IP addresses, hostnames, request bodies, or API credentials.
- Load Bootstrap list icons in the TUI? If enabled, the TUI may fetch SVG icons from `https://icons.getbootstrap.com`.

Your answers are saved locally. Machine-readable commands such as `--json`, `batch`, `mcp`, and completions never stop for prompts.

You can also override the saved choices with environment variables:

- Enable crash and hang reports: `KRAMLI_TELEMETRY=1`
- Disable crash and hang reports: `KRAMLI_TELEMETRY=0`, `KRAMLI_NO_TELEMETRY=1`, or `DO_NOT_TRACK=1`
- Enable Bootstrap icons: `KRAMLI_BOOTSTRAP_ICONS=1`
- Disable Bootstrap icons: `KRAMLI_BOOTSTRAP_ICONS=0`

Example:

```bash
KRAMLI_TELEMETRY=0 kramli status
```

Boolean env vars accept `1`, `true`, `on`, or `yes` to enable and `0`, `false`, `off`, or `no` to disable. Bootstrap icons also support the aliases `KRAMLI_TUI_BOOTSTRAP_ICONS` and `KRAMLI_LOAD_BOOTSTRAP_ICONS`.

## Image attachments

`items attach` accepts PNG, JPG, JPEG, GIF, WebP, HEIC, and HEIF files. Every path is checked as a non-empty regular file before any network request. Use `--json` for an array of returned attachment metadata. The `upload` alias is also available.

The MCP tool `upload_item_attachment` is disabled by default. Enable it explicitly with `KRAMLI_MCP_ALLOW_FILE_UPLOADS=1`. Upload paths must be inside the MCP process startup directory or a configured root listed in `KRAMLI_MCP_FILE_ROOTS` (colon-separated on Unix). The MCP response contains the same attachment metadata as the CLI and never returns the local path.

## Note lists

`lists create --type note --note-content <TEXT>` creates a note. `lists show` returns or prints its content. `lists update --note-content <TEXT>` replaces a plain note, and an empty value clears it. A list's type is fixed when the list is created.

Before updating a note, the CLI reads its current Delta and version. It sends a versioned update only when the Delta contains plain text that can be preserved exactly. Notes with formatting, embeds, malformed operations, or ambiguous trailing whitespace are rejected instead of flattened.

MCP clients can use `create_list` and `update_list`. `create_list` accepts `list_type: "note"` and `note_content`. `update_list` omits `list_type` because list types are immutable. Note updates perform the same GET plus versioned PUT used by the raw CLI and TUI.

## Invite links

Inspect an invite before accepting it:

```bash
kramli invite inspect https://kram.li/i/<TOKEN>
kramli invite accept https://kram.li/i/<TOKEN> --confirm
```

Inspection performs a read only. Acceptance proceeds only when inspection resolves to an explicit `accept` action; an unresolved or invalid invite is never posted.

MCP clients must call `inspect_invite` first. Call `accept_invite` only when the inspection result is resolved and its action is `accept`, passing the same token with `confirmed: true`. Confirmation is mandatory and the token must come from the inspected invite; `accept_invite` rechecks the invite before sending the mutation.

## License

MIT
