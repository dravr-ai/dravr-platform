// ABOUTME: The statements that end OAuth 2.0 credentials: a refresh family, a user's tokens, a client's codes and tokens
// ABOUTME: A grant's own end reaches only the credentials of its kind, so an agent-write grant and a read grant never end each other
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Revoke every live member of the rotation chain the token (by HMAC)
/// belongs to.
pub(crate) const REVOKE_OAUTH2_REFRESH_TOKEN_FAMILY_SQL: &str = r"
            UPDATE oauth2_refresh_tokens
            SET revoked = TRUE
            WHERE revoked = FALSE
              AND family_id = (
                  SELECT family_id FROM oauth2_refresh_tokens WHERE token IN ($1, $2)
              )
            ";

/// Revoke every live refresh token one user holds in one tenant, through any client.
pub(crate) const REVOKE_USER_OAUTH2_REFRESH_TOKENS_SQL: &str = r"
            UPDATE oauth2_refresh_tokens
            SET revoked = TRUE
            WHERE tenant_id = $1
              AND user_id = $2
              AND revoked = FALSE
            ";

/// Revoke every live refresh token one user holds in one tenant through one
/// client: every family the revoked grant started.
pub(crate) const REVOKE_CLIENT_OAUTH2_REFRESH_TOKENS_SQL: &str = r"
            UPDATE oauth2_refresh_tokens
            SET revoked = TRUE
            WHERE tenant_id = $1
              AND user_id = $2
              AND client_id = $3
              AND revoked = FALSE
            ";

/// Burn every unredeemed authorization code one user holds in one tenant
/// through one client, so a code issued just before a grant is revoked cannot
/// start a new refresh family after it.
pub(crate) const REVOKE_CLIENT_OAUTH2_AUTH_CODES_SQL: &str = r"
            UPDATE oauth2_auth_codes
            SET used = TRUE
            WHERE tenant_id = $1
              AND user_id = $2
              AND client_id = $3
              AND used = FALSE
            ";

/// Revoke the refresh tokens of a consent the user withdrew: the client has a
/// revoked grant and no active one. A client that never had a grant row is not
/// a withdrawn one.
pub(crate) const REVOKE_WITHDRAWN_OAUTH2_REFRESH_TOKENS_SQL: &str = r"
            UPDATE oauth2_refresh_tokens
            SET revoked = TRUE
            WHERE tenant_id = $1
              AND user_id = $2
              AND client_id = $3
              AND revoked = FALSE
              AND EXISTS (
                  SELECT 1 FROM oauth_client_grants g
                  WHERE g.tenant_id = $1 AND g.user_id = $2 AND g.client_id = $3
                    AND g.revoked_at IS NOT NULL
              )
              AND NOT EXISTS (
                  SELECT 1 FROM oauth_client_grants g
                  WHERE g.tenant_id = $1 AND g.user_id = $2 AND g.client_id = $3
                    AND g.revoked_at IS NULL
              )
            ";

/// Revoke every live refresh token one user holds in one tenant through one client, of one grant
/// kind: an agent-write grant's (scope `pdpp:agent_write`) when `$4` is true, a read grant's
/// otherwise. Ending one grant reaches only its own kind's families (plan revision 21 §21.4: each
/// grant keeps its own lifecycle). A token with no scope is a read grant's.
pub(crate) const REVOKE_CLIENT_OAUTH2_REFRESH_TOKENS_OF_KIND_SQL: &str = r"
            UPDATE oauth2_refresh_tokens
            SET revoked = TRUE
            WHERE tenant_id = $1
              AND user_id = $2
              AND client_id = $3
              AND revoked = FALSE
              AND (COALESCE(scope, '') = 'pdpp:agent_write') = $4
            ";

/// Burn every unredeemed authorization code one user holds in one tenant through one client, of
/// one grant kind, as [`REVOKE_CLIENT_OAUTH2_REFRESH_TOKENS_OF_KIND_SQL`] reads `$4`.
pub(crate) const REVOKE_CLIENT_OAUTH2_AUTH_CODES_OF_KIND_SQL: &str = r"
            UPDATE oauth2_auth_codes
            SET used = TRUE
            WHERE tenant_id = $1
              AND user_id = $2
              AND client_id = $3
              AND used = FALSE
              AND (COALESCE(scope, '') = 'pdpp:agent_write') = $4
            ";
