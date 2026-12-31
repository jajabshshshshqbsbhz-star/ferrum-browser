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
use wry::{
    dpi::{PhysicalPosition, PhysicalSize},
    http::Request,
    Rect, WebView, WebViewBuilder, WebViewBuilderExtWindows,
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
    /// "downloads" | "close"). Sheets are NOT tabs — they overlay the content
    /// area in their own reusable webview and never touch the tab strip.
    Sheet(String),
    /// Navigate the active tab to a URL and close the sheet (history links,
    /// address bar while a sheet is open, ...).
    SheetNav(String),
    /// Reload whichever page the sheet is showing.
    SheetReload,
    /// Ctrl+Shift+T — reopen the last closed tab
    ReopenClosed,
    TabSwitch(u64),
    TabHome(u64),
    TabClose(u64),
    Trimmed(u64),
    /// periodic memory-saver tick
    MemCheck,
    /// a download started / finished (name = final file name in Downloads)
    Download { name: String, state: u8 },
}

/// The last few closed tabs, so Ctrl+Shift+T can bring them back.
struct ClosedTab {
    url: String,
    title: String,
    internal: String,
}

struct Tab {
    id: u64,
    /// None = ghost tab: no engine process exists until you look at it.
    view: Option<Rc<WebView>>,
    title: String,
    url: String,
    is_home: bool,
    /// built-in page shown in this tab: "home", "history", "settings",
    /// "downloads" or ""
    internal: String,
    /// page zoom factor (Ctrl +/-/0) — survives ghosting, applied on materialize
    zoom: f64,
    /// when this tab was last the visible one (memory saver discards after idle)
    last_active: std::time::Instant,
}

struct TabsState {
    tabs: Vec<Tab>,
    active: u64,
    next_id: u64,
    win: (u32, u32),
    modal_open: bool,
    closed: Vec<ClosedTab>,
}

/// Built-in pages (Settings / History / Downloads) live in one reusable
/// "sheet" webview that overlays the content area — like a sheet sliding over
/// the page. It is not a tab: the active tab, its tab-strip entry and its
/// webview stay right where they are, just hidden while the sheet is open.
struct SheetState {
    view: Option<Rc<WebView>>,
    open: bool,
    kind: String,
}

type Shared<T> = Rc<RefCell<T>>;
type SharedSheet = Rc<RefCell<SheetState>>;

fn close_sheet(sheet: &SharedSheet) {
    let mut sh = sheet.borrow_mut();
    if sh.open {
        sh.open = false;
    }
}

