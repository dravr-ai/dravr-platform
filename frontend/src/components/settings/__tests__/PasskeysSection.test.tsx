// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for Security's Passkeys group — rows on hold and past it, cancel, the removal proof and each way it fails, the emailed links
// ABOUTME: The user API and navigator.credentials are mocked; every word is read through the catalogue and fails when its key is missing

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { PasskeySummary } from '@pierre/shared-types';
import { ToastProvider } from '../../ui';
import PasskeysSection from '../PasskeysSection';

const listPasskeys = vi.fn();
const requestPasskeyLink = vi.fn();
const cancelPasskey = vi.fn();
const getPasskeyRemovalOptions = vi.fn();
const removePasskey = vi.fn();

const auth = { impersonation: { isImpersonating: false } };

vi.mock('../../../hooks/useAuth', () => ({
  useAuth: () => auth,
}));

vi.mock('../../../services/api', () => ({
  userApi: {
    listPasskeys: (...a: unknown[]) => listPasskeys(...a),
    requestPasskeyLink: (...a: unknown[]) => requestPasskeyLink(...a),
    cancelPasskey: (...a: unknown[]) => cancelPasskey(...a),
    getPasskeyRemovalOptions: (...a: unknown[]) => getPasskeyRemovalOptions(...a),
    removePasskey: (...a: unknown[]) => removePasskey(...a),
  },
}));

const PAST = '2020-01-01T00:00:00+00:00';
const FUTURE = '2999-01-01T00:00:00+00:00';

const ACTIVE: PasskeySummary = {
  id: 'active-1',
  name: 'MacBook',
  created_at: '2026-11-01T10:00:00+00:00',
  last_used_at: '2026-11-20T10:00:00+00:00',
  approves_after: PAST,
};

const HELD: PasskeySummary = {
  id: 'held-1',
  name: 'Pixel',
  created_at: '2026-12-08T10:00:00+00:00',
  last_used_at: null,
  approves_after: FUTURE,
};

/**
 * The catalogue's words for `key`. A key the catalogue does not carry fails
 * the test: `i18n.t` would hand back the key itself, which the page renders
 * too, so a lookup alone would match a raw key on screen.
 */
function word(key: string, options?: Record<string, unknown>): string {
  expect(i18n.exists(key), `catalogue key ${key}`).toBe(true);
  return i18n.t(key, options);
}

/** A rejection shaped as axios hands one on. */
function httpError(status: number, message?: string) {
  return Object.assign(new Error(`HTTP ${status}`), { response: { status, data: message ? { message } : {} } });
}

/** The server's refusal of any passkey write in an admin's support session. */
const SUPPORT_REFUSAL = 'An admin acting as this account cannot leave a credential, grant or consent behind';

const bytes = (...values: number[]) => new Uint8Array(values).buffer;

/** A browser's assertion credential, every binary field a few known bytes. */
const CREDENTIAL = {
  id: 'cred-a',
  rawId: bytes(251, 255),
  type: 'public-key',
  response: {
    authenticatorData: bytes(1, 2, 3),
    clientDataJSON: bytes(123, 125),
    signature: bytes(4, 5),
    userHandle: null,
  },
  getClientExtensionResults: () => ({}),
};

const CHALLENGE = {
  ceremony_id: 'ceremony-1',
  options: {
    publicKey: {
      challenge: 'AAEC',
      allowCredentials: [{ id: '-_8', type: 'public-key' }],
      userVerification: 'required',
    },
  },
};

const credentialsGet = vi.fn();

/** Give the page a browser that runs passkey ceremonies. */
function enableWebAuthn() {
  Object.defineProperty(window, 'PublicKeyCredential', { value: function PublicKeyCredential() {}, configurable: true });
  Object.defineProperty(navigator, 'credentials', { value: { get: credentialsGet }, configurable: true });
}

function disableWebAuthn() {
  Reflect.deleteProperty(window, 'PublicKeyCredential');
  Reflect.deleteProperty(navigator, 'credentials');
}

function renderSection() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const view = render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <PasskeysSection />
      </ToastProvider>
    </QueryClientProvider>,
  );
  return { ...view, queryClient };
}

/** Confirm the open dialog with its confirm button. */
async function confirmDialog(user: ReturnType<typeof userEvent.setup>, label: string) {
  const dialog = await screen.findByRole('dialog');
  await user.click(within(dialog).getByRole('button', { name: label }));
}

