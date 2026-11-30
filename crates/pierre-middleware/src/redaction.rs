// ABOUTME: PII-safe logging and redaction middleware for sensitive data protection
// ABOUTME: Filters headers, request bodies, and logs to prevent PII leakage and compliance violations
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! PII-safe logging and redaction for compliance and security
//!
//! This module provides:
//! - HTTP header redaction (Authorization, Cookie, X-API-Key, etc.)
//! - Email address masking for PII protection
//! - Bounded metric labels to prevent Prometheus cardinality explosions
//!
//! ## Usage
//!
//! ```rust
//! use pierre_middleware::redaction::{RedactionConfig, redact_headers, mask_email};
//!
//! let config = RedactionConfig::default();
//! let headers = [
//!     ("authorization", "Bearer secret_token"),
//!     ("content-type", "application/json"),
//! ];
//! let safe_headers = redact_headers(headers, &config);
//! // safe_headers will have authorization redacted
//!
//! let email = "testuser@domain.com";
//! let masked = mask_email(email);
//! // masked will be "t***@d***.com"
//! ```

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use bitflags::bitflags;
use http::Uri;
use pierre_core::redaction::is_sensitive_query_name;
use regex::Regex;
use std::collections::hash_map::DefaultHasher;
use std::fmt::{self, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};

bitflags! {
    /// Redaction feature flags to control which types of data to redact
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RedactionFeatures: u8 {
        /// Redact HTTP headers (Authorization, Cookie, etc.)
        const HEADERS = 0b0001;
        /// Mask email addresses
        const EMAILS = 0b0100;
        /// Enable all redaction features
        const ALL = Self::HEADERS.bits() | Self::EMAILS.bits();
    }
}

/// Configuration for PII redaction
#[derive(Debug, Clone)]
pub struct RedactionConfig {
    /// Enable redaction globally (default: true in production, false in dev)
    pub enabled: bool,
    /// Which redaction features to enable
    pub features: RedactionFeatures,
    /// Replacement string for redacted sensitive data
    pub redaction_placeholder: String,
}

impl Default for RedactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            features: RedactionFeatures::ALL,
            redaction_placeholder: "[REDACTED]".to_owned(),
        }
    }
}

impl RedactionConfig {
    /// Create redaction config from explicit settings.
    ///
    /// `redact_pii` toggles whether PII redaction is enabled (`true` enables the
    /// full [`RedactionFeatures::ALL`] feature set). `placeholder` is the
    /// replacement string written in place of redacted content. The caller
    /// resolves both from its runtime config — the middleware itself does not
    /// read any global state so it stays decoupled from `ServerConfig`.
    #[must_use]
    pub fn new(redact_pii: bool, placeholder: String) -> Self {
        let features = if redact_pii {
            RedactionFeatures::ALL
        } else {
            RedactionFeatures::empty()
        };

        Self {
            enabled: redact_pii,
            features,
            redaction_placeholder: placeholder,
        }
    }

    /// Check if redaction is disabled
    #[must_use]
    pub const fn is_disabled(&self) -> bool {
        !self.enabled
    }
}

/// Sensitive HTTP headers that should be redacted
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "x-access-token",
    "api-key",
    "api_key",
    "apikey",
    "proxy-authorization",
    "www-authenticate",
];

/// Redact sensitive HTTP headers
///
/// # Arguments
///
/// * `headers` - Iterator of (name, value) tuples
/// * `config` - Redaction configuration
///
/// # Returns
///
/// Vector of (name, value) tuples with sensitive headers redacted
pub fn redact_headers<'a, I>(headers: I, config: &RedactionConfig) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    if !config.enabled || !config.features.contains(RedactionFeatures::HEADERS) {
        return headers
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
    }

    headers
        .into_iter()
        .map(|(name, value)| {
            let name_lower = name.to_lowercase();
            let redacted_value = if SENSITIVE_HEADERS.contains(&name_lower.as_str()) {
                config.redaction_placeholder.clone()
            } else {
                value.to_owned()
            };
            (name.to_owned(), redacted_value)
        })
        .collect()
}

