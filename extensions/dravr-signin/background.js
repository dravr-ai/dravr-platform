// ABOUTME: The extension's service worker: opens a provider's sign-in in a real tab and hands its cookies to the Dravr page that asked
// ABOUTME: Reached through bridge.js on app.dravr.ai over a port the page keeps alive, in Chrome and Firefox alike (carnet#1617)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import {
  NOTICE_KEY,
  SIGN_IN_TIMEOUT_MS,
  isSignedIn,
  noticeAccepted,
  signInRequest,
  wireCookie,
} from './signin.js';

// Firefox's `browser` namespace answers with promises; Chrome's `chrome` does
// too under MV3.
const api = globalThis.browser ?? globalThis.chrome;

const VERSION = api.runtime.getManifest().version;

/** The page whose content script (bridge.js) may open a port: Dravr's app only. */
const DRAVR_ORIGIN = 'https://app.dravr.ai';

/** The port name bridge.js opens. */
const CHANNEL = 'dravr-signin';

/** The page that says what the extension reads and asks the athlete to accept it. */
const NOTICE_URL = api.runtime.getURL('notice.html');

// A new install opens the notice at once, so the athlete reads what the
// extension does before Dravr ever asks it for a sign-in. An install or an
// update also brings bridge.js into the app.dravr.ai tabs already open: a
// browser runs a manifest's content script only in pages loaded after it, and
// the athlete who adds the extension from a failed sign-in comes back to a
// page that asks for it again without reloading (carnet#1617).
api.runtime.onInstalled.addListener(({ reason }) => {
  if (reason === 'install') api.tabs.create({ url: NOTICE_URL, active: true }).catch(() => {});
  if (reason === 'install' || reason === 'update') void injectBridge();
});

/**
 * Run bridge.js in every open tab of Dravr's app. A tab that refuses (still
 * loading, or closed meanwhile) gets it from the manifest when it loads; a
 * tab that already runs it keeps its one copy (bridge.js guards against a
 * second run).
 */
async function injectBridge() {
  let tabs;
  try {
    tabs = await api.tabs.query({ url: `${DRAVR_ORIGIN}/*` });
  } catch {
    return;
  }
  await Promise.all(
    tabs.map((tab) =>
      api.scripting.executeScript({ target: { tabId: tab.id }, files: ['bridge.js'] }).catch(() => {}),
    ),
  );
}

/**
 * bridge.js, the content script on app.dravr.ai, opens a port for the page
 * and relays its messages. One message per port:
 * - `{type: 'ping'}`: answered `{type: 'pong', version}`, so the page knows
 *   the extension is installed.
 * - `{type: 'signin', provider, loginUrl, successPatterns, cookieDomain}`:
 *   the provider's sign-in opens in a tab of this browser. Once the tab lands
 *   signed in, the provider's cookies are read, the tab closes and the page
 *   receives `{type: 'signed_in', cookies}`; a tab closed first, a refused
 *   request or the timeout answers `{type: 'failed', reason}`. Until the
 *   athlete has accepted the notice, the notice opens first: accepting it
 *   starts the sign-in, closing it answers `declined`.
 *
 * The page sends `{type: 'keepalive'}` every 20 s while it waits: a message
 * on the port keeps this service worker from being put to sleep mid sign-in.
 */
api.runtime.onConnect.addListener((port) => {
  if (port.name !== CHANNEL || !fromDravr(port.sender)) {
    port.disconnect();
    return;
  }
  let sign = null;
  port.onMessage.addListener((message) => {
    if (message?.type === 'ping') {
      port.postMessage({ type: 'pong', version: VERSION });
      return;
    }
    if (message?.type === 'keepalive' || sign) return;
    const request = signInRequest(message);
    if (!request) {
      port.postMessage({ type: 'failed', reason: 'refused' });
      return;
    }
    sign = afterNotice(port, () => runSignIn(request, port));
  });
  port.onDisconnect.addListener(() => {
    sign?.abandon();
  });
});

/** Whether `sender` is bridge.js running in a tab of Dravr's app. */
function fromDravr(sender) {
  const url = sender?.url ?? sender?.tab?.url;
  if (typeof url !== 'string') return false;
  try {
    return new URL(url).origin === DRAVR_ORIGIN;
  } catch {
    return false;
  }
}

