// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { StrictMode } from 'react'
import { act, render, screen, waitFor } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import userEvent from '@testing-library/user-event'
import { LEGAL_ACCEPTANCE_REQUIRED_EVENT, WEB_AUTH_FAILURE_EVENT } from '@pierre/api-client/adapters/web'
import { LANGUAGE_STORAGE_KEY } from '@pierre/i18n'
import { AuthProvider } from '../AuthContext'
import { useAuth } from '../../hooks/useAuth'
import { PENDING_SIGN_IN_KEY, type PendingSignIn } from '../../utils/signIn'
import { SIGNUP_ATTRIBUTION_KEY } from '../../utils/signupAttribution'

// vi.hoisted runs before vi.mock hoisting, so these variables are available in the factory
const { mockAuthStorage } = vi.hoisted(() => ({
  mockAuthStorage: {
    setCsrfToken: vi.fn().mockResolvedValue(undefined),
    getCsrfToken: vi.fn().mockResolvedValue(null),
    setUser: vi.fn().mockResolvedValue(undefined),
    getUser: vi.fn().mockResolvedValue(null),
    clear: vi.fn().mockResolvedValue(undefined),
    getToken: vi.fn().mockResolvedValue(null),
    setToken: vi.fn().mockResolvedValue(undefined),
    removeToken: vi.fn().mockResolvedValue(undefined),
  },
}))

// Mock the API service
vi.mock('../../services/api', () => ({
  authApi: {
    beginSignIn: vi.fn(),
    completeSignIn: vi.fn(),
    logout: vi.fn().mockResolvedValue(undefined),
    getSession: vi.fn(),
    loginWithFirebase: vi.fn(),
  },
  adminApi: {
    endImpersonation: vi.fn(),
  },
  pierreApi: {
    adapter: {
      authStorage: mockAuthStorage,
    },
  },
}))

// Test component that uses the auth context
function TestComponent() {
  const { user, isAuthenticated, startSignIn, signInFailure, logout, loading, loginWithFirebase } = useAuth()

  return (
    <div>
      <div data-testid="loading">{loading ? 'Loading' : 'Not Loading'}</div>
      <div data-testid="authenticated">{isAuthenticated ? 'Authenticated' : 'Not Authenticated'}</div>
      {user && <div data-testid="user-email">{user.email}</div>}
      {user?.legal && <div data-testid="user-legal">{JSON.stringify(user.legal)}</div>}
      {signInFailure && (
        <div data-testid="sign-in-failure">
          {signInFailure.kind === 'callback' ? signInFailure.error : 'exchange'}
        </div>
      )}
      <button onClick={() => void startSignIn()} data-testid="login-btn">
        Login
      </button>
      <button onClick={logout} data-testid="logout-btn">
        Logout
      </button>
      <button onClick={() => void loginWithFirebase('google-id-token')} data-testid="google-btn">
        Continue with Google
      </button>
    </div>
  )
}

/** The provider clears the query cache at sign-out, so it renders under a client. */
function renderWithAuth(client = new QueryClient()) {
  return render(
    <QueryClientProvider client={client}>
      <AuthProvider>
        <TestComponent />
      </AuthProvider>
    </QueryClientProvider>
  )
}