/// Mask email addresses for PII protection
///
/// Masks email addresses by showing only first characters of local and domain parts.
/// An address whose `@` is percent-encoded as `%40`, as a browser writes it in
/// a query value, is masked the same way.
///
/// # Arguments
///
/// * `email` - Email address to mask
///
/// # Returns
///
/// Masked email with first character of local and domain parts visible
#[must_use]
pub fn mask_email(email: &str) -> String {
    email_regex().map_or_else(
        || email.to_owned(), // If regex fails, return original
        |regex| {
            regex
                .replace_all(email, |caps: &regex::Captures<'_>| {
                    let full_match = &caps[0];
                    at_sign(full_match).map_or_else(
                        || full_match.to_owned(),
                        |(at_pos, at)| {
                            let local = &full_match[..at_pos];
                            let domain = &full_match[at_pos + at.len()..];

                            let masked_local = if local.len() > 1 {
                                format!("{}***", &local[0..1])
                            } else {
                                local.to_owned()
                            };

                            let masked_domain = domain.find('.').map_or_else(
                                || domain.to_owned(),
                                |dot_pos| {
                                    let (subdomain, tld_with_dot) = domain.split_at(dot_pos);
                                    if subdomain.len() > 1 {
                                        format!("{}***{tld_with_dot}", &subdomain[0..1])
                                    } else {
                                        domain.to_owned()
                                    }
                                },
                            );

                            format!("{masked_local}{at}{masked_domain}")
                        },
                    )
                })
                .to_string()
        },
    )
}

/// Mask an email address for showing back to its owner — keep the first
/// character and the whole domain (`jane@dravr.ai` → `j***@dravr.ai`).
///
/// For a reply such as "code sent to j***@dravr.ai", where the person needs
/// the domain to recognise which mailbox to check. Logs use [`mask_email`],
/// which masks the domain too.
///
/// An address with a single-character local part, or no `@`, is fully masked
/// to `***`. The first character is taken as a Unicode scalar value, never a
/// byte, so a multibyte first letter cannot panic on a char boundary.
///
/// # Examples
///
/// ```
/// use pierre_middleware::redaction::mask_email_for_display;
///
/// assert_eq!(mask_email_for_display("jane@dravr.ai"), "j***@dravr.ai");
/// assert_eq!(mask_email_for_display("élise@dravr.ai"), "é***@dravr.ai");
/// assert_eq!(mask_email_for_display("j@dravr.ai"), "***");
/// assert_eq!(mask_email_for_display("not-an-address"), "***");
/// ```
#[must_use]
pub fn mask_email_for_display(email: &str) -> String {
    let Some((local, domain)) = email.split_once('@') else {
        return "***".to_owned();
    };
    let mut chars = local.chars();
    match (chars.next(), chars.next()) {
        (Some(first), Some(_)) => format!("{first}***@{domain}"),
        _ => "***".to_owned(),
    }
}

/// Mask a recipient phone id for INFO+ logs — keep only the last 4 characters.
///
/// Used for messaging delivery-status logs (e.g. Meta `WhatsApp` `recipient_id`,
/// which is a phone number). Everything but the final 4 characters is replaced
/// with a run of `*`; ids of 4 characters or fewer are fully masked to `****`.
///
/// Slicing walks Unicode scalar values (`chars`), never byte indices, so a
/// recipient id containing a multibyte UTF-8 character never triggers a
/// "byte index is not a char boundary" panic.
///
/// # Examples
///
/// ```
/// use pierre_middleware::redaction::mask_recipient;
///
/// assert_eq!(mask_recipient("14502244753"), "*******4753");
/// assert_eq!(mask_recipient("123"), "****");
/// ```
#[must_use]
pub fn mask_recipient(id: &str) -> String {
    let char_count = id.chars().count();
    if char_count <= 4 {
        return "****".to_owned();
    }
    let last_four: String = id.chars().skip(char_count - 4).collect();
    format!("{}{last_four}", "*".repeat(char_count - 4))
}

/// Bounded metric label for tenant IDs to prevent cardinality explosions
///
/// Limits the number of unique tenant IDs tracked in Prometheus metrics
/// by hashing tenant IDs into a fixed set of buckets.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BoundedTenantLabel {
    bucket: String,
}

impl BoundedTenantLabel {
    /// Maximum number of tenant buckets for metrics (prevents unbounded cardinality)
    const MAX_BUCKETS: usize = 100;

