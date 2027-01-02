// ABOUTME: Token management commands for pierre-cli
// ABOUTME: Handles generate, list, revoke, rotate, and stats operations for admin tokens
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::civil_clock::UTC_MINUTE;
use pierre_auth::admin::jwks::JwksManager;
use pierre_core::admin::models::{
    rotated_token_refusal, AdminPermission, AdminToken, CreateAdminTokenRequest,
};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::TenantId;
use pierre_database::repositories::{TokenRevocation, TokenRotation};
use pierre_database::RepositoryRegistry;

type Result<T> = AppResult<T>;

/// Optional flags for the `generate` CLI command that don't map to
/// positional parameters.
pub(crate) struct GenerateTokenOpts {
    /// Custom permissions (comma-separated)
    pub permissions: Option<String>,
    /// Scope the token to a specific tenant (UUID)
    pub tenant_id: Option<String>,
}
use std::collections::HashMap;
use tracing::{error, info, warn};

use crate::helpers::display::display_generated_token;
use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::Timestamp;

/// Generate a new admin token
pub(crate) async fn generate(
    repos: &RepositoryRegistry,
    jwks_manager: &JwksManager,
    service: String,
    description: Option<String>,
    expires_days: u64,
    super_admin: bool,
    opts: GenerateTokenOpts,
) -> Result<()> {
    info!("Key Generating admin token for service: {}", service);

    // Refused before anything is read or minted.
    let tenant_id = opts.tenant_id.as_deref().map(bound_tenant).transpose()?;

    // Check for existing active token
    check_existing_token(repos, &service).await?;

    // Build token request
    let mut request = build_token_request(service, description, expires_days, super_admin);
    request.tenant_id = tenant_id;

    // Apply custom permissions if provided
    apply_custom_permissions(&mut request, opts.permissions, super_admin)?;

    // Load JWT secret
    let jwt_secret = load_jwt_secret(repos).await?;

    // Generate and display token
    let generated_token = repos
        .admin
        .create_token(&request, &jwt_secret, jwks_manager)
        .await?;

    display_generated_token(&generated_token);

    Ok(())
}

/// The tenant `--tenant-id` binds a token to, as the id the server reads
/// back off the token.
///
/// The scope rule parses the stored value on every tenant-scoped request
/// and on every token write, and refuses a token whose tenant is not a
/// tenant id: minted with one, a token could do none of what it was bound
/// for. So a value that is not a tenant id mints nothing.
fn bound_tenant(raw: &str) -> Result<String> {
    TenantId::parse_str(raw.trim())
        .map(|tenant| tenant.to_string())
        .map_err(|_| {
            AppError::invalid_input(format!(
                "--tenant-id must be a tenant id (a UUID), and '{raw}' is not one"
            ))
        })
}

async fn check_existing_token(repos: &RepositoryRegistry, service: &str) -> Result<()> {
    if let Ok(existing_tokens) = repos.admin.list_tokens(false).await {
        if existing_tokens
            .iter()
            .any(|t| t.service_name == service && t.is_active)
        {
            error!(
                "Error Service '{}' already has an active admin token!",
                service
            );
            info!("Use 'rotate-token' command to replace the existing token");
            return Err(AppError::invalid_input(
                "Service already has an active token",
            ));
        }
    }
    Ok(())
}

fn build_token_request(
    service: String,
    description: Option<String>,
    expires_days: u64,
    super_admin: bool,
) -> CreateAdminTokenRequest {
    let mut request = if super_admin {
        CreateAdminTokenRequest::super_admin(service)
    } else {
        CreateAdminTokenRequest::new(service)
    };

    if let Some(desc) = description {
        request.service_description = Some(desc);
    }

    if expires_days == 0 {
        request.expires_in_days = None;
    } else {
        request.expires_in_days = Some(expires_days);
    }

    request
}

fn apply_custom_permissions(
    request: &mut CreateAdminTokenRequest,
    permissions: Option<String>,
    super_admin: bool,
) -> Result<()> {
    let Some(permissions_str) = permissions else {
        return Ok(());
    };

    if super_admin {
        warn!("Custom permissions ignored for super admin tokens (has all permissions)");
        return Ok(());
    }

    let parsed_permissions = parse_permissions_list(&permissions_str)?;
    apply_permissions_to_request(request, parsed_permissions);

    Ok(())
}

