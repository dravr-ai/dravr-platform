// ABOUTME: Sliding drawer component that shows detailed user information
// ABOUTME: Displays user profile, rate limits, activity, and admin actions (approve, suspend, impersonate, group coach grant, cohorts, admin role)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useId, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { adminApi } from '../services/api';
import { confirmWithPasskey } from '../services/api/adminStepUp';
import type { User, UserTier } from '../types/api';
import { hasAdminRole } from '@pierre/shared-types';
import { ALERT_TONE, Button, Card, Select } from './ui';
import { Badge } from './ui/Badge';
import AdminActionError from './AdminActionError';
import PasswordResetModal from './PasswordResetModal';
import { useAuth } from '../hooks/useAuth';
import { QUERY_KEYS } from '@pierre/shared-constants';
import FeatureFlagsPanel from './FeatureFlagsPanel';
import UserCohortEditor from './UserCohortEditor';
import { formatCost } from '../utils/formatCost';
import { formatDateTime } from '@pierre/chat-utils';
import { ADMIN_LOCALE } from '../utils/adminLocale';
import { offersSuspend } from '../utils/suspendOffer';
import { useDialog } from '../hooks/useDialog';
import { ADMIN_TIER_OPTIONS, adminTierLabel, knownAdminTier } from '../utils/adminTier';

interface UserDetailDrawerProps {
  user: User | null;
  isOpen: boolean;
  onClose: () => void;
  onAction: (user: User, action: 'approve' | 'suspend') => void;
}

