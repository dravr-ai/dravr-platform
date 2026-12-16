// ABOUTME: Recipe management tools for meal planning and nutrition.
// ABOUTME: Implements validate_recipe, save_recipe, list_recipes, search_recipes, etc.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Recipe Management Tools
//!
//! This module provides tools for recipe management with direct business logic:
//! - `GetRecipeConstraintsTool` - Get macro targets for recipe generation
//! - `ValidateRecipeTool` - Validate recipe nutrition via USDA
//! - `SaveRecipeTool` - Save a new recipe
//! - `ListRecipesTool` - List user's recipes
//! - `GetRecipeTool` - Get recipe details
//! - `DeleteRecipeTool` - Delete a recipe
//! - `SearchRecipesTool` - Search recipes

use crate::annotations::{annotations, Effect, Reach};
use crate::read_subject::DataClass;
use crate::tool_data::{ToolData, WriteKind};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::context::ToolExecutionContext;
use crate::conversions::{
    answers_with, object_schema, object_schema_with_format, tool_definition,
    tool_result_to_response, Formatted,
};
use crate::implementations::nutrition_gate::{gate_for_call, NutritionAnswer};
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::errors::AppResult;
use pierre_mcp_schema::PropertySchema;
use pierre_tools_core::ToolResult;

mod inner;

/// The shapes the recipe tools answer with.
///
/// Re-exported because they ARE the declared output schemas — a client and the
/// conformance tests both name them — while `inner` itself stays private: the
/// handlers behind them are not part of this family's surface.
pub use inner::{
    DeleteRecipeResult, ListRecipesResult, RecipeConstraintsResult, RecipeDetail,
    RecipeIngredientEntry, RecipeNutritionPerServing, RecipeSearchMatch, RecipeSummary,
    SaveRecipeResult, SearchRecipesResult, ServingNutrition, ValidateRecipeResult,
    ValidatedIngredient,
};

/// The ingredient units the recipe tools convert to grams.
const INGREDIENT_UNITS: &str =
    "grams, kilograms, milliliters, cups, tablespoons, teaspoons, pieces, ounces, pounds";

// ============================================================================
// GetRecipeConstraintsTool
// ============================================================================

