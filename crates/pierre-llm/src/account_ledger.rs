// ABOUTME: Which of a chain's LLM accounts are out, why, and until when — kept across instances through a store
// ABOUTME: A refusal that says the account is out opens an outage; the next answer closes it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The account ledger
//!
//! An account that is out — credit spent, spend limit reached, usage window
//! used up — refuses every call for hours or weeks. The chain's quota cooldown
//! passes it over, but that book lives in the process: each new instance
//! started blank, asked the empty account again and announced the same failure
//! (18 of the 22 alerts of 2026-12-16, carnet#2152).
//!
//! The ledger keeps what a refusal said. It stays in the chain's cooldown book
//! for the routes that already honour it, and goes to an
//! [`AccountOutageStore`] so the next instance reads it at boot
//! ([`AccountLedger::load`]). The account keeps its place in the chain.
//!
//! **When it is asked again.** At the reset the vendor stated, and at least
//! once a day before that, since a limit can be raised early. A spent credit
//! states no reset, so it is asked once per [`UNSTATED_RECHECK`]: that is how
//! the instant it came back is learned, to within the hour. Nothing here runs
//! on a timer; a due account is asked by the next turn or boot that reaches it.
//!
//! **What ends an outage.** An answer to a call that began after the account's
//! last refusal. One that was already in flight when the credit ran out
//! finishes after the refusal and says nothing about it. An instance that does
//! not know of an outage may be the one the account answers, so it looks for
//! one to close in the store, once per [`UNSTATED_RECHECK`] for each account.
//!
//! **What is announced.** `llm.account_empty` when an outage opens and
//! `llm.account_recovered` when it closes, once each across all instances: the
//! store says which instance was first. A tier with no key to store under, and
//! an outage the store could not save, are announced, out and back, once per
//! process. The refusals in between are logged and not announced
//! ([`account_is_out`]).

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use embacle::quota_refusal::AccountRefusal;
use pierre_core::models::llm_account::LlmAccountOutage;
use tokio::runtime::Handle;
use tokio::time;
use tracing::{info, warn};

use crate::errors::{AppError, ErrorCode};
use crate::QuotaCooldowns;

/// How long an account that stated no reset is passed over before it is asked
/// again. A refusal costs nothing but its round-trip.
pub const UNSTATED_RECHECK: Duration = Duration::from_hours(1);

/// The longest a call is taken to have been in flight when its answer comes
/// with no start of its own: the chain's observer and the tool loops report an
/// answer once the whole call, or the whole turn, is over.
const LONGEST_CALL: Duration = Duration::from_mins(15);

/// How long the store may take. The boot waits for it before it serves.
const STORE_BUDGET: Duration = Duration::from_secs(5);

/// Where outages outlive the process.
#[async_trait]
pub trait AccountOutageStore: Send + Sync {
    /// Every account that is out now.
    async fn open_outages(&self) -> Result<Vec<LlmAccountOutage>, AppError>;

    /// Record a refusal; `true` when it opened an outage.
    async fn note_empty(&self, outage: &LlmAccountOutage) -> Result<bool, AppError>;

    /// Close the account's open outage, for an answer to a call that began at
    /// `asked_at_ms`, and return it. `None` when it had none, or when it
    /// refused after that call began.
    async fn note_recovered(
        &self,
        account: &str,
        recovered_at_ms: i64,
        asked_at_ms: i64,
    ) -> Result<Option<LlmAccountOutage>, AppError>;
}

/// Whether `error` is an account saying it is out, which
/// `llm.account_empty` announces once, rather than a call that failed.
#[must_use]
pub fn account_is_out(error: &AppError) -> bool {
    error.code == ErrorCode::ExternalRateLimited && says_account_is_out(&error.message)
}

/// Whether a quota refusal's `message` says the account itself is out, rather
/// than asking for a slower pace.
#[must_use]
pub fn says_account_is_out(message: &str) -> bool {
    AccountRefusal::read(message, SystemTime::now()).is_some()
}

/// A refusal that says an account is out, as the ledger saves it.
struct Refused {
    outage: LlmAccountOutage,
    /// Whether this process did not know the account was out.
    new_here: bool,
}

/// Who answers for an outage's announcement. One refusal can be reported
/// twice, by the chain and by the tool loop, and its saves finish in any
/// order: the first to settle this leaves the other nothing to announce.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Told {
    /// No save has finished, or the tier has no store to save to.
    Pending,
    /// The store could not take it when it opened, so this process announced
    /// it on its own word and owes its end too.
    Unsaved,
    /// The store has it: the instance that opened it there announced it.
    Stored,
}

/// An outage as this process knows it.
struct Known {
    outage: LlmAccountOutage,
    told: Told,
}

