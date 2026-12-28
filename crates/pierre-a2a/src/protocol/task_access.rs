// ABOUTME: Which A2A tasks a caller reaches: the keys they own, and the OAuth client each task was made with
// ABOUTME: One rule for GetTask, ListTasks, CancelTask, SubscribeToTask, continuations and the push-config methods

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Task access for the A2A protocol methods.
//!
//! A task is reached when two things hold. It is filed under a key the caller
//! owns: the client itself for a client-credentials token, and for a user
//! token the athlete's own task key or a client they registered. And the
//! caller's credential reaches the client the task was made with
//! ([`TaskReach`]): an application an athlete connected is served the tasks it
//! made, and Dravr's own apps are served every task of the athlete's.
//!
//! The client is what is compared, not the consent grant: an application the
//! athlete connected again is the same application, and was already answered
//! what its earlier tasks hold. The grant is recorded on the task beside it.

use dravr_tronc::error::SERVER_ERROR_START;
use pierre_auth::oauth2_server::first_party::is_first_party;
use pierre_core::models::a2a::{user_task_key, TaskIssuer};
use pierre_core::permissions::scopes::OAuthScope;
use serde_json::Value;
use tracing::error;

use super::principal::AuthPrincipal;
use super::{A2AResources, A2AServer, A2ATask};
use crate::protocol_types::A2ASpecError;
use crate::A2AResponse;

/// The tasks a credential reaches among those filed under its caller's keys,
/// by the client each was made with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TaskReach<'a> {
    /// Every task, one recording no client included: Dravr's own apps, which
    /// show the athlete what each connected agent did.
    Every,
    /// The tasks made with this client. One recording no client is not among
    /// them.
    MadeWith(&'a str),
    /// None: the credential names no client and is not a session.
    Nothing,
}

impl TaskReach<'_> {
    /// Whether a task recording `issuer` as its client is within reach.
    fn admits(self, issuer: Option<&str>) -> bool {
        match self {
            Self::Every => true,
            Self::MadeWith(client_id) => issuer == Some(client_id),
            Self::Nothing => false,
        }
    }
}

impl AuthPrincipal {
    /// The tasks this principal's credential reaches among those filed under
    /// its keys.
    pub(super) fn task_reach(&self) -> TaskReach<'_> {
        if let Some(client_id) = self.client_id.as_deref() {
            return TaskReach::MadeWith(client_id);
        }
        match self.credential.client_id.as_deref() {
            Some(client_id) if is_first_party(client_id) => TaskReach::Every,
            Some(client_id) => TaskReach::MadeWith(client_id),
            None if OAuthScope::is_self_grant(&self.scopes) => TaskReach::Every,
            None => TaskReach::Nothing,
        }
    }

    /// The key this principal's new tasks are filed under: a
    /// client-credentials caller's own client, else the athlete's task key,
    /// which no client's token holds.
    pub(super) fn task_key(&self) -> String {
        self.client_id
            .clone() // Safe: String ownership for the task record
            .unwrap_or_else(|| user_task_key(self.user_id))
    }

    /// The credential recorded on this principal's new tasks.
    pub(super) fn task_issuer(&self) -> Option<TaskIssuer<'_>> {
        self.credential
            .client_id
            .as_deref()
            .map(|client_id| TaskIssuer {
                client_id,
                grant_id: self.credential.package_grant_id.as_deref(),
            })
    }
}

impl A2AServer {
    /// The keys `principal`'s tasks are filed under: its own client for a
    /// client-credentials token; for a user token the clients the athlete
    /// registered, then their own task key.
    pub(super) async fn owned_task_keys(
        principal: &AuthPrincipal,
        resources: &A2AResources,
        request_id: Option<&Value>,
    ) -> Result<Vec<String>, Box<A2AResponse>> {
        if let Some(acting_client) = &principal.client_id {
            return Ok(vec![acting_client.clone()]); // Safe: String ownership for scope list
        }
        let clients = resources
            .ctx
            .repos()
            .a2a
            .list_clients(&principal.user_id)
            .await
            .map_err(|e| {
                error!("Failed to list the A2A clients a user registered: {e}");
                Box::new(Self::a2a_error(
                    SERVER_ERROR_START,
                    "Failed to resolve client ownership",
                    request_id.cloned(),
                ))
            })?;
        Ok(clients
            .into_iter()
            .map(|client| client.id)
            .chain([user_task_key(principal.user_id)])
            .collect())
    }

