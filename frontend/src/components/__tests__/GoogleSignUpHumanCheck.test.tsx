// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The Google button when the server wants the sign-up bot check: held until it passes, its token sent, a newcomer handed over
// ABOUTME: Also the sentence each refusal of a Google sign-up shows: paused, too many, the bot check

import { describe, it, expect, beforeEach, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { GoogleSignInButton } from '../GoogleSignInButton'
import { takeGoogleSignUp } from '../../firebase/heldGoogleSignUp'
import { describeGoogleFailure } from '../../firebase/googleFailure'

// The backend exchange is useAuth's and the popup is Google's: these tests say
// what each answers.
const { loginWithFirebase, signInWithGoogle } = vi.hoisted(() => ({
  loginWithFirebase: vi.fn(),
  signInWithGoogle: vi.fn(),
}))

vi.mock('../../hooks/useAuth', () => ({
  useAuth: () => ({ loginWithFirebase }),
}))
vi.mock('../../firebase/firebase', () => ({ signInWithGoogle }))

const NEEDS_CHECK = {
  response: {
    status: 403,
    data: {
      code: 'PermissionDenied',
      message: 'We could not confirm you are not a bot. Complete the check again, then retry.',
      details: { reason: 'human_check_required' },
    },
  },
}

const google = () => screen.getByRole('button', { name: 'Continue with Google' })

describe('GoogleSignInButton — a sign-up that needs the bot check', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    takeGoogleSignUp()
    signInWithGoogle.mockResolvedValue('google-id-token')
    loginWithFirebase.mockResolvedValue(undefined)
  })

  it("waits for the form's bot check, then sends its token", async () => {
    const button = (token: string | null) => (
      <GoogleSignInButton dividerSurface="" onStart={vi.fn()} onError={vi.fn()} humanCheck={{ token }} />
    )
    const { rerender } = render(button(null))
    expect(google()).toBeDisabled()

    rerender(button('tok-1'))
    await userEvent.click(google())

    await waitFor(() => expect(loginWithFirebase).toHaveBeenCalledWith('google-id-token', 'tok-1'))
  })

  it('hands a newcomer to the create-account form, which needs no second popup', async () => {
    loginWithFirebase.mockRejectedValueOnce(NEEDS_CHECK)
    const onError = vi.fn()
    const onHumanCheckRequired = vi.fn()
    const { unmount } = render(
      <GoogleSignInButton
        dividerSurface=""
        onStart={vi.fn()}
        onError={onError}
        onHumanCheckRequired={onHumanCheckRequired}
      />,
    )
    await userEvent.click(google())
    await waitFor(() => expect(onHumanCheckRequired).toHaveBeenCalledTimes(1))
    expect(onError).not.toHaveBeenCalled()
    unmount()

    render(
      <GoogleSignInButton dividerSurface="" onStart={vi.fn()} onError={onError} humanCheck={{ token: 'tok-2' }} />,
    )
    await userEvent.click(google())

    await waitFor(() => expect(loginWithFirebase).toHaveBeenLastCalledWith('google-id-token', 'tok-2'))
    expect(signInWithGoogle).toHaveBeenCalledTimes(1)
  })

  it('says why a Google sign-up was refused, as the register form does', () => {
    const t = (key: string) => key
    const refused = (status: number, code: string, message: string) => ({
      response: { status, data: { code, message } },
    })

    expect(describeGoogleFailure(refused(429, 'QuotaExceeded', 'Sign-up is paused.'), true, t)).toBe(
      'auth.signupPaused',
    )
    expect(describeGoogleFailure(refused(429, 'RateLimitExceeded', 'Too many sign-ups.'), true, t)).toBe(
      'Too many sign-ups.',
    )
    expect(describeGoogleFailure(NEEDS_CHECK, true, t)).toBe(NEEDS_CHECK.response.data.message)
    expect(describeGoogleFailure(refused(403, 'PermissionDenied', 'Something else.'), true, t)).toBe(
      'auth.googleSignInFailed',
    )
  })
})
