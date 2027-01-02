// ABOUTME: Which e-mail domains a stranger may sign up with: no reserved name, no disposable inbox, no domain without a mail server
// ABOUTME: The lists are compiled in; the mail-server question goes to DNS over HTTPS, bounded, cached, and open on a resolver fault

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The address a self-serve sign-up gives has to be one that can receive the
//! confirmation link (carnet#2224).
//!
//! Three questions, cheapest first:
//!
//! 1. is the domain reserved (RFC 2606, RFC 6761 and the names networks keep
//!    for themselves)? No mail ever reaches one;
//! 2. is it a disposable inbox? [`DISPOSABLE_DOMAINS`] is a maintained public
//!    list, its source, commit and licence noted in the file's header;
//! 3. does it receive mail? It has an `MX` record, or, as RFC 5321 §5.1 falls
//!    back to, an address record. A null `MX` (RFC 7505) says it does not.
//!
//! Only the third leaves the process. It is asked within [`LOOKUP_TIMEOUT`],
//! its answer is kept in the shared cache, and a resolver that fails or is
//! slow admits the address: the confirmation link still decides.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use pierre_cache::{Cache, CacheKey, CacheResource};
use pierre_core::error_helpers::validation_error;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::http_client::api_client;
use pierre_core::models::TenantId;
use serde::Deserialize;
use tokio::time::timeout;
use tracing::{debug, info, warn};
use url::Host;
use uuid::Uuid;

/// What a sign-up with an address on a refused domain reads.
pub const EMAIL_DOMAIN_REFUSED: &str =
    "This email domain cannot receive our mail. Use an address you can open.";

/// The maintained list of disposable-inbox domains, comments included.
const DISPOSABLE_DOMAINS: &str = include_str!("disposable_domains.txt");

/// Names no mail is ever delivered to, each with everything under it: the
/// special-use names of RFC 2606, RFC 6761, RFC 6762, RFC 7686 and RFC 8375,
/// and the suffixes private networks use.
const RESERVED_DOMAINS: [&str; 17] = [
    "example",
    "example.com",
    "example.net",
    "example.org",
    "test",
    "invalid",
    "localhost",
    "localdomain",
    "local",
    "onion",
    "internal",
    "intranet",
    "lan",
    "home",
    "corp",
    "private",
    "arpa",
];

/// The most time one sign-up spends asking whether its domain receives mail.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a domain found to receive mail is not asked about again.
const FOUND_TTL: Duration = Duration::from_hours(24);

/// How long a domain found to receive none is not asked about again: short,
/// so one that has just been set up is not refused for a day.
const NOT_FOUND_TTL: Duration = Duration::from_mins(15);

/// The cache key namespace of the answers.
const CACHE_NAMESPACE: &str = "signup_mail_domain";

/// Google Public DNS, asked over HTTPS in JSON.
const DNS_RESOLVE_URL: &str = "https://dns.google/resolve";

/// DNS response code: the name exists.
const NOERROR: u16 = 0;

/// DNS response code: the name does not exist.
const NXDOMAIN: u16 = 3;

/// The list's domains, its comment lines left out.
static DISPOSABLE: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    DISPOSABLE_DOMAINS
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
});

/// Whether a domain receives mail, as far as the resolver says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailHost {
    /// It has a mail server, or an address that can be one
    Found,
    /// It has none, or does not exist
    NotFound,
    /// The resolver could not be asked
    Unknown,
}

/// Asks whether a domain receives mail.
#[async_trait]
pub trait MailHostLookup: Send + Sync {
    /// Whether `domain`, in its ASCII form, receives mail.
    async fn mail_host(&self, domain: &str) -> MailHost;
}

/// The record types the lookup asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordType {
    A,
    Mx,
    Aaaa,
}

impl RecordType {
    /// The type's DNS number.
    const fn code(self) -> u16 {
        match self {
            Self::A => 1,
            Self::Mx => 15,
            Self::Aaaa => 28,
        }
    }
}

/// One record of a JSON DNS answer.
#[derive(Debug, Deserialize)]
struct DnsRecord {
    #[serde(rename = "type")]
    record_type: u16,
    data: String,
}

/// A JSON DNS answer.
#[derive(Debug, Deserialize)]
struct DnsAnswer {
    #[serde(rename = "Status")]
    status: u16,
    #[serde(rename = "Answer", default)]
    answers: Vec<DnsRecord>,
}

