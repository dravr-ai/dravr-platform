// ABOUTME: The account tiers as the admin console names them — one option list for the tier select, one label for every row
// ABOUTME: A tier the console does not know reads as the server's own slug, never as Starter

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import type { UserTier } from '@pierre/shared-types';

/** The name of every tier; a tier added to `UserTier` does not compile until it has one. */
const TIER_LABELS: Record<UserTier, string> = {
  starter: 'Starter',
  athlete_plus: 'Athlete Plus',
  athlete_pro: 'Athlete Pro',
  professional: 'Professional',
  enterprise: 'Enterprise',
};

/** Every tier an admin can put an account on, in plan order. */
export const ADMIN_TIER_OPTIONS: ReadonlyArray<{ value: UserTier; label: string }> = (
  Object.keys(TIER_LABELS) as UserTier[]
).map((value) => ({ value, label: TIER_LABELS[value] }));

/** The tier `slug` names, or `null` for one the console does not know. */
export function knownAdminTier(slug: string): UserTier | null {
  return ADMIN_TIER_OPTIONS.find((option) => option.value === slug)?.value ?? null;
}

/** `slug` as the console prints it: its label, or the slug itself when unknown. */
export function adminTierLabel(slug: string): string {
  return ADMIN_TIER_OPTIONS.find((option) => option.value === slug)?.label ?? slug;
}
