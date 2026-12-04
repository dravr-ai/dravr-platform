// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A connect's offered boxes name the relay, keep each box's name to its label, and describe it with its hint (carnet#1953)
// ABOUTME: Pins the coach's note, the Optional marker that names the group beside a required notice, and the keys a tick hands over

import { describe, it, expect, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { GARMIN_AI_CONSENT, connectConsentBoxes, connectConsentCopy } from '@pierre/shared-constants';
import type { ConnectConsents } from '@pierre/shared-types';
import ConnectConsentFields, { type ConnectConsentFieldsProps } from '../ConnectConsentFields';

const RELAY_HINT =
  'Without it, you still see these workouts in Dravr, but your agent leaves them out of its answers. ' +
  'You can change this at any time in Privacy & Data.';
const COACH_NOTE =
  'This covers the workouts you record yourself. ' +
  'Each athlete you train gives their own consent in their Privacy & Data settings.';

/** Garmin's own two boxes, as the server serves them on the Garmin card. */
const GARMIN_SERVED: ConnectConsents = { keys: ['garmin', 'garmin_workout_transfer'], as_relay: false };
/** The Garmin AI box alone, worded for the relay, as the server serves it on a relay's card. */
const RELAY_SERVED: ConnectConsents = { keys: ['garmin'], as_relay: true };

/** The fields for the boxes a card serves (`connect_consents`), worded as the web words them. */
function renderFields(served: ConnectConsents, providerName: string, props: Partial<ConnectConsentFieldsProps> = {}) {
  const onToggle = vi.fn();
  render(
    <ConnectConsentFields
      consents={connectConsentBoxes(served)}
      copy={connectConsentCopy(served.as_relay)}
      providerName={providerName}
      ticked={new Set()}
      onToggle={onToggle}
      {...props}
    />,
  );
  return { onToggle };
}

describe('ConnectConsentFields', () => {
  it("names the relay in the intro and keeps the box's name to Garmin's label, its hint as the description", () => {
    renderFields(RELAY_SERVED, 'Strava');
    const fields = screen.getByTestId('connect-consent-fields');
    expect(fields).toHaveTextContent(
      'If you record with a Garmin watch or bike computer, Strava passes those workouts on to Dravr. ' +
        'As with a Garmin connection, Dravr asks for your OK before an AI agent reads them. Strava connects either way.',
    );
    const box = screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`);
    expect(box).toHaveAccessibleName('Let my AI agent read my Garmin data');
    expect(box).toHaveAccessibleDescription(RELAY_HINT);
    expect(box).not.toBeChecked();
  });

  it('heads the boxes with the title naming the relay only when asked', () => {
    renderFields(RELAY_SERVED, 'Intervals.icu', { showTitle: true });
    expect(screen.getByRole('heading', { name: 'Garmin workouts through Intervals.icu' })).toBeInTheDocument();
  });

  it('draws no heading and no group by default: the dialog around it carries the title', () => {
    renderFields(RELAY_SERVED, 'Strava');
    expect(screen.queryByRole('heading')).not.toBeInTheDocument();
    expect(screen.queryByRole('group')).not.toBeInTheDocument();
    expect(screen.queryByTestId('connect-consent-optional')).not.toBeInTheDocument();
  });

  it('marks the boxes Optional, in a group a screen reader names by its title and the marker', () => {
    renderFields(RELAY_SERVED, 'TrainingPeaks', { showTitle: true, markOptional: true });
    expect(screen.getByTestId('connect-consent-optional')).toHaveTextContent('Optional');
    const group = screen.getByRole('group', { name: 'Garmin workouts through TrainingPeaks Optional' });
    expect(group).toContainElement(screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`));
  });

  it('names the group by the marker alone when the host carries the title', () => {
    renderFields(RELAY_SERVED, 'Strava', { markOptional: true });
    expect(screen.getByRole('group', { name: 'Optional' })).toBeInTheDocument();
  });

  it('tells a coach the box covers their own workouts', () => {
    renderFields(RELAY_SERVED, 'Intervals.icu', { audience: 'coach' });
    expect(screen.getByTestId('connect-consent-coach-note')).toHaveTextContent(COACH_NOTE);
  });

  it('shows no coach note to an athlete', () => {
    renderFields(RELAY_SERVED, 'Intervals.icu', { audience: 'athlete' });
    expect(screen.queryByTestId('connect-consent-coach-note')).not.toBeInTheDocument();
  });

  it("shows no coach note on Garmin's own connect, whose copy has none", () => {
    renderFields(GARMIN_SERVED, 'Garmin', { audience: 'coach' });
    expect(screen.queryByTestId('connect-consent-coach-note')).not.toBeInTheDocument();
  });

  it('reflects the ticked keys and hands a tick back by key', async () => {
    const { onToggle } = renderFields(GARMIN_SERVED, 'Garmin', { ticked: new Set(['garmin_workout_transfer']) });
    expect(screen.getByTestId('connect-consent-garmin_workout_transfer')).toBeChecked();
    expect(screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`)).not.toBeChecked();

    await userEvent.setup().click(screen.getByLabelText('Let my AI agent read my Garmin data'));
    expect(onToggle).toHaveBeenCalledWith(GARMIN_AI_CONSENT, true);
  });

  it('toggles the box from a tap on its hint, which stays in the tap target on a phone', async () => {
    const { onToggle } = renderFields(RELAY_SERVED, 'Strava');
    await userEvent.setup().click(screen.getByText(RELAY_HINT));
    expect(onToggle).toHaveBeenCalledWith(GARMIN_AI_CONSENT, true);
  });
});
