// ABOUTME: What each tool a chat turn calls is doing, in the athlete's words — the one table every client reads
// ABOUTME: A tool progress frame and a finished turn's telemetry carry the step key, so no client keeps its own copy

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The step a tool call is, as the athlete reads it while a turn runs.
//!
//! A tool's own name (`get_group_member_activities`) is plumbing: the turn
//! trail says what the step does for the athlete ("Reading a member's
//! activities"). The server decides it here, once, and sends the catalogue
//! key on every tool `progress` frame (`step`) and in a finished turn's
//! telemetry (`tool_steps`); the web and the native iOS app translate the
//! key and never map a tool name themselves (carnet#1887).
//!
//! The table covers every tool a chat turn can call
//! ([`ToolRegistry::chat_callable_schemas`]) and nothing else, which
//! `turn_step_coverage_test` in pierre-server holds both ways. A name it does
//! not know reads as [`TurnStep::LookingUp`] — never as the name itself.
//!
//! [`ToolRegistry::chat_callable_schemas`]: crate::registry::ToolRegistry::chat_callable_schemas

/// What a tool call does for the athlete, as one catalogue key
/// (`chat.turn.step.*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TurnStep {
    /// A tool the table does not name: the generic step.
    LookingUp,
    /// Reading the athlete's own activities.
    ReadActivities,
    /// Reading a group member's activities.
    ReadMemberActivities,
    /// Reading the athlete's training history and load.
    ReadHistory,
    /// Reading recovery and sleep.
    ReadRecovery,
    /// Reading the athlete's profile and physiology.
    ReadProfile,
    /// Reading a group's roster.
    ReadGroup,
    /// Choosing how to build a plan.
    ChoosePlanApproach,
    /// Reading the plan.
    ReadPlan,
    /// Picking workouts.
    PickWorkouts,
    /// Saving the plan.
    SavePlan,
    /// Saving a workout to the library.
    SaveToLibrary,
    /// Checking the weather.
    CheckWeather,
    /// Working out nutrition.
    Nutrition,
    /// Predicting performance.
    Predict,
    /// Updating the calendar.
    UpdateCalendar,
    /// Syncing provider data.
    SyncData,
    /// Checking connections.
    CheckConnections,
    /// Connecting or disconnecting a provider.
    ManageConnection,
    /// Updating the profile.
    UpdateProfile,
    /// Setting a goal.
    SetGoal,
    /// Reviewing goals.
    ReviewGoals,
    /// Updating the agent's notes.
    UpdateNotes,
    /// Reviewing the agent's notes.
    ReviewNotes,
    /// Answering the person privately (carnet#2048).
    AnswerPrivately,
    /// Recommending.
    Recommend,
    /// Finding routes.
    FindRoutes,
    /// Working with recipes.
    Recipes,
    /// Deleting a recipe.
    DeleteRecipe,
    /// Looking up food.
    LookUpFood,
    /// Choosing mobility work.
    ChooseMobility,
    /// Browsing the agent store.
    BrowseAgents,
    /// Adding an agent.
    AddAgent,
    /// Linking a member.
    LinkMember,
}

