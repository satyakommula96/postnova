// SPDX-License-Identifier: GPL-3.0-only

//! The open message: its page, links and selection, attachments, invitations and protected mail.

use super::*;

impl App {
    pub(super) fn on_open_attachment(&mut self, id: MessageId, index: usize) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let result = async {
                let (name, _, data) = service.attachment(id, index).map_err(|e| e.to_string())?;
                let path = crate::pages::reader::attachment_path(id, &name);
                let written = path.clone();
                tokio::task::spawn_blocking(move || write_private(&written, &data))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                open::that_detached(&path).map_err(|e| e.to_string())
            }
            .await;
            Message::Done(result.map_err(|e| fl!("attachment-open-failed", error = e)))
        })
    }

    /// Writes the message as a page only you can read and opens it in the
    /// web browser, with no more allowed than in the reader.
    pub(super) fn on_open_in_browser(&mut self, id: MessageId) -> Task<Message> {
        let Some(BodyState::Loaded(body, ..)) = self.bodies.get(&id) else {
            return Task::none();
        };
        let Some(html) = &body.html else {
            return Task::none();
        };
        let html = mail_render::inline_cid_images(html, &body.inline_images);
        let page = mail_render::for_browser(&html, self.images_allowed(id));
        cosmic::task::future(async move {
            let path = dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("postnova")
                .join("pages")
                .join(format!("message-{id}.html"));
            let written = path.clone();
            let result = async {
                tokio::task::spawn_blocking(move || write_private(&written, page.as_bytes()))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                open::that_detached(&path).map_err(|e| e.to_string())
            }
            .await;
            Message::Done(result.map_err(|e| fl!("browser-open-failed", error = e)))
        })
    }

    /// Writes a dragged attachment where the drag points, at once: the
    /// app it is dropped on reads it right after the drop.
    pub(super) fn on_drag_attachment(
        &mut self,
        id: MessageId,
        index: usize,
        path: &std::path::Path,
    ) {
        let Ok(service) = &self.service else {
            return;
        };
        let written = service
            .attachment(id, index)
            .map_err(|e| e.to_string())
            .and_then(|(_, _, data)| write_private(path, &data).map_err(|e| e.to_string()));
        if let Err(e) = written {
            tracing::warn!("could not write the dragged attachment: {e}");
        }
    }

    /// Renders a PDF attachment's first page, as asked.
    pub(super) fn on_preview_pdf(&mut self, id: MessageId, index: usize) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        if !self.previews_requested.insert((id, index)) {
            return Task::none();
        }
        cosmic::task::future(async move {
            let result = async {
                let (_, _, pdf) = service.attachment(id, index).map_err(|e| e.to_string())?;
                crate::previews::pdf_page(pdf).await
            }
            .await;
            match result {
                Ok(png) => Message::PreviewLoaded(
                    id,
                    index,
                    crate::previews::Preview::Image(widget::image::Handle::from_bytes(png)),
                ),
                Err(e) => Message::Done(Err(fl!("pdf-preview-failed", error = e))),
            }
        })
    }

    /// Loads a message exactly as it arrived, to show it.
    pub(super) fn on_show_source(&mut self, id: MessageId) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            Message::SourceLoaded(id, service.raw_message(id).await.map_err(|e| e.to_string()))
        })
    }

    /// Saves the message, exactly as received, as an .eml file.
    pub(super) fn on_save_eml(&mut self, id: MessageId) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let subject = self
            .messages
            .iter()
            .chain(&self.conversation)
            .find(|m| m.id == id)
            .map(|m| m.subject.clone())
            .unwrap_or_default();
        let name = format!(
            "{}.eml",
            mail_core::parse::safe_file_name(if subject.trim().is_empty() {
                "message"
            } else {
                subject.trim()
            })
        );
        cosmic::task::future(async move {
            let result = async {
                let raw = service.raw_message(id).await.map_err(|e| e.to_string())?;
                save_as(name, raw).await
            }
            .await;
            Message::Done(result.map_err(|e| fl!("export-failed", error = e)))
        })
    }

    /// Makes a PDF of the message (with a header naming sender,
    /// recipients, date and subject), to save or to print.
    pub(super) fn on_make_pdf(&mut self, id: MessageId, purpose: PdfFor) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let Some(summary) = self
            .conversation
            .iter()
            .chain(&self.messages)
            .find(|m| m.id == id)
            .cloned()
        else {
            return Task::none();
        };
        // What the reader shows (an opened encrypted message included),
        // else the body from the cache or the server.
        let shown = match self.bodies.get(&id) {
            Some(BodyState::Loaded(body, ..)) => Some(body.clone()),
            _ => None,
        };
        let options = mail_render::Options {
            width: crate::print::PRINT_WIDTH,
            scale: crate::print::PRINT_SCALE,
            allow_remote: self.images_allowed(id),
            dark: false,
        };
        let renderer = self.renderer.clone();
        let toast = self
            .toasts
            .push(widget::toaster::Toast::new(fl!("pdf-making")))
            .map(cosmic::Action::App);
        let work = cosmic::task::future(async move {
            let result = async {
                let body = match shown {
                    Some(body) => body,
                    None => service.body(id).await.map_err(|e| e.to_string())?,
                };
                let html = crate::print::page_html(&summary, &body);
                // Its own key, so the reader's render of it is untouched.
                let page = renderer
                    .render_all(u64::MAX - id as u64, html, options)
                    .await?;
                let pdf = tokio::task::spawn_blocking(move || crate::print::pdf(&page))
                    .await
                    .map_err(|e| e.to_string())??;
                let name = format!(
                    "{}.pdf",
                    mail_core::parse::safe_file_name(if summary.subject.trim().is_empty() {
                        "message"
                    } else {
                        summary.subject.trim()
                    })
                );
                match purpose {
                    PdfFor::Save => save_as(name, pdf).await,
                    PdfFor::Print => {
                        let path = dirs::cache_dir()
                            .unwrap_or_else(std::env::temp_dir)
                            .join("postnova")
                            .join("pages")
                            .join(name);
                        let written = path.clone();
                        tokio::task::spawn_blocking(move || write_private(&written, &pdf))
                            .await
                            .map_err(|e| e.to_string())?
                            .map_err(|e| e.to_string())?;
                        open::that_detached(&path).map_err(|e| e.to_string())
                    }
                }
            }
            .await;
            Message::Done(result.map_err(|e| fl!("export-failed", error = e)))
        });
        Task::batch([toast, work])
    }

    pub(super) fn on_save_attachment(&mut self, id: MessageId, index: usize) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let result = async {
                let (name, _, data) = service.attachment(id, index).map_err(|e| e.to_string())?;
                let response = match cosmic::dialog::file_chooser::save::Dialog::new()
                    .title(fl!("save-as"))
                    .file_name(name)
                    .save_file()
                    .await
                {
                    Ok(r) => r,
                    Err(cosmic::dialog::file_chooser::Error::Cancelled) => return Ok(None),
                    Err(e) => return Err(e.to_string()),
                };
                let Some(path) = response.url().and_then(|u| u.to_file_path().ok()) else {
                    return Ok(None);
                };
                tokio::fs::write(&path, &data)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(Some(path))
            }
            .await;
            match result {
                Ok(Some(path)) => {
                    tracing::info!("attachment saved");
                    let _ = path;
                    Message::Done(Ok(()))
                }
                Ok(None) => Message::Done(Ok(())),
                Err(e) => Message::Done(Err(fl!("attachment-save-failed", error = e))),
            }
        })
    }

    pub(super) fn on_unsubscribed(
        &mut self,
        result: Result<Option<String>, String>,
    ) -> Task<Message> {
        match result {
            Ok(Some(url)) => {
                // Only a web page: the sender's site finishes it.
                return cosmic::Application::update(self, Message::OpenLink(url));
            }
            Ok(None) => {
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("unsubscribed")))
                    .map(cosmic::Action::App);
            }
            Err(e) => self.notice = Some(fl!("unsubscribe-failed", error = e)),
        }
        Task::none()
    }

    pub(super) fn on_page_hover(
        &mut self,
        id: MessageId,
        point: cosmic::iced::Point,
    ) -> Task<Message> {
        self.hover = Some((id, point));
        let css = self.page_css(id, point);
        if let (Some(select), Some((focus, _))) = (&mut self.page_select, css)
            && select.id == id
            && select.dragging
        {
            select.focus = focus;
            return self.request_selection();
        }
        if let Some((pressed, start)) = self.press
            && pressed == id
            && start.distance(point) > DRAG_DISTANCE
        {
            self.press = None;
            // A rendered page selects where dragged; the simple
            // view becomes selectable text.
            let Some(((anchor, generation), (focus, _))) = self.page_css(id, start).zip(css) else {
                self.show_selectable(id);
                return Task::none();
            };
            let clear = self.clear_selection();
            self.page_select = Some(PageSelect {
                id,
                generation,
                anchor,
                focus,
                unit: mail_render::Unit::Character,
                dragging: true,
                busy: false,
                stale: false,
                text: None,
            });
            return Task::batch([clear, self.request_selection()]);
        }
        self.probe_link()
    }

    /// A press on a message: the start of a click or a drag, or the second
    /// or third of a double or triple click, which selects the word or
    /// paragraph there (and more of them when dragged on).
    pub(super) fn on_page_press(&mut self, id: MessageId) -> Task<Message> {
        use cosmic::iced::advanced::mouse::{Click, click::Kind};
        let hover = self.hover.filter(|(hovered, _)| *hovered == id);
        self.press = hover.or(Some((id, cosmic::iced::Point::ORIGIN)));
        let Some((_, point)) = hover else {
            self.page_click = None;
            return Task::none();
        };
        let before = self.page_click.take().filter(|(clicked, _)| *clicked == id);
        let click = Click::new(
            point,
            cosmic::iced::mouse::Button::Left,
            before.map(|(_, click)| click),
        );
        self.page_click = Some((id, click));
        let unit = match click.kind() {
            Kind::Single => return Task::none(),
            Kind::Double => mail_render::Unit::Word,
            Kind::Triple => mail_render::Unit::Paragraph,
        };
        // The simple view selects its text in its own way.
        let Some((at, generation)) = self.page_css(id, point) else {
            return Task::none();
        };
        self.press = None;
        // The word just selected grows to its paragraph.
        if let Some(select) = &mut self.page_select
            && select.id == id
            && select.generation == generation
        {
            (select.anchor, select.focus) = (at, at);
            (select.unit, select.dragging) = (unit, true);
            return self.request_selection();
        }
        let clear = self.clear_selection();
        self.page_select = Some(PageSelect {
            id,
            generation,
            anchor: at,
            focus: at,
            unit,
            dragging: true,
            busy: false,
            stale: false,
            text: None,
        });
        Task::batch([clear, self.request_selection()])
    }

    pub(super) fn on_page_selected(
        &mut self,
        id: MessageId,
        generation: u64,
        result: Result<mail_render::Selection, String>,
    ) -> Task<Message> {
        let mut text = None;
        if let Ok(selection) = result {
            if let Some(PageState::Ready(page)) = self.pages.get_mut(&id)
                && page.generation == generation
            {
                page.apply_patches(selection.patches);
            }
            text = Some(selection.text);
        }
        if let Some(select) = &mut self.page_select
            && select.id == id
            && select.generation == generation
        {
            select.busy = false;
            if let Some(text) = text {
                select.text = text;
            }
            if select.stale {
                return self.request_selection();
            }
        }
        Task::none()
    }

    pub(super) fn on_page_leave(&mut self, id: MessageId) -> Task<Message> {
        if self.on_link == Some(id) {
            self.on_link = None;
        }
        if self.press.is_some_and(|(pressed, _)| pressed == id) {
            self.press = None;
        }
        // The button may be let go outside: the selection stays.
        if let Some(select) = &mut self.page_select
            && select.id == id
        {
            select.dragging = false;
        }
        Task::none()
    }

    pub(super) fn on_page_right_click(&mut self, id: MessageId) -> Task<Message> {
        let Some((_, point)) = self.hover.filter(|(h, _)| *h == id) else {
            self.show_selectable(id);
            return Task::none();
        };
        let factor = match self.pages.get(&id) {
            Some(PageState::Ready(page)) => {
                page.css_width
                    / page.display_width(self.sheet_width(), self.fit_width.contains(&id))
            }
            _ => {
                self.show_selectable(id);
                return Task::none();
            }
        };
        let (x, y) = (point.x * factor, point.y * factor);
        let renderer = self.renderer.clone();
        cosmic::task::future(async move {
            Message::LinkToCopy(id, renderer.link_at(id as u64, x, y).await)
        })
    }

    pub(super) fn on_link_to_copy(&mut self, id: MessageId, link: Option<String>) -> Task<Message> {
        match link.filter(|l| l != mail_render::QUOTE_SWITCH) {
            Some(link) => {
                let (text, toast) = match link
                    .strip_prefix("mailto:")
                    .or_else(|| link.strip_prefix("MAILTO:"))
                {
                    // Just the address: no "?subject=…" or encoding.
                    Some(rest) => {
                        let address = rest.split('?').next().unwrap_or(rest);
                        let address = percent_decode(address);
                        (address, fl!("address-copied"))
                    }
                    None => (mail_core::links::clean(&link), fl!("link-copied")),
                };
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(toast))
                    .map(cosmic::Action::App);
                return Task::batch([cosmic::iced::clipboard::write(text), toast]);
            }
            None => self.show_selectable(id),
        }
        Task::none()
    }

    pub(super) fn on_subject_hover(&mut self, point: cosmic::iced::Point) -> Task<Message> {
        self.subject_hover = point;
        if self
            .subject_press
            .as_ref()
            .is_some_and(|(_, start)| start.distance(point) > DRAG_DISTANCE)
            && let Some((subject, _)) = self.subject_press.take()
        {
            let content = cosmic::iced::widget::text_editor::Content::with_text(&subject);
            self.subject_select = Some((subject, content));
        }
        Task::none()
    }

    pub(super) fn on_page_release(&mut self, id: MessageId) -> Task<Message> {
        // The end of a drag: the text stays selected.
        if let Some(select) = &mut self.page_select
            && select.id == id
            && select.dragging
        {
            select.dragging = false;
            self.press = None;
            return Task::none();
        }
        // Only a click (not a drag) on a rendered page opens a link.
        if self.press.take().is_none_or(|(pressed, _)| pressed != id) {
            return Task::none();
        }
        // A click lets go of selected text.
        let clear = self.clear_selection();
        let Some((hovered, point)) = self.hover.filter(|(h, _)| *h == id) else {
            return clear;
        };
        // The page may be shown scaled down to fit the pane, or
        // smaller than laid out (painted at a lower scale).
        let Some(((x, y), _)) = self.page_css(hovered, point) else {
            return clear;
        };
        let renderer = self.renderer.clone();
        let link = cosmic::task::future(async move {
            match renderer.link_at(id as u64, x, y).await {
                // The "•••" where the quoted text starts.
                Some(url) if url == mail_render::QUOTE_SWITCH => Message::ToggleQuoted(id),
                Some(url) => Message::OpenLink(url),
                None => Message::Done(Ok(())),
            }
        });
        Task::batch([clear, link])
    }

    pub(super) fn on_page_rendered(
        &mut self,
        id: MessageId,
        options: mail_render::Options,
        result: Result<mail_render::Page, String>,
    ) -> Task<Message> {
        let wanted = matches!(
            self.pages.get(&id),
            Some(PageState::Rendering(o)) if *o == options
        ) || matches!(
            self.pages.get(&id),
            Some(PageState::Ready(p)) if p.again == Again::UnderWay && p.options == options
        );
        if !wanted {
            // A newer render was requested meanwhile; it will arrive.
            return Task::none();
        }
        match result {
            Ok(page) => {
                // A selection in the previous render is gone.
                if self.page_select.as_ref().is_some_and(|s| s.id == id) {
                    self.page_select = None;
                }
                let mut page = ReadyPage::new(page);
                if let Some(PageState::Ready(old)) = self.pages.get(&id) {
                    page.seen = old.seen;
                }
                self.pages.insert(id, PageState::Ready(page));
            }
            // Dropped while the message was off screen: forget the
            // attempt, so it is rendered again if it comes back.
            Err(e) if e == mail_render::CANCELLED => {
                self.pages.remove(&id);
            }
            Err(e) => {
                self.pages.insert(id, PageState::Failed(e));
            }
        }
        Task::none()
    }

    pub(super) fn on_page_strips(
        &mut self,
        id: MessageId,
        generation: u64,
        result: Result<mail_render::Strips, String>,
    ) -> Task<Message> {
        let Some(PageState::Ready(page)) = self.pages.get_mut(&id) else {
            return Task::none();
        };
        // Strips of an earlier render of this message.
        if page.generation != generation {
            return Task::none();
        }
        page.painting.clear();
        match result {
            Ok(strips) => page.add_strips(strips),
            // Off screen for now; painting resumes if it comes back.
            Err(e) if e == mail_render::CANCELLED => {}
            // The renderer let the page go: render it again.
            Err(e) if e == mail_render::EVICTED => page.again = Again::Wanted,
            // Painting crashed: rendering again would crash again.
            Err(e) => {
                tracing::warn!("painting the rest of a page failed: {e}");
                self.pages.insert(id, PageState::Failed(e));
            }
        }
        Task::none()
    }

    pub(super) fn on_trust_images(&mut self, who: String, domain: bool) -> Task<Message> {
        tracing::info!(domain, "remote images trusted for a sender");
        let list = if domain {
            &mut self.settings.trusted_image_domains
        } else {
            &mut self.settings.trusted_image_senders
        };
        if !list.contains(&who) {
            list.push(who);
        }
        self.settings.save();
        Task::none()
    }

    pub(super) fn on_open_in_tab(&mut self, id: MessageId) -> Task<Message> {
        if !self.tabs.iter().any(|t| t.0 == id) {
            // Keep the current message in its own tab.
            if let Some(current) = self.selected
                && !self.tabs.iter().any(|t| t.0 == current)
            {
                let subject = self.tab_subject(current);
                self.tabs.push((current, subject));
            }
            self.tabs.push((id, String::new()));
        }
        self.tabs_shown = true;
        self.picked.clear();
        cosmic::Application::update(self, Message::Open(id))
    }

    pub(super) fn on_step(&mut self, delta: i32) -> Task<Message> {
        let index = self
            .selected
            .and_then(|id| self.messages.iter().position(|m| m.id == id));
        let next = match index {
            Some(i) => i as i64 + i64::from(delta),
            None => 0,
        };
        if let Some(m) = usize::try_from(next)
            .ok()
            .and_then(|i| self.messages.get(i))
        {
            return cosmic::Application::update(self, Message::Open(m.id));
        }
        Task::none()
    }

    pub(super) fn on_respond_invite(
        &mut self,
        id: MessageId,
        status: mail_core::calendar::PartStat,
    ) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let Some(BodyState::Loaded(body, ..)) = self.bodies.get(&id) else {
            return Task::none();
        };
        let Some(invite) = &body.invite else {
            return Task::none();
        };
        let me = self
            .conversation
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| self.accounts.iter().find(|a| a.id == m.account_id))
            .map(|a| a.config.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| fl!("invite-someone"));
        use mail_core::calendar::PartStat;
        let title = invite.summary.clone();
        let (subject, text) = match status {
            PartStat::Accepted => (
                fl!("invite-subject-accepted", title = title.clone()),
                fl!("invite-text-accepted", name = me),
            ),
            PartStat::Tentative => (
                fl!("invite-subject-maybe", title = title.clone()),
                fl!("invite-text-maybe", name = me),
            ),
            _ => (
                fl!("invite-subject-declined", title = title.clone()),
                fl!("invite-text-declined", name = me),
            ),
        };
        self.invite_answers.insert(id, None);
        cosmic::task::future(async move {
            let result = service
                .respond_to_invite(id, status, subject, text)
                .await
                .map_err(|e| e.to_string());
            Message::InviteAnswered(id, status, result)
        })
    }

    pub(super) fn on_invite_answered(
        &mut self,
        id: MessageId,
        status: mail_core::calendar::PartStat,
        result: Result<bool, String>,
    ) -> Task<Message> {
        match result {
            Ok(in_calendar) => {
                self.invite_answers.insert(id, Some(status));
                let text = match (in_calendar, status) {
                    (false, _) => fl!("invite-answer-sent"),
                    (true, mail_core::calendar::PartStat::Declined) => {
                        fl!("invite-answer-sent-removed")
                    }
                    (true, _) => fl!("invite-answer-sent-calendar"),
                };
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(text))
                    .map(cosmic::Action::App);
            }
            Err(e) => {
                tracing::warn!("answering an invitation failed: {e}");
                self.invite_answers.remove(&id);
                self.notice = Some(e);
            }
        }
        Task::none()
    }

    pub(super) fn on_remove_cancelled(&mut self, id: MessageId) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        self.invite_answers.insert(id, None);
        cosmic::task::future(async move {
            let result = service
                .remove_cancelled_meeting(id)
                .await
                .map_err(|e| e.to_string());
            Message::CancelledRemoved(id, result)
        })
    }

    pub(super) fn on_cancelled_removed(
        &mut self,
        id: MessageId,
        result: Result<bool, String>,
    ) -> Task<Message> {
        match result {
            Ok(removed) => {
                self.invite_answers
                    .insert(id, Some(mail_core::calendar::PartStat::Declined));
                let text = if removed {
                    fl!("invite-removed")
                } else {
                    fl!("invite-not-in-calendar")
                };
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(text))
                    .map(cosmic::Action::App);
            }
            Err(e) => {
                tracing::warn!("removing a cancelled meeting failed: {e}");
                self.invite_answers.remove(&id);
                self.notice = Some(e);
            }
        }
        Task::none()
    }

    pub(super) fn on_unlocked(
        &mut self,
        id: MessageId,
        result: Result<mail_core::crypto::Unlocked, String>,
    ) -> Task<Message> {
        match result {
            Ok(opened) => {
                self.secure.insert(
                    id,
                    Secure::Opened {
                        encrypted: opened.encrypted,
                        signature: opened.signature,
                    },
                );
                // Shown from the opened body (kept in memory only).
                if opened.encrypted && self.bodies.contains_key(&id) {
                    let mut body = opened.body;
                    body.protection = None;
                    self.bodies.insert(id, BodyState::loaded(body));
                    self.pages.remove(&id);
                }
            }
            Err(e) => {
                tracing::warn!(message = id, "could not open a protected message: {e}");
                self.secure.insert(id, Secure::Failed(e));
            }
        }
        Task::none()
    }

    /// The messages of the conversation `head` shows in the list, in reply
    /// order, with how deep each sits.
    pub(super) fn thread_tree(&self, head: MessageId) -> Vec<(usize, MessageSummary)> {
        let Ok(service) = &self.service else {
            return Vec::new();
        };
        let convo = service.conversation(head).unwrap_or_default();
        let parents = service.reply_parents(&convo).unwrap_or_default();
        crate::pages::message_list::tree_order(&convo, &parents)
            .into_iter()
            .map(|(depth, i)| (depth, convo[i].clone()))
            .collect()
    }

    pub(super) fn on_open(&mut self, id: MessageId) -> Task<Message> {
        // Drafts open in the composer.
        let draft = self
            .messages
            .iter()
            .find(|m| m.id == id && self.roles.get(&m.folder_id) == Some(&FolderRole::Drafts))
            .cloned();
        if let (Some(summary), Ok(service)) = (draft, self.service.clone()) {
            return cosmic::task::future(async move {
                let body = service.body(summary.id).await.map_err(|e| e.to_string());
                Message::EditDraft(summary, body)
            });
        }
        // A message being written in the pane moves to a window of
        // its own (as typed), so the one clicked shows.
        if self.composer.is_some() && self.composer_window.is_none() {
            self.composer_docked = false;
            self.composer_popped = true;
        }
        let previous = self.selected.replace(id);
        if previous != Some(id) {
            self.show_all_messages = false;
        }
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let before: HashSet<MessageId> = self.conversation.iter().map(|m| m.id).collect();
        self.conversation = service.conversation(id).unwrap_or_default();
        self.tree_focus = None;
        // Rendered pages are kept for this and the previous
        // conversation (going back is instant), not every one seen.
        let now: HashSet<MessageId> = self.conversation.iter().map(|m| m.id).collect();
        self.pages
            .retain(|m, _| before.contains(m) || now.contains(m) || *m == id);
        for (m, page) in &mut self.pages {
            if let PageState::Ready(page) = page
                && !now.contains(m)
            {
                page.leave();
            }
        }
        if self.conversation.is_empty()
            && let Some(head) = self.messages.iter().find(|m| m.id == id)
        {
            self.conversation.push(head.clone());
        }
        self.note_tab(previous, id);
        self.bodies.clear();
        // The newest message and anything unread start expanded.
        self.expanded = self
            .conversation
            .iter()
            .filter(|m| m.unread)
            .map(|m| m.id)
            .collect();
        if let Some(last) = self.conversation.last() {
            self.expanded.insert(last.id);
        }
        // Chat view shows bubbles; full messages only on request.
        if self.settings.chat_view {
            self.expanded.clear();
        }
        // Expanded messages load one by one; the rest in one batch so
        // collapsed ones get a preview.
        let open: Vec<MessageId> = self.expanded.iter().copied().collect();
        let mut tasks: Vec<Task<Message>> = open.into_iter().map(|m| self.load_body(m)).collect();
        let rest: Vec<MessageId> = self
            .conversation
            .iter()
            .rev()
            .filter(|m| !self.expanded.contains(&m.id))
            .take(CONVERSATION_PRELOAD)
            .map(|m| m.id)
            .collect();
        if !rest.is_empty() {
            let service = service.clone();
            tasks.push(cosmic::task::future(async move {
                Message::BodiesLoaded(service.load_bodies(&rest).await)
            }));
        }
        let unread: Vec<MessageId> = self
            .conversation
            .iter()
            .filter(|m| m.unread)
            .map(|m| m.id)
            .collect();
        for m in unread {
            tasks.push(self.set_unread(m, false));
        }
        if let Some(head) = self.messages.iter_mut().find(|m| m.id == id) {
            head.unread = false;
        }
        Task::batch(tasks)
    }

    pub(super) fn on_body_loaded(
        &mut self,
        id: MessageId,
        result: Result<MessageBody, String>,
    ) -> Task<Message> {
        if self.conversation.iter().any(|m| m.id == id) {
            self.bodies.insert(
                id,
                match result {
                    Ok(body) => BodyState::loaded(body),
                    Err(e) => {
                        tracing::warn!(message = id, "could not load message: {e}");
                        BodyState::Failed(e)
                    }
                },
            );
        }
        Task::none()
    }
}

