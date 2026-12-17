// ABOUTME: Service-layer resolution of the `ChatProvider` singleton, tenant BYO providers and the health probe
// ABOUTME: Lives in services so the routes layer depends on it, never the other way around
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Chat provider factory.
//!
//! Resolves the boot-built [`ChatProvider`] singleton for callers, builds a
//! tenant's own provider from stored credentials, and runs the LLM health
//! probe: once before the listener binds ([`run_boot_llm_probe`]), and again
//! from the turn gate while the chain reads `Unhealthy` ([`recover_if_due`]),
//! so no probe needs CPU between requests (carnet#1352). Lives in the service
//! layer so downstream services (chat pipeline, memory extraction) can use it
//! without importing from `crate::routes`, and so the routes layer can depend
//! on the services layer — not the other way around.

use secrecy::ExposeSecret;
use std::sync::Arc;

use pierre_auth::tenant::llm_manager::{LlmCredentials, LlmProvider as TenantLlmProvider};
use pierre_core::errors::AppError;
use pierre_llm::{http_env, ChatProvider, LlmProvider};
use tracing::info;

mod probe;
mod probe_ledger;
mod tier_report;

pub use probe::{
    recover_if_due, run_boot_llm_probe, should_skip_probe, spawn_periodic_llm_probe,
    BOOT_PROBE_BUDGET, LLM_PROBE_INTERVAL_ENV_VAR,
};
pub use probe_ledger::record_tier_checks;

/// Return the [`ChatProvider`] singleton resolved from the two provider
/// handles a `ServerContext` carries.
///
/// This is the preferred accessor for any handler / service / background
/// task that needs to issue an LLM call. Cloning an `Arc` is cheap and
/// keeps every consumer pointed at the same provider instance so the
/// embacle Copilot runner's long-lived runtime child (`copilot --acp` or
/// `copilot-runtime`) + cached GitHub→Copilot OAuth token are reused instead
/// of torn down and rebuilt per call.
///
/// Resolution order — **NEVER falls through to per-call
/// [`ChatProvider::from_chain`]**:
///
/// 1. `chat_provider` singleton (production path)
/// 2. `llm_provider` wrapped in [`ChatProvider::Custom`]
///    (test path — fixtures inject a mock via
///    `ServerContextOptions::with_llm_provider`)
/// 3. Otherwise: return [`AppError::internal`] — no silent copilot spawn
///
/// A per-call provider build was a footgun: under load (`cargo
/// test` running 30+ chat-touching tests with `--test-threads=4`, Cloud
/// Run's 5-min probe firing N times) each fallback spawned `copilot
/// --acp` and ran the GitHub→Copilot OAuth token exchange, which burned
/// `ChefFamille`'s shared 5000/hr GitHub REST budget in minutes and tripped
/// Copilot-internal per-PAT throttling that takes ~1 hour to recover.
/// Erroring fast pushes the failure to test setup / wiring instead.
///
/// # Errors
///
/// Returns [`AppError::internal`] when both `chat_provider` and
/// `llm_provider` are `None`. Callers should treat this as a wiring bug,
/// not a transient failure.
pub fn chat_provider_from_resources_arc(
    chat_provider: Option<&Arc<ChatProvider>>,
    llm_provider: Option<&Arc<dyn LlmProvider>>,
) -> Result<Arc<ChatProvider>, AppError> {
    if let Some(cp) = chat_provider {
        return Ok(Arc::clone(cp));
    }
    if let Some(llm) = llm_provider {
        return Ok(Arc::new(ChatProvider::Custom(Arc::clone(llm))));
    }
    Err(AppError::internal(
        "No ChatProvider configured on ServerContext — \
         wire one via ServerContextOptions::with_chat_provider (production) \
         or ::with_llm_provider (tests). Per-call ChatProvider::from_chain() \
         is intentionally disabled here to prevent copilot --acp spawn storms.",
    ))
}

