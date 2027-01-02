// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: AdminActionError says what a passkey confirmation lacks and what to do about it
// ABOUTME: Pins the way to Settings, the 24 hours, and the server's own sentence for any other refusal

import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import AdminActionError from '../AdminActionError';
import { StepUpRefusedError } from '../../services/api/adminStepUp';

describe('AdminActionError', () => {
  it('sends an admin with no passkey to Settings, and says it works 24 hours later', () => {
    const { container } = render(<AdminActionError error={new StepUpRefusedError('noPasskey')} fallback="Failed" />);

    expect(screen.getByRole('link', { name: 'Add one in Settings' })).toHaveAttribute('href', '#settings/account');
    expect(container).toHaveTextContent('It works 24 hours later.');
  });

  it('says when a passkey on hold can confirm', () => {
    const { container } = render(
      <AdminActionError
        error={new StepUpRefusedError('onHold', { approvesAfter: '2027-03-14T12:00:00Z' })}
        fallback="Failed"
      />,
    );

    expect(container).toHaveTextContent('works 24 hours after you add it');
    expect(container).toHaveTextContent(/from .*Mar.*14/);
  });

  it('says nothing changed when the passkey did not confirm', () => {
    const { container } = render(<AdminActionError error={new StepUpRefusedError('notConfirmed')} fallback="Failed" />);

    expect(container).toHaveTextContent('did not confirm this, so nothing changed');
  });

  it("gives the server's sentence for any other refusal", () => {
    const error = { response: { status: 400, data: { message: 'Cannot demote the last active admin' } } };
    const { container } = render(<AdminActionError error={error} fallback="Failed" />);

    expect(container).toHaveTextContent('Cannot demote the last active admin');
  });
});