impl Known {
    /// Make this refusal part of the `earlier` outage: it keeps that start,
    /// and what was announced of it.
    const fn carry_on(&mut self, earlier: &Self) {
        self.outage.emptied_at_ms = earlier.outage.emptied_at_ms;
        self.told = earlier.told;
    }
}

/// What an answer changes.
enum Ended {
    /// Nothing: the account was not out, or the call began before it was.
    Nothing,
    /// The outage this process knew of.
    Known(Known),
    /// Perhaps one only the store knows of.
    PerhapsStored,
}

/// The accounts of one chain. Cloning shares the state: the full chain, every
/// tail and every lone tier hold the same ledger.
#[derive(Clone)]
pub(crate) struct AccountLedger {
    /// Shared by every clone, so a refusal seen on one route is known on all.
    inner: Arc<Inner>,
}

struct Inner {
    /// The account key of each tier that authenticates with a credential this
    /// process knows. A tier that is absent is passed over like the others,
    /// for this process only.
    accounts: HashMap<&'static str, String>,
    /// The chain's cooldown book, which every route already honours.
    book: QuotaCooldowns,
    /// The outage each tier is in, as this process first learned of it.
    out: Mutex<HashMap<&'static str, Known>>,
    /// When each tier's answer was last checked against the store for an
    /// outage this process does not know of.
    checked: Mutex<HashMap<&'static str, Instant>>,
    /// Where outages outlive this process; unset until [`AccountLedger::load`].
    /// Shared because the server that opened the database keeps its own handle.
    store: OnceLock<Arc<dyn AccountOutageStore>>,
}

impl fmt::Debug for AccountLedger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountLedger")
            .field("tiers", &self.inner.accounts.keys())
            .field("out", &self.out().keys())
            .field("stored", &self.inner.store.get().is_some())
            .finish()
    }
}

impl AccountLedger {
    /// A ledger over `accounts` (tier name to account key), passing accounts
    /// over through `book`.
    pub(crate) fn new(book: QuotaCooldowns, accounts: HashMap<&'static str, String>) -> Self {
        Self {
            inner: Arc::new(Inner {
                accounts,
                book,
                out: Mutex::new(HashMap::new()),
                checked: Mutex::new(HashMap::new()),
                store: OnceLock::new(),
            }),
        }
    }

    /// Keep outages in `store` from now on, and take up the open ones: each of
    /// this chain's accounts that is out is passed over until its next check.
    /// Returns how many are. The first store set stands.
    pub(crate) async fn load(&self, store: Arc<dyn AccountOutageStore>) -> Result<usize, AppError> {
        let store = Arc::clone(self.inner.store.get_or_init(|| store));
        let outages = within_budget(store.open_outages()).await?;
        let mut known = 0;
        for (&tier, account) in &self.inner.accounts {
            let Some(outage) = outages.iter().find(|outage| outage.account == *account) else {
                continue;
            };
            known += 1;
            self.out().insert(
                tier,
                Known {
                    outage: outage.clone(),
                    told: Told::Stored,
                },
            );
            self.pass_over_until(tier, outage.next_check_at_ms);
            info!(
                tier,
                reason = outage.reason,
                emptied_at = instant_label(Some(outage.emptied_at_ms)),
                resets_at = instant_label(outage.resets_at_ms),
                next_check_at = instant_label(Some(outage.next_check_at_ms)),
                "LLM account is known to be empty; passed over until its next check"
            );
        }
        Ok(known)
    }

    /// Pass `tier` over until `next_check_at_ms`, when that is still ahead.
    fn pass_over_until(&self, tier: &str, next_check_at_ms: i64) {
        let now = unix_millis(SystemTime::now());
        let left = u64::try_from(next_check_at_ms.saturating_sub(now)).unwrap_or(0);
        if left > 0 {
            self.inner.book.start_for(tier, Duration::from_millis(left));
        }
    }

    /// Whether `tier`'s account is out and not due to be asked again.
    pub(crate) fn is_passed_over(&self, tier: &str) -> bool {
        self.out().contains_key(tier) && self.inner.book.is_cooling(tier)
    }

