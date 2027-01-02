// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the address-confirmation page: nothing is spent on load, and each outcome leads somewhere
// ABOUTME: An expired link re-sends from its own token; only a link the server never issued asks for the address

import { describe, it, expect, beforeEach, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

vi.mock('../../services/api', () => ({
  authApi: { resendVerification: vi.fn(), resetPassword: vi.fn() },
  emailConfirmationApi: { confirmEmail: vi.fn(), resendForLink: vi.fn() },
}))

import VerifyEmail from '../VerifyEmail'
import { authApi, emailConfirmationApi } from '../../services/api'

const FIRST_PASSWORD_ENDED = /the first password no longer works/

const TOKEN = 'AbCd1234EfGh5678.IjKl9012MnOp3456QrSt7890UvWx1234'

describe('VerifyEmail', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('spends nothing until the button is pressed', async () => {
    vi.mocked(emailConfirmationApi.confirmEmail).mockResolvedValue({ status: 'verified' })
    render(<VerifyEmail token={TOKEN} onContinue={vi.fn()} />)

    expect(screen.getByRole('heading', { name: 'Confirm your email' })).toBeInTheDocument()
    expect(emailConfirmationApi.confirmEmail).not.toHaveBeenCalled()
    expect(screen.queryByLabelText('Email address')).not.toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: 'Confirm my address' }))

    expect(emailConfirmationApi.confirmEmail).toHaveBeenCalledWith(TOKEN)
    expect(await screen.findByRole('heading', { name: 'Email confirmed' })).toBeInTheDocument()
  })

  it('asks for a new password when confirming replaced the one on the account', async () => {
    vi.mocked(emailConfirmationApi.confirmEmail).mockResolvedValue({
      status: 'verified',
      reset_token: 'Code1234.Secret5678',
    })
    vi.mocked(authApi.resetPassword)
      .mockRejectedValueOnce({ response: { status: 404 } })
      .mockResolvedValueOnce({ message: 'ok' })
    render(<VerifyEmail token={TOKEN} onContinue={vi.fn()} />)

    await userEvent.click(screen.getByRole('button', { name: 'Confirm my address' }))
    const password = await screen.findByLabelText('New password')
    expect(screen.getByText(FIRST_PASSWORD_ENDED)).toBeInTheDocument()
    expect(screen.queryByText(/Your account is active/)).not.toBeInTheDocument()
    await userEvent.type(password, 'a-new-password-1')
    await userEvent.type(screen.getByLabelText('Confirm new password'), 'another-one-22')
    await userEvent.click(screen.getByRole('button', { name: 'Reset password' }))
    expect(screen.getByRole('alert')).toBeInTheDocument()
    expect(authApi.resetPassword).not.toHaveBeenCalled()

    await userEvent.clear(screen.getByLabelText('Confirm new password'))
    await userEvent.type(screen.getByLabelText('Confirm new password'), 'a-new-password-1')
    await userEvent.click(screen.getByRole('button', { name: 'Reset password' }))
    expect(authApi.resetPassword).toHaveBeenCalledWith('Code1234.Secret5678', 'a-new-password-1')
    expect(await screen.findByRole('alert')).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: 'Reset password' }))
    await waitFor(() => expect(screen.queryByLabelText('New password')).not.toBeInTheDocument())
    expect(screen.getByRole('status')).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Email confirmed' })).toBeInTheDocument()
    expect(screen.queryByText(FIRST_PASSWORD_ENDED)).not.toBeInTheDocument()
    expect(screen.getByText(/Your account is active/)).toBeInTheDocument()
  })

  it('tells a pending account why its password ended and that it still waits for review', async () => {
    vi.mocked(emailConfirmationApi.confirmEmail).mockResolvedValue({
      status: 'verified_pending',
      reset_token: 'Code1234.Secret5678',
    })
    vi.mocked(authApi.resetPassword).mockResolvedValue({ message: 'ok' })
    render(<VerifyEmail token={TOKEN} onContinue={vi.fn()} />)

    await userEvent.click(screen.getByRole('button', { name: 'Confirm my address' }))
    expect(await screen.findByText(FIRST_PASSWORD_ENDED)).toBeInTheDocument()
    expect(screen.getByText(/administrator still needs to approve/)).toBeInTheDocument()

    await userEvent.type(screen.getByLabelText('New password'), 'a-new-password-1')
    await userEvent.type(screen.getByLabelText('Confirm new password'), 'a-new-password-1')
    await userEvent.click(screen.getByRole('button', { name: 'Reset password' }))
    await waitFor(() => expect(screen.queryByText(FIRST_PASSWORD_ENDED)).not.toBeInTheDocument())
    expect(screen.getByText(/administrator still needs to approve/)).toBeInTheDocument()
  })

  it('asks for no password when the account keeps its own', async () => {
    vi.mocked(emailConfirmationApi.confirmEmail).mockResolvedValue({ status: 'verified' })
    render(<VerifyEmail token={TOKEN} onContinue={vi.fn()} />)

    await userEvent.click(screen.getByRole('button', { name: 'Confirm my address' }))

    expect(await screen.findByRole('heading', { name: 'Email confirmed' })).toBeInTheDocument()
    expect(screen.queryByLabelText('New password')).not.toBeInTheDocument()
  })

  it('tells a pending account it still waits for review', async () => {
    vi.mocked(emailConfirmationApi.confirmEmail).mockResolvedValue({ status: 'verified_pending' })
    render(<VerifyEmail token={TOKEN} onContinue={vi.fn()} />)

    await userEvent.click(screen.getByRole('button', { name: 'Confirm my address' }))

    expect(await screen.findByText(/administrator still needs to approve/)).toBeInTheDocument()
  })

  it('re-sends an expired link from its token, without asking for the address', async () => {
    vi.mocked(emailConfirmationApi.confirmEmail).mockResolvedValue({ status: 'expired' })
    vi.mocked(emailConfirmationApi.resendForLink).mockResolvedValue({ message: 'ok' })
    render(<VerifyEmail token={TOKEN} onContinue={vi.fn()} />)

    await userEvent.click(screen.getByRole('button', { name: 'Confirm my address' }))
    expect(await screen.findByRole('heading', { name: 'That link has expired' })).toBeInTheDocument()
    expect(screen.queryByLabelText('Email address')).not.toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: 'Send a new link' }))

    expect(emailConfirmationApi.resendForLink).toHaveBeenCalledWith(TOKEN)
    expect(authApi.resendVerification).not.toHaveBeenCalled()
    await waitFor(() => expect(screen.getByRole('status')).toBeInTheDocument())
  })

  it('asks for the address only when the link carries no token it can use', async () => {
    vi.mocked(authApi.resendVerification).mockResolvedValue({ message: 'ok' })
    render(<VerifyEmail token={null} onContinue={vi.fn()} />)

    expect(screen.getByRole('heading', { name: "This link doesn't work" })).toBeInTheDocument()
    await userEvent.type(screen.getByLabelText('Email address'), 'me@example.com')
    await userEvent.click(screen.getByRole('button', { name: 'Send a new link' }))

    expect(authApi.resendVerification).toHaveBeenCalledWith('me@example.com')
  })

  it('offers another press when the server fails', async () => {
    vi.mocked(emailConfirmationApi.confirmEmail)
      .mockRejectedValueOnce(new Error('503'))
      .mockResolvedValueOnce({ status: 'verified' })
    render(<VerifyEmail token={TOKEN} onContinue={vi.fn()} />)

    await userEvent.click(screen.getByRole('button', { name: 'Confirm my address' }))
    await userEvent.click(await screen.findByRole('button', { name: 'Try Again' }))

    expect(await screen.findByRole('heading', { name: 'Email confirmed' })).toBeInTheDocument()
    expect(emailConfirmationApi.confirmEmail).toHaveBeenCalledTimes(2)
  })
})