/// Text selected in a rendered message: from where a drag started to where
/// the pointer went (CSS pixels of render `generation`).
pub(super) struct PageSelect {
    pub(super) id: MessageId,
    pub(super) generation: u64,
    pub(super) anchor: (f32, f32),
    pub(super) focus: (f32, f32),
    /// Whole words after a double click, paragraphs after a triple one.
    pub(super) unit: mail_render::Unit,
    /// The button is still down.
    pub(super) dragging: bool,
    /// A selection is with the renderer; `stale` when the pointer moved
    /// since, so the latest is asked for when it is done.
    pub(super) busy: bool,
    pub(super) stale: bool,
    pub(super) text: Option<String>,
}

impl App {
    /// A pointer position over message `id`'s rendered page, in its CSS
    /// pixels, and the render's generation.
    pub(super) fn page_css(
        &self,
        id: MessageId,
        point: cosmic::iced::Point,
    ) -> Option<((f32, f32), u64)> {
        match self.pages.get(&id) {
            Some(PageState::Ready(page)) if !self.simple_view.contains(&id) => {
                let factor = page.css_width
                    / page.display_width(self.sheet_width(), self.fit_width.contains(&id));
                Some(((point.x * factor, point.y * factor), page.generation))
            }
            _ => None,
        }
    }

