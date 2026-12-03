// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
//
// ABOUTME: Unit tests for IntervalsIcuLinkModal — the authorization when offered, athlete id + API key entry and link submission
// ABOUTME: Covers the shared dialog it renders through, the eye inside the key field, the authorize-first choice and the coach's key path, the linked account in the reader's language, its offered consents, and error display

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';

vi.mock('../../services/api', () => ({
  providersApi: {
    linkIntervalsIcu: vi.fn(),
  },
  userApi: {
    clearImportTombstone: vi.fn(),
  },
}));

import IntervalsIcuLinkModal from '../IntervalsIcuLinkModal';
import { providersApi, userApi } from '../../services/api';

const mockOnClose = vi.fn();
const mockOnConnected = vi.fn();

function renderModal(isOpen = true, replacesAuthorization = false) {
  return render(
    <IntervalsIcuLinkModal
      isOpen={isOpen}
      onClose={mockOnClose}
      onConnected={mockOnConnected}
      replacesAuthorization={replacesAuthorization}
    />
  );
}

describe('IntervalsIcuLinkModal', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('keeps the show-key eye inside the API key field', () => {
    renderModal();
    // Through the field's own icon slot, pinned over the field's right edge;
    // a hand-placed eye once wrapped onto its own row under it (carnet#1298).
    const eye = screen.getByRole('button', { name: 'Show API key' });
    const slot = eye.parentElement as HTMLElement;
    expect(slot).toHaveClass('absolute', 'inset-y-0', 'right-0');
    expect(slot.parentElement).toHaveClass('relative');
    expect(slot.parentElement).toContainElement(screen.getByLabelText('API Key'));
  });

  it('renders nothing when closed', () => {
    renderModal(false);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  // carnet#1953 F9, F21: the shared dialog, portalled to the body, so a page
  // that renders it inside a spaced wrapper cannot push its overlay down.
  it('renders through the shared dialog, outside the tree that renders it', () => {
    const { container } = render(
      <div className="space-y-6">
        <p>above</p>
        <IntervalsIcuLinkModal isOpen onClose={mockOnClose} onConnected={mockOnConnected} replacesAuthorization={false} />
      </div>,
    );

    const dialog = screen.getByRole('dialog', { name: 'Connect Intervals.icu' });
    expect(container).not.toContainElement(dialog);
    expect(dialog.parentElement).toBe(document.body);
  });

  it('closes on Escape, as every dialog does', async () => {
    const user = userEvent.setup();
    renderModal();
    await user.keyboard('{Escape}');
    expect(mockOnClose).toHaveBeenCalled();
  });

  it('keeps a half-typed key through a stray tap beside the dialog', async () => {
    const user = userEvent.setup();
    renderModal();
    await user.type(screen.getByLabelText('Athlete ID'), 'i123456');
    // The overlay itself: the dialog role sits on it, around the panel.
    await user.click(screen.getByRole('dialog'));

    expect(mockOnClose).not.toHaveBeenCalled();
    expect(screen.getByLabelText('Athlete ID')).toHaveValue('i123456');
  });

  it('says where Intervals.icu shows the athlete id and API key, as one catalogue sentence', () => {
    renderModal();
    // The whole instruction is one key the hosted connect form reads too; it
    // names the section Intervals.icu's Settings page actually shows.
    expect(
      screen.getByText(
        'Find your Athlete ID and API key in Intervals.icu: open Settings and scroll down to Developer Settings, near the bottom of the page.'
      )
    ).toBeInTheDocument();
  });

  it('tells a coach to use their own key, on the email they signed up with', () => {
    renderModal();
    expect(screen.getByText(/your own Athlete ID and API key, not your athlete/)).toBeInTheDocument();
  });

  it('links with trimmed athlete id + api key and fires onConnected', async () => {
    vi.mocked(providersApi.linkIntervalsIcu).mockResolvedValue({
      status: 'connected',
      provider: 'intervals_icu',
      athlete: { id: 'i123456', name: 'Test Athlete' },
    });
    const user = userEvent.setup();
    renderModal();

    await user.type(screen.getByLabelText('Athlete ID'), '  i123456  ');
    await user.type(screen.getByLabelText('API Key'), '  secret-key  ');
    await user.click(screen.getByRole('button', { name: 'Connect' }));

    expect(providersApi.linkIntervalsIcu).toHaveBeenCalledWith({
      athlete_id: 'i123456',
      api_key: 'secret-key',
    });
    expect(await screen.findByRole('status')).toHaveTextContent('Intervals.icu connected as Test Athlete.');
    // onConnected fires after a short success-confirmation delay (1200ms).
    await waitFor(() => expect(mockOnConnected).toHaveBeenCalled(), { timeout: 2500 });
  });

  it('names the linked account by its id when Intervals.icu gives no name, and by neither when it gives none', async () => {
    const user = userEvent.setup();
    vi.mocked(providersApi.linkIntervalsIcu).mockResolvedValueOnce({
      status: 'connected',
      provider: 'intervals_icu',
      athlete: { id: 'i123456', name: '' },
    });
    const { unmount } = renderModal();
    await user.type(screen.getByLabelText('Athlete ID'), 'i123456');
    await user.type(screen.getByLabelText('API Key'), 'secret-key');
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByRole('status')).toHaveTextContent('Intervals.icu connected as i123456.');
    unmount();

    vi.mocked(providersApi.linkIntervalsIcu).mockResolvedValueOnce({ status: 'connected', provider: 'intervals_icu' });
    renderModal();
    await user.type(screen.getByLabelText('Athlete ID'), 'i123456');
    await user.type(screen.getByLabelText('API Key'), 'secret-key');
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByRole('status')).toHaveTextContent(/^Intervals\.icu connected\.$/);
  });

  it('sends the offered consents ticked before it opened with the key (carnet#1953)', async () => {
    vi.mocked(providersApi.linkIntervalsIcu).mockResolvedValue({
      status: 'connected',
      provider: 'intervals_icu',
      athlete: { id: 'i123456', name: 'Test Athlete' },
    });
    const user = userEvent.setup();
    render(
      <IntervalsIcuLinkModal
        isOpen
        onClose={mockOnClose}
        onConnected={mockOnConnected}
        replacesAuthorization={false}
        consents={['garmin']}
      />,
    );

    await user.type(screen.getByLabelText('Athlete ID'), 'i123456');
    await user.type(screen.getByLabelText('API Key'), 'secret-key');
    await user.click(screen.getByRole('button', { name: 'Connect' }));

    expect(providersApi.linkIntervalsIcu).toHaveBeenCalledWith({
      athlete_id: 'i123456',
      api_key: 'secret-key',
      consents: ['garmin'],
    });
  });

  it('shows an error when the server rejects the credentials', async () => {
    vi.mocked(providersApi.linkIntervalsIcu).mockRejectedValue({
      response: { status: 400, data: { message: 'Intervals.icu rejected those credentials' } },
    });
    const user = userEvent.setup();
    renderModal();

    await user.type(screen.getByLabelText('Athlete ID'), 'i123456');
    await user.type(screen.getByLabelText('API Key'), 'bad-key');
    await user.click(screen.getByRole('button', { name: 'Connect' }));

    expect(await screen.findByText('Intervals.icu rejected those credentials')).toBeInTheDocument();
    expect(mockOnConnected).not.toHaveBeenCalled();
  });

  it('keeps the submit button disabled until both fields are filled', async () => {
    const user = userEvent.setup();
    renderModal();
    const submit = screen.getByRole('button', { name: 'Connect' });
    expect(submit).toBeDisabled();
    await user.type(screen.getByLabelText('Athlete ID'), 'i123456');
    expect(submit).toBeDisabled();
    await user.type(screen.getByLabelText('API Key'), 'secret-key');
    expect(submit).toBeEnabled();
  });
});

