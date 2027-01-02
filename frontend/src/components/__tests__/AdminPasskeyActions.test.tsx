// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Promoting a user, resetting an admin's password and reactivating an admin each carry the passkey proof made for that account
// ABOUTME: Pins the action each screen confirms, the proof its request sends, and that a refused one says why and sends nothing

import type { ReactElement } from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import PasswordResetModal from '../PasswordResetModal';
import UserApprovalModal from '../UserApprovalModal';
import UserDetailDrawer from '../UserDetailDrawer';
import { adminApi } from '../../services/api';
import { confirmWithPasskey, StepUpRefusedError } from '../../services/api/adminStepUp';
import type { User } from '../../types/api';

vi.mock('../../services/api', () => ({
  adminApi: {
    approveUser: vi.fn(),
    resetUserPassword: vi.fn(),
    setUserAdminRole: vi.fn(),
    getUserRateLimit: vi.fn(() => Promise.resolve(null)),
    getUserActivity: vi.fn(() => Promise.resolve(null)),
    getUserUsage: vi.fn(() => Promise.resolve(null)),
    getUserAdminProfile: vi.fn(() => Promise.resolve(null)),
  },
}));
vi.mock('../../services/api/adminStepUp', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../services/api/adminStepUp')>()),
  confirmWithPasskey: vi.fn(),
}));
vi.mock('../FeatureFlagsPanel', () => ({ default: () => null }));
vi.mock('../UserCohortEditor', () => ({ default: () => null }));
vi.mock('../../hooks/useAuth', () => ({
  useAuth: () => ({ user: { id: 'admin-1' }, startImpersonation: vi.fn() }),
}));

const PROOF = { ceremony_id: 'ceremony-1', response: { id: 'cred-a' } };
const TARGET = {
  id: 'user-42',
  email: 'target@example.com',
  display_name: 'Target',
  tier: 'starter',
  created_at: '2026-01-15T10:00:00Z',
  last_active: '2026-01-15T10:00:00Z',
  role: 'user',
  is_admin: false,
  user_status: 'active',
} as unknown as User;
const ADMIN = { ...TARGET, role: 'admin', is_admin: true } as User;

function show(screenUnderTest: ReactElement) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(<QueryClientProvider client={client}>{screenUnderTest}</QueryClientProvider>);
}

const CASES = [
  {
    name: 'promoting a user',
    act: () => {
      show(<UserDetailDrawer user={TARGET} isOpen onClose={vi.fn()} onAction={vi.fn()} />);
      fireEvent.click(screen.getByTestId('admin-role-change'));
      fireEvent.click(screen.getByRole('button', { name: 'Make admin' }));
    },
    action: 'promote_user',
    sent: () => adminApi.setUserAdminRole,
    args: ['user-42', true, PROOF],
  },
  {
    name: "resetting an admin's password",
    act: () => {
      show(<PasswordResetModal user={ADMIN} isOpen onClose={vi.fn()} />);
      fireEvent.click(screen.getByRole('button', { name: 'Reset Password' }));
    },
    action: 'reset_admin_password',
    sent: () => adminApi.resetUserPassword,
    args: ['user-42', PROOF],
  },
  {
    name: 'reactivating an admin',
    act: () => {
      show(
        <UserApprovalModal
          user={{ ...ADMIN, user_status: 'suspended' } as User}
          isOpen
          onClose={vi.fn()}
          action="approve"
        />,
      );
      fireEvent.click(screen.getByRole('button', { name: 'Approve User' }));
    },
    action: 'reinstate_admin',
    sent: () => adminApi.approveUser,
    args: ['user-42', undefined, PROOF],
  },
];

describe('admin actions confirmed with a passkey', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.spyOn(console, 'error').mockImplementation(() => {});
  });

  it.each(CASES)('$name sends the proof made for that account', async ({ act, action, sent, args }) => {
    vi.mocked(confirmWithPasskey).mockImplementation((_action, _takesPasskey, send) => send(PROOF as never));
    vi.mocked(sent()).mockResolvedValue({ id: 'user-42', expires_in_seconds: 60 } as never);

    act();

    await waitFor(() => expect(sent()).toHaveBeenCalledWith(...args));
    expect(vi.mocked(confirmWithPasskey).mock.calls[0].slice(0, 2)).toEqual([{ action, user_id: 'user-42' }, true]);
  });

  it.each(CASES)('$name says what the confirmation lacks', async ({ act, sent }) => {
    vi.mocked(confirmWithPasskey).mockRejectedValue(new StepUpRefusedError('noPasskey'));

    act();

    expect(await screen.findByRole('alert')).toHaveTextContent('Add one in Settings. It works 24 hours later.');
    expect(sent()).not.toHaveBeenCalled();
  });
});
