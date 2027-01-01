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

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop, EventLoopBuilder},
    platform::windows::{WindowBuilderExtWindows, WindowExtWindows},
};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;
use wry::{
    Rect, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows,
    dpi::{PhysicalPosition, PhysicalSize},
    http::Request,
};

const SIDEBAR_W: u32 = 56;
const TOOLBAR_H: u32 = 56;
const TABSTRIP_H: u32 = 34;
const PANEL_W: u32 = 300;
// --disk-cache-size caps the browser cache at 50 MB (default grew to 113 MB);
// the Code Cache is also cleared at startup (see clean_webview_caches).
const GPU_ARGS: &str = "--force-dark-mode --disk-cache-size=52428800";
/// 32x32 RGBA taskbar/window icon (Fe tile), generated at build time file.
const ICON_RGBA: &[u8] = include_bytes!("icon32.rgba");
// steel #171a1f — pages load on this, so reloads never flash white
const PAGE_BG: wry::RGBA = (0x17, 0x1a, 0x1f, 0xff);

// ---- ghost tabs + memory saver -----------------------------------------
/// Inactive tabs keep their webview warm for this long (seconds) before they
/// turn back into ghosts (renderer exits, page reloads when clicked).
const GHOST_FG_IDLE: u64 = 15;
const GHOST_BG_IDLE: u64 = 4;
const GHOST_HEAVY_FG_IDLE: u64 = 8;
const GHOST_HEAVY_BG_IDLE: u64 = 1;
/// Unused pre-warmed Home tab (instant new tab) sleeps after this many seconds.
const SPARE_IDLE: u64 = 15;
/// Hidden Settings/History/Downloads shell: kept warm briefly after closing.
const SHEET_IDLE_FG: u64 = 45;
const SHEET_IDLE_BG: u64 = 6;
const SHEET_IDLE_HEAVY: u64 = 15;
/// How often the memory saver sweeps; private working set above this is "heavy".
const MEMCHECK_EVERY: u64 = 5;
const HEAVY_PRIVATE_BYTES: u64 = 512 * 1024 * 1024;
/// Totals published by the 1 Hz stats thread so the memory saver never has to
/// enumerate processes on the UI thread.
static TREE_WS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TREE_PRIVATE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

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
    /// F11 — toggle borderless fullscreen
    Fullscreen,
    Drag,
    Panel(bool),
    /// chrome-layer modal opened/closed → hide the content webview so the
    /// modal (which lives in the chrome webview behind the content) is on top
    Modal(bool),
    TabNew,
    /// Open / swap / close the built-in page sheet ("settings" | "history" |
    /// "downloads" | "close"). Sheets are NOT tabs - they overlay the content
    /// area; the active tab, its strip entry and its webview stay untouched.
    Sheet(String),
    /// Navigate the active tab to a URL (or Home) and close the sheet.
    SheetNav(String),
    /// Reload whichever built-in page the sheet is showing.
    SheetReload,
    /// The pre-warmed sheet shell finished loading its script.
    SheetReady,
    /// Background pre-warm of the spare hidden Home tab for instant new tabs.
    PrewarmTab,
    /// The chrome document finished loading its script: push the first layout.
    ChromeReady,
    /// Settings → "View changes": bring up Home and pop the full changelog.
    OpenWhatsNew,
    /// Ctrl+Shift+T — reopen the last closed tab
    ReopenClosed,
    TabSwitch(u64),
    /// drag-reorder from the tab strip: move tab <id> to index <to> (0-based)
    TabMove(u64, usize),
    TabClose(u64),
    Trimmed(u64),
    /// periodic memory-saver tick
    MemCheck,
    /// a download started / finished (name = final file name in Downloads)
    Download {
        name: String,
        state: u8,
    },
}

/// The last few closed tabs, so Ctrl+Shift+T can bring them back.
struct ClosedTab {
    url: String,
    internal: String,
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
    /// page zoom factor (Ctrl +/-/0) — survives ghosting, applied on materialize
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
    /// shell document loaded and listening for show/data calls
    ready: bool,
    /// data generations baked into / pushed to the pre-warmed shell iframes
    hist_gen: u64,
    dl_gen: u64,
    set_gen: u64,
    /// last visibility / bounds pushed to the sheet webview
    shown: bool,
    bounds: (u32, u32),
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
/// its 2.5 s closing flush left a black window with no webview process at all.
/// The mutex stays held until the process exits; a second launch either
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
    // Load the password vault (imports Chrome's exported CSV on first run,
    // stored DPAPI-encrypted at %APPDATA%\ferrum\vault.bin).
    let _ = vault();
    load_settings();
    // keep history.tsv bounded: newest visit per URL, at most 500 rows (the
    // exact set the History page shows) so the file can never grow forever
    compact_history();
    compact_downloads();

    let event_loop: EventLoop<Msg> = EventLoopBuilder::<Msg>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let proxy_ch = proxy.clone();
    let proxy_mem = proxy.clone();

