// ABOUTME: Tests the Sign-up block of AdminSettings: the kill switch, the daily ceiling, activate-on-verified-email
// ABOUTME: Asserts each control sends only the field it changes, the count and its window render, and the reset confirms first
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, vi, beforeEach } from 'vitest'
import { render, screen, fireEvent, waitFor } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import AdminSettings from '../AdminSettings'
import type { SignupSetting } from '../../services/api/admin'

vi.mock('../../services/api', () => ({
  adminApi: {
    getAutoApprovalSetting: vi.fn(() =>
      Promise.resolve({ enabled: false, description: 'Auto-approval', overridden_by_env: false }),
    ),
    updateAutoApprovalSetting: vi.fn(),
    getSignupSetting: vi.fn(),
    updateSignupSetting: vi.fn(),
    resetSignupCount: vi.fn(),
    updateConfig: vi.fn(),
  },
}))

vi.mock('../../hooks/useAuth', () => ({
  useAuth: () => ({ user: { tenant_id: null } }),
}))

vi.mock('../../hooks/useGroups', () => ({
  useGroupPermissions: () => ({ policy: 'admins_only', isLoading: false }),
}))

vi.mock('../FeatureFlagsPanel', () => ({
  default: () => <div data-testid="feature-flags-panel" />,
}))

const { adminApi } = await import('../../services/api')

const OPEN: SignupSetting = {
  open: true,
  daily_limit: 50,
  hourly_limit: 5,
  activate_on_verified_email: false,
  activation_needs_human_check: false,
  counted: 12,
  counted_last_hour: 2,
  counted_since: '2026-10-22T08:30:00Z',
  turnstile_configured: true,
  description: 'Who may create an account, and how many per day.',
}

function renderSettings() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(
    <QueryClientProvider client={queryClient}>
      <AdminSettings />
    </QueryClientProvider>,
  )
}