impl TurnStep {
    /// Every step, the generic one first.
    pub const ALL: &'static [Self] = &[
        Self::LookingUp,
        Self::ReadActivities,
        Self::ReadMemberActivities,
        Self::ReadHistory,
        Self::ReadRecovery,
        Self::ReadProfile,
        Self::ReadGroup,
        Self::ChoosePlanApproach,
        Self::ReadPlan,
        Self::PickWorkouts,
        Self::SavePlan,
        Self::SaveToLibrary,
        Self::CheckWeather,
        Self::Nutrition,
        Self::Predict,
        Self::UpdateCalendar,
        Self::SyncData,
        Self::CheckConnections,
        Self::ManageConnection,
        Self::UpdateProfile,
        Self::SetGoal,
        Self::ReviewGoals,
        Self::UpdateNotes,
        Self::ReviewNotes,
        Self::AnswerPrivately,
        Self::Recommend,
        Self::FindRoutes,
        Self::Recipes,
        Self::DeleteRecipe,
        Self::LookUpFood,
        Self::ChooseMobility,
        Self::BrowseAgents,
        Self::AddAgent,
        Self::LinkMember,
    ];

    /// The step's catalogue key, as the wire carries it.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::LookingUp => "chat.turn.step.lookingUp",
            Self::ReadActivities => "chat.turn.step.readActivities",
            Self::ReadMemberActivities => "chat.turn.step.readMemberActivities",
            Self::ReadHistory => "chat.turn.step.readHistory",
            Self::ReadRecovery => "chat.turn.step.readRecovery",
            Self::ReadProfile => "chat.turn.step.readProfile",
            Self::ReadGroup => "chat.turn.step.readGroup",
            Self::ChoosePlanApproach => "chat.turn.step.choosePlanApproach",
            Self::ReadPlan => "chat.turn.step.readPlan",
            Self::PickWorkouts => "chat.turn.step.pickWorkouts",
            Self::SavePlan => "chat.turn.step.savePlan",
            Self::SaveToLibrary => "chat.turn.step.saveToLibrary",
            Self::CheckWeather => "chat.turn.step.checkWeather",
            Self::Nutrition => "chat.turn.step.nutrition",
            Self::Predict => "chat.turn.step.predict",
            Self::UpdateCalendar => "chat.turn.step.updateCalendar",
            Self::SyncData => "chat.turn.step.syncData",
            Self::CheckConnections => "chat.turn.step.checkConnections",
            Self::ManageConnection => "chat.turn.step.manageConnection",
            Self::UpdateProfile => "chat.turn.step.updateProfile",
            Self::SetGoal => "chat.turn.step.setGoal",
            Self::ReviewGoals => "chat.turn.step.reviewGoals",
            Self::UpdateNotes => "chat.turn.step.updateNotes",
            Self::ReviewNotes => "chat.turn.step.reviewNotes",
            Self::AnswerPrivately => "chat.turn.step.answerPrivately",
            Self::Recommend => "chat.turn.step.recommend",
            Self::FindRoutes => "chat.turn.step.findRoutes",
            Self::Recipes => "chat.turn.step.recipes",
            Self::DeleteRecipe => "chat.turn.step.deleteRecipe",
            Self::LookUpFood => "chat.turn.step.lookUpFood",
            Self::ChooseMobility => "chat.turn.step.chooseMobility",
            Self::BrowseAgents => "chat.turn.step.browseAgents",
            Self::AddAgent => "chat.turn.step.addAgent",
            Self::LinkMember => "chat.turn.step.linkMember",
        }
    }
}