    // tao's with_window_icon only sets the SMALL icon; the taskbar button
    // uses the BIG icon → with_taskbar_icon (Windows extension trait).
    let fe_icon = tao::window::Icon::from_rgba(ICON_RGBA.to_vec(), 32, 32).ok();
    let window = tao::window::WindowBuilder::new()
        .with_title("Ferrum")
        .with_window_icon(fe_icon.clone())
        .with_taskbar_icon(fe_icon)
        .with_decorations(false)
        .with_inner_size(tao::dpi::LogicalSize::new(1280.0, 860.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(720.0, 480.0))
        .build(&event_loop)
        .expect("create window");

    let s = window.inner_size();
    let (w, h) = (s.width, s.height);

    let chrome_html = include_str!("chrome.html");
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
        ready: false,
        hist_gen: 0,
        dl_gen: 0,
        set_gen: 0,
        shown: false,
        bounds: (0, 0),
    }));

    // ---- Job Object: kill-children-on-exit + real CPU/RAM limiters ----
    // The handle stays open for the life of the process (the OS closes it at
    // exit, and KILL_ON_JOB_CLOSE then takes the engine tree down with us).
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
    let job_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(job_armed));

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
            .with_additional_browser_args(GPU_ARGS)
            .with_ipc_handler(move |request: Request<String>| {
                let body = request.body().clone();
                let chrome = ch_slot.borrow().clone();
                if let Some((cmd, arg)) = body.split_once('|') {
                    match cmd {
                        // open in a NEW visible tab (rail buttons, YouTube)
                        "newnav" => {
                            let id = new_ghost_tab(&tabs_ch, if arg.is_empty() { None } else { Some(arg) });
                            let _ = proxy_ch.send_event(Msg::TabSwitch(id)).map_err(|_| ());
                        }
                        // Built-in pages (Settings / History / Downloads) are
                        // a sheet over the content area - not tabs; the same
                        // opener toggles its sheet closed.
                        "open" | "sheet" => {
                            if matches!(arg, "settings" | "history" | "downloads" | "close") {
                                let _ = proxy_ch.send_event(Msg::Sheet(arg.to_string()));
                            }
                        }
                        "nav" => {
                            if sheet_ch.borrow().open {
                                // typing a URL / Home while a sheet is open: close
                                // the sheet and go there in the active tab
                                let _ = proxy_ch.send_event(Msg::SheetNav(arg.to_string()));
                            } else {
                                if let Some(c) = &chrome {
                                    reset_find(c, &tabs_ch, &sheet_ch);
                                }
                                nav_active(&tabs_ch, arg, chrome.as_deref(), &sheet_ch);
                                // hand the keyboard back to the page (address bar Enter / Home button)
                                if let Some(c) = &chrome {
                                    focus_visible(c, &tabs_ch, &sheet_ch);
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
                                        if dir < 0 { -1 } else if dir > 0 { 1 } else { 0 }
                                    ));
                                }
                            }
                        }
                        // Page zoom: per-tab factor, 10% steps, 25%..300%
                        // (ignored while a built-in sheet covers the page)
                        "zoom" if sheet_ch.borrow().open => {}
                        "zoom" => zoom_active(&tabs_ch, chrome.as_deref(), arg),
                        // Star in the address bar: toggle bookmark for the active tab
                        "bookmark" => {
                            let active = tabs_ch.borrow().active;
                            let info = tabs_ch
                                .borrow()
                                .tabs
                                .iter()
                                .find(|t| t.id == active)
                                .map(|t| (t.url.clone(), t.title.clone()))
                                .unwrap_or_default();
                            if info.0.starts_with("http") {
                                let on = toggle_bookmark(&info.0, &info.1);
                                if let Some(c) = &chrome {
                                    let _ = c.evaluate_script(&format!(
                                        "window.ferrumBookmarkState && window.ferrumBookmarkState({})",
                                        on
                                    ));
                                }
                            }
                        }
                        "tab" => {
                            let res: Result<(), ()> = if arg == "new" {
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
                        // chrome pointer drives the Home page's glow — only the
                        // Home page listens, so don't burn IPC evaluating it on
                        // YouTube / other sites
                        "glow" => {
                            let active = tabs_ch.borrow().active;
                            let is_home = tabs_ch
                                .borrow()
                                .tabs
                                .iter()
                                .find(|t| t.id == active)
                                .map(|t| t.internal == "home")
                                .unwrap_or(false);
                            if is_home
                                && let Some((xs, ys)) = arg.split_once(',')
                                    && let (Ok(x), Ok(y)) = (xs.parse::<f64>(), ys.parse::<f64>())
                                    {
                                        let view = tabs_ch
                                            .borrow()
                                            .tabs
                                            .iter()
                                            .find(|t| t.id == active)
                                            .and_then(|t| t.view.clone());
                                        if let Some(v) = view {
                                            let _ = v.evaluate_script(&format!(
                                                "window.ferrumGlow && window.ferrumGlow({:.4},{:.4})",
                                                x, y
                                            ));
                                        }
                                    }
                        }
                        // feature switches (Fe Control panel + Settings page)
                        "set" => {
                            handle_set(arg);
                            // keep an open Settings sheet in sync with the panel
                            broadcast_setting(&sheet_ch, arg);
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
                                        if val == "off" {
                                            set_cpu_limit(*job_ch, None);
                                        } else if let Ok(p) = val.parse::<u32>() {
                                            set_cpu_limit(*job_ch, Some(p));
                                        }
                                    }
                                    "ram" => {
                                        if val == "off" {
                                            set_ram_limit(*job_ch, None);
                                        } else if let Ok(mb) = val.parse::<u64>() {
                                            set_ram_limit(*job_ch, Some(mb));
                                        }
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
    *chrome_slot.borrow_mut() = Some(chrome.clone());
    // Share the chrome webview's WebView2 environment with every other view:
    // each `WebViewBuilder` used to spin up its own environment (extra IPC +
    // browser-side setup on every tab / sheet / spare creation). One shared
    // environment makes new views attach to the already-warm engine.
    let wv_env: ICoreWebView2Environment = chrome.environment();
    let view_ctx = ViewCtx {
        init,
        env: wv_env,
    };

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

    // ---------------- stats thread (1 Hz) --------------------------------
    let job_ok_th = job_ok.clone();
    std::thread::spawn(move || {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get() as f64)
            .unwrap_or(8.0);
        // One persistent PDH query (it used to open/close the query and re-add
        // both wildcard counters every second). Tree pids are snapshotted once
        // per tick and every process handle is opened once, for RAM + CPU.
        let pdh = PdhPrivateWs::new();
        let mut last_cpu = tree_totals(&tree_pids()).2;
        let mut last_t = std::time::Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let pids = tree_pids();
            let (ws, priv_total, cpu_now) = tree_totals(&pids);
            let now_t = std::time::Instant::now();
            let elapsed = now_t.duration_since(last_t).as_secs_f64().max(0.001);
            let pct = (((cpu_now - last_cpu) / (elapsed * cores)) * 100.0).max(0.0);
            last_cpu = cpu_now;
            last_t = now_t;

            let procs = pids.len() as u32;
            // Task Manager's "Memory" number: private working set via PDH.
            // (Plain WS sums count shared DLL pages once per process — that's
            // why the pill read ~2x what Task Manager showed.)
            let ram = pdh.as_ref().and_then(|p| p.sample(&pids)).unwrap_or(ws);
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
                    job: job_ok_th.load(Ordering::Relaxed),
                })
                .is_err()
            {
                break;
            }
        }
    });

    // ---------------- ghost-tab / memory-saver tick (every 5 s) ----------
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

    let panel_open = Rc::new(std::cell::Cell::new(false));
    let tab_pool_pending = Rc::new(std::cell::Cell::new(false));
    let last_trim: Rc<std::cell::Cell<Option<std::time::Instant>>> =
        Rc::new(std::cell::Cell::new(None));
    // last (maximized, fullscreen) pair sent to the chrome glyph
    let last_max: Rc<std::cell::Cell<Option<(bool, bool)>>> = Rc::new(std::cell::Cell::new(None));
    let tabs_run = tabs.clone();
    let sheet_run = sheet.clone();
    let chrome_run = chrome.clone();
    let chrome_slot_run = chrome_slot.clone();
    // last foreground state reported by the 1 Hz stats tick
    let mut prev_fg = true;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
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
                        // tabs turn back into ghosts within a few seconds
                        let p = proxy_run.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(4300));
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
                // one WebView2 evaluate per tick instead of three: the chrome
                // layer's ferrumTick() fans out to stats + RAM pill + focus.
                let stats = format!(
                    "{{\"cpu\":{:.2},\"ram\":{},\"priv\":{},\"shell\":{},\"procs\":{},\"job\":{},\"vault\":{},\"autofill\":{},\"history\":{},\"engine\":{},\"ver\":\"{}\"}}",
                    cpu,
                    ram,
                    priv_total,
                    shell,
                    procs,
                    job,
                    vault().len(),
                    SETTING_AUTOFILL.load(Ordering::Relaxed),
                    SETTING_HISTORY.load(Ordering::Relaxed),
                    SEARCH_ENGINE.load(Ordering::Relaxed),
                    APP_VERSION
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
                save_session(&tabs_run);
                begin_close(&window);
            }
            Event::UserEvent(Msg::Drag) => {
                let _ = window.drag_window();
            }
            Event::UserEvent(Msg::ChromeReady) => {
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
            }
            Event::UserEvent(Msg::Panel(open)) => {
                panel_open.set(open);
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, open, &sheet_run);
            }
            Event::UserEvent(Msg::Modal(open)) => {
                // modal lives in the chrome webview (behind the content webview):
                // hide the page while it's open so the modal is really on top
                tabs_run.borrow_mut().modal_open = open;
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
            }
            Event::UserEvent(Msg::Sheet(kind)) => {
                // Built-in pages (Settings / History / Downloads) are a sheet
                // over the content area - not a tab. All three live pre-loaded
                // inside one shell document; opening one only shows its iframe
                // and replays its entrance animation (no navigation / WebView
                // creation on click). The same kind toggles closed.
                let (was_open, was_kind) = {
                    let sh = sheet_run.borrow();
                    (sh.open, sh.kind.clone())
                };
                if kind == "close" || (was_open && was_kind == kind) {
                    {
                        let mut sh = sheet_run.borrow_mut();
                        sh.open = false;
                        sh.last_used = std::time::Instant::now();
                    }
                    reset_find(&chrome_run, &tabs_run, &sheet_run);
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
                        sh.last_used = std::time::Instant::now();
                        sh.ready
                    };
                    reset_find(&chrome_run, &tabs_run, &sheet_run);
                    if ready {
                        show_sheet_view(&view, &sheet_run, &kind, false);
                    }
                }
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                focus_visible(&chrome_run, &tabs_run, &sheet_run);
            }
            Event::UserEvent(Msg::SheetReady) => {
                let (open, kind, view) = {
                    let sh = sheet_run.borrow();
                    (sh.open, sh.kind.clone(), sh.view.clone())
                };
                if open
                    && let Some(v) = view
                    && matches!(kind.as_str(), "settings" | "history" | "downloads")
                {
                    show_sheet_view(&v, &sheet_run, &kind, false);
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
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
                        show_sheet_view(&v, &sheet_run, &kind, true);
                        let _ = v.evaluate_script("window.__feFind && window.__feFind(\"\", 0)");
                    }
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                    focus_visible(&chrome_run, &tabs_run, &sheet_run);
                }
            }
            Event::UserEvent(Msg::OpenWhatsNew) => {
                // Settings -> View changes: close the sheet, focus (or open) the
                // Home tab, reloading it fresh; its internal|home announcement
                // then pops the dialog.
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
                        let mut ts = tabs_run.borrow_mut();
                        set_active_tab(&mut ts, sid);
                        if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == sid) {
                            t.spare = false;
                            t.title = "Home".to_string();
                            t.url.clear();
                            t.internal = "home".to_string();
                            t.is_home = true;
                        }
                        ts.tabs
                            .iter()
                            .find(|t| t.id == sid)
                            .and_then(|t| t.view.clone())
                    };
                    if let Some(v) = view {
                        let seen = version_seen_file()
                            .and_then(|p| std::fs::read_to_string(p).ok())
                            .map(|s| s.trim() == APP_VERSION)
                            .unwrap_or(false);
                        let _ = v.evaluate_script(&format!(
                            "if ({seen} && window.ferrumUpdate) window.ferrumUpdate(false); window.ferrumBookmarksRefresh && window.ferrumBookmarksRefresh(); window.__feHomeEnter && window.__feHomeEnter(); 'h'"
                        ));
                    }
                    sid
                } else {
                    // No spare ready (e.g. a burst of new tabs): build the view first,
                    // then let the single layout below show the tab. With the shared
                    // WebView2 environment this build is ~40-50 ms.
                    let id = new_ghost_tab(&tabs_run, None);
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, id, &proxy_run, &sheet_run);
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
            Event::UserEvent(Msg::ReopenClosed) => {
                let reopened = tabs_run.borrow_mut().closed.pop();
                if let Some(c) = reopened {
                    close_sheet(&sheet_run);
                    reset_find(&chrome_run, &tabs_run, &sheet_run);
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
                // an open Downloads sheet refreshes live when a download finishes
                if state != 0 {
                    let sh = sheet_run.borrow();
                    if sh.open
                        && sh.kind == "downloads"
                        && let Some(v) = &sh.view
                    {
                        let (data, _) = downloads_data();
                        let _ = v.evaluate_script(&format!(
                            "window.__feSheetDownloads && window.__feSheetDownloads({});",
                            data
                        ));
                    }
                }
            }
            Event::UserEvent(Msg::TabSwitch(id)) => {
                let (exists, is_active, has_view) = {
                    let ts = tabs_run.borrow();
                    match ts.tabs.iter().find(|t| t.id == id && !t.spare) {
                        Some(t) => (true, ts.active == id, t.view.is_some()),
                        None => (false, false, false),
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
                    if !is_active || !has_view {
                        if !is_active {
                            reset_find(&chrome_run, &tabs_run, &sheet_run);
                            set_active_tab(&mut tabs_run.borrow_mut(), id);
                        } else if let Some(t) = tabs_run.borrow_mut().tabs.iter_mut().find(|t| t.id == id) {
                            t.last_active = std::time::Instant::now();
                        }
                        materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, id, &proxy_run, &sheet_run);
                        // the Home page's bookmark strip may be stale (bookmarks can be
                        // added/removed from other tabs) - refresh it whenever an already
                        // running Home tab is brought back to the front (a freshly built
                        // Home page asks for bookmarks by itself)
                        let is_home = has_view
                            && !is_active
                            && tabs_run
                                .borrow()
                                .tabs
                                .iter()
                                .find(|t| t.id == id)
                                .map(|t| t.internal == "home")
                                .unwrap_or(false);
                        if is_home
                            && let Some(v) = active_view(&tabs_run) {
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
                        if t.id != active && t.view.is_some() && !dl_busy.contains(&t.id) {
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
                close_sheet(&sheet_run);
                if tabs_run.borrow().active == id {
                    reset_find(&chrome_run, &tabs_run, &sheet_run);
                }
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
                            url: t.url.clone(),
                            internal: t.internal.clone(),
                        });
                    if let Some(c) = closed_info
                        && (!c.url.is_empty() || !c.internal.is_empty())
                    {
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
                if no_real_tabs {
                    let id = new_ghost_tab(&tabs_run, None);
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, id, &proxy_run, &sheet_run);
                } else {
                    // materialize the newly active tab if it was a ghost
                    let act = tabs_run.borrow().active;
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &view_ctx, act, &proxy_run, &sheet_run);
                }
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                focus_visible(&chrome_run, &tabs_run, &sheet_run);
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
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
                event: WindowEvent::CloseRequested,
                ..
            } => {
                save_session(&tabs_run);
                begin_close(&window);
            }
            _ => {}
        }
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

/// Close Ferrum gracefully. Both the custom titlebar ✕ (Msg::WinClose) and the
/// OS close request end up here — the ✕ used to set ControlFlow::Exit, which
/// makes tao call process::exit() instantly and kills WebView2 before it flushes
/// its cookie/session DB (that is what logged you out of Google on restart).
/// Hide the window, give the engine ~2.5 s to write everything, then exit.
fn begin_close(window: &tao::window::Window) {
    window.set_visible(false);
    static CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !CLOSING.swap(true, Ordering::Relaxed) {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(2500));
            std::process::exit(0);
        });
    }
}

// --- tab management ----------------------------------------------------

fn content_size(w: u32, h: u32, panel: bool) -> (u32, u32) {
    let pw = if panel { PANEL_W } else { 0 };
    (
        w.saturating_sub(SIDEBAR_W).saturating_sub(pw).max(1),
        h.saturating_sub(TOOLBAR_H + TABSTRIP_H).max(1),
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
        Some(u) if !u.is_empty() => (u.to_string(), host_of(u).unwrap_or_else(|| u.to_string())),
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
        "history" => Some(history_page_html()),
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
    let history = history_page_html();
    let downloads = downloads_page_html();
    let mut s = String::from(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Ferrum</title><style>\
         html,body{margin:0;padding:0;width:100%;height:100%;overflow:hidden;background:#101216}\
         iframe.pg{position:absolute;inset:0;width:100%;height:100%;border:0;display:none;background:#101216}\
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
         var frames={},active='';\n\
         var data={history:null,downloads:null};\n\
         var settingsSync=null;\n\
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
             if(active===k)enter(k);\n\
           });\n\
           f.srcdoc=PAGES[k];\n\
           document.body.appendChild(f);\n\
           frames[k]=f;\n\
         }\n\
         window.__feSheetShow=function(kind){\n\
           if(!frames[kind])return;\n\
           if(active&&active!==kind){\n\
             var old=win(active);\n\
             try{if(old&&old.document&&old.document.activeElement)old.document.activeElement.blur();}catch(e){}\n\
           }\n\
           active=kind;\n\
           document.title=TITLES[kind]||'Ferrum';\n\
           for(var k in frames)frames[k].style.display=(k===kind)?'block':'none';\n\
           enter(kind);\n\
         };\n\
         window.__feSheetSettings=function(a,h,s,e){\n\
           settingsSync={autofill:!!a,history:!!h,session:!!s,engine:e|0};\n\
           var w=win('settings');\n\
           if(w&&w.__fePageSync){try{w.__fePageSync(settingsSync);}catch(err){}}\n\
           warm('settings');\n\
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
         try{window.ipc.postMessage('sheet|ready');}catch(e){}\n\
         })();\n</script></body></html>",
    );
    s
}

