// ABOUTME: Contremaitre-backed RoutingProvider for dravr-tronc NotifyLayer
// ABOUTME: Hot-reloadable per-event Slack rules parsed from config/notify-routing.yaml
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Contremaitre-backed [`RoutingProvider`] for the dravr-tronc
//! [`NotifyLayer`](dravr_tronc::notify::NotifyLayer).
//!
//! Source-of-truth file: `config/notify-routing.yaml` in dravr-contremaitre,
//! registered under `manifest.json::config.notify-routing`. The same
//! contremaitre sync ticker that hot-reloads cageux and persona contracts
//! re-parses this YAML and installs a fresh routing table — muting a noisy
//! event or rerouting it to a different Slack channel is a YAML edit and a
//! ~60 s wait, no Cloud Run redeploy. See ADR-014 for the full design.
//!
//! ## Layered design
//!
//! - **YAML** lives in contremaitre — defaults + sparse per-event overrides.
//! - **[`RoutingTable`]** — parsed snapshot: one `defaults` rule plus a
//!   map of partial overrides keyed by event name.
//! - **[`ContremaitreRoutingProvider`]** — thread-safe registry holding an
//!   `Arc<RoutingTable>` in an `ArcSwap`. The `RoutingProvider` impl
//!   merges overrides on top of defaults to produce the [`RoutingRule`] the
//!   layer applies, and its `admits` turns away the single occurrences an
//!   event's `skip_when` names by field value while the event's other
//!   lines still post. Boot-time state is the routing compiled in from the
//!   pinned contremaitre rev ([`ContremaitreRoutingProvider::compiled_in`]),
//!   so an event raised before the first sync still reaches its real room.
//!   The first full sync takes ~40 s on a cold Cloud Run instance, which
//!   serves traffic long before that: a disabled bootstrap dropped every
//!   sign-up an autoscaled pod took in that window, unlogged.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use arc_swap::ArcSwap;
use dravr_contremaitre::config::NOTIFY_ROUTING_YAML;
use dravr_tronc::notify::{BatchRule, DedupRule, RoutingProvider, RoutingRule};
use serde::Deserialize;

use pierre_core::errors::{AppError, AppResult};

/// Process-wide [`ContremaitreRoutingProvider`].
///
/// Shared by the tracing [`NotifyLayer`](dravr_tronc::notify::NotifyLayer)
/// (installed at logging-init time) and the contremaitre sync engine
/// (which calls [`ContremaitreRoutingProvider::reload`] on every tick).
///
/// The layer is wired into the subscriber before `ServerContext::new`
/// builds the rest of the registries, so a `ServerResources` field cannot
/// be the source of truth — by the time sync runs, the layer is already
/// holding an `Arc<R>` and can't be re-pointed. A `LazyLock<Arc<…>>`
/// instead lets every consumer clone the same `Arc` lazily on first use
/// without explicit boot-order plumbing.
pub static NOTIFY_ROUTING_PROVIDER: LazyLock<Arc<ContremaitreRoutingProvider>> =
    LazyLock::new(|| Arc::new(ContremaitreRoutingProvider::compiled_in()));

/// Parsed snapshot of `config/notify-routing.yaml`. Read-only once built.
///
/// [`ContremaitreRoutingProvider`] swaps a fresh `Arc<RoutingTable>` in on
/// every successful sync; in-flight `route_for` lookups continue to read
/// whichever snapshot they captured at the start of the call. The
/// `overlay_sha256` is the SHA-256 of the YAML document that produced the
/// table — the contremaitre sync uses it to short-circuit when the
/// manifest entry hash already matches the installed snapshot.
#[derive(Debug)]
struct RoutingTable {
    defaults: RoutingRule,
    overrides: HashMap<String, EventOverride>,
    overlay_sha256: Option<String>,
}