/// Tool for getting recipe constraints and macro targets.
#[derive(Debug)]
pub struct GetRecipeConstraintsTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for GetRecipeConstraintsTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "calories".to_owned(),
            PropertySchema {
                property_type: "number".to_owned(),
                description: Some("Target calories for the meal".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "tdee".to_owned(),
            PropertySchema {
                property_type: "number".to_owned(),
                description: Some("User's Total Daily Energy Expenditure".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "meal_timing".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "pre_training, post_training, rest_day, or general (default)".to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "dietary_restrictions".to_owned(),
            PropertySchema {
                property_type: "array".to_owned(),
                description: Some("Dietary restrictions like gluten_free, vegan".to_owned()),
                items: Some(Box::new(PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("Dietary restriction".to_owned()),
                    ..Default::default()
                })),
                ..Default::default()
            },
        );
        properties.insert(
            "max_prep_time_mins".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Maximum preparation time".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "max_cook_time_mins".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Maximum cooking time".to_owned()),
                ..Default::default()
            },
        );
        let schema = object_schema(properties, None);
        answers_with::<NutritionAnswer<RecipeConstraintsResult>>(tool_definition(
            "get_recipe_constraints",
            "Get macro targets and constraints for composing a new recipe. For an athlete \
             with a medical/PAR-Q flag on file, and for every athlete outside Dravr's own \
             apps, it returns qualitative `guidance` (meal purpose, restrictions, time limits) \
             and `figures_withheld` saying why, instead of any kcal or gram target.",
            schema,
            annotations("Get recipe constraints", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            if let Some(withheld) = gate_for_call(&context).await? {
                return inner::withheld_recipe_constraints(withheld, &args);
            }
            inner::handle_get_recipe_constraints(&context, &args)
        }
        .await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// ValidateRecipeTool
// ============================================================================

/// Tool for validating recipe nutrition via USDA.
#[derive(Debug)]
pub struct ValidateRecipeTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for ValidateRecipeTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "servings".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some(
                    "Number of servings the totals are divided by (at least 1)".to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "ingredients".to_owned(),
            PropertySchema {
                property_type: "array".to_owned(),
                description: Some(
                    "Array of {name, amount, unit}; each name is matched against USDA \
                     FoodData Central"
                        .to_owned(),
                ),
                items: Some(Box::new(PropertySchema {
                    property_type: "object".to_owned(),
                    properties: Some(BTreeMap::from([
                        (
                            "name".to_owned(),
                            PropertySchema {
                                property_type: "string".to_owned(),
                                description: Some("Ingredient name".to_owned()),
                                ..Default::default()
                            },
                        ),
                        (
                            "amount".to_owned(),
                            PropertySchema {
                                property_type: "number".to_owned(),
                                description: Some("Quantity".to_owned()),
                                ..Default::default()
                            },
                        ),
                        (
                            "unit".to_owned(),
                            PropertySchema {
                                property_type: "string".to_owned(),
                                description: Some(format!(
                                    "One of {INGREDIENT_UNITS}. Omitted or unrecognised, the \
                                     amount reads as grams"
                                )),
                                ..Default::default()
                            },
                        ),
                    ])),
                    required: Some(vec!["name".to_owned(), "amount".to_owned()]),
                    ..Default::default()
                })),
                ..Default::default()
            },
        );
        let schema = object_schema(
            properties,
            Some(vec!["servings".to_owned(), "ingredients".to_owned()]),
        );
        answers_with::<ValidateRecipeResult>(tool_definition(
            "validate_recipe",
            "Check a recipe's nutrition; for a meal, analyze_meal_nutrition",
            schema,
            annotations("Validate recipe", Effect::ReadOnly, Reach::OpenWorld),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> =
            async move { inner::handle_validate_recipe(&context, args).await }.await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// SaveRecipeTool
// ============================================================================

/// Tool for saving a recipe.
#[derive(Debug)]
pub struct SaveRecipeTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for SaveRecipeTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "name".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some("Recipe name".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "servings".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Number of servings".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "instructions".to_owned(),
            PropertySchema {
                property_type: "array".to_owned(),
                description: Some("Array of instruction steps".to_owned()),
                items: Some(Box::new(PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("Instruction step".to_owned()),
                    ..Default::default()
                })),
                ..Default::default()
            },
        );
        properties.insert(
            "ingredients".to_owned(),
            PropertySchema {
                property_type: "array".to_owned(),
                description: Some("Array of {name, amount, unit, preparation}".to_owned()),
                items: Some(Box::new(PropertySchema {
                    property_type: "object".to_owned(),
                    properties: Some(BTreeMap::from([
                        (
                            "name".to_owned(),
                            PropertySchema {
                                property_type: "string".to_owned(),
                                description: Some("Ingredient name".to_owned()),
                                ..Default::default()
                            },
                        ),
                        (
                            "amount".to_owned(),
                            PropertySchema {
                                property_type: "number".to_owned(),
                                description: Some("Quantity".to_owned()),
                                ..Default::default()
                            },
                        ),
                        (
                            "unit".to_owned(),
                            PropertySchema {
                                property_type: "string".to_owned(),
                                description: Some(format!(
                                    "One of {INGREDIENT_UNITS}; an unrecognised unit reads as \
                                     grams"
                                )),
                                ..Default::default()
                            },
                        ),
                        (
                            "preparation".to_owned(),
                            PropertySchema {
                                property_type: "string".to_owned(),
                                description: Some(
                                    "How the ingredient is prepared (e.g. 'diced')".to_owned(),
                                ),
                                ..Default::default()
                            },
                        ),
                    ])),
                    required: Some(vec![
                        "name".to_owned(),
                        "amount".to_owned(),
                        "unit".to_owned(),
                    ]),
                    ..Default::default()
                })),
                ..Default::default()
            },
        );
        properties.insert(
            "description".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some("Recipe description".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "prep_time_mins".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Preparation time in minutes".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "cook_time_mins".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Cooking time in minutes".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "meal_timing".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "pre_training, post_training, rest_day, or general (default)".to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "tags".to_owned(),
            PropertySchema {
                property_type: "array".to_owned(),
                description: Some("Tags for organization".to_owned()),
                items: Some(Box::new(PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("Tag label".to_owned()),
                    ..Default::default()
                })),
                ..Default::default()
            },
        );
        let schema = object_schema(
            properties,
            Some(vec![
                "name".to_owned(),
                "servings".to_owned(),
                "instructions".to_owned(),
                "ingredients".to_owned(),
            ]),
        );
        answers_with::<SaveRecipeResult>(tool_definition(
            "save_recipe",
            "Save a validated recipe to your collection",
            schema,
            annotations("Save recipe", Effect::AdditiveWrite, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::WRITES_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> =
            async move { inner::handle_save_recipe(&context, args).await }.await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// ListRecipesTool
// ============================================================================

/// Tool for listing user's recipes.
#[derive(Debug)]
pub struct ListRecipesTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for ListRecipesTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "meal_timing".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Filter by meal timing: pre_training, post_training, rest_day or general"
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "limit".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Maximum results (default: 20, max: 100)".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "offset".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Pagination offset".to_owned()),
                ..Default::default()
            },
        );
        let schema = object_schema_with_format(properties, None);
        answers_with::<Formatted<ListRecipesResult>>(tool_definition(
            "list_recipes",
            "List the athlete's own saved recipes, filterable by meal timing",
            schema,
            annotations("List recipes", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> =
            async move { inner::handle_list_recipes(&context, args).await }.await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// GetRecipeTool
// ============================================================================

/// Tool for getting a specific recipe.
#[derive(Debug)]
pub struct GetRecipeTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for GetRecipeTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "recipe_id".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some("Recipe ID".to_owned()),
                ..Default::default()
            },
        );
        let schema = object_schema_with_format(properties, Some(vec!["recipe_id".to_owned()]));
        answers_with::<Formatted<RecipeDetail>>(tool_definition(
            "get_recipe",
            "Get details of a specific recipe",
            schema,
            annotations("Get recipe", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> =
            async move { inner::handle_get_recipe(&context, args).await }.await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// DeleteRecipeTool
// ============================================================================

/// Tool for deleting a recipe.
#[derive(Debug)]
pub struct DeleteRecipeTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for DeleteRecipeTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "recipe_id".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some("Recipe ID to delete".to_owned()),
                ..Default::default()
            },
        );
        let schema = object_schema(properties, Some(vec!["recipe_id".to_owned()]));
        answers_with::<DeleteRecipeResult>(tool_definition(
            "delete_recipe",
            "Delete a recipe from your collection",
            schema,
            annotations("Delete recipe", Effect::Destructive, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::WRITES_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> =
            async move { inner::handle_delete_recipe(&context, args).await }.await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// SearchRecipesTool
// ============================================================================

/// Tool for searching recipes.
#[derive(Debug)]
pub struct SearchRecipesTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for SearchRecipesTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "query".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some("Search query".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "limit".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Maximum results (default: 10, max: 100)".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "offset".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Pagination offset".to_owned()),
                ..Default::default()
            },
        );
        let schema = object_schema_with_format(properties, Some(vec!["query".to_owned()]));
        answers_with::<Formatted<SearchRecipesResult>>(tool_definition(
            "search_recipes",
            "Search the athlete's own saved recipes by name, tags, or description",
            schema,
            annotations("Search recipes", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> =
            async move { inner::handle_search_recipes(&context, args).await }.await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// Module exports
// ============================================================================

/// Create all recipe tools for registration
#[must_use]
pub fn create_recipe_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![
        Box::new(GetRecipeConstraintsTool),
        Box::new(ValidateRecipeTool),
        Box::new(SaveRecipeTool),
        Box::new(ListRecipesTool),
        Box::new(GetRecipeTool),
        Box::new(DeleteRecipeTool),
        Box::new(SearchRecipesTool),
    ]
}

// Guardian security classifications (see `crate::security`). Co-located here so
// each impl sits under this module's existing feature gate; the compiler forces
// every registered tool to classify (the registry stores `Arc<dyn RuntimeTool>`).
crate::declare_security!(DeleteRecipeTool => IRREVERSIBLE, reads: ToolData::own(&[])
        .writes(WriteKind::Structured));
crate::declare_security!(
    GetRecipeConstraintsTool => empty,
    reads: ToolData::of(DataClass::NoSubject, &[]),
);
// The caller's own recipes.
crate::declare_security!(GetRecipeTool => empty, reads: ToolData::own(&[]));
crate::declare_security!(ListRecipesTool => empty, reads: ToolData::own(&[]));
crate::declare_security!(SaveRecipeTool => empty, reads: ToolData::own(&[])
        .writes(WriteKind::FreeText));
crate::declare_security!(SearchRecipesTool => empty, reads: ToolData::own(&[]));
crate::declare_security!(
    ValidateRecipeTool => empty; food_database,
    reads: ToolData::of(DataClass::NoSubject, &[]),
);