describe('IntervalsIcuLinkModal — the authorization offered', () => {
  const onAuthorize = vi.fn();

  beforeEach(() => {
    vi.clearAllMocks();
  });

  function renderOffering() {
    return render(
      <IntervalsIcuLinkModal
        isOpen
        onClose={mockOnClose}
        onConnected={mockOnConnected}
        onAuthorize={onAuthorize}
        replacesAuthorization={false}
      />
    );
  }

  it('leads with the authorization, and starting it links nothing itself', async () => {
    const user = userEvent.setup();
    renderOffering();

    expect(screen.getByTestId('intervals-authorize-choice')).toBeInTheDocument();
    expect(screen.queryByLabelText('Athlete ID')).not.toBeInTheDocument();

    await user.click(screen.getByTestId('intervals-authorize'));

    expect(onAuthorize).toHaveBeenCalledTimes(1);
    expect(providersApi.linkIntervalsIcu).not.toHaveBeenCalled();
  });

  it('keeps the coach\'s API-key form one tap away, and back again', async () => {
    vi.mocked(providersApi.linkIntervalsIcu).mockResolvedValue({
      status: 'connected',
      provider: 'intervals_icu',
      athlete: { id: 'i777', name: 'Coach' },
    });
    const user = userEvent.setup();
    renderOffering();

    await user.click(screen.getByTestId('intervals-use-api-key'));
    expect(screen.queryByTestId('intervals-authorize-choice')).not.toBeInTheDocument();
    await user.type(screen.getByLabelText('Athlete ID'), 'i777');
    await user.type(screen.getByLabelText('API Key'), 'coach-key');
    await user.click(screen.getByRole('button', { name: 'Connect' }));

    expect(providersApi.linkIntervalsIcu).toHaveBeenCalledWith({ athlete_id: 'i777', api_key: 'coach-key' });
    expect(onAuthorize).not.toHaveBeenCalled();
  });

  it('returns from the key form to the authorization', async () => {
    const user = userEvent.setup();
    renderOffering();

    await user.click(screen.getByTestId('intervals-use-api-key'));
    await user.click(screen.getByTestId('intervals-back-to-authorize'));

    expect(screen.getByTestId('intervals-authorize-choice')).toBeInTheDocument();
  });

  it('offers no way back to an authorization it was not given', () => {
    renderModal();

    expect(screen.getByLabelText('Athlete ID')).toBeInTheDocument();
    expect(screen.queryByTestId('intervals-back-to-authorize')).not.toBeInTheDocument();
    expect(screen.queryByTestId('intervals-authorize')).not.toBeInTheDocument();
  });

  it('words a tombstoned account, and starting fresh clears it and links the same pair again', async () => {
    vi.mocked(providersApi.linkIntervalsIcu)
      .mockRejectedValueOnce({
        response: {
          status: 409,
          data: {
            code: 'RESOURCE_LOCKED',
            message: 'The data of this provider account was deleted',
            details: {
              error: 'import_tombstoned',
              tombstone_id: 'tomb-9',
              kind: 'provider_account',
              provider: 'intervals_icu',
              deleted_at: '2026-10-20T08:00:00+00:00',
            },
          },
        },
      })
      .mockResolvedValueOnce({
        status: 'connected',
        provider: 'intervals_icu',
        athlete: { id: 'i123456', name: 'Test Athlete' },
      });
    vi.mocked(userApi.clearImportTombstone).mockResolvedValue({ cleared: [], user_status: 'active' });
    const user = userEvent.setup();
    renderModal();

    await user.type(screen.getByLabelText('Athlete ID'), 'i123456');
    await user.type(screen.getByLabelText('API Key'), 'secret-key');
    await user.click(screen.getByRole('button', { name: 'Connect' }));

    expect(
      await screen.findByText(
        'This Intervals.icu account belonged to a Dravr account deleted on Oct 20, 2026. Its data stays deleted until you choose to start fresh with it.'
      )
    ).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Start fresh and connect' }));

    expect(userApi.clearImportTombstone).toHaveBeenCalledWith('tomb-9');
    await waitFor(() => expect(providersApi.linkIntervalsIcu).toHaveBeenCalledTimes(2));
    expect(providersApi.linkIntervalsIcu).toHaveBeenLastCalledWith({ athlete_id: 'i123456', api_key: 'secret-key' });
    await waitFor(() => expect(mockOnConnected).toHaveBeenCalled(), { timeout: 2500 });
  });
});

