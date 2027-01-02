// Ferrum — an iron browser. Rust shell, WebView2 engine, speed-dial home.
//
// Tabs think deeper: a tab you haven't LOOKED at doesn't exist as an engine
// process at all — it's a "ghost" (just state). The webview is materialized
// the moment the tab becomes active, so opening ten tabs costs the RAM of
// one until you actually view them. Rail/site buttons open NEW tabs
// (visibly), and pages load on a dark background — no white flash.
//
// Fe Control: live CPU/RAM meters, Trim RAM, and real CPU/RAM limiters
// enforced by Windows Job Objects.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod changelog;
mod cookies;
use changelog::UPDATES;

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop, EventLoopBuilder},
    platform::windows::{WindowBuilderExtWindows, WindowExtWindows},
};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;
use wry::{
    NewWindowResponse, Rect, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows,
    dpi::{PhysicalPosition, PhysicalSize},
    http::Request,
};

const SIDEBAR_W: u32 = 44;
const TOOLBAR_H: u32 = 46;
const TABSTRIP_H: u32 = 28;
const PANEL_W: u32 = 300;
/// Dedicated Find-in-page strip under the tab strip: while it is open the
/// page / sheet webviews slide down by this much so the strip gets its own row.
const FINDBAR_H: u32 = 38;
// --disk-cache-size caps the browser cache at 50 MB (default grew to 113 MB);
// the Code Cache is also cleared at startup (see clean_webview_caches).
// GPU acceleration is a Settings toggle: it is read once here when the engine
// environment is created (changing it applies after Relaunch Ferrum).
const GPU_ARGS_ON: &str = "--force-dark-mode --disk-cache-size=52428800 --disable-features=BackForwardCache --ignore-gpu-blocklist --enable-gpu-rasterization --enable-zero-copy --enable-accelerated-2d-canvas";
const GPU_ARGS_OFF: &str = "--force-dark-mode --disk-cache-size=52428800 --disable-features=BackForwardCache --disable-gpu --disable-gpu-compositing";
fn browser_args() -> &'static str {
    if SETTING_GPU.load(Ordering::Relaxed) {
        GPU_ARGS_ON
    } else {
        GPU_ARGS_OFF
    }
}
/// 32x32 RGBA taskbar/window icon (Fe tile), generated at build time file.
const ICON_RGBA: &[u8] = include_bytes!("icon32.rgba");
// steel #171a1f - pages load on this, so reloads never flash white
const PAGE_BG: wry::RGBA = (0x17, 0x1a, 0x1f, 0xff);
// built-in sheet document background (#101216): the sheet webview is opaque
const SHEET_BG: wry::RGBA = (0x10, 0x12, 0x16, 0xff);
/// Calibrated default zoom: pages render at 110% of raw size, and that IS
/// "100%" - the zoom UI works in relative steps around it (chip hidden at
/// rest, Ctrl+0 returns here, Ctrl+wheel / Ctrl+Plus / Ctrl+Minus step it).
const ZOOM_BASE: f64 = 1.10;

// ---- ghost tabs + memory saver -----------------------------------------
/// Inactive tabs keep their webview warm for this long (seconds) before they
/// turn back into ghosts (renderer exits, page reloads when clicked). Kept
/// short: quick back-and-forth within the grace stays warm, anything longer
/// frees the renderer promptly.
const GHOST_FG_IDLE: u64 = 2;
const GHOST_BG_IDLE: u64 = 1;
const GHOST_HEAVY_FG_IDLE: u64 = 1;
const GHOST_HEAVY_BG_IDLE: u64 = 1;
/// Unused pre-warmed Home tab (instant new tab) sleeps after this many seconds.
const SPARE_IDLE: u64 = 10;
/// Hidden Settings/History/Downloads shell: kept warm briefly after closing.
const SHEET_IDLE_FG: u64 = 45;
const SHEET_IDLE_BG: u64 = 6;
const SHEET_IDLE_HEAVY: u64 = 15;
/// A shell that was only hover-prewarmed and never opened is dropped after
/// this many seconds so a passing hover cannot hold a hidden renderer.
const SHEET_PREWARM_IDLE: u64 = 10;
/// How often the memory saver sweeps; private working set above this is "heavy".
const MEMCHECK_EVERY: u64 = 3;
const HEAVY_PRIVATE_BYTES: u64 = 384 * 1024 * 1024;
/// Tab opens/closes within this gap of the previous one count as a spam burst:
/// per-event webview builds are deferred, and one deferred build covers the
/// surviving tab once the burst settles.
const BURST_QUIET: Duration = Duration::from_millis(400);
/// Totals published by the 1 Hz stats thread so the memory saver never has to
/// enumerate processes on the UI thread.
static TREE_WS: AtomicU64 = AtomicU64::new(0);
static TREE_PRIVATE: AtomicU64 = AtomicU64::new(0);
/// Auto trim (Fe Control): when the browser's RAM stays above this many MB
/// for AUTO_TRIM_DELAY_MS milliseconds, a trim runs automatically. 0 = off.
static AUTO_TRIM_MB: AtomicU64 = AtomicU64::new(0);
/// Auto trim delay in milliseconds (Fe Control dropdown: 0 = Instant, then
/// 0.1 s / 2 s / 4 s / 8 s). Instant runs the dedicated 100 ms trim loop
/// (`start_instant_trim_loop`); any other delay is checked by the 1 Hz stats
/// tick, where a delay at or under one tick fires on the first over-limit
/// reading.
static AUTO_TRIM_DELAY_MS: AtomicU64 = AtomicU64::new(100);
/// False when the last Job Object limit call failed (the panel badge then
/// reports "limiter off" instead of claiming the limit is armed).
static JOB_LIMIT_OK: AtomicBool = AtomicBool::new(true);
/// True while the Find-in-page strip is showing (content webviews sit FINDBAR_H lower).
static FIND_BAR_OPEN: AtomicBool = AtomicBool::new(false);

fn find_bar_h() -> u32 {
    if FIND_BAR_OPEN.load(Ordering::Relaxed) {
        FINDBAR_H
    } else {
        0
    }
}

/// Screen y where the content area starts (below toolbar + tab strip + find strip).
fn content_top() -> f64 {
    (TOOLBAR_H + TABSTRIP_H + find_bar_h()) as f64
}

#[derive(Debug)]
enum Msg {
    Stats {
        cpu: f64,
        ram: u64,
        priv_total: u64,
        shell: u64,
        procs: u32,
        job: bool,
    },
    WinMin,
    WinMax,
    WinClose,
    /// Close gracefully, then start a fresh Ferrum process (applies startup
    /// options such as GPU acceleration)
    Relaunch,
    /// F11 - toggle borderless fullscreen
    Fullscreen,
    Drag,
    Panel(bool),
    /// chrome-layer modal opened/closed → hide the content webview so the
    /// modal (which lives in the chrome webview behind the content) is on top
    Modal(bool),
    TabNew,
    /// A page asked for a new window (`target="_blank"`, `window.open`): open
    /// the address as a new Ferrum tab instead of dropping the request.
    PageNewTab(String),
    /// Open / swap / close the built-in page sheet ("settings" | "history" |
    /// "downloads" | "close"). Sheets are NOT tabs - they overlay the content
    /// area; the active tab, its strip entry and its webview stay untouched.
    Sheet(String),
    /// Hover / focus intent on a sheet opener: build the hidden sheet shell
    /// now so the click opens an already-loaded shell (no-op when it exists).
    SheetPrewarm,
    /// Navigate the active tab to a built-in page ("home" / "history" /
    /// "settings" / "downloads"). When the tab was a website its webview is
    /// dropped and rebuilt so the site's renderer exits right away (no
    /// lingering GitHub process after pressing Home).
    NavInternal(String),
    /// A tab's web navigation failed (refused, DNS, timeout, ...): show the
    /// built-in offline page in that tab instead of the engine's error document.
    NavFailed {
        id: u64,
        /// view generation: failures from a since-replaced view are ignored
        view_gen: u64,
        url: String,
        status: i32,
    },
    /// Navigate the active tab to a URL (or Home) and close the sheet.
    SheetNav(String),
    /// Reload whichever built-in page the sheet is showing.
    SheetReload,
    /// The pre-warmed sheet shell finished loading its script.
    SheetReady,
    /// Safety release for the data-gated sheet reveal (a slow worker must
    /// never keep the sheet hidden - after the grace period it shows with
    /// the page's loading state).
    SheetReveal,
    /// Background pre-warm of the spare hidden Home tab for instant new tabs.
    PrewarmTab,
    /// A spam burst of tab opens/closes went quiet: build the active tab's
    /// webview (it was deferred so the strip could keep up) and settle focus.
    Settle,
    /// The chrome document finished loading its script: push the first layout
    /// and reveal the window (it starts hidden so the cold WebView2 start
    /// never shows an empty frame).
    ChromeReady,
    /// Fallback: reveal the window if ChromeReady never arrived.
    EnsureShown,
    /// The user closed the find bar: give the keyboard back to the page
    /// (unless Fe Control still wants it).
    FindClosed,
    /// The Find-in-page strip opened (true) or closed (false): slide the
    /// content webviews down / back up by FINDBAR_H.
    FindBar(bool),
    /// Settings → "View changes": bring up Home and pop the full changelog.
    OpenWhatsNew,
    /// Ctrl+Shift+T — reopen the last closed tab
    ReopenClosed,
    TabSwitch(u64),
    /// drag-reorder from the tab strip: move tab <id> to index <to> (0-based)
    TabMove(u64, usize),
    TabClose(u64),
    Trimmed(u64),
    /// auto trim fired (Fe Control "Auto trim"): bytes freed
    AutoTrimmed(u64),
    /// periodic memory-saver tick
    MemCheck,
    /// history.tsv parsed + serialised on a worker: push it into the sheet
    /// (payload is the JSON the History page expects; at the 100k cap this
    /// string is ~15 MB, so it must never be built on the UI thread).
    HistoryData(String),
    /// downloads.tsv parsed (each row costs a file-exists stat) on a worker:
    /// same story, one push into the sheet.
    DownloadsData(String),
    /// a download started / finished (name = final file name in Downloads)
    Download {
        name: String,
        state: u8,
    },
}

/// The last few closed tabs, so Ctrl+Shift+T can bring them back.
struct ClosedTab {
    title: String,
    url: String,
    internal: String,
}

/// Display name for the "Tab closed - Undo" toast: the tab's title when it has
/// one, else the site's host, else the built-in name, else "New tab".
fn closed_tab_label(title: &str, url: &str, internal: &str) -> String {
    let t = title.trim();
    if !t.is_empty() && t != "about:blank" {
        return t.to_string();
    }
    if let Some(host) = host_of(url) {
        return host.into_owned();
    }
    match internal {
        "home" => "Home".to_string(),
        "" => "New tab".to_string(),
        other => other.to_string(),
    }
}

/// Script that slides the chrome layer's "Tab closed - Undo" toast in
/// (Some(label)) or dismisses it after a successful reopen (None).
fn closed_toast_js(label: Option<&str>) -> String {
    match label {
        Some(l) => format!(
            "window.ferrumTabClosed && window.ferrumTabClosed(\"{}\")",
            json_str(l)
        ),
        None => "window.ferrumTabClosed && window.ferrumTabClosed(null)".to_string(),
    }
}

struct Tab {
    id: u64,
    /// None = ghost tab: no engine process exists until you look at it.
    view: Option<Rc<WebView>>,
    title: String,
    url: String,
    /// last URL written to history.tsv from this tab (dedupes title updates)
    hist_url: String,
    is_home: bool,
    /// built-in page shown in this tab: "home", "history", "settings",
    /// "downloads" or ""
    internal: String,
    /// the built-in "can't reach this site" page is showing (the last web
    /// navigation failed): Reload / Try again retries `url` instead of
    /// reloading the offline document
    offline: bool,
    /// generation of the view in `view`: a failure event from a view that has
    /// since been replaced (built-in page rebuild) is stale and ignored
    view_gen: u64,
    /// page zoom factor relative to ZOOM_BASE (Ctrl+/-/0 and Ctrl+wheel) -
    /// survives ghosting, applied on materialize
    zoom: f64,
    /// when this tab was last the visible one (memory saver discards after idle)
    last_active: std::time::Instant,
    /// hidden pre-warmed Home tab waiting to be handed to the next new tab
    spare: bool,
    /// last visibility state pushed to the webview (skips redundant COM calls)
    shown: bool,
    /// last content-area size pushed to the webview (skips redundant COM calls)
    bounds: (u32, u32),
}

struct TabsState {
    tabs: Vec<Tab>,
    active: u64,
    next_id: u64,
    win: (u32, u32),
    modal_open: bool,
    closed: Vec<ClosedTab>,
    /// when a webview was last created or shown — spare pre-warm waits for the
    /// engine to go quiet first (creating a WebView right after another one was
    /// just brought up waited 200-800 ms for the browser process, vs ~45 ms).
    last_view_change: std::time::Instant,
}

type Shared<T> = Rc<RefCell<T>>;

/// Built-in pages (Settings / History / Downloads) live in one reusable
/// "sheet" webview that overlays the content area - like a sheet sliding over
/// the page. It is not a tab: the active tab, its tab-strip entry and its
/// webview stay right where they are, just hidden while the sheet is open.
struct SheetState {
    view: Option<Rc<WebView>>,
    open: bool,
    kind: String,
    /// last time the sheet was opened or closed (memory-saver grace period)
    last_used: std::time::Instant,
    /// when the sheet was most recently opened/switched: a second toggle
    /// request for the same kind arriving right after (a double-click on the
    /// opener) is ignored instead of closing what just opened
    opened_at: std::time::Instant,
    /// shell document loaded and listening for show/data calls
    ready: bool,
    /// data generations baked into / pushed to the pre-warmed shell iframes
    hist_gen: u64,
    /// a worker is currently parsing history.tsv for the shell (guards
    /// against stacking a second parse on top of a running one)
    hist_fetch: bool,
    dl_gen: u64,
    /// same guard for the downloads worker (its build stats up to 200 files)
    dl_fetch: bool,
    /// the worker payload for this shell has landed at least once: the first
    /// open of History / Downloads waits for it so the page appears complete
    /// instead of flashing its loading state (a short timeout releases it)
    hist_loaded: bool,
    dl_loaded: bool,
    set_gen: u64,
    /// last visibility / bounds pushed to the sheet webview
    shown: bool,
    bounds: (u32, u32),
    /// true once a sheet has actually been shown in the current shell. A shell
    /// that was only hover-prewarmed (never opened) is dropped quickly, so an
    /// unused prewarm never holds a hidden renderer for the full warm window.
    ever_shown: bool,
}

type SharedSheet = Rc<RefCell<SheetState>>;

/// Per-view creation context shared by every WebView we build: the init script
/// and the single WebView2 environment created by the chrome view.
struct ViewCtx {
    init: String,
    env: ICoreWebView2Environment,
}

fn close_sheet(sheet: &SharedSheet) {
    let mut sh = sheet.borrow_mut();
    if sh.open {
        sh.open = false;
        // the idle clock for dropping the hidden shell starts at close
        sh.last_used = std::time::Instant::now();
    }
}

/// Enter or leave borderless fullscreen: resize the window, run the chrome
/// transition, sync the restore/maximize glyph and show/hide the in-page
/// "Fullscreen · F11 to exit" toast on whichever view is visible.
/// F11, Esc and the top-bar maximize/restore button all funnel through here.
fn apply_fullscreen(
    window: &tao::window::Window,
    chrome: &WebView,
    tabs: &Shared<TabsState>,
    sheet: &SharedSheet,
    on: bool,
) {
    if on {
        window.set_fullscreen(Some(tao::window::Fullscreen::Borderless(None)));
    } else {
        window.set_fullscreen(None);
    }
    let fs = window.fullscreen().is_some();
    let _ = chrome.evaluate_script(&format!(
        "window.ferrumFullscreen && window.ferrumFullscreen({fs}); window.ferrumMax && window.ferrumMax({}, {fs})",
        window.is_maximized()
    ));
    // The toast lives inside the visible page (the sheet when one is open, else
    // the active tab) so it renders just under the chrome bar, above any
    // website content — the chrome layer itself sits behind the content webview.
    let target = {
        let sh = sheet.borrow();
        if sh.open {
            sh.view.clone()
        } else {
            drop(sh);
            active_view(tabs)
        }
    };
    if let Some(v) = target {
        let _ = v.evaluate_script(&format!("window.__feFsToast && window.__feFsToast({})", fs));
    }
}

/// Held for the lifetime of the process: the single-instance mutex handle.
struct InstanceGuard(HANDLE);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// One Ferrum at a time. WebView2 cannot bring up a second engine on the same
/// profile folder: launching again while the previous instance was still in
/// its closing engine-settle left a black window with no webview process at
/// all. The mutex stays held until the process exits; a second launch either
/// focuses the window that is already showing (then quits), or - when that
/// window is hidden because it is closing - waits for it to finish exiting and
/// then starts normally with a clean engine.
fn acquire_single_instance() -> InstanceGuard {
    use windows_sys::Win32::Foundation::{
        ERROR_ALREADY_EXISTS, GetLastError, WAIT_ABANDONED, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SetForegroundWindow,
        ShowWindow,
    };
    let name: Vec<u16> = "Local\\FerrumSingleInstance\0".encode_utf16().collect();
    // tao's top-level window class + our window title
    let class: Vec<u16> = "Window Class\0".encode_utf16().collect();
    let title: Vec<u16> = "Ferrum\0".encode_utf16().collect();
    unsafe {
        let m = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if m.is_null() {
            return InstanceGuard(m); // mutex unavailable: never block startup
        }
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return InstanceGuard(m);
        }
        // Another instance owns the mutex.
        let mut waited = 0u32;
        loop {
            let hwnd = FindWindowW(class.as_ptr(), title.as_ptr());
            if !hwnd.is_null() && IsWindowVisible(hwnd) != 0 {
                // Already running and on screen: bring it to the front and quit.
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                } else {
                    ShowWindow(hwnd, SW_SHOW);
                }
                SetForegroundWindow(hwnd);
                std::process::exit(0);
            }
            // Hidden / not yet shown: the previous instance is either starting
            // or in its closing flush. Wait for the mutex to be released.
            let r = WaitForSingleObject(m, 100);
            if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
                return InstanceGuard(m);
            }
            waited += 100;
            if waited >= 5000 {
                // A stuck previous instance: don't open another dead window.
                std::process::exit(0);
            }
        }
    }
}

fn main() -> wry::Result<()> {
    install_panic_log();
    // One Ferrum at a time: a second launch must never fight the first over the
    // WebView2 profile (that race used to leave a black window).
    let _instance = acquire_single_instance();
    // NOTE: no SetCurrentProcessExplicitAppUserModelID here — a custom AUMID
    // without a Start-menu shortcut made Task Manager's app-icon lookup fall
    // back to the generic page icon. Without it the shell uses the exe icon.
    // Branded WebView2 runtime copy sitting next to the exe ("wv2"): identical
    // files, except msedgewebview2.exe's FileDescription is patched to "Ferrum"
    // and its icon swapped to the Fe tile — so Task Manager lists every child
    // process as Ferrum with the Ferrum icon, like Chrome does.
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let wv2 = dir.join("wv2");
        if wv2.join("msedgewebview2.exe").exists() {
            unsafe { std::env::set_var("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", &wv2) };
        }
        // Disk saver: clear the big regenerable WebView2 caches at startup
        // (Cache was 113 MB, Code Cache 63 MB on this PC).
        clean_webview_caches(dir);
    }
    load_settings();
    load_version_seen();
    // history.tsv is owned end to end by one background writer (started
    // below): the UI thread only posts lines to it. At startup the writer
    // counts the file once and folds it down if a previous run left it over
    // the retention limit, so disk use stays bounded without a startup read
    // on the UI thread.
    start_history_writer();
    compact_downloads();
    // Warm the password vault (DPAPI decrypt + first-run Chrome CSV import)
    // on a worker thread: it overlaps window/webview setup and never blocks
    // launch on the UI thread.
    std::thread::spawn(|| {
        let _ = vault().len();
    });

    let event_loop: EventLoop<Msg> = EventLoopBuilder::<Msg>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let proxy_ch = proxy.clone();
    let proxy_mem = proxy.clone();

    // tao's with_window_icon only sets the SMALL icon; the taskbar button
    // uses the BIG icon → with_taskbar_icon (Windows extension trait).
    // Window geometry is remembered across runs (window.txt): the last normal
    // rect and whether the window was maximized. Saved values are physical
    // pixels; fit_window_geom() keeps them on an attached monitor so a
    // disconnected display can never leave the window off-screen.
    let monitors: Vec<(i32, i32, u32, u32)> = event_loop
        .available_monitors()
        .map(|m| {
            let p = m.position();
            let s = m.size();
            (p.x, p.y, s.width, s.height)
        })
        .collect();
    let sf = event_loop
        .primary_monitor()
        .map(|m| m.scale_factor())
        .unwrap_or(1.0);
    let (min_w, min_h) = ((720.0 * sf).round() as u32, (480.0 * sf).round() as u32);
    // default size: the familiar 1380x860 window, shrunk to fit a smaller display
    let mut def_w = (1380.0 * sf).round() as u32;
    let mut def_h = (860.0 * sf).round() as u32;
    if let Some(pm) = event_loop.primary_monitor() {
        let s = pm.size();
        def_w = def_w.min(s.width);
        def_h = def_h.min(s.height);
    }
    let saved_geom = window_geom_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| parse_window_geom(&t));
    let fitted: Option<((i32, i32, u32, u32), bool)> = saved_geom.and_then(|(x, y, w, h, max)| {
        fit_window_geom((x, y, w, h), &monitors, min_w, min_h).map(|r| (r, max))
    });

    let fe_icon = tao::window::Icon::from_rgba(ICON_RGBA.to_vec(), 32, 32).ok();
    let mut builder = tao::window::WindowBuilder::new()
        .with_title("Ferrum")
        .with_window_icon(fe_icon.clone())
        .with_taskbar_icon(fe_icon)
        .with_decorations(false)
        // start hidden: the engine takes ~600 ms to bring up the chrome UI,
        // and a visible window during that time is an empty frame. ChromeReady
        // (or the EnsureShown fallback) shows it the moment the UI has painted.
        .with_visible(false)
        .with_min_inner_size(tao::dpi::LogicalSize::new(720.0, 480.0));
    match fitted {
        Some(((x, y, w, h), max)) => {
            builder = builder
                .with_inner_size(tao::dpi::PhysicalSize::new(w, h))
                .with_position(tao::dpi::PhysicalPosition::new(x, y));
            // applied when the window is revealed (maximizing a hidden window
            // would show it before the chrome layer has painted)
            WIN_START_MAX.store(max, Ordering::Relaxed);
        }
        None => {
            // slightly wider default window (1400-class outer width, same height)
            builder = builder.with_inner_size(tao::dpi::PhysicalSize::new(def_w, def_h));
        }
    }
    let window = builder.build(&event_loop).expect("create window");
    remember_window_geom(&window);

    // DWM was cross-fading the window when it was hidden/closed: the dark
    // last frame lingered ~70 ms and then faded to whatever window sat behind
    // (~150 ms) - seen as "the browser turns white when it closes" whenever a
    // light window was behind. Force-disable DWM transitions on this window:
    // hiding it now vanishes immediately (verified by pixel sampling: dark ->
    // background in ~11 ms with no fade; plain windows without the attribute
    // faded ~190 ms).
    unsafe {
        let disable: i32 = 1;
        DwmSetWindowAttribute(
            window.hwnd() as _,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            &disable as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }

    let s = window.inner_size();
    let (w, h) = (s.width, s.height);

    // Settings -> Home glow is baked into the chrome layer at load so a saved
    // "off" starts straight in the ambient background (no first-second shader).
    // The saved sidebar shortcut order rides along so the rail paints in the
    // user's arrangement from the first frame.
    let rail_order = rail_order_json();
    let chrome_html = fill_template(
        include_str!("chrome.html"),
        &[
            (
                "SHADER_ALLOWED",
                if SETTING_SHADER.load(Ordering::Relaxed) {
                    "true"
                } else {
                    "false"
                },
            ),
            ("RAIL_ORDER", rail_order.as_str()),
            (
                "AUTOTRIM_WARN",
                if warn_flag_enabled("autotrim-warn.txt") {
                    "true"
                } else {
                    "false"
                },
            ),
            (
                "CPU_WARN",
                if warn_flag_enabled("cpu-warn.txt") {
                    "true"
                } else {
                    "false"
                },
            ),
        ],
    );
    // init script = update-popup data (window.__FE_UPDATE__) + page hooks
    let init = format!("{}\n{}", update_popup_script(), init_script());

    let chrome_slot: Shared<Option<Rc<WebView>>> = Rc::new(RefCell::new(None));
    let tabs: Shared<TabsState> = Rc::new(RefCell::new(TabsState {
        tabs: Vec::new(),
        active: 0,
        next_id: 1,
        win: (w, h),
        modal_open: false,
        closed: Vec::new(),
        last_view_change: std::time::Instant::now(),
    }));
    let sheet: SharedSheet = Rc::new(RefCell::new(SheetState {
        view: None,
        open: false,
        kind: String::new(),
        last_used: std::time::Instant::now(),
        opened_at: std::time::Instant::now(),
        ready: false,
        hist_gen: 0,
        hist_fetch: false,
        dl_gen: 0,
        dl_fetch: false,
        hist_loaded: false,
        dl_loaded: false,
        set_gen: 0,
        shown: false,
        bounds: (0, 0),
        ever_shown: false,
    }));

    // ---- Job Object: kill-children-on-exit + real CPU/RAM limiters ----
    // The handle stays open for the life of the process. KILL_ON_JOB_CLOSE
    // guards against crash orphans; a normal close disarms it first
    // (begin_close) so the engine can shut down gracefully instead.
    let mut job_armed = false;
    let job: Rc<HANDLE> = {
        let j = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if !j.is_null() {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = unsafe {
                SetInformationJobObject(
                    j,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            } == 1;
            job_armed =
                configured && unsafe { AssignProcessToJobObject(j, GetCurrentProcess()) } == 1;
            Rc::new(j)
        } else {
            Rc::new(std::ptr::null_mut())
        }
    };
    let job_ok = std::sync::Arc::new(AtomicBool::new(job_armed));

    // ---------------- chrome webview (toolbar + tab strip + rail) -------
    let ch_slot = chrome_slot.clone();
    let tabs_ch = tabs.clone();
    let sheet_ch = sheet.clone();
    let job_ch = job.clone();
    let chrome: Rc<WebView> = Rc::new(
        WebViewBuilder::new()
            .with_bounds(Rect {
                position: PhysicalPosition::new(0.0, 0.0).into(),
                size: PhysicalSize::new(w, h).into(),
            })
            .with_html(chrome_html)
            .with_transparent(true)
            .with_background_color(PAGE_BG)
            .with_additional_browser_args(browser_args())
            .with_ipc_handler(move |request: Request<String>| {
                let body = request.body().clone();
                let chrome = ch_slot.borrow().clone();
                if let Some((cmd, arg)) = body.split_once('|') {
                    match cmd {
                        // open in a NEW visible tab (rail buttons, YouTube)
                        "newnav" => {
                            let id = new_ghost_tab(
                                &tabs_ch,
                                if arg.is_empty() { None } else { Some(arg) },
                            );
                            let _ = proxy_ch.send_event(Msg::TabSwitch(id)).map_err(|_| ());
                        }
                        // Built-in pages (Settings / History / Downloads) are
                        // a sheet over the content area - not tabs; the same
                        // opener toggles its sheet closed.
                        "open" | "sheet" => {
                            if arg == "prewarm" {
                                let _ = proxy_ch.send_event(Msg::SheetPrewarm);
                            } else if matches!(arg, "settings" | "history" | "downloads" | "close")
                            {
                                let _ = proxy_ch.send_event(Msg::Sheet(arg.to_string()));
                            }
                        }
                        // version chip in Fe Control -> show the What's-new screen
                        "whatsnew" => {
                            let _ = proxy_ch.send_event(Msg::OpenWhatsNew);
                        }
                        // sidebar pencil edit mode: remember the shortcut order
                        "railorder" => save_rail_order(arg),
                        // "Don't show this warning again" ticks on the CPU / Auto trim prompts
                        "atwarn" => dismiss_warn("autotrim-warn.txt"),
                        "cpuwarn" => dismiss_warn("cpu-warn.txt"),
                        "nav" => {
                            if sheet_ch.borrow().open {
                                // typing a URL / Home while a sheet is open: close
                                // the sheet and go there in the active tab
                                let _ = proxy_ch.send_event(Msg::SheetNav(arg.to_string()));
                            } else {
                                if let Some(c) = &chrome {
                                    reset_find(c, &tabs_ch, &sheet_ch);
                                }
                                if matches!(arg, "home" | "history" | "settings" | "downloads") {
                                    // built-in page: rebuilt webview (see Msg::NavInternal)
                                    let _ = proxy_ch.send_event(Msg::NavInternal(arg.to_string()));
                                } else {
                                    nav_active(&tabs_ch, arg, chrome.as_deref(), &sheet_ch);
                                    // hand the keyboard back to the page (address bar Enter / Home button)
                                    if let Some(c) = &chrome {
                                        focus_visible(c, &tabs_ch, &sheet_ch);
                                    }
                                }
                            }
                        }
                        "back" => {
                            if sheet_ch.borrow().open {
                                let _ = proxy_ch.send_event(Msg::Sheet("close".to_string()));
                            } else {
                                if let Some(c) = &chrome {
                                    reset_find(c, &tabs_ch, &sheet_ch);
                                }
                                with_active(&tabs_ch, |v| {
                                    let _ = v.go_back();
                                });
                                if let Some(c) = &chrome {
                                    focus_visible(c, &tabs_ch, &sheet_ch);
                                }
                            }
                        }
                        "forward" => {
                            if !sheet_ch.borrow().open {
                                if let Some(c) = &chrome {
                                    reset_find(c, &tabs_ch, &sheet_ch);
                                }
                                with_active(&tabs_ch, |v| {
                                    let _ = v.go_forward();
                                });
                                if let Some(c) = &chrome {
                                    focus_visible(c, &tabs_ch, &sheet_ch);
                                }
                            }
                        }
                        "reload" => {
                            if sheet_ch.borrow().open {
                                let _ = proxy_ch.send_event(Msg::SheetReload);
                            } else {
                                if let Some(c) = &chrome {
                                    reset_find(c, &tabs_ch, &sheet_ch);
                                }
                                reload_active(&tabs_ch, chrome.as_deref());
                            }
                        }
                        // Stop button (same spot as Reload while the active
                        // page is still loading)
                        "stop" => {
                            if !sheet_ch.borrow().open {
                                with_active(&tabs_ch, |v| {
                                    // Native Stop aborts the pending navigation
                                    // itself. window.stop() only halted the old
                                    // document: a slow response still committed
                                    // an empty page later, whose load|1 re-lit
                                    // the bead/Stop button with no load|0 to
                                    // clear it (stuck until the 15 s watchdog).
                                    if !unsafe { stop_webview(v) } {
                                        let _ = v
                                            .evaluate_script("try { window.stop(); } catch (e) {}");
                                    }
                                });
                            }
                        }
                        // Find bar (chrome layer) drives the visible page's
                        // highlighter - the sheet when it is open, else the tab
                        "find" => {
                            let view = {
                                let sh = sheet_ch.borrow();
                                if sh.open {
                                    sh.view.clone()
                                } else {
                                    drop(sh);
                                    active_view(&tabs_ch)
                                }
                            };
                            if let Some(v) = view {
                                if arg == "close" {
                                    let _ = v.evaluate_script(
                                        "window.__feFind && window.__feFind(\"\", 0)",
                                    );
                                } else if let Some((d, q)) = arg.split_once('\t') {
                                    let dir = d.parse::<i32>().unwrap_or(1);
                                    let _ = v.evaluate_script(&format!(
                                        "window.__feFind && window.__feFind(\"{}\", {})",
                                        json_str(q),
                                        if dir < 0 {
                                            -1
                                        } else if dir > 0 {
                                            1
                                        } else {
                                            0
                                        }
                                    ));
                                }
                            }
                            if arg == "close" {
                                // closing the find bar hands the keyboard back to the page
                                let _ = proxy_ch.send_event(Msg::FindClosed);
                            }
                        }
                        // dedicated find strip opened / closed: slide the page down / back
                        "findbar" => {
                            let _ = proxy_ch.send_event(Msg::FindBar(arg == "1"));
                        }
                        // Page zoom: per-tab factor in 10% steps around the
                        // ZOOM_BASE default (ignored while a built-in sheet
                        // covers the page)
                        "zoom" if sheet_ch.borrow().open => {}
                        "zoom" => zoom_active(&tabs_ch, chrome.as_deref(), arg),
                        // Star in the address bar: toggle bookmark for the active tab
                        "bookmark" => toggle_bookmark_active(&tabs_ch, chrome.as_deref()),
                        "tab" => {
                            let res: Result<(), ()> = if arg == "prewarm" {
                                // hover / focus intent on the + button: build the
                                // spare Home tab now so the click is instant
                                proxy_ch.send_event(Msg::PrewarmTab).map_err(|_| ())
                            } else if arg == "new" {
                                proxy_ch.send_event(Msg::TabNew).map_err(|_| ())
                            } else if arg == "reopen" {
                                proxy_ch.send_event(Msg::ReopenClosed).map_err(|_| ())
                            } else if arg == "duplicate" {
                                // Ctrl+Shift+D - same page in a fresh tab (web URL or Home)
                                duplicate_active(&tabs_ch, &proxy_ch);
                                Ok(())
                            } else if let Some((what, val)) = arg.split_once(':') {
                                let msg = match what {
                                    "switch" => val.parse::<u64>().ok().map(Msg::TabSwitch),
                                    "close" => val.parse::<u64>().ok().map(Msg::TabClose),
                                    "move" => val.split_once(':').and_then(|(id, to)| {
                                        Some(Msg::TabMove(
                                            id.parse::<u64>().ok()?,
                                            to.parse::<usize>().ok()?,
                                        ))
                                    }),
                                    _ => None,
                                };
                                match msg {
                                    Some(m) => proxy_ch.send_event(m).map_err(|_| ()),
                                    None => Ok(()),
                                }
                            } else {
                                Ok(())
                            };
                            let _ = res;
                        }
                        "win" => {
                            let _ = match arg {
                                "min" => proxy_ch.send_event(Msg::WinMin),
                                "max" => proxy_ch.send_event(Msg::WinMax),
                                "close" => proxy_ch.send_event(Msg::WinClose),
                                "fullscreen" => proxy_ch.send_event(Msg::Fullscreen),
                                "drag" => proxy_ch.send_event(Msg::Drag),
                                "panel1" => proxy_ch.send_event(Msg::Panel(true)),
                                "panel0" => proxy_ch.send_event(Msg::Panel(false)),
                                "modal1" => proxy_ch.send_event(Msg::Modal(true)),
                                "modal0" => proxy_ch.send_event(Msg::Modal(false)),
                                _ => Ok(()),
                            };
                        }
                        // first printable key typed while keyboard focus was still
                        // parked on the chrome layer (fresh tab) -> give it to the
                        // Home search box and move keyboard focus into Home
                        "home" => {
                            if let Some(ch) = arg.strip_prefix("type:")
                                && let Some(v) = active_view(&tabs_ch)
                            {
                                let _ = v.focus();
                                let _ = v.evaluate_script(&format!(
                                    "window.__feHomeKey && window.__feHomeKey(\"{}\")",
                                    js_str(ch)
                                ));
                            }
                        }
                        // chrome page finished loading: sync tab strip, address bar,
                        // sheet hint and Home/web mode right away
                        "ready" => {
                            let _ = proxy_ch.send_event(Msg::ChromeReady);
                        }
                        // feature switches (Fe Control panel + Settings page)
                        "set" => {
                            handle_set(arg);
                            // keep an open Settings sheet in sync with the panel
                            broadcast_setting(&sheet_ch);
                            // search engine changed: live-update open Home tabs + address bar
                            if arg.starts_with("engine:") {
                                broadcast_engine(&tabs_ch);
                            }
                        }
                        "stats" if arg == "trim" => {
                            // trim on a worker thread: EmptyWorkingSet over the whole
                            // tree can take a moment and must never stall the UI loop
                            let p = proxy_ch.clone();
                            std::thread::spawn(move || {
                                let freed = trim_tree();
                                let _ = p.send_event(Msg::Trimmed(freed));
                            });
                        }
                        "limit" => {
                            if let Some((what, val)) = arg.split_once(':') {
                                match what {
                                    "cpu" => {
                                        let ok = if val == "off" {
                                            set_cpu_limit(*job_ch, None)
                                        } else if let Ok(p) = val.parse::<u32>() {
                                            set_cpu_limit(*job_ch, Some(p))
                                        } else {
                                            true
                                        };
                                        JOB_LIMIT_OK.store(ok, Ordering::Relaxed);
                                    }
                                    "ram" => {
                                        let ok = if val == "off" {
                                            set_ram_limit(*job_ch, None)
                                        } else if let Ok(mb) = val.parse::<u64>() {
                                            set_ram_limit(*job_ch, Some(mb))
                                        } else {
                                            true
                                        };
                                        JOB_LIMIT_OK.store(ok, Ordering::Relaxed);
                                    }
                                    "autotrim" => {
                                        // "off" = 0, otherwise the limit in MB
                                        // (the delay itself lives in the stats
                                        // tick handler, see AUTO_TRIM_DELAY_MS)
                                        let mb = val.parse::<u64>().unwrap_or(0);
                                        AUTO_TRIM_MB.store(mb, Ordering::Relaxed);
                                    }
                                    "atdelay" => {
                                        // auto trim delay in milliseconds
                                        let ms = val.parse::<u64>().unwrap_or(100);
                                        AUTO_TRIM_DELAY_MS.store(ms, Ordering::Relaxed);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            })
            .build_as_child(&window)?,
    );
    // the chrome layer is Ferrum's own UI: never show WebView2's Edge menu
    // ("Save image as" / "Copy image" on icons) over it
    set_default_context_menus(&chrome, false);
    *chrome_slot.borrow_mut() = Some(chrome.clone());
    // Share the chrome webview's WebView2 environment with every other view:
    // each `WebViewBuilder` used to spin up its own environment (extra IPC +
    // browser-side setup on every tab / sheet / spare creation). One shared
    // environment makes new views attach to the already-warm engine.
    let wv_env: ICoreWebView2Environment = chrome.environment();
    let view_ctx = ViewCtx { init, env: wv_env };

    // ---------------- first tab ------------------------------------------
    // Reopens last session's tabs as ghost tabs (only the active one gets a
    // webview now) — or a single fresh Home tab.
    let proxy_run = proxy.clone();
    let first = restore_session_or_home(&tabs);
    materialize_tab(
        &window,
        &tabs,
        &chrome_slot,
        &view_ctx,
        first,
        &proxy,
        &sheet,
    );
    layout_tabs(&tabs, &chrome, w, h, false, &sheet);
    // The Settings/History/Downloads shell is created lazily on first open (and
    // only kept warm briefly after closing) so no hidden webview runs at startup.
    let proxy_pt = proxy.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1600));
        let _ = proxy_pt.send_event(Msg::PrewarmTab);
    });
    // reveal-the-window fallback if the chrome layer never signals ready
    let proxy_show = proxy.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2600));
        let _ = proxy_show.send_event(Msg::EnsureShown);
    });

    // ---------------- stats thread (1 Hz) --------------------------------
    let job_ok_th = job_ok.clone();
    std::thread::spawn(move || {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get() as f64)
            .unwrap_or(8.0);
        // Tree pids come from one NtQuerySystemInformation call per tick and
        // every process handle is opened once for RAM + CPU; the private
        // working set comes from the same handle (no PDH wildcard arrays).
        let mut last_cpu = tree_totals(&tree_pids()).3;
        let mut last_t = std::time::Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let pids = tree_pids();
            let (ws, priv_total, priv_ws, cpu_now) = tree_totals(&pids);
            let now_t = std::time::Instant::now();
            let elapsed = now_t.duration_since(last_t).as_secs_f64().max(0.001);
            let pct = (((cpu_now - last_cpu) / (elapsed * cores)) * 100.0).max(0.0);
            last_cpu = cpu_now;
            last_t = now_t;

            let procs = pids.len() as u32;
            // Task Manager's "Memory" number: private working set (plain WS
            // sums count shared DLL pages once per process - that's why the
            // pill read ~2x what Task Manager showed). Fall back to plain WS
            // if the EX2 counter is unavailable.
            let ram = if priv_ws > 0 { priv_ws } else { ws };
            // publish the tree totals for the ghost-tab / memory-saver sweep
            TREE_WS.store(ws, Ordering::Relaxed);
            TREE_PRIVATE.store(priv_total, Ordering::Relaxed);
            let shell = self_ws();
            if proxy
                .send_event(Msg::Stats {
                    cpu: pct,
                    ram,
                    priv_total,
                    shell,
                    procs,
                    job: job_ok_th.load(Ordering::Relaxed) && JOB_LIMIT_OK.load(Ordering::Relaxed),
                })
                .is_err()
            {
                break;
            }
        }
    });

    // ---------------- ghost-tab / memory-saver tick (every MEMCHECK_EVERY s) ----------
    {
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(MEMCHECK_EVERY));
                if proxy_mem.send_event(Msg::MemCheck).is_err() {
                    break;
                }
            }
        });
    }

    // ---------------- instant Auto trim loop (0 s mode) -------------------
    // When Auto trim's delay is 0 ("Instant"), check the tree's memory every
    // 100 ms and drop working sets whenever it is above the limit - keeps RAM
    // pinned just under the line without waiting for the 1 Hz meter tick.
    // Idles cheaply (one atomic load per tick) whenever the mode is off.
    start_instant_trim_loop();

    let panel_open = Rc::new(std::cell::Cell::new(false));
    let tab_pool_pending = Rc::new(std::cell::Cell::new(false));
    // spam-burst bookkeeping: when the last open/close happened, whether a
    // settle timer is armed, and whether the eventual build should hand focus
    // to the page (close burst) or leave it on the chrome layer (open burst)
    let last_burst: Rc<std::cell::Cell<Option<std::time::Instant>>> =
        Rc::new(std::cell::Cell::new(None));
    let settle_pending = Rc::new(std::cell::Cell::new(false));
    let settle_focus_page = Rc::new(std::cell::Cell::new(true));
    let last_trim: Rc<std::cell::Cell<Option<std::time::Instant>>> =
        Rc::new(std::cell::Cell::new(None));
    // auto trim: when the RAM reading was first seen above the Auto trim
    // limit (the chosen delay starts here; None = currently below the limit)
    let auto_trim_since: Rc<std::cell::Cell<Option<std::time::Instant>>> =
        Rc::new(std::cell::Cell::new(None));
    // last (maximized, fullscreen) pair sent to the chrome glyph
    let last_max: Rc<std::cell::Cell<Option<(bool, bool)>>> = Rc::new(std::cell::Cell::new(None));
    let tabs_run = tabs.clone();
    let sheet_run = sheet.clone();
    let chrome_run = chrome.clone();
    let chrome_slot_run = chrome_slot.clone();
    let job_run = job.clone();
    let last_burst_run = last_burst.clone();
    let settle_pending_run = settle_pending.clone();
    let settle_focus_page_run = settle_focus_page.clone();
    let auto_trim_since_run = auto_trim_since.clone();
    // last foreground state reported by the 1 Hz stats tick
    let mut prev_fg = true;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        // One bad event must never take the whole browser down: a panic is
        // logged (install_panic_log) and the loop keeps running.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match event {
            Event::UserEvent(Msg::Stats { cpu, ram, priv_total, shell, procs, job }) => {
                // REAL focus state from the OS foreground window (tao's Focused
                // event flips false when focus moves into a child webview, which
                // made the trim loop and shader pause run while browsing).
                let fg = is_foreground(window.hwnd());
                if fg != prev_fg {
                    prev_fg = fg;
                    if !fg {
                        // window went to the background: sweep shortly so inactive
                        // tabs turn back into ghosts within ~GHOST_BG_IDLE seconds
                        let p = proxy_run.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(2300));
                            let _ = p.send_event(Msg::MemCheck);
                        });
                    } else {
                        // back in Ferrum: quietly re-warm the spare Home tab
                        let p = proxy_run.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(350));
                            let _ = p.send_event(Msg::PrewarmTab);
                        });
                    }
                }
                // ---- Auto trim: RAM above the limit for the chosen delay -> trim ----
                // (the limit and delay are set from Fe Control's Auto trim
                // limiter; the reading is the same private working set the RAM
                // meter shows. Delay 0 = Instant mode: its own 100 ms loop below
                // handles that, so only the 1 s+ modes run on this tick. A delay
                // of 0.1 s fires on the first over-limit reading.)
                {
                    let limit_mb = AUTO_TRIM_MB.load(Ordering::Relaxed);
                    let delay_ms = AUTO_TRIM_DELAY_MS.load(Ordering::Relaxed);
                    let over = limit_mb > 0 && ram > limit_mb * 1024 * 1024;
                    if delay_ms == 0 {
                        // Instant mode: the 100 ms loop trims while this meter
                        // reading says over; publish it and bump the generation
                        INSTANT_TRIM_OVER.store(
                            if over { limit_mb * 1024 * 1024 } else { 0 },
                            Ordering::Relaxed,
                        );
                        INSTANT_TRIM_GEN.fetch_add(1, Ordering::Relaxed);
                        auto_trim_since_run.set(None);
                    } else {
                        // any other mode (or Instant switched off): the fast loop
                        // must stay idle
                        INSTANT_TRIM_OVER.store(0, Ordering::Relaxed);
                        if over {
                            let due = if delay_ms <= 1000 {
                                true
                            } else {
                                match auto_trim_since_run.get() {
                                    Some(t) => t.elapsed() >= Duration::from_millis(delay_ms),
                                    None => {
                                        auto_trim_since_run.set(Some(std::time::Instant::now()));
                                        false
                                    }
                                }
                            };
                            if due {
                                // re-arm: the next auto trim waits the chosen delay
                                auto_trim_since_run.set(Some(std::time::Instant::now()));
                                let p = proxy_run.clone();
                                std::thread::spawn(move || {
                                    let freed = trim_tree();
                                    let _ = p.send_event(Msg::AutoTrimmed(freed));
                                });
                            }
                        } else if auto_trim_since_run.get().is_some() {
                            auto_trim_since_run.set(None);
                        }
                    }
                }
                // one WebView2 evaluate per tick instead of three: the chrome
                // layer's ferrumTick() fans out to stats + RAM pill + focus.
                let set = settings_snapshot();
                let stats = format!(
                    "{{\"cpu\":{:.2},\"ram\":{},\"priv\":{},\"shell\":{},\"procs\":{},\"job\":{},\"vault\":{},\"autofill\":{},\"history\":{},\"engine\":{},\"ver\":\"{}\",\"shader\":{}}}",
                    cpu,
                    ram,
                    priv_total,
                    shell,
                    procs,
                    job,
                    vault().len(),
                    set.autofill,
                    set.history,
                    set.engine,
                    APP_VERSION,
                    set.shader
                );
                let _ = chrome_run.evaluate_script(&format!(
                    "window.ferrumTick && window.ferrumTick({}, {})",
                    stats, fg
                ));
            }
            Event::UserEvent(Msg::Trimmed(freed)) => {
                let _ = chrome_run.evaluate_script(&format!(
                    "window.ferrumTrim && window.ferrumTrim({})",
                    freed
                ));
            }
            Event::UserEvent(Msg::AutoTrimmed(freed)) => {
                let _ = chrome_run.evaluate_script(&format!(
                    "window.ferrumAutoTrim && window.ferrumAutoTrim({})",
                    freed
                ));
            }
            Event::UserEvent(Msg::WinMin) => window.set_minimized(true),
            Event::UserEvent(Msg::WinMax) => {
                if window.fullscreen().is_some() {
                    // in fullscreen the maximize/restore button leaves fullscreen
                    // (exactly like F11 / Esc), restoring the previous window size
                    apply_fullscreen(&window, &chrome_run, &tabs_run, &sheet_run, false);
                    last_max.set(Some((window.is_maximized(), false)));
                } else {
                    let m = !window.is_maximized();
                    window.set_maximized(m);
                    last_max.set(Some((m, false)));
                    let _ = chrome_run.evaluate_script(&format!(
                        "window.ferrumMax && window.ferrumMax({}, false)",
                        m
                    ));
                }
            }
            Event::UserEvent(Msg::Fullscreen) => {
                let on = window.fullscreen().is_none();
                apply_fullscreen(&window, &chrome_run, &tabs_run, &sheet_run, on);
                last_max.set(Some((window.is_maximized(), window.fullscreen().is_some())));
            }
            Event::UserEvent(Msg::WinClose) => {
                // flush now: the debounced writer could still be sleeping when
                // the engine settles and the process exits (losing the last tabs)
                flush_session(&tabs_run);
                begin_close(&window, &tabs_run, &sheet_run, &chrome_slot_run, &job_run);
            }
            Event::UserEvent(Msg::Relaunch) => {
                // Settings -> Relaunch Ferrum: close gracefully (window hidden
                // first), then start a fresh process. The new instance waits on
                // the single-instance mutex until this one exits, so startup
                // options (GPU acceleration, etc.) are re-read cleanly.
                flush_session(&tabs_run);
                begin_close(&window, &tabs_run, &sheet_run, &chrome_slot_run, &job_run);
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).spawn();
                }
            }
            Event::UserEvent(Msg::Drag) => {
                let _ = window.drag_window();
            }
            Event::UserEvent(Msg::ChromeReady) => {
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                // first paint is ready: reveal the window (hidden since creation
                // so nothing empty is ever shown) and hand it keyboard focus
                if !window.is_visible() && !CLOSING_DOWN.load(Ordering::Relaxed) {
                    reveal_window(&window);
                }
            }
            Event::UserEvent(Msg::EnsureShown) => {
                // safety net: if the chrome layer never reports ready, show the
                // window anyway instead of leaving the app invisible
                if !window.is_visible() && !CLOSING_DOWN.load(Ordering::Relaxed) {
                    reveal_window(&window);
                }
            }
            Event::UserEvent(Msg::Panel(open)) => {
                panel_open.set(open);
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, open, &sheet_run);
                // closing Fe Control returns the keyboard to the visible page
                if !open {
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
            }
            Event::UserEvent(Msg::FindClosed) => {
                // Fe Control is a chrome-layer overlay: keep the keyboard on it
                if !panel_open.get() {
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
            }
            Event::UserEvent(Msg::FindBar(on)) => {
                // Find strip opened/closed: give it its own row by sliding the
                // page / sheet webviews down FINDBAR_H (bounds only, no JS churn).
                if FIND_BAR_OPEN.swap(on, Ordering::Relaxed) != on {
                    let s = window.inner_size();
                    resize_layout(&tabs_run, &sheet_run, s.width, s.height, panel_open.get());
                }
            }
            Event::UserEvent(Msg::Modal(open)) => {
                // modal lives in the chrome webview (behind the content webview):
                // hide the page while it's open so the modal is really on top.
                // The page is hidden first; only then does the chrome layer
                // fade the dialog in (ferrumModalShown) - otherwise the dialog
                // fades in over the page (it is visible through the
                // transparent Home page) and when closing the page reappears
                // before the fade-out finished.
                tabs_run.borrow_mut().modal_open = open;
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                if open {
                    let _ = chrome_run.evaluate_script(
                        "window.ferrumModalShown && window.ferrumModalShown()",
                    );
                }
            }
            Event::UserEvent(Msg::SheetPrewarm) => {
                // Hover / keyboard-focus intent on a sheet opener (Fe cell,
                // Downloads chip): build the hidden shell now so the click
                // opens an already-loaded shell instead of paying the cold
                // ~340 ms WebView creation on click. No-op when the shell
                // already exists or is open; an unused prewarm is dropped
                // quickly by the memory-saver sweep (SHEET_PREWARM_IDLE).
                let need = {
                    let sh = sheet_run.borrow();
                    sh.view.is_none() && !sh.open
                };
                if need {
                    let _ = ensure_sheet_view(
                        &window,
                        &tabs_run,
                        &chrome_slot_run,
                        &sheet_run,
                        &view_ctx,
                        &proxy_run,
                    );
                }
            }
            Event::UserEvent(Msg::Sheet(kind)) => {
                // Built-in pages (Settings / History / Downloads) are a sheet
                // over the content area - not a tab. All three live pre-loaded
                // inside one shell document; opening one only shows its iframe
                // and replays its entrance animation (no navigation / WebView
                // creation on click). The same kind toggles closed.
                let (was_open, was_kind, just_opened) = {
                    let sh = sheet_run.borrow();
                    (
                        sh.open,
                        sh.kind.clone(),
                        sh.opened_at.elapsed() < Duration::from_millis(260),
                    )
                };
                // A double-click on an opener delivers the same request twice:
                // never let the second half close the sheet that just opened.
                let ignored = was_open && was_kind == kind && just_opened;
                if !ignored {
                    if kind == "close" || (was_open && was_kind == kind) {
                        if was_open {
                            {
                                let mut sh = sheet_run.borrow_mut();
                                sh.open = false;
                                sh.last_used = std::time::Instant::now();
                            }
                            reset_find(&chrome_run, &tabs_run, &sheet_run);
                        }
                        // closing the sheet must never land on a blank content
                        // area: if the active tab is a ghost (no webview), build it
                        let active = tabs_run.borrow().active;
                        let need_build = tabs_run
                            .borrow()
                            .tabs
                            .iter()
                            .find(|t| t.id == active)
                            .is_some_and(|t| t.view.is_none());
                        if need_build {
                            materialize_tab(
                                &window,
                                &tabs_run,
                                &chrome_slot_run,
                                &view_ctx,
                                active,
                                &proxy_run,
                                &sheet_run,
                            );
                        }
                    } else if matches!(kind.as_str(), "settings" | "history" | "downloads")
                        && let Some(view) = ensure_sheet_view(
                            &window,
                            &tabs_run,
                            &chrome_slot_run,
                            &sheet_run,
                            &view_ctx,
                            &proxy_run,
                        )
                    {
                        let ready = {
                            let mut sh = sheet_run.borrow_mut();
                            sh.open = true;
                            sh.kind = kind.clone();
                            sh.opened_at = std::time::Instant::now();
                            sh.last_used = std::time::Instant::now();
                            sh.ever_shown = true;
                            sh.ready
                        };
                        reset_find(&chrome_run, &tabs_run, &sheet_run);
                        if ready {
                            show_sheet_view(&view, &sheet_run, &kind, false, &proxy_run);
                            // History / Downloads wait for their worker payload
                            // before the sheet is revealed; never wait forever
                            if matches!(kind.as_str(), "history" | "downloads") {
                                let p = proxy_run.clone();
                                std::thread::spawn(move || {
                                    std::thread::sleep(Duration::from_millis(650));
                                    let _ = p.send_event(Msg::SheetReveal);
                                });
                            }
                        }
                    }
                }
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                focus_visible(&chrome_run, &tabs_run, &sheet_run);
            }
            Event::UserEvent(Msg::SheetReady) => {
                // the shell document has run its script: __feSheetHistory &
                // friends exist now, so the initial prefetch can finally be
                // trusted to land (an evaluate before this moment would be
                // silently dropped into a blank document). Both data pushes
                // run on a worker: the shell itself embeds empty placeholders.
                // A shell that was only hover-prewarmed and is NOT being shown
                // stops here: no worker parse or 15 MB evaluate until opened
                // (show_sheet_view starts the same fetch for the chosen page).
                if !sheet_run.borrow().open {
                    return;
                }
                let (need_hist, need_dl) = {
                    let mut sh = sheet_run.borrow_mut();
                    let h = !sh.hist_fetch;
                    let d = !sh.dl_fetch;
                    if h {
                        sh.hist_fetch = true;
                    }
                    if d {
                        sh.dl_fetch = true;
                    }
                    (h, d)
                };
                if need_hist || need_dl {
                    let p = proxy_run.clone();
                    std::thread::spawn(move || {
                        if need_hist {
                            let (data, _) = history_data();
                            let _ = p.send_event(Msg::HistoryData(data));
                        }
                        if need_dl {
                            let (data, _) = downloads_data();
                            let _ = p.send_event(Msg::DownloadsData(data));
                        }
                    });
                    // reveal-safety timer: if a worker is slow the open sheet
                    // is released with its loading state after 650 ms
                    let p_timeout = proxy_run.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(650));
                        let _ = p_timeout.send_event(Msg::SheetReveal);
                    });
                }
                let (open, kind, view) = {
                    let sh = sheet_run.borrow();
                    (sh.open, sh.kind.clone(), sh.view.clone())
                };
                if open
                    && let Some(v) = view
                    && matches!(kind.as_str(), "settings" | "history" | "downloads")
                {
                    show_sheet_view(&v, &sheet_run, &kind, false, &proxy_run);
                    // the shell just became ready while the sheet was already
                    // requested: reveal it now (layout gating waits for ready)
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
            }
            Event::UserEvent(Msg::HistoryData(data)) => {
                // history.tsv parsed + serialised on a worker: hand it to the
                // shell, which applies it to the History iframe whether that
                // iframe is live or still loading.
                let view = sheet_run.borrow().view.clone();
                if let Some(v) = view {
                    let _ = v.evaluate_script(&format!(
                        "window.__feSheetHistory && window.__feSheetHistory({});",
                        data
                    ));
                }
                let reveal = {
                    let mut sh = sheet_run.borrow_mut();
                    sh.hist_gen = HISTORY_GEN.load(Ordering::Relaxed);
                    sh.hist_fetch = false;
                    sh.hist_loaded = true;
                    sh.open && !sh.shown
                };
                if reveal {
                    // first-open reveal gate just opened: show the sheet now
                    // that its History page has real rows
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
            }
            Event::UserEvent(Msg::DownloadsData(data)) => {
                // worker-built downloads payload: hand it to the shell, which
                // applies it to the Downloads iframe whether that iframe is
                // live or still loading
                let view = sheet_run.borrow().view.clone();
                if let Some(v) = view {
                    let _ = v.evaluate_script(&format!(
                        "window.__feSheetDownloads && window.__feSheetDownloads({});",
                        data
                    ));
                }
                let reveal = {
                    let mut sh = sheet_run.borrow_mut();
                    sh.dl_gen = DOWNLOADS_GEN.load(Ordering::Relaxed);
                    sh.dl_fetch = false;
                    sh.dl_loaded = true;
                    sh.open && !sh.shown
                };
                if reveal {
                    // first-open reveal gate just opened: show the sheet now
                    // that its Downloads page has real rows
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
            }
            Event::UserEvent(Msg::SheetReveal) => {
                // safety: a slow data worker must not keep the sheet hidden -
                // after the grace period release the gate so it shows with the
                // page's own loading state
                let release = {
                    let mut sh = sheet_run.borrow_mut();
                    let waiting = sh.open
                        && sh.ready
                        && !sh.shown
                        && match sh.kind.as_str() {
                            "history" => !sh.hist_loaded,
                            "downloads" => !sh.dl_loaded,
                            _ => false,
                        };
                    if waiting {
                        sh.hist_loaded = true;
                        sh.dl_loaded = true;
                    }
                    waiting
                };
                if release {
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
            }
            Event::UserEvent(Msg::NavInternal(kind)) => {
                // Built-in page navigation from the chrome (Home button,
                // address bar "home"/"history"/...). If the active tab was a
                // website, drop its webview and build a fresh one for the
                // built-in page: load_html on the site's own webview left the
                // site's renderer alive for several seconds (Chromium keeps
                // the previous page's process around), which looked like the
                // page kept running in the background after pressing Home.
                // Built-in pages themselves live in tiny about:blank
                // documents - switching between them can reuse the view.
                let active = tabs_run.borrow().active;
                let (web_view, has_view) = {
                    let ts = tabs_run.borrow();
                    match ts.tabs.iter().find(|t| t.id == active) {
                        Some(t) => (t.internal.is_empty() && t.view.is_some(), t.view.is_some()),
                        None => (false, false),
                    }
                };
                apply_internal_state(&tabs_run, active, &kind);
                if web_view || !has_view {
                    if let Some(t) = tabs_run.borrow_mut().tabs.iter_mut().find(|t| t.id == active) {
                        t.view = None; // the site's renderer exits now
                    }
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, active, &proxy_run, &sheet_run);
                } else if let Some(v) = active_view(&tabs_run)
                    && let Some(html) = internal_page_html(&kind)
                {
                    apply_view_surface(&v, if kind == "home" { "home" } else { "" });
                    let _ = v.load_html(&html);
                }
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                focus_visible(&chrome_run, &tabs_run, &sheet_run);
            }
            Event::UserEvent(Msg::NavFailed {
                id,
                view_gen,
                url,
                status,
            }) => {
                // A web navigation failed (refused, DNS, timeout, ...). Show
                // Ferrum's offline page in the tab instead of WebView2's default
                // error document, and give the tab the real address + title now
                // (the error document never reports either, which left the tab
                // labelled with the previous page and kept the visit out of history).
                let view = {
                    let mut ts = tabs_run.borrow_mut();
                    match ts.tabs.iter_mut().find(|t| t.id == id) {
                        // ignore spare tabs, ghosts and late failures from a view
                        // that was replaced (e.g. after rebuilding onto Home);
                        // Forward from a built-in page into a dead URL still counts
                        Some(t) if !t.spare && t.view.is_some() && t.view_gen == view_gen => {
                            let host = host_of(&url)
                                .map(std::borrow::Cow::into_owned)
                                .unwrap_or_else(|| url.clone());
                            t.url = url.clone();
                            t.title = host;
                            t.hist_url = url.clone(); // failed loads never enter history
                            t.is_home = false;
                            t.offline = true;
                            t.view.clone()
                        }
                        _ => None,
                    }
                };
                if let Some(v) = view {
                    apply_view_surface(&v, "");
                    // in place (document.write): no extra history entry, so Back
                    // leaves the offline page instead of re-failing the same URL.
                    // document.open() also drops the window listeners init.js
                    // registered, so the script re-installs the key / wheel relay
                    let _ = v.evaluate_script(&offline_page_script(&url, status));
                    push_tabs(&chrome_slot_run, &tabs_run);
                    save_session(&tabs_run);
                    if tabs_run.borrow().active == id {
                        let (u, internal) = tabs_run
                            .borrow()
                            .tabs
                            .iter()
                            .find(|t| t.id == id)
                            .map(|t| (t.url.clone(), t.internal.clone()))
                            .unwrap_or_default();
                        let sheet_open = sheet_run.borrow().open;
                        let mode = if !sheet_open && internal == "home" {
                            "home"
                        } else {
                            "web"
                        };
                        let _ = chrome_run.evaluate_script(&format!(
                            "window.ferrumUrl && window.ferrumUrl(\"{}\");window.ferrumBookmarkState && window.ferrumBookmarkState({});window.ferrumPage && window.ferrumPage(\"{}\");",
                            js_str(&u),
                            is_bookmarked(&u),
                            mode
                        ));
                        push_nav_state(&chrome_run, &tabs_run, &sheet_run);
                    }
                }
            }
            Event::UserEvent(Msg::SheetNav(url)) => {
                // close the sheet, then go to the URL (or built-in page) in the
                // active tab - exactly like clicking a link
                close_sheet(&sheet_run);
                reset_find(&chrome_run, &tabs_run, &sheet_run);
                nav_active(&tabs_run, &url, Some(&chrome_run), &sheet_run);
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                focus_visible(&chrome_run, &tabs_run, &sheet_run);
            }
            Event::UserEvent(Msg::SheetReload) => {
                let (open, kind, view) = {
                    let sh = sheet_run.borrow();
                    (sh.open, sh.kind.clone(), sh.view.clone())
                };
                if open {
                    if let Some(v) = view
                        && matches!(kind.as_str(), "settings" | "history" | "downloads")
                    {
                        let _ = v.evaluate_script(&format!(
                            "window.__feSheetReload && window.__feSheetReload(\"{}\")",
                            json_str(&kind)
                        ));
                        // fresh data; the shell caches it and applies it when the
                        // reloaded iframe fires load
                        show_sheet_view(&v, &sheet_run, &kind, true, &proxy_run);
                        let _ = v.evaluate_script("window.__feFind && window.__feFind(\"\", 0)");
                    }
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
            }
            Event::UserEvent(Msg::OpenWhatsNew) => {
                // Settings -> View changes: close the sheet and Fe Control (same
                // as the version chip in the panel), focus (or open) the Home tab
                // full-width, reloading it fresh; its internal|home announcement
                // then pops the dialog.
                panel_open.set(false);
                let _ = chrome_run
                    .evaluate_script("window.ferrumClosePanel && window.ferrumClosePanel()");
                close_sheet(&sheet_run);
                reset_find(&chrome_run, &tabs_run, &sheet_run);
                PENDING_WHATS_NEW.store(true, Ordering::Relaxed);
                open_internal_tab(
                    &window,
                    &tabs_run,
                    &chrome_slot_run,
                    &view_ctx,
                    &proxy_run,
                    &sheet_run,
                    "home",
                );
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                focus_visible(&chrome_run, &tabs_run, &sheet_run);
            }
            Event::UserEvent(Msg::PageNewTab(url)) => {
                // A page asked for a new window (target="_blank", window.open):
                // open the address in a new Ferrum tab like Ctrl+click, or a new
                // Home tab for an empty / about:blank popup. Anything else
                // (mailto:, javascript:, blob:, ...) is ignored as before.
                match new_window_target(&url) {
                    NewWindowTarget::Home => {
                        let _ = proxy_run.send_event(Msg::TabNew);
                    }
                    NewWindowTarget::Url(u) => {
                        reset_find(&chrome_run, &tabs_run, &sheet_run);
                        // new_ghost_tab marks the new tab active; TabSwitch then
                        // builds its view, closes any sheet and lays out the strip
                        let id = new_ghost_tab(&tabs_run, Some(u));
                        let _ = proxy_run.send_event(Msg::TabSwitch(id));
                    }
                    NewWindowTarget::Ignore => {}
                }
            }
            Event::UserEvent(Msg::TabNew) => {
                close_sheet(&sheet_run);
                reset_find(&chrome_run, &tabs_run, &sheet_run);
                // Reuse the hidden pre-warmed Home tab when one is ready: the new
                // tab, its renderer and the Home page are all there already, so
                // opening is one layout/visibility flip + entrance replay.
                let spare_id = tabs_run
                    .borrow()
                    .tabs
                    .iter()
                    .find(|t| t.spare && t.view.is_some())
                    .map(|t| t.id);
                if let Some(sid) = spare_id {
                    let view = {
                        // one borrow, one find_mut: adopt the spare in a
                        // single pass instead of three scans
                        let mut ts = tabs_run.borrow_mut();
                        set_active_tab(&mut ts, sid);
                        match ts.tabs.iter_mut().find(|t| t.id == sid) {
                            Some(t) => {
                                t.spare = false;
                                t.title = "Home".to_string();
                                t.url.clear();
                                t.internal = "home".to_string();
                                t.is_home = true;
                                t.view.clone()
                            }
                            None => None,
                        }
                    };
                    if let Some(v) = view {
                        let seen = version_is_seen();
                        let _ = v.evaluate_script(&format!(
                            "if ({seen} && window.ferrumUpdate) window.ferrumUpdate(false); window.ferrumBookmarksRefresh && window.ferrumBookmarksRefresh(); window.__feHomeEnter && window.__feHomeEnter(); 'h'"
                        ));
                    }
                    sid
                } else {
                    // No spare ready (e.g. a burst of new tabs). A single new tab
                    // still builds its webview right away (with the shared
                    // WebView2 environment that build is ~40-50 ms); during a
                    // burst the ghost tab only joins the strip - building a
                    // webview per Ctrl+T is what made spamming new tabs lag -
                    // and one deferred build covers the survivor at the end.
                    let id = new_ghost_tab(&tabs_run, None);
                    let burst = burst_since(&last_burst_run, BURST_QUIET);
                    last_burst_run.set(Some(std::time::Instant::now()));
                    settle_focus_page_run.set(false);
                    if burst {
                        arm_settle(&proxy_run, &settle_pending_run);
                    } else {
                        materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, id, &proxy_run, &sheet_run);
                    }
                    id
                };
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                // Keep keyboard focus on the chrome layer for a new tab: the
                // freshly shown Home view spends its first ~300 ms painting and
                // would hold queued keystrokes (rapid Ctrl+T) until it settles,
                // while the chrome layer answers shortcuts immediately.
                let _ = chrome_run.focus();
                // replenish the spare Home tab once the new tab has painted
                // (1.4 s gives the freshly shown tab time to finish its first
                // paint; the PrewarmTab handler adds its own quiet-window check)
                if !tab_pool_pending.replace(true) {
                    let p = proxy_run.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(1400));
                        let _ = p.send_event(Msg::PrewarmTab);
                    });
                }
            }
            Event::UserEvent(Msg::PrewarmTab) => {
                let have_spare = {
                    let ts = tabs_run.borrow();
                    ts.tabs.iter().any(|t| t.spare && t.view.is_some())
                };
                // Creating a WebView while the engine is still settling a view
                // that was just created or shown stalls for 200-800 ms; wait for
                // a quiet window first (the 1.4 s replenish timer normally lands
                // after it).
                let since_change = tabs_run.borrow().last_view_change.elapsed();
                let quiet = Duration::from_millis(1000);
                if window.is_visible() && !have_spare && since_change < quiet {
                    let wait = quiet - since_change + Duration::from_millis(40);
                    let p = proxy_run.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(wait);
                        let _ = p.send_event(Msg::PrewarmTab);
                    });
                } else {
                    tab_pool_pending.set(false);
                    if !window.is_visible() {
                        // window is closing — don't create a spare on the way out
                    } else if !have_spare {
                        {
                            let mut ts = tabs_run.borrow_mut();
                            ts.tabs.retain(|t| !(t.spare && t.view.is_none()));
                        }
                        let id = new_spare_home_tab(&tabs_run);
                        materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, id, &proxy_run, &sheet_run);
                    }
                }
            }
            Event::UserEvent(Msg::Settle) => {
                settle_pending_run.set(false);
                // the burst is still running (another open/close arrived since
                // the timer was armed) - re-arm and try again after the next
                // quiet window
                if burst_since(&last_burst_run, BURST_QUIET) {
                    arm_settle(&proxy_run, &settle_pending_run);
                } else {
                    // burst over: the active tab is likely a ghost (no webview was
                    // built per event) - build it now, show it, and give the page
                    // the keyboard (a close burst ends on the page; an open burst
                    // keeps focus on the chrome layer, like a single new tab)
                    let act = tabs_run.borrow().active;
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, act, &proxy_run, &sheet_run);
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                    if settle_focus_page_run.get() {
                        focus_visible(&chrome_run, &tabs_run, &sheet_run);
                    }
                }
            }
            Event::UserEvent(Msg::ReopenClosed) => {
                let reopened = tabs_run.borrow_mut().closed.pop();
                if let Some(c) = reopened {
                    close_sheet(&sheet_run);
                    reset_find(&chrome_run, &tabs_run, &sheet_run);
                    // a successful reopen (toast click or Ctrl+Shift+T) dismisses
                    // the "Tab closed - Undo" toast
                    let _ = chrome_run.evaluate_script(&closed_toast_js(None));
                    let id = if !c.internal.is_empty() {
                        new_internal_tab(&tabs_run, &c.internal)
                    } else {
                        new_ghost_tab(
                            &tabs_run,
                            if c.url.is_empty() { None } else { Some(c.url.as_str()) },
                        )
                    };
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, id, &proxy_run, &sheet_run);
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
            }
            Event::UserEvent(Msg::Download { name, state }) => {
                let _ = chrome_run.evaluate_script(&format!(
                    "window.ferrumDownload && window.ferrumDownload(\"{}\", {})",
                    json_str(&name),
                    state
                ));
                // an open Downloads sheet refreshes live when a download
                // finishes — on a worker: the rebuild stats up to 200 files
                if state != 0 {
                    let (open, kind, busy) = {
                        let sh = sheet_run.borrow();
                        (sh.open, sh.kind.clone(), sh.dl_fetch)
                    };
                    if open && kind == "downloads" && !busy {
                        sheet_run.borrow_mut().dl_fetch = true;
                        let p = proxy_run.clone();
                        std::thread::spawn(move || {
                            let (data, _) = downloads_data();
                            let _ = p.send_event(Msg::DownloadsData(data));
                        });
                    }
                }
            }
            Event::UserEvent(Msg::TabSwitch(id)) => {
                // one scan captures everything the arm needs, including the
                // view (switches are the hottest user action in the browser)
                let (exists, is_active, view, is_home) = {
                    let ts = tabs_run.borrow();
                    match ts.tabs.iter().find(|t| t.id == id && !t.spare) {
                        Some(t) => (true, ts.active == id, t.view.clone(), t.internal == "home"),
                        None => (false, false, None, false),
                    }
                };
                if exists {
                    let had_sheet = sheet_run.borrow().open;
                    if had_sheet {
                        sheet_run.borrow_mut().open = false;
                    }
                    // A ghost tab can already be the active one (the rail's newnav and
                    // duplicate register the tab as active before asking to switch):
                    // it still needs its webview built and the strip laid out.
                    if !is_active || view.is_none() {
                        if !is_active {
                            reset_find(&chrome_run, &tabs_run, &sheet_run);
                            set_active_tab(&mut tabs_run.borrow_mut(), id);
                            // the tab just left starts its grace now; nudge the sweep
                            // right after the grace expires so it turns back into a
                            // ghost promptly instead of waiting for the next periodic
                            // tick (harmless if the user has already switched again -
                            // the sweep only ghosts tabs past their grace)
                            let p = proxy_run.clone();
                            std::thread::spawn(move || {
                                std::thread::sleep(Duration::from_secs(GHOST_FG_IDLE + 1));
                                let _ = p.send_event(Msg::MemCheck);
                            });
                        } else if let Some(t) = tabs_run.borrow_mut().tabs.iter_mut().find(|t| t.id == id) {
                            t.last_active = std::time::Instant::now();
                        }
                        materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, id, &proxy_run, &sheet_run);
                        // the Home page's bookmark strip may be stale (bookmarks can be
                        // added/removed from other tabs) - refresh it whenever an already
                        // running Home tab is brought back to the front (a freshly built
                        // Home page asks for bookmarks by itself)
                        if is_home
                            && view.is_some()
                            && let Some(v) = &view
                        {
                            let _ = v.evaluate_script(
                                "window.ferrumBookmarksRefresh && window.ferrumBookmarksRefresh()",
                            );
                        }
                        let s = window.inner_size();
                        layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                        focus_visible(&chrome_run, &tabs_run, &sheet_run);
                    } else if had_sheet {
                        // clicking the active tab while a sheet is open returns to the page
                        reset_find(&chrome_run, &tabs_run, &sheet_run);
                        let s = window.inner_size();
                        layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                        focus_visible(&chrome_run, &tabs_run, &sheet_run);
                    }
                }
            }
            Event::UserEvent(Msg::TabMove(id, to)) => {
                // drag-reorder: the chrome strip already shows the new order;
                // reorder the model (and session) to match
                {
                    let mut ts = tabs_run.borrow_mut();
                    if let Some(from) = ts.tabs.iter().position(|t| t.id == id) {
                        let tab = ts.tabs.remove(from);
                        let to = to.min(ts.tabs.len());
                        ts.tabs.insert(to, tab);
                    }
                }
                push_tabs(&chrome_slot_run, &tabs_run);
                save_session(&tabs_run);
            }
            Event::UserEvent(Msg::MemCheck) => {
                // Ghost-tab + memory-saver sweep, every MEMCHECK_EVERY seconds.
                // Inactive tabs turn back into ghosts (webview dropped, renderer
                // exits) after a short grace: GHOST_FG_IDLE while Ferrum is in the
                // foreground so quick back-and-forth stays warm, GHOST_BG_IDLE
                // once the window is in the background, shorter still when the
                // session is heavy. Only the active tab - plus a briefly used
                // sheet shell or the spare Home tab - keeps a webview alive, so a
                // tab you are not looking at really costs nothing.
                // The 1 Hz stats thread already publishes the tree totals, so
                // this sweep never enumerates processes on the UI thread.
                let now = std::time::Instant::now();
                let fg = is_foreground(window.hwnd());
                let heavy = TREE_PRIVATE.load(Ordering::Relaxed) > HEAVY_PRIVATE_BYTES;
                let active = tabs_run.borrow().active;
                // tabs with a download in flight are never ghosted
                let dl_busy: Vec<u64> = dl_tabs()
                    .lock()
                    .map(|m| m.keys().copied().collect())
                    .unwrap_or_default();
                {
                    let mut ts = tabs_run.borrow_mut();
                    for t in ts.tabs.iter_mut() {
                        if t.spare {
                            // pre-warmed Home tab for instant new tabs: kept only
                            // while the user is opening tabs, then it sleeps too
                            if t.view.is_some()
                                && now.duration_since(t.last_active).as_secs() > SPARE_IDLE
                            {
                                t.view = None;
                            }
                            continue;
                        }
                        // Memory saver off: inactive tabs stay warm (never ghosted)
                        if SETTING_MEMORY.load(Ordering::Relaxed)
                            && t.id != active
                            && t.view.is_some()
                            && !dl_busy.contains(&t.id)
                        {
                            let idle = now.duration_since(t.last_active).as_secs();
                            let limit = match (fg, heavy) {
                                (true, true) => GHOST_HEAVY_FG_IDLE,
                                (true, false) => GHOST_FG_IDLE,
                                (false, true) => GHOST_HEAVY_BG_IDLE,
                                (false, false) => GHOST_BG_IDLE,
                            };
                            if idle > limit {
                                t.view = None; // renderer exits; tab reloads when clicked
                            }
                        }
                    }
                    // drop ghost spares so the model never collects empty rows
                    ts.tabs.retain(|t| !(t.spare && t.view.is_none()));
                }
                {
                    // hidden sheet shell: warm for quick reopening, then dropped
                    // (background / heavy sessions free it sooner)
                    let mut sh = sheet_run.borrow_mut();
                    if !sh.open && sh.view.is_some() {
                        let idle = now.duration_since(sh.last_used).as_secs();
                        let limit = if !fg {
                            SHEET_IDLE_BG
                        } else if heavy {
                            SHEET_IDLE_HEAVY
                        } else if !sh.ever_shown {
                            // hover-prewarmed but never opened: drop quickly
                            SHEET_PREWARM_IDLE
                        } else {
                            SHEET_IDLE_FG
                        };
                        if idle > limit {
                            sh.view = None;
                            sh.ready = false;
                        }
                    }
                }
                // Trim RAM only while Ferrum is in the background (never stall the
                // page the user is looking at) and only when there is something to
                // release; trimming runs on a worker thread so the UI never stalls.
                if !fg {
                    let due = last_trim
                        .get()
                        .map(|t| now.duration_since(t) > std::time::Duration::from_secs(60))
                        .unwrap_or(true);
                    if due && TREE_WS.load(Ordering::Relaxed) > 160 * 1024 * 1024 {
                        last_trim.set(Some(now));
                        std::thread::spawn(|| {
                            let _ = trim_tree();
                        });
                    }
                }
            }
            Event::UserEvent(Msg::TabClose(id)) => {
                // only closing the tab the user is looking at dismisses an open
                // sheet - closing a background tab must not interrupt Settings /
                // Downloads / History
                if tabs_run.borrow().active == id {
                    close_sheet(&sheet_run);
                    reset_find(&chrome_run, &tabs_run, &sheet_run);
                }
                // label for the chrome layer's "Tab closed - Undo" toast
                let mut closed_label: Option<String> = None;
                {
                    let mut ts = tabs_run.borrow_mut();
                    let closed_pos = ts
                        .tabs
                        .iter()
                        .filter(|t| !t.spare)
                        .position(|t| t.id == id);
                    // remember what was closed so Ctrl+Shift+T can reopen it
                    let closed_info = ts
                        .tabs
                        .iter()
                        .find(|t| t.id == id && !t.spare)
                        .map(|t| ClosedTab {
                            title: t.title.clone(),
                            url: t.url.clone(),
                            internal: t.internal.clone(),
                        });
                    if let Some(c) = closed_info
                        && (!c.url.is_empty() || !c.internal.is_empty())
                    {
                        closed_label = Some(closed_tab_label(&c.title, &c.url, &c.internal));
                        ts.closed.push(c);
                        if ts.closed.len() > 12 {
                            ts.closed.remove(0);
                        }
                    }
                    ts.tabs.retain(|t| t.id != id);
                    if ts.active == id {
                        // like Chrome/Firefox: focus the tab that slid into the
                        // closed one's slot, not the last tab in the strip
                        let ids: Vec<u64> = ts
                            .tabs
                            .iter()
                            .filter(|t| !t.spare)
                            .map(|t| t.id)
                            .collect();
                        let next_active = neighbour_after_close(
                            ids.len(),
                            closed_pos.unwrap_or(usize::MAX),
                        )
                        .and_then(|pos| ids.get(pos).copied())
                        .unwrap_or(0);
                        ts.active = next_active;
                        if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == next_active) {
                            t.last_active = std::time::Instant::now();
                        }
                    }
                }
                let no_real_tabs = !tabs_run.borrow().tabs.iter().any(|t| !t.spare);
                // A lone close keeps today's behaviour: the tab that slides into
                // the closed one's slot is built (or shown) immediately. During a
                // burst of closes only the strip updates - building and dropping
                // a webview per close froze the UI thread for seconds - and one
                // deferred build covers whichever tab survives the burst.
                let burst = burst_since(&last_burst_run, BURST_QUIET);
                last_burst_run.set(Some(std::time::Instant::now()));
                settle_focus_page_run.set(true);
                if no_real_tabs {
                    // closing the last tab always opens a fresh Home tab; during a
                    // burst it stays a ghost (the model entry is cheap - only the
                    // webview build waits for Settle)
                    let id = new_ghost_tab(&tabs_run, None);
                    if !burst {
                        materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, id, &proxy_run, &sheet_run);
                    }
                } else if !burst {
                    // materialize the newly active tab if it was a ghost
                    let act = tabs_run.borrow().active;
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, act, &proxy_run, &sheet_run);
                }
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                if burst {
                    // keyboard stays on the chrome layer so further Ctrl+W stay instant
                    let _ = chrome_run.focus();
                    arm_settle(&proxy_run, &settle_pending_run);
                } else {
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
                if let Some(label) = closed_label {
                    // slide the glass "Tab closed - Undo" toast into the tab strip
                    let _ = chrome_run.evaluate_script(&closed_toast_js(Some(&label)));
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                remember_window_geom(&window);
                tabs_run.borrow_mut().win = (size.width, size.height);
                let _ = chrome_run.set_bounds(Rect {
                    position: PhysicalPosition::new(0.0, 0.0).into(),
                    size: PhysicalSize::new(size.width, size.height).into(),
                });
                // bounds only - no chrome JS / tab-list / session churn per resize event
                resize_layout(&tabs_run, &sheet_run, size.width, size.height, panel_open.get());
                let maximized = window.is_maximized();
                let fs = window.fullscreen().is_some();
                if last_max.get() != Some((maximized, fs)) {
                    last_max.set(Some((maximized, fs)));
                    let _ = chrome_run.evaluate_script(&format!(
                        "window.ferrumMax && window.ferrumMax({}, {})",
                        maximized, fs
                    ));
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Moved(_),
                ..
            } => {
                remember_window_geom(&window);
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                flush_session(&tabs_run);
                begin_close(&window, &tabs_run, &sheet_run, &chrome_slot_run, &job_run);
            }
            _ => {}
            }
        }));
    })
}

/// Which tab index becomes active after closing the tab at `closed_pos`:
/// the tab that shifts into its slot (the one on the right), or the last tab
/// (its left neighbour) when the closed tab was the last one.
fn neighbour_after_close(remaining_len: usize, closed_pos: usize) -> Option<usize> {
    if remaining_len == 0 {
        None
    } else {
        Some(closed_pos.min(remaining_len - 1))
    }
}

/// Module-level "closing" flag: once the close begins no new webviews should
/// be built (spare pre-warms, deferred materializes) — they could not
/// outlive the next second anyway.
static CLOSING_DOWN: AtomicBool = AtomicBool::new(false);

/// Close Ferrum gracefully. Both the custom titlebar ✕ (Msg::WinClose) and
/// the OS close request end up here — the ✕ used to set ControlFlow::Exit,
/// which makes tao call process::exit() instantly and kills WebView2 before
/// it flushes its cookie/session DB (that is what logged you out of Google
/// on restart).
///
/// The durable way to close a WebView2 app is to let the ENGINE run its own
/// teardown: `controller.Close()` on every webview makes the browser process
/// exit through its profile-shutdown path — that is what commits pending
/// cookie writes (Chromium's own lazy commit timer can take a minute, so
/// "wait 2.5 s and hope" never covered a close right after a sign-in).
/// The Job's kill-on-close flag is disarmed so anything still alive when we
/// exit shuts down gracefully on host death instead of being shot; the exit
/// watcher cleans up wedged children with `TerminateJobObject` as a last
/// resort. If "Clear cookies on exit" is on, the jar is wiped first.
fn begin_close(
    window: &tao::window::Window,
    tabs: &Shared<TabsState>,
    sheet: &SharedSheet,
    chrome_slot: &Shared<Option<Rc<WebView>>>,
    job: &Rc<HANDLE>,
) {
    // remember where the window lived (and if it was maximized) for next time
    save_window_geom(window);
    window.set_visible(false);
    if CLOSING_DOWN.swap(true, Ordering::Relaxed) {
        return;
    }
    // "Clear cookies on exit": wipe the jar while the engine still runs.
    if SETTING_COOKIE_CLEAR.load(Ordering::Relaxed) {
        let v = sheet.borrow().view.clone().or_else(|| active_view(tabs));
        if let Some(v) = v
            && let Some(mgr) = cookies::manager_from(&v)
        {
            cookies::delete_all(&mgr);
        }
    }
    // Close every controller NOW (same UI thread they were created on): the
    // browser process sees zero live webviews and runs its graceful profile
    // shutdown — renderer teardown, then SQLite close, i.e. the cookie
    // commit. The models are cleared too, so nothing can touch a closed view
    // on the way out.
    {
        if let Some(c) = chrome_slot.borrow().as_ref() {
            let _ = unsafe { use_wry_controller_close(c) };
        }
    }
    {
        let mut sh = sheet.borrow_mut();
        if let Some(v) = sh.view.take() {
            let _ = unsafe { use_wry_controller_close(&v) };
        }
    }
    {
        let mut ts = tabs.borrow_mut();
        for t in ts.tabs.iter_mut() {
            if let Some(v) = t.view.take() {
                let _ = unsafe { use_wry_controller_close(&v) };
            }
        }
    }
    disarm_job_kill(**job);
    let sj = SendJob(**job);
    std::thread::spawn(move || exit_when_engine_settles(sj));
}

/// Raw Job handle handed to the exit watcher thread.
struct SendJob(HANDLE);
// SAFETY: the Job object is never closed before process exit, and the watcher
// only queries it.
unsafe impl Send for SendJob {}

/// `ICoreWebView2Controller::Close()` through wry's handle — closes the
/// controller without waiting for the Rust object to drop (the event loop
/// holds references until the process ends).
unsafe fn use_wry_controller_close(v: &WebView) -> bool {
    use wry::WebViewExtWindows;
    unsafe { v.controller().Close().is_ok() }
}

/// Native WebView2 `Stop()` through wry's handle — cancels the in-flight
/// navigation instead of merely halting the current document's parser. With
/// `window.stop()` a slow server's response still committed an empty document
/// seconds later; its init.js posted `load|1` and, because the aborted parse
/// never fired DOMContentLoaded, no `load|0` followed (bead + Stop button
/// stuck until the JS watchdog).
unsafe fn stop_webview(v: &WebView) -> bool {
    use wry::WebViewExtWindows;
    unsafe {
        v.controller()
            .CoreWebView2()
            .ok()
            .is_some_and(|core| core.Stop().is_ok())
    }
}

/// Every materialized tab view gets the next generation number; `Tab.view_gen`
/// remembers which one is current so stale failure events can be dropped.
static NEXT_VIEW_GEN: AtomicU64 = AtomicU64::new(1);

/// Watch a tab view's WebView2 `NavigationCompleted` event: a failed web
/// navigation (refused, DNS, timeout, ...) is sent to the event loop as
/// `Msg::NavFailed` so the tab can show Ferrum's own offline page rather than
/// the engine's default error document (which is light-themed, carries a white
/// scrollbar and never reports a URL or title, leaving the tab stale).
fn watch_nav_failures(
    view: &WebView,
    id: u64,
    view_gen: u64,
    proxy: tao::event_loop::EventLoopProxy<Msg>,
) {
    use std::cell::Cell;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_WEB_ERROR_STATUS, COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
        ICoreWebView2, ICoreWebView2NavigationCompletedEventArgs,
        ICoreWebView2NavigationStartingEventArgs,
    };
    use webview2_com::{
        ExecuteScriptCompletedHandler, NavigationCompletedEventHandler,
        NavigationStartingEventHandler,
    };
    use windows_core::{BOOL, HSTRING, PWSTR};
    use wry::WebViewExtWindows;

    let core = match unsafe { view.controller().CoreWebView2() } {
        Ok(c) => c,
        Err(_) => return,
    };
    // latest started navigation: a completion whose NavigationId was already
    // superseded by a newer navigation (Home button, another URL, Back) is
    // stale and must not paint the offline page over the new page
    let latest: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    let latest_start = latest.clone();
    let start_handler = NavigationStartingEventHandler::create(Box::new(
        move |_sender: Option<ICoreWebView2>,
              args: Option<ICoreWebView2NavigationStartingEventArgs>|
              -> windows_core::Result<()> {
            if let Some(args) = args {
                let mut nid = 0u64;
                if unsafe { args.NavigationId(&mut nid) }.is_ok() {
                    latest_start.set(nid);
                }
            }
            Ok(())
        },
    ));
    let core_es = core.clone();
    let handler = NavigationCompletedEventHandler::create(Box::new(
        move |sender: Option<ICoreWebView2>,
              args: Option<ICoreWebView2NavigationCompletedEventArgs>|
              -> windows_core::Result<()> {
            let Some(args) = args else {
                return Ok(());
            };
            let mut ok = BOOL::default();
            if unsafe { args.IsSuccess(&mut ok) }.is_err() || ok.as_bool() {
                return Ok(());
            }
            let mut status = COREWEBVIEW2_WEB_ERROR_STATUS(0);
            let _ = unsafe { args.WebErrorStatus(&mut status) };
            // a new navigation / Stop cancels the old one: not a real failure
            if status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
                return Ok(());
            }
            let mut nid = 0u64;
            let _ = unsafe { args.NavigationId(&mut nid) };
            if nid != latest.get() {
                return Ok(());
            }
            // the failed URL comes from the sender (the tab's own url has not
            // been updated: the error document never reports one)
            let mut url = String::new();
            if let Some(sender) = sender {
                let mut p = PWSTR::null();
                if unsafe { sender.Source(&mut p) }.is_ok() && !p.is_null() {
                    if let Ok(s) = unsafe { p.to_string() } {
                        url = s;
                    }
                    unsafe {
                        windows_sys::Win32::System::Com::CoTaskMemFree(
                            p.0 as *const core::ffi::c_void,
                        );
                    }
                }
            }
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Ok(());
            }
            // IsSuccess is also false for HTTP error responses (404, 500, ...)
            // and for navigations that turned into a download - in both cases
            // the document on screen is a real page, not the engine's error
            // page. Only the error document (chrome-error://chromewebdata/)
            // means the site could not be reached, so ask what is showing.
            let latest_probe = latest.clone();
            let proxy = proxy.clone();
            let probe = HSTRING::from("location.href === 'chrome-error://chromewebdata/'");
            let _ = unsafe {
                core_es.ExecuteScript(
                    &probe,
                    &ExecuteScriptCompletedHandler::create(Box::new(
                        move |res: windows_core::Result<()>,
                              result: String|
                              -> windows_core::Result<()> {
                            let error_doc =
                                res.is_ok() && nid == latest_probe.get() && result == "true";
                            if error_doc {
                                let _ = proxy.send_event(Msg::NavFailed {
                                    id,
                                    view_gen,
                                    url: url.clone(),
                                    status: status.0,
                                });
                            }
                            Ok(())
                        },
                    )),
                )
            };
            Ok(())
        },
    ));
    let mut t_start = 0;
    let mut t_done = 0;
    unsafe {
        let _ = core.add_NavigationStarting(&start_handler, &mut t_start);
        let _ = core.add_NavigationCompleted(&handler, &mut t_done);
    }
}

/// Drop the Job's kill-on-close flag so the WebView2 tree can shut down
/// gracefully when Ferrum exits (children see the host pipe break and run
/// their own teardown). Keeps every other limit flag intact.
fn disarm_job_kill(job: HANDLE) -> bool {
    if job.is_null() {
        return false;
    }
    unsafe {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        let mut ret = 0u32;
        if QueryInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &mut info as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            &mut ret,
        ) != 1
        {
            return false;
        }
        info.BasicLimitInformation.LimitFlags &= !JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 1
    }
}

/// Processes still alive inside Ferrum's Job object (ourselves excluded).
/// `u32::MAX` when the query fails — callers treat that as "unknown", never
/// as "empty".
fn job_child_count(job: HANDLE) -> u32 {
    if job.is_null() {
        return 0;
    }
    unsafe {
        let mut buf = [0u8; 4096]; // fits ~500 pids — Ferrum's tree stays far below
        if QueryInformationJobObject(
            job,
            JobObjectBasicProcessIdList,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            buf.len() as u32,
            std::ptr::null_mut(),
        ) != 1
        {
            return u32::MAX;
        }
        let list = &*(buf.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST);
        let n = (list.NumberOfProcessIdsInList as usize).min(500);
        let pids = std::slice::from_raw_parts(list.ProcessIdList.as_ptr(), n);
        pids.iter()
            .filter(|&&p| p != GetCurrentProcessId() as usize)
            .count() as u32
    }
}

/// The WebView2 profile's cookie databases: `<exe>.WebView2\EBWebView\<
/// profile>\[Network\]Cookies`, plus their SQLite journal / WAL siblings
/// (a journal appearing IS a write in progress). Watching the real files
/// beats a blind timer: quiet files mean the writes finished.
fn cookie_db_files() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let Some(name) = exe
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| format!("{n}.WebView2"))
    else {
        return Vec::new();
    };
    let profiles_root = exe.with_file_name(name).join("EBWebView");
    let profiles = match std::fs::read_dir(&profiles_root) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect::<Vec<PathBuf>>(),
        Err(_) => Vec::new(),
    };
    let mut files = Vec::new();
    for p in profiles {
        // current runtimes keep Cookies under Network\; older ones beside it
        for base in [p.join("Network").join("Cookies"), p.join("Cookies")] {
            for suffix in ["", "-journal", "-wal"] {
                let mut f = base.as_os_str().to_owned();
                f.push(suffix);
                let f = PathBuf::from(f);
                if f.is_file() {
                    files.push(f);
                }
            }
        }
    }
    files
}

/// (exists, bytes, mtime-millis) of every watched file — enough to notice a
/// write without reading a byte of the databases themselves.
fn cookie_db_snapshot(files: &[std::path::PathBuf]) -> Vec<(bool, u64, u128)> {
    use std::time::SystemTime;
    files
        .iter()
        .map(|p| match std::fs::metadata(p) {
            Ok(m) => (
                true,
                m.len(),
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
            ),
            Err(_) => (false, 0, 0),
        })
        .collect()
}

/// Exit once the engine has settled:
/// * the whole WebView2 tree left the Job → the browser ran its graceful
///   profile shutdown and every pending cookie write is committed. This is
///   the normal path and typically lands within a second.
/// * or the cookie DBs have been quiet for a while (teardown finished
///   writing) — covers a Job query that cannot work.
/// * hard ceiling 8 s: `TerminateJobObject` sweeps anything wedged, then
///   exit anyway — closing can never hang.
fn exit_when_engine_settles(job: SendJob) {
    use std::time::Instant;
    let job = job.0;
    let files = cookie_db_files();
    let start = Instant::now();
    let floor = Duration::from_millis(350);
    let quiet = Duration::from_millis(700);
    let ceiling = Duration::from_millis(8_000);
    let mut prev = cookie_db_snapshot(&files);
    let mut last_change = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let el = start.elapsed();
        if el >= ceiling {
            if !job.is_null() {
                unsafe { TerminateJobObject(job, 1) };
            }
            std::process::exit(0);
        }
        if el >= floor {
            let children = job_child_count(job);
            if children == 0 {
                std::process::exit(0);
            }
            if last_change.elapsed() >= quiet {
                std::process::exit(0);
            }
        }
        let cur = cookie_db_snapshot(&files);
        if cur != prev {
            prev = cur;
            last_change = Instant::now();
        }
    }
}

/// True when the last burst-marked tab open/close happened within `quiet`:
/// the user is spamming tabs, so per-event webview builds should be deferred.
fn burst_since(last: &std::cell::Cell<Option<std::time::Instant>>, quiet: Duration) -> bool {
    last.get().is_some_and(|t| t.elapsed() < quiet)
}

/// Arm the one-shot settle timer (a no-op while one is already armed): when a
/// tab burst goes quiet, the deferred webview build for the surviving tab runs.
fn arm_settle(proxy: &tao::event_loop::EventLoopProxy<Msg>, pending: &std::cell::Cell<bool>) {
    if !pending.replace(true) {
        let p = proxy.clone();
        std::thread::spawn(move || {
            std::thread::sleep(BURST_QUIET + Duration::from_millis(30));
            let _ = p.send_event(Msg::Settle);
        });
    }
}

// --- tab management ----------------------------------------------------

fn content_size(w: u32, h: u32, panel: bool) -> (u32, u32) {
    let pw = if panel { PANEL_W } else { 0 };
    (
        w.saturating_sub(SIDEBAR_W).saturating_sub(pw).max(1),
        h.saturating_sub(TOOLBAR_H + TABSTRIP_H + find_bar_h())
            .max(1),
    )
}

/// Make `id` the active tab. The tab being left records "now" as the moment it
/// stopped being looked at: the ghost-tab grace period has to count from the
/// switch away, not from when that tab was first opened.
fn set_active_tab(ts: &mut TabsState, id: u64) {
    let now = std::time::Instant::now();
    let prev = ts.active;
    if prev != id
        && let Some(t) = ts.tabs.iter_mut().find(|t| t.id == prev)
    {
        t.last_active = now;
    }
    ts.active = id;
    if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
        t.last_active = now;
    }
}

/// Register a ghost tab — zero engine cost until it becomes active.
fn new_ghost_tab(tabs: &Shared<TabsState>, url: Option<&str>) -> u64 {
    let mut ts = tabs.borrow_mut();
    let id = ts.next_id;
    ts.next_id += 1;
    let (url, title) = match url {
        Some(u) if !u.is_empty() => (
            u.to_string(),
            host_of(u)
                .map(std::borrow::Cow::into_owned)
                .unwrap_or_else(|| u.to_string()),
        ),
        _ => (String::new(), "Home".to_string()),
    };
    let is_home = url.is_empty();
    let internal = if is_home { "home" } else { "" };
    ts.tabs.push(Tab {
        id,
        view: None,
        title,
        url,
        hist_url: String::new(),
        is_home,
        internal: internal.to_string(),
        offline: false,
        view_gen: 0,
        zoom: 1.0,
        last_active: std::time::Instant::now(),
        spare: false,
        shown: false,
        bounds: (0, 0),
    });
    set_active_tab(&mut ts, id);
    id
}

/// Reserve a hidden, pre-warmed Home tab: it is never shown in the strip or
/// saved in the session, and becomes the next new tab instantly when adopted.
fn new_spare_home_tab(tabs: &Shared<TabsState>) -> u64 {
    let mut ts = tabs.borrow_mut();
    let id = ts.next_id;
    ts.next_id += 1;
    ts.tabs.push(Tab {
        id,
        view: None,
        title: "Home".to_string(),
        url: String::new(),
        hist_url: String::new(),
        is_home: true,
        internal: "home".to_string(),
        offline: false,
        view_gen: 0,
        zoom: 1.0,
        last_active: std::time::Instant::now(),
        spare: true,
        shown: false,
        bounds: (0, 0),
    });
    id
}

/// Register a ghost tab for a built-in page ("home" / "history" / "settings" /
/// "downloads").
fn new_internal_tab(tabs: &Shared<TabsState>, kind: &str) -> u64 {
    let mut ts = tabs.borrow_mut();
    let id = ts.next_id;
    ts.next_id += 1;
    let title = internal_title(kind);
    ts.tabs.push(Tab {
        id,
        view: None,
        title: title.to_string(),
        url: String::new(),
        hist_url: String::new(),
        is_home: kind == "home",
        internal: kind.to_string(),
        offline: false,
        view_gen: 0,
        zoom: 1.0,
        last_active: std::time::Instant::now(),
        spare: false,
        shown: false,
        bounds: (0, 0),
    });
    set_active_tab(&mut ts, id);
    id
}

/// Display title for a built-in page tab.
fn internal_title(kind: &str) -> &'static str {
    match kind {
        "settings" => "Settings",
        "history" => "History",
        "downloads" => "Downloads",
        _ => "Home",
    }
}

/// HTML document for a built-in page ("home" / "settings" / "history" / "downloads").
fn internal_page_html(kind: &str) -> Option<String> {
    match kind {
        "home" => Some(home_page_html()),
        "settings" => Some(settings_page_html()),
        // the (legacy, sheet-era) standalone-tab path still embeds fresh
        // data at build time — the sheet path pushes it instead
        "history" => {
            let (data, n) = history_data();
            Some(history_page_html(&data, n, false))
        }
        "downloads" => Some(downloads_page_html()),
        _ => None,
    }
}

/// Give a built-in page its own tab: focus the existing Settings / History /
/// Downloads tab when there is one (reloading it so it shows fresh data),
/// otherwise add a new tab next to the current one. Returns the tab id.
fn open_internal_tab(
    window: &tao::window::Window,
    tabs: &Shared<TabsState>,
    chrome_slot: &Shared<Option<Rc<WebView>>>,
    ctx: &ViewCtx,
    proxy: &tao::event_loop::EventLoopProxy<Msg>,
    sheet: &SharedSheet,
    kind: &str,
) -> u64 {
    let existing = tabs
        .borrow()
        .tabs
        .iter()
        .find(|t| t.internal == kind && !t.spare)
        .map(|t| t.id);
    let id = match existing {
        Some(id) => {
            let mut ts = tabs.borrow_mut();
            set_active_tab(&mut ts, id);
            id
        }
        None => new_internal_tab(tabs, kind),
    };
    let was_live = existing.is_some()
        && tabs
            .borrow()
            .tabs
            .iter()
            .any(|t| t.id == id && t.view.is_some());
    materialize_tab(window, tabs, chrome_slot, ctx, id, proxy, sheet);
    if was_live {
        // already running: reload the built-in page so its data is up to date
        let html = internal_page_html(kind);
        let view = tabs
            .borrow()
            .tabs
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.view.clone());
        if let (Some(v), Some(html)) = (view, html) {
            apply_view_surface(&v, if kind == "home" { "home" } else { "" });
            let _ = v.load_html(&html);
            let _ = v.evaluate_script("window.__feFind && window.__feFind(\"\", 0)");
        }
    }
    id
}

/// One persistent document for the sheet webview: a tiny shell that embeds the
/// complete Settings / History / Downloads documents as srcdoc iframes. All
/// three load once (hidden) and switching pages is just display + entrance
/// replay — no navigation, parse, favicon refetch or WebView creation on click.
fn sheet_shell_html() -> String {
    let settings = settings_page_html();
    // empty until the first worker push — the page shows a loading state
    // (at the 100k retention cap the real payload is ~15 MB of JSON, and
    // building it here would stall the UI thread for hundreds of ms)
    let history = history_page_html("[]", 0, true);
    // same as history: an empty placeholder - the real list is pushed by a
    // worker (Msg::DownloadsData) so opening Settings never stats Downloads
    // files on the UI thread
    let downloads = downloads_page_html_with("[]", 0, true);
    let mut s = String::from(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Ferrum</title><style>\
         html,body{margin:0;padding:0;width:100%;height:100%;overflow:hidden;background:#101216}\
         iframe.pg{position:absolute;inset:0;width:100%;height:100%;border:0;display:none;background:#101216;will-change:opacity,transform}\
         iframe.pg.on{display:block;z-index:3}\
         iframe.pg.leaving{display:block;z-index:2;pointer-events:none}\
         iframe.pg.in-open{animation:pgOpen .30s cubic-bezier(.2,.8,.2,1) backwards}\
         iframe.pg.in-down{animation:pgInDown .30s cubic-bezier(.2,.8,.2,1) backwards}\
         iframe.pg.in-up{animation:pgInUp .30s cubic-bezier(.2,.8,.2,1) backwards}\
         iframe.pg.out-down{animation:pgOutDown .24s cubic-bezier(.4,0,.8,.4) forwards}\
         iframe.pg.out-up{animation:pgOutUp .24s cubic-bezier(.4,0,.8,.4) forwards}\
         @keyframes pgOpen{from{opacity:0;transform:translateY(12px) scale(.994)}to{opacity:1;transform:none}}\
         @keyframes pgInDown{from{opacity:0;transform:translateY(22px)}to{opacity:1;transform:none}}\
         @keyframes pgInUp{from{opacity:0;transform:translateY(-22px)}to{opacity:1;transform:none}}\
         @keyframes pgOutDown{from{opacity:1;transform:none}to{opacity:0;transform:translateY(-14px) scale(.995)}}\
         @keyframes pgOutUp{from{opacity:1;transform:none}to{opacity:0;transform:translateY(14px) scale(.995)}}\
         @media (prefers-reduced-motion:reduce){iframe.pg{animation:none !important}}\
         </style></head><body><script>\n(function(){\n\
         var PAGES={settings:\"",
    );
    s.push_str(&js_html_str(&settings));
    s.push_str("\",history:\"");
    s.push_str(&js_html_str(&history));
    s.push_str("\",downloads:\"");
    s.push_str(&js_html_str(&downloads));
    s.push_str(
        "\"};\n\
         var TITLES={settings:'Settings',history:'History',downloads:'Downloads'};\n\
         var frames={},active='',loaded={},waiting=3,readySent=false;\n\
         var data={history:null,downloads:null};\n\
         var settingsSync=null;\n\
         var ORDER=['settings','history','downloads'];\n\
         var REDUCE=false;try{REDUCE=matchMedia('(prefers-reduced-motion: reduce)').matches;}catch(e){}\n\
         var outTimers={};\n\
         function sheetReady(){if(readySent)return;readySent=true;try{window.ipc.postMessage('sheet|ready');}catch(e){}}\n\
         // ---- page transitions ------------------------------------------------\n\
         // Switching between the three pages glides the new page in over the\n\
         // outgoing one (direction follows the rail: settings > history >\n\
         // downloads), and every (re)open settles with a gentle rise. Purely\n\
         // class-driven so the outgoing frame can finish its exit underneath;\n\
         // reduced motion keeps the instant swap.\n\
         function clearFrame(k){\n\
           if(outTimers[k]){clearTimeout(outTimers[k]);outTimers[k]=0;}\n\
           var f=frames[k];if(f){f.className='pg';f._inCls='';}\n\
         }\n\
         function showFrame(k,cls){\n\
           var f=frames[k];if(!f)return;clearFrame(k);\n\
           f.style.display='block';f.classList.add('on');\n\
           if(REDUCE||!cls)return;\n\
           void f.offsetWidth; // restart the entrance on a quick reopen\n\
           f.classList.add(cls);f._inCls=cls;\n\
           setTimeout(function(){if(f._inCls===cls){f.classList.remove(cls);f._inCls='';}},360);\n\
         }\n\
         function leaveFrame(k,dir){\n\
           var f=frames[k];if(!f)return;clearFrame(k);\n\
           f.style.display='block';f.classList.add('leaving','out-'+dir);\n\
           outTimers[k]=setTimeout(function(){outTimers[k]=0;if(k!==active){f.className='pg';f.style.display='none';}},320);\n\
         }\n\
         function hideOthers(a,b){\n\
           for(var k in frames){if(k===a||k===b)continue;clearFrame(k);frames[k].style.display='none';}\n\
         }\n\
         function win(k){var f=frames[k];return f&&f.contentWindow;}\n\
         function enter(k){\n\
           var w=win(k);if(!w)return;\n\
           try{w.scrollTo(0,0);}catch(e){}\n\
           try{if(w.__fePageReset)w.__fePageReset();}catch(e){}\n\
           try{if(w.__fePageEnter)w.__fePageEnter();}catch(e){}\n\
           try{frames[k].focus();w.focus();}catch(e){}\n\
         }\n\
         // Lay a hidden page out once (display:block + visibility:hidden for a\n\
         // single task, so it never paints) - the first Settings layout costs\n\
         // ~200ms, and warming it here keeps that off the click that opens it.\n\
         function warm(k){\n\
           if(k===active)return;\n\
           var f=frames[k];if(!f)return;\n\
           var d=f.contentDocument;if(!d||!d.documentElement)return;\n\
           var old=f.style.cssText;\n\
           f.style.cssText='position:absolute;inset:0;width:100%;height:100%;border:0;display:block;visibility:hidden;pointer-events:none;';\n\
           try{void d.documentElement.offsetHeight;}catch(e){}\n\
           f.style.cssText=old;\n\
         }\n\
         function makeFrame(k){\n\
           var f=document.createElement('iframe');\n\
           f.className='pg';f.id='pg-'+k;f.setAttribute('frameborder','0');f.style.display='none';\n\
           f.addEventListener('load',function(){\n\
             var w=f.contentWindow;if(!w)return;\n\
             if(k==='history'&&data.history){try{w.__fePageSetData(data.history);}catch(e){}}\n\
             if(k==='downloads'&&data.downloads){try{w.__fePageSetData(data.downloads);}catch(e){}}\n\
             if(k==='settings'&&settingsSync){try{w.__fePageSync(settingsSync);}catch(e){}}\n\
             warm(k);\n\
             if(!loaded[k]){loaded[k]=true;if(--waiting<=0)sheetReady();}\n\
             if(active===k){showFrame(k,'in-open');enter(k);}\n\
           });\n\
           f.srcdoc=PAGES[k];\n\
           document.body.appendChild(f);\n\
           frames[k]=f;\n\
         }\n\
         window.__feSheetShow=function(kind){\n\
           if(!frames[kind])return;\n\
           var prev=active;\n\
           if(prev&&prev!==kind){\n\
             var old=win(prev);\n\
             try{if(old&&old.document&&old.document.activeElement)old.document.activeElement.blur();}catch(e){}\n\
           }\n\
           active=kind;\n\
           document.title=TITLES[kind]||'Ferrum';\n\
           // never display a page before its document has loaded (it would\n\
           // show an empty frame); the load handler flips it on when ready\n\
           if(!loaded[kind]){hideOthers(null,null);return;}\n\
           if(prev&&prev!==kind&&loaded[prev]&&!REDUCE){\n\
             hideOthers(prev,kind);\n\
             var dir=ORDER.indexOf(kind)>ORDER.indexOf(prev)?'down':'up';\n\
             leaveFrame(prev,dir);\n\
             showFrame(kind,'in-'+dir);\n\
           }else{\n\
             hideOthers(kind,null);\n\
             showFrame(kind,'in-open');\n\
           }\n\
           enter(kind);\n\
         };\n\
         window.__feSheetSettings=function(a,h,s,e,hl,cc,g,sh,ms,hb){\n\
           settingsSync={autofill:!!a,history:!!h,session:!!s,engine:e|0,histlimit:hl|0,cookieclear:!!cc,gpu:!!g,shader:!!sh,memorysaver:!!ms,homebookmarks:!!hb};\n\
           var w=win('settings');\n\
           if(w&&w.__fePageSync){try{w.__fePageSync(settingsSync);}catch(err){}}\n\
           warm('settings');\n\
         };\n\
         window.__feSheetCookies=function(json){\n\
           var w=win('settings');\n\
           if(w&&w.__feCookieSites){try{w.__feCookieSites(json);}catch(err){}}\n\
         };\n\
         window.__feSheetHistory=function(arr){\n\
           data.history=arr;\n\
           var w=win('history');\n\
           if(w&&w.__fePageSetData){try{w.__fePageSetData(arr);}catch(err){}}\n\
           warm('history');\n\
         };\n\
         window.__feSheetDownloads=function(arr){\n\
           data.downloads=arr;\n\
           var w=win('downloads');\n\
           if(w&&w.__fePageSetData){try{w.__fePageSetData(arr);}catch(err){}}\n\
           warm('downloads');\n\
         };\n\
         window.__feSheetReload=function(kind){\n\
           var f=frames[kind];if(!f)return;\n\
           f.srcdoc=PAGES[kind];\n\
         };\n\
         window.__feFind=function(q,dir){\n\
           var w=win(active);\n\
           if(w&&w.__feFind){try{return w.__feFind(q,dir);}catch(e){}}\n\
         };\n\
         makeFrame('settings');makeFrame('history');makeFrame('downloads');\n\
         // ready fires once all three pages have loaded (the load handlers\n\
         // count down); a safety timer guarantees it can never hang\n\
         setTimeout(sheetReady,2500);\n\
         })();\n</script></body></html>",
    );
    s
}

/// Push any changed data into the sheet's iframes and show the requested page.
/// `force` pushes fresh history/downloads/settings rows even if the cached
/// generation looks current (used after an explicit reload).
/// `proxy` receives the finished history payload — history.tsv is parsed on a
/// worker because at the 100k cap that is ~15 MB of JSON.
fn show_sheet_view(
    view: &Rc<WebView>,
    sheet: &SharedSheet,
    kind: &str,
    force: bool,
    proxy: &tao::event_loop::EventLoopProxy<Msg>,
) {
    let mut js = String::new();
    {
        let mut sh = sheet.borrow_mut();
        match kind {
            "settings" => {
                let g = SETTINGS_GEN.load(Ordering::Relaxed);
                if force || sh.set_gen != g {
                    js.push_str(&settings_sync_js());
                    sh.set_gen = g;
                }
                // no cookie push here: enumerating the jar is free until
                // someone actually opens the panel — the page pulls on demand
            }
            "history" => {
                let g = HISTORY_GEN.load(Ordering::Relaxed);
                if (force || sh.hist_gen != g) && !sh.hist_fetch {
                    // parse + serialise off the UI thread; Msg::HistoryData
                    // delivers it (and only then caches the generation)
                    sh.hist_fetch = true;
                    let p = proxy.clone();
                    std::thread::spawn(move || {
                        let (data, _) = history_data();
                        let _ = p.send_event(Msg::HistoryData(data));
                    });
                }
            }
            "downloads" => {
                // refresh every open so the missing-file state matches the
                // disk — but never ON the UI thread: each row costs a
                // file-exists stat and a slow disk would stall the chrome
                if !sh.dl_fetch {
                    sh.dl_fetch = true;
                    let p = proxy.clone();
                    std::thread::spawn(move || {
                        let (data, _) = downloads_data();
                        let _ = p.send_event(Msg::DownloadsData(data));
                    });
                }
            }
            _ => {}
        }
    }
    js.push_str(&format!(
        "window.__feSheetShow && window.__feSheetShow(\"{}\");",
        kind
    ));
    let _ = view.evaluate_script(&js);
}

/// Enumerate the cookie jar (async; runs on the UI thread inside WebView2's
/// completion dispatch) and hand the Settings page the per-site rows.
fn push_cookie_sites(view: &Rc<WebView>) {
    let Some(mgr) = cookies::manager_from(view) else {
        // no cookie manager available (engine not ready / shutting down):
        // answer with an empty jar so Settings never sits on "Scanning cookies."
        let _ = view.evaluate_script("window.__feSheetCookies && window.__feSheetCookies([]);");
        return;
    };
    let v = view.clone();
    cookies::list_domains(&mgr, move |domains| {
        let sites = cookies::group_sites(domains);
        let _ = v.evaluate_script(&format!(
            "window.__feSheetCookies && window.__feSheetCookies({});",
            cookies::sites_json(&sites)
        ));
    });
}

/// The reusable built-in-page sheet webview: lazily created, overlays the
/// content area, and routes its IPC to the same handlers the pages always had.
fn ensure_sheet_view(
    window: &tao::window::Window,
    tabs: &Shared<TabsState>,
    chrome_slot: &Shared<Option<Rc<WebView>>>,
    sheet: &SharedSheet,
    ctx: &ViewCtx,
    proxy: &tao::event_loop::EventLoopProxy<Msg>,
) -> Option<Rc<WebView>> {
    if let Some(v) = sheet.borrow().view.clone() {
        return Some(v);
    }
    let s = window.inner_size();
    let (cw, chh) = content_size(s.width, s.height, false);
    let tabs_cl = tabs.clone();
    let ch_cl = chrome_slot.clone();
    let sheet_cl = sheet.clone();
    let proxy_sh = proxy.clone();
    let dl_gen = DOWNLOADS_GEN.load(Ordering::Relaxed);
    let set_gen = SETTINGS_GEN.load(Ordering::Relaxed);
    let shell_html = sheet_shell_html();
    let view = WebViewBuilder::new()
        .with_environment(ctx.env.clone())
        .with_bounds(Rect {
            position: PhysicalPosition::new(SIDEBAR_W as f64, content_top()).into(),
            size: PhysicalSize::new(cw, chh).into(),
        })
        .with_initialization_script(ctx.init.to_string())
        .with_html(&shell_html)
        .with_visible(false)
        // focus is handed out explicitly when the sheet is shown — creating a
        // hidden view must never steal keyboard focus from the visible page
        .with_focused(false)
        // Opaque dark default surface: wry ignores background_color when a
        // webview is transparent, so the sheet used to be able to present a
        // white/empty frame before its shell painted. The shell + built-in
        // pages are all opaque #101216 anyway.
        .with_background_color(SHEET_BG)
        .with_additional_browser_args(browser_args())
        .with_ipc_handler(move |request: Request<String>| {
            let body = request.body().clone();
            let chrome = ch_cl.borrow().clone();
            if let Some((cmd, arg)) = body.split_once('|') {
                match cmd {
                    // Ctrl/middle-click on a History row: open it in a new tab
                    // (the sheet closes like any tab switch)
                    "newnav" => {
                        let url = arg.trim();
                        if !url.is_empty() {
                            if let Some(c) = ch_cl.borrow().clone() {
                                reset_find(&c, &tabs_cl, &sheet_cl);
                            }
                            let id = new_ghost_tab(&tabs_cl, Some(url));
                            let _ = proxy_sh.send_event(Msg::TabSwitch(id));
                        }
                    }
                    // built-in pages: page links swap the sheet, URLs open in
                    // the active tab and close the sheet
                    "nav" => {
                        if matches!(arg, "settings" | "history" | "downloads") {
                            let _ = proxy_sh.send_event(Msg::Sheet(arg.to_string()));
                        } else {
                            let _ = proxy_sh.send_event(Msg::SheetNav(arg.to_string()));
                        }
                    }
                    "internal" => {}
                    "set" => {
                        handle_set(arg);
                        broadcast_setting(&sheet_cl);
                        if arg.starts_with("engine:") {
                            broadcast_engine(&tabs_cl);
                        }
                        if arg.starts_with("homebookmarks:") {
                            broadcast_home_bookmarks(&tabs_cl);
                        }
                    }
                    // Settings → "Show warnings again": re-enable the CPU limit
                    // and Auto trim prompts (deletes their dismissed flags and
                    // clears the live ticks in the chrome layer)
                    "warns" => {
                        reset_warnings();
                        if let Some(c) = &chrome {
                            let _ = c.evaluate_script(
                                "window.ferrumWarningsOn && window.ferrumWarningsOn()",
                            );
                        }
                    }
                    "histdel" => remove_history(arg),
                    // Settings → Privacy → Cookies and site data
                    "cookies" => {
                        let view = sheet_cl.borrow().view.clone();
                        if let Some(v) = view {
                            match arg {
                                "list" => push_cookie_sites(&v),
                                "delall" => {
                                    if let Some(mgr) = cookies::manager_from(&v) {
                                        cookies::delete_all(&mgr);
                                    }
                                    // the jar is empty now — no second
                                    // enumeration just to prove it
                                    let _ = v.evaluate_script(
                                        "window.__feSheetCookies && window.__feSheetCookies([]);",
                                    );
                                }
                                other => {
                                    // "delsite:<site>" — one enumeration
                                    // deletes the site AND returns the rows
                                    // that remain
                                    if let Some(site) = other.strip_prefix("delsite:")
                                        && let Some(mgr) = cookies::manager_from(&v)
                                    {
                                        let v2 = v.clone();
                                        cookies::delete_site(&mgr, site, move |sites| {
                                            let _ = v2.evaluate_script(&format!(
                                                "window.__feSheetCookies && window.__feSheetCookies({});",
                                                cookies::sites_json(&sites)
                                            ));
                                        });
                                    }
                                }
                            }
                        }
                    }
                    "openpanel" => {
                        if let Some(c) = chrome {
                            let _ = c.evaluate_script(
                                "window.ferrumOpenPanel && window.ferrumOpenPanel()",
                            );
                        }
                    }
                    // Settings -> View changes: bring up Home and pop the changelog
                    "whatsnew" => {
                        let _ = proxy_sh.send_event(Msg::OpenWhatsNew);
                    }
                    // Settings -> Relaunch Ferrum (applies startup options)
                    "relaunch" => {
                        let _ = proxy_sh.send_event(Msg::Relaunch);
                    }
                    "dlfile" => handle_dlfile(arg),
                    "shortcut" => {
                        let chrome = ch_cl.borrow().clone();
                        run_shortcut(arg, &tabs_cl, chrome.as_deref(), &sheet_cl, &proxy_sh);
                    }
                    "findresult" => {
                        if let Some((cnt, idx)) = arg.split_once('|')
                            && let (Ok(count), Ok(index)) = (cnt.parse::<i32>(), idx.parse::<i32>())
                            && let Some(c) = chrome
                        {
                            let _ = c.evaluate_script(&format!(
                                "window.ferrumFindResult && window.ferrumFindResult({}, {})",
                                count, index
                            ));
                        }
                    }
                    "sheet" => {
                        if arg == "close" {
                            let _ = proxy_sh.send_event(Msg::Sheet("close".to_string()));
                        } else if arg == "ready" {
                            sheet_cl.borrow_mut().ready = true;
                            let _ = proxy_sh.send_event(Msg::SheetReady);
                        }
                    }
                    // Esc in a sheet page -> shell decides (find -> panel -> sheet)
                    "esc" => {
                        if let Some(c) = chrome {
                            let _ = c.evaluate_script("window.ferrumEsc && window.ferrumEsc()");
                        }
                    }
                    _ => {}
                }
            }
        })
        .build_as_child(window)
        .ok()?;
    let view = Rc::new(view);
    // Settings / History / Downloads are Ferrum-authored pages in a shell:
    // the engine's Edge menu ("Refresh / Print / Save as") does not belong there
    set_default_context_menus(&view, false);
    {
        let mut sh = sheet.borrow_mut();
        sh.view = Some(view.clone());
        sh.ready = false;
        // this fresh shell has no history payload yet ("nothing pushed"):
        // the SheetReady prefetch (and any later open) fills it
        sh.hist_gen = u64::MAX;
        sh.dl_gen = dl_gen;
        sh.hist_loaded = false;
        sh.dl_loaded = false;
        sh.set_gen = set_gen;
        // built with with_visible(false) and at content_size(w,h,false) — the
        // first layout only has to flip visibility when the panel is closed
        sh.shown = false;
        sh.bounds = (cw, chh);
        // the idle clock for a hover-prewarmed shell starts at creation
        sh.last_used = std::time::Instant::now();
        // NOTE: no history prefetch here - the shell document hasn't run its
        // script yet, so an early push would evaluate into a void and be
        // silently dropped (the History page would sit in its loading state
        // forever). Msg::SheetReady — fired once the shell's hooks exist —
        // owns the first fetch.
    }
    tabs.borrow_mut().last_view_change = std::time::Instant::now();
    Some(view)
}

/// Give a ghost tab its webview — this is where RAM actually gets spent,
/// and only because you are looking at the tab.
fn materialize_tab(
    window: &tao::window::Window,
    tabs: &Shared<TabsState>,
    chrome_slot: &Shared<Option<Rc<WebView>>>,
    ctx: &ViewCtx,
    id: u64,
    proxy: &tao::event_loop::EventLoopProxy<Msg>,
    sheet: &SharedSheet,
) {
    let (start_url, internal, zoom, already) = {
        let ts = tabs.borrow();
        match ts.tabs.iter().find(|t| t.id == id) {
            Some(t) if t.view.is_none() => (t.url.clone(), t.internal.clone(), t.zoom, false),
            _ => (String::new(), String::new(), 1.0, true),
        }
    };
    if already {
        return;
    }

    let s = window.inner_size();
    // Build at the exact content-area size the layout pass would push when the
    // side panel is closed, and record it, so a new tab needs no SetBounds.
    let init_w = s.width.saturating_sub(SIDEBAR_W).max(1);
    let init_h = s
        .height
        .saturating_sub(TOOLBAR_H + TABSTRIP_H + find_bar_h())
        .max(1);
    let tabs_cl = tabs.clone();
    let ch_cl = chrome_slot.clone();
    let sheet_cl = sheet.clone();
    let init_owned = ctx.init.to_string();
    let proxy_dl1 = proxy.clone();
    let proxy_dl2 = proxy.clone();
    let proxy_nav = proxy.clone();
    let proxy_win = proxy.clone();
    let builder = WebViewBuilder::new()
        .with_environment(ctx.env.clone())
        .with_bounds(Rect {
            position: PhysicalPosition::new(SIDEBAR_W as f64, content_top()).into(),
            size: PhysicalSize::new(init_w, init_h).into(),
        })
        .with_initialization_script(init_owned)
        .with_background_color(PAGE_BG)
        .with_transparent(true)
        .with_visible(false)
        // never grab keyboard focus on creation: pre-warmed spares are built
        // hidden in the background, and an auto-focused spare stole the
        // keyboard from the tab the user was actually looking at
        .with_focused(false)
        .with_additional_browser_args(browser_args())
        // target="_blank" links and window.open(): wry's default handler drops
        // the request; route it to the shell so it opens as a new Ferrum tab
        .with_new_window_req_handler(move |url, _features| {
            let _ = proxy_win.send_event(Msg::PageNewTab(url));
            NewWindowResponse::Deny
        })
        // Downloads go to the user's Downloads folder with a unique name, and
        // the chrome layer gets a live "downloading / done" chip.
        .with_download_started_handler(move |url, path| {
            let suggested = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "download".to_string());
            let dest = unique_download_path(&suggested);
            let name = dest
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or(suggested);
            *path = dest;
            dl_active().lock().unwrap_or_else(|e| e.into_inner()).insert(url, name.clone());
            *dl_tabs().lock().unwrap_or_else(|e| e.into_inner()).entry(id).or_insert(0) += 1;
            let _ = proxy_dl1.send_event(Msg::Download { name, state: 0 });
            true
        })
        .with_download_completed_handler(move |url, path, ok| {
            {
                let mut m = dl_tabs().lock().unwrap_or_else(|e| e.into_inner());
                if let Some(n) = m.get_mut(&id) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        m.remove(&id);
                    }
                }
            }
            let name = dl_active()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&url)
                .or_else(|| {
                    path.as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().to_string())
                })
                .unwrap_or_else(|| "download".to_string());
            if ok
                && let Some(p) = &path {
                    record_download(&name, &p.to_string_lossy(), &url);
                }
            let _ = proxy_dl2.send_event(Msg::Download {
                name,
                state: if ok { 1 } else { 2 },
            });
        })
        .with_ipc_handler(move |request: Request<String>| {
            let body = request.body().clone();
            if let Some((cmd, arg)) = body.split_once('|') {
                match cmd {
                    // a page's load state: drives the tab's loading dot and
                    // (for the tab you're on) the molten-edge pour. Built-in
                    // pages load from memory — no indication wanted.
                    "load" => {
                        // Built-in pages never START a loading bead, but their
                        // "done" (load|0) is always forwarded: leaving a slow
                        // web page mid-load for Home/History/Settings would
                        // otherwise leave that tab's bead pulsing forever.
                        let internal = tabs_cl
                            .borrow()
                            .tabs
                            .iter()
                            .find(|t| t.id == id)
                            .map(|t| !t.internal.is_empty())
                            .unwrap_or(false);
                        if (!internal || arg == "0")
                            && let Some(c) = ch_cl.borrow().clone()
                        {
                            let _ = c.evaluate_script(&format!(
                                "window.ferrumTabLoad && window.ferrumTabLoad({id}, {})",
                                arg == "1"
                            ));
                            // a load start / finish is when WebView2 updates its
                            // back-forward list: keep the arrows in sync
                            if tabs_cl.borrow().active == id {
                                push_nav_state(&c, &tabs_cl, &sheet_cl);
                            }
                        }
                    }
                    // pages report URL and title changes
                    "url" => {
                        // Built-in pages (home / history / settings) live on a
                        // non-http document and report an empty URL. Ignore that:
                        // they announce themselves through "internal|<page>"
                        // instead. Otherwise a built-in page would be relabelled
                        // "Home" and clicking its tab would stop leaving it.
                        if arg.is_empty() {
                            return;
                        }
                        let chrome = ch_cl.borrow().clone();
                        let active = tabs_cl.borrow().active;
                        // per-site zoom: landing on a host the user zoomed before
                        // restores that zoom, any other host goes back to 100%
                        let mut zoom_sync: Option<(f64, Option<Rc<WebView>>)> = None;
                        {
                            let mut ts = tabs_cl.borrow_mut();
                            if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
                                // only fall back to the hostname when the URL really
                                // changed — same-URL reloads / replaceState keep the title
                                if t.url != arg {
                                    t.title = host_of(arg)
                                        .map(std::borrow::Cow::into_owned)
                                        .unwrap_or_else(|| arg.to_string());
                                    t.hist_url.clear(); // new navigation → next title logs a visit
                                }
                                t.url = arg.to_string();
                                t.is_home = false;
                                t.internal.clear();
                                t.offline = false; // a real page loaded (maybe after Try again)
                                let want = site_zoom_get(arg).unwrap_or(1.0);
                                if (want - t.zoom).abs() > 0.001 {
                                    t.zoom = want;
                                    zoom_sync = Some((want, t.view.clone()));
                                }
                            }
                            drop(ts);
                            push_tabs(&ch_cl, &tabs_cl);
                            save_session(&tabs_cl);
                            if active == id
                                && let Some(c) = &chrome {
                                    // a web document is on screen now (e.g. Back /
                                    // Forward): make sure its surface is the opaque
                                    // steel load background
                                    let web_view = tabs_cl
                                        .borrow()
                                        .tabs
                                        .iter()
                                        .find(|t| t.id == id)
                                        .and_then(|t| t.view.clone());
                                    if let Some(v) = web_view {
                                        apply_view_surface(&v, "");
                                    }
                                    // one scan + ONE evaluate for the whole sync
                                    // (url, star, page mode) instead of three
                                    // ExecuteScript round-trips per navigation
                                    let (url, internal) = tabs_cl
                                        .borrow()
                                        .tabs
                                        .iter()
                                        .find(|t| t.id == id)
                                        .map(|t| (t.url.clone(), t.internal.clone()))
                                        .unwrap_or_default();
                                    let sheet_open = sheet_cl.borrow().open;
                                    let mode = if !sheet_open && internal == "home" {
                                        "home"
                                    } else {
                                        "web"
                                    };
                                    let _ = c.evaluate_script(&format!(
                                        "window.ferrumUrl && window.ferrumUrl(\"{}\");window.ferrumBookmarkState && window.ferrumBookmarkState({});window.ferrumPage && window.ferrumPage(\"{}\");",
                                        js_str(&url),
                                        is_bookmarked(&url),
                                        mode
                                    ));
                                    push_nav_state(c, &tabs_cl, &sheet_cl);
                                }
                        }
                        // per-site zoom: apply the remembered factor to the
                        // view and keep the chip in sync (passive: 100% hides)
                        if let Some((z, view)) = zoom_sync {
                            if let Some(v) = view {
                                let _ = v.zoom(z * ZOOM_BASE);
                            }
                            if active == id
                                && !sheet_cl.borrow().open
                                && let Some(c) = &chrome
                            {
                                let _ = c.evaluate_script(&format!(
                                    "window.ferrumZoom && window.ferrumZoom({z:.2}, false)"
                                ));
                            }
                        }
                    }
                    "title" => {
                        let mut logged: Option<(String, String)> = None;
                        {
                            let mut ts = tabs_cl.borrow_mut();
                            if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
                                if !arg.is_empty() {
                                    // one pass over the title: truncate + ellipsis
                                    let mut it = arg.chars();
                                    let mut s: String = it.by_ref().take(46).collect();
                                    if it.next().is_some() {
                                        s.push('…');
                                    }
                                    t.title = s;
                                }
                                // one history row per navigation, not per title change.
                                // Pages without a <title> still log their visit - the tab
                                // keeps its hostname fallback as the history title.
                                if !t.url.is_empty() && t.hist_url != t.url {
                                    t.hist_url = t.url.clone();
                                    let title = if arg.is_empty() {
                                        t.title.clone()
                                    } else {
                                        arg.to_string()
                                    };
                                    logged = Some((t.url.clone(), title));
                                }
                            }
                        }
                        if let Some((url, title)) = logged {
                            record_history(&url, &title);
                        }
                        push_tabs(&ch_cl, &tabs_cl);
                        save_session(&tabs_cl);
                    }
                    // open a URL in a new visible tab (Ctrl/middle-click on a
                    // Home tile, bookmark chip or History row)
                    "newnav" => {
                        let url = arg.trim();
                        if !url.is_empty() {
                            if let Some(c) = ch_cl.borrow().clone() {
                                reset_find(&c, &tabs_cl, &sheet_cl);
                            }
                            let id = new_ghost_tab(&tabs_cl, Some(url));
                            let _ = proxy_nav.send_event(Msg::TabSwitch(id));
                        }
                    }
                    // the offline page's Try again button: re-request the address
                    // that failed (a fresh attempt logs history again on success)
                    "retry" => {
                        let (url, view) = {
                            let mut ts = tabs_cl.borrow_mut();
                            match ts.tabs.iter_mut().find(|t| t.id == id) {
                                Some(t) if t.offline && !t.url.is_empty() => {
                                    t.offline = false;
                                    t.hist_url.clear();
                                    (t.url.clone(), t.view.clone())
                                }
                                _ => (String::new(), None),
                            }
                        };
                        if !url.is_empty()
                            && let Some(v) = view
                        {
                            let chrome = ch_cl.borrow().clone();
                            do_nav(&v, &url, chrome.as_deref());
                            push_tab_loading(chrome.as_deref(), id);
                            push_tabs(&ch_cl, &tabs_cl);
                        }
                    }
                    // built-in pages navigate their own tab (home page tiles,
                    // history entries, external links, ...)
                    "nav" => {
                        // a built-in page linking to another built-in page
                        // (Settings → Open history / Open downloads) focuses or
                        // opens that page's own tab instead of morphing this one
                        let from_builtin = tabs_cl
                            .borrow()
                            .tabs
                            .iter()
                            .find(|t| t.id == id)
                            .map(|t| !t.internal.is_empty())
                            .unwrap_or(false);
                        if from_builtin && matches!(arg, "history" | "settings" | "downloads") {
                            let _ = proxy_nav.send_event(Msg::Sheet(arg.to_string()));
                            return;
                        }
                        let view = tabs_cl
                            .borrow()
                            .tabs
                            .iter()
                            .find(|t| t.id == id)
                            .and_then(|t| t.view.clone());
                        let chrome = ch_cl.borrow().clone();
                        if let Some(v) = view {
                            if let Some(c) = &chrome {
                                reset_find(c, &tabs_cl, &sheet_cl);
                            }
                            apply_internal_state(&tabs_cl, id, arg);
                            do_nav(&v, arg, chrome.as_deref());
                            let is_internal =
                                matches!(arg, "home" | "history" | "settings" | "downloads");
                            if !is_internal {
                                push_tab_loading(chrome.as_deref(), id);
                            }
                            push_tabs(&ch_cl, &tabs_cl);
                            if let Some(c) = &chrome {
                                if is_internal {
                                    let _ = c.evaluate_script(
                                        "window.ferrumUrl && window.ferrumUrl(\"\")",
                                    );
                                }
                                push_page_mode(c, &tabs_cl, &sheet_cl);
                            }
                        }
                    }
                    // built-in pages announce themselves so the tab strip, the
                    // address bar and the Back button know what is showing
                    "internal" => {
                        let chrome = ch_cl.borrow().clone();
                        apply_internal_state(&tabs_cl, id, arg);
                        if arg == "home" {
                            // the Home document (re)appeared (load, Back, restore) —
                            // make sure its bookmark strip reflects the latest bookmarks
                            let view = tabs_cl
                                .borrow()
                                .tabs
                                .iter()
                                .find(|t| t.id == id)
                                .and_then(|t| t.view.clone());
                            if let Some(v) = view {
                                // the Home document (re)appeared - e.g. Back from a
                                // web page: make its surface transparent again so the
                                // chrome-layer shader shows through
                                apply_view_surface(&v, "home");
                                let _ = v.evaluate_script(
                                    "window.ferrumBookmarksRefresh && window.ferrumBookmarksRefresh()",
                                );
                                // Settings → View changes asked for the changelog:
                                // the Home script has run by the time it announces itself
                                if PENDING_WHATS_NEW.swap(false, Ordering::Relaxed) {
                                    let _ = v.evaluate_script(
                                        "window.ferrumUpdate && window.ferrumUpdate(true)",
                                    );
                                }
                            }
                        }
                        push_tabs(&ch_cl, &tabs_cl);
                        if let Some(c) = &chrome {
                            if tabs_cl.borrow().active == id {
                                let _ = c.evaluate_script("window.ferrumUrl && window.ferrumUrl(\"\")");
                            }
                            push_page_mode(c, &tabs_cl, &sheet_cl);
                            push_nav_state(c, &tabs_cl, &sheet_cl);
                        }
                    }
                    // Settings page: toggles + clear browsing data
                    "set" => {
                        handle_set(arg);
                        broadcast_setting(&sheet_cl);
                        if arg.starts_with("engine:") {
                            broadcast_engine(&tabs_cl);
                        }
                        if arg.starts_with("homebookmarks:") {
                            broadcast_home_bookmarks(&tabs_cl);
                        }
                    }
                    // History page: remove a single entry
                    "histdel" => remove_history(arg),
                    // Settings → View changes: bring up Home with the changelog
                    "whatsnew" => {
                        let _ = proxy_nav.send_event(Msg::OpenWhatsNew);
                    }
                    // Settings page: open the Fe Control panel
                    "openpanel" => {
                        let chrome = ch_cl.borrow().clone();
                        if let Some(c) = chrome {
                            let _ = c
                                .evaluate_script("window.ferrumOpenPanel && window.ferrumOpenPanel()");
                        }
                    }
                    // Global keyboard shortcuts relayed from pages (Ctrl+T/W/L/R/F,
                    // Ctrl+Shift+T, zoom keys, Alt+Left/Right, F5) — the chrome
                    // layer decides what each one does.
                    "shortcut" => {
                        let chrome = ch_cl.borrow().clone();
                        run_shortcut(arg, &tabs_cl, chrome.as_deref(), &sheet_cl, &proxy_nav);
                    }
                    // Find-in-page result reported by the page's highlighter
                    "findresult" => {
                        if let Some((cnt, idx)) = arg.split_once('|')
                            && let (Ok(count), Ok(index)) = (cnt.parse::<i32>(), idx.parse::<i32>())
                            {
                                let chrome = ch_cl.borrow().clone();
                                if let Some(c) = chrome {
                                    let _ = c.evaluate_script(&format!(
                                        "window.ferrumFindResult && window.ferrumFindResult({}, {})",
                                        count, index
                                    ));
                                }
                            }
                    }
                    // Home page: bookmark strip (list / remove)
                    "bookmarks" => {
                        let view = tabs_cl
                            .borrow()
                            .tabs
                            .iter()
                            .find(|t| t.id == id)
                            .and_then(|t| t.view.clone());
                        if let Some(v) = view {
                            if arg == "get" {
                                let _ = v.evaluate_script(&format!(
                                    "window.ferrumBookmarks && window.ferrumBookmarks({})",
                                    bookmarks_json()
                                ));
                            } else if let Some(url) = arg.strip_prefix("del\t") {
                                remove_bookmark(url);
                                let _ = v.evaluate_script(&format!(
                                    "window.ferrumBookmarks && window.ferrumBookmarks({})",
                                    bookmarks_json()
                                ));
                            }
                        }
                    }
                    // Downloads page: open a file / reveal it / clear the list
                    "dlfile" => handle_dlfile(arg),
                    // home page reports its pointer so chrome buttons
                    // can glow as the light passes them
                    // home clicks ripple the chrome shader
                    "ripple" => {
                        // home sends content-relative pixels; shader wants
                        // window-normalized — add the content offset back
                        if let Some((xs, ys)) = arg.split_once(',')
                            && let (Ok(px), Ok(py)) = (xs.parse::<f64>(), ys.parse::<f64>()) {
                                let (ww, wh) = tabs_cl.borrow().win;
                                let wx = ((SIDEBAR_W as f64 + px) / ww.max(1) as f64).clamp(0.0, 1.0);
                                let wy = ((content_top() + py) / wh.max(1) as f64).clamp(0.0, 1.0);
                                let chrome = ch_cl.borrow().clone();
                                if let Some(c) = chrome {
                                    let _ = c.evaluate_script(&format!(
                                        "window.ferrumRipple && window.ferrumRipple({:.4},{:.4})",
                                        wx, wy
                                    ));
                                }
                            }
                    }
                    "pointer" => {
                        if let Some((xs, ys)) = arg.split_once(',')
                            && let (Ok(px), Ok(py)) = (xs.parse::<f64>(), ys.parse::<f64>()) {
                                let (ww, wh) = tabs_cl.borrow().win;
                                let wx = ((SIDEBAR_W as f64 + px) / ww.max(1) as f64).clamp(0.0, 1.0);
                                let wy = ((content_top() + py) / wh.max(1) as f64).clamp(0.0, 1.0);
                                let chrome = ch_cl.borrow().clone();
                                if let Some(c) = chrome {
                                    let _ = c.evaluate_script(&format!(
                                        "window.ferrumGlow && window.ferrumGlow({:.4},{:.4})",
                                        wx, wy
                                    ));
                                }
                            }
                    }
                    // update popup: "query" = should it show now? "seen" = remember this version
                    "update" => match arg {
                        "seen" => {
                            if let Some(p) = version_seen_file() {
                                write_atomic(&p, APP_VERSION.as_bytes());
                            }
                            VERSION_SEEN.store(true, Ordering::Relaxed);
                        }
                        "query" if !version_is_seen() => {
                            let view = tabs_cl
                                .borrow()
                                .tabs
                                .iter()
                                .find(|t| t.id == id)
                                .and_then(|t| t.view.clone());
                            if let Some(v) = view {
                                let _ = v.evaluate_script(
                                    "window.ferrumUpdate && window.ferrumUpdate(true)",
                                );
                            }
                        }
                        _ => {}
                    },
                    // password autofill: the page asks by hostname, the vault answers
                    "auth" => {
                        if SETTING_AUTOFILL.load(Ordering::Relaxed)
                            && let Some((user, pass)) = vault_lookup(arg)
                        {
                            let view = tabs_cl
                                .borrow()
                                .tabs
                                .iter()
                                .find(|t| t.id == id)
                                .and_then(|t| t.view.clone());
                            if let Some(v) = view {
                                let _ = v.evaluate_script(&format!(
                                    "window.ferrumAutofill && window.ferrumAutofill(\"{}\", \"{}\")",
                                    js_str(&user),
                                    js_str(&pass)
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
        });
    // builder is transparent; web / built-in-page tabs switch to the opaque
    // dark surface (Home stays transparent so the shader behind it shows)
    let surface_kind = if internal == "home" || (internal.is_empty() && start_url.is_empty()) {
        "home"
    } else {
        ""
    };
    // a tab born straight onto a URL (tile, Ctrl+click, restored site) is
    // already loading: light its bead / Stop button now, not when the server
    // decides to answer
    let starts_web = !start_url.is_empty();
    let page = internal_page_html(&internal);
    let built = if let Some(html) = page {
        builder.with_html(&html).build_as_child(window)
    } else if start_url.is_empty() {
        builder.with_html(home_page_html()).build_as_child(window)
    } else {
        builder.with_url(start_url).build_as_child(window)
    };
    // never crash the whole browser if the engine refuses a view — the tab
    // simply stays a ghost and retries the next time it is clicked
    let view = match built {
        Ok(v) => Rc::new(v),
        Err(e) => {
            eprintln!("ferrum: could not create tab webview: {e}");
            return;
        }
    };
    let view_gen = NEXT_VIEW_GEN.fetch_add(1, Ordering::Relaxed);
    watch_nav_failures(&view, id, view_gen, proxy.clone());
    apply_view_surface(&view, surface_kind);
    if starts_web {
        push_tab_loading(chrome_slot.borrow().as_deref(), id);
    }
    // The builder was created with with_visible(false) + with_focused(false), so
    // the view starts hidden and unfocused without extra COM calls. The layout
    // pass that follows makes the active tab's view visible (and guarantees a
    // spare never flashes / grabs the keyboard over the current page).
    // restore this tab's zoom (ghosted tabs come back at their last zoom);
    // the stored factor is relative to ZOOM_BASE, so the default "100%" also
    // goes through here and a raw-1.0 view never slips back in
    let eff = zoom * ZOOM_BASE;
    if (eff - 1.0).abs() > 0.001 {
        let _ = view.zoom(eff);
    }
    let mut ts = tabs.borrow_mut();
    ts.last_view_change = std::time::Instant::now();
    if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
        t.view = Some(view);
        t.view_gen = view_gen;
        t.shown = false;
        t.bounds = (init_w, init_h);
    }
}

/// Bounds + visibility only: used directly by window-resize events so dragging
/// the window edge never re-evaluates chrome JS (meta / page mode / tab list)
/// on every single WM_SIZE. `layout_tabs` calls it too, then does the JS sync.
fn resize_layout(tabs: &Shared<TabsState>, sheet: &SharedSheet, w: u32, h: u32, panel: bool) {
    let (cw, chh) = content_size(w, h, panel);
    let mut ts = tabs.borrow_mut();
    let mut sh = sheet.borrow_mut();
    let content_visible = !ts.modal_open && !sh.open;
    let active = ts.active;
    // only reveal the sheet once its shell (all built-in pages) has loaded
    // and, for History / Downloads, its first worker payload has landed:
    // until then the current page stays on screen behind it, so opening
    // Settings / History / Downloads never flashes an empty frame or a
    // loading state. (sh.shown keeps an already-visible sheet on screen when
    // switching pages; SheetReveal releases the gate if a worker is slow.)
    let data_ok = match sh.kind.as_str() {
        "history" => sh.hist_loaded,
        "downloads" => sh.dl_loaded,
        _ => true,
    };
    let sheet_want = sh.open && !ts.modal_open && sh.ready && (sh.shown || data_ok);

    if let Some(sv) = sh.view.clone() {
        if sh.bounds != (cw, chh) {
            let _ = sv.set_bounds(Rect {
                position: PhysicalPosition::new(SIDEBAR_W as f64, content_top()).into(),
                size: PhysicalSize::new(cw, chh).into(),
            });
            sh.bounds = (cw, chh);
        }
        // Opening: reveal the sheet BEFORE hiding the page underneath, so the
        // compositor never presents a frame with neither surface (the sheet
        // sits above the page webview, so this order is always safe).
        if sheet_want && !sh.shown {
            let _ = sv.set_visible(true);
            sh.shown = true;
            ts.last_view_change = std::time::Instant::now();
        }
    }
    let mut tab_shown = false;
    for t in ts.tabs.iter_mut() {
        let Some(v) = &t.view else { continue };
        // Only push geometry / visibility when they actually changed: every
        // SetBounds / SetIsVisible is a synchronous cross-process WebView2 call.
        if t.bounds != (cw, chh) {
            let _ = v.set_bounds(Rect {
                position: PhysicalPosition::new(SIDEBAR_W as f64, content_top()).into(),
                size: PhysicalSize::new(cw, chh).into(),
            });
            t.bounds = (cw, chh);
        }
        let want = t.id == active && content_visible;
        if t.shown != want {
            let _ = v.set_visible(want);
            t.shown = want;
            if want {
                tab_shown = true;
            }
        }
    }
    if tab_shown {
        ts.last_view_change = std::time::Instant::now();
    }
    // Closing: the page is already visible again, now drop the sheet.
    if let Some(sv) = sh.view.clone()
        && !sheet_want
        && sh.shown
    {
        let _ = sv.set_visible(false);
        sh.shown = false;
    }
}

/// Resize tabs, keep only the visible one showing, sync address bar + strip.
/// While a built-in sheet (Settings / History / Downloads) is open it covers
/// the content area and the active tab's page is hidden behind it - the tabs
/// themselves are untouched.
fn layout_tabs(
    tabs: &Shared<TabsState>,
    chrome: &Rc<WebView>,
    w: u32,
    h: u32,
    panel: bool,
    sheet: &SharedSheet,
) {
    resize_layout(tabs, sheet, w, h, panel);
    // One batched evaluate keeps the chrome layer in sync (meta + sheet hint +
    // page mode + tab list) instead of four separate ExecuteScript round-trips.
    let mut js = String::with_capacity(512);
    {
        let ts = tabs.borrow();
        let sh = sheet.borrow();
        // one scan for both the meta block and the home/web mode
        let active = ts.tabs.iter().find(|t| t.id == ts.active);
        if sh.open {
            // built-in sheet: blank address bar / no star / no zoom chip
            js.push_str("window.ferrumMeta&&window.ferrumMeta(\"\",1.0,false);");
        } else if let Some(active) = active {
            js.push_str("window.ferrumMeta&&window.ferrumMeta(\"");
            push_js_str(&mut js, &active.url);
            let _ = write!(js, "\",{:.2},{});", active.zoom, is_bookmarked(&active.url));
        }
        js.push_str("window.ferrumSheet&&window.ferrumSheet(\"");
        if sh.open {
            push_json_str(&mut js, &sh.kind);
        }
        js.push_str("\");");
        let is_home = !sh.open && active.map(|t| t.internal == "home").unwrap_or(true);
        js.push_str("window.ferrumPage&&window.ferrumPage(\"");
        js.push_str(if is_home { "home" } else { "web" });
        js.push_str("\");");
        // Back / Forward arrows dim when there is nowhere to go (with a sheet
        // open Back closes the sheet, so it stays available)
        let (can_back, can_fwd) = if sh.open {
            (true, false)
        } else {
            active
                .and_then(|t| t.view.as_ref())
                .map(|v| {
                    (
                        v.can_go_back().unwrap_or(false),
                        v.can_go_forward().unwrap_or(false),
                    )
                })
                .unwrap_or((false, false))
        };
        let _ = write!(
            js,
            "window.ferrumNavState&&window.ferrumNavState({can_back},{can_fwd});"
        );
    }
    js.push_str("window.ferrumTabs&&window.ferrumTabs(");
    push_tabs_json(&mut js, tabs);
    js.push_str(");");
    let _ = chrome.evaluate_script(&js);
    save_session(tabs);
}

/// Light the loading bead / Stop button / molten edge the moment the browser
/// itself starts a web navigation (address bar, Home search, tiles, Reload):
/// init.js only reports `load|1` once the new document starts arriving, so a
/// slow server used to sit with no visible feedback for seconds.
fn push_tab_loading(chrome: Option<&WebView>, id: u64) {
    if let Some(c) = chrome {
        let _ = c.evaluate_script(&format!(
            "window.ferrumTabLoad && window.ferrumTabLoad({id}, true)"
        ));
    }
}

/// Push Back / Forward availability for the active view to the chrome arrows.
/// Cheap enough to call on every navigation commit / load finish / page
/// announcement (two WebView2 state reads + one tiny script evaluate).
fn push_nav_state(chrome: &WebView, tabs: &Shared<TabsState>, sheet: &SharedSheet) {
    let (can_back, can_fwd) = {
        let sh = sheet.borrow();
        if sh.open {
            (true, false)
        } else {
            let ts = tabs.borrow();
            ts.tabs
                .iter()
                .find(|t| t.id == ts.active)
                .and_then(|t| t.view.as_ref())
                .map(|v| {
                    (
                        v.can_go_back().unwrap_or(false),
                        v.can_go_forward().unwrap_or(false),
                    )
                })
                .unwrap_or((false, false))
        }
    };
    let _ = chrome.evaluate_script(&format!(
        "window.ferrumNavState && window.ferrumNavState({can_back}, {can_fwd})"
    ));
}

/// Tell the chrome layer what kind of page is visible. The WebGL shader only
/// runs on the Home page; every other page / built-in sheet gets a near-free
/// CSS ambient instead.
fn push_page_mode(chrome: &WebView, tabs: &Shared<TabsState>, sheet: &SharedSheet) {
    let is_home = {
        let sh = sheet.borrow();
        if sh.open {
            false
        } else {
            let ts = tabs.borrow();
            ts.tabs
                .iter()
                .find(|t| t.id == ts.active)
                .map(|t| t.internal == "home")
                .unwrap_or(true)
        }
    };
    let mode = if is_home { "home" } else { "web" };
    let _ = chrome.evaluate_script(&format!(
        "window.ferrumPage && window.ferrumPage(\"{mode}\")"
    ));
}

/// Append the JSON array of the visible tabs (spare pre-warmed tabs are never
/// listed) straight into `out`, with no temporary per-tab strings.
fn push_tabs_json(out: &mut String, tabs: &Shared<TabsState>) {
    let ts = tabs.borrow();
    out.push('[');
    let mut first = true;
    for t in ts.tabs.iter().filter(|t| !t.spare) {
        if !first {
            out.push(',');
        }
        first = false;
        let _ = write!(out, "{{\"id\":{},\"title\":\"", t.id);
        push_json_str(out, &t.title);
        out.push_str("\",\"active\":");
        out.push_str(if t.id == ts.active { "true" } else { "false" });
        out.push_str(",\"url\":\"");
        push_json_str(out, &t.url);
        out.push_str("\",\"internal\":\"");
        push_json_str(out, &t.internal);
        out.push_str("\"}");
    }
    out.push(']');
}

/// Push the full tab list to the chrome tab strip.
fn push_tabs(chrome_slot: &Shared<Option<Rc<WebView>>>, tabs: &Shared<TabsState>) {
    let chrome = chrome_slot.borrow().clone();
    if let Some(c) = chrome {
        push_tabs_slot(&c, tabs);
    }
}

fn push_tabs_slot(chrome: &Rc<WebView>, tabs: &Shared<TabsState>) {
    push_tabs_to(chrome, tabs);
}

fn push_tabs_to(chrome: &WebView, tabs: &Shared<TabsState>) {
    let mut js = String::with_capacity(256);
    js.push_str("window.ferrumTabs && window.ferrumTabs(");
    push_tabs_json(&mut js, tabs);
    js.push(')');
    let _ = chrome.evaluate_script(&js);
}

/// Run a closure with the active tab's webview, if it exists.
fn with_active(tabs: &Shared<TabsState>, f: impl FnOnce(&WebView)) {
    let active = tabs.borrow().active;
    let v = tabs
        .borrow()
        .tabs
        .iter()
        .find(|t| t.id == active)
        .and_then(|t| t.view.clone());
    if let Some(v) = v {
        f(&v);
    }
}

/// The active tab's webview, if it has one.
fn active_view(tabs: &Shared<TabsState>) -> Option<Rc<WebView>> {
    let active = tabs.borrow().active;
    tabs.borrow()
        .tabs
        .iter()
        .find(|t| t.id == active)
        .and_then(|t| t.view.clone())
}

/// Hand keyboard focus to whichever webview is actually on screen: the sheet
/// while it is open, otherwise the active tab (or the chrome layer when a
/// chrome-layer modal is up). Without this, hiding a focused webview (closing
/// a sheet, switching / opening tabs) leaves key events going to a hidden
/// view, so shortcuts like Ctrl+T stop responding until something is clicked.
fn focus_visible(chrome: &Rc<WebView>, tabs: &Shared<TabsState>, sheet: &SharedSheet) {
    let ts = tabs.borrow();
    let sh = sheet.borrow();
    if ts.modal_open {
        let _ = chrome.focus();
    } else if sh.open {
        if let Some(v) = &sh.view {
            let _ = v.focus();
        }
    } else if let Some(v) = ts
        .tabs
        .iter()
        .find(|t| t.id == ts.active)
        .and_then(|t| t.view.as_ref())
    {
        let _ = v.focus();
    } else {
        let _ = chrome.focus();
    }
}

/// Hide the find bar and clear its highlight on the visible page — called on
/// tab switches, navigations and reloads.
fn reset_find(chrome: &WebView, tabs: &Shared<TabsState>, sheet: &SharedSheet) {
    if let Some(v) = active_view(tabs) {
        let _ = v.evaluate_script("window.__feFind && window.__feFind(\"\", 0)");
    }
    if let Some(v) = sheet.borrow().view.clone() {
        let _ = v.evaluate_script("window.__feFind && window.__feFind(\"\", 0)");
    }
    let _ = chrome.evaluate_script("window.ferrumFindClose && window.ferrumFindClose()");
}

/// Navigate the active tab ("home" or URL/search).
fn nav_active(tabs: &Shared<TabsState>, arg: &str, chrome: Option<&WebView>, sheet: &SharedSheet) {
    let active = tabs.borrow().active;
    let view = tabs
        .borrow()
        .tabs
        .iter()
        .find(|t| t.id == active)
        .and_then(|t| t.view.clone());
    if let Some(v) = view {
        apply_internal_state(tabs, active, arg);
        do_nav(&v, arg, chrome);
        let is_internal = matches!(arg, "home" | "history" | "settings" | "downloads");
        if !is_internal {
            push_tab_loading(chrome, active);
        }
        if let Some(c) = chrome {
            push_tabs_to(c, tabs);
            push_page_mode(c, tabs, sheet);
            if is_internal {
                let _ = c.evaluate_script("window.ferrumUrl && window.ferrumUrl(\"\")");
            }
        }
    }
}

/// Update a tab when navigating to a built-in page ("home" / "history" /
/// "settings"); any other target is a normal web URL.
fn apply_internal_state(tabs: &Shared<TabsState>, id: u64, arg: &str) {
    let mut ts = tabs.borrow_mut();
    if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
        match arg {
            "home" | "history" | "settings" | "downloads" => {
                t.internal = arg.to_string();
                t.is_home = arg == "home";
                t.offline = false;
                t.url.clear();
                t.hist_url.clear();
                t.title = internal_title(arg).to_string();
            }
            _ => {
                t.internal.clear();
                t.is_home = false;
                t.offline = false;
            }
        }
    }
}

/// Reload the active tab without blanking an injected page.
fn reload_active(tabs: &Shared<TabsState>, chrome: Option<&WebView>) {
    let active = tabs.borrow().active;
    let found = tabs
        .borrow()
        .tabs
        .iter()
        .find(|t| t.id == active)
        .map(|t| (t.view.clone(), t.internal.clone(), t.offline, t.url.clone()));
    if let Some((Some(v), internal, offline, url)) = found {
        if offline && !url.is_empty() {
            // the offline page has no engine document of its own to reload:
            // retry the address that failed (and let success log history again)
            if let Some(t) = tabs.borrow_mut().tabs.iter_mut().find(|t| t.id == active) {
                t.offline = false;
                t.hist_url.clear();
            }
            do_nav(&v, &url, chrome);
            push_tab_loading(chrome, active);
            return;
        }
        apply_view_surface(&v, if internal == "home" { "home" } else { "" });
        match internal_page_html(&internal) {
            Some(html) => {
                let _ = v.load_html(&html);
            }
            None => {
                push_tab_loading(chrome, active);
                let _ = v.evaluate_script("location.reload()");
            }
        }
        if let Some(c) = chrome {
            let _ = c.evaluate_script("window.ferrumProgress && window.ferrumProgress(true)");
        }
    }
}

// ---- per-site zoom (%APPDATA%\ferrum\zoom.txt) ------------------------------
// One "host<TAB>factor" line per site the user left zoomed away from 100%.
// The factor is the relative step stored on Tab::zoom (1.20 = "120%" on the
// zoom chip, scaled by ZOOM_BASE for the webview itself). It follows the site
// across tabs, reloads, Back/Forward, ghost wake-ups and restarts; zooming
// back to 100% deletes the line. Built-in pages (Home etc.) have no host and
// are never remembered.

const SITE_ZOOM_MAX: usize = 500;

fn zoom_file() -> Option<std::path::PathBuf> {
    data_file("zoom.txt")
}

/// Host key a URL's zoom is stored under; None for built-in / non-web URLs.
fn site_zoom_key(url: &str) -> Option<String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    host_of(url).map(|h| h.into_owned())
}

fn parse_site_zoom(raw: &str) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    for line in raw.lines() {
        let Some((host, f)) = line.split_once('\t') else {
            continue;
        };
        let host = host.trim().to_ascii_lowercase();
        let Ok(v) = f.trim().parse::<f64>() else {
            continue;
        };
        let v = ((v * 10.0).round() / 10.0).clamp(0.25, 3.0);
        if host.is_empty() || host.len() > 96 || (v - 1.0).abs() < 0.001 {
            continue;
        }
        out.retain(|(h, _)| *h != host);
        out.push((host, v));
    }
    out
}

fn format_site_zoom(entries: &[(String, f64)]) -> String {
    let mut out = String::new();
    for (h, v) in entries {
        let _ = writeln!(out, "{h}\t{v:.2}");
    }
    out
}

/// Remembered zoom for the site a URL belongs to (None = 100%, no entry, or
/// not a real web page).
fn site_zoom_lookup(entries: &[(String, f64)], url: &str) -> Option<f64> {
    let key = site_zoom_key(url)?;
    entries.iter().find(|(h, _)| *h == key).map(|(_, v)| *v)
}

/// Record (or, at 100%, clear) a URL's site zoom in the map. Returns false for
/// URLs that have no site (built-in pages, empty).
fn site_zoom_store(entries: &mut Vec<(String, f64)>, url: &str, z: f64) -> bool {
    let Some(key) = site_zoom_key(url) else {
        return false;
    };
    entries.retain(|(h, _)| *h != key);
    if (z - 1.0).abs() >= 0.001 {
        if entries.len() >= SITE_ZOOM_MAX {
            entries.remove(0);
        }
        entries.push((key, z));
    }
    true
}

fn site_zoom_map() -> &'static Mutex<Vec<(String, f64)>> {
    static MAP: OnceLock<Mutex<Vec<(String, f64)>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let raw = zoom_file()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        Mutex::new(parse_site_zoom(&raw))
    })
}

fn site_zoom_get(url: &str) -> Option<f64> {
    let map = site_zoom_map().lock().ok()?;
    site_zoom_lookup(&map, url)
}

fn site_zoom_set(url: &str, z: f64) {
    let Ok(mut map) = site_zoom_map().lock() else {
        return;
    };
    if site_zoom_store(&mut map, url, z)
        && let Some(p) = zoom_file()
    {
        write_atomic(&p, format_site_zoom(&map).as_bytes());
    }
}

/// Page zoom in 10% steps relative to the ZOOM_BASE default (25%..300%),
/// ignored while a built-in sheet covers the page. The stored (relative)
/// factor is what the chip shows; the webview gets it scaled by ZOOM_BASE.
/// The choice is remembered per site (zoom.txt): stepping away from 100%
/// stores the factor for the active tab's host, Ctrl+0 clears it, and the
/// page "url" handler applies the stored factor whenever a tab lands on it.
fn zoom_active(tabs: &Shared<TabsState>, chrome: Option<&WebView>, arg: &str) {
    // Ctrl+wheel fires per wheel notch: one borrow + one scan for the
    // current factor and the view together
    let (active, cur, view, url) = {
        let ts = tabs.borrow();
        ts.tabs
            .iter()
            .find(|t| t.id == ts.active)
            .map(|t| (ts.active, t.zoom, t.view.clone(), t.url.clone()))
            .unwrap_or((ts.active, 1.0, None, String::new()))
    };
    let nz = match arg {
        "in" | "zoomin" => cur + 0.1,
        "out" | "zoomout" => cur - 0.1,
        _ => 1.0,
    };
    let nz = ((nz * 10.0).round() / 10.0).clamp(0.25, 3.0);
    if let Some(v) = view {
        let _ = v.zoom(nz * ZOOM_BASE);
    }
    if let Some(t) = tabs.borrow_mut().tabs.iter_mut().find(|t| t.id == active) {
        t.zoom = nz;
    }
    // remember the site's zoom; Home and other built-in pages have no host
    if !url.is_empty() {
        site_zoom_set(&url, nz);
    }
    if let Some(c) = chrome {
        // flash=true: show every step including 100% while the user zooms;
        // 100% fades back out on its own after a short pause
        let _ = c.evaluate_script(&format!(
            "window.ferrumZoom && window.ferrumZoom({:.2}, true)",
            nz
        ));
    }
}

/// Ctrl+Shift+D — the active page (or Home) in a fresh tab.
fn duplicate_active(tabs: &Shared<TabsState>, proxy: &tao::event_loop::EventLoopProxy<Msg>) {
    let active = tabs.borrow().active;
    let url = tabs
        .borrow()
        .tabs
        .iter()
        .find(|t| t.id == active)
        .map(|t| t.url.clone())
        .unwrap_or_default();
    let id = new_ghost_tab(
        tabs,
        if url.is_empty() {
            None
        } else {
            Some(url.as_str())
        },
    );
    let _ = proxy.send_event(Msg::TabSwitch(id));
}

/// Only real web pages can be bookmarked (Home, the built-in sheets and the
/// offline card's address are not http/https).
fn can_bookmark(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Star click / Ctrl+D: toggle the bookmark for the active tab and light up
/// (or dim) the address-bar star. No-op on Home and other non-web tabs.
fn toggle_bookmark_active(tabs: &Shared<TabsState>, chrome: Option<&WebView>) {
    let (url, title) = {
        let ts = tabs.borrow();
        let active = ts.active;
        ts.tabs
            .iter()
            .find(|t| t.id == active)
            .map(|t| (t.url.clone(), t.title.clone()))
            .unwrap_or_default()
    };
    if !can_bookmark(&url) {
        return;
    }
    let on = toggle_bookmark(&url, &title);
    if let Some(c) = chrome {
        let _ = c.evaluate_script(&format!(
            "window.ferrumBookmarkState && window.ferrumBookmarkState({})",
            on
        ));
    }
}

/// Browser shortcuts relayed from a page / sheet (init_script keydown): run the
/// common ones straight here instead of bouncing page -> shell -> chrome JS ->
/// shell (two extra IPC hops before a new tab, close or switch takes effect).
/// The address-bar / find-bar ones still live in the chrome layer's UI.
fn run_shortcut(
    name: &str,
    tabs: &Shared<TabsState>,
    chrome: Option<&WebView>,
    sheet: &SharedSheet,
    proxy: &tao::event_loop::EventLoopProxy<Msg>,
) {
    match name {
        "newtab" => {
            let _ = proxy.send_event(Msg::TabNew);
        }
        "reopen" => {
            let _ = proxy.send_event(Msg::ReopenClosed);
        }
        "duplicate" => duplicate_active(tabs, proxy),
        // Ctrl+D: same toggle as clicking the star in the address bar
        "bookmark" => toggle_bookmark_active(tabs, chrome),
        "fullscreen" => {
            let _ = proxy.send_event(Msg::Fullscreen);
        }
        "nexttab" | "prevtab" => {
            let dir: isize = if name == "nexttab" { 1 } else { -1 };
            let next_id = {
                let ts = tabs.borrow();
                let ids: Vec<u64> = ts.tabs.iter().filter(|t| !t.spare).map(|t| t.id).collect();
                if ids.len() < 2 {
                    None
                } else {
                    let at = ids
                        .iter()
                        .position(|id| *id == ts.active)
                        .map(|i| i as isize)
                        .unwrap_or(-1);
                    let n = ids.len() as isize;
                    Some(ids[(((at + dir) % n + n) % n) as usize])
                }
            };
            if let Some(id) = next_id {
                let _ = proxy.send_event(Msg::TabSwitch(id));
            }
        }
        "close" => {
            let active = tabs.borrow().active;
            if active != 0 {
                let _ = proxy.send_event(Msg::TabClose(active));
            }
        }
        "history" => {
            let _ = proxy.send_event(Msg::Sheet("history".to_string()));
        }
        "downloads" => {
            let _ = proxy.send_event(Msg::Sheet("downloads".to_string()));
        }
        "reload" => {
            if sheet.borrow().open {
                let _ = proxy.send_event(Msg::SheetReload);
            } else {
                if let Some(c) = chrome {
                    reset_find(c, tabs, sheet);
                }
                reload_active(tabs, chrome);
            }
        }
        "back" => {
            if sheet.borrow().open {
                let _ = proxy.send_event(Msg::Sheet("close".to_string()));
            } else {
                if let Some(c) = chrome {
                    reset_find(c, tabs, sheet);
                }
                with_active(tabs, |v| {
                    let _ = v.go_back();
                });
            }
        }
        "forward" => {
            if !sheet.borrow().open {
                if let Some(c) = chrome {
                    reset_find(c, tabs, sheet);
                }
                with_active(tabs, |v| {
                    let _ = v.go_forward();
                });
            }
        }
        "zoomin" | "zoomout" | "zoomreset" => {
            if !sheet.borrow().open {
                zoom_active(tabs, chrome, name);
            }
        }
        "locate" | "find" => {
            // focus the chrome layer at the OS level first: focusing the address
            // bar / find input inside its DOM alone leaves the keyboard on the page
            if let Some(c) = chrome {
                let _ = c.focus();
                let _ = c.evaluate_script(&format!(
                    "window.ferrumShortcut && window.ferrumShortcut(\"{name}\")"
                ));
            }
        }
        "esc" => {
            // Esc from a focused web page: run the chrome layer's dismiss
            // hierarchy (find -> panel -> sheet -> fullscreen -> stop loading)
            // without moving keyboard focus off the page
            if let Some(c) = chrome {
                let _ =
                    c.evaluate_script("window.ferrumShortcut && window.ferrumShortcut(\"esc\")");
            }
        }
        _ => {}
    }
}

// --- helpers ---------------------------------------------------------

/// WebView2's built-in context menu ("Save image as", "Refresh", "Print",
/// "Emoji" / "Paste" text-edit items...) is the Edge menu. Over Ferrum's own
/// UI - chrome layer, Home, the Settings/History/Downloads sheets, the offline
/// card - it looks foreign: right-clicking a tab offered to "Save image as" the
/// favicon. Views that only ever show Ferrum HTML (the chrome layer and the
/// sheet shell) turn the engine menu off here, once, at creation. Tab views
/// mix Home and real websites, so they are left at the WebView2 default and
/// Ferrum's own documents suppress the menu in JS instead (init.js / the
/// offline card script) - a view reused between Home and a website then keeps
/// the page menu on websites and never shows it over Home.
fn set_default_context_menus(view: &WebView, enabled: bool) {
    use wry::WebViewExtWindows;
    unsafe {
        if let Ok(core) = view.controller().CoreWebView2()
            && let Ok(settings) = core.Settings()
        {
            let _ = settings.SetAreDefaultContextMenusEnabled(enabled);
        }
    }
}

/// Web tab webviews get an opaque dark default surface (PAGE_BG): WebView2
/// presents it while a navigation loads / before the first paint, so pages
/// never show a white frame. Home is the one transparent case - the chrome
/// layer's shader sits behind it and must show through.
fn apply_view_surface(view: &WebView, internal: &str) {
    let bg = if internal == "home" {
        (0, 0, 0, 0)
    } else {
        PAGE_BG
    };
    let _ = view.set_background_color(bg);
}

fn do_nav(view: &WebView, arg: &str, chrome: Option<&WebView>) {
    if let Some(html) = internal_page_html(arg) {
        apply_view_surface(view, if arg == "home" { "home" } else { "" });
        let _ = view.load_html(&html);
        if let Some(c) = chrome {
            let _ = c.evaluate_script("window.ferrumUrl && window.ferrumUrl(\"\")");
        }
    } else {
        apply_view_surface(view, "");
        let url = normalize_input(arg);
        let _ = view.load_url(&url);
        // no manual pour here: the page's own load|1 (init.js) starts the
        // molten edge the moment the document begins and stops it at
        // DOMContentLoaded - a manual start here would double-trigger it
    }
}

/// "https://www.youtube.com:443/watch?v=x" -> "youtube.com".
/// Borrowed when the host needs no change (plain lowercase ASCII, no
/// "www.") — the 100k-row history build calls this once per row and the
/// common case allocates nothing. Uppercase / non-ASCII hosts take the
/// owned path so lowercasing and "www." stripping stay byte-exact.
fn host_of(url: &str) -> Option<std::borrow::Cow<'_, str>> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?; // drop any "user:pass@"
    let raw = hostport.split(':').next()?; // drop ":port"
    if raw.is_ascii() && !raw.bytes().any(|b| b.is_ascii_uppercase()) {
        return match raw.strip_prefix("www.") {
            Some(h) if !h.is_empty() => Some(std::borrow::Cow::Borrowed(h)),
            Some(_) => None, // exactly "www." — the slow path also yields empty
            None if !raw.is_empty() => Some(std::borrow::Cow::Borrowed(raw)),
            None => None,
        };
    }
    let lower = raw.to_lowercase(); // before stripping "www." so "WWW." matches too
    let host = lower.strip_prefix("www.").unwrap_or(&lower);
    if host.is_empty() {
        None
    } else {
        Some(std::borrow::Cow::Owned(host.to_string()))
    }
}

/// Escape a string for a double-quoted JS string literal inside evaluate_script.
/// Astral characters (emoji in URLs / passwords / titles) become surrogate
/// pairs; control characters are escaped too so nothing can break out.
fn push_js_str(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push(' '),
            '\r' => {}
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if (c as u32) > 0xFFFF => {
                let v = c as u32 - 0x10000;
                let _ = write!(
                    out,
                    "\\u{:04x}\\u{:04x}",
                    0xD800 + (v >> 10),
                    0xDC00 + (v & 0x3FF)
                );
            }
            c if (c as u32) < 128 || c.is_alphanumeric() => out.push(c),
            c => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
        }
    }
}

fn js_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    push_js_str(&mut out, s);
    out
}

/// Escape text for interpolation into HTML (offline page host / message).
fn html_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// "http://user@127.0.0.1:8799/x?y" -> "127.0.0.1:8799" (host + port as typed,
/// for the offline page pill); falls back to the whole URL when unparseable.
fn authority_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = auth.rsplit('@').next().unwrap_or(auth);
    if hostport.is_empty() {
        url.to_string()
    } else {
        hostport.to_string()
    }
}

/// Friendly explanation + the familiar Chromium error code for a failed
/// WebView2 navigation status.
fn offline_copy(status: i32, host: &str) -> (String, &'static str) {
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    match COREWEBVIEW2_WEB_ERROR_STATUS(status) {
        // WebView2 reports a refused connection (ERR_CONNECTION_REFUSED) as
        // UNKNOWN, so both map to the familiar "refused to connect" copy.
        COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT | COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN => (
            format!(
                "{host} refused to connect or didn't answer. The site may be down, or nothing is listening on that port."
            ),
            "ERR_CONNECTION_REFUSED",
        ),
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => (
            format!("We couldn't find {host}. Check the address for typos."),
            "ERR_NAME_NOT_RESOLVED",
        ),
        COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => (
            format!("{host} took too long to respond."),
            "ERR_CONNECTION_TIMED_OUT",
        ),
        COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => (
            "You're offline. Check your internet connection, then try again.".to_string(),
            "ERR_INTERNET_DISCONNECTED",
        ),
        COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE => (
            format!("{host} is unreachable right now. Try again in a moment."),
            "ERR_ADDRESS_UNREACHABLE",
        ),
        COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET
        | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED => (
            format!("The connection to {host} was interrupted before the page could load."),
            "ERR_CONNECTION_RESET",
        ),
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CLIENT_CERTIFICATE_CONTAINS_ERRORS => (
            format!("The connection to {host} isn't secure: its certificate couldn't be verified."),
            "ERR_CERT_AUTHORITY_INVALID",
        ),
        COREWEBVIEW2_WEB_ERROR_STATUS_ERROR_HTTP_INVALID_SERVER_RESPONSE => (
            format!("{host} sent a response Ferrum couldn't read."),
            "ERR_INVALID_HTTP_RESPONSE",
        ),
        _ => (
            format!(
                "The page at {host} couldn't be loaded. Check the address and your connection, then try again."
            ),
            "ERR_FAILED",
        ),
    }
}

/// Static shell of the in-tab offline page (Ferrum dark glass, oxide accents).
/// @@TITLE@@ / @@HOST@@ / @@MSG@@ / @@CODE@@ are filled per failure.
const OFFLINE_PAGE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="color-scheme" content="dark">
<title>@@TITLE@@</title>
<style>
  :root {
    --bone: #e8e6e3; --muted: #98a0a8; --oxide: #c96b4a; --oxide-hi: #e8977a; --oxide-dim: #8a4a34;
    --line: #2a3038; --card: rgba(20,23,27,.62);
    --ease: cubic-bezier(.22,1,.36,1); --ease-std: cubic-bezier(.2,0,0,1); --ease-spring: cubic-bezier(.34,1.56,.64,1);
  }
  * { margin: 0; padding: 0; box-sizing: border-box; }
  html { color-scheme: dark; height: 100%; }
  body {
    min-height: 100%; display: flex; align-items: center; justify-content: center;
    padding: 40px 28px;
    font-family: "Segoe UI", system-ui, sans-serif; color: var(--bone);
    background:
      radial-gradient(900px 520px at 88% -12%, rgba(201,107,74,.14), transparent 62%),
      radial-gradient(760px 560px at -8% 112%, rgba(86,116,150,.15), transparent 60%),
      radial-gradient(520px 420px at 50% 38%, rgba(255,255,255,.028), transparent 70%),
      #101216;
    background-attachment: fixed;
    -webkit-font-smoothing: antialiased;
    user-select: none;
  }
  ::selection { background: rgba(201,107,74,.45); }
  ::-webkit-scrollbar { width: 8px; height: 8px; background: transparent; }
  ::-webkit-scrollbar-track, ::-webkit-scrollbar-track-piece, ::-webkit-scrollbar-corner { background: transparent; }
  ::-webkit-scrollbar-button { display: none; width: 0; height: 0; }
  ::-webkit-scrollbar-thumb {
    background-color: #232a33; border: 2px solid transparent; border-radius: 99px;
    background-clip: padding-box; min-height: 28px; min-width: 28px;
  }
  ::-webkit-scrollbar-thumb:hover { background-color: var(--oxide-dim); }
  .wrap { width: 100%; max-width: 520px; }
  .card {
    position: relative; overflow: hidden;
    background: linear-gradient(180deg, rgba(255,255,255,.04), rgba(255,255,255,0) 46%), var(--card);
    border: 1px solid rgba(255,255,255,.08); border-radius: 18px; padding: 30px 30px 26px;
    box-shadow: 0 14px 38px rgba(0,0,0,.34), inset 0 1px 0 rgba(255,255,255,.05);
    animation: rise .34s var(--ease) backwards;
  }
  @keyframes rise { from { opacity: 0; transform: translateY(8px) scale(.985); } to { opacity: 1; transform: none; } }
  .card::before {
    content: ''; position: absolute; top: 0; left: 0; right: 0; height: 2px;
    background: linear-gradient(90deg, transparent, var(--oxide), var(--oxide-hi), var(--oxide), transparent);
    opacity: .75;
  }
  .ring {
    width: 56px; height: 56px; margin-bottom: 18px; border-radius: 50%;
    display: flex; align-items: center; justify-content: center;
    background: rgba(20,23,27,.62); border: 1px solid rgba(255,255,255,.08);
    box-shadow: 0 10px 26px rgba(0,0,0,.3), 0 0 12px rgba(201,107,74,.35), 0 0 34px rgba(201,107,74,.16);
  }
  .ring svg { width: 26px; height: 26px; fill: none; stroke: var(--oxide); stroke-width: 1.9; stroke-linecap: round; stroke-linejoin: round; }
  h1 { font-size: 22px; font-weight: 700; letter-spacing: -.2px; line-height: 1.2; }
  .host {
    display: inline-block; max-width: 100%; margin-top: 11px; vertical-align: bottom;
    padding: 3px 9px; border-radius: 7px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
    font: 600 12.5px Consolas, "Cascadia Mono", monospace; color: var(--oxide-hi);
    background: rgba(201,107,74,.08); border: 1px solid rgba(201,107,74,.28);
  }
  .msg { margin-top: 14px; font-size: 13.5px; line-height: 1.55; color: var(--muted); }
  .code { margin-top: 10px; font: 11px Consolas, "Cascadia Mono", monospace; letter-spacing: .3px; color: var(--muted); opacity: .72; }
  .actions { display: flex; flex-wrap: wrap; gap: 10px; margin-top: 22px; }
  .btn {
    height: 36px; padding: 0 16px; border-radius: 10px; cursor: pointer;
    display: inline-flex; align-items: center; gap: 7px;
    font: 600 13px "Segoe UI", system-ui, sans-serif; color: var(--bone);
    background: rgba(20,23,27,.6); border: 1px solid var(--line);
    transition: border-color .16s var(--ease-std), box-shadow .2s var(--ease-std), background .16s var(--ease-std), transform .26s var(--ease-spring);
  }
  .btn svg { width: 14px; height: 14px; fill: none; stroke: currentColor; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; }
  .btn:hover { border-color: var(--oxide); background: #1f242b; box-shadow: 0 0 12px rgba(201,107,74,.4); }
  .btn:active { transform: scale(.95); }
  .btn:focus-visible { outline: 1px solid var(--oxide); outline-offset: 2px; }
  .btn.pri {
    border-color: var(--oxide-dim); color: #fff6f0;
    background: linear-gradient(180deg, #d07653, #b85b3d);
    box-shadow: 0 2px 10px rgba(201,107,74,.28), 0 0 18px rgba(201,107,74,.16), inset 0 1px 0 rgba(255,255,255,.18);
  }
  .btn.pri:hover { border-color: var(--oxide); background: linear-gradient(180deg, #de8460, #c46445); box-shadow: 0 0 18px rgba(201,107,74,.5), 0 0 36px rgba(201,107,74,.2); }
  .hint { margin-top: 16px; font: 11px Consolas, "Cascadia Mono", monospace; letter-spacing: .2px; color: var(--muted); opacity: .7; }
  @media (prefers-reduced-motion: reduce) { * { animation: none !important; transition: none !important; } }
  @media (max-width: 430px) {
    body { padding: 20px 12px; }
    .card { padding: 22px 18px 20px; border-radius: 16px; }
    h1 { font-size: 19px; }
    .ring { width: 48px; height: 48px; margin-bottom: 14px; }
    .actions .btn { flex: 1 1 auto; justify-content: center; }
  }
  /* squeezed page column (Fe Control open on a small window, or zoomed) */
  @media (max-width: 300px) {
    body { padding: 12px 8px; }
    .card { padding: 16px 12px 14px; border-radius: 14px; }
    .ring { width: 42px; height: 42px; margin-bottom: 12px; }
    .ring svg { width: 22px; height: 22px; }
    h1 { font-size: 16px; }
    .host { margin-top: 8px; padding: 2px 7px; font-size: 11px; }
    .msg { margin-top: 10px; font-size: 12px; line-height: 1.45; }
    .code { margin-top: 8px; font-size: 10px; }
    .actions { gap: 8px; margin-top: 16px; }
    .actions .btn { flex: 1 1 100%; height: auto; min-height: 34px; padding: 7px 10px; white-space: normal; line-height: 1.2; justify-content: center; }
    .hint { margin-top: 12px; font-size: 10px; line-height: 1.4; }
  }
</style>
</head>
<body>
<div class="wrap">
  <div class="card">
    <div class="ring"><svg viewBox="0 0 24 24"><path d="M4 4l16 16"/><path d="M8.5 5.5A8 8 0 0 1 20 12c0 1.2-.3 2.4-.8 3.4M15.5 18.5A8 8 0 0 1 4 12c0-1.2.3-2.4.8-3.4"/><path d="M12 9v4"/><circle cx="12" cy="15.8" r=".6" fill="currentColor" stroke="none"/></svg></div>
    <h1>This site can't be reached</h1>
    <div class="host">@@HOST@@</div>
    <p class="msg">@@MSG@@</p>
    <div class="code">@@CODE@@</div>
    <div class="actions">
      <button class="btn pri" id="retry" type="button" title="Try this address again">
        <svg viewBox="0 0 24 24"><path d="M20 11a8 8 0 1 0-2.34 5.66M20 11V6m0 5h-5"/></svg>Try again
      </button>
      <button class="btn" id="home" type="button" title="Go to the Home page">
        <svg viewBox="0 0 24 24"><path d="M3 11.5 12 4l9 7.5"/><path d="M5.5 10v10h4.5v-5.5h4V20h4.5V10"/></svg>Go home
      </button>
    </div>
    <div class="hint">Check the address or your connection, then try again.</div>
  </div>
</div>
</body>
</html>
"#;

/// The in-tab offline page for a failed navigation to `url`.
fn offline_page_html(url: &str, status: i32) -> String {
    let title = host_of(url)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|| url.to_string());
    let shown = authority_of(url);
    let (msg, code) = offline_copy(status, &shown);
    OFFLINE_PAGE
        .replace("@@TITLE@@", &html_esc(&title))
        .replace("@@HOST@@", &html_esc(&shown))
        .replace("@@MSG@@", &html_esc(&msg))
        .replace("@@CODE@@", &html_esc(code))
}

/// Script that swaps the engine's error document for `offline_page_html` in
/// place (document.write keeps the current history entry). Navigating to the
/// page with load_html would push a second entry on top of the failed URL, so
/// Back would land on the failed entry, fail again and trap the tab on the
/// offline page. In place, Back goes straight to the page before the failure
/// and Forward returns to this card.
///
/// Runs on the error document. init.js did run there when the engine created
/// the document (so `__feFind` and `__feFsToast` live on `window`), but
/// document.open() - the whole point of swapping the document in place - drops
/// every event listener registered on the window. The context-menu guard, the
/// key relay, Ctrl+wheel zoom, Esc relay and buttons are therefore installed
/// again here, mirroring init.js so the offline card answers the keyboard like
/// any other page: Ctrl+T/W/L/R/F/H/J, Ctrl+D, Ctrl+Tab, Ctrl+Shift+T/D,
/// Ctrl +/-/0, F5, F11, Alt+Left/Right and the mouse Back/Forward side buttons
/// (button 3/4). Posts go through wry's `window.ipc` when present
/// (it is on the error document) and fall back to WebView2's native bridge
/// otherwise.
fn offline_page_script(url: &str, status: i32) -> String {
    let html = offline_page_html(url, status);
    format!(
        "(function(){{var d=document;d.open();d.write(\"{html}\");d.close();\
function post(m){{try{{if(window.ipc){{window.ipc.postMessage(m);return;}}}}catch(e){{}}try{{window.chrome.webview.postMessage(m);}}catch(e2){{}}}}\
var r=d.getElementById('retry');if(r)r.onclick=function(){{post('retry|');}};\
var h=d.getElementById('home');if(h)h.onclick=function(){{post('nav|home');}};\
addEventListener('contextmenu',function(e){{e.preventDefault();}},true);\
addEventListener('keydown',function(e){{\
if(e.key==='Enter'&&!e.defaultPrevented&&e.target===d.body){{e.preventDefault();post('retry|');return;}}\
if(e.key==='Escape'&&!e.defaultPrevented&&!e.ctrlKey&&!e.metaKey&&!e.altKey&&!e.shiftKey){{setTimeout(function(){{if(!e.defaultPrevented)post('shortcut|esc');}},0);return;}}\
var mod=e.ctrlKey||e.metaKey,k=(e.key||'').toLowerCase(),code=e.code||'',n='';\
if(e.altKey&&!mod&&e.key==='ArrowLeft')n='back';\
else if(e.altKey&&!mod&&e.key==='ArrowRight')n='forward';\
else if(e.key==='F5'&&!mod)n='reload';\
else if(e.key==='F11'&&!mod)n='fullscreen';\
else if(mod&&e.key==='Tab')n=e.shiftKey?'prevtab':'nexttab';\
else if(mod&&e.shiftKey&&k==='t')n='reopen';\
else if(mod&&e.shiftKey&&k==='d')n='duplicate';\
else if(mod&&!e.shiftKey&&k==='d')n='bookmark';\
else if(mod&&!e.shiftKey&&k==='t')n='newtab';\
else if(mod&&!e.shiftKey&&k==='w')n='close';\
else if(mod&&!e.shiftKey&&k==='l')n='locate';\
else if(mod&&!e.shiftKey&&k==='r')n='reload';\
else if(mod&&!e.shiftKey&&k==='f')n='find';\
else if(mod&&!e.shiftKey&&k==='h')n='history';\
else if(mod&&!e.shiftKey&&k==='j')n='downloads';\
else if(mod&&(k==='='||k==='+'||code==='NumpadAdd'))n='zoomin';\
else if(mod&&(k==='-'||k==='_'||code==='NumpadSubtract'))n='zoomout';\
else if(mod&&(k==='0'||code==='Numpad0'))n='zoomreset';\
if(!n)return;e.preventDefault();e.stopPropagation();post('shortcut|'+n);\
}},true);\
['mousedown','mouseup','auxclick'].forEach(function(t){{addEventListener(t,function(e){{if(e.button!==3&&e.button!==4)return;e.preventDefault();e.stopPropagation();if(e.type==='auxclick')post('shortcut|'+(e.button===3?'back':'forward'));}},{{capture:true,passive:false}});}});\
addEventListener('wheel',function(e){{if(!e.ctrlKey||e.defaultPrevented)return;e.preventDefault();post('shortcut|'+(e.deltaY<0?'zoomin':'zoomout'));}},{{passive:false,capture:true}});\
}})();",
        html = js_str(&html)
    )
}

/// Where a page's new-window request (`target="_blank"`, `window.open(url)`)
/// should go: http(s) addresses open in a new Ferrum tab (like Ctrl+click),
/// an empty / about:blank popup becomes a new Home tab, and anything else
/// (mailto:, javascript:, blob:, ...) is ignored like before.
#[derive(Debug, PartialEq)]
enum NewWindowTarget<'a> {
    Url(&'a str),
    Home,
    Ignore,
}

fn new_window_target(url: &str) -> NewWindowTarget<'_> {
    let u = url.trim();
    if u.is_empty() || u.eq_ignore_ascii_case("about:blank") {
        return NewWindowTarget::Home;
    }
    let lower = u.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        NewWindowTarget::Url(u)
    } else {
        NewWindowTarget::Ignore
    }
}

/// Home page of the search engine picked in Settings (empty address bar).
fn search_home() -> &'static str {
    engine_home(SEARCH_ENGINE.load(Ordering::Relaxed))
}

fn normalize_input(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return search_home().to_string();
    }
    let looks_like_url = !s.contains(' ') && (s.contains('.') || s.contains(':'));
    if looks_like_url {
        if s.starts_with("http://") || s.starts_with("https://") {
            s.to_string()
        } else {
            format!("https://{}", s)
        }
    } else {
        // percent-encode the UTF-8 bytes (letters, digits and . _ - stay readable)
        // — the old char-as-hex code mangled non-ASCII searches ("中" → %4E2D)
        let mut q = String::with_capacity(s.len() * 2);
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
                q.push(b as char);
            } else {
                // no per-byte temporary: write the escape straight into q
                let _ = write!(q, "%{b:02X}");
            }
        }
        engine_search_url(SEARCH_ENGINE.load(Ordering::Relaxed), &q)
    }
}

// ---- session restore (%APPDATA%\ferrum\session.tsv: active \t url \t title) ----

/// `%APPDATA%\ferrum` — resolved once so repeated state-file access never hits
/// the environment block again.
fn data_dir() -> Option<&'static std::path::Path> {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        std::env::var("APPDATA")
            .ok()
            .map(|d| std::path::PathBuf::from(d).join("ferrum"))
    })
    .as_deref()
}

fn data_file(name: &str) -> Option<std::path::PathBuf> {
    data_dir().map(|d| d.join(name))
}

fn session_file() -> Option<std::path::PathBuf> {
    data_file("session.tsv")
}

// ---- window geometry (last normal rect + maximized state) ----------------
/// Last normal-state outer position + inner size seen by the resize / move
/// handlers. A maximized (or fullscreen) window reports the screen-covering
/// rect itself, so the rect to restore is tracked while the window is normal.
static WIN_NORMAL: Mutex<Option<(i32, i32, u32, u32)>> = Mutex::new(None);
/// Set at startup when the saved window was maximized; applied on reveal.
static WIN_START_MAX: AtomicBool = AtomicBool::new(false);

fn window_geom_file() -> Option<std::path::PathBuf> {
    data_file("window.txt")
}

/// Parse window.txt (`x=`, `y=`, `w=`, `h=`, `max=0|1`); None if anything is
/// missing or malformed, so a hand-edited file can only fall back to defaults.
fn parse_window_geom(text: &str) -> Option<(i32, i32, u32, u32, bool)> {
    let (mut x, mut y, mut w, mut h) = (None, None, None, None);
    let mut max = false;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "x" => x = v.parse::<i32>().ok(),
            "y" => y = v.parse::<i32>().ok(),
            "w" => w = v.parse::<u32>().ok(),
            "h" => h = v.parse::<u32>().ok(),
            "max" => max = v == "1",
            _ => {}
        }
    }
    Some((x?, y?, w?, h?, max))
}

/// Clamp a saved rect onto the monitor it overlapped most: size at least the
/// window minimum and at most that monitor's size, position fully inside it.
/// None when the rect doesn't touch any monitor (it lived on a display that is
/// no longer attached), so startup falls back to the default placement.
fn fit_window_geom(
    (x, y, w, h): (i32, i32, u32, u32),
    monitors: &[(i32, i32, u32, u32)],
    min_w: u32,
    min_h: u32,
) -> Option<(i32, i32, u32, u32)> {
    let (x1, y1, x2, y2) = (x as i64, y as i64, x as i64 + w as i64, y as i64 + h as i64);
    let mut best: Option<((i32, i32, u32, u32), i64)> = None;
    for &m in monitors {
        let (mx, my, mw, mh) = m;
        let ox = x2.min(mx as i64 + mw as i64) - x1.max(mx as i64);
        let oy = y2.min(my as i64 + mh as i64) - y1.max(my as i64);
        if ox <= 0 || oy <= 0 {
            continue;
        }
        let area = ox * oy;
        if best.is_none_or(|(_, a)| area > a) {
            best = Some((m, area));
        }
    }
    let (mx, my, mw, mh) = best?.0;
    let w = w.clamp(min_w.min(mw), mw);
    let h = h.clamp(min_h.min(mh), mh);
    let x = x1.clamp(mx as i64, mx as i64 + mw as i64 - w as i64) as i32;
    let y = y1.clamp(my as i64, my as i64 + mh as i64 - h as i64) as i32;
    Some((x, y, w, h))
}

/// Keep the latest normal-state rect; maximized / fullscreen sizes are ignored.
fn remember_window_geom(window: &tao::window::Window) {
    if window.is_maximized() || window.fullscreen().is_some() {
        return;
    }
    let Ok(pos) = window.outer_position() else {
        return;
    };
    let size = window.inner_size();
    if size.width < 200 || size.height < 150 {
        return;
    }
    *WIN_NORMAL.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((pos.x, pos.y, size.width, size.height));
}

/// Write the geometry on close: the remembered normal rect plus whether the
/// window is maximized right now.
fn save_window_geom(window: &tao::window::Window) {
    let maxed = window.is_maximized() && window.fullscreen().is_none();
    let rect = *WIN_NORMAL.lock().unwrap_or_else(|e| e.into_inner());
    let Some((x, y, w, h)) = rect else {
        return;
    };
    let Some(p) = window_geom_file() else {
        return;
    };
    let text = format!("x={x}\ny={y}\nw={w}\nh={h}\nmax={}\n", u8::from(maxed));
    write_atomic(&p, text.as_bytes());
}

/// First reveal after startup: a window that closed maximized reopens
/// maximized, applied together with the reveal (maximizing a hidden window
/// would show it before the chrome layer has painted).
fn reveal_window(window: &tao::window::Window) {
    if WIN_START_MAX.swap(false, Ordering::Relaxed) {
        window.set_maximized(true);
    }
    window.set_visible(true);
    window.set_focus();
}

/// Append every panic to %APPDATA%\ferrum\panic.log: the release exe has no
/// console, so a panic used to vanish and the window just disappeared. The
/// event loop also keeps running after one (catch_unwind in main) - this log
/// is how we find out what went wrong.
fn install_panic_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic".to_string()
        };
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_default();
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let bt = std::backtrace::Backtrace::force_capture();
        if let Some(p) = data_file("panic.log") {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::metadata(&p)
                .map(|m| m.len() > 262_144)
                .unwrap_or(false)
            {
                let _ = std::fs::write(&p, b"");
            }
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&p)
            {
                let line = format!("--- panic at {secs} [{thread}] {loc}\n{msg}\n{bt}\n");
                let _ = std::io::Write::write_all(&mut f, line.as_bytes());
            }
        }
        default(info);
    }));
}

static LAST_SESSION: Mutex<String> = Mutex::new(String::new());

/// Session writes are debounced by generation: a burst of opens/closes spawns
/// one writer per change, but each stands down unless it holds the newest
/// generation when its timer fires - so the file is written once, ~600 ms
/// after the last change, off the UI thread.
static SESSION_GEN: AtomicU64 = AtomicU64::new(0);

/// The session as TSV: one line per visible tab, the active one marked.
fn session_tsv(tabs: &Shared<TabsState>) -> String {
    let mut out = String::with_capacity(512);
    let ts = tabs.borrow();
    for t in ts.tabs.iter().filter(|t| !t.spare).take(30) {
        if t.url.is_empty() && t.internal.is_empty() {
            continue;
        }
        out.push_str(if t.id == ts.active { "1\t" } else { "0\t" });
        push_tsv(&mut out, &t.url);
        out.push('\t');
        push_tsv(&mut out, &t.title);
        out.push('\t');
        push_tsv(&mut out, &t.internal);
        out.push('\n');
    }
    out
}

/// Persist the open tabs so the next launch can bring them back as ghost tabs.
/// Skips the disk write when nothing changed (title updates call this a lot),
/// and defers the actual write so tab spam never touches the disk per event.
fn save_session(tabs: &Shared<TabsState>) {
    if !SETTING_SESSION.load(Ordering::Relaxed) {
        return;
    }
    let out = session_tsv(tabs);
    {
        let mut last = LAST_SESSION.lock().unwrap_or_else(|e| e.into_inner());
        if *last == out {
            return;
        }
        *last = out.clone();
    }
    let Some(p) = session_file() else { return };
    let seq = SESSION_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        if SESSION_GEN.load(Ordering::Relaxed) == seq {
            write_atomic(&p, out.as_bytes());
        }
    });
}

/// Write the session right now (window close - the debounced writer would die
/// with the process before its timer fired).
fn flush_session(tabs: &Shared<TabsState>) {
    if !SETTING_SESSION.load(Ordering::Relaxed) {
        return;
    }
    let out = session_tsv(tabs);
    *LAST_SESSION.lock().unwrap_or_else(|e| e.into_inner()) = out.clone();
    SESSION_GEN.fetch_add(1, Ordering::Relaxed);
    if let Some(p) = session_file() {
        write_atomic(&p, out.as_bytes());
    }
}

/// One parsed session.tsv row: `(active, url, title, internal)`.
/// Older sessions saved built-in pages as tabs - they are a sheet now, so
/// those rows are skipped.
fn parse_session(text: &str) -> Vec<(bool, String, String, String)> {
    let mut out = Vec::new();
    for line in text.lines().take(30) {
        let mut it = line.splitn(4, '\t');
        let act = it.next().unwrap_or("0") == "1";
        let url = it.next().unwrap_or("");
        let title = it.next().unwrap_or("");
        let internal = it.next().unwrap_or("");
        if matches!(internal, "settings" | "history" | "downloads") {
            continue;
        }
        out.push((
            act,
            url.to_string(),
            title.to_string(),
            internal.to_string(),
        ));
    }
    out
}

/// First tab at startup: restore the last session's tabs as ghost tabs (only the
/// saved active tab gets a webview), or a fresh Home tab when there is none.
fn restore_session_or_home(tabs: &Shared<TabsState>) -> u64 {
    if SETTING_SESSION.load(Ordering::Relaxed)
        && let Some(p) = session_file()
        && let Ok(t) = std::fs::read_to_string(p)
    {
        let mut ids: Vec<(u64, bool)> = Vec::new();
        for (act, url, title, internal) in parse_session(&t) {
            let id = new_ghost_tab(
                tabs,
                if internal == "home" || url.is_empty() {
                    None
                } else {
                    Some(url.as_str())
                },
            );
            if !title.is_empty()
                && let Some(tab) = tabs.borrow_mut().tabs.iter_mut().find(|x| x.id == id)
            {
                tab.title = title;
            }
            ids.push((id, act));
        }
        if !ids.is_empty() {
            let active = ids
                .iter()
                .find(|(_, a)| *a)
                .map(|(id, _)| *id)
                .unwrap_or(ids[0].0);
            set_active_tab(&mut tabs.borrow_mut(), active);
            return active;
        }
    }
    new_ghost_tab(tabs, None)
}

// --- process-tree accounting (the browser's true cost) ------------------

/// The process `me` plus all of its descendants. Pure helper (unit-tested):
/// builds a parent -> children index once instead of scanning the whole
/// process list for every node of the tree on each 1 Hz stats tick.
fn collect_descendants(me: u32, pairs: &[(u32, u32)]) -> Vec<u32> {
    let mut children: std::collections::HashMap<u32, Vec<u32>> =
        std::collections::HashMap::with_capacity(pairs.len());
    for &(pid, ppid) in pairs {
        children.entry(ppid).or_default().push(pid);
    }
    let mut tree: Vec<u32> = vec![me];
    let mut i = 0;
    while i < tree.len() {
        let cur = tree[i];
        if let Some(kids) = children.get(&cur) {
            for &pid in kids {
                if !tree.contains(&pid) {
                    tree.push(pid);
                }
            }
        }
        i += 1;
    }
    tree
}

/// Prefix of SYSTEM_PROCESS_INFORMATION (Win64) - only the fields needed to
/// walk the process list are declared; the offsets follow the Windows SDK
/// struct (NextEntryOffset, thread counts, times, UNICODE_STRING ImageName,
/// BasePriority, UniqueProcessId, InheritedFromUniqueProcessId).
#[repr(C)]
#[derive(Clone, Copy)]
struct SystemProcessInfoHead {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: i64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: [u8; 16], // UNICODE_STRING { Length, MaximumLength, Buffer }
    base_priority: i32,
    _reserved: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
}

/// Parse the SYSTEM_PROCESS_INFORMATION list returned by the kernel into
/// (pid, parent pid) pairs. Pure helper (unit-tested with a synthetic buffer).
fn parse_process_pairs(buf: &[u8]) -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(256);
    let mut off = 0usize;
    while off + std::mem::size_of::<SystemProcessInfoHead>() <= buf.len() {
        // SAFETY: bounds checked above; read_unaligned keeps this sound for
        // any buffer alignment (the kernel's buffer is 8-byte aligned).
        let e = unsafe {
            std::ptr::read_unaligned(buf.as_ptr().add(off) as *const SystemProcessInfoHead)
        };
        out.push((
            e.unique_process_id as u32,
            e.inherited_from_unique_process_id as u32,
        ));
        let next = e.next_entry_offset as usize;
        if next == 0 {
            break;
        }
        match off.checked_add(next) {
            Some(n) if n > off => off = n,
            _ => break, // malformed entry: never spin on a bad offset
        }
    }
    out
}

/// Every process as (pid, parent pid) in one NtQuerySystemInformation call.
fn process_pairs() -> Vec<(u32, u32)> {
    use windows_sys::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessInformation,
    };
    let mut buf: Vec<u8> = vec![0u8; 256 * 1024];
    for _ in 0..6 {
        let mut needed: u32 = 0;
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessInformation,
                buf.as_mut_ptr() as *mut std::ffi::c_void,
                buf.len() as u32,
                &mut needed,
            )
        };
        // STATUS_INFO_LENGTH_MISMATCH: grow to what the kernel asked for
        if status as u32 == 0xC000_0004 {
            buf.resize(needed as usize + 64 * 1024, 0);
            continue;
        }
        if status != 0 {
            return Vec::new();
        }
        return parse_process_pairs(&buf);
    }
    Vec::new()
}

/// The browser's process tree (own pid + all descendants). The old Toolhelp
/// snapshot walked every process with one Process32NextW call each; this is a
/// single kernel query (3.5 ms -> ~2 ms per tick on this machine, where the
/// system-wide query itself dominates).
fn tree_pids() -> Vec<u32> {
    let pairs = process_pairs();
    unsafe { collect_descendants(GetCurrentProcessId(), &pairs) }
}

/// Memory counters for one process handle (PROCESS_MEMORY_COUNTERS_EX2):
/// working set, private bytes (commit) and the private working set - the
/// exact number behind Task Manager's "Memory" column and the RAM meter.
struct ProcMem {
    ws: u64,
    private: u64,
    priv_ws: u64,
}

/// Read the three memory counters of one process handle in a single
/// GetProcessMemoryInfo call (None when the query fails, e.g. exited process).
fn proc_mem(h: HANDLE) -> Option<ProcMem> {
    let mut pmc: PROCESS_MEMORY_COUNTERS_EX2 = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetProcessMemoryInfo(
            h,
            &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        )
    };
    if ok != 1 {
        return None;
    }
    Some(ProcMem {
        ws: pmc.WorkingSetSize as u64,
        private: pmc.PrivateUsage as u64,
        priv_ws: pmc.PrivateWorkingSetSize as u64,
    })
}

/// One pass over the tree: working set, private bytes, Task Manager's private
/// working set and CPU seconds. Each process handle is opened once for all
/// four; the memory counters come from one `proc_mem` (EX2) read - the same
/// helper the trimmer uses, so the meter and "freed" always agree.
fn tree_totals(pids: &[u32]) -> (u64, u64, u64, f64) {
    let mut ws = 0u64;
    let mut private = 0u64;
    let mut priv_ws = 0u64;
    let mut cpu = 0f64;
    for &pid in pids {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            continue;
        }
        if let Some(m) = proc_mem(h) {
            ws += m.ws;
            private += m.private;
            priv_ws += m.priv_ws;
        }
        let mut create = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if unsafe { GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user) } != 0 {
            let k = ((kernel.dwHighDateTime as u64) << 32) | kernel.dwLowDateTime as u64;
            let u = ((user.dwHighDateTime as u64) << 32) | user.dwLowDateTime as u64;
            cpu += (k + u) as f64 / 10_000_000.0;
        }
        unsafe { CloseHandle(h) };
    }
    (ws, private, priv_ws, cpu)
}

/// Working set of this process (the shell) — pseudo handle, no OpenProcess.
fn self_ws() -> u64 {
    let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok == 1 {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

/// Drop every tree process's working set and return how much Task Manager's
/// memory number fell: the private-working-set delta, summed per process.
/// (Measuring plain WorkingSetSize counted shared pages once per process, so
/// a trim that freed 190 MB of private memory reported "freed 562 MB" - ~3x
/// what the RAM pill actually dropped.) Each process is measured right after
/// its own trim so pages faulting back in elsewhere don't hide the result.
/// (EmptyWorkingSet silently fails without PROCESS_QUERY_INFORMATION
/// alongside PROCESS_SET_QUOTA - verified live: 0/8 vs 8/8 processes.)
fn trim_tree() -> u64 {
    trim_pids(&tree_pids())
}

/// Trim an already-snapshotted pid list. The Instant loop reuses one tree
/// snapshot per meter tick instead of paying the ~2 ms
/// NtQuerySystemInformation call on every 100 ms pass.
fn trim_pids(pids: &[u32]) -> u64 {
    let mut freed: u64 = 0;
    for &pid in pids {
        let h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, 0, pid) };
        if h.is_null() {
            continue;
        }
        let before = proc_mem(h);
        if unsafe { EmptyWorkingSet(h) } == 1
            && let Some(before) = before
            && let Some(after) = proc_mem(h)
        {
            // the private working set is what the RAM pill / Task Manager show;
            // fall back to plain working set if the EX2 counter is unavailable
            freed += if before.priv_ws > 0 || after.priv_ws > 0 {
                before.priv_ws.saturating_sub(after.priv_ws)
            } else {
                before.ws.saturating_sub(after.ws)
            };
        }
        unsafe { CloseHandle(h) };
    }
    freed
}

/// Instant Auto trim (delay 0) state, fed by the 1 Hz stats tick: non-zero
/// while the RAM meter reads above the limit in Instant mode.
static INSTANT_TRIM_OVER: AtomicU64 = AtomicU64::new(0);
/// Incremented on every stats tick in Instant mode so the 100 ms loop knows a
/// fresh meter reading arrived.
static INSTANT_TRIM_GEN: AtomicU64 = AtomicU64::new(0);

/// Instant Auto trim (delay 0): every 100 ms, while the latest RAM-meter
/// reading is above the limit, `trim_tree()`. At most 10 trims per meter tick,
/// and it stops early for that tick when a trim frees almost nothing (already
/// lean) - fast RAM recovery without burning CPU re-trimming trimmed processes.
fn start_instant_trim_loop() {
    std::thread::spawn(|| {
        let mut seen_gen = 0u64;
        let mut trims_left = 0u32;
        let mut idle = true;
        let mut pids: Vec<u32> = Vec::new();
        loop {
            // Idle (Instant mode off, or the tree is under the limit): poll
            // slowly - 4 wakeups/s instead of 10 - and only switch to the
            // 100 ms trim cadence while a meter tick reports an over-limit tree.
            if INSTANT_TRIM_OVER.load(Ordering::Relaxed) == 0 {
                trims_left = 0;
                idle = true;
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            if idle {
                // first trim right away (bounded by the 250 ms idle poll) so
                // turning Instant on reacts without an extra 100 ms delay
                idle = false;
                seen_gen = INSTANT_TRIM_GEN.load(Ordering::Relaxed);
                trims_left = 10;
                pids = tree_pids();
            } else {
                std::thread::sleep(Duration::from_millis(100));
                if INSTANT_TRIM_OVER.load(Ordering::Relaxed) == 0 {
                    trims_left = 0;
                    idle = true;
                    continue;
                }
            }
            let tick = INSTANT_TRIM_GEN.load(Ordering::Relaxed);
            if tick != seen_gen {
                // fresh meter reading: new trim budget and one fresh process
                // snapshot for the whole tick (used to query per trim)
                seen_gen = tick;
                trims_left = 10;
                pids = tree_pids();
            }
            if trims_left == 0 {
                continue;
            }
            trims_left -= 1;
            let freed = trim_pids(&pids);
            // already lean: wait for the next meter reading instead of spinning
            if freed < 2 * 1024 * 1024 {
                trims_left = 0;
            }
        }
    });
}

// --- Windows-enforced limiters (Job Objects) ---------------------------

fn set_cpu_limit(job: HANDLE, pct: Option<u32>) -> bool {
    if job.is_null() {
        return false;
    }
    unsafe {
        let mut info: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION = std::mem::zeroed();
        // HARD_CAP is mandatory: measured live on this PC, ENABLE alone lets the
        // job use 7.98 cores at rate=10%, while ENABLE|HARD_CAP holds it to 1.58
        // (10% of 16 cores = 1.6). Clearing with flags=0 returns ERROR_INVALID_PARAMETER,
        // so "off" = HARD_CAP at 100% (all cores, i.e. unlimited).
        info.ControlFlags =
            JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
        info.Anonymous.CpuRate = match pct {
            Some(p) => p.clamp(1, 100).saturating_mul(100),
            None => 10_000,
        };
        SetInformationJobObject(
            job,
            JobObjectCpuRateControlInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
        ) == 1
    }
}

fn set_ram_limit(job: HANDLE, mb: Option<u64>) -> bool {
    if job.is_null() {
        return false;
    }
    unsafe {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if let Some(mb) = mb {
            // 0.6 GB floor (was 1.5 GB): below that the engine's commit
            // starves and renderers die with Chromium error 39 (out of
            // memory) - allowed now because the slider goes down to 0.6 GB.
            let mb = mb.max(600);
            info.JobMemoryLimit = mb as usize * 1024 * 1024;
            info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
        }
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 1
    }
}

/// Runs in every page: reports URL + title changes; on YouTube, kills the
/// CPU-hog UI bloat (autoplaying thumbnail videos, Shorts shelves).
/// Delete the regenerable WebView2 caches (Cache, Code Cache) at startup —
/// they grew to 113 MB + 63 MB on this PC.
/// True once the directory tree's files add up to more than `cap` bytes
/// (stops walking early, so checking a small cache is cheap).
fn dir_size_over(p: &std::path::Path, cap: u64) -> bool {
    let mut stack = vec![p.to_path_buf()];
    let mut total = 0u64;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(md) = entry.metadata() else { continue };
            if md.is_dir() {
                stack.push(entry.path());
            } else {
                total += md.len();
                if total > cap {
                    return true;
                }
            }
        }
    }
    false
}

/// Disk saver: clear the regenerable WebView2 caches once they grow past a cap.
/// Wiping them on every launch threw away the V8 code cache and made the first
/// loads of heavy sites slower for no real disk benefit.
///
/// The size check themselves walk every cache file before the engine even
/// starts (~40 ms on a lived-in profile), so they run at most once a day: the
/// last check is stamped in %APPDATA%\ferrum\cache-check.txt and the other
/// launches skip the walk. 96 MB is still plenty of headroom for a day.
fn clean_webview_caches(exe_dir: &std::path::Path) {
    const CHECK_EVERY: u64 = 24 * 60 * 60;
    let stamp = data_file("cache-check.txt");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Some(p) = &stamp
        && let Ok(t) = std::fs::read_to_string(p)
        && let Ok(last) = t.trim().parse::<u64>()
        && now >= last
        && now - last < CHECK_EVERY
    {
        return;
    }
    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "ferrum.exe".to_string());
    let base = exe_dir
        .join(format!("{}.WebView2", exe_name))
        .join("EBWebView")
        .join("Default");
    for sub in ["Cache", "Code Cache"] {
        let p = base.join(sub);
        if p.exists() && dir_size_over(&p, 96 * 1024 * 1024) {
            let _ = std::fs::remove_dir_all(&p);
        }
    }
    if let Some(p) = &stamp {
        write_atomic(p, now.to_string().as_bytes());
    }
}

/// True when our top-level window is the OS foreground window.
fn is_foreground(hwnd: isize) -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize == hwnd }
}

// ---- version + update popup -------------------------------------------

const APP_VERSION: &str = "0.4.0";

/// Set when Settings asks to reopen the changelog; the next Home page that
/// announces itself (internal|home) pops the What's-new dialog.
static PENDING_WHATS_NEW: AtomicBool = AtomicBool::new(false);

/// In-memory "has this version's What's-new been dismissed?" flag, loaded once
/// at startup and set when the dialog is closed, so opening a new tab never
/// has to read seen-version.txt from disk.
static VERSION_SEEN: AtomicBool = AtomicBool::new(false);

fn load_version_seen() {
    let seen = version_seen_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.trim() == APP_VERSION)
        .unwrap_or(false);
    VERSION_SEEN.store(seen, Ordering::Relaxed);
}

fn version_is_seen() -> bool {
    VERSION_SEEN.load(Ordering::Relaxed)
}

fn version_seen_file() -> Option<std::path::PathBuf> {
    data_file("seen-version.txt")
}

/// Injected at document start: window.__FE_UPDATE__ = { show, ver, entries }.
fn update_popup_script() -> String {
    let show = !version_is_seen();
    let mut s = String::from("window.__FE_UPDATE__={");
    s.push_str(&format!(
        "\"show\":{},\"ver\":\"{}\",\"entries\":[",
        show, APP_VERSION
    ));
    for (ver, items) in UPDATES {
        s.push_str(&format!("[\"{}\",[", ver));
        for (icon, title, body) in *items {
            s.push_str("[\"");
            s.push_str(icon);
            s.push_str("\",\"");
            s.push_str(&js_str(title));
            s.push_str("\",\"");
            s.push_str(&js_str(body));
            s.push_str("\"],");
        }
        s.push_str("]],");
    }
    s.push_str("]};");
    s
}

// ---- feature settings (autofill / history), persisted at %APPDATA%\ferrum\settings.txt ----

static SETTING_AUTOFILL: AtomicBool = AtomicBool::new(true);
static SETTING_HISTORY: AtomicBool = AtomicBool::new(true);
static SETTING_SESSION: AtomicBool = AtomicBool::new(true);
/// "Clear cookies on exit": wipe the jar while closing so every site signs out.
static SETTING_COOKIE_CLEAR: AtomicBool = AtomicBool::new(false);
/// "GPU acceleration": hardware rendering args (off = software). Takes effect
/// after Relaunch Ferrum.
static SETTING_GPU: AtomicBool = AtomicBool::new(true);
/// "Home glow": the reactive Home shader (off = lightweight CSS ambient).
static SETTING_SHADER: AtomicBool = AtomicBool::new(true);
/// "Memory saver": inactive tabs turn back into ghosts (off = keep them warm).
static SETTING_MEMORY: AtomicBool = AtomicBool::new(true);
/// "Bookmarks on Home": show the bookmark chip strip under the Home tiles.
static SETTING_HOME_BOOKMARKS: AtomicBool = AtomicBool::new(true);
/// 0 = Google, 1 = DuckDuckGo, 2 = Bing
static SEARCH_ENGINE: AtomicU8 = AtomicU8::new(0);

/// How many pages history.tsv keeps. The page used to silently cap at 500;
/// 10,000 is the new default and 100,000 is the ceiling Settings offers.
/// history.tsv holds one row per visit until compaction folds it down to the
/// rows the History page actually shows, so the file stays bounded too.
pub(crate) const HISTORY_LIMIT_MIN: usize = 1_000;
pub(crate) const HISTORY_LIMIT_DEFAULT: usize = 10_000;
pub(crate) const HISTORY_LIMIT_MAX: usize = 100_000;
static HISTORY_LIMIT: AtomicUsize = AtomicUsize::new(HISTORY_LIMIT_DEFAULT);

/// Current history retention (always inside the allowed range).
fn history_limit() -> usize {
    HISTORY_LIMIT
        .load(Ordering::Relaxed)
        .clamp(HISTORY_LIMIT_MIN, HISTORY_LIMIT_MAX)
}

/// Parse a search engine id from its settings.txt slug ("ddg" / "bing" /
/// anything else = Google).
fn engine_from_slug(slug: &str) -> u8 {
    match slug {
        "ddg" => 1,
        "bing" => 2,
        _ => 0,
    }
}

/// settings.txt spelling of a search engine id.
fn engine_slug(engine: u8) -> &'static str {
    match engine {
        1 => "ddg",
        2 => "bing",
        _ => "google",
    }
}

/// Display name of a search engine id ("Google" | "DuckDuckGo" | "Bing").
fn engine_name_for(engine: u8) -> &'static str {
    match engine {
        1 => "DuckDuckGo",
        2 => "Bing",
        _ => "Google",
    }
}

/// Home page URL of a search engine id (empty address bar / new tab).
fn engine_home(engine: u8) -> &'static str {
    match engine {
        1 => "https://duckduckgo.com",
        2 => "https://www.bing.com",
        _ => "https://www.google.com",
    }
}

/// Search URL for an already percent-encoded query.
fn engine_search_url(engine: u8, query: &str) -> String {
    match engine {
        1 => format!("https://duckduckgo.com/?q={query}"),
        2 => format!("https://www.bing.com/search?q={query}"),
        _ => format!("https://www.google.com/search?q={query}"),
    }
}

/// History retention from user input, clamped to the range Settings offers.
fn parse_history_limit(value: &str) -> usize {
    value
        .trim()
        .parse::<usize>()
        .unwrap_or(HISTORY_LIMIT_DEFAULT)
        .clamp(HISTORY_LIMIT_MIN, HISTORY_LIMIT_MAX)
}

/// Every browser setting as one plain value type - the single source of truth
/// for the places settings are mirrored: settings.txt (`parse` / `to_file`),
/// the Settings page template (`settings_template_vars`) and the
/// `__feSheetSettings(...)` JS push (`js_args`). A new toggle is one field
/// here instead of edits to five hand-maintained lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
    autofill: bool,
    history: bool,
    session: bool,
    cookie_clear: bool,
    gpu: bool,
    shader: bool,
    memory: bool,
    /// Show the bookmark chip strip on the Home page.
    home_bookmarks: bool,
    /// 0 = Google, 1 = DuckDuckGo, 2 = Bing
    engine: u8,
    history_limit: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            autofill: true,
            history: true,
            session: true,
            cookie_clear: false,
            gpu: true,
            shader: true,
            memory: true,
            home_bookmarks: true,
            engine: 0,
            history_limit: HISTORY_LIMIT_DEFAULT,
        }
    }
}

impl Settings {
    /// Parse settings.txt: unknown keys and malformed lines are ignored, so a
    /// file written by an older or newer Ferrum always loads.
    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                s.set_kv(k.trim(), v.trim());
            }
        }
        s
    }

    /// Apply one key/value pair - shared by settings.txt and "set|key:value".
    /// Returns false for an unknown key.
    fn set_kv(&mut self, key: &str, value: &str) -> bool {
        let on = value == "1";
        match key {
            "autofill" => self.autofill = on,
            "history" => self.history = on,
            "session" => self.session = on,
            "cookieclear" => self.cookie_clear = on,
            "gpu" => self.gpu = on,
            "shader" => self.shader = on,
            "memorysaver" => self.memory = on,
            "homebookmarks" => self.home_bookmarks = on,
            "engine" => self.engine = engine_from_slug(value),
            "historylimit" => self.history_limit = parse_history_limit(value),
            _ => return false,
        }
        true
    }

    /// Body of settings.txt (always the full key set, in a stable order).
    fn to_file(self) -> String {
        format!(
            "autofill={}\nhistory={}\nsession={}\nengine={}\nhistorylimit={}\ncookieclear={}\ngpu={}\nshader={}\nmemorysaver={}\nhomebookmarks={}\n",
            self.autofill as u8,
            self.history as u8,
            self.session as u8,
            engine_slug(self.engine),
            self.history_limit,
            self.cookie_clear as u8,
            self.gpu as u8,
            self.shader as u8,
            self.memory as u8,
            self.home_bookmarks as u8,
        )
    }

    /// Argument list for the `__feSheetSettings(a,h,s,e,hl,cc,g,sh,ms,hb)` JS
    /// hook - order must match the function signature in main.rs.
    fn js_args(&self) -> String {
        format!(
            "{},{},{},{},{},{},{},{},{},{}",
            self.autofill,
            self.history,
            self.session,
            self.engine,
            self.history_limit,
            self.cookie_clear,
            self.gpu,
            self.shader,
            self.memory,
            self.home_bookmarks
        )
    }
}

/// Snapshot of the live setting statics (clamped history limit).
fn settings_snapshot() -> Settings {
    Settings {
        autofill: SETTING_AUTOFILL.load(Ordering::Relaxed),
        history: SETTING_HISTORY.load(Ordering::Relaxed),
        session: SETTING_SESSION.load(Ordering::Relaxed),
        cookie_clear: SETTING_COOKIE_CLEAR.load(Ordering::Relaxed),
        gpu: SETTING_GPU.load(Ordering::Relaxed),
        shader: SETTING_SHADER.load(Ordering::Relaxed),
        memory: SETTING_MEMORY.load(Ordering::Relaxed),
        home_bookmarks: SETTING_HOME_BOOKMARKS.load(Ordering::Relaxed),
        engine: SEARCH_ENGINE.load(Ordering::Relaxed).min(2),
        history_limit: history_limit(),
    }
}

/// Write a full Settings value back into the live statics.
fn store_settings(s: &Settings) {
    SETTING_AUTOFILL.store(s.autofill, Ordering::Relaxed);
    SETTING_HISTORY.store(s.history, Ordering::Relaxed);
    SETTING_SESSION.store(s.session, Ordering::Relaxed);
    SETTING_COOKIE_CLEAR.store(s.cookie_clear, Ordering::Relaxed);
    SETTING_GPU.store(s.gpu, Ordering::Relaxed);
    SETTING_SHADER.store(s.shader, Ordering::Relaxed);
    SETTING_MEMORY.store(s.memory, Ordering::Relaxed);
    SETTING_HOME_BOOKMARKS.store(s.home_bookmarks, Ordering::Relaxed);
    SEARCH_ENGINE.store(s.engine.min(2), Ordering::Relaxed);
    HISTORY_LIMIT.store(
        s.history_limit.clamp(HISTORY_LIMIT_MIN, HISTORY_LIMIT_MAX),
        Ordering::Relaxed,
    );
}

/// The `__feSheetSettings(...)` call that pushes the full settings state into
/// the sheet shell (forwarded to the Settings page and Fe Control panel).
fn settings_sync_js() -> String {
    format!(
        "window.__feSheetSettings && window.__feSheetSettings({});",
        settings_snapshot().js_args()
    )
}

fn settings_file() -> Option<std::path::PathBuf> {
    data_file("settings.txt")
}

fn load_settings() {
    if let Some(p) = settings_file()
        && let Ok(t) = std::fs::read_to_string(p)
    {
        store_settings(&Settings::parse(&t));
    }
}

/// Data generations so the pre-warmed sheet iframes only refresh when the
/// underlying settings / history / downloads actually changed.
static HISTORY_GEN: AtomicU64 = AtomicU64::new(0);
static DOWNLOADS_GEN: AtomicU64 = AtomicU64::new(0);
static SETTINGS_GEN: AtomicU64 = AtomicU64::new(0);

fn save_settings() {
    SETTINGS_GEN.fetch_add(1, Ordering::Relaxed);
    if let Some(p) = settings_file() {
        write_atomic(&p, settings_snapshot().to_file().as_bytes());
    }
}

// ---- browsing history (%APPDATA%\ferrum\history.tsv: unix \t title \t url) ----

fn history_file() -> Option<std::path::PathBuf> {
    data_file("history.tsv")
}

/// Append `s` with TSV-breaking characters turned into spaces, without
/// allocating an intermediate string. Same fast-path trick as the JSON
/// escaper: clean fields (the common case) get one scan + a memcpy.
fn push_tsv(out: &mut String, s: &str) {
    if !s.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
        out.push_str(s);
        return;
    }
    for c in s.chars() {
        out.push(if matches!(c, '\t' | '\n' | '\r') {
            ' '
        } else {
            c
        });
    }
}

fn clean_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_tsv(&mut out, s);
    out
}

/// Write a file without ever leaving a half-written one behind: write a sibling
/// temp file, then swap it over the target in one rename. Falls back to a
/// direct write if the rename can't happen (e.g. the target is briefly locked).
fn write_atomic(path: &std::path::Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    if std::fs::write(&tmp, bytes).is_ok() {
        // a scanner / indexer can briefly lock the destination: retry the
        // rename a few times before falling back to a plain rewrite
        for attempt in 0..4 {
            if std::fs::rename(&tmp, path).is_ok() {
                return;
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }
    let _ = std::fs::write(path, bytes);
}

// ---- history.tsv writer ---------------------------------------------------
//
// ONE background thread owns history.tsv end to end: appends, removals,
// clears and compaction. The UI thread only ever formats a line and posts
// it — on a low-end PC (spinning disk + antivirus hooks) an
// open-append-close per visit could stall input for tens of milliseconds,
// and a full-file rewrite on a click was far worse. Single ownership also
// removes every lock and two-writer race, and the writer's row counter lets
// compaction skip touching the file entirely until the cap is reachable.

enum HistoryOp {
    Append(String),
    Remove(String),
    Clear,
    Compact,
}

static HISTORY_TX: OnceLock<std::sync::mpsc::Sender<HistoryOp>> = OnceLock::new();

/// Post an op to the writer. If the writer is somehow gone the op is just
/// dropped — the UI must never block on the disk.
fn history_post(op: HistoryOp) {
    let _ = HISTORY_TX.get().map(|tx| tx.send(op));
}

/// Append one visit (the caller dedupes per tab, so title updates never spam
/// the file). Runs on the UI thread: everything here is one cheap format
/// plus a channel send.
fn record_history(url: &str, title: &str) {
    if !SETTING_HISTORY.load(Ordering::Relaxed) {
        return;
    }
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return;
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // push_tsv filters in place: no per-field allocations on the UI thread
    let mut line = String::with_capacity(url.len() + title.len() + 24);
    let _ = write!(line, "{ts}\t");
    push_tsv(&mut line, title);
    line.push('\t');
    push_tsv(&mut line, url);
    line.push('\n');
    history_post(HistoryOp::Append(line));
}

/// Rows of a history.tsv body, keeping only real web pages — borrowed
/// straight from the file text, so parsing 100k rows allocates one Vec
/// instead of 200k Strings (this runs on every compaction and every
/// History-page data build).
fn parse_history(text: &str) -> Vec<(i64, &str, &str)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut it = line.splitn(3, '\t');
        let ts = it.next().unwrap_or("0").parse::<i64>().unwrap_or(0);
        let title = it.next().unwrap_or("");
        let url = it.next().unwrap_or("");
        if url.starts_with("http://") || url.starts_with("https://") {
            out.push((ts, title, url));
        }
    }
    out
}

/// Newest-first, one row per URL (the newest visit wins), capped at `cap` —
/// exactly what the History page shows. The dedupe set borrows the URLs and
/// hashes with FxHash (below), so there are no clones and no DoS-hardened
/// SipHash cost: measured ~13 ms -> ~3 ms per 100k-row fold.
/// `cap` is a parameter so tests can pin it; callers pass
/// [`history_limit`].
fn history_rows_capped(text: &str, cap: usize) -> Vec<(i64, &str, &str)> {
    let mut entries = parse_history(text);
    entries.sort_by_key(|e| std::cmp::Reverse(e.0));
    // pre-sized: 100k inserts without the ~17 growth rehashes
    let mut seen: std::collections::HashSet<&str, FxBuild> =
        std::collections::HashSet::with_capacity_and_hasher(entries.len(), FxBuild::default());
    entries.retain(|(_, _, url)| seen.insert(*url));
    entries.truncate(cap);
    entries
}

/// FxHash — the small multiply-xor hasher the Rust compiler itself uses for
/// its internal tables. Several times faster than the DoS-hardened default
/// on short trusted strings (URLs here are always local history data), at
/// the cost of adversarial collision resistance this browser never faces.
#[derive(Default, Clone)]
struct FxBuild(std::marker::PhantomData<()>);

impl std::hash::BuildHasher for FxBuild {
    type Hasher = FxHasher;
    fn build_hasher(&self) -> FxHasher {
        FxHasher(0)
    }
}

struct FxHasher(u64);

/// the standard Fx multiplier
const FX_SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl std::hash::Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        // 8 bytes at a time, then the tail (as_chunks gives the full [u8; 8]
        // blocks and the remainder directly - no allow, no try_into().unwrap())
        let (chunks, rem) = bytes.as_chunks::<8>();
        for ch in chunks {
            let n = u64::from_le_bytes(*ch);
            self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(FX_SEED);
        }
        if !rem.is_empty() {
            let mut n = 0u64;
            for &b in rem {
                n = (n << 8) | b as u64;
            }
            self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(FX_SEED);
        }
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// Serialize rows back to TSV. The slices come out of `parse_history`, which
/// already guarantees no tabs / newlines inside them, so this is a plain
/// concatenation — zero per-row allocations.
fn history_text(rows: &[(i64, &str, &str)]) -> String {
    let mut out = String::new();
    for (ts, title, url) in rows {
        let _ = writeln!(out, "{ts}\t{title}\t{url}");
    }
    out
}

/// Start the history writer (once, at startup). It counts the file a single
/// time, folds it down if a previous run left it over the cap, then serves
/// ops forever.
fn start_history_writer() {
    if HISTORY_TX.get().is_some() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel::<HistoryOp>();
    let _ = HISTORY_TX.set(tx);
    std::thread::spawn(move || {
        let mut file = open_history_append();
        let mut rows = count_history_rows();
        if rows > history_limit() {
            (file, rows) = fold_history(file, rows);
        }
        while let Ok(op) = rx.recv() {
            match op {
                HistoryOp::Append(line) => {
                    if file.is_none() {
                        file = open_history_append();
                    }
                    let wrote = match &mut file {
                        // unbuffered write: the History worker's reads always
                        // see every line that was posted
                        Some(f) => {
                            use std::io::Write;
                            f.write_all(line.as_bytes()).is_ok()
                        }
                        None => false,
                    };
                    if wrote {
                        rows += 1;
                        HISTORY_GEN.fetch_add(1, Ordering::Relaxed);
                        // over the cap: fold duplicates + oldest rows away
                        if rows > history_limit() {
                            (file, rows) = fold_history(file, rows);
                        }
                    }
                }
                HistoryOp::Remove(url) => {
                    if let Some(p) = history_file()
                        && let Ok(t) = std::fs::read_to_string(&p)
                    {
                        let kept: Vec<&str> = t
                            .lines()
                            .filter(|l| l.splitn(3, '\t').nth(2) != Some(url.as_str()))
                            .collect();
                        let dropped = t.lines().count() - kept.len();
                        if dropped > 0 {
                            let mut out = kept.join("\n");
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            drop(file); // the atomic rewrite owns the file alone
                            write_atomic(&p, out.as_bytes());
                            rows -= dropped;
                            file = open_history_append();
                            HISTORY_GEN.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                HistoryOp::Clear => {
                    if let Some(p) = history_file() {
                        drop(file);
                        write_atomic(&p, b"");
                        rows = 0;
                        file = open_history_append();
                        HISTORY_GEN.fetch_add(1, Ordering::Relaxed);
                    }
                }
                // the row counter makes this free until the cap matters:
                // no file read at all while the history is under limit
                HistoryOp::Compact => {
                    if rows > history_limit() {
                        (file, rows) = fold_history(file, rows);
                    }
                }
            }
        }
    });
}

fn open_history_append() -> Option<std::fs::File> {
    let p = history_file()?;
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
        .ok()
}

/// One cheap line count at writer start — the only full read the writer does
/// outside a compaction.
fn count_history_rows() -> usize {
    history_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| t.lines().count())
        .unwrap_or(0)
}

/// Fold history.tsv down to the rows the page actually shows: newest visit
/// per URL, at most the retention limit. Returns the reopened append handle
/// plus the new row count.
fn fold_history(file: Option<std::fs::File>, rows: usize) -> (Option<std::fs::File>, usize) {
    drop(file); // the atomic rewrite must own the file alone
    let Some(p) = history_file() else {
        return (None, rows);
    };
    let Ok(t) = std::fs::read_to_string(&p) else {
        return (open_history_append(), rows);
    };
    let raw_lines = t.lines().count();
    if raw_lines <= history_limit() {
        return (open_history_append(), raw_lines);
    }
    let kept = history_rows_capped(&t, history_limit());
    if kept.len() >= raw_lines {
        return (open_history_append(), raw_lines);
    }
    write_atomic(&p, history_text(&kept).as_bytes());
    HISTORY_GEN.fetch_add(1, Ordering::Relaxed);
    (open_history_append(), kept.len())
}

/// Escape a whole HTML document into a JS string literal (newlines/tabs stay
/// escapes, `</script>` and line separators are neutralised) so several
/// built-in pages can live inside one pre-warmed sheet shell.
fn js_html_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 64);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

/// JSON string escaping for embedding data in a <script> block — also used
/// by the cookies module for its site list.
///
/// Fast path first: the overwhelmingly common field is plain ASCII with
/// nothing to escape, so one vectorisable byte scan + a single memcpy
/// append replaces the per-character match (measured ~3x faster over a
/// 100k-row history build). Anything non-plain falls through to the
/// character escaper, which stays byte-for-byte identical in output.
pub(crate) fn push_json_str(out: &mut String, s: &str) {
    if s.bytes()
        .all(|b| (0x20..0x80).contains(&b) && !matches!(b, b'"' | b'\\' | b'<' | b'>' | b'&'))
    {
        out.push_str(s);
        return;
    }
    push_json_str_escaped(out, s);
}

/// The per-character escaper — fallback for anything the fast path rejects.
/// Exposed separately so a test can prove the two paths agree exactly.
fn push_json_str_escaped(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' | '\t' => out.push(' '),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(c),
        }
    }
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    push_json_str(&mut out, s);
    out
}

/// Remove every history entry pointing at this URL — posted to the writer so
/// the UI thread never rewrites the file.
fn remove_history(url: &str) {
    history_post(HistoryOp::Remove(url.to_string()));
}

/// Wipe the whole history file — posted to the writer.
fn clear_history() {
    history_post(HistoryOp::Clear);
}

/// Shared handler for "set|key:value" and "set|clearhistory" (Settings page
/// + Fe Control panel).
fn handle_set(arg: &str) {
    if arg == "clearhistory" {
        clear_history();
        return;
    }
    if let Some((k, v)) = arg.split_once(':') {
        let mut s = settings_snapshot();
        if !s.set_kv(k, v) {
            return;
        }
        // store first: the writer thread reads the live statics for Compact
        store_settings(&s);
        // "session" off: forget the saved snapshot so nothing restores next launch
        if k == "session" && !s.session {
            if let Some(p) = session_file() {
                let _ = std::fs::remove_file(p);
            }
            // forget the last snapshot so re-enabling writes the file again
            LAST_SESSION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        if k == "historylimit" {
            // a lower cap means rows beyond it are garbage right now - fold
            // them away (the writer skips the read entirely while the history
            // is under the cap)
            history_post(HistoryOp::Compact);
        }
        save_settings();
    }
}

/// "Google" | "DuckDuckGo" | "Bing" - label of the current search engine.
fn engine_name() -> &'static str {
    engine_name_for(SEARCH_ENGINE.load(Ordering::Relaxed))
}

/// Placeholder for the Home search bar / address bar, matching the engine.
fn search_placeholder() -> String {
    format!("Search {} or type a URL", engine_name())
}

/// Fill `{{NAME}}` placeholders in a built-in page template in one pass
/// (unknown placeholders are left untouched).
fn fill_template(src: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(src.len() + 64);
    let mut rest = src;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}")
            && let Some((_, val)) = vars.iter().find(|(k, _)| *k == &after[..end])
        {
            out.push_str(val);
            rest = &after[end + 2..];
            continue;
        }
        out.push_str("{{");
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The built-in Home page, with the search placeholder baked for the engine.
fn home_page_html() -> String {
    let ph = search_placeholder();
    let show_bm = if SETTING_HOME_BOOKMARKS.load(Ordering::Relaxed) {
        "true"
    } else {
        "false"
    };
    fill_template(
        include_str!("home.html"),
        &[("PLACEHOLDER", ph.as_str()), ("SHOW_BOOKMARKS", show_bm)],
    )
}

/// Search engine changed: update the placeholder on every open Home tab
/// (the chrome address bar follows from the next stats tick / ferrumTick).
fn broadcast_engine(tabs: &Shared<TabsState>) {
    let ph = search_placeholder();
    let views: Vec<Rc<WebView>> = tabs
        .borrow()
        .tabs
        .iter()
        .filter(|t| t.internal == "home")
        .filter_map(|t| t.view.clone())
        .collect();
    for view in views {
        let _ = view.evaluate_script(&format!(
            "window.ferrumEngine && window.ferrumEngine(\"{}\")",
            js_str(&ph)
        ));
    }
}

/// Settings → Appearance → "Bookmarks on Home": show or hide the chip strip on
/// every open Home page the moment the switch flips (new Home tabs bake the
/// value through home_page_html).
fn broadcast_home_bookmarks(tabs: &Shared<TabsState>) {
    let on = SETTING_HOME_BOOKMARKS.load(Ordering::Relaxed);
    let views: Vec<Rc<WebView>> = tabs
        .borrow()
        .tabs
        .iter()
        .filter(|t| t.internal == "home")
        .filter_map(|t| t.view.clone())
        .collect();
    for view in views {
        let _ = view.evaluate_script(&format!(
            "window.ferrumShowBookmarks && window.ferrumShowBookmarks({on})"
        ));
    }
}

/// Push a setting change into the open Settings sheet so the Fe Control panel
/// switches and the Settings page can never disagree.
fn broadcast_setting(sheet: &SharedSheet) {
    let mut sh = sheet.borrow_mut();
    if sh.open
        && sh.kind == "settings"
        && let Some(view) = &sh.view
    {
        let _ = view.evaluate_script(&settings_sync_js());
        sh.set_gen = SETTINGS_GEN.load(Ordering::Relaxed);
    }
}

/// Downloads tab: open a file / reveal it in Explorer / clear the list.
fn handle_dlfile(arg: &str) {
    if arg == "clear" {
        if let Some(p) = downloads_file() {
            write_atomic(&p, b"");
        }
        DOWNLOADS_GEN.fetch_add(1, Ordering::Relaxed);
    } else if arg == "openfolder" {
        // empty-state button: reveal the real Downloads folder, which also
        // holds files that weren't downloaded through Ferrum
        open_path(downloads_dir());
    } else if let Some((what, path)) = arg.split_once('\t') {
        // only files that really live inside the user's Downloads folder —
        // canonicalized, so "Downloads\..\..\x" style paths can't escape it
        let p = std::path::PathBuf::from(path);
        let (Ok(real), Ok(root)) = (p.canonicalize(), downloads_dir().canonicalize()) else {
            return;
        };
        if real.starts_with(&root) && real.is_file() {
            if what == "open" {
                open_path(&real);
            } else {
                reveal_path(&real);
            }
        }
    }
}

/// The built-in Settings page: Ferrum's own dark steel/oxide design (not a
/// Chrome clone), laid out like a real browser settings page.
fn settings_page_html() -> String {
    let s = settings_snapshot();
    let vault_count = vault().len().to_string();
    let vars = settings_template_vars(&s, &vault_count);
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    fill_template(include_str!("settings.html"), &pairs)
}

/// Every `{{NAME}}` placeholder in settings.html, filled from one snapshot.
/// A unit test asserts this key set matches the template exactly.
fn settings_template_vars(s: &Settings, vault_count: &str) -> Vec<(&'static str, String)> {
    fn onoff(b: bool) -> &'static str {
        if b { "on" } else { "off" }
    }
    fn tf(b: bool) -> &'static str {
        if b { "true" } else { "false" }
    }
    fn picked(b: bool) -> &'static str {
        if b { "on" } else { "" }
    }
    let limit = s.history_limit;
    vec![
        ("VERSION", APP_VERSION.to_string()),
        ("VAULT", vault_count.to_string()),
        ("AUTOFILL_CLASS", onoff(s.autofill).to_string()),
        ("HISTORY_CLASS", onoff(s.history).to_string()),
        ("AUTOFILL_ARIA", tf(s.autofill).to_string()),
        ("HISTORY_ARIA", tf(s.history).to_string()),
        ("SESSION_CLASS", onoff(s.session).to_string()),
        ("SESSION_ARIA", tf(s.session).to_string()),
        ("ENG_GOOGLE", picked(s.engine == 0).to_string()),
        ("ENG_DDG", picked(s.engine == 1).to_string()),
        ("ENG_BING", picked(s.engine == 2).to_string()),
        ("COOKIECLEAR_CLASS", onoff(s.cookie_clear).to_string()),
        ("COOKIECLEAR_ARIA", tf(s.cookie_clear).to_string()),
        ("HL_1K", picked(limit == HISTORY_LIMIT_MIN).to_string()),
        ("HL_10K", picked(limit == HISTORY_LIMIT_DEFAULT).to_string()),
        ("HL_50K", picked(limit == 50_000).to_string()),
        ("HL_100K", picked(limit == HISTORY_LIMIT_MAX).to_string()),
        ("GPU_CLASS", onoff(s.gpu).to_string()),
        ("GPU_ARIA", tf(s.gpu).to_string()),
        ("SHADER_CLASS", onoff(s.shader).to_string()),
        ("SHADER_ARIA", tf(s.shader).to_string()),
        ("MEMORY_CLASS", onoff(s.memory).to_string()),
        ("MEMORY_ARIA", tf(s.memory).to_string()),
        ("HOMEBOOKMARKS_CLASS", onoff(s.home_bookmarks).to_string()),
        ("HOMEBOOKMARKS_ARIA", tf(s.home_bookmarks).to_string()),
    ]
}

/// History rows as the JSON array the page embeds / receives via JS. Runs on
/// a worker (the sheet prefetch or an open push) — parsing + serialising up
/// to 100k borrowed rows is a few ms of CPU and never touches the UI thread.
fn history_data() -> (String, usize) {
    // newest first, newest visit wins for duplicate URLs, capped at the
    // configured retention limit (10,000 by default, 100,000 at the max)
    let text = history_file().and_then(|p| std::fs::read_to_string(p).ok());
    let entries = match &text {
        Some(t) => history_rows_capped(t, history_limit()),
        None => Vec::new(),
    };
    let mut data = String::with_capacity(64 + entries.len() * 96);
    data.push('[');
    let mut n = 0usize;
    for (ts, title, url) in entries {
        if n > 0 {
            data.push(',');
        }
        let shown = if title.is_empty() { url } else { title };
        let _ = write!(data, "{{\"ts\":{},\"t\":\"", ts);
        push_json_str(&mut data, shown);
        data.push_str("\",\"u\":\"");
        push_json_str(&mut data, url);
        data.push_str("\",\"h\":\"");
        push_json_str(&mut data, host_of(url).as_deref().unwrap_or(""));
        data.push_str("\"}");
        n += 1;
    }
    data.push(']');
    (data, n)
}

/// The built-in History page: entries arrive as JSON (newest first, one row
/// per URL), grouped, searched and rendered in chunks in-page. The sheet
/// shell embeds an empty list and gets the real data pushed from a worker —
/// building 100k rows' JSON must never happen on the UI thread — so the
/// page starts in a "loading" state until the first `__fePageSetData`.
fn history_page_html(data: &str, count: usize, pending: bool) -> String {
    let count = count.to_string();
    fill_template(
        include_str!("history.html"),
        &[
            ("DATA", data),
            ("COUNT", count.as_str()),
            ("PENDING", if pending { "true" } else { "false" }),
        ],
    )
}

// ---- bookmarks (%APPDATA%\ferrum\bookmarks.tsv: url \t title) ----

static BOOKMARKS: OnceLock<Mutex<Vec<(String, String)>>> = OnceLock::new();

fn bookmarks_file() -> Option<std::path::PathBuf> {
    data_file("bookmarks.tsv")
}

fn bookmarks() -> &'static Mutex<Vec<(String, String)>> {
    BOOKMARKS.get_or_init(|| {
        let mut v = Vec::new();
        if let Some(p) = bookmarks_file()
            && let Ok(t) = std::fs::read_to_string(p)
        {
            for line in t.lines() {
                let mut it = line.splitn(2, '\t');
                let url = it.next().unwrap_or("").to_string();
                let title = it.next().unwrap_or("").to_string();
                if url.starts_with("http://") || url.starts_with("https://") {
                    v.push((url, title));
                }
            }
        }
        Mutex::new(v)
    })
}

fn save_bookmarks(v: &[(String, String)]) {
    if let Some(p) = bookmarks_file() {
        let mut out = String::new();
        for (u, t) in v {
            out.push_str(&clean_tsv(u));
            out.push('\t');
            out.push_str(&clean_tsv(t));
            out.push('\n');
        }
        write_atomic(&p, out.as_bytes());
    }
}

fn is_bookmarked(url: &str) -> bool {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return false;
    }
    bookmarks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|(u, _)| u == url)
}

/// Toggle a bookmark; returns true when the URL is now bookmarked.
fn toggle_bookmark(url: &str, title: &str) -> bool {
    let mut v = bookmarks().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = v.iter().position(|(u, _)| u == url) {
        v.remove(pos);
        save_bookmarks(&v);
        false
    } else {
        v.push((url.to_string(), title.to_string()));
        save_bookmarks(&v);
        true
    }
}

fn remove_bookmark(url: &str) {
    let mut v = bookmarks().lock().unwrap_or_else(|e| e.into_inner());
    let before = v.len();
    v.retain(|(u, _)| u != url);
    if v.len() != before {
        save_bookmarks(&v);
    }
}

/// JSON for the Home page bookmark strip.
fn bookmarks_json() -> String {
    let v = bookmarks().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = String::with_capacity(2 + v.len() * 64);
    out.push('[');
    for (i, (u, t)) in v.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"u\":\"");
        push_json_str(&mut out, u);
        out.push_str("\",\"t\":\"");
        push_json_str(&mut out, t);
        out.push_str("\",\"h\":\"");
        push_json_str(&mut out, host_of(u).as_deref().unwrap_or(""));
        out.push_str("\"}");
    }
    out.push(']');
    out
}

// ---- sidebar shortcut order (%APPDATA%\ferrum\rail-order.txt) ------------
// One host key per line, written when the rail's pencil edit mode commits a
// new order of the site shortcuts. History / Downloads are pinned in the dock
// and are never part of this list.

fn rail_order_file() -> Option<std::path::PathBuf> {
    data_file("rail-order.txt")
}

/// Keep only clean host-like keys so a hand-edited file can't break the
/// injected JSON array.
fn rail_keys(arg: &str) -> Vec<&str> {
    arg.split(',')
        .map(str::trim)
        .filter(|k| {
            !k.is_empty()
                && k.len() <= 64
                && k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
        .take(24)
        .collect()
}

/// Saved rail order as a JSON array of host keys, injected into chrome.html
/// at startup (chrome.html falls back to its default list for anything
/// missing or unknown).
fn rail_order_json() -> String {
    let raw = rail_order_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let list = raw.lines().collect::<Vec<_>>().join(",");
    let mut out = String::from("[");
    for (i, k) in rail_keys(&list).iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(k);
        out.push('"');
    }
    out.push(']');
    out
}

fn save_rail_order(arg: &str) {
    let keys = rail_keys(arg);
    if keys.is_empty() {
        return;
    }
    let mut out = String::new();
    for k in keys {
        out.push_str(k);
        out.push('\n');
    }
    if let Some(p) = rail_order_file() {
        write_atomic(&p, out.as_bytes());
    }
}

// ---- warning prompt acknowledgements (autotrim-warn.txt / cpu-warn.txt) ---
// Written as "off" when the user ticks "Don't show this warning again" on a
// prompt; missing or any other text keeps the warning on. Settings → "Show
// warnings again" deletes both files and re-enables the prompts live.

fn warn_flag_file(name: &str) -> Option<std::path::PathBuf> {
    data_file(name)
}

fn warn_flag_enabled_from(raw: Option<&str>) -> bool {
    raw.map(|t| t.trim() != "off").unwrap_or(true)
}

fn warn_flag_enabled(name: &str) -> bool {
    let raw = warn_flag_file(name).and_then(|p| std::fs::read_to_string(p).ok());
    warn_flag_enabled_from(raw.as_deref())
}

fn dismiss_warn(name: &str) {
    if let Some(p) = warn_flag_file(name) {
        write_atomic(&p, b"off");
    }
}

fn reset_warnings() {
    for name in ["autotrim-warn.txt", "cpu-warn.txt"] {
        if let Some(p) = warn_flag_file(name) {
            let _ = std::fs::remove_file(p);
        }
    }
}

// ---- downloads: saved to %USERPROFILE%\Downloads, logged to downloads.tsv ----

fn downloads_dir() -> &'static std::path::Path {
    static DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        std::env::var("USERPROFILE")
            .map(|h| std::path::PathBuf::from(h).join("Downloads"))
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
    })
}

/// Downloads\<name>, or "name (1).ext", "name (2).ext", ... if it exists.
fn unique_download_path(name: &str) -> std::path::PathBuf {
    let dir = downloads_dir();
    // a fresh/redirected Windows profile may not have the folder yet
    let _ = std::fs::create_dir_all(dir);
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = std::path::Path::new(name);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| name.to_string());
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for i in 1..2000 {
        let cand = dir.join(format!("{} ({}){}", stem, i, ext));
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{}-{}{}", stem, std::process::id(), ext))
}

/// Newest-200 slice of a downloads.tsv body once it grows past 400 lines
/// (the Downloads page shows at most 200 rows anyway).
fn trim_downloads_text(t: &str) -> Option<String> {
    let lines: Vec<&str> = t.lines().collect();
    if lines.len() <= 400 {
        return None;
    }
    let mut out = lines[lines.len() - 200..].join("\n");
    out.push('\n');
    Some(out)
}

/// Keep downloads.tsv bounded at startup.
fn compact_downloads() {
    let Some(p) = downloads_file() else { return };
    let Ok(t) = std::fs::read_to_string(&p) else {
        return;
    };
    if let Some(out) = trim_downloads_text(&t) {
        write_atomic(&p, out.as_bytes());
    }
}

/// url -> final file name while a download is in flight.
fn dl_active() -> &'static Mutex<std::collections::HashMap<String, String>> {
    static MAP: OnceLock<Mutex<std::collections::HashMap<String, String>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// tab id -> number of downloads in flight from that tab. A tab with a download
/// running is never ghosted: closing its webview would cancel the download.
fn dl_tabs() -> &'static Mutex<std::collections::HashMap<u64, u32>> {
    static MAP: OnceLock<Mutex<std::collections::HashMap<u64, u32>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn downloads_file() -> Option<std::path::PathBuf> {
    data_file("downloads.tsv")
}

fn record_download(name: &str, path: &str, url: &str) {
    if let Some(p) = downloads_file() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
        {
            use std::io::Write;
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if writeln!(
                f,
                "{}\t{}\t{}\t{}",
                ts,
                clean_tsv(name),
                clean_tsv(path),
                clean_tsv(url)
            )
            .is_ok()
            {
                DOWNLOADS_GEN.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Open a file with its default handler (Explorer double-click behaviour).
fn open_path(p: &std::path::Path) {
    let _ = std::process::Command::new("explorer").arg(p).spawn();
}

/// Open Explorer with the file selected.
fn reveal_path(p: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    // a literal quote would break explorer's /select,"..." argument
    let clean = p.to_string_lossy().replace('"', "'");
    let _ = std::process::Command::new("explorer")
        .raw_arg(format!("/select,\"{}\"", clean))
        .spawn();
}

/// Downloads rows as the JSON array the page embeds / receives via JS.
fn downloads_data() -> (String, usize) {
    let mut entries: Vec<(i64, String, String, String)> = Vec::new();
    if let Some(p) = downloads_file()
        && let Ok(t) = std::fs::read_to_string(p)
    {
        for line in t.lines() {
            let mut it = line.splitn(4, '\t');
            let ts = it.next().unwrap_or("0").parse::<i64>().unwrap_or(0);
            let name = it.next().unwrap_or("").to_string();
            let path = it.next().unwrap_or("").to_string();
            let url = it.next().unwrap_or("").to_string();
            if name.is_empty() {
                continue;
            }
            entries.push((ts, name, path, url));
        }
    }
    entries.reverse(); // newest last in the file → newest first on the page
    let mut data = String::with_capacity(2 + entries.len().min(200) * 96);
    data.push('[');
    let mut n = 0usize;
    for (ts, name, path, url) in entries.into_iter().take(200) {
        if n > 0 {
            data.push(',');
        }
        // one metadata call gives existence + size for the page's stats and
        // "on disk" rows (was a separate exists() stat)
        let meta = if path.is_empty() {
            None
        } else {
            std::fs::metadata(&path).ok()
        };
        let exists = meta.as_ref().is_some_and(|m| m.is_file());
        let size = if exists {
            meta.map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        let _ = write!(data, "{{\"ts\":{},\"n\":\"", ts);
        push_json_str(&mut data, &name);
        data.push_str("\",\"p\":\"");
        push_json_str(&mut data, &path);
        data.push_str("\",\"u\":\"");
        push_json_str(&mut data, &url);
        let _ = write!(data, "\",\"sz\":{},\"ok\":", size);
        data.push_str(if exists { "true" } else { "false" });
        data.push('}');
        n += 1;
    }
    data.push(']');
    (data, n)
}

/// The built-in Downloads page: files downloaded with Ferrum, newest first.
fn downloads_page_html() -> String {
    let (data, n) = downloads_data();
    downloads_page_html_with(&data, n, false)
}

/// `pending` = the list has not been pushed yet (sheet shell placeholder):
/// the page then shows its "Loading your downloads." state instead of falsely
/// claiming there are no downloads.
fn downloads_page_html_with(data: &str, n: usize, pending: bool) -> String {
    let count = n.to_string();
    let pend = if pending { "true" } else { "false" };
    fill_template(
        include_str!("downloads.html"),
        &[("DATA", data), ("COUNT", count.as_str()), ("PENDING", pend)],
    )
}

// ---- password vault (imported from Chrome's exported CSV, DPAPI encrypted) ----

struct Cred {
    host: String,
    user: String,
    pass: String,
}

static VAULT: OnceLock<Vec<Cred>> = OnceLock::new();

fn vault() -> &'static Vec<Cred> {
    VAULT.get_or_init(load_or_import_vault)
}

fn vault_file() -> Option<std::path::PathBuf> {
    data_file("vault.bin")
}

/// Windows DPAPI: encrypts with the current user's credentials (only this
/// Windows account can ever decrypt it).
fn dpapi_encrypt(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptProtectData};
    unsafe {
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut out: CRYPT_INTEGER_BLOB = std::mem::zeroed();
        let ok = CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut out,
        );
        if ok == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        windows_sys::Win32::Foundation::LocalFree(out.pbData as *mut std::ffi::c_void);
        Some(v)
    }
}

fn dpapi_decrypt(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptUnprotectData};
    unsafe {
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut out: CRYPT_INTEGER_BLOB = std::mem::zeroed();
        let ok = CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut out,
        );
        if ok == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        windows_sys::Win32::Foundation::LocalFree(out.pbData as *mut std::ffi::c_void);
        Some(v)
    }
}

fn load_or_import_vault() -> Vec<Cred> {
    if let Some(path) = vault_file()
        && let Ok(enc) = std::fs::read(&path)
        && let Some(dec) = dpapi_decrypt(&enc)
        && let Ok(text) = String::from_utf8(dec)
    {
        let creds = parse_vault(&text);
        if !creds.is_empty() {
            return creds;
        }
    }
    // first run: import Chrome's exported "Chrome Passwords.csv"
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let h = std::path::PathBuf::from(home);
    let cands = [
        h.join("OneDrive")
            .join("Documents")
            .join("Chrome Passwords.csv"),
        h.join("Documents").join("Chrome Passwords.csv"),
        h.join("Downloads").join("Chrome Passwords.csv"),
    ];
    for c in &cands {
        if c.exists()
            && let Ok(text) = std::fs::read_to_string(c)
        {
            let creds = import_chrome_csv(&text);
            if !creds.is_empty() {
                save_vault(&creds);
                return creds;
            }
        }
    }
    Vec::new()
}

fn parse_csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_q = false;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if in_q {
            if c == '"' {
                if it.peek() == Some(&'"') {
                    field.push('"');
                    it.next();
                } else {
                    in_q = false;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' => in_q = true,
                ',' => row.push(std::mem::take(&mut field)),
                '\r' => {}
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                _ => field.push(c),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn host_from_url(u: &str) -> Option<String> {
    let u = u.trim();
    if !(u.starts_with("https://") || u.starts_with("http://")) {
        return None;
    }
    host_of(u).map(std::borrow::Cow::into_owned)
}

fn import_chrome_csv(text: &str) -> Vec<Cred> {
    let text = text.trim_start_matches('\u{feff}');
    let mut rows = parse_csv_rows(text);
    if rows.is_empty() {
        return Vec::new();
    }
    rows.remove(0); // header: name,url,username,password,note
    let mut out = Vec::new();
    for r in rows {
        if r.len() < 4 || r[3].is_empty() {
            continue;
        }
        if let Some(host) = host_from_url(&r[1]) {
            out.push(Cred {
                host,
                user: r[2].clone(),
                pass: r[3].clone(),
            });
        }
    }
    out
}

fn vault_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn vault_unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn serialize_vault(creds: &[Cred]) -> String {
    creds
        .iter()
        .map(|c| {
            format!(
                "{}\t{}\t{}",
                vault_escape(&c.host),
                vault_escape(&c.user),
                vault_escape(&c.pass)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_vault(text: &str) -> Vec<Cred> {
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 3 {
            out.push(Cred {
                host: vault_unescape(parts[0]),
                user: vault_unescape(parts[1]),
                pass: vault_unescape(parts[2]),
            });
        }
    }
    out
}

fn save_vault(creds: &[Cred]) {
    if let Some(path) = vault_file() {
        let text = serialize_vault(creds);
        if let Some(enc) = dpapi_encrypt(text.as_bytes()) {
            write_atomic(&path, &enc);
        }
    }
}

/// Find the saved login for a page hostname (exact, or a parent/child domain).
fn vault_lookup(hostname: &str) -> Option<(String, String)> {
    let h = hostname.trim().to_lowercase();
    let h = h.strip_prefix("www.").unwrap_or(&h).to_string();
    if h.is_empty() {
        return None;
    }
    // only the exact host or a parent domain of the page (page "mail.x.com"
    // matches saved "x.com") — never the other way round, so a password saved
    // for one subdomain is never offered to the bare domain
    for c in vault() {
        if c.host == h || h.ends_with(&format!(".{}", c.host)) {
            return Some((c.user.clone(), c.pass.clone()));
        }
    }
    None
}

fn init_script() -> String {
    include_str!("init.js").to_string()
}

// windows-sys imports (raw FFI)
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_PROCESS_ID_LIST,
    JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicProcessIdList, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, OpenProcess,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_input_keeps_urls_and_encodes_queries() {
        // no test here touches SEARCH_ENGINE, so the default (Google) is stable
        assert_eq!(normalize_input("example.com"), "https://example.com");
        assert_eq!(
            normalize_input("https://example.com/x"),
            "https://example.com/x"
        );
        assert_eq!(
            normalize_input("  hello world "),
            "https://www.google.com/search?q=hello%20world"
        );
        // UTF-8 percent-encoding: café 中 used to become %E9 %4E2D garbage
        assert_eq!(
            normalize_input("café 中"),
            "https://www.google.com/search?q=caf%C3%A9%20%E4%B8%AD"
        );
        assert_eq!(
            normalize_input("a+b&c=d"),
            "https://www.google.com/search?q=a%2Bb%26c%3Dd"
        );
        assert_eq!(normalize_input(""), "https://www.google.com");
    }

    #[test]
    fn host_parsing_is_clean() {
        assert_eq!(
            host_of("https://www.YouTube.com:443/watch?v=1").as_deref(),
            Some("youtube.com")
        );
        assert_eq!(
            host_of("http://user:pw@example.com:8080/x").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            host_of("https://sub.example.com/").as_deref(),
            Some("sub.example.com")
        );
        assert_eq!(host_of(""), None);
        assert_eq!(host_from_url("ftp://example.com"), None);
        assert_eq!(
            host_from_url("https://WWW.Example.com:8443/login").as_deref(),
            Some("example.com")
        );
    }

    #[test]
    fn js_str_handles_astral_chars_and_quotes() {
        assert_eq!(js_str("a\"b\\c"), "a\\\"b\\\\c");
        // astral characters must become UTF-16 surrogate pairs, not \ud83d + "e00"
        assert_eq!(js_str("x\u{1F600}y"), "x\\ud83d\\ude00y");
        assert_eq!(js_str("line\nbreak"), "line break");
        assert_eq!(js_str("a\u{0001}b"), "a\\u0001b");
    }

    #[test]
    fn js_html_str_keeps_newlines_and_breaks_script_tags() {
        assert_eq!(
            js_html_str("a\n</script>\"\\"),
            "a\\n\\u003c/script\\u003e\\\"\\\\"
        );
        assert_eq!(js_html_str("x\u{2028}y\tz"), "x\\u2028y\\tz");
    }

    #[test]
    fn json_str_escapes_script_breakers() {
        assert_eq!(json_str("</script>"), "\\u003c/script\\u003e");
        assert_eq!(json_str("a\u{0007}b"), "a\\u0007b");
        assert_eq!(json_str("x\u{2028}y"), "x\\u2028y");
    }

    #[test]
    fn internal_pages_have_titles() {
        assert_eq!(internal_title("settings"), "Settings");
        assert_eq!(internal_title("history"), "History");
        assert_eq!(internal_title("downloads"), "Downloads");
        assert_eq!(internal_title("home"), "Home");
        assert_eq!(internal_title("nonsense"), "Home");
    }

    #[test]
    fn history_rows_dedupe_newest_wins_and_cap() {
        // 620 visits spread over 300 URLs, interleaved with junk + a bad scheme
        let mut t = String::new();
        for i in 0..620 {
            t.push_str(&format!(
                "{}\tpage {}\thttps://example.com/{}\n",
                i,
                i,
                i % 300
            ));
        }
        t.push_str("999\tbad\tjavascript:alert(1)\n");
        t.push('\n');
        let rows = history_rows_capped(&t, HISTORY_LIMIT_MAX);
        assert_eq!(rows.len(), 300);
        // newest visit first, and the newest row is the one that survives per URL
        assert_eq!(rows[0].0, 619);
        assert_eq!(rows[0].1, "page 619");
        assert_eq!(rows[0].2, "https://example.com/19");
        assert_eq!(
            rows.iter()
                .filter(|r| r.2 == "https://example.com/19")
                .count(),
            1
        );
        assert!(rows.iter().all(|r| r.2.starts_with("https://")));
        // 700 distinct URLs are capped at whatever the caller allows
        let mut big = String::new();
        for i in 0..700 {
            big.push_str(&format!("{}\tt\thttps://example.com/{}\n", i, i));
        }
        let capped = history_rows_capped(&big, 500);
        assert_eq!(capped.len(), 500);
        assert_eq!(capped[0].0, 699);
        assert_eq!(capped[499].0, 200);
        // the default retention limit applies when the caller doesn't pin one
        let all = history_rows_capped(&big, HISTORY_LIMIT_MAX);
        assert_eq!(all.len(), 700);
    }

    #[test]
    fn history_text_roundtrips_borrowed_rows() {
        let mut t = String::new();
        for i in 0..50 {
            t.push_str(&format!("{}\ttitle {}\thttps://example.com/{}\n", i, i, i));
        }
        let rows = history_rows_capped(&t, HISTORY_LIMIT_MAX);
        let text = history_text(&rows);
        let back = history_rows_capped(&text, HISTORY_LIMIT_MAX);
        assert_eq!(back.len(), rows.len());
        for (a, b) in rows.iter().zip(back.iter()) {
            assert_eq!(a, b);
        }
    }

    #[test]
    fn history_limit_stays_inside_the_offered_range() {
        // the setting only makes sense at the four sizes Settings offers;
        // anything else folds back into the allowed range
        for (stored, expect) in [
            (0, HISTORY_LIMIT_MIN),
            (999, HISTORY_LIMIT_MIN),
            (1_000, 1_000),
            (10_000, 10_000),
            (50_000, 50_000),
            (100_000, 100_000),
            (999_999, HISTORY_LIMIT_MAX),
        ] {
            HISTORY_LIMIT.store(stored, Ordering::Relaxed);
            assert_eq!(history_limit(), expect, "stored {stored}");
        }
        HISTORY_LIMIT.store(HISTORY_LIMIT_DEFAULT, Ordering::Relaxed);
        assert_eq!(history_limit(), HISTORY_LIMIT_DEFAULT);
    }

    #[test]
    fn closing_a_tab_focuses_its_neighbour() {
        assert_eq!(neighbour_after_close(3, 0), Some(0)); // first -> right neighbour
        assert_eq!(neighbour_after_close(3, 1), Some(1)); // middle -> one that shifted in
        assert_eq!(neighbour_after_close(2, 2), Some(1)); // last -> left neighbour
        assert_eq!(neighbour_after_close(1, 0), Some(0));
        assert_eq!(neighbour_after_close(0, 0), None);
    }

    #[test]
    fn downloads_log_trims_to_newest_200() {
        let small = "0\ta\tp\tu\n".repeat(400);
        assert!(trim_downloads_text(&small).is_none());
        let mut t = String::new();
        for i in 0..450 {
            t.push_str(&format!("{}\tn{}\tp{}\tu{}\n", i, i, i, i));
        }
        let trimmed = trim_downloads_text(&t).unwrap();
        assert_eq!(trimmed.lines().count(), 200);
        assert!(trimmed.lines().next().unwrap().starts_with("250\t"));
        assert!(trimmed.ends_with('\n'));
    }

    #[test]
    fn write_atomic_replaces_existing_and_creates_dirs() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("data.txt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&p, "old").unwrap();
        write_atomic(&p, b"new contents");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new contents");
        assert!(!dir.join("data.txt.tmp").exists());
        let fresh = dir.join("nested").join("fresh.txt");
        write_atomic(&fresh, b"hello");
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn burst_detection_sees_only_recent_tab_events() {
        let c: std::cell::Cell<Option<std::time::Instant>> = std::cell::Cell::new(None);
        // no tab event yet: never a burst
        assert!(!burst_since(&c, BURST_QUIET));
        // a just-marked event is one
        c.set(Some(std::time::Instant::now()));
        assert!(burst_since(&c, BURST_QUIET));
        // an event older than the quiet window is not
        c.set(Some(
            std::time::Instant::now()
                .checked_sub(BURST_QUIET + Duration::from_millis(50))
                .unwrap(),
        ));
        assert!(!burst_since(&c, BURST_QUIET));
    }

    #[test]
    fn tabs_json_matches_legacy_format() {
        let old = std::time::Instant::now();
        let mut ts = TabsState {
            tabs: vec![test_tab(1, old), test_tab(2, old), test_tab(3, old)],
            active: 2,
            next_id: 4,
            win: (1280, 860),
            modal_open: false,
            closed: Vec::new(),
            last_view_change: old,
        };
        ts.tabs[0].title = "a\"b\\c".into();
        ts.tabs[0].url = "https://example.com/".into();
        ts.tabs[0].internal = "home".into();
        ts.tabs[1].title = "Home".into();
        ts.tabs[2].spare = true; // spare tabs are never listed
        let shared = Rc::new(RefCell::new(ts));
        let mut out = String::new();
        push_tabs_json(&mut out, &shared);
        assert_eq!(
            out,
            "[{\"id\":1,\"title\":\"a\\\"b\\\\c\",\"active\":false,\"url\":\"https://example.com/\",\"internal\":\"home\"},{\"id\":2,\"title\":\"Home\",\"active\":true,\"url\":\"\",\"internal\":\"\"}]"
        );
        assert_eq!(clean_tsv("a\tb\nc\rd"), "a b c d");
        assert_eq!(js_str("x\u{1F600}"), "x\\ud83d\\ude00");
        assert_eq!(json_str("</script>"), "\\u003c/script\\u003e");
    }

    #[test]
    fn fill_template_replaces_known_keys_and_leaves_unknown() {
        let out = fill_template(
            "<b>{{NAME}}</b> {{UNKNOWN}} {{NAME}} {{",
            &[("NAME", "x&y"), ("OTHER", "z")],
        );
        assert_eq!(out, "<b>x&y</b> {{UNKNOWN}} x&y {{");
        assert_eq!(fill_template("plain", &[]), "plain");
        assert_eq!(fill_template("{{A}}", &[("A", "")]), "");
    }

    fn test_tab(id: u64, last_active: std::time::Instant) -> Tab {
        Tab {
            id,
            view: None,
            title: String::new(),
            url: String::new(),
            hist_url: String::new(),
            is_home: false,
            internal: String::new(),
            offline: false,
            view_gen: 0,
            zoom: 1.0,
            last_active,
            spare: false,
            shown: false,
            bounds: (0, 0),
        }
    }

    #[test]
    fn set_active_tab_starts_the_idle_clock_when_a_tab_is_left() {
        let old = std::time::Instant::now() - std::time::Duration::from_secs(120);
        let mut ts = TabsState {
            tabs: vec![test_tab(1, old), test_tab(2, old)],
            active: 1,
            next_id: 3,
            win: (1280, 860),
            modal_open: false,
            closed: Vec::new(),
            last_view_change: old,
        };
        set_active_tab(&mut ts, 2);
        assert_eq!(ts.active, 2);
        // the tab we left is "left now", not "opened 120 s ago" - it keeps its
        // warm webview for the grace period instead of ghosting at once
        assert!(ts.tabs[0].last_active > old + std::time::Duration::from_secs(100));
        assert!(ts.tabs[1].last_active >= ts.tabs[0].last_active);
        // re-selecting the active tab does not touch the other tab's clock
        let a0 = ts.tabs[0].last_active;
        set_active_tab(&mut ts, 2);
        assert_eq!(ts.active, 2);
        assert_eq!(ts.tabs[0].last_active, a0);
    }

    #[test]
    fn json_escape_fast_path_matches_slow_path() {
        // the fast path must produce byte-identical output to the per-char escaper
        let cases = [
            "",
            "plain ascii 123",
            "quotes\"inside",
            "back\\slash",
            "a<b>&c",
            "line\nbreak\ttab\rcr",
            "ctrl \u{1} mid \u{7f}",
            "emoji 🙂 astral \u{10448}",
            "sep\u{2028}sep\u{2029}end",
            "https://example.com/some/path/42",
        ];
        for c in cases {
            let mut fast = String::new();
            push_json_str(&mut fast, c);
            let mut slow = String::new();
            push_json_str_escaped(&mut slow, c);
            assert_eq!(fast, slow, "mismatch on {c:?}");
        }
    }

    #[test]
    fn tsv_fast_path_matches_slow_path() {
        let cases = [
            "clean",
            "tab\there",
            "nl\nhere",
            "cr\rhere",
            "all\t\n\rthree",
        ];
        for c in cases {
            let mut fast = String::new();
            push_tsv(&mut fast, c);
            let mut slow = String::new();
            for ch in c.chars() {
                slow.push(if matches!(ch, '\t' | '\n' | '\r') {
                    ' '
                } else {
                    ch
                });
            }
            assert_eq!(fast, slow, "mismatch on {c:?}");
        }
    }

    #[test]
    #[ignore = "timings only: cargo test --release -- --ignored --nocapture"]
    fn bench_history_hot_paths() {
        let mut t = String::new();
        let now = 1_735_000_000i64;
        for i in 0..120_000 {
            let _ = writeln!(
                t,
                "{}\tPage {} — a fairly typical title\thttps://example{}.com/some/path/{}",
                now - (i / 400) * 86_400 - (i % 400),
                i,
                i % 5,
                i
            );
        }
        let rows = history_rows_capped(&t, 100_000);
        assert_eq!(rows.len(), 100_000);
        // least-noise timing: report the BEST of N (first-run cache effects
        // and scheduler blips otherwise dominate millisecond-scale phases).
        // black_box keeps LLVM from deleting "unused" work.
        fn best(mut n: usize, mut f: impl FnMut()) -> std::time::Duration {
            let mut d = std::time::Duration::MAX;
            while n > 0 {
                n -= 1;
                let s = std::time::Instant::now();
                f();
                let e = s.elapsed();
                if e < d {
                    d = e;
                }
            }
            d
        }

        let json = best(10, || {
            let mut data = String::with_capacity(64 + rows.len() * 96);
            data.push('[');
            for (ts, title, url) in &rows {
                let _ = write!(data, "{{\"ts\":{ts},\"t\":\"");
                push_json_str(&mut data, title);
                data.push_str("\",\"u\":\"");
                push_json_str(&mut data, url);
                data.push_str("\",\"h\":\"");
                push_json_str(&mut data, host_of(url).as_deref().unwrap_or(""));
                data.push_str("\"},");
            }
            std::hint::black_box(&data);
        });
        println!("json build (100k rows, 3 escape passes): {json:?}");

        let parse = best(10, || {
            std::hint::black_box(&parse_history(&t));
        });
        println!("parse_history (120k lines): {parse:?}");

        let sort = best(10, || {
            let mut e = parse_history(&t);
            e.sort_by_key(|r| std::cmp::Reverse(r.0));
            std::hint::black_box(&e);
        });
        println!("parse+sort (isolate the dedupe share below): {sort:?}");

        let fold = best(10, || {
            std::hint::black_box(&history_rows_capped(&t, 100_000));
        });
        println!("history_rows_capped (parse+sort+dedupe): {fold:?}");

        let textout = best(10, || {
            let mut out = String::new();
            for (ts, title, url) in &rows {
                let _ = writeln!(out, "{ts}\t{title}\t{url}");
            }
        });
        println!("history_text (100k rows): {textout:?}");
    }

    #[test]
    fn process_tree_collects_descendants_without_cycles() {
        // 1 -> 10 -> 11 -> 14, 10 -> 12; 2 unrelated; 13 self-parent; back-edges form cycles
        let pairs = [
            (1, 0),
            (10, 1),
            (11, 10),
            (12, 10),
            (2, 0),
            (13, 13),
            (14, 11),
            (1, 10),
            (10, 1),
        ];
        let tree = collect_descendants(1, &pairs);
        for pid in [1, 10, 11, 12, 14] {
            assert!(tree.contains(&pid), "missing {pid}: {tree:?}");
        }
        assert!(!tree.contains(&2));
        assert!(!tree.contains(&13));
        assert_eq!(tree.iter().filter(|&&p| p == 10).count(), 1);
    }

    #[test]
    fn proc_mem_and_trim_handle_self_process() {
        // one EX2 read: the private working set sits inside the working set
        let m = proc_mem(unsafe { GetCurrentProcess() }).expect("memory counters for self");
        assert!(m.ws > 0, "working set is never zero for a live process");
        assert!(
            m.priv_ws > 0 && m.priv_ws <= m.ws,
            "private WS {} must be within WS {}",
            m.priv_ws,
            m.ws
        );
        // trimming an empty list is a no-op; trimming self must not fail or
        // corrupt the handle path, and memory keeps reporting afterwards
        assert_eq!(trim_pids(&[]), 0);
        let _ = trim_pids(&[std::process::id()]);
        let m2 = proc_mem(unsafe { GetCurrentProcess() }).expect("memory counters after trim");
        assert!(m2.ws > 0);
    }

    #[test]
    fn session_parser_reads_rows_and_skips_old_builtin_tabs() {
        let text = "0\thttps://example.com/\tExample\t\n1\t\tHome\thome\n0\t\tSettings\tsettings\n1\thttps://a.test/x\tA\t\n0\t\tDownloads\tdownloads\n";
        let rows = parse_session(text);
        assert_eq!(rows.len(), 3);
        assert!(!rows[0].0);
        assert_eq!(rows[0].1, "https://example.com/");
        assert_eq!(rows[0].2, "Example");
        assert!(rows[1].0);
        assert!(rows[1].1.is_empty());
        assert_eq!(rows[1].3, "home");
        assert_eq!(rows[2].1, "https://a.test/x");
        assert_eq!(rows[2].2, "A");
        // capped at 30 lines like the restore path
        let many = "0\thttps://x/\tX\t\n".repeat(40);
        assert_eq!(parse_session(&many).len(), 30);
    }

    #[test]
    fn settings_parse_defaults_and_roundtrip() {
        let d = Settings::default();
        assert!(d.autofill && d.history && d.session && d.gpu && d.shader && d.memory);
        assert!(d.home_bookmarks);
        assert!(!d.cookie_clear);
        assert_eq!(d.engine, 0);
        assert_eq!(d.history_limit, HISTORY_LIMIT_DEFAULT);

        let mut s = Settings::parse(
            "autofill=0\nengine=ddg\nhistorylimit=5\ncookieclear=1\nbogus=1\nnoequals\n",
        );
        assert!(!s.autofill);
        assert!(s.history);
        assert!(s.cookie_clear);
        assert_eq!(s.engine, 1);
        // clamped to the range Settings offers
        assert_eq!(s.history_limit, HISTORY_LIMIT_MIN);
        // unknown keys are rejected and leave the value untouched
        assert!(!s.set_kv("bogus", "0"));
        assert!(!s.set_kv("noequals", ""));
        // the file written by to_file parses back to the exact same value
        assert_eq!(s, Settings::parse(&s.to_file()));
        assert_eq!(Settings::parse("engine=bing").engine, 2);
        assert_eq!(Settings::parse("engine=google").engine, 0);
        assert_eq!(Settings::parse("engine=nope").engine, 0);
        assert_eq!(
            Settings::parse("historylimit=9999999").history_limit,
            HISTORY_LIMIT_MAX
        );
        assert_eq!(
            Settings::parse("historylimit=wat").history_limit,
            HISTORY_LIMIT_DEFAULT
        );
        let mut m = Settings::default();
        assert!(m.set_kv("memorysaver", "0"));
        assert!(!m.memory);
        assert!(m.set_kv("memorysaver", "1"));
        assert!(m.memory);
        assert!(m.set_kv("homebookmarks", "0"));
        assert!(!m.home_bookmarks);
        assert!(m.set_kv("homebookmarks", "1"));
        assert!(m.home_bookmarks);
    }

    #[test]
    fn settings_js_args_follow_the_hook_order() {
        // must match __feSheetSettings(a,h,s,e,hl,cc,g,sh,ms,hb) in main.rs
        let s = Settings {
            autofill: false,
            history: true,
            session: false,
            cookie_clear: true,
            gpu: false,
            shader: true,
            memory: false,
            home_bookmarks: false,
            engine: 2,
            history_limit: 10_000,
        };
        assert_eq!(
            s.js_args(),
            "false,true,false,2,10000,true,false,true,false,false"
        );
        assert_eq!(
            Settings::default().js_args(),
            "true,true,true,0,10000,false,true,true,true,true"
        );
    }

    #[test]
    fn engine_helpers_cover_all_three_engines() {
        for (id, slug, name, home) in [
            (0u8, "google", "Google", "https://www.google.com"),
            (1, "ddg", "DuckDuckGo", "https://duckduckgo.com"),
            (2, "bing", "Bing", "https://www.bing.com"),
        ] {
            assert_eq!(engine_from_slug(slug), id);
            assert_eq!(engine_slug(id), slug);
            assert_eq!(engine_name_for(id), name);
            assert_eq!(engine_home(id), home);
            assert!(engine_search_url(id, "a%20b").ends_with("?q=a%20b"));
        }
        assert_eq!(
            engine_search_url(0, "q"),
            "https://www.google.com/search?q=q"
        );
        assert_eq!(engine_search_url(1, "q"), "https://duckduckgo.com/?q=q");
        assert_eq!(engine_search_url(2, "q"), "https://www.bing.com/search?q=q");
        // unknown ids fall back to Google instead of panicking
        assert_eq!(engine_slug(9), "google");
        assert_eq!(engine_name_for(9), "Google");
        assert_eq!(engine_home(9), "https://www.google.com");
    }

    #[test]
    fn settings_template_vars_reflect_the_snapshot() {
        let s = Settings {
            autofill: false,
            history: true,
            session: false,
            cookie_clear: true,
            gpu: false,
            shader: true,
            memory: false,
            home_bookmarks: false,
            engine: 2,
            history_limit: 50_000,
        };
        let vars = settings_template_vars(&s, "7");
        let get = |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.as_str())
                .unwrap_or("<missing>")
        };
        assert_eq!(get("VERSION"), APP_VERSION);
        assert_eq!(get("VAULT"), "7");
        assert_eq!(get("AUTOFILL_CLASS"), "off");
        assert_eq!(get("AUTOFILL_ARIA"), "false");
        assert_eq!(get("HISTORY_CLASS"), "on");
        assert_eq!(get("HISTORY_ARIA"), "true");
        assert_eq!(get("SESSION_CLASS"), "off");
        assert_eq!(get("COOKIECLEAR_CLASS"), "on");
        assert_eq!(get("ENG_GOOGLE"), "");
        assert_eq!(get("ENG_DDG"), "");
        assert_eq!(get("ENG_BING"), "on");
        assert_eq!(get("HL_1K"), "");
        assert_eq!(get("HL_10K"), "");
        assert_eq!(get("HL_50K"), "on");
        assert_eq!(get("HL_100K"), "");
        assert_eq!(get("GPU_CLASS"), "off");
        assert_eq!(get("GPU_ARIA"), "false");
        assert_eq!(get("SHADER_CLASS"), "on");
        assert_eq!(get("SHADER_ARIA"), "true");
        assert_eq!(get("MEMORY_CLASS"), "off");
        assert_eq!(get("MEMORY_ARIA"), "false");
        assert_eq!(get("HOMEBOOKMARKS_CLASS"), "off");
        assert_eq!(get("HOMEBOOKMARKS_ARIA"), "false");
    }

    /// Every `{{NAME}}` placeholder in a template, in source order.
    fn placeholders(src: &str) -> std::collections::BTreeSet<String> {
        let mut names = std::collections::BTreeSet::new();
        let mut rest = src;
        while let Some(a) = rest.find("{{") {
            let after = &rest[a + 2..];
            if let Some(b) = after.find("}}") {
                names.insert(after[..b].to_string());
                rest = &after[b + 2..];
            } else {
                break;
            }
        }
        names
    }

    #[test]
    #[ignore = "timings only: cargo test --release -- --ignored --nocapture"]
    fn bench_stats_hot_paths() {
        let pids = tree_pids();
        let _ = tree_totals(&pids);
        let n = 60u32;
        let t = std::time::Instant::now();
        let mut pairs = Vec::new();
        for _ in 0..n {
            pairs = process_pairs();
        }
        let pq = t.elapsed() / n;
        let t = std::time::Instant::now();
        let mut pids = Vec::new();
        for _ in 0..n {
            pids = unsafe { collect_descendants(GetCurrentProcessId(), &pairs) };
        }
        let cd = t.elapsed() / n;
        let t = std::time::Instant::now();
        for _ in 0..n {
            let _ = tree_totals(&pids);
        }
        let tt = t.elapsed() / n;
        let t = std::time::Instant::now();
        for _ in 0..n {
            let _ = self_ws();
        }
        let sw = t.elapsed() / n;
        println!(
            "stats tick: process_pairs={pq:?} collect={cd:?} tree_totals={tt:?} self_ws={sw:?} (pairs={}, pids={})",
            pairs.len(),
            pids.len()
        );
    }

    #[test]
    fn process_list_parser_reads_entries_and_ignores_bad_offsets() {
        let sz = std::mem::size_of::<SystemProcessInfoHead>();
        let mut buf = vec![0u8; sz * 2 + 16];
        let mut e1: SystemProcessInfoHead = unsafe { std::mem::zeroed() };
        e1.next_entry_offset = (sz + 8) as u32; // padded entry: next starts 8 bytes later
        e1.unique_process_id = 100;
        e1.inherited_from_unique_process_id = 4;
        unsafe {
            std::ptr::write_unaligned(buf.as_mut_ptr() as *mut SystemProcessInfoHead, e1);
        }
        let mut e2: SystemProcessInfoHead = unsafe { std::mem::zeroed() };
        e2.next_entry_offset = 0;
        e2.unique_process_id = 200;
        e2.inherited_from_unique_process_id = 100;
        unsafe {
            std::ptr::write_unaligned(
                buf.as_mut_ptr().add(sz + 8) as *mut SystemProcessInfoHead,
                e2,
            );
        }
        // trailing 8 bytes shorter than an entry: ignored
        assert_eq!(parse_process_pairs(&buf), vec![(100, 4), (200, 100)]);
        // empty / undersized buffers yield no entries
        assert!(parse_process_pairs(&[]).is_empty());
        assert!(parse_process_pairs(&buf[..sz - 1]).is_empty());
        // a zero next-offset terminates; a truncated tail is ignored
        let mut e3: SystemProcessInfoHead = unsafe { std::mem::zeroed() };
        e3.next_entry_offset = u32::MAX / 2; // beyond the buffer
        e3.unique_process_id = 7;
        let mut bad = vec![0u8; sz];
        unsafe { std::ptr::write_unaligned(bad.as_mut_ptr() as *mut SystemProcessInfoHead, e3) };
        assert_eq!(parse_process_pairs(&bad), vec![(7, 0)]);
    }

    #[test]
    fn builtin_page_templates_fill_every_placeholder() {
        // Settings: the template's placeholders are exactly the keys
        // settings_template_vars supplies - adding a {{NAME}} to settings.html
        // without wiring it in Rust (or vice versa) fails here.
        let vars = settings_template_vars(&Settings::default(), "0");
        let keys: std::collections::BTreeSet<String> =
            vars.iter().map(|(k, _)| k.to_string()).collect();
        assert_eq!(placeholders(include_str!("settings.html")), keys);

        // chrome layer: the baked toggles are filled at startup
        let chrome = fill_template(
            include_str!("chrome.html"),
            &[
                ("SHADER_ALLOWED", "false"),
                ("RAIL_ORDER", "[]"),
                ("AUTOTRIM_WARN", "true"),
                ("CPU_WARN", "true"),
            ],
        );
        assert!(
            placeholders(&chrome).is_empty(),
            "unfilled chrome.html placeholders: {:?}",
            placeholders(&chrome)
        );

        // Home / History / Downloads: build with the real template functions
        // (none of these touch the user's profile or mutate globals).
        for (name, html) in [
            ("home.html", home_page_html()),
            ("history.html", history_page_html("[]", 0, true)),
            ("downloads.html", downloads_page_html_with("[]", 0, true)),
        ] {
            assert!(
                placeholders(&html).is_empty(),
                "unfilled {name} placeholders: {:?}",
                placeholders(&html)
            );
        }
    }

    #[test]
    fn release_version_and_changelog_agree() {
        // Cargo.toml, the runtime APP_VERSION and the newest What's-new entry
        // must move together on every release bump.
        assert_eq!(APP_VERSION, env!("CARGO_PKG_VERSION"));
        assert_eq!(UPDATES.last().expect("changelog is empty").0, APP_VERSION);
    }

    #[test]
    fn rail_order_keys_are_sanitized() {
        // commas split, whitespace trims, anything that isn't a host-like key
        // (markup, slashes, quotes, empty slots) is dropped
        assert_eq!(
            rail_keys(" github.com , wikipedia.org,<script>, ,../evil,\"x\""),
            vec!["github.com", "wikipedia.org"]
        );
        assert!(rail_keys(",,, ,").is_empty());
    }

    #[test]
    fn offline_page_escapes_the_failed_address() {
        let html = offline_page_html("http://exa<mple.com:8080/a?b=1&c=2", 12);
        assert!(html.contains("<title>exa&lt;mple.com</title>"));
        assert!(html.contains(">exa&lt;mple.com:8080</div>"));
        assert!(html.contains("ERR_CONNECTION_REFUSED"));
        assert!(!html.contains("<mple"));
        assert!(!html.contains("@@"));
        // the error document is swapped in place (history entry kept) and the
        // card re-installs what document.open() dropped: buttons, the key relay
        // (shortcuts, Esc, Enter) and Ctrl+wheel zoom, posting over wry's ipc
        // with WebView2's native bridge as the fallback
        let js = offline_page_script("http://exa<mple.com:8080/a?b=1&c=2", 12);
        assert!(js.contains("d.open();d.write(\"<!doctype html>"));
        assert!(js.contains("chrome.webview"));
        assert!(js.contains("post('retry|')"));
        assert!(js.contains("post('nav|home')"));
        assert!(js.contains("addEventListener('contextmenu'"));
        assert!(js.contains("post('shortcut|esc')"));
        assert!(js.contains("post('shortcut|'+n)"));
        for key in [
            "n='back'",
            "n='forward'",
            "n='reload'",
            "n='fullscreen'",
            "n='newtab'",
            "n='close'",
            "n='locate'",
            "n='find'",
            "n='zoomin'",
            "n='zoomout'",
            "n='zoomreset'",
            "n='bookmark'",
        ] {
            assert!(js.contains(key), "offline key relay missing {key}");
        }
        assert!(js.contains("wheel"));
        let (msg, code) = offline_copy(13, "nowhere.invalid");
        assert!(msg.contains("couldn't find nowhere.invalid"));
        assert_eq!(code, "ERR_NAME_NOT_RESOLVED");
        assert_eq!(
            authority_of("https://user:pw@www.example.com:8443/x?y=1#z"),
            "www.example.com:8443"
        );
    }

    #[test]
    fn ferrum_ui_documents_block_the_edge_context_menu() {
        // The chrome layer and the injected init script (Home, the sheet pages,
        // local documents) suppress WebView2's default Edge menu themselves; the
        // init script only opts out top-level local documents and the shell's
        // srcdoc sheet frames, so real http/https pages keep their menu.
        assert!(include_str!("chrome.html").contains("addEventListener('contextmenu'"));
        let init = include_str!("init.js");
        assert!(init.contains("addEventListener('contextmenu'"));
        assert!(init.contains("location.href === 'about:srcdoc'"));
        assert!(init.contains("location.protocol !== 'http:' && location.protocol !== 'https:'"));
    }

    #[test]
    fn new_window_requests_open_in_ferrum_tabs() {
        assert_eq!(
            new_window_target("https://example.com/a?b=1#c"),
            NewWindowTarget::Url("https://example.com/a?b=1#c")
        );
        assert_eq!(
            new_window_target(" http://127.0.0.1:8799/page2 "),
            NewWindowTarget::Url("http://127.0.0.1:8799/page2")
        );
        assert_eq!(
            new_window_target("HTTPS://Example.com/"),
            NewWindowTarget::Url("HTTPS://Example.com/")
        );
        // empty / about:blank popups land on Home, never an empty white tab
        assert_eq!(new_window_target(""), NewWindowTarget::Home);
        assert_eq!(new_window_target("about:blank"), NewWindowTarget::Home);
        // everything else stays ignored, like the engine's old default
        assert_eq!(new_window_target("mailto:a@b.c"), NewWindowTarget::Ignore);
        assert_eq!(
            new_window_target("javascript:void(0)"),
            NewWindowTarget::Ignore
        );
        assert_eq!(
            new_window_target("blob:https://example.com/x"),
            NewWindowTarget::Ignore
        );
    }

    #[test]
    fn window_geometry_is_parsed_and_clamped_to_a_monitor() {
        assert_eq!(
            parse_window_geom("x=120\ny=80\nw=1000\nh=640\nmax=1\n"),
            Some((120, 80, 1000, 640, true))
        );
        assert_eq!(
            parse_window_geom("x=-1500\ny=0\nw=1200\nh=800\n"),
            Some((-1500, 0, 1200, 800, false))
        );
        // missing or broken fields fall back to the default placement
        assert_eq!(parse_window_geom("x=1\ny=2\nw=3\n"), None);
        assert_eq!(parse_window_geom("garbage"), None);
        assert_eq!(parse_window_geom(""), None);

        let mons = [(0, 0, 2560, 1440), (-1920, 0, 1920, 1080)];
        // inside the primary monitor: kept as saved
        assert_eq!(
            fit_window_geom((120, 80, 1000, 640), &mons, 720, 480),
            Some((120, 80, 1000, 640))
        );
        // on the secondary monitor to the left: kept there
        assert_eq!(
            fit_window_geom((-1500, 100, 1200, 800), &mons, 720, 480),
            Some((-1500, 100, 1200, 800))
        );
        // display gone (rect only overlapped the secondary): default placement
        assert_eq!(
            fit_window_geom((-1500, 100, 1200, 800), &mons[..1], 720, 480),
            None
        );
        assert_eq!(fit_window_geom((100, 100, 800, 600), &[], 720, 480), None);
        // bigger than the monitor: capped to the monitor
        assert_eq!(
            fit_window_geom((0, 0, 3000, 2000), &mons, 720, 480),
            Some((0, 0, 2560, 1440))
        );
        // hanging off the right edge: slid back fully inside
        assert_eq!(
            fit_window_geom((2000, 100, 1200, 800), &mons, 720, 480),
            Some((1360, 100, 1200, 800))
        );
        // smaller than the minimum: grown to the minimum
        assert_eq!(
            fit_window_geom((10, 10, 300, 200), &mons, 720, 480),
            Some((10, 10, 720, 480))
        );
    }

    #[test]
    fn autotrim_warning_stays_on_until_ticked_off() {
        assert!(warn_flag_enabled_from(None));
        assert!(warn_flag_enabled_from(Some("")));
        assert!(warn_flag_enabled_from(Some("on")));
        assert!(!warn_flag_enabled_from(Some("off")));
        assert!(!warn_flag_enabled_from(Some(" off \n")));
    }

    #[test]
    fn ctrl_d_bookmarks_from_pages_chrome_sheets_and_the_offline_card() {
        // Ctrl+D toggles the active tab's bookmark (same path as the star):
        // relayed from focused web pages, handled by the chrome layer when the
        // toolbar/address bar has focus, re-installed on the offline card and
        // fired by the Settings Shortcuts pill. Ctrl+Shift+D stays Duplicate.
        let init = include_str!("init.js");
        assert!(init.contains("mod && e.shiftKey && k === 'd') name = 'duplicate'"));
        assert!(init.contains("mod && !e.shiftKey && k === 'd') name = 'bookmark'"));
        let chrome = include_str!("chrome.html");
        assert!(chrome.contains("mod && !e.shiftKey && k === 'd') name = 'bookmark'"));
        assert!(chrome.contains(
            "case 'bookmark': if (star && !star.disabled) send('bookmark|toggle'); break;"
        ));
        assert!(chrome.contains("title=\"Bookmark this page (Ctrl+D)\""));
        assert!(chrome.contains("'Remove bookmark (Ctrl+D)'"));
        let offline = offline_page_script("http://example.com/", 12);
        assert!(offline.contains("mod&&e.shiftKey&&k==='d')n='duplicate'"));
        assert!(offline.contains("mod&&!e.shiftKey&&k==='d')n='bookmark'"));
        let settings = include_str!("settings.html");
        assert!(settings.contains("data-sc=\"bookmark\""));
        // only real web pages can be bookmarked
        assert!(can_bookmark("http://example.com/"));
        assert!(can_bookmark("https://127.0.0.1:8080/x"));
        assert!(!can_bookmark(""));
        assert!(!can_bookmark("about:blank"));
        assert!(!can_bookmark("file:///C:/x"));
        assert!(!can_bookmark("javascript:alert(1)"));
    }

    #[test]
    fn mouse_back_and_forward_buttons_use_ferrum_history() {
        // Side mouse buttons (DOM button 3 = back, 4 = forward) are swallowed
        // in every layer and relayed through the same back/forward shortcut
        // path as Alt+Left/Right. preventDefault sits on mousedown + mouseup +
        // auxclick so WebView2's native back/forward never double-fires on
        // pages; the relay fires on auxclick.
        let offline = offline_page_script("http://example.com/", 12);
        for (name, src) in [
            ("init.js", include_str!("init.js")),
            ("chrome.html", include_str!("chrome.html")),
            ("offline", offline.as_str()),
        ] {
            assert!(
                src.contains("e.button !== 3 && e.button !== 4")
                    || src.contains("e.button!==3&&e.button!==4"),
                "{name}: side buttons not gated"
            );
            assert!(
                src.contains("post('shortcut|' + (e.button === 3 ? 'back' : 'forward'))")
                    || src.contains("post('shortcut|'+(e.button===3?'back':'forward'))")
                    || src.contains("window.ferrumShortcut(e.button === 3 ? 'back' : 'forward')"),
                "{name}: side buttons not relayed as back/forward"
            );
            assert!(
                src.contains("'mousedown', 'mouseup', 'auxclick'")
                    || src.contains("['mousedown','mouseup','auxclick']"),
                "{name}: mousedown/mouseup/auxclick not all prevented"
            );
        }
    }

    #[test]
    fn closed_tab_undo_toast_wiring() {
        // the toast's label falls back from the tab title to the site host,
        // then the built-in name, then a generic one
        assert_eq!(
            closed_tab_label("Example Domain", "https://example.com/a", ""),
            "Example Domain"
        );
        assert_eq!(
            closed_tab_label("", "https://www.example.com/a", ""),
            "example.com"
        );
        assert_eq!(
            closed_tab_label("about:blank", "https://example.com/", ""),
            "example.com"
        );
        assert_eq!(closed_tab_label("", "", "home"), "Home");
        assert_eq!(closed_tab_label("  ", "", ""), "New tab");
        assert_eq!(closed_tab_label("", "", "settings"), "settings");
        // the chrome layer owns the toast, the Undo pill relays Ctrl+Shift+T,
        // and it shares the tab-strip slot with the download toast
        let ch = include_str!("chrome.html");
        for needle in [
            "id=\"undoToast\"",
            "window.ferrumTabClosed = function (label)",
            "window.ferrumUndoToastHide",
            "window.ferrumDlToastHide",
            "window.ferrumShortcut('reopen'); // same relay as Ctrl+Shift+T on the chrome layer",
            "body.rail-editing .undo-toast",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        // the Rust -> chrome relay quotes and escapes the label safely
        assert_eq!(
            closed_toast_js(Some("Example \"Domain\" <x>")),
            "window.ferrumTabClosed && window.ferrumTabClosed(\"Example \\\"Domain\\\" \\u003cx\\u003e\")"
        );
        assert_eq!(
            closed_toast_js(Some("plain")),
            "window.ferrumTabClosed && window.ferrumTabClosed(\"plain\")"
        );
        assert_eq!(
            closed_toast_js(None),
            "window.ferrumTabClosed && window.ferrumTabClosed(null)"
        );
    }

    #[test]
    fn per_site_zoom_is_remembered_by_host() {
        // only real web pages have a site key; the www. prefix is dropped
        assert_eq!(
            site_zoom_key("https://www.example.com/a?b=1").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            site_zoom_key("http://127.0.0.1:8096/beta").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(site_zoom_key(""), None);
        assert_eq!(site_zoom_key("about:blank"), None);
        assert_eq!(site_zoom_key("file:///C:/x.html"), None);
        assert_eq!(site_zoom_key("chrome-error://chromewebdata/"), None);
        // store / lookup / clear at 100%
        let mut map: Vec<(String, f64)> = Vec::new();
        assert!(site_zoom_store(&mut map, "https://example.com/a", 1.2));
        assert!(site_zoom_store(&mut map, "https://www.rust-lang.org/", 0.8));
        assert_eq!(
            site_zoom_lookup(&map, "http://example.com/other"),
            Some(1.2)
        );
        assert_eq!(site_zoom_lookup(&map, "https://rust-lang.org/x"), Some(0.8));
        assert_eq!(site_zoom_lookup(&map, "https://github.com/"), None);
        // built-in pages never touch the map
        assert!(!site_zoom_store(&mut map, "", 1.5));
        assert!(!site_zoom_store(&mut map, "about:blank", 1.5));
        // back to 100% deletes the entry, leaving the other site alone
        assert!(site_zoom_store(&mut map, "https://example.com/x", 1.0));
        assert_eq!(site_zoom_lookup(&map, "https://example.com/"), None);
        assert_eq!(site_zoom_lookup(&map, "https://rust-lang.org/"), Some(0.8));
        // file round-trip + tolerance for hand-edited junk
        assert_eq!(parse_site_zoom(&format_site_zoom(&map)), map);
        let parsed = parse_site_zoom(
            "www.Example.COM\t1.23\nnonsense\nx\t9.9\nwww.bing.com\t1.00\nplain\t1.2\nplain\t0.7\n",
        );
        assert_eq!(
            parsed,
            vec![
                ("www.example.com".to_string(), 1.2),
                ("x".to_string(), 3.0),
                ("plain".to_string(), 0.7),
            ]
        );
    }

    #[test]
    fn sheet_page_switches_glide_instead_of_hard_cutting() {
        // the sheet shell swaps Settings / History / Downloads with a
        // directional slide (rail order: settings > history > downloads) and
        // a gentle open rise, all compositor-only (opacity + transform) and
        // switched off for prefers-reduced-motion
        let shell = sheet_shell_html();
        for needle in [
            "iframe.pg.on{display:block;z-index:3}",
            "iframe.pg.leaving{display:block;z-index:2;pointer-events:none}",
            "iframe.pg.in-open{animation:pgOpen",
            "iframe.pg.in-down{animation:pgInDown",
            "iframe.pg.in-up{animation:pgInUp",
            "iframe.pg.out-down{animation:pgOutDown",
            "iframe.pg.out-up{animation:pgOutUp",
            "@keyframes pgOpen{from{opacity:0;transform:translateY(12px) scale(.994)}",
            "@keyframes pgInDown{from{opacity:0;transform:translateY(22px)}",
            "@keyframes pgOutDown{from{opacity:1;transform:none}to{opacity:0;transform:translateY(-14px) scale(.995)}}",
            "@media (prefers-reduced-motion:reduce){iframe.pg{animation:none !important}}",
            "var ORDER=['settings','history','downloads'];",
            "function showFrame(k,cls){",
            "function leaveFrame(k,dir){",
            "function hideOthers(a,b){",
            "if(prev&&prev!==kind&&loaded[prev]&&!REDUCE){",
            "var dir=ORDER.indexOf(kind)>ORDER.indexOf(prev)?'down':'up';",
            "leaveFrame(prev,dir);",
            "showFrame(kind,'in-'+dir);",
            "showFrame(kind,'in-open');",
            "if(active===k){showFrame(k,'in-open');enter(k);}",
        ] {
            assert!(shell.contains(needle), "sheet shell missing {needle}");
        }
        // the old hard cut (display flip only, no exit frame) is gone
        assert!(!shell.contains("frames[k].style.display=(k===kind&&loaded[k])?'block':'none'"));
    }

    #[test]
    fn whats_new_show_more_cascades() {
        // "Show N more changes" unfolds its hidden rows with the same gentle
        // staggered rise the dialog opens with, then drops the class
        let h = include_str!("home.html");
        for needle in [
            ".upd.show .rel-now .rel-rest.unfold > .chg { animation: chgIn .36s var(--ease-dec) backwards; animation-delay: calc(min(var(--j), 10) * 30ms); }",
            "row.style.setProperty('--j', restRows.length);",
            "rest.classList.add('unfold');",
            "restUnfoldTimer = setTimeout(function () { rest.classList.remove('unfold'); }, 900);",
        ] {
            assert!(h.contains(needle), "home.html missing {needle}");
        }
    }

    #[test]
    fn micro_motion_tweaks_are_wired() {
        // reload <-> stop glyph pop, tab tile hue ease + pop, RAM dot glow fade
        let ch = include_str!("chrome.html");
        for needle in [
            "#reload .rl-ico { animation: icoPop .26s var(--ease-spring); }",
            "#reload.stop .st-ico { display: inline; animation: icoPop .26s var(--ease-spring); }",
            "@keyframes icoPop { from { opacity: 0; transform: scale(.45) rotate(-70deg); } to { opacity: 1; transform: none; } }",
            ".tab .t-fav.fx { animation: favPop .34s var(--ease-spring); }",
            "@keyframes favPop { from { opacity: .35; transform: scale(.72); } }",
            "transition: background .35s var(--ease-std), box-shadow .35s var(--ease-std); flex: none; }",
            "rec.fav.classList.add('fx');",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        // Home clear button pop
        let h = include_str!("home.html");
        for needle in [
            ".search .qclear:not([hidden]) { animation: qcIn .24s var(--ease-spring); }",
            "@keyframes qcIn { from { opacity: 0; transform: scale(.5); } }",
        ] {
            assert!(h.contains(needle), "home.html missing {needle}");
        }
    }

    #[test]
    fn motion_pass_two_tweaks_are_wired() {
        // find bar drops in / lifts away as a strip, the Undo pill pulses once
        // as the toast lands, and a freshly added Home bookmark chip pops in
        // on its own while the existing chips stay put
        let ch = include_str!("chrome.html");
        for needle in [
            "transform: translateY(-6px);",
            "transition: opacity .14s var(--ease-acc), transform .14s var(--ease-acc), visibility 0s linear .16s;",
            ".findbar.open { opacity: 1; visibility: visible; pointer-events: auto; transform: none; transition: opacity .2s var(--ease-std), transform .24s var(--ease-dec), visibility 0s; }",
            "animation: ffieldIn .24s var(--ease-dec) both;",
            ".undo-toast.show .ut-go { animation: undoPulse .8s var(--ease-dec) .16s; }",
            "@keyframes undoPulse {",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        let h = include_str!("home.html");
        for needle in [
            ".bm-chip.fresh { animation: bmFresh .36s var(--ease-spring) backwards; }",
            "@keyframes bmFresh { from { opacity: 0; transform: translateY(7px) scale(.82); } }",
            "var fresh = !first && !!prev && !prev[b.u]; // added since the last paint",
            "a.className = 'bm-chip' + (fresh ? ' fresh' : '');",
            "else if (!fresh) a.style.animation = 'none'; // add/remove edits update instantly, no replay",
        ] {
            assert!(h.contains(needle), "home.html missing {needle}");
        }
    }

    #[test]
    fn motion_pass_three_tweaks_are_wired() {
        // toolbar lit-icon glow eases, the rail-edit check pops in, and the
        // explicit History "Show N more" button cascades the rows it adds
        let ch = include_str!("chrome.html");
        for needle in [
            ".bar button svg { transition: transform .34s var(--ease-spring), filter .28s var(--ease-std); }",
            ".rail-edit.on svg { animation: railCheck .3s var(--ease-spring); }",
            "@keyframes railCheck { from { opacity: 0; transform: scale(.45) rotate(-40deg); } }",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        let h = include_str!("history.html");
        for needle in [
            "#list .hit.chunk-in { animation: listIn .36s var(--ease-dec) backwards; }",
            "function renderTo(target, animateNew) {",
            "row.classList.add('chunk-in');",
            "row.style.animationDelay = Math.min(added, 8) * 32 + 'ms';",
            "renderTo(rendered + CHUNK, true);",
        ] {
            assert!(h.contains(needle), "history.html missing {needle}");
        }
    }

    #[test]
    fn motion_pass_four_tweaks_are_wired() {
        // active tab card fades via ::before, the maximize glyph pops when it
        // swaps, and the History/Downloads search clear buttons pop in
        let ch = include_str!("chrome.html");
        for needle in [
            ".tab::before {",
            ".tab.active::before { opacity: 1; }",
            ".tab.active, .tab.active:hover { background: transparent; box-shadow: none; }",
            ".tab.dragging::before { display: none; }",
            "position: relative; /* above the ::before active-card layer */",
            "#wmaxicon.swap { animation: winSwap .26s var(--ease-spring); }",
            "@keyframes winSwap { from { opacity: .2; transform: scale(.7); } to { opacity: 1; transform: none; } }",
            "wmaxIconEl.classList.add('swap');",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        // the old hard gradient on .tab.active (which could not tween) is gone
        assert!(!ch.contains("glass card */"));
        for (name, src) in [
            ("history.html", include_str!("history.html")),
            ("downloads.html", include_str!("downloads.html")),
        ] {
            for needle in [
                ".search .qclear:not([hidden]) { animation: qcIn .24s var(--ease-spring); }",
                "@keyframes qcIn { from { opacity: 0; transform: scale(.5); } }",
            ] {
                assert!(src.contains(needle), "{name} missing {needle}");
            }
        }
    }

    #[test]
    fn motion_pass_five_tweaks_are_wired() {
        // the Fe Control + sheet close buttons twist their x on hover like the
        // window / What's-new close, cookie rows ease their hover, and the
        // cookie-filter clear button pops in
        let ch = include_str!("chrome.html");
        for needle in [
            ".pclose svg { width: 11px; height: 11px; stroke-width: 2.2; transition: transform .34s var(--ease-spring); }",
            ".pclose:hover svg { transform: rotate(90deg); } /* same twist as the window / What's-new close */",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        for (name, src) in [
            ("history.html", include_str!("history.html")),
            ("downloads.html", include_str!("downloads.html")),
            ("settings.html", include_str!("settings.html")),
        ] {
            for needle in [
                ".sheetx svg { width: 13px; height: 13px; fill: none; stroke: currentColor; stroke-width: 2.2; stroke-linecap: round; transition: transform .34s var(--ease-spring); }",
                ".sheetx:hover svg { transform: rotate(90deg); } /* same twist as the window / What's-new close */",
            ] {
                assert!(src.contains(needle), "{name} missing {needle}");
            }
        }
        let s = include_str!("settings.html");
        for needle in [
            ".ck-x:not([hidden]) { animation: ckXIn .24s var(--ease-spring); }",
            "@keyframes ckXIn { from { opacity: 0; transform: translateY(-50%) scale(.5); } }",
            ".ck-row { display: flex; align-items: center; gap: 10px; padding: 7px 12px; transition: background .16s var(--ease-std); }",
        ] {
            assert!(s.contains(needle), "settings.html missing {needle}");
        }
    }

    #[test]
    fn motion_pass_six_tweaks_are_wired() {
        // the tab loading bead pops in before its steady pulse, the rail pencil
        // leans on hover (the check stays still) and the dock icons spring up,
        // and Downloads' missing-file icon eases its desaturation
        let ch = include_str!("chrome.html");
        for needle in [
            "animation: tabLoadIn .22s var(--ease-spring), tabLoadDot 1s ease-in-out .22s infinite;",
            "@keyframes tabLoadIn {",
            "from { opacity: 0; transform: scale(.2); }",
            ".rail-edit svg { width: 13px; height: 13px; display: block; fill: none; stroke: currentColor; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; transition: transform .34s var(--ease-spring); }",
            ".rail-edit:not(.on):hover svg { transform: rotate(-14deg) scale(1.08); } /* pencil leans in to write */",
            ".rail-util svg { width: 15px; height: 15px; fill: none; stroke: currentColor; stroke-width: 1.9; stroke-linecap: round; stroke-linejoin: round; transition: transform .3s var(--ease-spring); }",
            ".rail-util:hover svg { transform: translateY(-1px) scale(1.07); }",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        let d = include_str!("downloads.html");
        assert!(d.contains(
            "transition: transform .3s var(--ease-spring), filter .28s var(--ease-std), opacity .28s var(--ease-std);"
        ));
    }

    #[test]
    fn motion_pass_seven_tweaks_are_wired() {
        // the sheet sidebars ease their search dim like Downloads already did,
        // History / Downloads sidebar items press in like Settings', and the
        // find bar's prev/next chevrons ease their no-match dim
        let ch = include_str!("chrome.html");
        assert!(ch.contains(
            "transition: background .18s var(--ease-std), color .18s var(--ease-std), box-shadow .18s var(--ease-std), opacity .18s var(--ease-std), transform .3s var(--ease-spring); }"
        ));
        let h = include_str!("history.html");
        for needle in [
            "transition: background .16s var(--ease), color .16s var(--ease), box-shadow .16s var(--ease), opacity .18s var(--ease), transform .24s var(--ease-spring);",
            ".side .item:active { transform: scale(.985); } /* soft press-in like Settings' sidebar */",
        ] {
            assert!(h.contains(needle), "history.html missing {needle}");
        }
        let d = include_str!("downloads.html");
        for needle in [
            "transition: background .16s var(--ease), color .16s var(--ease), opacity .16s var(--ease), transform .24s var(--ease-spring);",
            ".side .item:active { transform: scale(.985); } /* soft press-in like Settings' sidebar */",
        ] {
            assert!(d.contains(needle), "downloads.html missing {needle}");
        }
        let s = include_str!("settings.html");
        assert!(s.contains(
            "transition: background .18s var(--ease-std), color .18s var(--ease-std), opacity .18s var(--ease-std), transform .24s var(--ease-spring);"
        ));
    }

    #[test]
    fn motion_pass_eight_tweaks_are_wired() {
        // History / Downloads sidebars cross-fade the active day pill on ::after
        // instead of snapping the gradient, Downloads' Folder pill presses in,
        // and the find bar's count pill eases into its no-results tint
        let ch = include_str!("chrome.html");
        for needle in [
            "transition: color .16s var(--ease-std), border-color .16s var(--ease-std), background .16s var(--ease-std);",
            "the pill warms into its \"No results\" tint instead of snapping (same beat as the chevrons' fade)",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        let h = include_str!("history.html");
        for (name, src) in [
            ("history.html", h),
            ("downloads.html", include_str!("downloads.html")),
        ] {
            for needle in [
                ".side .item:not(.active):hover { background: rgba(255,255,255,.05); color: var(--bone); }",
                ".side .item.active { color: var(--bone); }",
                ".side .item > svg, .side .item > span { position: relative; z-index: 1; }",
                "opacity: 0; transition: opacity .24s var(--ease-std);",
                ".side .item.active::after { opacity: 1; }",
                "content: ''; position: absolute; left: 0; top: 8px; bottom: 8px; width: 2px; z-index: 2;",
            ] {
                assert!(src.contains(needle), "{name} missing {needle}");
            }
        }
        let d = include_str!("downloads.html");
        assert!(d.contains(
            ".hit .act:active { transform: scale(.94); } /* press-in like the sheet buttons */"
        ));
    }

    #[test]
    fn motion_pass_nine_tweaks_are_wired() {
        // toolbar buttons (back / forward) ease between dim and lit, the Fe
        // Control trim button eases its disabled fade, the find bar magnifier
        // pops on focus like the sheet search icons, and Home bookmark favicon
        // tiles lift on hover like every other favicon tile
        let ch = include_str!("chrome.html");
        for needle in [
            "transition: background .18s var(--ease-std), color .18s var(--ease-std), opacity .18s var(--ease-std), transform .3s var(--ease-spring), box-shadow .18s var(--ease-std);",
            ".findbar .ffield:focus-within svg { stroke: var(--oxide-hi); transform: scale(1.12); } /* magnifier pops like the sheet search icons */",
            "transition: filter .18s var(--ease-std), box-shadow .24s var(--ease-std), transform .3s var(--ease-spring), background .18s var(--ease-std), color .18s var(--ease-std), border-color .18s var(--ease-std), opacity .2s var(--ease-std);",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        let h = include_str!("home.html");
        for needle in [
            "transition: transform .3s var(--ease-spring), box-shadow .2s var(--ease-std); }",
            ".bm-chip:hover .bfav, .bm-chip:focus-within .bfav { transform: scale(1.08); box-shadow: inset 0 0 0 1px rgba(201,107,74,.38); }",
        ] {
            assert!(h.contains(needle), "home.html missing {needle}");
        }
    }

    #[test]
    fn motion_pass_ten_tweaks_are_wired() {
        // the find bar's close x twists on hover like the other closes, History /
        // Downloads row sublines warm up with the title, and the back-to-top
        // arrow nudges upward on hover in all three sheets
        let ch = include_str!("chrome.html");
        for needle in [
            ".findbar #findClose svg { transition: transform .34s var(--ease-spring); }",
            ".findbar #findClose:hover svg { transform: rotate(90deg); }",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        let his = include_str!("history.html");
        for needle in [
            ".hit:hover .s, .hit:focus-visible .s { color: #aab2ba; } /* the URL line warms up with the title, like Settings rows */",
            "transition: color .15s var(--ease);",
        ] {
            assert!(his.contains(needle), "history.html missing {needle}");
        }
        let d = include_str!("downloads.html");
        for needle in [
            ".hit:not(.missing):hover .s, .hit:not(.missing):focus-visible .s { color: #aab2ba; } /* the path warms up with the title, like Settings rows; missing rows stay quiet */",
            "transition: color .15s var(--ease); }",
        ] {
            assert!(d.contains(needle), "downloads.html missing {needle}");
        }
        for (name, src) in [
            ("history.html", his),
            ("downloads.html", d),
            ("settings.html", include_str!("settings.html")),
        ] {
            for needle in [
                ".totop svg { width: 16px; height: 16px; fill: none; stroke: currentColor; stroke-width: 2.2; stroke-linecap: round; stroke-linejoin: round; transition: transform .28s var(--ease-spring); }",
                ".totop:hover svg { transform: translateY(-2px); } /* the arrow points the way it will scroll, like the toolbar Home button */",
            ] {
                assert!(src.contains(needle), "{name} missing {needle}");
            }
        }
    }

    #[test]
    fn motion_pass_eleven_tweaks_are_wired() {
        // tab close x twist on hover like the other closes, the download toast's
        // Open pill pulses green when a file lands, and the Fe Control trim button
        // pops when the trim result lands
        let ch = include_str!("chrome.html");
        for needle in [
            ".tab .t-x svg { width: 8.5px; height: 8.5px; stroke: currentColor; fill: none; stroke-width: 2.6; stroke-linecap: round; stroke-linejoin: round; transition: transform .34s var(--ease-spring); }",
            ".tab .t-x:hover svg { transform: rotate(90deg); } /* tab closes twist too, like every other close x in Ferrum */",
            ".dl-toast.ok.show .dl-go { animation: dlOpenPulse .8s var(--ease-dec) .16s; }",
            "@keyframes dlOpenPulse {",
            ".trim.flash { background: linear-gradient(180deg, #5f9a5c, #4c7f49); border-color: var(--good); color: #fff; box-shadow: 0 0 18px rgba(127,174,122,.4); animation: trimDone .5s var(--ease-spring); }",
            "@keyframes trimDone { 0% { transform: scale(.96); } 45% { transform: scale(1.035); } 100% { transform: none; } }",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
    }

    #[test]
    fn motion_pass_twelve_tweaks_are_wired() {
        // the download toast's glyph pops on each state swap, the rail pencil
        // pops back when edit mode ends, and the zoom chip bumps when its
        // percentage changes while already on screen
        let ch = include_str!("chrome.html");
        for needle in [
            ".dl-toast svg { animation: dlIcoIn .26s var(--ease-spring); }",
            "@keyframes dlIcoIn { from { opacity: 0; transform: scale(.45) rotate(-18deg); } }",
            ".rail-edit:not(.on) svg { animation: railPencilIn .26s var(--ease-spring); }",
            "@keyframes railPencilIn { from { opacity: 0; transform: scale(.45) rotate(40deg); } }",
            "if (wasShown && !(pct === 100 && !flash) && !reduceMotionMq.matches && zoomChip.animate) {",
            "zoomChip.animate([{ transform: 'scale(.88)' }, { transform: 'none' }], { duration: 220, easing: 'cubic-bezier(.34,1.56,.64,1)' });",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
    }

    #[test]
    fn motion_pass_thirteen_tweaks_are_wired() {
        // the minimize dash now reacts on hover like the other window controls,
        // What's-new's expand-all pill and "show more" row press in, and
        // History's "show N more" button presses in like the sheet buttons
        let ch = include_str!("chrome.html");
        assert!(ch.contains(
            "#wmin:hover svg { transform: translateY(2px); } /* the minimize dash dips, like the toolbar Home arrow lifts */"
        ));
        let h = include_str!("home.html");
        for needle in [
            ".rel-more:active { background: rgba(201,107,74,.16); } /* deeper pressed tint; eases back on release */",
            "transition: background .15s var(--ease-std), border-color .15s var(--ease-std), box-shadow .15s var(--ease-std), transform .2s var(--ease-spring); }",
            ".upd-all:active { transform: scale(.93); } /* press-in like the dialog's Got it button */",
        ] {
            assert!(h.contains(needle), "home.html missing {needle}");
        }
        let his = include_str!("history.html");
        for needle in [
            "transition: border-color .16s var(--ease-std), color .16s var(--ease-std), background .16s var(--ease-std), transform .2s var(--ease-spring);",
            ".morebox:active { transform: scale(.992); } /* press-in like the sheet buttons */",
        ] {
            assert!(his.contains(needle), "history.html missing {needle}");
        }
    }

    #[test]
    fn motion_pass_fourteen_tweaks_are_wired() {
        // the tab strip glides when the active tab sits off-screen, the tab
        // close x presses in before the tab collapses, and earlier-release rows
        // in What's-new get a deeper pressed tint while held
        let ch = include_str!("chrome.html");
        for needle in [
            ".tab .t-x:active { transform: scale(.9); } /* press-in before the tab collapses away */",
            "var keepActiveTabVisible = function (smooth) {",
            "if (smooth && !reduceMotionMq.matches && strip.scrollTo) strip.scrollTo({ left: target, behavior: 'smooth' });",
            "keepActiveTabVisible(true);",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        let h = include_str!("home.html");
        assert!(h.contains(
            "details.rel summary:active { background: rgba(255,255,255,.075); } /* deeper pressed tint on earlier-release rows; eases back on release */"
        ));
    }

    #[test]
    fn motion_pass_fifteen_tweaks_are_wired() {
        // rail edit drag: the dashed drop slot pops in and the dropped icon
        // glides from the release spot into its slot; History / Downloads search
        // boxes warm on hover like Settings'; modal confirm buttons ease their
        // hover brightness
        let ch = include_str!("chrome.html");
        for needle in [
            "animation: gapIn .18s var(--ease-dec) backwards; /* the dashed drop slot pops in */",
            "@keyframes gapIn { from { opacity: 0; transform: scale(.86); } }",
            "var drop = b.getBoundingClientRect(); // where the floating icon was let go",
            "b.animate([{ transform: 'translate(' + dx + 'px,' + dy + 'px) scale(1.12)' }, { transform: 'none' }], { duration: 200, easing: 'cubic-bezier(.2,.8,.2,1)' });",
            "transition: background .18s var(--ease-std), color .18s var(--ease-std), opacity .18s var(--ease-std), transform .3s var(--ease-spring), box-shadow .18s var(--ease-std), filter .16s var(--ease-std);",
        ] {
            assert!(ch.contains(needle), "chrome.html missing {needle}");
        }
        for (name, src) in [
            ("history.html", include_str!("history.html")),
            ("downloads.html", include_str!("downloads.html")),
        ] {
            assert!(src.contains(
                ".search:hover { border-color: rgba(255,255,255,.2); } /* same warm rim as the Settings / Home search boxes */"
            ), "{name} missing search hover");
        }
    }

    #[test]
    fn settings_frame_geometry_matches_the_other_sheets() {
        // the three sheets share one frame: same top bar padding / gap, same
        // search width, same shell gutters and sidebar column, same sticky
        // offsets - switching sheets never shifts the brand, search or title
        let h = include_str!("history.html");
        let d = include_str!("downloads.html");
        let s = include_str!("settings.html");
        for (name, src) in [("history.html", h), ("downloads.html", d)] {
            for needle in [
                "padding: 18px 36px 16px;",
                "padding: 20px 36px 70px;",
                "grid-template-columns: 216px 1fr; gap: 34px;",
                "width: min(340px, 44vw); height: 36px;",
            ] {
                assert!(
                    src.contains(needle),
                    "{name} reference metric changed: {needle}"
                );
            }
        }
        for needle in [
            "padding: 18px 36px 16px; /* same frame metrics as History / Downloads so switching sheets never shifts the header */",
            "margin-left: auto; width: min(340px, 44vw); height: 36px; /* same width as the History / Downloads search box */",
            "padding: 20px 36px 70px; /* matches History / Downloads: same gutters, sidebar column and title anchor */",
            "display: grid; grid-template-columns: 216px 1fr; gap: 34px;",
            ".side { position: sticky; top: 84px; display: flex; flex-direction: column; gap: 3px; }",
            ".page-title { margin: 0 2px 18px; }",
            ".sec { margin-bottom: 32px; scroll-margin-top: 84px; } /* clears the sticky top bar (same offset as History / Downloads' sidebar) */",
        ] {
            assert!(s.contains(needle), "settings.html missing {needle}");
        }
    }

    #[test]
    fn fx_hasher_matches_the_reference_over_chunk_boundaries() {
        // independent reference: same multiply-xor walk, consuming the input
        // 8 bytes at a time little-endian and then the tail byte by byte -
        // covers empty input, exact 8-byte multiples and 1..=7 byte remainders
        fn reference(bytes: &[u8]) -> u64 {
            let mut h = 0u64;
            for c in bytes.chunks(8) {
                let n = if c.len() == 8 {
                    u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]])
                } else {
                    let mut n = 0u64;
                    for &b in c {
                        n = (n << 8) | b as u64;
                    }
                    n
                };
                h = (h.rotate_left(5) ^ n).wrapping_mul(FX_SEED);
            }
            h
        }
        use std::hash::{BuildHasher, Hasher};
        for len in 0..=41usize {
            let data: Vec<u8> = (0..len)
                .map(|i| (i as u8).wrapping_mul(37).wrapping_add(11))
                .collect();
            let mut h = FxBuild::default().build_hasher();
            h.write(&data);
            assert_eq!(h.finish(), reference(&data), "len {len}");
        }
    }

    #[test]
    fn search_clear_button_springs_in_on_every_search_box() {
        // Settings was the one search box whose clear (x) button popped in
        // without the spring - Home, History and Downloads all animate it
        for (name, src) in [
            ("home.html", include_str!("home.html")),
            ("history.html", include_str!("history.html")),
            ("downloads.html", include_str!("downloads.html")),
            ("settings.html", include_str!("settings.html")),
        ] {
            for needle in [
                ".search .qclear:not([hidden]) { animation: qcIn .24s var(--ease-spring); }",
                "@keyframes qcIn { from { opacity: 0; transform: scale(.5); } }",
            ] {
                assert!(src.contains(needle), "{name} missing {needle}");
            }
        }
    }

    #[test]
    fn keyboard_focused_rows_get_the_hover_wash() {
        // tabbing to a History / Downloads row lights it up exactly like the
        // mouse does: row wash, warm title + secondary line, popped icon -
        // and the missing-file rows of Downloads stay quiet
        let h = include_str!("history.html");
        for needle in [
            ".hit:hover, .hit:focus-visible { background: rgba(255,255,255,.03); }",
            ".hit:hover .fav, .hit:focus-visible .fav { transform: scale(1.08); border-color: rgba(201,107,74,.38); }",
            ".hit:hover .t, .hit:focus-visible .t { color: var(--oxide-hi); }",
            ".hit:hover .s, .hit:focus-visible .s { color: #aab2ba; }",
        ] {
            assert!(h.contains(needle), "history.html missing {needle}");
        }
        let d = include_str!("downloads.html");
        for needle in [
            ".hit:hover .ficon, .hit:focus-visible .ficon { transform: scale(1.07); }",
            ".hit.missing:hover .ficon, .hit.missing:focus-visible .ficon { transform: none; }",
            ".hit:hover .t, .hit:focus-visible .t { color: var(--oxide-hi); }",
            ".hit:not(.missing):hover .s, .hit:not(.missing):focus-visible .s { color: #aab2ba; }",
        ] {
            assert!(d.contains(needle), "downloads.html missing {needle}");
        }
        let warm = d
            .find(".hit:hover .t, .hit:focus-visible .t")
            .expect("warm title rule");
        let quiet = d
            .find(".hit.missing .t { color: var(--muted); }")
            .expect("missing title rule");
        assert!(
            warm < quiet,
            "missing-row title rule must override the warm focus rule"
        );
    }

    #[test]
    fn back_to_top_button_clears_row_controls() {
        // the floating back-to-top button of all three sheets sits tucked into
        // the right gutter (34px, right 6 / bottom 10) so it no longer overlaps
        // right-aligned switches and row actions at the default 1100px window
        for (name, src) in [
            ("history.html", include_str!("history.html")),
            ("downloads.html", include_str!("downloads.html")),
            ("settings.html", include_str!("settings.html")),
        ] {
            for needle in [
                "position: fixed; right: 6px; bottom: 10px; z-index: 20;",
                "width: 34px; height: 34px; border-radius: 50%;",
                "clears the row\n       controls (switches, Delete / Folder / trash) instead of sitting on them */",
            ] {
                assert!(src.contains(needle), "{name} missing {needle}");
            }
        }
    }
}
