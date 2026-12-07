-- ABOUTME: The admin config category of the calendar read horizon (PostgreSQL)
-- ABOUTME: calendar.read_horizon_days (pierre_config::calendar_sources) is grouped under it (carnet#2035)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

INSERT INTO admin_config_categories (id, name, display_name, description, display_order, icon) VALUES
    ('calendar', 'calendar', 'Calendars', 'How far ahead Dravr reads an athlete''s connected calendars', 162, 'calendar')
ON CONFLICT (id) DO NOTHING;
