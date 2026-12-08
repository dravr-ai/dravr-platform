// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Invitation acceptance — the invitee chooses a password and the account is created active
// ABOUTME: Web-only: the mailed invitation link opens the web app's accept page, never the mobile app

import { axios } from './client';
import type { LegalAcceptanceInput, RegisterResponse } from '@pierre/shared-types';

export const invitationsApi = {
  /**
   * Accept an invitation with the token from its link and the chosen password.
   *
   * The token is single-use: a second call with it answers 404, as does an
   * expired or revoked one, and the server never says which.
   *
   * `productUpdatesEmail` is the What's new opt-in, sent only when the form
   * showed it (carnet#2015). `legalAcceptance` is the form's required Terms
   * and Privacy box (carnet#1081), sent when the form showed it.
   */
  async acceptInvitation(
    token: string,
    password: string,
    displayName?: string,
    analyticsConsent?: boolean,
    productUpdatesEmail?: boolean,
    legalAcceptance?: LegalAcceptanceInput,
  ): Promise<RegisterResponse> {
    const response = await axios.post<RegisterResponse>('/api/auth/accept-invitation', {
      token,
      password,
      display_name: displayName || null,
      ...(analyticsConsent === undefined ? {} : { analytics_consent: analyticsConsent }),
      ...(productUpdatesEmail === undefined ? {} : { product_updates_email: productUpdatesEmail }),
      ...(legalAcceptance === undefined ? {} : { legal_acceptance: legalAcceptance }),
    });
    return response.data;
  },
};
