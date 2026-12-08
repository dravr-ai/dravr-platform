// ABOUTME: Tests the What's new opt-in on both account-creating forms: its own box, unticked, sent either way (carnet#2015)
// ABOUTME: And that a build with the toggle closed shows no box and sends nothing, so the app asks the account later
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, beforeEach, vi } from 'vitest'
import { render, screen, waitFor, fireEvent } from '@testing-library/react'
import type { ReactElement } from 'react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import Register from '../Register'
import AcceptInvitation from '../AcceptInvitation'
import { LEGAL_ACCEPTANCE_EN, OPEN_SIGNUP_CONFIG } from '../../test/legalFixtures'

const gate = vi.hoisted(() => ({ open: true }))
vi.mock('../../constants/features', () => ({
  BILLING_ENABLED: false,
  get WHATS_NEW_SIGNUP_OPT_IN() {
    return gate.open
  },
}))

vi.mock('../../services/api', () => ({
  authApi: {
    getSignupConfig: vi.fn(),
    register: vi.fn(),
  },
  invitationsApi: {
    acceptInvitation: vi.fn(),
  },
}))

vi.mock('../../firebase/config', () => ({
  isFirebaseEnabled: () => false,
}))

vi.mock('../../hooks/useAuth', () => ({
  useAuth: () => ({ completeSignInWithCode: vi.fn() }),
}))

const { authApi, invitationsApi } = await import('../../services/api')

const TOKEN = 'AbCd1234EfGh5678.IjKl9012MnOp3456QrSt7890UvWx1234'

function withQueries(ui: ReactElement) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(<QueryClientProvider client={queryClient}>{ui}</QueryClientProvider>)
}

function renderRegister() {
  return withQueries(<Register onNavigateToLogin={() => {}} onRegistrationSuccess={vi.fn()} />)
}

function renderInvitation() {
  return withQueries(<AcceptInvitation token={TOKEN} onSignIn={vi.fn()} onRegister={vi.fn()} />)
}

/** The required Terms and Privacy box (carnet#1081), once the config named its versions. */
async function tickLegalBox() {
  fireEvent.click(await screen.findByTestId('legal-acceptance-box'))
}

function fillRegister(container: HTMLElement) {
  const field = (id: string) => container.querySelector<HTMLInputElement>(`#${id}`)!
  fireEvent.change(field('email'), { target: { value: 'new@example.com' } })
  fireEvent.change(field('password'), { target: { value: 'password123' } })
  fireEvent.change(field('confirmPassword'), { target: { value: 'password123' } })
}

async function submit(container: HTMLElement) {
  await tickLegalBox()
  const button = container.querySelector<HTMLButtonElement>('button[type="submit"]')!
  await waitFor(() => expect(button).toBeEnabled())
  fireEvent.click(button)
}

async function fillInvitation() {
  await tickLegalBox()
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'StrongPass1' } })
  fireEvent.change(screen.getByLabelText('Confirm Password'), { target: { value: 'StrongPass1' } })
}

describe('the What\'s new opt-in on the register form', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    gate.open = true
    vi.mocked(authApi.getSignupConfig).mockResolvedValue(OPEN_SIGNUP_CONFIG)
    vi.mocked(authApi.register).mockResolvedValue({
      message: 'Account created',
      user_id: 'u-1',
      user_status: 'active',
    } as Awaited<ReturnType<typeof authApi.register>>)
  })

  it('asks with its own box, unticked, beside the analytics one', () => {
    renderRegister()
    expect(screen.getByTestId('product-updates-opt-in')).not.toBeChecked()
    expect(screen.getByTestId('analytics-consent-opt-in')).not.toBeChecked()
  })

  it('sends a no when the box is left unticked, so the app does not ask again', async () => {
    const { container } = renderRegister()
    fillRegister(container)
    await submit(container)

    await waitFor(() => expect(authApi.register).toHaveBeenCalledTimes(1))
    expect(vi.mocked(authApi.register).mock.calls[0][0]).toMatchObject({
      product_updates_email: false,
      analytics_consent: false,
    })
  })

  it('sends a yes when the box is ticked, apart from the analytics answer', async () => {
    const { container } = renderRegister()
    fillRegister(container)
    fireEvent.click(screen.getByTestId('product-updates-opt-in'))
    await submit(container)

    await waitFor(() => expect(authApi.register).toHaveBeenCalledTimes(1))
    expect(vi.mocked(authApi.register).mock.calls[0][0]).toMatchObject({
      product_updates_email: true,
      analytics_consent: false,
    })
  })

  it('shows no box and sends nothing while the build keeps the toggle closed', async () => {
    gate.open = false
    const { container } = renderRegister()
    expect(screen.queryByTestId('product-updates-opt-in')).not.toBeInTheDocument()
    fillRegister(container)
    await submit(container)

    await waitFor(() => expect(authApi.register).toHaveBeenCalledTimes(1))
    expect(vi.mocked(authApi.register).mock.calls[0][0]).not.toHaveProperty('product_updates_email')
  })
})

describe('the What\'s new opt-in on the invitation form', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    gate.open = true
    vi.mocked(authApi.getSignupConfig).mockResolvedValue(OPEN_SIGNUP_CONFIG)
    vi.mocked(invitationsApi.acceptInvitation).mockResolvedValue({
      user_id: 'user-1',
      email: 'coach@example.com',
      user_status: 'active',
      message: 'Your account is ready.',
    })
  })

  it('asks unticked and sends the answer either way', async () => {
    renderInvitation()
    const box = screen.getByTestId('product-updates-opt-in')
    expect(box).not.toBeChecked()
    fireEvent.click(box)
    await fillInvitation()
    fireEvent.click(screen.getByRole('button', { name: 'Create Account' }))

    await waitFor(() =>
      expect(invitationsApi.acceptInvitation).toHaveBeenCalledWith(TOKEN, 'StrongPass1', undefined, false, true, LEGAL_ACCEPTANCE_EN),
    )
  })

  it('shows no box and sends nothing while the build keeps the toggle closed', async () => {
    gate.open = false
    renderInvitation()
    expect(screen.queryByTestId('product-updates-opt-in')).not.toBeInTheDocument()
    await fillInvitation()
    fireEvent.click(screen.getByRole('button', { name: 'Create Account' }))

    await waitFor(() =>
      expect(invitationsApi.acceptInvitation).toHaveBeenCalledWith(TOKEN, 'StrongPass1', undefined, false, undefined, LEGAL_ACCEPTANCE_EN),
    )
  })
})
