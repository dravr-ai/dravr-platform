// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests Home's alpha banner: it names the alpha tester's last day in the app's language, and shows only while it holds (carnet#2026)
// ABOUTME: Hidden for an ended membership, a staff or non-member account, and a failed read; the day is never shifted by the device's zone

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type { OwnCohort } from '@pierre/shared-types';
import { AlphaCohortBanner } from '../AlphaCohortBanner';

const getOwnCohort = vi.fn();

vi.mock('../../../services/api', () => ({
  athleteApi: { getOwnCohort: () => getOwnCohort() },
}));

function renderBanner() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <AlphaCohortBanner />
    </QueryClientProvider>,
  );
}

describe('Home\'s alpha banner', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    await i18n.changeLanguage('en');
  });

  it('names the last day an alpha tester\'s replies stay uncapped', async () => {
    getOwnCohort.mockResolvedValue({ cohort: 'alpha', until: '2027-01-31', active: true, founding_offer: true } satisfies OwnCohort);
    renderBanner();
    const banner = await screen.findByTestId('alpha-cohort-banner');
    expect(banner).toHaveTextContent(i18n.t('cohort.banner.title'));
    // Written from the civil day itself: never the 30th, wherever the device is.
    expect(banner).toHaveTextContent(i18n.t('cohort.banner.body', { date: 'January 31, 2027' }));
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it('leaves the founding offer out once an admin has ended it', async () => {
    getOwnCohort.mockResolvedValue({
      cohort: 'alpha',
      until: '2027-01-31',
      active: true,
      founding_offer: false,
    } satisfies OwnCohort);
    renderBanner();
    const banner = await screen.findByTestId('alpha-cohort-banner');
    expect(banner).toHaveTextContent('January 31, 2027');
    expect(banner).not.toHaveTextContent('founding offer');
  });

  it('writes the day in the app\'s language', async () => {
    await i18n.changeLanguage('fr');
    getOwnCohort.mockResolvedValue({ cohort: 'alpha', until: '2027-01-31', active: true, founding_offer: true } satisfies OwnCohort);
    renderBanner();
    const banner = await screen.findByTestId('alpha-cohort-banner');
    expect(banner).toHaveTextContent('31 janvier 2027');
  });

  it.each([
    ['an ended membership', { cohort: 'alpha', until: '2027-01-31', active: false, founding_offer: false }],
    ['a staff account', { cohort: 'staff', until: null, active: true, founding_offer: false }],
    ['an account in no cohort', { cohort: null, until: null, active: false, founding_offer: false }],
  ] satisfies [string, OwnCohort][])('shows nothing for %s', async (_case, own) => {
    getOwnCohort.mockResolvedValue(own);
    renderBanner();
    await waitFor(() => expect(getOwnCohort).toHaveBeenCalled());
    expect(screen.queryByTestId('alpha-cohort-banner')).not.toBeInTheDocument();
  });

  it('shows nothing when the read fails', async () => {
    getOwnCohort.mockRejectedValue(new Error('offline'));
    renderBanner();
    await waitFor(() => expect(getOwnCohort).toHaveBeenCalled());
    expect(screen.queryByTestId('alpha-cohort-banner')).not.toBeInTheDocument();
  });
});
