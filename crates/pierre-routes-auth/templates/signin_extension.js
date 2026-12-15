// ABOUTME: The hosted pages' side of the Dravr sign-in extension: whether this browser can run it, whether it is installed, a sign-in through it
// ABOUTME: Speaks the window.postMessage bridge protocol of frontend/src/utils/signinExtension.ts and extensions/dravr-signin/bridge.js (carnet#1617)
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
//
// Embedded by the hosted sign-in and connect pages before their own script,
// which reads it as `window.DravrSigninExtension`. A classic script: no
// import, no export.
(function () {
    'use strict';

    // The channel the extension's content script relays on.
    const CHANNEL = 'dravr-signin';
    // How long the extension has to answer before it counts as absent.
    const PING_TIMEOUT_MS = 800;
    // How often a waiting page tells the extension it is still there.
    const KEEPALIVE_MS = 20000;

    // The store this browser installs the extension from: 'chrome', 'edge' or
    // 'firefox' on a desktop browser that runs it, else null (Safari, Opera,
    // a phone, a tablet, an unknown browser).
    //
    // The same rule as `signinExtensionBrowser` in
    // packages/shared-constants/src/connect-plan.ts, which the web app reads.
    // It is repeated here because this classic script runs in a page the
    // server renders, which cannot import that package; keep the two alike.
    function browserKind(userAgent) {
        const ua = userAgent || '';
        if (/Android|iPhone|iPad|iPod|Mobile/i.test(ua)) return null;
        if (/\bEdg\//.test(ua)) return 'edge';
        if (/\bFirefox\//.test(ua)) return 'firefox';
        if (/\b(?:OPR|Opera)\//.test(ua)) return null;
        if (/\bChrome\//.test(ua)) return 'chrome';
        return null;
    }

    // Whether this is an iPhone or iPad, where the Dravr app signs in on the
    // provider's own page: no extension runs on a phone (carnet#2065). The
    // same rule as `dravrAppDevice` in
    // packages/shared-constants/src/connect-plan.ts; keep the two alike.
    // iPadOS Safari presents as a Mac: a Mac agent on a touch screen is an iPad.
    function appDevice(userAgent, maxTouchPoints) {
        const agent = userAgent || '';
        return /iPhone|iPad|iPod/i.test(agent) || (/Macintosh/i.test(agent) && (maxTouchPoints || 0) > 1);
    }

    // The link that opens the Dravr app's own sign-in for `target`, the
    // provider key the sign-in routes use (`dravrAppConnectLink`).
    function appConnectLink(target) {
        return 'dravr://connect/' + encodeURIComponent(target);
    }

    // The brand a `browserKind` answer is shown as, never translated: the
    // install button names the browser the extension is added to. The same
    // names as `SIGNIN_EXTENSION_BROWSER_NAMES` in shared-constants' brands.ts, repeated
    // for the reason `browserKind` is; keep the two alike. A page asks only
    // once `browserKind` named a browser.
    const BROWSER_NAMES = { chrome: 'Chrome', edge: 'Edge', firefox: 'Firefox' };
    function browserName(kind) {
        return BROWSER_NAMES[kind];
    }

    function newSession() {
        if (window.crypto && typeof window.crypto.randomUUID === 'function') {
            return window.crypto.randomUUID();
        }
        const bytes = new Uint8Array(16);
        window.crypto.getRandomValues(bytes);
        return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
    }

    // One exchange with the extension, through its content script. Nothing
    // answers when it is not installed; a port the content script has not
    // confirmed in time reads as closed.
    function openPort(onMessage, onClosed) {
        const session = newSession();
        let open = true;
        const send = (kind, payload) => window.postMessage(
            { channel: CHANNEL, to: 'extension', session: session, kind: kind, payload: payload },
            window.location.origin,
        );
        const close = () => {
            if (!open) return;
            open = false;
            clearTimeout(unconfirmed);
            window.removeEventListener('message', listen);
        };
        const listen = (event) => {
            if (event.source !== window || event.origin !== window.location.origin) return;
            const data = event.data;
            if (!data || data.channel !== CHANNEL || data.to !== 'page' || data.session !== session) return;
            if (data.kind === 'opened') {
                clearTimeout(unconfirmed);
            } else if (data.kind === 'message' && data.payload) {
                onMessage(data.payload);
            } else if (data.kind === 'closed') {
                close();
                onClosed();
            }
        };
        const unconfirmed = setTimeout(() => {
            close();
            onClosed();
        }, PING_TIMEOUT_MS);
        window.addEventListener('message', listen);
        send('open');
        return {
            post: (message) => { if (open) send('message', message); },
            disconnect: () => {
                if (!open) return;
                send('close');
                close();
            },
        };
    }

    // The installed extension's version, or null when it does not answer.
    function detect() {
        return new Promise((resolve) => {
            let settled = false;
            const settle = (version) => {
                if (settled) return;
                settled = true;
                clearTimeout(timer);
                port.disconnect();
                resolve(version);
            };
            const port = openPort(
                (answer) => { if (answer.type === 'pong') settle(answer.version || ''); },
                () => settle(null),
            );
            const timer = setTimeout(() => settle(null), PING_TIMEOUT_MS);
            port.post({ type: 'ping' });
        });
    }

    // Run `entry`'s sign-in (one provider of GET /api/providers/browser-signin)
    // in a tab of this browser, and answer the provider's cookies once it
    // lands signed in. Rejects with an Error whose `reason` says why not.
    function signIn(entry) {
        return new Promise((resolve, reject) => {
            let settled = false;
            const settle = (finish) => {
                if (settled) return;
                settled = true;
                clearInterval(keepalive);
                port.disconnect();
                finish();
            };
            const fail = (reason) => {
                const error = new Error('Browser sign-in ended: ' + reason);
                error.reason = reason;
                reject(error);
            };
            const port = openPort(
                (answer) => {
                    if (answer.type === 'signed_in') settle(() => resolve(answer.cookies || []));
                    else if (answer.type === 'failed') settle(() => fail(answer.reason || 'failed'));
                },
                () => settle(() => fail('disconnected')),
            );
            const keepalive = setInterval(() => port.post({ type: 'keepalive' }), KEEPALIVE_MS);
            port.post({
                type: 'signin',
                provider: entry.provider,
                loginUrl: entry.login_url,
                successPatterns: entry.success_patterns,
                cookieDomain: entry.cookie_domain,
            });
        });
    }

    window.DravrSigninExtension = {
        appConnectLink: appConnectLink,
        appDevice: appDevice,
        browserKind: browserKind,
        browserName: browserName,
        detect: detect,
        signIn: signIn,
    };
})();
