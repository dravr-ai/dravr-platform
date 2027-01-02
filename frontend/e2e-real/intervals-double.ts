// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A stand-in for the Intervals.icu API: it exchanges a code, names the athlete, and counts the exchanges
// ABOUTME: The server under test reaches it through PIERRE_INTERVALS_ICU_TOKEN_URL and PIERRE_INTERVALS_ICU_API_BASE_URL

import { createServer, type Server } from 'node:http';

/** The port the lane's server is pointed at (`.github/workflows/server-e2e.yml`). */
export const INTERVALS_DOUBLE_PORT = Number(process.env.INTERVALS_DOUBLE_PORT ?? '8099');

const ATHLETE_ID = `${Date.now()}`;

export class IntervalsDouble {
  /** The codes the server exchanged, in order. */
  readonly exchangedCodes: string[] = [];
  private server: Server | undefined;

  async start(): Promise<void> {
    const server = createServer((request, response) => {
      const chunks: Buffer[] = [];
      request.on('data', (chunk: Buffer) => chunks.push(chunk));
      request.on('end', () => {
        const path = (request.url ?? '').split('?')[0];
        const answer = (status: number, body: unknown) => {
          response.writeHead(status, { 'content-type': 'application/json' });
          response.end(JSON.stringify(body));
        };
        if (request.method === 'POST' && path === '/api/oauth/token') {
          const form = new URLSearchParams(Buffer.concat(chunks).toString('utf8'));
          this.exchangedCodes.push(form.get('code') ?? '');
          answer(200, {
            token_type: 'Bearer',
            access_token: 'e2e-intervals-access',
            scope: 'ACTIVITY:READ,WELLNESS:READ,CALENDAR:WRITE,SETTINGS:READ,LIBRARY:WRITE',
            athlete: { id: ATHLETE_ID, name: 'E2E Athlete' },
          });
        } else if (/^\/api\/v1\/athlete\/[^/]+$/.test(path)) {
          answer(200, { id: `i${ATHLETE_ID}`, name: 'E2E Athlete' });
        } else if (request.method === 'GET') {
          answer(200, []);
        } else {
          answer(200, {});
        }
      });
    });
    await new Promise<void>((resolve, reject) => {
      server.once('error', reject);
      server.listen(INTERVALS_DOUBLE_PORT, '127.0.0.1', resolve);
    });
    this.server = server;
  }

  async stop(): Promise<void> {
    const server = this.server;
    this.server = undefined;
    if (!server) {
      return;
    }
    await new Promise<void>((resolve) => {
      server.close(() => resolve());
      server.closeAllConnections();
    });
  }
}
