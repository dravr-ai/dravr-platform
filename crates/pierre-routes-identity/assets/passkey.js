// ABOUTME: Passkey ceremonies of the hosted pages: add a passkey from an emailed link, and confirm a consent screen's approval
// ABOUTME: Served from this origin at /oauth2/assets/passkey.js (CSP 'self'); every word it shows comes from the page's data attributes
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
//
// The server's options name binary fields (challenge, user.id, excluded and
// allowed credential ids) in base64url, and it reads the credential back the
// same way, so this script converts both ways.
//
// Add a passkey (#passkey-enrol): the link token arrives in the URL
// fragment, which no server sees; it is read once, cleared from the address
// bar, and sent only in POST bodies. The check answers the synchronizer
// token, which the options and finish POSTs carry in X-CSRF-Token.
//
// Confirm an approval (#passkey-approval, on the consent screen and on the
// CLI login's approval page, which names its own options path): Allow
// first asks /oauth2/passkey/approval/options for a challenge bound to the
// screen's review digest (the form's synchronizer token in X-CSRF-Token),
// runs navigator.credentials.get(), puts the ceremony id and the credential
// in the form's hidden fields, then submits the form as Allow. Deny submits
// as it is.
(function () {
  'use strict';

  function fromBase64Url(text) {
    var base64 = text.replace(/-/g, '+').replace(/_/g, '/');
    while (base64.length % 4) {
      base64 += '=';
    }
    var binary = atob(base64);
    var bytes = new Uint8Array(binary.length);
    for (var i = 0; i < binary.length; i += 1) {
      bytes[i] = binary.charCodeAt(i);
    }
    return bytes.buffer;
  }

  function toBase64Url(buffer) {
    var bytes = new Uint8Array(buffer);
    var binary = '';
    for (var i = 0; i < bytes.length; i += 1) {
      binary += String.fromCharCode(bytes[i]);
    }
    return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  }

  function postJson(path, csrf, body) {
    return fetch(path, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
      body: JSON.stringify(body)
    }).then(function (response) {
      if (!response.ok) {
        throw new Error('HTTP ' + response.status);
      }
      return response.json();
    });
  }

  function confirmApproval(gate) {
    var data = gate.dataset;
    var consent = gate.closest('form');
    var status = document.getElementById('passkey-status');
    var ceremonyField = consent.querySelector('input[name="passkey_ceremony_id"]');
    var responseField = consent.querySelector('input[name="passkey_response"]');
    var csrfField = consent.querySelector('input[name="csrf_token"]');
    var allow = consent.querySelector('button[name="decision"][value="approve"]');
    var supported = !!(window.PublicKeyCredential && navigator.credentials);

    function show(message, isError) {
      status.textContent = message;
      status.className = isError ? 'alert alert-error' : 'status';
      status.hidden = false;
    }

    if (!supported) {
      show(data.unsupported, true);
      if (allow) {
        allow.disabled = true;
      }
    }

    function assertionJson(credential) {
      var response = credential.response;
      return {
        id: credential.id,
        rawId: toBase64Url(credential.rawId),
        type: credential.type,
        response: {
          authenticatorData: toBase64Url(response.authenticatorData),
          clientDataJSON: toBase64Url(response.clientDataJSON),
          signature: toBase64Url(response.signature),
          userHandle: response.userHandle ? toBase64Url(response.userHandle) : null
        },
        extensions: typeof credential.getClientExtensionResults === 'function'
          ? credential.getClientExtensionResults()
          : {}
      };
    }

    consent.addEventListener('submit', function (event) {
      var submitter = event.submitter;
      // Deny, and an Allow whose confirmation is already in the form, go
      // through untouched.
      if (!submitter || submitter.value !== 'approve' || responseField.value) {
        return;
      }
      event.preventDefault();
      submitter.disabled = true;
      show(data.working, false);
      // A device login's page names its own options path and sends the code
      // it reviews; the consent screen sends its digest and client.
      var asked = data.optionsPath
        ? postJson(data.optionsPath, csrfField.value, {
            user_code: consent.elements.user_code.value
          })
        : postJson('/oauth2/passkey/approval/options', csrfField.value, {
            digest: data.binding,
            client_id: consent.elements.client_id.value
          });
      asked
        .then(function (challenge) {
          var publicKey = challenge.options.publicKey;
          publicKey.challenge = fromBase64Url(publicKey.challenge);
          (publicKey.allowCredentials || []).forEach(function (allowed) {
            allowed.id = fromBase64Url(allowed.id);
          });
          return navigator.credentials.get({ publicKey: publicKey }).then(function (credential) {
            ceremonyField.value = challenge.ceremony_id;
            responseField.value = JSON.stringify(assertionJson(credential));
            // A programmatic submit carries no button: the decision rides
            // in a field of its own.
            var decision = document.createElement('input');
            decision.type = 'hidden';
            decision.name = 'decision';
            decision.value = 'approve';
            consent.appendChild(decision);
            consent.submit();
          });
        })
        .catch(function () {
          ceremonyField.value = '';
          responseField.value = '';
          show(data.failed, true);
          submitter.disabled = false;
        });
    });
  }

  var gate = document.getElementById('passkey-approval');
  if (gate) {
    confirmApproval(gate);
    return;
  }

  var form = document.getElementById('passkey-enrol');
  if (!form) {
    return;
  }
  var data = form.dataset;
  var button = document.getElementById('passkey-add');
  var nameInput = document.getElementById('passkey-name');
  var status = document.getElementById('passkey-status');
  var done = document.getElementById('passkey-done');
  var invalid = document.getElementById('passkey-invalid');
  var intro = document.getElementById('passkey-intro');
  var csrf = '';

  var token = new URLSearchParams(window.location.hash.slice(1)).get('token') || '';
  if (window.history && typeof window.history.replaceState === 'function') {
    window.history.replaceState(null, '', window.location.pathname);
  }

  function show(message, isError) {
    status.textContent = message;
    status.className = isError ? 'alert alert-error' : 'status';
    status.hidden = false;
  }

  function post(path, body) {
    return postJson(path, csrf, body);
  }

  function showInvalid() {
    form.hidden = true;
    invalid.hidden = false;
  }

  if (!token) {
    showInvalid();
    return;
  }

  post('/oauth2/passkey/enrol/check', { token: token })
    .then(function (checked) {
      csrf = checked.csrf_token;
      intro.textContent = checked.purpose === 'recover' ? data.introRecover : data.introEnrol;
      form.hidden = false;
      if (!window.PublicKeyCredential || !navigator.credentials) {
        show(data.unsupported, true);
        button.disabled = true;
      }
    })
    .catch(showInvalid);

  if (!nameInput.value) {
    var platform = (navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || '';
    nameInput.value = platform.slice(0, 64);
  }

  function credentialJson(credential) {
    var response = credential.response;
    return {
      id: credential.id,
      rawId: toBase64Url(credential.rawId),
      type: credential.type,
      response: {
        attestationObject: toBase64Url(response.attestationObject),
        clientDataJSON: toBase64Url(response.clientDataJSON),
        transports: typeof response.getTransports === 'function' ? response.getTransports() : undefined
      },
      extensions: typeof credential.getClientExtensionResults === 'function'
        ? credential.getClientExtensionResults()
        : {}
    };
  }

  form.addEventListener('submit', function (event) {
    event.preventDefault();
    button.disabled = true;
    show(data.working, false);
    post('/oauth2/passkey/enrol/options', { token: token })
      .then(function (challenge) {
        var publicKey = challenge.options.publicKey;
        publicKey.challenge = fromBase64Url(publicKey.challenge);
        publicKey.user.id = fromBase64Url(publicKey.user.id);
        (publicKey.excludeCredentials || []).forEach(function (excluded) {
          excluded.id = fromBase64Url(excluded.id);
        });
        return navigator.credentials.create({ publicKey: publicKey }).then(function (credential) {
          return post('/oauth2/passkey/enrol', {
            token: token,
            ceremony_id: challenge.ceremony_id,
            response: credentialJson(credential),
            name: nameInput.value
          });
        });
      })
      .then(function () {
        form.hidden = true;
        done.hidden = false;
      })
      .catch(function () {
        show(data.failed, true);
        button.disabled = false;
      });
  });
})();
