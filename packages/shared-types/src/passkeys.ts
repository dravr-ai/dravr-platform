// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's passkeys as /api/user/passkeys serves them — the listing, an emailed link, a ceremony's challenge
// ABOUTME: Mirrors PasskeySummary (pierre-services passkey_enrolment) and the WebAuthn JSON the hosted passkey.js speaks

/** One passkey, without its stored credential. Dates are RFC 3339. */
export interface PasskeySummary {
  /** The credential id, in base64url. */
  id: string;
  /** The name the athlete gave it. */
  name: string;
  created_at: string;
  /** Its last approval; `null` until the first. */
  last_used_at: string | null;
  /**
   * When its 24-hour hold ends. Before then it confirms nothing, and removing
   * it cancels it; after, removing it takes a proof by a passkey.
   */
  approves_after: string;
}

/** `GET /api/user/passkeys`: oldest first. */
export interface PasskeyListResponse {
  passkeys: PasskeySummary[];
}

/** What an emailed link does: add a passkey, or add one that replaces all the others. */
export type PasskeyLinkPurpose = 'enrol' | 'recover';

/** `POST /api/user/passkeys/enrolment`: the link went to the account email, never here. */
export interface PasskeyLinkResponse {
  status: 'sent';
  purpose: PasskeyLinkPurpose;
}

/** A credential the browser may assert with, its id in base64url. */
export interface PasskeyAllowedCredentialJson {
  id: string;
  type: 'public-key';
  transports?: string[];
}

/**
 * The WebAuthn request options as the server sends them: every binary field
 * (the challenge, each allowed credential id) in base64url. Fields this client
 * does not convert pass through to `navigator.credentials.get` unchanged.
 */
export interface PasskeyRequestOptionsJson {
  challenge: string;
  allowCredentials?: PasskeyAllowedCredentialJson[];
  timeout?: number;
  rpId?: string;
  userVerification?: 'required' | 'preferred' | 'discouraged';
  [field: string]: unknown;
}

/**
 * A passkey ceremony the server opened: the id to finish it under and the
 * request options to assert with. A removal's proof
 * (`POST /api/user/passkeys/{id}/removal/options`) and an app's step-up
 * approval (`POST /api/me/step-ups/{id}/approval/options`) both answer one.
 */
export interface PasskeyChallenge {
  ceremony_id: string;
  options: { publicKey: PasskeyRequestOptionsJson };
}

/** A passkey assertion as JSON, every binary field in base64url. */
export interface PasskeyAssertionJson {
  id: string;
  rawId: string;
  type: string;
  response: {
    authenticatorData: string;
    clientDataJSON: string;
    signature: string;
    userHandle: string | null;
  };
  extensions: Record<string, unknown>;
}
