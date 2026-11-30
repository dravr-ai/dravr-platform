// ABOUTME: What of a provider's data may enter a model prompt, leave over an external transport or reach a group chat
// ABOUTME: Resolves the rules for an item and applies them to its JSON form or to typed items via a serde round trip

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Provider terms that keep data away from AI.
//!
//! Some provider terms let the athlete see their data but bar it from any AI
//! model (Nolio's API Annex for Strava, WHOOP, Zepp and Huawei connector data),
//! or bar only the provider's own proprietary scores (WHOOP). The rule belongs
//! to the provider, so it is declared next to the provider's descriptor as a
//! [`SourcePolicy`], and applied where data is handed to a model — never in
//! each tool.
//!
//! An item is governed by two rules, applied in order:
//! 1. the **relay's** rule for the item's upstream `source` — a coach platform
//!    that re-hosts a Strava activity decides what its terms allow for it;
//! 2. the **origin's** own direct rule, when the source is itself a provider
//!    Dravr knows — Strava's terms bind Strava data whichever service relayed it.
//!
//! The athlete's own surfaces never pass through here: the web and mobile apps
//! read the cache directly, so a withheld item stays visible to its owner.
//!
//! Some terms also keep data inside Dravr's own surfaces altogether (Nolio
//! §6.9, carnet#724). A provider declares that as a
//! [`TransportPolicy::FirstPartyOnly`]; on a call served over an external
//! [`Transport`](crate::transport::Transport), its items are dropped whole —
//! whether a model reads them or not — by the same relay-then-origin lookup.
//! The relay's policy is resolved per item where one name serves several
//! backends' data: a session-read item answers to the backend that read it
//! (carnet#765). A relay whose terms name a source settles that source's
//! items by its own rule alone (carnet#767): intervals.icu licenses the
//! Garmin-recorded data it relays on its own terms.

use std::collections::BTreeSet;
use std::fmt;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::transport::{AudiencePolicy, TransportPolicy};

/// Who may read a provider's data among a surface's readers (carnet#1170).
mod audience;

pub use audience::members_only;

/// Where a served item came from, as the trust label on a tool result names
/// it (owl T02 §3.1): what recorded or wrote it, not which service relayed it.
///
/// Each provider key maps to one class
/// ([`source_class_of`](crate::constants::oauth_providers::source_class_of)).
/// Ordered as declared, so a set of classes reads the same on every call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceClass {
    /// Recorded by the athlete's own device: a watch, a bike computer, a
    /// strap, or a file exported from one.
    Device,
    /// Written or computed by another application before it reached Dravr: a
    /// coaching platform, an aggregator, a service read through a session. A provider name
    /// Dravr does not know is one too, the class that claims the least.
    ThirdPartyApp,
    /// Entered by the athlete by hand.
    PatientEntered,
    /// Written by an agent: Dravr's own (a remembered fact, a stored plan) or
    /// an outside client's proposal the athlete confirmed.
    AgentWritten,
}

/// What one rule lets a model see of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiUse {
    /// Everything.
    Allow,
    /// Everything except these fields, which are removed.
    Redact(&'static [&'static str]),
    /// Only these fields: the item's existence (date, sport, duration), not
    /// its content.
    ExistenceOnly(&'static [&'static str]),
    /// Nothing; the item is dropped.
    Deny,
}

/// A provider's AI rules, declared by its terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourcePolicy {
    /// The rule for data the provider recorded itself.
    pub direct: AiUse,
    /// The rule per upstream connector, for a provider that relays data
    /// another service recorded (matched case-insensitively).
    pub by_source: &'static [(&'static str, AiUse)],
    /// The rule for a relayed source `by_source` does not name.
    pub other_sources: AiUse,
}

impl SourcePolicy {
    /// No restriction: the default for a provider whose terms set none.
    pub const ALLOW_ALL: Self = Self {
        direct: AiUse::Allow,
        by_source: &[],
        other_sources: AiUse::Allow,
    };

    /// Nothing reaches a model, recorded or relayed: the policy of a provider
    /// whose data the athlete has not consented to hand to AI.
    pub const DENY_ALL: Self = Self {
        direct: AiUse::Deny,
        by_source: &[],
        other_sources: AiUse::Deny,
    };

    /// The rule this policy sets for an item from `source`.
    #[must_use]
    pub fn rule_for(&self, provider: &str, source: Option<&str>) -> AiUse {
        match source {
            Some(src) if !src.eq_ignore_ascii_case(provider) => self
                .by_source
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(src))
                .map_or(self.other_sources, |(_, rule)| *rule),
            _ => self.direct,
        }
    }
}

/// Looks up a provider's terms by name. Implemented by the provider registry;
/// a provider it does not know has no restriction.
pub trait ProviderTerms: Send + Sync {
    /// The AI policy of `provider`, or `None` when the provider is unknown.
    fn ai_policy(&self, provider: &str) -> Option<&'static SourcePolicy>;

    /// Where `provider`'s terms let its data be served, or `None` when the
    /// provider is unknown.
    fn transport_policy(&self, provider: &str) -> Option<TransportPolicy>;

