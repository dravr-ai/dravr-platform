// ABOUTME: User registration page for new account creation, with its own unticked usage-analytics opt-in (carnet#1366)
// ABOUTME: Reads the sign-up config first: a paused notice when closed, a Turnstile check when keyed; takes an optional signup code
// ABOUTME: An account active at once comes back with a sign-in code the form redeems, so the athlete lands signed in (carnet#1147)
// ABOUTME: Submits only once the required Terms and Privacy box, with the server's versions, is ticked (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import React, { useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import type { RegistrationSignIn } from '@pierre/api-client';
import { authApi } from '../services/api';
import { useAuth } from '../hooks/useAuth';
import { signInRedirectUri, webPkceCrypto } from '../utils/signIn';
import { clearSignupAttribution, readSignupAttribution } from '../utils/signupAttribution';
import { readCarriedGroupInvite } from '../utils/groupInvite';
import { isFirebaseEnabled } from '../firebase/config';
import { Button, Input, RevealButton, Alert } from './ui';
import { GoogleSignInButton } from './GoogleSignInButton';
import { TurnstileWidget, type TurnstileWidgetHandle } from './TurnstileWidget';
import AnalyticsConsentOptIn from './AnalyticsConsentOptIn';
import ProductUpdatesOptIn from './ProductUpdatesOptIn';
import LegalAcceptanceBox, { LegalLoadFailed } from './LegalAcceptanceBox';
import { isLegalAcceptanceRefusal, legalAcceptanceOf } from '../utils/legalAcceptance';
import { WHATS_NEW_SIGNUP_OPT_IN } from '../constants/features';
import { QUERY_KEYS } from '@pierre/shared-constants';

import { DravrLogo } from './DravrLogo';
import { useTranslation } from '@pierre/i18n';
import { describeRegistration, isInvalidSignupCode, isPasswordLongEnough } from '@pierre/ui-logic';

interface RegisterProps {
  onNavigateToLogin: () => void;
  onRegistrationSuccess: (message: string, email: string) => void;
  /** A signup code the create-account link carried (`/signup#code=…`, or `?code=…`). */
  initialSignupCode?: string;
}

/**
 * A fresh sign-in for this submit: its `state` is spent once, so a retry needs
 * a new one. A browser that cannot hash (no WebCrypto off a secure origin)
 * still registers, and is sent to sign in as before.
 */
async function prepareSignIn(): Promise<RegistrationSignIn | null> {
  try {
    return await authApi.prepareRegistrationSignIn(signInRedirectUri(), webPkceCrypto);
  } catch {
    return null;
  }
}

