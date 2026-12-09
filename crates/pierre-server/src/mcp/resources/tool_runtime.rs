// ABOUTME: ToolRuntime trait impl for ServerContext — narrow façade tools see during dispatch
// ABOUTME: Maps each ToolRuntime accessor to the corresponding Arc field or delegation method on ServerContext via the slice partition
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use super::ServerContext;
use crate::config::admin::AdminConfigService;
use dravr_arpenteur::OwnOverpass;
#[cfg(feature = "health-sync")]
use dravr_enforme::SyncOrchestrator;
use pierre_cache::Cache;
use pierre_config::environment::ServerConfig;
use pierre_contremaitre::cageux_config::CageuxConfigRegistry;
use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
use pierre_contremaitre::TrainingCatalogueRegistry;
use pierre_database::backends::factory::Database;
use pierre_database::database::repositories::AgentsRepository;
use pierre_database::repositories::ProviderPurge;
use pierre_database::RepositoryRegistry;
use pierre_fitness_compute::weather_clients::WeatherClients;
use pierre_llm::LlmProvider;
#[cfg(feature = "client-notifications")]
use pierre_notifications::NotificationService;
use pierre_providers::originals::OriginalsStore;
use pierre_providers::registry::ProviderRegistry;
use pierre_runtime_context::{AdminConfigLookup, DataContext};
#[cfg(all(feature = "client-messaging", feature = "client-groups"))]
use pierre_services::group_chat_poster::GroupChatPoster;
use pierre_services::live_activities::LiveActivityStore;
#[cfg(feature = "client-messaging")]
use pierre_services::user_routines::{BuiltinRoutines, RoutineScheduler};
use pierre_tool_runtime::guardian::Guardian;
#[cfg(all(feature = "client-messaging", feature = "client-chat"))]
use pierre_tool_runtime::private_asker::PrivateAsker;
use pierre_tool_runtime::registry::ToolRegistry;
#[cfg(feature = "client-messaging")]
use pierre_tool_runtime::runtime::BackfillNotifier;
use pierre_tool_runtime::runtime::{SessionLandedSink, ToolRuntime};
use pierre_tool_runtime::tool_selection::ToolSelectionService;
use std::sync::Arc;

impl ToolRuntime for ServerContext {
    fn database(&self) -> &Arc<Database> {
        &self.agent.database
    }

    fn repos(&self) -> &Arc<RepositoryRegistry> {
        &self.common.repos
    }

    fn live_activities(&self) -> &Arc<dyn LiveActivityStore> {
        &self.common.live_activities
    }

    fn provider_purge(&self) -> &Arc<dyn ProviderPurge> {
        &self.common.provider_purge
    }

    fn cache(&self) -> &Arc<Cache> {
        &self.common.cache
    }

    fn originals(&self) -> &Arc<OriginalsStore> {
        &self.common.originals
    }

    fn config(&self) -> &Arc<ServerConfig> {
        &self.common.config
    }

    fn provider_registry(&self) -> &Arc<ProviderRegistry> {
        &self.fitness.provider_registry
    }

    fn weather(&self) -> &Arc<WeatherClients> {
        &self.fitness.weather
    }

    fn own_overpass(&self) -> Option<&OwnOverpass> {
        self.fitness.own_overpass.as_ref()
    }

    fn cageux_config_registry(&self) -> &Arc<CageuxConfigRegistry> {
        &self.fitness.cageux_config_registry
    }

    fn admin_config(&self) -> Option<Arc<dyn AdminConfigLookup>> {
        let svc = self.agent.admin_config.as_ref()?;
        Some(Arc::<AdminConfigService>::clone(svc))
    }

    fn messaging_strings_registry(&self) -> &Arc<MessagingStringsRegistry> {
        &self.mcp.messaging_strings_registry
    }

    fn guardian(&self) -> Arc<Guardian> {
        self.fitness.guardian_config_registry.current_guardian()
    }

    fn tool_registry(&self) -> &Arc<ToolRegistry> {
        &self.mcp.tool_registry
    }

    fn tool_selection(&self) -> &Arc<ToolSelectionService> {
        &self.mcp.tool_selection
    }

    fn agents_manager(&self) -> &dyn AgentsRepository {
        Self::agents_manager(self)
    }

    fn llm_provider(&self) -> Option<&Arc<dyn LlmProvider>> {
        self.common.llm_provider.as_ref()
    }

    fn evidence_registry(&self) -> &Arc<pierre_contremaitre::EvidenceRegistry> {
        &self.mcp.evidence_registry
    }

    fn training_catalogue(&self) -> &Arc<TrainingCatalogueRegistry> {
        &self.mcp.training_catalogue_registry
    }

    #[cfg(feature = "client-messaging")]
    fn backfill_notifier(&self) -> Option<&Arc<dyn BackfillNotifier>> {
        self.mcp.backfill_notifier.as_ref()
    }

    #[cfg(all(feature = "client-messaging", feature = "client-groups"))]
    fn group_chat_poster(&self) -> Option<&Arc<dyn GroupChatPoster>> {
        Some(&self.mcp.group_chat_poster)
    }

    #[cfg(all(feature = "client-messaging", feature = "client-chat"))]
    fn private_asker(&self) -> Option<&Arc<dyn PrivateAsker>> {
        self.mcp.private_asker.get()
    }

    #[cfg(feature = "client-messaging")]
    fn routine_scheduler(&self) -> Option<&dyn RoutineScheduler> {
        self.mcp
            .routines
            .get()
            .map(|engine| -> &dyn RoutineScheduler { engine.as_ref() })
    }

    #[cfg(feature = "client-messaging")]
    fn builtin_routines(&self) -> Option<&dyn BuiltinRoutines> {
        Some(self)
    }

    fn session_landed_sink(&self) -> Option<Arc<dyn SessionLandedSink>> {
        Some(self.mcp.session_landed.clone())
    }

    fn data(&self) -> DataContext {
        Self::data(self)
    }

    #[cfg(feature = "client-notifications")]
    fn notification_service(&self) -> Option<&Arc<NotificationService>> {
        self.common.notification_service.as_ref()
    }

    #[cfg(feature = "health-sync")]
    fn sync_orchestrator(&self) -> Option<&Arc<SyncOrchestrator>> {
        self.fitness.sync_orchestrator.as_ref()
    }
}
