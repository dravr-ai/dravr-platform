-- ABOUTME: Seeds the tool_catalog rows for the four routine tools an outside AI tool calls: list, pause or resume, delete, findings (PostgreSQL version)
-- ABOUTME: Catalogued so a tenant can disable them; enabled on the starter plan like the tools beside them
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai
--
-- Four tools register in the `routines` category (carnet#1794): an AI tool a
-- person connected from outside Dravr lists their routines, pauses or resumes
-- one, deletes one, and reads what they did. An uncatalogued tool is always
-- enabled and cannot be disabled per tenant (carnet#143), and the catalog
-- completeness test holds the seeded set to the registry, so the rows land
-- with the tools.
--
-- Same shape as save_workout_to_library (tc-161): category `fitness` (the
-- registry's own `routines` category is not one this table's CHECK takes),
-- enabled by default, `starter`, requires_provider NULL. tc-162 to tc-165 are
-- the next ids after tc-161, the highest any migration claims. ON CONFLICT DO NOTHING: a
-- database that already booted holds a synthesised `tc-auto-` row under each
-- name and keeps it, with any text an admin edited.

INSERT INTO tool_catalog (id, tool_name, display_name, description, category, is_enabled_by_default, requires_provider, min_plan) VALUES
('tc-162', 'list_routines', 'List Routines', 'List what Dravr does on its own for this person, on a schedule or after an activity', 'fitness', TRUE, NULL, 'starter'),
('tc-163', 'set_routine_state', 'Pause or Resume Routine', 'Pause or resume one routine', 'fitness', TRUE, NULL, 'starter'),
('tc-164', 'delete_routine', 'Delete Routine', 'Delete one routine the person built, with its run history', 'fitness', TRUE, NULL, 'starter'),
('tc-165', 'get_routine_findings', 'Routine Findings', 'What the person''s routines did since a given time', 'fitness', TRUE, NULL, 'starter') ON CONFLICT (tool_name) DO NOTHING;
