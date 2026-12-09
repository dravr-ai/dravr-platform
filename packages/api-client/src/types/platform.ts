// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Platform abstraction interfaces for HTTP client and auth storage
// ABOUTME: The web adapter implements them; the domain APIs read only these interfaces

import type { AxiosInstance } from 'axios';
import type { LegalRequirement } from '@pierre/shared-types';

/**
 * Platform-specific HTTP client configuration.
 */
export interface HttpClientConfig {
  /** Base URL for API requests */
  baseURL: string;
  /** Default timeout in milliseconds */
  timeout?: number;
  /** Whether to include credentials (cookies) - web only */
  withCredentials?: boolean;
  /** Default headers to include */
  defaultHeaders?: Record<string, string>;
}

/**
 * Platform-specific authentication storage.
 * All methods are async, so a storage that answers later fits the same interface.
 */
export interface AuthStorage {
  /** Get JWT token */
  getToken(): Promise<string | null>;
  /** Store JWT token */
  setToken(token: string): Promise<void>;
  /** Remove JWT token */
  removeToken(): Promise<void>;
  /** Get CSRF token */
  getCsrfToken(): Promise<string | null>;
  /** Store CSRF token */
  setCsrfToken(token: string | null): Promise<void>;
  /** Get stored user data */
  getUser<T>(): Promise<T | null>;
  /** Store user data */
  setUser<T>(user: T): Promise<void>;
  /** Clear all auth data */
  clear(): Promise<void>;
}

/**
 * Platform-specific auth failure handler.
 */
export interface AuthFailureHandler {
  /** Called when authentication fails (401 response) */
  onAuthFailure(): void;
  /**
   * Called when a request is refused because the account owes the Terms and
   * Privacy acceptance (403 `LegalAcceptanceRequired`, carnet#1081), with the
   * requirement the refusal's `details.required` names (`null` when absent).
   * The session is good and stays: the app shows its accept screen.
   */
  onLegalAcceptanceRequired?(required: LegalRequirement | null): void;
  /** Subscribe to auth failure events */
  subscribe(listener: () => void): () => void;
}

/**
 * Complete platform adapter combining all platform-specific concerns.
 */
export interface PlatformAdapter {
  /** HTTP client configuration */
  httpConfig: HttpClientConfig;
  /** Auth storage implementation */
  authStorage: AuthStorage;
  /** Auth failure handler */
  authFailure: AuthFailureHandler;
  /**
   * How this platform carries its credentials on a turn request.
   *
   * Web authenticates with an httpOnly session cookie, so the fetch must
   * include it. Declared here rather than branched on inside the transport,
   * so the send path has one shape whatever the adapter.
   */
  turnCredentials: RequestCredentials;
  /** Platform identifier, and the `X-Client-Platform` header's value. */
  platform: 'web';
}

/**
 * Options for creating the API client.
 */
export interface ApiClientOptions {
  /** Platform adapter providing platform-specific implementations */
  adapter: PlatformAdapter;
  /** Optional axios instance (for testing/customization) */
  axiosInstance?: AxiosInstance;
}

/**
 * Standard API response metadata.
 */
export interface ApiMetadata {
  timestamp: string;
  api_version: string;
}

/**
 * Paginated response with cursor.
 */
export interface CursorPaginatedResponse<T> {
  items: T[];
  next_cursor: string | null;
  has_more: boolean;
  metadata: ApiMetadata;
}

/**
 * Paginated response with offset.
 */
export interface OffsetPaginatedResponse<T> {
  items: T[];
  total: number;
  offset: number;
  limit: number;
  metadata: ApiMetadata;
}
