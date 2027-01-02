// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: CreateApiKey: the "High Risk" tag's tone, and what a service token and a super-admin token are asked for with
// ABOUTME: A super-admin token expires within 365 days and is confirmed with a passkey; a service token may never expire

import React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import CreateApiKey from '../CreateApiKey';
import { adminApi } from '../../services/api';
import { confirmWithPasskey, StepUpRefusedError } from '../../services/api/adminStepUp';

vi.mock('../../services/api', () => ({ adminApi: { createAdminToken: vi.fn() } }));
vi.mock('../../services/api/adminStepUp', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../services/api/adminStepUp')>()),
  confirmWithPasskey: vi.fn(),
}));

const PROOF = { ceremony_id: 'ceremony-1', response: { id: 'cred-a' } };
const MINTED = { token_id: 'token-new' };

function renderForm(onTokenCreated = vi.fn()) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  render(
    <QueryClientProvider client={client}>
      <CreateApiKey onBack={vi.fn()} onTokenCreated={onTokenCreated} />
    </QueryClientProvider>,
  );
  return { onTokenCreated };
}

const nameIt = (name: string) => fireEvent.change(screen.getByLabelText(/Service Name/), { target: { value: name } });
const submit = () => fireEvent.click(screen.getByRole('button', { name: 'Create API Token' }));
const superAdmin = () => screen.getByRole('checkbox', { name: /Super Admin API Token/ });

describe('CreateApiKey', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    vi.mocked(adminApi.createAdminToken).mockResolvedValue(MINTED as never);
  });

  it('tags a dangerous permission in the error tone', () => {
    renderForm();

    const tags = screen.getAllByText('High Risk');
    expect(tags.length).toBeGreaterThan(0);
    for (const tag of tags) {
      expect(tag).toHaveClass('badge-error');
    }
  });

  it('mints a service token that never expires, with no passkey', async () => {
    vi.mocked(confirmWithPasskey).mockImplementation((_action, _takesPasskey, send) => send());
    const { onTokenCreated } = renderForm();

    nameIt('website');
    fireEvent.click(screen.getByRole('checkbox', { name: 'Never expires' }));
    submit();

    await waitFor(() => expect(onTokenCreated).toHaveBeenCalledWith(MINTED));
    expect(vi.mocked(confirmWithPasskey).mock.calls[0][1]).toBe(false);
    expect(adminApi.createAdminToken).toHaveBeenCalledWith({
      service_name: 'website',
      service_description: undefined,
      permissions: ['provision_keys'],
      is_super_admin: false,
      expires_in_days: 0,
    });
  });

  it('confirms a super-admin token with the passkey, for the lifetime it is minted with', async () => {
    vi.mocked(confirmWithPasskey).mockImplementation((_action, _takesPasskey, send) => send(PROOF as never));
    const { onTokenCreated } = renderForm();

    nameIt('nightly');
    fireEvent.click(superAdmin());
    fireEvent.change(screen.getByLabelText('Expires in (days)'), { target: { value: '30' } });
    submit();

    await waitFor(() => expect(onTokenCreated).toHaveBeenCalledWith(MINTED));
    expect(vi.mocked(confirmWithPasskey).mock.calls[0][1]).toBe(true);
    expect(vi.mocked(confirmWithPasskey).mock.calls[0][0]).toEqual({
      action: 'create_token',
      service_name: 'nightly',
      service_description: undefined,
      permissions: undefined,
      expires_in_days: 30,
    });
    expect(adminApi.createAdminToken).toHaveBeenCalledWith({
      service_name: 'nightly',
      service_description: undefined,
      permissions: undefined,
      is_super_admin: true,
      expires_in_days: 30,
      passkey: PROOF,
    });
  });

  it('offers a super-admin token no way to never expire, whatever was ticked before', () => {
    renderForm();
    fireEvent.click(screen.getByRole('checkbox', { name: 'Never expires' }));

    fireEvent.click(superAdmin());

    expect(screen.queryByRole('checkbox', { name: 'Never expires' })).not.toBeInTheDocument();
    const days = screen.getByLabelText('Expires in (days)');
    expect(days).toHaveValue(365);
    expect(days).toHaveAttribute('max', '365');
  });

  it('tells an admin with no passkey to add one', async () => {
    vi.mocked(confirmWithPasskey).mockRejectedValue(new StepUpRefusedError('noPasskey'));
    renderForm();

    nameIt('nightly');
    fireEvent.click(superAdmin());
    submit();

    expect(await screen.findByRole('alert')).toHaveTextContent('Add one in Settings. It works 24 hours later.');
    expect(adminApi.createAdminToken).not.toHaveBeenCalled();
  });
});