    /// Asks the renderer whether the pointer is on a link, for the cursor,
    /// unless an answer is on its way (the latest position is asked about
    /// when it arrives).
    pub(super) fn probe_link(&mut self) -> Task<Message> {
        if self.link_probe.0 {
            self.link_probe.1 = true;
            return Task::none();
        }
        let Some((id, point)) = self.hover else {
            return Task::none();
        };
        let Some(((x, y), _)) = self.page_css(id, point) else {
            self.on_link = None;
            return Task::none();
        };
        self.link_probe.0 = true;
        let renderer = self.renderer.clone();
        cosmic::task::future(async move {
            let on_link = renderer.link_at(id as u64, x, y).await.is_some();
            Message::HoverLink(id, on_link)
        })
    }

    /// Asks the renderer for the current selection, unless one is on its
    /// way (the latest is asked for when it arrives).
    pub(super) fn request_selection(&mut self) -> Task<Message> {
        let Some(select) = &mut self.page_select else {
            return Task::none();
        };
        if select.busy {
            select.stale = true;
            return Task::none();
        }
        select.busy = true;
        select.stale = false;
        let strips = painted_strips(&self.pages, select.id);
        let (id, generation) = (select.id, select.generation);
        let (span, unit) = ((select.anchor, select.focus), select.unit);
        let renderer = self.renderer.clone();
        cosmic::task::future(async move {
            Message::PageSelected(
                id,
                generation,
                renderer
                    .select(id as u64, generation, Some(span), unit, strips)
                    .await,
            )
        })
    }

