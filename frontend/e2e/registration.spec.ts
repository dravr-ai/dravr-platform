// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Playwright E2E tests for user registration flow.
// ABOUTME: Tests form validation, successful registration, error handling, and navigation.
// ABOUTME: An account active at once is signed straight in with the code its registration returned (carnet#1147).

import { test, expect, type Page } from '@playwright/test';
import { createHash } from 'node:crypto';
import { APP_SHELL_TIMEOUT_MS, loginToDashboard, setupDashboardMocks, waitForLoginScreen } from './test-helpers';
import { LEGAL_ACCEPTANCE_EN, mockSignupConfig, tickLegalBox } from './auth-mocks';

// Helper to set up common API mocks for the registration page
async function setupBasicMocks(page: import('@playwright/test').Page) {
  await mockSignupConfig(page);
}

// Helper to navigate to registration page from login
async function navigateToRegistration(page: import('@playwright/test').Page) {
  await setupBasicMocks(page);
  await page.goto('/');
  await waitForLoginScreen(page, 10000);

  // Click the "Don't have an account? Create one" link to show registration form
  await page.getByText("Don't have an account?").click();

  // Wait for registration form to appear
  await page.waitForSelector('input[name="displayName"]', { timeout: 5000 });
}

// The registration form with its required legal box ticked, ready to submit
async function openRegistrationReadyToSubmit(page: import('@playwright/test').Page) {
  await navigateToRegistration(page);
  await tickLegalBox(page);
}

