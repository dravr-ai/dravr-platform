// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the helper that reuses a running server: a failed setup step fails the run with its own message
// ABOUTME: Only an unanswered health probe means "no server", which is what starts one

const fs = require('fs');
const http = require('http');
const os = require('os');
const path = require('path');
const { ensureServerRunning } = require('../helpers/server');

/** A stand-in for pierre-cli: seeds the coach, and cannot create an admin. */
const CLI_WITHOUT_ADMINS = `#!/bin/sh
if [ "$1" = "user" ]; then
  echo "the admin was not created" >&2
  exit 1
fi
exit 0
`;

describe('ensureServerRunning', () => {
  let dir;
  let server;
  let port;
  const saved = {
    cli: process.env.PIERRE_CLI_BINARY,
    binary: process.env.PIERRE_SERVER_BINARY
  };

  beforeEach(async () => {
    dir = fs.mkdtempSync(path.join(os.tmpdir(), 'server-helper-'));
    const cli = path.join(dir, 'pierre-cli');
    fs.writeFileSync(cli, CLI_WITHOUT_ADMINS, { mode: 0o755 });
    process.env.PIERRE_CLI_BINARY = cli;
    // A second server would be this one, which exits at once.
    process.env.PIERRE_SERVER_BINARY = '/usr/bin/false';

    // Healthy, and refusing everything else.
    server = http.createServer((request, response) => {
      response.statusCode = request.url === '/health' ? 200 : 404;
      response.end('{}');
    });
    await new Promise((resolve) => server.listen(0, resolve));
    port = server.address().port;
  });

  afterEach(async () => {
    await new Promise((resolve) => server.close(resolve));
    fs.rmSync(dir, { recursive: true, force: true });
    for (const [name, value] of [
      ['PIERRE_CLI_BINARY', saved.cli],
      ['PIERRE_SERVER_BINARY', saved.binary]
    ]) {
      if (value === undefined) {
        delete process.env[name];
      } else {
        process.env[name] = value;
      }
    }
  });

  test('fails with its own message when the sign-up ceilings cannot be lifted', async () => {
    await expect(
      ensureServerRunning({ port, database: `sqlite:${path.join(dir, 'test.db')}` })
    ).rejects.toThrow(/Sign-up ceilings not lifted.*\n?.*the admin was not created/s);
  });
});
