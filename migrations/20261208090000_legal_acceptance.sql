-- ABOUTME: Terms and privacy acceptance with the 16+ confirmation (SQLite): the standing answer per person and its append-only receipts
-- ABOUTME: No row means the person has not accepted; nothing is backfilled. The receipts outlive the account (carnet#1081)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- The versions of the Terms of Service and the Privacy Policy a person last
-- accepted, with the confirmation that they are 16 or older. One row per
-- person, overwritten on each acceptance; scoped by user_id alone because the
-- acceptance is the person's, whichever tenant they are signed in to. An
-- account with no row has accepted nothing, and is asked; so is one whose
-- versions differ from the current ones (TERMS_ACCEPTANCE_VERSION,
-- PRIVACY_ACCEPTANCE_VERSION). A "no" to the age confirmation is never
-- stored: it refuses the acceptance, so age_16_plus can only be true.
CREATE TABLE IF NOT EXISTS legal_acceptances (
    user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    terms_version TEXT NOT NULL,
    privacy_version TEXT NOT NULL,
    age_16_plus INTEGER NOT NULL CHECK (age_16_plus = 1),
    accepted_at TEXT NOT NULL
);

-- Every acceptance appends one row here, in the same transaction as the
-- standing row. Never updated or deleted; an account reset keeps them.
--
-- The receipts outlive the account: they are the proof that the person
-- accepted a given version of the terms, kept for the establishment or
-- defence of legal claims (GDPR Art. 17(3)(e)). So user_id carries no
-- foreign key and the account's deletion leaves these rows in place
-- (DELETION_RETAINED in user_references.rs). A receipt holds the account's
-- id and what was accepted, never its email or any other personal data, so
-- once the account is gone it names no one by itself.
--
--   source    where it was given: 'signup' (the web form), 'invitation',
--             'link_page' (the messaging link page's sign-up form), 'gate'
--             (the in-app accept screen), 'hosted_gate' (the hosted page in
--             the OAuth sign-in), or 'seed' for an account the server seeded
--   surface   'web', 'ios', 'messaging', 'mcp_client', or 'server' for a
--             seeded account no person signed up for
--   locale    the language the words were shown in; NULL when unknown
CREATE TABLE IF NOT EXISTS legal_acceptance_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL,
    terms_version TEXT NOT NULL,
    privacy_version TEXT NOT NULL,
    age_16_plus INTEGER NOT NULL CHECK (age_16_plus = 1),
    source TEXT NOT NULL
        CHECK (source IN ('signup', 'invitation', 'link_page', 'gate',
                          'hosted_gate', 'seed')),
    surface TEXT NOT NULL
        CHECK (surface IN ('web', 'ios', 'messaging', 'mcp_client', 'server')),
    locale TEXT,
    occurred_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_legal_acceptance_events_user
    ON legal_acceptance_events (user_id, id);