/// Push any changed data into the sheet's iframes and show the requested page.
/// `force` pushes fresh history/downloads/settings rows even if the cached
/// generation looks current (used after an explicit reload).
fn show_sheet_view(view: &WebView, sheet: &SharedSheet, kind: &str, force: bool) {
    let mut js = String::new();
    {
        let mut sh = sheet.borrow_mut();
        match kind {
            "settings" => {
                let g = SETTINGS_GEN.load(Ordering::Relaxed);
                if force || sh.set_gen != g {
                    js.push_str(&format!(
                        "window.__feSheetSettings && window.__feSheetSettings({},{},{},{});",
                        SETTING_AUTOFILL.load(Ordering::Relaxed),
                        SETTING_HISTORY.load(Ordering::Relaxed),
                        SETTING_SESSION.load(Ordering::Relaxed),
                        SEARCH_ENGINE.load(Ordering::Relaxed)
                    ));
                    sh.set_gen = g;
                }
            }
            "history" => {
                let g = HISTORY_GEN.load(Ordering::Relaxed);
                if force || sh.hist_gen != g {
                    let (data, _) = history_data();
                    js.push_str("window.__feSheetHistory && window.__feSheetHistory(");
                    js.push_str(&data);
                    js.push_str(");");
                    sh.hist_gen = g;
                }
            }
            "downloads" => {
                // refresh every open so the missing-file state matches the disk
                let (data, _) = downloads_data();
                js.push_str("window.__feSheetDownloads && window.__feSheetDownloads(");
                js.push_str(&data);
                js.push_str(");");
                sh.dl_gen = DOWNLOADS_GEN.load(Ordering::Relaxed);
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
    let hist_gen = HISTORY_GEN.load(Ordering::Relaxed);
    let dl_gen = DOWNLOADS_GEN.load(Ordering::Relaxed);
    let set_gen = SETTINGS_GEN.load(Ordering::Relaxed);
    let shell_html = sheet_shell_html();
    let view = WebViewBuilder::new()
        .with_environment(ctx.env.clone())
        .with_bounds(Rect {
            position: PhysicalPosition::new(SIDEBAR_W as f64, (TOOLBAR_H + TABSTRIP_H) as f64)
                .into(),
            size: PhysicalSize::new(cw, chh).into(),
        })
        .with_initialization_script(ctx.init.to_string())
        .with_html(&shell_html)
        .with_visible(false)
        // focus is handed out explicitly when the sheet is shown — creating a
        // hidden view must never steal keyboard focus from the visible page
        .with_focused(false)
        .with_background_color(PAGE_BG)
        .with_transparent(true)
        .with_additional_browser_args(GPU_ARGS)
        .with_ipc_handler(move |request: Request<String>| {
            let body = request.body().clone();
            let chrome = ch_cl.borrow().clone();
            if let Some((cmd, arg)) = body.split_once('|') {
                match cmd {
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
                        broadcast_setting(&sheet_cl, arg);
                        if arg.starts_with("engine:") {
                            broadcast_engine(&tabs_cl);
                        }
                    }
                    "histdel" => remove_history(arg),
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
    {
        let mut sh = sheet.borrow_mut();
        sh.view = Some(view.clone());
        sh.ready = false;
        sh.hist_gen = hist_gen;
        sh.dl_gen = dl_gen;
        sh.set_gen = set_gen;
        // built with with_visible(false) and at content_size(w,h,false) — the
        // first layout only has to flip visibility when the panel is closed
        sh.shown = false;
        sh.bounds = (cw, chh);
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
    let init_h = s.height.saturating_sub(TOOLBAR_H + TABSTRIP_H).max(1);
    let tabs_cl = tabs.clone();
    let ch_cl = chrome_slot.clone();
    let sheet_cl = sheet.clone();
    let init_owned = ctx.init.to_string();
    let proxy_dl1 = proxy.clone();
    let proxy_dl2 = proxy.clone();
    let proxy_nav = proxy.clone();
    let builder = WebViewBuilder::new()
        .with_environment(ctx.env.clone())
        .with_bounds(Rect {
            position: PhysicalPosition::new(SIDEBAR_W as f64, (TOOLBAR_H + TABSTRIP_H) as f64)
                .into(),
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
        .with_additional_browser_args(GPU_ARGS)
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
                        {
                            let mut ts = tabs_cl.borrow_mut();
                            if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
                                // only fall back to the hostname when the URL really
                                // changed — same-URL reloads / replaceState keep the title
                                if t.url != arg {
                                    t.title = host_of(arg).unwrap_or_else(|| arg.to_string());
                                    t.hist_url.clear(); // new navigation → next title logs a visit
                                }
                                t.url = arg.to_string();
                                t.is_home = false;
                                t.internal.clear();
                            }
                            drop(ts);
                            push_tabs(&ch_cl, &tabs_cl);
                            save_session(&tabs_cl);
                            if active == id
                                && let Some(c) = &chrome {
                                    let url = tabs_cl
                                        .borrow()
                                        .tabs
                                        .iter()
                                        .find(|t| t.id == id)
                                        .map(|t| t.url.clone())
                                        .unwrap_or_default();
                                    let _ = c.evaluate_script(&format!(
                                        "window.ferrumUrl && window.ferrumUrl(\"{}\")",
                                        js_str(&url)
                                    ));
                                    // star in the address bar: is this page saved?
                                    let _ = c.evaluate_script(&format!(
                                        "window.ferrumBookmarkState && window.ferrumBookmarkState({})",
                                        is_bookmarked(&url)
                                    ));
                                    // normal web page -> shader off (ambient only)
                                    push_page_mode(c, &tabs_cl, &sheet_cl);
                                }
                        }
                    }
                    "title" => {
                        let mut logged: Option<(String, String)> = None;
                        {
                            let mut ts = tabs_cl.borrow_mut();
                            if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id)
                                && !arg.is_empty() {
                                    let mut s = arg.chars().take(46).collect::<String>();
                                    if arg.chars().count() > 46 {
                                        s.push('…');
                                    }
                                    t.title = s;
                                    // one history row per navigation, not per title change
                                    if !t.url.is_empty() && t.hist_url != t.url {
                                        t.hist_url = t.url.clone();
                                        logged = Some((t.url.clone(), arg.to_string()));
                                    }
                                }
                        }
                        if let Some((url, title)) = logged {
                            record_history(&url, &title);
                        }
                        push_tabs(&ch_cl, &tabs_cl);
                        save_session(&tabs_cl);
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
                            push_tabs(&ch_cl, &tabs_cl);
                            if let Some(c) = &chrome {
                                if matches!(arg, "home" | "history" | "settings" | "downloads") {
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
                        }
                    }
                    // Settings page: toggles + clear browsing data
                    "set" => {
                        handle_set(arg);
                        broadcast_setting(&sheet_cl, arg);
                        if arg.starts_with("engine:") {
                            broadcast_engine(&tabs_cl);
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
                                let wy = (((TOOLBAR_H + TABSTRIP_H) as f64 + py) / wh.max(1) as f64).clamp(0.0, 1.0);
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
                                let wy = (((TOOLBAR_H + TABSTRIP_H) as f64 + py) / wh.max(1) as f64).clamp(0.0, 1.0);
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
                        }
                        "query" => {
                            let seen = version_seen_file()
                                .and_then(|p| std::fs::read_to_string(p).ok())
                                .unwrap_or_default();
                            if seen.trim() != APP_VERSION {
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
                        }
                        _ => {}
                    },
                    // password autofill: the page asks by hostname, the vault answers
                    "auth" => {
                        if SETTING_AUTOFILL.load(std::sync::atomic::Ordering::Relaxed)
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
    // The builder was created with with_visible(false) + with_focused(false), so
    // the view starts hidden and unfocused without extra COM calls. The layout
    // pass that follows makes the active tab's view visible (and guarantees a
    // spare never flashes / grabs the keyboard over the current page).
    // restore this tab's zoom (ghosted tabs come back at their last zoom)
    if (zoom - 1.0).abs() > 0.001 {
        let _ = view.zoom(zoom);
    }
    let mut ts = tabs.borrow_mut();
    ts.last_view_change = std::time::Instant::now();
    if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
        t.view = Some(view);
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
    let mut tab_shown = false;
    for t in ts.tabs.iter_mut() {
        let Some(v) = &t.view else { continue };
        // Only push geometry / visibility when they actually changed: every
        // SetBounds / SetIsVisible is a synchronous cross-process WebView2 call.
        if t.bounds != (cw, chh) {
            let _ = v.set_bounds(Rect {
                position: PhysicalPosition::new(SIDEBAR_W as f64, (TOOLBAR_H + TABSTRIP_H) as f64)
                    .into(),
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
    if let Some(sv) = sh.view.clone() {
        if sh.bounds != (cw, chh) {
            let _ = sv.set_bounds(Rect {
                position: PhysicalPosition::new(SIDEBAR_W as f64, (TOOLBAR_H + TABSTRIP_H) as f64)
                    .into(),
                size: PhysicalSize::new(cw, chh).into(),
            });
            sh.bounds = (cw, chh);
        }
        let want = sh.open && !ts.modal_open;
        if sh.shown != want {
            let _ = sv.set_visible(want);
            sh.shown = want;
            if want {
                ts.last_view_change = std::time::Instant::now();
            }
        }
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
        if sh.open {
            // built-in sheet: blank address bar / no star / no zoom chip
            js.push_str("window.ferrumMeta&&window.ferrumMeta(\"\",1.0,false);");
        } else if let Some(active) = ts.tabs.iter().find(|t| t.id == ts.active) {
            js.push_str(&format!(
                "window.ferrumMeta&&window.ferrumMeta(\"{}\",{:.2},{});",
                js_str(&active.url),
                active.zoom,
                is_bookmarked(&active.url)
            ));
        }
        let sheet_kind: &str = if sh.open { sh.kind.as_str() } else { "" };
        js.push_str(&format!(
            "window.ferrumSheet&&window.ferrumSheet(\"{}\");",
            json_str(sheet_kind)
        ));
        let mode = if !sh.open
            && ts
                .tabs
                .iter()
                .find(|t| t.id == ts.active)
                .map(|t| t.internal == "home")
                .unwrap_or(true)
        {
            "home"
        } else {
            "web"
        };
        js.push_str(&format!(
            "window.ferrumPage&&window.ferrumPage(\"{mode}\");"
        ));
    }
    js.push_str("window.ferrumTabs&&window.ferrumTabs(");
    js.push_str(&tabs_array_json(tabs));
    js.push_str(");");
    let _ = chrome.evaluate_script(&js);
    save_session(tabs);
}

/// Tell the chrome layer what kind of page is visible. The WebGL shader only
/// runs on the Home page; every other page / built-in sheet gets a near-free
/// CSS ambient instead.
fn push_page_mode(chrome: &WebView, tabs: &Shared<TabsState>, sheet: &SharedSheet) {
    let sh = sheet.borrow();
    let is_home = if sh.open {
        false
    } else {
        drop(sh);
        let ts = tabs.borrow();
        ts.tabs
            .iter()
            .find(|t| t.id == ts.active)
            .map(|t| t.internal == "home")
            .unwrap_or(true)
    };
    let mode = if is_home { "home" } else { "web" };
    let _ = chrome.evaluate_script(&format!(
        "window.ferrumPage && window.ferrumPage(\"{}\")",
        mode
    ));
}

/// JSON array of the visible tabs (spare pre-warmed tabs are never listed).
fn tabs_array_json(tabs: &Shared<TabsState>) -> String {
    let ts = tabs.borrow();
    let arr: Vec<String> = ts
        .tabs
        .iter()
        .filter(|t| !t.spare)
        .map(|t| {
            format!(
                "{{\"id\":{},\"title\":\"{}\",\"active\":{},\"url\":\"{}\",\"internal\":\"{}\"}}",
                t.id,
                json_str(&t.title),
                t.id == ts.active,
                json_str(&t.url),
                json_str(&t.internal)
            )
        })
        .collect();
    format!("[{}]", arr.join(","))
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
    let _ = chrome.evaluate_script(&format!(
        "window.ferrumTabs && window.ferrumTabs({})",
        tabs_array_json(tabs)
    ));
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
        if let Some(c) = chrome {
            push_tabs_to(c, tabs);
            push_page_mode(c, tabs, sheet);
            if matches!(arg, "home" | "history" | "settings" | "downloads") {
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
                t.url.clear();
                t.hist_url.clear();
                t.title = internal_title(arg).to_string();
            }
            _ => {
                t.internal.clear();
                t.is_home = false;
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
        .map(|t| (t.view.clone(), t.internal.clone()));
    if let Some((Some(v), internal)) = found {
        match internal_page_html(&internal) {
            Some(html) => {
                let _ = v.load_html(&html);
            }
            None => {
                let _ = v.evaluate_script("location.reload()");
            }
        }
        if let Some(c) = chrome {
            let _ = c.evaluate_script("window.ferrumProgress && window.ferrumProgress(true)");
        }
    }
}

/// Per-tab zoom (10% steps, 25%..300%), ignored while a built-in sheet covers the page.
fn zoom_active(tabs: &Shared<TabsState>, chrome: Option<&WebView>, arg: &str) {
    let active = tabs.borrow().active;
    let cur = tabs
        .borrow()
        .tabs
        .iter()
        .find(|t| t.id == active)
        .map(|t| t.zoom)
        .unwrap_or(1.0);
    let nz = match arg {
        "in" | "zoomin" => cur + 0.1,
        "out" | "zoomout" => cur - 0.1,
        _ => 1.0,
    };
    let nz = ((nz * 10.0).round() / 10.0).clamp(0.25, 3.0);
    if let Some(v) = active_view(tabs) {
        let _ = v.zoom(nz);
    }
    if let Some(t) = tabs
        .borrow_mut()
        .tabs
        .iter_mut()
        .find(|t| t.id == active)
    {
        t.zoom = nz;
    }
    if let Some(c) = chrome {
        let _ = c.evaluate_script(&format!(
            "window.ferrumZoom && window.ferrumZoom({:.2})",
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
    let id = new_ghost_tab(tabs, if url.is_empty() { None } else { Some(url.as_str()) });
    let _ = proxy.send_event(Msg::TabSwitch(id));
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
        _ => {}
    }
}

// --- helpers ---------------------------------------------------------

fn do_nav(view: &WebView, arg: &str, chrome: Option<&WebView>) {
    if let Some(html) = internal_page_html(arg) {
        let _ = view.load_html(&html);
        if let Some(c) = chrome {
            let _ = c.evaluate_script("window.ferrumUrl && window.ferrumUrl(\"\")");
        }
    } else {
        let url = normalize_input(arg);
        let _ = view.load_url(&url);
        if let Some(c) = chrome {
            let _ = c.evaluate_script("window.ferrumProgress && window.ferrumProgress(true)");
        }
    }
}

/// "https://www.youtube.com:443/watch?v=x" -> "youtube.com"
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?; // drop any "user:pass@"
    let raw = hostport.split(':').next()?; // drop ":port"
    let lower = raw.to_lowercase(); // before stripping "www." so "WWW." matches too
    let host = lower.strip_prefix("www.").unwrap_or(&lower);
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// Escape a string for a double-quoted JS string literal inside evaluate_script.
/// Astral characters (emoji in URLs / passwords / titles) become surrogate
/// pairs; control characters are escaped too so nothing can break out.
fn js_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push(' '),
            '\r' => {}
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) > 0xFFFF => {
                let v = c as u32 - 0x10000;
                out.push_str(&format!(
                    "\\u{:04x}\\u{:04x}",
                    0xD800 + (v >> 10),
                    0xDC00 + (v & 0x3FF)
                ));
            }
            c if (c as u32) < 128 || c.is_alphanumeric() => out.push(c),
            c => out.push_str(&format!("\\u{:04x}", c as u32)),
        }
    }
    out
}

/// Home page of the search engine picked in Settings (empty address bar).
fn search_home() -> &'static str {
    match SEARCH_ENGINE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => "https://duckduckgo.com",
        2 => "https://www.bing.com",
        _ => "https://www.google.com",
    }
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
                q.push_str(&format!("%{:02X}", b));
            }
        }
        match SEARCH_ENGINE.load(std::sync::atomic::Ordering::Relaxed) {
            1 => format!("https://duckduckgo.com/?q={}", q),
            2 => format!("https://www.bing.com/search?q={}", q),
            _ => format!("https://www.google.com/search?q={}", q),
        }
    }
}

// ---- session restore (%APPDATA%\ferrum\session.tsv: active \t url \t title) ----

fn session_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA").ok().map(|d| {
        std::path::PathBuf::from(d)
            .join("ferrum")
            .join("session.tsv")
    })
}

static LAST_SESSION: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Persist the open tabs so the next launch can bring them back as ghost tabs.
/// Skips the disk write when nothing changed (title updates call this a lot).
fn save_session(tabs: &Shared<TabsState>) {
    if !SETTING_SESSION.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let mut out = String::new();
    {
        let ts = tabs.borrow();
        for t in ts.tabs.iter().filter(|t| !t.spare).take(30) {
            if t.url.is_empty() && t.internal.is_empty() {
                continue;
            }
            out.push_str(if t.id == ts.active { "1\t" } else { "0\t" });
            out.push_str(&clean_tsv(&t.url));
            out.push('\t');
            out.push_str(&clean_tsv(&t.title));
            out.push('\t');
            out.push_str(&clean_tsv(&t.internal));
            out.push('\n');
        }
    }
    {
        let mut last = LAST_SESSION.lock().unwrap_or_else(|e| e.into_inner());
        if *last == out {
            return;
        }
        *last = out.clone();
    }
    if let Some(p) = session_file() {
        write_atomic(&p, out.as_bytes());
    }
}

/// First tab at startup: restore the last session's tabs as ghost tabs (only the
/// saved active tab gets a webview), or a fresh Home tab when there is none.
fn restore_session_or_home(tabs: &Shared<TabsState>) -> u64 {
    if SETTING_SESSION.load(std::sync::atomic::Ordering::Relaxed)
        && let Some(p) = session_file()
        && let Ok(t) = std::fs::read_to_string(p)
    {
        let mut ids: Vec<(u64, bool)> = Vec::new();
        for line in t.lines().take(30) {
            let mut it = line.splitn(4, '\t');
            let act = it.next().unwrap_or("0") == "1";
            let url = it.next().unwrap_or("");
            let title = it.next().unwrap_or("");
            let internal = it.next().unwrap_or("");
            if matches!(internal, "settings" | "history" | "downloads") {
                continue; // older sessions saved built-in pages as tabs; they are a sheet now
            }
            let id = new_ghost_tab(
                tabs,
                if internal == "home" || url.is_empty() {
                    None
                } else {
                    Some(url)
                },
            );
            if !title.is_empty()
                && let Some(tab) = tabs.borrow_mut().tabs.iter_mut().find(|x| x.id == id)
            {
                tab.title = title.to_string();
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

fn tree_pids() -> Vec<u32> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) == 1 {
            loop {
                pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
                if Process32NextW(snap, &mut entry) != 1 {
                    break;
                }
            }
        }
        CloseHandle(snap);

        let me = GetCurrentProcessId();
        let mut tree: Vec<u32> = vec![me];
        let mut i = 0;
        while i < tree.len() {
            let cur = tree[i];
            for &(pid, ppid) in &pairs {
                if ppid == cur && !tree.contains(&pid) {
                    tree.push(pid);
                }
            }
            i += 1;
        }
        tree
    }
}

/// One pass over the tree: working set, private bytes (what Task Manager counts
/// — shared DLL pages aren't double-counted) and CPU seconds. Each process
/// handle is opened once for all three (it used to be up to four times).
fn tree_totals(pids: &[u32]) -> (u64, u64, f64) {
    let mut ws = 0u64;
    let mut private = 0u64;
    let mut cpu = 0f64;
    for &pid in pids {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            continue;
        }
        let mut pmc: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            GetProcessMemoryInfo(
                h,
                &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
        };
        if ok == 1 {
            ws += pmc.WorkingSetSize as u64;
            private += pmc.PrivateUsage as u64;
        }
        let mut create = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if unsafe { GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user) } == 1 {
            let k = ((kernel.dwHighDateTime as u64) << 32) | kernel.dwLowDateTime as u64;
            let u = ((user.dwHighDateTime as u64) << 32) | user.dwLowDateTime as u64;
            cpu += (k + u) as f64 / 10_000_000.0;
        }
        unsafe { CloseHandle(h) };
    }
    (ws, private, cpu)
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

/// Task Manager's "Memory" column for the tree: sum of each process's PRIVATE
/// working set ("\Process(*)\Working Set - Private" via PDH), matched to our
/// pids by "\Process(*)\ID Process". The query + wildcard counters are created
/// ONCE and only collected once per second (the old code opened a fresh PDH
/// query and re-added both counters every tick — measurable CPU every second).
struct PdhPrivateWs {
    query: windows_sys::Win32::System::Performance::PDH_HQUERY,
    ws: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    pid: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
}

impl PdhPrivateWs {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Performance::*;
        unsafe {
            let mut query: PDH_HQUERY = std::ptr::null_mut();
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                return None;
            }
            let ws_path: Vec<u16> = "\\Process(*)\\Working Set - Private\0"
                .encode_utf16()
                .collect();
            let pid_path: Vec<u16> = "\\Process(*)\\ID Process\0".encode_utf16().collect();
            let mut ws: PDH_HCOUNTER = std::ptr::null_mut();
            let mut pid: PDH_HCOUNTER = std::ptr::null_mut();
            let a = PdhAddEnglishCounterW(query, ws_path.as_ptr(), 0, &mut ws);
            let b = PdhAddEnglishCounterW(query, pid_path.as_ptr(), 0, &mut pid);
            if a != 0 || b != 0 {
                PdhCloseQuery(query);
                return None;
            }
            Some(Self { query, ws, pid })
        }
    }

    fn sample(&self, pids: &[u32]) -> Option<u64> {
        use windows_sys::Win32::System::Performance::*;
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let ws_arr = read_pdh_array(self.ws)?;
            let pid_arr = read_pdh_array(self.pid)?;
            let mut pid_of: std::collections::HashMap<String, u32> =
                std::collections::HashMap::with_capacity(pid_arr.len());
            for (name, v) in pid_arr {
                pid_of.insert(name, v as u32);
            }
            let mut total: u64 = 0;
            for (name, v) in ws_arr {
                if let Some(pid) = pid_of.get(&name)
                    && pids.contains(pid)
                {
                    total += v.max(0.0) as u64;
                }
            }
            Some(total)
        }
    }
}

impl Drop for PdhPrivateWs {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::System::Performance::PdhCloseQuery(self.query) };
    }
}

