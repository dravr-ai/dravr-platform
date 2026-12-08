// ABOUTME: The self-joined private agents migration: a membership a person gave themselves on someone else's private agent ends
// ABOUTME: Replays each lane's migrations up to it, plants every kind of membership, selection and thread, and reads what stayed
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1926. Favouriting or activating any agent of one's tenant made the
//! caller a member of it, which let them read a tenant-mate's private agent.
//! 20261201150000 ends those memberships, and no other: an owner's row, an
//! assignment someone else made, one that records nobody (its admin's account
//! is gone), and the memberships of a system or a published agent stay. With
//! them go the selections and the own threads of whoever can no longer read
//! the agent; a room's row and a coach's thread about an athlete stay. Before
//! it, a group none of whose admins is left able to read its agent, and one of
//! whom had joined it, used it or left it, moves to the default agent, and its
//! conversations follow, and the install count of a listing that lost a member
//! is read again. Run on a real database of each lane, because the two halves spell their booleans
//! differently and Postgres types its ids. Unpublishing an agent ends the same
//! rows by the same rules, so the same fixture is held to the same reads.

#![allow(missing_docs)]

use crate::common;

use std::str::FromStr;

use pierre_core::models::TenantId;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_test_support::db::create_test_db_url;
use sqlx::migrate::Migrator;
#[cfg(feature = "postgresql")]
use sqlx::postgres::PgPoolOptions;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::Row;

/// The migration under test; everything before it builds the shape it reads.
const SELF_JOINED_MIGRATION: i64 = 20_261_201_150_000;

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");
#[cfg(feature = "postgresql")]
static PG_MIGRATOR: Migrator = sqlx::migrate!("../../migrations_pg");

/// Every user the fixture's rows hang off: the owner of the private agents,
/// the tenant-mate who joined them, an athlete an admin assigned one to, and
/// an athlete who only talks to the catalogue agent.
const USERS: [&str; 4] = [
    "bbbbbbbb-0000-4000-8000-000000000001",
    "bbbbbbbb-0000-4000-8000-000000000002",
    "bbbbbbbb-0000-4000-8000-000000000003",
    "bbbbbbbb-0000-4000-8000-000000000004",
];

