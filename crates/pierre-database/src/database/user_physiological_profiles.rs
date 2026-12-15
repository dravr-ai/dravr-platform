// ABOUTME: SQLite-backed UserPhysiologicalProfileRepository + DossierRepository, emitted from repositories/user_physiological_profiles.rs
// ABOUTME: Ids bind as hyphenated text and the zone-set JSON as TEXT, through the same binds Postgres uses
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::periodization::SportFamily;
use pierre_core::models::{
    Dossier, SportAnchor, SportAnchorName, TenantId, UserId, UserPhysiologicalProfile,
};
use pierre_core::transport::TransportPolicy;
use pierre_memory::FactSource;
use uuid::Uuid;

use crate::database::Database;
use crate::dossier_facts::{group_facts, guaranteed_by_kind, FACT_BUNDLE_LIMIT, GUARANTEED_KINDS};
use crate::repositories::user_physiological_profiles::{
    impl_user_physiological_profile_repository, profile_binds, profile_from_row, DossierRepository,
    UserPhysiologicalProfileRepository, GET_PHYSIOLOGICAL_PROFILE_SQL, LIST_PROFILE_USER_IDS_SQL,
    PROFILE_HOLDERS_SQL, UPSERT_PHYSIOLOGICAL_PROFILE_SQL,
};
use crate::repositories::user_physiology_sport_anchors::{
    sport_anchor_from_row, sport_anchor_stamp, DELETE_SPORT_ANCHOR_SQL, LIST_SPORT_ANCHORS_SQL,
    UPSERT_SPORT_ANCHOR_SQL,
};
use crate::repositories::{HarnessMemoryRepository, ProfileRepository};
use pierre_core::models::PhysiologicalSex;
use sqlx::Row;

impl_user_physiological_profile_repository!(Database);