/// The step each tool a chat turn can call is — the one table.
pub const TOOL_STEPS: &[(&str, TurnStep)] = &[
    ("get_activities", TurnStep::ReadActivities),
    ("get_activity_intelligence", TurnStep::ReadActivities),
    ("analyze_activity", TurnStep::ReadActivities),
    ("compare_activities", TurnStep::ReadActivities),
    ("extract_activity_streams", TurnStep::ReadActivities),
    ("get_heart_rate_series", TurnStep::ReadActivities),
    ("get_segment_history", TurnStep::ReadActivities),
    ("calculate_metrics", TurnStep::ReadActivities),
    ("export_intervals", TurnStep::ReadActivities),
    ("export_routes", TurnStep::ReadActivities),
    ("export_latest_snapshot", TurnStep::ReadActivities),
    (
        "get_group_member_activities",
        TurnStep::ReadMemberActivities,
    ),
    ("get_training_history", TurnStep::ReadHistory),
    ("compute_training_history", TurnStep::ReadHistory),
    ("get_stats", TurnStep::ReadHistory),
    ("query_activities", TurnStep::ReadHistory),
    ("analyze_performance_trends", TurnStep::ReadHistory),
    ("analyze_training_load", TurnStep::ReadHistory),
    ("calculate_fitness_score", TurnStep::ReadHistory),
    ("detect_patterns", TurnStep::ReadHistory),
    ("get_recovery_metrics", TurnStep::ReadRecovery),
    ("calculate_recovery_score", TurnStep::ReadRecovery),
    ("get_sleep_sessions", TurnStep::ReadRecovery),
    ("analyze_sleep_quality", TurnStep::ReadRecovery),
    ("get_health_snapshots", TurnStep::ReadRecovery),
    ("track_sleep_trends", TurnStep::ReadRecovery),
    ("optimize_sleep_schedule", TurnStep::ReadRecovery),
    ("get_athlete", TurnStep::ReadProfile),
    ("get_health_records", TurnStep::ReadProfile),
    ("estimate_lactate_thresholds", TurnStep::ReadProfile),
    ("export_dossier", TurnStep::ReadProfile),
    ("set_physiology", TurnStep::UpdateProfile),
    ("import_provider_thresholds", TurnStep::UpdateProfile),
    ("set_preferred_calendar", TurnStep::UpdateProfile),
    ("name_place", TurnStep::UpdateProfile),
    ("get_roster_overview", TurnStep::ReadGroup),
    ("get_provider_roster", TurnStep::ReadGroup),
    ("propose_athlete_link", TurnStep::LinkMember),
    ("recommend_plan_flavour", TurnStep::ChoosePlanApproach),
    ("get_training_plan", TurnStep::ReadPlan),
    ("get_planned_workouts", TurnStep::ReadPlan),
    ("get_group_member_plan_status", TurnStep::ReadPlan),
    ("list_workout_templates", TurnStep::PickWorkouts),
    ("save_training_plan", TurnStep::SavePlan),
    ("publish_training_plan", TurnStep::SavePlan),
    ("save_workout_to_library", TurnStep::SaveToLibrary),
    ("prescribe_workout", TurnStep::UpdateCalendar),
    ("push_training_plan", TurnStep::UpdateCalendar),
    ("withdraw_prescribed_workout", TurnStep::UpdateCalendar),
    ("record_session_done", TurnStep::UpdateCalendar),
    ("import_activities", TurnStep::UpdateCalendar),
    ("get_weather_forecast", TurnStep::CheckWeather),
    ("analyze_weather_impact", TurnStep::CheckWeather),
    ("discover_routes", TurnStep::FindRoutes),
    ("compose_route", TurnStep::FindRoutes),
    ("calculate_daily_nutrition", TurnStep::Nutrition),
    ("analyze_meal_nutrition", TurnStep::Nutrition),
    ("get_nutrient_timing", TurnStep::Nutrition),
    ("search_food", TurnStep::LookUpFood),
    ("get_food_details", TurnStep::LookUpFood),
    ("get_recipe", TurnStep::Recipes),
    ("get_recipe_constraints", TurnStep::Recipes),
    ("list_recipes", TurnStep::Recipes),
    ("search_recipes", TurnStep::Recipes),
    ("validate_recipe", TurnStep::Recipes),
    ("save_recipe", TurnStep::Recipes),
    ("delete_recipe", TurnStep::DeleteRecipe),
    ("list_stretching_exercises", TurnStep::ChooseMobility),
    ("get_stretching_exercise", TurnStep::ChooseMobility),
    ("suggest_stretches_for_activity", TurnStep::ChooseMobility),
    ("list_yoga_poses", TurnStep::ChooseMobility),
    ("get_yoga_pose", TurnStep::ChooseMobility),
    ("suggest_yoga_sequence", TurnStep::ChooseMobility),
    ("predict_performance", TurnStep::Predict),
    ("analyze_goal_feasibility", TurnStep::Predict),
    ("estimate_vo2max", TurnStep::Predict),
    ("set_goal", TurnStep::SetGoal),
    ("suggest_goals", TurnStep::ReviewGoals),
    ("track_progress", TurnStep::ReviewGoals),
    ("generate_recommendations", TurnStep::Recommend),
    ("suggest_rest_day", TurnStep::Recommend),
    ("remember_fact", TurnStep::UpdateNotes),
    ("answer_privately", TurnStep::AnswerPrivately),
    ("commitment_create", TurnStep::UpdateNotes),
    ("commitment_cancel", TurnStep::UpdateNotes),
    ("recall_user_memory", TurnStep::ReviewNotes),
    ("list_coaching_playbooks", TurnStep::ReviewNotes),
    ("refresh_provider_data", TurnStep::SyncData),
    ("get_connection_status", TurnStep::CheckConnections),
    ("get_data_freshness", TurnStep::CheckConnections),
    ("list_data_sources", TurnStep::CheckConnections),
    ("connect_provider", TurnStep::ManageConnection),
    ("disconnect_provider", TurnStep::ManageConnection),
    ("browse_agent_store", TurnStep::BrowseAgents),
    ("search_agent_store", TurnStep::BrowseAgents),
    ("install_agent_from_store", TurnStep::AddAgent),
    ("activate_agent", TurnStep::AddAgent),
];