fn main() -> wry::Result<()> {
    // NOTE: no SetCurrentProcessExplicitAppUserModelID here — a custom AUMID
    // without a Start-menu shortcut made Task Manager's app-icon lookup fall
    // back to the generic page icon. Without it the shell uses the exe icon.
    // Branded WebView2 runtime copy sitting next to the exe ("wv2"): identical
    // files, except msedgewebview2.exe's FileDescription is patched to "Ferrum"
    // and its icon swapped to the Fe tile — so Task Manager lists every child
    // process as Ferrum with the Ferrum icon, like Chrome does.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let wv2 = dir.join("wv2");
            if wv2.join("msedgewebview2.exe").exists() {
                unsafe { std::env::set_var("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", &wv2) };
            }
            // Disk saver: clear the big regenerable WebView2 caches at startup
            // (Cache was 113 MB, Code Cache 63 MB on this PC).
            clean_webview_caches(dir);
        }
    }
    // Load the password vault (imports Chrome's exported CSV on first run,
    // stored DPAPI-encrypted at %APPDATA%\ferrum\vault.bin).
    let _ = vault();
    load_settings();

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
    }));
    let sheet: SharedSheet = Rc::new(RefCell::new(SheetState {
        view: None,
        open: false,
        kind: String::new(),
    }));

    // ---- Job Object: kill-children-on-exit + real CPU/RAM limiters ----
    let job: Rc<HANDLE> = {
        let j = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if !j.is_null() {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    j,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 1 {
                unsafe { AssignProcessToJobObject(j, GetCurrentProcess()) };
                std::mem::forget(j); // never close: KILL_ON_JOB_CLOSE would end the tree
            }
            Rc::new(j)
        } else {
            Rc::new(std::ptr::null_mut())
        }
    };
    let job_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(!job.is_null()));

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
                        // Built-in page sheet: "settings" | "history" |
                        // "downloads" | "close" (toggle if the same page is up)
                        "sheet" => {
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
                            }
                        }
                        "forward" => {
                            if let Some(c) = &chrome {
                                reset_find(c, &tabs_ch, &sheet_ch);
                            }
                            with_active(&tabs_ch, |v| {
                                let _ = v.go_forward();
                            });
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
                        // highlighter — the sheet when it is open, else the tab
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
                        // (not while a built-in sheet is covering the page)
                        "zoom" if sheet_ch.borrow().open => {}
                        "zoom" => {
                            let active = tabs_ch.borrow().active;
                            let cur = tabs_ch
                                .borrow()
                                .tabs
                                .iter()
                                .find(|t| t.id == active)
                                .map(|t| t.zoom)
                                .unwrap_or(1.0);
                            let nz = match arg {
                                "in" => cur + 0.1,
                                "out" => cur - 0.1,
                                _ => 1.0,
                            };
                            let nz = ((nz * 10.0).round() / 10.0).clamp(0.25, 3.0);
                            if let Some(v) = active_view(&tabs_ch) {
                                let _ = v.zoom(nz);
                            }
                            if let Some(t) = tabs_ch
                                .borrow_mut()
                                .tabs
                                .iter_mut()
                                .find(|t| t.id == active)
                            {
                                t.zoom = nz;
                            }
                            if let Some(c) = &chrome {
                                let _ = c.evaluate_script(&format!(
                                    "window.ferrumZoom && window.ferrumZoom({:.2})",
                                    nz
                                ));
                            }
                        }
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
                                // Ctrl+Shift+D — same URL (or Home) in a fresh tab
                                let active = tabs_ch.borrow().active;
                                let url = tabs_ch
                                    .borrow()
                                    .tabs
                                    .iter()
                                    .find(|t| t.id == active)
                                    .map(|t| t.url.clone())
                                    .unwrap_or_default();
                                let id = new_ghost_tab(
                                    &tabs_ch,
                                    if url.is_empty() { None } else { Some(url.as_str()) },
                                );
                                proxy_ch.send_event(Msg::TabSwitch(id)).map_err(|_| ())
                            } else if let Some((what, val)) = arg.split_once(':') {
                                let msg = match what {
                                    "switch" => val.parse::<u64>().ok().map(Msg::TabSwitch),
                                    "home" => val.parse::<u64>().ok().map(Msg::TabHome),
                                    "close" => val.parse::<u64>().ok().map(Msg::TabClose),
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
                            if is_home {
                                if let Some((xs, ys)) = arg.split_once(',') {
                                    if let (Ok(x), Ok(y)) = (xs.parse::<f64>(), ys.parse::<f64>())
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
                            }
                        }
                        // feature switches (Fe Control panel + Settings page)
                        "set" => {
                            handle_set(arg);
                            // keep an open Settings sheet in sync with the panel
                            broadcast_setting(&tabs_ch, &sheet_ch, arg);
                        }
                        "stats" if arg == "trim" => {
                            let freed = trim_tree();
                            let _ = proxy_ch.send_event(Msg::Trimmed(freed)).map_err(|_| ());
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

    // ---------------- first tab ------------------------------------------
    // Reopens last session's tabs as ghost tabs (only the active one gets a
    // webview now) — or a single fresh Home tab.
    let proxy_run = proxy.clone();
    let first = restore_session_or_home(&tabs);
    materialize_tab(&window, &tabs, &chrome_slot, &sheet, &init, first, &proxy);
    layout_tabs(&tabs, &chrome, w, h, false, &sheet);

    // ---------------- stats thread (1 Hz) --------------------------------
    let job_ok_th = job_ok.clone();
    std::thread::spawn(move || {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get() as f64)
            .unwrap_or(8.0);
        // One persistent PDH query (it used to open/close the query and re-add
        // both wildcard counters every second). Tree pids are snapshotted once
        // per tick and every process handle is opened once, for RAM + CPU.
        let mut pdh = PdhPrivateWs::new();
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

    // ---------------- memory-saver tick (every 20 s) ----------------------
    {
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(20));
            if proxy_mem.send_event(Msg::MemCheck).is_err() {
                break;
            }
        });
    }

    let panel_open = Rc::new(std::cell::Cell::new(false));
    // idle auto-trim: unfocused for 5s → drop working sets (pill sinks to
    // the ~100 MB range Task Manager shows for backgrounded browsers)
    let focus_gen = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let focused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let tabs_run = tabs.clone();
    let chrome_run = chrome.clone();
    let init_run = init.clone();
    let chrome_slot_run = chrome_slot.clone();
    let sheet_run = sheet.clone();
    let focus_gen_run = focus_gen.clone();
    let focused_run = focused.clone();
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(Msg::Stats { cpu, ram, priv_total, shell, procs, job }) => {
                // REAL focus state from the OS foreground window (tao's Focused
                // event flips false when focus moves into a child webview, which
                // made the trim loop and shader pause run while browsing).
                let fg = is_foreground(window.hwnd());
                focused_run.store(fg, Ordering::Relaxed);
                // one WebView2 evaluate per tick instead of three: the chrome
                // layer's ferrumTick() fans out to stats + RAM pill + focus.
                let stats = format!(
                    "{{\"cpu\":{:.2},\"ram\":{},\"priv\":{},\"shell\":{},\"procs\":{},\"job\":{},\"vault\":{},\"autofill\":{},\"history\":{},\"ver\":\"{}\"}}",
                    cpu,
                    ram,
                    priv_total,
                    shell,
                    procs,
                    job,
                    vault().len(),
                    SETTING_AUTOFILL.load(Ordering::Relaxed),
                    SETTING_HISTORY.load(Ordering::Relaxed),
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
                let m = !window.is_maximized();
                window.set_maximized(m);
                let _ = chrome_run
                    .evaluate_script(&format!("window.ferrumMax && window.ferrumMax({})", m));
            }
            Event::UserEvent(Msg::Fullscreen) => {
                if window.fullscreen().is_some() {
                    window.set_fullscreen(None);
                } else {
                    window.set_fullscreen(Some(tao::window::Fullscreen::Borderless(None)));
                }
                let fs = window.fullscreen().is_some();
                let _ = chrome_run.evaluate_script(&format!(
                    "window.ferrumFullscreen && window.ferrumFullscreen({})",
                    fs
                ));
            }
            Event::UserEvent(Msg::WinClose) => {
                save_session(&tabs_run);
                begin_close(&window);
            }
            Event::UserEvent(Msg::Drag) => {
                let _ = window.drag_window();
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
                // over the content area — not a tab. Opening another kind swaps
                // the page inside the same sheet webview; the same kind toggles.
                let (was_open, was_kind) = {
                    let sh = sheet_run.borrow();
                    (sh.open, sh.kind.clone())
                };
                if kind == "close" || (was_open && was_kind == kind) {
                    sheet_run.borrow_mut().open = false;
                    if let Some(v) = sheet_run.borrow().view.clone() {
                        let _ = v.evaluate_script("window.__feFind && window.__feFind(\"\", 0)");
                    }
                    let _ = chrome_run.evaluate_script("window.ferrumFindClose && window.ferrumFindClose()");
                } else {
                    let html = match kind.as_str() {
                        "settings" => settings_page_html(),
                        "history" => history_page_html(),
                        "downloads" => downloads_page_html(),
                        _ => String::new(),
                    };
                    if !html.is_empty() {
                        if let Some(view) = ensure_sheet_view(
                            &window,
                            &tabs_run,
                            &chrome_slot_run,
                            &sheet_run,
                            &init_run,
                            &proxy_run,
                        ) {
                            let _ = view.load_html(&html);
                            {
                                let mut sh = sheet_run.borrow_mut();
                                sh.open = true;
                                sh.kind = kind.clone();
                            }
                            let _ = view.evaluate_script("window.__feFind && window.__feFind(\"\", 0)");
                            let _ = chrome_run
                                .evaluate_script("window.ferrumFindClose && window.ferrumFindClose()");
                        }
                    }
                }
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
            }
            Event::UserEvent(Msg::SheetNav(url)) => {
                // close the sheet, then go to the URL (or built-in page) in the
                // active tab — exactly like clicking a link
                close_sheet(&sheet_run);
                reset_find(&chrome_run, &tabs_run, &sheet_run);
                nav_active(&tabs_run, &url, Some(&chrome_run), &sheet_run);
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
            }
            Event::UserEvent(Msg::SheetReload) => {
                let (open, kind, view) = {
                    let sh = sheet_run.borrow();
                    (sh.open, sh.kind.clone(), sh.view.clone())
                };
                if open {
                    if let Some(v) = view {
                        let html = match kind.as_str() {
                            "settings" => settings_page_html(),
                            "history" => history_page_html(),
                            "downloads" => downloads_page_html(),
                            _ => String::new(),
                        };
                        if !html.is_empty() {
                            let _ = v.load_html(&html);
                        }
                    }
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                } else {
                    reload_active(&tabs_run, Some(&chrome_run));
                }
            }
            Event::UserEvent(Msg::TabNew) => {
                reset_find(&chrome_run, &tabs_run, &sheet_run);
                close_sheet(&sheet_run);
                let id = new_ghost_tab(&tabs_run, None);
                materialize_tab(&window, &tabs_run, &chrome_slot_run, &sheet_run, &init_run, id, &proxy_run);
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                let _ = chrome_run.evaluate_script("window.ferrumUrl && window.ferrumUrl(\"\")");
            }
            Event::UserEvent(Msg::ReopenClosed) => {
                let reopened = tabs_run.borrow_mut().closed.pop();
                if let Some(c) = reopened {
                    reset_find(&chrome_run, &tabs_run, &sheet_run);
                    close_sheet(&sheet_run);
                    let id = if !c.internal.is_empty() {
                        new_internal_tab(&tabs_run, &c.internal)
                    } else {
                        new_ghost_tab(
                            &tabs_run,
                            if c.url.is_empty() { None } else { Some(c.url.as_str()) },
                        )
                    };
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &sheet_run, &init_run, id, &proxy_run);
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                }
            }
            Event::UserEvent(Msg::Download { name, state }) => {
                let _ = chrome_run.evaluate_script(&format!(
                    "window.ferrumDownload && window.ferrumDownload(\"{}\", {})",
                    json_str(&name),
                    state
                ));
                // if the Downloads sheet is open right now, refresh it live
                if state != 0 {
                    let (open, kind, view) = {
                        let sh = sheet_run.borrow();
                        (sh.open, sh.kind.clone(), sh.view.clone())
                    };
                    if open && kind == "downloads" {
                        if let Some(v) = view {
                            let _ = v.load_html(&downloads_page_html());
                        }
                    }
                }
            }
            Event::UserEvent(Msg::TabSwitch(id)) => {
                if tabs_run.borrow().tabs.iter().any(|t| t.id == id) {
                    if tabs_run.borrow().active != id {
                        reset_find(&chrome_run, &tabs_run, &sheet_run);
                        close_sheet(&sheet_run);
                    }
                    tabs_run.borrow_mut().active = id;
                    if let Some(t) = tabs_run.borrow_mut().tabs.iter_mut().find(|t| t.id == id) {
                        t.last_active = std::time::Instant::now();
                    }
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &sheet_run, &init_run, id, &proxy_run);
                    // the Home page's bookmark strip may be stale (bookmarks can be
                    // added/removed from other tabs) — refresh it whenever Home is
                    // brought back to the front
                    let is_home = tabs_run
                        .borrow()
                        .tabs
                        .iter()
                        .find(|t| t.id == id)
                        .map(|t| t.internal == "home")
                        .unwrap_or(false);
                    if is_home {
                        if let Some(v) = active_view(&tabs_run) {
                            let _ = v.evaluate_script(
                                "window.ferrumBookmarksRefresh && window.ferrumBookmarksRefresh()",
                            );
                        }
                    }
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                }
            }
            Event::UserEvent(Msg::MemCheck) => {
                // memory saver: only while Ferrum is NOT the foreground window —
                // never discard/trim things the user is actively looking at
                let fg = is_foreground(window.hwnd());
                focused_run.store(fg, Ordering::Relaxed);
                if !fg {
                    let now = std::time::Instant::now();
                    let active = tabs_run.borrow().active;
                    let mut ghosted = false;
                    {
                        let mut ts = tabs_run.borrow_mut();
                        for t in ts.tabs.iter_mut() {
                            if t.id != active
                                && t.view.is_some()
                                && now.duration_since(t.last_active)
                                    > std::time::Duration::from_secs(60)
                            {
                                t.view = None; // renderer dies; tab reloads on click
                                ghosted = true;
                            }
                        }
                    }
                    // the hidden sheet webview is disposable too (rebuilt on next open)
                    {
                        let mut sh = sheet_run.borrow_mut();
                        if !sh.open {
                            sh.view = None;
                        }
                    }
                    if ghosted {
                        let s = window.inner_size();
                        layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                    }
                    let _ = trim_tree();
                }
            }
            Event::UserEvent(Msg::TabHome(id)) => {
                // clicking the active tab goes to the Ferrum home screen —
                // and never reloads if it's already there
                let is_home = match tabs_run.borrow().tabs.iter().find(|t| t.id == id) {
                    Some(t) => t.is_home,
                    None => true,
                };
                if !is_home {
                    reset_find(&chrome_run, &tabs_run, &sheet_run);
                    close_sheet(&sheet_run);
                    tabs_run.borrow_mut().active = id;
                    {
                        let mut ts = tabs_run.borrow_mut();
                        if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
                            t.is_home = true;
                            t.internal = "home".to_string();
                            t.url.clear();
                            t.title = "Home".to_string();
                        }
                    }
                    let view = tabs_run
                        .borrow()
                        .tabs
                        .iter()
                        .find(|t| t.id == id)
                        .and_then(|t| t.view.clone());
                    if let Some(v) = view {
                        let _ = v.load_html(include_str!("home.html"));
                    }
                    let s = window.inner_size();
                    layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
                }
            }
            Event::UserEvent(Msg::TabClose(id)) => {
                if tabs_run.borrow().active == id {
                    reset_find(&chrome_run, &tabs_run, &sheet_run);
                    close_sheet(&sheet_run);
                }
                {
                    let mut ts = tabs_run.borrow_mut();
                    // remember what was closed so Ctrl+Shift+T can reopen it
                    let closed_info = ts.tabs.iter().find(|t| t.id == id).map(|t| ClosedTab {
                        url: t.url.clone(),
                        title: t.title.clone(),
                        internal: t.internal.clone(),
                    });
                    if let Some(c) = closed_info {
                        if !c.url.is_empty() || !c.internal.is_empty() {
                            ts.closed.push(c);
                            if ts.closed.len() > 12 {
                                ts.closed.remove(0);
                            }
                        }
                    }
                    ts.tabs.retain(|t| t.id != id);
                    if ts.active == id {
                        ts.active = ts.tabs.last().map(|t| t.id).unwrap_or(0);
                    }
                }
                if tabs_run.borrow().tabs.is_empty() {
                    let id = new_ghost_tab(&tabs_run, None);
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &sheet_run, &init_run, id, &proxy_run);
                } else {
                    // materialize the newly active tab if it was a ghost
                    let act = tabs_run.borrow().active;
                    materialize_tab(&window, &tabs_run, &chrome_slot_run, &sheet_run, &init_run, act, &proxy_run);
                }
                let s = window.inner_size();
                layout_tabs(&tabs_run, &chrome_run, s.width, s.height, panel_open.get(), &sheet_run);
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
                layout_tabs(&tabs_run, &chrome_run, size.width, size.height, panel_open.get(), &sheet_run);
                let maximized = window.is_maximized();
                let _ = chrome_run.evaluate_script(&format!(
                    "window.ferrumMax && window.ferrumMax({})",
                    maximized
                ));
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

