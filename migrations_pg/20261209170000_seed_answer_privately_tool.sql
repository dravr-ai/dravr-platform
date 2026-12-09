-- ABOUTME: Seeds the tool_catalog row for answer_privately, the chat tool that asks a question again in its asker's private place (PostgreSQL version)
-- ABOUTME: Catalogued so a tenant or a user can switch it off; enabled by default on the starter plan
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai
--
-- answer_privately (carnet#2048) is offered in a group's room and in a
-- coach's thread about one athlete when the question asked there can be
-- answered only in the asker's private place. It ships enabled; the per-tool
-- switch (tenant and user overrides) turns it off. An uncatalogued tool is
-- always enabled and cannot be switched off (carnet#143), and the catalog
-- completeness test holds the seeded set to the registry, so the row lands
-- with the tool.
--
-- Category `coaches`, beside the agent's other conversation tools
-- (remember_fact, tc-096); `starter`, requires_provider NULL. tc-168 is the
-- next id after tc-167 (propose_health_records), the highest any migration
-- on main claims. ON CONFLICT DO NOTHING: a database that already booted holds
-- a synthesised `tc-auto-` row under this name and keeps it, with any text an
-- operator edited.

INSERT INTO tool_catalog (id, tool_name, display_name, description, category, is_enabled_by_default, requires_provider, min_plan) VALUES
('tc-168', 'answer_privately', 'Answer Privately', 'A question a room or a coach''s thread cannot answer is asked again in the asker''s private place', 'coaches', TRUE, NULL, 'starter') ON CONFLICT (tool_name) DO NOTHING;