/** Post `answer` to the page on `port`, unless the page has already left. */
function tell(port, answer) {
  try {
    port.postMessage(answer);
  } catch {
    // The page left before the answer: nothing to tell.
  }
}

/**
 * Run `start` once the athlete has accepted the notice: at once when they
 * already have, otherwise after they accept it in the notice tab this opens.
 * Closing that tab answers `port` `declined`. Answers what `start` answers,
 * so the caller can abandon either step.
 */
function afterNotice(port, start) {
  let step = null;
  let abandoned = false;
  api.storage.local.get(NOTICE_KEY).then(
    (stored) => {
      if (abandoned) return;
      step = noticeAccepted(stored) ? start() : askNotice(port, () => (step = start()));
    },
    () => {
      if (!abandoned) tell(port, { type: 'failed', reason: 'storage_unreadable' });
    },
  );
  return {
    abandon() {
      abandoned = true;
      step?.abandon();
    },
  };
}

/** Open the notice and call `onAccepted` once the athlete accepts it, closing the notice tab. */
function askNotice(port, onAccepted) {
  let tabId = null;
  let done = false;
  const stop = () => {
    done = true;
    api.storage.onChanged.removeListener(onChanged);
    api.tabs.onRemoved.removeListener(onRemoved);
  };
  const onChanged = (changes, area) => {
    if (done || area !== 'local' || !noticeAccepted({ [NOTICE_KEY]: changes[NOTICE_KEY]?.newValue })) return;
    stop();
    if (tabId !== null) api.tabs.remove(tabId).catch(() => {});
    onAccepted();
  };
  const onRemoved = (id) => {
    if (done || id !== tabId) return;
    stop();
    tell(port, { type: 'failed', reason: 'declined' });
  };
  api.storage.onChanged.addListener(onChanged);
  api.tabs.onRemoved.addListener(onRemoved);
  api.tabs.create({ url: NOTICE_URL, active: true }).then(
    (tab) => {
      tabId = tab.id;
    },
    () => {
      if (done) return;
      stop();
      tell(port, { type: 'failed', reason: 'tab_unopened' });
    },
  );
  return {
    abandon() {
      if (!done) stop();
    },
  };
}

/** Open `request`'s sign-in in a tab and answer `port` once it ends. */
function runSignIn(request, port) {
  let tabId = null;
  let done = false;

  const finish = (answer) => {
    if (done) return;
    done = true;
    api.tabs.onUpdated.removeListener(onUpdated);
    api.tabs.onRemoved.removeListener(onRemoved);
    clearTimeout(timer);
    tell(port, answer);
  };

  const onUpdated = (id, change, tab) => {
    if (id !== tabId || done) return;
    const href = change.url ?? tab.url;
    if (!href || !isSignedIn(href, request)) return;
    api.cookies.getAll({ domain: request.cookieDomain }).then(
      (cookies) => {
        finish({ type: 'signed_in', provider: request.provider, cookies: cookies.map(wireCookie) });
        api.tabs.remove(id).catch(() => {});
      },
      () => finish({ type: 'failed', reason: 'cookies_unreadable' }),
    );
  };

  const onRemoved = (id) => {
    if (id === tabId) finish({ type: 'failed', reason: 'closed' });
  };

  const timer = setTimeout(() => {
    finish({ type: 'failed', reason: 'timeout' });
    if (tabId !== null) api.tabs.remove(tabId).catch(() => {});
  }, SIGN_IN_TIMEOUT_MS);

  api.tabs.onUpdated.addListener(onUpdated);
  api.tabs.onRemoved.addListener(onRemoved);
  api.tabs.create({ url: request.loginUrl, active: true }).then(
    (tab) => {
      tabId = tab.id;
      // Already signed in to the provider: the sign-in page redirects at once.
      if (tab.url && isSignedIn(tab.url, request)) onUpdated(tab.id, {}, tab);
    },
    () => finish({ type: 'failed', reason: 'tab_unopened' }),
  );

  return {
    abandon() {
      if (done) return;
      done = true;
      api.tabs.onUpdated.removeListener(onUpdated);
      api.tabs.onRemoved.removeListener(onRemoved);
      clearTimeout(timer);
    },
  };
}
