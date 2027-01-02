// ABOUTME: What this process remembers of client metadata documents, so a step of a sign-in rarely fetches one
// ABOUTME: Four bounded maps kept apart: fresh stored clients, documents read, recent failures, hosts that served one
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use pierre_core::models::OAuth2Client;

use super::CimdError;

/// How long a stored client is used before its document is fetched again.
const STORED_TTL: Duration = Duration::from_hours(24);

/// How long a document read for a client with no row yet is used: the steps of
/// one sign-in (authorize, a provider's sign-in, consent, the code) share one
/// fetch.
const UNSTORED_TTL: Duration = Duration::from_mins(10);

/// How long a document that could not be used is not fetched again.
const FAILURE_TTL: Duration = Duration::from_mins(1);

/// How long a host is remembered as having served a valid document. Past it,
/// a stored client of the host still says so.
const HOST_TTL: Duration = Duration::from_hours(24);

/// The most stored clients and hosts remembered.
const MAX_SEEN: usize = 4096;

/// The most failures remembered.
const MAX_FAILURES: usize = 1024;

/// The most unstored documents remembered; each is at most the size of a
/// fetched document.
const MAX_UNSTORED: usize = 256;

/// A map whose entries lapse after `ttl`, holding at most `capacity`.
#[derive(Debug)]
struct Lapsing<V> {
    entries: HashMap<String, (Instant, V)>,
    ttl: Duration,
    capacity: usize,
}

impl<V> Lapsing<V> {
    fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            ttl,
            capacity,
        }
    }

    fn get(&self, key: &str, now: Instant) -> Option<&V> {
        let (at, value) = self.entries.get(key)?;
        (now.saturating_duration_since(*at) < self.ttl).then_some(value)
    }

    /// Keep `value` under `key`. A full map drops its lapsed entries, then its
    /// oldest.
    fn insert(&mut self, key: &str, value: V, now: Instant) {
        if self.entries.len() >= self.capacity && !self.entries.contains_key(key) {
            let ttl = self.ttl;
            self.entries
                .retain(|_, (at, _)| now.saturating_duration_since(*at) < ttl);
            if self.entries.len() >= self.capacity {
                let oldest = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(key, _)| key.clone());
                if let Some(oldest) = oldest {
                    self.entries.remove(&oldest);
                }
            }
        }
        self.entries.insert(key.to_owned(), (now, value));
    }

    fn remove(&mut self, key: &str) {
        self.entries.remove(key);
    }
}

/// The client a document describes, and the Host Profile it declares.
#[derive(Debug, Clone)]
pub(super) struct DescribedClient {
    pub(super) client: OAuth2Client,
    pub(super) host_profile: Option<String>,
}

/// What a remembered fetch of an unstored client's document found.
#[derive(Debug, Clone)]
pub(super) enum Remembered {
    /// The document, read within `UNSTORED_TTL`
    Document(Box<DescribedClient>),
    /// Why it could not be used, within `FAILURE_TTL`
    Failure(CimdError),
}

#[derive(Debug)]
struct Maps {
    stored: Lapsing<()>,
    unstored: Lapsing<DescribedClient>,
    failures: Lapsing<CimdError>,
    hosts: Lapsing<()>,
}

/// What one fetcher's documents were last seen to say.
///
/// Each kind has its own map and bound, so a flood of failing URLs never
/// pushes out a document that was read, nor a host that served one.
#[derive(Debug)]
pub(super) struct DocumentMemory(Mutex<Maps>);

impl DocumentMemory {
    pub(super) fn new() -> Self {
        Self(Mutex::new(Maps {
            stored: Lapsing::new(STORED_TTL, MAX_SEEN),
            unstored: Lapsing::new(UNSTORED_TTL, MAX_UNSTORED),
            failures: Lapsing::new(FAILURE_TTL, MAX_FAILURES),
            hosts: Lapsing::new(HOST_TTL, MAX_SEEN),
        }))
    }

    fn maps(&self) -> MutexGuard<'_, Maps> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the stored client `client_id` was read from its document
    /// recently enough to use as it is.
    pub(super) fn is_fresh(&self, client_id: &str, now: Instant) -> bool {
        self.maps().stored.get(client_id, now).is_some()
    }

    /// `client_id` has a row that says what its document says now.
    pub(super) fn stored(&self, client_id: &str, now: Instant) {
        let mut maps = self.maps();
        maps.unstored.remove(client_id);
        maps.stored.insert(client_id, (), now);
    }