test.describe('Registration Page - Form Display', () => {
  test('renders registration form with all expected elements', async ({ page }) => {
    await navigateToRegistration(page);

    // Check for main heading
    const heading = page.locator('h1');
    await expect(heading).toContainText('Create Your Account');

    // Check for form elements
    await expect(page.locator('input[name="displayName"]')).toBeVisible();
    await expect(page.locator('input[name="email"]')).toBeVisible();
    await expect(page.locator('input[name="password"]')).toBeVisible();
    await expect(page.locator('input[name="confirmPassword"]')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Create Account' })).toBeVisible();

    // Check for link back to login
    await expect(page.getByText('Already have an account?')).toBeVisible();
  });

  test('allows typing in all form fields', async ({ page }) => {
    await navigateToRegistration(page);

    const displayNameInput = page.locator('input[name="displayName"]');
    const emailInput = page.locator('input[name="email"]');
    const passwordInput = page.locator('input[name="password"]');
    const confirmPasswordInput = page.locator('input[name="confirmPassword"]');

    await displayNameInput.fill('Test User');
    await emailInput.fill('newuser@test.com');
    await passwordInput.fill('SecurePassword123');
    await confirmPasswordInput.fill('SecurePassword123');

    await expect(displayNameInput).toHaveValue('Test User');
    await expect(emailInput).toHaveValue('newuser@test.com');
    await expect(passwordInput).toHaveValue('SecurePassword123');
    await expect(confirmPasswordInput).toHaveValue('SecurePassword123');
  });

  test('toggles password visibility when clicking eye icon', async ({ page }) => {
    await navigateToRegistration(page);

    const passwordInput = page.locator('input[name="password"]');
    await passwordInput.fill('SecurePassword123');

    // Password should be hidden by default
    await expect(passwordInput).toHaveAttribute('type', 'password');

    // Click the toggle button
    const toggleButton = page.locator('button[aria-label="Show password"]').first();
    await toggleButton.click();

    // Password should now be visible
    await expect(passwordInput).toHaveAttribute('type', 'text');
  });

  test('navigates back to login when clicking sign in link', async ({ page }) => {
    await navigateToRegistration(page);

    // Click the sign in link
    await page.getByText('Already have an account?').click();

    // Should see login form (Boreal editorial h1 is "Sign in")
    await expect(page.locator('h1')).toContainText('Sign in');
    await waitForLoginScreen(page, 5000);
    await expect(page.locator('input[name="displayName"]')).not.toBeVisible();
  });
});

test.describe('Registration Page - Create-account link', () => {
  test('/register opens the registration form and cleans the URL', async ({ page }) => {
    await setupBasicMocks(page);
    await page.goto('/register');

    // dravr.ai's "Create your account" points here: the form it names, not sign-in
    await page.waitForSelector('input[name="displayName"]', { timeout: 10000 });
    await expect(page.locator('h1')).toContainText('Create Your Account');
    await expect(page).toHaveURL((url) => url.pathname === '/');
  });

  // A connect's sign-in page sends an athlete with no password here (carnet#2197).
  test('/forgot-password opens the set-a-password form and cleans the URL', async ({ page }) => {
    await setupBasicMocks(page);
    await page.goto('/forgot-password');

    await expect(page.locator('input[name="email"]')).toBeVisible({ timeout: 10000 });
    await expect(page.locator('input[name="displayName"]')).not.toBeVisible();
    await expect(page).toHaveURL((url) => url.pathname === '/');
  });

  test('a reload after the link lands on sign-in', async ({ page }) => {
    await setupBasicMocks(page);
    await page.goto('/register');
    await page.waitForSelector('input[name="displayName"]', { timeout: 10000 });

    await page.reload();

    await waitForLoginScreen(page, 10000);
    await expect(page.locator('h1')).toContainText('Sign in');
    await expect(page.locator('input[name="displayName"]')).not.toBeVisible();
  });

  test('a signed-in visitor gets the dashboard, and signing out shows sign-in', async ({ page }) => {
    await setupDashboardMocks(page);
    await loginToDashboard(page);
    // The link is a hard navigation, so the app restores its session from the
    // cookie, then the sign-out it ends with is acknowledged.
    await page.route('**/api/auth/session', (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          access_token: 'test-jwt-token',
          csrf_token: 'test-csrf-token',
          user: {
            id: 'user-123',
            user_id: 'user-123',
            email: 'admin@test.com',
            display_name: 'Test Admin',
            role: 'admin',
            is_admin: true,
            user_status: 'active',
            tier: 'professional',
            tenant_id: 'user-123',
          },
        }),
      }),
    );
    await page.route('**/api/auth/logout', (route) =>
      route.fulfill({ status: 200, contentType: 'application/json', body: '{}' }),
    );

    await page.goto('/register');
    await page.waitForSelector('main', { timeout: APP_SHELL_TIMEOUT_MS });
    await expect(page).toHaveURL((url) => url.pathname === '/');

    await page.locator('button[title="Sign out"]').click();

    // The session ends on sign-in, not on the form the link named
    await waitForLoginScreen(page);
    await expect(page.locator('h1')).toContainText('Sign in');
    await expect(page.locator('input[name="displayName"]')).not.toBeVisible();
  });

  test('a visitor whose cached session is dead still gets the registration form', async ({ page }) => {
    await setupBasicMocks(page);
    // A user left behind by an expired session: shown while the restore runs,
    // then refused by the server.
    await page.addInitScript(() => {
      window.localStorage.setItem(
        'pierre_user',
        JSON.stringify({ id: 'user-123', email: 'old@test.com', role: 'user', user_status: 'active' }),
      );
    });
    await page.route('**/api/auth/session', (route) =>
      route.fulfill({ status: 401, contentType: 'application/json', body: '{}' }),
    );

    await page.goto('/register');

    await page.waitForSelector('input[name="displayName"]', { timeout: APP_SHELL_TIMEOUT_MS });
    await expect(page.locator('h1')).toContainText('Create Your Account');
  });
});

test.describe('Registration Page - Form Validation', () => {
  test('holds Create Account until the Terms and Privacy box is ticked (carnet#1081)', async ({ page }) => {
    await navigateToRegistration(page);

    const box = page.getByTestId('legal-acceptance-box');
    await expect(box).not.toBeChecked();
    await expect(page.getByRole('link', { name: 'Terms' })).toHaveAttribute('href', 'https://dravr.ai/terms');
    await expect(page.getByRole('link', { name: 'Privacy Policy' })).toHaveAttribute('href', 'https://dravr.ai/privacy');
    const submit = page.getByRole('button', { name: 'Create Account' });
    await expect(submit).toBeDisabled();

    await box.check();
    await expect(submit).toBeEnabled();
  });

  test('shows error when passwords do not match', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    await page.locator('input[name="email"]').fill('newuser@test.com');
    await page.locator('input[name="password"]').fill('SecurePassword123');
    await page.locator('input[name="confirmPassword"]').fill('DifferentPassword');

    await page.getByRole('button', { name: 'Create Account' }).click();

    await expect(page.getByText('Passwords do not match')).toBeVisible();
  });

  test('shows error when password is too short', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    await page.locator('input[name="email"]').fill('newuser@test.com');
    await page.locator('input[name="password"]').fill('short');
    await page.locator('input[name="confirmPassword"]').fill('short');

    await page.getByRole('button', { name: 'Create Account' }).click();

    await expect(page.getByText('Password must be at least 8 characters')).toBeVisible();
  });

  test('validates required email field', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    await page.locator('input[name="password"]').fill('SecurePassword123');
    await page.locator('input[name="confirmPassword"]').fill('SecurePassword123');

    // Try to submit without email - HTML5 validation should prevent
    const submitButton = page.getByRole('button', { name: 'Create Account' });
    await submitButton.click();

    // Form should still be visible
    await expect(page.locator('input[name="email"]')).toBeVisible();
  });
});