    /// Lets go of selected text, painting its highlight away.
    pub(super) fn clear_selection(&mut self) -> Task<Message> {
        let Some(select) = self.page_select.take() else {
            return Task::none();
        };
        let strips = painted_strips(&self.pages, select.id);
        let renderer = self.renderer.clone();
        cosmic::task::future(async move {
            Message::PageSelected(
                select.id,
                select.generation,
                renderer
                    .select(
                        select.id as u64,
                        select.generation,
                        None,
                        Default::default(),
                        strips,
                    )
                    .await,
            )
        })
    }
}

/// The strips of message `id`'s page to repaint when its selection changes.
fn painted_strips(pages: &HashMap<MessageId, PageState>, id: MessageId) -> Vec<usize> {
    match pages.get(&id) {
        Some(PageState::Ready(page)) => page.painted(),
        _ => Vec::new(),
    }
}

/// Writes an opened attachment where only you can read it: its folders
/// are made private (0700) and the file 0600, so other users cannot list
/// or read your attachments, even when they land under `/tmp`.
pub(super) fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // Folders made before, with looser rights, are tightened too: the
    // message's own and `attachments` above it.
    for folder in [Some(dir), dir.parent()].into_iter().flatten() {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(data)
}

/// Asks where to save `data` (suggesting `name`) and writes it there;
/// cancelling is not an error.
pub(super) async fn save_as(name: String, data: Vec<u8>) -> Result<(), String> {
    let response = match cosmic::dialog::file_chooser::save::Dialog::new()
        .title(fl!("save-as"))
        .file_name(name)
        .save_file()
        .await
    {
        Ok(r) => r,
        Err(cosmic::dialog::file_chooser::Error::Cancelled) => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let Some(path) = response.url().and_then(|u| u.to_file_path().ok()) else {
        return Ok(());
    };
    tokio::fs::write(&path, &data)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod private_files {
    use std::os::unix::fs::PermissionsExt;

    #[test]
    pub(super) fn opened_attachments_only_you_can_read() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("attachments");
        // A folder left from before, readable by anyone.
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = root.join("42").join("report.pdf");
        super::write_private(&path, b"%PDF").unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(std::fs::read(&path).unwrap(), b"%PDF");
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(&root), 0o700, "an older, looser folder is tightened");
        // Opening it again overwrites it.
        super::write_private(&path, b"%PDF-2").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"%PDF-2");
    }
}
