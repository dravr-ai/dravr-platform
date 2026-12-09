// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The browser side of a passkey assertion: base64url both ways, the server's options into navigator.credentials.get, the credential back to JSON
// ABOUTME: Encodes exactly as the hosted pages' passkey.js does (pierre-routes-identity assets), since one server verifies both

import { base64UrlEncode } from '@pierre/api-client';
import type {
  PasskeyAssertionJson,
  PasskeyRemovalChallenge,
} from '@pierre/shared-types';

/** Whether this browser can run a passkey ceremony at all. */
export function passkeysSupported(): boolean {
  return typeof window !== 'undefined' && !!window.PublicKeyCredential && !!navigator.credentials;
}

/** Bytes from base64url text, padded or not. */
export function fromBase64Url(text: string): ArrayBuffer {
  let base64 = text.replace(/-/g, '+').replace(/_/g, '/');
  while (base64.length % 4) {
    base64 += '=';
  }
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes.buffer;
}

/**
 * The `navigator.credentials.get` input for a challenge: the challenge and
 * each allowed credential id decoded to bytes, every other field as sent.
 * Builds a new object, so the challenge it was read from stays JSON.
 */
export function assertionRequest(challenge: PasskeyRemovalChallenge): CredentialRequestOptions {
  const { challenge: encodedChallenge, allowCredentials, ...rest } = challenge.options.publicKey;
  const publicKey = {
    ...rest,
    challenge: fromBase64Url(encodedChallenge),
    ...(allowCredentials
      ? { allowCredentials: allowCredentials.map((allowed) => ({ ...allowed, id: fromBase64Url(allowed.id) })) }
      : {}),
  } as PublicKeyCredentialRequestOptions;
  return { publicKey };
}

/** Unpadded base64url text of some bytes, as the server reads them. */
function encode(buffer: ArrayBuffer): string {
  return base64UrlEncode(new Uint8Array(buffer));
}

/** The assertion credential as the JSON the server verifies. */
export function assertionJson(credential: PublicKeyCredential): PasskeyAssertionJson {
  const response = credential.response as AuthenticatorAssertionResponse;
  return {
    id: credential.id,
    rawId: encode(credential.rawId),
    type: credential.type,
    response: {
      authenticatorData: encode(response.authenticatorData),
      clientDataJSON: encode(response.clientDataJSON),
      signature: encode(response.signature),
      userHandle: response.userHandle ? encode(response.userHandle) : null,
    },
    extensions:
      typeof credential.getClientExtensionResults === 'function'
        ? (credential.getClientExtensionResults() as Record<string, unknown>)
        : {},
  };
}

/**
 * Whether a ceremony failed because the athlete or the browser turned it
 * down — dismissed, timed out, no matching passkey on this device. Matched by
 * name: a `DOMException` from another realm fails `instanceof`.
 */
export function ceremonyDeclined(err: unknown): boolean {
  const name = (err as { name?: unknown } | null)?.name;
  return name === 'NotAllowedError' || name === 'AbortError';
}

/** Run the assertion a challenge asks for and answer it as JSON. */
export async function getAssertion(challenge: PasskeyRemovalChallenge): Promise<PasskeyAssertionJson> {
  const credential = await navigator.credentials.get(assertionRequest(challenge));
  if (!credential) {
    // The browser answered nothing: as for a dismissed prompt, nothing was confirmed.
    throw new DOMException('No passkey answered', 'NotAllowedError');
  }
  return assertionJson(credential as PublicKeyCredential);
}
