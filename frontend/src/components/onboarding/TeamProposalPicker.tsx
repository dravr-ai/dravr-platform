// ABOUTME: The team picker with its sport question — asked only when no activity was read, and answered before the picks
// ABOUTME: A tap saves the sport, asks the server for the team again and shows the new one (carnet#2193)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import { QUERY_KEYS, type OnboardingSport } from '@pierre/shared-constants';
import { coachesApi, userApi } from '../../services/api';
import { SportChips } from './SportChips';
import { TeamPicker, type TeamChoice, type TeamPickerProps } from './TeamPicker';

/**
 * With no training to read, the server can only guess who should lead, and a
 * runner got the fuelling agent. One tap tells it. The question sits on the
 * team step itself, so the wizard keeps its four screens (carnet#1530); the
 * goal and the why stay on Home, where the sport can still be changed.
 *
 * What the athlete already changed in the picker survives the new proposal. The
 * picker is disabled while the tap is saved: Start would otherwise write the
 * team the athlete just asked to replace. The question is disabled while the team is
 * saved, for the same reason the other way round.
 */
export function TeamProposalPicker({ proposal, onSubmit, ...picker }: TeamPickerProps) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [sport, setSport] = useState<OnboardingSport | null>(null);
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  const readTraining = proposal.profile.has_profile && proposal.profile.total_activities > 0;

  const pick = async (picked: OnboardingSport) => {
    if (saving || picked === sport) return;
    setSaving(true);
    setFailed(false);
    try {
      await userApi.saveAboutYou({ primary_sport: picked });
      const next = await coachesApi.getProposal();
      queryClient.setQueryData(QUERY_KEYS.coaches.proposal(), next);
      setSport(picked);
    } catch {
      setFailed(true);
    } finally {
      setSaving(false);
    }
  };

  const submit = async (choice: TeamChoice) => {
    setSubmitting(true);
    try {
      await onSubmit(choice);
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="flex flex-col gap-7">
      {readTraining ? null : (
        <section aria-busy={saving} data-testid="team-sport-question">
          <h2 id="team-sport-heading" className="text-sm font-semibold text-on-surface">
            {t('onboarding.primarySportLabel')}
          </h2>
          <fieldset disabled={submitting} className="min-w-0">
            <SportChips value={sport ?? ''} onPick={(picked) => void pick(picked)} labelledBy="team-sport-heading" />
          </fieldset>
          {failed ? (
            <p role="alert" className="mt-3 text-sm text-error">
              {t('home.firstSteps.saveFailed')}
            </p>
          ) : null}
        </section>
      )}
      <fieldset disabled={saving} className="min-w-0">
        <TeamPicker proposal={proposal} onSubmit={submit} {...picker} />
      </fieldset>
    </div>
  );
}
