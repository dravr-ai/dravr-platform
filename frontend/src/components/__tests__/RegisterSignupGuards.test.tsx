// ABOUTME: Tests the create-account form against the sign-up guards: a paused notice, the Turnstile token, the legal config
// ABOUTME: window.turnstile is a stub, so no Cloudflare script is ever fetched (carnet#1063)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { render, screen, waitFor, act, fireEvent } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import Register from '../Register'
import { LEGAL_ACCEPTANCE_EN, LEGAL_REQUIREMENT, OPEN_SIGNUP_CONFIG } from '../../test/legalFixtures'
import type { TurnstileApi, TurnstileRenderOptions } from '../TurnstileWidget'

vi.mock('../../services/api', () => ({
  authApi: {
    getSignupConfig: vi.fn(),
    register: vi.fn(),
  },
}))

vi.mock('../../firebase/config', () => ({
  isFirebaseEnabled: () => false,
}))

// The form reads the session's sign-in from AuthProvider; these cases never
// get a sign-in code back, so it is never called.
vi.mock('../../hooks/useAuth', () => ({
  useAuth: () => ({ completeSignInWithCode: vi.fn() }),
}))

const { authApi } = await import('../../services/api')

/** Cloudflare's always-pass test site key. */
const TEST_SITE_KEY = '1x00000000000000000000AA'

function renderRegister(onRegistrationSuccess = vi.fn()) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const view = render(
    <QueryClientProvider client={queryClient}>
      <Register onNavigateToLogin={() => {}} onRegistrationSuccess={onRegistrationSuccess} />
    </QueryClientProvider>,
  )
  return { ...view, onRegistrationSuccess }
}

function fillForm(container: HTMLElement) {
  const field = (id: string) => container.querySelector<HTMLInputElement>(`#${id}`)!
  fireEvent.change(field('email'), { target: { value: 'new@example.com' } })
  fireEvent.change(field('password'), { target: { value: 'password123' } })
  fireEvent.change(field('confirmPassword'), { target: { value: 'password123' } })
}

function submitButton(container: HTMLElement): HTMLButtonElement {
  return container.querySelector<HTMLButtonElement>('button[type="submit"]')!
}

