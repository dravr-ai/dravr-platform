// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Server lifecycle management helper for integration tests
// ABOUTME: Starts, monitors health, and cleanly shuts down Pierre MCP server instances
//
// Licensed under either of Apache License, Version 2.0 or MIT License at your option.
// Copyright (c) 2026 dravr.ai

const { spawn } = require('child_process');
const path = require('path');
const { TestConfig } = require('./fixtures');
const { firstPartySignIn } = require('../../../scripts/auth/first-party-sign-in');
const { currentLegalAcceptance } = require('./legal-acceptance');

// Use native fetch (Node 18+) or dynamic import for node-fetch
const fetch = global.fetch || (async (...args) => {
  const nodeFetch = await import('node-fetch');
  return nodeFetch.default(...args);
});

/**
 * Ensures Pierre MCP server is running
 * - In CI: Always starts fresh server
 * - Locally: Uses existing server if available
 */
async function ensureServerRunning(config = {}) {
  const port = config.port || process.env.PIERRE_SERVER_PORT || process.env.HTTP_PORT || process.env.MCP_PORT || 8081;
  const healthUrl = `http://localhost:${port}/health`;

  // Reuse an already-running server. The integration/e2e runs start ONE shared
  // server in jest globalSetup; locally a dev may already have one up. Starting a
  // fresh server per suite races server lifecycles on the shared port (bind
  // failures + cold-start health-check timeouts) — see test/helpers/global-setup.js.
  if (await isHealthy(healthUrl)) {
    console.log('✅ Using running Pierre server');
    const databaseUrl = config.database || TestConfig.testDatabase;
    // The encryption key MUST match the running server's; otherwise pierre-cli
    // refuses to open the DB ("Encryption key mismatch") and promotion fails.
    const encryptionKey = config.encryptionKey || TestConfig.testEncryptionKey;
    const testToken = await registerAndGetToken(port, databaseUrl, encryptionKey);
    try {
      await liftSignupCeilings(port, databaseUrl, encryptionKey);
    } catch (error) {
      throw new Error(`Sign-up ceilings not lifted on the running server: ${error.message}`, { cause: error });
    }
    return { process: null, port, logs: [], testToken, cleanup: null };
  }

  console.log('🚀 Starting Pierre server for tests...');
  return await startServer({ port, ...config });
}

/**
 * Whether a server answers at `healthUrl`. Only this probe may fail quietly:
 * an error past it is the running server's, never a reason to start another.
 */
async function isHealthy(healthUrl) {
  try {
    const response = await fetch(healthUrl, { signal: AbortSignal.timeout(2000) });
    return response.ok;
  } catch (error) {
    return false;
  }
}

/**
 * Start Pierre MCP server for testing
 */