    /// Where an item `provider` served, recorded upstream by `source`, may be
    /// served by the terms of the provider that served it, or `None` when that
    /// provider is unknown.
    ///
    /// A relay's own terms bind everything it serves, so this is `provider`'s
    /// [`Self::transport_policy`] unless a provider serves several backends'
    /// data under one name: the session readers stamp every item `sciotte`
    /// with the service they read as its `source`, and the backend that read
    /// it is the one whose policy holds (carnet#765). `source` arrives as
    /// stamped, in any case.
    fn item_transport_policy(
        &self,
        provider: &str,
        source: Option<&str>,
    ) -> Option<TransportPolicy> {
        let _ = source;
        self.transport_policy(provider)
    }

    /// Where `relay`'s terms let an item it relays from `source` be served,
    /// when those terms settle that source by name — the transport
    /// counterpart of [`SourcePolicy::by_source`] (carnet#767). `None` (the
    /// default) leaves the item to the relay's own policy and the origin's.
    ///
    /// A named rule decides alone: the relay is the party Dravr holds terms
    /// with for that data, and its terms address the source explicitly.
    /// `source` arrives lowercased.
    fn relayed_transport_policy(&self, relay: &str, source: &str) -> Option<TransportPolicy> {
        let _ = (relay, source);
        None
    }

    /// The services whose own data is served over every transport, by the
    /// name an athlete knows them by, sorted and without repeats: where a
    /// caller on an external transport is pointed when some of the athlete's
    /// data is not served to it. Empty (the default) when the terms are not
    /// enumerable.
    fn served_over_every_transport(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Who `provider`'s terms let read its data among the people a surface
    /// shows it to, or `None` when the provider is unknown (carnet#1170).
    fn audience_policy(&self, provider: &str) -> Option<AudiencePolicy> {
        let _ = provider;
        None
    }
}

/// A provider's terms, with the athlete's AI consent on top.
///
/// A provider in `withheld` is one whose data the athlete has not consented
/// to hand to AI (or withdrew that consent, carnet#726), so a model reads none
/// of it — recorded by it, or relayed under its name by another service. Only
/// the AI rules change; where the data may be served does not.
pub struct WithConsent<'a> {
    /// The providers' declared terms.
    pub terms: &'a dyn ProviderTerms,
    /// Lowercase names of the providers whose AI consent is withheld.
    pub withheld: &'a BTreeSet<String>,
}

impl fmt::Debug for WithConsent<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WithConsent")
            .field("withheld", &self.withheld)
            .finish_non_exhaustive()
    }
}

impl ProviderTerms for WithConsent<'_> {
    fn ai_policy(&self, provider: &str) -> Option<&'static SourcePolicy> {
        if self.withheld.contains(&provider.to_ascii_lowercase()) {
            return Some(&SourcePolicy::DENY_ALL);
        }
        self.terms.ai_policy(provider)
    }

    fn transport_policy(&self, provider: &str) -> Option<TransportPolicy> {
        self.terms.transport_policy(provider)
    }

    fn item_transport_policy(
        &self,
        provider: &str,
        source: Option<&str>,
    ) -> Option<TransportPolicy> {
        self.terms.item_transport_policy(provider, source)
    }

    fn relayed_transport_policy(&self, relay: &str, source: &str) -> Option<TransportPolicy> {
        self.terms.relayed_transport_policy(relay, source)
    }

    fn served_over_every_transport(&self) -> Vec<&'static str> {
        self.terms.served_over_every_transport()
    }

    fn audience_policy(&self, provider: &str) -> Option<AudiencePolicy> {
        self.terms.audience_policy(provider)
    }
}

/// Which gates a read crosses.
///
/// The AI rules when a model reads it, the transport gate when it is served
/// over an external transport, the audience gate when what it feeds is posted
/// into a messaging group chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exposure {
    /// A model reads the data: each provider's AI rules apply.
    pub to_model: bool,
    /// The call is served over an external transport: a
    /// [`TransportPolicy::FirstPartyOnly`] provider's items are dropped.
    pub external: bool,
    /// What the call feeds is posted into a messaging group chat, which the
    /// chat app lets anyone in it read: an [`AudiencePolicy::MembersOnly`]
    /// provider's items are dropped (carnet#1170).
    pub group_chat: bool,
}

impl Exposure {
    /// Whether any gate applies.
    #[must_use]
    pub const fn any(self) -> bool {
        self.to_model || self.external || self.group_chat
    }
}

/// Whether an item from `provider` whose upstream is `source` must stay off
/// an external transport.
///
/// A relayed item whose source the relay's terms name decides by that rule
/// alone ([`ProviderTerms::relayed_transport_policy`]). Otherwise it stays
/// off when the relay's terms keep the item first-party
/// ([`ProviderTerms::item_transport_policy`]), or the source is itself a
/// provider whose terms do.
#[must_use]
pub fn first_party_only(lookup: &dyn ProviderTerms, provider: &str, source: Option<&str>) -> bool {
    let first_party = Some(TransportPolicy::FirstPartyOnly);
    let relay_keeps_first_party = || lookup.item_transport_policy(provider, source) == first_party;
    let Some(src) = source
        .filter(|src| !src.eq_ignore_ascii_case(provider))
        .map(str::to_ascii_lowercase)
    else {
        return relay_keeps_first_party();
    };
    lookup.relayed_transport_policy(provider, &src).map_or_else(
        || relay_keeps_first_party() || lookup.transport_policy(&src) == first_party,
        TransportPolicy::is_first_party_only,
    )
}

