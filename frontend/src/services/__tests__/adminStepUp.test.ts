// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: confirmWithPasskey runs an action once, and again with the admin's passkey only when the server asks for it
// ABOUTME: Pins the action the ceremony is bound to, the proof handed back, and what each refusal becomes

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { classifyApiError } from '@pierre/ui-logic';
import { confirmWithPasskey, StepUpRefusedError, type AdminAction } from '../api/adminStepUp';
import { axios } from '../api/client';
import { getAssertion, passkeysSupported } from '../../utils/webauthn';

vi.mock('../api/client', () => ({ axios: { post: vi.fn() } }));
vi.mock('../../utils/webauthn', () => ({
  ceremonyDeclined: vi.fn(() => true),
  getAssertion: vi.fn(),
  passkeysSupported: vi.fn(),
}));

const ACTION: AdminAction = { action: 'create_token', service_name: 'nightly', expires_in_days: 30 };
const CHALLENGE = { ceremony_id: 'ceremony-1', options: { publicKey: { challenge: 'AAEC' } } };
const ASSERTION = { id: 'cred-a' };

/** The 403 the server answers with `reason`. */
function refused(reason: string, details: Record<string, string> = {}) {
  return { response: { status: 403, data: { message: 'Refused', details: { reason, ...details } } } };
}

/** What `confirmWithPasskey` rejects with. */
async function rejection(send: () => Promise<unknown>, takesPasskey = false): Promise<unknown> {
  return confirmWithPasskey(ACTION, takesPasskey, send).then(
    () => expect.fail('the action ran'),
    (error: unknown) => error,
  );
}

describe('confirmWithPasskey', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(passkeysSupported).mockReturnValue(true);
    vi.mocked(axios.post).mockResolvedValue({ data: CHALLENGE });
    vi.mocked(getAssertion).mockResolvedValue(ASSERTION as never);
  });

  it('asks for no passkey when the server takes the request as it is', async () => {
    const send = vi.fn().mockResolvedValue('done');

    await expect(confirmWithPasskey(ACTION, false, send)).resolves.toBe('done');

    expect(send.mock.calls).toEqual([[]]);
    expect(axios.post).not.toHaveBeenCalled();
    expect(getAssertion).not.toHaveBeenCalled();
  });

  it('confirms the very action when the server asks for it, then sends it again with the proof', async () => {
    const send = vi.fn().mockRejectedValueOnce(refused('passkey_required')).mockResolvedValue('done');

    await expect(confirmWithPasskey(ACTION, false, send)).resolves.toBe('done');

    expect(vi.mocked(axios.post).mock.calls).toEqual([['/api/admin/step-up/options', ACTION]]);
    expect(getAssertion).toHaveBeenCalledWith(CHALLENGE);
    expect(send.mock.calls).toEqual([[], [{ ceremony_id: 'ceremony-1', response: ASSERTION }]]);
  });

  it('asks for the passkey before anything is sent when the action is known to take one', async () => {
    const send = vi.fn().mockResolvedValue('done');

    await expect(confirmWithPasskey(ACTION, true, send)).resolves.toBe('done');

    expect(vi.mocked(axios.post).mock.calls).toEqual([['/api/admin/step-up/options', ACTION]]);
    expect(send.mock.calls).toEqual([[{ ceremony_id: 'ceremony-1', response: ASSERTION }]]);
  });

  it('sends nothing when the ceremony does not open', async () => {
    vi.mocked(axios.post).mockRejectedValue(refused('no_passkey'));
    const send = vi.fn();

    expect(await rejection(send, true)).toMatchObject({ kind: 'noPasskey' });
    expect(send).not.toHaveBeenCalled();
  });

  it.each([
    ['no_passkey', 'noPasskey', undefined],
    ['passkey_on_hold', 'onHold', '2027-01-03T18:05:00Z'],
    ['passkey_not_confirmed', 'notConfirmed', undefined],
  ])('turns the %s refusal into its own error, which the app does not toast', async (reason, kind, until) => {
    const error = await rejection(() =>
      Promise.reject(refused(reason, until === undefined ? {} : { approves_after: until })),
    );

    expect(error).toBeInstanceOf(StepUpRefusedError);
    expect(error).toMatchObject({ kind, approvesAfter: until });
    expect(classifyApiError(error).kind).not.toBe('forbidden');
    expect(getAssertion).not.toHaveBeenCalled();
  });

  it('sends nothing more once the prompt is dismissed', async () => {
    vi.mocked(getAssertion).mockRejectedValue(new DOMException('dismissed', 'NotAllowedError'));
    const send = vi.fn().mockRejectedValue(refused('passkey_required'));

    expect(await rejection(send)).toMatchObject({ kind: 'notConfirmed' });
    expect(send).toHaveBeenCalledTimes(1);
  });

  it('opens no ceremony in a browser without passkeys', async () => {
    vi.mocked(passkeysSupported).mockReturnValue(false);

    expect(await rejection(() => Promise.reject(refused('passkey_required')))).toMatchObject({ kind: 'unsupported' });
    expect(axios.post).not.toHaveBeenCalled();
  });

  it("leaves every other failure as the server's own", async () => {
    const conflict = { response: { status: 409, data: { message: 'Already rotated' } } };

    expect(await rejection(() => Promise.reject(conflict))).toBe(conflict);
    expect(axios.post).not.toHaveBeenCalled();
  });
});