    /// `tier` refused on quota with `message`. When that says the account is
    /// out, pass it over until its next check and return what to save.
    fn open(&self, tier: &'static str, message: &str) -> Option<Refused> {
        let now = SystemTime::now();
        let refusal = AccountRefusal::read(message, now)?;
        let wait = refusal.cooldown(now, UNSTATED_RECHECK);
        let mut outage = LlmAccountOutage {
            account: self.inner.accounts.get(tier).cloned().unwrap_or_default(),
            provider: tier.to_owned(),
            reason: refusal.reason.as_str().to_owned(),
            emptied_at_ms: unix_millis(now),
            last_refused_at_ms: unix_millis(now),
            resets_at_ms: refusal.resets_at.map(unix_millis),
            next_check_at_ms: unix_millis(now + wait),
        };
        let mut known = Known {
            outage: outage.clone(),
            told: Told::Pending,
        };
        // Held over the cooldown too: an answer ending the outage between the
        // two would leave this refusal known and its account asked again.
        let mut out = self.out();
        self.inner.book.start_for(tier, wait);
        let earlier = out.get(tier);
        let new_here = earlier.is_none();
        if let Some(earlier) = earlier {
            // The same outage, refused once more: it keeps its start, which
            // the store has yet to learn when it could not save it.
            known.carry_on(earlier);
            if earlier.told == Told::Unsaved {
                outage.emptied_at_ms = earlier.outage.emptied_at_ms;
            }
        }
        out.insert(tier, known);
        drop(out);
        Some(Refused { outage, new_here })
    }

    /// [`Self::open`], saved before returning: for the boot probe, which must
    /// not leave work behind it (`cpu_idle`, carnet#1352).
    pub(crate) async fn refused(&self, tier: &'static str, message: &str) {
        if let Some(refused) = self.open(tier, message) {
            self.save_empty(&refused).await;
        }
    }

    /// [`Self::open`] from a synchronous caller inside a turn: the save runs
    /// beside the call the next tier is serving.
    pub(crate) fn note_refused(&self, tier: &'static str, message: &str) {
        let Some(refused) = self.open(tier, message) else {
            return;
        };
        let ledger = self.clone();
        spawn_save(async move { ledger.save_empty(&refused).await });
    }

    /// `tier` answered a call that began at `asked_at`: its outage is over.
    /// Saved before returning, as [`Self::refused`] is.
    pub(crate) async fn answered(&self, tier: &'static str, asked_at: SystemTime) {
        let asked_at_ms = unix_millis(asked_at);
        match self.end(tier, asked_at_ms) {
            Ended::Nothing => {}
            Ended::Known(outage) => self.save_recovered(tier, Some(outage), asked_at_ms).await,
            Ended::PerhapsStored => self.save_recovered(tier, None, asked_at_ms).await,
        }
    }

    /// [`Self::answered`] from a synchronous caller inside a turn, which knows
    /// only that the call took no longer than [`LONGEST_CALL`].
    pub(crate) fn note_answered(&self, tier: &'static str) {
        let now = SystemTime::now();
        let asked_at_ms = unix_millis(now.checked_sub(LONGEST_CALL).unwrap_or(now));
        let known = match self.end(tier, asked_at_ms) {
            Ended::Nothing => return,
            Ended::Known(outage) => Some(outage),
            Ended::PerhapsStored => None,
        };
        let ledger = self.clone();
        spawn_save(async move { ledger.save_recovered(tier, known, asked_at_ms).await });
    }

    /// Take `tier` off the list of accounts that are out, unless it refused
    /// after the call it answers began. The chain ends the cooldown of any
    /// tier that answers, so an account that is still out is passed over anew.
    fn end(&self, tier: &'static str, asked_at_ms: i64) -> Ended {
        // Held to the end: a refusal noted between the look and the removal
        // would be taken off with the outage this answer ends.
        let mut out = self.out();
        let last_refusal = out.get(tier).map(|known| {
            (
                known.outage.last_refused_at_ms,
                known.outage.next_check_at_ms,
            )
        });
        match last_refusal {
            Some((refused_at_ms, next_check_at_ms)) if refused_at_ms > asked_at_ms => {
                self.pass_over_until(tier, next_check_at_ms);
                Ended::Nothing
            }
            Some(_) => {
                self.inner.book.end(tier);
                out.remove(tier).map_or(Ended::Nothing, Ended::Known)
            }
            None if self.store_of(tier).is_some() && self.check_is_due(tier) => {
                Ended::PerhapsStored
            }
            None => Ended::Nothing,
        }
    }

    /// Whether `tier`'s answers have not been checked against the store for
    /// [`UNSTATED_RECHECK`]; claims the check when they have not.
    fn check_is_due(&self, tier: &'static str) -> bool {
        let mut checked = self
            .inner
            .checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let due = checked
            .get(tier)
            .is_none_or(|at| at.elapsed() >= UNSTATED_RECHECK);
        if due {
            checked.insert(tier, Instant::now());
        }
        due
    }

    /// Give back a check the store did not answer, so the next answer makes it.
    fn check_again(&self, tier: &str) {
        self.inner
            .checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(tier);
    }

    /// The store `tier`'s outages are kept in and the account they are kept
    /// under: none before a store is set, and none for a tier with no key,
    /// whose outage has nothing to be found by.
    fn store_of(&self, tier: &str) -> Option<(&Arc<dyn AccountOutageStore>, &String)> {
        self.inner.store.get().zip(self.inner.accounts.get(tier))
    }

