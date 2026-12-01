-- ABOUTME: messaging_resumable_turns carries in-app chat turns too, so a turn whose client hung up runs inside a request
-- ABOUTME: Expand only: five nullable columns; a row whose surface is NULL is a messaging turn, exactly as before

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- Under Cloud Run's cpu_idle an in-app SSE turn whose athlete hangs up runs
-- on an instance with no request in flight, and is throttled or reaped
-- (carnet#1352). The turn is recorded in the table messaging turns already
-- run from, claimed inside the live request, and handed to a Cloud Tasks
-- delivery when the client goes away. An in-app row fills the existing
-- NOT NULL columns as follows:
--   session_id = conversation = the conversation id (no messaging session)
--   sender_id = user_id
--   tenant_id = channel_tenant_id = user_tenant_id = the athlete's tenant
--   channel_type = surface ('web' / 'mobile')
--   channel_message_id = turn_id: the idempotency key of the inbound index
--   is_group_chat = NOT is_direct_message
--
-- surface:             NULL for a messaging row; 'web' or 'mobile' in-app
-- input_source:        how the athlete produced the text (analytics origin)
-- question_message_id: the athlete's stored chat_messages row, once a run
--                      stored it, so a later run answers it instead of
--                      storing it again (messaging rows set it too)
-- quote_entry_id:      the room entry the in-app message quotes, verified
--                      again by the run that resumes it
-- write_dispatched_at_ms: when a run of the in-app turn first sent a call
--                      that may change the athlete's data to the dispatch
--                      gate, unix milliseconds, set before the tool runs. A
--                      later run (a watch or hand-off delivery, the sweep)
--                      closes the turn with the interrupted notice instead
--                      of making the same call twice
ALTER TABLE messaging_resumable_turns ADD COLUMN surface TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE messaging_resumable_turns ADD COLUMN input_source TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE messaging_resumable_turns ADD COLUMN question_message_id TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE messaging_resumable_turns ADD COLUMN quote_entry_id TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE messaging_resumable_turns ADD COLUMN write_dispatched_at_ms INTEGER; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
