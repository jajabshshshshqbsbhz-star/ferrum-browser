//! Real cookie handling over the WebView2 CookieManager COM API.
//!
//! WebView2 keeps cookies in its profile database next to the executable
//! (`ferrum.exe.WebView2\EBWebView\Default\Network\Cookies`) — that file is
//! what keeps you signed in to sites between runs. This module owns the Rust
//! side of the jar:
//!
//! * [`manager_from`]  — the profile-level manager, from any live webview.
//! * [`list_domains`]  — every cookie's site (values are deliberately never
//!   read: session tokens must not travel through Ferrum's own code, and the
//!   manager only needs site names + counts).
//! * [`delete_site`]   — drop every cookie of one site.
//! * [`delete_all`]    — wipe the whole jar (Settings button + "clear on exit").
//! * [`site_key`] / [`group_sites`] — pure helpers, unit-tested below.
//!
//! Threading: like all WebView2 APIs these must be CALLED on the UI thread.
//! `GetCookies` is async, but its completion runs on the UI thread inside
//! WebView2's own dispatch — never re-entrant into our event handler — so the
//! continuations may freely `evaluate_script` into the sheet.

use webview2_com::{
    GetCookiesCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_2, ICoreWebView2Cookie, ICoreWebView2CookieManager,
    },
    take_pwstr,
};
use windows_core::{Interface, PWSTR};

/// The profile-level cookie manager behind a live webview. Every webview of
/// the profile shares one jar, so any tab's view reaches the same manager.
pub(crate) fn manager_from(view: &wry::WebView) -> Option<ICoreWebView2CookieManager> {
    use wry::WebViewExtWindows;
    let c2: ICoreWebView2_2 = view.webview().cast().ok()?;
    unsafe { c2.CookieManager().ok() }
}

/// Normalised site identity of a cookie Domain attribute: host-only cookies
/// carry a plain host, "include subdomains" cookies carry a leading dot, and
/// hosts are case-insensitive — ".Google.COM" and "google.com" are one site.
pub(crate) fn site_key(domain: &str) -> String {
    domain.trim().trim_start_matches('.').to_lowercase()
}

/// Group raw cookie domains into (site, cookie count) rows, busiest first.
/// Consumes `domains`: an entry that is already its own site key (pure
/// lowercase ASCII, no leading dot, no padding) is moved into the map
/// as-is — only dirty names allocate a normalised key, so a clean jar
/// costs one allocation per cookie instead of two.
pub(crate) fn group_sites(domains: Vec<String>) -> Vec<(String, usize)> {
    let mut counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(domains.len());
    for d in domains {
        let key = if is_site_key(&d) { d } else { site_key(&d) };
        *counts.entry(key).or_insert(0) += 1;
    }
    let mut rows: Vec<(String, usize)> = counts.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

/// True when `d` is byte-identical to `site_key(d)` — i.e. trim,
/// dot-stripping and lowercasing would all be no-ops. Must stay exactly in
/// sync with [`site_key`]: delete matching compares `site_key(&d)` against
/// keys this fast path produced.
fn is_site_key(d: &str) -> bool {
    d.is_ascii() && !d.starts_with('.') && d == d.trim() && {
        let bytes = d.as_bytes();
        !bytes.iter().any(|&b| b.is_ascii_uppercase())
    }
}

/// Allocation-free [`site_key`] equality for the delete path: true when
/// normalising `domain` (trim, drop leading dots, fold case) equals `key`.
/// Non-ASCII domains fall back to the allocating normaliser so Unicode
/// lowercasing stays byte-identical to [`site_key`].
fn domain_is_site(domain: &str, key: &str) -> bool {
    if !domain.is_ascii() {
        return site_key(domain) == key;
    }
    let b = domain.as_bytes();
    let mut s = 0;
    let mut e = b.len();
    while s < e && b[s].is_ascii_whitespace() {
        s += 1;
    }
    while e > s && b[e - 1].is_ascii_whitespace() {
        e -= 1;
    }
    while s < e && b[s] == b'.' {
        s += 1;
    }
    let d = &b[s..e];
    d.len() == key.len()
        && d.iter()
            .zip(key.as_bytes())
            .all(|(d, k)| d.to_ascii_lowercase() == *k)
}

/// `[{"d":"site","n":12},...]` — the payload the Settings page renders.
pub(crate) fn sites_json(sites: &[(String, usize)]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64 + sites.len() * 30);
    out.push('[');
    for (i, (site, n)) in sites.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"d\":\"");
        crate::push_json_str(&mut out, site);
        let _ = write!(out, "\",\"n\":{n}}}");
    }
    out.push(']');
    out
}

