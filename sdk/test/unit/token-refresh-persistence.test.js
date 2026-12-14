// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests that a token refresh persists the pair it minted, whoever triggered it
// ABOUTME: Covers the direct validateAndRefreshToken call and the bridge's tool-call retry

const { PierreMcpClient, McpHttpError, McpRpcError } = require('../../dist/index.js');
const {
  closeServer,
  makeProvider,
  startPierreStub,
} = require('./oauth-callback-harness.js');

const storedSession = () => ({
  pierre: {
    access_token: 'stale-access',
    refresh_token: 'rotating-refresh',
    token_type: 'Bearer',
    expires_in: 3600,
    scope: 'read:fitness write:fitness',
    saved_at: Math.floor(Date.now() / 1000),
  },
});

/** Records what would have gone into the OS keychain, without touching it. */
function recordingStorage(writes) {
  return {
    saveTokens: async (tokens) => {
      writes.push(JSON.parse(JSON.stringify(tokens)));
    },
    loadTokens: async () => ({}),
    clearTokens: async () => {},
  };
}

/** An access token the bridge can decode a user id out of. */
function jwtFor(subject) {
  const payload = Buffer.from(JSON.stringify({ sub: subject })).toString('base64');
  return `header.${payload}.signature`;
}

describe('a refresh persists the pair it minted', () => {
  test('validateAndRefreshToken writes the renewed pair even when its caller ignores the result', async () => {
    const pierre = await startPierreStub({
      '/oauth2/validate-and-refresh': () => ({
        body: {
          status: 'refreshed',
          access_token: 'renewed-access',
          refresh_token: 'renewed-refresh',
          token_type: 'Bearer',
          expires_in: 3600,
        },
      }),
    });

    const provider = makeProvider({}, pierre.url);
    const writes = [];
    provider.secureStorage = recordingStorage(writes);
    provider.allStoredTokens = storedSession();
    provider.savedTokens = { ...storedSession().pierre };

    try {
      const result = await provider.validateAndRefreshToken('stale-access', 'rotating-refresh');
      expect(result.status).toBe('refreshed');

      // The caller did nothing with the response; the session moved on regardless.
      const tokens = await provider.tokens();
      expect(tokens.access_token).toBe('renewed-access');
      expect(tokens.refresh_token).toBe('renewed-refresh');
      expect(tokens.scope).toBe('read:fitness write:fitness');

      // The consumed refresh token is gone from storage, so the next startup validation
      // presents the live one instead of a token the server has already retired.
      expect(provider.allStoredTokens.pierre.access_token).toBe('renewed-access');
      expect(provider.allStoredTokens.pierre.refresh_token).toBe('renewed-refresh');
      expect(writes).toHaveLength(1);
      expect(writes[0].pierre.access_token).toBe('renewed-access');
      expect(writes[0].pierre.refresh_token).toBe('renewed-refresh');
      expect(writes[0].pierre.saved_at).toBeGreaterThan(0);
    } finally {
      await closeServer(pierre.server);
    }
  });

  test('a refresh response without an access token leaves the stored session alone', async () => {
    const pierre = await startPierreStub({
      '/oauth2/validate-and-refresh': () => ({
        body: { status: 'refreshed', token_type: 'Bearer', expires_in: 3600 },
      }),
    });

    const provider = makeProvider({}, pierre.url);
    const writes = [];
    provider.secureStorage = recordingStorage(writes);
    provider.allStoredTokens = storedSession();

    try {
      await provider.validateAndRefreshToken('stale-access', 'rotating-refresh');

      expect(provider.allStoredTokens.pierre.access_token).toBe('stale-access');
      expect(provider.allStoredTokens.pierre.refresh_token).toBe('rotating-refresh');
      expect(writes).toHaveLength(0);
    } finally {
      await closeServer(pierre.server);
    }
  });

  /**
   * `retry_later` is the server's refresh window refusing to count the call,
   * not a verdict on the session: nothing rotated, so signing the athlete out
   * would throw away a session the server still honours.
   */
  test('a retry_later answer keeps the stored session for the next call', async () => {
    const pierre = await startPierreStub({
      '/oauth2/validate-and-refresh': () => ({
        body: {
          status: 'retry_later',
          reason: 'slow_down',
          requires_full_reauth: false,
          retry_after: 30,
        },
      }),
    });

    const provider = makeProvider({}, pierre.url);
    const writes = [];
    provider.secureStorage = recordingStorage(writes);
    provider.allStoredTokens = storedSession();

    try {
      const tokens = await provider.tokens();

      expect(tokens).toBeUndefined();
      expect(provider.allStoredTokens.pierre.access_token).toBe('stale-access');
      expect(provider.allStoredTokens.pierre.refresh_token).toBe('rotating-refresh');
      expect(writes).toHaveLength(0);
      const refreshCalls = pierre.requests.filter((r) => r.url === '/oauth2/validate-and-refresh');
      expect(refreshCalls).toHaveLength(1);
    } finally {
      await closeServer(pierre.server);
    }
  });
});