/// Sparse per-event override merged on top of [`RoutingTable::defaults`]
/// inside [`ContremaitreRoutingProvider::route_for`]. Every rule field is
/// `Option` because the YAML schema is sparse — only keys present in the
/// document touch the merged rule. `skip_when` is never merged: it is read
/// per occurrence by [`ContremaitreRoutingProvider`]'s `admits`.
#[derive(Debug, Default, Clone)]
struct EventOverride {
    channel: Option<String>,
    enabled: Option<bool>,
    sample_rate: Option<f32>,
    enabled_envs: Option<Vec<String>>,
    dedup: Option<DedupRule>,
    batch: Option<BatchRule>,
    /// Field values whose occurrences of the event never post: field name
    /// to the values that turn a line away. Empty when the event skips none.
    skip_when: HashMap<String, Vec<String>>,
}

impl EventOverride {
    /// Whether one occurrence, with these merged fields, is turned away.
    fn skips(&self, fields: &HashMap<String, String>) -> bool {
        self.skip_when.iter().any(|(field, values)| {
            fields
                .get(field)
                .is_some_and(|value| values.iter().any(|skipped| skipped == value))
        })
    }
}

impl Default for RoutingTable {
    fn default() -> Self {
        Self {
            // Boot snapshot: defaults disabled so no Slack traffic until
            // contremaitre installs the real rules. Channel string is
            // illustrative — `enabled=false` short-circuits the layer
            // before any Slack call is made.
            defaults: RoutingRule {
                channel: "#pierre-events".to_owned(),
                enabled: false,
                dedup: None,
                batch: None,
                sample_rate: 1.0,
                enabled_envs: None,
            },
            overrides: HashMap::new(),
            overlay_sha256: None,
        }
    }
}

/// Hot-reloadable per-event Slack routing rules served to
/// [`NotifyLayer`](dravr_tronc::notify::NotifyLayer) via the
/// [`RoutingProvider`] trait.
///
/// Built at platform boot with [`Self::compiled_in`]; the contremaitre sync
/// (see [`super::sync::sync_notify_routing`]) calls [`Self::reload`] on
/// every tick to swap in the latest YAML. [`Self::new_empty`] is the
/// disabled snapshot tests start from.
#[derive(Debug)]
pub struct ContremaitreRoutingProvider {
    table: ArcSwap<RoutingTable>,
}

impl Default for ContremaitreRoutingProvider {
    fn default() -> Self {
        Self::new_empty()
    }
}

impl ContremaitreRoutingProvider {
    /// Build a provider with empty overrides and disabled defaults. Safe to
    /// install in a tracing subscriber before contremaitre has synced — the
    /// `NotifyLayer` will short-circuit on `enabled=false` until
    /// [`Self::reload`] runs.
    #[must_use]
    pub fn new_empty() -> Self {
        Self {
            table: ArcSwap::from_pointee(RoutingTable::default()),
        }
    }

    /// Build a provider holding the routing compiled in from the pinned
    /// contremaitre rev, for the window before the first sync.
    ///
    /// The snapshot carries no `overlay_sha256`, so the first sync always
    /// replaces it with the live overlay. The compiled-in document is a
    /// constant that a unit test parses, so the disabled fallback is never
    /// reached by a build that passed its tests.
    #[must_use]
    pub fn compiled_in() -> Self {
        let provider = Self::new_empty();
        if provider.reload(NOTIFY_ROUTING_YAML).is_err() {
            return Self::new_empty();
        }
        provider
    }

    /// Parse `yaml_text` and atomically swap the routing table.
    ///
    /// The previous snapshot stays live if parsing fails — matches
    /// `CageuxConfigRegistry::apply_overlay` semantics so a bad push to
    /// contremaitre cannot silently zero out the routing decisions.
    ///
    /// # Errors
    ///
    /// Returns an error if the YAML fails to parse, the `version` field is
    /// unsupported, or a per-event override carries an invalid duration /
    /// sample rate.
    pub fn reload(&self, yaml_text: &str) -> AppResult<()> {
        self.reload_inner(yaml_text, None)
    }

    /// Reload variant that stashes a precomputed `overlay_sha256` on the
    /// installed snapshot so the contremaitre sync can short-circuit
    /// subsequent ticks when the manifest hash matches.
    ///
    /// # Errors
    ///
    /// Same as [`Self::reload`].
    pub fn reload_with_sha(&self, yaml_text: &str, sha256: String) -> AppResult<()> {
        self.reload_inner(yaml_text, Some(sha256))
    }