/// The rules governing an item from `provider` whose upstream is `source`,
/// in application order. Empty when nothing restricts it.
#[must_use]
pub fn rules_for(lookup: &dyn ProviderTerms, provider: &str, source: Option<&str>) -> Vec<AiUse> {
    let mut rules = Vec::with_capacity(2);
    if let Some(policy) = lookup.ai_policy(provider) {
        rules.push(policy.rule_for(provider, source));
    }
    if let Some(src) = source.filter(|src| !src.eq_ignore_ascii_case(provider)) {
        let normalized = src.to_ascii_lowercase();
        if let Some(policy) = lookup.ai_policy(&normalized) {
            rules.push(policy.direct);
        }
    }
    rules.retain(|rule| *rule != AiUse::Allow);
    rules
}

/// What applying the rules did to one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Unchanged.
    Kept,
    /// Some fields were removed.
    Reduced,
    /// The whole item was dropped.
    Dropped,
}

/// Apply `rules` to one item's JSON object, in order.
///
/// A non-object value is left as is when every rule keeps content, and
/// dropped when any rule denies it: a rule that cannot be honoured
/// field-by-field is honoured whole.
#[must_use]
pub fn apply_to_value(rules: &[AiUse], item: &mut Value) -> Outcome {
    let mut outcome = Outcome::Kept;
    for rule in rules {
        match rule {
            AiUse::Allow => {}
            AiUse::Deny => return Outcome::Dropped,
            AiUse::Redact(fields) => {
                let Some(object) = item.as_object_mut() else {
                    return Outcome::Dropped;
                };
                for field in *fields {
                    if object.remove(*field).is_some() {
                        outcome = Outcome::Reduced;
                    }
                }
            }
            AiUse::ExistenceOnly(keep) => {
                let Some(object) = item.as_object_mut() else {
                    return Outcome::Dropped;
                };
                let before = object.len();
                object.retain(|key, _| keep.contains(&key.as_str()));
                if object.len() != before {
                    outcome = Outcome::Reduced;
                }
            }
        }
    }
    outcome
}

/// A count of what the rules held back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Withheld {
    /// Items the AI rules dropped whole.
    pub dropped: usize,
    /// Items the AI rules reduced to some of their fields.
    pub reduced: usize,
    /// The upstream services the data the AI rules withheld came from.
    pub sources: BTreeSet<String>,
    /// Items dropped because the call is external and their provider's terms
    /// keep them to Dravr's own surfaces.
    pub off_interface: usize,
    /// Of [`Self::off_interface`], the sensitive records an external call is
    /// refused whatever service holds them (a T2 record, or a tier above a
    /// consent grant's ceiling): no source serves them over this interface,
    /// so [`Self::interface_note`] names none for them.
    pub off_interface_tier: usize,
    /// Sensitive records (owl tiers T2, T3) withheld from a model, a human
    /// coach or an outside client because the athlete keeps them from AI:
    /// each field nulled on a row, or each read refused, counted once. A reason of its own
    /// in [`Self::to_note`], whatever service holds them.
    pub sensitive_reduced: usize,
    /// Items, or stored rows derived from them, dropped because what the call
    /// feeds is posted into a messaging group chat and their provider's terms
    /// keep them to Dravr's members (carnet#1170).
    pub off_group_chat: usize,
}