    /// The store took `tier`'s outage and says whether that `opened` it.
    /// Returns whether to announce it: not when this process did while the
    /// store was down.
    fn note_saved(&self, tier: &str, opened: bool) -> bool {
        self.out().get_mut(tier).map_or(opened, |known| {
            let told = mem::replace(&mut known.told, Told::Stored);
            opened && told != Told::Unsaved
        })
    }

    /// The store did not take `tier`'s outage, which was `new_here`. Returns
    /// whether to announce it on this process's word: not when another save
    /// of the same refusal has settled that. A later refusal that fails to
    /// save leaves the row as it was.
    fn note_unsaved(&self, tier: &str, new_here: bool) -> bool {
        self.out().get_mut(tier).map_or(new_here, |known| {
            let is_news = new_here && known.told == Told::Pending;
            if is_news {
                known.told = Told::Unsaved;
            }
            is_news
        })
    }

    /// Take up again an outage whose end could not be saved. A refusal noted
    /// since, and not yet announced, carries it on.
    fn take_up_again(&self, tier: &'static str, known: Known) {
        let mut out = self.out();
        match out.get_mut(tier) {
            Some(later) if later.told == Told::Pending => later.carry_on(&known),
            Some(_) => {}
            None => {
                out.insert(tier, known);
            }
        }
    }

    /// Save the outage and announce it when it is new: new to the store, or
    /// to this process when the store cannot say. One this process announced
    /// while the store was down is not news when the store takes it.
    async fn save_empty(&self, refused: &Refused) {
        let outage = &refused.outage;
        let is_news = match self.store_of(&outage.provider) {
            None => refused.new_here,
            Some((store, _)) => match within_budget(store.note_empty(outage)).await {
                Ok(opened) => self.note_saved(&outage.provider, opened),
                Err(error) => {
                    warn!(
                        tier = outage.provider,
                        error = %error,
                        "An empty LLM account could not be saved; the next instance will ask it again"
                    );
                    self.note_unsaved(&outage.provider, refused.new_here)
                }
            },
        };
        if is_news {
            info!(
                target: "notify",
                event = "llm.account_empty",
                provider = outage.provider,
                reason = outage.reason,
                resets_at = instant_label(outage.resets_at_ms),
                next_check_at = instant_label(Some(outage.next_check_at_ms)),
                "LLM account is empty; the tiers behind it serve until it answers again"
            );
        }
    }

    /// Save the end of `tier`'s outage and announce it, unless the store says
    /// there was none to end: another instance closed it first, or heard the
    /// account refuse after the call that began at `asked_at_ms`. An outage
    /// the store never took is announced all the same. One whose end could not
    /// be saved is taken up again, so the next answer saves it.
    async fn save_recovered(&self, tier: &'static str, known: Option<Known>, asked_at_ms: i64) {
        let now = unix_millis(SystemTime::now());
        let closed = match self.store_of(tier) {
            None => known.map(|known| known.outage),
            Some((store, account)) => {
                match within_budget(store.note_recovered(account, now, asked_at_ms)).await {
                    Ok(closed) => closed.or_else(|| {
                        known
                            .filter(|known| known.told == Told::Unsaved)
                            .map(|known| known.outage)
                    }),
                    Err(error) => {
                        warn!(
                            tier,
                            error = %error,
                            "An LLM account's recovery could not be saved; its next answer saves it"
                        );
                        match known {
                            Some(known) => self.take_up_again(tier, known),
                            None => self.check_again(tier),
                        }
                        None
                    }
                }
            }
        };
        if let Some(outage) = closed {
            info!(
                target: "notify",
                event = "llm.account_recovered",
                provider = outage.provider,
                reason = outage.reason,
                emptied_at = instant_label(Some(outage.emptied_at_ms)),
                recovered_at = instant_label(Some(now)),
                "LLM account answers again"
            );
        }
    }