async function startServer(config) {
  const port = config.port || process.env.HTTP_PORT || process.env.MCP_PORT || 8081;

  // Try multiple possible locations for the server binary
  // Supports: explicit config, relative paths from sdk/test/helpers/, and PIERRE_SERVER_BINARY env var
  const possiblePaths = [
    config.binaryPath,
    process.env.PIERRE_SERVER_BINARY,
    path.join(__dirname, '../../../target/debug/pierre-mcp-server'),
    path.join(__dirname, '../../../target/release/pierre-mcp-server')
  ].filter(Boolean);

  let serverPath = null;
  const fs = require('fs');
  for (const testPath of possiblePaths) {
    if (fs.existsSync(testPath)) {
      serverPath = testPath;
      break;
    }
  }

  if (!serverPath) {
    throw new Error('Pierre server binary not found. Please run: cargo build --bin pierre-mcp-server');
  }

  // Default to the shared file-backed test DB (NOT in-memory): the coach seed
  // runs pierre-cli as a SEPARATE process, which can only reach a file-backed
  // DB. An in-memory default skips the seed → the test user is a plain athlete
  // → tools/list returns the athlete's subset.
  const databaseUrl = config.database || TestConfig.testDatabase;
  const encryptionKey = config.encryptionKey || 'rEFe91l6lqLahoyl9OSzum9dKa40VvV5RYj8bHGNTeo=';
  const env = {
    ...process.env,
    HTTP_PORT: port.toString(),
    DATABASE_URL: databaseUrl,
    // Integration tests register users over HTTP, which default to "Pending" (admin
    // approval). Auto-approve so the issued token belongs to an Active user and
    // authenticates against /mcp (which rejects non-Active users with 401, RFC 9728).
    AUTO_APPROVE_USERS: 'true',
    // Every suite registers its users from this one loopback address, so the
    // per-address sign-up window (5 a minute in production) would refuse most
    // of them; the window itself is pinned by the server's own tests.
    SIGN_UP_RATE_LIMIT_RPM: '100000',
    PIERRE_MASTER_ENCRYPTION_KEY: encryptionKey,
    PIERRE_JWT_SECRET: config.jwtSecret || 'test_jwt_secret_for_automated_tests_only',
    PIERRE_RSA_KEY_SIZE: '2048', // Use smaller key size for faster test startup
    RUST_LOG: config.logLevel || 'info'
  };

  // CRITICAL: UNSET the Resend config so the auto-approval "account approved" email
  // is never actually sent. AUTO_APPROVE_USERS above approves each registered
  // sdk-test-*@example.com user, which would otherwise fire a real Resend email
  // (bouncing/delaying and flooding the Resend dashboard). The server builds its
  // email service only when RESEND_API_KEY is set, and `env::var().ok()` treats an
  // empty string as Some("") — so we must DELETE the inherited vars, not blank them.
  delete env.RESEND_API_KEY;
  delete env.RESEND_FROM_EMAIL;

  const serverProcess = spawn(serverPath, [], {
    env,
    stdio: process.env.DEBUG ? 'inherit' : 'pipe',
    detached: false
  });

  const logs = [];
  if (serverProcess.stdout) {
    serverProcess.stdout.on('data', (data) => {
      logs.push(data.toString());
      if (process.env.DEBUG) {
        console.log(`[Server]: ${data}`);
      }
    });
  }

  if (serverProcess.stderr) {
    serverProcess.stderr.on('data', (data) => {
      logs.push(data.toString());
      if (process.env.DEBUG) {
        console.error(`[Server Error]: ${data}`);
      }
    });
  }

  serverProcess.on('error', (error) => {
    console.error(`❌ Failed to start server: ${error.message}`);
  });

  try {
    // Generous timeout: globalSetup starts the one shared server for the whole
    // run, so a slow cold boot here would otherwise fail every suite at once.
    await waitForHealth(`http://localhost:${port}/health`, 90000);
  } catch (error) {
    serverProcess.kill('SIGKILL');
    console.error('Server logs:', logs.join('\n'));
    throw error;
  }

  // Register a test user and get a real RS256 JWT token for authenticated tests
  const testToken = await registerAndGetToken(port, databaseUrl, encryptionKey);

  return {
    process: serverProcess,
    port,
    logs,
    testToken,
    cleanup: async () => {
      return new Promise((resolve) => {
        serverProcess.on('exit', resolve);
        serverProcess.kill('SIGTERM');
        setTimeout(() => {
          if (!serverProcess.killed) {
            serverProcess.kill('SIGKILL');
          }
          resolve();
        }, 5000);
      });
    }
  };
}

/**
 * The pierre-cli binary every helper runs: PIERRE_CLI_BINARY when set (CI hands
 * over a prebuilt release CLI), else a local debug build, else a local release
 * build. Null when none exists.
 */
function findPierreCli() {
  const fs = require('fs');
  const candidates = [
    process.env.PIERRE_CLI_BINARY,
    path.join(__dirname, '../../../target/debug/pierre-cli'),
    path.join(__dirname, '../../../target/release/pierre-cli')
  ].filter(Boolean);
  return candidates.find((p) => fs.existsSync(p)) || null;
}

/**
 * Run one pierre-cli command against the shared file-backed test database.
 */
