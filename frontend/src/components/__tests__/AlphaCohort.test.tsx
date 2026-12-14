// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the admin console's alpha cohort view: inviting a tester, the direct grant for an existing account, the member listing (carnet#2026)
// ABOUTME: Mocks cohortsApi; asserts the invited address, the grant's user id, and each membership's end as the server's last day

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import AlphaCohort from '../AlphaCohort';
import type { CohortListing } from '../../services/api/cohorts';

vi.mock('../../services/api/cohorts', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../services/api/cohorts')>()),
  cohortsApi: {
    listCohort: vi.fn(),
    inviteAlphaTester: vi.fn(),
    setUserCohort: vi.fn(),
  },
}));

const { cohortsApi } = await import('../../services/api/cohorts');

const LISTING: CohortListing = {
  cohort: 'alpha',
  total: 2,
  active: 1,
  members: [
    {
      user_id: 'user-1',
      email: 'ana@example.com',
      cohort: 'alpha',
      granted_at: '2026-12-01T15:00:00Z',
      until_at: '2027-02-01T05:00:00Z',
      until: '2027-01-31',
      active: true,
      granted_by: 'admin-1',
      note: 'beta list',
    },
    {
      user_id: 'user-2',
      email: 'ben@example.com',
      cohort: 'alpha',
      granted_at: '2026-11-01T15:00:00Z',
      until_at: '2026-12-01T05:00:00Z',
      until: '2026-11-30',
      active: false,
      granted_by: null,
      note: null,
    },
  ],
};

function renderView() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={queryClient}>
      <AlphaCohort />
    </QueryClientProvider>,
  );
}

describe('AlphaCohort', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(cohortsApi.listCohort).mockResolvedValue(LISTING);
  });

  it('lists every membership with its last day, ended ones included', async () => {
    renderView();

    expect(await screen.findByTestId('alpha-member-user-1')).toHaveTextContent('Member through 2027-01-31');
    expect(screen.getByTestId('alpha-member-user-1')).toHaveTextContent('beta list');
    expect(screen.getByTestId('alpha-member-user-2')).toHaveTextContent('Ended 2026-11-30');
    expect(screen.getByText('Alpha cohort (1 active of 2)')).toBeInTheDocument();
    expect(cohortsApi.listCohort).toHaveBeenCalledWith('alpha');
  });

  it('invites a tester by address', async () => {
    vi.mocked(cohortsApi.inviteAlphaTester).mockResolvedValue({
      outcome: 'invited',
      message: 'Alpha invitation sent to new@example.com',
      email: 'new@example.com',
      expiresAt: '2026-12-19T00:00:00Z',
    });
    renderView();
    await screen.findByTestId('alpha-member-user-1');

    fireEvent.change(screen.getByTestId('alpha-invite-email'), { target: { value: ' new@example.com ' } });
    fireEvent.click(screen.getByTestId('alpha-invite-send'));

    await waitFor(() => expect(cohortsApi.inviteAlphaTester).toHaveBeenCalledWith('new@example.com'));
    expect(await screen.findByTestId('alpha-invite-result')).toHaveTextContent(
      'Alpha invitation sent to new@example.com',
    );
    expect(screen.queryByTestId('alpha-invite-grant')).not.toBeInTheDocument();
  });

  it('offers the direct grant to an address that already has an account outside the cohort', async () => {
    vi.mocked(cohortsApi.inviteAlphaTester).mockResolvedValue({
      outcome: 'account_exists',
      message: 'This address already has an account: put it in the alpha cohort directly instead',
      email: 'old@example.com',
      userId: 'user-7',
      displayName: null,
      inAlpha: false,
    });
    vi.mocked(cohortsApi.setUserCohort).mockResolvedValue({
      message: 'old@example.com is in the alpha cohort through 2027-01-31',
      member: { ...LISTING.members[0], user_id: 'user-7', email: 'old@example.com' },
    });
    renderView();
    await screen.findByTestId('alpha-member-user-1');

    fireEvent.change(screen.getByTestId('alpha-invite-email'), { target: { value: 'old@example.com' } });
    fireEvent.click(screen.getByTestId('alpha-invite-send'));
    fireEvent.click(await screen.findByTestId('alpha-invite-grant'));

    await waitFor(() => expect(cohortsApi.setUserCohort).toHaveBeenCalledWith('user-7', 'alpha'));
    expect(await screen.findByTestId('alpha-invite-result')).toHaveTextContent(
      'old@example.com is in the alpha cohort through 2027-01-31',
    );
    // The listing is read again so the new member appears.
    await waitFor(() => expect(cohortsApi.listCohort).toHaveBeenCalledTimes(2));
  });

  it('offers no grant to an account already in the cohort', async () => {
    vi.mocked(cohortsApi.inviteAlphaTester).mockResolvedValue({
      outcome: 'account_exists',
      message: 'This address already has an account, and it is already in the alpha cohort',
      email: 'ana@example.com',
      userId: 'user-1',
      displayName: null,
      inAlpha: true,
    });
    renderView();
    await screen.findByTestId('alpha-member-user-1');

    fireEvent.change(screen.getByTestId('alpha-invite-email'), { target: { value: 'ana@example.com' } });
    fireEvent.click(screen.getByTestId('alpha-invite-send'));

    expect(await screen.findByTestId('alpha-invite-result')).toHaveTextContent('already in the alpha cohort');
    expect(screen.queryByTestId('alpha-invite-grant')).not.toBeInTheDocument();
  });

  it("shows the server's refusal of an invitation", async () => {
    vi.mocked(cohortsApi.inviteAlphaTester).mockRejectedValue({
      response: { status: 403, data: { message: 'Permission denied: super-admin privileges required' } },
    });
    renderView();
    await screen.findByTestId('alpha-member-user-1');

    fireEvent.change(screen.getByTestId('alpha-invite-email'), { target: { value: 'x@example.com' } });
    fireEvent.click(screen.getByTestId('alpha-invite-send'));

    expect(await screen.findByTestId('alpha-invite-result')).toHaveTextContent(
      'Permission denied: super-admin privileges required',
    );
  });
});