    /// What the last fetch of `client_id` found, while it still counts.
    pub(super) fn recall(&self, client_id: &str, now: Instant) -> Option<Remembered> {
        let maps = self.maps();
        if let Some(described) = maps.unstored.get(client_id, now) {
            return Some(Remembered::Document(Box::new(described.clone())));
        }
        maps.failures
            .get(client_id, now)
            .cloned()
            .map(Remembered::Failure)
    }

    /// `client_id`'s document was read, and it has no row.
    pub(super) fn unstored(&self, client_id: &str, described: DescribedClient, now: Instant) {
        self.maps().unstored.insert(client_id, described, now);
    }

    /// `client_id`'s document could not be used, for `error`.
    pub(super) fn failed(&self, client_id: &str, error: CimdError, now: Instant) {
        self.maps().failures.insert(client_id, error, now);
    }

    /// `host` served a valid document.
    pub(super) fn host_served(&self, host: &str, now: Instant) {
        self.maps().hosts.insert(host, (), now);
    }

    /// Whether `host` served a valid document within `HOST_TTL`.
    pub(super) fn is_known_host(&self, host: &str, now: Instant) -> bool {
        self.maps().hosts.get(host, now).is_some()
    }
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;

    use super::super::client_from_document;
    use super::*;

    const URL: &str = "https://app.example/client.json";

    fn described() -> DescribedClient {
        let body =
            format!(r#"{{"client_id":"{URL}","redirect_uris":["https://app.example/callback"]}}"#);
        DescribedClient {
            client: client_from_document(URL, body.as_bytes(), Timestamp::now()).unwrap(),
            host_profile: None,
        }
    }

    #[test]
    fn a_failure_is_remembered_for_a_minute() {
        let memory = DocumentMemory::new();
        let now = Instant::now();
        memory.failed(URL, CimdError::Status(404), now);
        assert!(
            matches!(
                memory.recall(URL, now + Duration::from_secs(59)),
                Some(Remembered::Failure(CimdError::Status(404)))
            ),
            "bug: a failure lapsed inside its minute"
        );
        assert!(
            memory.recall(URL, now + FAILURE_TTL).is_none(),
            "bug: a failure outlived its minute"
        );
    }

    #[test]
    fn a_flood_of_failures_stays_bounded_and_keeps_every_document() {
        let memory = DocumentMemory::new();
        let now = Instant::now();
        memory.unstored(URL, described(), now);
        memory.stored("https://stored.example/client.json", now);
        memory.host_served("app.example", now);
        for n in 0..(MAX_FAILURES * 2) {
            let url = format!("https://silent.example/{n}");
            memory.failed(&url, CimdError::Status(503), now);
        }
        assert_eq!(
            memory.maps().failures.entries.len(),
            MAX_FAILURES,
            "bug: the failures are not bounded"
        );
        assert!(
            matches!(memory.recall(URL, now), Some(Remembered::Document(_))),
            "bug: failures pushed out a document that was read"
        );
        assert!(
            memory.is_fresh("https://stored.example/client.json", now),
            "bug: failures pushed out a stored client"
        );
        assert!(
            memory.is_known_host("app.example", now),
            "bug: failures pushed out a known host"
        );
    }

    #[test]
    fn a_full_map_drops_its_oldest_entry() {
        let start = Instant::now();
        let mut map = Lapsing::new(Duration::from_mins(1), 2);
        map.insert("first", 1, start);
        map.insert("second", 2, start + Duration::from_secs(1));
        let now = start + Duration::from_secs(2);
        map.insert("third", 3, now);
        assert!(map.get("first", now).is_none(), "bug: the oldest was kept");
        assert_eq!(map.get("second", now), Some(&2), "bug: a newer one went");
        assert_eq!(map.get("third", now), Some(&3), "bug: the new one is out");
    }

    #[test]
    fn a_document_that_gets_a_row_is_fresh_and_no_longer_recalled() {
        let memory = DocumentMemory::new();
        let now = Instant::now();
        memory.unstored(URL, described(), now);
        memory.stored(URL, now);
        assert!(memory.is_fresh(URL, now), "bug: a new row reads as stale");
        assert!(
            memory.recall(URL, now).is_none(),
            "bug: a stored client still reads as unstored"
        );
    }
}