fn read_pdh_array(
    counter: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
) -> Option<Vec<(String, f64)>> {
    use windows_sys::Win32::System::Performance::*;
    unsafe {
        let mut size: u32 = 0;
        let mut count: u32 = 0;
        let st = PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut size,
            &mut count,
            std::ptr::null_mut(),
        );
        if st != PDH_MORE_DATA && st != 0 {
            return None;
        }
        if size == 0 {
            return Some(Vec::new());
        }
        // u64-backed buffer → 8-byte aligned, as PDH_FMT_COUNTERVALUE_ITEM_W requires
        let mut buf: Vec<u64> = vec![0u64; (size as usize).div_ceil(8)];
        let st2 = PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut size,
            &mut count,
            buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
        );
        if st2 != 0 {
            return None;
        }
        let items = buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let it = &*items.add(i);
            if it.szName.is_null() {
                continue;
            }
            let mut len = 0usize;
            while *it.szName.add(len) != 0 {
                len += 1;
            }
            let name = String::from_utf16_lossy(std::slice::from_raw_parts(it.szName, len));
            out.push((name, it.FmtValue.Anonymous.doubleValue));
        }
        Some(out)
    }
}

/// Drop every tree process's working set, measuring each process right
/// after its own trim so faulted-back pages don't hide the result.
/// (EmptyWorkingSet silently fails without PROCESS_QUERY_INFORMATION
/// alongside PROCESS_SET_QUOTA — verified live: 0/8 vs 8/8 processes.)
fn trim_tree() -> u64 {
    let pids = tree_pids();
    let mut freed: u64 = 0;
    for &pid in &pids {
        let h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, 0, pid) };
        if h.is_null() {
            continue;
        }
        let read_ws = |h: HANDLE| -> u64 {
            let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                GetProcessMemoryInfo(
                    h,
                    &mut pmc,
                    std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                )
            };
            if ok == 1 {
                pmc.WorkingSetSize as u64
            } else {
                0
            }
        };
        let before = read_ws(h);
        let ok = unsafe { EmptyWorkingSet(h) };
        if ok == 1 {
            let after = read_ws(h);
            freed += before.saturating_sub(after);
        }
        unsafe { CloseHandle(h) };
    }
    freed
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
            // 1.5 GB floor: anything lower starves the engine's commit and the
            // renderer dies with Chromium error 39 (out of memory).
            let mb = mb.max(1536);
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
fn clean_webview_caches(exe_dir: &std::path::Path) {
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
}

/// True when our top-level window is the OS foreground window.
fn is_foreground(hwnd: isize) -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize == hwnd }
}

// ---- version + update popup -------------------------------------------

const APP_VERSION: &str = "0.3.5";

