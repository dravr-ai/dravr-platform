// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Admin console alpha cohort — invite a tester by email, see every member and when their membership ends (carnet#2026)
// ABOUTME: An address that already has an account is offered the direct cohort grant instead of a link it could never redeem

import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { formatDate } from '@pierre/chat-utils';
import {
  cohortQueryKey,
  cohortsApi,
  type AlphaInviteResult,
  type CohortListing,
} from '../services/api/cohorts';
import { Badge, Button, EmptyState, Input, Section } from './ui';
import { ADMIN_LOCALE, describeAdminError } from '../utils/adminLocale';
import { describeMembership } from '../utils/cohortMembership';

/** An address that already has an account: the direct grant is offered instead. */
type ExistingAccount = Extract<AlphaInviteResult, { outcome: 'account_exists' }>;

const ALPHA = 'alpha' as const;

/**
 * The alpha cohort, end to end: an admin invites a tester with a single-use
 * link locked to the address, whose redemption creates the account in the
 * cohort through its default end date; an existing account is put in the
 * cohort directly. Every membership is listed with its end, ended ones
 * included. The server refuses a token without super-admin rights, and the
 * view shows its refusal.
 */
export default function AlphaCohort() {
  const queryClient = useQueryClient();
  const [email, setEmail] = useState('');
  const [result, setResult] = useState<{ message: string; ok: boolean } | null>(null);
  const [existing, setExisting] = useState<ExistingAccount | null>(null);

  const {
    data: listing,
    isLoading,
    error,
    refetch,
  } = useQuery<CohortListing>({
    queryKey: cohortQueryKey(ALPHA),
    queryFn: () => cohortsApi.listCohort(ALPHA),
  });
  const members = listing?.members ?? [];

  const inviteMutation = useMutation({
    mutationFn: (address: string) => cohortsApi.inviteAlphaTester(address),
    onSuccess: (data) => {
      setResult({ message: data.message, ok: true });
      setExisting(data.outcome === 'account_exists' ? data : null);
      if (data.outcome === 'invited') setEmail('');
    },
    onError: (err: unknown) => {
      setExisting(null);
      setResult({ message: describeAdminError(err, 'Could not send the alpha invitation'), ok: false });
    },
  });

  const grantMutation = useMutation({
    mutationFn: (account: ExistingAccount) => cohortsApi.setUserCohort(account.userId, ALPHA),
    onSuccess: (data) => {
      setExisting(null);
      setResult({ message: data.message, ok: true });
      void queryClient.invalidateQueries({ queryKey: cohortQueryKey(ALPHA) });
    },
    onError: (err: unknown) => {
      setResult({ message: describeAdminError(err, 'Could not put the account in the alpha cohort'), ok: false });
    },
  });

  const busy = inviteMutation.isPending || grantMutation.isPending;

  return (
    <div className="space-y-10">
      <Section
        title="Invite an alpha tester"
        description="The link creates their account in the alpha cohort, through the cohort's default end date. It works once, for this address only. Sending again replaces the earlier link."
      >
        <form
          className="flex flex-col gap-3 sm:flex-row"
          onSubmit={(e) => {
            e.preventDefault();
            if (email.trim()) inviteMutation.mutate(email.trim());
          }}
        >
          <div className="flex-1">
            <Input
              type="email"
              placeholder="tester@example.com"
              aria-label="Alpha tester's email address"
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              required
              data-testid="alpha-invite-email"
            />
          </div>
          <Button type="submit" disabled={!email.trim() || busy} data-testid="alpha-invite-send">
            {inviteMutation.isPending ? 'Sending…' : 'Send invitation'}
          </Button>
        </form>

        {result && (
          <p
            role="status"
            className={`mt-3 text-sm ${result.ok ? 'text-on-surface-variant' : 'text-error'}`}
            data-testid="alpha-invite-result"
          >
            {result.message}
          </p>
        )}
        {existing && !existing.inAlpha && (
          <div className="mt-2">
            <Button
              size="sm"
              variant="outline"
              onClick={() => grantMutation.mutate(existing)}
              disabled={busy}
              data-testid="alpha-invite-grant"
            >
              {grantMutation.isPending ? 'Adding…' : `Put ${existing.email} in the alpha cohort`}
            </Button>
          </div>
        )}
      </Section>

      <Section
        title={`Alpha cohort (${listing ? `${listing.active} active of ${listing.total}` : '…'})`}
        description="Every membership, ended ones included, earliest first. Change one from the user's details."
        actions={
          <Button onClick={() => void refetch()} variant="outline" size="sm">
            Refresh
          </Button>
        }
      >
        {isLoading ? (
          <EmptyState>Loading the alpha cohort…</EmptyState>
        ) : error ? (
          <EmptyState action={{ label: 'Retry', onClick: () => void refetch() }}>
            {describeAdminError(error, 'Failed to load the alpha cohort.')}
          </EmptyState>
        ) : members.length === 0 ? (
          <EmptyState>No one is in the alpha cohort yet.</EmptyState>
        ) : (
          <ul className="divide-y divide-outline-variant" aria-label="Alpha cohort members">
            {members.map((member) => (
              <li key={member.user_id} className="py-3" data-testid={`alpha-member-${member.user_id}`}>
                <div className="flex flex-wrap items-center gap-2">
                  <p className="truncate font-medium text-on-surface">{member.email ?? member.user_id}</p>
                  <Badge variant={member.active ? 'success' : 'secondary'}>
                    {member.active ? 'active' : 'ended'}
                  </Badge>
                </div>
                <p className="text-xs text-outline">
                  {describeMembership(member)} · Joined {formatDate(member.granted_at, ADMIN_LOCALE)}
                  {member.note ? ` · ${member.note}` : ''}
                </p>
              </li>
            ))}
          </ul>
        )}
      </Section>
    </div>
  );
}
