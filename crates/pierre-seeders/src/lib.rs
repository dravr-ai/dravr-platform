// ABOUTME: Seeder modules for populating Pierre MCP Server with reference and demo data
// ABOUTME: Each submodule exposes a `run` entry point invoked by `pierre-cli seed <domain>`
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pierre Seeders
//!
//! Reference + demo data seeders invoked by `pierre-cli seed <domain>`. Each
//! submodule owns one domain (admin bootstrap, system agents, demo users +
//! synthetic activities, mobility catalogue, LLM-usage samples, the coached
//! groups and threads the E2E flows open, the connector-directory reviewer's
//! account) and exposes a `run` function the
//! CLI dispatches to.

mod accounts;
pub mod agent_packages;
pub mod agents;
pub mod bootstrap;
pub mod coach_home;
pub mod coach_plan_thread;
mod coached_group;
pub mod demo_data;
pub mod directory_reviewer;
pub mod llm_usage;
pub mod mobility;
pub mod published_passwords;
pub mod synthetic_activities;
pub mod trainingpeaks_delegation;
pub mod verdict_conversation;