/// What the two backends share once the users exist. Literals only, with
/// `TRUE` and `FALSE` spelled the way both engines accept.
const FIXTURE: &str = r#"
INSERT INTO tenants (id, name, slug, created_at, updated_at) VALUES
    ('22222222-0000-4000-8000-000000000001', 'Club', 'self-joined-club', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00'),
    ('22222222-0000-4000-8000-000000000002', 'Second club', 'self-joined-second', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00'),
    ('22222222-0000-4000-8000-000000000003', 'Third club', 'self-joined-third', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');

INSERT INTO agents (id, user_id, tenant_id, title, system_prompt, is_system, created_at, updated_at) VALUES
    ('d0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001',
     'Private', 'Mine.', FALSE, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00'),
    ('d0000000-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001',
     'In review', 'Mine, submitted.', FALSE, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00'),
    ('d0000000-0000-4000-8000-000000000003', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001',
     'Published', 'Offered.', FALSE, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00'),
    ('d0000000-0000-4000-8000-000000000004', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001',
     'Catalogue', 'Everyone.', TRUE, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00'),
    ('d0000000-0000-4000-8000-000000000005', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001',
     'Unpublished', 'Taken back.', FALSE, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');

INSERT INTO agents (id, user_id, tenant_id, title, system_prompt, tags, is_system, created_at, updated_at) VALUES
    ('d0000000-0000-4000-8000-000000000006', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001',
     'Coach tool', 'For coaches.', '["roster","coach-tool"]', TRUE, '2026-01-03T00:00:00+00:00', '2026-01-03T00:00:00+00:00'),
    ('d0000000-0000-4000-8000-000000000008', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001',
     'Default tie', 'Everyone.', '["endurance"]', TRUE, '2026-01-02T00:00:00+00:00', '2026-01-02T00:00:00+00:00'),
    ('d0000000-0000-4000-8000-000000000007', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001',
     'Default', 'Everyone.', '["Coach-Tool","coach"]', TRUE, '2026-01-02T00:00:00+00:00', '2026-01-02T00:00:00+00:00');

INSERT INTO agents (id, user_id, tenant_id, title, system_prompt, is_system, forked_from, created_at, updated_at) VALUES
    ('d0000000-0000-4000-8000-000000000009', 'bbbbbbbb-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001',
     'Copy of unpublished', 'A copy.', FALSE, 'd0000000-0000-4000-8000-000000000005', '2026-01-04T00:00:00+00:00', '2026-01-04T00:00:00+00:00');

INSERT INTO store_listings (id, agent_id, tenant_id, publish_status, install_count, created_at, updated_at) VALUES
    ('aaaaaaaa-0000-4000-8000-000000000002', 'd0000000-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'pending_review', 0, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00'),
    ('aaaaaaaa-0000-4000-8000-000000000003', 'd0000000-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001', 'published', 4, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00'),
    ('aaaaaaaa-0000-4000-8000-000000000005', 'd0000000-0000-4000-8000-000000000005', '22222222-0000-4000-8000-000000000001', 'draft', 2, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');

INSERT INTO agent_assignments (id, agent_id, user_id, assigned_by, created_at, is_favorite, use_count, last_used_at, is_member) VALUES
    ('sj-1-favourited', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000002', '2026-02-01T00:00:00+00:00', TRUE, 3, '2026-03-01T00:00:00+00:00', TRUE),
    ('sj-2-unrecorded', 'd0000000-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000002', NULL, '2026-02-01T00:00:00+00:00', FALSE, 0, NULL, TRUE),
    ('sj-3-published', 'd0000000-0000-4000-8000-000000000003', 'bbbbbbbb-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000002', '2026-02-01T00:00:00+00:00', FALSE, 1, NULL, TRUE),
    ('sj-4-catalogue', 'd0000000-0000-4000-8000-000000000004', 'bbbbbbbb-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000002', '2026-02-01T00:00:00+00:00', FALSE, 1, NULL, TRUE),
    ('sj-5-owner', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000001', '2026-02-01T00:00:00+00:00', FALSE, 0, NULL, TRUE),
    ('sj-6-assigned', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000003', 'bbbbbbbb-0000-4000-8000-000000000001', '2026-02-01T00:00:00+00:00', FALSE, 0, NULL, TRUE),
    ('sj-7-used', 'd0000000-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000003', 'bbbbbbbb-0000-4000-8000-000000000003', '2026-02-01T00:00:00+00:00', FALSE, 2, NULL, FALSE),
    ('sj-8-unpublished', 'd0000000-0000-4000-8000-000000000005', 'bbbbbbbb-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000002', '2026-02-01T00:00:00+00:00', FALSE, 4, NULL, TRUE),
    ('sj-9-joined', 'd0000000-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000004', 'bbbbbbbb-0000-4000-8000-000000000004', '2026-02-01T00:00:00+00:00', FALSE, 0, NULL, TRUE),
    ('sj-a-left', 'd0000000-0000-4000-8000-000000000005', 'bbbbbbbb-0000-4000-8000-000000000004', 'bbbbbbbb-0000-4000-8000-000000000004', '2026-02-01T00:00:00+00:00', FALSE, 2, NULL, FALSE);

INSERT INTO coaching_groups (id, tenant_id, name, agent_id, owner_id, created_at, updated_at) VALUES
    ('eeeeeeee-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001', 'Crew', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000001', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00');

INSERT INTO coaching_groups (id, tenant_id, name, agent_id, owner_id, is_active, created_at, updated_at) VALUES
    ('eeeeeeee-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'Joined by its owner', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000002', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001', 'Joined by an admin', 'd0000000-0000-4000-8000-000000000005', 'bbbbbbbb-0000-4000-8000-000000000004', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-000000000004', '22222222-0000-4000-8000-000000000001', 'Read by its owner', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000003', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-000000000005', '22222222-0000-4000-8000-000000000001', 'Joined by a plain member', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000004', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-000000000006', '22222222-0000-4000-8000-000000000001', 'Joined by a former admin', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000004', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-000000000007', '22222222-0000-4000-8000-000000000001', 'On a published agent', 'd0000000-0000-4000-8000-000000000003', 'bbbbbbbb-0000-4000-8000-000000000002', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-000000000008', '22222222-0000-4000-8000-000000000001', 'Given by nobody on record', 'd0000000-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000002', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-000000000009', '22222222-0000-4000-8000-000000000001', 'Run by the author', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000002', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-00000000000a', '22222222-0000-4000-8000-000000000001', 'On a system agent', 'd0000000-0000-4000-8000-000000000004', 'bbbbbbbb-0000-4000-8000-000000000002', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-00000000000b', '22222222-0000-4000-8000-000000000001', 'Archived', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000002', FALSE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-00000000000c', '22222222-0000-4000-8000-000000000001', 'Read by an admin', 'd0000000-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000004', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-00000000000d', '22222222-0000-4000-8000-000000000001', 'Used by its owner', 'd0000000-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000003', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-00000000000e', '22222222-0000-4000-8000-000000000001', 'Left by an admin', 'd0000000-0000-4000-8000-000000000005', 'bbbbbbbb-0000-4000-8000-000000000003', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('eeeeeeee-0000-4000-8000-00000000000f', '22222222-0000-4000-8000-000000000001', 'Used by its owner, run by the author', 'd0000000-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000003', TRUE, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00');

INSERT INTO coaching_group_members (id, group_id, user_id, tenant_id, role, consent_given_at, joined_at, left_at) VALUES
    ('ffffffff-0000-4000-8000-000000000001', 'eeeeeeee-0000-4000-8000-000000000003', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-000000000002', 'eeeeeeee-0000-4000-8000-000000000004', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-000000000003', 'eeeeeeee-0000-4000-8000-000000000005', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'member', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-000000000004', 'eeeeeeee-0000-4000-8000-000000000006', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('ffffffff-0000-4000-8000-000000000005', 'eeeeeeee-0000-4000-8000-000000000009', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-000000000006', 'eeeeeeee-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001', 'member', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-000000000007', 'eeeeeeee-0000-4000-8000-00000000000c', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-000000000008', 'eeeeeeee-0000-4000-8000-00000000000c', 'bbbbbbbb-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-000000000009', 'eeeeeeee-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001', 'member', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-00000000000a', 'eeeeeeee-0000-4000-8000-000000000003', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('ffffffff-0000-4000-8000-00000000000b', 'eeeeeeee-0000-4000-8000-000000000008', 'bbbbbbbb-0000-4000-8000-000000000004', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-00000000000c', 'eeeeeeee-0000-4000-8000-00000000000e', 'bbbbbbbb-0000-4000-8000-000000000004', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL),
    ('ffffffff-0000-4000-8000-00000000000d', 'eeeeeeee-0000-4000-8000-00000000000f', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001', 'admin', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00', NULL);

INSERT INTO tenant_users (id, tenant_id, user_id, role, invited_at, selected_agent_id) VALUES
    ('cccccccc-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000001', 'member', '2026-02-01T00:00:00+00:00', 'd0000000-0000-4000-8000-000000000001'),
    ('cccccccc-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000002', 'member', '2026-02-01T00:00:00+00:00', 'd0000000-0000-4000-8000-000000000001'),
    ('cccccccc-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000003', 'member', '2026-02-01T00:00:00+00:00', 'd0000000-0000-4000-8000-000000000001'),
    ('cccccccc-0000-4000-8000-000000000004', '22222222-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000004', 'member', '2026-02-01T00:00:00+00:00', 'd0000000-0000-4000-8000-000000000004'),
    ('cccccccc-0000-4000-8000-000000000005', '22222222-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000002', 'member', '2026-02-01T00:00:00+00:00', 'd0000000-0000-4000-8000-000000000003'),
    ('cccccccc-0000-4000-8000-000000000006', '22222222-0000-4000-8000-000000000003', 'bbbbbbbb-0000-4000-8000-000000000002', 'member', '2026-02-01T00:00:00+00:00', 'd0000000-0000-4000-8000-000000000002');

INSERT INTO chat_conversations (id, user_id, tenant_id, title, model, agent_id, group_id, subject_user_id, subject_group_id, created_at, updated_at) VALUES
    ('sj-1-self-joined', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', NULL, NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-2-unrecorded', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000002', NULL, NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-3-published', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000003', NULL, NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-4-catalogue', 'bbbbbbbb-0000-4000-8000-000000000004', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000004', NULL, NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-5-owner', 'bbbbbbbb-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', NULL, NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-6-assigned', 'bbbbbbbb-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', NULL, NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-7-unpublished', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000005', NULL, NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-8-used', 'bbbbbbbb-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000002', NULL, NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-9-room', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', 'eeeeeeee-0000-4000-8000-000000000001', NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-a-subject', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', NULL, 'bbbbbbbb-0000-4000-8000-000000000003', 'eeeeeeee-0000-4000-8000-000000000001', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-b-moved-room', 'bbbbbbbb-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', 'eeeeeeee-0000-4000-8000-000000000002', NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-c-moved-room-elsewhere', 'bbbbbbbb-0000-4000-8000-000000000004', '22222222-0000-4000-8000-000000000002', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', 'eeeeeeee-0000-4000-8000-000000000002', NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-d-moved-subject', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', NULL, 'bbbbbbbb-0000-4000-8000-000000000004', 'eeeeeeee-0000-4000-8000-000000000002', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-e-own-agent-room', 'bbbbbbbb-0000-4000-8000-000000000004', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000004', 'eeeeeeee-0000-4000-8000-000000000002', NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-f-kept-room', 'bbbbbbbb-0000-4000-8000-000000000002', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', 'eeeeeeee-0000-4000-8000-000000000004', NULL, NULL, '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00'),
    ('sj-g-kept-subject', 'bbbbbbbb-0000-4000-8000-000000000003', '22222222-0000-4000-8000-000000000001', 'Thread', 'test-model', 'd0000000-0000-4000-8000-000000000001', NULL, 'bbbbbbbb-0000-4000-8000-000000000004', 'eeeeeeee-0000-4000-8000-000000000004', '2026-02-01T00:00:00+00:00', '2026-02-01T00:00:00+00:00');
"#;

/// Every assignment row afterwards: id, membership, uses, favourite.
const EXPECTED: [&str; 10] = [
    "sj-1-favourited usage 3 fav",
    "sj-2-unrecorded member 0 -",
    "sj-3-published member 1 -",
    "sj-4-catalogue member 1 -",
    "sj-5-owner member 0 -",
    "sj-6-assigned member 0 -",
    "sj-7-used usage 2 -",
    "sj-8-unpublished usage 4 -",
    "sj-9-joined usage 0 -",
    "sj-a-left usage 2 -",
];

/// Whose selection is left on what: tenant, user, then the agent or `-`. The
/// tenant-mate's of the agent they joined is cleared; the owner's, the
/// assigned athlete's, a system agent's, a published agent's a member holds,
/// and one held through a membership that records nobody stay.
const EXPECTED_SELECTIONS: [&str; 6] = ["1 1 1", "1 2 -", "1 3 1", "1 4 4", "2 2 3", "3 2 2"];

/// Which threads are left on what. Those of the tenant-mate on the agents they
/// had joined themselves are detached, and so is the thread of an athlete who
/// only ever used one. The rooms of a group that moved, whatever tenant they
/// are in, are left to follow it, and a coach's thread about its member takes
/// its new agent; a room on another agent stays, and so does everything of a
/// group that did not move.
const EXPECTED_THREADS: [&str; 16] = [
    "sj-1-self-joined -",
    "sj-2-unrecorded 2",
    "sj-3-published 3",
    "sj-4-catalogue 4",
    "sj-5-owner 1",
    "sj-6-assigned 1",
    "sj-7-unpublished -",
    "sj-8-used -",
    "sj-9-room 1",
    "sj-a-subject 1",
    "sj-b-moved-room -",
    "sj-c-moved-room-elsewhere -",
    "sj-d-moved-subject 7",
    "sj-e-own-agent-room 4",
    "sj-f-kept-room 1",
    "sj-g-kept-subject 1",
];

/// Which agent each group runs. Those an owner (2, b) or a live admin (3)
/// joined, an owner only ever used (d) or an admin has left (e), and no other
/// admin could read, move to the default: 7, the first by id of the two newest
/// agents not written for coaches. The rest stay: their agent's author is an
/// admin (1, 9, f), an admin holds it by someone else's or an unrecorded
/// assignment (4, c, 8), no admin has a row of it (5, 6), it is published (7)
/// or a system agent (a).
const EXPECTED_GROUPS: [&str; 15] = [
    "1 1", "2 7", "3 7", "4 1", "5 1", "6 1", "7 3", "8 2", "9 1", "a 4", "b 7", "c 1", "d 7",
    "e 7", "f 2",
];

/// [`EXPECTED_GROUPS`] when every system agent is written for coaches: there
/// is no agent to move to, so every group keeps the one it runs.
const EXPECTED_GROUPS_WITHOUT_DEFAULT: [&str; 15] = [
    "1 1", "2 1", "3 5", "4 1", "5 1", "6 1", "7 3", "8 2", "9 1", "a 4", "b 1", "c 1", "d 2",
    "e 5", "f 2",
];

/// [`EXPECTED_THREADS`] of the group that would have moved, when none does.
const EXPECTED_ROOMS_WITHOUT_DEFAULT: [&str; 4] = [
    "sj-b-moved-room 1",
    "sj-c-moved-room-elsewhere 1",
    "sj-d-moved-subject 1",
    "sj-e-own-agent-room 4",
];

/// The install counts: the last digit of the agent, then its listing's count.
/// The one in review (2), whose joins were never counted, and the unpublished
/// one (5) lost a member, so each is read again: an unrecorded member of the
/// first, a copy of the second. The published one (3) lost none, and keeps a
/// count its rows do not explain.
const EXPECTED_LISTINGS: [&str; 3] = ["2 1", "3 4", "5 1"];

/// [`EXPECTED_LISTINGS`] once the private agent is listed too: an admin's
/// assignment is its one install, and its author's own row is none.
const EXPECTED_LISTINGS_UNPUBLISHED: [&str; 4] = ["1 1", "2 1", "3 4", "5 1"];

/// Publishes what the migration reads as private, so that unpublishing can
/// take it back.
const PUBLISHED: &str = r"
UPDATE store_listings SET publish_status = 'published'
    WHERE agent_id IN ('d0000000-0000-4000-8000-000000000002', 'd0000000-0000-4000-8000-000000000005');
INSERT INTO store_listings (id, agent_id, tenant_id, publish_status, install_count, created_at, updated_at) VALUES
    ('aaaaaaaa-0000-4000-8000-000000000001', 'd0000000-0000-4000-8000-000000000001', '22222222-0000-4000-8000-000000000001', 'published', 3, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');
";

/// Leaves no system agent a group may run.
const COACH_TOOLS_ONLY: &str =
    r#"UPDATE agents SET tags = '["coach-tool"]' WHERE is_system = TRUE"#;

/// The assignment rows as text, read alike on both engines.
const ASSIGNMENTS_SQL: &str = "SELECT id || ' ' || \
     CASE WHEN is_member THEN 'member' ELSE 'usage' END || ' ' || CAST(use_count AS TEXT) || ' ' || \
     CASE WHEN is_favorite THEN 'fav' ELSE '-' END AS r \
     FROM agent_assignments WHERE id LIKE 'sj-%' ORDER BY id";

/// The selections as text: the last digit of the tenant, the user and the
/// agent. The columns are uuids on Postgres.
const SELECTIONS_SQL: &str = "SELECT substr(CAST(tenant_id AS TEXT), 36) || ' ' || \
     substr(CAST(user_id AS TEXT), 36) || ' ' || \
     COALESCE(substr(selected_agent_id, 36), '-') AS r \
     FROM tenant_users WHERE CAST(id AS TEXT) LIKE 'cccccccc-%' ORDER BY r";

/// The threads as text: the id and the last digit of the agent.
const THREADS_SQL: &str = "SELECT id || ' ' || COALESCE(substr(agent_id, 36), '-') AS r \
     FROM chat_conversations WHERE id LIKE 'sj-%' ORDER BY id";

/// The groups as text: the last digit of the group and of its agent.
const GROUPS_SQL: &str = "SELECT substr(CAST(id AS TEXT), 36) || ' ' || \
     substr(agent_id, 36) AS r \
     FROM coaching_groups WHERE CAST(id AS TEXT) LIKE 'eeeeeeee-%' ORDER BY r";

/// The install counts as text: the last digit of the agent, and its count.
const LISTINGS_SQL: &str = "SELECT substr(agent_id, 36) || ' ' || \
     CAST(install_count AS TEXT) AS r \
     FROM store_listings WHERE CAST(id AS TEXT) LIKE 'aaaaaaaa-%' ORDER BY r";

/// The threads of the group joined by its owner, as [`THREADS_SQL`] reads them.
const MOVED_GROUP_THREADS_SQL: &str =
    "SELECT id || ' ' || COALESCE(substr(agent_id, 36), '-') AS r \
     FROM chat_conversations WHERE CAST(COALESCE(group_id, subject_group_id) AS TEXT) = \
     'eeeeeeee-0000-4000-8000-000000000002' ORDER BY id";

/// A read, and the rows it must give.
type Read = (&'static str, &'static [&'static str]);

/// What each run must leave, and how it is read.
const READS: [Read; 5] = [
    (ASSIGNMENTS_SQL, &EXPECTED),
    (SELECTIONS_SQL, &EXPECTED_SELECTIONS),
    (THREADS_SQL, &EXPECTED_THREADS),
    (GROUPS_SQL, &EXPECTED_GROUPS),
    (LISTINGS_SQL, &EXPECTED_LISTINGS),
];

/// What unpublishing must leave: every read of the migration's.
const READS_UNPUBLISHED: [Read; 5] = [
    (ASSIGNMENTS_SQL, &EXPECTED),
    (SELECTIONS_SQL, &EXPECTED_SELECTIONS),
    (THREADS_SQL, &EXPECTED_THREADS),
    (GROUPS_SQL, &EXPECTED_GROUPS),
    (LISTINGS_SQL, &EXPECTED_LISTINGS_UNPUBLISHED),
];

/// What each run must leave when there is no default agent.
const READS_WITHOUT_DEFAULT: [Read; 3] = [
    (ASSIGNMENTS_SQL, &EXPECTED),
    (GROUPS_SQL, &EXPECTED_GROUPS_WITHOUT_DEFAULT),
    (MOVED_GROUP_THREADS_SQL, &EXPECTED_ROOMS_WITHOUT_DEFAULT),
];

#[tokio::test]
async fn only_a_self_given_membership_of_someone_elses_private_agent_ends() {
    migrates(FIXTURE, &READS).await;
}

/// With no athlete-facing system agent the memberships end all the same, and
/// no group or conversation of one is touched.
#[tokio::test]
async fn with_no_default_agent_no_group_moves() {
    migrates(
        &format!("{FIXTURE}{COACH_TOOLS_ONLY};"),
        &READS_WITHOUT_DEFAULT,
    )
    .await;
}

/// The same history ends the same way on either side of the migration: the
/// agents unpublished after it lose the memberships, selections, threads,
/// groups and installs the migration takes from those unpublished before
/// (carnet#1926).
#[tokio::test]
async fn unpublishing_ends_what_the_migration_ends() {
    let database = common::create_test_database().await.unwrap();
    plant(&database).await;
    let tenant = TenantId::parse_str("22222222-0000-4000-8000-000000000001").unwrap();
    for agent in [1, 2, 5] {
        database
            .repositories()
            .store_listings
            .unpublish_agent(
                &format!("d0000000-0000-4000-8000-00000000000{agent}"),
                tenant,
            )
            .await
            .unwrap();
    }
    for (read, expected) in READS_UNPUBLISHED {
        let landed = rows_of(&database, read).await;
        assert_eq!(landed, expected, "bug: unpublishing wrote the wrong rows");
    }
}

/// The fixture's users, rows and published listings on the current schema.
async fn plant(database: &Database) {
    let fixture = format!("{FIXTURE}{PUBLISHED}");
    match database.backend() {
        DatabaseBackend::SQLite(db) => {
            for user in USERS {
                sqlx::query(
                    "INSERT INTO users (id, email, password_hash, created_at, last_active)
                     VALUES ($1, $2, 'x', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                )
                .bind(user)
                .bind(format!("{user}@self-joined.test"))
                .execute(db.pool())
                .await
                .unwrap();
            }
            sqlx::raw_sql(sqlx::AssertSqlSafe(fixture.as_str()))
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            for user in USERS {
                sqlx::query(
                    "INSERT INTO users (id, email, password_hash) VALUES ($1::uuid, $2, 'x')",
                )
                .bind(user)
                .bind(format!("{user}@self-joined.test"))
                .execute(db.pool())
                .await
                .unwrap();
            }
            sqlx::raw_sql(sqlx::AssertSqlSafe(fixture.as_str()))
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
}

/// The rows `read` gives on the lane's engine.
async fn rows_of(database: &Database, read: &str) -> Vec<String> {
    match database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query_scalar(sqlx::AssertSqlSafe(read))
                .fetch_all(db.pool())
                .await
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query_scalar(sqlx::AssertSqlSafe(read))
                .fetch_all(db.pool())
                .await
        }
    }
    .unwrap()
}

/// Plant `fixture` in the shape the migration reads, run it twice and hold
/// each run to `reads`.
async fn migrates(fixture: &str, reads: &[Read]) {
    let database = create_test_db_url().await.unwrap();
    #[cfg(feature = "postgresql")]
    if database.url.starts_with("postgres") {
        migrates_on_postgres(&database.url, fixture, reads).await;
        return;
    }
    migrates_on_sqlite(&database.url, fixture, reads).await;
}

/// One connection: every pooled connection to an in-memory database is its
/// own empty database. The replay and the fixture run with foreign keys off.
async fn migrates_on_sqlite(url: &str, fixture: &str, reads: &[Read]) {
    let options = SqliteConnectOptions::from_str(url)
        .unwrap()
        .foreign_keys(false);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let mut under_test = None;
    for migration in MIGRATOR.iter() {
        if migration.version == SELF_JOINED_MIGRATION {
            under_test = Some(migration.sql.as_str().to_owned());
            break;
        }
        sqlx::raw_sql(migration.sql.clone())
            .execute(&pool)
            .await
            .unwrap();
    }
    let sql = under_test.expect("the migration under test is in migrations/");
    for user in USERS {
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, created_at, last_active)
             VALUES ($1, $2, 'x', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(user)
        .bind(format!("{user}@self-joined.test"))
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(fixture))
        .execute(&pool)
        .await
        .unwrap();

    // A second run finds nothing left to end.
    for run in ["first", "second"] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&pool)
            .await
            .unwrap();
        for &(read, expected) in reads {
            let landed: Vec<String> = sqlx::query(read)
                .fetch_all(&pool)
                .await
                .unwrap()
                .iter()
                .map(|row| row.get("r"))
                .collect();
            assert_eq!(landed, expected, "the {run} run wrote the wrong rows");
        }
    }
}

/// The factory hands out a clone of the migrated template, so start again
/// from an empty schema.
#[cfg(feature = "postgresql")]
async fn migrates_on_postgres(url: &str, fixture: &str, reads: &[Read]) {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(url)
        .await
        .unwrap();
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public")
        .execute(&pool)
        .await
        .unwrap();
    let mut under_test = None;
    for migration in PG_MIGRATOR.iter() {
        if migration.version == SELF_JOINED_MIGRATION {
            under_test = Some(migration.sql.as_str().to_owned());
            break;
        }
        sqlx::raw_sql(migration.sql.clone())
            .execute(&pool)
            .await
            .unwrap();
    }
    let sql = under_test.expect("the migration under test is in migrations_pg/");
    for user in USERS {
        sqlx::query("INSERT INTO users (id, email, password_hash) VALUES ($1::uuid, $2, 'x')")
            .bind(user)
            .bind(format!("{user}@self-joined.test"))
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(fixture))
        .execute(&pool)
        .await
        .unwrap();

    // A second run finds nothing left to end.
    for run in ["first", "second"] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&pool)
            .await
            .unwrap();
        for &(read, expected) in reads {
            let landed: Vec<String> = sqlx::query(read)
                .fetch_all(&pool)
                .await
                .unwrap()
                .iter()
                .map(|row| row.get("r"))
                .collect();
            assert_eq!(landed, expected, "the {run} run wrote the wrong rows");
        }
    }
}