/// The step a tool call is, from the name or title the call reports.
///
/// The API and CLI loops report the tool's bare name. A runner may qualify it
/// (`pierre__get_training_plan`, `mcp/get_recipe_constraints`), so when no
/// name matches exactly, the longest known name inside the title wins — the
/// most specific tool, never a shorter one it contains. A name counts only
/// where a word starts: `deactivate_agent` is not `activate_agent`. A title
/// naming no known tool is [`TurnStep::LookingUp`].
#[must_use]
pub fn for_tool(title: &str) -> TurnStep {
    if let Some((_, step)) = TOOL_STEPS.iter().find(|(name, _)| *name == title) {
        return *step;
    }
    let lowered = title.to_lowercase();
    TOOL_STEPS
        .iter()
        .filter(|(name, _)| names_tool(&lowered, name))
        .max_by_key(|(name, _)| name.len())
        .map_or(TurnStep::LookingUp, |(_, step)| *step)
}

/// Whether `title` holds `tool` at its start or after a separator.
fn names_tool(title: &str, tool: &str) -> bool {
    title
        .match_indices(tool)
        .any(|(at, _)| !title[..at].ends_with(|before: char| before.is_alphanumeric()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// Assert each title reads as its step; a mismatch is a bug in the table or the lookup.
    fn assert_steps(cases: &[(&str, TurnStep)]) {
        for (title, step) in cases {
            assert_eq!(
                for_tool(title),
                *step,
                "a bug: {title:?} reads as the wrong step"
            );
        }
    }

    #[test]
    fn a_bare_name_reads_as_its_step() {
        assert_steps(&[
            (
                "get_group_member_activities",
                TurnStep::ReadMemberActivities,
            ),
            ("recommend_plan_flavour", TurnStep::ChoosePlanApproach),
            ("save_workout_to_library", TurnStep::SaveToLibrary),
            ("delete_recipe", TurnStep::DeleteRecipe),
        ]);
    }

    #[test]
    fn a_runner_qualified_title_reads_as_the_most_specific_tool_it_names() {
        assert_steps(&[
            ("pierre__push_training_plan", TurnStep::UpdateCalendar),
            ("mcp/get_recipe_constraints", TurnStep::Recipes),
            ("pierre__install_agent_from_store", TurnStep::AddAgent),
            ("mcp/browse_agent_store", TurnStep::BrowseAgents),
            ("pierre__activate_agent", TurnStep::AddAgent),
            (
                "pierre__get_group_member_activities",
                TurnStep::ReadMemberActivities,
            ),
            ("Pierre__Get_Training_Plan", TurnStep::ReadPlan),
        ]);
    }

    #[test]
    fn a_name_no_tool_answers_to_is_the_generic_step() {
        assert_steps(&[
            ("frobnicate_widgets", TurnStep::LookingUp),
            ("deactivate_agent", TurnStep::LookingUp),
            ("pierre__deactivate_agent", TurnStep::LookingUp),
            ("", TurnStep::LookingUp),
        ]);
    }

    #[test]
    fn every_step_has_its_own_key_in_the_turn_step_namespace() {
        let keys: HashSet<&str> = TurnStep::ALL.iter().map(|step| step.key()).collect();
        assert_eq!(keys.len(), TurnStep::ALL.len(), "two steps share a key");
        assert!(keys.iter().all(|key| key.starts_with("chat.turn.step.")));
    }

    #[test]
    fn the_table_names_each_tool_once() {
        let names: HashSet<&str> = TOOL_STEPS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names.len(), TOOL_STEPS.len(), "a tool is listed twice");
        assert!(
            TOOL_STEPS
                .iter()
                .all(|(_, step)| *step != TurnStep::LookingUp),
            "a listed tool names a real step, never the generic one"
        );
    }
}
