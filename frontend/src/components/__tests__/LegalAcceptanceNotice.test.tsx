// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the notice an account sees during a Terms and Privacy bump's notice: asked, not refused (carnet#1081)
// ABOUTME: The day it takes effect, the acceptance it records like the accept screen, and a dismissal that lasts the browser session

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

import LegalAcceptanceNotice from '../LegalAcceptanceNotice'
import { userApi } from '../../services/api'
import { useAuth } from '../../hooks/useAuth'
import { ACCEPTED_CURRENT, IN_NOTICE, LEGAL_ACCEPTANCE_EN } from '../../test/legalFixtures'
import { LEGAL_NOTICE_DISMISSED_KEY } from '../../utils/legalAcceptance'

const updateUser = vi.fn()

describe('LegalAcceptanceNotice', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    sessionStorage.clear()
    vi.mocked(useAuth).mockReturnValue({ updateUser } as unknown as ReturnType<typeof useAuth>)
  })

  it('names the day the new versions take effect, in the app language', () => {
    render(<LegalAcceptanceNotice status={IN_NOTICE} />)

    expect(screen.getByTestId('legal-notice-text')).toHaveTextContent(
      'The updated Terms and Privacy Policy take effect on December 8, 2026. Accept them to keep using Dravr after that date.',
    )
  })

  it('records the acceptance from the web, as the accept screen does', async () => {
    vi.mocked(userApi.acceptLegal).mockResolvedValue(ACCEPTED_CURRENT)
    render(<LegalAcceptanceNotice status={IN_NOTICE} />)
    const user = userEvent.setup()

    const button = screen.getByRole('button', { name: 'Agree and continue' })
    expect(button).toBeDisabled()
    await user.click(screen.getByTestId('legal-acceptance-box'))
    await user.click(button)

    await waitFor(() => expect(updateUser).toHaveBeenCalledWith({ legal: ACCEPTED_CURRENT }))
    expect(userApi.acceptLegal).toHaveBeenCalledWith(LEGAL_ACCEPTANCE_EN, 'web')
  })

  it('stays dismissed for the browser session once dismissed', async () => {
    const { unmount } = render(<LegalAcceptanceNotice status={IN_NOTICE} />)

    await userEvent.setup().click(screen.getByRole('button', { name: 'Dismiss' }))

    expect(screen.queryByTestId('legal-notice')).toBeNull()
    expect(sessionStorage.getItem(LEGAL_NOTICE_DISMISSED_KEY)).not.toBeNull()
    unmount()
    render(<LegalAcceptanceNotice status={IN_NOTICE} />)
    expect(screen.queryByTestId('legal-notice')).toBeNull()
    expect(userApi.acceptLegal).not.toHaveBeenCalled()
  })

  it('asks again for versions other than the ones dismissed', () => {
    sessionStorage.setItem(LEGAL_NOTICE_DISMISSED_KEY, '2026-01-01/2026-01-01')

    render(<LegalAcceptanceNotice status={IN_NOTICE} />)

    expect(screen.getByTestId('legal-notice')).toBeInTheDocument()
  })
})
