-- ABOUTME: The admin config category of the user cohorts' default end dates (PostgreSQL)
-- ABOUTME: cohort.<name>.default_until (pierre_config::cohorts) is grouped under it (carnet#2026)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- The catalog lists a parameter only under a category it has a row for, so
-- without this one `pierre-cli config show` and `config get` cannot see
-- cohort.alpha.default_until.
INSERT INTO admin_config_categories (id, name, display_name, description, display_order, icon) VALUES
    ('cohort', 'cohort', 'Cohorts', 'The end date a cohort membership takes when the admin who grants it names none', 163, 'users')
ON CONFLICT (id) DO NOTHING;