/// Register a ghost tab — zero engine cost until it becomes active.
fn new_ghost_tab(tabs: &Shared<TabsState>, url: Option<&str>) -> u64 {
    let mut ts = tabs.borrow_mut();
    let id = ts.next_id;
    ts.next_id += 1;
    ts.active = id;
    let (url, title) = match url {
        Some(u) if !u.is_empty() => (
            u.to_string(),
            host_of(u).unwrap_or_else(|| u.to_string()),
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
        is_home,
        internal: internal.to_string(),
        zoom: 1.0,
        last_active: std::time::Instant::now(),
    });
    id
}

/// Register a ghost tab for a built-in page ("home" / "history" / "settings" /
/// "downloads").
fn new_internal_tab(tabs: &Shared<TabsState>, kind: &str) -> u64 {
    let mut ts = tabs.borrow_mut();
    let id = ts.next_id;
    ts.next_id += 1;
    ts.active = id;
    let title = match kind {
        "settings" => "Settings",
        "history" => "History",
        "downloads" => "Downloads",
        _ => "Home",
    };
    ts.tabs.push(Tab {
        id,
        view: None,
        title: title.to_string(),
        url: String::new(),
        is_home: kind == "home",
        internal: kind.to_string(),
        zoom: 1.0,
        last_active: std::time::Instant::now(),
    });
    id
}

