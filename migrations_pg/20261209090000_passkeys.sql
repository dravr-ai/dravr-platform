-- ABOUTME: Passkeys (PostgreSQL): each person's registered WebAuthn credentials, the in-flight ceremonies, and the emailed enrolment links (carnet#1849)
-- ABOUTME: Scoped by user_id alone: a sign-in method belongs to a person, not a workspace. A passkey holds a public key; a link only a hash
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- user_id is UUID to match users.id, and every instant is a TIMESTAMPTZ
-- (SQLite keeps both as TEXT).

-- One row per passkey a person registered. The consent page for a step-up or
-- an agent-write approval asks for one, and only a passkey whose hold has
-- ended may approve there.
--
--   id              the WebAuthn credential id, base64url
--   passkey         the serialized webauthn_rs::Passkey: the public key, the
--                   signature counter and the flags; nothing secret
--   name            the label the athlete typed for it
--   approves_after  the instant before which this passkey may sign in but may
--                   not approve T2 sharing or agent-write: 24 h after it was
--                   enrolled through the emailed link. The athlete can cancel
--                   it until then, which deletes the row
--   last_used_at    the last assertion it made; NULL until the first one
CREATE TABLE IF NOT EXISTS user_passkeys (
    id             TEXT PRIMARY KEY,
    user_id        UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    passkey        TEXT NOT NULL,
    name           TEXT NOT NULL,
    approves_after TIMESTAMPTZ NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL,
    last_used_at   TIMESTAMPTZ
);

-- "Which passkeys does this person hold" reads by user.
CREATE INDEX IF NOT EXISTS idx_user_passkeys_user
    ON user_passkeys(user_id);

-- The server-side state of a WebAuthn ceremony, single-use: finishing it
-- deletes the row, a row expires a few minutes after it was begun, and the
-- hourly maintenance worker sweeps expired rows. The browser holds only the id.
--
--   kind     'register' (enrolling a passkey) or 'authenticate' (an assertion)
--   state    the serialized webauthn-rs ceremony state
--   binding  what the ceremony is bound to, such as the review digest of the
--            grant an approval assertion is for; NULL when unbound
CREATE TABLE IF NOT EXISTS passkey_ceremonies (
    id         TEXT PRIMARY KEY,
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL CHECK (kind IN ('register', 'authenticate')),
    state      TEXT NOT NULL,
    binding    TEXT,
    expires_at TIMESTAMPTZ NOT NULL
);

-- The expired-row sweep reads by expiry.
CREATE INDEX IF NOT EXISTS idx_passkey_ceremonies_expires
    ON passkey_ceremonies(expires_at);

-- The single-use confirmation links emailed to the account address before a
-- passkey is enrolled: the first one, or one that recovers the account and
-- revokes the others.
--
-- The mechanism is the one every emailed link token shares
-- (link_token_consume.rs, as email_verification_tokens and
-- password_reset_tokens): a `<selector>.<verifier>` token of which only the
-- selector (in clear, unique) and the SHA-256 of the verifier are stored, so a
-- database read cannot rebuild a usable link. A wrong verifier costs one
-- attempt without consuming the link, and at the attempt cap the link spends
-- itself (CWE-307). Redeeming sets used_at once; a used, expired or locked
-- link opens nothing. Its own token space: an enrolment link never resets a
-- password or verifies an address.
--
--   purpose  'enrol' (add a passkey) or 'recover' (add one and revoke the rest)
CREATE TABLE IF NOT EXISTS passkey_enrolment_links (
    id            TEXT PRIMARY KEY,
    user_id       UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    purpose       TEXT NOT NULL CHECK (purpose IN ('enrol', 'recover')),
    selector      TEXT NOT NULL,
    token_hash    TEXT NOT NULL,
    attempt_count INTEGER NOT NULL DEFAULT 0,
    expires_at    TIMESTAMPTZ NOT NULL,
    used_at       TIMESTAMPTZ,
    created_at    TIMESTAMPTZ NOT NULL
);

-- Redeeming is a selector lookup; the sweep reads by expiry.
CREATE UNIQUE INDEX IF NOT EXISTS idx_passkey_enrolment_links_selector
    ON passkey_enrolment_links(selector);
CREATE INDEX IF NOT EXISTS idx_passkey_enrolment_links_expires
    ON passkey_enrolment_links(expires_at);
