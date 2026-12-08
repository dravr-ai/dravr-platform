// ABOUTME: Landing page for a mailed invitation (/accept-invite#token=…) — the invitee chooses their password
// ABOUTME: Redeems the single-use token once; an expired or used link leads to sign-up or sign-in, never a dead end
// ABOUTME: Submits only once the required Terms and Privacy box, with the server's versions, is ticked (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import React, { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { authApi, invitationsApi } from '../services/api';
import { Button, Input, RevealButton, Alert } from './ui';
import { DravrLogo } from './DravrLogo';
import AnalyticsConsentOptIn from './AnalyticsConsentOptIn';
import ProductUpdatesOptIn from './ProductUpdatesOptIn';
import LegalAcceptanceBox, { LegalLoadFailed } from './LegalAcceptanceBox';
import { isLegalAcceptanceRefusal, legalAcceptanceOf } from '../utils/legalAcceptance';
import { WHATS_NEW_SIGNUP_OPT_IN } from '../constants/features';
import { useTranslation } from '@pierre/i18n';
import { isPasswordLongEnough } from '@pierre/ui-logic';
import type { InvitationLinkKind } from '../utils/tokenLink';

type Stage = 'form' | 'invalid' | 'accepted';

interface AcceptInvitationProps {
  /** The token from the link, or `null` when the link carried none. */
  token: string | null;
  /**
   * What the link says it is: a team-issued coach seat words the page for a
   * coach. The server decides what the account is granted, never this.
   */
  kind?: InvitationLinkKind;
  /** Go to the sign-in form. */
  onSignIn: () => void;
  /** Go to the create-account form, the way in when the invitation is spent. */
  onRegister: () => void;
}

/**
 * Where an invitation link lands. The address is the one the invitation was
 * sent to, so the form asks only for a name and a password; the account is
 * created active the moment it is submitted.
 *
 * A link that no longer works (expired, used, replaced by a newer one) is the
 * common failure, and it leads to the create-account form: the admin's
 * pre-approval stands, so signing up there still lands the account active.
 *
 * A coach-seat link (carnet#1524) carries the coach's seat: the page says so
 * before the account is made, and the done screen says the seat is already
 * active. One that no longer works says so plainly and that the Dravr team
 * sends a new one; a plain sign-up would carry no seat.
 */