test.describe('Registration Page - API Interaction', () => {
  test('shows loading state during form submission', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    // Mock a slow registration response
    await page.route('**/api/auth/register', async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 500));
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          user_id: 'user-new',
          user_status: 'pending',
          activation: 'review',
          message: 'User registered successfully. Your account is pending admin approval.',
        }),
      });
    });

    await page.locator('input[name="email"]').fill('newuser@test.com');
    await page.locator('input[name="password"]').fill('SecurePassword123');
    await page.locator('input[name="confirmPassword"]').fill('SecurePassword123');

    await page.getByRole('button', { name: 'Create Account' }).click();

    // Should show loading text
    await expect(page.getByRole('button', { name: 'Creating account...' })).toBeVisible();
  });

  test('successful registration shows success message', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    // Mock successful registration
    await page.route('**/api/auth/register', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          user_id: 'user-new',
          user_status: 'pending',
          activation: 'review',
          message: 'User registered successfully. Your account is pending admin approval.',
        }),
      });
    });

    await page.locator('input[name="displayName"]').fill('Test User');
    await page.locator('input[name="email"]').fill('newuser@test.com');
    await page.locator('input[name="password"]').fill('SecurePassword123');
    await page.locator('input[name="confirmPassword"]').fill('SecurePassword123');

    await page.getByRole('button', { name: 'Create Account' }).click();

    // The login page greets the account with what it waits on, worded by the
    // app from `activation` rather than the server's English sentence.
    await expect(
      page.getByText("Account created. It will be reviewed, and you'll get an email once it's approved."),
    ).toBeVisible({ timeout: 5000 });
  });

  test('displays error message on registration failure', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    // Mock failed registration - email already exists
    await page.route('**/api/auth/register', async (route) => {
      await route.fulfill({
        status: 400,
        contentType: 'application/json',
        body: JSON.stringify({
          error: 'Email address is already registered',
        }),
      });
    });

    await page.locator('input[name="email"]').fill('existing@test.com');
    await page.locator('input[name="password"]').fill('SecurePassword123');
    await page.locator('input[name="confirmPassword"]').fill('SecurePassword123');

    await page.getByRole('button', { name: 'Create Account' }).click();

    await expect(page.getByText('Email address is already registered')).toBeVisible();
  });

  test('displays generic error for network failures', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    // Mock network error
    await page.route('**/api/auth/register', async (route) => {
      await route.abort('failed');
    });

    await page.locator('input[name="email"]').fill('newuser@test.com');
    await page.locator('input[name="password"]').fill('SecurePassword123');
    await page.locator('input[name="confirmPassword"]').fill('SecurePassword123');

    await page.getByRole('button', { name: 'Create Account' }).click();

    await expect(page.getByText('Registration failed')).toBeVisible();
  });
});

test.describe('Registration Page - Sign-up paused', () => {
  test('a closed sign-up shows the paused notice instead of the form', async ({ page }) => {
    await setupBasicMocks(page);
    // Registered after the open mock, so this answer wins: an admin paused sign-up.
    await mockSignupConfig(page, { open: false });
    await page.goto('/');
    await waitForLoginScreen(page, 10000);
    await page.getByText("Don't have an account?").click();

    const paused = page.getByTestId('signup-paused');
    await expect(paused).toBeVisible();
    await expect(paused).toHaveText('Sign-up is paused right now. Please try again later.');
    await expect(page.locator('input[name="email"]')).toHaveCount(0);

    // The way back to sign-in stays.
    await page.getByText('Already have an account?').click();
    await waitForLoginScreen(page, 10000);
  });
});