fn parse_permissions_list(permissions_str: &str) -> Result<Vec<AdminPermission>> {
    info!("List Parsing custom permissions: {}", permissions_str);
    let mut parsed_permissions = Vec::new();

    for perm_str in permissions_str.split(',') {
        let permission = parse_single_permission(perm_str.trim())?;
        info!("  Success Added permission: {}", permission);
        parsed_permissions.push(permission);
    }

    Ok(parsed_permissions)
}

fn parse_single_permission(trimmed: &str) -> Result<AdminPermission> {
    trimmed.parse::<AdminPermission>().map_err(|_| {
        error!("Error Invalid permission: '{}'", trimmed);
        print_valid_permissions();
        AppError::invalid_input(format!("Invalid permission: {trimmed}"))
    })
}

fn apply_permissions_to_request(
    request: &mut CreateAdminTokenRequest,
    parsed_permissions: Vec<AdminPermission>,
) {
    if !parsed_permissions.is_empty() {
        let permissions_count = parsed_permissions.len();
        request.permissions = Some(parsed_permissions);
        info!("Success Applied {} custom permissions", permissions_count);
    }
}

fn print_valid_permissions() {
    let permissions = [
        "provision_keys",
        "list_keys",
        "revoke_keys",
        "update_key_limits",
        "manage_admin_tokens",
        "view_audit_logs",
        "manage_users",
    ];
    info!("Valid permissions are:");
    for perm in &permissions {
        info!("   - {}", perm);
    }
}

async fn load_jwt_secret(repos: &RepositoryRegistry) -> Result<String> {
    info!("Loading JWT secret from database for token generation...");
    let Ok(jwt_secret) = repos.security.get_system_secret("admin_jwt_secret").await else {
        log_jwt_secret_error();
        return Err(AppError::config(
            "Admin JWT secret not found. Run pierre-cli user create first.",
        ));
    };

    info!("JWT signing key loaded successfully for token generation");
    Ok(jwt_secret)
}

fn log_jwt_secret_error() {
    error!("Admin JWT secret not found in database!");
    error!("Please run pierre-cli user create first:");
    error!("  pierre-cli user create --email admin@example.com --password yourpassword");
}

/// List all admin tokens
pub(crate) async fn list(
    repos: &RepositoryRegistry,
    include_inactive: bool,
    detailed: bool,
) -> Result<()> {
    info!(
        "List Listing admin tokens (include_inactive: {})",
        include_inactive
    );

    let tokens = repos.admin.list_tokens(include_inactive).await?;

    if tokens.is_empty() {
        println!("No admin tokens found.");
        println!(
            "Generate your first token with: pierre-cli token generate --service your_service"
        );
        return Ok(());
    }

    println!("\nList Admin Tokens:");
    println!("{}", "=".repeat(80));

    for token in tokens {
        println!("Key Token ID: {}", token.id);
        println!("   Service: {}", token.service_name);
        if let Some(desc) = &token.service_description {
            println!("   Description: {desc}");
        }
        println!(
            "   Status: {}",
            if token.is_active {
                "Active Active"
            } else {
                "Inactive Inactive"
            }
        );
        if let Some(replacement) = &token.rotated_to_token_id {
            println!("   Rotated To: {replacement}");
        }
        println!(
            "   Super Admin: {}",
            if token.is_super_admin {
                "Success Yes"
            } else {
                "Error No"
            }
        );
        println!("   Created: {}", token.created_at.format_with(&UTC_MINUTE));

        if let Some(expires_at) = token.expires_at {
            println!("   Expires: {}", expires_at.format_with(&UTC_MINUTE));
        } else {
            println!("   Expires: Never");
        }

        if let Some(last_used) = token.last_used_at {
            println!("   Last Used: {}", last_used.format_with(&UTC_MINUTE));
        } else {
            println!("   Last Used: Never");
        }

        println!("   Usage Count: {}", token.usage_count);

        if detailed {
            println!("   Permissions: {:?}", token.permissions.to_vec());
            println!("   Prefix: {}", token.token_prefix);
            if let Some(ip) = &token.last_used_ip {
                println!("   Last IP: {ip}");
            }
        }

        println!("{}", "-".repeat(80));
    }

    Ok(())
}