describe('tool-call recovery after an authentication error', () => {
  test('the retry carries the renewed access token and storage keeps the live refresh token', async () => {
    // The session is good when the turn starts and the access token is rejected mid-call;
    // the refresh that follows rotates both halves of the pair.
    const pierre = await startPierreStub({
      '/oauth2/validate-and-refresh': (callNumber) =>
        callNumber === 1
          ? { body: { status: 'valid', expires_in: 3600 } }
          : {
              body: {
                status: 'refreshed',
                access_token: jwtFor('user-1'),
                refresh_token: 'renewed-refresh',
                token_type: 'Bearer',
                expires_in: 3600,
              },
            },
    });

    const provider = makeProvider({}, pierre.url);
    const writes = [];
    provider.secureStorage = recordingStorage(writes);
    provider.allStoredTokens = storedSession();

    const bridge = new PierreMcpClient({
      mode: 'oauth',
      pierreServerUrl: pierre.url,
      oauthClientId: 'test-client',
      oauthClientSecret: 'test-secret',
    });
    bridge.log = () => {};
    await bridge.createMcpServer();
    bridge.oauthProvider = provider;

    // Stand-in for the Pierre MCP client. The real Streamable HTTP transport asks the
    // OAuth provider for tokens on every send, so this records the bearer each call
    // would have carried and rejects the first one the way an expired session does.
    const bearers = [];
    bridge.pierreClient = {
      callTool: async ({ name }) => {
        const tokens = await provider.tokens();
        bearers.push(tokens.access_token);
        if (bearers.length === 1) {
          // What the transport actually raises for a dead session: a 401
          // carrying the RFC 9728 challenge.
          throw new McpHttpError(401, 'Unauthorized', {
            wwwAuthenticate:
              'Bearer resource_metadata="http://dravr.test/.well-known/oauth-protected-resource"',
          });
        }
        return {
          content: [{ type: 'text', text: `${name} ran as ${tokens.access_token}` }],
          isError: false,
        };
      },
    };

    try {
      const handler = bridge.mcpServer._requestHandlers.get('tools/call');
      const result = await handler(
        { method: 'tools/call', params: { name: 'get_activities', arguments: {} } },
        { signal: new AbortController().signal },
      );

      expect(bearers).toEqual(['stale-access', jwtFor('user-1')]);
      expect(result.isError).toBe(false);
      expect(result.content[0].text).toBe(`get_activities ran as ${jwtFor('user-1')}`);

      // The refresh token the server just retired is not what the keychain holds.
      expect(provider.allStoredTokens.pierre.refresh_token).toBe('renewed-refresh');
      expect(writes[writes.length - 1].pierre.refresh_token).toBe('renewed-refresh');

      // The refresh presented the stored token, not an already-rotated one.
      const refreshCalls = pierre.requests.filter(
        (r) => r.url === '/oauth2/validate-and-refresh',
      );
      expect(refreshCalls).toHaveLength(2);
      expect(JSON.parse(refreshCalls[1].body).refresh_token).toBe('rotating-refresh');
    } finally {
      await bridge.mcpServer.close();
      await closeServer(pierre.server);
    }
  });
});

describe('failures that are not a dead session', () => {
  /**
   * Build the bridge with a stub tool client that throws `failure` once, then
   * succeeds, and report what the bridge did about it.
   */
  async function runToolCall(failure) {
    // The stored session is live, so nothing rotates unless the bridge decides
    // the session is dead — which is exactly what these tests are about.
    const pierre = await startPierreStub({
      '/oauth2/validate-and-refresh': () => ({
        body: { status: 'valid', expires_in: 3600 },
      }),
    });

    const provider = makeProvider({}, pierre.url);
    const writes = [];
    provider.secureStorage = recordingStorage(writes);
    provider.allStoredTokens = storedSession();

    const bridge = new PierreMcpClient({
      mode: 'oauth',
      pierreServerUrl: pierre.url,
      oauthClientId: 'test-client',
      oauthClientSecret: 'test-secret',
    });
    bridge.log = () => {};
    await bridge.createMcpServer();
    bridge.oauthProvider = provider;

    const bearers = [];
    bridge.pierreClient = {
      callTool: async ({ name }) => {
        const tokens = await provider.tokens();
        bearers.push(tokens.access_token);
        if (bearers.length === 1) {
          throw failure;
        }
        return { content: [{ type: 'text', text: `${name} ran` }], isError: false };
      },
    };

    try {
      const handler = bridge.mcpServer._requestHandlers.get('tools/call');
      const result = await handler(
        { method: 'tools/call', params: { name: 'get_activities', arguments: {} } },
        { signal: new AbortController().signal },
      );
      const refreshCalls = pierre.requests.filter(
        (r) => r.url === '/oauth2/validate-and-refresh',
      );
      return { result, bearers, writes, refreshCalls };
    } finally {
      await bridge.mcpServer.close();
      await closeServer(pierre.server);
    }
  }

  /**
   * A 500 whose text happens to say "authentication" is a broken backend, not a
   * broken session. The bridge used to scan the message for that word and spend
   * the athlete's refresh token on it — burning a single-use rotating token to
   * recover from something a retry could never fix.
   */
  test('a 500 that merely mentions authentication does not refresh the session', async () => {
    const { result, bearers, writes, refreshCalls } = await runToolCall(
      new McpHttpError(500, 'authentication backend unavailable'),
    );

    expect(bearers).toEqual(['stale-access']);
    // One validation, the routine one the handler runs before every tool call.
    // A second would mean the failure was read as a dead session.
    expect(refreshCalls).toHaveLength(1);
    expect(writes).toHaveLength(0);
    expect(result.isError).toBe(true);
    expect(result.content[0].text).toBe(
      'Tool execution failed: authentication backend unavailable',
    );
  });

  /**
   * `provider_auth_required` means the athlete must reconnect Strava, not that
   * their Dravr session died. It arrives as a JSON-RPC -32603 — one of the two
   * codes the old detector read as "auth error", which is what made a stale
   * Strava token trigger a Dravr re-login.
   */
  test('a provider reconnect prompt is passed through, not treated as a dead session', async () => {
    const { result, bearers, refreshCalls } = await runToolCall(
      new McpRpcError(
        -32603,
        "Provider authentication required for 'strava'. Reconnect the provider and retry.",
        { error_code: 'provider_auth_required', provider: 'strava' },
      ),
    );

    expect(bearers).toEqual(['stale-access']);
    expect(refreshCalls).toHaveLength(1);
    expect(result.isError).toBe(true);
    expect(result.content[0].text).toContain('provider');
  });
});

