-- ABOUTME: One row per notice an athlete is owed exactly once — claimed before it is sent, answered at most once (carnet#1858) (PostgreSQL)
-- ABOUTME: Keyed by notice kind and subject, so a notice is never repeated however many paths or ticks reach it
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A notice that must not nag claims its row first, and only the claim's
-- winner sends it: the proposal's approval, its silence at 15 h, a watch push
-- that failed (re-armed when a push lands), the question asked when nothing
-- synced after a planned session.
--   tenant_id   the athlete's own tenant; every statement is keyed by it
--   kind        'plan_proposal_approved' | 'plan_proposal_coach_silent' |
--               'watch_push_failed' | 'session_not_synced'
--   subject     what the notice is about: the proposal's id, the provider,
--               or the planned day (YYYY-MM-DD)
--   claimed_at_ms   epoch ms the notice was claimed
--   answer          the athlete's answer to a question notice; NULL until given
--   answered_at_ms  epoch ms of the answer
CREATE TABLE IF NOT EXISTS athlete_notice_claims (
    tenant_id UUID NOT NULL,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    claimed_at_ms BIGINT NOT NULL,
    answer TEXT,
    answered_at_ms BIGINT,
    PRIMARY KEY (tenant_id, user_id, kind, subject)
);
