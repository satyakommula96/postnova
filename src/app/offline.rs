// SPDX-License-Identifier: GPL-3.0-only

//! Being offline: which accounts' servers cannot be reached, trying them
//! again, and noticing that they are back.

use super::*;

/// When to try again while offline: after 15 s, then 30 s, then every
/// minute.
#[derive(Debug, Default)]
pub struct Retries {
    /// The wait before the next one, which grows.
    wait: Option<Duration>,
    /// One is scheduled.
    waiting: bool,
    /// Tells the newest from those it replaced.
    generation: u64,
}

impl Retries {
    const FIRST: Duration = Duration::from_secs(15);
    const LONGEST: Duration = Duration::from_secs(60);

    /// Schedules one, in place of any scheduled before: how long to wait,
    /// and its number. The wait grows from one retry to the next, not with
    /// each account that fails in the same one.
    fn schedule(&mut self) -> (Duration, u64) {
        let wait = match self.wait {
            Some(wait) if self.waiting => wait,
            Some(wait) => (wait * 2).min(Self::LONGEST),
            None => Self::FIRST,
        };
        self.wait = Some(wait);
        self.waiting = true;
        self.generation += 1;
        (wait, self.generation)
    }

    /// Whether the retry with this number is the one to make now.
    fn due(&mut self, generation: u64) -> bool {
        let due = self.waiting && generation == self.generation;
        if due {
            self.waiting = false;
        }
        due
    }

    /// Puts off a retry that was due, for as long as it had waited.
    fn postpone(&mut self) -> (Duration, u64) {
        self.waiting = true;
        self.schedule()
    }

    /// Drops what is scheduled; the next one comes soon again.
    fn reset(&mut self) {
        self.wait = None;
        self.waiting = false;
    }
}

impl App {
    /// The account's server could not be reached.
    pub(super) fn went_offline(&mut self, id: AccountId) -> Task<Message> {
        self.offline.insert(id);
        retry_in(self.retries.schedule())
    }

    /// The account's server answered: the offline bar goes with the last
    /// one, and retries stop. Whether it was offline before.
    pub(super) fn came_online(&mut self, id: AccountId) -> bool {
        let was_offline = self.offline.remove(&id);
        if was_offline && self.offline.is_empty() {
            self.retries.reset();
        }
        was_offline
    }

    /// A scheduled retry: syncs the accounts that are offline.
    pub(super) fn on_retry_sync(&mut self, generation: u64) -> Task<Message> {
        if !self.retries.due(generation) || self.offline.is_empty() {
            return Task::none();
        }
        // The last try is still waiting for an answer: no second behind it.
        if !self.syncing.is_empty() {
            return retry_in(self.retries.postpone());
        }
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let accounts: Vec<AccountId> = self.offline.iter().copied().collect();
        cosmic::task::future(async move {
            for id in accounts {
                // How it went arrives as an event.
                let _ = service.sync_account(id).await;
            }
            Message::Done(Ok(()))
        })
    }

    /// The server answered the inbox watcher while the account was thought
    /// to be offline: what was missed is fetched now, not at the next
    /// retry.
    pub(super) fn on_reached(&mut self, id: AccountId) -> Task<Message> {
        if !self.came_online(id) {
            return Task::none();
        }
        tracing::info!(account = id, "server reachable again; syncing");
        if let Ok(service) = &self.service {
            // A sync still waiting on a dead connection would say it is
            // offline once more.
            service.forget_connections();
            service.restart_syncs();
        }
        self.sync_all()
    }

    /// Connects afresh and syncs: on Retry now, after waking up, and when
    /// the network is back.
    pub(super) fn reconnect(&mut self) -> Task<Message> {
        // Should this fail too (no DNS yet, say), the next try is soon.
        self.retries.reset();
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        // Connections from before are likely gone, and a sync stuck on one
        // gives way to the new one below (stopped before that one starts).
        service.forget_connections();
        service.restart_syncs();
        let rewatch = cosmic::task::future(async move {
            service.rewatch_all();
            Message::Done(Ok(()))
        });
        Task::batch([rewatch, self.sync_all()])
    }
}

fn retry_in((wait, generation): (Duration, u64)) -> Task<Message> {
    cosmic::task::future(async move {
        tokio::time::sleep(wait).await;
        Message::RetrySync(generation)
    })
}

#[cfg(test)]
mod tests {
    use super::Retries;

    #[test]
    fn the_wait_grows_with_each_retry_not_each_account() {
        let mut retries = Retries::default();
        for seconds in [15, 30, 60, 60] {
            // Three accounts fail in the same try; only the last counts.
            let (_, first) = retries.schedule();
            retries.schedule();
            let (wait, last) = retries.schedule();
            assert_eq!(wait.as_secs(), seconds);
            assert!(!retries.due(first));
            assert!(retries.due(last));
            assert!(!retries.due(last), "made once");
        }
    }

    #[test]
    fn a_retry_put_off_waits_no_longer_than_before() {
        let mut retries = Retries::default();
        let (_, number) = retries.schedule();
        assert!(retries.due(number));
        let (wait, again) = retries.postpone();
        assert_eq!(wait.as_secs(), 15);
        assert!(retries.due(again));
    }

    #[test]
    fn after_a_reset_retries_start_soon_again() {
        let mut retries = Retries::default();
        for _ in 0..4 {
            let (_, number) = retries.schedule();
            retries.due(number);
        }
        let (_, stale) = retries.schedule();
        retries.reset();
        assert!(!retries.due(stale));
        assert_eq!(retries.schedule().0.as_secs(), 15);
    }
}
