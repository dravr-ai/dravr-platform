// ABOUTME: The get_activities tool's MCP definition: its arguments and their descriptions.
// ABOUTME: Kept apart from the execution path so the schema reads on its own.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;

use dravr_tronc::mcp::schema::Tool;
use pierre_mcp_schema::PropertySchema;

use crate::annotations::{annotations, Effect, Reach};
use crate::conversions::{
    answers_with, format_property, object_schema, task_capable, tool_definition,
};
use crate::implementations::activities_output::GetActivitiesResult;
use crate::protocol::provider_helpers::PROVIDER_ARGUMENT;

/// The definition `GetActivitiesTool` advertises: every argument is optional.
pub(crate) fn get_activities_definition() -> Tool {
    let mut properties = HashMap::new();

    properties.insert(
        "provider".to_owned(),
        PropertySchema {
            property_type: "string".to_owned(),
            description: Some(PROVIDER_ARGUMENT.to_owned()),
            ..Default::default()
        },
    );

    properties.insert(
        "limit".to_owned(),
        PropertySchema {
            property_type: "integer".to_owned(),
            description: Some(
                "Maximum activities (1-400). The feed is newest-first; has_more flags a next page."
                    .to_owned(),
            ),
            ..Default::default()
        },
    );

    properties.insert(
        "offset".to_owned(),
        PropertySchema {
            property_type: "integer".to_owned(),
            description: Some("Number of activities to skip for pagination.".to_owned()),
            ..Default::default()
        },
    );

    properties.insert(
        "sport_type".to_owned(),
        PropertySchema {
            property_type: "string".to_owned(),
            description: Some(
                "Filter by sport type (e.g., 'run', 'ride', 'swim'). Case-insensitive.".to_owned(),
            ),
            ..Default::default()
        },
    );

    properties.insert(
        "before".to_owned(),
        PropertySchema {
            property_type: "integer".to_owned(),
            description: Some(
                "Upper bound, epoch seconds (all of 2022 = after 1640995200, before 1672531200)."
                    .to_owned(),
            ),
            ..Default::default()
        },
    );

    properties.insert(
        "after".to_owned(),
        PropertySchema {
            property_type: "integer".to_owned(),
            description: Some(
                "Lower bound, epoch seconds. A deep historical window may first return a 'fetching, ask again shortly' status.".to_owned(),
            ),
            ..Default::default()
        },
    );

    properties.insert(
        "mode".to_owned(),
        PropertySchema {
            property_type: "string".to_owned(),
            description: Some(
                "'summary' (default) or 'detailed'. Activities from the last 14 days always carry full detail (description, device, gear, splits, laps); segment efforts come only where the source reads them. 'detailed' also reads the detail of older rows, up to 30 per call."
                    .to_owned(),
            ),
            ..Default::default()
        },
    );

    properties.insert(
        "analysis_type".to_owned(),
        PropertySchema {
            property_type: "string".to_owned(),
            description: Some(
                "Tunes the data-sufficiency guidance: 'weekly_summary', 'trend_analysis', 'race_preparation', 'recovery_assessment' or 'general_overview' (default).".to_owned(),
            ),
            ..Default::default()
        },
    );

    properties.insert("format".to_owned(), format_property());

    properties.insert(
        "sort_by".to_owned(),
        PropertySchema {
            property_type: "string".to_owned(),
            description: Some(
                "Applied before `limit`: 'date_desc' (default, newest first), 'date_asc' (oldest first), 'distance_desc' (longest first), 'distance_asc', 'duration_desc' (longest time first) or 'duration_asc'.".to_owned(),
            ),
            ..Default::default()
        },
    );

    // All parameters are optional.
    let schema = object_schema(properties, None);

    answers_with::<GetActivitiesResult>(task_capable(tool_definition(
        "get_activities",
        "Retrieve the user's activities from connected providers and uploads, newest first \
         unless `sort_by` says otherwise. `after` and `before` select a year or date range; \
         `limit` counts from the start of the sorted window.",
        schema,
        annotations("Get activities", Effect::ReadOnly, Reach::AthleteAccount),
    )))
}
