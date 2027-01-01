// backend/crates/services/src/transfer_slots.rs

//! How many files, and large texts, may be on their way at once, and how many
//! searches may run, for the whole process and for one account.
//!
//! A transfer lasts minutes when its client is slow, and holds buffers all
//! along: `work_slots` counts them in its budget. The places of the process
//! bound the memory; the smaller number for one account keeps a single one
//! from taking them all.
//!
//! A slot goes with the transfer and not with the request: a download outlives
//! its handler, and an upload has to finish cleaning up after a client that
//! left. Dropping it is the only way to give it back, so a transfer that
//! fails, is cut, is stopped or panics gives it back like one that ends well.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use uuid::Uuid;

use crate::work_slots::{Busy, Permit, WorkSlots};

/// How long a request waits for a place of the process. Short: a request that
/// waits holds two of the few connections nginx has.
const WAIT: Duration = Duration::from_secs(1);

pub static UPLOADS: TransferSlots = TransferSlots::new(8, 2, WAIT);
pub static DOWNLOADS: TransferSlots = TransferSlots::new(16, 4, WAIT);

/// The notes and descriptions of 64 KiB or more, on their way in or out. A
/// smaller text never takes one, so that these full keep nobody from an
/// ordinary note.
pub static LARGE_TEXTS: TransferSlots = TransferSlots::new(8, 4, WAIT);

/// The searches among challenges. They hold no memory here, but a connection to
/// the database and one of its cores, for two seconds at worst: without a
/// bound, one account that sends its sixty at once takes every connection there
/// is, and everyone waits.
pub static SEARCHES: TransferSlots = TransferSlots::new(4, 2, WAIT);

#[derive(Debug, thiserror::Error)]
pub enum TransferSlotError {
    /// 429, as `too_many_transfers`, at once: what holds the places is the
    /// caller's own.
    #[error("the account has as many transfers under way as it may")]
    AccountFull,

    /// 503.
    #[error(transparent)]
    Busy(#[from] Busy),
}

pub struct TransferSlots {
    process: WorkSlots,
    per_account: usize,
    /// The transfers under way of each account that has any.
    accounts: Mutex<BTreeMap<Uuid, usize>>,
}

/// The right to one transfer, given back when dropped.
#[must_use = "a transfer without its slot is not counted"]
pub struct TransferSlot {
    _process: Permit,
    _account: AccountPlace,
}

struct AccountPlace {
    slots: &'static TransferSlots,
    account: Uuid,
}

impl TransferSlots {
    pub const fn new(process: usize, per_account: usize, wait: Duration) -> Self {
        assert!(per_account > 0, "at least one transfer for an account");
        Self {
            process: WorkSlots::new(process, wait),
            per_account,
            accounts: Mutex::new(BTreeMap::new()),
        }
    }

    /// A place for one transfer of `account`. The account's own first, without
    /// a wait: one past its number takes nothing from the others, not even a
    /// turn in the queue.
    pub async fn acquire(&'static self, account: Uuid) -> Result<TransferSlot, TransferSlotError> {
        let place = self.account_place(account)?;
        Ok(TransferSlot {
            _process: self.process.acquire().await?,
            _account: place,
        })
    }

    fn account_place(&'static self, account: Uuid) -> Result<AccountPlace, TransferSlotError> {
        let mut accounts = self.accounts();
        let held = accounts.entry(account).or_default();
        if *held >= self.per_account {
            return Err(TransferSlotError::AccountFull);
        }
        *held += 1;
        Ok(AccountPlace {
            slots: self,
            account,
        })
    }

    /// Nothing panics while it holds this lock, and a count is right between
    /// any two of its lines: a poisoned one is still good.
    fn accounts(&self) -> MutexGuard<'_, BTreeMap<Uuid, usize>> {
        self.accounts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The places of the process free right now.
    pub fn free(&self) -> usize {
        self.process.free()
    }

