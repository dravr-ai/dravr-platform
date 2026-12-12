// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for Connected apps' asks waiting for approval — the list, the server's wording as text, unticking, and each way an answer ends
// ABOUTME: The step-ups and user APIs and navigator.credentials are mocked; every word is read through the catalogue and fails when its key is missing

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { PasskeySummary, PendingStepUp, StepUpApprovalChallenge } from '@pierre/shared-types';
import { ToastProvider } from '../../ui';
import StepUpRequestsSection from '../StepUpRequestsSection';

const list = vi.fn();
const approvalOptions = vi.fn();
const approve = vi.fn();
const decline = vi.fn();
const listPasskeys = vi.fn();

vi.mock('../../../services/api/stepUps', () => ({
  stepUpsApi: {
    list: (...a: unknown[]) => list(...a),
    approvalOptions: (...a: unknown[]) => approvalOptions(...a),
    approve: (...a: unknown[]) => approve(...a),
    decline: (...a: unknown[]) => decline(...a),
  },
}));

vi.mock('../../../services/api', () => ({
  userApi: {
    listPasskeys: (...a: unknown[]) => listPasskeys(...a),
  },
}));

const ACTIVE: PasskeySummary = {
  id: 'active-1',
  name: 'MacBook',
  created_at: '2026-11-01T10:00:00+00:00',
  last_used_at: null,
  approves_after: '2020-01-01T00:00:00+00:00',
};

const HELD: PasskeySummary = {
  id: 'held-1',
  name: 'Pixel',
  created_at: '2026-12-10T10:00:00+00:00',
  last_used_at: null,
  approves_after: '2999-01-01T00:00:00+00:00',
};

const READ: PendingStepUp = {
  id: 'ask-read',
  client_id: 'client-smith',
  client_name: 'Smith & Co',
  client_host: 'smith.example',
  kind: 'one_off_read',
  streams: ['labs.summary', 'body.summary'],
  tool_name: 'get_health_records',
  expires_at: '2999-01-01T00:15:00+00:00',
};

const WRITE: PendingStepUp = {
  id: 'ask-write',
  client_id: 'client-recovery',
  client_name: null,
  client_host: null,
  kind: 'agent_write',
  streams: ['health.vault.recovery.daily.summary'],
  tool_name: 'propose_health_records',
  expires_at: '2999-01-01T00:15:00+00:00',
};

/** A server line with markup in it: it must show as typed, never as HTML. */
const MARKUP_LINE = 'Smith & Co asks to read <b>your lab results</b> once.';

const READ_CHALLENGE: StepUpApprovalChallenge = {
  ceremony_id: 'ceremony-1',
  options: { publicKey: { challenge: 'AAEC', allowCredentials: [{ id: '-_8', type: 'public-key' }] } },
  lines: [MARKUP_LINE, 'You can revoke this at any time.'],
  streams: ['labs.summary', 'body.summary'],
  allow_label: 'Allow once',
  deny_label: 'Do not allow',
};

const WRITE_CHALLENGE: StepUpApprovalChallenge = {
  ...READ_CHALLENGE,
  ceremony_id: 'ceremony-2',
  lines: ['client-recovery asks to propose recovery records for you to review.'],
  streams: ['health.vault.recovery.daily.summary'],
};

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

const ASSERTION = {
  id: 'cred-a',
  rawId: '-_8',
  type: 'public-key',
  response: { authenticatorData: 'AQID', clientDataJSON: 'e30', signature: 'BAU', userHandle: null },
  extensions: {},
};

const credentialsGet = vi.fn();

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
function httpError(status: number, data: Record<string, unknown> = {}) {
  return Object.assign(new Error(`HTTP ${status}`), { response: { status, data } });
}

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
        <StepUpRequestsSection />
      </ToastProvider>
    </QueryClientProvider>,
  );
  return { ...view, queryClient };
}