describe('PasskeysSection', () => {
  beforeEach(() => {
    for (const mock of [listPasskeys, requestPasskeyLink, cancelPasskey, getPasskeyRemovalOptions, removePasskey, credentialsGet]) {
      mock.mockReset();
    }
    enableWebAuthn();
    auth.impersonation.isImpersonating = false;
  });

  afterEach(() => {
    disableWebAuthn();
  });

  it('renders a held passkey with its hold and Cancel, an active one with Remove', async () => {
    listPasskeys.mockResolvedValue([ACTIVE, HELD]);
    renderSection();

    const active = await screen.findByTestId('passkey-active-1');
    expect(within(active).getByText('MacBook')).toBeInTheDocument();
    expect(active).toHaveAttribute('data-held', 'false');
    expect(within(active).getByTestId('passkey-remove-active-1')).toBeEnabled();
    expect(within(active).queryByTestId('passkey-cancel-active-1')).toBeNull();
    expect(within(active).queryByTestId('passkey-hold-active-1')).toBeNull();

    const held = screen.getByTestId('passkey-held-1');
    expect(held).toHaveAttribute('data-held', 'true');
    expect(within(held).getByTestId('passkey-hold-held-1')).toBeInTheDocument();
    expect(within(held).getByText(word('passkeys.settings.neverUsed'))).toBeInTheDocument();
    expect(within(held).getByTestId('passkey-cancel-held-1')).toBeEnabled();
    expect(within(held).queryByTestId('passkey-remove-held-1')).toBeNull();

    expect(screen.getByTestId('passkey-add')).toBeInTheDocument();
    expect(screen.getByTestId('passkey-replace')).toBeInTheDocument();
    // No label fell through to its catalogue key.
    expect(screen.getByTestId('passkeys').textContent).not.toMatch(/passkeys\.settings\./);
  });

  it('says there is none yet, and offers no Replace', async () => {
    listPasskeys.mockResolvedValue([]);
    renderSection();
    expect(await screen.findByText(word('passkeys.settings.empty'))).toBeInTheDocument();
    expect(screen.getByTestId('passkey-add')).toBeInTheDocument();
    expect(screen.queryByTestId('passkey-replace')).toBeNull();
  });

  it('renders nothing on a server without passkeys', async () => {
    listPasskeys.mockRejectedValue(httpError(503));
    const { queryClient } = renderSection();
    // Asked once, not retried: a 503 here is the server's answer.
    await waitFor(() => expect(queryClient.getQueryState(QUERY_KEYS.user.passkeys())?.status).toBe('error'));
    expect(listPasskeys).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('passkeys')).toBeNull();
    expect(screen.queryByText(word('passkeys.settings.title'))).toBeNull();
    expect(screen.queryByText(word('passkeys.settings.loadFailed'))).toBeNull();
  });

  it('says when the list could not be read', async () => {
    listPasskeys.mockRejectedValue(httpError(400));
    renderSection();
    expect(await screen.findByText(word('passkeys.settings.loadFailed'))).toBeInTheDocument();
  });

  it('cancels a held passkey after asking, then rereads the list', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValueOnce([ACTIVE, HELD]).mockResolvedValue([ACTIVE]);
    cancelPasskey.mockResolvedValue(undefined);
    renderSection();

    await user.click(await screen.findByTestId('passkey-cancel-held-1'));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText(word('passkeys.settings.cancelQ'))).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: word('passkeys.settings.keep') })).toBeInTheDocument();
    await confirmDialog(user, word('passkeys.settings.cancel'));

    expect(cancelPasskey).toHaveBeenCalledWith('held-1');
    expect(getPasskeyRemovalOptions).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByTestId('passkey-held-1')).toBeNull());
    expect(listPasskeys).toHaveBeenCalledTimes(2);
  });

  it('removes an active passkey with the encoded assertion', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValueOnce([ACTIVE]).mockResolvedValue([]);
    getPasskeyRemovalOptions.mockResolvedValue(CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    removePasskey.mockResolvedValue(undefined);
    renderSection();

    await user.click(await screen.findByTestId('passkey-remove-active-1'));
    expect(await screen.findByText(word('passkeys.settings.removeQ'))).toBeInTheDocument();
    await confirmDialog(user, word('passkeys.settings.remove'));

    await waitFor(() => expect(removePasskey).toHaveBeenCalled());
    expect(getPasskeyRemovalOptions).toHaveBeenCalledWith('active-1');
    // The browser got the challenge and the allowed id as bytes, the rest as sent.
    const request = credentialsGet.mock.calls[0][0] as CredentialRequestOptions;
    const publicKey = request.publicKey as PublicKeyCredentialRequestOptions;
    expect(new Uint8Array(publicKey.challenge as ArrayBuffer)).toEqual(new Uint8Array([0, 1, 2]));
    expect(new Uint8Array(publicKey.allowCredentials?.[0].id as ArrayBuffer)).toEqual(new Uint8Array([251, 255]));
    expect(publicKey.userVerification).toBe('required');
    expect(removePasskey).toHaveBeenCalledWith('active-1', 'ceremony-1', {
      id: 'cred-a',
      rawId: '-_8',
      type: 'public-key',
      response: { authenticatorData: 'AQID', clientDataJSON: 'e30', signature: 'BAU', userHandle: null },
      extensions: {},
    });
    await waitFor(() => expect(screen.queryByTestId('passkey-active-1')).toBeNull());
  });

  it('goes on to the removal proof when the hold ended while the page was open', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValueOnce([HELD]).mockResolvedValue([]);
    cancelPasskey.mockRejectedValue(httpError(403));
    getPasskeyRemovalOptions.mockResolvedValue(CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    removePasskey.mockResolvedValue(undefined);
    renderSection();

    await user.click(await screen.findByTestId('passkey-cancel-held-1'));
    await confirmDialog(user, word('passkeys.settings.cancel'));

    await waitFor(() => expect(removePasskey).toHaveBeenCalledWith('held-1', 'ceremony-1', expect.any(Object)));
    expect(cancelPasskey).toHaveBeenCalledWith('held-1');
    expect(getPasskeyRemovalOptions).toHaveBeenCalledWith('held-1');
  });

  it('says a passkey past its hold is needed when the options are refused', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([ACTIVE]);
    getPasskeyRemovalOptions.mockRejectedValue(httpError(403));
    // The server agrees the passkey is past its hold.
    cancelPasskey.mockRejectedValue(httpError(403));
    renderSection();

    await user.click(await screen.findByTestId('passkey-remove-active-1'));
    await confirmDialog(user, word('passkeys.settings.remove'));

    expect(await screen.findByText(word('passkeys.settings.needsActivePasskey'))).toBeInTheDocument();
    expect(cancelPasskey).toHaveBeenCalledTimes(1);
    expect(credentialsGet).not.toHaveBeenCalled();
    expect(removePasskey).not.toHaveBeenCalled();
  });

  it('tries a cancel when no passkey can prove a removal, since the server may still hold it', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValueOnce([ACTIVE]).mockResolvedValue([]);
    getPasskeyRemovalOptions.mockRejectedValue(httpError(403));
    cancelPasskey.mockResolvedValue(undefined);
    renderSection();

    await user.click(await screen.findByTestId('passkey-remove-active-1'));
    await confirmDialog(user, word('passkeys.settings.remove'));

    await waitFor(() => expect(cancelPasskey).toHaveBeenCalledWith('active-1'));
    await waitFor(() => expect(screen.queryByTestId('passkey-active-1')).toBeNull());
    expect(screen.queryByText(word('passkeys.settings.needsActivePasskey'))).toBeNull();
    expect(credentialsGet).not.toHaveBeenCalled();
  });

  it('says the proof did not confirm when its ceremony expired and the passkey is still there', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([ACTIVE]);
    getPasskeyRemovalOptions.mockResolvedValue(CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    removePasskey.mockRejectedValue(httpError(404));
    renderSection();

    await user.click(await screen.findByTestId('passkey-remove-active-1'));
    await confirmDialog(user, word('passkeys.settings.remove'));

    expect(await screen.findByText(word('passkeys.settings.notConfirmed'))).toBeInTheDocument();
    expect(screen.getByTestId('passkey-active-1')).toBeInTheDocument();
  });

  it('says nothing when the proof answers 404 because the passkey is already gone', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValueOnce([ACTIVE]).mockResolvedValue([]);
    getPasskeyRemovalOptions.mockResolvedValue(CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    removePasskey.mockRejectedValue(httpError(404));
    renderSection();

    await user.click(await screen.findByTestId('passkey-remove-active-1'));
    await confirmDialog(user, word('passkeys.settings.remove'));

    await waitFor(() => expect(screen.queryByTestId('passkey-active-1')).toBeNull());
    expect(screen.queryByText(word('passkeys.settings.notConfirmed'))).toBeNull();
    expect(screen.queryByText(word('passkeys.settings.removeFailed'))).toBeNull();
  });

  it('shows the server refusal in a support session, without going on to the proof', async () => {
    auth.impersonation.isImpersonating = true;
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([HELD]);
    cancelPasskey.mockRejectedValue(httpError(403, SUPPORT_REFUSAL));
    renderSection();

    await user.click(await screen.findByTestId('passkey-cancel-held-1'));
    await confirmDialog(user, word('passkeys.settings.cancel'));

    expect(await screen.findByText(SUPPORT_REFUSAL)).toBeInTheDocument();
    expect(getPasskeyRemovalOptions).not.toHaveBeenCalled();
    expect(screen.queryByText(word('passkeys.settings.needsActivePasskey'))).toBeNull();
  });

  it('shows the server refusal of a removal in a support session, without trying a cancel', async () => {
    auth.impersonation.isImpersonating = true;
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([ACTIVE]);
    getPasskeyRemovalOptions.mockRejectedValue(httpError(403, SUPPORT_REFUSAL));
    renderSection();

    await user.click(await screen.findByTestId('passkey-remove-active-1'));
    await confirmDialog(user, word('passkeys.settings.remove'));

    expect(await screen.findByText(SUPPORT_REFUSAL)).toBeInTheDocument();
    expect(cancelPasskey).not.toHaveBeenCalled();
    expect(credentialsGet).not.toHaveBeenCalled();
  });

  it('says the passkey did not confirm when the prompt is dismissed', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([ACTIVE]);
    getPasskeyRemovalOptions.mockResolvedValue(CHALLENGE);
    credentialsGet.mockRejectedValue(new DOMException('dismissed', 'NotAllowedError'));
    renderSection();

    await user.click(await screen.findByTestId('passkey-remove-active-1'));
    await confirmDialog(user, word('passkeys.settings.remove'));

    expect(await screen.findByText(word('passkeys.settings.notConfirmed'))).toBeInTheDocument();
    expect(removePasskey).not.toHaveBeenCalled();
  });

  it('says the passkey did not confirm when the server refuses the proof', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([ACTIVE]);
    getPasskeyRemovalOptions.mockResolvedValue(CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    removePasskey.mockRejectedValue(httpError(403));
    renderSection();

    await user.click(await screen.findByTestId('passkey-remove-active-1'));
    await confirmDialog(user, word('passkeys.settings.remove'));

    expect(await screen.findByText(word('passkeys.settings.notConfirmed'))).toBeInTheDocument();
  });

  it('turns Remove off and says why in a browser without passkeys', async () => {
    disableWebAuthn();
    listPasskeys.mockResolvedValue([ACTIVE, HELD]);
    renderSection();

    const remove = await screen.findByTestId('passkey-remove-active-1');
    expect(remove).toBeDisabled();
    expect(screen.getByTestId('passkeys-unsupported')).toHaveTextContent(word('passkeys.settings.unsupported'));
    // A cancel needs no ceremony.
    expect(screen.getByTestId('passkey-cancel-held-1')).toBeEnabled();
  });

  it('asks for an enrolment link and says it was sent', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([]);
    requestPasskeyLink.mockResolvedValue({ status: 'sent', purpose: 'enrol' });
    renderSection();

    await user.click(await screen.findByTestId('passkey-add'));
    expect(requestPasskeyLink).toHaveBeenCalledWith('enrol');
    expect(await screen.findByTestId('passkey-link-sent')).toHaveTextContent(word('passkeys.settings.linkSent'));
  });

  it('asks before emailing a recovery link', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([ACTIVE]);
    requestPasskeyLink.mockResolvedValue({ status: 'sent', purpose: 'recover' });
    renderSection();

    await user.click(await screen.findByTestId('passkey-replace'));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText(word('passkeys.settings.replaceQ'))).toBeInTheDocument();
    expect(requestPasskeyLink).not.toHaveBeenCalled();
    await confirmDialog(user, word('passkeys.settings.replaceAction'));

    expect(requestPasskeyLink).toHaveBeenCalledWith('recover');
    expect(await screen.findByTestId('passkey-link-sent')).toBeInTheDocument();
  });

  it('says too many links were asked for on a 429', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([]);
    requestPasskeyLink.mockRejectedValue(httpError(429));
    renderSection();

    await user.click(await screen.findByTestId('passkey-add'));
    expect(await screen.findByText(word('passkeys.settings.rateLimited'))).toBeInTheDocument();
    expect(screen.queryByTestId('passkey-link-sent')).toBeNull();
  });
});
