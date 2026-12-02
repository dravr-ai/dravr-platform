-- ABOUTME: Routines: a built-in kind is one row per person, or one per coaching group for a group-scoped routine (PostgreSQL)
-- ABOUTME: Swaps the one unique index over (tenant, owner, kind) for two, so an owner of several groups has a digest each
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A coaching group's weekly digest becomes a routine (carnet#1795, ADR-036):
-- kind 'group_digest', scope 'group', scope_ref the group's id, owned by the
-- group's owner. idx_routines_builtin_per_owner allows one built-in kind per
-- owner, and an owner may own several groups, so it is replaced by two:
--
--   idx_routines_builtin_per_person  the same key and guarantee as before,
--                                    for every row that is not a group's
--   idx_routines_builtin_per_group   one built-in kind per group
--
-- Every row the old index held unique is held unique by the per-person one:
-- same columns, a narrower predicate. No row has scope 'group' before this
-- migration, so the per-group index is built over none.
--
-- Both are created before the old one is dropped, so no moment is left
-- without the guarantee. No column or table changes.
--
-- ONE-WAY for binaries older than f474207da (routines slice 5): their check-in
-- and brief writes name the old index as an ON CONFLICT target and fail once
-- it is gone. From that commit on, no write names a routines index.
CREATE UNIQUE INDEX IF NOT EXISTS idx_routines_builtin_per_person
    ON routines (tenant_id, owner_user_id, kind)
    WHERE kind <> 'custom' AND scope <> 'group';

CREATE UNIQUE INDEX IF NOT EXISTS idx_routines_builtin_per_group
    ON routines (tenant_id, scope_ref, kind)
    WHERE kind <> 'custom' AND scope = 'group';

DROP INDEX IF EXISTS idx_routines_builtin_per_owner;