    fn reload_inner(&self, yaml_text: &str, sha256: Option<String>) -> AppResult<()> {
        let document: RoutingDocument = serde_saphyr::from_str_with_options(
            yaml_text,
            serde_saphyr::options! { with_snippet: false },
        )
        .map_err(|e| AppError::invalid_input(format!("notify-routing YAML: {e}")))?;

        if document.version != ROUTING_SCHEMA_VERSION {
            return Err(AppError::invalid_input(format!(
                "notify-routing YAML: unsupported version {} (expected {ROUTING_SCHEMA_VERSION})",
                document.version
            )));
        }

        let mut table = build_routing_table(document)?;
        table.overlay_sha256 = sha256;
        self.table.store(Arc::new(table));
        Ok(())
    }

    /// SHA-256 of the YAML overlay that produced the current snapshot, or
    /// `None` for the bootstrap snapshot. The contremaitre sync uses this
    /// to skip reload when the manifest entry hash matches.
    #[must_use]
    pub fn current_sha256(&self) -> Option<String> {
        self.table.load().overlay_sha256.clone()
    }

    /// The channel `event`'s own rule names, or `None` when the routing has no
    /// rule for it or the rule names no channel.
    ///
    /// Never the default room: [`RoutingProvider::route_for`] falls back to the
    /// firehose for an event with no rule, which is right for delivery and
    /// wrong for a caller that trusts a channel's membership, such as the
    /// Slack approvals check.
    #[must_use]
    pub fn event_channel(&self, event: &str) -> Option<String> {
        self.snapshot()
            .overrides
            .get(event)
            .and_then(|rule| rule.channel.clone())
    }

    /// Current snapshot for tests and admin diagnostics. Cloning the `Arc`
    /// is cheap.
    #[must_use]
    fn snapshot(&self) -> Arc<RoutingTable> {
        self.table.load_full()
    }
}

impl RoutingProvider for ContremaitreRoutingProvider {
    fn route_for(&self, event: &str) -> Option<RoutingRule> {
        let table = self.snapshot();
        let merged = merge_rule(&table.defaults, table.overrides.get(event));
        // Defaults can be globally disabled (bootstrap snapshot) — return
        // `None` so the layer takes its own no-rule path instead of trying
        // to post to a placeholder channel.
        if !merged.enabled {
            return None;
        }
        Some(merged)
    }

    fn admits(&self, event: &str, fields: &HashMap<String, String>) -> bool {
        self.snapshot()
            .overrides
            .get(event)
            .is_none_or(|over| !over.skips(fields))
    }
}

/// Schema version this loader understands. Bumping the YAML version in
/// dravr-contremaitre without updating this constant means the loader
/// rejects the document and the previous snapshot remains live — same
/// pattern as the prompt-manifest version pin.
const ROUTING_SCHEMA_VERSION: u32 = 1;

/// Top-level YAML document. Field-for-field mirror of
/// `config/notify-routing.yaml`.
#[derive(Debug, Deserialize)]
struct RoutingDocument {
    version: u32,
    #[serde(default)]
    defaults: RoutingDefaultsYaml,
    #[serde(default)]
    events: HashMap<String, RoutingOverrideYaml>,
}

/// Defaults block as it appears on disk. Every field is optional so the
/// YAML can declare just a subset — missing fields fall back to the
/// `RoutingRule::to_channel` defaults.
#[derive(Debug, Default, Deserialize)]
struct RoutingDefaultsYaml {
    channel: Option<String>,
    enabled: Option<bool>,
    sample_rate: Option<f32>,
    enabled_envs: Option<Vec<String>>,
    dedup_per: Option<Vec<String>>,
    dedup_window: Option<String>,
    batch: Option<String>,
}