impl Withheld {
    /// Whether anything was held back.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.from_model() && self.off_interface == 0 && self.off_group_chat == 0
    }

    /// Whether the AI rules or the athlete's tier consent held anything back.
    #[must_use]
    pub const fn from_model(&self) -> bool {
        self.dropped > 0 || self.reduced > 0 || self.sensitive_reduced > 0
    }

    /// Fold another count into this one.
    pub fn merge(&mut self, other: Self) {
        self.dropped += other.dropped;
        self.reduced += other.reduced;
        self.sources.extend(other.sources);
        self.off_interface += other.off_interface;
        self.off_interface_tier += other.off_interface_tier;
        self.sensitive_reduced += other.sensitive_reduced;
        self.off_group_chat += other.off_group_chat;
    }

    fn record(&mut self, outcome: Outcome, provider: &str, source: Option<&str>) {
        match outcome {
            Outcome::Kept => return,
            Outcome::Reduced => self.reduced += 1,
            Outcome::Dropped => self.dropped += 1,
        }
        self.sources
            .insert(source.unwrap_or(provider).to_ascii_lowercase());
    }

    /// The neutral note a model reads in place of what was withheld: enough
    /// to say that data exists it cannot see, never the data itself.
    ///
    /// Each cause has its reason and its own text: `provider_terms` while the
    /// provider rules held anything back, `sensitive_tier` while the
    /// athlete's tier consent did ([`Self::sensitive_reduced`]). `reason` is
    /// the first of `reasons`; a note may carry both.
    #[must_use]
    pub fn to_note(&self) -> Value {
        const PROVIDER_TERMS: &str = "Some of this athlete's data is withheld from AI, by the terms of the service it came from or because the athlete has not consented to AI use of that service's data. Where it is a missing consent, only the athlete can give it, in Dravr's Privacy & Data settings under AI use of your data. The athlete can still see it in the app; do not guess its contents.";
        const SENSITIVE_TIER: &str = "Some of this athlete's sensitive records (health records, or their notes and their agent's memory) are withheld because the athlete keeps them from AI. Only the athlete can allow it, in Dravr's Privacy & Data settings under Sensitive health records. The athlete can still see them in the app; do not guess their contents.";
        let mut reasons = Vec::new();
        let mut notes = Vec::new();
        if self.dropped > 0 || self.reduced > 0 {
            reasons.push("provider_terms");
            notes.push(PROVIDER_TERMS);
        }
        if self.sensitive_reduced > 0 {
            reasons.push("sensitive_tier");
            notes.push(SENSITIVE_TIER);
        }
        serde_json::json!({
            "items_dropped": self.dropped,
            "items_reduced": self.reduced,
            "sensitive_withheld": self.sensitive_reduced,
            "sources": self.sources.iter().collect::<Vec<_>>(),
            "reason": reasons.first().copied().unwrap_or("provider_terms"),
            "reasons": reasons,
            "note": notes.join(" "),
        })
    }

    /// The neutral note a caller on an external transport reads in place of
    /// what was dropped for it: that data exists and is not served here —
    /// never what it is, nor which service it came from — and which services
    /// `lookup` serves over every transport, so the caller can tell the
    /// athlete what does work here instead of stopping at a dead end.
    #[must_use]
    pub fn interface_note(&self, lookup: &dyn ProviderTerms) -> Value {
        const UNAVAILABLE: &str = "Some of this athlete's data is not available over this interface. The athlete can see it in the Dravr app; do not guess its contents.";
        const FROM_NO_SOURCE: &str = "Some of this athlete's data is not available over this interface, whichever service holds it. The athlete can see it in the Dravr app; do not guess its contents.";
        // Only a drop under a provider's terms can be made up by a source
        // that is served here; a sensitive record no source serves cannot.
        if self.off_interface_tier >= self.off_interface {
            return serde_json::json!({
                "items_unavailable": self.off_interface,
                "reason": "not_available_over_this_interface",
                "available_sources": Vec::<&str>::new(),
                "note": FROM_NO_SOURCE,
            });
        }
        let available = lookup.served_over_every_transport();
        let note = if available.is_empty() {
            UNAVAILABLE.to_owned()
        } else {
            format!(
                "{UNAVAILABLE} Data from these sources is served over this interface: {}. The athlete can connect one of them, or bring their own data in through it, to use it here.",
                available.join(", ")
            )
        };
        serde_json::json!({
            "items_unavailable": self.off_interface,
            "reason": "not_available_over_this_interface",
            "available_sources": available,
            "note": note,
        })
    }
}

/// Filter typed items for the gates `exposure` names.
///
/// `origin` names each item's provider and upstream source. On an external
/// call, an item whose terms keep it first-party is dropped whole. For a
/// model, an item no AI rule restricts is passed through untouched, without a
/// serde round trip; a restricted item is serialized, reduced and deserialized
/// back. `required` lists the string fields the type cannot deserialize
/// without, filled with a neutral placeholder when a rule removed them. An
/// item that still cannot be rebuilt is dropped — a rule is never relaxed to
/// keep an item typed.
pub fn filter_items<T, F>(
    lookup: &dyn ProviderTerms,
    items: Vec<T>,
    origin: F,
    required: &[&str],
    exposure: Exposure,
) -> (Vec<T>, Withheld)
where
    T: Serialize + DeserializeOwned,
    F: Fn(&T) -> (String, Option<String>),
{
    let mut withheld = Withheld::default();
    let mut kept = Vec::with_capacity(items.len());
    for item in items {
        let (provider, source) = origin(&item);
        if exposure.external && first_party_only(lookup, &provider, source.as_deref()) {
            withheld.off_interface += 1;
            continue;
        }
        if exposure.group_chat && members_only(lookup, &provider, source.as_deref()) {
            withheld.off_group_chat += 1;
            continue;
        }
        if !exposure.to_model {
            kept.push(item);
            continue;
        }
        let rules = rules_for(lookup, &provider, source.as_deref());
        if rules.is_empty() {
            kept.push(item);
            continue;
        }
        let Ok(mut value) = serde_json::to_value(&item) else {
            withheld.record(Outcome::Dropped, &provider, source.as_deref());
            continue;
        };
        let outcome = apply_to_value(&rules, &mut value);
        if outcome == Outcome::Kept {
            kept.push(item);
            continue;
        }
        let rebuilt = (outcome == Outcome::Reduced)
            .then(|| fill_required(value, required))
            .and_then(|value| serde_json::from_value(value).ok());
        match rebuilt {
            Some(reduced) => {
                kept.push(reduced);
                withheld.record(outcome, &provider, source.as_deref());
            }
            None => withheld.record(Outcome::Dropped, &provider, source.as_deref()),
        }
    }
    (kept, withheld)
}

