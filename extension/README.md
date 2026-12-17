# Grimoire browser extension

Send the paper you're looking at (an arXiv abstract, a DOI or publisher landing
page, a PubMed record, or a direct PDF link) to your local Grimoire library with
one click, a keyboard shortcut (⌘⇧G / Ctrl+Shift+G), or the right-click menu.
The toolbar icon shows ✓ on papers you already have, and `g` in the address bar
searches your library.

Works in **Chrome, Edge, Brave, Vivaldi, Arc, and Firefox**. There is no server
and nothing leaves your machine: the extension talks to the `grimoire` binary on
your computer through the browser's [native messaging] protocol.

## How it works

```
extension ──native messaging──▶ grimoire-host.sh ──▶ grimoire browser host ──▶ cmd_add() ──▶ library
(background.js)  (stdio, JSON)   (pins the library)    (src/browser_host.rs)
```

The extension reduces the tab's URL to the best identifier Grimoire understands
(bare arXiv ID, DOI, PMID/PMCID, or the raw URL) and sends
`{ "action": "add", "input": "..." }`. The host runs the same import as
`grimoire add`. The browser starts the host for each request; nothing runs in
the background.

The host also answers `lookup` (is this arXiv ID or DOI in the library?),
`search` (words and `#tag`s over title, authors, tags, DOI, arXiv ID,
publisher and ISBN), and `open_pdf`. `lookup` and `search` only read the
library's `info.toml` files and never use the network. The extension only
looks up arXiv and DOI pages, so other sites never start grimoire.

## Setup

```sh
grimoire browser install
```

This writes the extension, which is built into the `grimoire` binary, to
`~/.local/share/grimoire/browser-extension/` (`$XDG_DATA_HOME` is honored),
along with a small `grimoire-host.sh` that starts grimoire on the current
library. It then registers that script with every installed browser. It prints
which folder to load:

- **Chrome, Edge, Brave, Vivaldi, Arc:** open `chrome://extensions`, turn on
  *Developer mode*, click *Load unpacked*, and choose `…/browser-extension/chrome`.
  You only do this once.
- **Firefox:** open `about:debugging#/runtime/this-firefox`, click *Load
  Temporary Add-on*, and choose `…/browser-extension/firefox/manifest.json`.
  Firefox forgets unsigned add-ons when it quits, so repeat this after each
  restart (or use Firefox Developer Edition / Nightly with
  `xpinstall.signatures.required` set to `false`).

Both extensions have fixed IDs, so the browser lets exactly this extension
start grimoire. Chrome's ID (`afhooklkhhcfchdokdenfhhelffoejca`) comes from the
public `key` in `manifest.chrome.json`; Firefox's is `grimoire@jrf.github`.

```sh
grimoire browser status      # which browsers are connected, to which library
grimoire browser uninstall   # remove the registrations (the files are kept)
```

The extension uses the library that was active when you ran `install`
(`GRIM_LIBRARY`, or `library` in `~/.config/grimoire/config.toml`). To switch
libraries, or after upgrading or moving grimoire, run `grimoire browser install`
again and click reload on the extension.

## Use it

### Add a paper

- Click the toolbar icon, check what it will import as (arXiv ID, DOI,
  PubMed ID, or the URL), then **Add** (or press Enter), or
- press **⌘⇧G** / **Ctrl+Shift+G**, or
- right-click the page or a link, then **Add … to Grimoire**.

A notification reports the new library key (or "already in your library").

### Already have it?

On an arXiv or DOI page that is already in your library, the toolbar icon shows
a green **✓**. Hover over it to see the title. The popup then says *Already in
Grimoire*, shows the library key, and offers **Open PDF**. Tick *import again* to
add a second copy anyway.

### Search your library

- In the address bar, type **`g`**, a space, then words or `#tags`. The first
  row is the best match and Enter opens it; pick another row with the arrow
  keys. If nothing matches, Enter opens the search page.
- Or click **Search** in the popup.

On the search page:

| Key | Action |
| --- | --- |
| ↑ ↓ | Move |
| Enter | Open the paper's arXiv or DOI page |
| ⌘/Ctrl+Enter | Open it in a new tab |
| ⇧Enter | Open the PDF in your default PDF app |

Clicking a tag narrows the results to that tag.

An empty search lists the most recently added papers. PDFs open with
`open`/`xdg-open` rather than the `reader` from your config. The browser starts
grimoire without a terminal, so a terminal reader could not run there.

## Developing

Edit the files here, then run `cargo build && grimoire browser install` (or
`cargo run -- browser install`) to write them out, and reload the extension.
`manifest.chrome.json` and `manifest.firefox.json` share every file and differ
only in browser-specific keys; a test checks they stay in step.

## Safari

Safari extensions must be wrapped in an app. On macOS with Xcode:

```sh
grimoire browser install
xcrun safari-web-extension-converter ~/.local/share/grimoire/browser-extension/chrome \
  --project-location ~/safari-grimoire
```

This has not been tried yet. Safari does not use the native-messaging host
registration above; its extension reaches native code through the containing
app, which would need its own bridge to grimoire.

## Troubleshooting

- **"Could not reach Grimoire."** Run `grimoire browser status`. If the browser
  is *not connected* or *broken*, run `grimoire browser install` and reload the
  extension. A Chrome extension loaded from somewhere other than the folder
  `install` printed still works, as long as its manifest keeps the `key`.
- **Wrong library.** Re-run `grimoire browser install` with the library you want
  active (for example `GRIM_LIBRARY=~/Work grimoire browser install`).
- **No ✓ on a paper you have.** The check matches the arXiv ID (any version)
  or the DOI in `info.toml`. Pages that only show a title, or a DOI the entry
  lacks, can't be matched. The icon also stays plain until `grimoire browser
  install` has connected the browser.
- **Nothing imported (status "skipped").** A matching DOI or title already
  exists. Tick *import again* in the popup to add it anyway.

[native messaging]: https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_messaging
