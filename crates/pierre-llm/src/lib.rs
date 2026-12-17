// ABOUTME: LLM provider abstraction layer for pluggable AI model integration
// ABOUTME: Selects and chains embacle runners behind the platform LlmProvider trait, with tool-calling shapes
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # LLM Provider Service Provider Interface
//!
//! This crate provides the contract that LLM providers must implement to integrate
//! with the Pierre chat system. The design mirrors the fitness provider SPI pattern
//! for consistency and extensibility.
//!
//! ## Key Concepts
//!
//! - **`LlmCapabilities`**: Bitflags describing provider features (streaming, function calling, etc.)
//! - **`LlmProvider`**: Async trait for chat completion with streaming support
//! - **`ChatMessage`**: Role-based message structure for conversations
//! - **`ChatRequest`**: Request configuration including model, temperature, etc.

#![deny(unsafe_code)]

// Re-export pierre-core modules so moved files can keep `use crate::errors::*` etc.
pub use pierre_core::errors;
pub use pierre_core::models;

// Re-export LLM types from pierre-core (canonical definitions live there)
pub use pierre_core::llm::{
    ChatMessage, ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, McpHeader,
    McpServerConfig, McpTransport, MessageRole, StreamChunk, TokenUsage, ToolStreamEvent,
    ToolTurnStream,
};

/// Which of a chain's LLM accounts are out, and until when, across instances
pub mod account_ledger;
/// What one recorded LLM call is, its sink, and the recorded completion
pub mod call_record;
/// Process-wide guard state for the runtime fallback chain
/// (GitHub rate-limit headroom + circuit breaker on the primary).
pub mod chain_guard;
/// The FallbackObserver that drives the chain guard and emits the notify events
mod chain_observer;
/// The platform's judge model for dravr-colleur's LLM layers
pub mod claim_judge;
/// LLM configuration types (provider selection, model settings)
pub mod config;
/// The one facade over every embacle runner, chain included
mod embacle_provider;
/// LLM startup probe state the chat pipeline reads before it serves a turn
pub mod health;
/// Construction of embacle's HTTP providers from env or tenant credentials
pub mod http_env;
/// Generic LLM-as-judge helpers for structured JSON verdicts
pub mod judge;
/// Boot-time check that the active model is one its provider publishes
mod model_check;
/// System prompts for LLM interactions
pub mod prompts;
/// Unified LLM provider selector
mod provider;
/// The account ledger as a provider's callers use it
mod provider_accounts;
/// Why a provider stopped generating: complete, truncated or filtered
pub mod provider_stop;
/// Where the quota router keeps its state: shared Redis, or this process
mod router_store;
/// Which tier of a fallback chain answered the current call
pub mod served_tier;
/// Which model each background LLM stage runs on
pub mod stage;
/// The tiers of a chain that cannot answer the probe request, benched until they can
pub mod tier_bench;
mod tool_bridge;
/// The platform's tool surface and tool-carrying response
mod tool_types;

pub use embacle::types::ToolCallRequest;
pub use embacle::McpToolDefinition;
pub use embacle::OpenAiCompatibleConfig;
pub use embacle::{
    ClaudeCodeRunner, CliRunnerType, ClineCliRunner, CodexCliRunner, ContinueCliRunner,
    CopilotRunner, CursorAgentRunner, GeminiCliRunner, GooseCliRunner, OpenCodeRunner,
    WarpCliRunner,
};
pub use embacle::{
    CopilotHeadlessConfig, CopilotHeadlessRunner, CopilotSdkConfig, CopilotSdkRunner,
    HeadlessEventStream, HeadlessStreamEvent, HeadlessToolResponse, HeadlessTurnProvider,
    ObservedToolCall,
};
pub use embacle::{FallbackProvider, MetricsProvider, QuotaCooldowns};
pub use embacle::{FunctionCall, FunctionDeclaration, FunctionResponse};
pub use embacle_provider::{cli_credential_env_keys, cli_runner_config, EmbacleProvider};
pub use prompts::{
    get_agent_generation_prompt, get_messaging_context_prompt, get_pierre_system_prompt,
};
pub use provider::{ChainTier, ChatProvider};
pub use tool_bridge::with_uncallable_tools;
pub use tool_types::{ChatResponseWithTools, Tool};