/// Give a ghost tab its webview — this is where RAM actually gets spent,
/// and only because you are looking at the tab.
fn materialize_tab(
    window: &tao::window::Window,
    tabs: &Shared<TabsState>,
    chrome_slot: &Shared<Option<Rc<WebView>>>,
    sheet: &SharedSheet,
    init: &str,
    id: u64,
    proxy: &tao::event_loop::EventLoopProxy<Msg>,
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
    // bounds get corrected by the next layout_tabs; start with a sane size
    let tabs_cl = tabs.clone();
    let ch_cl = chrome_slot.clone();
    let sheet_cl = sheet.clone();
    let init_owned = init.to_string();
    let proxy_dl1 = proxy.clone();
    let proxy_dl2 = proxy.clone();
    let mut builder = WebViewBuilder::new()
        .with_bounds(Rect {
            position: PhysicalPosition::new(SIDEBAR_W as f64, (TOOLBAR_H + TABSTRIP_H) as f64)
                .into(),
            size: PhysicalSize::new(
                s.width.saturating_sub(SIDEBAR_W).max(1),
                s.height.saturating_sub(TOOLBAR_H + TABSTRIP_H).max(1),
            )
            .into(),
        })
        .with_initialization_script(init_owned)
        .with_background_color(PAGE_BG)
        .with_transparent(true)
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
            let _ = proxy_dl1.send_event(Msg::Download { name, state: 0 });
            true
        })
        .with_download_completed_handler(move |url, path, ok| {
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
            if ok {
                if let Some(p) = &path {
                    record_download(&name, &p.to_string_lossy(), &url);
                }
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
                                t.url = arg.to_string();
                                t.is_home = false;
                                t.internal.clear();
                                t.title = host_of(arg).unwrap_or_else(|| arg.to_string());
                            }
                            drop(ts);
                            push_tabs(&ch_cl, &tabs_cl);
                            save_session(&tabs_cl);
                            // don't touch the chrome bar while a sheet covers the page
                            if active == id && !sheet_cl.borrow().open {
                                if let Some(c) = &chrome {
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
                    }
                    "title" => {
                        let mut ts = tabs_cl.borrow_mut();
                        if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
                            if !arg.is_empty() {
                                let mut s = arg.chars().take(46).collect::<String>();
                                if arg.chars().count() > 46 {
                                    s.push('…');
                                }
                                t.title = s;
                                record_history(&t.url, arg);
                            }
                        }
                        drop(ts);
                        push_tabs(&ch_cl, &tabs_cl);
                        save_session(&tabs_cl);
                    }
                    // built-in pages navigate their own tab (home page, history
                    // entries, "Open history", ...)
                    "nav" => {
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
                            }
                        }
                        push_tabs(&ch_cl, &tabs_cl);
                        if let Some(c) = &chrome {
                            if tabs_cl.borrow().active == id && !sheet_cl.borrow().open {
                                let _ = c.evaluate_script("window.ferrumUrl && window.ferrumUrl(\"\")");
                            }
                            push_page_mode(c, &tabs_cl, &sheet_cl);
                        }
                    }
                    // Settings page: toggles + clear browsing data
                    "set" => {
                        handle_set(arg);
                        broadcast_setting(&tabs_cl, &sheet_cl, arg);
                    }
                    // History page: remove a single entry
                    "histdel" => remove_history(arg),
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
                        if let Some(c) = chrome {
                            let _ = c.evaluate_script(&format!(
                                "window.ferrumShortcut && window.ferrumShortcut(\"{}\")",
                                json_str(arg)
                            ));
                        }
                    }
                    // Find-in-page result reported by the page's highlighter
                    "findresult" => {
                        if let Some((cnt, idx)) = arg.split_once('|') {
                            if let (Ok(count), Ok(index)) = (cnt.parse::<i32>(), idx.parse::<i32>())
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
                        if let Some((xs, ys)) = arg.split_once(',') {
                            if let (Ok(px), Ok(py)) = (xs.parse::<f64>(), ys.parse::<f64>()) {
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
                    }
                    "pointer" => {
                        if let Some((xs, ys)) = arg.split_once(',') {
                            if let (Ok(px), Ok(py)) = (xs.parse::<f64>(), ys.parse::<f64>()) {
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
                    }
                    // update popup: "query" = should it show now? "seen" = remember this version
                    "update" => match arg {
                        "seen" => {
                            if let Some(p) = version_seen_file() {
                                if let Some(parent) = p.parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                }
                                let _ = std::fs::write(p, APP_VERSION);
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
    let view = Rc::new(if internal == "settings" {
        builder
            .with_html(settings_page_html())
            .build_as_child(window)
            .expect("create tab webview")
    } else if internal == "history" {
        builder
            .with_html(history_page_html())
            .build_as_child(window)
            .expect("create tab webview")
    } else if internal == "downloads" {
        builder
            .with_html(downloads_page_html())
            .build_as_child(window)
            .expect("create tab webview")
    } else if start_url.is_empty() {
        builder
            .with_html(include_str!("home.html"))
            .build_as_child(window)
            .expect("create tab webview")
    } else {
        builder
            .with_url(start_url)
            .build_as_child(window)
            .expect("create tab webview")
    });
    // restore this tab's zoom (ghosted tabs come back at their last zoom)
    if (zoom - 1.0).abs() > 0.001 {
        let _ = view.zoom(zoom);
    }
    let mut ts = tabs.borrow_mut();
    if let Some(t) = ts.tabs.iter_mut().find(|t| t.id == id) {
        t.view = Some(view);
    }
}

/// Build (once) the sheet webview that hosts the built-in pages (Settings /
/// History / Downloads). It overlays the content area like a sheet; its IPC
/// goes through the same handlers the built-in pages expect, except
/// navigation: built-in links swap the sheet page, URLs open in the active tab
/// and close the sheet.
fn ensure_sheet_view(
    window: &tao::window::Window,
    tabs: &Shared<TabsState>,
    chrome_slot: &Shared<Option<Rc<WebView>>>,
    sheet: &SharedSheet,
    init: &str,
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
    let view = WebViewBuilder::new()
        .with_bounds(Rect {
            position: PhysicalPosition::new(SIDEBAR_W as f64, (TOOLBAR_H + TABSTRIP_H) as f64)
                .into(),
            size: PhysicalSize::new(cw, chh).into(),
        })
        .with_initialization_script(init.to_string())
        .with_background_color(PAGE_BG)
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
                        broadcast_setting(&tabs_cl, &sheet_cl, arg);
                    }
                    "histdel" => remove_history(arg),
                    "openpanel" => {
                        if let Some(c) = chrome {
                            let _ = c.evaluate_script(
                                "window.ferrumOpenPanel && window.ferrumOpenPanel()",
                            );
                        }
                    }
                    "dlfile" => handle_dlfile(arg),
                    "shortcut" => {
                        if let Some(c) = chrome {
                            let _ = c.evaluate_script(&format!(
                                "window.ferrumShortcut && window.ferrumShortcut(\"{}\")",
                                json_str(arg)
                            ));
                        }
                    }
                    "findresult" => {
                        if let Some((cnt, idx)) = arg.split_once('|') {
                            if let (Ok(count), Ok(index)) = (cnt.parse::<i32>(), idx.parse::<i32>())
                            {
                                if let Some(c) = chrome {
                                    let _ = c.evaluate_script(&format!(
                                        "window.ferrumFindResult && window.ferrumFindResult({}, {})",
                                        count, index
                                    ));
                                }
                            }
                        }
                    }
                    "sheet" => {
                        if arg == "close" {
                            let _ = proxy_sh.send_event(Msg::Sheet("close".to_string()));
                        }
                    }
                    // Esc in a sheet page → shell decides (find → panel → sheet)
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
    let _ = view.set_visible(false);
    sheet.borrow_mut().view = Some(view.clone());
    Some(view)
}

/// Resize tabs, keep only the visible one showing, sync address bar + strip.
/// While a built-in sheet (Settings / History / Downloads) is open it covers
/// the content area and the active tab's page is hidden behind it — the tabs
/// themselves are untouched.
fn layout_tabs(
    tabs: &Shared<TabsState>,
    chrome: &Rc<WebView>,
    w: u32,
    h: u32,
    panel: bool,
    sheet: &SharedSheet,
) {
    let (cw, chh) = content_size(w, h, panel);
    {
        let ts = tabs.borrow();
        let sh = sheet.borrow();
        let content_visible = !ts.modal_open && !sh.open;
        for t in &ts.tabs {
            if let Some(v) = &t.view {
                let _ = v.set_bounds(Rect {
                    position: PhysicalPosition::new(
                        SIDEBAR_W as f64,
                        (TOOLBAR_H + TABSTRIP_H) as f64,
                    )
                    .into(),
                    size: PhysicalSize::new(cw, chh).into(),
                });
                let _ = v.set_visible(t.id == ts.active && content_visible);
            }
        }
        if let Some(sv) = &sh.view {
            let _ = sv.set_bounds(Rect {
                position: PhysicalPosition::new(
                    SIDEBAR_W as f64,
                    (TOOLBAR_H + TABSTRIP_H) as f64,
                )
                .into(),
                size: PhysicalSize::new(cw, chh).into(),
            });
            let _ = sv.set_visible(sh.open && !ts.modal_open);
        }
        if sh.open {
            // built-in page sheet: blank address bar / no star / no zoom chip
            let _ = chrome.evaluate_script("window.ferrumMeta && window.ferrumMeta(\"\", 1.0, false)");
        } else if let Some(active) = ts.tabs.iter().find(|t| t.id == ts.active) {
            // one evaluate keeps the chrome layer in sync: address bar, zoom
            // chip and bookmark star state
            let _ = chrome.evaluate_script(&format!(
                "window.ferrumMeta && window.ferrumMeta(\"{}\", {:.2}, {})",
                js_str(&active.url),
                active.zoom,
                is_bookmarked(&active.url)
            ));
        }
        // light up the opener button + address-bar hint for the open sheet
        let sheet_kind: &str = if sh.open { sh.kind.as_str() } else { "" };
        let _ = chrome.evaluate_script(&format!(
            "window.ferrumSheet && window.ferrumSheet(\"{}\")",
            json_str(sheet_kind)
        ));
    }
    push_page_mode(chrome, tabs, sheet);
    push_tabs_slot(chrome, tabs);
    save_session(tabs);
}

/// Tell the chrome layer what kind of page is visible. The WebGL shader only
/// runs on the Home page; every other page / built-in sheet gets a near-free
/// CSS ambient instead of a 60 fps full-window shader behind it.
fn push_page_mode(chrome: &WebView, tabs: &Shared<TabsState>, sheet: &SharedSheet) {
    let kind: &str = {
        let sh = sheet.borrow();
        if sh.open {
            match sh.kind.as_str() {
                "settings" => "settings",
                "history" => "history",
                "downloads" => "downloads",
                _ => "web",
            }
        } else {
            drop(sh);
            let ts = tabs.borrow();
            let active = ts.tabs.iter().find(|t| t.id == ts.active);
            match active.map(|t| t.internal.as_str()).unwrap_or("home") {
                "home" => "home",
                _ => "web",
            }
        }
    };
    let _ = chrome.evaluate_script(&format!(
        "window.ferrumPage && window.ferrumPage(\"{}\")",
        kind
    ));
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
    let ts = tabs.borrow();
    let arr: Vec<String> = ts
        .tabs
        .iter()
        .map(|t| {
            format!(
                "{{\"id\":{},\"title\":\"{}\",\"active\":{},\"url\":\"{}\"}}",
                t.id,
                json_str(&t.title),
                t.id == ts.active,
                json_str(&t.url)
            )
        })
        .collect();
    let _ = chrome.evaluate_script(&format!(
        "window.ferrumTabs && window.ferrumTabs([{}])",
        arr.join(",")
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
                t.title = match arg {
                    "home" => "Home",
                    "history" => "History",
                    "settings" => "Settings",
                    "downloads" => "Downloads",
                    _ => "",
                }
                .to_string();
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
        match internal.as_str() {
            "home" => {
                let _ = v.load_html(include_str!("home.html"));
            }
            "history" => {
                let _ = v.load_html(&history_page_html());
            }
            "settings" => {
                let _ = v.load_html(&settings_page_html());
            }
            "downloads" => {
                let _ = v.load_html(&downloads_page_html());
            }
            _ => {
                let _ = v.evaluate_script("location.reload()");
            }
        }
        if let Some(c) = chrome {
            let _ =
                c.evaluate_script("window.ferrumProgress && window.ferrumProgress(true)");
        }
    }
}

// --- helpers ---------------------------------------------------------

fn do_nav(view: &WebView, arg: &str, chrome: Option<&WebView>) {
    if arg == "home" {
        let _ = view.load_html(include_str!("home.html"));
        if let Some(c) = chrome {
            let _ = c.evaluate_script("window.ferrumUrl && window.ferrumUrl(\"\")");
        }
    } else if arg == "history" {
        let _ = view.load_html(&history_page_html());
        if let Some(c) = chrome {
            let _ = c.evaluate_script("window.ferrumUrl && window.ferrumUrl(\"\")");
        }
    } else if arg == "settings" {
        let _ = view.load_html(&settings_page_html());
        if let Some(c) = chrome {
            let _ = c.evaluate_script("window.ferrumUrl && window.ferrumUrl(\"\")");
        }
    } else if arg == "downloads" {
        let _ = view.load_html(&downloads_page_html());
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

/// "https://www.youtube.com/watch?v=x" -> "youtube.com"
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

fn js_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str(" "),
            '\r' => {}
            _ => {
                if (c as u32) < 128 || c.is_alphanumeric() {
                    out.push(c);
                } else {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                }
            }
        }
    }
    out
}

fn normalize_input(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return "https://www.google.com".to_string();
    }
    let looks_like_url = !s.contains(' ') && (s.contains('.') || s.contains(':'));
    if looks_like_url {
        if s.starts_with("http://") || s.starts_with("https://") {
            s.to_string()
        } else {
            format!("https://{}", s)
        }
    } else {
        let q: String = s
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "._-".contains(c) {
                    c.to_string()
                } else {
                    format!("%{:02X}", c as u32)
                }
            })
            .collect();
        match SEARCH_ENGINE.load(std::sync::atomic::Ordering::Relaxed) {
            1 => format!("https://duckduckgo.com/?q={}", q),
            2 => format!("https://www.bing.com/search?q={}", q),
            _ => format!("https://www.google.com/search?q={}", q),
        }
    }
}

// ---- session restore (%APPDATA%\ferrum\session.tsv: active \t url \t title) ----

fn session_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA")
        .ok()
        .map(|d| std::path::PathBuf::from(d).join("ferrum").join("session.tsv"))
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
        for t in ts.tabs.iter().take(30) {
            if t.url.is_empty() && t.internal != "home" {
                continue;
            }
            out.push_str(if t.id == ts.active { "1\t" } else { "0\t" });
            out.push_str(&clean_tsv(&t.url));
            out.push('\t');
            out.push_str(&clean_tsv(&t.title));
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
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, out);
    }
}