    /// Create bounded label from tenant ID
    ///
    /// # Arguments
    ///
    /// * `tenant_id` - Raw tenant ID (UUID or string)
    ///
    /// # Returns
    ///
    /// Bounded label that hashes tenant to one of `MAX_BUCKETS` values
    #[must_use]
    pub fn new(tenant_id: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        tenant_id.hash(&mut hasher);
        let hash = hasher.finish();
        let bucket_id = hash % (Self::MAX_BUCKETS as u64);

        Self {
            bucket: format!("tenant_bucket_{bucket_id}"),
        }
    }

    /// Get the bucket label for metrics
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.bucket
    }
}

impl Display for BoundedTenantLabel {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.bucket)
    }
}

/// Bounded metric label for user IDs
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BoundedUserLabel {
    bucket: String,
}

impl BoundedUserLabel {
    /// Maximum number of user buckets for metrics
    const MAX_BUCKETS: usize = 100;

    /// Create bounded label from user ID
    #[must_use]
    pub fn new(user_id: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        user_id.hash(&mut hasher);
        let hash = hasher.finish();
        let bucket_id = hash % (Self::MAX_BUCKETS as u64);

        Self {
            bucket: format!("user_bucket_{bucket_id}"),
        }
    }

    /// Get the bucket label for metrics
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.bucket
    }
}

impl Display for BoundedUserLabel {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.bucket)
    }
}

/// Where an address's at-sign starts and how it is written: `@`, or `%40`
/// when percent-encoded.
fn at_sign(address: &str) -> Option<(usize, &'static str)> {
    address
        .find('@')
        .map(|at| (at, "@"))
        .or_else(|| address.find("%40").map(|at| (at, "%40")))
}

/// Get compiled email regex (cached)
///
/// Returns None if regex compilation fails (should never happen with hardcoded pattern)
fn email_regex() -> Option<&'static Regex> {
    static EMAIL_REGEX: OnceLock<Option<Regex>> = OnceLock::new();
    EMAIL_REGEX
        .get_or_init(|| {
            // Hardcoded regex pattern - should always compile
            Regex::new(r"[a-zA-Z0-9._%+-]+(?:@|%40)[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}").ok()
        })
        .as_ref()
}

