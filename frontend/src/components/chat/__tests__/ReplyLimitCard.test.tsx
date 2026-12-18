// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the reply-limit card's words and actions per kind — own plan, coach's pool, spent extras cap
// ABOUTME: Purchase actions lead to the Usage tab and show only while it is offered; the pool sells nothing

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { i18n } from '@pierre/i18n';
import { formatDate } from '@pierre/chat-utils';
import type { ReplyLimitCardModel } from '@pierre/ui-logic';
import ReplyLimitCard from '../ReplyLimitCard';

const surface = vi.hoisted(() => ({ shown: true, settled: true }));
vi.mock('../../../hooks/useBillingSurface', () => ({
  useBillingSurface: () => surface,
}));

const RESETS_AT = '2027-02-01T12:00:00Z';
const CAP_RESETS_AT = '2027-01-14T12:00:00Z';

function draw(card: ReplyLimitCardModel, onDismiss = vi.fn()) {
  render(<ReplyLimitCard card={card} onDismiss={onDismiss} />);
  return onDismiss;
}

/** Every key the card speaks with; each must carry words in the web catalogue, not echo its name. */
const CARD_KEYS = [
  'billing.limitCard.title',
  'billing.limitCard.resets',
  'billing.limitCard.commands',
  'billing.limitCard.capReached',
  'billing.limitCard.upgrade',
  'billing.limitCard.turnOnExtras',
  'billing.limitCard.raiseCap',
  'humanCoach.billing.poolReached',
];

describe('ReplyLimitCard', () => {
  it('speaks only words the web catalogue holds', () => {
    for (const key of CARD_KEYS) {
      expect(i18n.t(key, { limit: 1, cap: 1, date: 'x' }), key).not.toBe(key);
    }
  });

  beforeEach(() => {
    surface.shown = true;
    surface.settled = true;
    window.location.hash = '';
  });

  it('names the plan’s spent replies and their day, and leads to the plans', async () => {
    const user = userEvent.setup();
    draw({ kind: 'own', limit: 1500, resetsAt: RESETS_AT });

    const card = screen.getByTestId('reply-limit-card');
    expect(card).toHaveAttribute('data-kind', 'own');
    expect(card).toHaveTextContent(i18n.t('billing.limitCard.title', { limit: 1500 }));
    // The count is grouped in the reader's notation.
    expect(card).toHaveTextContent('1,500');
    expect(card).toHaveTextContent(
      i18n.t('billing.limitCard.resets', { date: formatDate(RESETS_AT, i18n.language) }),
    );
    expect(card).toHaveTextContent(i18n.t('billing.limitCard.commands'));
    expect(screen.queryByTestId('reply-limit-card-extras')).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: i18n.t('billing.limitCard.upgrade') }));
    expect(window.location.hash).toBe('#usage');
  });

  it('offers to turn extra replies on when the plan sells them and they are off', async () => {
    const user = userEvent.setup();
    draw({ kind: 'own', limit: 100, resetsAt: RESETS_AT, extras: { state: 'off', cap: null, resetsAt: null } });

    expect(screen.getByRole('button', { name: i18n.t('billing.limitCard.upgrade') })).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: i18n.t('billing.limitCard.turnOnExtras') }));
    expect(window.location.hash).toBe('#usage');
  });

  it('offers no extras that are already on', () => {
    draw({ kind: 'own', limit: 100, resetsAt: RESETS_AT, extras: { state: 'held', cap: null, resetsAt: null } });
    expect(screen.queryByTestId('reply-limit-card-extras')).not.toBeInTheDocument();
  });

  it('names a coach’s pool and sells nothing', () => {
    draw({ kind: 'pool', limit: 3000, resetsAt: RESETS_AT });

    const card = screen.getByTestId('reply-limit-card');
    expect(card).toHaveTextContent(
      i18n.t('humanCoach.billing.poolReached', { date: formatDate(RESETS_AT, i18n.language) }),
    );
    expect(card).not.toHaveTextContent(i18n.t('billing.limitCard.title', { limit: 3000 }));
    expect(screen.queryByTestId('reply-limit-card-action')).not.toBeInTheDocument();
    expect(screen.queryByTestId('reply-limit-card-extras')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: i18n.t('chat.dismiss') })).toBeInTheDocument();
  });

  it('names a spent extras cap with its own day, and offers to raise it', async () => {
    const user = userEvent.setup();
    draw({
      kind: 'extrasCap',
      limit: 100,
      resetsAt: CAP_RESETS_AT,
      extras: { state: 'live', cap: 50, resetsAt: CAP_RESETS_AT },
    });

    expect(screen.getByTestId('reply-limit-card')).toHaveTextContent(
      i18n.t('billing.limitCard.capReached', { cap: 50, date: formatDate(CAP_RESETS_AT, i18n.language) }),
    );
    await user.click(screen.getByRole('button', { name: i18n.t('billing.limitCard.raiseCap') }));
    expect(window.location.hash).toBe('#usage');
    expect(screen.queryByRole('button', { name: i18n.t('billing.limitCard.upgrade') })).not.toBeInTheDocument();
  });

  it('offers nothing to buy while the Usage page is not offered', () => {
    surface.shown = false;
    draw({ kind: 'own', limit: 100, resetsAt: RESETS_AT, extras: { state: 'off', cap: null, resetsAt: null } });

    expect(screen.getByTestId('reply-limit-card')).toHaveTextContent(
      i18n.t('billing.limitCard.title', { limit: 100 }),
    );
    expect(screen.queryByTestId('reply-limit-card-action')).not.toBeInTheDocument();
    expect(screen.queryByTestId('reply-limit-card-extras')).not.toBeInTheDocument();
  });

  it('dismisses as the failure line does', async () => {
    const user = userEvent.setup();
    const onDismiss = draw({ kind: 'own', limit: 100, resetsAt: RESETS_AT });
    await user.click(screen.getByRole('button', { name: i18n.t('chat.dismiss') }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });
});
