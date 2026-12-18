// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the extra-replies card: each state's words, the cap checked before it is sent, the coach seat that cannot opt out
// ABOUTME: A saved choice is read again from the server; a refusal names its reason in the athlete language

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type { ExtraRepliesState, ExtraRepliesUnavailableReason, ExtraRepliesView } from '@pierre/shared-types';
import { apiRefusal } from '../../../test/apiRefusal';
import { ExtraReplies } from '../ExtraReplies';
import { parseExtraRepliesCap } from '../extraRepliesCap';

const billing = vi.hoisted(() => ({
  getExtraReplies: vi.fn(),
  setExtraReplies: vi.fn(),
}));
vi.mock('../../../services/api', () => ({ billingApi: billing }));

/** A Plus payer who has not opted in. */
const view = (extra: Partial<ExtraRepliesView> = {}): ExtraRepliesView => ({
  state: 'off',
  unavailable_reason: null,
  automatic: false,
  enabled: false,
  monthly_cap: null,
  cap_required: true,
  used: null,
  resets_at: null,
  unit_price: { usd: 30, cad: 42 },
  ...extra,
});

function renderCard(currency: string | undefined = 'usd') {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 }, mutations: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <ExtraReplies currency={currency} />
    </QueryClientProvider>,
  );
}

const toggle = () => screen.getByRole('switch', { name: i18n.t('billing.extras.toggle') });
const cap = () => screen.getByLabelText(i18n.t('billing.extras.capLabel'));
const save = () => screen.getByRole('button', { name: i18n.t('billing.extras.save') });

describe('parseExtraRepliesCap', () => {
  it.each([
    ['', null],
    ['  ', null],
    ['1', 1],
    [' 250 ', 250],
    ['10000', 10_000],
    ['0', undefined],
    ['10001', undefined],
    ['1e3', undefined],
    ['5.0', undefined],
    ['-3', undefined],
    ['abc', undefined],
  ])('reads %j as %j', (typed, read) => {
    expect(parseExtraRepliesCap(typed)).toBe(read);
  });
});

describe('extra-replies words', () => {
  // The card reads these through template keys, which the literal-key gate cannot see.
  it('has a sentence for every state and every reason none are sold', () => {
    const states: ExtraRepliesState[] = ['off', 'opening', 'live', 'held', 'closing'];
    const reasons: ExtraRepliesUnavailableReason[] = [
      'billing_closed',
      'no_plan',
      'plan_ended',
      'plan_not_active',
      'plan_sells_none',
      'tier_overridden',
      'cohort',
      'no_payment_method',
    ];
    for (const lng of ['fr', 'en', 'es', 'de', 'pt']) {
      for (const state of states) expect(i18n.exists(`billing.extras.state.${state}`, { lng }), `${lng} ${state}`).toBe(true);
      for (const reason of reasons) {
        expect(i18n.exists(`billing.extras.unavailable.${reason}`, { lng }), `${lng} ${reason}`).toBe(true);
      }
    }
  });
});

