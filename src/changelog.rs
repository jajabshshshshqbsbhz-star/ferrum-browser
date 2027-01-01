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
        "0.3.6",
        &[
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
        "0.3.7",
        &[
            (
                "window",
                "Confirm dialogs",
                "The CPU-limit warning is now a proper Ferrum dialog",
            ),
            (
                "tabs",
                "Rail knows where you are",
                "Rail shortcuts stay lit while you're on that site",
            ),
            (
                "bug",
                "Smaller fixes",
                "No corner blur, an opaque + button, oxide carets everywhere",
            ),
        ],
    ),
    (
        "0.3.8",
        &[
            (
                "spark",
                "Hover micro-motions",
                "Icons lean, turn and pop toward what they do",
            ),
            (
                "palette",
                "Row hover polish",
                "History and Downloads rows grow an oxide accent",
            ),
            (
                "gift",
                "Small extras",
                "Download chips slide in; springs everywhere",
            ),
        ],
    ),
    (
        "0.3.9",
        &[
            (
                "bug",
                "Search fixes",
                "café, 中文 and emoji searches work; empty submit uses your engine",
            ),
            (
                "bug",
                "Address bar & session fixes",
                "Esc restores the current URL; the session toggle saves again",
            ),
            (
                "lock",
                "Privacy & robustness",
                "Autofill matches only the right site; paths can't escape Downloads",
            ),
            (
                "code",
                "Code health",
                "Cleaner logging, dead code gone, new tests",
            ),
        ],
    ),
    (
        "0.4.0",
        &[
            (
                "spark",
                "Changelog, one click away",
                "Settings → About Ferrum → View changes",
            ),
            (
                "search",
                "History search manners",
                "/ jumps to search; Esc clears the filter first",
            ),
            (
                "gift",
                "Small polish",
                "Oxide selection on Home; the About row matches the rest",
            ),
        ],
    ),
    (
        "0.4.1",
        &[(
            "tabs",
            "Titles arrive on time",
            "Tabs follow the real page title from the first moment",
        )],
    ),
    (
        "0.4.2",
        &[
            (
                "keyboard",
                "Ctrl+Tab",
                "Next tab, Shift for previous, wrapping at both ends",
            ),
            (
                "keyboard",
                "Home keyboard manners",
                "/ jumps to search; Esc clears the field",
            ),
            (
                "bug",
                "No more title flicker",
                "Reloads no longer flash the hostname",
            ),
        ],
    ),
    (
        "0.5.0",
        &[
            (
                "window",
                "Built-in pages are a sheet",
                "One overlay over your page — the tab strip never grows",
            ),
            (
                "palette",
                "One scrollbar style",
                "A dark floating pill everywhere; white tracks can't appear",
            ),
            (
                "bug",
                "Ten UI fixes",
                "Trim RAM stays put, chips stop replaying, ripples honour reduced motion",
            ),
            (
                "spark",
                "Dialog polish",
                "The backdrop nudges instead of closing; ✕ / Got it / Esc dismiss",
            ),
            (
                "palette",
                "Top bars match",
                "One continuous steel gradient across the top",
            ),
        ],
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
                "Fe Control, rail, Home tiles, tabs, animations and dialogs all refined",
            ),
            (
                "bug",
                "Rock-solid Settings",
                "No more vanished nav pills on first open; search and sidebars stay in sync",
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
                "search",
                "Sharper History and Downloads",
                "Search highlights matches and starts fresh on reopen",
            ),
            (
                "gauge",
                "Faster, steadier engine",
                "Vault warms off the launch path, leaner process accounting, honest limiter badge",
            ),
            (
                "gear",
                "More browser settings",
                "GPU acceleration, Memory saver and Home glow toggles, instant Auto trim and Relaunch Ferrum",
            ),
        ],
    ),
];
