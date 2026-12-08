-- ABOUTME: Who each llm_usage row is charged to: origin bucket, purpose, paying seat, own key (SQLite)
-- ABOUTME: Adds nullable origin, purpose, payer_user_id, byo_key and the monthly cost-per-bucket view (carnet#2025)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- Billing charges replies the athlete asked for, the platform's own posts on
-- their budget, and background work as cost of goods. Each row now says which:
--   origin         the bucket (pierre_core::models::UsageOrigin::as_str):
--                  'athlete' a turn the athlete sent or a tool their client
--                  called; 'platform' a post the platform made on its own
--                  initiative; 'coach' a turn sent from a coach's seat or a
--                  coach's client reading an athlete; 'background' work no one
--                  waits on (memory extraction, advice capture, outcome
--                  evaluation, lab reading, agent proposals, the health probe)
--   purpose        the post's purpose (PostPurpose::as_str) on a platform row,
--                  the call type on a background row; NULL otherwise
--   payer_user_id  the seat that pays: the coach of the group the user joined
--                  first among the live memberships whose group has one (its
--                  recorded human coach holding coach access, or an owner who
--                  coaches), else the user; NULL for a call made for no user
--                  (the health probe) or whose payer could not be read
--   byo_key        1 when the call ran on the user's or tenant's own provider
--                  key, which the platform did not pay for
-- Additive and nullable; no backfill: a row written before these columns
-- cannot say who asked for it, so it keeps NULL (not guessed).
ALTER TABLE llm_usage ADD COLUMN origin TEXT CHECK (origin IN ('athlete', 'platform', 'coach', 'background')); -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE llm_usage ADD COLUMN purpose TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE llm_usage ADD COLUMN payer_user_id TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE llm_usage ADD COLUMN byo_key INTEGER; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run

-- A coach seat's usage, rolled up over its athletes.
CREATE INDEX IF NOT EXISTS idx_llm_usage_payer
    ON llm_usage (payer_user_id, created_at);

-- Cost per user, per UTC month, per bucket: the LLM calls only, so the zero-
-- cost turn-summary ('turn_summary') and direct tool ('mcp_tool') rows do not
-- count as calls. A row written before the bucket existed reads bucket NULL.
CREATE VIEW IF NOT EXISTS llm_usage_monthly_cost AS
SELECT strftime('%Y-%m', created_at) AS month,
       tenant_id,
       user_id,
       payer_user_id,
       origin AS bucket,
       byo_key,
       CAST(COUNT(*) AS BIGINT) AS calls,
       CAST(COALESCE(SUM(prompt_tokens), 0) AS BIGINT) AS prompt_tokens,
       CAST(COALESCE(SUM(completion_tokens), 0) AS BIGINT) AS completion_tokens,
       CAST(COALESCE(SUM(total_tokens), 0) AS BIGINT) AS total_tokens,
       CAST(COALESCE(SUM(cost_usd), 0) AS DOUBLE PRECISION) AS cost_usd
FROM llm_usage
WHERE call_type NOT IN ('turn_summary', 'mcp_tool')
GROUP BY strftime('%Y-%m', created_at), tenant_id, user_id, payer_user_id, origin, byo_key;