/// Placeholder for a required text field a rule removed.
pub const WITHHELD_PLACEHOLDER: &str = "(withheld by provider terms)";

fn fill_required(mut value: Value, required: &[&str]) -> Value {
    if let Some(object) = value.as_object_mut() {
        for field in required {
            object
                .entry((*field).to_owned())
                .or_insert_with(|| Value::String(WITHHELD_PLACEHOLDER.to_owned()));
        }
    }
    value
}

/// Filter every provider item found anywhere in a JSON tree, in place, for
/// the gates `exposure` names.
///
/// An item is any object carrying a string `provider` key (and optionally a
/// `source` key). Items are filtered where they sit: a dropped item is removed
/// from its array, or replaced by `null` as an object field. This is the
/// backstop at the tool output boundary, for structured data a read path did
/// not already filter.
pub fn filter_json(lookup: &dyn ProviderTerms, value: &mut Value, exposure: Exposure) -> Withheld {
    let mut withheld = Withheld::default();
    filter_json_into(lookup, value, exposure, &mut withheld);
    withheld
}

/// Whether any provider item found in a JSON tree is one whose terms keep it
/// first-party — what a reply built from this value inherits (carnet#769).
///
/// Items are found where [`filter_json`] looks for them: any object carrying
/// a string `provider` key, below the root. The root itself is the result's
/// envelope, whose `provider` names what was asked, not data that was served.
#[must_use]
pub fn carries_first_party_only(lookup: &dyn ProviderTerms, value: &Value) -> bool {
    let children: Box<dyn Iterator<Item = &Value>> = match value {
        Value::Array(items) => Box::new(items.iter()),
        Value::Object(object) => Box::new(object.values()),
        _ => return false,
    };
    children.into_iter().any(|child| {
        child
            .as_object()
            .and_then(item_origin)
            .is_some_and(|(provider, source)| {
                first_party_only(lookup, &provider, source.as_deref())
            })
            || carries_first_party_only(lookup, child)
    })
}

fn item_origin(object: &Map<String, Value>) -> Option<(String, Option<String>)> {
    let provider = object.get("provider")?.as_str()?.to_owned();
    let source = object
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((provider, source))
}

/// Applies the gates to `value` if it is an item; true when it was dropped.
fn filter_item(
    lookup: &dyn ProviderTerms,
    value: &mut Value,
    exposure: Exposure,
    withheld: &mut Withheld,
) -> bool {
    let Some((provider, source)) = value.as_object().and_then(item_origin) else {
        return false;
    };
    if exposure.external && first_party_only(lookup, &provider, source.as_deref()) {
        withheld.off_interface += 1;
        return true;
    }
    if exposure.group_chat && members_only(lookup, &provider, source.as_deref()) {
        withheld.off_group_chat += 1;
        return true;
    }
    if !exposure.to_model {
        return false;
    }
    let rules = rules_for(lookup, &provider, source.as_deref());
    if rules.is_empty() {
        return false;
    }
    let outcome = apply_to_value(&rules, value);
    withheld.record(outcome, &provider, source.as_deref());
    outcome == Outcome::Dropped
}

