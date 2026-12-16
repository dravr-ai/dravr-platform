// ABOUTME: A lock per key that holds across every instance: one clear of a provider, one billing change per user, at a time
// ABOUTME: A keyed in-process mutex on every backend, plus a transaction-scoped advisory lock across instances on PostgreSQL
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The keyed lock
//!
//! Two flows read a state, call an upstream service and write what came of
//! it, and neither may run twice at once for one key:
//!
//! - **A provider clear.** A disconnect reads whether the provider is still
//!   held, then clears it. Two disconnects of one pair arriving together both
//!   read "held" before either clears, so both revoke, both purge and both
//!   count `provider.disconnected` (carnet#1838).
//! - **A billing change.** A checkout reads what the user already pays for,
//!   then opens a session; a webhook reads the stored subscription, then
//!   replaces it. Two at once could sell a user two plans (carnet#1062).
//!
//! The lock is held across the read and the write: the second request waits,
//! then reads what the first one left. It is not re-entrant, so a holder
//! never calls into code that takes the same key.
//!
//! Two layers, taken in this order:
//!
//! - **In-process**: a mutex per key, on every backend. It is the whole lock
//!   on `SQLite`, which serves one process. On PostgreSQL it queues the
//!   waiters of one instance in memory, so they do not each pin a pooled
//!   connection while the holder needs connections for its own work.
//! - **Across instances, PostgreSQL only**: `pg_advisory_xact_lock` on a
//!   transaction left open for the lock's life. The work spans upstream
//!   HTTP calls and many repositories, so it cannot run inside that
//!   transaction; the transaction exists only to scope the lock. A request
//!   cancelled midway drops it, the pool rolls it back on release, and the
//!   lock goes with it — a session-level lock would instead return to the
//!   pool still held.
//!
//! Between the two, on PostgreSQL, the holder takes one of the instance's
//! lock slots. A held lock pins a pooled connection and its work needs
//! another, so a pool whose every connection is a lock's would stop: each
//! holder waits for a connection only another holder can free. A burst of
//! renewals, each for another user, is enough of them. [`lock_slots`] keeps
//! most of the pool out of the locks' reach.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

#[cfg(feature = "postgresql")]
use pierre_core::errors::AppError;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
#[cfg(feature = "postgresql")]
use tokio::sync::OwnedSemaphorePermit;
#[cfg(any(feature = "postgresql", test))]
use tokio::sync::Semaphore;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use uuid::Uuid;

#[cfg(feature = "postgresql")]
use crate::backends::postgres::PostgresDatabase;
use crate::database::Database;

/// Take the transaction-scoped advisory lock of a key.
///
/// The key is hashed by the server (`hashtextextended`), so every instance
/// and every build derives the same lock id from it.
#[cfg(feature = "postgresql")]
const ADVISORY_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))";

/// The keyed locks one process may hold at once on PostgreSQL.
#[cfg(any(feature = "postgresql", test))]
pub(crate) type LockSlots = Arc<Semaphore>;

/// The slots for a pool of `max_connections`: a third of it, and at least one.
///
/// The other two thirds stay for the holders' own queries and for every
/// request that takes no lock.
#[cfg(any(feature = "postgresql", test))]
pub(crate) fn lock_slots(max_connections: u32) -> LockSlots {
    let slots = usize::try_from(max_connections / 3).unwrap_or(Semaphore::MAX_PERMITS);
    Arc::new(Semaphore::new(slots.clamp(1, Semaphore::MAX_PERMITS)))
}

/// One async mutex per key somebody holds or waits on. Entries are
/// weak, so a key nobody holds is dropped on the next acquire.
static LOCAL_LOCKS: LazyLock<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The key of clearing one user's provider in one tenant: the user-facing provider, so
/// the two backends of a coalesced pair share it.
pub(crate) fn provider_clear_key(user_id: Uuid, tenant_id: TenantId, provider: &str) -> String {
    format!("provider-clear:{user_id}:{tenant_id}:{provider}")
}

/// The key of one user's billing: every change the platform makes at the
/// billing provider for them, and every provider event it applies.
pub(crate) fn billing_key(user_id: Uuid) -> String {
    format!("billing:{user_id}")
}

/// Wait for the in-process mutex of `key` and hold it.
async fn hold_local(key: &str) -> OwnedMutexGuard<()> {
    let mutex = {
        let mut locks = LOCAL_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, held| held.strong_count() > 0);
        let live = locks.get(key).and_then(Weak::upgrade);
        live.unwrap_or_else(|| {
            let fresh = Arc::new(AsyncMutex::new(()));
            locks.insert(key.to_owned(), Arc::downgrade(&fresh));
            fresh
        })
    };
    mutex.lock_owned().await
}