/// First tab at startup: restore the last session's tabs as ghost tabs (only the
/// saved active tab gets a webview), or a fresh Home tab when there is none.
fn restore_session_or_home(tabs: &Shared<TabsState>) -> u64 {
    if SETTING_SESSION.load(std::sync::atomic::Ordering::Relaxed) {
        if let Some(p) = session_file() {
            if let Ok(t) = std::fs::read_to_string(p) {
                let mut ids: Vec<(u64, bool)> = Vec::new();
                for line in t.lines().take(30) {
                    let mut it = line.splitn(3, '\t');
                    let act = it.next().unwrap_or("0") == "1";
                    let url = it.next().unwrap_or("");
                    let title = it.next().unwrap_or("");
                    let id = new_ghost_tab(tabs, if url.is_empty() { None } else { Some(url) });
                    if !title.is_empty() {
                        if let Some(tab) = tabs.borrow_mut().tabs.iter_mut().find(|x| x.id == id) {
                            tab.title = title.to_string();
                        }
                    }
                    ids.push((id, act));
                }
                if !ids.is_empty() {
                    let active = ids
                        .iter()
                        .find(|(_, a)| *a)
                        .map(|(id, _)| *id)
                        .unwrap_or(ids[0].0);
                    tabs.borrow_mut().active = active;
                    return active;
                }
            }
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
            let ws_path: Vec<u16> = "\\Process(*)\\Working Set - Private\0".encode_utf16().collect();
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
                if let Some(pid) = pid_of.get(&name) {
                    if pids.contains(pid) {
                        total += v.max(0.0) as u64;
                    }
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

unsafe fn read_pdh_array(
    counter: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
) -> Option<Vec<(String, f64)>> {
    use windows_sys::Win32::System::Performance::*;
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
    let mut buf: Vec<u64> = vec![0u64; (size as usize + 7) / 8];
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

/// Drop every tree process's working set, measuring each process right
/// after its own trim so faulted-back pages don't hide the result.
/// (EmptyWorkingSet silently fails without PROCESS_QUERY_INFORMATION
/// alongside PROCESS_SET_QUOTA — verified live: 0/8 vs 8/8 processes.)
fn trim_tree() -> u64 {
    let pids = tree_pids();
    let mut freed: u64 = 0;
    for &pid in &pids {
        let h = unsafe {
            OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA,
                0,
                pid,
            )
        };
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
        info.ControlFlags = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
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
        if p.exists() {
            let _ = std::fs::remove_dir_all(&p);
        }
    }
}

/// True when our top-level window is the OS foreground window.
fn is_foreground(hwnd: isize) -> bool {
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize == hwnd
    }
}

// ---- version + update popup -------------------------------------------

const APP_VERSION: &str = "0.3.2";

/// Every update ever shipped — the popup lists all of them (old + new).
const UPDATES: &[(&str, &[&str])] = &[
    (
        "0.0.1",
        &[
            "Ghost tabs — background tabs cost no RAM until viewed",
            "Fe Control — live CPU / RAM, Trim RAM, CPU limit & RAM ceiling (Windows-enforced)",
            "Reactive shader background with click ripples",
            "Frameless glass window, animated oxide edge, transparent sidebar",
            "Dark Google results and dark scrollbars everywhere",
            "Home search bar with site tiles",
        ],
    ),
    (
        "0.0.2",
        &[
            "RAM meter matches Task Manager (private working set)",
            "Lower CPU — shader 30 fps, ~8 fps idle, pauses when unfocused",
            "Shader reacts to button presses",
            "Update popup is a real centered dialog, shown once per update with full history",
            "App icon in the taskbar",
            "Search bar back to its clean look",
            "Tagline: a browser built in rust",
        ],
    ),
    (
        "0.1.0",
        &[
            "First public release — source and downloads on GitHub",
            "Password vault — imports Chrome's exported passwords, DPAPI-encrypted, autofill on sign-in pages",
            "History page — your Chrome history imported, grouped by day with search",
            "Settings page — autofill/history switches, clear browsing data",
            "Shader runs only on the Home page — zero GPU on YouTube and other sites, a cheap CSS ambient takes over elsewhere",
            "Disk-saver — WebView2 caches cleared at startup, disk cache capped at 50 MB",
        ],
    ),
    (
        "0.2.0",
        &[
            "Settings, History and Downloads open as a sheet over the page — not a tab. Your tabs stay exactly where they are (✕, Esc or Back closes it)",
            "Find in page (Ctrl+F) — highlighted matches, live 3/17 counter, Enter / Shift+Enter stepping",
            "Zoom — Ctrl + / − / 0; a toolbar chip shows the level and every tab keeps its own zoom",
            "Bookmarks — star in the address bar; saved pages show up as a strip on the Home page",
            "Downloads — saved to your Downloads folder with unique names, live toolbar chip and a Downloads page (Open / Show in folder)",
            "Shortcuts work inside pages too — Ctrl+Shift+T reopens closed tabs, Ctrl+T/W/L/R/F, Alt+←/→, F5",
            "History page: per-entry remove, clear browsing data, day filters",
            "UI polish — oxide bloom, sheen cards, glowing switches, custom scrollbars, smooth entrance animations",
            "Much lower CPU — the shader idles on a timer instead of 60 Hz wakeups, no-op blurs removed, off-screen list rows skip work (same look, same fps)",
        ],
    ),
    (
        "0.2.1",
        &[
            "Toolbar refinement — tighter spacing, optical icon sizes, hairline dividers around the bookmark star and the window buttons",
            "Tabs now show a little site tile: a home glyph on Home and a coloured host letter for websites",
            "Bookmark strip refreshes whenever Home comes back — including Back / Forward — so saved pages never look missing",
        ],
    ),
    (
        "0.2.2",
        &[
            "Settings redesign — page title, icon section headers, On / Off labels beside switches, Open downloads and Open GitHub actions, version in the sidebar",
            "Fe Control redesign — glass cards, matching switches, filled sliders with scale labels, a primary Trim RAM button, a close button and a live version label",
            "Toolbar — lock / globe icon in the address bar, a visible new-tab button and round tab close buttons",
        ],
    ),
    (
        "0.2.3",
        &[
            "Fixed: clicking a sidebar section in Settings while a search filter was active did nothing",
            "Esc now closes in order: Find bar → Fe Control panel → Settings / History / Downloads sheet",
            "Fixed plural labels — \"1 file\", \"1 page\" on Downloads and History",
            "Fe Control panel is more compact — more fits without scrolling",
        ],
    ),
    (
        "0.3.0",
        &[
            "Session restore — Ferrum reopens your tabs from last time as ghost tabs, so they cost no RAM until clicked (toggle in Settings → Startup & search)",
            "Search engine choice — Google, DuckDuckGo or Bing for the Home bar and the address bar",
            "F11 — borderless fullscreen over the taskbar (Esc or F11 leaves)",
            "Ctrl+Shift+D — duplicate the current tab",
            "Settings has a new Startup & search section",
        ],
    ),
    (
        "0.3.1",
        &[
            "New Home shader — flowing molten-steel field, drifting embers, lit blueprint grid, warm pointer core + halo, refined double ripples, slow sheen sweep, deeper vignette with dithering (same 8 fps idle / 60 fps interacting)",
        ],
    ),
    (
        "0.3.2",
        &[
            "Settings UI polish — sliding search-engine pill, staggered sidebar entrance, animated no-match state with a Clear search button, floating back-to-top button, 'saved automatically' indicator",
            "Settings shortcuts — press / to jump to the search field (Esc clears the filter first)",
            "Settings performance — scroll-spy does one layout read per frame, no blur pass on the sticky bar, lighter hover repaints",
        ],
    ),
];

fn version_seen_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA")
        .ok()
        .map(|d| std::path::PathBuf::from(d).join("ferrum").join("seen-version.txt"))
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
        for it in *items {
            s.push('"');
            s.push_str(&js_str(it));
            s.push_str("\",");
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
    std::env::var("APPDATA").ok().map(|d| std::path::PathBuf::from(d).join("ferrum").join("settings.txt"))
}

fn load_settings() {
    if let Some(p) = settings_file() {
        if let Ok(t) = std::fs::read_to_string(p) {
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
}

fn save_settings() {
    if let Some(p) = settings_file() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(
            p,
            format!(
                "autofill={}\nhistory={}\nsession={}\nengine={}\n",
                SETTING_AUTOFILL.load(std::sync::atomic::Ordering::Relaxed) as u8,
                SETTING_HISTORY.load(std::sync::atomic::Ordering::Relaxed) as u8,
                SETTING_SESSION.load(std::sync::atomic::Ordering::Relaxed) as u8,
                match SEARCH_ENGINE.load(std::sync::atomic::Ordering::Relaxed) {
                    1 => "ddg",
                    2 => "bing",
                    _ => "google",
                }
            ),
        );
    }
}

// ---- browsing history (%APPDATA%\ferrum\history.tsv: unix \t title \t url) ----

fn history_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA").ok().map(|d| std::path::PathBuf::from(d).join("ferrum").join("history.tsv"))
}

fn clean_tsv(s: &str) -> String {
    s.replace('\t', " ").replace('\n', " ").replace('\r', " ")
}

static LAST_HISTORY_URL: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Records one visit (deduped: only when the URL changes).
fn record_history(url: &str, title: &str) {
    if !SETTING_HISTORY.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return;
    }
    {
        let mut last = LAST_HISTORY_URL.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_deref() == Some(url) {
            return;
        }
        *last = Some(url.to_string());
    }
    if let Some(p) = history_file() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            use std::io::Write;
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "{}\t{}\t{}", ts, clean_tsv(title), clean_tsv(url));
        }
    }
}