/// Revoke an admin token.
///
/// A token revoked earlier is left as it is and the command succeeds. A
/// rotated token has a live replacement, so the command fails and names it
/// ([`rotated_token_refusal`], the admin API's 409): revoking the old id
/// again would end nothing. A token rotated before
/// `admin_tokens.rotated_to_token_id` existed reads as a revoked one.
///
/// # Errors
/// Returns a not-found error for an unknown id (the command reads the
/// token first), a conflict for a rotated token, and the store's error
/// when the write fails.
pub(crate) async fn revoke(repos: &RepositoryRegistry, token_id: String) -> Result<()> {
    info!("Revoking admin token: {}", token_id);

    // Check if token exists
    let token = repos
        .admin
        .get_token_by_id(&token_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("Admin token: {token_id}")))?;

    // The store decides on the row as its own guarded write left it, so a
    // rotation that lands after the read above is still told apart.
    match repos.admin.deactivate_token(&token_id).await? {
        TokenRevocation::Revoked => {}
        TokenRevocation::AlreadyRevoked => {
            warn!("Token is already inactive");
            return Ok(());
        }
        TokenRevocation::Rotated { replacement } => {
            return Err(AppError::new(
                ErrorCode::ResourceLocked,
                rotated_token_refusal(&token_id, &replacement),
            ));
        }
    }

    println!("Success Admin token revoked successfully!");
    println!("   Token ID: {token_id}");
    println!("   Service: {}", token.service_name);
    println!("   The JWT token is now invalid and cannot be used");

    Ok(())
}

/// The lifetime `token rotate` gives a replacement when `--expires-days` is
/// not passed: the one `token generate` defaults to.
const DEFAULT_ROTATION_DAYS: u64 = 365;

/// The `expires_in_days` of a token that never expires.
const NEVER_EXPIRES: u64 = 0;

/// What `token rotate` asks the store to rotate `existing` on.
///
/// What a rotation carries over is defined once, for this command and the
/// admin API alike ([`CreateAdminTokenRequest::rotation_of`]), and the store
/// applies it to the row it claims: the name, the description, the stored
/// permissions, the tenant and the super-admin flag, and no replacement for
/// a revoked token. Two things are this command's own, and each is an
/// argument to that one definition:
///
/// - the lifetime: a super-admin token's replacement never expires,
///   whatever `--expires-days` says, as `token generate --super-admin` mints
///   one (a device login's is held to a device login's 30 days by
///   `rotation_of`); any other token gets `--expires-days`, or
///   [`DEFAULT_ROTATION_DAYS`];
/// - who rotates: no one. The host shell is no admin's session, so the
///   replacement of a device login acts as no admin.
///
/// `existing` is the row the lifetime was chosen on, and the store rotates
/// only a row that still carries its flag and permissions.
fn rotation_terms(existing: &AdminToken, expires_days: Option<u64>) -> TokenRotation<'_> {
    let expires_in_days = if existing.is_super_admin {
        NEVER_EXPIRES
    } else {
        expires_days.unwrap_or(DEFAULT_ROTATION_DAYS)
    };
    TokenRotation {
        checked: existing,
        expires_in_days,
        rotated_by: None,
    }
}

/// Rotate an admin token: revoke it and mint its replacement, in one
/// transaction in the store. A failure leaves the old token as it was.
pub(crate) async fn rotate(
    repos: &RepositoryRegistry,
    jwks_manager: &JwksManager,
    token_id: String,
    expires_days: Option<u64>,
) -> Result<()> {
    info!("Rotating admin token: {}", token_id);

    // Get existing token
    let old_token = repos
        .admin
        .get_token_by_id(&token_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("Admin token: {token_id}")))?;

    // Load JWT secret from database (must exist - created by user create)
    let Ok(jwt_secret) = repos.security.get_system_secret("admin_jwt_secret").await else {
        error!("Admin JWT secret not found in database!");
        return Err(AppError::config(
            "Admin JWT secret not found. Run pierre-cli user create first.",
        ));
    };

    // The store refuses a revoked token here, and mints nothing.
    let new_token = repos
        .admin
        .rotate_token(
            &rotation_terms(&old_token, expires_days),
            &jwt_secret,
            jwks_manager,
        )
        .await?;

    println!("Token rotation completed successfully!");
    println!("   Old Token: {token_id} (revoked)");
    println!("   New Token: {} (active)", new_token.token_id);
    println!();

    display_generated_token(&new_token);

    Ok(())
}

