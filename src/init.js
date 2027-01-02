(function () {
  function post(m) {
    try {
      if (window.parent && window.parent !== window && window.parent.ipc && location.protocol === 'about:') { window.parent.ipc.postMessage(m); return; }
    } catch (e0) {}
    try { window.ipc.postMessage(m); }
    catch (e) { try { window.chrome.webview.postMessage(m); } catch (e2) {} }
  }
  // This script runs at document-start, when the root/head elements may not
  // exist yet (early frames, about:blank docs). An unguarded
  // `document.documentElement.classList` here used to throw and abort the rest
  // of the script (shortcuts relay, scrollbars, fade-in, autofill watch).
  function feRoot() { return document.head || document.documentElement; }
  function feWhenRoot(fn) {
    if (document.documentElement) { try { fn(); } catch (e) {} return; }
    try {
      var mo = new MutationObserver(function () {
        if (!document.documentElement) return;
        try { mo.disconnect(); } catch (e) {}
        try { fn(); } catch (e) {}
      });
      mo.observe(document, { childList: true });
    } catch (e) {}
  }

  // ---- Ferrum's own documents: no WebView2 / Edge context menu ----------
  // Home, the Settings/History/Downloads sheet pages and the offline card are
  // custom HTML; WebView2's default menu ("Save image as" on a tile or icon,
  // "Refresh / Print / Save as", the Emoji/Paste text-edit menu) looked foreign
  // there. Real web pages (http/https) and their own frames keep their menu -
  // only top-level local documents and the shell's srcdoc sheet frames opt out.
  if ((location.protocol !== 'http:' && location.protocol !== 'https:') &&
      (window === window.top || location.href === 'about:srcdoc')) {
    window.addEventListener('contextmenu', function (e) { e.preventDefault(); }, true);
  }

  // ---- load state -> the tab's dot + the molten edge --------------------
  // Fires once per real page load (SPA route changes don't refire it).
  // DOMContentLoaded is the "done" signal: the page is on screen by then.
  post('load|1');
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', function () { post('load|0'); }, { once: true });
  } else {
    post('load|0');
  }

  // ---- browser shortcuts: work while a page has keyboard focus ----------
  // The chrome layer (ferrumShortcut) decides what each one does: Ctrl+T/W/L/
  // R/F/H/J, Ctrl+D (bookmark), Ctrl+Shift+T (reopen), Ctrl +/-/0 (zoom),
  // Alt+Left/Right, F5, F11.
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
    else if (mod && !e.shiftKey && k === 'd') name = 'bookmark';
    else if (mod && !e.shiftKey && k === 't') name = 'newtab';
    else if (mod && !e.shiftKey && k === 'w') name = 'close';
    else if (mod && !e.shiftKey && k === 'l') name = 'locate';
    else if (mod && !e.shiftKey && k === 'r') name = 'reload';
    else if (mod && !e.shiftKey && k === 'f') name = 'find';
    else if (mod && !e.shiftKey && k === 'h') name = 'history';
    else if (mod && !e.shiftKey && k === 'j') name = 'downloads';
    else if (mod && (k === '=' || k === '+' || code === 'NumpadAdd')) name = 'zoomin';
    else if (mod && (k === '-' || k === '_' || code === 'NumpadSubtract')) name = 'zoomout';
    else if (mod && (k === '0' || code === 'Numpad0')) name = 'zoomreset';
    if (!name) return;
    e.preventDefault();
    e.stopPropagation();
    post('shortcut|' + name);
  }, true);

  // ---- mouse back / forward side buttons: same path as Alt+Left/Right ---
  // WebView2 navigates natively on buttons 3/4, bypassing Ferrum's history
  // handler (which closes a built-in sheet, resets the find bar and restores
  // focus). Swallow the press here and relay it on auxclick instead;
  // preventDefault has to sit on mousedown + mouseup + auxclick together to
  // stop the engine's own back/forward navigation.
  (function () {
    function side(e) {
      if (e.button !== 3 && e.button !== 4) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.type === 'auxclick') post('shortcut|' + (e.button === 3 ? 'back' : 'forward'));
    }
    ['mousedown', 'mouseup', 'auxclick'].forEach(function (t) {
      window.addEventListener(t, side, { capture: true, passive: false });
    });
  })();

  // ---- Ctrl + mouse wheel zoom: same 10% steps as Ctrl+Plus/Minus. Goes
  // through the page shortcut relay ("shortcut|zoomin") like the keyboard
  // shortcuts do, so the shell's sheet guard, clamping, zoom chip and
  // per-tab memory all match. capture + passive:false so a page can't
  // swallow it and the engine never double-fires. ----
  window.addEventListener('wheel', function (e) {
    if (!e.ctrlKey || e.defaultPrevented) return;
    e.preventDefault();
    post('shortcut|' + (e.deltaY < 0 ? 'zoomin' : 'zoomout'));
  }, { passive: false, capture: true });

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
    // Block-level tags: text is matched within one block container, so a query
    // can span inline markup (Home's "Fe<span>rrum</span>" brand, <b>word</b>
    // emphasis) without ever matching across paragraphs or sections.
    var BLOCK = /^(ADDRESS|ARTICLE|ASIDE|BLOCKQUOTE|BODY|DD|DETAILS|DIALOG|DIV|DL|DT|FIELDSET|FIGCAPTION|FIGURE|FOOTER|FORM|H[1-6]|HEADER|HGROUP|HR|LI|MAIN|NAV|OL|P|PRE|SECTION|TABLE|TBODY|TD|TFOOT|TH|THEAD|TR|UL)$/;
    function blockOf(el) {
      while (el && el !== document.body && !BLOCK.test(el.tagName)) el = el.parentElement;
      return el || document.body;
    }
    function build(q) {
      clear();
      lastQ = q;
      if (!q || !canHL || !document.body) return;
      ensureStyle();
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
      // group text nodes by nearest block container, then search each block's
      // concatenated text so a match can cross inline element boundaries
      var groups = [], groupOf = new Map(), n;
      while ((n = walker.nextNode())) {
        var owner = blockOf(n.parentElement);
        var g = groupOf.get(owner);
        if (!g) { g = []; groupOf.set(owner, g); groups.push(g); }
        g.push(n);
      }
      var re = new RegExp(q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'gi');
      for (var gi = 0; gi < groups.length && matches.length < 800; gi++) {
        var nodes = groups[gi], flat = '', spans = [];
        for (var i = 0; i < nodes.length; i++) {
          var v = nodes[i].nodeValue;
          spans.push([flat.length, flat.length + v.length, nodes[i]]);
          flat += v;
        }
        re.lastIndex = 0;
        var m;
        while (matches.length < 800 && (m = re.exec(flat))) {
          var at = m.index, end = at + m[0].length;
          if (end === at) { re.lastIndex++; continue; }
          re.lastIndex = end;
          var sNode = null, sOff = 0, eNode = null, eOff = 0;
          for (var k = 0; k < spans.length; k++) {
            var sp = spans[k];
            if (!sNode && at < sp[1]) { sNode = sp[2]; sOff = at - sp[0]; }
            if (end <= sp[1]) { eNode = sp[2]; eOff = end - sp[0]; break; }
          }
          if (sNode && eNode) {
            try {
              var r = document.createRange();
              r.setStart(sNode, sOff);
              r.setEnd(eNode, eOff);
              matches.push(r);
            } catch (e) {}
          }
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

  // ---- fullscreen toggle feedback (F11): a soft edge glow across the visible
  // page + a quiet bottom-centre hint. Both live in shadow DOM (no page CSS
  // can touch them), pointer-events none. The hint fades/slides up gently and
  // auto-hides after 2.4 s; the old top-right spring pop is gone. ----
  (function () {
    var host = null, toast = null, hideTimer = 0;
    var veilHost = null, veilEl = null, veilTimer = 0;
    var CSS = ''
      + '.fs { display: flex; align-items: center; gap: 9px; height: 36px; padding: 0 14px 0 12px;'
      + ' background: rgba(18,21,25,.94); border: 1px solid rgba(201,107,74,.42); border-radius: 12px;'
      + ' box-shadow: 0 10px 30px rgba(0,0,0,.5), 0 0 24px rgba(201,107,74,.14), inset 0 1px 0 rgba(255,255,255,.07);'
      + ' color: #e8e6e3; font: 600 12.5px "Segoe UI", system-ui, sans-serif; letter-spacing: .1px; white-space: nowrap;'
      + ' opacity: 0; visibility: hidden; transform: translateY(10px) scale(.97);'
      + ' transition: opacity .18s cubic-bezier(.3,0,.8,.15), transform .22s cubic-bezier(.3,0,.8,.15), visibility 0s linear .22s; }'
      + '.fs.show { opacity: 1; visibility: visible; transform: none; transition: opacity .2s cubic-bezier(.2,0,0,1), transform .4s cubic-bezier(.22,1,.36,1), visibility 0s; }'
      + '.fs svg { width: 15px; height: 15px; flex: none; stroke: #e8977a; fill: none; stroke-width: 2.1; stroke-linecap: round; stroke-linejoin: round; }'
      + '.fs kbd { font: 11px Consolas, "Cascadia Mono", monospace; color: #98a0a8; border: 1px solid #2a3038; border-radius: 6px; padding: 2px 7px; background: rgba(0,0,0,.24); }'
      + '@media (prefers-reduced-motion: reduce) { .fs { transition: none; } }';
    var HTML = '<div class="fs" role="status" aria-live="polite">'
      + '<svg viewBox="0 0 24 24"><path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/></svg>'
      + '<span>Fullscreen</span><kbd>F11 to exit</kbd></div>';
    var VEIL_CSS = ''
      + '.veil { position: fixed; inset: 0; opacity: 0;'
      + ' box-shadow: inset 0 0 0 1px rgba(232,151,122,.42), inset 0 0 90px rgba(201,107,74,.13); }'
      + '.veil.go { animation: go .8s cubic-bezier(.22,1,.36,1); }'
      + '@keyframes go { 0% { opacity: 0; } 18% { opacity: 1; } 100% { opacity: 0; } }'
      + '@media (prefers-reduced-motion: reduce) { .veil { animation: none !important; } }';
    function adopt(root, css) {
      try {
        // constructable stylesheet -> not blocked by strict page CSP
        var sheet = new CSSStyleSheet();
        sheet.replaceSync(css);
        root.adoptedStyleSheets = root.adoptedStyleSheets.concat(sheet);
      } catch (e) {
        try { var st = document.createElement('style'); st.textContent = css; root.appendChild(st); } catch (e2) {}
      }
    }
    function ensure() {
      if (host && host.isConnected) return;
      host = document.createElement('div');
      host.id = '__feFsToastHost';
      host.style.cssText = 'all: initial; position: fixed; left: 0; right: 0; bottom: 26px; display: flex; justify-content: center; z-index: 2147483647; pointer-events: none;';
      var root = host.attachShadow ? host.attachShadow({ mode: 'open' }) : host;
      root.innerHTML = HTML;
      adopt(root, CSS);
      var fsHostRoot = document.body || document.documentElement;
      if (!fsHostRoot) { host = null; return; }
      fsHostRoot.appendChild(host);
      toast = root.querySelector('.fs');
    }
    function ensureVeil() {
      if (veilHost && veilHost.isConnected) return;
      veilHost = document.createElement('div');
      veilHost.id = '__feFsVeilHost';
      veilHost.style.cssText = 'all: initial; position: fixed; inset: 0; z-index: 2147483646; pointer-events: none;';
      var root = veilHost.attachShadow ? veilHost.attachShadow({ mode: 'open' }) : veilHost;
      root.innerHTML = '<div class="veil"></div>';
      adopt(root, VEIL_CSS);
      var r = document.body || document.documentElement;
      if (!r) { veilHost = null; return; }
      r.appendChild(veilHost);
      veilEl = root.querySelector('.veil');
    }
    function pulseVeil() {
      if (window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches) return;
      ensureVeil();
      if (!veilEl) return;
      clearTimeout(veilTimer);
      veilEl.classList.remove('go');
      void veilEl.offsetWidth;
      veilEl.classList.add('go');
      veilTimer = setTimeout(function () { if (veilEl) veilEl.classList.remove('go'); }, 900);
    }
    window.__feFsToast = function (show) {
      clearTimeout(hideTimer);
      pulseVeil();
      if (!show) {
        if (toast) toast.classList.remove('show');
        return;
      }
      ensure();
      if (!toast) return;
      toast.classList.remove('show');
      void toast.offsetWidth;
      toast.classList.add('show');
      hideTimer = setTimeout(function () { if (toast) toast.classList.remove('show'); }, 2400);
    };
  })();

  // Built-in Ferrum pages (Home / Settings / History / Downloads) are
  // self-contained documents (about:blank) that ship their own CSS + IPC; the
  // website hooks below (title watching, dark-page CSS, autofill, YouTube
  // tweaks) are only for real http(s) sites. Bail out early — zero extra work.
  if (location.protocol !== 'http:' && location.protocol !== 'https:') return;
  // ---- Esc relay: a page with keyboard focus lets the shell dismiss its own
  // UI first (find bar, fullscreen, a loading page). Bubble phase, and the
  // post is deferred one tick so a page handler registered after this script
  // can still preventDefault (video fullscreen, menus, dialogs) and win. ----
  window.addEventListener('keydown', function (e) {
    if (e.key !== 'Escape' || e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return;
    setTimeout(function () { if (!e.defaultPrevented) post('shortcut|esc'); }, 0);
  });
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
  feWhenRoot(function () {
    try { document.documentElement.style.colorScheme = 'dark'; } catch (e) {}
  });
  if (/(^|\.)google\.[^/]+$|(^|\.)bing\.com$|(^|\.)duckduckgo\.com$/.test(location.hostname)) {
    var dg = document.createElement('style');
    dg.textContent = 'html{background:#14171b !important} body{background:#14171b !important}';
    feWhenRoot(function () { var r = feRoot(); if (r) r.appendChild(dg); });
    // (dark rendering handled browser-side via --force-dark-mode; CSP blocks in-page tricks)
  }

  // gentle settle-in on web pages: fade in as the page paints. It used to
  // hide the document (html.fe-init{opacity:0}) until `load` - every slow page
  // stayed blank for seconds, then popped in with a 0.6s fade ("white flash
  // then the page appears"). Now nothing waits for subresources.
  // Built-in Ferrum documents (about:blank / about:srcdoc: Home and the
  // Settings / History / Downloads sheet) are skipped entirely: they must be
  // on screen on their very first paint and bring their own entrance motion.
  if (location.protocol !== 'about:') {
    var feStyle = document.createElement('style');
    feStyle.textContent =
      '@keyframes feSettle{from{opacity:0}to{opacity:1}}' +
      'html{animation:feSettle .22s cubic-bezier(.22,1,.36,1) backwards}';
    feWhenRoot(function () { var r = feRoot(); if (r) r.appendChild(feStyle); });
  }

  // Ferrum theme touches on every page: same dark, arrow-less floating pill
  // scrollbar as the built-in pages (8 px lane, 4 px visible thumb; opaque
  // dark track here so light sites can never show white through the lane)
  // + oxide selection. Track selectors are merged to keep the injected CSS small.
  var fc = document.createElement('style');
  fc.textContent = [
    '::-webkit-scrollbar{width:8px;height:8px;background:#0e1114}',
    '::-webkit-scrollbar-track,::-webkit-scrollbar-track-piece,::-webkit-scrollbar-corner{background:#0e1114}',
    '::-webkit-scrollbar-button{display:none;width:0;height:0}',
    '::-webkit-scrollbar-thumb{background-color:#232a33;border:2px solid transparent;border-radius:99px;background-clip:padding-box;min-height:28px;min-width:28px}',
    '::-webkit-scrollbar-thumb:hover{background-color:#8a4a34}',
    '::-webkit-scrollbar-thumb:active{background-color:#c96b4a}',
    '::selection{background:rgba(201,107,74,.55)}'
  ].join('');
  feWhenRoot(function () { var r = feRoot(); if (r) r.appendChild(fc); });

  if (location.hostname === 'youtube.com' || location.hostname === 'www.youtube.com') {
    var css = document.createElement('style');
    css.textContent =
      'ytd-rich-shelf-renderer[is-shorts], ytd-reel-shelf-renderer { display: none !important; }';
    feWhenRoot(function () { var r = feRoot(); if (r) r.appendChild(css); });

    function pausePreviews() {
      document.querySelectorAll('video').forEach(function (v) {
        if (!v.closest('#movie_player') && !v.closest('.video-stream')) {
          try { v.pause(); v.removeAttribute('autoplay'); } catch (e) {}
        }
      });
    }
    pausePreviews();
    var pending = null;
    feWhenRoot(function () {
      new MutationObserver(function () {
        if (pending) return;
        pending = setTimeout(function () { pending = null; pausePreviews(); }, 250);
      }).observe(document.documentElement, { childList: true, subtree: true });
    });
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
      feWhenRoot(function () {
        if (!asked && mo) mo.observe(document.documentElement, { childList: true, subtree: true });
      });
    }
  })();
})();
