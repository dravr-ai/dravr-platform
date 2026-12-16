// ABOUTME: UserTier — what an account pays for: its slugs, labels, request limit and the tenant plan it buys
// ABOUTME: The one parser and the one spelling of every tier; the database, the wire and the CLI all read it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::fmt::{Display, Formatter, Result as FmtResult};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::TenantPlan;
use crate::constants::tiers;
use crate::errors::{AppError, AppResult};

/// What an account pays for, which sets its usage limits.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum UserTier {
    /// Free tier with basic limits
    #[serde(rename = "starter")]
    Starter,
    /// An athlete's first paid plan (registre#1062)
    #[serde(rename = "athlete_plus")]
    AthletePlus,
    /// An athlete's larger paid plan (registre#1062)
    #[serde(rename = "athlete_pro")]
    AthletePro,
    /// A coach's paid plan, with higher limits
    #[serde(rename = "professional")]
    Professional,
    /// Enterprise tier with unlimited access
    #[serde(rename = "enterprise")]
    Enterprise,
}

impl Display for UserTier {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str(self.display_name())
    }
}

impl UserTier {
    /// Every tier, from the free one up.
    pub const ALL: [Self; 5] = [
        Self::Starter,
        Self::AthletePlus,
        Self::AthletePro,
        Self::Professional,
        Self::Enterprise,
    ];

    /// Get monthly request limit for this tier
    #[must_use]
    pub const fn monthly_limit(&self) -> Option<u32> {
        match self {
            Self::Starter | Self::AthletePlus | Self::AthletePro => Some(10_000),
            Self::Professional => Some(100_000),
            Self::Enterprise => None, // Unlimited
        }
    }

    /// Get display name for this tier
    #[must_use]
    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::Starter => "Starter",
            Self::AthletePlus => "Athlete Plus",
            Self::AthletePro => "Athlete Pro",
            Self::Professional => "Professional",
            Self::Enterprise => "Enterprise",
        }
    }

    /// The tier's slug: what the database stores and every API sends.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Starter => tiers::STARTER,
            Self::AthletePlus => tiers::ATHLETE_PLUS,
            Self::AthletePro => tiers::ATHLETE_PRO,
            Self::Professional => tiers::PROFESSIONAL,
            Self::Enterprise => tiers::ENTERPRISE,
        }
    }

    /// The plan a tenant holds when its owner is on this tier.
    ///
    /// An athlete tier raises the athlete's own limits and nothing their
    /// tenant shares, so the tenant stays on Starter. `tenants.plan` holds
    /// this, never the tier's own slug.
    #[must_use]
    pub const fn tenant_plan(&self) -> TenantPlan {
        match self {
            Self::Starter | Self::AthletePlus | Self::AthletePro => TenantPlan::Starter,
            Self::Professional => TenantPlan::Professional,
            Self::Enterprise => TenantPlan::Enterprise,
        }
    }

    /// Read a tier an admin typed, in any case.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::invalid_input`] naming every accepted slug when the
    /// text is none of them: falling back to Starter would hide a typo.
    pub fn parse_choice(text: &str) -> AppResult<Self> {
        Self::from_str(&text.to_ascii_lowercase()).map_err(|_| {
            AppError::invalid_input(format!(
                "Unknown tier '{text}' — expected one of: {}",
                Self::ALL.each_ref().map(Self::as_str).join(", ")
            ))
        })
    }
}

impl FromStr for UserTier {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            tiers::STARTER => Ok(Self::Starter),
            tiers::ATHLETE_PLUS => Ok(Self::AthletePlus),
            tiers::ATHLETE_PRO => Ok(Self::AthletePro),
            tiers::PROFESSIONAL => Ok(Self::Professional),
            tiers::ENTERPRISE => Ok(Self::Enterprise),
            _ => Err(AppError::invalid_input(format!("Invalid user tier: {s}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tier_has_one_slug_in_serde_as_str_and_from_str() {
        let slugs = [
            "starter",
            "athlete_plus",
            "athlete_pro",
            "professional",
            "enterprise",
        ];
        for (tier, slug) in UserTier::ALL.into_iter().zip(slugs) {
            assert_eq!(tier.as_str(), slug, "bug: {tier} stores another slug");
            assert_eq!(
                serde_json::to_value(&tier).unwrap(),
                serde_json::json!(slug),
                "bug: {tier} is sent as something other than its stored slug"
            );
            assert_eq!(
                serde_json::from_value::<UserTier>(serde_json::json!(slug)).unwrap(),
                tier,
                "bug: the wire slug {slug} reads as another tier"
            );
            assert_eq!(
                UserTier::from_str(slug).unwrap(),
                tier,
                "bug: the stored slug {slug} reads as another tier"
            );
        }
    }

    #[test]
    fn an_unknown_slug_is_refused_and_never_read_as_a_tier() {
        for slug in ["", "pro", "plus", "athleteplus", "Professional", "trial"] {
            assert!(
                UserTier::from_str(slug).is_err(),
                "bug: {slug:?} was read as a tier"
            );
            assert!(
                serde_json::from_value::<UserTier>(serde_json::json!(slug)).is_err(),
                "bug: {slug:?} was read off the wire as a tier"
            );
        }
    }

    #[test]
    fn an_admin_types_a_tier_in_any_case_and_a_typo_names_the_choices() {
        assert_eq!(
            UserTier::parse_choice("Athlete_Plus").unwrap(),
            UserTier::AthletePlus,
            "bug: the case of a typed tier matters"
        );
        let refusal = UserTier::parse_choice("plus").unwrap_err().to_string();
        for tier in UserTier::ALL {
            assert!(
                refusal.contains(tier.as_str()),
                "bug: the refusal does not offer {}: {refusal}",
                tier.as_str()
            );
        }
    }

    #[test]
    fn an_athlete_tier_leaves_the_tenant_on_starter() {
        let plans = UserTier::ALL.map(|tier| tier.tenant_plan());
        assert_eq!(
            plans,
            [
                TenantPlan::Starter,
                TenantPlan::Starter,
                TenantPlan::Starter,
                TenantPlan::Professional,
                TenantPlan::Enterprise,
            ],
            "bug: a tier buys its owner's tenant the wrong plan"
        );
    }
}
