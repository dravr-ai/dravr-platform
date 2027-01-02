// ABOUTME: `pierre-cli auth` commands — gcloud-style login/logout/status + super-admin device approval
// ABOUTME: login runs the RFC 8628 device flow and caches the minted admin token in ~/.pierre
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Authenticated-CLI session commands.
//!
//! `auth login` runs the device flow and caches the returned admin token;
//! `auth approve`/`auth deny` let an admin resolve someone else's pending
//! login; `auth status`/`auth logout` inspect and clear the local cache.

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use secrecy::SecretString;
use serde_json::{json, Value};

use pierre_cli::remote::device_flow::run_device_login;
use pierre_cli::remote::{CachedCredentials, RemoteClient};

/// `pierre-cli auth login --server <url>` — device-flow login, caching the token.
///
/// Opens the approval URL in the default browser (gcloud-style) unless
/// `no_browser` is set, in which case it only prints the URL.
///
/// # Errors
/// Returns an error if the flow fails (unreachable server, denied, or expired).
pub(crate) async fn login(server: String, no_browser: bool) -> AppResult<()> {
    let result = run_device_login(&server, !no_browser).await?;
    let creds = CachedCredentials {
        server: server.clone(),
        access_token: SecretString::from(result.access_token),
        token_type: result.token_type,
        expires_at: result
            .expires_in
            .map(|lifetime| Timestamp::now().epoch_seconds().saturating_add(lifetime)),
        subject: result.subject.clone(),
    };
    creds.save()?;

    match &result.subject {
        Some(subject) => println!("\n  Logged in to {server} (approved by {subject})"),
        None => println!("\n  Logged in to {server}"),
    }
    print_expiry(&creds)?;
    println!(
        "  Credentials cached at {}",
        CachedCredentials::path()?.display()
    );
    Ok(())
}

/// `pierre-cli auth logout` — remove cached credentials.
///
/// # Errors
/// Returns an error if the cache file exists but cannot be removed.
pub(crate) fn logout() -> AppResult<()> {
    if CachedCredentials::clear()? {
        println!("  Logged out; cached credentials removed.");
    } else {
        println!("  Not logged in (no cached credentials).");
    }
    Ok(())
}

/// `pierre-cli auth status` — show the current cached login.
///
/// # Errors
/// Returns an error if the cache exists but cannot be read.
pub(crate) fn status() -> AppResult<()> {
    match CachedCredentials::load()? {
        Some(creds) => {
            println!("  Logged in to {}", creds.server);
            if let Some(subject) = &creds.subject {
                println!("  Approved by: {subject}");
            }
            print_expiry(&creds)?;
            println!("  Credentials: {}", CachedCredentials::path()?.display());
        }
        None => println!("  Not logged in. Run `pierre-cli auth login --server <url>`."),
    }
    Ok(())
}

/// Say when the login ends, or that it has and how to renew it. A login
/// cached before the server told its lifetime prints nothing.
fn print_expiry(creds: &CachedCredentials) -> AppResult<()> {
    let Some(expires_at) = creds.expires_at else {
        return Ok(());
    };
    let at = Timestamp::from_epoch_seconds(expires_at)
        .map_err(|e| AppError::internal(format!("The cached login's expiry is unreadable: {e}")))?
        .to_rfc3339();
    if expires_at <= Timestamp::now().epoch_seconds() {
        println!(
            "  Expired: {at}. Run `pierre-cli auth login --server {}` to log in again.",
            creds.server
        );
    } else {
        println!("  Expires: {at}");
    }
    Ok(())
}

/// `pierre-cli auth approve|deny <user_code>` — resolve a pending device login.
///
/// An admin runs this to approve or deny another machine's `auth login`. A
/// denial takes the cached login or a `--token`; an approval always carries a
/// `--token`, because the server refuses one made with a device login's token.
///
/// # Errors
/// Returns an error if no super-admin credentials are available or the call fails.
pub(crate) async fn resolve(
    user_code: String,
    server: Option<String>,
    token: Option<SecretString>,
    deny: bool,
) -> AppResult<()> {
    let client = admin_client(server, token)?;
    let action = if deny { "deny" } else { "approve" };
    let body = json!({ "user_code": user_code, "action": action });
    let response = client.post_json("/admin/device/approve", &body).await?;
    println!("  {}", message_of(&response));
    Ok(())
}

/// Resolve the client a remote admin command calls through: an explicit
/// `--token` / `PIERRE_TOKEN` (with `--server` / `PIERRE_SERVER`, or the cached
/// server) wins; otherwise the cached login is used.
///
/// The cached login's token goes to the server that issued it and nowhere
/// else: a `--server` naming another server, with no token of its own, is
/// refused before any request is sent, so a bearer minted by one environment
/// is never handed to another.
///
/// # Errors
/// Returns an error when no token is available for the server, when the
/// cached login belongs to a different server, or when the client cannot be
/// built.
pub(crate) fn admin_client(
    server: Option<String>,
    token: Option<SecretString>,
) -> AppResult<RemoteClient> {
    if let Some(token) = token {
        let server = server
            .or_else(|| CachedCredentials::load().ok().flatten().map(|c| c.server))
            .ok_or_else(|| {
                AppError::invalid_input(
                    "--server is required with --token when there is no cached login",
                )
            })?;
        return RemoteClient::new(&server, Some(token));
    }
    let creds = CachedCredentials::require(Timestamp::now().epoch_seconds())?;
    match server {
        Some(server) if !same_server(&server, &creds.server) => {
            Err(AppError::auth_invalid(format!(
                "The cached login is for {}, not {server}. Pass --token (or PIERRE_TOKEN) \
                 for {server}, or run `pierre-cli auth login --server {server}`.",
                creds.server
            )))
        }
        _ => RemoteClient::from_cached(&creds),
    }
}

/// Whether two server base URLs name the same server, as [`RemoteClient`]
/// addresses it: a trailing slash makes no difference.
fn same_server(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

fn message_of(response: &Value) -> String {
    response
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("done")
        .to_owned()
}