test.describe('Registration Page - Accessibility', () => {
  test('form fields have proper labels', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    // Check that inputs have proper name attributes
    await expect(page.locator('input[name="displayName"]')).toHaveAttribute('id', 'displayName');
    await expect(page.locator('input[name="email"]')).toHaveAttribute('id', 'email');
    await expect(page.locator('input[name="password"]')).toHaveAttribute('id', 'password');
    await expect(page.locator('input[name="confirmPassword"]')).toHaveAttribute('id', 'confirmPassword');
  });

  test('form can be navigated with keyboard', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    // Focus on display name field
    const displayNameInput = page.locator('input[name="displayName"]');
    await displayNameInput.focus();
    await expect(displayNameInput).toBeFocused();

    // Tab through fields
    await page.keyboard.press('Tab');
    await expect(page.locator('input[name="email"]')).toBeFocused();

    await page.keyboard.press('Tab');
    await expect(page.locator('input[name="password"]')).toBeFocused();
  });

  test('submit button shows disabled state when loading', async ({ page }) => {
    await openRegistrationReadyToSubmit(page);

    await page.route('**/api/auth/register', async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 3000));
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          success: true,
          message: 'Registration successful.',
        }),
      });
    });

    await page.locator('input[name="email"]').fill('newuser@test.com');
    await page.locator('input[name="password"]').fill('SecurePassword123');
    await page.locator('input[name="confirmPassword"]').fill('SecurePassword123');

    await page.getByRole('button', { name: 'Create Account' }).click();

    // Button should be disabled during loading
    await expect(page.getByRole('button', { name: 'Creating account...' })).toBeDisabled();
  });
});

/** What the straight sign-in sent: the registration body and every code exchange. */
interface SignInTraffic {
  registerBody: Record<string, unknown> | null;
  tokenForms: URLSearchParams[];
  authorizeRequests: string[];
}

/**
 * The signed-in athlete's mocks, then a registration that answers `register`
 * and a token endpoint that answers `tokenStatus`. Registered after the
 * dashboard mocks, so these answers win.
 */
async function mockStraightSignIn(
  page: Page,
  register: Record<string, unknown>,
  tokenStatus = 200,
): Promise<SignInTraffic> {
  const traffic: SignInTraffic = { registerBody: null, tokenForms: [], authorizeRequests: [] };
  await setupDashboardMocks(page, { role: 'user', email: 'newuser@test.com', displayName: 'New User' });
  await setupBasicMocks(page);
  // The Home basemap is a third-party tile server; nothing here is about it.
  await page.route(/openfreemap\.org|arcgisonline\.com/, (route) => route.abort());
  page.on('request', (request) => {
    if (new URL(request.url()).pathname.startsWith('/oauth2/authorize')) {
      traffic.authorizeRequests.push(request.url());
    }
  });
  await page.route('**/api/auth/register', async (route) => {
    traffic.registerBody = route.request().postDataJSON() as Record<string, unknown>;
    await route.fulfill({ status: 201, contentType: 'application/json', body: JSON.stringify(register) });
  });
  if (tokenStatus !== 200) {
    await page.route('**/oauth/token', async (route) => {
      traffic.tokenForms.push(new URLSearchParams(route.request().postData() ?? ''));
      await route.fulfill({
        status: tokenStatus,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'invalid_grant', error_description: 'The code was already used' }),
      });
    });
  } else {
    // The dashboard mock answers; this one only records what was sent.
    await page.route('**/oauth/token', async (route) => {
      traffic.tokenForms.push(new URLSearchParams(route.request().postData() ?? ''));
      await route.fallback();
    });
  }
  return traffic;
}

async function submitRegistration(page: Page) {
  await page.goto('/');
  await waitForLoginScreen(page, 10000);
  await page.getByText("Don't have an account?").click();
  await page.waitForSelector('input[name="displayName"]', { timeout: 5000 });
  await page.locator('input[name="email"]').fill('newuser@test.com');
  await page.locator('input[name="password"]').fill('SecurePassword123');
  await page.locator('input[name="confirmPassword"]').fill('SecurePassword123');
  await tickLegalBox(page);
  await page.getByRole('button', { name: 'Create Account' }).click();
}