/// Show token usage statistics
pub(crate) async fn stats(
    repos: &RepositoryRegistry,
    token_id: Option<String>,
    days: u32,
) -> Result<()> {
    let start_date = Timestamp::now() - Elapsed::days(i64::from(days));
    let end_date = Timestamp::now();

    if let Some(id) = token_id {
        info!("Token usage statistics for: {} ({} days)", id, days);

        let usage_history = repos
            .admin
            .get_token_usage_history(&id, start_date, end_date)
            .await?;

        if usage_history.is_empty() {
            println!("No usage data found for token {id} in the last {days} days");
            return Ok(());
        }

        println!("\nUsage Statistics for Token: {id}");
        println!("{}", "=".repeat(60));
        println!(
            "Period: {} to {}",
            start_date.utc_date(),
            end_date.utc_date()
        );
        println!("Total Requests: {}", usage_history.len());

        let successful = usage_history.iter().filter(|u| u.success).count();
        let failed = usage_history.len() - successful;
        let total = usage_history.len();

        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let success_pct = if total > 0 {
            (successful as f64 / total as f64 * 100.0).round() as u32
        } else {
            0
        };
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let fail_pct = if total > 0 {
            (failed as f64 / total as f64 * 100.0).round() as u32
        } else {
            0
        };
        println!("Successful: {successful} ({success_pct}%)");
        println!("Failed: {failed} ({fail_pct}%)");

        // Group by action
        let mut action_counts = HashMap::new();
        for usage in &usage_history {
            *action_counts.entry(&usage.action).or_insert(0) += 1;
        }

        println!("\nActions:");
        for (action, count) in action_counts {
            println!("  {action}: {count}");
        }
    } else {
        info!("Overall admin token statistics ({} days)", days);

        let tokens = repos.admin.list_tokens(true).await?;

        println!("\nAdmin Token Overview");
        println!("{}", "=".repeat(60));
        println!("Total Tokens: {}", tokens.len());
        println!(
            "Active Tokens: {}",
            tokens.iter().filter(|t| t.is_active).count()
        );
        println!(
            "Super Admin Tokens: {}",
            tokens.iter().filter(|t| t.is_super_admin).count()
        );

        let total_usage: u64 = tokens.iter().map(|t| t.usage_count).sum();
        println!("Total Usage Count: {total_usage}");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;
    use pierre_core::admin::models::AdminPermissions;
    use uuid::Uuid;

    use super::*;

    /// A live service token narrowed to one permission and one tenant.
    fn narrow_token() -> AdminToken {
        AdminToken {
            id: Uuid::new_v4().to_string(),
            service_name: "trail-reader".to_owned(),
            service_description: Some("reads the trail".to_owned()),
            token_hash: "hash".to_owned(),
            token_prefix: "prefix".to_owned(),
            jwt_secret_hash: "secret-hash".to_owned(),
            permissions: AdminPermissions::new(vec![AdminPermission::ViewAuditLogs]),
            is_super_admin: false,
            is_active: true,
            tenant_id: Some("3f0c1a52-0000-4000-8000-000000000001".to_owned()),
            operator_user_id: None,
            rotated_to_token_id: None,
            created_at: Timestamp::now(),
            expires_at: None,
            last_used_at: None,
            last_used_ip: None,
            usage_count: 7,
        }
    }

    /// A device login: the super-admin flag, and the admin it acts as.
    fn device_login() -> AdminToken {
        let mut login = narrow_token();
        login.is_super_admin = true;
        login.permissions = AdminPermissions::super_admin();
        login.operator_user_id = Some(Uuid::new_v4());
        login
    }

    /// The lifetime is the command's to choose: `--expires-days` when it is
    /// passed, the default when it is not, and neither for a super-admin
    /// token, whose replacement never expires whatever was asked.
    #[test]
    fn the_cli_chooses_the_lifetime() {
        let token = narrow_token();
        assert_eq!(
            rotation_terms(&token, None).expires_in_days,
            DEFAULT_ROTATION_DAYS
        );
        assert_eq!(rotation_terms(&token, Some(30)).expires_in_days, 30);
        assert_eq!(
            rotation_terms(&token, Some(NEVER_EXPIRES)).expires_in_days,
            NEVER_EXPIRES,
            "a token asked never to expire is not given the default"
        );

        let login = device_login();
        for asked in [None, Some(30)] {
            assert_eq!(
                rotation_terms(&login, asked).expires_in_days,
                NEVER_EXPIRES,
                "a super-admin token's replacement never expires: {asked:?}"
            );
        }
    }

    /// The host shell is no admin's session, so no admin rotates: not for a
    /// service token, and not for a device login that acts as one.
    #[test]
    fn the_cli_rotates_as_no_one() {
        assert_eq!(rotation_terms(&narrow_token(), None).rotated_by, None);
        let login = device_login();
        assert!(login.operator_user_id.is_some());
        assert_eq!(
            rotation_terms(&login, Some(30)).rotated_by,
            None,
            "the admin a device login acts as is not who rotates it here"
        );
    }
}
