//! Release notes shown by the What's-new dialog. Oldest first; the last entry
//! is the release highlighted as "latest".
//!
//! Each change is (icon, title, body). The icon is a key into the ICONS table
//! in home.html (bolt / ghost / flame / ...), so the dialog can draw a real
//! glyph per change instead of a wall of text.
//!
//! Style: bodies are ONE short line that says what the user gets — no
//! implementation details, no multi-sentence essays. The dialog has to be
//! scannable in seconds; the full engineering story lives in the git log.

/// One changelog change: (icon key shown beside it, headline, detail text).
type Change = (&'static str, &'static str, &'static str);

/// One release: (version, changes).
type Release = (&'static str, &'static [Change]);

pub(crate) const UPDATES: &[Release] = &[
    (
        "0.0.1",
        &[
            (
                "ghost",
                "Ghost tabs",
                "Background tabs cost no RAM until viewed",
            ),
            (
                "gauge",
                "Fe Control",
                "Live CPU and RAM meters, Trim RAM, real CPU / RAM limits",
            ),
            (
                "flame",
                "Reactive shader background",
                "Follows the pointer, ripples on click",
            ),
            (
                "window",
                "Frameless glass window",
                "Animated oxide edge, transparent sidebar",
            ),
            (
                "palette",
                "Dark by default",
                "Dark Google results, dark scrollbars everywhere",
            ),
            ("home", "Home page", "Search bar with site tiles"),
        ],
    ),
    (
        "0.0.2",
        &[
            ("gauge", "RAM meter", "Matches Task Manager"),
            (
                "bolt",
                "Lower CPU",
                "The shader idles low and pauses when unfocused",
            ),
            (
                "flame",
                "Button glow",
                "The shader reacts to button presses",
            ),
            (
                "spark",
                "Update popup",
                "Shown once per update, with the full history inside",
            ),
            ("window", "App icon", "Ferrum in the taskbar"),
            ("search", "Search bar", "Back to its clean look"),
            ("spark", "Tagline", "a browser built in rust"),
        ],
    ),
    (
        "0.1.0",
        &[
            (
                "spark",
                "First public release",
                "Source and downloads on GitHub",
            ),
            (
                "lock",
                "Password vault",
                "Imports Chrome's passwords and fills them on sign-in pages",
            ),
            (
                "clock",
                "History page",
                "Your Chrome history, grouped by day, searchable",
            ),
            (
                "gear",
                "Settings page",
                "Autofill and history switches, clear browsing data",
            ),
            (
                "flame",
                "Shader only on Home",
                "Zero GPU on every other site",
            ),
            (
                "bolt",
                "Disk-saver",
                "Startup cache cleanup, disk cache capped at 50 MB",
            ),
        ],
    ),
    (
        "0.2.0",
        &[
            (
                "window",
                "Built-in pages",
                "Settings, History and Downloads open as a sheet — your tabs stay put",
            ),
            (
                "search",
                "Find in page",
                "Ctrl+F with highlights and a live match counter",
            ),
            ("zoom", "Zoom", "Ctrl + / − / 0, remembered per tab"),
            (
                "star",
                "Bookmarks",
                "Star a page; saved ones line up on Home",
            ),
            (
                "download",
                "Downloads",
                "Files land in your Downloads folder, with a live chip and an Open / Show page",
            ),
            (
                "keyboard",
                "Shortcuts inside pages",
                "Ctrl+Shift+T and friends work without leaving the page",
            ),
            (
                "clock",
                "History page",
                "Per-entry remove, clear-all, day filters",
            ),
            (
                "palette",
                "UI polish",
                "Oxide bloom, glowing switches, custom scrollbars, entrance animations",
            ),
            (
                "bolt",
                "Much lower CPU",
                "Same look, a fraction of the wakeups",
            ),
        ],
    ),
    (
        "0.2.1",
        &[
            (
                "palette",
                "Toolbar refinement",
                "Tighter spacing, optically sized icons",
            ),
            (
                "tabs",
                "Tab site tiles",
                "Every tab carries a little site tile",
            ),
            (
                "star",
                "Bookmark strip refresh",
                "Saved pages never look missing on Home",
            ),
        ],
    ),
    (
        "0.2.2",
        &[
            (
                "gear",
                "Settings redesign",
                "Icon headers, On/Off labels, quick actions",
            ),
            (
                "gauge",
                "Fe Control redesign",
                "Glass cards, filled sliders, a primary Trim button",
            ),
            (
                "palette",
                "Toolbar",
                "Lock icon, a visible + button, round close buttons",
            ),
        ],
    ),
    (
        "0.2.3",
        &[
            (
                "bug",
                "Settings search fix",
                "Sidebar clicks work while a filter is active",
            ),
            (
                "keyboard",
                "Esc order",
                "Find bar → Fe Control → sheet, in that order",
            ),
            (
                "bug",
                "Plural labels",
                "\"1 page\" and \"1 file\", never \"1 pages\"",
            ),
            ("gauge", "Tighter Fe Control", "More fits without scrolling"),
        ],
    ),
    (
        "0.3.0",
        &[
            (
                "clock",
                "Session restore",
                "Your tabs come back as ghosts — free until clicked",
            ),
            (
                "search",
                "Search engine choice",
                "Google, DuckDuckGo or Bing, everywhere",
            ),
            ("window", "F11", "Borderless fullscreen over the taskbar"),
            ("keyboard", "Ctrl+Shift+D", "Duplicate the current tab"),
            ("gear", "New Settings section", "Startup & search options"),
        ],
    ),
    (
        "0.3.1",
        &[(
            "flame",
            "New Home shader",
            "Molten steel, drifting embers, a lit grid — same low idle cost",
        )],
    ),
    (
        "0.3.2",
        &[
            (
                "tabs",
                "Drag tabs to reorder",
                "Lift, slide, drop — the new order sticks",
            ),
            (
                "window",
                "Fullscreen transition",
                "F11 sweeps the molten edge and toasts the way out",
            ),
            (
                "flame",
                "Edge sweep refined",
                "A cleaner molten edge with a gentler ease",
            ),
            (
                "bug",
                "Click animation fixes",
                "Ripples stay inside their buttons; pages fade in as one",
            ),
            (
                "window",
                "Open buttons close",
                "Click an open page's button again to close it",
            ),
            (
                "spark",
                "Spam-click smoothing",
                "Hammer a button and it stays smooth",
            ),
            (
                "bolt",
                "Deep performance pass",
                "Instant history filtering, even shader pacing, smarter memory saves",
            ),
        ],
    ),
    (
        "0.3.3",
        &[
            (
                "tabs",
                "Built-in pages are real tabs",
                "Their own tab each — opening one never replaces your page",
            ),
            (
                "tabs",
                "Built-in tabs behave",
                "Saved in sessions, at home with every tab shortcut",
            ),
            (
                "palette",
                "Tab strip redesign",
                "Pill tabs, oxide underlines, refined tiles",
            ),
        ],
    ),
    (
        "0.3.4",
        &[
            (
                "spark",
                "YouTube-style motion",
                "Springy presses and touch ripples on every button",
            ),
            (
                "tabs",
                "Tabs",
                "Sliding indicator, shrinking closes, popping icons",
            ),
            (
                "gauge",
                "Fe Control & switches",
                "Stretchy switch knobs, springier sliders",
            ),
            (
                "home",
                "Home",
                "Tiles lift and squish; the search bar eases in",
            ),
        ],
    ),
    (
        "0.3.5",
        &[
            (
                "lock",
                "Cookies",
                "See every site's cookies, delete one or all, optional wipe on exit",
            ),
            (
                "clock",
                "History keeps 100,000 pages",
                "10,000 by default, up to 100k in Settings",
            ),
            (
                "bolt",
                "Tabs show they are loading",
                "A pulsing bead marks the working tab",
            ),
            (
                "ghost",
                "Ghosts leave sooner",
                "Leave a tab and its engine exits within seconds",
            ),
            (
                "bolt",
                "Faster everywhere",
                "Instant tabs, quicker sheets, leaner RAM",
            ),
        ],
    ),
    (
        "0.3.6",
        &[
            (
                "spark",
                "Full polish pass",
                "Compact top bar, redesigned sidebar and Downloads, refined tabs, animations and dialogs",
            ),
            (
                "gear",
                "More browser settings",
                "GPU acceleration, Memory saver and Home glow toggles, instant Auto trim and Relaunch Ferrum",
            ),
            (
                "search",
                "Sharper History and Downloads",
                "Instant History search highlights; Downloads gets day groups, filters, file sizes and missing badges",
            ),
            (
                "gauge",
                "Faster, steadier engine",
                "Faster startup, lighter idle CPU, RAM meter matching Task Manager's private working set",
            ),
            (
                "window",
                "Fullscreen & close polish",
                "Gentler F11 transition with a quiet bottom hint; closing no longer flashes white",
            ),
            (
                "bolt",
                "Stop and go",
                "Reload becomes a Stop button mid-load; Esc stops the page too",
            ),
            (
                "tabs",
                "Open in a new tab",
                "Ctrl or middle-click Home tiles, bookmarks and history rows",
            ),
            (
                "bug",
                "Rock-solid Settings",
                "No more vanished nav pills on first open; search and sidebars stay in sync",
            ),
            (
                "spark",
                "What's-new dialog rebuilt",
                "One headline per change; older versions fold away",
            ),
            (
                "spark",
                "Clear dismissal",
                "'Got it', ✕ or Esc closes and marks it seen",
            ),
            (
                "bug",
                "Changelog fix",
                "Restored a garbled line in the v0.2.3 notes",
            ),
        ],
    ),
    (
        "0.4.0",
        &[
            (
                "spark",
                "Liquid-glass chrome",
                "Translucent toolbar, tabs, rail, Fe Control and Home surfaces",
            ),
            (
                "tabs",
                "Tabs and sidebar refined",
                "Ghost tabs with a warm active card and a slimmer 44 px rail",
            ),
            (
                "search",
                "Find in page, rebuilt",
                "Own strip under the tabs; finds text split across bold or italic",
            ),
            (
                "bug",
                "Stop really stops",
                "A slow page cancels cleanly - no blank page, no stuck spinner",
            ),
            (
                "palette",
                "Sidebar shortcut editor",
                "A little pencil button lets you drag site icons into your own order",
            ),
            (
                "gauge",
                "Fe Control polish",
                "Sticky opaque header, tidy limit rows and clearer trim results",
            ),
            (
                "window",
                "Sheets that fit",
                "Sticky headers and a compact top bar beside Fe Control on small windows",
            ),
            (
                "download",
                "Sharper Downloads",
                "Day-group cards, filters, sizes and missing badges that stay inert",
            ),
            (
                "spark",
                "What's-new dialog",
                "Scannable changes, folding older releases and a readable Show more button",
            ),
            (
                "bolt",
                "Steadier engine",
                "Instant loading feedback, dimmed back/forward arrows and smoother Stop",
            ),
        ],
    ),
];