/// Read one cookie's Domain ("" on failure). Values are never read.
unsafe fn cookie_domain(c: &ICoreWebView2Cookie) -> String {
    unsafe {
        let mut d = PWSTR::null();
        if c.Domain(&mut d).is_ok() && !d.is_null() {
            take_pwstr(d)
        } else {
            String::new()
        }
    }
}

/// Every cookie's domain, then `then(domains)` on the UI thread once WebView2
/// has answered. If the call itself fails the continuation still runs (with
/// an empty list) so the Settings page never stalls in a loading state.
pub(crate) fn list_domains<F: FnOnce(Vec<String>) + 'static>(
    mgr: &ICoreWebView2CookieManager,
    then: F,
) {
    // shared so exactly one of {completion, call-failed fallback} runs it
    let then = std::rc::Rc::new(std::cell::RefCell::new(Some(then)));
    let t2 = then.clone();
    let handler = GetCookiesCompletedHandler::create(Box::new(move |res, list| {
        let mut domains = Vec::new();
        if res.is_ok()
            && let Some(list) = list
        {
            unsafe {
                let mut n = 0u32;
                if list.Count(&mut n).is_ok() {
                    domains.reserve(n as usize);
                    for i in 0..n {
                        if let Ok(c) = list.GetValueAtIndex(i) {
                            let d = cookie_domain(&c);
                            if !d.is_empty() {
                                domains.push(d);
                            }
                        }
                    }
                }
            }
        }
        if let Some(f) = t2.borrow_mut().take() {
            f(domains);
        }
        Ok(())
    }));
    // an empty URI means "the whole jar"
    if unsafe { mgr.GetCookies(&windows_core::HSTRING::new(), &handler) }.is_err()
        && let Some(f) = then.borrow_mut().take()
    {
        f(Vec::new());
    }
}

/// Delete every cookie whose site matches `site` (a key from `group_sites`)
/// and hand the caller the per-site rows that REMAIN — one enumeration does
/// the delete and the refresh together (two fewer COM round-trips than
/// delete-then-relist).
pub(crate) fn delete_site<F: FnOnce(Vec<(String, usize)>) + 'static>(
    mgr: &ICoreWebView2CookieManager,
    site: &str,
    then: F,
) {
    let key = site_key(site);
    let mgr2 = mgr.clone();
    let then = std::rc::Rc::new(std::cell::RefCell::new(Some(then)));
    let t2 = then.clone();
    let handler = GetCookiesCompletedHandler::create(Box::new(move |res, list| {
        let mut domains = Vec::new();
        if res.is_ok()
            && let Some(list) = list
        {
            unsafe {
                let mut n = 0u32;
                if list.Count(&mut n).is_ok() {
                    domains.reserve(n as usize);
                    for i in 0..n {
                        let Ok(c) = list.GetValueAtIndex(i) else {
                            continue;
                        };
                        let d = cookie_domain(&c);
                        if d.is_empty() {
                            continue;
                        }
                        if domain_is_site(&d, &key) {
                            let _ = mgr2.DeleteCookie(&c);
                        } else {
                            domains.push(d);
                        }
                    }
                }
            }
        }
        if let Some(f) = t2.borrow_mut().take() {
            f(group_sites(domains));
        }
        Ok(())
    }));
    if unsafe { mgr.GetCookies(&windows_core::HSTRING::new(), &handler) }.is_err()
        && let Some(f) = then.borrow_mut().take()
    {
        f(Vec::new());
    }
}