impl DnsAnswer {
    /// What the records of `wanted` in this answer say. `None` when the name
    /// exists and holds none, which an `MX` question follows with the address
    /// records.
    fn verdict(&self, wanted: RecordType) -> Option<MailHost> {
        match self.status {
            NOERROR => {}
            NXDOMAIN => return Some(MailHost::NotFound),
            _ => return Some(MailHost::Unknown),
        }
        let mut records = self
            .answers
            .iter()
            .filter(|record| record.record_type == wanted.code())
            .peekable();
        records.peek()?;
        // A null MX (`0 .`) names the root as its host: no mail here.
        let null_mx = wanted == RecordType::Mx
            && records.all(|record| record.data.split_whitespace().last() == Some("."));
        Some(if null_mx {
            MailHost::NotFound
        } else {
            MailHost::Found
        })
    }
}

/// The production lookup: DNS over HTTPS.
#[derive(Debug, Clone)]
pub struct DnsOverHttps {
    /// The JSON resolver; a test serves it from a local listener
    resolve_url: String,
}

impl Default for DnsOverHttps {
    fn default() -> Self {
        Self::at(DNS_RESOLVE_URL)
    }
}

impl DnsOverHttps {
    /// A lookup against the JSON resolver at `resolve_url`.
    fn at(resolve_url: &str) -> Self {
        Self {
            resolve_url: resolve_url.to_owned(),
        }
    }

    /// Ask for `domain`'s records of one type.
    async fn ask(&self, domain: &str, wanted: RecordType) -> Result<DnsAnswer, String> {
        let record_type = wanted.code().to_string();
        let response = api_client()
            .get(&self.resolve_url)
            .query(&[("name", domain), ("type", record_type.as_str())])
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("status {}", response.status().as_u16()));
        }
        response.json().await.map_err(|e| e.to_string())
    }
}

#[async_trait]
impl MailHostLookup for DnsOverHttps {
    async fn mail_host(&self, domain: &str) -> MailHost {
        for wanted in [RecordType::Mx, RecordType::A, RecordType::Aaaa] {
            match self.ask(domain, wanted).await {
                Ok(answer) => {
                    if let Some(verdict) = answer.verdict(wanted) {
                        return verdict;
                    }
                }
                Err(e) => {
                    warn!(error = %e, "The mail-server lookup of a sign-up domain failed");
                    return MailHost::Unknown;
                }
            }
        }
        MailHost::NotFound
    }
}

/// Whether `domain` is one of `names`, or under one, `names` being asked for
/// each of the domain's own suffixes.
fn is_or_is_under(domain: &str, names: impl Fn(&str) -> bool) -> bool {
    let mut rest = domain;
    loop {
        if names(rest) {
            return true;
        }
        match rest.split_once('.') {
            Some((_, parent)) => rest = parent,
            None => return false,
        }
    }
}

/// The ASCII form of the domain `email` is at, `None` when it is no domain
/// name as a whole (an IP literal, a name with a path or a port after it).
fn ascii_domain(email: &str) -> Option<String> {
    let (_, domain) = email.rsplit_once('@')?;
    // `Host::parse` would decode a percent-escape into the name.
    if domain.contains('%') {
        return None;
    }
    match Host::parse(domain.trim_end_matches('.')).ok()? {
        Host::Domain(host) if host.contains('.') => Some(host),
        _ => None,
    }
}

/// The check self-serve sign-up runs on the domain of a typed address.
///
/// Cloned handles share one lookup.
#[derive(Clone)]
pub struct SignupDomains {
    lookup: Arc<dyn MailHostLookup>,
}

impl fmt::Debug for SignupDomains {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignupDomains").finish_non_exhaustive()
    }
}

impl SignupDomains {
    /// The check, asking `lookup` whether a domain receives mail.
    #[must_use]
    pub fn new(lookup: Arc<dyn MailHostLookup>) -> Self {
        Self { lookup }
    }

    /// The check a server whose public URL is `public_url` runs: the
    /// production lookup behind an HTTPS one, and none on a local stack, whose
    /// accounts live on `example.com` and whose tests reach no network.
    #[must_use]
    pub fn for_public_url(public_url: &str) -> Option<Self> {
        if !public_url.starts_with("https://") {
            info!("Sign-up domain check off: the server has no HTTPS public URL");
            return None;
        }
        info!("Sign-up domain check on: reserved, disposable and mail-less domains are refused");
        Some(Self::new(Arc::new(DnsOverHttps::default())))
    }

    /// Admit `email`'s domain, or refuse the sign-up.
    ///
    /// # Errors
    ///
    /// Returns an invalid-input error reading [`EMAIL_DOMAIN_REFUSED`] for a
    /// reserved or disposable domain and for one that receives no mail.
    pub async fn admit(&self, cache: &Cache, email: &str) -> AppResult<()> {
        let Some(domain) = ascii_domain(email) else {
            return Err(refused("not a domain name"));
        };
        if is_or_is_under(&domain, |name| RESERVED_DOMAINS.contains(&name)) {
            return Err(refused("reserved"));
        }
        if is_or_is_under(&domain, |name| DISPOSABLE.contains(name)) {
            return Err(refused("disposable"));
        }
        if self.receives_mail(cache, &domain).await {
            Ok(())
        } else {
            Err(refused("no mail server"))
        }
    }