/// Set when Settings asks to reopen the changelog; the next Home page that
/// announces itself (internal|home) pops the What's-new dialog.
static PENDING_WHATS_NEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Every update ever shipped: (version, [(headline, details)]). The what's-new
/// dialog shows the newest release front and centre and folds older ones away.
const UPDATES: &[(&str, &[(&str, &str)])] = &[
    (
        "0.0.1",
        &[
            ("Ghost tabs", "Background tabs cost no RAM until viewed"),
            (
                "Fe Control",
                "Live CPU / RAM, Trim RAM, CPU limit & RAM ceiling (Windows-enforced)",
            ),
            (
                "Reactive shader background",
                "Follows the pointer with click ripples",
            ),
            (
                "Frameless glass window",
                "Animated oxide edge, transparent sidebar",
            ),
            (
                "Dark by default",
                "Dark Google results and dark scrollbars everywhere",
            ),
            ("Home page", "Search bar with site tiles"),
        ],
    ),
    (
        "0.0.2",
        &[
            ("RAM meter", "Matches Task Manager (private working set)"),
            (
                "Lower CPU",
                "Shader 30 fps, ~8 fps idle, pauses when unfocused",
            ),
            ("Button glow", "Shader reacts to button presses"),
            (
                "Update popup",
                "A real centered dialog, shown once per update with full history",
            ),
            ("App icon", "App icon in the taskbar"),
            ("Search bar", "Back to its clean look"),
            ("Tagline", "a browser built in rust"),
        ],
    ),
    (
        "0.1.0",
        &[
            ("First public release", "Source and downloads on GitHub"),
            (
                "Password vault",
                "Imports Chrome's exported passwords, DPAPI-encrypted, autofill on sign-in pages",
            ),
            (
                "History page",
                "Your Chrome history imported, grouped by day with search",
            ),
            (
                "Settings page",
                "Autofill/history switches, clear browsing data",
            ),
            (
                "Shader runs only on the Home page",
                "Zero GPU on YouTube and other sites, a cheap CSS ambient takes over elsewhere",
            ),
            (
                "Disk-saver",
                "WebView2 caches cleared at startup, disk cache capped at 50 MB",
            ),
        ],
    ),
    (
        "0.2.0",
        &[
            (
                "Built-in pages",
                "Settings, History and Downloads open as a sheet over the page — not a tab. Your tabs stay exactly where they are (✕, Esc or Back closes it)",
            ),
            (
                "Find in page (Ctrl+F)",
                "Highlighted matches, live 3/17 counter, Enter / Shift+Enter stepping",
            ),
            (
                "Zoom",
                "Ctrl + / − / 0; a toolbar chip shows the level and every tab keeps its own zoom",
            ),
            (
                "Bookmarks",
                "Star in the address bar; saved pages show up as a strip on the Home page",
            ),
            (
                "Downloads",
                "Saved to your Downloads folder with unique names, live toolbar chip and a Downloads page (Open / Show in folder)",
            ),
            (
                "Shortcuts work inside pages too",
                "Ctrl+Shift+T reopens closed tabs, Ctrl+T/W/L/R/F, Alt+←/→, F5",
            ),
            (
                "History page",
                "Per-entry remove, clear browsing data, day filters",
            ),
            (
                "UI polish",
                "Oxide bloom, sheen cards, glowing switches, custom scrollbars, smooth entrance animations",
            ),
            (
                "Much lower CPU",
                "The shader idles on a timer instead of 60 Hz wakeups, no-op blurs removed, off-screen list rows skip work (same look, same fps)",
            ),
        ],
    ),
    (
        "0.2.1",
        &[
            (
                "Toolbar refinement",
                "Tighter spacing, optical icon sizes, hairline dividers around the bookmark star and the window buttons",
            ),
            (
                "Tab site tiles",
                "Tabs now show a little site tile: a home glyph on Home and a coloured host letter for websites",
            ),
            (
                "Bookmark strip refresh",
                "Refreshes whenever Home comes back — including Back / Forward — so saved pages never look missing",
            ),
        ],
    ),
    (
        "0.2.2",
        &[
            (
                "Settings redesign",
                "Page title, icon section headers, On / Off labels beside switches, Open downloads and Open GitHub actions, version in the sidebar",
            ),
            (
                "Fe Control redesign",
                "Glass cards, matching switches, filled sliders with scale labels, a primary Trim RAM button, a close button and a live version label",
            ),
            (
                "Toolbar",
                "Lock / globe icon in the address bar, a visible new-tab button and round tab close buttons",
            ),
        ],
    ),
    (
        "0.2.3",
        &[
            (
                "Settings search fix",
                "Fixed: clicking a sidebar section in Settings while a search filter was active did nothing",
            ),
            (
                "Esc order",
                "Esc now closes in order: Find bar → Fe Control panel → Settings / History / Downloads sheet",
            ),
            (
                "Plural labels",
                "Fixed plural labels — \"1 file\", \"1 page\" on Downloads and History",
            ),
            (
                "Fe Control panel is more compact",
                "More fits without scrolling",
            ),
        ],
    ),
    (
        "0.3.0",
        &[
            (
                "Session restore",
                "Ferrum reopens your tabs from last time as ghost tabs, so they cost no RAM until clicked (toggle in Settings → Startup & search)",
            ),
            (
                "Search engine choice",
                "Google, DuckDuckGo or Bing for the Home bar and the address bar",
            ),
            (
                "F11",
                "Borderless fullscreen over the taskbar (Esc or F11 leaves)",
            ),
            ("Ctrl+Shift+D", "Duplicate the current tab"),
            ("Settings", "New Startup & search section"),
        ],
    ),
    (
        "0.3.1",
        &[(
            "New Home shader",
            "Flowing molten-steel field, drifting embers, lit blueprint grid, warm pointer core + halo, refined double ripples, slow sheen sweep, deeper vignette with dithering (same 8 fps idle / 60 fps interacting)",
        )],
    ),
    (
        "0.3.3",
        &[
            (
                "Built-in pages are real tabs",
                "Settings, History and Downloads now have their own icon in the tab strip — opening one never replaces the page you are on (Home stays put), and clicking the toolbar button again focuses the existing tab instead of piling up duplicates",
            ),
            (
                "Built-in tabs behave like any other tab",
                "They are saved in session restore, work with Ctrl+Shift+T / Ctrl+Shift+D, and links inside Settings (Open history / Open downloads) jump to that page's own tab",
            ),
            (
                "Tab strip redesign",
                "With the exact same layout — layered steel surface with a faint oxide glow, pill tabs with hairline borders, soft active gradient with an oxide underline along the bottom edge, refined site tiles, close buttons and + button",
            ),
        ],
    ),
    (
        "0.3.4",
        &[
            (
                "YouTube-style motion",
                "Quick press-in with a springy release on every button, plus Material touch ripples on toolbar buttons, tabs, Fe Control controls, Home tiles, bookmarks and built-in page buttons",
            ),
            (
                "Tabs",
                "The oxide indicator now slides in and out like a YouTube tab underline, closing tabs shrink away instead of vanishing, tile icons pop on activation, + rotates with a spring",
            ),
            (
                "Fe Control & switches",
                "Decelerating panel slide, Material switch knobs that stretch toward the far side while pressed, springier sliders, gauges and download chips",
            ),
            (
                "Home",
                "Tiles lift with a spring and squish on press, the search bar focus ring eases in and its icon pops, the bookmark star bounces when a page is saved, the what's-new dialog springs open, and the update list has a dark thin scrollbar",
            ),
        ],
    ),
    (
        "0.3.6",
        &[
            (
                "What's-new dialog rebuilt for reading",
                "The newest version is now front and centre, with a numbered headline for every change instead of one wall of text; older versions fold into expandable 'Earlier releases' rows that show how many changes each one brought. Same wording, much easier to scan",
            ),
            (
                "Clear dismissal",
                "A primary 'Got it' button closes the dialog — so do ✕, Esc and clicking the backdrop — and marks the version as seen",
            ),
            (
                "Changelog fix",
                "Restored a garbled line in the v0.2.3 notes (the plural labels fix on Downloads and History)",
            ),
        ],
    ),
    (
        "0.3.7",
        &[
            (
                "Confirm dialogs join the family",
                "The CPU-limit warning is now a proper Ferrum dialog: gauge icon, 'CPU limit' label, springy entrance, ripple buttons and a primary 'Continue anyway' — Esc and clicking the backdrop cancel it",
            ),
            (
                "Rail knows where you are",
                "The YouTube / Twitch / Discord / Roblox / Reddit shortcuts on the left rail stay lit while the active tab is on that site (subdomains included)",
            ),
            (
                "Smaller fixes",
                "Fe cell no longer runs a pointless blur pass over the corner, the + button is opaque so scrolling tabs never bleed through it, every search and address field gets an oxide caret, one scrollbar style across all pages, and dead version-popup CSS is gone",
            ),
        ],
    ),
    (
        "0.3.8",
        &[
            (
                "Hover micro-motions everywhere",
                "Toolbar icons lean toward what they do on hover (back and forward nudge, reload and window close turn, home and gauge tilt), the Fe cell symbol pops, Trim RAM lifts, the Home search bar floats up on hover and focus, and the update dialog's chevrons nudge",
            ),
            (
                "History & Downloads hover polish",
                "Hovering a row in History or Downloads grows an oxide accent bar from the middle of the row, scales the favicon / file-type tile slightly, and slides in the remove / Folder buttons instead of fading them in; sidebar icons nudge like in Settings and row subtext brightens",
            ),
            (
                "Small extras",
                "Download chip text slides in when a download starts or finishes, bookmark remove buttons and the search magnifier pop on hover, and everything uses the spring / decelerate curves",
            ),
        ],
    ),
    (
        "0.3.9",
        &[
            (
                "Bug hunt: navigation & search",
                "Non-ASCII searches (café, 中文, emoji) now percent-encode as UTF-8 instead of broken %XXXX codes, astral characters survive the URL / password bridge intact (surrogate pairs instead of garbled escapes), and an empty submit opens the search engine you actually picked instead of always Google",
            ),
            (
                "Bug hunt: address bar & session",
                "Esc or clicking away from a half-typed address now puts the current URL back like Chrome does, and toggling 'Reopen tabs when Ferrum starts' off and back on writes the session file again instead of silently waiting for the next navigation",
            ),
            (
                "Bug hunt: privacy & robustness",
                "Password autofill only matches the exact host or a parent domain (never the reverse), Open / Show in folder canonicalizes paths so nothing outside Downloads can be reached, host parsing strips ports and user:info, and the app no longer panics if the engine refuses to create a tab view",
            ),
            (
                "Code health",
                "History is logged once per navigation per tab instead of on every title change (no more duplicate rows caused by other tabs), internal page loading is de-duplicated into one helper, dead code (TabHome, unused focus atomics, dead CSS, unused page hook) is gone, unit tests cover the tricky string helpers, and the build compiles with zero warnings",
            ),
        ],
    ),
    (
        "0.4.0",
        &[
            (
                "Changelog is always one click away",
                "Settings → About Ferrum has a new 'View changes' button: it jumps to Home and pops the full What's-new dialog (latest release plus every older one) so the version notes can be reread any time after the first-run popup is dismissed",
            ),
            (
                "History search catches up with Settings",
                "Press / anywhere on the History page to jump to the search box (with the matching key hint in the field), and Esc clears the filter first before it falls through to closing the find bar or Fe Control panel",
            ),
            (
                "Small polish",
                "Oxide text selection on Home too, and the new About row matches the rest of the Settings cards",
            ),
        ],
    ),
    (
        "0.4.1",
        &[(
            "Page titles reach the tab right away",
            "The title watcher used to attach to the existing <title> element before the page had parsed it and only retried after 1.5 seconds — any title change before then (and any swap of the title node) was silently missed, so tabs could stay stuck on the hostname. Tabs now follow the real page title from the first moment, through SPA routes, counters and late title swaps, via a cheap 500 ms title check",
        )],
    ),
    (
        "0.4.2",
        &[
            (
                "Ctrl+Tab switches tabs",
                "Ctrl+Tab jumps to the next tab and Ctrl+Shift+Tab to the previous one, wrapping around at both ends — works from the browser chrome and while a page has keyboard focus",
            ),
            (
                "Home gets the same keyboard manners as Settings and History",
                "Press / anywhere on Home to jump back into the search bar (unless the What's-new dialog is open), and Esc clears typed text in the field",
            ),
            (
                "Tab titles stop flickering on same-URL updates",
                "Reloads and in-page replaceState calls no longer reset a tab's title to the hostname for a moment — it only falls back to the host when the URL actually changes",
            ),
        ],
    ),
    (
        "0.5.0",
        &[
            (
                "Built-in pages are a sheet, not tabs",
                "Settings, History and Downloads now open as one overlay sheet over the current page - your tab strip stays untouched (nothing extra to close) and the page underneath is still there. The same button toggles it closed; the new close button, Esc, Back or clicking the active tab return to the page; links between built-in pages swap the sheet and web links open in your current tab",
            ),
            (
                "Unified dark scrollbars",
                "Every scrollbar (Fe Control, the What's-new dialog, Settings / History / Downloads and web pages) now uses one arrow-less floating pill thumb in slate that warms to oxide on hover, on a dark track - classic white tracks and arrow buttons can never show up again, and the dialog keeps a stable gutter so cards don't shift",
            ),
            (
                "Animation & UI bug fixes",
                "Trim RAM no longer vanishes when the mouse leaves it, bookmark chips stop replaying their rise animation on every Home visit, the Settings sidebar highlight no longer flickers during smooth scrolling, the search-engine pill no longer disappears after filtering + resizing, tabs get their press-scale back, clear-confirm buttons disarm after 4 seconds, Enter on a row's remove button no longer also opens the page, ripples honour reduced motion, and the shader idle timer isn't reset every second",
            ),
            (
                "What's-new dialog polish",
                "The version label is bigger and the numbered changes are tighter, and clicking the dimmed backdrop can no longer dismiss the dialog - only the X button, Got it or Esc close it (an outside click just nudges the card)",
            ),
            (
                "Top bars match",
                "The Fe corner, toolbar and tab strip now share one continuous steel gradient - no more lighter band or seam line between the toolbar and the tab strip",
            ),
        ],
    ),
    (
        "0.3.2",
        &[
            (
                "Drag tabs to reorder them",
                "Drag any tab left or right like Chrome: the tab lifts out of the strip and follows the pointer, the other tabs slide to open a gap at the drop slot, holding near an edge auto-scrolls a crowded strip, and the dropped tab glides into place. The new order is saved (Ctrl+Tab, the strip and the session all follow it); a drag never accidentally switches tabs, the close button never starts a drag, and losing focus cancels cleanly",
            ),
            (
                "Fullscreen gets a transition",
                "F11 entering or leaving fullscreen runs a fast sweep along the molten top edge, the Fe corner / toolbar / tab strip / rail settle in, and entering fullscreen pops a short 'Fullscreen - F11 to exit' toast that hides itself after a couple of seconds",
            ),
            (
                "Top-edge sweep refined",
                "The molten edge highlight got a cleaner shape - a soft warm lead-in, bright core and soft trailing falloff, all inside the 2px line with a gentler ease (no glow spilling onto the toolbar); the shader energy breathing now shares the paused animation clock, so resuming is seamless",
            ),
            (
                "Settings click animations fixed",
                "Search-engine buttons and the Folder button in Downloads clip their click ripple inside the button instead of flashing a bright blob across the row, switches in Settings and Fe Control animate their track colour smoothly instead of snapping, and Settings / History / Downloads settle in as one quick whole-page fade so clicking Open history / Open downloads no longer flashes blank and pops in piece by piece",
            ),
            (
                "Selected buttons close their page",
                "Click the downloads chip or the Fe/Settings button while its page is already open and it closes back to the page underneath; their tooltips switch to 'Close Downloads' / 'Close settings' and the selected downloads chip gets a hover hint",
            ),
            (
                "Spam-click smoothing",
                "Hammering a button keeps one smooth background pulse (the ripple ring only restarts after its first flash, the glow builds up smoothly), button ripples replace themselves instead of stacking into bright blobs, and the fullscreen pulse plays at most once a second when F11 is spammed",
            ),
            (
                "Deep performance pass",
                "History builds its list once and filters by visibility (typing in the search box drops from ~43 ms per keystroke to under 1 ms, row removal is instant), the Home shader follows the display refresh with even pacing (72 fps on 144 Hz instead of uneven 48) and resumes exactly where it paused, the memory saver only trims when memory is actually high (tabs and the Settings page stay warm in light sessions), trimming runs off the UI thread, window resizing no longer re-syncs chrome on every pixel, the Fe Control panel blur pass is gone (it was invisible on its 95% opaque background), and startup cache cleanup only clears caches that grew past a cap so heavy sites load faster",
            ),
        ],
    ),
    (
        "0.3.5",
        &[
            (
                "No more input lag when opening tabs",
                "The real cause of the 'everything takes 3 seconds' feeling was CSS title-bar drag regions: every tab animation made WebView2 recompute them, freezing the window and dropping input for 150-500 ms. Window dragging and double-click maximize are now handled in plain JavaScript, so keys land immediately (Ctrl+T responds in ~15 ms instead of ~450 ms) with every animation kept",
            ),
            (
                "New tabs open instantly",
                "The + button / Ctrl+T reuses a pre-warmed hidden Home tab instead of building one from scratch: the new tab adopts its ready view in ~7 ms (~40 ms at worst), keeps keyboard focus on the toolbar layer so rapid Ctrl+T never gets stuck, and the spare is quietly replenished in the background once the tab has painted",
            ),
            (
                "Settings, History & Downloads open instantly",
                "Built-in pages live in one reusable, pre-loaded sheet webview over the page you are on, with warm iframes ready to show: clicking Fe, Settings, History or Downloads no longer swaps the tab underneath or flashes blank, and switching to a ghost tab materializes its page right away",
            ),
            (
                "One shared engine, faster page loads",
                "Every tab and built-in page now shares a single WebView2 environment instead of booting a separate browser for each view, and startup cache cleanup only clears caches that grew past a cap so heavy sites load faster",
            ),
            (
                "Fullscreen restore fixed, transition reworked",
                "Clicking the maximize/restore button while fullscreen now leaves fullscreen cleanly and returns to the previous windowed or maximized size (the glyph and title match the state), and the F11 transition got a rework with a bigger toast just under the bar",
            ),
            (
                "All Rust, top to bottom",
                "The last non-Rust helper (wv2patch) was ported to Rust and is built by build.rs, so the whole repository is Rust",
            ),
            (
                "No more black window on quick relaunch",
                "Opening Ferrum again right after closing it (or while it is already open) used to start a second engine on the same profile while the old one was still flushing its cookies, leaving an empty black window. Ferrum is now single-instance: launching it again brings the open window to the front, or waits a moment for the closing one to finish exiting before starting cleanly",
            ),
            (
                "Settings sidebar motion upgraded",
                "The active pill now glides on a soft spring that keeps its momentum when you hop between sections, stretches a few pixels toward where it is going and settles with a tiny overshoot; clicking a section adds a faint light sweep across the pill and a spring pop on its icon, with a warmer oxide glass tint and a glowing active icon. The scroll spy no longer flickers through sections during a clicked smooth scroll (it unlocks when the scroll actually ends)",
            ),
            (
                "Tab dragging fixed",
                "Dragging a tab no longer pulls the + button a tab-width to the left so it sits on top of other tab titles: the dragged tab's slot is held in place while it floats, the neighbouring tabs slide one slot toward the drop point and the + button, strip scroll position and edge auto-scroll all stay put; a title update arriving mid-drag no longer reshuffles the strip either",
            ),
            (
                "Ghost tabs & memory saver sleep properly",
                "Background tabs now really turn back into ghosts: after a short grace (15 s while Ferrum is focused, about 4 s once the window is in the background, shorter when the session is heavy) their webview is dropped and the renderer exits, so only the tab you are looking at stays alive. The spare Home tab and the hidden Settings shell also sleep when idle, the Settings shell is created lazily on first open instead of at startup, and the sweep reads the stats thread's totals instead of enumerating processes on the UI thread",
            ),
            (
                "UI bug sweep",
                "Typing right after opening a new tab now lands in the Home search box (the first key used to be swallowed while focus sat on the toolbar); Esc in the address bar only cancels the edit instead of also closing Fe Control or Settings; Ctrl+Tab right after closing a tab skips the fading tab; Ctrl+/ no longer jumps to the search box on Home, Settings or History; History sidebar filters and Downloads rows are keyboard-reachable, the History Clear button hides when empty and the count reads 'N of M shown' while filtered; the Settings memory-saver text matches the new ghosting; mouse clicks on chrome buttons no longer leave focus behind; the What's-new dialog traps Tab; and a tab with a download in flight is never ghosted",
            ),
            (
                "Search placeholder matches your engine",
                "Home and the address bar say 'Search DuckDuckGo or type a URL' (or Bing / Google) and update live when you switch engines in Settings",
            ),
            (
                "Built-in pages polish",
                "History and Downloads share the same 26px page titles, opaque no-blur top bar and spacing as Settings; History's sidebar dates are compact ('Wed, Dec 30, 2026') so nothing truncates, with the full date on hover",
            ),
            (
                "Fe Control polish",
                "Live CPU/RAM charts stretch across the full card from the first seconds, the footer badge and note fit on one line, 'Open history' closes the panel and opens History in the built-in sheet, disabled sliders brighten on hover",
            ),
            (
                "Cleaner empty states",
                "History hides the 'By date' heading when there is nothing, Downloads hides 'Clear list' while the list is empty, and the browser chrome uses the oxide text selection colour everywhere",
            ),
        ],
    ),
];

