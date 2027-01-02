// SPDX-License-Identifier: GPL-3.0-only

//! The message list: searching, picking, moving and marking messages.

use super::*;

/// When `until` falls, seen from `now` (local time): in three hours,
/// tomorrow at 8:00, or next Monday at 8:00.
pub(super) fn snooze_time(
    until: SnoozeUntil,
    now: chrono::DateTime<chrono::Local>,
) -> chrono::DateTime<chrono::Utc> {
    use chrono::{Datelike, Duration, NaiveTime};
    let morning = |days: i64| {
        (now.date_naive() + Duration::days(days))
            .and_time(NaiveTime::from_hms_opt(8, 0, 0).unwrap_or_default())
            .and_local_timezone(chrono::Local)
            .earliest()
            .unwrap_or(now + Duration::days(days))
            .with_timezone(&chrono::Utc)
    };
    match until {
        SnoozeUntil::LaterToday => (now + Duration::hours(3)).with_timezone(&chrono::Utc),
        SnoozeUntil::Tomorrow => morning(1),
        SnoozeUntil::NextWeek => {
            let days = 7 - i64::from(now.weekday().num_days_from_monday());
            morning(days)
        }
    }
}

impl App {
    /// Snoozes a conversation (by its newest message): it leaves the list
    /// until `until`, then comes back on top with a notification.
    pub(super) fn on_snooze(&mut self, id: MessageId, until: SnoozeUntil) -> Task<Message> {
        let Ok(service) = &self.service else {
            return Task::none();
        };
        let at = snooze_time(until, chrono::Local::now());
        let text = match service.snooze(id, at) {
            Ok(()) => {
                if self.selected == Some(id) {
                    self.selected = None;
                    self.clear_reader();
                }
                self.reload_messages();
                fl!(
                    "snoozed-until",
                    when = at
                        .with_timezone(&chrono::Local)
                        .format("%a %-d %b, %H:%M")
                        .to_string()
                )
            }
            Err(e) => fl!("snooze-failed", error = e.to_string()),
        };
        self.toasts
            .push(widget::toaster::Toast::new(text))
            .map(cosmic::Action::App)
    }

    /// Brings back snoozed messages that are due, with a notification.
    pub(super) fn on_snooze_tick(&mut self) -> Task<Message> {
        let Ok(service) = &self.service else {
            return Task::none();
        };
        let back = service.take_returned().unwrap_or_default();
        if back.is_empty() {
            return Task::none();
        }
        tracing::info!(count = back.len(), "snoozed mail is back");
        self.reload();
        if !self.settings.notifications {
            return Task::none();
        }
        let mut tasks = Vec::new();
        for account in &self.accounts {
            let mine: Vec<MessageSummary> = back
                .iter()
                .filter(|m| m.account_id == account.id)
                .cloned()
                .collect();
            tasks.extend(crate::notifications::new_mail(account, &mine));
        }
        Task::batch(tasks)
    }