/// Wipe the whole jar. Synchronous in current runtimes (the handler-based
/// form was dropped from the IDL before runtime 110); the database write it
/// triggers is covered by the close-time persistence wait.
pub(crate) fn delete_all(mgr: &ICoreWebView2CookieManager) -> bool {
    unsafe { mgr.DeleteAllCookies().is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn site_key_strips_the_dot_and_folds_case() {
        assert_eq!(site_key(".Google.COM"), "google.com");
        assert_eq!(site_key("example.com"), "example.com");
        assert_eq!(site_key("  .SITE.org "), "site.org");
        assert_eq!(site_key(""), "");
    }

    #[test]
    fn group_sites_counts_and_orders_busiest_first() {
        let d = vec![s(".google.com"), s("GOOGLE.com"), s("youtube.com")];
        assert_eq!(
            group_sites(d),
            vec![(s("google.com"), 2), (s("youtube.com"), 1)]
        );
        // ties break alphabetically so the list never jitters between sweeps
        let t = vec![s("b.com"), s("a.com")];
        assert_eq!(group_sites(t), vec![(s("a.com"), 1), (s("b.com"), 1)]);
    }

    #[test]
    fn is_site_key_exactness() {
        // the clean fast path must be byte-identical to site_key: delete
        // matching compares site_key(&d) against keys the fast path produced
        for d in [
            "example.com",
            "a.b.c",
            "x",
            "127.0.0.1",
            "xn--80ak6aa92e.com",
        ] {
            assert!(is_site_key(d), "should be clean: {d}");
            assert_eq!(d, site_key(d));
        }
        for d in [
            ".dot.com",
            "..double.com",
            "UPPER.com",
            " padded.com ",
            "é-accented.com",
        ] {
            assert!(!is_site_key(d), "should be dirty: {d}");
        }
        // empty is trivially clean (every operation is an identity on "");
        // the domain list never feeds empty strings to grouping anyway
        assert!(is_site_key(""));
        assert_eq!(site_key(""), "");
    }

    #[test]
    fn sites_json_escapes_and_counts() {
        let j = sites_json(&[(s("ex\"ample.com"), 3)]);
        assert_eq!(j, "[{\"d\":\"ex\\\"ample.com\",\"n\":3}]");
        assert_eq!(sites_json(&[]), "[]");
    }

    #[test]
    fn domain_is_site_matches_site_key_exactly() {
        // the delete path's allocation-free check must agree with site_key on
        // every input, including dirty domains and non-ASCII case folding
        let keys = [
            "google.com",
            "site.org",
            "127.0.0.1",
            "xn--80ak6aa92e.com",
            "éxample.com",
            "",
        ];
        for d in [
            "google.com",
            ".google.com",
            "GOOGLE.COM",
            " .Google.Com ",
            "..google.com",
            "site.org",
            ".site.org",
            "notgoogle.com",
            "mail.google.com",
            "google.com.evil",
            "127.0.0.1",
            "127.0.0.1 ",
            "xn--80ak6aa92e.com",
            "XN--80AK6AA92E.COM",
            "éxample.com",
            "ÉXAMPLE.COM",
            ".Éxample.com",
            "",
            " . ",
            "sub.site.org",
            "\tgoogle.com\n",
        ] {
            for k in keys {
                assert_eq!(
                    domain_is_site(d, k),
                    site_key(d) == k,
                    "domain {d:?} vs key {k:?}"
                );
            }
        }
        assert!(domain_is_site(".Google.COM", "google.com"));
        assert!(!domain_is_site("mail.google.com", "google.com"));
    }
}