/** Open the review of `ask` and return its dialog. */
async function openReview(user: ReturnType<typeof userEvent.setup>, ask: PendingStepUp) {
  await user.click(await screen.findByTestId(`step-up-review-${ask.id}`));
  return screen.findByRole('dialog');
}

describe('StepUpRequestsSection', () => {
  beforeEach(() => {
    for (const mock of [list, approvalOptions, approve, decline, listPasskeys, credentialsGet]) {
      mock.mockReset();
    }
    listPasskeys.mockResolvedValue([ACTIVE]);
    enableWebAuthn();
  });

  afterEach(() => {
    disableWebAuthn();
  });

  it('lists each ask with its app, what it wants, the tool and its expiry', async () => {
    list.mockResolvedValue([READ, WRITE]);
    renderSection();

    const read = await screen.findByTestId('step-up-ask-read');
    expect(screen.getByText(word('stepUps.title'))).toBeInTheDocument();
    // A client name is text: the & shows as typed.
    expect(within(read).getByText('Smith & Co')).toBeInTheDocument();
    expect(within(read).getByText('smith.example')).toBeInTheDocument();
    expect(within(read).getByText(word('stepUps.readKind'))).toBeInTheDocument();
    expect(within(read).getByText(word('stepUps.askedWith', { tool: 'get_health_records' }))).toBeInTheDocument();
    expect(within(read).getByTestId('step-up-review-ask-read')).toHaveTextContent(word('stepUps.review'));
    expect(within(read).getByTestId('step-up-review-ask-read')).toHaveAccessibleDescription('Smith & Co');

    const write = screen.getByTestId('step-up-ask-write');
    // An app with no registered name goes by its client id.
    expect(within(write).getByText('client-recovery')).toBeInTheDocument();
    expect(within(write).getByText(word('stepUps.writeKind'))).toBeInTheDocument();
    // An active passkey: no line about passkeys.
    expect(screen.queryByTestId('step-ups-passkey')).toBeNull();
    expect(screen.getByTestId('step-ups').textContent).not.toMatch(/stepUps\./);
  });

  it('renders nothing when no ask waits', async () => {
    list.mockResolvedValue([]);
    const { queryClient } = renderSection();
    await waitFor(() => expect(queryClient.getQueryState(QUERY_KEYS.oauth.stepUps())?.status).toBe('success'));
    expect(screen.queryByTestId('step-ups')).toBeNull();
  });

  it('renders nothing on a server without passkeys, asked once', async () => {
    list.mockRejectedValue(httpError(503));
    const { queryClient } = renderSection();
    await waitFor(() => expect(queryClient.getQueryState(QUERY_KEYS.oauth.stepUps())?.status).toBe('error'));
    expect(list).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('step-ups')).toBeNull();
  });

  it('renders nothing when the list cannot be read', async () => {
    list.mockRejectedValue(httpError(400));
    const { queryClient } = renderSection();
    await waitFor(() => expect(queryClient.getQueryState(QUERY_KEYS.oauth.stepUps())?.status).toBe('error'));
    expect(screen.queryByTestId('step-ups')).toBeNull();
  });

  it("shows the server's lines as text and its labels on the buttons, a box per read stream", async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([READ]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    renderSection();

    const dialog = await openReview(user, READ);
    expect(approvalOptions).toHaveBeenCalledWith('ask-read');
    const lines = within(dialog).getAllByTestId('step-up-line');
    expect(lines.map((line) => line.textContent)).toEqual(READ_CHALLENGE.lines);
    // The markup is characters on screen, not an element.
    expect(lines[0].querySelector('b')).toBeNull();
    expect(within(dialog).getByTestId('step-up-allow')).toHaveTextContent('Allow once');
    expect(within(dialog).getByTestId('step-up-deny')).toHaveTextContent('Do not allow');
    expect(within(dialog).getByTestId('step-up-stream-labs.summary')).toBeChecked();
    expect(within(dialog).getByTestId('step-up-stream-body.summary')).toBeChecked();
    expect(credentialsGet).not.toHaveBeenCalled();
  });

  it('approves the streams left ticked with the encoded assertion, then rereads', async () => {
    const user = userEvent.setup();
    list.mockResolvedValueOnce([READ]).mockResolvedValue([]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    approve.mockResolvedValue(undefined);
    renderSection();

    const dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-stream-body.summary'));
    expect(within(dialog).getByTestId('step-up-stream-body.summary')).not.toBeChecked();
    await user.click(within(dialog).getByTestId('step-up-allow'));

    await waitFor(() => expect(approve).toHaveBeenCalled());
    expect(approve).toHaveBeenCalledWith('ask-read', 'ceremony-1', ASSERTION, ['labs.summary']);
    const request = credentialsGet.mock.calls[0][0] as CredentialRequestOptions;
    const publicKey = request.publicKey as PublicKeyCredentialRequestOptions;
    expect(new Uint8Array(publicKey.challenge as ArrayBuffer)).toEqual(new Uint8Array([0, 1, 2]));
    expect(await screen.findByText(word('stepUps.approved', { name: 'Smith & Co' }))).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByTestId('step-ups')).toBeNull());
    expect(screen.queryByRole('dialog')).toBeNull();
    // Passkeys were read before and after: the approval moved a last use.
    expect(listPasskeys.mock.calls.length).toBeGreaterThanOrEqual(2);
  });

  it('turns Allow off when every read stream is unticked', async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([READ]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    renderSection();

    const dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-stream-labs.summary'));
    await user.click(within(dialog).getByTestId('step-up-stream-body.summary'));
    expect(within(dialog).getByTestId('step-up-allow')).toBeDisabled();
  });

  it('approves a write whole, offering no box and sending no streams', async () => {
    const user = userEvent.setup();
    list.mockResolvedValueOnce([WRITE]).mockResolvedValue([]);
    approvalOptions.mockResolvedValue(WRITE_CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    approve.mockResolvedValue(undefined);
    renderSection();

    const dialog = await openReview(user, WRITE);
    expect(within(dialog).queryByTestId('step-up-streams')).toBeNull();
    await user.click(within(dialog).getByTestId('step-up-allow'));

    await waitFor(() => expect(approve).toHaveBeenCalledWith('ask-write', 'ceremony-2', ASSERTION, undefined));
    expect(await screen.findByText(word('stepUps.approved', { name: 'client-recovery' }))).toBeInTheDocument();
  });

  it('declines without a passkey', async () => {
    const user = userEvent.setup();
    list.mockResolvedValueOnce([READ]).mockResolvedValue([]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    decline.mockResolvedValue(undefined);
    renderSection();

    const dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-deny'));

    await waitFor(() => expect(decline).toHaveBeenCalledWith('ask-read'));
    expect(credentialsGet).not.toHaveBeenCalled();
    expect(approve).not.toHaveBeenCalled();
    expect(await screen.findByText(word('stepUps.declined'))).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByTestId('step-ups')).toBeNull());
  });

  it('says an ask is gone when its review answers 404', async () => {
    const user = userEvent.setup();
    list.mockResolvedValueOnce([READ]).mockResolvedValue([]);
    approvalOptions.mockRejectedValue(httpError(404));
    renderSection();

    await user.click(await screen.findByTestId('step-up-review-ask-read'));
    expect(await screen.findByText(word('stepUps.gone'))).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('says a passkey is needed when the athlete has none, before and on a refused review', async () => {
    const user = userEvent.setup();
    listPasskeys.mockResolvedValue([]);
    list.mockResolvedValue([READ]);
    approvalOptions.mockRejectedValue(httpError(403));
    renderSection();

    expect(await screen.findByTestId('step-ups-passkey')).toHaveTextContent(word('stepUps.noPasskey'));
    await user.click(screen.getByTestId('step-up-review-ask-read'));
    await waitFor(() => expect(screen.getAllByText(word('stepUps.noPasskey'))).toHaveLength(2));
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('says when a held passkey can approve', async () => {
    listPasskeys.mockResolvedValue([HELD]);
    list.mockResolvedValue([READ]);
    renderSection();

    const line = await screen.findByTestId('step-ups-passkey');
    const worded = word('stepUps.held', { time: 'TIME' });
    expect(line).toHaveTextContent(worded.split('TIME')[0].trim());
    expect(line).not.toHaveTextContent(word('stepUps.noPasskey'));
  });

  it('says the account cannot approve when the review is refused for it', async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([READ]);
    approvalOptions.mockRejectedValue(httpError(403, { code: 'AccountSuspended' }));
    renderSection();

    await user.click(await screen.findByTestId('step-up-review-ask-read'));
    expect(await screen.findByText(word('stepUps.accountBlocked'))).toBeInTheDocument();
  });

  it('says the passkey did not confirm when the prompt is turned down, and nothing is sent', async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([READ]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    credentialsGet.mockRejectedValue(new DOMException('dismissed', 'NotAllowedError'));
    renderSection();

    const dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-allow'));
    expect(await screen.findByText(word('stepUps.notConfirmed'))).toBeInTheDocument();
    expect(approve).not.toHaveBeenCalled();
    expect(screen.getByTestId('step-up-ask-read')).toBeInTheDocument();
  });

  it('says the passkey did not confirm when the server refuses the assertion', async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([READ]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    approve.mockRejectedValue(httpError(403, { details: { reason: 'passkey_not_confirmed' } }));
    renderSection();

    const dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-allow'));
    expect(await screen.findByText(word('stepUps.notConfirmed'))).toBeInTheDocument();
  });

  it('shows any other refused approval as the server words it, never as a passkey to retry', async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([READ]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    approve.mockRejectedValue(
      httpError(403, { message: "this app's connection no longer allows what this request asks" }),
    );
    renderSection();

    const dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-allow'));
    expect(await screen.findByText(word('stepUps.failed'))).toBeInTheDocument();
    expect(screen.queryByText(word('stepUps.notConfirmed'))).toBeNull();
  });

  it('says the ceremony lapsed as not confirmed while the ask still waits, and gone once it left', async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([READ]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    approve.mockRejectedValue(httpError(404));
    renderSection();

    let dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-allow'));
    expect(await screen.findByText(word('stepUps.notConfirmed'))).toBeInTheDocument();

    // The row stays from the last read; the server has since dropped the ask.
    list.mockResolvedValue([]);
    dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-allow'));
    expect(await screen.findByText(word('stepUps.gone'))).toBeInTheDocument();
  });

  it('says the request changed when the server rebuilt other terms', async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([READ]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    approve.mockRejectedValue(httpError(409));
    renderSection();

    const dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-allow'));
    expect(await screen.findByText(word('stepUps.changed'))).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('says it did not work, with the server detail, on any other failure', async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([READ]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    credentialsGet.mockResolvedValue(CREDENTIAL);
    approve.mockRejectedValue(httpError(422, { message: 'The approval body is malformed' }));
    renderSection();

    const dialog = await openReview(user, READ);
    await user.click(within(dialog).getByTestId('step-up-allow'));
    expect(await screen.findByText(word('stepUps.failed'))).toBeInTheDocument();
  });

  it('turns Allow off in a browser without passkeys, and still declines', async () => {
    disableWebAuthn();
    const user = userEvent.setup();
    list.mockResolvedValueOnce([READ]).mockResolvedValue([]);
    approvalOptions.mockResolvedValue(READ_CHALLENGE);
    decline.mockResolvedValue(undefined);
    renderSection();

    const dialog = await openReview(user, READ);
    const allow = within(dialog).getByTestId('step-up-allow');
    expect(allow).toBeDisabled();
    expect(allow).toHaveAccessibleDescription(word('stepUps.unsupported'));
    await user.click(within(dialog).getByTestId('step-up-deny'));
    await waitFor(() => expect(decline).toHaveBeenCalledWith('ask-read'));
  });
});
