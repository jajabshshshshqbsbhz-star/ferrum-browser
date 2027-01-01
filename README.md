<div align="center">

<img src="docs/icon.png" width="96" alt="Ferrum — Fe tile icon" />

# Ferrum

**A browser built in Rust.**

Lean, dark, and in charge of its own resources —
tabs that cost no RAM until you look at them, live CPU/RAM meters,
and CPU/RAM limiters enforced by Windows itself.

[![Download](https://img.shields.io/badge/%E2%AC%87_Download-v0.3.5-c96b4a?style=for-the-badge)](../../releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-2a3038?style=for-the-badge)](LICENSE)

![Platform: Windows 10/11](https://img.shields.io/badge/platform-Windows_10%2F11-0078D6)
![Language: Rust](https://img.shields.io/badge/language-Rust-dea584)
![Engine: WebView2](https://img.shields.io/badge/engine-WebView2-0f7a3d)

</div>

![Ferrum home screen — speed-dial tiles, search bar, bookmarks and the reactive oxide background](docs/screenshot.png)

---

## Why Ferrum?

Most browsers treat RAM like an all-you-can-eat buffet. Ferrum is a small,
fast Windows browser built on one idea: **a tab you aren't looking at should
cost you nothing.**

The result is a browser that idles light, stays out of your way, and —
uniquely — lets *you* cap its CPU and RAM with limits the operating system
actually enforces.

## ✨ Features

### 👻 Ghost tabs
A tab you haven't looked at doesn't exist as an engine process — it's just
state. The web view is only created the moment a tab becomes active, so
opening ten tabs costs the RAM of one until you actually view them. Tabs you
leave turn back into ghosts automatically — about 15 seconds after you switch
away while Ferrum is in front, and within a few seconds once Ferrum is in the
background (sooner in a heavy session). Click a ghost tab and it wakes up.

### 🎛️ Fe Control
A built-in panel with live CPU and RAM meters, a one-click **Trim RAM**
button, and **real CPU and RAM limiters** — enforced by Windows Job Objects,
not wishful thinking. Cap Ferrum at 10% CPU or 1.5 GB of RAM and the OS holds
that line, even if a page misbehaves.

### 🔒 Password vault
Import your passwords from Chrome's password export (CSV) — they're stored
**DPAPI-encrypted** (only your Windows account can ever decrypt them) and
autofill on sign-in pages. Optional, and you can turn it off in Settings.

### 🏠 Built-in pages, Ferrum design
- **Speed-dial home** with a search bar, quick tiles and your bookmarks
- **History** — searchable, grouped, delete single entries or clear everything
- **Settings** — autofill, history & session toggles, search-engine picker, clear browsing data
- **Downloads** — live toolbar chip and a page with Open / Show in folder
- **Find in page** (Ctrl+F), **per-tab zoom** (Ctrl +/−/0) and a bookmark star right in the address bar
- Settings, History and Downloads open as a **sheet over the page — not extra tabs**: your tab strip stays exactly as it was (the tab you were on stays active underneath) and there is nothing extra to close — the ✕ button, Esc, Back or clicking the active tab returns to the page
- **What's-new changelog** — a proper dialog with the newest release up front, older releases folded into "Earlier releases", and a full history of every version
- **Drag tabs to reorder them** — like Chrome: the dragged tab lifts out of the strip, the other tabs slide to open a gap at the drop slot, the strip auto-scrolls near the edges, and the new order is saved with your session

### 🌑 Dark by design
Pages load on steel `#171a1f` — never a white flash. The whole UI is a
reactive dark steel/oxide theme, including the frameless window, animated
oxide edge and transparent sidebar. Scrollbars are one unified, arrow-less
floating pill (slate, warming to oxide on hover) on a dark track — no classic
white tracks or arrow buttons anywhere.

### 🪶 Light on your disk
A ~1.2 MB download. The browser cache is capped at 50 MB and regenerable
WebView2 caches are cleared automatically once they grow past a cap —
Ferrum doesn't quietly fill your drive (and keeps the V8 code cache between
normal launches, so heavy sites start fast).

### 📊 Honest numbers
The RAM meter shows exactly what Task Manager shows — the process tree's
*private working set*, not a flattering approximation.

## ⬇️ Download

1. Grab **`Ferrum-v0.3.5-win64.zip`** from the [Releases](../../releases/latest) page
2. Unzip it and run `ferrum.exe` — no installer, no admin rights
3. Requires **Windows 10 or 11** (uses the built-in WebView2 runtime;
   on an out-of-date Windows 10 you may need the one-time
   [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/) install)

> **SmartScreen note:** Ferrum is a brand-new unsigned app, so Windows may
> show a "Windows protected your PC" prompt the first time. Click
> **More info → Run anyway**.

## 🔨 Build from source

```bash
git clone https://github.com/jajabshshshshqbsbhz-star/ferrum-browser.git
cd ferrum-browser
cargo build --release
```

The exe lands in `target\release\ferrum.exe`. Requires the
[Rust toolchain (MSVC)](https://rustup.rs/).

## 🧱 How it's built

Ferrum is a thin, sharp Rust shell around the WebView2 engine:

| Piece | What it is |
| --- | --- |
| **Shell** | Rust + [`tao`](https://crates.io/crates/tao) — frameless window, event loop, custom chrome |
| **Engine** | WebView2 via [`wry`](https://crates.io/crates/wry) — one web view per *visible* tab |
| **UI** | The toolbar, tab strip, sidebar rail and Fe Control panel are HTML/CSS in a web view of their own |
| **Ghost tabs** | Background tabs are plain state (`Option<WebView>`) — no renderer process exists until you look |
| **Resource caps** | Windows **Job Objects** (`SetInformationJobObject`) enforce the CPU rate and RAM ceiling |
| **RAM accounting** | PDH *private working set* counters, matched to the browser's process tree by PID |
| **Vault** | Windows **DPAPI** (`CryptProtectData`) — encrypted at rest, decrypted only for your user |
| **Assets** | Every page and script is embedded in the exe with `include_str!` — `chrome.html`, `home/settings/history/downloads.html`, the injected page hook in `src/init.js`, release notes in `src/changelog.rs` |

There's also `wv2patch` (`src/bin/wv2patch.rs`, built alongside `ferrum.exe`
as `wv2patch.exe`), a small Rust helper that patches a copy of the
WebView2 runtime so its processes are branded "Ferrum" in Task Manager —
optional, and Ferrum runs fine with the system runtime:

```bash
wv2patch replace wv2\msedgewebview2.exe "Microsoft Edge WebView2" "Ferrum"
wv2patch icon wv2\msedgewebview2.exe icon.ico
```

## 🗺️ Roadmap

- [x] Keyboard shortcuts (Ctrl+T, Ctrl+W, Ctrl+L, …)
- [x] Bookmarks
- [x] Multiple search engines (Google, DuckDuckGo, Bing)
- [x] Session restore, F11 fullscreen, reopen closed tab (Ctrl+Shift+T), duplicate tab (Ctrl+Shift+D)
- [x] Settings, History & Downloads as an overlay sheet (no extra tabs), Ctrl+Tab cycling, Find in page
- [x] Drag tabs to reorder them (Chrome-style: floating tab, sliding neighbours, edge auto-scroll)
- [x] Unified dark arrow-less scrollbars and a full What's-new changelog dialog
- [ ] Per-site dark mode toggle
- [ ] Custom speed-dial tiles

## 👥 Contributors

<table>
  <tr>
    <td><img src="https://avatars.githubusercontent.com/u/361211610?s=64&v=4" width="36" height="36" alt="jajabshshshshqbsbhz-star"></td>
    <td><a href="https://github.com/jajabshshshshqbsbhz-star"><b>jajabshshshshqbsbhz-star</b></a> — creator, design, testing</td>
  </tr>
  <tr>
    <td><a href="https://github.com/deepseek-ai"><img src="https://avatars.githubusercontent.com/u/148330874?s=64&v=4" width="36" height="36" alt="DeepSeek Flash 1214"></a></td>
    <td><b>DeepSeek Flash 1214</b> (<a href="https://github.com/deepseek-ai">deepseek-ai</a>) — code, optimization, debugging</td>
  </tr>
</table>

## 📄 License

Ferrum is released under the [MIT License](LICENSE).
