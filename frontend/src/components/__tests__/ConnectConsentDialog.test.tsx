// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A connect's offered consents — Garmin's two boxes, a relay's one Garmin AI box — start unticked and Continue is never held (carnet#1157, carnet#1390, carnet#1953)
// ABOUTME: Pins the keys Continue hands over, the privacy-policy link in a new tab, the relay's own title naming it, and the fresh boxes on every opening

import { describe, it, expect, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {
  GARMIN_AI_CONSENT,
  GARMIN_PRIVACY_URL,
  GARMIN_WORKOUT_TRANSFER_CONSENT,
  connectConsentBoxes,
  connectConsentCopy,
} from '@pierre/shared-constants';
import type { ConnectConsents } from '@pierre/shared-types';
import ConnectConsentDialog from '../ConnectConsentDialog';
import { ThemeProvider } from '../../hooks/useTheme';

/** Garmin's own two boxes, as the server serves them on the Garmin card. */
const GARMIN_SERVED: ConnectConsents = { keys: [GARMIN_AI_CONSENT, GARMIN_WORKOUT_TRANSFER_CONSENT], as_relay: false };
/** The Garmin AI box alone, worded for the relay, as the server serves it on a relay's card. */
const RELAY_SERVED: ConnectConsents = { keys: [GARMIN_AI_CONSENT], as_relay: true };

/**
 * Opens the dialog on the boxes a card serves (`connect_consents`), named by
 * the card's display name as the copy's `{{provider}}`: Garmin's own card by
 * default.
 */
function renderDialog(
  open = true,
  onContinue = vi.fn(),
  onCancel = vi.fn(),
  served: ConnectConsents = GARMIN_SERVED,
  providerName = 'Garmin',
  audience: 'athlete' | 'coach' = 'athlete',
) {
  const dialog = (isOpen: boolean) => (
    <ThemeProvider>
      <ConnectConsentDialog
        open={isOpen}
        consents={connectConsentBoxes(served)}
        copy={connectConsentCopy(served.as_relay)}
        providerName={providerName}
        audience={audience}
        onCancel={onCancel}
        onContinue={onContinue}
      />
    </ThemeProvider>
  );
  const view = render(dialog(open));
  const rerender = (nextOpen: boolean) => view.rerender(dialog(nextOpen));
  return { onContinue, onCancel, rerender };
}

describe('ConnectConsentDialog', () => {
  it('starts with both boxes unticked and continues with none', async () => {
    const { onContinue } = renderDialog();
    expect(screen.getByRole('dialog')).toHaveTextContent('Before you connect Garmin');
    expect(screen.getByLabelText(/Let my AI agent read my Garmin data/)).not.toBeChecked();
    const ai = screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`);
    const transfer = screen.getByTestId(`connect-consent-${GARMIN_WORKOUT_TRANSFER_CONSENT}`);
    expect(ai).not.toBeChecked();
    expect(transfer).not.toBeChecked();

    const proceed = screen.getByTestId('connect-consent-continue');
    expect(proceed).toBeEnabled();
    await userEvent.setup().click(proceed);

    expect(onContinue).toHaveBeenCalledWith([]);
  });

  it('hands over every box ticked, by key', async () => {
    const { onContinue } = renderDialog();
    const user = userEvent.setup();
    await user.click(screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`));
    await user.click(screen.getByTestId(`connect-consent-${GARMIN_WORKOUT_TRANSFER_CONSENT}`));
    await user.click(screen.getByTestId('connect-consent-continue'));

    expect(onContinue).toHaveBeenCalledWith([GARMIN_AI_CONSENT, GARMIN_WORKOUT_TRANSFER_CONSENT]);
  });

  it('hands over only the box ticked', async () => {
    const { onContinue } = renderDialog();
    const user = userEvent.setup();
    await user.click(screen.getByTestId(`connect-consent-${GARMIN_WORKOUT_TRANSFER_CONSENT}`));
    await user.click(screen.getByTestId('connect-consent-continue'));

    expect(onContinue).toHaveBeenCalledWith([GARMIN_WORKOUT_TRANSFER_CONSENT]);
  });

  it('links the transfer box to Garmin\'s privacy policy, in a new tab', () => {
    renderDialog();
    const link = screen.getByTestId(`connect-consent-link-${GARMIN_WORKOUT_TRANSFER_CONSENT}`);
    expect(link).toHaveAttribute('href', GARMIN_PRIVACY_URL);
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    expect(screen.queryByTestId(`connect-consent-link-${GARMIN_AI_CONSENT}`)).not.toBeInTheDocument();
  });

  it('cancels without continuing', async () => {
    const { onContinue, onCancel } = renderDialog();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }));
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onContinue).not.toHaveBeenCalled();
  });

  describe('on a relay of Garmin recordings (carnet#1953)', () => {
    // The display names of the relays' cards: Intervals.icu, Strava (both its
    // cards), TrainingPeaks.
    const RELAYS = ['Intervals.icu', 'Strava', 'TrainingPeaks'];

    it.each(RELAYS)('%s offers the one Garmin AI box, unticked, with no transfer box and no link', async (relay) => {
      const { onContinue } = renderDialog(true, vi.fn(), vi.fn(), RELAY_SERVED, relay);
      const ai = screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`);
      expect(ai).not.toBeChecked();
      expect(screen.queryByTestId(`connect-consent-${GARMIN_WORKOUT_TRANSFER_CONSENT}`)).not.toBeInTheDocument();
      expect(screen.queryByTestId(`connect-consent-link-${GARMIN_AI_CONSENT}`)).not.toBeInTheDocument();
      expect(screen.getByTestId('connect-consent-list').querySelectorAll('li')).toHaveLength(1);

      await userEvent.setup().click(screen.getByTestId('connect-consent-continue'));
      expect(onContinue).toHaveBeenCalledWith([]);
    });

    it('hands over the Garmin AI consent when its box is ticked', async () => {
      const { onContinue } = renderDialog(true, vi.fn(), vi.fn(), RELAY_SERVED, 'Intervals.icu');
      const user = userEvent.setup();
      await user.click(screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`));
      await user.click(screen.getByTestId('connect-consent-continue'));

      expect(onContinue).toHaveBeenCalledWith([GARMIN_AI_CONSENT]);
    });

    it.each(RELAYS)('%s titles the dialog with the Garmin workouts it passes on, naming itself', (relay) => {
      renderDialog(true, vi.fn(), vi.fn(), RELAY_SERVED, relay);
      const dialog = screen.getByRole('dialog', { name: `Garmin workouts through ${relay}` });
      expect(dialog).toHaveTextContent(`${relay} connects either way.`);
      expect(dialog).not.toHaveTextContent('Before you connect Garmin');
    });

    it("asks under Garmin's own label, the box's hint saying what an unticked box leaves out", () => {
      renderDialog(true, vi.fn(), vi.fn(), RELAY_SERVED, 'Strava');
      const box = screen.getByRole('checkbox', { name: 'Let my AI agent read my Garmin data' });
      expect(box).not.toBeChecked();
      expect(box).toHaveAccessibleDescription(
        'Without it, you still see these workouts in Dravr, but your agent leaves them out of its answers. ' +
          'You can change this at any time in Privacy & Data.',
      );
    });

    it("tells a coach the box covers their own workouts, never their athletes'", () => {
      renderDialog(true, vi.fn(), vi.fn(), RELAY_SERVED, 'Intervals.icu', 'coach');
      expect(screen.getByTestId('connect-consent-coach-note')).toHaveTextContent(
        'Each athlete you train gives their own consent in their Privacy & Data settings.',
      );
    });

    it('says nothing of coaching to an athlete', () => {
      renderDialog(true, vi.fn(), vi.fn(), RELAY_SERVED, 'Intervals.icu');
      expect(screen.queryByTestId('connect-consent-coach-note')).not.toBeInTheDocument();
    });
  });

  it('asks afresh each time it opens', async () => {
    const { rerender } = renderDialog();
    await userEvent.setup().click(screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`));
    expect(screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`)).toBeChecked();

    rerender(false);
    rerender(true);

    expect(screen.getByTestId(`connect-consent-${GARMIN_AI_CONSENT}`)).not.toBeChecked();
  });
});