export default function AcceptInvitation({ token, kind = 'account', onSignIn, onRegister }: AcceptInvitationProps) {
  const { t, language } = useTranslation();
  const coachSeat = kind === 'coach_seat';
  const [stage, setStage] = useState<Stage>(token ? 'form' : 'invalid');
  const [displayName, setDisplayName] = useState('');
  const [password, setPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [showPassword, setShowPassword] = useState(false);
  const [isLoading, setIsLoading] = useState(false);
  const [error, setError] = useState('');
  // The usage-analytics opt-in, unticked until ticked (carnet#1366).
  const [analyticsConsent, setAnalyticsConsent] = useState(false);
  // The What's new opt-in, unticked until ticked, sent only while shown (carnet#2015).
  const [productUpdatesEmail, setProductUpdatesEmail] = useState(false);
  // The required Terms and Privacy box with the 16+ confirmation (carnet#1081).
  const [legalAccepted, setLegalAccepted] = useState(false);
  // The address the account signs in with: the invitee never typed it, so the
  // done screen names it before they reach the sign-in form.
  const [email, setEmail] = useState('');

  // The versions and links the legal box shows, from the same public config
  // the register form reads (its `open` does not apply to an invitation). No
  // account is created without them (carnet#1081): while the config loads the
  // form waits, and a config that could not be read, or that names no
  // versions, blocks the submit behind an error and a retry.
  const signupConfigQuery = useQuery({
    queryKey: QUERY_KEYS.signup.config(),
    queryFn: () => authApi.getSignupConfig(),
    retry: 1,
  });
  const legalRequirement = signupConfigQuery.data?.legal ?? null;
  const legalUnavailable = !signupConfigQuery.isPending && legalRequirement === null;
  const awaitingLegal = legalRequirement === null || !legalAccepted;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError('');
    if (!token) {
      setStage('invalid');
      return;
    }
    // The disabled button stops a click and an Enter; this stops any other
    // submit (a script's requestSubmit) from creating an account unaccepted.
    if (legalRequirement === null || !legalAccepted) {
      return;
    }
    if (!isPasswordLongEnough(password)) {
      setError(t('app.passwordTooShort'));
      return;
    }
    if (password !== confirmPassword) {
      setError(t('app.passwordsDoNotMatch'));
      return;
    }

    setIsLoading(true);
    try {
      const account = await invitationsApi.acceptInvitation(
        token,
        password,
        displayName.trim() || undefined,
        analyticsConsent,
        WHATS_NEW_SIGNUP_OPT_IN ? productUpdatesEmail : undefined,
        legalAcceptanceOf(legalRequirement, language),
      );
      setEmail(account.email);
      setStage('accepted');
    } catch (err: unknown) {
      const apiError = err as {
        response?: { status?: number; data?: { message?: string; error?: string } };
      };
      if (apiError.response?.status === 404) {
        setStage('invalid');
      } else {
        // The versions moved while the form was open: re-read them and ask again.
        if (isLegalAcceptanceRefusal(err)) {
          setLegalAccepted(false);
          void signupConfigQuery.refetch();
        }
        setError(
          apiError.response?.data?.message ||
            apiError.response?.data?.error ||
            t('app.registrationFailedRetry'),
        );
      }
    } finally {
      setIsLoading(false);
    }
  };

  if (stage !== 'form') {
    const accepted = stage === 'accepted';
    const title = accepted
      ? t(coachSeat ? 'humanCoach.seatInvite.doneTitle' : 'auth.registrationSuccess')
      : t(coachSeat ? 'humanCoach.seatInvite.expiredTitle' : 'auth.linkExpired');
    return (
      <div className="min-h-dvh flex items-center justify-center py-12 px-4 sm:px-6 lg:px-8 bg-surface pad-safe-top">
        <div className="max-w-md w-full">
          <div className="rounded-xl border ghost-border overflow-hidden relative bg-surface-container-lowest">
            <div className="px-8 py-10">
              <div className="flex flex-col items-center text-center">
                <DravrLogo size={64} />
                <h1 className="mt-6 text-xl font-bold text-on-surface tracking-tight">{title}</h1>
                {accepted && email && (
                  <p className="mt-3 text-sm text-on-surface" data-testid="accepted-email">
                    <span className="text-on-surface-variant">{t('auth.emailAddressLabel')} </span>
                    <span className="font-medium">{email}</span>
                  </p>
                )}
                {accepted && (
                  <p className="mt-3 text-sm text-on-surface-variant max-w-sm">
                    {t(coachSeat ? 'humanCoach.seatInvite.doneBody' : 'auth.thenConnectService')}
                  </p>
                )}
                {!accepted && coachSeat && (
                  <p className="mt-3 text-sm text-on-surface-variant max-w-sm" data-testid="invite-expired-body">
                    {t('humanCoach.seatInvite.expiredBody')}
                  </p>
                )}
              </div>
              <div className="mt-8 space-y-3">
                {!accepted && !coachSeat && (
                  <Button size="lg" variant="primary" onClick={onRegister} className="w-full">
                    {t('auth.createAccount')}
                  </Button>
                )}
                <Button
                  size="lg"
                  variant={accepted || coachSeat ? 'primary' : 'secondary'}
                  onClick={onSignIn}
                  className="w-full"
                >
                  {accepted ? t('auth.continueToSignIn') : t('auth.backToSignIn')}
                </Button>
              </div>
            </div>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="min-h-dvh flex items-center justify-center py-12 px-4 sm:px-6 lg:px-8 bg-surface pad-safe-top">
      <div className="max-w-md w-full">
        <div className="rounded-xl border ghost-border overflow-hidden relative bg-surface-container-lowest">
          <div className="px-8 py-10 space-y-6">
            <div className="flex flex-col items-center">
              <DravrLogo size={64} />
              <h1 className="mt-4 text-xl font-bold text-on-surface tracking-tight">
                {t(coachSeat ? 'humanCoach.seatInvite.title' : 'auth.createAccountTitle')}
              </h1>
              <p className="mt-1 text-sm text-on-surface-variant text-center">
                {t(coachSeat ? 'humanCoach.seatInvite.subtitle' : 'auth.joinDravr')}
              </p>
              {coachSeat && (
                <p className="mt-3 text-xs text-on-surface-variant text-center" data-testid="invite-email-locked">
                  {t('humanCoach.seatInvite.emailLocked')}
                </p>
              )}
            </div>

            <form className="space-y-5" onSubmit={handleSubmit}>
              {error && (
                <Alert tone="error" role="alert" aria-live="polite" className="border px-4 py-3">
                  {error}
                </Alert>
              )}

              <div className="space-y-4">
                <Input
                  id="invite-display-name"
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
                  id="invite-password"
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
                  id="invite-confirm-password"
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

              <AnalyticsConsentOptIn checked={analyticsConsent} onChange={setAnalyticsConsent} />

              {WHATS_NEW_SIGNUP_OPT_IN && (
                <ProductUpdatesOptIn checked={productUpdatesEmail} onChange={setProductUpdatesEmail} />
              )}

              {legalRequirement && (
                <LegalAcceptanceBox
                  id="invite-legal-acceptance"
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

              <Button
                size="lg"
                type="submit"
                variant="gradient"
                loading={isLoading}
                disabled={signupConfigQuery.isLoading || awaitingLegal}
                className="w-full"
              >
                {isLoading ? t('auth.creatingAccount') : t('auth.createAccountButton')}
              </Button>

              <div className="text-center">
                <button
                  type="button"
                  onClick={onSignIn}
                  className="text-sm text-primary hover:text-primary-fixed-dim font-medium transition-colors"
                >
                  {t('auth.haveAccountSignIn')}
                </button>
              </div>
            </form>
          </div>
        </div>
      </div>
    </div>
  );
}
