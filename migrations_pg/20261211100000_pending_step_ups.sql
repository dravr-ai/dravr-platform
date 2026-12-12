-- ABOUTME: pending_step_ups — an app's refused call the athlete can approve in the Dravr app instead of a re-authorization (PostgreSQL)
-- ABOUTME: Additive: one new table, the first foreign key into oauth_client_grants; a rollback binary never reads it

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- In-app step-up approval (carnet#1833). An outside app acting for an athlete
-- under an OAuth grant is refused a call the athlete could fix: a one-off read
-- of T2 streams beyond the grant, or an agent write to a stream the app has no
-- live write permission for. The server records the refused ask here, the
-- athlete reads it under Settings -> Account -> Connected apps, confirms with a
-- passkey, and the server stores the child grant a re-authorization would
-- have stored, under the same parent. The app's next call succeeds with the
-- token it already holds.
--
--   id               uuid v4
--   user_id, tenant_id, client_id  the parent grant's; every statement
--                    filters the tenant and the user. TEXT, as
--                    oauth_client_grants.user_id is, so one statement text
--                    serves both engines
--   parent_grant_id  the token's own grant (oauth_client_grants.id), the
--                    parent the approval stores its child under. Account and
--                    client deletes hard-delete grants, so an ask goes with
--                    its parent
--   kind             'one_off_read' (a single-use read child) or
--                    'agent_write' (a pdpp:agent_write child)
--   streams          the streams the refused calls named, a JSON array of
--                    strings; a refused call within the window adds its own
--   tool_name        the refused tool, shown to the athlete
--   created_at       when the ask was first recorded
--   refused_at       the last refusal that recorded it
--   expires_at       refused_at plus PENDING_STEP_UP_TTL_SECS (15 minutes):
--                    an expired ask is deleted by the next record or list
--                    of the same athlete
--
-- The instants are TIMESTAMPTZ here (SQLite keeps them as TEXT); the ids stay
-- TEXT, as oauth_client_grants keeps them.

CREATE TABLE IF NOT EXISTS pending_step_ups (
    id              TEXT PRIMARY KEY,
    user_id         TEXT NOT NULL,
    tenant_id       TEXT NOT NULL,
    client_id       TEXT NOT NULL,
    parent_grant_id TEXT NOT NULL REFERENCES oauth_client_grants(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('one_off_read', 'agent_write')),
    streams         TEXT NOT NULL,
    tool_name       TEXT NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL,
    refused_at      TIMESTAMPTZ NOT NULL,
    expires_at      TIMESTAMPTZ NOT NULL
);

-- One ask per parent and kind: a refused retry, or a refused call on another
-- stream, records into the same row.
CREATE UNIQUE INDEX IF NOT EXISTS idx_pending_step_ups_ask
    ON pending_step_ups (tenant_id, user_id, parent_grant_id, kind);

-- The cascade from a deleted parent grant reads by parent.
CREATE INDEX IF NOT EXISTS idx_pending_step_ups_parent
    ON pending_step_ups (parent_grant_id);
