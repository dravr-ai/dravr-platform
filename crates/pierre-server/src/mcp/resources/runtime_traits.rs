// ABOUTME: pierre_runtime_context::*Ctx trait impls projecting ServerContext onto narrow per-subsystem facades
// ABOUTME: Each impl exposes only the Arc handles a downstream route/service crate needs (auth, billing, identity, dashboard, mcp-dispatch, a2a, agents, social, command)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use super::ServerContext;
use crate::config::admin::AdminConfigService;
#[cfg(feature = "client-messaging")]
use crate::services::user_approval_notifier::ApprovalNotifier;
use dravr_tronc::http_client::guard::FetchPolicy;
use pierre_auth::admin::jwks::JwksManager;
use pierre_auth::auth::{AuthManager, AuthResult};
#[cfg(feature = "protocol-a2a")]
use pierre_auth::config::OAuth2ServerConfig;
use pierre_auth::security::csrf::CsrfTokenManager;
use pierre_config::security::llm_base_url_policy as config_llm_base_url_policy;
use pierre_core::billing::BillingProvider;
use pierre_core::errors::AppResult;
use pierre_database::backends::factory::Database;
use pierre_database::RepositoryRegistry;
use pierre_llm::config::LlmChain;
use pierre_services::user_approval::{ApprovalNotifierSource, UserApprovalNotifier};
use serde_json::Value;
#[cfg(feature = "protocol-a2a")]
use std::future::Future;
#[cfg(feature = "protocol-a2a")]
use std::pin::Pin;
use std::sync::Arc;

#[async_trait::async_trait]
impl pierre_runtime_context::MiddlewareCtx for ServerContext {
    fn auth_manager(&self) -> &Arc<AuthManager> {
        &self.auth.auth_manager
    }

    fn jwks_manager(&self) -> &Arc<JwksManager> {
        &self.auth.jwks_manager
    }

    fn repos(&self) -> &Arc<RepositoryRegistry> {
        &self.common.repos
    }

    fn csrf_manager(&self) -> &Arc<CsrfTokenManager> {
        &self.auth.csrf_manager
    }

    fn llm_base_url_policy(&self) -> &FetchPolicy {
        config_llm_base_url_policy()
    }

    fn llm_chain(&self) -> &LlmChain {
        &self.common.config.llm_chain
    }

    async fn authenticate_request(&self, auth_header: Option<&str>) -> AppResult<AuthResult> {
        self.auth
            .auth_middleware
            .authenticate_request(auth_header)
            .await
    }

    async fn authenticate_request_owing_terms(
        &self,
        auth_header: Option<&str>,
    ) -> AppResult<AuthResult> {
        self.auth
            .auth_middleware
            .authenticate_request_value_owing_terms(auth_header)
            .await
    }

    async fn authenticate_request_any_approval(
        &self,
        auth_header: Option<&str>,
    ) -> AppResult<AuthResult> {
        self.auth
            .auth_middleware
            .authenticate_request_value_any_approval(auth_header)
            .await
    }
}

impl pierre_runtime_context::BillingCtx for ServerContext {
    fn billing_provider(&self) -> &Arc<dyn BillingProvider> {
        &self.billing.billing_provider
    }

    fn repos(&self) -> &Arc<RepositoryRegistry> {
        &self.common.repos
    }

    #[cfg(feature = "tools-groups")]
    fn athlete_billing(&self) -> Option<&Arc<pierre_runtime_context::AthleteBilling>> {
        Some(self.common.group_service.athlete_billing())
    }

    #[cfg(not(feature = "tools-groups"))]
    fn athlete_billing(&self) -> Option<&Arc<pierre_runtime_context::AthleteBilling>> {
        None
    }

    fn admin_config(&self) -> Option<Arc<dyn pierre_runtime_context::AdminConfigLookup>> {
        let svc = self.agent.admin_config.as_ref()?;
        Some(Arc::<AdminConfigService>::clone(svc))
    }

    fn billing_return_origins(&self) -> &[String] {
        &self
            .common
            .config
            .oauth2_server
            .first_party_redirects
            .web_origins
    }
}

/// The billing webhook's notifier for an account a payment activates: the one
/// every approval surface tells the user through.
impl ApprovalNotifierSource for ServerContext {
    #[cfg(feature = "client-messaging")]
    fn approval_notifier(&self) -> Option<Arc<dyn UserApprovalNotifier>> {
        Some(ApprovalNotifier::from_context(self))
    }

    #[cfg(not(feature = "client-messaging"))]
    fn approval_notifier(&self) -> Option<Arc<dyn UserApprovalNotifier>> {
        None
    }
}

impl pierre_runtime_context::IdentityCtx for ServerContext {
    fn repos(&self) -> &Arc<RepositoryRegistry> {
        &self.common.repos
    }

    fn oauth_callback_uri(&self, provider: &str) -> String {
        self.common.config.provider_callback_uri(provider)
    }
}

impl pierre_runtime_context::DashboardCtx for ServerContext {
    fn repos(&self) -> &Arc<RepositoryRegistry> {
        &self.common.repos
    }
}

impl pierre_runtime_context::McpDispatchCtx for ServerContext {
    fn auth_manager(&self) -> &Arc<AuthManager> {
        &self.auth.auth_manager
    }

    fn jwks_manager(&self) -> &Arc<JwksManager> {
        &self.auth.jwks_manager
    }

    fn repos(&self) -> &Arc<RepositoryRegistry> {
        &self.common.repos
    }
}