const ACTIVE_ACCOUNT = {
  user_id: 'user-123',
  user_status: 'active',
  activation: 'active',
  message: 'Account created.',
};

/** RFC 7636 §4.2, computed with Node's hash rather than the app's. */
function s256(verifier: string): string {
  return createHash('sha256').update(verifier, 'ascii').digest('base64').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

test.describe('Registration Page - Signed straight in (carnet#1147)', () => {
  test('an active account with a sign-in code lands signed in without the hosted page', async ({ page }) => {
    const traffic = await mockStraightSignIn(page, { ...ACTIVE_ACCOUNT, sign_in_code: 'register-code' });

    await submitRegistration(page);

    // The signed-in app shell, not the sign-in screen (which has a <main> too).
    await expect(
      page.getByRole('navigation', { name: 'Primary navigation' }).filter({ visible: true }).first(),
    ).toBeVisible({ timeout: APP_SHELL_TIMEOUT_MS });
    await expect(page.locator('input[name="displayName"]')).toHaveCount(0);
    await expect(page.getByText('Account created — sign in to get started.')).toHaveCount(0);
    expect(traffic.authorizeRequests).toEqual([]);
    // The ticked box names the server's versions (carnet#1081): without it no code comes back.
    expect(traffic.registerBody?.legal_acceptance).toEqual(LEGAL_ACCEPTANCE_EN);

    const signIn = traffic.registerBody?.sign_in as Record<string, string> | undefined;
    expect(signIn).toBeDefined();
    expect(signIn?.client_id).toBe('dravr-web');
    expect(signIn?.code_challenge_method).toBe('S256');
    expect(signIn?.redirect_uri).toBe(new URL('/auth/callback', page.url()).toString());

    expect(traffic.tokenForms).toHaveLength(1);
    const form = traffic.tokenForms[0];
    expect(form.get('grant_type')).toBe('authorization_code');
    expect(form.get('code')).toBe('register-code');
    expect(form.get('client_id')).toBe('dravr-web');
    expect(form.get('redirect_uri')).toBe(signIn?.redirect_uri);
    // The verifier the tab kept is the one the sent challenge was made from.
    expect(s256(form.get('code_verifier') ?? '')).toBe(signIn?.code_challenge);
  });

  test('an active account without a code (an older server) is greeted on sign-in', async ({ page }) => {
    const traffic = await mockStraightSignIn(page, ACTIVE_ACCOUNT);

    await submitRegistration(page);

    await expect(page.getByText('Account created — sign in to get started.')).toBeVisible({ timeout: 5000 });
    await waitForLoginScreen(page);
    expect(traffic.tokenForms).toHaveLength(0);
  });

  test('a refused code exchange is greeted on sign-in, never as a failed registration', async ({ page }) => {
    const traffic = await mockStraightSignIn(page, { ...ACTIVE_ACCOUNT, sign_in_code: 'spent-code' }, 400);

    await submitRegistration(page);

    await expect(page.getByText('Account created — sign in to get started.')).toBeVisible({ timeout: 5000 });
    await waitForLoginScreen(page);
    expect(traffic.tokenForms).toHaveLength(1);
    await expect(page.getByText('Registration failed')).toHaveCount(0);
    await expect(page.getByRole('alert')).toHaveCount(0);
    // Signed out on the sign-in screen, not on the app shell.
    await expect(page.locator('h1')).toContainText('Sign in');
    await expect(page.getByRole('navigation', { name: 'Primary navigation' })).toHaveCount(0);
  });

  for (const [activation, banner] of [
    ['confirm_email', 'Account created. Open the confirmation link we emailed you to activate it.'],
    ['review', "Account created. It will be reviewed, and you'll get an email once it's approved."],
  ] as const) {
    test(`a ${activation} account keeps today's greeting and redeems nothing`, async ({ page }) => {
      const traffic = await mockStraightSignIn(page, {
        user_id: 'user-123',
        user_status: 'pending',
        activation,
        message: 'Account created.',
      });

      await submitRegistration(page);

      await expect(page.getByText(banner)).toBeVisible({ timeout: 5000 });
      expect(traffic.tokenForms).toHaveLength(0);
    });
  }
});