    /// Whether `domain` receives mail, from the cache or the resolver. An
    /// answer nobody could give is yes, and is not kept.
    async fn receives_mail(&self, cache: &Cache, domain: &str) -> bool {
        let key = CacheKey::new(
            TenantId::nil(),
            Uuid::nil(),
            CACHE_NAMESPACE.to_owned(),
            CacheResource::Custom(domain.to_owned()),
        );
        match cache.get::<bool>(&key).await {
            Ok(Some(known)) => return known,
            Ok(None) => {}
            Err(e) => debug!(error = %e, "Could not read a sign-up domain's cached answer"),
        }
        let (receives, ttl) = match self.look_up(domain).await {
            MailHost::Found => (true, FOUND_TTL),
            MailHost::NotFound => (false, NOT_FOUND_TTL),
            MailHost::Unknown => return true,
        };
        if let Err(e) = cache.set(&key, &receives, ttl).await {
            debug!(error = %e, "Could not cache a sign-up domain's answer");
        }
        receives
    }

    /// The resolver's answer for `domain`, unknown past [`LOOKUP_TIMEOUT`].
    async fn look_up(&self, domain: &str) -> MailHost {
        timeout(LOOKUP_TIMEOUT, self.lookup.mail_host(domain))
            .await
            .unwrap_or_else(|_| {
                warn!("The mail-server lookup of a sign-up domain timed out; admitting it");
                MailHost::Unknown
            })
    }
}

