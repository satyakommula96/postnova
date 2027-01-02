// SPDX-License-Identifier: GPL-3.0-only

//! Rendering open messages: widths, renders and the message rendered ahead, logos and previews.

use super::*;

impl App {
    /// Width a rendered email can use: the measured reader pane minus the
    /// page padding, the message card padding and the scrollbar.
    pub(super) fn sheet_width(&self) -> f32 {
        let pane = self.reader_measured.get();
        self.sheet_width_for(if pane > 0.0 {
            pane
        } else {
            self.estimated_reader_width()
        })
    }

    pub(super) fn sheet_width_for(&self, pane: f32) -> f32 {
        let spacing = cosmic::theme::spacing();
        (pane
            - f32::from(spacing.space_l) * 2.0
            - f32::from(spacing.space_s) * 2.0
            - 16.0
            - crate::pages::html_view::PAPER_PADDING * 2.0)
            .max(240.0)
    }

    /// Render width: the sheet width in steps of 16 px.
    pub(super) fn reader_width(&self) -> u32 {
        ((self.sheet_width() as u32) / 16) * 16
    }

    /// Width of the full-width compact list: the window less the sidebar
    /// and the padding around the panes.
    pub(super) fn compact_list_width(&self) -> f32 {
        (self.window_width - 16.0 - self.folders_width()).max(240.0)
    }

    /// Width the folders take beside the list, with the divider after
    /// them: nothing when hidden (☰), or on a narrow window, where they
    /// take the whole page instead.
    pub(super) fn folders_width(&self) -> f32 {
        if self.show_sidebar && !self.core.is_condensed() {
            self.settings.sidebar_width + SPLITTER
        } else {
            0.0
        }
    }

    /// Before the first draw, a guess from the column widths.
    pub(super) fn estimated_reader_width(&self) -> f32 {
        let mut width = self.window_width;
        if !self.core.is_condensed() {
            width -= self.folders_width();
            if !self.settings.compact_list {
                width -= self.settings.list_width + SPLITTER;
            }
        }
        width
    }

    /// Loads thumbnails for image attachments of open messages.
    /// Starts downloads of sender logos for the listed and open messages,
    /// when logos are turned on. Each domain is asked for once per run.
    pub(super) fn load_logos(&mut self) -> Task<Message> {
        const PER_PASS: usize = 12;
        if !self.settings.sender_logos {
            return Task::none();
        }
        let mut tasks = Vec::new();
        let senders = self
            .messages
            .iter()
            .take(200)
            .chain(self.conversation.iter())
            .map(|m| m.from.email.as_str());
        for email in senders {
            if tasks.len() >= PER_PASS {
                break;
            }
            let Some(domain) = crate::logos::domain_for(email) else {
                continue;
            };
            if !self.logos_requested.insert(domain.clone()) {
                continue;
            }
            tasks.push(cosmic::task::future(async move {
                let pixels = crate::logos::load(domain.clone()).await;
                Message::LogoLoaded(domain, pixels)
            }));
        }
        Task::batch(tasks)
    }