/// Per-event override block. Sparse — only keys present in the YAML touch
/// the merged rule; `skip_when` filters single occurrences instead.
/// `dedup_per` + `dedup_window` together produce a [`DedupRule`]; `batch`
/// produces a [`BatchRule`]. Missing the window or
/// the dedup-keys list is a validation error so the loader catches typos
/// at sync time.
#[derive(Debug, Default, Deserialize)]
struct RoutingOverrideYaml {
    channel: Option<String>,
    enabled: Option<bool>,
    sample_rate: Option<f32>,
    enabled_envs: Option<Vec<String>>,
    dedup_per: Option<Vec<String>>,
    dedup_window: Option<String>,
    batch: Option<String>,
    /// Field name to the values whose occurrences never post, e.g.
    /// `call_type: [health_probe]`. The event's other lines still post.
    #[serde(default)]
    skip_when: HashMap<String, Vec<String>>,
}

/// Translate the parsed YAML document into the in-memory [`RoutingTable`].
fn build_routing_table(document: RoutingDocument) -> AppResult<RoutingTable> {
    let defaults = build_default_rule(document.defaults)?;

    let mut overrides: HashMap<String, EventOverride> =
        HashMap::with_capacity(document.events.len());
    for (event, override_yaml) in document.events {
        let entry = build_event_override(&event, override_yaml)?;
        overrides.insert(event, entry);
    }

    // `overlay_sha256` is stamped by `reload_inner` after this function
    // returns — `build_routing_table` does the pure parsing work, while
    // the SHA-tracking concern lives one layer up.
    Ok(RoutingTable {
        defaults,
        overrides,
        overlay_sha256: None,
    })
}

/// Build the `defaults` rule, falling back to `RoutingRule::to_channel`
/// behaviour for fields the YAML omits.
fn build_default_rule(yaml: RoutingDefaultsYaml) -> AppResult<RoutingRule> {
    let channel = yaml.channel.unwrap_or_else(|| "#pierre-events".to_owned());
    let mut rule = RoutingRule::to_channel(channel);
    if let Some(enabled) = yaml.enabled {
        rule.enabled = enabled;
    }
    if let Some(sample_rate) = yaml.sample_rate {
        rule.sample_rate = validate_sample_rate("defaults", sample_rate)?;
    }
    if let Some(envs) = yaml.enabled_envs {
        rule.enabled_envs = Some(envs);
    }
    if let Some(dedup) = build_dedup_rule("defaults", yaml.dedup_per, yaml.dedup_window.as_deref())?
    {
        rule.dedup = Some(dedup);
    }
    if let Some(batch) = yaml.batch {
        rule.batch = Some(BatchRule {
            interval: parse_duration("defaults.batch", &batch)?,
        });
    }
    Ok(rule)
}

/// Build a sparse [`EventOverride`] from one entry in the `events` map.
/// Field-by-field validation — any duration / sample-rate / dedup mistake
/// is reported with the offending event name so YAML authors find it
/// quickly.
fn build_event_override(event: &str, yaml: RoutingOverrideYaml) -> AppResult<EventOverride> {
    let sample_rate = yaml
        .sample_rate
        .map(|rate| validate_sample_rate(event, rate))
        .transpose()?;
    let dedup = build_dedup_rule(event, yaml.dedup_per, yaml.dedup_window.as_deref())?;
    let batch = yaml
        .batch
        .map(|s| {
            parse_duration(&format!("{event}.batch"), &s).map(|interval| BatchRule { interval })
        })
        .transpose()?;
    if let Some((field, _)) = yaml.skip_when.iter().find(|(_, values)| values.is_empty()) {
        return Err(AppError::invalid_input(format!(
            "notify-routing YAML: {event}.skip_when.{field} must list at least one value"
        )));
    }
    Ok(EventOverride {
        channel: yaml.channel,
        enabled: yaml.enabled,
        sample_rate,
        enabled_envs: yaml.enabled_envs,
        dedup,
        batch,
        skip_when: yaml.skip_when,
    })
}

/// Combine `dedup_per` + `dedup_window` into a [`DedupRule`]. Returns
/// `None` only when neither field is set. Specifying one without the
/// other is rejected so an author cannot leave a half-configured rule on
/// disk.
fn build_dedup_rule(
    context: &str,
    keys: Option<Vec<String>>,
    window: Option<&str>,
) -> AppResult<Option<DedupRule>> {
    match (keys, window) {
        (None, None) => Ok(None),
        (Some(keys), Some(window)) => {
            if keys.is_empty() {
                return Err(AppError::invalid_input(format!(
                    "notify-routing YAML: {context}.dedup_per must list at least one field"
                )));
            }
            Ok(Some(DedupRule {
                keys,
                window: parse_duration(&format!("{context}.dedup_window"), window)?,
            }))
        }
        (Some(_), None) => Err(AppError::invalid_input(format!(
            "notify-routing YAML: {context}.dedup_per set without dedup_window"
        ))),
        (None, Some(_)) => Err(AppError::invalid_input(format!(
            "notify-routing YAML: {context}.dedup_window set without dedup_per"
        ))),
    }
}