#[cfg(feature = "protocol-a2a")]
impl pierre_runtime_context::A2ACtx for ServerContext {
    fn auth_manager(&self) -> &Arc<AuthManager> {
        &self.auth.auth_manager
    }

    fn jwks_manager(&self) -> &Arc<JwksManager> {
        &self.auth.jwks_manager
    }

    fn repos(&self) -> &Arc<RepositoryRegistry> {
        &self.common.repos
    }

    fn oauth2_server_config(&self) -> &OAuth2ServerConfig {
        &self.common.config.oauth2_server
    }

    fn spawn_detached_task(&self, task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) {
        self.common.turns.spawn(task);
    }
}

// NOTE: this `AdminConfigLookup` impl is on `AdminConfigService`, not
// `ServerContext`. It conceptually belongs alongside `AdminConfigService`
// (crate::config::admin) — kept here for now to avoid expanding the scope of
// the resources.rs decomposition.
#[async_trait::async_trait]
impl pierre_runtime_context::AdminConfigLookup for AdminConfigService {
    async fn get_value(
        &self,
        key: &str,
        scope: pierre_runtime_context::ConfigLookupScope<'_>,
    ) -> AppResult<Option<Value>> {
        Self::get_value(self, key, scope).await
    }

    async fn get_override_value(
        &self,
        key: &str,
        scope: pierre_runtime_context::ConfigLookupScope<'_>,
    ) -> AppResult<Option<Value>> {
        Self::get_override_value(self, key, scope).await
    }
}

impl pierre_runtime_context::AgentsCtx for ServerContext {
    fn database(&self) -> &Arc<Database> {
        &self.agent.database
    }

    fn admin_config(&self) -> Option<Arc<dyn pierre_runtime_context::AdminConfigLookup>> {
        let svc = self.agent.admin_config.as_ref()?;
        Some(Arc::<AdminConfigService>::clone(svc))
    }

    #[cfg(feature = "client-notifications")]
    fn notification_service(&self) -> Option<&Arc<pierre_notifications::NotificationService>> {
        self.common.notification_service.as_ref()
    }

    fn chat_provider(&self) -> Option<&Arc<pierre_llm::ChatProvider>> {
        self.common.chat_provider.as_ref()
    }

    fn llm_provider(&self) -> Option<&Arc<dyn pierre_llm::LlmProvider>> {
        self.common.llm_provider.as_ref()
    }

    fn agent_rerank_prompt(&self) -> String {
        self.mcp.prompt_registry.agent_rerank_prompt()
    }
}

#[cfg(all(feature = "client-groups", feature = "client-notifications"))]
mod groups_ctx_impl {
    use super::ServerContext;
    use async_trait::async_trait;
    use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
    use pierre_groups::GroupService;
    use pierre_notifications::NotificationService;
    use pierre_runtime_context::{GroupsCtx, ProviderConnectLog};
    use std::sync::Arc;

    #[async_trait]
    impl GroupsCtx for ServerContext {
        fn notification_service(&self) -> Option<&Arc<NotificationService>> {
            self.common.notification_service.as_ref()
        }

        fn group_service(&self) -> &Arc<GroupService> {
            &self.common.group_service
        }

        fn connect_log(&self) -> &Arc<dyn ProviderConnectLog> {
            &self.common.connect_log
        }

        fn messaging_strings_registry(&self) -> &Arc<MessagingStringsRegistry> {
            &self.mcp.messaging_strings_registry
        }

        async fn admin_config_get(
            &self,
            key: &str,
            tenant_id: Option<&str>,
        ) -> Option<serde_json::Value> {
            let service = self.agent.admin_config.as_ref()?;
            let scope = pierre_runtime_context::ConfigLookupScope {
                user_id: None,
                tenant_id,
            };
            service.get_value(key, scope).await.ok().flatten()
        }
    }
}

// `CommandCtx` is gated on `slash-commands` because the trait is consumed
// only by `pierre-commands`, which is itself an optional dep behind that
// flag. With the flag off the slash-command dispatcher / handlers never link,
// so the impl carries no value.
#[cfg(feature = "slash-commands")]
mod command_ctx_impl {
    use super::ServerContext;
    use crate::config::admin::AdminConfigService;
    use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
    use pierre_database::RepositoryRegistry;
    use pierre_groups::GroupService;
    use pierre_llm::{ChatProvider, LlmProvider};
    use pierre_runtime_context::{AdminConfigLookup, CommandCtx};
    use std::sync::Arc;

    impl CommandCtx for ServerContext {
        fn repos(&self) -> &Arc<RepositoryRegistry> {
            &self.common.repos
        }

        fn group_service(&self) -> &Arc<GroupService> {
            &self.common.group_service
        }

        fn messaging_strings_registry(&self) -> &Arc<MessagingStringsRegistry> {
            &self.mcp.messaging_strings_registry
        }

        fn admin_config(&self) -> Option<Arc<dyn AdminConfigLookup>> {
            let svc = self.agent.admin_config.as_ref()?;
            Some(Arc::<AdminConfigService>::clone(svc))
        }

        fn chat_provider(&self) -> Option<&Arc<ChatProvider>> {
            self.common.chat_provider.as_ref()
        }

        fn llm_provider(&self) -> Option<&Arc<dyn LlmProvider>> {
            self.common.llm_provider.as_ref()
        }

        fn agent_generation_prompt(&self) -> String {
            Self::agent_generation_prompt(self)
        }
    }
}
