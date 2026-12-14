// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins what the transport does with a 403 for the Terms: the session stays and the app is told what is owed (carnet#1081)
// ABOUTME: The refusal's details.required reaches the app, so the accept screen can come up from the refusal itself

import { describe, expect, it, vi } from 'vitest';
import type { LegalRequirement } from '@pierre/shared-types';
import { recoverFromRefusal } from '../src/core/auth-challenge';

const REQUIRED: LegalRequirement = {
  terms_version: '2026-11-06',
  privacy_version: '2026-11-23',
  min_age: 16,
  terms_url: 'https://dravr.ai/terms',
  privacy_url: 'https://dravr.ai/privacy',
  effective_at: '2026-12-08',
};

function refusal(status: number, data: unknown) {
  return { response: { status, data } };
}

function recovery() {
  return {
    authStorage: { clear: vi.fn().mockResolvedValue(undefined) },
    authFailure: { onAuthFailure: vi.fn(), onLegalAcceptanceRequired: vi.fn() },
  };
}

describe('recoverFromRefusal — the legal 403', () => {
  it('keeps the session and hands the app the requirement the refusal names', async () => {
    const r = recovery();
    const error = refusal(403, {
      code: 'LegalAcceptanceRequired',
      details: { action: 'accept_legal_terms', required: REQUIRED, accept_url: 'https://app.dravr.ai' },
    });

    await recoverFromRefusal(r, 403, undefined, error);

    expect(r.authFailure.onLegalAcceptanceRequired).toHaveBeenCalledWith(REQUIRED);
    expect(r.authFailure.onAuthFailure).not.toHaveBeenCalled();
    expect(r.authStorage.clear).not.toHaveBeenCalled();
  });

  it('says so with no requirement when the refusal names none or a malformed one', async () => {
    for (const details of [undefined, { action: 'accept_legal_terms' }, { required: { terms_version: 1 } }]) {
      const r = recovery();
      await recoverFromRefusal(r, 403, undefined, refusal(403, { code: 'LegalAcceptanceRequired', details }));
      expect(r.authFailure.onLegalAcceptanceRequired).toHaveBeenCalledWith(null);
    }
  });

  it('leaves every other refusal alone', async () => {
    const r = recovery();
    await recoverFromRefusal(r, 403, undefined, refusal(403, { code: 'AccountSuspended' }));
    await recoverFromRefusal(r, 400, undefined, refusal(400, { code: 'LegalAcceptanceRequired' }));
    expect(r.authFailure.onLegalAcceptanceRequired).not.toHaveBeenCalled();
  });
});