describe('AdminSettings sign-up guards', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.mocked(adminApi.getSignupSetting).mockResolvedValue(OPEN)
  })

  it('renders the figures the server reports', async () => {
    renderSettings()

    expect(await screen.findByTestId('signup-counted')).toHaveTextContent('12 / 50')
    expect(screen.getByTestId('signup-counted-since')).toHaveTextContent(/^counted since .*2026/)
    expect(screen.getByTestId('signup-counted-last-hour')).toHaveTextContent('2 / 5')
    expect(screen.getByTestId('signup-turnstile-configured')).toHaveTextContent('Yes')
    expect(screen.queryByTestId('signup-activation-needs-check')).not.toBeInTheDocument()
    expect(screen.getByText(OPEN.description)).toBeInTheDocument()
    expect(screen.getByRole('switch', { name: 'Sign-up open' })).toHaveAttribute('aria-checked', 'true')
  })

  it('pauses sign-up with the kill switch, sending only `open`', async () => {
    vi.mocked(adminApi.updateSignupSetting).mockResolvedValue({ ...OPEN, open: false })
    renderSettings()

    fireEvent.click(await screen.findByRole('switch', { name: 'Sign-up open' }))

    await waitFor(() => expect(adminApi.updateSignupSetting).toHaveBeenCalledWith({ open: false }))
    await waitFor(() =>
      expect(screen.getByRole('switch', { name: 'Sign-up open' })).toHaveAttribute('aria-checked', 'false'),
    )
  })

  it('flips activate-on-verified-email, sending only that field', async () => {
    vi.mocked(adminApi.updateSignupSetting).mockResolvedValue({ ...OPEN, activate_on_verified_email: true })
    renderSettings()

    fireEvent.click(await screen.findByRole('switch', { name: 'Activate on verified email' }))

    await waitFor(() =>
      expect(adminApi.updateSignupSetting).toHaveBeenCalledWith({ activate_on_verified_email: true }),
    )
  })

  it('offers the activation only once the bot check is configured', async () => {
    vi.mocked(adminApi.getSignupSetting).mockResolvedValue({ ...OPEN, turnstile_configured: false })
    renderSettings()

    expect(await screen.findByTestId('signup-activation-needs-check')).toHaveTextContent(
      'Needs the bot check to be configured first.',
    )
    expect(screen.getByRole('switch', { name: 'Activate on verified email' })).toBeDisabled()
  })

  it('says an activation that waits for the bot check is off', async () => {
    vi.mocked(adminApi.getSignupSetting).mockResolvedValue({
      ...OPEN,
      turnstile_configured: false,
      activation_needs_human_check: true,
    })
    renderSettings()

    expect(await screen.findByTestId('signup-activation-needs-check')).toHaveTextContent(
      'Set, but off until the bot check is configured',
    )
  })

  it('saves a new hourly ceiling, sending only that field', async () => {
    vi.mocked(adminApi.updateSignupSetting).mockResolvedValue({ ...OPEN, hourly_limit: 8 })
    renderSettings()

    fireEvent.change(await screen.findByLabelText('Hourly sign-up limit'), { target: { value: '8' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save hourly limit' }))

    await waitFor(() => expect(adminApi.updateSignupSetting).toHaveBeenCalledWith({ hourly_limit: 8 }))
    await waitFor(() => expect(screen.getByTestId('signup-counted-last-hour')).toHaveTextContent('2 / 8'))
  })

  it('saves a new daily ceiling, 0 meaning none, and refuses a value that is not a whole number', async () => {
    vi.mocked(adminApi.updateSignupSetting).mockResolvedValue({ ...OPEN, daily_limit: 0 })
    renderSettings()

    const input = await screen.findByLabelText('Daily sign-up limit')
    const save = screen.getByRole('button', { name: 'Save limit' })
    expect(save).toBeDisabled()

    fireEvent.change(input, { target: { value: '-3' } })
    expect(save).toBeDisabled()
    expect(screen.getByText('Enter a whole number, 0 or more.')).toBeInTheDocument()

    fireEvent.change(input, { target: { value: '0' } })
    expect(save).toBeEnabled()
    fireEvent.click(save)

    await waitFor(() => expect(adminApi.updateSignupSetting).toHaveBeenCalledWith({ daily_limit: 0 }))
    // With no ceiling the count stands alone.
    await waitFor(() => expect(screen.getByTestId('signup-counted')).toHaveTextContent(/^12$/))
  })

  it('resets the count only once the dialog confirms it, and shows the new window', async () => {
    vi.mocked(adminApi.resetSignupCount).mockResolvedValue({
      ...OPEN,
      counted: 0,
      counted_since: '2026-10-22T15:00:00Z',
    })
    renderSettings()

    fireEvent.click(await screen.findByRole('button', { name: "Reset the counts" }))
    // The first click only asks.
    expect(adminApi.resetSignupCount).not.toHaveBeenCalled()
    expect(screen.getByText("Reset the counts?")).toBeInTheDocument()
    expect(screen.getByText(/another 50 accounts can be created/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: 'Reset counts' }))

    await waitFor(() => expect(adminApi.resetSignupCount).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(screen.getByTestId('signup-counted')).toHaveTextContent('0 / 50'))
    expect(screen.getByText("The counts restarted from zero.")).toBeInTheDocument()
    expect(screen.queryByText("Reset the counts?")).not.toBeInTheDocument()
  })

  it('leaves the count alone when the dialog is cancelled', async () => {
    renderSettings()

    fireEvent.click(await screen.findByRole('button', { name: "Reset the counts" }))
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))

    await waitFor(() => expect(screen.queryByText("Reset the counts?")).not.toBeInTheDocument())
    expect(adminApi.resetSignupCount).not.toHaveBeenCalled()
    expect(screen.getByTestId('signup-counted')).toHaveTextContent('12 / 50')
  })
})