function runPierreCli(cliPath, args, databaseUrl, encryptionKey) {
  return new Promise((resolve, reject) => {
    const proc = spawn(cliPath, args, {
      env: {
        ...process.env,
        DATABASE_URL: databaseUrl,
        PIERRE_MASTER_ENCRYPTION_KEY: encryptionKey || process.env.PIERRE_MASTER_ENCRYPTION_KEY,
        RUST_LOG: 'warn'
      },
      stdio: 'pipe'
    });

    let stderr = '';
    proc.stderr.on('data', (d) => {
      stderr += d.toString();
    });
    proc.on('error', reject);
    proc.on('close', (code) => {
      if (code === 0) {
        resolve();
      } else {
        reject(new Error(`pierre-cli ${args.slice(0, 2).join(' ')} failed (code ${code}):\n${stderr}`));
      }
    });
  });
}

/**
 * The coach-home seeder's coach password (pierre-seeders coach_home.rs,
 * COACH_PASSWORD): a dev-fixture value, never a real credential.
 */
const SEEDED_COACH_PASSWORD = 'CoachHome1234';

/**
 * Seed `email` as a human coach with demo members via pierre-cli, the account
 * `packages/mcp-types` is generated from (server-e2e.yml, SDK_COACH_EMAIL).
 *
 * `tools/list` on /mcp is listed by role (carnet#1511): an admin is offered
 * every tool, the first-party-only ones included, and a coach the coach's
 * list, which is what the generated types describe. So the suite signs in as
 * a coach the seeder creates, on the plan the seeder gives it, exactly as the
 * generator does. The CLI writes directly to the shared file-backed SQLite DB
 * the server reads, before the coach first lists tools.
 *
 * Returns false for in-memory databases, which are private to the server
 * process and unreachable from a separate CLI invocation.
 */
async function seedCoach(email, databaseUrl, encryptionKey) {
  if (!databaseUrl || databaseUrl.includes(':memory:')) {
    console.warn(`⚠️ DATABASE_URL is in-memory (${databaseUrl}); cannot seed ${email} as a coach from CLI`);
    return false;
  }

  const cliPath = findPierreCli();
  if (!cliPath) {
    throw new Error('pierre-cli binary not found. Please run: cargo build --bin pierre-cli');
  }

  await runPierreCli(
    cliPath,
    ['seed', 'coach-home', '--coach-email', email, '--model', 'sdk-test'],
    databaseUrl,
    encryptionKey
  );
  console.log(`🧑‍🏫 Seeded ${email} as a coach with demo members (the generated roster)`);
  return true;
}

/**
 * Lift the sign-up ceilings, as an admin would: the suites open more accounts
 * in a minute than strangers may in an hour. The ceilings themselves are
 * pinned by the server's own tests. An in-memory database has no admin the CLI
 * can create, and keeps them.
 */
async function liftSignupCeilings(port, databaseUrl, encryptionKey) {
  const cliPath = findPierreCli();
  if (!databaseUrl || databaseUrl.includes(':memory:') || !cliPath) {
    return;
  }
  const email = `sdk-admin-${Date.now()}@example.com`;
  const password = 'SdkAdminPassword123!';
  await runPierreCli(
    cliPath,
    ['user', 'create', '--email', email, '--password', password, '--locale', 'en', '--accept-terms'],
    databaseUrl,
    encryptionKey
  );
  const baseUrl = `http://localhost:${port}`;
  const session = await firstPartySignIn({ baseUrl, email, password });
  const response = await fetch(`${baseUrl}/api/admin/settings/signup`, {
    method: 'PUT',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${session.access_token}`
    },
    body: JSON.stringify({ daily_limit: 0, hourly_limit: 0 })
  });
  if (!response.ok) {
    throw new Error(`PUT /api/admin/settings/signup answered ${response.status}: ${await response.text()}`);
  }
}

/**
 * Issue an API key for the signed-in user behind `sessionToken`.
 *
 * `/mcp` takes the athlete's API key or a delegated OAuth grant, never the
 * app's own session token (carnet#768).
 */
async function issueApiKey(baseUrl, sessionToken) {
  const response = await fetch(`${baseUrl}/api/keys`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${sessionToken}`
    },
    body: JSON.stringify({ name: 'SDK test bridge' })
  });
  if (response.status !== 201) {
    throw new Error(`API key creation failed (${response.status}): ${await response.text()}`);
  }
  const { api_key: apiKey } = await response.json();
  if (!apiKey) {
    throw new Error('API key response carried no key');
  }
  return apiKey;
}