/// JSON string escaping for embedding data in a <script> block.
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' | '\t' => out.push(' '),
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
    if let Some(p) = history_file() {
        if let Ok(t) = std::fs::read_to_string(&p) {
            let kept: Vec<&str> = t
                .lines()
                .filter(|l| l.splitn(3, '\t').nth(2) != Some(url))
                .collect();
            let mut out = kept.join("\n");
            if !out.is_empty() {
                out.push('\n');
            }
            let _ = std::fs::write(&p, out);
        }
    }
}

/// Wipe the whole history file.
fn clear_history() {
    if let Some(p) = history_file() {
        let _ = std::fs::write(&p, "");
    }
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

/// Push a setting change into the open Settings sheet (when it is showing) so
/// the Fe Control panel switches and the Settings page can never disagree.
fn broadcast_setting(tabs: &Shared<TabsState>, sheet: &SharedSheet, arg: &str) {
    if let Some((k, v)) = arg.split_once(':') {
        if k == "autofill" || k == "history" || k == "session" {
            let view = {
                let sh = sheet.borrow();
                if sh.open && sh.kind == "settings" && sh.view.is_some() {
                    sh.view.clone()
                } else {
                    drop(sh);
                    let ts = tabs.borrow();
                    let active = ts.active;
                    ts.tabs
                        .iter()
                        .find(|t| t.id == active && t.internal == "settings")
                        .and_then(|t| t.view.clone())
                }
            };
            if let Some(view) = view {
                let _ = view.evaluate_script(&format!(
                    "window.ferrumApplySetting && window.ferrumApplySetting(\"{}\", {})",
                    k,
                    v == "1"
                ));
            }
        }
    }
}

/// Downloads sheet: open a file / reveal it in Explorer / clear the list.
fn handle_dlfile(arg: &str) {
    if arg == "clear" {
        if let Some(p) = downloads_file() {
            let _ = std::fs::write(p, "");
        }
    } else if let Some((what, path)) = arg.split_once('\t') {
        let p = std::path::PathBuf::from(path);
        // only files inside the user's Downloads folder
        if p.starts_with(downloads_dir()) && p.exists() {
            if what == "open" {
                open_path(&p);
            } else {
                reveal_path(&p);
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

/// The built-in History page: entries are embedded as JSON (newest first,
/// one row per URL) and grouped, searched and filtered in-page.
fn history_page_html() -> String {
    let mut entries: Vec<(i64, String, String)> = Vec::new();
    if let Some(p) = history_file() {
        if let Ok(t) = std::fs::read_to_string(p) {
            for line in t.lines() {
                let mut it = line.splitn(3, '\t');
                let ts = it.next().unwrap_or("0").parse::<i64>().unwrap_or(0);
                let title = it.next().unwrap_or("").to_string();
                let url = it.next().unwrap_or("").to_string();
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    continue;
                }
                entries.push((ts, title, url));
            }
        }
    }
    // newest first, newest visit wins for duplicate URLs
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen = std::collections::HashSet::new();
    let mut data = String::from("[");
    let mut n = 0usize;
    for (ts, title, url) in entries {
        if !seen.insert(url.clone()) {
            continue;
        }
        if n >= 500 {
            break;
        }
        if n > 0 {
            data.push(',');
        }
        let shown = if title.is_empty() { url.as_str() } else { title.as_str() };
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
    include_str!("history.html")
        .replace("{{DATA}}", &data)
        .replace("{{COUNT}}", &n.to_string())
}

// ---- bookmarks (%APPDATA%\ferrum\bookmarks.tsv: url \t title) ----

static BOOKMARKS: std::sync::OnceLock<std::sync::Mutex<Vec<(String, String)>>> =
    std::sync::OnceLock::new();

fn bookmarks_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA")
        .ok()
        .map(|d| std::path::PathBuf::from(d).join("ferrum").join("bookmarks.tsv"))
}

fn bookmarks() -> &'static std::sync::Mutex<Vec<(String, String)>> {
    BOOKMARKS.get_or_init(|| {
        let mut v = Vec::new();
        if let Some(p) = bookmarks_file() {
            if let Ok(t) = std::fs::read_to_string(p) {
                for line in t.lines() {
                    let mut it = line.splitn(2, '\t');
                    let url = it.next().unwrap_or("").to_string();
                    let title = it.next().unwrap_or("").to_string();
                    if url.starts_with("http://") || url.starts_with("https://") {
                        v.push((url, title));
                    }
                }
            }
        }
        std::sync::Mutex::new(v)
    })
}

fn save_bookmarks(v: &[(String, String)]) {
    if let Some(p) = bookmarks_file() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut out = String::new();
        for (u, t) in v {
            out.push_str(&clean_tsv(u));
            out.push('\t');
            out.push_str(&clean_tsv(t));
            out.push('\n');
        }
        let _ = std::fs::write(p, out);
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

/// url -> final file name while a download is in flight.
fn dl_active() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static MAP: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, String>>,
    > = std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn downloads_file() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA")
        .ok()
        .map(|d| std::path::PathBuf::from(d).join("ferrum").join("downloads.tsv"))
}

fn record_download(name: &str, path: &str, url: &str) {
    if let Some(p) = downloads_file() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            use std::io::Write;
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(
                f,
                "{}\t{}\t{}\t{}",
                ts,
                clean_tsv(name),
                clean_tsv(path),
                clean_tsv(url)
            );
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
    let _ = std::process::Command::new("explorer")
        .raw_arg(format!("/select,\"{}\"", p.display()))
        .spawn();
}

/// The built-in Downloads page: files downloaded with Ferrum, newest first.
fn downloads_page_html() -> String {
    let mut entries: Vec<(i64, String, String, String)> = Vec::new();
    if let Some(p) = downloads_file() {
        if let Ok(t) = std::fs::read_to_string(p) {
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
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};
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
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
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
    if let Some(path) = vault_file() {
        if let Ok(enc) = std::fs::read(&path) {
            if let Some(dec) = dpapi_decrypt(&enc) {
                if let Ok(text) = String::from_utf8(dec) {
                    let creds = parse_vault(&text);
                    if !creds.is_empty() {
                        return creds;
                    }
                }
            }
        }
    }
    // first run: import Chrome's exported "Chrome Passwords.csv"
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let h = std::path::PathBuf::from(home);
    let cands = [
        h.join("OneDrive").join("Documents").join("Chrome Passwords.csv"),
        h.join("Documents").join("Chrome Passwords.csv"),
        h.join("Downloads").join("Chrome Passwords.csv"),
    ];
    for c in &cands {
        if c.exists() {
            if let Ok(text) = std::fs::read_to_string(c) {
                let creds = import_chrome_csv(&text);
                if !creds.is_empty() {
                    save_vault(&creds);
                    return creds;
                }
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
    let rest = u
        .strip_prefix("https://")
        .or_else(|| u.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?.trim();
    let host = host.strip_prefix("www.").unwrap_or(host).to_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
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
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let text = serialize_vault(creds);
        if let Some(enc) = dpapi_encrypt(text.as_bytes()) {
            let _ = std::fs::write(path, enc);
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
    for c in vault() {
        if c.host == h
            || h.ends_with(&format!(".{}", c.host))
            || c.host.ends_with(&format!(".{}", h))
        {
            return Some((c.user.clone(), c.pass.clone()));
        }
    }
    None
}

fn init_script() -> String {
    r#"
(function () {
  function post(m) {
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

  // Built-in Ferrum pages (Home / Settings / History / Downloads) are
  // self-contained documents (about:blank) that ship their own CSS + IPC; the
  // website hooks below (title watching, dark-page CSS, autofill, YouTube
  // tweaks) are only for real http(s) sites. Bail out early — zero extra work.
  if (location.protocol !== 'http:' && location.protocol !== 'https:') return;
  function report() {
    var u = (location.protocol === 'http:' || location.protocol === 'https:')
      ? location.href : '';
    post('url|' + u);
    try { post('title|' + document.title); } catch (e) {}
  }

  window.addEventListener('load', report);
  window.addEventListener('popstate', report);
  var hs = history.pushState;
  history.pushState = function () { hs.apply(history, arguments); report(); };
  var rs = history.replaceState;
  history.replaceState = function () { rs.apply(history, arguments); report(); };
  var t = document.querySelector.bind(document);
  function watchTitle() {
    var el = t('title');
    if (!el) return;
    new MutationObserver(function () {
      try { post('title|' + document.title); } catch (e) {}
    }).observe(el, { childList: true, characterData: true, subtree: true });
  }
  watchTitle();
  setTimeout(watchTitle, 1500);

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
    window.__feDip = function () {
      var h = document.documentElement;
      h.style.transition = 'none'; h.style.opacity = '0';
      void h.offsetWidth;
      h.style.transition = 'opacity .35s ease'; h.style.opacity = '1';
    };
    document.documentElement.classList.add('fe-init');
    (document.head || document.documentElement).appendChild(feStyle);
    window.addEventListener('load', function () {
      requestAnimationFrame(function () {
        document.documentElement.classList.remove('fe-init');
      });
    });
  }

  // Ferrum theme touches on every page: dark scrollbars + oxide selection
  var fc = document.createElement('style');
  fc.textContent = [
    '::-webkit-scrollbar{width:11px;height:11px}',
    '::-webkit-scrollbar-track{background:#14171b}',
    '::-webkit-scrollbar-thumb{background:#2a3038;border-radius:6px;border:2px solid #14171b}',
    '::-webkit-scrollbar-thumb:hover{background:#c96b4a}',
    '::-webkit-scrollbar-corner{background:transparent;width:0;height:0}',
    '::-webkit-scrollbar-button{display:none}',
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
    var asked = false;
    function check() {
      if (asked) return;
      var pw = document.querySelector('input[type=password]');
      if (!pw || pw.value) return;
      asked = true;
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
    new MutationObserver(check).observe(document.documentElement, { childList: true, subtree: true });
  })();
})();
"#
    .to_string()
}

// windows-sys imports (raw FFI)
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
    TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject,
    JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectCpuRateControlInformation, JobObjectExtendedLimitInformation,
    JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
    JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
};