describe('Register sign-up guards', () => {
  let rendered: TurnstileRenderOptions | null
  let turnstile: { [K in keyof TurnstileApi]: ReturnType<typeof vi.fn> }

  beforeEach(() => {
    vi.clearAllMocks()
    rendered = null
    turnstile = {
      render: vi.fn((_el: HTMLElement, options: TurnstileRenderOptions) => {
        rendered = options
        return 'widget-1'
      }),
      reset: vi.fn(),
      remove: vi.fn(),
    }
    window.turnstile = turnstile as unknown as TurnstileApi
  })

  afterEach(() => {
    delete window.turnstile
  })

  it('shows the paused notice instead of the form while sign-up is closed', async () => {
    vi.mocked(authApi.getSignupConfig).mockResolvedValue({
      ...OPEN_SIGNUP_CONFIG,
      open: false,
      open_with_code: false,
    })

    const { container } = renderRegister()

    expect(await screen.findByTestId('signup-paused')).toBeInTheDocument()
    expect(container.querySelector('form')).toBeNull()
    expect(container.querySelector('#email')).toBeNull()
    expect(screen.queryByTestId('signup-code-reveal')).toBeNull()
  })

  it('opens the form to a signup code while only a ceiling is reached', async () => {
    vi.mocked(authApi.getSignupConfig).mockResolvedValue({ ...OPEN_SIGNUP_CONFIG, open: false })

    const { container } = renderRegister()

    expect(await screen.findByTestId('signup-paused')).toBeInTheDocument()
    expect(container.querySelector('form')).toBeNull()
    fireEvent.click(screen.getByTestId('signup-code-reveal'))

    expect(container.querySelector('#email')).not.toBeNull()
    expect(container.querySelector('#signupCode')).toBeRequired()
  })

  it('blocks sign-up behind an error and a retry when the sign-up config cannot be read', async () => {
    vi.mocked(authApi.getSignupConfig).mockRejectedValue(new Error('404'))

    const { container } = renderRegister()

    // The read is retried once (a 1 s backoff) before the form gives up on it.
    expect(await screen.findByTestId('legal-load-failed', {}, { timeout: 3000 })).toHaveTextContent(
      "The Terms and Privacy Policy couldn't be loaded, so you can't create an account yet. Try again.",
    )
    expect(authApi.getSignupConfig).toHaveBeenCalledTimes(2)
    expect(screen.getByRole('button', { name: 'Retry' })).toBeEnabled()
    fillForm(container)
    expect(submitButton(container)).toBeDisabled()
    // A submit that skips the button (a script's requestSubmit) sends nothing either.
    await act(async () => {
      fireEvent.submit(submitButton(container).form!)
    })
    expect(authApi.register).not.toHaveBeenCalled()
    expect(screen.queryByTestId('signup-paused')).toBeNull()
    expect(screen.queryByTestId('legal-acceptance-box')).toBeNull()
  })

  it('shows the box once a retry reads the config, and submits only once it is ticked', async () => {
    vi.mocked(authApi.getSignupConfig)
      .mockRejectedValueOnce(new Error('offline'))
      .mockRejectedValueOnce(new Error('offline'))
      .mockResolvedValue(OPEN_SIGNUP_CONFIG)

    const { container } = renderRegister()

    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }, { timeout: 3000 }))

    const box = await screen.findByTestId('legal-acceptance-box')
    expect(screen.queryByTestId('legal-load-failed')).toBeNull()
    fillForm(container)
    expect(submitButton(container)).toBeDisabled()
    fireEvent.click(box)
    expect(submitButton(container)).toBeEnabled()
  })

  it('holds submit while the sign-up config is loading', () => {
    vi.mocked(authApi.getSignupConfig).mockReturnValue(new Promise(() => {}))

    const { container } = renderRegister()

    fillForm(container)
    expect(submitButton(container)).toBeDisabled()
    expect(screen.queryByTestId('legal-acceptance-box')).toBeNull()
    expect(screen.queryByTestId('legal-load-failed')).toBeNull()
  })

  it('holds submit until Turnstile passes, then sends its token', async () => {
    vi.mocked(authApi.getSignupConfig).mockResolvedValue({ ...OPEN_SIGNUP_CONFIG, turnstile_site_key: TEST_SITE_KEY })
    vi.mocked(authApi.register).mockResolvedValue({
      email: 'new@example.com',
      user_status: 'pending',
      activation: 'confirm_email',
      message: 'Confirm your email to activate your account.',
    })

    const { container, onRegistrationSuccess } = renderRegister()

    await waitFor(() => expect(turnstile.render).toHaveBeenCalled())
    expect(rendered?.sitekey).toBe(TEST_SITE_KEY)
    fillForm(container)
    fireEvent.click(screen.getByTestId('legal-acceptance-box'))
    expect(submitButton(container)).toBeDisabled()

    act(() => rendered?.callback('tok-1'))
    await waitFor(() => expect(submitButton(container)).toBeEnabled())

    fireEvent.click(submitButton(container))

    await waitFor(() =>
      expect(authApi.register).toHaveBeenCalledWith({
        email: 'new@example.com',
        password: 'password123',
        display_name: undefined,
        turnstile_token: 'tok-1',
        // The unticked opt-in is sent as a no (carnet#1366).
        analytics_consent: false,
        legal_acceptance: LEGAL_ACCEPTANCE_EN,
      }),
    )
    // What the account waits on is what the next screen shows, in the
    // athlete's language rather than the server's English sentence.
    await waitFor(() =>
      expect(onRegistrationSuccess).toHaveBeenCalledWith(
        'Account created. Open the confirmation link we emailed you to activate it.',
        'new@example.com',
      ),
    )
  })

  it('shows the refusal and asks for a fresh check after a failed human check', async () => {
    vi.mocked(authApi.getSignupConfig).mockResolvedValue({ ...OPEN_SIGNUP_CONFIG, turnstile_site_key: TEST_SITE_KEY })
    vi.mocked(authApi.register).mockRejectedValue({
      response: { status: 403, data: { code: 'PermissionDenied', message: 'The human check failed. Please try again.' } },
    })

    const { container } = renderRegister()

    await waitFor(() => expect(turnstile.render).toHaveBeenCalled())
    fillForm(container)
    fireEvent.click(screen.getByTestId('legal-acceptance-box'))
    act(() => rendered?.callback('tok-spent'))
    await waitFor(() => expect(submitButton(container)).toBeEnabled())

    fireEvent.click(submitButton(container))

    expect(await screen.findByRole('alert')).toHaveTextContent('The human check failed. Please try again.')
    expect(turnstile.reset).toHaveBeenCalledWith('widget-1')
    // The spent token is gone: submit waits for the next one.
    expect(submitButton(container)).toBeDisabled()
  })

  it('shows the server sentence when sign-up was paused after the form loaded', async () => {
    vi.mocked(authApi.getSignupConfig).mockResolvedValue(OPEN_SIGNUP_CONFIG)
    vi.mocked(authApi.register).mockRejectedValue({
      response: {
        status: 429,
        data: { code: 'QuotaExceeded', message: 'Sign-up is paused right now. Please try again later.' },
      },
    })

    const { container } = renderRegister()

    fireEvent.click(await screen.findByTestId('legal-acceptance-box'))
    await waitFor(() => expect(submitButton(container)).toBeEnabled())
    fillForm(container)
    fireEvent.click(submitButton(container))

    expect(await screen.findByRole('alert')).toHaveTextContent('Sign-up is paused right now. Please try again later.')
  })
})

