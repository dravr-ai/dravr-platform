// ABOUTME: Tests for bridge.js, the content script that relays app.dravr.ai's window messages to a port into the extension
// ABOUTME: Runs the classic script's source against a fake window and runtime under `bun test extensions/dravr-signin` (carnet#1617)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { beforeEach, describe, expect, it } from 'bun:test';

const SOURCE = readFileSync(join(import.meta.dir, 'bridge.js'), 'utf8');
const ORIGIN = 'https://app.dravr.ai';

/** A minimal event: listeners, and a way for the test to fire it. */
function event() {
  const listeners = [];
  return { addListener: (l) => listeners.push(l), fire: (...args) => listeners.forEach((l) => l(...args)) };
}

let win;
let posted;
let ports;
let globals;

/** A fresh page: its window, and the globals its content scripts share. */
function page() {
  posted = [];
  ports = [];
  const listeners = new Set();
  win = {
    location: { origin: ORIGIN },
    addEventListener: (type, l) => type === 'message' && listeners.add(l),
    removeEventListener: (type, l) => type === 'message' && listeners.delete(l),
    postMessage: (data, targetOrigin) => posted.push({ data, targetOrigin }),
    dispatch: (data, { origin = ORIGIN, source } = {}) =>
      [...listeners].forEach((l) => l({ data, origin, source: source === undefined ? win : source })),
    listeners: () => listeners.size,
  };
  globals = {};
}

/** An extension's runtime, whose ports land in `ports`; `id` is gone once its context is invalidated. */
function runtime(id = 'dravr') {
  return {
    id,
    connect: ({ name }) => {
      const port = { name, sent: [], disconnected: false, onMessage: event(), onDisconnect: event() };
      port.postMessage = (message) => port.sent.push(message);
      port.disconnect = () => {
        port.disconnected = true;
      };
      ports.push(port);
      return port;
    },
  };
}

/** Run bridge.js in the current page as a browser runs a content script: with `window` and `chrome` as globals. */
function inject(api, { withBrowser = false } = {}) {
  globals.chrome = withBrowser ? undefined : api;
  globals.browser = withBrowser ? api : undefined;
  const run = new Function('window', 'chrome', 'browser', 'globalThis', SOURCE);
  run(win, globals.chrome, globals.browser, globals);
}

/** A fresh page with bridge.js loaded once. */
function load({ withBrowser = false } = {}) {
  page();
  inject({ runtime: runtime() }, { withBrowser });
}

const toExtension = (session, kind, payload) => ({ channel: 'dravr-signin', to: 'extension', session, kind, payload });

describe('bridge.js', () => {
  beforeEach(() => load());

  it('opens a port for a session and confirms it to the page', () => {
    win.dispatch(toExtension('s1', 'open'));
    expect(ports.map((port) => port.name)).toEqual(['dravr-signin']);
    expect(posted).toEqual([
      { data: { channel: 'dravr-signin', to: 'page', session: 's1', kind: 'opened', payload: undefined }, targetOrigin: ORIGIN },
    ]);
  });

  it('carries the page message onto the port, and the port answer back to the page', () => {
    win.dispatch(toExtension('s1', 'open'));
    win.dispatch(toExtension('s1', 'message', { type: 'ping' }));
    expect(ports[0].sent).toEqual([{ type: 'ping' }]);
    ports[0].onMessage.fire({ type: 'pong', version: '0.1.0' });
    expect(posted.at(-1).data).toEqual({
      channel: 'dravr-signin',
      to: 'page',
      session: 's1',
      kind: 'message',
      payload: { type: 'pong', version: '0.1.0' },
    });
  });

  it('closes the port when the page closes the session, and tells the page when the extension does', () => {
    win.dispatch(toExtension('s1', 'open'));
    win.dispatch(toExtension('s1', 'close'));
    expect(ports[0].disconnected).toBe(true);

    win.dispatch(toExtension('s2', 'open'));
    ports[1].onDisconnect.fire();
    expect(posted.at(-1).data.kind).toBe('closed');
    expect(posted.at(-1).data.session).toBe('s2');
  });

  it('relays nothing from another frame, another origin or another channel', () => {
    win.dispatch(toExtension('s1', 'open'), { source: {} });
    win.dispatch(toExtension('s1', 'open'), { origin: 'https://evil.test' });
    win.dispatch({ ...toExtension('s1', 'open'), channel: 'other' });
    win.dispatch({ ...toExtension('s1', 'open'), to: 'page' });
    expect(ports).toEqual([]);
    expect(posted).toEqual([]);
  });

  it("uses Firefox's browser namespace when it is there", () => {
    load({ withBrowser: true });
    win.dispatch(toExtension('s1', 'open'));
    expect(ports.length).toBe(1);
  });

  // The install injects it into the app.dravr.ai tabs already open, where
  // the manifest's own injection may have run too (carnet#1617).
  it('relays each exchange once when it is injected twice by the same extension', () => {
    page();
    const api = { runtime: runtime() };
    inject(api);
    inject(api);
    expect(win.listeners()).toBe(1);

    win.dispatch(toExtension('s1', 'open'));
    expect(ports.length).toBe(1);
    expect(posted.filter((message) => message.data.kind === 'opened')).toHaveLength(1);
  });

  it('takes over from a copy an update left behind, whose extension context is gone', () => {
    page();
    const stale = { runtime: runtime() };
    inject(stale);
    // The update invalidates the old context: its runtime loses its id.
    stale.runtime.id = undefined;
    const updated = { runtime: runtime('dravr-updated') };
    inject(updated);
    expect(win.listeners()).toBe(1);

    win.dispatch(toExtension('s1', 'open'));
    expect(ports.length).toBe(1);
    expect(posted.filter((message) => message.data.kind === 'opened')).toHaveLength(1);
  });

  it('reads a context whose runtime throws on access as gone', () => {
    page();
    const stale = { runtime: runtime() };
    inject(stale);
    Object.defineProperty(stale.runtime, 'id', {
      get: () => {
        throw new Error('Extension context invalidated.');
      },
    });
    inject({ runtime: runtime('dravr-updated') });
    expect(win.listeners()).toBe(1);
  });
});
