// SPDX-License-Identifier: GPL-3.0-only

//! The message list: searching, picking, moving and marking messages.

use super::*;

impl App {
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
                PendingKind::Move(dest) => service.move_messages(&pending.ids, dest).await,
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