/**
 * Seed a coach with demo members and login to get a real RS256 JWT token. The
 * server uses RS256 (RSA) JWT validation, so test tokens must come from the
 * actual server login endpoint rather than being locally generated. The coach
 * is offered the generated roster (see seedCoach). With an in-memory database
 * the CLI cannot reach, a plain registered user is used instead.
 */
async function registerAndGetToken(port, databaseUrl, encryptionKey) {
  const baseUrl = `http://localhost:${port}`;
  const testEmail = `sdk-test-${Date.now()}@example.com`;
  let testPassword = SEEDED_COACH_PASSWORD;

  if (!(await seedCoach(testEmail, databaseUrl, encryptionKey))) {
    testPassword = 'SdkTestPassword123!';
    try {
      const registerResponse = await fetch(`${baseUrl}/api/auth/register`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          email: testEmail,
          password: testPassword,
          display_name: 'SDK Test User',
          legal_acceptance: await currentLegalAcceptance(baseUrl)
        })
      });

      if (registerResponse.ok) {
        const registered = await registerResponse.json();
        console.log(`📋 Registered ${testEmail} (user_status=${registered.user_status})`);
      } else {
        const errorText = await registerResponse.text();
        console.warn(`⚠️ Registration returned ${registerResponse.status}: ${errorText}`);
      }
    } catch (error) {
      console.warn(`⚠️ Registration failed: ${error.message}`);
    }
  }

  // Sign in as the mobile app does — hosted login page, authorization code,
  // PKCE (the password grant is gone, carnet#787) — for an RS256 session JWT.
  try {
    const tokenData = await firstPartySignIn({ baseUrl, email: testEmail, password: testPassword });
    console.log('✅ Test user authenticated with RS256 JWT');
    // /mcp refuses a first-party session token (carnet#768), so the bridge
    // is handed the athlete's own API key, issued from that session — the
    // credential a user pastes into an MCP client.
    const apiKey = await issueApiKey(baseUrl, tokenData.access_token);
    return {
      access_token: apiKey,
      token_type: tokenData.token_type || 'Bearer',
      expires_in: tokenData.expires_in || 86400,
      scope: tokenData.scope || 'read:fitness write:fitness',
      saved_at: Math.floor(Date.now() / 1000)
    };
  } catch (error) {
    console.warn(`⚠️ Login failed: ${error.message}`);
  }

  // Fallback: return a placeholder token (tests that require auth will fail with clear errors)
  console.warn('⚠️ Could not get RS256 token - tests requiring auth will fail');
  return {
    access_token: 'INVALID_NO_RS256_TOKEN_AVAILABLE',
    token_type: 'Bearer',
    expires_in: 3600,
    scope: 'read:fitness write:fitness',
    saved_at: Math.floor(Date.now() / 1000)
  };
}

/**
 * Wait for server health check to pass
 */
async function waitForHealth(url, timeout = 30000) {
  const startTime = Date.now();

  while (Date.now() - startTime < timeout) {
    try {
      const controller = new AbortController();
      const fetchTimeout = setTimeout(() => controller.abort(), 1000);
      const response = await fetch(url, { signal: controller.signal });
      clearTimeout(fetchTimeout);

      if (response.ok) {
        console.log('✅ Server health check passed');
        return;
      }
    } catch (error) {
      // Not ready yet
    }
    await sleep(500);
  }

  throw new Error(`Server health check failed after ${timeout}ms`);
}

function sleep(ms) {
  return new Promise(resolve => setTimeout(resolve, ms));
}

module.exports = {
  ensureServerRunning,
  startServer,
  registerAndGetToken,
  issueApiKey,
  findPierreCli,
  seedCoach,
  waitForHealth,
  sleep
};