    /// The transfers of `account` under way.
    pub fn held_by(&self, account: Uuid) -> usize {
        self.accounts().get(&account).copied().unwrap_or_default()
    }
}

impl Drop for AccountPlace {
    fn drop(&mut self) {
        let mut accounts = self.slots.accounts();
        if let Some(held) = accounts.get_mut(&self.account) {
            *held -= 1;
            // Forgotten at zero, or the map would keep every account ever seen.
            if *held == 0 {
                accounts.remove(&self.account);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::pending;

    fn slots(process: usize, per_account: usize) -> &'static TransferSlots {
        let wait = Duration::from_millis(50);
        Box::leak(Box::new(TransferSlots::new(process, per_account, wait)))
    }

    #[tokio::test]
    async fn an_account_past_its_number_is_refused_at_once_and_others_are_not() {
        // The process is full as well, so that a wait for it would show.
        let slots = Box::leak(Box::new(TransferSlots::new(2, 2, Duration::from_secs(60))));
        let (one, other) = (Uuid::now_v7(), Uuid::now_v7());
        let first = slots.acquire(one).await.expect("a first");
        let _second = slots.acquire(one).await.expect("a second");

        let third = tokio::time::timeout(Duration::from_secs(5), slots.acquire(one))
            .await
            .expect("without waiting");
        assert!(matches!(third, Err(TransferSlotError::AccountFull)));
        assert_eq!((slots.held_by(one), slots.free()), (2, 0));

        drop(first);
        let theirs = slots.acquire(other).await.expect("another account");
        drop(theirs);
        let _again = slots.acquire(one).await.expect("a place came back");
    }

    /// A request refused or gone while it waited for the process keeps no
    /// place of its account.
    #[tokio::test]
    async fn waiting_in_vain_holds_nothing() {
        let slots = slots(1, 4);
        let (one, other) = (Uuid::now_v7(), Uuid::now_v7());
        let _held = slots.acquire(one).await.expect("the only place");

        let refused = slots.acquire(other).await;
        assert!(matches!(refused, Err(TransferSlotError::Busy(_))));
        assert_eq!(slots.held_by(other), 0);

        let gone = tokio::time::timeout(Duration::from_millis(5), slots.acquire(other)).await;
        assert!(gone.is_err(), "still waiting");
        assert_eq!(slots.held_by(other), 0);
    }

    /// However the task that holds it ends: well, on an error, stopped in the
    /// middle, on a panic.
    #[tokio::test]
    async fn a_slot_comes_back_however_its_transfer_ends() {
        let slots = slots(2, 1);
        let account = Uuid::now_v7();
        for (how, stopped) in [
            ("well", false),
            ("error", false),
            ("stop", true),
            ("panic", false),
        ] {
            let slot = slots.acquire(account).await.expect(how);
            assert_eq!((slots.held_by(account), slots.free()), (1, 1));
            let task = tokio::spawn(async move {
                let _slot = slot;
                tokio::task::yield_now().await;
                match how {
                    "well" => Ok(()),
                    "error" => Err("the store refused"),
                    "stop" => pending().await,
                    _ => panic!("a bug in a transfer"),
                }
            });
            if stopped {
                tokio::task::yield_now().await;
                task.abort();
            }
            let ended = task.await;
            assert_eq!(ended.is_err(), matches!(how, "stop" | "panic"), "{how}");
            assert_eq!((slots.held_by(account), slots.free()), (0, 2), "{how}");
        }
        assert!(slots.accounts().is_empty(), "nobody is remembered");
    }

    /// Even one that panicked with the count in hand.
    #[tokio::test]
    async fn a_poisoned_count_still_counts() {
        let slots = slots(2, 1);
        let account = Uuid::now_v7();
        let slot = slots.acquire(account).await.expect("free");
        let poisoned = std::thread::spawn(|| {
            let _held = slots.accounts();
            panic!("with the lock");
        });
        assert!(poisoned.join().is_err());

        drop(slot);
        assert_eq!(slots.held_by(account), 0);
        assert!(slots.acquire(account).await.is_ok());
    }
}
