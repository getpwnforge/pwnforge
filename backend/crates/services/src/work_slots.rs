// backend/crates/services/src/work_slots.rs

//! Bounds on the work that takes megabytes per request, for the whole
//! process.
//!
//! The rate limits count requests over time and the router's concurrency
//! limit counts requests in flight. Neither counts memory, nor what is still
//! running on the blocking pool after its request was answered: a
//! `spawn_blocking` task cannot be cancelled. A slot is held for as long as
//! the memory is.
//!
//! The counts come from one budget, the 512 MB `docker-compose.yml` gives the
//! backend, in MiB:
//!
//! | What | At most | Together |
//! | --- | --- | --- |
//! | The process at rest, its connections included | | 60 |
//! | JSON bodies, 64 KiB each | 80 requests | 5 |
//! | Avatar bodies, 5 MiB each (`avatar_service::UPLOADS`) | 4 | 20 |
//! | Argon2, 19 MiB each (`password_service::HASHES`) | 4 | 76 |
//! | Avatar renders, 190 MiB each (`avatar_service::RENDERS`) | 1 | 190 |
//! | Files received, 2.5 MiB each (`transfer_slots::UPLOADS`) | 8 | 20 |
//! | Files sent, 2.5 MiB each (`transfer_slots::DOWNLOADS`) | 16 | 40 |
//! | Large texts, 3 MiB each (`transfer_slots::LARGE_TEXTS`) | 8 | 24 |
//! | Answers their client reads slowly, 0.5 MiB each | 89 | 45 |
//! | The admin CLI, which runs in the same container and hashes once | 1 | 20 |
//!
//! That is 500 MiB. A second render does not fit in the rest.
//!
//! The answers have no slot. What bounds them is the connections nginx has: 256,
//! two for each request it passes on, so 125 clients at most. The files, the
//! large texts and the avatar bodies hold 36 of them when all their slots are
//! taken, which leaves 89.
//!
//! The largest answers are the lists, and each has its size: 100 challenges are
//! 0.5 MiB with the longest names and every tag they may carry, 50 notes 0.3.
//! `domain::dto::challenge_list` has a test on the first. A list that no page
//! and no quota bounds has no place in this table: today, the members of a team
//! reach 0.5 MiB at some 1,800 people, and the workspaces of an account at
//! 1,400.
//!
//! An answer being put together holds the rows it is made of, then its JSON.
//! It holds both only while it is serialised, which as many requests do at once
//! as there are cores.
//!
//! What a file takes is mostly the kernel's buffers of its two connections, to
//! the client and to the store. The `sysctls` of `docker-compose.yml` keep them
//! at 256 KiB each way; without those, one file may take 11.5 MiB.
//!
//! A slot bounds what is in use, not what the allocator keeps once it is
//! freed. The image sets `MALLOC_MMAP_THRESHOLD_` for that (see the
//! `Dockerfile`): without it, glibc keeps 19 MiB for every thread that ever
//! hashed, and tokio has more of those than there are slots.

use std::time::Duration;

use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::task::JoinHandle;

/// Every slot stayed taken for as long as a request may wait for one.
#[derive(Debug, thiserror::Error)]
#[error("the server is too busy for this work")]
pub struct Busy;

/// One slot, given back when dropped.
pub type Permit = SemaphorePermit<'static>;

/// How many of one kind of work run at once, and how long a request waits
/// for its turn. First come, first served.
pub struct WorkSlots {
    slots: Semaphore,
    wait: Duration,
}

impl WorkSlots {
    /// None would refuse all the work there is, sign-ins included. In a
    /// `static`, a count of zero does not compile.
    pub const fn new(count: usize, wait: Duration) -> Self {
        assert!(count > 0, "at least one slot");
        Self {
            slots: Semaphore::const_new(count),
            wait,
        }
    }

    /// Waits for a slot, and holds it until the permit is dropped.
    pub async fn acquire(&'static self) -> Result<Permit, Busy> {
        match tokio::time::timeout(self.wait, self.slots.acquire()).await {
            Ok(Ok(permit)) => Ok(permit),
            // Never closed, so only the wait can run out.
            Ok(Err(_)) | Err(_) => Err(Busy),
        }
    }

    /// Runs `work` on the blocking pool once a slot is free.
    ///
    /// The slot goes with the work, not with the caller: one that stops
    /// waiting on the handle, on a timeout or because its client left, does
    /// not free memory the work still holds.
    pub async fn spawn_blocking<T: Send + 'static>(
        &'static self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<JoinHandle<T>, Busy> {
        let slot = self.acquire().await?;
        Ok(tokio::task::spawn_blocking(move || {
            let _slot = slot;
            work()
        }))
    }

    /// The slots free right now.
    pub fn free(&self) -> usize {
        self.slots.available_permits()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// Slots of the test's own: the ones the services use are shared by
    /// every test of the binary.
    fn slots(count: usize, wait: Duration) -> &'static WorkSlots {
        Box::leak(Box::new(WorkSlots::new(count, wait)))
    }

    #[tokio::test]
    async fn a_full_house_refuses_after_the_wait() {
        let wait = Duration::from_millis(50);
        let slots = slots(1, wait);
        let held = slots.acquire().await.expect("the first slot is free");

        let started = std::time::Instant::now();
        assert!(slots.acquire().await.is_err());
        assert!(started.elapsed() >= wait);

        drop(held);
        assert!(slots.acquire().await.is_ok());
    }

    #[tokio::test]
    async fn a_waiting_request_gets_the_slot_that_comes_free() {
        let slots = slots(1, Duration::from_secs(60));
        let held = slots.acquire().await.expect("the first slot is free");
        let waiting = tokio::spawn(async { slots.acquire().await.is_ok() });
        tokio::task::yield_now().await;

        drop(held);
        assert!(waiting.await.expect("the wait must not panic"));
    }

    /// Dropping the handle is what a timeout or a client that left does.
    #[tokio::test]
    async fn an_abandoned_task_keeps_its_slot_until_it_ends() {
        let slots = slots(1, Duration::from_millis(50));
        let (finish, wait_for_it) = mpsc::channel::<()>();
        let handle = slots
            .spawn_blocking(move || wait_for_it.recv())
            .await
            .expect("the first slot is free");
        drop(handle);

        assert_eq!(slots.free(), 0, "the work is still running");
        assert!(slots.acquire().await.is_err());

        finish.send(()).expect("the task must still be running");
        while slots.free() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_panic_gives_the_slot_back() {
        let slots = slots(1, Duration::from_millis(50));
        let outcome = slots
            .spawn_blocking(|| panic!("a decoder bug"))
            .await
            .expect("the slot is free")
            .await;

        assert!(outcome.is_err_and(|error| error.is_panic()));
        assert_eq!(slots.free(), 1);
    }
}