    /// Blocks a sender: their mail in the inboxes goes to Junk now, and
    /// from now on as it arrives.
    pub(super) fn on_block_sender(&mut self, pattern: String) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let result = service
                .block_sender(&pattern)
                .await
                .map_err(|e| e.to_string());
            Message::SenderBlocked(pattern, result)
        })
    }

    pub(super) fn on_search_server(&mut self) -> Task<Message> {
        let (Ok(service), query) = (self.service.clone(), self.search.trim().to_owned()) else {
            return Task::none();
        };
        if query.is_empty() {
            return Task::none();
        }
        self.server_searching = true;
        cosmic::task::future(async move {
            Message::ServerSearchDone(
                service
                    .server_search(&query)
                    .await
                    .map_err(|e| e.to_string()),
            )
        })
    }

    pub(super) fn on_server_search_done(&mut self, result: Result<usize, String>) -> Task<Message> {
        self.server_searching = false;
        self.reload_messages();
        let text = match result {
            Ok(0) => fl!("server-search-none"),
            Ok(n) => fl!("server-search-found", count = n),
            Err(e) => fl!("server-search-failed", error = e),
        };
        self.toasts
            .push(widget::toaster::Toast::new(text))
            .map(cosmic::Action::App)
    }

    pub(super) fn on_set_chat_view(&mut self, on: bool) -> Task<Message> {
        self.settings.chat_view = on;
        self.settings.save();
        // The open conversation keeps its loaded bodies; only which
        // messages start expanded changes (chat view: none).
        if self.selected.is_some() {
            self.expanded = if on {
                HashSet::new()
            } else {
                let mut open: HashSet<MessageId> = self
                    .conversation
                    .iter()
                    .filter(|m| m.unread)
                    .map(|m| m.id)
                    .collect();
                open.extend(self.conversation.last().map(|m| m.id));
                open
            };
            return self.load_missing_bodies();
        }
        Task::none()
    }

    pub(super) fn on_set_flagged(&mut self, id: MessageId, flagged: bool) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            Message::Done(
                service
                    .set_flagged(id, flagged)
                    .await
                    .map_err(|e| e.to_string()),
            )
        })
    }

    pub(super) fn on_commit_pending(&mut self, generation: u64) -> Task<Message> {
        let Some(index) = self.pending.iter().position(|p| p.generation == generation) else {
            return Task::none();
        };
        let pending = self.pending.remove(index);
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let result = match pending.kind {
                PendingKind::Move(dest) => service.move_and_show(&pending.ids, dest).await,
                PendingKind::Delete => service.delete_messages(&pending.ids).await,
                PendingKind::MarkRead => service.set_unread_many(&pending.ids, false).await,
            };
            Message::Done(result.map_err(|e| e.to_string()))
        })
    }

    pub(super) fn on_list_click(&mut self, id: MessageId) -> Task<Message> {
        let modifiers = self.modifiers;
        if modifiers.control() || self.selecting {
            if !self.picked.remove(&id) {
                self.picked.insert(id);
            }
            self.pick_anchor = Some(id);
            return Task::none();
        }
        if modifiers.shift() {
            let anchor = self.pick_anchor.or(self.selected).unwrap_or(id);
            let pos = |x| self.messages.iter().position(|m| m.id == x);
            if let (Some(a), Some(b)) = (pos(anchor), pos(id)) {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                self.picked
                    .extend(self.messages[lo..=hi].iter().map(|m| m.id));
            }
            return Task::none();
        }
        self.picked.clear();
        self.pick_anchor = Some(id);
        cosmic::Application::update(self, Message::Open(id))
    }

    /// Moves the conversation dropped on `folder` there, with the others
    /// picked when it is one of them. Undoable, like every move.
    pub(super) fn on_dropped_on_folder(&mut self, folder: FolderId, data: &[u8]) -> Task<Message> {
        self.drop_over = None;
        let Some(dropped) = crate::pages::message_list::dropped_message(data) else {
            return Task::none();
        };
        let Some(account) = self.account_of_folder(folder) else {
            return Task::none();
        };
        let (here, elsewhere) =
            drop_heads(&self.messages, dropped, &self.picked, (account, folder));
        // Mail moves between the folders of one account only.
        let refused = if elsewhere {
            self.toasts
                .push(widget::toaster::Toast::new(fl!("move-other-account")))
                .map(cosmic::Action::App)
        } else {
            Task::none()
        };
        let moved = match here.as_slice() {
            [] => Task::none(),
            // One alone: the next message opens, as with Move to.
            [one] => cosmic::Application::update(self, Message::MoveTo(*one, folder)),
            _ => {
                self.picked = here.into_iter().collect();
                self.on_bulk_move(Some(Destination::Folder(folder)))
            }
        };
        Task::batch([refused, moved])
    }

    pub(super) fn on_bulk_move(&mut self, dest: Option<Destination>) -> Task<Message> {
        self.selecting = false;
        let heads: Vec<MessageId> = self.picked.drain().collect();
        let ids: Vec<MessageId> = heads
            .iter()
            .flat_map(|h| self.folder_thread_ids(*h))
            .collect();
        self.messages.retain(|m| !heads.contains(&m.id));
        if self.selected.is_some_and(|s| heads.contains(&s)) {
            self.selected = None;
            self.clear_reader();
        }
        let kind = match dest {
            Some(dest) => PendingKind::Move(dest),
            None => PendingKind::Delete,
        };
        self.defer(ids, kind, heads.len())
    }

    pub(super) fn on_bulk_read(&mut self, unread: bool) -> Task<Message> {
        self.selecting = false;
        let heads: Vec<MessageId> = self.picked.drain().collect();
        let ids: Vec<MessageId> = heads
            .iter()
            .flat_map(|h| self.folder_thread_ids(*h))
            .collect();
        for m in self.messages.iter_mut().filter(|m| heads.contains(&m.id)) {
            m.unread = unread;
        }
        self.set_unread_many(ids, unread)
    }

    pub(super) fn on_mark_all_read(&mut self) -> Task<Message> {
        let heads: Vec<MessageId> = self
            .messages
            .iter()
            .filter(|m| m.unread)
            .map(|m| m.id)
            .collect();
        let ids: Vec<MessageId> = heads
            .iter()
            .flat_map(|h| self.folder_thread_ids(*h))
            .collect();
        for m in self.messages.iter_mut() {
            m.unread = false;
        }
        // Undoable: one click must not lose every unread mark.
        self.defer(ids, PendingKind::MarkRead, heads.len())
    }
}