describe('AuthContext', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    localStorage.clear()
  })

  it('should render in unauthenticated state initially', () => {
    renderWithAuth()

    expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
    expect(screen.getByTestId('loading')).toHaveTextContent('Not Loading')
    expect(screen.queryByTestId('user-email')).not.toBeInTheDocument()
  })

  it('should restore session from cookie when user exists in localStorage', async () => {
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User' }
    localStorage.setItem('pierre_user', JSON.stringify(mockUser))

    const { authApi } = await import('../../services/api')

    // Mock session restore succeeding
    vi.mocked(authApi.getSession).mockResolvedValue({
      user: mockUser,
      access_token: 'fresh-jwt-token',
      csrf_token: 'fresh-csrf-token',
    })

    renderWithAuth()

    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
      expect(screen.getByTestId('user-email')).toHaveTextContent('test@example.com')
    })

    expect(authApi.getSession).toHaveBeenCalled()
    expect(mockAuthStorage.setCsrfToken).toHaveBeenCalledWith('fresh-csrf-token')
  })

  it('should clear auth state when session restore fails', async () => {
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User' }
    localStorage.setItem('pierre_user', JSON.stringify(mockUser))

    const { authApi } = await import('../../services/api')

    // Mock session restore failing (expired cookie)
    vi.mocked(authApi.getSession).mockRejectedValue(new Error('401 Unauthorized'))

    renderWithAuth()

    // Initially shows cached user
    expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')

    // After session restore fails, should clear auth state
    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
    })

    expect(localStorage.getItem('pierre_user')).toBeNull()
  })

  it('keeps the athlete signed in when session restore is rate limited', async () => {
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User' }
    localStorage.setItem('pierre_user', JSON.stringify(mockUser))

    const { authApi } = await import('../../services/api')

    // A spent request budget: the cookie is valid, the server says "wait".
    vi.mocked(authApi.getSession).mockRejectedValue({
      response: {
        status: 429,
        data: {
          code: 'RateLimitExceeded',
          message: 'Rate limit exceeded: 10000/10000 requests, retry after 3600s',
          details: { limit_type: 'requests', current: 10000, limit: 10000, retry_after_secs: 3600 },
        },
      },
    })

    renderWithAuth()

    await waitFor(() => {
      expect(screen.getByTestId('loading')).toHaveTextContent('Not Loading')
    })
    expect(authApi.getSession).toHaveBeenCalled()
    expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
    expect(screen.getByTestId('user-email')).toHaveTextContent('test@example.com')
    expect(localStorage.getItem('pierre_user')).toBe(JSON.stringify(mockUser))
  })

  it.each([
    ['AccountPending', 'pending'],
    ['AccountSuspended', 'suspended'],
  ])('keeps the athlete signed in when session restore answers 403 %s', async (code, status) => {
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User', user_status: 'active' }
    localStorage.setItem('pierre_user', JSON.stringify(mockUser))

    const { authApi } = await import('../../services/api')
    // The credential authenticated; the account is not admitted.
    vi.mocked(authApi.getSession).mockRejectedValue({
      response: { status: 403, data: { code, message: 'Account is not admitted' } },
    })

    renderWithAuth()

    await waitFor(() => {
      expect(screen.getByTestId('loading')).toHaveTextContent('Not Loading')
    })
    expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
    expect(screen.getByTestId('user-email')).toHaveTextContent('test@example.com')
    expect(JSON.parse(localStorage.getItem('pierre_user') ?? '{}').user_status).toBe(status)
    expect(mockAuthStorage.clear).not.toHaveBeenCalled()
  })

  it('keeps the athlete signed in, status untouched, when session restore answers 403 LegalAcceptanceRequired', async () => {
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User', user_status: 'active' }
    localStorage.setItem('pierre_user', JSON.stringify(mockUser))

    const { authApi } = await import('../../services/api')
    vi.mocked(authApi.getSession).mockRejectedValue({
      response: {
        status: 403,
        data: {
          code: 'LegalAcceptanceRequired',
          message: 'Accept the current Terms of Service and Privacy Policy',
          details: { action: 'accept_legal_terms', accept_url: 'https://app.dravr.ai' },
        },
      },
    })

    renderWithAuth()

    await waitFor(() => {
      expect(screen.getByTestId('loading')).toHaveTextContent('Not Loading')
    })
    expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
    expect(JSON.parse(localStorage.getItem('pierre_user') ?? '{}').user_status).toBe('active')
    expect(mockAuthStorage.clear).not.toHaveBeenCalled()
  })

  describe('a 403 for the Terms on any request', () => {
    const REQUIRED = {
      terms_version: '2026-11-06',
      privacy_version: '2026-11-23',
      min_age: 16,
      terms_url: 'https://dravr.ai/terms',
      privacy_url: 'https://dravr.ai/privacy',
      effective_at: '2026-12-08',
    }
    const OWED = { required: REQUIRED, accepted: null, outstanding: true, blocking: true }
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User', user_status: 'active' }

    /** Signed in, then a request is refused naming `required`. */
    async function refusedNaming(required: unknown) {
      localStorage.setItem('pierre_user', JSON.stringify(mockUser))
      renderWithAuth()
      await waitFor(() => expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated'))
      await waitFor(() => expect(screen.getByTestId('loading')).toHaveTextContent('Not Loading'))
      act(() => {
        window.dispatchEvent(new CustomEvent(LEGAL_ACCEPTANCE_REQUIRED_EVENT, { detail: { required } }))
      })
    }

    function legalShown() {
      return JSON.parse(screen.getByTestId('user-legal').textContent ?? 'null')
    }

    it('re-reads the session and takes the legal it carries', async () => {
      const { authApi } = await import('../../services/api')
      vi.mocked(authApi.getSession)
        .mockResolvedValueOnce({ user: mockUser, access_token: 't', csrf_token: 'c' })
        .mockResolvedValueOnce({ user: { ...mockUser, legal: OWED }, access_token: 't', csrf_token: 'c' })

      await refusedNaming(REQUIRED)

      await waitFor(() => expect(legalShown()).toEqual(OWED))
      expect(mockAuthStorage.clear).not.toHaveBeenCalled()
    })

    it('brings the screen up from the refusal itself when the re-read fails', async () => {
      const { authApi } = await import('../../services/api')
      vi.mocked(authApi.getSession)
        .mockResolvedValueOnce({ user: mockUser, access_token: 't', csrf_token: 'c' })
        .mockRejectedValueOnce({ response: { status: 503 } })

      await refusedNaming(REQUIRED)

      await waitFor(() => expect(legalShown()).toEqual(OWED))
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
    })

    it('brings the screen up from the refusal itself when the re-read carries no legal', async () => {
      const { authApi } = await import('../../services/api')
      vi.mocked(authApi.getSession)
        .mockResolvedValueOnce({ user: mockUser, access_token: 't', csrf_token: 'c' })
        .mockResolvedValueOnce({ user: mockUser, access_token: 't', csrf_token: 'c' })

      await refusedNaming(REQUIRED)

      await waitFor(() => expect(legalShown()).toEqual(OWED))
    })

    it('changes nothing when neither the re-read nor the refusal names what is owed', async () => {
      const { authApi } = await import('../../services/api')
      vi.mocked(authApi.getSession)
        .mockResolvedValueOnce({ user: mockUser, access_token: 't', csrf_token: 'c' })
        .mockRejectedValueOnce({ response: { status: 503 } })

      await refusedNaming(null)

      await waitFor(() => expect(authApi.getSession).toHaveBeenCalledTimes(2))
      expect(screen.queryByTestId('user-legal')).toBeNull()
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
    })
  })

  it('still signs out when session restore is refused as unauthorized', async () => {
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User' }
    localStorage.setItem('pierre_user', JSON.stringify(mockUser))

    const { authApi } = await import('../../services/api')
    vi.mocked(authApi.getSession).mockRejectedValue({
      response: { status: 401, data: { code: 'AuthInvalid', message: 'Authentication failed' } },
    })

    renderWithAuth()

    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
    })
    expect(localStorage.getItem('pierre_user')).toBeNull()
  })

  it('should logout successfully', async () => {
    const user = userEvent.setup()
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User' }

    localStorage.setItem('pierre_user', JSON.stringify(mockUser))

    const { authApi } = await import('../../services/api')

    // Mock session restore for initial load
    vi.mocked(authApi.getSession).mockResolvedValue({
      user: mockUser,
      access_token: 'fresh-jwt',
      csrf_token: 'fresh-csrf',
    })

    renderWithAuth()

    // Wait for initial authentication via session restore
    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
    })

    // Click logout button
    await user.click(screen.getByTestId('logout-btn'))

    // Should be unauthenticated after logout
    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
    })

    // authApi.logout() handles authStorage.clear() internally (in its finally block),
    // so we only verify the logout API was called — the mock replaces the real implementation
    expect(authApi.logout).toHaveBeenCalled()
    expect(screen.queryByTestId('user-email')).not.toBeInTheDocument()
  })

  it('signs out again after a sign-out and a Google sign-in in the same tab, dropping the cached answers', async () => {
    const user = userEvent.setup()
    const first = { id: '1', email: 'first@example.com', display_name: 'First' }
    const second = { id: '2', email: 'second@example.com', display_name: 'Second' }
    localStorage.setItem('pierre_user', JSON.stringify(first))
    const { authApi } = await import('../../services/api')
    vi.mocked(authApi.getSession).mockResolvedValue({
      user: first,
      access_token: 'fresh-jwt',
      csrf_token: 'fresh-csrf',
    })
    vi.mocked(authApi.loginWithFirebase).mockResolvedValue({
      csrf_token: 'google-csrf',
      jwt_token: 'google-jwt',
      user: second,
      is_new_user: false,
    } as never)
    const client = new QueryClient()
    renderWithAuth(client)
    await waitFor(() => {
      expect(screen.getByTestId('user-email')).toHaveTextContent('first@example.com')
    })
    client.setQueryData(['chat', 'conversations'], [{ id: 'first-account-thread' }])

    // Sign out: no reload, the login screen renders in the same provider.
    await user.click(screen.getByTestId('logout-btn'))
    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
    })
    expect(client.getQueryData(['chat', 'conversations'])).toBeUndefined()

    // "Continue with Google" — the popup sign-in, which never reloads either.
    await user.click(screen.getByTestId('google-btn'))
    await waitFor(() => {
      expect(screen.getByTestId('user-email')).toHaveTextContent('second@example.com')
    })
    expect(mockAuthStorage.setCsrfToken).toHaveBeenLastCalledWith('google-csrf')
    client.setQueryData(['chat', 'conversations'], [{ id: 'second-account-thread' }])

    // The second Sign out must reach the server, or the session cookie survives it.
    await user.click(screen.getByTestId('logout-btn'))
    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
    })
    expect(authApi.logout).toHaveBeenCalledTimes(2)
    expect(client.getQueryData(['chat', 'conversations'])).toBeUndefined()
  })

  it('sends the campaign the visitor landed with on a Google sign-in, and spends it once signed in', async () => {
    const user = userEvent.setup()
    sessionStorage.setItem(
      SIGNUP_ATTRIBUTION_KEY,
      JSON.stringify({ utm_source: 'newsletter', utm_campaign: 'fall-2026' })
    )
    const { authApi } = await import('../../services/api')
    vi.mocked(authApi.loginWithFirebase).mockResolvedValue({
      csrf_token: 'google-csrf',
      jwt_token: 'google-jwt',
      user: { id: '3', email: 'new@example.com', analytics_consent: false },
      is_new_user: true,
    } as never)
    renderWithAuth()

    await user.click(screen.getByTestId('google-btn'))

    await waitFor(() => {
      expect(screen.getByTestId('user-email')).toHaveTextContent('new@example.com')
    })
    expect(authApi.loginWithFirebase).toHaveBeenCalledWith({
      idToken: 'google-id-token',
      attribution: { utm_source: 'newsletter', utm_campaign: 'fall-2026' },
    })
    expect(sessionStorage.getItem(SIGNUP_ATTRIBUTION_KEY)).toBeNull()
  })

  it('sends no campaign on a Google sign-in when the visitor landed without one', async () => {
    const user = userEvent.setup()
    sessionStorage.removeItem(SIGNUP_ATTRIBUTION_KEY)
    const { authApi } = await import('../../services/api')
    vi.mocked(authApi.loginWithFirebase).mockResolvedValue({
      csrf_token: 'google-csrf',
      jwt_token: 'google-jwt',
      user: { id: '3', email: 'back@example.com', analytics_consent: true },
      is_new_user: false,
    } as never)
    renderWithAuth()

    await user.click(screen.getByTestId('google-btn'))

    await waitFor(() => {
      expect(screen.getByTestId('user-email')).toHaveTextContent('back@example.com')
    })
    expect(vi.mocked(authApi.loginWithFirebase).mock.calls[0][0]).toStrictEqual({ idToken: 'google-id-token' })
  })

  it('forgets the language picked in this browser on logout, and keeps the last account\'s', async () => {
    const user = userEvent.setup()
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User' }
    localStorage.setItem('pierre_user', JSON.stringify(mockUser))
    localStorage.setItem(LANGUAGE_STORAGE_KEY, 'de')
    localStorage.setItem(`${LANGUAGE_STORAGE_KEY}_account`, 'de')
    const { authApi } = await import('../../services/api')
    vi.mocked(authApi.getSession).mockResolvedValue({
      user: mockUser,
      access_token: 'fresh-jwt',
      csrf_token: 'fresh-csrf',
    })

    renderWithAuth()
    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
    })
    await user.click(screen.getByTestId('logout-btn'))

    await waitFor(() => {
      expect(localStorage.getItem(LANGUAGE_STORAGE_KEY)).toBeNull()
    })
    expect(localStorage.getItem(`${LANGUAGE_STORAGE_KEY}_account`)).toBe('de')
  })

  it('should sign out when the transport reports an auth failure', async () => {
    // The other half of the interceptor's recovery path: it clears storage and
    // fires this event, and nothing signs the session out unless somebody is
    // listening. Nothing was asserting that anybody was.
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User' }
    localStorage.setItem('pierre_user', JSON.stringify(mockUser))

    const { authApi } = await import('../../services/api')
    vi.mocked(authApi.getSession).mockResolvedValue({
      user: mockUser,
      access_token: 'fresh-jwt',
      csrf_token: 'fresh-csrf',
    })

    renderWithAuth()

    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
    })

    act(() => {
      window.dispatchEvent(new CustomEvent(WEB_AUTH_FAILURE_EVENT))
    })

    await waitFor(() => {
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
    })

    expect(authApi.logout).toHaveBeenCalled()
    expect(screen.queryByTestId('user-email')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(localStorage.getItem('pierre_user')).toBeNull()
    })
  })

  it('should show loading state during session restore', async () => {
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User' }
    localStorage.setItem('pierre_user', JSON.stringify(mockUser))

    const { authApi } = await import('../../services/api')

    // Make session restore hang to test loading state
    vi.mocked(authApi.getSession).mockImplementation(() => new Promise(() => {}))

    renderWithAuth()

    // Should show loading state while session restores
    expect(screen.getByTestId('loading')).toHaveTextContent('Loading')
  })

  describe('hosted sign-in (carnet#787)', () => {
    const ORIGIN = window.location.origin
    const REDIRECT_URI = `${ORIGIN}/auth/callback`
    const mockUser = { id: '1', email: 'test@example.com', display_name: 'Test User' }

    function storePending(pending: Partial<PendingSignIn> = {}) {
      sessionStorage.setItem(
        PENDING_SIGN_IN_KEY,
        JSON.stringify({
          codeVerifier: 'verifier-1',
          state: 'state-1',
          redirectUri: REDIRECT_URI,
          deepLink: null,
          ...pending,
        }),
      )
    }

    /** Land on the hosted sign-in's return leg with `query`. */
    function landOnCallback(query: string) {
      window.history.replaceState(null, '', `/auth/callback?${query}`)
    }

    beforeEach(() => {
      sessionStorage.clear()
      window.history.replaceState(null, '', '/')
    })

    afterEach(() => {
      vi.unstubAllGlobals()
      window.history.replaceState(null, '', '/')
    })

    it('opens the hosted sign-in and keeps the verifier, state and followed link for the return leg', async () => {
      const user = userEvent.setup()
      const { authApi } = await import('../../services/api')
      vi.mocked(authApi.beginSignIn).mockResolvedValue({
        authorizeUrl: `${ORIGIN}/oauth2/authorize?state=state-1`,
        codeVerifier: 'verifier-1',
        state: 'state-1',
        redirectUri: REDIRECT_URI,
      })
      const assign = vi.fn()
      vi.stubGlobal('location', { ...window.location, origin: ORIGIN, pathname: '/', assign })

      renderWithAuth()
      await user.click(screen.getByTestId('login-btn'))

      await waitFor(() => expect(assign).toHaveBeenCalledWith(`${ORIGIN}/oauth2/authorize?state=state-1`))
      const [redirectUri, crypto] = vi.mocked(authApi.beginSignIn).mock.calls[0]
      expect(redirectUri).toBe(REDIRECT_URI)
      expect(typeof crypto.randomBytes).toBe('function')
      expect(typeof crypto.sha256).toBe('function')
      expect(JSON.parse(sessionStorage.getItem(PENDING_SIGN_IN_KEY) ?? 'null')).toEqual({
        codeVerifier: 'verifier-1',
        state: 'state-1',
        redirectUri: REDIRECT_URI,
        deepLink: null,
      })
    })

    it('redeems the code, establishes the session and restores the followed link', async () => {
      const { authApi } = await import('../../services/api')
      vi.mocked(authApi.completeSignIn).mockResolvedValue({
        user: mockUser,
        access_token: 'jwt-token-value',
        csrf_token: 'csrf-test-token',
        expires_at: new Date(Date.now() + 86400000).toISOString(),
      } as never)
      storePending({ deepLink: 'chat/conv-1' })
      landOnCallback('code=code-success&state=state-1')

      renderWithAuth()
      expect(screen.getByTestId('loading')).toHaveTextContent('Loading')

      await waitFor(() => {
        expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
      })
      expect(authApi.completeSignIn).toHaveBeenCalledWith({
        code: 'code-success',
        codeVerifier: 'verifier-1',
        redirectUri: REDIRECT_URI,
      })
      expect(screen.getByTestId('user-email')).toHaveTextContent('test@example.com')
      expect(mockAuthStorage.setCsrfToken).toHaveBeenCalledWith('csrf-test-token')
      // The spent code leaves the address bar; the followed link comes back.
      expect(window.location.pathname).toBe('/')
      expect(window.location.search).toBe('')
      expect(window.location.hash).toBe('#chat/conv-1')
      // A verifier redeems one code: it is gone once read.
      expect(sessionStorage.getItem(PENDING_SIGN_IN_KEY)).toBeNull()
      // JWT stays in memory (WebSocket), never in localStorage.
      expect(localStorage.getItem('pierre_auth_token')).toBeNull()
      expect(localStorage.getItem('pierre_user')).not.toBeNull()
    })

    it('refuses a callback whose state this tab did not send, without redeeming its code', async () => {
      const { authApi } = await import('../../services/api')
      storePending({ state: 'state-1' })
      landOnCallback('code=code-forged&state=someone-elses')

      renderWithAuth()

      await waitFor(() => {
        expect(screen.getByTestId('sign-in-failure')).toHaveTextContent('state_mismatch')
      })
      expect(authApi.completeSignIn).not.toHaveBeenCalled()
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
      expect(window.location.pathname).toBe('/')
      expect(sessionStorage.getItem(PENDING_SIGN_IN_KEY)).toBeNull()
    })

    it('refuses a callback when no sign-in was started in this tab', async () => {
      const { authApi } = await import('../../services/api')
      landOnCallback('code=code-orphan&state=state-1')

      renderWithAuth()

      await waitFor(() => {
        expect(screen.getByTestId('sign-in-failure')).toHaveTextContent('state_mismatch')
      })
      expect(authApi.completeSignIn).not.toHaveBeenCalled()
    })

    it('reports the refusal the server sent back (a suspended account)', async () => {
      const { authApi } = await import('../../services/api')
      storePending()
      landOnCallback('error=access_denied&error_description=Your+Dravr+account+is+suspended&state=state-1')

      renderWithAuth()

      await waitFor(() => {
        expect(screen.getByTestId('sign-in-failure')).toHaveTextContent('access_denied')
      })
      expect(authApi.completeSignIn).not.toHaveBeenCalled()
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
      expect(window.location.pathname).toBe('/')
    })

    it('reports a code that would not redeem', async () => {
      const { authApi } = await import('../../services/api')
      vi.mocked(authApi.completeSignIn).mockRejectedValue({
        response: { status: 400, data: { error: 'invalid_grant' } },
      })
      storePending()
      landOnCallback('code=code-spent&state=state-1')

      renderWithAuth()

      await waitFor(() => {
        expect(screen.getByTestId('sign-in-failure')).toHaveTextContent('exchange')
      })
      expect(screen.getByTestId('authenticated')).toHaveTextContent('Not Authenticated')
    })

    it('does not sign out on an auth-failure event while the return leg is being redeemed', async () => {
      const { authApi } = await import('../../services/api')
      vi.mocked(authApi.completeSignIn).mockImplementation(() => new Promise(() => {}))
      storePending()
      landOnCallback('code=code-hanging&state=state-1')

      renderWithAuth()

      act(() => {
        window.dispatchEvent(new CustomEvent(WEB_AUTH_FAILURE_EVENT))
      })

      expect(authApi.logout).not.toHaveBeenCalled()
      expect(screen.getByTestId('loading')).toHaveTextContent('Loading')
    })

    it('redeems the code once under StrictMode double effects', async () => {
      const { authApi } = await import('../../services/api')
      vi.mocked(authApi.completeSignIn).mockResolvedValue({
        user: mockUser,
        access_token: 'jwt',
        csrf_token: 'csrf',
        expires_at: new Date(Date.now() + 86400000).toISOString(),
      } as never)
      storePending()
      landOnCallback('code=code-strict&state=state-1')

      render(
        <StrictMode>
          <QueryClientProvider client={new QueryClient()}>
            <AuthProvider>
              <TestComponent />
            </AuthProvider>
          </QueryClientProvider>
        </StrictMode>,
      )

      await waitFor(() => {
        expect(screen.getByTestId('authenticated')).toHaveTextContent('Authenticated')
      })
      expect(authApi.completeSignIn).toHaveBeenCalledTimes(1)
      expect(screen.queryByTestId('sign-in-failure')).not.toBeInTheDocument()
    })
  })
})