// carnet#1828: a key linked over an authorized link replaces it, and the
// server revokes the grant at Intervals.icu, so the form says so first.
describe('IntervalsIcuLinkModal — a key over an authorization', () => {
  const REPLACES =
    'Linking a key replaces the authorization you gave Dravr on Intervals.icu, and Dravr revokes it.';

  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('says in the key form that a key replaces the authorization and revokes it', () => {
    renderModal(true, true);

    const note = screen.getByRole('note');
    expect(note).toHaveTextContent(REPLACES);
    expect(note.closest('form')).toContainElement(screen.getByRole('button', { name: 'Connect' }));
  });

  it('says nothing of an authorization when the key replaces none', () => {
    renderModal(true, false);

    expect(screen.getByLabelText('Athlete ID')).toBeInTheDocument();
    expect(screen.queryByTestId('intervals-key-replaces-authorization')).not.toBeInTheDocument();
  });

  it('says nothing of one on a new link, through the choice or its key form', async () => {
    const user = userEvent.setup();
    render(
      <IntervalsIcuLinkModal
        isOpen
        onClose={mockOnClose}
        onConnected={mockOnConnected}
        onAuthorize={vi.fn()}
        replacesAuthorization={false}
      />
    );

    expect(screen.queryByTestId('intervals-key-replaces-authorization')).not.toBeInTheDocument();
    await user.click(screen.getByTestId('intervals-use-api-key'));
    expect(screen.getByLabelText('Athlete ID')).toBeInTheDocument();
    expect(screen.queryByTestId('intervals-key-replaces-authorization')).not.toBeInTheDocument();
  });
});
