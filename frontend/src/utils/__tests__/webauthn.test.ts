// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the passkey assertion encoding against fixed vectors: base64url both ways, the options into bytes, the credential into JSON
// ABOUTME: The vectors are the URL-unsafe bytes and padding cases a plain base64 would get wrong

import { describe, expect, it } from 'vitest';
import {
  assertionJson,
  assertionRequest,
  ceremonyDeclined,
  fromBase64Url,
} from '../webauthn';
import { base64UrlEncode } from '@pierre/api-client';

const bytes = (...values: number[]) => new Uint8Array(values).buffer;
const view = (buffer: BufferSource | undefined) => new Uint8Array(buffer as ArrayBuffer);

describe('base64url', () => {
  it('writes the URL-safe alphabet without padding', () => {
    // 0xFB 0xFF is `+/8=` in plain base64.
    expect(base64UrlEncode(new Uint8Array(bytes(251, 255)))).toBe('-_8');
    expect(base64UrlEncode(new Uint8Array(bytes(0, 1, 2)))).toBe('AAEC');
    expect(base64UrlEncode(new Uint8Array(bytes(123, 125)))).toBe('e30');
    expect(base64UrlEncode(new Uint8Array(bytes()))).toBe('');
  });

  it('reads it back, padded or not', () => {
    expect(view(fromBase64Url('-_8'))).toEqual(new Uint8Array([251, 255]));
    expect(view(fromBase64Url('-_8='))).toEqual(new Uint8Array([251, 255]));
    expect(view(fromBase64Url('e30'))).toEqual(new Uint8Array([123, 125]));
    expect(view(fromBase64Url('AAEC'))).toEqual(new Uint8Array([0, 1, 2]));
  });
});

describe('assertionRequest', () => {
  it('decodes the challenge and each allowed id, and passes every other field as sent', () => {
    const challenge = {
      ceremony_id: 'c',
      options: {
        publicKey: {
          challenge: 'AAEC',
          allowCredentials: [{ id: '-_8', type: 'public-key' as const, transports: ['internal'] }],
          timeout: 60000,
          rpId: 'dravr.ai',
          userVerification: 'required' as const,
        },
      },
    };
    const publicKey = assertionRequest(challenge).publicKey as PublicKeyCredentialRequestOptions;

    expect(view(publicKey.challenge)).toEqual(new Uint8Array([0, 1, 2]));
    expect(view(publicKey.allowCredentials?.[0].id)).toEqual(new Uint8Array([251, 255]));
    expect(publicKey.allowCredentials?.[0].transports).toEqual(['internal']);
    expect(publicKey.timeout).toBe(60000);
    expect(publicKey.rpId).toBe('dravr.ai');
    expect(publicKey.userVerification).toBe('required');
    // The server's JSON is left as it came.
    expect(challenge.options.publicKey.challenge).toBe('AAEC');
    expect(challenge.options.publicKey.allowCredentials[0].id).toBe('-_8');
  });

  it('leaves allowCredentials out when the server sent none', () => {
    const publicKey = assertionRequest({ ceremony_id: 'c', options: { publicKey: { challenge: 'AAEC' } } })
      .publicKey as PublicKeyCredentialRequestOptions;
    expect('allowCredentials' in publicKey).toBe(false);
  });
});

describe('assertionJson', () => {
  const credential = (userHandle: ArrayBuffer | null, extensions?: () => AuthenticationExtensionsClientOutputs) =>
    ({
      id: 'cred-a',
      rawId: bytes(251, 255),
      type: 'public-key',
      response: {
        authenticatorData: bytes(1, 2, 3),
        clientDataJSON: bytes(123, 125),
        signature: bytes(4, 5),
        userHandle,
      },
      getClientExtensionResults: extensions,
    }) as unknown as PublicKeyCredential;

  it('encodes every binary field, a missing user handle as null', () => {
    expect(assertionJson(credential(null, () => ({})))).toEqual({
      id: 'cred-a',
      rawId: '-_8',
      type: 'public-key',
      response: { authenticatorData: 'AQID', clientDataJSON: 'e30', signature: 'BAU', userHandle: null },
      extensions: {},
    });
  });

  it('encodes a user handle, and the extension results the browser gives', () => {
    const json = assertionJson(credential(bytes(9), () => ({ appid: true })));
    expect(json.response.userHandle).toBe('CQ');
    expect(json.extensions).toEqual({ appid: true });
  });

  it('answers empty extensions from a browser without the method', () => {
    expect(assertionJson(credential(null)).extensions).toEqual({});
  });
});

describe('ceremonyDeclined', () => {
  it('reads a dismissed or aborted prompt by name', () => {
    expect(ceremonyDeclined(new DOMException('x', 'NotAllowedError'))).toBe(true);
    expect(ceremonyDeclined(new DOMException('x', 'AbortError'))).toBe(true);
    expect(ceremonyDeclined({ name: 'NotAllowedError' })).toBe(true);
    expect(ceremonyDeclined(new DOMException('x', 'SecurityError'))).toBe(false);
    expect(ceremonyDeclined(new Error('boom'))).toBe(false);
    expect(ceremonyDeclined(null)).toBe(false);
  });
});