/// Validate that `rate` lies in `[0.0, 1.0]`. Anything outside the range
/// is almost certainly a typo (e.g. `sample_rate: 10` meaning "10%") so
/// rejecting early avoids silently dropping every event.
fn validate_sample_rate(context: &str, rate: f32) -> AppResult<f32> {
    if !(0.0..=1.0).contains(&rate) || !rate.is_finite() {
        return Err(AppError::invalid_input(format!(
            "notify-routing YAML: {context}.sample_rate must be in [0.0, 1.0], got {rate}"
        )));
    }
    Ok(rate)
}

/// Parse a humantime-style duration with `s`, `m`, `h`, or `d` suffix
/// (e.g. `5m`, `1h`, `30s`, `2d`). Bare integers are rejected so a
/// runaway "60" can't masquerade as either 60 s or 60 min.
fn parse_duration(context: &str, text: &str) -> AppResult<Duration> {
    let text = text.trim();
    if text.is_empty() {
        return Err(AppError::invalid_input(format!(
            "notify-routing YAML: {context} is empty"
        )));
    }

    let (digits, suffix) = text.split_at(text.len() - 1);
    let value: u64 = digits.parse().map_err(|_| {
        AppError::invalid_input(format!(
            "notify-routing YAML: {context}: cannot parse '{text}' (expected <N>s|m|h|d)"
        ))
    })?;
    let scale: u64 = match suffix {
        "s" => 1,
        "m" => 60,
        "h" => 60 * 60,
        "d" => 60 * 60 * 24,
        other => {
            return Err(AppError::invalid_input(format!(
                "notify-routing YAML: {context}: unknown duration suffix '{other}' (expected s|m|h|d)"
            )));
        }
    };
    let secs = value.checked_mul(scale).ok_or_else(|| {
        AppError::invalid_input(format!(
            "notify-routing YAML: {context}: duration '{text}' overflows u64 seconds"
        ))
    })?;
    Ok(Duration::from_secs(secs))
}