/// The conversations that go to folder `to` when `dropped` is dropped on
/// it: with it every one picked, when it is one of them. Those already
/// there stay, and so do those of other accounts; whether there were any.
fn drop_heads(
    messages: &[MessageSummary],
    dropped: MessageId,
    picked: &HashSet<MessageId>,
    (account, folder): (AccountId, FolderId),
) -> (Vec<MessageId>, bool) {
    let all = picked.contains(&dropped);
    let (here, elsewhere): (Vec<&MessageSummary>, Vec<_>) = messages
        .iter()
        .filter(|m| m.id == dropped || all && picked.contains(&m.id))
        .partition(|m| m.account_id == account);
    let here = here
        .into_iter()
        .filter(|m| m.folder_id != folder)
        .map(|m| m.id)
        .collect();
    (here, !elsewhere.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{SnoozeUntil, drop_heads, snooze_time};
    use crate::pages::message_list::{dropped_message, tests::summary};
    use mail_core::models::MessageSummary;

    #[test]
    fn a_dropped_conversation_brings_the_others_picked_with_it() {
        let message = |id, account_id, folder_id| MessageSummary {
            id,
            account_id,
            folder_id,
            ..summary()
        };
        let list = [
            message(1, 1, 10),
            message(2, 1, 10),
            message(3, 1, 11),
            message(4, 2, 20),
        ];
        let to = (1, 11);
        let none = [].into();
        assert_eq!(drop_heads(&list, 1, &none, to), (vec![1], false));
        // Not one of those picked: it goes alone.
        assert_eq!(drop_heads(&list, 1, &[2, 4].into(), to), (vec![1], false));
        // Already there, and of another account: these stay.
        let all = [1, 2, 3, 4].into();
        assert_eq!(drop_heads(&list, 1, &all, to), (vec![1, 2], true));
        assert_eq!(drop_heads(&list, 3, &none, to), (vec![], false));
        assert_eq!(drop_heads(&list, 4, &none, to), (vec![], true));
        // Gone from the list meanwhile, or not a message at all.
        assert_eq!(drop_heads(&list, 9, &none, to), (vec![], false));
        assert_eq!(dropped_message(b"12"), Some(12));
        assert_eq!(dropped_message(b"x"), None);
    }

    use chrono::{Datelike, Local, TimeZone, Timelike, Weekday};

    #[test]
    fn snooze_times() {
        // A Wednesday afternoon.
        let now = Local.with_ymd_and_hms(2026, 12, 2, 15, 30, 0).unwrap();
        let local = |until| snooze_time(until, now).with_timezone(&Local);
        assert_eq!(
            local(SnoozeUntil::LaterToday),
            now + chrono::Duration::hours(3)
        );
        let tomorrow = local(SnoozeUntil::Tomorrow);
        assert_eq!(
            (tomorrow.day(), tomorrow.hour(), tomorrow.minute()),
            (3, 8, 0)
        );
        let next_week = local(SnoozeUntil::NextWeek);
        assert_eq!(next_week.weekday(), Weekday::Mon);
        assert_eq!((next_week.day(), next_week.hour()), (7, 8));
        // On a Monday, next week is a week away, not today.
        let monday = Local.with_ymd_and_hms(2026, 12, 7, 7, 0, 0).unwrap();
        assert_eq!(
            snooze_time(SnoozeUntil::NextWeek, monday)
                .with_timezone(&Local)
                .day(),
            14
        );
    }
}