    /// Load a task and verify the principal may access it. A task out of
    /// reach is answered as one that does not exist.
    pub(super) async fn load_owned_task(
        resources: &A2AResources,
        task_id: &str,
        principal: &AuthPrincipal,
        request_id: Option<&Value>,
    ) -> Result<A2ATask, Box<A2AResponse>> {
        let not_found = || {
            Box::new(Self::spec_error(
                A2ASpecError::TaskNotFound,
                request_id.cloned(),
            ))
        };
        let task = resources
            .ctx
            .repos()
            .a2a
            .get_task(task_id)
            .await
            .map_err(|e| {
                error!("A2A task lookup database error: {e}");
                Box::new(Self::a2a_error(
                    SERVER_ERROR_START,
                    "Database error",
                    request_id.cloned(),
                ))
            })?
            .ok_or_else(not_found)?;

        if !principal
            .task_reach()
            .admits(task.issuer_client_id.as_deref())
        {
            return Err(not_found());
        }
        let keys = Self::owned_task_keys(principal, resources, request_id).await?;
        if keys.contains(&task.client_id) {
            Ok(task)
        } else {
            Err(not_found())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_auth::oauth2_server::first_party::{MOBILE_CLIENT_ID, WEB_CLIENT_ID};
    use pierre_core::permissions::impersonation::{CallerCredential, CredentialKind};
    use uuid::Uuid;

    const APP: &str = "mcp_client_one";
    const OTHER_APP: &str = "mcp_client_two";

    /// A user token issued to `client_id`, holding `scopes`.
    fn user_token(client_id: Option<&str>, scopes: Vec<OAuthScope>) -> AuthPrincipal {
        AuthPrincipal {
            user_id: Uuid::new_v4(),
            client_id: None,
            scopes,
            active_tenant_id: Some(Uuid::new_v4()),
            credential: CallerCredential {
                kind: CredentialKind::OAuthGrant,
                client_id: client_id.map(str::to_owned),
                binding: None,
                package_grant_id: Some("grant-1".to_owned()),
            },
            ceiling: None,
        }
    }

    /// A client-credentials token of `client_id`.
    fn machine_token(client_id: &str) -> AuthPrincipal {
        AuthPrincipal {
            client_id: Some(client_id.to_owned()),
            active_tenant_id: None,
            credential: CallerCredential {
                kind: CredentialKind::A2aClientCredentials,
                client_id: Some(client_id.to_owned()),
                binding: None,
                package_grant_id: None,
            },
            ..user_token(None, Vec::new())
        }
    }

    #[test]
    fn a_connected_app_reaches_the_tasks_made_with_it_and_no_others() {
        let app = user_token(Some(APP), OAuthScope::default_grant());
        let reach = app.task_reach();
        assert!(reach.admits(Some(APP)), "its own task");
        assert!(!reach.admits(Some(OTHER_APP)), "another app's task");
        assert!(!reach.admits(Some(WEB_CLIENT_ID)), "a Dravr app's task");
        assert!(!reach.admits(None), "a task recording no client");
    }

    #[test]
    fn an_app_holding_every_scope_is_still_that_app() {
        let app = user_token(Some(APP), OAuthScope::ALL.to_vec());
        assert_eq!(
            app.task_reach(),
            TaskReach::MadeWith(APP),
            "bug: holding every scope widens an app past its own tasks"
        );
    }

    #[test]
    fn dravrs_own_apps_reach_every_task_one_recording_no_client_included() {
        for client_id in [WEB_CLIENT_ID, MOBILE_CLIENT_ID] {
            let session = user_token(Some(client_id), OAuthScope::default_grant());
            assert!(session.task_reach().admits(Some(APP)), "{client_id}");
            assert!(session.task_reach().admits(None), "{client_id}");
        }
        let session = user_token(None, OAuthScope::ALL.to_vec());
        assert!(session.task_reach().admits(None), "a clientless session");
    }

    #[test]
    fn a_narrowed_token_naming_no_client_reaches_nothing() {
        let unnamed = user_token(None, OAuthScope::default_grant());
        assert!(
            !unnamed.task_reach().admits(None),
            "bug: a token naming no client reads a task recording none"
        );
        assert!(
            !unnamed.task_reach().admits(Some(APP)),
            "bug: a token naming no client reads an app's task"
        );
    }

    #[test]
    fn a_machine_client_reaches_the_tasks_made_with_it_alone() {
        let machine = machine_token(APP);
        assert!(
            machine.task_reach().admits(Some(APP)),
            "bug: a machine client lost its own task"
        );
        assert!(
            !machine.task_reach().admits(Some(OTHER_APP)),
            "bug: a machine client reads another client's task"
        );
        assert!(
            !machine.task_reach().admits(None),
            "bug: a machine client reads a task recording no client"
        );
    }

    #[test]
    fn a_new_task_records_its_client_and_grant_under_the_callers_own_key() {
        let app = user_token(Some(APP), OAuthScope::default_grant());
        assert_eq!(
            app.task_key(),
            user_task_key(app.user_id),
            "a user token's task is filed under the athlete, never a client"
        );
        assert_eq!(
            app.task_issuer(),
            Some(TaskIssuer {
                client_id: APP,
                grant_id: Some("grant-1"),
            }),
            "bug: the task does not record the app and grant that made it"
        );

        let machine = machine_token(APP);
        assert_eq!(
            machine.task_key(),
            APP,
            "bug: a machine client's task is not filed under the client"
        );
        assert_eq!(
            machine.task_issuer(),
            Some(TaskIssuer {
                client_id: APP,
                grant_id: None,
            }),
            "bug: a machine client's task does not record it as the issuer"
        );
    }
}