    /// A poisoned lock still holds a usable map: a panic elsewhere must not
    /// make every later turn panic here.
    fn out(&self) -> MutexGuard<'_, HashMap<&'static str, Known>> {
        self.inner
            .out
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// `call`'s answer, or an error when the store has not given one within
/// [`STORE_BUDGET`].
async fn within_budget<T>(
    call: impl Future<Output = Result<T, AppError>> + Send,
) -> Result<T, AppError> {
    time::timeout(STORE_BUDGET, call).await.unwrap_or_else(|_| {
        Err(AppError::database(format!(
            "The LLM account store gave no answer within {}s",
            STORE_BUDGET.as_secs()
        )))
    })
}

/// Run `save` on the current runtime, watched so a panic in it is logged
/// rather than lost with its handle. The observer callbacks that reach here
/// are synchronous but always run inside an async call.
fn spawn_save(save: impl Future<Output = ()> + Send + 'static) {
    match Handle::try_current() {
        Ok(runtime) => {
            let save = runtime.spawn(save);
            runtime.spawn(async move {
                if let Err(join_error) = save.await {
                    warn!(error = %join_error, "Saving an LLM account's state failed");
                }
            });
        }
        Err(error) => warn!(error = %error, "No runtime to save an LLM account's state on"),
    }
}

fn unix_millis(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok())
        .unwrap_or(0)
}

/// An instant as an admin reads it, `unknown` when there is none.
fn instant_label(at_ms: Option<i64>) -> String {
    at_ms
        .and_then(|ms| Timestamp::from_epoch_millis(ms).ok())
        .map_or_else(|| "unknown".to_owned(), Timestamp::to_rfc3339)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::{Duration, SystemTime};

    use async_trait::async_trait;
    use pierre_core::models::llm_account::LlmAccountOutage;
    use pierre_test_support::log_capture::capture_events;

    use super::{account_is_out, unix_millis, AccountLedger, AccountOutageStore, Ended};
    use crate::errors::{AppError, ErrorCode};
    use crate::QuotaCooldowns;

    const SPENT: &str = "Your credit balance is too low to access the Anthropic API.";

    /// A store the tests read back, shared by two ledgers as two instances
    /// share the database.
    #[derive(Default)]
    struct Shared {
        open: Mutex<HashMap<String, LlmAccountOutage>>,
        fails: AtomicBool,
    }

    impl Shared {
        fn rows(&self) -> Vec<LlmAccountOutage> {
            let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            open.values().cloned().collect()
        }
    }

    #[async_trait]
    impl AccountOutageStore for Shared {
        async fn open_outages(&self) -> Result<Vec<LlmAccountOutage>, AppError> {
            Ok(self.rows())
        }

        async fn note_empty(&self, outage: &LlmAccountOutage) -> Result<bool, AppError> {
            if self.fails.load(Ordering::SeqCst) {
                return Err(AppError::database("store down"));
            }
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            Ok(open
                .insert(outage.account.clone(), outage.clone())
                .is_none())
        }

        async fn note_recovered(
            &self,
            account: &str,
            _recovered_at_ms: i64,
            asked_at_ms: i64,
        ) -> Result<Option<LlmAccountOutage>, AppError> {
            if self.fails.load(Ordering::SeqCst) {
                return Err(AppError::database("store down"));
            }
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            let ends = open
                .get(account)
                .is_some_and(|outage| outage.last_refused_at_ms <= asked_at_ms);
            Ok(if ends { open.remove(account) } else { None })
        }
    }

    /// One instance whose `tier` authenticates with the account `key`.
    fn instance(tier: &'static str, key: &str) -> (AccountLedger, QuotaCooldowns) {
        let book = QuotaCooldowns::default();
        let accounts = HashMap::from([(tier, key.to_owned())]);
        (AccountLedger::new(book.clone(), accounts), book)
    }

    #[tokio::test]
    async fn the_next_instance_passes_over_the_account_wherever_it_sits() {
        let store = Arc::new(Shared::default());
        let (first, _) = instance("anthropic", "account-a");
        first.load(store.clone()).await.expect("store reads");
        first.refused("anthropic", SPENT).await;

        // The key moved one place back between the two revisions.
        let (second, book) = instance("anthropic#2", "account-a");
        assert_eq!(
            second.load(store.clone()).await.expect("store reads"),
            1,
            "the moved account is read as out"
        );
        assert!(
            second.is_passed_over("anthropic#2"),
            "the outage follows the key to its new tier"
        );
        assert!(
            !second.is_passed_over("anthropic"),
            "the tier the key left is not out"
        );
        let left = book.remaining("anthropic#2").expect("cooling");
        assert!(
            left > Duration::from_mins(50),
            "an hour, not 15 min: {left:?}"
        );

        let row = store.rows().pop().expect("one outage");
        assert_eq!(row.reason, "spent_credit", "the row says why");
        assert_eq!(row.resets_at_ms, None, "a spent credit states no reset");
    }

    #[tokio::test]
    async fn an_outage_is_announced_once_and_its_end_once() {
        let store = Arc::new(Shared::default());
        let (first, _) = instance("anthropic", "account-a");
        let (second, _) = instance("anthropic", "account-a");
        first.load(store.clone()).await.expect("store reads");
        second.load(store.clone()).await.expect("store reads");

        let (log, _guard) = capture_events();
        first.refused("anthropic", SPENT).await;
        first.refused("anthropic", SPENT).await;
        second.refused("anthropic", SPENT).await;
        first.answered("anthropic", SystemTime::now()).await;
        second.answered("anthropic", SystemTime::now()).await;
        first.answered("anthropic", SystemTime::now()).await;

        let events = log.drain();
        let count = |name: &str| {
            events
                .iter()
                .filter(|event| event.field("event") == Some(name))
                .count()
        };
        assert_eq!(
            count("llm.account_empty"),
            1,
            "two instances, one announcement"
        );
        assert_eq!(
            count("llm.account_recovered"),
            1,
            "two instances, one return"
        );
        assert!(store.rows().is_empty(), "the outage is closed");
        assert!(
            !first.is_passed_over("anthropic"),
            "an account that answered is asked again"
        );
    }

    #[tokio::test]
    async fn an_outage_the_store_cannot_hold_is_still_announced() {
        let broken = Arc::new(Shared {
            fails: AtomicBool::new(true),
            ..Shared::default()
        });
        let (unsaved, _) = instance("anthropic", "account-a");
        unsaved.load(broken).await.expect("store reads");
        let keyless = AccountLedger::new(QuotaCooldowns::default(), HashMap::new());

        for (ledger, tier) in [(&unsaved, "anthropic"), (&keyless, "copilot_sdk")] {
            let (log, _guard) = capture_events();
            ledger.refused(tier, SPENT).await;
            ledger.refused(tier, SPENT).await;
            let announced = log
                .drain()
                .iter()
                .filter(|event| event.field("event") == Some("llm.account_empty"))
                .count();
            assert_eq!(announced, 1, "{tier} is announced once by this process");
            assert!(
                ledger.is_passed_over(tier),
                "{tier} is passed over without a saved row"
            );
        }
    }

    /// The calls in flight when the credit ran out finish after the refusal:
    /// taken for a return, they would announce one and then a second outage.
    #[tokio::test]
    async fn an_answer_to_a_call_begun_before_the_refusal_ends_nothing() {
        let store = Arc::new(Shared::default());
        let (ledger, _) = instance("anthropic", "account-a");
        let (peer, _) = instance("anthropic", "account-a");
        ledger.load(store.clone()).await.expect("store reads");
        peer.load(store.clone()).await.expect("store reads");
        let before = SystemTime::now() - Duration::from_secs(30);
        ledger.refused("anthropic", SPENT).await;

        let (log, _guard) = capture_events();
        ledger.answered("anthropic", before).await;
        peer.answered("anthropic", before).await;
        assert!(
            ledger.is_passed_over("anthropic"),
            "the account is still out"
        );
        assert_eq!(store.rows().len(), 1, "its outage is still open");
        assert!(
            !log.drain()
                .iter()
                .any(|event| event.field("event") == Some("llm.account_recovered")),
            "no return is announced"
        );
    }

    /// The chain ends the cooldown of any tier that answers, and reports the
    /// answer with no start of its own. Left at that, each call in flight when
    /// the credit ran out would have the empty account asked again.
    #[tokio::test]
    async fn an_answer_with_no_start_leaves_a_fresh_refusal_standing() {
        let store = Arc::new(Shared::default());
        let (ledger, book) = instance("anthropic", "account-a");
        ledger.load(store.clone()).await.expect("store reads");
        ledger.refused("anthropic", SPENT).await;

        book.end("anthropic");
        ledger.note_answered("anthropic");
        assert!(
            ledger.is_passed_over("anthropic"),
            "the account is still out and passed over until its next check"
        );
        let left = book.remaining("anthropic").expect("cooling");
        assert!(
            left > Duration::from_mins(50),
            "until the check the refusal set: {left:?}"
        );
    }

    /// An outage the store missed is announced by this process alone: the
    /// store taking it later is not a second one, and its end is told whether
    /// or not the store ever took it.
    #[tokio::test]
    async fn an_outage_the_store_missed_is_announced_once_out_and_once_back() {
        for refused_again in [true, false] {
            let store = Arc::new(Shared::default());
            let (ledger, _) = instance("anthropic", "account-a");
            ledger.load(store.clone()).await.expect("store reads");

            let (log, _guard) = capture_events();
            store.fails.store(true, Ordering::SeqCst);
            ledger.refused("anthropic", SPENT).await;
            store.fails.store(false, Ordering::SeqCst);
            if refused_again {
                ledger.refused("anthropic", SPENT).await;
                assert_eq!(store.rows().len(), 1, "the next refusal saves it");
            }
            ledger.answered("anthropic", SystemTime::now()).await;
            ledger.answered("anthropic", SystemTime::now()).await;

            let events = log.drain();
            let count = |name: &str| {
                events
                    .iter()
                    .filter(|event| event.field("event") == Some(name))
                    .count()
            };
            assert_eq!(
                (count("llm.account_empty"), count("llm.account_recovered")),
                (1, 1),
                "one outage, refused again: {refused_again}"
            );
            assert!(store.rows().is_empty(), "nothing is left open");
        }
    }

    /// The account may answer an instance that booted before the outage: left
    /// open, the row would hide the next real outage.
    #[tokio::test]
    async fn an_instance_that_never_knew_of_the_outage_closes_it() {
        let store = Arc::new(Shared::default());
        let (first, _) = instance("anthropic", "account-a");
        let (unaware, _) = instance("anthropic", "account-a");
        first.load(store.clone()).await.expect("store reads");
        unaware.load(store.clone()).await.expect("store reads");
        first.refused("anthropic", SPENT).await;

        let (log, _guard) = capture_events();
        unaware.answered("anthropic", SystemTime::now()).await;
        assert!(store.rows().is_empty(), "the outage is closed");
        assert!(
            log.drain()
                .iter()
                .any(|event| event.field("event") == Some("llm.account_recovered")),
            "its end is announced"
        );

        first.refused("anthropic", SPENT).await;
        unaware.answered("anthropic", SystemTime::now()).await;
        assert_eq!(
            store.rows().len(),
            1,
            "the store is not asked again at every answer"
        );
    }

    #[tokio::test]
    async fn a_check_the_store_missed_is_made_by_the_next_answer() {
        let store = Arc::new(Shared::default());
        let (other, _) = instance("anthropic", "account-a");
        other.load(store.clone()).await.expect("store reads");
        let (ledger, _) = instance("anthropic", "account-a");
        ledger.load(store.clone()).await.expect("store reads");
        other.refused("anthropic", SPENT).await;

        store.fails.store(true, Ordering::SeqCst);
        ledger.answered("anthropic", SystemTime::now()).await;
        assert_eq!(store.rows().len(), 1, "the store was down");
        store.fails.store(false, Ordering::SeqCst);
        ledger.answered("anthropic", SystemTime::now()).await;
        assert!(store.rows().is_empty(), "the next answer closes it");
    }

    /// The chain and the tool loop both report one refusal, and the store can
    /// take the second save and lose the first.
    #[tokio::test]
    async fn a_refusal_reported_twice_is_announced_once() {
        let store = Arc::new(Shared::default());
        let (ledger, _) = instance("anthropic", "account-a");
        ledger.load(store.clone()).await.expect("store reads");
        let first = ledger.open("anthropic", SPENT).expect("the account is out");
        let second = ledger.open("anthropic", SPENT).expect("the account is out");

        let (log, _guard) = capture_events();
        ledger.save_empty(&second).await;
        store.fails.store(true, Ordering::SeqCst);
        ledger.save_empty(&first).await;
        let announced = log
            .drain()
            .iter()
            .filter(|event| event.field("event") == Some("llm.account_empty"))
            .count();
        assert_eq!(announced, 1, "two reports, one announcement");
    }

    /// The same two reports of an outage another instance has announced: the
    /// store said so to one, so the one it failed has nothing to add.
    #[tokio::test]
    async fn a_refusal_reported_twice_adds_nothing_to_another_instances_outage() {
        let store = Arc::new(Shared::default());
        let (ledger, _) = instance("anthropic", "account-a");
        let (other, _) = instance("anthropic", "account-a");
        ledger.load(store.clone()).await.expect("store reads");
        other.load(store.clone()).await.expect("store reads");
        other.refused("anthropic", SPENT).await;
        let first = ledger.open("anthropic", SPENT).expect("the account is out");
        let second = ledger.open("anthropic", SPENT).expect("the account is out");

        let (log, _guard) = capture_events();
        ledger.save_empty(&second).await;
        store.fails.store(true, Ordering::SeqCst);
        ledger.save_empty(&first).await;
        store.fails.store(false, Ordering::SeqCst);
        other.answered("anthropic", SystemTime::now()).await;
        ledger.answered("anthropic", SystemTime::now()).await;

        let events = log.drain();
        let count = |name: &str| {
            events
                .iter()
                .filter(|event| event.field("event") == Some(name))
                .count()
        };
        assert_eq!(
            (count("llm.account_empty"), count("llm.account_recovered")),
            (0, 1),
            "the other instance announced it, and one of them its end"
        );
    }

    /// The account answers and refuses again while the end of an outage the
    /// store never took is being saved: the store is still down, so it is one
    /// outage, and its end is still owed.
    #[tokio::test]
    async fn a_refusal_during_a_failed_return_carries_the_outage_on() {
        let store = Arc::new(Shared::default());
        let (ledger, _) = instance("anthropic", "account-a");
        ledger.load(store.clone()).await.expect("store reads");

        let (log, _guard) = capture_events();
        store.fails.store(true, Ordering::SeqCst);
        ledger.refused("anthropic", SPENT).await;
        let asked_at_ms = unix_millis(SystemTime::now());
        let known = match ledger.end("anthropic", asked_at_ms) {
            Ended::Known(known) => Some(known),
            Ended::Nothing | Ended::PerhapsStored => None,
        };
        assert!(known.is_some(), "the answer ends the outage");
        let again = ledger.open("anthropic", SPENT).expect("the account is out");
        ledger.save_recovered("anthropic", known, asked_at_ms).await;
        ledger.save_empty(&again).await;
        store.fails.store(false, Ordering::SeqCst);
        ledger.answered("anthropic", SystemTime::now()).await;

        let events = log.drain();
        let count = |name: &str| {
            events
                .iter()
                .filter(|event| event.field("event") == Some(name))
                .count()
        };
        assert_eq!(
            (count("llm.account_empty"), count("llm.account_recovered")),
            (1, 1),
            "announced out once and back once"
        );
    }

    /// The account came back to another instance and ran out again before this
    /// one asked it: that is a new outage, though this one never saw it end.
    #[tokio::test]
    async fn an_outage_another_instance_closed_is_announced_when_it_reopens() {
        let store = Arc::new(Shared::default());
        let (ledger, _) = instance("anthropic", "account-a");
        ledger.load(store.clone()).await.expect("store reads");
        ledger.refused("anthropic", SPENT).await;
        let (other, _) = instance("anthropic", "account-a");
        other.load(store.clone()).await.expect("store reads");
        other.answered("anthropic", SystemTime::now()).await;
        assert!(store.rows().is_empty(), "the other instance closed it");

        let (log, _guard) = capture_events();
        ledger.refused("anthropic", SPENT).await;
        let announced = log
            .drain()
            .iter()
            .filter(|event| event.field("event") == Some("llm.account_empty"))
            .count();
        assert_eq!(announced, 1, "the new outage is announced");
    }

    #[tokio::test]
    async fn a_return_the_store_missed_is_saved_by_the_next_answer() {
        let store = Arc::new(Shared::default());
        let (ledger, _) = instance("anthropic", "account-a");
        ledger.load(store.clone()).await.expect("store reads");
        // Spends the hourly look for an outage this process does not know of,
        // so only the one it took up again can close the row below.
        ledger.answered("anthropic", SystemTime::now()).await;
        ledger.refused("anthropic", SPENT).await;

        store.fails.store(true, Ordering::SeqCst);
        ledger.answered("anthropic", SystemTime::now()).await;
        assert_eq!(store.rows().len(), 1, "the store was down");
        assert!(
            !ledger.is_passed_over("anthropic"),
            "an account that answered is asked all the same"
        );

        store.fails.store(false, Ordering::SeqCst);
        ledger.answered("anthropic", SystemTime::now()).await;
        assert!(store.rows().is_empty(), "the next answer closes it");
    }

    #[tokio::test]
    async fn a_tier_with_no_key_announces_its_return() {
        let store = Arc::new(Shared::default());
        let keyless = AccountLedger::new(QuotaCooldowns::default(), HashMap::new());
        keyless.load(store.clone()).await.expect("store reads");
        keyless.refused("copilot_sdk", SPENT).await;
        assert!(
            store.rows().is_empty(),
            "an outage with no account key is not stored"
        );

        let (log, _guard) = capture_events();
        keyless.answered("copilot_sdk", SystemTime::now()).await;
        keyless.answered("copilot_sdk", SystemTime::now()).await;
        let returns: Vec<_> = log
            .drain()
            .into_iter()
            .filter(|event| event.field("event") == Some("llm.account_recovered"))
            .collect();
        assert_eq!(
            returns.len(),
            1,
            "its return is announced once: {returns:?}"
        );
        let back = returns.first().expect("one return"); // Safe: asserted above
        assert_eq!(
            back.field("provider"),
            Some("copilot_sdk"),
            "the return names the tier"
        );
        assert_eq!(
            back.field("reason"),
            Some("spent_credit"),
            "the return says what is over"
        );
    }

    #[tokio::test]
    async fn a_request_rate_refusal_opens_nothing() {
        let store = Arc::new(Shared::default());
        let (ledger, _) = instance("anthropic", "account-a");
        ledger.load(store.clone()).await.expect("store reads");
        ledger.refused("anthropic", "429 Too Many Requests").await;
        assert!(store.rows().is_empty(), "a pace limit is not an outage");
        assert!(
            !ledger.is_passed_over("anthropic"),
            "the account itself is not out"
        );
    }

    #[test]
    fn only_a_quota_refusal_that_says_so_is_an_empty_account() {
        let of = |code, message: &str| account_is_out(&AppError::new(code, message));
        assert!(
            of(ErrorCode::ExternalRateLimited, SPENT),
            "a quota refusal naming the spent credit is an empty account"
        );
        assert!(
            !of(ErrorCode::ExternalRateLimited, "429 Too Many Requests"),
            "a pace limit is not"
        );
        assert!(
            !of(ErrorCode::InvalidInput, SPENT),
            "nor is the same text on another kind of error"
        );
    }
}
