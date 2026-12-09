// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the accept screen an account owing the Terms and Privacy acceptance sees (carnet#1081)
// ABOUTME: Which intro it reads, the box that holds the button, the one write it sends, and what the session holds after

import { describe, it, expect, beforeEach, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

vi.mock('../../services/api', () => ({
  authApi: { getSession: vi.fn() },
  userApi: { acceptLegal: vi.fn() },
}))

vi.mock('../../hooks/useAuth', () => ({
  useAuth: vi.fn(),
}))

// The privacy pane's own export and deletion, pinned in their own suites.
vi.mock('../DataExportSection', () => ({
  default: () => <div data-testid="data-export-section" />,
}))
vi.mock('../AccountDeletionSection', () => ({
  default: () => <div data-testid="account-deletion-section" />,
}))

import LegalAcceptanceGate from '../LegalAcceptanceGate'
import { authApi, userApi } from '../../services/api'
import { useAuth } from '../../hooks/useAuth'
import {
  ACCEPTED_CURRENT,
  ACCEPTED_OLDER,
  LEGAL_ACCEPTANCE_EN,
  LEGAL_REQUIREMENT,
  NEVER_ACCEPTED,
} from '../../test/legalFixtures'

const updateUser = vi.fn()
const logout = vi.fn()

describe('LegalAcceptanceGate', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.mocked(useAuth).mockReturnValue({ updateUser, logout } as unknown as ReturnType<typeof useAuth>)
  })

  it('asks a first-time account with the first-time intro', () => {
    render(<LegalAcceptanceGate status={NEVER_ACCEPTED} />)

    expect(screen.getByRole('heading', { name: 'Before you continue' })).toBeInTheDocument()
    expect(screen.getByTestId('legal-gate-intro')).toHaveTextContent(
      'To use Dravr, read its Terms and Privacy Policy and agree to them.',
    )
    expect(screen.getByRole('link', { name: 'Terms' })).toHaveAttribute('href', LEGAL_REQUIREMENT.terms_url)
    expect(screen.getByRole('link', { name: 'Privacy Policy' })).toHaveAttribute('href', LEGAL_REQUIREMENT.privacy_url)
  })

  it('tells an account that accepted older versions that they changed', () => {
    render(<LegalAcceptanceGate status={ACCEPTED_OLDER} />)

    expect(screen.getByTestId('legal-gate-intro')).toHaveTextContent(
      "Dravr's Terms or Privacy Policy have changed. Read them and agree to keep using Dravr.",
    )
  })

  it('holds the button, saying why, until the box is ticked', async () => {
    render(<LegalAcceptanceGate status={NEVER_ACCEPTED} />)

    const button = screen.getByRole('button', { name: 'Agree and continue' })
    expect(button).toBeDisabled()
    expect(button).toHaveAccessibleDescription('Tick the box to continue.')

    await userEvent.setup().click(screen.getByTestId('legal-acceptance-box'))

    expect(button).toBeEnabled()
    expect(screen.queryByText('Tick the box to continue.')).toBeNull()
  })

  it('records the acceptance from the web and puts the answered status in the session', async () => {
    vi.mocked(userApi.acceptLegal).mockResolvedValue(ACCEPTED_CURRENT)
    render(<LegalAcceptanceGate status={NEVER_ACCEPTED} />)
    const user = userEvent.setup()

    await user.click(screen.getByTestId('legal-acceptance-box'))
    await user.click(screen.getByRole('button', { name: 'Agree and continue' }))

    await waitFor(() => expect(updateUser).toHaveBeenCalledWith({ legal: ACCEPTED_CURRENT }))
    expect(userApi.acceptLegal).toHaveBeenCalledWith(LEGAL_ACCEPTANCE_EN, 'web')
  })

  it('says the agreement was not saved and keeps the screen when the write fails', async () => {
    vi.mocked(userApi.acceptLegal).mockRejectedValue({ response: { status: 500 } })
    render(<LegalAcceptanceGate status={NEVER_ACCEPTED} />)
    const user = userEvent.setup()

    await user.click(screen.getByTestId('legal-acceptance-box'))
    await user.click(screen.getByRole('button', { name: 'Agree and continue' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('Your agreement could not be saved. Try again.')
    expect(updateUser).not.toHaveBeenCalled()
    expect(authApi.getSession).not.toHaveBeenCalled()
    expect(screen.getByTestId('legal-acceptance-box')).toBeChecked()
  })

  it('re-reads the session and asks again when the versions moved', async () => {
    vi.mocked(userApi.acceptLegal).mockRejectedValue({
      response: { status: 400, data: { details: { action: 'accept_legal_terms', required: LEGAL_REQUIREMENT } } },
    })
    vi.mocked(authApi.getSession).mockResolvedValue({
      user: { legal: ACCEPTED_OLDER },
    } as Awaited<ReturnType<typeof authApi.getSession>>)
    render(<LegalAcceptanceGate status={NEVER_ACCEPTED} />)
    const user = userEvent.setup()

    await user.click(screen.getByTestId('legal-acceptance-box'))
    await user.click(screen.getByRole('button', { name: 'Agree and continue' }))

    await waitFor(() => expect(updateUser).toHaveBeenCalledWith({ legal: ACCEPTED_OLDER }))
    expect(screen.getByTestId('legal-acceptance-box')).not.toBeChecked()
    expect(screen.getByRole('alert')).toHaveTextContent('Your agreement could not be saved. Try again.')
  })

  it('lets a person who does not agree sign out', async () => {
    render(<LegalAcceptanceGate status={NEVER_ACCEPTED} />)

    await userEvent.setup().click(screen.getByRole('button', { name: 'Sign Out' }))

    expect(logout).toHaveBeenCalledTimes(1)
  })

  it('lets a person who does not agree download their data or delete their account', () => {
    render(<LegalAcceptanceGate status={NEVER_ACCEPTED} />)

    const wayOut = screen.getByTestId('legal-gate-way-out')
    expect(wayOut).toContainElement(screen.getByTestId('data-export-section'))
    expect(wayOut).toContainElement(screen.getByTestId('account-deletion-section'))
  })

  it('offers a Pending account sign-out alone, since its state refuses export and deletion', () => {
    vi.mocked(useAuth).mockReturnValue({
      updateUser,
      logout,
      user: { user_status: 'pending' },
    } as unknown as ReturnType<typeof useAuth>)
    render(<LegalAcceptanceGate status={NEVER_ACCEPTED} />)

    expect(screen.queryByTestId('legal-gate-way-out')).toBeNull()
    expect(screen.getByRole('button', { name: 'Sign Out' })).toBeInTheDocument()
  })
})