/// Held while the work of one key runs; dropping it releases it.
///
/// Opaque: nothing reads through it, it only marks the span. A drop ends it
/// on every path, a cancelled request included: the pool rolls the advisory
/// lock's transaction back when it takes the connection back (it wrote
/// nothing), and the in-process mutex is freed.
pub struct KeyedLock {
    /// The transaction scoping the PostgreSQL advisory lock, `None` on
    /// `SQLite`, and the slot it counts against. Declared first so it drops
    /// first: this instance's next waiter is let through only once the
    /// rollback is queued.
    #[cfg(feature = "postgresql")]
    _remote: Option<(
        sqlx::Transaction<'static, sqlx::Postgres>,
        OwnedSemaphorePermit,
    )>,
    /// The in-process layer.
    _local: OwnedMutexGuard<()>,
}

impl fmt::Debug for KeyedLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyedLock").finish_non_exhaustive()
    }
}

impl KeyedLock {
    /// A lock held by the in-process layer alone (`SQLite`).
    const fn local(local: OwnedMutexGuard<()>) -> Self {
        Self {
            #[cfg(feature = "postgresql")]
            _remote: None,
            _local: local,
        }
    }

    /// A lock held in process and by the advisory lock `remote` scopes, in
    /// `slot`.
    #[cfg(feature = "postgresql")]
    const fn with_remote(
        local: OwnedMutexGuard<()>,
        remote: sqlx::Transaction<'static, sqlx::Postgres>,
        slot: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            _remote: Some((remote, slot)),
            _local: local,
        }
    }
}

impl Database {
    /// The lock of `key` on `SQLite`: one process serves the database, so the
    /// in-process layer is the whole lock.
    pub(crate) async fn hold_key(&self, key: &str) -> AppResult<KeyedLock> {
        Ok(KeyedLock::local(hold_local(key).await))
    }
}

#[cfg(feature = "postgresql")]
impl PostgresDatabase {
    /// The lock of `key` on PostgreSQL, shared by every instance.
    ///
    /// This instance's waiters queue in process, for the key and then for a
    /// slot; the holder then takes the advisory lock on a transaction left
    /// open until the lock drops.
    pub(crate) async fn hold_key(&self, key: &str) -> AppResult<KeyedLock> {
        let local = hold_local(key).await;
        let slot = Arc::clone(self.lock_slots())
            .acquire_owned()
            .await
            .map_err(|e| AppError::internal(format!("The keyed-lock slots are closed: {e}")))?;
        let mut remote = self
            .pool()
            .begin()
            .await
            .map_err(|e| AppError::database(format!("Failed to open a keyed lock: {e}")))?;
        sqlx::query(ADVISORY_LOCK_SQL)
            .bind(key)
            .execute(&mut *remote)
            .await
            .map_err(|e| AppError::database(format!("Failed to take a keyed lock: {e}")))?;
        Ok(KeyedLock::with_remote(local, remote, slot))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time;

    use super::*;

    /// Deployed, the pool is 6: two locks leave four connections to work with.
    #[test]
    fn locks_never_reach_the_whole_pool() {
        for (pool, slots) in [(1, 1), (3, 1), (6, 2), (10, 3)] {
            assert_eq!(
                lock_slots(pool).available_permits(),
                slots,
                "bug: a pool of {pool} gives its locks another share"
            );
        }
    }

    #[tokio::test]
    async fn one_key_is_held_by_one_holder_and_other_keys_are_free() {
        let tenant = TenantId::from_uuid(Uuid::new_v4());
        let key = provider_clear_key(Uuid::new_v4(), tenant, "strava");
        let other = provider_clear_key(Uuid::new_v4(), tenant, "strava");

        let first = hold_local(&key).await;
        assert!(
            time::timeout(Duration::from_millis(50), hold_local(&key))
                .await
                .is_err(),
            "a second holder of a held key waits"
        );
        drop(
            time::timeout(Duration::from_millis(50), hold_local(&other))
                .await
                .expect("another key is not held"),
        );

        drop(first);
        drop(
            time::timeout(Duration::from_millis(50), hold_local(&key))
                .await
                .expect("a released key is free again"),
        );
        let locks = LOCAL_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(
            locks.get(&key).is_none_or(|held| held.strong_count() == 0),
            "a key nobody holds keeps no live mutex"
        );
    }
}