/// Redact secret and PII values out of a URL query string.
///
/// Parameter *names* survive — an admin needs to know a callback carried a
/// `code` — while the value of any name [`is_sensitive_query_name`] recognises
/// becomes the configured placeholder. That predicate is the one rule
/// `pierre_core::redaction::redact_url` applies too: an exact name such as
/// `code` or `state`, or a credential word as a segment of the name
/// (`webhook_secret`, `x-api-key`), compared percent-decoded. Every other
/// value still passes through [`mask_email`], so an address handed to an
/// unlisted parameter is masked rather than logged whole.
///
/// # Examples
///
/// ```
/// use pierre_middleware::redaction::{redact_query, RedactionConfig};
///
/// let config = RedactionConfig::default();
/// assert_eq!(
///     redact_query("code=abc123&provider=strava", &config),
///     "code=[REDACTED]&provider=strava"
/// );
/// ```
#[must_use]
pub fn redact_query(query: &str, config: &RedactionConfig) -> String {
    if config.is_disabled() {
        return query.to_owned();
    }

    query
        .split('&')
        .map(|pair| {
            let Some((name, value)) = pair.split_once('=') else {
                return mask_email(pair);
            };
            if is_sensitive_query_name(name) {
                format!("{name}={}", config.redaction_placeholder)
            } else {
                format!("{name}={}", mask_email(value))
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Path prefixes whose next segment is a credential, not a route: a caller
/// that cannot send a header proves itself with a secret in the URL path.
///
/// `/webhooks/garmin/{token}/{summaryType}` is Garmin's push URL, whose token
/// (`GARMIN_WEBHOOK_TOKEN`) is the only secret a forged push must guess. The
/// others carry a link a person taps (carnet#1873): `/r/{code}` resolves to a
/// link-token URL, `/messaging/link/{code}` binds a chat identity,
/// `/groups/join/{code}` and `/api/invites/{code}` join a group, and
/// `/api/viz/{token}.png` serves an athlete's chart.
///
/// The frontend's nginx `$log_path` map redacts the same prefixes, and
/// Google's request logs of these routes are dropped by the log exclusions
/// the monitoring contract (`crates/pierre-logging/monitoring-contract.txt`)
/// lists; this module's tests hold all three to the same list.
const SECRET_PATH_SEGMENT_PREFIXES: [&str; 6] = [
    "/webhooks/garmin/",
    "/r/",
    "/messaging/link/",
    "/groups/join/",
    "/api/invites/",
    "/api/viz/",
];

/// The placeholder a secret path segment is logged as.
const REDACTED_PATH_SEGMENT: &str = "[redacted]";

/// A request path safe to log.
///
/// The segment after each [`SECRET_PATH_SEGMENT_PREFIXES`] prefix is
/// replaced by a placeholder, everything else kept verbatim; an empty segment
/// carries nothing and is kept, as nginx keeps it. It is redacted whatever
/// the PII settings say, since it is a credential, not personal data.
#[must_use]
pub fn redacted_path(path: &str) -> String {
    for prefix in SECRET_PATH_SEGMENT_PREFIXES {
        if let Some(rest) = path.strip_prefix(prefix) {
            let segment_end = rest.find('/').unwrap_or(rest.len());
            if segment_end == 0 {
                break;
            }
            return format!("{prefix}{REDACTED_PATH_SEGMENT}{}", &rest[segment_end..]);
        }
    }
    path.to_owned()
}

/// Build the log-safe request line for a URI: path plus redacted query.
///
/// The path is the route, and routes are what an admin reads an alert
/// for, so it is kept verbatim except for a segment that is a credential
/// ([`redacted_path`]).
#[must_use]
pub fn redacted_request_line(uri: &Uri, config: &RedactionConfig) -> String {
    let path = redacted_path(uri.path());
    match uri.query() {
        Some(query) if !query.is_empty() => format!("{path}?{}", redact_query(query, config)),
        _ => path,
    }
}

/// The log-safe request line [`redaction_middleware`] attaches to every request.
///
/// Anything that logs the endpoint of a request reads this instead of
/// `Uri::to_string`, so a secret in the query never reaches a log sink.
#[derive(Debug, Clone)]
pub struct RedactedRequestLine(pub String);

impl Display for RedactedRequestLine {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Axum middleware that attaches a PII-redacted request line to each request.
///
/// Installed outside the failure logger and the tower-http `TraceLayer` so both
/// find [`RedactedRequestLine`] in the request extensions and log it in place of
/// the raw URI. Without it the `OAuth` callback query — authorization `code`,
/// `state` — and password-reset tokens land verbatim in `INFO`-level HTTP spans.
///
/// # Example
///
/// ```rust,no_run
/// use axum::{Router, routing::get, middleware};
/// use std::sync::Arc;
/// use pierre_middleware::redaction::{redaction_middleware, RedactionConfig};
///
/// # async fn handler() -> &'static str { "" }
/// let config = Arc::new(RedactionConfig::default());
/// let app: Router<()> = Router::new()
///     .route("/", get(handler))
///     .layer(middleware::from_fn_with_state(config, redaction_middleware));
/// ```
pub async fn redaction_middleware(
    State(config): State<Arc<RedactionConfig>>,
    mut req: Request,
    next: Next,
) -> Response {
    let line = redacted_request_line(req.uri(), &config);
    req.extensions_mut().insert(RedactedRequestLine(line));
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use proptest::sample::select;

    use super::{mask_email, redact_query, redacted_path, redacted_request_line, RedactionConfig};

    /// Names a request line carries a secret or an identifier under: the
    /// exact ones an `OAuth` callback or a signed link uses, and compound
    /// ones caught by a credential word in a segment.
    const SENSITIVE_NAMES: &[&str] = &[
        "access_token",
        "api_key",
        "apikey",
        "auth",
        "client_secret",
        "code",
        "email",
        "id_token",
        "jwt",
        "key",
        "link_token",
        "password",
        "refresh_token",
        "secret",
        "session",
        "signature",
        "state",
        "token",
        "webhook_secret",
    ];

    #[test]
    fn a_compound_credential_name_is_redacted_with_the_configured_placeholder() {
        let config = RedactionConfig::new(true, "<gone>".to_owned());
        assert_eq!(
            redact_query("webhook_secret=w-1&x-api-key=k-2&keyword=run", &config),
            "webhook_secret=<gone>&x-api-key=<gone>&keyword=run"
        );
        assert_eq!(
            redact_query("code=abc&state=xyz&country_code=ca", &config),
            "code=<gone>&state=<gone>&country_code=ca"
        );
    }

    #[test]
    fn a_garmin_push_path_never_logs_its_token() {
        let config = RedactionConfig::new(false, "[REDACTED]".to_owned());
        let uri: http::Uri = "/webhooks/garmin/s3cr3t-token-value/sleeps"
            .parse()
            .unwrap();
        let line = redacted_request_line(&uri, &config);
        assert_eq!(line, "/webhooks/garmin/[redacted]/sleeps");
        assert!(!line.contains("s3cr3t"));
        assert_eq!(
            redacted_path("/webhooks/garmin/s3cr3t"),
            "/webhooks/garmin/[redacted]"
        );
        assert_eq!(redacted_path("/webhooks/stripe"), "/webhooks/stripe");
        assert_eq!(redacted_path("/api/activities"), "/api/activities");
    }

    #[test]
    fn a_link_code_or_chart_token_in_the_path_is_never_logged() {
        let config = RedactionConfig::new(false, "[REDACTED]".to_owned());
        for (path, logged) in [
            ("/r/0123456789abcdef0123456789abcdef", "/r/[redacted]"),
            ("/messaging/link/Zq3XYZZYcode", "/messaging/link/[redacted]"),
            ("/groups/join/XYZZY234", "/groups/join/[redacted]"),
            ("/api/invites/XYZZY234", "/api/invites/[redacted]"),
            ("/api/viz/XYZZYtoken.png", "/api/viz/[redacted]"),
        ] {
            let uri: http::Uri = path.parse().unwrap();
            let line = redacted_request_line(&uri, &config);
            // The whole line is pinned, so no part of the secret survives.
            assert_eq!(line, logged, "{path} logs its secret segment redacted");
        }
    }

    #[test]
    fn a_route_beside_a_secret_prefix_is_logged_verbatim() {
        for path in [
            "/api/messaging/link/init/slack",
            "/api/chat/groups/join",
            "/api/viz/",
            "/r/",
            "/rx/abc",
            "/api/invitesx/abc",
        ] {
            assert_eq!(
                redacted_path(path),
                path,
                "{path} carries no secret segment"
            );
        }
    }

    /// A value no generated name or filler can contain, so finding it in the
    /// output can only mean it leaked.
    fn secret() -> impl Strategy<Value = String> {
        "[A-Za-z0-9]{12}".prop_map(|s| format!("XYZZY{s}"))
    }

    /// A sensitive parameter name in any case, raw or with its `_` written
    /// as `%5F`, which a server decodes to the same name.
    fn sensitive_name() -> impl Strategy<Value = String> {
        (select(SENSITIVE_NAMES), any::<bool>(), any::<bool>()).prop_map(
            |(name, upper, encoded)| {
                let name = if upper {
                    name.to_ascii_uppercase()
                } else {
                    name.to_owned()
                };
                if encoded {
                    name.replace('_', "%5F")
                } else {
                    name
                }
            },
        )
    }

    /// An email address whose local part is long enough to be masked, with
    /// its `@` raw or percent-encoded the way a browser writes it in a query.
    fn email() -> impl Strategy<Value = (String, String)> {
        ("[a-z]{3,10}", "[a-z]{3,10}", "(com|org|ca)", any::<bool>()).prop_map(
            |(local, domain, tld, encoded)| {
                let at = if encoded { "%40" } else { "@" };
                (format!("{local}{at}{domain}.{tld}"), local)
            },
        )
    }

    proptest! {
        #[test]
        fn any_query_is_handled_without_panicking(query in any::<String>()) {
            // The property is that it returns: no input panics.
            drop(redact_query(&query, &RedactionConfig::default()));
        }

        #[test]
        fn any_text_is_masked_without_panicking(text in any::<String>()) {
            // The property is that it returns: no input panics.
            drop(mask_email(&text));
        }

        #[test]
        fn a_sensitive_value_never_survives(
            name in sensitive_name(),
            value in secret(),
            before in "([a-z]{1,6}=[a-z0-9]{0,6}&){0,3}",
            after in "(&[a-z]{1,6}=[a-z0-9]{0,6}){0,3}",
        ) {
            let query = format!("{before}{name}={value}{after}");
            let out = redact_query(&query, &RedactionConfig::default());
            prop_assert!(!out.contains("XYZZY"), "{query} -> {out}");
        }

        #[test]
        fn an_email_in_any_value_never_survives_whole(
            name in "(hint|next|redirect|q)",
            (address, local) in email(),
        ) {
            let query = format!("{name}={address}");
            let out = redact_query(&query, &RedactionConfig::default());
            prop_assert!(!out.contains(&address), "{query} -> {out}");
            // Only what stands for the local part: the name, a domain or a TLD can
            // spell the same letters, as `redirect` holds `rec`.
            let value = out.strip_prefix(&format!("{name}=")).unwrap_or(&out);
            let shown_local = value.split(['@', '%']).next().unwrap_or(value);
            prop_assert!(!shown_local.contains(&local), "the local part is masked: {query} -> {out}");
        }

        #[test]
        fn a_query_without_secrets_is_unchanged(
            query in "(page|limit|sort|provider)=[a-z0-9]{0,6}(&(page|limit|sort|provider)=[a-z0-9]{0,6}){0,3}",
        ) {
            prop_assert_eq!(redact_query(&query, &RedactionConfig::default()), query);
        }
    }

    /// Parity between the URLs that carry a bearer secret and the places that
    /// must never store one whole (carnet#1873).
    ///
    /// Nothing at runtime joins them: Google's load balancer and Cloud Run
    /// request logs store the full URL and Referer, and only the log
    /// exclusions keep them out, while our own logs redact through the nginx
    /// `$log_path` map and `redacted_path`. The exclusions' URL clauses are
    /// read from the monitoring contract, which dravr-chantier holds its
    /// terraform exclusions to (each one's scope to Google's request logs
    /// included).
    mod url_secret_parity {
        use std::fs;
        use std::path::Path;

        use pierre_test_support::monitoring_contract;
        use regex::Regex;

        use super::super::SECRET_PATH_SEGMENT_PREFIXES;

        /// Which field of a request log entry a URL is stored in.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Field {
            RequestUrl,
            Referer,
        }

        /// Every URL shape that carries a bearer secret, as Google logs it.
        ///
        /// This is the authoritative list: a route that takes a secret in its
        /// path or query gets a line here, and the test then demands an
        /// log exclusion in the monitoring contract that drops it. Each entry is the
        /// field, a representative URL, and the secret it carries.
        const SECRET_BEARING_URLS: &[(Field, &str, &str)] = &[
            (Field::RequestUrl, "https://app.dravr.ai/webhooks/garmin/T0K3N/sleeps", "Garmin push token"),
            (Field::RequestUrl, "https://app.dravr.ai/providers/connect?token=T0K3N", "connect link-token"),
            (Field::RequestUrl, "https://app.dravr.ai/providers/connect?provider=strava&token=T0K3N&success=1", "connect link-token"),
            (Field::RequestUrl, "https://app.dravr.ai/providers/connect/success?token=T0K3N", "connect link-token"),
            (Field::RequestUrl, "https://app.dravr.ai/providers/connect/intervals_icu?token=T0K3N", "connect link-token"),
            (Field::RequestUrl, "https://app.dravr.ai/providers/connect/import?token=T0K3N&source=x", "connect link-token"),
            (Field::RequestUrl, "https://api.dravr.ai/api/providers/connect/oauth-init/strava?token=T0K3N", "connect link-token"),
            (Field::RequestUrl, "https://app.dravr.ai/providers/signin?token=T0K3N", "sign-in link-token"),
            (Field::RequestUrl, "https://app.dravr.ai/providers/sciotte/login?token=T0K3N", "sign-in link-token"),
            (Field::RequestUrl, "https://app.dravr.ai/providers/signin/success?channel=c&target=t&token=T0K3N", "sign-in link-token"),
            (Field::RequestUrl, "https://app.dravr.ai/r/0123456789abcdef0123456789abcdef", "short-link code"),
            (Field::RequestUrl, "https://app.dravr.ai/ws/providers/sciotte/takeover?token=T0K3N", "takeover token"),
            (Field::RequestUrl, "https://app.dravr.ai/messaging/link/AbCdEfGhIjKlMnOpQrStUvWxYz012345", "chat link code"),
            (Field::RequestUrl, "https://app.dravr.ai/messaging/link/AbCdEfGhIjKlMnOpQrStUvWxYz012345?x=1", "chat link code"),
            (Field::RequestUrl, "https://app.dravr.ai/api/viz/T0K3N.png", "chart token"),
            (Field::RequestUrl, "https://app.dravr.ai/groups/join/ABCD2345", "group invite code"),
            (Field::RequestUrl, "https://app.dravr.ai/api/invites/ABCD2345", "group invite code"),
            (Field::Referer, "https://app.dravr.ai/groups/join/ABCD2345", "group invite code"),
            (Field::RequestUrl, "https://app.dravr.ai/signup?code=C0D3", "signup code"),
            (Field::RequestUrl, "https://app.dravr.ai/register?ref=x&code=C0D3", "signup code"),
            (Field::Referer, "https://app.dravr.ai/signup?code=C0D3", "signup code"),
            (Field::RequestUrl, "https://app.dravr.ai/api/messaging/webhook/messenger?hub.mode=subscribe&hub.verify_token=T0K3N&hub.challenge=c", "Meta verify token or app secret"),
            (Field::RequestUrl, "https://app.dravr.ai/__/auth/handler?state=S7AT3&code=T0K3N&scope=email", "Firebase sign-in authorization code"),
        ];

        /// Routes beside a secret-bearing one that must stay in the request logs.
        ///
        /// None carries a usable secret, and an exclusion as broad as their
        /// prefix would blind the runbooks that read them.
        const KEPT_URLS: &[(Field, &str)] = &[
            (
                Field::RequestUrl,
                "https://app.dravr.ai/__/auth/handler?apiKey=k&authType=signInViaRedirect",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/__/auth/iframe?apiKey=k",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/providers/connect/import/strava/activities",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/providers/connect?provider=strava",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/providers/connect?access_tokenish=1",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/messaging/link/auth",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/api/messaging/link/init/slack",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/api/messaging/link/callback/slack?state=s&code=c",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/auth/callback?code=c&state=s",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/oauth2/login/google/callback?code=c&state=s",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/api/oauth/authorize/strava",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/api/oauth/callback/strava?code=c&state=Zm9wYXF1ZS1zdGF0ZQ",
            ),
            (
                Field::RequestUrl,
                "https://app.dravr.ai/api/chat/groups/join",
            ),
            (Field::RequestUrl, "https://app.dravr.ai/signup"),
            (Field::RequestUrl, "https://app.dravr.ai/api/activities?r=1"),
            (
                Field::Referer,
                "https://app.dravr.ai/auth/callback?code=c&state=s",
            ),
            (Field::Referer, "https://app.dravr.ai/dashboard"),
        ];

        /// One clause of an exclusion filter on a URL field.
        enum Matcher {
            /// `field=~"re"`: an unanchored RE2 match.
            Regex(Regex),
            /// `field:"text"`: Cloud Logging's case-insensitive substring.
            Has(String),
        }

        impl Matcher {
            fn matches(&self, url: &str) -> bool {
                match self {
                    Self::Regex(re) => re.is_match(url),
                    Self::Has(text) => url.to_lowercase().contains(&text.to_lowercase()),
                }
            }
        }

        /// An exclusion's name and its clauses on `requestUrl` or `referer`.
        struct Exclusion {
            name: String,
            clauses: Vec<(Field, Matcher)>,
        }

        impl Exclusion {
            fn drops(&self, field: Field, url: &str) -> bool {
                self.clauses
                    .iter()
                    .any(|(on, matcher)| *on == field && matcher.matches(url))
            }
        }

        fn repo_file(relative: &str) -> String {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(relative);
            fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{} is readable: {e}", path.display()))
        }

        /// One contract key's clause: the URL field it reads and how it matches.
        fn clause(key: &str, pattern: &str) -> Option<(Field, Matcher)> {
            let (field, comparison) = key.rsplit('.').next()?.rsplit_once('_')?;
            let field = match field {
                "request_url" => Field::RequestUrl,
                "referer" => Field::Referer,
                _ => return None,
            };
            let matcher =
                match comparison {
                    "matches" => Matcher::Regex(Regex::new(pattern).unwrap_or_else(|e| {
                        panic!("{pattern:?} is RE2 syntax (no lookaround): {e}")
                    })),
                    "has" => Matcher::Has(pattern.to_owned()),
                    _ => return None,
                };
            Some((field, matcher))
        }

        /// Every log exclusion the monitoring contract lists, in order.
        fn exclusions() -> Vec<Exclusion> {
            let mut exclusions: Vec<Exclusion> = Vec::new();
            for key in monitoring_contract::keys_with_prefix("log_exclusion.") {
                let name = key
                    .strip_prefix("log_exclusion.")
                    .and_then(|rest| rest.split_once('.'))
                    .map_or_else(
                        || panic!("{key} names its exclusion"),
                        |(name, _)| name.to_owned(),
                    );
                let clauses: Vec<(Field, Matcher)> = monitoring_contract::values(key)
                    .into_iter()
                    .map(|pattern| {
                        clause(key, pattern)
                            .unwrap_or_else(|| panic!("{key} is a URL field and comparison"))
                    })
                    .collect();
                match exclusions.iter_mut().find(|ex| ex.name == name) {
                    Some(exclusion) => exclusion.clauses.extend(clauses),
                    None => exclusions.push(Exclusion { name, clauses }),
                }
            }
            assert!(
                !exclusions.is_empty(),
                "the monitoring contract lists the log exclusions"
            );
            exclusions
        }

        #[test]
        fn every_secret_bearing_url_is_dropped_from_googles_request_logs() {
            let exclusions = exclusions();
            for (field, url, secret) in SECRET_BEARING_URLS {
                assert!(
                    exclusions.iter().any(|ex| ex.drops(*field, url)),
                    "no log exclusion in the monitoring contract drops the {secret} in {field:?} {url}"
                );
            }
        }

        #[test]
        fn no_exclusion_drops_a_route_that_carries_no_secret() {
            let exclusions = exclusions();
            for (field, url) in KEPT_URLS {
                let dropping: Vec<&str> = exclusions
                    .iter()
                    .filter(|ex| ex.drops(*field, url))
                    .map(|ex| ex.name.as_str())
                    .collect();
                assert!(
                    dropping.is_empty(),
                    "{dropping:?} drop {field:?} {url}, which carries no secret"
                );
            }
        }

        #[test]
        fn every_exclusion_answers_to_a_listed_secret() {
            for exclusion in exclusions() {
                assert!(
                    SECRET_BEARING_URLS
                        .iter()
                        .any(|(field, url, _)| exclusion.drops(*field, url)),
                    "{} drops no URL in SECRET_BEARING_URLS: list the secret it is for",
                    exclusion.name
                );
            }
        }

        #[test]
        fn every_secret_path_prefix_is_redacted_by_nginx_and_excluded() {
            let nginx = repo_file("docker/images/frontend/nginx.conf");
            let alternation = nginx
                .split("(?<secret_prefix>")
                .nth(1)
                .and_then(|rest| rest.split(")[^/]+").next())
                .expect("the $log_path map captures a secret_prefix");
            let mut in_nginx: Vec<&str> = alternation.split('|').collect();
            let mut in_rust = SECRET_PATH_SEGMENT_PREFIXES.to_vec();
            in_nginx.sort_unstable();
            in_rust.sort_unstable();
            assert_eq!(
                in_nginx, in_rust,
                "nginx $log_path redacts exactly SECRET_PATH_SEGMENT_PREFIXES"
            );

            for prefix in SECRET_PATH_SEGMENT_PREFIXES {
                assert!(
                    SECRET_BEARING_URLS.iter().any(|(field, url, _)| {
                        *field == Field::RequestUrl
                            && url
                                .split_once("://")
                                .and_then(|(_, rest)| rest.find('/').map(|at| &rest[at..]))
                                .is_some_and(|path| path.starts_with(prefix))
                    }),
                    "{prefix} has a SECRET_BEARING_URLS entry, so its exclusion is checked"
                );
            }
        }
    }
}
