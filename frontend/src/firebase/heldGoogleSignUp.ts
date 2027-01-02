// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Keeps the Google ID token of a newcomer the sign-in screen sent to the create-account form
// ABOUTME: In memory only and taken once, so the form finishes that sign-up without a second Google popup

let heldIdToken: string | null = null;

/** Keep the token Google issued until the create-account form takes it. */
export function holdGoogleSignUp(idToken: string): void {
  heldIdToken = idToken;
}

/** The kept token, which is then forgotten; `null` when there is none. */
export function takeGoogleSignUp(): string | null {
  const idToken = heldIdToken;
  heldIdToken = null;
  return idToken;
}