fn version_seen_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA").ok().map(|d| {
        std::path::PathBuf::from(d)
            .join("ferrum")
            .join("seen-version.txt")
    })
}

/// Injected at document start: window.__FE_UPDATE__ = { show, ver, entries }.
fn update_popup_script() -> String {
    let seen = version_seen_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let show = seen.trim() != APP_VERSION;
    let mut s = String::from("window.__FE_UPDATE__={");
    s.push_str(&format!(
        "\"show\":{},\"ver\":\"{}\",\"entries\":[",
        show, APP_VERSION
    ));
    for (ver, items) in UPDATES {
        s.push_str(&format!("[\"{}\",[", ver));
        for (title, body) in *items {
            s.push_str("[\"");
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

static SETTING_AUTOFILL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static SETTING_HISTORY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static SETTING_SESSION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// 0 = Google, 1 = DuckDuckGo, 2 = Bing
static SEARCH_ENGINE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn settings_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA").ok().map(|d| {
        std::path::PathBuf::from(d)
            .join("ferrum")
            .join("settings.txt")
    })
}

fn load_settings() {
    if let Some(p) = settings_file()
        && let Ok(t) = std::fs::read_to_string(p)
    {
        for line in t.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let on = v.trim() == "1";
                match k.trim() {
                    "autofill" => SETTING_AUTOFILL.store(on, std::sync::atomic::Ordering::Relaxed),
                    "history" => SETTING_HISTORY.store(on, std::sync::atomic::Ordering::Relaxed),
                    "session" => SETTING_SESSION.store(on, std::sync::atomic::Ordering::Relaxed),
                    "engine" => SEARCH_ENGINE.store(
                        match v.trim() {
                            "ddg" => 1,
                            "bing" => 2,
                            _ => 0,
                        },
                        std::sync::atomic::Ordering::Relaxed,
                    ),
                    _ => {}
                }
            }
        }
    }
}

/// Data generations so the pre-warmed sheet iframes only refresh when the
/// underlying settings / history / downloads actually changed.
static HISTORY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DOWNLOADS_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SETTINGS_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn save_settings() {
    SETTINGS_GEN.fetch_add(1, Ordering::Relaxed);
    if let Some(p) = settings_file() {
        let text = format!(
            "autofill={}\nhistory={}\nsession={}\nengine={}\n",
            SETTING_AUTOFILL.load(std::sync::atomic::Ordering::Relaxed) as u8,
            SETTING_HISTORY.load(std::sync::atomic::Ordering::Relaxed) as u8,
            SETTING_SESSION.load(std::sync::atomic::Ordering::Relaxed) as u8,
            match SEARCH_ENGINE.load(std::sync::atomic::Ordering::Relaxed) {
                1 => "ddg",
                2 => "bing",
                _ => "google",
            }
        );
        write_atomic(&p, text.as_bytes());
    }
}

// ---- browsing history (%APPDATA%\ferrum\history.tsv: unix \t title \t url) ----

fn history_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA").ok().map(|d| {
        std::path::PathBuf::from(d)
            .join("ferrum")
            .join("history.tsv")
    })
}

fn clean_tsv(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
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
        if std::fs::rename(&tmp, path).is_ok() {
            return;
        }
        let _ = std::fs::remove_file(&tmp);
    }
    let _ = std::fs::write(path, bytes);
}

/// Append one visit to history.tsv (the caller dedupes per tab, so title
/// updates never spam the file).
fn record_history(url: &str, title: &str) {
    if !SETTING_HISTORY.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return;
    }
    if let Some(p) = history_file() {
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
            if writeln!(f, "{}\t{}\t{}", ts, clean_tsv(title), clean_tsv(url)).is_ok() {
                HISTORY_GEN.fetch_add(1, Ordering::Relaxed);
            }
        }
        // fold duplicates / old rows away every so often so the file stays small
        static APPENDS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if APPENDS.fetch_add(1, Ordering::Relaxed) % 200 == 199 {
            compact_history();
        }
    }
}

/// Rows of a history.tsv body, keeping only real web pages.
fn parse_history(text: &str) -> Vec<(i64, String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut it = line.splitn(3, '\t');
        let ts = it.next().unwrap_or("0").parse::<i64>().unwrap_or(0);
        let title = it.next().unwrap_or("").to_string();
        let url = it.next().unwrap_or("").to_string();
        if url.starts_with("http://") || url.starts_with("https://") {
            out.push((ts, title, url));
        }
    }
    out
}

/// Newest-first, one row per URL (the newest visit wins), capped at 500 —
/// exactly what the History page shows.
fn history_rows(text: &str) -> Vec<(i64, String, String)> {
    let mut entries = parse_history(text);
    entries.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut seen = std::collections::HashSet::new();
    entries.retain(|(_, _, url)| seen.insert(url.clone()));
    entries.truncate(500);
    entries
}

fn history_text(rows: &[(i64, String, String)]) -> String {
    let mut out = String::new();
    for (ts, title, url) in rows {
        out.push_str(&format!(
            "{}\t{}\t{}\n",
            ts,
            clean_tsv(title),
            clean_tsv(url)
        ));
    }
    out
}

/// Shrink history.tsv to the rows the page actually shows once the file has
/// grown past the cap or collected duplicate visits — disk use stays bounded.
fn compact_history() {
    let Some(p) = history_file() else { return };
    let Ok(t) = std::fs::read_to_string(&p) else {
        return;
    };
    let raw_lines = t.lines().count();
    if raw_lines <= 500 {
        return;
    }
    let rows = history_rows(&t);
    if rows.len() >= raw_lines {
        return;
    }
    write_atomic(&p, history_text(&rows).as_bytes());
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

/// JSON string escaping for embedding data in a <script> block.
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' | '\t' => out.push(' '),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(c),
        }
    }
    out
}