/// The refusal of a sign-up over its address's domain.
fn refused(reason: &'static str) -> AppError {
    warn!(reason, "Self-serve sign-up refused: its email domain");
    validation_error(EMAIL_DOMAIN_REFUSED)
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pierre_cache::CacheConfig;
    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use url::Url;

    use super::*;

    /// A lookup that answers the same for every domain and counts its calls.
    struct Fixed {
        answer: MailHost,
        asked: AtomicUsize,
    }

    #[async_trait]
    impl MailHostLookup for Fixed {
        async fn mail_host(&self, _domain: &str) -> MailHost {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.answer
        }
    }

    /// A lookup that never answers.
    struct Silent;

    #[async_trait]
    impl MailHostLookup for Silent {
        async fn mail_host(&self, _domain: &str) -> MailHost {
            pending().await
        }
    }

    fn fixed(answer: MailHost) -> (Arc<Fixed>, SignupDomains) {
        let lookup = Arc::new(Fixed {
            answer,
            asked: AtomicUsize::new(0),
        });
        (Arc::clone(&lookup), SignupDomains::new(lookup))
    }

    async fn cache() -> Cache {
        Cache::new(CacheConfig {
            enable_background_cleanup: false,
            ..CacheConfig::default()
        })
        .await
        .expect("an in-memory cache")
    }

    #[tokio::test]
    async fn reserved_and_disposable_domains_are_refused_without_asking_dns() {
        let (lookup, domains) = fixed(MailHost::Found);
        let cache = cache().await;
        for email in [
            "a@example.com",
            "a@mail.example.org",
            "a@shop.test",
            "a@host.localhost",
            "a@nas.local",
            "a@mailinator.com",
            "a@inbox.mailinator.com",
            "a@127.0.0.1",
            "a@[127.0.0.1]",
            "a@gmail.com/mail",
            "a@gmail.com?mail",
            "a@gmail.com#mail",
            "a@gmail.com:443",
            "a@gmail%2ecom",
        ] {
            let refusal = domains
                .admit(&cache, email)
                .await
                .expect_err("a domain that receives no mail of ours");
            assert!(
                refusal.message.ends_with(EMAIL_DOMAIN_REFUSED),
                "{email}: {refusal}"
            );
        }
        assert_eq!(
            lookup.asked.load(Ordering::SeqCst),
            0,
            "the lists decide alone"
        );
    }

    #[tokio::test]
    async fn a_domain_is_refused_only_when_the_resolver_says_it_has_no_mail() {
        let cache = cache().await;
        let (_, without_mail) = fixed(MailHost::NotFound);
        assert!(
            without_mail.admit(&cache, "a@no-mail.fr").await.is_err(),
            "no mail server, no account"
        );
        let (_, faulty) = fixed(MailHost::Unknown);
        assert!(
            faulty.admit(&cache, "a@unasked.fr").await.is_ok(),
            "a resolver fault admits"
        );
        let (_, working) = fixed(MailHost::Found);
        assert!(
            working.admit(&cache, "a@gmail.com").await.is_ok(),
            "a mail server admits"
        );
    }

    #[tokio::test]
    async fn an_answer_is_kept_and_a_fault_is_not() {
        let cache = cache().await;
        let (known, domains) = fixed(MailHost::Found);
        domains.admit(&cache, "a@kept.fr").await.expect("admitted");
        domains.admit(&cache, "b@Kept.fr").await.expect("admitted");
        assert_eq!(
            known.asked.load(Ordering::SeqCst),
            1,
            "the second sign-up reads the cache"
        );

        let (faulty, domains) = fixed(MailHost::Unknown);
        domains
            .admit(&cache, "a@faulty.fr")
            .await
            .expect("admitted");
        domains
            .admit(&cache, "b@faulty.fr")
            .await
            .expect("admitted");
        assert_eq!(
            faulty.asked.load(Ordering::SeqCst),
            2,
            "a fault is asked about again"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_resolver_that_never_answers_admits_within_the_bound() {
        let cache = cache().await;
        let domains = SignupDomains::new(Arc::new(Silent));
        assert!(
            domains.admit(&cache, "a@slow.fr").await.is_ok(),
            "a slow resolver does not hold the sign-up"
        );
    }

    /// Answer one question on `stream` from `zone`, an unknown one with an
    /// existing name that holds no such record.
    async fn answer(mut stream: TcpStream, zone: &Value) {
        let mut buffer = vec![0_u8; 4096];
        let read = stream.read(&mut buffer).await.expect("a request");
        let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
        let target = request.split_whitespace().nth(1).expect("its target");
        let asked = Url::parse(&format!("http://resolver{target}")).expect("a URL");
        let value = |name: &str| {
            asked
                .query_pairs()
                .find(|(key, _)| key == name)
                .map_or_else(String::new, |(_, value)| value.into_owned())
        };
        let body = zone
            .get(format!("{}/{}", value("name"), value("type")))
            .cloned()
            .unwrap_or_else(|| json!({ "Status": 0 }))
            .to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream
            .write_all(response.as_bytes())
            .await
            .expect("the answer is read");
    }

    /// Serve `zone` (`name/type` to a JSON answer) as the resolver does.
    async fn resolver(zone: Value) -> DnsOverHttps {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = listener.local_addr().expect("its address");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                answer(stream, &zone).await;
            }
        });
        DnsOverHttps::at(&format!("http://{address}/resolve"))
    }

    #[tokio::test]
    async fn the_lookup_reads_mail_servers_then_falls_back_to_addresses() {
        let lookup = resolver(json!({
            "mx.fr/15": { "Status": 0, "Answer": [{ "type": 15, "data": "10 mx1.mx.fr." }] },
            "null.fr/15": { "Status": 0, "Answer": [{ "type": 15, "data": "0 ." }] },
            "null.fr/1": { "Status": 0, "Answer": [{ "type": 1, "data": "192.0.2.1" }] },
            "address.fr/1": { "Status": 0, "Answer": [{ "type": 1, "data": "192.0.2.1" }] },
            "six.fr/28": { "Status": 0, "Answer": [{ "type": 28, "data": "2001:db8::1" }] },
            "gone.fr/15": { "Status": 3 },
            "fault.fr/15": { "Status": 2 },
        }))
        .await;
        for (domain, expected, why) in [
            ("mx.fr", MailHost::Found, "a mail server"),
            ("null.fr", MailHost::NotFound, "a null MX ends the question"),
            (
                "address.fr",
                MailHost::Found,
                "an address stands in for an MX",
            ),
            ("six.fr", MailHost::Found, "an IPv6 address does too"),
            ("bare.fr", MailHost::NotFound, "neither record"),
            ("gone.fr", MailHost::NotFound, "no such domain"),
            ("fault.fr", MailHost::Unknown, "the resolver failed"),
        ] {
            assert_eq!(lookup.mail_host(domain).await, expected, "{domain}: {why}");
        }
    }

    #[test]
    fn the_compiled_list_is_loaded_without_its_comments() {
        assert!(
            DISPOSABLE.len() > 10_000,
            "the whole list is compiled in: {}",
            DISPOSABLE.len()
        );
        assert!(
            DISPOSABLE
                .iter()
                .all(|name| name.contains('.') && !name.contains(char::is_whitespace)),
            "every line kept is a domain"
        );
        assert!(
            !DISPOSABLE.contains("gmail.com"),
            "an everyday mailbox is not disposable"
        );
    }

    #[test]
    fn only_a_server_behind_https_runs_the_check() {
        assert!(
            SignupDomains::for_public_url("http://localhost:8081").is_none(),
            "a local stack signs up example.com accounts"
        );
        assert!(
            SignupDomains::for_public_url("https://api.dravr.ai").is_some(),
            "a public server checks"
        );
    }
}