describe('an account that has not accepted the current Terms', () => {
  /**
   * `/mcp` answers a 401 for a valid token whose account owes an acceptance,
   * and validate-and-refresh names why. The bridge must say so, not that the
   * session expired, and drop the session so connecting again reaches the
   * accept page.
   */
  test('the tool call is answered with the accept-the-terms message', async () => {
    const pierre = await startPierreStub({
      '/oauth2/validate-and-refresh': (callNumber) =>
        callNumber === 1
          ? { body: { status: 'valid', expires_in: 3600 } }
          : {
              body: {
                status: 'invalid',
                reason: 'terms_not_accepted',
                requires_full_reauth: true,
              },
            },
    });

    const provider = makeProvider({}, pierre.url);
    const writes = [];
    provider.secureStorage = recordingStorage(writes);
    provider.allStoredTokens = storedSession();

    const bridge = new PierreMcpClient({
      mode: 'oauth',
      pierreServerUrl: pierre.url,
      oauthClientId: 'test-client',
      oauthClientSecret: 'test-secret',
    });
    bridge.log = () => {};
    await bridge.createMcpServer();
    bridge.oauthProvider = provider;

    let calls = 0;
    bridge.pierreClient = {
      callTool: async () => {
        calls += 1;
        throw new McpHttpError(401, 'Unauthorized', {
          wwwAuthenticate:
            'Bearer resource_metadata="http://dravr.test/.well-known/oauth-protected-resource", error="invalid_token", error_description="Accept the current Dravr Terms of Service and Privacy Policy, then authorize this connection again"',
        });
      },
    };

    try {
      const handler = bridge.mcpServer._requestHandlers.get('tools/call');
      const result = await handler(
        { method: 'tools/call', params: { name: 'get_activities', arguments: {} } },
        { signal: new AbortController().signal },
      );

      expect(calls).toBe(1);
      expect(result.isError).toBe(true);
      expect(result.content[0].text).toContain('Terms of Service and Privacy Policy');
      expect(result.content[0].text).toContain('Connect to Dravr');
      expect(result.content[0].text).not.toContain('expired');
      // The session is dropped, so the next connect goes through sign-in and the accept page.
      expect(provider.allStoredTokens.pierre).toBeUndefined();
      expect(bridge.pierreClient).toBeNull();
    } finally {
      await bridge.mcpServer.close();
      await closeServer(pierre.server);
    }
  });

  /**
   * Restoring the stored session happens inside some other call, so only the log
   * hears that Dravr dropped it for the Terms. The reason is kept for the next tool
   * call, and told once.
   */
  test('restoring a session refused for the Terms keeps why for the next tool call', async () => {
    const pierre = await startPierreStub({
      '/oauth2/validate-and-refresh': () => ({
        body: { status: 'invalid', reason: 'terms_not_accepted', requires_full_reauth: true },
      }),
    });
    const provider = makeProvider({}, pierre.url);
    provider.secureStorage = recordingStorage([]);
    provider.allStoredTokens = storedSession();
    try {
      expect(await provider.tokens()).toBeUndefined();
      expect(provider.allStoredTokens.pierre).toBeUndefined();
      expect(provider.takeRefusalNotice()).toContain('Terms of Service and Privacy Policy');
      expect(provider.takeRefusalNotice()).toBeUndefined();
    } finally {
      await closeServer(pierre.server);
    }
  });

  test('a new session clears a kept refusal', async () => {
    const provider = makeProvider();
    provider.secureStorage = recordingStorage([]);
    provider.keepRefusalNotice('stale reason');
    await provider.saveTokens({ access_token: 'fresh', token_type: 'Bearer' });
    expect(provider.takeRefusalNotice()).toBeUndefined();
  });
});