/// Remove every history entry pointing at this URL.
fn remove_history(url: &str) {
    if let Some(p) = history_file()
        && let Ok(t) = std::fs::read_to_string(&p)
    {
        let kept: Vec<&str> = t
            .lines()
            .filter(|l| l.splitn(3, '\t').nth(2) != Some(url))
            .collect();
        let mut out = kept.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        write_atomic(&p, out.as_bytes());
        HISTORY_GEN.fetch_add(1, Ordering::Relaxed);
    }
}

/// Wipe the whole history file.
fn clear_history() {
    if let Some(p) = history_file() {
        write_atomic(&p, b"");
    }
    HISTORY_GEN.fetch_add(1, Ordering::Relaxed);
}

/// Shared handler for "set|key:value" and "set|clearhistory" (Settings page
/// + Fe Control panel).
fn handle_set(arg: &str) {
    if arg == "clearhistory" {
        clear_history();
        return;
    }
    if let Some((k, v)) = arg.split_once(':') {
        let on = v == "1";
        match k {
            "autofill" => SETTING_AUTOFILL.store(on, std::sync::atomic::Ordering::Relaxed),
            "history" => SETTING_HISTORY.store(on, std::sync::atomic::Ordering::Relaxed),
            "session" => {
                SETTING_SESSION.store(on, std::sync::atomic::Ordering::Relaxed);
                if !on {
                    if let Some(p) = session_file() {
                        let _ = std::fs::remove_file(p);
                    }
                    // forget the last snapshot so re-enabling writes the file again
                    LAST_SESSION
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clear();
                }
            }
            "engine" => SEARCH_ENGINE.store(
                match v {
                    "ddg" => 1,
                    "bing" => 2,
                    _ => 0,
                },
                std::sync::atomic::Ordering::Relaxed,
            ),
            _ => {}
        }
        save_settings();
    }
}

/// "Google" | "DuckDuckGo" | "Bing" — label of the current search engine.
fn engine_name() -> &'static str {
    match SEARCH_ENGINE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => "DuckDuckGo",
        2 => "Bing",
        _ => "Google",
    }
}

/// Placeholder for the Home search bar / address bar, matching the engine.
fn search_placeholder() -> String {
    format!("Search {} or type a URL", engine_name())
}

/// The built-in Home page, with the search placeholder baked for the engine.
fn home_page_html() -> String {
    include_str!("home.html").replace("{{PLACEHOLDER}}", &search_placeholder())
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

/// Push a setting change into the open Settings sheet so the Fe Control panel
/// switches and the Settings page can never disagree.
fn broadcast_setting(sheet: &SharedSheet, _arg: &str) {
    let mut sh = sheet.borrow_mut();
    if sh.open
        && sh.kind == "settings"
        && let Some(view) = &sh.view
    {
        let _ = view.evaluate_script(&format!(
            "window.__feSheetSettings && window.__feSheetSettings({},{},{},{});",
            SETTING_AUTOFILL.load(Ordering::Relaxed),
            SETTING_HISTORY.load(Ordering::Relaxed),
            SETTING_SESSION.load(Ordering::Relaxed),
            SEARCH_ENGINE.load(Ordering::Relaxed)
        ));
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
    let autofill = SETTING_AUTOFILL.load(std::sync::atomic::Ordering::Relaxed);
    let history = SETTING_HISTORY.load(std::sync::atomic::Ordering::Relaxed);
    let session = SETTING_SESSION.load(std::sync::atomic::Ordering::Relaxed);
    let engine = SEARCH_ENGINE.load(std::sync::atomic::Ordering::Relaxed);
    include_str!("settings.html")
        .replace("{{VERSION}}", APP_VERSION)
        .replace("{{VAULT}}", &vault().len().to_string())
        .replace("{{AUTOFILL_CLASS}}", if autofill { "on" } else { "off" })
        .replace("{{HISTORY_CLASS}}", if history { "on" } else { "off" })
        .replace("{{AUTOFILL_ARIA}}", if autofill { "true" } else { "false" })
        .replace("{{HISTORY_ARIA}}", if history { "true" } else { "false" })
        .replace("{{SESSION_CLASS}}", if session { "on" } else { "off" })
        .replace("{{SESSION_ARIA}}", if session { "true" } else { "false" })
        .replace("{{ENG_GOOGLE}}", if engine == 0 { "on" } else { "" })
        .replace("{{ENG_DDG}}", if engine == 1 { "on" } else { "" })
        .replace("{{ENG_BING}}", if engine == 2 { "on" } else { "" })
}

/// History rows as the JSON array the page embeds / receives via JS.
fn history_data() -> (String, usize) {
    // newest first, newest visit wins for duplicate URLs, capped at 500
    let entries = history_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| history_rows(&t))
        .unwrap_or_default();
    let mut data = String::from("[");
    let mut n = 0usize;
    for (ts, title, url) in entries {
        if n > 0 {
            data.push(',');
        }
        let shown = if title.is_empty() {
            url.as_str()
        } else {
            title.as_str()
        };
        data.push_str(&format!(
            "{{\"ts\":{},\"t\":\"{}\",\"u\":\"{}\",\"h\":\"{}\"}}",
            ts,
            json_str(shown),
            json_str(&url),
            json_str(&host_of(&url).unwrap_or_default())
        ));
        n += 1;
    }
    data.push(']');
    (data, n)
}

/// The built-in History page: entries are embedded as JSON (newest first,
/// one row per URL) and grouped, searched and filtered in-page.
fn history_page_html() -> String {
    let (data, n) = history_data();
    include_str!("history.html")
        .replace("{{DATA}}", &data)
        .replace("{{COUNT}}", &n.to_string())
}

// ---- bookmarks (%APPDATA%\ferrum\bookmarks.tsv: url \t title) ----

static BOOKMARKS: std::sync::OnceLock<std::sync::Mutex<Vec<(String, String)>>> =
    std::sync::OnceLock::new();

fn bookmarks_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA").ok().map(|d| {
        std::path::PathBuf::from(d)
            .join("ferrum")
            .join("bookmarks.tsv")
    })
}

fn bookmarks() -> &'static std::sync::Mutex<Vec<(String, String)>> {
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
        std::sync::Mutex::new(v)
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
    let mut out = String::from("[");
    for (i, (u, t)) in v.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"u\":\"{}\",\"t\":\"{}\",\"h\":\"{}\"}}",
            json_str(u),
            json_str(t),
            json_str(&host_of(u).unwrap_or_default())
        ));
    }
    out.push(']');
    out
}

// ---- downloads: saved to %USERPROFILE%\Downloads, logged to downloads.tsv ----

fn downloads_dir() -> std::path::PathBuf {
    std::env::var("USERPROFILE")
        .map(|h| std::path::PathBuf::from(h).join("Downloads"))
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

/// Downloads\<name>, or "name (1).ext", "name (2).ext", ... if it exists.
fn unique_download_path(name: &str) -> std::path::PathBuf {
    let dir = downloads_dir();
    // a fresh/redirected Windows profile may not have the folder yet
    let _ = std::fs::create_dir_all(&dir);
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
fn dl_active() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// tab id -> number of downloads in flight from that tab. A tab with a download
/// running is never ghosted: closing its webview would cancel the download.
fn dl_tabs() -> &'static std::sync::Mutex<std::collections::HashMap<u64, u32>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, u32>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn downloads_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA").ok().map(|d| {
        std::path::PathBuf::from(d)
            .join("ferrum")
            .join("downloads.tsv")
    })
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
    let mut data = String::from("[");
    let mut n = 0usize;
    for (ts, name, path, url) in entries.into_iter().take(200) {
        if n > 0 {
            data.push(',');
        }
        let exists = !path.is_empty() && std::path::Path::new(&path).exists();
        data.push_str(&format!(
            "{{\"ts\":{},\"n\":\"{}\",\"p\":\"{}\",\"u\":\"{}\",\"ok\":{}}}",
            ts,
            json_str(&name),
            json_str(&path),
            json_str(&url),
            exists
        ));
        n += 1;
    }
    data.push(']');
    (data, n)
}

/// The built-in Downloads page: files downloaded with Ferrum, newest first.
fn downloads_page_html() -> String {
    let (data, n) = downloads_data();
    include_str!("downloads.html")
        .replace("{{DATA}}", &data)
        .replace("{{COUNT}}", &n.to_string())
}

// ---- password vault (imported from Chrome's exported CSV, DPAPI encrypted) ----

struct Cred {
    host: String,
    user: String,
    pass: String,
}

static VAULT: std::sync::OnceLock<Vec<Cred>> = std::sync::OnceLock::new();

fn vault() -> &'static Vec<Cred> {
    VAULT.get_or_init(load_or_import_vault)
}

fn vault_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA")
        .ok()
        .map(|d| std::path::PathBuf::from(d).join("ferrum").join("vault.bin"))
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
    host_of(u)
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
    r#"
