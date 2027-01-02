// ABOUTME: Every text the hosted sign-in of a connect and the chat link page show is in the shipped catalogue, in every locale
// ABOUTME: Red if one is missing, falls back to English or lost a slot; reads the catalogue itself, no fixture words (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(missing_docs)]

use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_COMMON_CONNECTS_TO, KEY_HOSTED_CONNECT_OWNER_BODY, KEY_HOSTED_CONNECT_OWNER_CANCEL,
    KEY_HOSTED_CONNECT_OWNER_LAPSED_BODY, KEY_HOSTED_CONNECT_OWNER_LAPSED_TITLE,
    KEY_HOSTED_CONNECT_OWNER_OTHER_ACCOUNT, KEY_HOSTED_CONNECT_OWNER_PASSWORD_HINT,
    KEY_HOSTED_CONNECT_OWNER_SET_PASSWORD, KEY_HOSTED_CONNECT_OWNER_SIGN_IN,
    KEY_HOSTED_CONNECT_OWNER_TITLE, KEY_HOSTED_LINK_CHAT_BODY, KEY_HOSTED_LINK_CHAT_OPEN,
    KEY_HOSTED_LINK_CHAT_SCAN, KEY_HOSTED_LINK_CHAT_TITLE,
};
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_core::models::SUPPORTED_LOCALES;

/// Each key, and the slots its text must place.
const TEXTS: [(&str, &[&str]); 14] = [
    (KEY_HOSTED_COMMON_CONNECTS_TO, &["{0}"]),
    (KEY_HOSTED_CONNECT_OWNER_TITLE, &[]),
    (KEY_HOSTED_CONNECT_OWNER_BODY, &["{0}"]),
    (KEY_HOSTED_CONNECT_OWNER_SIGN_IN, &[]),
    (KEY_HOSTED_CONNECT_OWNER_CANCEL, &[]),
    (KEY_HOSTED_CONNECT_OWNER_PASSWORD_HINT, &[]),
    (KEY_HOSTED_CONNECT_OWNER_SET_PASSWORD, &[]),
    (KEY_HOSTED_CONNECT_OWNER_OTHER_ACCOUNT, &["{0}", "{1}"]),
    (KEY_HOSTED_CONNECT_OWNER_LAPSED_TITLE, &[]),
    (KEY_HOSTED_CONNECT_OWNER_LAPSED_BODY, &[]),
    (KEY_HOSTED_LINK_CHAT_TITLE, &["{0}"]),
    (KEY_HOSTED_LINK_CHAT_BODY, &["{0}", "{1}"]),
    (KEY_HOSTED_LINK_CHAT_OPEN, &["{0}"]),
    (KEY_HOSTED_LINK_CHAT_SCAN, &["{0}"]),
];

#[test]
fn every_text_of_the_connect_sign_in_is_in_the_catalogue_in_every_locale() {
    let catalogue = MessagingStringsRegistry::new();
    let mut wrong = Vec::new();
    for (key, slots) in TEXTS {
        for locale in SUPPORTED_LOCALES {
            match catalogue.get_exact(key, locale) {
                None => wrong.push(format!("{key} has no {locale} text")),
                Some(text) => wrong.extend(
                    slots
                        .iter()
                        .filter(|slot| !text.contains(**slot))
                        .map(|slot| format!("{key} in {locale} lost {slot}: {text}")),
                ),
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
