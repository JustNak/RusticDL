# Protocol (RusticDL browser bridge)

## Architecture

```text
Browser extension
  → native messaging (stdio, length-prefixed JSON)
  → native host
  → Windows: named pipe \\.\pipe\rusticdl.v1
    macOS:   Unix socket ~/Library/Caches/RusticDL/rusticdl.v1.sock
    Linux:   Unix socket $XDG_RUNTIME_DIR/rusticdl.v1.sock (fallback ~/.cache/rusticdl/rusticdl.v1.sock)
  → desktop app
```

Native host name: `com.rusticdl.native_host` (display name: **RusticDL Backend**)  
Protocol version: `1`

## Extension → host

```json
{
  "protocolVersion": 1,
  "requestId": "uuid",
  "type": "enqueue_download",
  "payload": {}
}
```

Supported types:

- `ping` / `get_status`
- `enqueue_download`
- `prompt_download` — desktop shows an in-app confirm dialog (filename + save folder). If that name already exists in the save folder, a file-exists popup is shown instead (Rename fills `file (1).ext`, Start download rejects a taken name, overwrite, or cancel). User can start or cancel; cancel (and the 5-minute timeout) abort and do not restore the browser download. The extension protocol is unchanged.
- `open_app`
- `save_extension_settings`

Only `http` and `https` URLs are accepted.

`get_status` / `ping` return queue summary, extension integration settings and `appearanceSettings`. `appearanceSettings.theme` is `light`, `dark` or `system`. The accent is sent for both variants, because the extension decides light or dark from its own `prefers-color-scheme` (which can differ from the desktop's): `accentColorLight` and `accentColorDark` are the active desktop preset's text-safe accent (`accent_text`) as `#rrggbb` for the light and the dark variant (Customize sends its chosen accent: a swatch sends its 600 shade for light and its 400 shade for dark (Slate: gray 700 / 300), the HSL mixer sends the same colour in both). Both keys are omitted for the Default preset. The old single `accentColor` key is no longer sent, and the extension ignores it if it sees one (an old desktop sent Blue 400 for every preset, which fails contrast on the light popup). The extension caches `theme` and both accents in `browser.storage.local`; the popup takes the accent matching its own light/dark mode, live when that mode changes, and feeds it into `--popup-accent`, `--popup-accent-text`, `--popup-focus-ring` and `--popup-accent-contrast` only. With no accent it keeps its Default preset tokens. The extension also drops (never adjusts) an accent that would sit under 4.5:1 on the surfaces it is drawn on, or leave the foreground drawn on it too weak (the popup switch thumb under 3:1; the Options page "Save" label, which is text, under 4.5:1), for that mode, using one shared rule (`apps/extension/src/shared/accentGuard.ts`). The popup measures against its own surface and hover fill and keeps its Default tokens for a failing accent. The Options page measures against its own page, panel and row-hover colours and falls back to `#60a5fa` (Blue 400, the same value it shows when no accent is sent) for a failing accent.

`appearanceSettings` also carries `paletteLight` and `paletteDark` for every named preset, Default included (Customize sends neither). Each is the preset's extension palette for that variant: `bg`, `side`, `surface`, `border`, `text`, `muted`, `accentText`, `btnfg`, `ok`, `warn`, `err`, `hover`, `rowsel` and `navsel` copied from the preset tokens, plus the switch-off colours `offTrack` (`bg` mixed toward `text`, 50% dark / 55% light) and `offThumb` (`text` dark / `surface` light), all lowercase `#rrggbb`. The extension maps them onto its popup and Options CSS variables (`apps/extension/src/shared/themePalette.ts`). It paints a palette only when every key is a valid colour and the palette passes the shared guard against its own backdrops (`accentText` at least 4.5:1 on `bg`, `surface`, `hover` and `rowsel`; `btnfg` at least 3:1 on `accentText`; the label colour at least 4.5:1 on `accentText`); otherwise it drops the palette and keeps the accent-only look described above. While the app is offline (`host_missing`, `app_missing`, `app_unreachable`) the background still holds the last palette it received, the pages keep painting it, and the page-load cache is not rewritten without it; only a connected app that sends appearance without a palette (Customize) clears it. With a palette painted, the Options focus ring is the full-strength `accentText` (`--color-focus-ring`) instead of the 70% ring.

## Security

- Extension is untrusted; desktop re-validates URLs, sizes, and rate limits.
- Destination path is never accepted from the extension.
- Browser session headers (`handoffAuth`) are memory-only and never written to `state.json`.
- `handoffAuth.originAuth` is optional per-origin Cookie/Authorization so a Canvas → Drive redirect can keep the Drive session without sending Canvas cookies cross-origin. It holds only the download URL's origin and then the final URL's origin; the desktop ignores any further entries.
- The extension only collects cookies the browser itself would have sent:
  - When the extension observed the headers of the Chromium request behind a download, it replays that request's `Cookie` header unchanged, and sends no cookies if the request had none. Headers from other requests are never reused.
  - Otherwise cookies are read from the download's own cookie store. Incognito or container downloads never fall back to the default store. Chromium's private store is found through the tabs that use it. If a private download's store can't be found, no cookies are read from any store.
  - For cookies read from the store, SameSite applies relative to the page that started the download. A cross-site navigation drops `Strict` cookies. A cross-site subresource, subframe, or XHR capture keeps only `SameSite=None` cookies. A redirect chain that crosses sites drops `Strict` cookies on every hop.
  - The `originAuth` entry adds an `X-RusticDL-Strict-Cookies` header listing the `Strict` cookies in its `Cookie` header, separated by `;`. A cookie without a name is listed as `=value`. An observed cookie the store can't match by name and value is listed too. The desktop drops those cookies once a redirect crosses sites. An `X-RusticDL-Seen-Hops` header lists, separated by spaces, the origins on other sites that Chromium visited for this download; visiting one of those does not count as crossing. The desktop never sends either header.
  - `Referer` follows `strict-origin-when-cross-origin`: only the origin is sent cross-origin, and nothing is sent on an https → http downgrade.
  - Chromium request auth is only observed on `main_frame` / `sub_frame` / `other` requests, never page XHR or fetch. Chromium hides the headers of `<a download>` requests (`other`), so their cookies come from the store. It is tagged by tab profile so incognito and normal sessions never share it.
- A rejected handoff restores the download only in its original profile or container. Chromium can't target incognito, so a private download is not restored into the normal profile.
- The background script only accepts popup/options messages from this extension's own pages.
- Browser captures replay the LMS session URL (not a consumed Inst-FS / Drive `finalUrl`). The desktop discovers the signed Location without fetching it during preflight; a 401 on that hop remints once from the session URL.
- Named pipe rejects remote clients. The Linux socket is `0600` under `$XDG_RUNTIME_DIR`.