describe('the required Terms and Privacy box (carnet#1081)', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.mocked(authApi.getSignupConfig).mockResolvedValue(OPEN_SIGNUP_CONFIG)
  })

  it("links the server's pages and holds submit until it is ticked", async () => {
    const { container } = renderRegister()

    const box = await screen.findByTestId('legal-acceptance-box')
    expect(box).not.toBeChecked()
    expect(box).toBeRequired()
    expect(screen.getByRole('link', { name: 'Terms' })).toHaveAttribute('href', LEGAL_REQUIREMENT.terms_url)
    expect(screen.getByRole('link', { name: 'Privacy Policy' })).toHaveAttribute('href', LEGAL_REQUIREMENT.privacy_url)
    fillForm(container)
    expect(submitButton(container)).toBeDisabled()

    fireEvent.click(box)
    expect(submitButton(container)).toBeEnabled()
    fireEvent.click(box)
    expect(submitButton(container)).toBeDisabled()
  })

  it('sends the versions the server named, the age confirmed and the language read in', async () => {
    vi.mocked(authApi.register).mockResolvedValue({
      email: 'new@example.com',
      user_status: 'pending',
      activation: 'confirm_email',
      message: 'Confirm your email to activate your account.',
    })
    const { container } = renderRegister()

    fireEvent.click(await screen.findByTestId('legal-acceptance-box'))
    fillForm(container)
    fireEvent.click(submitButton(container))

    await waitFor(() => expect(authApi.register).toHaveBeenCalledTimes(1))
    expect(vi.mocked(authApi.register).mock.calls[0][0].legal_acceptance).toEqual(LEGAL_ACCEPTANCE_EN)
  })

  it('unticks the box and re-reads the versions when the server says they moved', async () => {
    vi.mocked(authApi.register).mockRejectedValue({
      response: {
        status: 400,
        data: {
          message: 'The Terms of Service or the Privacy Policy changed; review and accept the current versions',
          details: { action: 'accept_legal_terms', required: LEGAL_REQUIREMENT },
        },
      },
    })
    const { container } = renderRegister()

    const box = await screen.findByTestId('legal-acceptance-box')
    fireEvent.click(box)
    fillForm(container)
    fireEvent.click(submitButton(container))

    expect(await screen.findByRole('alert')).toHaveTextContent('The Terms of Service or the Privacy Policy changed')
    expect(box).not.toBeChecked()
    expect(submitButton(container)).toBeDisabled()
    await waitFor(() => expect(authApi.getSignupConfig).toHaveBeenCalledTimes(2))
  })
})
