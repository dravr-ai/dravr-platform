// ABOUTME: A tapped starter or next step that runs a command, for a channel that routes commands before the turn
// ABOUTME: Resolves the postback to the command the catalogue entry runs, and reports and counts the tap
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_contremaitre::use_case_catalogue::{UseCaseCatalogue, UseCaseRun};
use pierre_core::models::{InputSource, TenantId};
use pierre_database::RepositoryRegistry;
use uuid::Uuid;

use super::{record_tap, Postback, SuggestionEvent};
use crate::surface_profile::SurfaceId;

/// Who tapped a starter or a next step on a channel that routes commands
/// itself.
#[derive(Debug)]
pub struct CommandTap {
    /// The athlete who tapped.
    pub user_id: Uuid,
    /// The athlete's own tenant, where their exposures are counted.
    pub user_tenant_id: TenantId,
    /// Tenant of the thread the tap arrived in, reported with the tap.
    pub conversation_tenant_id: TenantId,
    /// The chat surface the tap arrived on.
    pub surface: SurfaceId,
}

/// A tapped starter or next step that runs a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TappedCommand {
    /// The command the catalogue entry runs, as the athlete would type it.
    pub command: String,
    /// How the athlete produced it: [`InputSource::UseCase`] for a starter,
    /// [`InputSource::NextStep`] for a step a reply offered — so its reply
    /// teaches the command it stood for.
    pub input_source: InputSource,
}

/// The command a tapped catalogue entry runs, when `text` is the postback of
/// a starter or a next step that runs one — reported and counted as a tap.
///
/// For a channel that routes a typed command itself before the turn — a
/// messaging channel answers a command privately in a room and deletes its
/// echo — so a tapped `/pillars` takes the same road as a typed one rather
/// than the turn's. `None` for anything else, a prompt entry or an example
/// included: the turn resolves those, and reports their taps, as it always
/// has.
pub async fn resolve_command_tap(
    repos: &RepositoryRegistry,
    tap: &CommandTap,
    text: &str,
) -> Option<TappedCommand> {
    let postback = Postback::parse(text)?;
    let UseCaseRun::Command(command) = &UseCaseCatalogue::pinned()
        .get(postback.catalogue_id()?)?
        .run
    else {
        return None;
    };
    let user_id = tap.user_id.to_string();
    record_tap(
        repos,
        &SuggestionEvent {
            user_id: &user_id,
            tenant_id: tap.conversation_tenant_id,
            surface: postback.surface(),
            channel: tap.surface.as_str(),
        },
        &postback,
        tap.user_tenant_id,
        tap.user_id,
    )
    .await;
    Some(TappedCommand {
        command: command.clone(),
        input_source: postback.input_source(),
    })
}