fn filter_json_into(
    lookup: &dyn ProviderTerms,
    value: &mut Value,
    exposure: Exposure,
    withheld: &mut Withheld,
) {
    match value {
        Value::Array(items) => {
            items.retain_mut(|item| !filter_item(lookup, item, exposure, withheld));
            for item in items {
                filter_json_into(lookup, item, exposure, withheld);
            }
        }
        Value::Object(object) => {
            for child in object.values_mut() {
                if filter_item(lookup, child, exposure, withheld) {
                    *child = Value::Null;
                } else {
                    filter_json_into(lookup, child, exposure, withheld);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    /// A read for a model on one of Dravr's own surfaces.
    const MODEL: Exposure = Exposure {
        to_model: true,
        external: false,
        group_chat: false,
    };

    /// A read for a model whose answer leaves over an external transport.
    const EXTERNAL_MODEL: Exposure = Exposure {
        to_model: true,
        external: true,
        group_chat: false,
    };

    const NOLIO_KEEP: &[&str] = &["id", "provider", "source", "sport_type", "start_date"];

    const NOLIO: SourcePolicy = SourcePolicy {
        direct: AiUse::Allow,
        by_source: &[
            ("garmin", AiUse::Allow),
            ("strava", AiUse::ExistenceOnly(NOLIO_KEEP)),
            ("whoop", AiUse::ExistenceOnly(NOLIO_KEEP)),
            ("zepp", AiUse::Deny),
        ],
        other_sources: AiUse::Allow,
    };

    const WHOOP: SourcePolicy = SourcePolicy {
        direct: AiUse::Redact(&["recovery_score"]),
        by_source: &[],
        other_sources: AiUse::Allow,
    };

    struct Lookup;

    impl ProviderTerms for Lookup {
        fn ai_policy(&self, provider: &str) -> Option<&'static SourcePolicy> {
            match provider {
                "nolio" => Some(&NOLIO),
                "whoop" => Some(&WHOOP),
                "garmin" | "strava" => Some(&SourcePolicy::ALLOW_ALL),
                _ => None,
            }
        }

        fn transport_policy(&self, provider: &str) -> Option<TransportPolicy> {
            match provider {
                "nolio" | "coros" => Some(TransportPolicy::FirstPartyOnly),
                "whoop" | "garmin" | "strava" | "intervals" => Some(TransportPolicy::AnyTransport),
                _ => None,
            }
        }

        /// The relay `intervals` settles `coros` by name; nothing else.
        fn relayed_transport_policy(&self, relay: &str, source: &str) -> Option<TransportPolicy> {
            (relay == "intervals" && source == "coros").then_some(TransportPolicy::AnyTransport)
        }
    }

    #[test]
    fn the_note_gives_each_cause_its_own_reason_and_text() {
        let terms = Withheld {
            dropped: 1,
            ..Withheld::default()
        };
        let note = terms.to_note();
        assert_eq!(
            note["reason"], "provider_terms",
            "bug: a provider hold-back keeps its reason: {note}"
        );
        assert_eq!(
            note["reasons"],
            json!(["provider_terms"]),
            "bug: one cause, one reason: {note}"
        );

        let sensitive = Withheld {
            sensitive_reduced: 2,
            ..Withheld::default()
        };
        assert!(
            sensitive.from_model(),
            "a tier hold-back is noted to a model"
        );
        let note = sensitive.to_note();
        assert_eq!(
            note["reason"], "sensitive_tier",
            "bug: a tier hold-back has its own reason: {note}"
        );
        assert_eq!(
            note["sensitive_withheld"], 2,
            "bug: the note counts each withheld record: {note}"
        );
        let text = note["note"].as_str().unwrap_or_default();
        assert!(
            text.contains("keeps them from AI") && !text.contains("terms of the service"),
            "bug: the tier note is its own, not the provider terms': {text}"
        );

        let mut both = terms;
        both.merge(sensitive);
        let note = both.to_note();
        assert_eq!(
            note["reasons"],
            json!(["provider_terms", "sensitive_tier"]),
            "bug: a merged count carries both causes: {note}"
        );
        let text = note["note"].as_str().unwrap_or_default();
        assert!(
            text.contains("terms of the service") && text.contains("keeps them from AI"),
            "bug: a merged note carries both texts: {text}"
        );
    }

    #[test]
    fn a_provider_without_ai_consent_reaches_no_model_recorded_or_relayed() {
        let withheld = BTreeSet::from(["whoop".to_owned()]);
        let terms = WithConsent {
            terms: &Lookup,
            withheld: &withheld,
        };
        let mut payload = json!([
            {"provider": "whoop", "hrv_ms": 62.0},
            {"provider": "WHOOP", "hrv_ms": 60.0},
            {"provider": "nolio", "source": "whoop", "sport_type": "row"},
            {"provider": "garmin", "name": "Hills"}
        ]);
        let outcome = filter_json(&terms, &mut payload, MODEL);
        assert_eq!(payload, json!([{"provider": "garmin", "name": "Hills"}]));
        assert_eq!(outcome.dropped, 3);
        assert_eq!(
            terms.transport_policy("whoop"),
            Some(TransportPolicy::AnyTransport),
            "consent changes what a model reads, never where data is served"
        );

        let mut unwithheld = json!([{"provider": "whoop", "hrv_ms": 62.0}]);
        let none = BTreeSet::new();
        let consented = WithConsent {
            terms: &Lookup,
            withheld: &none,
        };
        assert!(filter_json(&consented, &mut unwithheld, MODEL).is_empty());
        assert_eq!(unwithheld, json!([{"provider": "whoop", "hrv_ms": 62.0}]));
    }

    #[test]
    fn relay_rule_then_origin_rule() {
        assert_eq!(rules_for(&Lookup, "garmin", None), []);
        assert_eq!(rules_for(&Lookup, "nolio", Some("garmin")), []);
        assert_eq!(rules_for(&Lookup, "nolio", Some("ZEPP")), vec![AiUse::Deny]);
        assert_eq!(
            rules_for(&Lookup, "nolio", Some("whoop")),
            vec![
                AiUse::ExistenceOnly(NOLIO_KEEP),
                AiUse::Redact(&["recovery_score"])
            ]
        );
        assert_eq!(
            rules_for(&Lookup, "whoop", Some("whoop")),
            vec![AiUse::Redact(&["recovery_score"])]
        );
        assert_eq!(rules_for(&Lookup, "unknown", Some("other")), []);
    }

    #[test]
    fn a_mixed_result_reaches_the_model_only_as_the_nolio_policy_permits() {
        let mut payload = json!({
            "activities": [
                {"id": "1", "provider": "nolio", "source": "garmin", "sport_type": "ride",
                 "start_date": "2026-09-30", "name": "Hills", "average_heart_rate": 150},
                {"id": "2", "provider": "nolio", "source": "strava", "sport_type": "run",
                 "start_date": "2026-09-29", "name": "Tempo", "average_heart_rate": 160},
                {"id": "3", "provider": "nolio", "source": "whoop", "sport_type": "row",
                 "start_date": "2026-09-28", "name": "Erg", "recovery_score": 34},
                {"id": "4", "provider": "nolio", "source": "zepp", "sport_type": "walk",
                 "start_date": "2026-09-27", "name": "Walk"}
            ],
            "count": 4
        });
        let withheld = filter_json(&Lookup, &mut payload, MODEL);

        assert_eq!(
            payload["activities"],
            json!([
                {"id": "1", "provider": "nolio", "source": "garmin", "sport_type": "ride",
                 "start_date": "2026-09-30", "name": "Hills", "average_heart_rate": 150},
                {"id": "2", "provider": "nolio", "source": "strava", "sport_type": "run",
                 "start_date": "2026-09-29"},
                {"id": "3", "provider": "nolio", "source": "whoop", "sport_type": "row",
                 "start_date": "2026-09-28"}
            ])
        );
        assert_eq!(withheld.dropped, 1);
        assert_eq!(withheld.reduced, 2);
        assert_eq!(
            withheld
                .sources
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["strava", "whoop", "zepp"]
        );
    }

    #[test]
    fn a_dropped_object_field_becomes_null() {
        let mut payload = json!({"latest": {"provider": "nolio", "source": "zepp", "id": "9"}});
        let withheld = filter_json(&Lookup, &mut payload, MODEL);
        assert_eq!(payload, json!({"latest": null}));
        assert_eq!(withheld.dropped, 1);
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct Item {
        id: String,
        name: String,
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recovery_score: Option<u32>,
    }

    fn item(id: &str, provider: &str, source: Option<&str>) -> Item {
        Item {
            id: id.to_owned(),
            name: "Session".to_owned(),
            provider: provider.to_owned(),
            source: source.map(str::to_owned),
            recovery_score: Some(40),
        }
    }

    #[test]
    fn typed_items_are_reduced_rebuilt_or_dropped() {
        let items = vec![
            item("a", "garmin", None),
            item("b", "whoop", None),
            item("c", "nolio", Some("strava")),
            item("d", "nolio", Some("zepp")),
        ];
        let (kept, withheld) = filter_items(
            &Lookup,
            items,
            |i| (i.provider.clone(), i.source.clone()),
            &["name"],
            MODEL,
        );

        assert_eq!(kept.len(), 3);
        assert_eq!(kept[0], item("a", "garmin", None));
        assert_eq!(kept[1].recovery_score, None, "WHOOP's score is redacted");
        assert_eq!(kept[1].name, "Session", "WHOOP's measurements stay");
        assert_eq!(kept[2].name, WITHHELD_PLACEHOLDER);
        assert_eq!(kept[2].recovery_score, None);
        assert_eq!(withheld.dropped, 1);
        assert_eq!(withheld.reduced, 2);
    }

    #[test]
    fn an_item_no_rule_touches_is_not_counted() {
        let (kept, withheld) = filter_items(
            &Lookup,
            vec![item("a", "strava", None)],
            |i| (i.provider.clone(), i.source.clone()),
            &["name"],
            MODEL,
        );
        assert_eq!(kept.len(), 1);
        assert!(withheld.is_empty());
    }

    #[test]
    fn a_first_party_only_relay_or_origin_stays_off_external_transports() {
        assert!(first_party_only(&Lookup, "nolio", Some("garmin")));
        assert!(first_party_only(&Lookup, "nolio", None));
        assert!(
            first_party_only(&Lookup, "intervals", Some("NOLIO")),
            "an item whose source names a first-party-only provider"
        );
        assert!(!first_party_only(&Lookup, "strava", None));
        assert!(!first_party_only(&Lookup, "garmin", Some("strava")));
        assert!(!first_party_only(&Lookup, "unknown", Some("other")));
    }

    /// One name serving two backends' data, as the session readers do: its
    /// `strava` backend keeps its data first-party, its `garmin` one does not.
    struct SessionReaders;

    impl ProviderTerms for SessionReaders {
        fn ai_policy(&self, _provider: &str) -> Option<&'static SourcePolicy> {
            None
        }

        fn transport_policy(&self, provider: &str) -> Option<TransportPolicy> {
            match provider {
                "reader" => Some(TransportPolicy::FirstPartyOnly),
                "reader_garmin" | "garmin" => Some(TransportPolicy::AnyTransport),
                _ => None,
            }
        }

        fn item_transport_policy(
            &self,
            provider: &str,
            source: Option<&str>,
        ) -> Option<TransportPolicy> {
            match (provider, source) {
                ("reader", Some("garmin")) => self.transport_policy("reader_garmin"),
                _ => self.transport_policy(provider),
            }
        }
    }

    #[test]
    fn a_relay_serving_several_backends_is_judged_by_the_backend_that_read_the_item() {
        assert!(first_party_only(&SessionReaders, "reader", None));
        assert!(first_party_only(&SessionReaders, "reader", Some("strava")));
        assert!(
            !first_party_only(&SessionReaders, "reader", Some("garmin")),
            "the garmin backend's policy, not the strava backend's"
        );

        let none = BTreeSet::new();
        let consented = WithConsent {
            terms: &SessionReaders,
            withheld: &none,
        };
        assert!(
            !first_party_only(&consented, "reader", Some("garmin")),
            "consent forwards the per-item resolution"
        );
        assert!(first_party_only(&consented, "reader", None));
    }

    #[test]
    fn a_relay_rule_naming_the_source_decides_alone() {
        assert!(
            !first_party_only(&Lookup, "intervals", Some("COROS")),
            "the relay's terms settle a source they name, whatever the origin declares"
        );
        assert!(
            first_party_only(&Lookup, "coros", None),
            "the origin's own data keeps its own policy"
        );
        assert!(
            first_party_only(&Lookup, "intervals", Some("nolio")),
            "a source the relay does not name keeps the origin rule"
        );
        assert!(
            first_party_only(&Lookup, "nolio", Some("coros")),
            "a relay without a rule for the source keeps its own policy"
        );
        let none = BTreeSet::new();
        let consented = WithConsent {
            terms: &Lookup,
            withheld: &none,
        };
        assert!(
            !first_party_only(&consented, "intervals", Some("coros")),
            "the consent wrapper forwards the relay's rule"
        );
    }

    fn mixed_items() -> Vec<Item> {
        vec![
            item("a", "garmin", None),
            item("b", "whoop", None),
            item("c", "nolio", Some("garmin")),
            item("d", "intervals", Some("nolio")),
        ]
    }

    fn ids(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn an_external_call_drops_first_party_only_items_and_counts_them_apart() {
        let origin = |i: &Item| (i.provider.clone(), i.source.clone());
        let (kept, withheld) =
            filter_items(&Lookup, mixed_items(), origin, &["name"], EXTERNAL_MODEL);
        assert_eq!(ids(&kept), vec!["a", "b"]);
        assert_eq!(kept[1].recovery_score, None, "the AI rules still apply");
        assert_eq!(withheld.off_interface, 2);
        assert_eq!((withheld.dropped, withheld.reduced), (0, 1));
        assert_eq!(
            withheld
                .sources
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["whoop"],
            "the interface tally names no source"
        );

        let (kept, withheld) = filter_items(&Lookup, mixed_items(), origin, &["name"], MODEL);
        assert_eq!(
            ids(&kept),
            vec!["a", "b", "c", "d"],
            "first-party: all of it"
        );
        assert_eq!(withheld.off_interface, 0);

        let api_read = Exposure {
            to_model: false,
            external: true,
            group_chat: false,
        };
        let (kept, withheld) = filter_items(&Lookup, mixed_items(), origin, &["name"], api_read);
        assert_eq!(ids(&kept), vec!["a", "b"]);
        assert_eq!(
            kept[1].recovery_score,
            Some(40),
            "no model reads it, so the AI rules do not apply"
        );
        assert_eq!(withheld.off_interface, 2);
        assert!(!withheld.from_model());
    }

    #[test]
    fn the_json_backstop_drops_first_party_only_items_on_an_external_call() {
        let payload = json!({
            "activities": [
                {"id": "1", "provider": "garmin", "name": "Hills"},
                {"id": "2", "provider": "nolio", "source": "garmin", "name": "Tempo"}
            ],
            "latest": {"id": "2", "provider": "nolio", "name": "Tempo"}
        });
        let mut external = payload.clone();
        let withheld = filter_json(&Lookup, &mut external, EXTERNAL_MODEL);
        assert_eq!(
            external,
            json!({
                "activities": [{"id": "1", "provider": "garmin", "name": "Hills"}],
                "latest": null
            })
        );
        assert_eq!(withheld.off_interface, 2);
        let note = withheld.interface_note(&Lookup);
        assert_eq!(
            note["items_unavailable"], 2,
            "bug: the note must count every item kept off the interface: {note}"
        );
        assert_eq!(
            note["available_sources"],
            json!([]),
            "bug: terms that cannot be enumerated must name no source: {note}"
        );
        assert!(
            !note["note"]
                .as_str()
                .unwrap_or_default()
                .contains("served over"),
            "terms that cannot be enumerated name no source: {note}"
        );

        let mut first_party = payload.clone();
        assert!(filter_json(&Lookup, &mut first_party, MODEL).is_empty());
        assert_eq!(first_party, payload);
    }

    #[test]
    fn a_value_carries_first_party_only_data_wherever_an_item_sits() {
        assert!(carries_first_party_only(
            &Lookup,
            &json!({"week": {"sessions": [{"provider": "intervals", "source": "nolio"}]}})
        ));
        assert!(carries_first_party_only(
            &Lookup,
            &json!([{"provider": "nolio", "id": "1"}])
        ));
        assert!(!carries_first_party_only(
            &Lookup,
            &json!({"activities": [{"provider": "garmin"}, {"provider": "strava", "source": "garmin"}]})
        ));
        assert!(
            !carries_first_party_only(&Lookup, &json!({"provider": 3, "note": "nolio"})),
            "only an item's provider names a source"
        );
        assert!(
            !carries_first_party_only(&Lookup, &json!({"provider": "nolio", "activities": []})),
            "the envelope names what was asked, not what was served"
        );
    }
}
