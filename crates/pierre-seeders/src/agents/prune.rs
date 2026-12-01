// ABOUTME: The agent seeder's prune pass: deletes catalogue agents whose directory is gone, handing what they ran to a successor
// ABOUTME: A group a retirement would leave without an athlete-facing agent blocks it, with nothing moved
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::{HashMap, HashSet};

use pierre_core::errors::AppResult;
use pierre_database::repositories::AgentHandOver;
use pierre_database::RepositoryRegistry;
use tracing::{debug, info, warn};

use super::{AdminUser, AgentWithTranslations, Discovery, SeedStats};

/// Delete catalogue-owned agents whose markdown directory is gone (Pass 5).
///
/// The passes above only ever add or rewrite rows, so an agent retired from
/// dravr-contremaitre used to keep its row — and its store listing — in every
/// database forever. This pass diffs the tenant's catalogue-owned rows against
/// the slugs discovered on disk and deletes the rest through the same
/// repository method the admin console uses. The store listing, relations,
/// translations and assignments follow by cascade; an athlete's installed
/// copy keeps working because its `forked_from` pointer is set to NULL rather
/// than deleted.
///
/// Live references go first. A discovered agent that names the retired slug
/// in its `replaces` frontmatter is the successor: the retired agent's
/// conversations, groups and agent pointers are handed to it, so an athlete
/// mid-conversation with a merged agent continues with the agent that
/// absorbed it. A coach-facing successor takes no room's and no athlete's
/// references; those let go of the retired agent instead. Without a successor
/// the delete detaches the conversations, which drop to the default prompt. A
/// group still bound to such an agent, or whose successor is coach-facing,
/// blocks the delete with nothing moved: the error is counted, and the seed
/// job exits non-zero so an admin picks an agent for it.
///
/// The pass is skipped when any agent file failed to parse: an agent that is
/// still in the checkout would otherwise read as retired. One retirement is
/// put off, and counted as an error, when the successor it declares was not
/// written by this run: nothing may be detached that the next run would hand
/// over.
pub(super) async fn prune_retired(
    repos: &RepositoryRegistry,
    discovery: &Discovery,
    slug_to_id: &HashMap<String, String>,
    admin: &AdminUser,
    stats: &mut SeedStats,
    dry_run: bool,
) {
    info!("");
    info!("=== Pass 5: Pruning Retired Coaches ===");

    if discovery.parse_failures > 0 {
        log_skipped(discovery.parse_failures);
        return;
    }
    let Some(rows) = list_catalogue_rows(repos, admin, stats).await else {
        return;
    };
    let keep = discovered_slugs(&discovery.agents);
    let successors = successor_ids(&discovery.agents, slug_to_id);
    for (agent_id, slug) in rows
        .iter()
        .filter(|(_, slug)| !keep.contains(slug.as_str()))
    {
        let successor = successors.get(slug.as_str()).copied();
        if successor.is_none() && names_retired(&discovery.agents, slug) {
            put_off(slug, stats);
            continue;
        }
        retire_agent(repos, agent_id, slug, successor, admin, stats, dry_run).await;
    }
    log_pruned(stats.pruned);
}

/// Say why the pass is skipped: `parse_failures` files could not be read.
fn log_skipped(parse_failures: usize) {
    warn!(
        "  Skipping the prune pass: {parse_failures} coach file(s) failed to parse, so a coach still in the checkout could read as retired"
    );
}

/// Count the retirement of `slug` as an error: its successor failed to seed.
fn put_off(slug: &str, stats: &mut SeedStats) {
    warn!("  ✗ {slug} - Not retired: its successor failed to seed");
    stats
        .errors
        .push(format!("{slug}: its successor failed to seed"));
}

/// The slugs present in the checkout — the roster every catalogue row must be on.
fn discovered_slugs(discovered: &[AgentWithTranslations]) -> HashSet<&str> {
    discovered
        .iter()
        .map(|c| c.canonical.frontmatter.name.as_str())
        .collect()
}