/// Build the [`RoutingRule`] the layer applies to one event by overlaying
/// the per-event sparse override on top of the defaults.
fn merge_rule(defaults: &RoutingRule, override_entry: Option<&EventOverride>) -> RoutingRule {
    let mut merged = defaults.clone();
    if let Some(over) = override_entry {
        if let Some(channel) = &over.channel {
            merged.channel.clone_from(channel);
        }
        if let Some(enabled) = over.enabled {
            merged.enabled = enabled;
        }
        if let Some(sample_rate) = over.sample_rate {
            merged.sample_rate = sample_rate;
        }
        if over.enabled_envs.is_some() {
            merged.enabled_envs.clone_from(&over.enabled_envs);
        }
        if over.dedup.is_some() {
            merged.dedup.clone_from(&over.dedup);
        }
        if over.batch.is_some() {
            merged.batch.clone_from(&over.batch);
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sign-up on a pod that has not synced yet must still reach the
    /// approvals room: the boot snapshot is the compiled-in routing, never
    /// the disabled placeholder that dropped every event.
    #[test]
    fn the_boot_snapshot_routes_a_pending_approval_before_any_sync() {
        let provider = ContremaitreRoutingProvider::compiled_in();

        // Parsed for real, not the placeholder: the placeholder routes nothing.
        let rule = provider
            .route_for("user.pending_approval")
            .expect("the compiled-in routing enables user.pending_approval");
        let room = provider
            .event_channel("user.pending_approval")
            .expect("the compiled-in routing names the approvals room");
        assert_eq!(rule.channel, room);
        assert!(provider.route_for("user.signed_up").is_some());
        // No overlay hash, so the first sync replaces it with the live overlay.
        assert_eq!(provider.current_sha256(), None);
    }

    #[test]
    fn an_events_channel_is_only_the_one_its_own_rule_names() {
        let provider = ContremaitreRoutingProvider::new_empty();
        provider
            .reload(
                r##"
version: 1
defaults:
  channel: "#firehose"
  enabled: true
events:
  user.pending_approval:
    channel: "C0USERS"
  embacle.call_started:
    enabled_envs: [dev]
"##,
            )
            .unwrap();

        assert_eq!(
            provider.event_channel("user.pending_approval").as_deref(),
            Some("C0USERS")
        );
        // A rule that names no channel, and an event with no rule at all,
        // are both delivered to the default room; neither names it here.
        assert_eq!(provider.event_channel("embacle.call_started"), None);
        assert_eq!(provider.event_channel("user.signed_up"), None);
        assert_eq!(
            provider.route_for("user.signed_up").unwrap().channel,
            "#firehose"
        );
    }

    /// The merged fields of one `embacle.cost_usd` occurrence of `call_type`.
    fn cost_line(call_type: &str) -> HashMap<String, String> {
        HashMap::from([("call_type".to_owned(), call_type.to_owned())])
    }

    /// The platform's own probes post no cost line, while an athlete's call
    /// of the same event still does; an event with no `skip_when` admits all.
    #[test]
    fn skip_when_turns_away_only_the_listed_field_values() {
        let provider = ContremaitreRoutingProvider::new_empty();
        provider
            .reload(
                r##"
version: 1
defaults:
  channel: "#firehose"
  enabled: true
events:
  embacle.cost_usd:
    skip_when:
      call_type: [health_probe, tier_check]
"##,
            )
            .unwrap();
        assert!(
            !provider.admits("embacle.cost_usd", &cost_line("health_probe")),
            "bug: a listed call_type must be turned away"
        );
        assert!(
            !provider.admits("embacle.cost_usd", &cost_line("tier_check")),
            "bug: every listed call_type must be turned away"
        );
        assert!(
            provider.admits("embacle.cost_usd", &cost_line("chat")),
            "bug: an unlisted call_type must still post"
        );
        assert!(
            provider.admits("embacle.cost_usd", &HashMap::new()),
            "a line without the field is not turned away"
        );
        assert!(
            provider.admits("user.signed_up", &cost_line("health_probe")),
            "the skip belongs to its own event only"
        );
        assert!(
            provider.route_for("embacle.cost_usd").is_some(),
            "the event itself stays routed"
        );
    }

    #[test]
    fn a_skip_when_field_with_no_values_is_rejected() {
        let provider = ContremaitreRoutingProvider::new_empty();
        let error = provider
            .reload(
                r"
version: 1
events:
  embacle.cost_usd:
    skip_when:
      call_type: []
",
            )
            .expect_err("an empty value list skips nothing and is a typo");
        assert!(
            error
                .to_string()
                .contains("embacle.cost_usd.skip_when.call_type"),
            "{error}"
        );
    }

    /// The shipped routing keeps the platform's own probe cost lines out of
    /// Slack while an athlete's call still posts, and only the deployed
    /// service's labels post at all: a laptop reports `local`.
    #[test]
    fn the_compiled_in_routing_keeps_probes_and_laptops_out_of_slack() {
        let provider = ContremaitreRoutingProvider::compiled_in();
        assert!(
            !provider.admits("embacle.cost_usd", &cost_line("health_probe")),
            "the shipped routing must keep health-probe cost lines out of Slack"
        );
        assert!(
            !provider.admits("embacle.cost_usd", &cost_line("tier_check")),
            "the shipped routing must keep tier-check cost lines out of Slack"
        );
        assert!(
            provider.admits("embacle.cost_usd", &cost_line("chat")),
            "the shipped routing must still post an athlete's cost line"
        );

        let rule = provider
            .route_for("user.signed_up")
            .expect("the compiled-in routing posts sign-ups");
        assert!(
            rule.allows_env("development"),
            "the deployed dev service posts"
        );
        assert!(!rule.allows_env("local"), "a laptop or CI process does not");
    }
}