(function () {
  function post(m) {
    try {
      if (window.parent && window.parent !== window && window.parent.ipc && location.protocol === 'about:') { window.parent.ipc.postMessage(m); return; }
    } catch (e0) {}
    try { window.ipc.postMessage(m); }
    catch (e) { try { window.chrome.webview.postMessage(m); } catch (e2) {} }
  }

  // ---- browser shortcuts: work while a page has keyboard focus ----------
  // The chrome layer (ferrumShortcut) decides what each one does: Ctrl+T/W/L/
  // R/F, Ctrl+Shift+T (reopen), Ctrl +/-/0 (zoom), Alt+Left/Right, F5.
  window.addEventListener('keydown', function (e) {
    var mod = e.ctrlKey || e.metaKey;
    var k = (e.key || '').toLowerCase();
    var code = e.code || '';
    var name = '';
    if (e.altKey && !mod && e.key === 'ArrowLeft') name = 'back';
    else if (e.altKey && !mod && e.key === 'ArrowRight') name = 'forward';
    else if (e.key === 'F5' && !mod) name = 'reload';
    else if (e.key === 'F11' && !mod) name = 'fullscreen';
    else if (mod && e.key === 'Tab') name = e.shiftKey ? 'prevtab' : 'nexttab';
    else if (mod && e.shiftKey && k === 't') name = 'reopen';
    else if (mod && e.shiftKey && k === 'd') name = 'duplicate';
    else if (mod && !e.shiftKey && k === 't') name = 'newtab';
    else if (mod && !e.shiftKey && k === 'w') name = 'close';
    else if (mod && !e.shiftKey && k === 'l') name = 'locate';
    else if (mod && !e.shiftKey && k === 'r') name = 'reload';
    else if (mod && !e.shiftKey && k === 'f') name = 'find';
    else if (mod && (k === '=' || k === '+' || code === 'NumpadAdd')) name = 'zoomin';
    else if (mod && (k === '-' || k === '_' || code === 'NumpadSubtract')) name = 'zoomout';
    else if (mod && (k === '0' || code === 'Numpad0')) name = 'zoomreset';
    if (!name) return;
    e.preventDefault();
    e.stopPropagation();
    post('shortcut|' + name);
  }, true);

  // ---- find in page (Ctrl+F): CSS Custom Highlight API, no DOM changes ----
  (function () {
    var matches = [], idx = -1, lastQ = null, styled = false;
    var canHL = !!(window.CSS && CSS.highlights && window.Highlight);
    function clear() {
      matches = []; idx = -1; lastQ = null;
      try {
        if (window.CSS && CSS.highlights) {
          CSS.highlights.delete('fe-find');
          CSS.highlights.delete('fe-find-cur');
        }
      } catch (e) {}
    }
    function ensureStyle() {
      if (styled) return;
      styled = true;
      var css = '::highlight(fe-find){background-color:rgba(201,107,74,.55);color:#fff}' +
                '::highlight(fe-find-cur){background-color:#e8977a;color:#181410}';
      try {
        // constructable stylesheet → not blocked by page CSP
        var sh = new CSSStyleSheet();
        sh.replaceSync(css);
        document.adoptedStyleSheets = document.adoptedStyleSheets.concat(sh);
      } catch (e) {
        try {
          var st = document.createElement('style');
          st.textContent = css;
          (document.head || document.documentElement).appendChild(st);
        } catch (e2) {}
      }
    }
    function report() {
      post('findresult|' + (lastQ ? matches.length : 0) + '|' + idx);
    }
    function build(q) {
      clear();
      lastQ = q;
      if (!q || !canHL || !document.body) return;
      ensureStyle();
      var ql = q.toLowerCase();
      var walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, {
        acceptNode: function (n) {
          if (!n.nodeValue) return NodeFilter.FILTER_REJECT;
          var p = n.parentElement;
          if (!p) return NodeFilter.FILTER_REJECT;
          if (p.isContentEditable) return NodeFilter.FILTER_REJECT;
          if (p.closest && p.closest('script,style,noscript,textarea,select,[contenteditable]')) return NodeFilter.FILTER_REJECT;
          return NodeFilter.FILTER_ACCEPT;
        }
      });
      var n;
      while ((n = walker.nextNode()) && matches.length < 800) {
        var text = n.nodeValue.toLowerCase();
        var from = 0;
        while (matches.length < 800) {
          var at = text.indexOf(ql, from);
          if (at === -1) break;
          try {
            var r = document.createRange();
            r.setStart(n, at);
            r.setEnd(n, at + ql.length);
            matches.push(r);
          } catch (e) {}
          from = at + ql.length;
        }
      }
      try { CSS.highlights.set('fe-find', new Highlight(...matches)); } catch (e) {}
    }
    window.__feFind = function (q, dir) {
      q = String(q || '');
      if (!q) { clear(); report(); return; }
      if (!canHL) {
        // ancient engine fallback: native find, no count
        var ok = false;
        try { ok = window.find(q, false, dir < 0, true); } catch (e) {}
        post('findresult|' + (ok ? -1 : 0) + '|0');
        return;
      }
      if (q !== lastQ || !matches.length) {
        build(q);
        if (!matches.length) { report(); return; }
        idx = dir < 0 ? matches.length - 1 : 0;
      } else {
        if (dir < 0) idx = (idx - 1 + matches.length) % matches.length;
        else if (dir > 0) idx = (idx + 1) % matches.length;
      }
      var cur = matches[idx];
      if (cur) {
        try {
          CSS.highlights.set('fe-find-cur', new Highlight(cur));
          var node = cur.startContainer;
          var el = node.nodeType === 1 ? node : node.parentElement;
          if (el && el.scrollIntoView) el.scrollIntoView({ block: 'center', inline: 'nearest' });
        } catch (e) {}
      }
      report();
    };
  })();

  // ---- fullscreen toast (F11): lives inside the visible page so it renders
  // just under the chrome bar, over any site's content. Bigger than a status
  // chip, right-aligned, pointer-events none, auto-hides after 2.8 s. ----
  (function () {
    var host = null, toast = null, hideTimer = 0;
    var CSS = ''
      + '.fs { display: flex; align-items: center; gap: 9px; height: 34px; padding: 0 13px 0 11px;'
      + ' background: rgba(27,31,37,.97); border: 1px solid rgba(201,107,74,.55); border-radius: 11px;'
      + ' box-shadow: 0 8px 24px rgba(0,0,0,.45), 0 0 26px rgba(201,107,74,.16), inset 0 1px 0 rgba(255,255,255,.06);'
      + ' color: #e8e6e3; font: 600 13px "Segoe UI", system-ui, sans-serif; letter-spacing: .1px; white-space: nowrap;'
      + ' opacity: 0; visibility: hidden; transform: translateY(-10px) scale(.92); transform-origin: right top;'
      + ' transition: opacity .18s cubic-bezier(.3,0,.8,.15), transform .22s cubic-bezier(.3,0,.8,.15), visibility 0s linear .22s; }'
      + '.fs.show { opacity: 1; visibility: visible; transform: none; transition: opacity .16s cubic-bezier(.2,0,0,1), transform .42s cubic-bezier(.34,1.56,.64,1), visibility 0s; }'
      + '.fs svg { width: 16px; height: 16px; flex: none; stroke: #e8977a; fill: none; stroke-width: 2.1; stroke-linecap: round; stroke-linejoin: round; }'
      + '.fs kbd { font: 11px Consolas, "Cascadia Mono", monospace; color: #98a0a8; border: 1px solid #2a3038; border-radius: 6px; padding: 2px 7px; background: rgba(0,0,0,.22); }'
      + '@media (prefers-reduced-motion: reduce) { .fs { transition: none; } }';
    var HTML = '<div class="fs" role="status" aria-live="polite">'
      + '<svg viewBox="0 0 24 24"><path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/></svg>'
      + '<span>Fullscreen</span><kbd>F11 to exit</kbd></div>';
    function place() {
      if (!host) return;
      // keep the toast 14px off the true window edge: fixed `right` is measured
      // from the layout viewport, which a visible scrollbar narrows by its lane
      var sbw = Math.max(0, (window.innerWidth || 0) - ((document.documentElement && document.documentElement.clientWidth) || 0));
      host.style.right = Math.max(0, 14 - sbw) + 'px';
    }
    function ensure() {
      if (host && host.isConnected) return;
      host = document.createElement('div');
      host.id = '__feFsToastHost';
      host.style.cssText = 'all: initial; position: fixed; top: 10px; right: 14px; z-index: 2147483647; pointer-events: none;';
      var root = host.attachShadow ? host.attachShadow({ mode: 'open' }) : host;
      root.innerHTML = HTML;
      try {
        // constructable stylesheet -> not blocked by strict page CSP
        var sheet = new CSSStyleSheet();
        sheet.replaceSync(CSS);
        root.adoptedStyleSheets = root.adoptedStyleSheets.concat(sheet);
      } catch (e) {
        try { var st = document.createElement('style'); st.textContent = CSS; root.appendChild(st); } catch (e2) {}
      }
      (document.documentElement || document).appendChild(host);
      toast = root.querySelector('.fs');
      window.addEventListener('resize', place);
      place();
    }
    window.__feFsToast = function (show) {
      clearTimeout(hideTimer);
      if (!show) {
        if (toast) toast.classList.remove('show');
        return;
      }
      ensure();
      if (!toast) return;
      place();
      requestAnimationFrame(place);
      toast.classList.remove('show');
      void toast.offsetWidth;
      toast.classList.add('show');
      hideTimer = setTimeout(function () { if (toast) toast.classList.remove('show'); }, 2800);
    };
  })();

  // Built-in Ferrum pages (Home / Settings / History / Downloads) are
  // self-contained documents (about:blank) that ship their own CSS + IPC; the
  // website hooks below (title watching, dark-page CSS, autofill, YouTube
  // tweaks) are only for real http(s) sites. Bail out early — zero extra work.
  if (location.protocol !== 'http:' && location.protocol !== 'https:') return;
  var lastTitle = null, urlReported = false;
  function reportTitle() {
    // never send a title before the URL it belongs to — the shell resets the
    // tab title to the hostname on every "url", so the order is url → title
    if (!urlReported) return;
    try {
      var tt = document.title;
      if (tt !== lastTitle) { lastTitle = tt; post('title|' + tt); }
    } catch (e) {}
  }
  function report() {
    var u = (location.protocol === 'http:' || location.protocol === 'https:')
      ? location.href : '';
    urlReported = true;
    post('url|' + u);
    lastTitle = null; // url reset the tab title — always re-apply the real one
    reportTitle();
  }

  window.addEventListener('load', report);
  window.addEventListener('popstate', report);
  var hs = history.pushState;
  history.pushState = function () { hs.apply(history, arguments); report(); };
  var rs = history.replaceState;
  history.replaceState = function () { rs.apply(history, arguments); report(); };
  // Titles can change at any moment (SPA routes, media session, counters) —
  // even before load. A cheap 500 ms poll never misses one; the old
  // MutationObserver only attached to an already-parsed <title>, so early
  // and late title swaps were silently dropped.
  setInterval(reportTitle, 500);

  // Ferrum dark pages: color-scheme dark (scrollbars, controls, and sites
  // like Google/YouTube that follow it natively), guaranteed dark
  // background on search engines so results never flash white
  try { document.documentElement.style.colorScheme = 'dark'; } catch (e) {}
  if (/(^|\.)google\.[^/]+$|(^|\.)bing\.com$|(^|\.)duckduckgo\.com$/.test(location.hostname)) {
    var dg = document.createElement('style');
    dg.textContent = 'html{background:#14171b !important} body{background:#14171b !important}';
    (document.head || document.documentElement).appendChild(dg);
    // (dark rendering handled browser-side via --force-dark-mode; CSP blocks in-page tricks)
  }

  // gentle settle-in on full page loads — no hard pop when paint lands
  if (true) { // fades always on — user explicitly requested animation
    var feStyle = document.createElement('style');
    feStyle.textContent =
      'html.fe-init{opacity:0} html{transition:opacity .6s cubic-bezier(.22,1,.36,1)}';
    document.documentElement.classList.add('fe-init');
    (document.head || document.documentElement).appendChild(feStyle);
    window.addEventListener('load', function () {
      requestAnimationFrame(function () {
        document.documentElement.classList.remove('fe-init');
      });
    });
  }

  // Ferrum theme touches on every page: same dark, arrow-less, floating pill
  // scrollbar as the built-in pages (opaque dark track here so light sites can
  // never show white through the lane) + oxide selection
  var fc = document.createElement('style');
  fc.textContent = [
    '::-webkit-scrollbar{width:11px;height:11px;background:#14171b}',
    '::-webkit-scrollbar-track{background:#14171b}',
    '::-webkit-scrollbar-track-piece{background:#14171b}',
    '::-webkit-scrollbar-button{display:none;width:0;height:0}',
    '::-webkit-scrollbar-corner{background:#14171b}',
    '::-webkit-scrollbar-thumb{background-color:#343d48;border:3px solid transparent;border-radius:99px;background-clip:padding-box;min-height:40px;min-width:40px}',
    '::-webkit-scrollbar-thumb:hover{background-color:#c96b4a}',
    '::-webkit-scrollbar-thumb:active{background-color:#e8977a}',
    '::selection{background:rgba(201,107,74,.55)}'
  ].join('');
  (document.head || document.documentElement).appendChild(fc);

  if (location.hostname === 'youtube.com' || location.hostname === 'www.youtube.com') {
    var css = document.createElement('style');
    css.textContent =
      'ytd-rich-shelf-renderer[is-shorts], ytd-reel-shelf-renderer { display: none !important; }';
    (document.head || document.documentElement).appendChild(css);

    function pausePreviews() {
      document.querySelectorAll('video').forEach(function (v) {
        if (!v.closest('#movie_player') && !v.closest('.video-stream')) {
          try { v.pause(); v.removeAttribute('autoplay'); } catch (e) {}
        }
      });
    }
    pausePreviews();
    var pending = null;
    new MutationObserver(function () {
      if (pending) return;
      pending = setTimeout(function () { pending = null; pausePreviews(); }, 250);
    }).observe(document.documentElement, { childList: true, subtree: true });
  }

  // ---- password autofill (vault imported from Chrome's exported CSV) ----
  (function () {
    if (location.protocol !== 'http:' && location.protocol !== 'https:') return;
    if (!location.hostname) return;
    var asked = false, mo = null;
    function stopWatch() {
      try { if (mo) { mo.disconnect(); mo = null; } } catch (e) {}
    }
    function check() {
      if (asked) { stopWatch(); return; }
      var pw = document.querySelector('input[type=password]');
      if (!pw || pw.value) return;
      asked = true;
      stopWatch();
      post('auth|' + location.hostname);
    }
    window.ferrumAutofill = function (user, pass) {
      var pws = document.querySelectorAll('input[type=password]');
      for (var i = 0; i < pws.length; i++) {
        var pw = pws[i];
        if (pw.value) continue;
        var form = pw.closest('form') || document;
        var inputs = form.querySelectorAll('input');
        var uname = null;
        for (var j = 0; j < inputs.length; j++) {
          var inp = inputs[j];
          if (inp === pw) break;
          var t = (inp.getAttribute('type') || 'text').toLowerCase();
          if (t === 'text' || t === 'email' || t === 'tel') uname = inp;
        }
        if (uname && user && !uname.value) {
          uname.value = user;
          uname.dispatchEvent(new Event('input', { bubbles: true }));
          uname.dispatchEvent(new Event('change', { bubbles: true }));
        }
        if (pass) {
          pw.value = pass;
          pw.dispatchEvent(new Event('input', { bubbles: true }));
          pw.dispatchEvent(new Event('change', { bubbles: true }));
        }
        break;
      }
    };
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', check);
    else check();
    // watch for late-rendered sign-in forms only until the page has been asked
    if (!asked) {
      mo = new MutationObserver(check);
      mo.observe(document.documentElement, { childList: true, subtree: true });
    }
  })();
})();
"#
    .to_string()
}

// windows-sys imports (raw FFI)
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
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
        let rows = history_rows(&t);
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
        // 700 distinct URLs are capped at the 500 rows the page can show
        let mut big = String::new();
        for i in 0..700 {
            big.push_str(&format!("{}\tt\thttps://example.com/{}\n", i, i));
        }
        let capped = history_rows(&big);
        assert_eq!(capped.len(), 500);
        assert_eq!(capped[0].0, 699);
        assert_eq!(capped[499].0, 200);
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

    fn test_tab(id: u64, last_active: std::time::Instant) -> Tab {
        Tab {
            id,
            view: None,
            title: String::new(),
            url: String::new(),
            hist_url: String::new(),
            is_home: false,
            internal: String::new(),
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
}