/// Map each retired slug to the discovered agent whose `replaces` names it.
///
/// Both halves of the successor's identity are carried: the slug-keyed
/// tables cannot be re-pointed from an id, and the id-keyed ones cannot be
/// re-pointed from a slug. A successor that failed its own upsert has no id
/// and is left out.
fn successor_ids<'a>(
    discovered: &'a [AgentWithTranslations],
    slug_to_id: &'a HashMap<String, String>,
) -> HashMap<&'a str, Successor<'a>> {
    let mut out = HashMap::new();
    for agent in discovered {
        let slug = agent.canonical.frontmatter.name.as_str();
        let Some(id) = slug_to_id.get(slug) else {
            continue;
        };
        for retired in &agent.canonical.frontmatter.replaces {
            out.insert(retired.as_str(), Successor { id, slug });
        }
    }
    out
}

/// Whether a discovered agent's `replaces` names the retired `slug`.
fn names_retired(discovered: &[AgentWithTranslations], slug: &str) -> bool {
    discovered.iter().any(|agent| {
        agent
            .canonical
            .frontmatter
            .replaces
            .iter()
            .any(|r| r.as_str() == slug)
    })
}

/// The agent a retired slug hands its athletes to, by both of its names.
#[derive(Clone, Copy)]
struct Successor<'a> {
    id: &'a str,
    slug: &'a str,
}

/// Catalogue-owned `(id, slug)` rows in the admin tenant, or `None` once the
/// listing error has been recorded — a prune that cannot see the roster must
/// not guess at it.
async fn list_catalogue_rows(
    repos: &RepositoryRegistry,
    admin: &AdminUser,
    stats: &mut SeedStats,
) -> Option<Vec<(String, String)>> {
    match repos
        .seeder
        .seed_list_catalogue_agents(&admin.tenant_id.to_string())
        .await
    {
        Ok(rows) => Some(rows),
        Err(e) => {
            warn!("  ✗ Could not list catalogue coaches: {e}");
            stats.errors.push(format!("prune: {e}"));
            None
        }
    }
}

/// Hand a retired agent's live references over, then delete it — or log what
/// dry-run would delete.
async fn retire_agent(
    repos: &RepositoryRegistry,
    agent_id: &str,
    slug: &str,
    successor: Option<Successor<'_>>,
    admin: &AdminUser,
    stats: &mut SeedStats,
    dry_run: bool,
) {
    if dry_run {
        info!("  Would delete: {slug} (no longer in the catalogue)");
        stats.pruned += 1;
        return;
    }

    if let Err(e) = hand_over_references(repos, agent_id, slug, successor).await {
        warn!("  ✗ {slug} - Hand-over error: {e}");
        stats.errors.push(format!("{slug}: hand-over failed: {e}"));
        return;
    }
    let result = repos
        .agents
        .delete_system_agent(agent_id, admin.tenant_id)
        .await;
    log_delete_result(slug, result, stats);
}

/// Re-point the retired agent's athlete-side references at the successor;
/// with none, the delete itself lets go of them.
///
/// Both keys are re-pointed: the tables that name the agent by id — the
/// training plan's outline and week authors and the calendar ledger among
/// them — and the playbooks and pending advice that name it by slug, plus any
/// author a direct MCP call stored as a slug. Athletes cannot be answered by
/// a coach-facing successor, so it takes none of their references, and a group
/// still running the retired agent refuses the hand-over with nothing moved
/// (carnet#1927).
async fn hand_over_references(
    repos: &RepositoryRegistry,
    agent_id: &str,
    slug: &str,
    successor: Option<Successor<'_>>,
) -> AppResult<()> {
    let Some(successor) = successor else {
        return Ok(());
    };
    let moved = repos
        .seeder
        .seed_hand_over_agent(&AgentHandOver {
            retired_id: agent_id,
            retired_slug: slug,
            successor_id: successor.id,
            successor_slug: successor.slug,
        })
        .await?;
    if moved > 0 {
        info!("    → {moved} reference(s) handed to the successor");
    }
    Ok(())
}

/// Log and record the result of one retired-agent deletion
fn log_delete_result(slug: &str, result: AppResult<bool>, stats: &mut SeedStats) {
    match result {
        Ok(true) => {
            info!("  - {slug} (deleted, no longer in the catalogue)");
            stats.pruned += 1;
        }
        Ok(false) => {
            debug!("  = {slug} (already gone)");
        }
        Err(e) => {
            warn!("  ✗ {slug} - Delete error: {e}");
            stats.errors.push(format!("{slug}: delete failed: {e}"));
        }
    }
}

/// Log how many retired agents were pruned
fn log_pruned(count: u32) {
    if count > 0 {
        info!("  Pruned {} retired coach(es)", count);
    }
}