export default function Register({ onNavigateToLogin, onRegistrationSuccess, initialSignupCode }: RegisterProps) {
  const { t, language } = useTranslation();
  const { completeSignInWithCode } = useAuth();
  const [displayName, setDisplayName] = useState('');
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [showPassword, setShowPassword] = useState(false);
  const [isLoading, setIsLoading] = useState(false);
  const [error, setError] = useState('');
  const [turnstileToken, setTurnstileToken] = useState<string | null>(null);
  // A signup code approves the account at once (carnet#1128). Most people have
  // none, so the field stays behind a link unless the link carried one.
  const [signupCode, setSignupCode] = useState(initialSignupCode ?? '');
  const [showSignupCode, setShowSignupCode] = useState(Boolean(initialSignupCode));
  // Unticked until the person ticks it: sent either way, so the account
  // arrives answered and onboarding does not ask again (carnet#1366).
  const [analyticsConsent, setAnalyticsConsent] = useState(false);
  // The What's new opt-in, the same way: unticked, and sent only while the
  // build shows it, since its presence tells the server the question was asked.
  const [productUpdatesEmail, setProductUpdatesEmail] = useState(false);
  // The required Terms and Privacy box with the 16+ confirmation (carnet#1081).
  const [legalAccepted, setLegalAccepted] = useState(false);
  const turnstileRef = useRef<TurnstileWidgetHandle>(null);

  // Whether sign-up is open, which bot check to render, and the Terms and
  // Privacy versions the person accepts.
  const signupConfigQuery = useQuery({
    queryKey: QUERY_KEYS.signup.config(),
    queryFn: () => authApi.getSignupConfig(),
    retry: 1,
  });
  const signupPaused = signupConfigQuery.data?.open === false;
  // A signup code is admitted while only a ceiling is reached, so the form
  // stays within reach of someone who holds one.
  const codeStillAdmitted = signupPaused && signupConfigQuery.data?.open_with_code === true;
  const formHidden = signupPaused && !(codeStillAdmitted && showSignupCode);
  const turnstileSiteKey = signupConfigQuery.data?.turnstile_site_key ?? null;
  const awaitingTurnstile = turnstileSiteKey !== null && turnstileToken === null;
  // The versions and links the legal box shows come from the server, and no
  // account is created without them (carnet#1081): while the config loads the
  // form waits, and a config that could not be read, or that names no
  // versions, blocks the submit behind an error and a retry.
  const legalRequirement = signupConfigQuery.data?.legal ?? null;
  const legalUnavailable = !signupConfigQuery.isPending && legalRequirement === null;
  const awaitingLegal = legalRequirement === null || !legalAccepted;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError('');

    // The disabled button stops a click and an Enter; this stops any other
    // submit (a script's requestSubmit) from creating an account unaccepted.
    if (legalRequirement === null || !legalAccepted) {
      return;
    }

    // Validate passwords match
    if (password !== confirmPassword) {
      setError(t('app.passwordsDoNotMatch'));
      return;
    }

    // Validate password strength
    if (!isPasswordLongEnough(password)) {
      setError(t('app.passwordTooShort'));
      return;
    }

    setIsLoading(true);

    const trimmedCode = signupCode.trim();
    try {
      const signIn = await prepareSignIn();
      // The campaign the visitor landed with, for the server's sign-up event.
      const attribution = readSignupAttribution();
      // The group invite link this tab opened on, if any: the server holds it
      // against the new account, which joins once it is active (carnet#1648).
      // It never fails the sign-up, and never fills the signup code field.
      // That hold is best-effort, so the tab keeps carrying the code until a
      // session's own hold answers for it (useHeldGroupInvite).
      const groupInviteCode = readCarriedGroupInvite();
      const response = await authApi.register({
        email,
        password,
        display_name: displayName || undefined,
        turnstile_token: turnstileToken ?? undefined,
        analytics_consent: analyticsConsent,
        ...(WHATS_NEW_SIGNUP_OPT_IN ? { product_updates_email: productUpdatesEmail } : {}),
        legal_acceptance: legalAcceptanceOf(legalRequirement, language),
        ...(trimmedCode ? { signup_code: trimmedCode } : {}),
        ...(groupInviteCode ? { group_invite_code: groupInviteCode } : {}),
        ...(signIn ? { sign_in: signIn.request } : {}),
        ...attribution,
      });
      clearSignupAttribution();
      if (signIn && response.activation === 'active' && response.sign_in_code) {
        try {
          // The session replaces this screen: App renders the dashboard once
          // the user is set.
          await completeSignInWithCode({
            code: response.sign_in_code,
            codeVerifier: signIn.codeVerifier,
            redirectUri: signIn.redirectUri,
          });
          return;
        } catch {
          // The account exists whatever the exchange said: fall back to the
          // sign-in screen and its greeting, never a registration error.
        }
      }
      onRegistrationSuccess(describeRegistration(response, t), email);
    } catch (err: unknown) {
      // The server's sentence covers each guard: paused or past the day's
      // ceiling (429 QuotaExceeded), too many sign-ups from this network
      // (429 RateLimitExceeded), the human check failed (403), the signup
      // code is not one (400, nothing created: the field stays to fix it).
      const apiError = err as { response?: { data?: { message?: string; error?: string } } };
      setError(
        isInvalidSignupCode(err)
          ? t('auth.signupCodeInvalid')
          : apiError.response?.data?.message ||
              apiError.response?.data?.error ||
              t('app.registrationFailedRetry')
      );
      // A Turnstile token is single-use: the next attempt needs a fresh one.
      turnstileRef.current?.reset();
      // The versions moved while the form was open: re-read them and ask again.
      if (isLegalAcceptanceRefusal(err)) {
        setLegalAccepted(false);
        void signupConfigQuery.refetch();
      }
    } finally {
      setIsLoading(false);
    }
  };

  return (
    <div className="min-h-dvh flex items-center justify-center py-12 px-4 sm:px-6 lg:px-8 bg-surface pad-safe-top">
      <div className="max-w-md w-full">
        {/* The one card language: white, a hairline, no strip */}
        <div
          className="rounded-xl border ghost-border overflow-hidden relative bg-surface-container-lowest"
        >
          <div className="px-8 py-10 space-y-6">
            {/* Logo and brand */}
            <div className="flex flex-col items-center">
              <DravrLogo size={64} />
              <h1 className="mt-4 font-display text-2xl font-semibold text-on-surface">
                {t('auth.createAccountTitle')}
              </h1>
              <p className="mt-1 text-sm text-on-surface-variant">
                {t('auth.joinDravr')}
              </p>
            </div>

            {formHidden ? (
              <div className="space-y-5">
                <div
                  role="status"
                  className="bg-surface-container-low border ghost-border text-on-surface px-4 py-3 rounded-lg text-sm"
                  data-testid="signup-paused"
                >
                  {t('auth.signupPaused')}
                </div>
                {codeStillAdmitted && (
                  <div className="text-center">
                    <button
                      type="button"
                      onClick={() => setShowSignupCode(true)}
                      className="text-sm text-primary hover:text-primary-fixed-dim font-medium transition-colors"
                      data-testid="signup-code-reveal"
                    >
                      {t('auth.haveSignupCode')}
                    </button>
                  </div>
                )}
                <div className="text-center">
                  <button
                    type="button"
                    onClick={onNavigateToLogin}
                    className="text-sm text-primary hover:text-primary-fixed-dim font-medium transition-colors"
                  >
                    {t('auth.haveAccountSignIn')}
                  </button>
                </div>
              </div>
            ) : (
            /* Registration form */
            <form className="space-y-5" onSubmit={handleSubmit}>
              {error && (
                <Alert tone="error" role="alert" aria-live="polite" className="border px-4 py-3">
                  {error}
                </Alert>
              )}

              <div className="space-y-4">
                <Input
                  id="displayName"
                  name="displayName"
                  type="text"
                  label={t('auth.displayNameLabel')}
                  autoComplete="name"
                  placeholder={t('auth.displayNamePlaceholder')}
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                  variant="dark"
                />

                <Input
                  id="email"
                  name="email"
                  type="email"
                  label={t('auth.emailAddressLabel')}
                  autoComplete="email"
                  required
                  placeholder={t('auth.emailPlaceholder')}
                  value={email}
                  onChange={(e) => setEmail(e.target.value)}
                  variant="dark"
                />

                <Input
                  id="password"
                  name="password"
                  type={showPassword ? 'text' : 'password'}
                  label={t('auth.passwordLabel')}
                  autoComplete="new-password"
                  autoCapitalize="none"
                  autoCorrect="off"
                  spellCheck={false}
                  required
                  placeholder={t('auth.newPasswordPlaceholderSignUp')}
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  variant="dark"
                  rightIcon={
                    <RevealButton
  revealed={showPassword}
  onToggle={() => setShowPassword(!showPassword)}
  label={showPassword ? t('auth.hidePassword') : t('auth.showPassword')}
/>
                  }
                />

                <Input
                  id="confirmPassword"
                  name="confirmPassword"
                  type={showPassword ? 'text' : 'password'}
                  label={t('auth.confirmPasswordLabel')}
                  autoComplete="new-password"
                  autoCapitalize="none"
                  autoCorrect="off"
                  spellCheck={false}
                  required
                  placeholder={t('auth.confirmPasswordPlaceholder')}
                  value={confirmPassword}
                  onChange={(e) => setConfirmPassword(e.target.value)}
                  variant="dark"
                />
              </div>

              {showSignupCode ? (
                <Input
                  id="signupCode"
                  name="signupCode"
                  type="text"
                  label={t('auth.signupCodeLabel')}
                  autoComplete="off"
                  autoCapitalize="characters"
                  spellCheck={false}
                  placeholder={t('auth.signupCodePlaceholder')}
                  helpText={t('auth.signupCodeHint')}
                  required={signupPaused}
                  value={signupCode}
                  onChange={(e) => setSignupCode(e.target.value)}
                  variant="dark"
                />
              ) : (
                <button
                  type="button"
                  onClick={() => setShowSignupCode(true)}
                  className="text-sm text-primary hover:text-primary-fixed-dim font-medium transition-colors"
                  data-testid="signup-code-reveal"
                >
                  {t('auth.haveSignupCode')}
                </button>
              )}

              <AnalyticsConsentOptIn checked={analyticsConsent} onChange={setAnalyticsConsent} />

              {WHATS_NEW_SIGNUP_OPT_IN && (
                <ProductUpdatesOptIn checked={productUpdatesEmail} onChange={setProductUpdatesEmail} />
              )}

              {legalRequirement && (
                <LegalAcceptanceBox
                  requirement={legalRequirement}
                  checked={legalAccepted}
                  onChange={setLegalAccepted}
                />
              )}
              {legalUnavailable && (
                <LegalLoadFailed
                  onRetry={() => void signupConfigQuery.refetch()}
                  retrying={signupConfigQuery.isFetching}
                />
              )}

              {turnstileSiteKey && (
                <TurnstileWidget
                  ref={turnstileRef}
                  siteKey={turnstileSiteKey}
                  onToken={setTurnstileToken}
                  onLoadError={() => setError(t('errors.network'))}
                  className="flex justify-center"
                />
              )}

              <Button size="lg"
                type="submit"
                variant="gradient"
                loading={isLoading}
                disabled={signupConfigQuery.isLoading || awaitingTurnstile || awaitingLegal}
                className="w-full"
              >
                {isLoading ? t('auth.creatingAccount') : t('auth.createAccountButton')}
              </Button>

              {/* A Google sign-in creates the account, so it is a way to sign up too. */}
              {isFirebaseEnabled() && !signupPaused && (
                <GoogleSignInButton
                  dividerSurface="bg-surface-container-lowest"
                  onStart={() => setError('')}
                  onError={(message) => {
                    setError(message);
                    // The attempt may have spent the single-use token.
                    turnstileRef.current?.reset();
                  }}
                  {...(turnstileSiteKey ? { humanCheck: { token: turnstileToken } } : {})}
                />
              )}

              {/* Link to login */}
              <div className="text-center">
                <button
                  type="button"
                  onClick={onNavigateToLogin}
                  className="text-sm text-primary hover:text-primary-fixed-dim font-medium transition-colors"
                >
                  {t('auth.haveAccountSignIn')}
                </button>
              </div>
            </form>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
