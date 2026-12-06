-- ABOUTME: Seeds the tool_catalog row for record_session_done, a past planned session recorded as done on the athlete's calendar (PostgreSQL version)
-- ABOUTME: Catalogued so a tenant can disable it; enabled on the starter plan like prescribe_workout
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai
--
-- record_session_done registers next to the calendar-write tools
-- (carnet#2013): a coach or athlete records a past planned session as done on
-- the athlete's coaching calendar, as a manual activity carrying only what a
-- person stated. An uncatalogued tool is always enabled and cannot be disabled
-- per tenant (carnet#143), and the catalog completeness test holds the seeded
-- set to the registry, so the row lands with the tool.
--
-- Same shape as prescribe_workout (tc-090): category `fitness`, enabled by
-- default, `starter`, requires_provider NULL. tc-166 is the next id after
-- tc-165, the highest any migration on main claims. ON CONFLICT DO NOTHING: a
-- database that already booted holds a synthesised `tc-auto-` row under this
-- name and keeps it, with any text an operator edited.

INSERT INTO tool_catalog (id, tool_name, display_name, description, category, is_enabled_by_default, requires_provider, min_plan) VALUES
('tc-166', 'record_session_done', 'Record Session as Done', 'Record a past planned session as done on the athlete''s calendar, with only what a person stated', 'fitness', TRUE, NULL, 'starter') ON CONFLICT (tool_name) DO NOTHING;