    /// What stands in for senders' initials, for the list and the reader.
    pub(super) fn pictures(&self) -> message_list::Pictures<'_> {
        message_list::Pictures {
            photos: &self.photos,
            logos: self.settings.sender_logos.then_some(&self.logos),
        }
    }

    /// Looks up address-book photos for the listed and open messages'
    /// senders. Each address is looked up once until the address books
    /// change.
    pub(super) fn load_photos(&mut self) -> Task<Message> {
        const PER_PASS: usize = 24;
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        // The accounts' own addresses first, for their avatars in the
        // sidebar.
        let senders: Vec<String> = self
            .accounts
            .iter()
            .map(|a| a.config.email.to_lowercase())
            .chain(
                self.messages
                    .iter()
                    .take(200)
                    .chain(self.conversation.iter())
                    .map(|m| m.from.email.to_lowercase()),
            )
            .collect();
        self.request_photos(service, senders, PER_PASS)
    }

    /// Photos of the contacts listed in the contacts panel (the cards that
    /// have one).
    pub(super) fn load_contact_photos(&mut self) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let Some(Ok(cards)) = &self.contacts else {
            return Task::none();
        };
        let wanted: Vec<String> = cards
            .iter()
            .filter(|c| c.photo)
            .filter_map(|c| c.emails.first())
            .map(|e| e.to_lowercase())
            .collect();
        self.request_photos(service, wanted, usize::MAX)
    }

    /// Looks up the photos of up to `limit` addresses not asked for yet.
    fn request_photos(
        &mut self,
        service: MailService,
        emails: Vec<String>,
        limit: usize,
    ) -> Task<Message> {
        let mut tasks = Vec::new();
        for email in emails {
            if tasks.len() >= limit {
                break;
            }
            if email.is_empty() || !self.photos_requested.insert(email.clone()) {
                continue;
            }
            let service = service.clone();
            tasks.push(cosmic::task::future(async move {
                let pixels = match service.contact_photo(&email) {
                    Ok(Some(bytes)) => {
                        tokio::task::spawn_blocking(move || crate::logos::square(&bytes))
                            .await
                            .ok()
                            .flatten()
                    }
                    _ => None,
                };
                Message::PhotoLoaded(email, pixels)
            }));
        }
        Task::batch(tasks)
    }

    pub(super) fn load_previews(&mut self) -> Task<Message> {
        const MAX_PREVIEW_BYTES: usize = 8 * 1024 * 1024;
        if !self.settings.attachment_previews {
            return Task::none();
        }
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let mut wanted = Vec::new();
        for id in self.conversation.iter().map(|m| m.id) {
            let Some(BodyState::Loaded(body, ..)) = self.bodies.get(&id) else {
                continue;
            };
            for (i, a) in body.attachments.iter().enumerate() {
                let key = (id, i);
                let previewed = a.mime_type.starts_with("image/");
                if previewed && a.size <= MAX_PREVIEW_BYTES && self.previews_requested.insert(key) {
                    wanted.push(key);
                }
            }
        }
        Task::batch(wanted.into_iter().map(|(id, i)| {
            let service = service.clone();
            cosmic::task::future(async move {
                use crate::previews::Preview;
                match service.attachment(id, i) {
                    Ok((_, _, bytes)) => Message::PreviewLoaded(
                        id,
                        i,
                        Preview::Image(widget::image::Handle::from_bytes(bytes)),
                    ),
                    Err(e) => Message::Done(Err(e.to_string())),
                }
            })
        }))
    }

    /// Re-measures the reader width once it has been stable for a moment.
    pub(super) fn settle_width_later(&mut self) -> Task<Message> {
        self.width_gen += 1;
        self.settling = true;
        let generation = self.width_gen;
        cosmic::task::future(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            Message::SettleWidth(generation)
        })
    }

    /// Whether the message's remote images may load: asked for, or the
    /// settings load its sender's.
    pub(super) fn images_allowed(&self, id: MessageId) -> bool {
        self.remote_allowed.contains(&id)
            || self
                .conversation
                .iter()
                .find(|m| m.id == id)
                .is_some_and(|m| self.loads_images(m))
    }

    /// Whether the settings load the message's remote images unasked.
    fn loads_images(&self, message: &MessageSummary) -> bool {
        let in_junk = self.roles.get(&message.folder_id) == Some(&FolderRole::Junk);
        self.settings
            .loads_images_from(&message.from.email, in_junk)
    }

    pub(super) fn render_missing(&mut self) -> Task<Message> {
        if self.core.main_window_id().is_none() {
            // Nothing is shown while running without a window.
            self.renderer.retain([]);
            return Task::none();
        }
        if self.resizing.is_some() {
            return Task::none();
        }
        // Follow the measured pane: the first renders may have used a guess
        // made before the pane was drawn. While resizing, wait for it to settle.
        if !self.settling {
            self.render_width = self.reader_width();
        }
        let base = mail_render::Options {
            width: self.render_width,
            scale: self.core.scale_factor() * self.display_scale,
            allow_remote: false,
            dark: self.settings.email_theme.dark(cosmic::theme::is_dark()),
        };
        let mut tasks = Vec::new();
        let shown: Vec<MessageId> = self
            .expanded
            .iter()
            .copied()
            .filter(|id| !self.simple_view.contains(id))
            .collect();
        let ahead = self.ahead_target();
        // Work queued for messages no longer on screen is dropped.
        self.renderer.retain(
            shown
                .iter()
                .map(|&id| id as u64)
                .chain(ahead.map(|a| a.id as u64)),
        );
        for &id in &shown {
            let Some(BodyState::Loaded(body, ..)) = self.bodies.get(&id) else {
                continue;
            };
            let Some(html) = &body.html else { continue };
            let options = mail_render::Options {
                allow_remote: self.images_allowed(id),
                // Shown dark or light for this message only, when asked.
                dark: self.dark_override.get(&id).copied().unwrap_or(base.dark),
                ..base
            };
            let current = match self.pages.get_mut(&id) {
                Some(PageState::Rendering(o)) => Some(*o),
                Some(PageState::Ready(p)) => {
                    // Paint what is about to be read.
                    let strips = p.to_paint();
                    if p.options == options && !strips.is_empty() {
                        p.start_painting(&strips);
                        let generation = p.generation;
                        let renderer = self.renderer.clone();
                        tasks.push(cosmic::task::future(async move {
                            let strips = renderer.paint(id as u64, generation, strips).await;
                            Message::PageStrips(id, generation, strips)
                        }));
                    }
                    (p.again != Again::Wanted).then_some(p.options)
                }
                Some(PageState::Failed(_)) => continue,
                None => None,
            };
            if current == Some(options) {
                continue;
            }
            // In a conversation, replies show without the quoted history
            // (earlier messages are right above) unless asked for.
            let hide = (self.conversation.len() > 1) != self.show_quoted.contains(&id);
            let source = match self.bodies.get(&id) {
                Some(BodyState::Loaded(_, _, Some(_))) => {
                    mail_core::document::with_quote_switch(html, hide, mail_render::QUOTE_SWITCH)
                        .unwrap_or_else(|| html.clone())
                }
                _ => html.clone(),
            };
            let html = mail_render::inline_cid_images(&source, &body.inline_images);
            match self.pages.get_mut(&id) {
                // Shown as it is until then.
                Some(PageState::Ready(p)) if p.options == options => p.again = Again::UnderWay,
                _ => {
                    self.pages.insert(id, PageState::Rendering(options));
                }
            }
            let renderer = self.renderer.clone();
            tasks.push(cosmic::task::future(async move {
                let page = renderer.render(id as u64, html, options).await;
                Message::PageRendered(id, options, page)
            }));
        }
        // Once everything on screen is painted, get the next message ready.
        let busy = !tasks.is_empty()
            || shown.iter().any(|id| match self.pages.get(id) {
                Some(PageState::Rendering(_)) => true,
                Some(PageState::Ready(p)) => !p.painting.is_empty(),
                _ => false,
            });
        if !busy
            && let Some(ahead) = ahead
            && !shown.contains(&ahead.id)
            && !self.pages.contains_key(&ahead.id)
        {
            let options = mail_render::Options {
                allow_remote: ahead.images,
                ..base
            };
            tasks.push(self.render_ahead(ahead, options));
        }
        // Of pages not kept here, the renderer need keep nothing either.
        self.renderer.hold(self.pages.keys().map(|&id| id as u64));
        Task::batch(tasks)
    }

    /// The message to render ahead: the newest of the conversation after
    /// the selected one in the list, unless it is a draft. Looked up once
    /// per (selected, next) pair.
    pub(super) fn ahead_target(&mut self) -> Option<Ahead> {
        if self.settings.chat_view {
            return None;
        }
        let selected = self.selected?;
        let index = self.messages.iter().position(|m| m.id == selected)?;
        let head = self.messages.get(index + 1)?;
        let key = (selected, head.id);
        if let Some((cached, ahead)) = self.ahead
            && cached == key
        {
            return ahead;
        }
        let ahead = if self.roles.get(&head.folder_id) == Some(&FolderRole::Drafts) {
            None
        } else {
            let service = self.service.as_ref().ok()?;
            let conversation = service.conversation(head.id).unwrap_or_default();
            let newest = conversation.last().unwrap_or(head);
            Some(Ahead {
                id: newest.id,
                messages: conversation.len().max(1),
                images: self.loads_images(newest),
            })
        };
        self.ahead = Some((key, ahead));
        ahead
    }

    /// Renders the first screen of `ahead` from its cached body (nothing is
    /// downloaded), so it shows at once when opened. The page waits in
    /// `pages` under its own id; opening it finds it ready.
    pub(super) fn render_ahead(
        &mut self,
        ahead: Ahead,
        options: mail_render::Options,
    ) -> Task<Message> {
        let body = self
            .service
            .as_ref()
            .ok()
            .and_then(|s| s.cached_body(ahead.id).ok().flatten());
        let Some((html, inline_images)) = body.and_then(|b| Some((b.html?, b.inline_images)))
        else {
            // Plain text or not downloaded: nothing to render ahead. Noted,
            // so the body is not read again on every update.
            if let Some((_, target)) = &mut self.ahead {
                *target = None;
            }
            return Task::none();
        };
        // As the reader would show it (see render_missing).
        let hide = (ahead.messages > 1) != self.show_quoted.contains(&ahead.id);
        let source = mail_core::document::with_quote_switch(&html, hide, mail_render::QUOTE_SWITCH)
            .unwrap_or(html);
        let html = mail_render::inline_cid_images(&source, &inline_images);
        let id = ahead.id;
        tracing::debug!(id, "rendering the next message ahead");
        self.pages.insert(id, PageState::Rendering(options));
        let renderer = self.renderer.clone();
        cosmic::task::future(async move {
            let page = renderer.render(id as u64, html, options).await;
            Message::PageRendered(id, options, page)
        })
    }
}
