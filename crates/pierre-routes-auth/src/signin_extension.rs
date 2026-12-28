// ABOUTME: Where the Dravr sign-in browser extension installs from, and the script the hosted pages talk to it with
// ABOUTME: The store URLs' one source, served in the browser-sign-in catalog and embedded in the hosted sign-in pages (carnet#1617)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The Dravr sign-in browser extension, as the server knows it (carnet#1617).
//!
//! The account sign-in goes first; any failure offers the extension where the
//! browser can run one: run it when it answers, its store page when it does
//! not. Any other browser is told how to use it on a computer (carnet#2192).
//! Where it installs from lives here once, served to the web and mobile
//! clients in the browser-sign-in catalog (`extension_store_urls`) and
//! embedded in the hosted sign-in and connect pages, which also carry
//! [`HOSTED_EXTENSION_SCRIPT`] to reach it.

use serde::Serialize;

/// The extension's Chrome Web Store listing.
pub(crate) const CHROME_STORE_URL: &str =
    "https://chromewebstore.google.com/detail/lojodaiaekobcgimklegldlgdijncofm";

/// The extension's Firefox Add-ons listing.
pub(crate) const FIREFOX_STORE_URL: &str =
    "https://addons.mozilla.org/firefox/addon/dravr-sign-in/";

/// Where Edge installs the extension from: the Chrome Web Store listing,
/// which Edge installs from, until an Edge Add-ons listing exists.
pub(crate) const EDGE_STORE_URL: &str = CHROME_STORE_URL;

/// Where the extension installs from, by browser: the catalog's
/// `extension_store_urls`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct ExtensionStoreUrls {
    /// Chrome, and every browser installing from the Chrome Web Store
    pub chrome: &'static str,
    /// Firefox
    pub firefox: &'static str,
    /// Edge
    pub edge: &'static str,
}

/// The extension's store listings.
pub(crate) const EXTENSION_STORE_URLS: ExtensionStoreUrls = ExtensionStoreUrls {
    chrome: CHROME_STORE_URL,
    firefox: FIREFOX_STORE_URL,
    edge: EDGE_STORE_URL,
};

/// The script a hosted page talks to the extension with, through the same
/// `window.postMessage` bridge the web client uses
/// (`frontend/src/utils/signinExtension.ts`, `extensions/dravr-signin/bridge.js`).
pub(crate) const HOSTED_EXTENSION_SCRIPT: &str = include_str!("../templates/signin_extension.js");

/// `page` with the extension's script and store listings in place of its
/// `{{SIGNIN_EXTENSION_SCRIPT}}` and `{{EXTENSION_STORE_URLS}}` slots.
///
/// The listings are constants with no character a script context reads as
/// markup, and the script is this crate's own file.
pub(crate) fn with_signin_extension(page: &str) -> String {
    let store_urls =
        serde_json::to_string(&EXTENSION_STORE_URLS).unwrap_or_else(|_| "{}".to_owned());
    page.replace("{{SIGNIN_EXTENSION_SCRIPT}}", HOSTED_EXTENSION_SCRIPT)
        .replace("{{EXTENSION_STORE_URLS}}", &store_urls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The listings are wire values the web and mobile clients open: pinned as
    /// literals.
    #[test]
    fn the_store_listings_serialize_by_browser_and_edge_installs_from_chrome() {
        assert_eq!(
            serde_json::to_value(EXTENSION_STORE_URLS).ok(),
            Some(json!({
                "chrome": "https://chromewebstore.google.com/detail/lojodaiaekobcgimklegldlgdijncofm",
                "firefox": "https://addons.mozilla.org/firefox/addon/dravr-sign-in/",
                "edge": "https://chromewebstore.google.com/detail/lojodaiaekobcgimklegldlgdijncofm",
            })),
            "bug: the store listings moved or lost a browser"
        );
    }

    #[test]
    fn a_page_gets_the_script_and_the_listings_in_its_slots() {
        let page = with_signin_extension(
            "<script>{{SIGNIN_EXTENSION_SCRIPT}}</script><script>const U = {{EXTENSION_STORE_URLS}};</script>",
        );
        assert!(
            !page.contains("{{"),
            "bug: a slot was left unfilled: {page}"
        );
        assert!(
            page.contains("'dravr-signin'"),
            "bug: the page cannot reach the extension's bridge channel"
        );
        assert!(
            page.contains(CHROME_STORE_URL) && page.contains(FIREFOX_STORE_URL),
            "bug: the page lacks a store listing"
        );
        assert!(
            !HOSTED_EXTENSION_SCRIPT.contains("</script"),
            "bug: the script would close the page's script element"
        );
    }
}
