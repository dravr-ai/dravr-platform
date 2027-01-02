// ABOUTME: Authentication context types and creation
// ABOUTME: Defines User type with role/status and AuthContext for app-wide auth state
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { createContext } from 'react';
import type { User, UserRole, UserStatus, FirebaseLoginResponse, ViewMode } from '@pierre/shared-types';
import type { SignInFailure } from '@pierre/ui-logic';
import type { CompleteSignIn } from '@pierre/api-client';

interface ImpersonationState {
  isImpersonating: boolean;
  targetUser: {
    id: string;
    email: string;
    display_name?: string;
    role: string;
  } | null;
  sessionId: string | null;
  originalUser: User | null;
}

interface AuthContextType {
  user: User | null;
  token: string | null;
  isAuthenticated: boolean;
  isLoading: boolean;
  loading: boolean; // For test compatibility
  /**
   * Open the server's hosted sign-in (carnet#787). Resolves only if the page
   * could not be left; on success the browser is already navigating away.
   */
  startSignIn: () => Promise<void>;
  /**
   * Redeem the sign-in code a registration returned (carnet#1147) with the
   * verifier kept for it, and establish that session. Rejects when refused.
   */
  completeSignInWithCode: (signIn: Pick<CompleteSignIn, 'code' | 'codeVerifier' | 'redirectUri'>) => Promise<void>;
  /** Why the last hosted sign-in returned without a session, if it did. */
  signInFailure: SignInFailure | null;
  clearSignInFailure: () => void;
  /** `turnstileToken` is the create-account form's bot-check token, when it has one. */
  loginWithFirebase: (idToken: string, turnstileToken?: string) => Promise<FirebaseLoginResponse>;
  logout: () => void;
  /**
   * Merge what the server just said about the signed-in user — a status an
   * action changed — into the session.
   */
  updateUser: (patch: Partial<User>) => void;
  impersonation: ImpersonationState;
  startImpersonation: (targetUserId: string, reason?: string) => Promise<void>;
  endImpersonation: () => Promise<void>;
  /**
   * The mode an admin chose for this sign-in (carnet#1631), or null while
   * none is chosen. Always null for an athlete. Kept across reloads, asked
   * again at every sign-in.
   */
  viewMode: ViewMode | null;
  /** Record the admin's mode for this sign-in. */
  chooseViewMode: (mode: ViewMode) => void;
}

export const AuthContext = createContext<AuthContextType | undefined>(undefined);
export type { User, AuthContextType, UserRole, UserStatus, ImpersonationState };
