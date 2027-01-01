//! Release notes shown by the What's-new dialog. Oldest first; the last entry
//! is the release highlighted as "latest".
//!
//! Each change is (icon, title, body). The icon is a key into the ICONS table
//! in home.html (bolt / ghost / flame / ...), so the dialog can draw a real
//! glyph per change instead of a wall of text.

/// One changelog change: (icon key shown beside it, headline, detail text).
type Change = (&'static str, &'static str, &'static str);

/// One release: (version, changes).
type Release = (&'static str, &'static [Change]);

pub(crate) const UPDATES: &[Release] = &[
    (
        "0.0.1",
        &[
            ("ghost", "Ghost tabs", "Background tabs cost no RAM until viewed"),
            (
                "gauge",
                "Fe Control",
                "Live CPU / RAM, Trim RAM, CPU limit & RAM ceiling (Windows-enforced)",
            ),
            (
                "flame",
                "Reactive shader background",
                "Follows the pointer with click ripples",
            ),
            (
                "window",
                "Frameless glass window",
                "Animated oxide edge, transparent sidebar",
            ),
            (
                "palette",
                "Dark by default",
                "Dark Google results and dark scrollbars everywhere",
            ),
            ("home", "Home page", "Search bar with site tiles"),
        ],
    ),
    (
        "0.0.2",
        &[
            ("gauge", "RAM meter", "Matches Task Manager (private working set)"),
            (
                "bolt",
                "Lower CPU",
                "Shader 30 fps, ~8 fps idle, pauses when unfocused",
            ),
            ("flame", "Button glow", "Shader reacts to button presses"),
            (
                "spark",
                "Update popup",
                "A real centered dialog, shown once per update with full history",
            ),
            ("window", "App icon", "App icon in the taskbar"),
            ("search", "Search bar", "Back to its clean look"),
            ("spark", "Tagline", "a browser built in rust"),
        ],
    ),
    (
        "0.1.0",
        &[
            ("spark", "First public release", "Source and downloads on GitHub"),
            (
                "lock",
                "Password vault",
                "Imports Chrome's exported passwords, DPAPI-encrypted, autofill on sign-in pages",
            ),
            (
                "clock",
                "History page",
                "Your Chrome history imported, grouped by day with search",
            ),
            (
                "gear",
                "Settings page",
                "Autofill/history switches, clear browsing data",
            ),
            (
                "flame",
                "Shader runs only on the Home page",
                "Zero GPU on YouTube and other sites, a cheap CSS ambient takes over elsewhere",
            ),
            (
                "bolt",
                "Disk-saver",
                "WebView2 caches cleared at startup, disk cache capped at 50 MB",
            ),
        ],
    ),
    (
        "0.2.0",
        &[
            (
                "window",
                "Built-in pages",
                "Settings, History and Downloads open as a sheet over the page — not a tab. Your tabs stay exactly where they are (✕, Esc or Back closes it)",
            ),
            (
                "search",
                "Find in page (Ctrl+F)",
                "Highlighted matches, live 3/17 counter, Enter / Shift+Enter stepping",
            ),
            (
                "zoom",
                "Zoom",
                "Ctrl + / − / 0; a toolbar chip shows the level and every tab keeps its own zoom",
            ),
            (
                "star",
                "Bookmarks",
                "Star in the address bar; saved pages show up as a strip on the Home page",
            ),
            (
                "download",
                "Downloads",
                "Saved to your Downloads folder with unique names, live toolbar chip and a Downloads page (Open / Show in folder)",
            ),
            (
                "keyboard",
                "Shortcuts work inside pages too",
                "Ctrl+Shift+T reopens closed tabs, Ctrl+T/W/L/R/F, Alt+←/→, F5",
            ),
            (
                "clock",
                "History page",
                "Per-entry remove, clear browsing data, day filters",
            ),
            (
                "palette",
                "UI polish",
                "Oxide bloom, sheen cards, glowing switches, custom scrollbars, smooth entrance animations",
            ),
            (
                "bolt",
                "Much lower CPU",
                "The shader idles on a timer instead of 60 Hz wakeups, no-op blurs removed, off-screen list rows skip work (same look, same fps)",
            ),
        ],
    ),
    (
        "0.2.1",
        &[
            (
                "palette",
                "Toolbar refinement",
                "Tighter spacing, optical icon sizes, hairline dividers around the bookmark star and the window buttons",
            ),
            (
                "tabs",
                "Tab site tiles",
                "Tabs now show a little site tile: a home glyph on Home and a coloured host letter for websites",
            ),
            (
                "star",
                "Bookmark strip refresh",
                "Refreshes whenever Home comes back — including Back / Forward — so saved pages never look missing",
            ),
        ],
    ),
    (
        "0.2.2",
        &[
            (
                "gear",
                "Settings redesign",
                "Page title, icon section headers, On / Off labels beside switches, Open downloads and Open GitHub actions, version in the sidebar",
            ),
            (
                "gauge",
                "Fe Control redesign",
                "Glass cards, matching switches, filled sliders with scale labels, a primary Trim RAM button, a close button and a live version label",
            ),
            (
                "palette",
                "Toolbar",
                "Lock / globe icon in the address bar, a visible new-tab button and round tab close buttons",
            ),
        ],
    ),
    (
        "0.2.3",
        &[
            (
                "bug",
                "Settings search fix",
                "Fixed: clicking a sidebar section in Settings while a search filter was active did nothing",
            ),
            (
                "keyboard",
                "Esc order",
                "Esc now closes in order: Find bar → Fe Control panel → Settings / History / Downloads sheet",
            ),
            (
                "bug",
                "Plural labels",
                "Fixed plural labels — \"1 file\", \"1 page\" on Downloads and History",
            ),
            (
                "gauge",
                "Fe Control panel is more compact",
                "More fits without scrolling",
            ),
        ],
    ),
    (
        "0.3.0",
        &[
            (
                "clock",
                "Session restore",
                "Ferrum reopens your tabs from last time as ghost tabs, so they cost no RAM until clicked (toggle in Settings → Startup & search)",
            ),
            (
                "search",
                "Search engine choice",
                "Google, DuckDuckGo or Bing for the Home bar and the address bar",
            ),
            (
                "window",
                "F11",
                "Borderless fullscreen over the taskbar (Esc or F11 leaves)",
            ),
            ("keyboard", "Ctrl+Shift+D", "Duplicate the current tab"),
            ("gear", "Settings", "New Startup & search section"),
        ],
    ),
    (
        "0.3.1",
        &[(
            "flame",
            "New Home shader",
            "Flowing molten-steel field, drifting embers, lit blueprint grid, warm pointer core + halo, refined double ripples, slow sheen sweep, deeper vignette with dithering (same 8 fps idle / 60 fps interacting)",
        )],
    ),
    (
        "0.3.3",
        &[
            (
                "tabs",
                "Built-in pages are real tabs",
                "Settings, History and Downloads now have their own icon in the tab strip — opening one never replaces the page you are on (Home stays put), and clicking the toolbar button again focuses the existing tab instead of piling up duplicates",
            ),
            (
                "tabs",
                "Built-in tabs behave like any other tab",
                "They are saved in session restore, work with Ctrl+Shift+T / Ctrl+Shift+D, and links inside Settings (Open history / Open downloads) jump to that page's own tab",
            ),
            (
                "palette",
                "Tab strip redesign",
                "With the exact same layout — layered steel surface with a faint oxide glow, pill tabs with hairline borders, soft active gradient with an oxide underline along the bottom edge, refined site tiles, close buttons and + button",
            ),
        ],
    ),
    (
        "0.3.4",
        &[
            (
                "spark",
                "YouTube-style motion",
                "Quick press-in with a springy release on every button, plus Material touch ripples on toolbar buttons, tabs, Fe Control controls, Home tiles, bookmarks and built-in page buttons",
            ),
            (
                "tabs",
                "Tabs",
                "The oxide indicator now slides in and out like a YouTube tab underline, closing tabs shrink away instead of vanishing, tile icons pop on activation, + rotates with a spring",
            ),
            (
                "gauge",
                "Fe Control & switches",
                "Decelerating panel slide, Material switch knobs that stretch toward the far side while pressed, springier sliders, gauges and download chips",
            ),
            (
                "home",
                "Home",
                "Tiles lift with a spring and squish on press, the search bar focus ring eases in and its icon pops, the bookmark star bounces when a page is saved, the what's-new dialog springs open, and the update list has a dark thin scrollbar",
            ),
        ],
    ),
    (
        "0.3.6",
        &[
            (
                "spark",
                "What's-new dialog rebuilt for reading",
                "The newest version is now front and centre, with a numbered headline for every change instead of one wall of text; older versions fold into expandable 'Earlier releases' rows that show how many changes each one brought. Same wording, much easier to scan",
            ),
            (
                "spark",
                "Clear dismissal",
                "A primary 'Got it' button closes the dialog — so do ✕, Esc and clicking the backdrop — and marks the version as seen",
            ),
            (
                "bug",
                "Changelog fix",
                "Restored a garbled line in the v0.2.3 notes (the plural labels fix on Downloads and History)",
            ),
        ],
    ),
    (
        "0.3.7",
        &[
            (
                "window",
                "Confirm dialogs join the family",
                "The CPU-limit warning is now a proper Ferrum dialog: gauge icon, 'CPU limit' label, springy entrance, ripple buttons and a primary 'Continue anyway' — Esc and clicking the backdrop cancel it",
            ),
            (
                "tabs",
                "Rail knows where you are",
                "The YouTube / Twitch / Discord / Roblox / Reddit shortcuts on the left rail stay lit while the active tab is on that site (subdomains included)",
            ),
            (
                "bug",
                "Smaller fixes",
                "Fe cell no longer runs a pointless blur pass over the corner, the + button is opaque so scrolling tabs never bleed through it, every search and address field gets an oxide caret, one scrollbar style across all pages, and dead version-popup CSS is gone",
            ),
        ],
    ),
    (
        "0.3.8",
        &[
            (
                "spark",
                "Hover micro-motions everywhere",
                "Toolbar icons lean toward what they do on hover (back and forward nudge, reload and window close turn, home and gauge tilt), the Fe cell symbol pops, Trim RAM lifts, the Home search bar floats up on hover and focus, and the update dialog's chevrons nudge",
            ),
            (
                "palette",
                "History & Downloads hover polish",
                "Hovering a row in History or Downloads grows an oxide accent bar from the middle of the row, scales the favicon / file-type tile slightly, and slides in the remove / Folder buttons instead of fading them in; sidebar icons nudge like in Settings and row subtext brightens",
            ),
            (
                "gift",
                "Small extras",
                "Download chip text slides in when a download starts or finishes, bookmark remove buttons and the search magnifier pop on hover, and everything uses the spring / decelerate curves",
            ),
        ],
    ),
    (
        "0.3.9",
        &[
            (
                "bug",
                "Bug hunt: navigation & search",
                "Non-ASCII searches (café, 中文, emoji) now percent-encode as UTF-8 instead of broken %XXXX codes, astral characters survive the URL / password bridge intact (surrogate pairs instead of garbled escapes), and an empty submit opens the search engine you actually picked instead of always Google",
            ),
            (
                "bug",
                "Bug hunt: address bar & session",
                "Esc or clicking away from a half-typed address now puts the current URL back like Chrome does, and toggling 'Reopen tabs when Ferrum starts' off and back on writes the session file again instead of silently waiting for the next navigation",
            ),
            (
                "lock",
                "Bug hunt: privacy & robustness",
                "Password autofill only matches the exact host or a parent domain (never the reverse), Open / Show in folder canonicalizes paths so nothing outside Downloads can be reached, host parsing strips ports and user:info, and the app no longer panics if the engine refuses to create a tab view",
            ),
            (
                "code",
                "Code health",
                "History is logged once per navigation per tab instead of on every title change (no more duplicate rows caused by other tabs), internal page loading is de-duplicated into one helper, dead code (TabHome, unused focus atomics, dead CSS, unused page hook) is gone, unit tests cover the tricky string helpers, and the build compiles with zero warnings",
            ),
        ],
    ),
    (
        "0.4.0",
        &[
            (
                "spark",
                "Changelog is always one click away",
                "Settings → About Ferrum has a new 'View changes' button: it jumps to Home and pops the full What's-new dialog (latest release plus every older one) so the version notes can be reread any time after the first-run popup is dismissed",
            ),
            (
                "search",
                "History search catches up with Settings",
                "Press / anywhere on the History page to jump to the search box (with the matching key hint in the field), and Esc clears the filter first before it falls through to closing the find bar or Fe Control panel",
            ),
            (
                "gift",
                "Small polish",
                "Oxide text selection on Home too, and the new About row matches the rest of the Settings cards",
            ),
        ],
    ),
    (
        "0.4.1",
        &[(
            "tabs",
            "Page titles reach the tab right away",
            "The title watcher used to attach to the existing <title> element before the page had parsed it and only retried after 1.5 seconds — any title change before then (and any swap of the title node) was silently missed, so tabs could stay stuck on the hostname. Tabs now follow the real page title from the first moment, through SPA routes, counters and late title swaps, via a cheap 500 ms title check",
        )],
    ),
    (
        "0.4.2",
        &[
            (
                "keyboard",
                "Ctrl+Tab switches tabs",
                "Ctrl+Tab jumps to the next tab and Ctrl+Shift+Tab to the previous one, wrapping around at both ends — works from the browser chrome and while a page has keyboard focus",
            ),
            (
                "keyboard",
                "Home gets the same keyboard manners as Settings and History",
                "Press / anywhere on Home to jump back into the search bar (unless the What's-new dialog is open), and Esc clears typed text in the field",
            ),
            (
                "bug",
                "Tab titles stop flickering on same-URL updates",
                "Reloads and in-page replaceState calls no longer reset a tab's title to the hostname for a moment — it only falls back to the host when the URL actually changes",
            ),
        ],
    ),
    (
        "0.5.0",
        &[
            (
                "window",
                "Built-in pages are a sheet, not tabs",
                "Settings, History and Downloads now open as one overlay sheet over the current page - your tab strip stays untouched (nothing extra to close) and the page underneath is still there. The same button toggles it closed; the new close button, Esc, Back or clicking the active tab return to the page; links between built-in pages swap the sheet and web links open in your current tab",
            ),
            (
                "palette",
                "Unified dark scrollbars",
                "Every scrollbar (Fe Control, the What's-new dialog, Settings / History / Downloads and web pages) now uses one arrow-less floating pill thumb in slate that warms to oxide on hover, on a dark track - classic white tracks and arrow buttons can never show up again, and the dialog keeps a stable gutter so cards don't shift",
            ),
            (
                "bug",
                "Animation & UI bug fixes",
                "Trim RAM no longer vanishes when the mouse leaves it, bookmark chips stop replaying their rise animation on every Home visit, the Settings sidebar highlight no longer flickers during smooth scrolling, the search-engine pill no longer disappears after filtering + resizing, tabs get their press-scale back, clear-confirm buttons disarm after 4 seconds, Enter on a row's remove button no longer also opens the page, ripples honour reduced motion, and the shader idle timer isn't reset every second",
            ),
            (
                "spark",
                "What's-new dialog polish",
                "The version label is bigger and the numbered changes are tighter, and clicking the dimmed backdrop can no longer dismiss the dialog - only the X button, Got it or Esc close it (an outside click just nudges the card)",
            ),
            (
                "palette",
                "Top bars match",
                "The Fe corner, toolbar and tab strip now share one continuous steel gradient - no more lighter band or seam line between the toolbar and the tab strip",
            ),
        ],
    ),
    (
        "0.3.2",
        &[
            (
                "tabs",
                "Drag tabs to reorder them",
                "Drag any tab left or right like Chrome: the tab lifts out of the strip and follows the pointer, the other tabs slide to open a gap at the drop slot, holding near an edge auto-scrolls a crowded strip, and the dropped tab glides into place. The new order is saved (Ctrl+Tab, the strip and the session all follow it); a drag never accidentally switches tabs, the close button never starts a drag, and losing focus cancels cleanly",
            ),
            (
                "window",
                "Fullscreen gets a transition",
                "F11 entering or leaving fullscreen runs a fast sweep along the molten top edge, the Fe corner / toolbar / tab strip / rail settle in, and entering fullscreen pops a short 'Fullscreen - F11 to exit' toast that hides itself after a couple of seconds",
            ),
            (
                "flame",
                "Top-edge sweep refined",
                "The molten edge highlight got a cleaner shape - a soft warm lead-in, bright core and soft trailing falloff, all inside the 2px line with a gentler ease (no glow spilling onto the toolbar); the shader energy breathing now shares the paused animation clock, so resuming is seamless",
            ),
            (
                "bug",
                "Settings click animations fixed",
                "Search-engine buttons and the Folder button in Downloads clip their click ripple inside the button instead of flashing a bright blob across the row, switches in Settings and Fe Control animate their track colour smoothly instead of snapping, and Settings / History / Downloads settle in as one quick whole-page fade so clicking Open history / Open downloads no longer flashes blank and pops in piece by piece",
            ),
            (
                "window",
                "Selected buttons close their page",
                "Click the downloads chip or the Fe/Settings button while its page is already open and it closes back to the page underneath; their tooltips switch to 'Close Downloads' / 'Close settings' and the selected downloads chip gets a hover hint",
            ),
            (
                "spark",
                "Spam-click smoothing",
                "Hammering a button keeps one smooth background pulse (the ripple ring only restarts after its first flash, the glow builds up smoothly), button ripples replace themselves instead of stacking into bright blobs, and the fullscreen pulse plays at most once a second when F11 is spammed",
            ),
            (
                "bolt",
                "Deep performance pass",
                "History builds its list once and filters by visibility (typing in the search box drops from ~43 ms per keystroke to under 1 ms, row removal is instant), the Home shader follows the display refresh with even pacing (72 fps on 144 Hz instead of uneven 48) and resumes exactly where it paused, the memory saver only trims when memory is actually high (tabs and the Settings page stay warm in light sessions), trimming runs off the UI thread, window resizing no longer re-syncs chrome on every pixel, the Fe Control panel blur pass is gone (it was invisible on its 95% opaque background), and startup cache cleanup only clears caches that grew past a cap so heavy sites load faster",
            ),
        ],
    ),
    (
        "0.3.5",
        &[
            (
                "bolt",
                "No more input lag when opening tabs",
                "The real cause of the 'everything takes 3 seconds' feeling was CSS title-bar drag regions: every tab animation made WebView2 recompute them, freezing the window and dropping input for 150-500 ms. Window dragging and double-click maximize are now handled in plain JavaScript, so keys land immediately (Ctrl+T responds in ~15 ms instead of ~450 ms) with every animation kept",
            ),
            (
                "bolt",
                "New tabs open instantly",
                "The + button / Ctrl+T reuses a pre-warmed hidden Home tab instead of building one from scratch: the new tab adopts its ready view in ~7 ms (~40 ms at worst), keeps keyboard focus on the toolbar layer so rapid Ctrl+T never gets stuck, and the spare is quietly replenished in the background once the tab has painted",
            ),
            (
                "bolt",
                "Settings, History & Downloads open instantly",
                "Built-in pages live in one reusable, pre-loaded sheet webview over the page you are on, with warm iframes ready to show: clicking Fe, Settings, History or Downloads no longer swaps the tab underneath or flashes blank, and switching to a ghost tab materializes its page right away",
            ),
            (
                "bolt",
                "One shared engine, faster page loads",
                "Every tab and built-in page now shares a single WebView2 environment instead of booting a separate browser for each view, and startup cache cleanup only clears caches that grew past a cap so heavy sites load faster",
            ),
            (
                "bug",
                "Fullscreen restore fixed, transition reworked",
                "Clicking the maximize/restore button while fullscreen now leaves fullscreen cleanly and returns to the previous windowed or maximized size (the glyph and title match the state), and the F11 transition got a rework with a bigger toast just under the bar",
            ),
            (
                "code",
                "All Rust, top to bottom",
                "The last non-Rust helper (wv2patch) was ported to Rust and is built by build.rs, so the whole repository is Rust",
            ),
            (
                "bug",
                "No more black window on quick relaunch",
                "Opening Ferrum again right after closing it (or while it is already open) used to start a second engine on the same profile while the old one was still flushing its cookies, leaving an empty black window. Ferrum is now single-instance: launching it again brings the open window to the front, or waits a moment for the closing one to finish exiting before starting cleanly",
            ),
            (
                "palette",
                "Settings sidebar motion upgraded",
                "The active pill now glides on a soft spring that keeps its momentum when you hop between sections, stretches a few pixels toward where it is going and settles with a tiny overshoot; clicking a section adds a faint light sweep across the pill and a spring pop on its icon, with a warmer oxide glass tint and a glowing active icon. The scroll spy no longer flickers through sections during a clicked smooth scroll (it unlocks when the scroll actually ends)",
            ),
            (
                "bug",
                "Tab dragging fixed",
                "Dragging a tab no longer pulls the + button a tab-width to the left so it sits on top of other tab titles: the dragged tab's slot is held in place while it floats, the neighbouring tabs slide one slot toward the drop point and the + button, strip scroll position and edge auto-scroll all stay put; a title update arriving mid-drag no longer reshuffles the strip either",
            ),
            (
                "ghost",
                "Ghost tabs & memory saver sleep properly",
                "Background tabs now really turn back into ghosts: after a short grace (5 s while Ferrum is focused, about 2 s once the window is in the background, shorter when the session is heavy) their webview is dropped and the renderer exits, so only the tab you are looking at stays alive. The spare Home tab and the hidden Settings shell also sleep when idle, the Settings shell is created lazily on first open instead of at startup, and the sweep reads the stats thread's totals instead of enumerating processes on the UI thread",
            ),
            (
                "bug",
                "UI bug sweep",
                "Typing right after opening a new tab now lands in the Home search box (the first key used to be swallowed while focus sat on the toolbar); Esc in the address bar only cancels the edit instead of also closing Fe Control or Settings; Ctrl+Tab right after closing a tab skips the fading tab; Ctrl+/ no longer jumps to the search box on Home, Settings or History; History sidebar filters and Downloads rows are keyboard-reachable, the History Clear button hides when empty and the count reads 'N of M shown' while filtered; the Settings memory-saver text matches the new ghosting; mouse clicks on chrome buttons no longer leave focus behind; the What's-new dialog traps Tab; and a tab with a download in flight is never ghosted",
            ),
            (
                "search",
                "Search placeholder matches your engine",
                "Home and the address bar say 'Search DuckDuckGo or type a URL' (or Bing / Google) and update live when you switch engines in Settings",
            ),
            (
                "palette",
                "Built-in pages polish",
                "History and Downloads share the same 26px page titles, opaque no-blur top bar and spacing as Settings; History's sidebar dates are compact ('Wed, Dec 30, 2026') so nothing truncates, with the full date on hover",
            ),
            (
                "gauge",
                "Fe Control polish",
                "Live CPU/RAM charts stretch across the full card from the first seconds, the footer badge and note fit on one line, 'Open history' closes the panel and opens History in the built-in sheet, disabled sliders brighten on hover",
            ),
            (
                "gift",
                "Cleaner empty states",
                "History hides the 'By date' heading when there is nothing, Downloads hides 'Clear list' while the list is empty, and the browser chrome uses the oxide text selection colour everywhere",
            ),
            (
                "keyboard",
                "Tabs from the keyboard",
                "With a tab focused, the arrow keys, Home and End move between tabs, Enter opens one and Delete closes it. Also tidied the wording on empty History and on missing downloads",
            ),
            (
                "bolt",
                "Fast tab spamming",
                "Rapid Ctrl+T / Ctrl+W keeps the tab strip instant: the page behind the surviving tab is built once when the burst settles instead of once per tab. The new-tab button no longer sits on top of tabs when the strip is crowded",
            ),
            (
                "zoom",
                "Calibrated default zoom",
                "Pages render 10% larger by default and that size is the new 100%: no zoom chip at rest, Ctrl+0 returns to it. Ctrl + mouse wheel now zooms too, in the same 10% steps",
            ),
            (
                "spark",
                "What's-new dialog, rebuilt for actually reading it",
                "Every change now has an icon instead of a number, the rows cascade in, oxide sparks fly off the 'latest' tag, long paragraphs clamp to two lines until you click to expand, and Earlier releases are sorted newest-first",
            ),
            (
                "clock",
                "History keeps up to 100,000 pages",
                "History used to silently cap at 500 pages; it now remembers 10,000 by default and Settings → Privacy offers 1k / 10k / 50k / 100k. The History page renders rows in chunks as you scroll, its data is parsed on a worker thread and the file compacts off the UI thread, so even the full 100k opens instantly",
            ),
            (
                "lock",
                "Cookies, properly",
                "Settings → Privacy shows every site that keeps cookies and how many, deletes one site's cookies or all of them, and a 'Clear cookies on exit' toggle signs you out everywhere when Ferrum closes. Closing also got smarter about logins: Ferrum now waits for the cookie database to actually finish writing (and exits as soon as it's quiet) instead of a blind 2.5-second wait",
            ),
        ],
    ),
];
