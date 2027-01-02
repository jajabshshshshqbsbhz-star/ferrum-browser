<div align="center">

<img src="docs/icon.png" width="96" alt="Ferrum — Fe tile icon" />

# Ferrum

**A browser built in Rust.**

A tab you aren't looking at should cost you nothing.

[![Download](https://img.shields.io/badge/%E2%AC%87_Download-v0.4.0-c96b4a?style=for-the-badge)](../../releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-2a3038?style=for-the-badge)](LICENSE)

![Platform: Windows 10/11](https://img.shields.io/badge/platform-Windows_10%2F11-0078D6)
![Language: Rust](https://img.shields.io/badge/language-Rust-dea584)
![Engine: WebView2](https://img.shields.io/badge/engine-WebView2-0f7a3d)

</div>

![Ferrum home screen — speed-dial tiles, search bar, bookmarks and the reactive oxide background](docs/screenshot.png)

---

## Why Ferrum?

Most browsers treat RAM like an all-you-can-eat buffet. Ferrum is a small, fast, dark Windows browser built on one idea: **a tab you aren't looking at should cost you nothing** — and it lets *you* cap its CPU and RAM with limits Windows actually enforces.

## Features

- **👻 Ghost tabs** — a tab you aren't looking at is just state: no engine process exists. Leave it and the engine exits in ~2 s (1 s in the background); click it and it wakes up.
- **🎛️ Fe Control** — live CPU/RAM meters, one-click **Trim RAM**, and real **CPU/RAM limiters** enforced by Windows Job Objects (say, 10% CPU or 0.6 GB).
- **🍪 Cookie manager** — see every site's cookies, delete one site or all of them, and optionally wipe cookies on exit. Sign-ins survive restarts.
- **🕘 History, up to 100,000 pages** — searchable and grouped by day. 10,000 kept by default, up to 100k in Settings; opens instantly and renders as you scroll.
- **🔒 Password vault** — import Chrome's password export (CSV); stored **DPAPI-encrypted**, autofilled on sign-in pages. Optional.
- **⚡ Instant tabs** — new tabs reuse a pre-warmed Home; Settings, History and Downloads open as one sheet *over* the page (not extra tabs).
- **🌑 Dark by design** — steel `#171a1f` pages, never a white flash, one arrow-less floating scrollbar everywhere.
- **⌨️ Keyboard-first** — Ctrl+T/W/L/R/F, Ctrl+Tab, Ctrl+Shift+T (reopen - also offered by the Undo toast when you close a tab), Ctrl+Shift+D, Ctrl+D bookmark, mouse Back/Forward buttons, Ctrl + wheel zoom (110% default, remembered per site), bookmarks, 3 search engines, drag-to-reorder tabs.
- **📊 Honest numbers** — the RAM meter is Task Manager's private working set, not a flattering guess.

## ⬇️ Download

1. Grab **`Ferrum-v0.4.0-win64.zip`** from [Releases](../../releases/latest) (~0.7 MB)
2. Unzip it and run `ferrum.exe` — no installer, no admin rights
3. Windows 10 or 11 (uses the built-in WebView2 runtime)

> **SmartScreen:** Ferrum is a new unsigned app — the first launch may say "Windows protected your PC". Click **More info → Run anyway**.

## 🔨 Build from source

```bash
git clone https://github.com/jajabshshshshqbsbhz-star/ferrum.git
cd ferrum
cargo build --release
```

`target\release\ferrum.exe` — needs the [Rust toolchain (MSVC)](https://rustup.rs/).

## 🧱 How it's built

A thin Rust shell around WebView2:

| Piece | What it is |
| --- | --- |
| **Shell** | Rust + [`tao`](https://crates.io/crates/tao) — frameless window, event loop, custom chrome |
| **Engine** | WebView2 via [`wry`](https://crates.io/crates/wry) — one web view per *visible* tab |
| **UI** | Toolbar, tab strip, rail and Fe Control are HTML/CSS in their own web view |
| **Ghost tabs** | Background tabs are plain state (`Option<WebView>`) — no process until you look |
| **Limits** | Windows **Job Objects** enforce the CPU rate and RAM ceiling |
| **RAM meter** | PDH private working set counters, matched to the process tree by PID |
| **Vault** | Windows **DPAPI** (`CryptProtectData`) |
| **Assets** | Every page and script is embedded with `include_str!` — the whole repo is Rust + embedded HTML/JS |

`wv2patch` (optional, built alongside) brands a copy of the WebView2 runtime as "Ferrum" in Task Manager.

## 🗺️ Roadmap

- [x] Ghost tabs, Fe Control limits, password vault, bookmarks, search engines
- [x] Sheets for Settings/History/Downloads, What's-new dialog, Ctrl+Tab, find in page
- [x] Cookie manager, 100k history, tab loading indicator, 110% default zoom
- [x] Drag tabs to reorder, unified dark scrollbars, keyboard-operable tabs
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
  <tr>
    <td><a href="https://github.com/claude"><img src="https://avatars.githubusercontent.com/u/81847?s=64&v=4" width="36" height="36" alt="Claude"></a></td>
    <td><b>Claude</b> (<a href="https://github.com/claude">claude</a>) — code, review, debugging</td>
  </tr>
</table>

## 📄 License

Ferrum is released under the [MIT License](LICENSE).
