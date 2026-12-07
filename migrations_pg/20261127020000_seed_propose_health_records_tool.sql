-- ABOUTME: Seeds the tool_catalog row for propose_health_records, binding B's write tool (an outside app proposes records for review) (PostgreSQL version)
-- ABOUTME: Catalogued so a tenant can disable it; enabled on the starter plan like get_health_records
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai
--
-- propose_health_records (carnet#1544 slice 4c, plan revision 21 §21.7) is
-- authorised by an MCP package's agent-write child and lists to no one else.
-- An uncatalogued tool is always enabled and cannot be disabled per tenant
-- (carnet#143), and the catalog completeness test holds the seeded set to the
-- registry, so the row lands with the tool.
--
-- Same shape as get_health_records (tc-160): category `fitness`, enabled by
-- default, `starter`, requires_provider NULL. tc-167 is the next id after
-- tc-166 (record_session_done), the highest any migration on main claims. ON CONFLICT DO NOTHING: a database
-- that already booted holds a synthesised `tc-auto-` row under this name and
-- keeps it, with any text an operator edited.

INSERT INTO tool_catalog (id, tool_name, display_name, description, category, is_enabled_by_default, requires_provider, min_plan) VALUES
('tc-167', 'propose_health_records', 'Propose Health Records', 'An app the athlete connected proposes health records; nothing is used until the athlete confirms it', 'fitness', TRUE, NULL, 'starter') ON CONFLICT (tool_name) DO NOTHING;
