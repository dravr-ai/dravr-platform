// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The user drawer's cohort editor — put an account in a cohort with an end date, move the end, take it out (carnet#2026)
// ABOUTME: Membership is read from the cohort's own listing; the server refuses a token without super-admin rights

import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { COHORT_NAMES, type CohortName } from '@pierre/shared-types';
import { cohortsApi, cohortQueryKey, type SetUserCohortRequest } from '../services/api/cohorts';
import { Button, Input, Select } from './ui';
import { describeAdminError } from '../utils/adminLocale';
import { buildCohortRequest, describeMembership, type CohortEndMode } from '../utils/cohortMembership';

interface UserCohortEditorProps {
  userId: string;
}

/** One row per cohort the server knows, under the user's tier. */
export default function UserCohortEditor({ userId }: UserCohortEditorProps) {
  return (
    <div className="mt-4 pt-4 border-t ghost-border text-sm space-y-3" data-testid="user-cohorts">
      {COHORT_NAMES.map((cohort) => (
        <CohortRow key={cohort} userId={userId} cohort={cohort} />
      ))}
      <p className="text-xs text-on-surface-variant">
        A cohort never changes the tier. While alpha holds, the account&apos;s reply caps are lifted up to the
        fair-use ceiling; token and tool-call caps still apply. Staff lifts every cap, with no ceiling. Founding coach
        lifts none: it gives the coach plan&apos;s founding price and a 60-day trial that asks for no card.
      </p>
    </div>
  );
}

function CohortRow({ userId, cohort }: { userId: string; cohort: CohortName }) {
  const queryClient = useQueryClient();
  const [editing, setEditing] = useState(false);
  const [mode, setMode] = useState<CohortEndMode>('default');
  const [date, setDate] = useState('');
  const [note, setNote] = useState('');
  const [error, setError] = useState<string | null>(null);

  const { data: listing, isLoading, isError } = useQuery({
    queryKey: cohortQueryKey(cohort),
    queryFn: () => cohortsApi.listCohort(cohort),
  });
  const member = listing?.members.find((m) => m.user_id === userId);

  const afterChange = () => {
    setEditing(false);
    setError(null);
    void queryClient.invalidateQueries({ queryKey: cohortQueryKey(cohort) });
  };

  const setMutation = useMutation({
    mutationFn: (request: SetUserCohortRequest) => cohortsApi.setUserCohort(userId, cohort, request),
    onSuccess: afterChange,
    onError: (err: unknown) => setError(describeAdminError(err, 'Could not update the cohort membership')),
  });

  const clearMutation = useMutation({
    mutationFn: () => cohortsApi.clearUserCohort(userId, cohort),
    onSuccess: afterChange,
    onError: (err: unknown) => setError(describeAdminError(err, 'Could not remove the cohort membership')),
  });

  const openEditor = () => {
    // Start from what the membership holds, so a blind save keeps its end.
    if (member?.until) {
      setMode('date');
      setDate(member.until);
    } else if (member) {
      setMode('none');
      setDate('');
    } else {
      setMode('default');
      setDate('');
    }
    setNote(member?.note ?? '');
    setError(null);
    setEditing(true);
  };

  const request = buildCohortRequest(mode, date, note);
  const busy = setMutation.isPending || clearMutation.isPending;
  const name = cohort.replace(/_/g, ' ');
  const label = `${name.charAt(0).toUpperCase()}${name.slice(1)} cohort`;

  return (
    <div data-testid={`user-cohort-${cohort}`}>
      <div className="flex items-start justify-between gap-3">
        <div>
          <span className="text-on-surface-variant">{label}</span>
          <p className="font-medium text-on-surface" data-testid={`user-cohort-${cohort}-status`}>
            {isLoading ? 'Loading…' : isError ? 'Could not read the cohort' : describeMembership(member)}
          </p>
          {member?.note && <p className="text-xs text-on-surface-variant">{member.note}</p>}
        </div>
        {!editing && !isLoading && !isError && (
          <Button onClick={openEditor} variant="secondary">
            {member ? 'Edit' : 'Add'}
          </Button>
        )}
      </div>

      {editing && (
        <div className="mt-2 rounded-md bg-surface-container-high p-3 space-y-2 text-xs">
          <Select
            label="Ends"
            size="sm"
            value={mode}
            onChange={(e) => setMode(e.target.value as CohortEndMode)}
            aria-label={`${label} end`}
            options={[
              { value: 'default', label: "The cohort's default end date" },
              { value: 'date', label: 'On a date I choose' },
              { value: 'none', label: 'No end date' },
            ]}
          />
          {mode === 'date' && (
            <Input
              type="date"
              label="Last day (Montreal)"
              value={date}
              onChange={(e) => setDate(e.target.value)}
              aria-label={`${label} last day`}
            />
          )}
          <Input
            type="text"
            label="Note"
            placeholder="Why, or which list"
            value={note}
            onChange={(e) => setNote(e.target.value)}
            aria-label={`${label} note`}
          />
          {error && (
            <p className="text-error" role="alert">
              {error}
            </p>
          )}
          <div className="flex items-center gap-2 pt-1">
            <Button onClick={() => request && setMutation.mutate(request)} disabled={busy || request === null}>
              {setMutation.isPending ? 'Saving…' : 'Save'}
            </Button>
            {member && (
              <Button onClick={() => clearMutation.mutate()} disabled={busy} variant="secondary">
                {clearMutation.isPending ? 'Removing…' : 'Remove from cohort'}
              </Button>
            )}
            <Button onClick={() => setEditing(false)} variant="secondary">
              Cancel
            </Button>
          </div>
        </div>
      )}
      {!editing && error && (
        <p className="text-error text-xs" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