/// Whether [`chat_provider_from_credentials`] builds a provider for a stored
/// credential of `provider`.
///
/// The BYO resolver asks this before it reads a tenant's stored key: a
/// credential no provider is built for would otherwise be decrypted and then
/// dropped on every turn. `OpenAi` and `Anthropic` keys are accepted by the
/// LLM settings, but pierre-llm builds neither from a tenant's key — the
/// platform's own Anthropic tier runs on the deployment's keys.
pub(crate) const fn builds_from_credentials(provider: TenantLlmProvider) -> bool {
    match provider {
        TenantLlmProvider::Gemini
        | TenantLlmProvider::Groq
        | TenantLlmProvider::Cohere
        | TenantLlmProvider::Local => true,
        TenantLlmProvider::OpenAi | TenantLlmProvider::Anthropic => false,
    }
}

/// Construct a [`ChatProvider`] from already-resolved tenant LLM credentials.
///
/// Used by the LLM-settings test endpoint after the caller has loaded
/// credentials via [`pierre_auth::tenant::llm_manager::TenantLlmManager`] —
/// this fn picks the right embacle HTTP provider for the credential's
/// `provider` field and applies any provider-specific knobs (default model,
/// local-LLM base URL, etc.) through [`pierre_llm::http_env`].
///
/// # Errors
///
/// Returns [`AppError::config`] when the credential references a provider
/// that pierre-llm does not build a `ChatProvider` for — every one for which
/// `builds_from_credentials` answers `false` (`OpenAi`, `Anthropic`).
pub fn chat_provider_from_credentials(
    credentials: LlmCredentials,
) -> Result<ChatProvider, AppError> {
    info!(
        "Creating {} provider from {} credentials",
        credentials.provider, credentials.source
    );

    match credentials.provider {
        TenantLlmProvider::Gemini => Ok(ChatProvider::Embacle(http_env::gemini_with_key(
            credentials.api_key.expose_secret(),
            credentials.default_model,
        )?)),
        TenantLlmProvider::Groq => Ok(ChatProvider::Embacle(http_env::groq_with_key(
            credentials.api_key.expose_secret().to_owned(),
            credentials.default_model,
        ))),
        TenantLlmProvider::Cohere => Ok(ChatProvider::Embacle(http_env::cohere_with_key(
            credentials.api_key.expose_secret().to_owned(),
            credentials.default_model,
        ))),
        TenantLlmProvider::Local => {
            let base_url = credentials
                .base_url
                .unwrap_or_else(|| "http://localhost:11434/v1".to_owned());
            let model = credentials
                .default_model
                .unwrap_or_else(|| "qwen2.5:14b-instruct".to_owned());
            let api_key = Some(credentials.api_key).filter(|key| !key.expose_secret().is_empty());
            Ok(ChatProvider::Embacle(http_env::local_from_credentials(
                base_url,
                api_key.as_ref().map(|s| s.expose_secret().to_owned()),
                model,
            )))
        }
        TenantLlmProvider::OpenAi | TenantLlmProvider::Anthropic => Err(AppError::config(format!(
            "{} provider is not yet supported. Use Gemini, Groq, Cohere, or Local.",
            credentials.provider
        ))),
    }
}

#[cfg(test)]
mod tests {
    use pierre_auth::tenant::llm_manager::{
        CredentialSource, LlmCredentials, LlmProvider as TenantLlmProvider,
    };
    use pierre_core::models::TenantId;
    use secrecy::SecretString;
    use uuid::Uuid;

    use super::{builds_from_credentials, chat_provider_from_credentials};

    /// The predicate the BYO resolver asks is the factory's own answer, for
    /// every provider a tenant can store a key for.
    #[test]
    fn builds_from_credentials_agrees_with_the_factory() {
        for provider in [
            TenantLlmProvider::Gemini,
            TenantLlmProvider::Groq,
            TenantLlmProvider::OpenAi,
            TenantLlmProvider::Anthropic,
            TenantLlmProvider::Cohere,
            TenantLlmProvider::Local,
        ] {
            let built = chat_provider_from_credentials(LlmCredentials {
                tenant_id: TenantId::from_uuid(Uuid::new_v4()),
                user_id: None,
                provider,
                api_key: SecretString::from("test-key"),
                base_url: None,
                default_model: Some("test-model".to_owned()),
                source: CredentialSource::TenantDefault,
            });
            assert_eq!(
                builds_from_credentials(provider),
                built.is_ok(),
                "{provider}: the predicate and the factory disagree"
            );
        }
    }
}