describe('ExtraReplies', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('names the unit price in the page currency, and the state', async () => {
    billing.getExtraReplies.mockResolvedValue(view());
    renderCard('cad');

    expect(await screen.findByText(i18n.t('billing.extras.intro', { amount: 'CA$0.42' }))).toBeInTheDocument();
    expect(screen.getByTestId('extra-replies-state')).toHaveTextContent(i18n.t('billing.extras.state.off'));
    expect(toggle()).toHaveAttribute('aria-checked', 'false');
  });

  it('says it without a price when the page currency has none', async () => {
    billing.getExtraReplies.mockResolvedValue(view({ unit_price: null }));
    renderCard('eur');

    expect(await screen.findByText(i18n.t('billing.extras.introNoPrice'))).toBeInTheDocument();
  });

  it.each([
    ['no_plan'],
    ['plan_not_active'],
    ['no_payment_method'],
    ['cohort'],
  ] as const)('says why none are sold: %s', async (reason) => {
    billing.getExtraReplies.mockResolvedValue(view({ state: 'unavailable', unavailable_reason: reason }));
    renderCard();

    expect(await screen.findByText(i18n.t(`billing.extras.unavailable.${reason}`))).toBeInTheDocument();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: i18n.t('billing.extras.save') })).not.toBeInTheDocument();
  });

  it.each([['no_payment_method'], ['plan_not_active']] as const)(
    'keeps the form for a payer who opted in while none are sold: %s',
    async (reason) => {
      billing.getExtraReplies.mockResolvedValue(
        view({ state: 'unavailable', unavailable_reason: reason, enabled: true, monthly_cap: 120 }),
      );
      billing.setExtraReplies.mockResolvedValue(view({ enabled: true, monthly_cap: 120 }));
      renderCard();

      expect(await screen.findByText(i18n.t(`billing.extras.unavailable.${reason}`))).toBeInTheDocument();
      expect(toggle()).toHaveAttribute('aria-checked', 'true');
      // Saving the same choice again asks the provider again.
      fireEvent.click(save());
      await waitFor(() => expect(billing.setExtraReplies).toHaveBeenCalledWith({ enabled: true, monthly_cap: 120 }));
    },
  );

  it('refuses to opt in without a cap, and sends a valid one', async () => {
    const live = view({ state: 'live', enabled: true, monthly_cap: 200 });
    billing.getExtraReplies.mockResolvedValueOnce(view()).mockResolvedValue(live);
    billing.setExtraReplies.mockResolvedValue(live);
    renderCard();
    await screen.findByText(i18n.t('billing.extras.intro', { amount: '$0.30' }));

    fireEvent.click(toggle());
    fireEvent.click(save());
    expect(await screen.findByText(i18n.t('billing.extras.capInvalid'))).toBeInTheDocument();

    fireEvent.change(cap(), { target: { value: '10001' } });
    fireEvent.click(save());
    expect(await screen.findByText(i18n.t('billing.extras.capInvalid'))).toBeInTheDocument();

    fireEvent.change(cap(), { target: { value: '2.5' } });
    fireEvent.click(save());
    expect(await screen.findByText(i18n.t('billing.extras.capInvalid'))).toBeInTheDocument();
    expect(billing.setExtraReplies).not.toHaveBeenCalled();

    fireEvent.change(cap(), { target: { value: '200' } });
    expect(screen.queryByText(i18n.t('billing.extras.capInvalid'))).not.toBeInTheDocument();
    fireEvent.click(save());

    await waitFor(() => expect(billing.setExtraReplies).toHaveBeenCalledWith({ enabled: true, monthly_cap: 200 }));
    // Read again from the server rather than trusted from the answer.
    await waitFor(() => expect(billing.getExtraReplies).toHaveBeenCalledTimes(2));
    // The form starts again from the server's answer, and still says it saved.
    await waitFor(() =>
      expect(screen.getByTestId('extra-replies-state')).toHaveTextContent(i18n.t('billing.extras.state.live')),
    );
    expect(screen.getByRole('status')).toHaveTextContent(i18n.t('billing.extras.saved'));
    expect(cap()).toHaveValue('200');
  });

  it('opts out keeping the cap the server holds', async () => {
    billing.getExtraReplies.mockResolvedValue(view({ state: 'live', enabled: true, monthly_cap: 300 }));
    billing.setExtraReplies.mockResolvedValue(view({ enabled: false, monthly_cap: 300 }));
    renderCard();
    await waitFor(() => expect(toggle()).toHaveAttribute('aria-checked', 'true'));

    fireEvent.click(toggle());
    fireEvent.change(cap(), { target: { value: '' } });
    fireEvent.click(save());

    await waitFor(() => expect(billing.setExtraReplies).toHaveBeenCalledWith({ enabled: false, monthly_cap: 300 }));
  });

  it('keeps a coach seat on, and lets it clear its cap', async () => {
    billing.getExtraReplies.mockResolvedValue(
      view({ state: 'live', automatic: true, enabled: true, monthly_cap: 500, cap_required: false }),
    );
    billing.setExtraReplies.mockResolvedValue(
      view({ state: 'live', automatic: true, enabled: true, monthly_cap: null, cap_required: false }),
    );
    renderCard();

    expect(await screen.findByText(i18n.t('billing.extras.automatic'))).toBeInTheDocument();
    expect(toggle()).toHaveAttribute('aria-checked', 'true');
    expect(toggle()).toBeDisabled();

    fireEvent.change(cap(), { target: { value: '' } });
    fireEvent.click(save());

    await waitFor(() => expect(billing.setExtraReplies).toHaveBeenCalledWith({ enabled: true, monthly_cap: null }));
  });

  it('says how many the window used and when it starts again', async () => {
    billing.getExtraReplies.mockResolvedValue(
      view({ state: 'live', enabled: true, monthly_cap: 200, used: 12, resets_at: '2027-02-01T12:00:00Z' }),
    );
    renderCard();

    expect(await screen.findByTestId('extra-replies-usage')).toHaveTextContent(
      '12 of 200 used. The count starts again on Feb 1, 2027.',
    );
  });

  it('says how many a coach seat used when it sets no cap', async () => {
    billing.getExtraReplies.mockResolvedValue(
      view({
        state: 'live',
        automatic: true,
        enabled: true,
        monthly_cap: null,
        cap_required: false,
        used: 37,
        resets_at: '2027-02-01T12:00:00Z',
      }),
    );
    renderCard();

    expect(await screen.findByTestId('extra-replies-usage')).toHaveTextContent(
      '37 extra replies used. The count starts again on Feb 1, 2027.',
    );
  });

  it('names the reason a save was refused, in the athlete language', async () => {
    billing.getExtraReplies.mockResolvedValue(view());
    billing.setExtraReplies.mockRejectedValue(
      apiRefusal(400, { code: 'InvalidInput', message: 'No plan', details: { reason: 'plan_ended' } }),
    );
    renderCard();
    await screen.findByText(i18n.t('billing.extras.intro', { amount: '$0.30' }));

    fireEvent.click(toggle());
    fireEvent.change(cap(), { target: { value: '50' } });
    fireEvent.click(save());

    expect(await screen.findByRole('alert')).toHaveTextContent(i18n.t('billing.extras.unavailable.plan_ended'));
  });

  it('says a save failed for any other reason', async () => {
    billing.getExtraReplies.mockResolvedValue(view());
    billing.setExtraReplies.mockRejectedValue(apiRefusal(500, { code: 'InternalError' }));
    renderCard();
    await screen.findByText(i18n.t('billing.extras.intro', { amount: '$0.30' }));

    fireEvent.click(toggle());
    fireEvent.change(cap(), { target: { value: '50' } });
    fireEvent.click(save());

    expect(await screen.findByRole('alert')).toHaveTextContent(i18n.t('billing.extras.saveFailed'));
  });

  it('says the settings could not be read', async () => {
    billing.getExtraReplies.mockRejectedValue(apiRefusal(500, {}));
    renderCard();

    expect(await screen.findByText(i18n.t('billing.extras.loadFailed'))).toBeInTheDocument();
  });
});