export default function UserDetailDrawer({
  user,
  isOpen,
  onClose,
  onAction
}: UserDetailDrawerProps) {
  const [isResetModalOpen, setIsResetModalOpen] = useState(false);
  const [isImpersonating, setIsImpersonating] = useState(false);
  const [overrideEditing, setOverrideEditing] = useState(false);
  const [overrideMonthly, setOverrideMonthly] = useState<string>('');
  const [overrideNote, setOverrideNote] = useState<string>('');
  const [tierEditing, setTierEditing] = useState(false);
  const [tierValue, setTierValue] = useState<UserTier | ''>('');
  const [roleConfirming, setRoleConfirming] = useState(false);
  const { user: viewer, startImpersonation } = useAuth();
  const queryClient = useQueryClient();

  // Never an admin: the server refuses to impersonate one.
  const canImpersonate = !!user && !hasAdminRole(user) && user.user_status === 'active';

  const handleImpersonate = async () => {
    if (!user || !canImpersonate) return;

    setIsImpersonating(true);
    try {
      await startImpersonation(user.id, `Viewing user account from admin panel`);
      onClose();
    } catch (error) {
      console.error('Failed to start impersonation:', error);
    } finally {
      setIsImpersonating(false);
    }
  };

  const { data: rateLimit, isLoading: rateLimitLoading } = useQuery({
    queryKey: QUERY_KEYS.adminUsers.rateLimit(user?.id),
    queryFn: () => user ? adminApi.getUserRateLimit(user.id) : null,
    enabled: !!user && isOpen,
  });

  const { data: activity, isLoading: activityLoading } = useQuery({
    queryKey: QUERY_KEYS.adminUsers.activity(user?.id),
    queryFn: () => user ? adminApi.getUserActivity(user.id, 30) : null,
    enabled: !!user && isOpen,
  });

  const { data: usage, isLoading: usageLoading } = useQuery({
    queryKey: QUERY_KEYS.adminUsers.usage(user?.id),
    queryFn: () => user ? adminApi.getUserUsage(user.id) : null,
    enabled: !!user && isOpen,
  });

  const adminProfileKey = QUERY_KEYS.adminUsers.adminProfile(user?.id);
  const { data: adminProfile, isLoading: adminProfileLoading } = useQuery({
    queryKey: adminProfileKey,
    queryFn: () => user ? adminApi.getUserAdminProfile(user.id) : null,
    enabled: !!user && isOpen,
  });

  const formatPersona = (slug: string) =>
    slug.replace(/_/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());

  const refetchRateLimit = () => {
    queryClient.invalidateQueries({
      queryKey: QUERY_KEYS.adminUsers.rateLimit(user?.id),
    });
  };

  const setOverrideMutation = useMutation({
    mutationFn: () => {
      if (!user) return Promise.reject(new Error('no user'));
      const parseLimit = (v: string): number | null => {
        const trimmed = v.trim();
        if (trimmed === '' || trimmed.toLowerCase() === 'unlimited') return null;
        const n = Number.parseInt(trimmed, 10);
        if (!Number.isFinite(n) || n <= 0) {
          throw new Error('The monthly limit must be a positive integer or blank for unlimited');
        }
        return n;
      };
      return adminApi.setUserRateLimitOverride(user.id, {
        monthly_limit: parseLimit(overrideMonthly),
        note: overrideNote.trim() === '' ? null : overrideNote.trim(),
      });
    },
    onSuccess: () => {
      setOverrideEditing(false);
      refetchRateLimit();
    },
  });

  const clearOverrideMutation = useMutation({
    mutationFn: () =>
      user
        ? adminApi.clearUserRateLimitOverride(user.id)
        : Promise.reject(new Error('no user')),
    onSuccess: () => {
      setOverrideEditing(false);
      refetchRateLimit();
    },
  });

  // Tier changes cascade to the users list and rate limits (limits derive from tier)
  const refetchAfterTierChange = () => {
    setTierEditing(false);
    queryClient.invalidateQueries({ queryKey: QUERY_KEYS.adminUsers.list() });
    refetchRateLimit();
  };

  const setTierMutation = useMutation({
    mutationFn: (tier: UserTier) =>
      user ? adminApi.setUserTier(user.id, tier) : Promise.reject(new Error('no user')),
    onSuccess: refetchAfterTierChange,
  });

  const clearTierMutation = useMutation({
    mutationFn: () =>
      user ? adminApi.clearUserTier(user.id) : Promise.reject(new Error('no user')),
    onSuccess: refetchAfterTierChange,
  });

  const setRosterMutation = useMutation({
    mutationFn: (managesRoster: boolean) =>
      user
        ? adminApi.setUserManagesRoster(user.id, managesRoster)
        : Promise.reject(new Error('no user')),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: adminProfileKey });
    },
  });

  const setAdminRoleMutation = useMutation({
    mutationFn: (makeAdmin: boolean) => {
      if (!user) return Promise.reject(new Error('no user'));
      if (!makeAdmin) return adminApi.setUserAdminRole(user.id, false);
      return confirmWithPasskey({ action: 'promote_user', user_id: user.id }, true, (passkey) =>
        adminApi.setUserAdminRole(user.id, true, ...(passkey ? [passkey] : [])),
      );
    },
    onSuccess: () => {
      setRoleConfirming(false);
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.adminUsers.list() });
      queryClient.invalidateQueries({ queryKey: adminProfileKey });
    },
  });

  const titleId = useId();
  // Focus trap, focus restore, Escape and the scroll lock: one layer on the
  // same stack as every other dialog.
  // The password reset modal opens over the drawer and closes first.
  const { containerRef } = useDialog({ open: isOpen && !!user, onClose });

  if (!isOpen || !user) return null;

  // The drawer's `user` is the row it was opened from; after a role change
  // the server's answer is what the account holds now.
  const roleChange = setAdminRoleMutation.data;
  const isAdmin = roleChange?.id === user.id ? roleChange.is_admin : hasAdminRole(user);
  // The server refuses an admin's own demotion, so the drawer never offers it.
  const offersRoleChange = user.id !== viewer?.id;

  const formatLimit = (limit: number | null) => {
    if (limit === null) return 'Unlimited';
    return limit.toLocaleString(ADMIN_LOCALE);
  };

  const getUsagePercentage = (used: number, limit: number | null) => {
    if (limit === null || limit === 0) return 0;
    return Math.min(100, (used / limit) * 100);
  };

  const getUsageColor = (percentage: number) => {
    if (percentage >= 90) return 'bg-error';
    if (percentage >= 75) return 'bg-warning';
    return 'bg-success';
  };

  return (
    <>
      {/* Backdrop */}
      <div
        className="fixed inset-0 bg-black bg-opacity-50 z-40"
        onClick={onClose}
      />

      {/* Drawer */}
      <div
        ref={containerRef}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="fixed inset-y-0 right-0 w-full max-w-md bg-surface-container-low z-50 overflow-y-auto focus:outline-none"
      >
        {/* Header */}
        <div className="sticky top-0 bg-surface-container-low border-b ghost-border px-6 py-4 flex justify-between items-center">
          <h2 id={titleId} className="text-xl font-semibold text-on-surface">User Details</h2>
          <button
            onClick={onClose}
            aria-label="Close drawer"
            className="text-on-surface-variant hover:text-on-surface"
          >
            <svg className="w-6 h-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 18L18 6M6 6l12 12" />
            </svg>
          </button>
        </div>

        <div className="p-6 space-y-6">
          {/* User Info Card */}
          <Card variant="dark" className="p-4">
            <div className="flex items-start justify-between mb-4">
              <div>
                <h3 className="text-lg font-semibold text-on-surface">
                  {user.display_name || 'Unnamed User'}
                </h3>
                <p className="text-sm text-on-surface-variant">{user.email}</p>
              </div>
              <div className="flex flex-col items-end space-y-2">
                <Badge
                  variant={
                    user.user_status === 'pending' ? 'warning' :
                    user.user_status === 'active' ? 'success' : 'destructive'
                  }
                >
                  {user.user_status}
                </Badge>
                <span className="text-xs text-on-surface bg-surface-container-high px-2 py-1 rounded border ghost-border">
                  {adminTierLabel(user.tier)}
                </span>
                {!tierEditing && (
                  <button
                    type="button"
                    onClick={() => {
                      // A tier this console does not know preselects nothing,
                      // so a blind Save cannot move the account off it.
                      setTierValue(knownAdminTier(user.tier) ?? '');
                      setTierEditing(true);
                    }}
                    className="text-xs text-primary hover:underline"
                  >
                    Edit tier
                  </button>
                )}
              </div>
            </div>

            {tierEditing && (
              <div className="mb-4 rounded-md bg-surface-container-high p-3 space-y-2 text-xs">
                <div className="font-semibold text-on-surface">Tier override</div>
                <p className="text-on-surface-variant">
                  Sets the billing/quota tier directly. Clearing the override lets the
                  billing webhook drive the tier again.
                </p>
                <Select
                  label="Tier"
                  size="sm"
                  value={tierValue}
                  onChange={(e) => setTierValue(e.target.value as UserTier)}
                  aria-label="Tier"
                  placeholder={
                    knownAdminTier(user.tier) ? undefined : `Unknown tier: ${user.tier}`
                  }
                  options={[...ADMIN_TIER_OPTIONS]}
                />
                {(setTierMutation.isError || clearTierMutation.isError) && (
                  <p className="text-error">
                    Failed to update tier. Please try again.
                  </p>
                )}
                <div className="flex items-center gap-2 pt-1">
                  <Button
                    onClick={() => {
                      if (tierValue) setTierMutation.mutate(tierValue);
                    }}
                    disabled={!tierValue || setTierMutation.isPending}
                  >
                    {setTierMutation.isPending ? 'Saving…' : 'Save tier'}
                  </Button>
                  <Button
                    onClick={() => clearTierMutation.mutate()}
                    disabled={clearTierMutation.isPending}
                    variant="secondary"
                  >
                    {clearTierMutation.isPending ? 'Clearing…' : 'Clear override'}
                  </Button>
                  <Button onClick={() => setTierEditing(false)} variant="secondary">
                    Cancel
                  </Button>
                </div>
              </div>
            )}

            <div className="grid grid-cols-2 gap-4 text-sm">
              <div>
                <span className="text-on-surface-variant">Registered</span>
                <p className="font-medium text-on-surface">{formatDateTime(user.created_at, ADMIN_LOCALE)}</p>
              </div>
              <div>
                <span className="text-on-surface-variant">Last Active</span>
                <p className="font-medium text-on-surface">{user.last_active ? formatDateTime(user.last_active, ADMIN_LOCALE) : 'Never'}</p>
              </div>
              {user.approved_at && (
                <div>
                  <span className="text-on-surface-variant">Approved</span>
                  <p className="font-medium text-on-surface">{formatDateTime(user.approved_at, ADMIN_LOCALE)}</p>
                </div>
              )}
              {user.approved_by && (
                <div>
                  <span className="text-on-surface-variant">Approved By</span>
                  <p className="font-medium text-on-surface">{user.approved_by}</p>
                </div>
              )}
              {adminProfile && (
                <div>
                  <span className="text-on-surface-variant">Coach Style</span>
                  <p className="font-medium text-on-surface">
                    {formatPersona(adminProfile.coaching_persona)}
                  </p>
                </div>
              )}
              {adminProfile?.default_coach_id && (
                <div>
                  <span className="text-on-surface-variant">Default Agent</span>
                  <p className="font-medium text-on-surface truncate" title={adminProfile.default_coach_id}>
                    {adminProfile.default_coach_id}
                  </p>
                </div>
              )}
            </div>

            {adminProfile && (
              <div className="mt-4 pt-4 border-t ghost-border text-sm space-y-2">
                <div className="flex items-start justify-between gap-3">
                  <div>
                    <span className="text-on-surface-variant">Group coach</span>
                    <p className="font-medium text-on-surface" data-testid="roster-grant-status">
                      {!adminProfile.manages_roster
                        ? 'Cannot coach a group'
                        : adminProfile.manages_roster_admin_grant
                          ? `Can coach a group (granted by an admin ${formatDateTime(
                              adminProfile.manages_roster_admin_grant.granted_at,
                              ADMIN_LOCALE,
                            )})`
                          : 'Can coach a group (TrainingPeaks coach account)'}
                    </p>
                  </div>
                  <Button
                    onClick={() => setRosterMutation.mutate(!adminProfile.manages_roster)}
                    disabled={setRosterMutation.isPending}
                    variant="secondary"
                  >
                    {setRosterMutation.isPending
                      ? 'Saving…'
                      : adminProfile.manages_roster
                        ? 'Revoke'
                        : 'Grant'}
                  </Button>
                </div>
                <p className="text-xs text-on-surface-variant">
                  Lets the user redeem a group&apos;s coach invite. An admin grant stays
                  through a TrainingPeaks disconnect; revoking also removes a TrainingPeaks
                  grant until that account signs in again.
                </p>
                {setRosterMutation.isError && (
                  <p className="text-error text-xs">
                    Failed to update the group coach permission. Please try again.
                  </p>
                )}
              </div>
            )}

            {/* Cohort membership (carnet#2026), beside the tier it never changes */}
            <UserCohortEditor userId={user.id} />
          </Card>

          {/* Rate Limits Card */}
          <Card variant="dark" className="p-4">
            <h4 className="text-sm font-semibold text-on-surface mb-4 flex items-center">
              <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M13 10V3L4 14h7v7l9-11h-7z" />
              </svg>
              Rate Limits
            </h4>

            {rateLimitLoading ? (
              <div className="space-y-3 animate-pulse">
                <div className="h-4 bg-surface-container-high rounded w-3/4"></div>
                <div className="h-2 bg-surface-container-high rounded w-full"></div>
                <div className="h-4 bg-surface-container-high rounded w-3/4"></div>
                <div className="h-2 bg-surface-container-high rounded w-full"></div>
              </div>
            ) : rateLimit ? (
              <div className="space-y-4">
                {/* Monthly Usage */}
                <div>
                  <div className="flex justify-between text-sm mb-1">
                    <span className="text-on-surface-variant">Monthly Usage</span>
                    <span className="font-medium text-on-surface">
                      {rateLimit.rate_limits.monthly.used.toLocaleString(ADMIN_LOCALE)} / {formatLimit(rateLimit.rate_limits.monthly.limit)}
                    </span>
                  </div>
                  <div className="w-full bg-surface-container-high rounded-full h-2">
                    <div
                      className={`h-2 rounded-full transition-all ${getUsageColor(getUsagePercentage(rateLimit.rate_limits.monthly.used, rateLimit.rate_limits.monthly.limit))}`}
                      style={{ width: `${getUsagePercentage(rateLimit.rate_limits.monthly.used, rateLimit.rate_limits.monthly.limit)}%` }}
                    />
                  </div>
                  <p className="text-xs text-outline mt-1">
                    Resets: {formatDateTime(rateLimit.reset_times.monthly_reset, ADMIN_LOCALE)}
                  </p>
                </div>
                <div className="pt-2 border-t ghost-border space-y-2">
                  {rateLimit.override_active ? (
                    <div className={`${ALERT_TONE.info.tone} rounded-md border p-2 text-xs`}>
                      <div className="flex items-center justify-between">
                        <span className="font-medium">Per-user override active</span>
                        <button
                          type="button"
                          onClick={() => {
                            setOverrideMonthly(rateLimit.rate_limits.monthly.limit?.toString() ?? '');
                            setOverrideNote(rateLimit.override_note ?? '');
                            setOverrideEditing(true);
                          }}
                          className="hover:underline"
                        >
                          Edit
                        </button>
                      </div>
                      {rateLimit.override_note && (
                        <p className="text-on-surface-variant mt-1 italic">"{rateLimit.override_note}"</p>
                      )}
                    </div>
                  ) : (
                    <button
                      type="button"
                      onClick={() => {
                        setOverrideMonthly('');
                        setOverrideNote('');
                        setOverrideEditing(true);
                      }}
                      className="text-xs text-primary hover:underline"
                    >
                      Override limits for this user…
                    </button>
                  )}
                  <p className="text-xs text-outline">
                    Without an override, the user's tier sets the monthly limit.
                  </p>

                  {overrideEditing && (
                    <div className="rounded-md bg-surface-container-high p-3 space-y-2 text-xs">
                      <div className="font-semibold text-on-surface">Override</div>
                      <p className="text-on-surface-variant">
                        Leave blank for unlimited; a positive integer caps the user's requests per
                        calendar month (UTC). Clearing the override restores the tier's limit.
                      </p>
                      <label className="block">
                        <span className="text-on-surface-variant">Monthly limit</span>
                        <input
                          type="text"
                          value={overrideMonthly}
                          onChange={(e) => setOverrideMonthly(e.target.value)}
                          placeholder="e.g. 3000, or blank for unlimited"
                          className="mt-1 w-full rounded bg-surface-container-low border ghost-border px-2 py-1 text-on-surface"
                        />
                      </label>
                      <label className="block">
                        <span className="text-on-surface-variant">Note (admin-only)</span>
                        <input
                          type="text"
                          value={overrideNote}
                          onChange={(e) => setOverrideNote(e.target.value)}
                          placeholder="Why this override exists"
                          className="mt-1 w-full rounded bg-surface-container-low border ghost-border px-2 py-1 text-on-surface"
                        />
                      </label>
                      {setOverrideMutation.error && (
                        <p className="text-error">
                          {(setOverrideMutation.error as Error).message}
                        </p>
                      )}
                      <div className="flex items-center gap-2 pt-1">
                        <Button
                          onClick={() => setOverrideMutation.mutate()}
                          disabled={setOverrideMutation.isPending}
                        >
                          {setOverrideMutation.isPending ? 'Saving…' : 'Save override'}
                        </Button>
                        {rateLimit.override_active && (
                          <Button
                            onClick={() => clearOverrideMutation.mutate()}
                            disabled={clearOverrideMutation.isPending}
                            variant="secondary"
                          >
                            {clearOverrideMutation.isPending ? 'Clearing…' : 'Clear override'}
                          </Button>
                        )}
                        <Button onClick={() => setOverrideEditing(false)} variant="secondary">
                          Cancel
                        </Button>
                      </div>
                    </div>
                  )}
                </div>
              </div>
            ) : (
              <p className="text-sm text-on-surface-variant">Unable to load rate limit data</p>
            )}
          </Card>

          {/* Feature Flags Card — per-user overrides */}
          {user && <FeatureFlagsPanel scope={{ kind: 'user', id: user.id }} />}

          {/* Activity Card */}
          <Card variant="dark" className="p-4">
            <h4 className="text-sm font-semibold text-on-surface mb-4 flex items-center">
              <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z" />
              </svg>
              Activity (Last 30 Days)
            </h4>

            {activityLoading ? (
              <div className="space-y-3 animate-pulse">
                <div className="h-4 bg-surface-container-high rounded w-1/2"></div>
                <div className="h-4 bg-surface-container-high rounded w-3/4"></div>
                <div className="h-4 bg-surface-container-high rounded w-2/3"></div>
              </div>
            ) : activity ? (
              <div className="space-y-4">
                <div className="flex items-center justify-between">
                  <span className="text-on-surface-variant">API-key requests</span>
                  <span className="text-2xl font-bold text-on-surface">
                    {activity.total_requests.toLocaleString(ADMIN_LOCALE)}
                  </span>
                </div>

                {activity.top_tools.length > 0 ? (
                  <div>
                    <span className="text-sm text-on-surface-variant">Top Tools</span>
                    <div className="mt-2 space-y-2">
                      {activity.top_tools.slice(0, 5).map((tool) => (
                        <div key={tool.tool_name} className="flex items-center justify-between">
                          <span className="text-sm font-medium text-on-surface">{tool.tool_name}</span>
                          <div className="flex items-center space-x-2">
                            <span className="text-sm text-on-surface-variant">{tool.call_count.toLocaleString(ADMIN_LOCALE)}</span>
                            <span className="text-xs text-outline">({tool.percentage.toFixed(1)}%)</span>
                          </div>
                        </div>
                      ))}
                    </div>
                  </div>
                ) : (
                  <p className="text-sm text-on-surface-variant">No tool usage in the last 30 days</p>
                )}
              </div>
            ) : (
              <p className="text-sm text-on-surface-variant">Unable to load activity data</p>
            )}
          </Card>

          {/* Usage Card — the per-user billing surface */}
          <Card variant="dark" className="p-4">
            <h4 className="text-sm font-semibold text-on-surface mb-4 flex items-center">
              <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M3 3v18h18M7 14l4-4 4 4 5-5" />
              </svg>
              Usage (Month-to-Date)
            </h4>
            {usageLoading ? (
              <div className="space-y-3 animate-pulse">
                <div className="h-4 bg-surface-container-high rounded w-2/3"></div>
                <div className="h-4 bg-surface-container-high rounded w-1/2"></div>
                <div className="h-4 bg-surface-container-high rounded w-3/4"></div>
              </div>
            ) : usage && Array.isArray(usage.by_model) && usage.by_model.length > 0 ? (
              <div className="space-y-3">
                <div className="flex items-center justify-between">
                  <span className="text-on-surface-variant">Total Tokens</span>
                  <span className="text-2xl font-bold text-on-surface">
                    {usage.by_model
                      .reduce((acc, m) => acc + m.total_tokens, 0)
                      .toLocaleString(ADMIN_LOCALE)}
                  </span>
                </div>
                <div className="flex items-center justify-between">
                  <span className="text-on-surface-variant">Total Cost</span>
                  <span className="font-medium text-on-surface">
                    {formatCost(usage.total_cost_usd ?? 0)}
                  </span>
                </div>
                <div className="flex items-center justify-between">
                  <span className="text-on-surface-variant">Total Calls</span>
                  <span className="font-medium text-on-surface">
                    {usage.by_model.reduce((acc, m) => acc + m.calls, 0).toLocaleString(ADMIN_LOCALE)}
                  </span>
                </div>
                <div>
                  <span className="text-sm text-on-surface-variant">By Model</span>
                  <div className="mt-2 space-y-2">
                    {usage.by_model.map((row) => (
                      <div
                        key={`${row.provider}/${row.model}/${row.call_type}`}
                      >
                        <div
                          className="truncate text-sm font-medium text-on-surface"
                          title={`${row.provider}/${row.model}`}
                        >
                          {row.provider}/{row.model}
                        </div>
                        {/* One model appears once per call type, so a row without it reads as a duplicate. */}
                        <div className="flex flex-wrap gap-x-2 text-xs text-on-surface-variant">
                          <span className="whitespace-nowrap">{row.call_type}</span>
                          <span className="whitespace-nowrap">{row.total_tokens.toLocaleString(ADMIN_LOCALE)} tok</span>
                          <span className="whitespace-nowrap">{row.calls} calls</span>
                          <span className="whitespace-nowrap">{formatCost(row.cost_usd ?? 0)}</span>
                        </div>
                      </div>
                    ))}
                  </div>
                </div>
              </div>
            ) : (
              <p className="text-sm text-on-surface-variant">No LLM activity this month</p>
            )}
          </Card>

          {/* Installed Agents Card */}
          <Card variant="dark" className="p-4">
            <h4 className="text-sm font-semibold text-on-surface mb-4 flex items-center">
              <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z" />
              </svg>
              Installed Agents
            </h4>
            {adminProfileLoading ? (
              <div className="space-y-3 animate-pulse">
                <div className="h-4 bg-surface-container-high rounded w-3/4"></div>
                <div className="h-4 bg-surface-container-high rounded w-2/3"></div>
              </div>
            ) : adminProfile && adminProfile.installed_agents.length > 0 ? (
              <div className="space-y-2">
                {adminProfile.installed_agents.map((coach) => (
                  <div key={coach.agent_id} className="flex items-center justify-between">
                    <span className="text-sm font-medium text-on-surface">
                      {coach.title}
                      {coach.is_default && (
                        <span className="ml-2 text-xs text-on-surface-variant">(default)</span>
                      )}
                    </span>
                    <span className="text-xs text-outline capitalize">{coach.category}</span>
                  </div>
                ))}
              </div>
            ) : (
              <p className="text-sm text-on-surface-variant">No agents installed</p>
            )}
          </Card>

          {/* Groups Card */}
          <Card variant="dark" className="p-4">
            <h4 className="text-sm font-semibold text-on-surface mb-4 flex items-center">
              <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z" />
              </svg>
              Coaching Groups
            </h4>
            {adminProfileLoading ? (
              <div className="space-y-3 animate-pulse">
                <div className="h-4 bg-surface-container-high rounded w-3/4"></div>
                <div className="h-4 bg-surface-container-high rounded w-2/3"></div>
              </div>
            ) : adminProfile && adminProfile.joined_groups.length > 0 ? (
              <div className="space-y-2">
                {adminProfile.joined_groups.map((group) => (
                  <div key={group.group_id} className="flex items-center justify-between">
                    <span className="text-sm font-medium text-on-surface">{group.name}</span>
                    <div className="flex items-center space-x-2">
                      <span className="text-xs text-on-surface-variant capitalize">{group.role}</span>
                      <span className="text-xs text-outline">({group.member_count} members)</span>
                    </div>
                  </div>
                ))}
              </div>
            ) : (
              <p className="text-sm text-on-surface-variant">Not a member of any groups</p>
            )}
          </Card>

          {/* Actions */}
          <Card variant="dark" className="p-4">
            <h4 className="text-sm font-semibold text-on-surface mb-4">Actions</h4>
            <div className="space-y-2">
              <Button
                onClick={() => setIsResetModalOpen(true)}
                variant="secondary"
                className="w-full justify-start"
              >
                <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z" />
                </svg>
                Reset Password
              </Button>

              {user.user_status === 'pending' && (
                <Button
                  onClick={() => onAction(user, 'approve')}
                  variant="success"
                  className="w-full justify-start"
                >
                  <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z" />
                  </svg>
                  Approve User
                </Button>
              )}

              {offersSuspend(user, viewer) && (
                <Button
                  onClick={() => onAction(user, 'suspend')}
                  variant="danger-outline"
                  className="w-full justify-start"
                >
                  <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M18.364 18.364A9 9 0 005.636 5.636m12.728 12.728L5.636 5.636m12.728 12.728L18.364 5.636M5.636 18.364l12.728-12.728" />
                  </svg>
                  Suspend User
                </Button>
              )}

              {user.user_status === 'suspended' && (
                <Button
                  onClick={() => onAction(user, 'approve')}
                  variant="success"
                  className="w-full justify-start"
                >
                  <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z" />
                  </svg>
                  Reactivate User
                </Button>
              )}

              {offersRoleChange && !roleConfirming && (
                <Button
                  onClick={() => setRoleConfirming(true)}
                  variant="secondary"
                  className="w-full justify-start"
                  data-testid="admin-role-change"
                >
                  {isAdmin ? 'Remove admin role' : 'Make admin'}
                </Button>
              )}

              {offersRoleChange && roleConfirming && (
                <div className="space-y-2" data-testid="admin-role-confirm">
                  <p className="text-sm text-on-surface">
                    {isAdmin
                      ? `${user.email} loses every admin power, and its device logins and impersonations end.`
                      : `${user.email} gets every admin power, including managing other admins. You confirm it with your passkey.`}
                  </p>
                  <div className="flex gap-2">
                    <Button
                      onClick={() => setAdminRoleMutation.mutate(!isAdmin)}
                      disabled={setAdminRoleMutation.isPending}
                    >
                      {setAdminRoleMutation.isPending
                        ? 'Saving…'
                        : isAdmin
                          ? 'Remove admin role'
                          : 'Make admin'}
                    </Button>
                    <Button onClick={() => setRoleConfirming(false)} variant="secondary">
                      Cancel
                    </Button>
                  </div>
                </div>
              )}

              {setAdminRoleMutation.isError && (
                <p className="text-error text-xs" role="alert">
                  <AdminActionError
                    error={setAdminRoleMutation.error}
                    fallback="Could not change the admin role. Please try again."
                  />
                </p>
              )}

              {canImpersonate && (
                <Button
                  onClick={handleImpersonate}
                  disabled={isImpersonating}
                  variant="warning-outline"
                  className="w-full justify-start"
                >
                  <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M16 7a4 4 0 11-8 0 4 4 0 018 0zM12 14a7 7 0 00-7 7h14a7 7 0 00-7-7z" />
                  </svg>
                  {isImpersonating ? 'Starting...' : 'Impersonate User'}
                </Button>
              )}
            </div>
          </Card>
        </div>
      </div>

      {/* Password Reset Modal */}
      <PasswordResetModal
        user={user}
        isOpen={isResetModalOpen}
        onClose={() => setIsResetModalOpen(false)}
      />
    </>
  );
}
