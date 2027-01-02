// SPDX-License-Identifier: GPL-3.0-only

//! The app as libcosmic runs it: start-up, the window's parts, subscriptions and updates.

use super::*;

impl cosmic::Application for App {
    // Multi-threaded: folder syncs run in parallel.
    type Executor = cosmic::executor::multi::Executor;
    type Flags = Flags;
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(mut core: Core, flags: Flags) -> (Self, Task<Message>) {
        // libcosmic's own navigation bar is not used; left on, it keeps
        // room for itself beside the bar of spaces.
        core.nav_bar_set_toggled(false);
        let service = MailService::open_default().map_err(|e| e.to_string());
        if let Err(e) = &service {
            tracing::error!("could not open mail database: {e}");
        }
        let mut app = App {
            core,
            service,
            accounts: Vec::new(),
            blocked: Vec::new(),
            rules: Vec::new(),
            rule_editor: None,
            rule_run: None,
            snoozed: 0,
            messages: Vec::new(),
            selected: None,
            conversation: Vec::new(),
            bodies: HashMap::new(),
            expanded: HashSet::new(),
            threads: HashMap::new(),
            tree_focus: None,
            syncing: HashMap::new(),
            form: None,
            notice: None,
            sync_errors: HashMap::new(),
            roles: HashMap::new(),
            confirm_remove: None,
            confirm_delete_folder: None,
            renaming: None,
            composer: None,
            settings: {
                let mut settings = Settings::load();
                // A width saved before the minimum was raised.
                settings.sidebar_width = settings
                    .sidebar_width
                    .clamp(super::SIDEBAR_RANGE.0, super::SIDEBAR_RANGE.1);
                settings
            },
            settings_open: false,
            toasts: widget::toaster::Toasts::new(Message::CloseToast),
            search: String::new(),
            search_gen: 0,
            active: Mailbox::Combined(FolderRole::Inbox),
            folders: HashMap::new(),
            starred: 0,
            collapsed: HashSet::new(),
            folder_filter: String::new(),
            folder_menu: None,
            hovered_folder: None,
            row_menus: Default::default(),
            drop_over: None,
            favourite_drag: None,
            selecting: false,
            show_sidebar: true,
            renderer: mail_render::Renderer::new(),
            pages: HashMap::new(),
            remote_allowed: HashSet::new(),
            simple_view: HashSet::new(),
            fit_width: HashSet::new(),
            show_quoted: HashSet::new(),
            previews: HashMap::new(),
            select_text: HashMap::new(),
            page_select: None,
            page_click: None,
            previews_requested: HashSet::new(),
            hover: None,
            on_link: None,
            link_probe: (false, false),
            press: None,
            subject_select: None,
            subject_press: None,
            subject_hover: cosmic::iced::Point::ORIGIN,
            window_width: 1280.0,
            display_scale: 1.0,
            resizing: None,
            recipients_open: HashSet::new(),
            render_width: 0,
            width_gen: 0,
            settling: false,
            my_addresses: Vec::new(),
            reader_measured: std::rc::Rc::new(std::cell::Cell::new(0.0)),
            list_filter: ListFilter::All,
            show_filters: false,
            server_searching: false,
            compose_gen: 0,
            key_check_pending: None,
            confirm_unsubscribe: None,
            signature_editor: cosmic::iced::widget::text_editor::Content::new(),
            signature_account: 0,
            account_labels: Vec::new(),
            alias_edits: HashMap::new(),
            logos: Default::default(),
            logos_requested: HashSet::new(),
            photos: Default::default(),
            photos_requested: HashSet::new(),
            tabs: Vec::new(),
            tabs_shown: false,
            move_menu: false,
            message_menu: None,
            source: None,
            show_all_messages: false,
            email_theme_labels: vec![
                fl!("email-theme-original"),
                fl!("email-theme-dark"),
                fl!("email-theme-match"),
            ],
            remote_images_labels: vec![
                fl!("remote-images-never"),
                fl!("remote-images-trusted"),
                fl!("remote-images-always"),
            ],
            spelling: Default::default(),
            mail_sound_labels: super::settings_page::mail_sound_choices()
                .into_iter()
                .map(|(_, label)| label)
                .collect(),
            reminder_sound_labels: super::settings_page::reminder_sound_choices()
                .into_iter()
                .map(|(_, label)| label)
                .collect(),
            pending: Vec::new(),
            pending_gen: 0,
            outbox: Vec::new(),
            quit_when_sent: false,
            picked: HashSet::new(),
            list_generation: 0,
            list_loading: false,
            pick_anchor: None,
            modifiers: cosmic::iced::keyboard::Modifiers::empty(),
            move_targets: HashMap::new(),
            dbus: None,
            badge: None,
            invite_answers: HashMap::new(),
            secure: HashMap::new(),
            queued: Vec::new(),
            pending_changes: 0,
            about: cosmic::widget::about::About::default()
                .name(fl!("app-title"))
                .icon(widget::icon::from_svg_bytes(include_bytes!(
                    "../../resources/icons/hicolor/scalable/apps/io.github.satyakommula96.Postnova.svg"
                )))
                .version(env!("CARGO_PKG_VERSION"))
                .comments(fl!("about-comments"))
                .license(env!("CARGO_PKG_LICENSE"))
                .license_url("https://www.gnu.org/licenses/gpl-3.0.html")
                .links([
                    (fl!("about-repository"), REPOSITORY.to_owned()),
                    (fl!("about-report-issue"), format!("{REPOSITORY}/issues")),
                    (fl!("about-releases"), format!("{REPOSITORY}/releases")),
                ]),
            settings_tab: settings_page::SettingsTab::default(),
            notify_folders_open: false,
            dark_override: HashMap::new(),
            backfill: None,
            quick_reply: String::new(),
            offline: HashSet::new(),
            retries: Default::default(),
            composer_window: None,
            composer_docked: false,
            composer_popped: false,
            drawer: None,
            section: Section::Mail,
            calendar: Default::default(),
            reminders: Default::default(),
            contacts: None,
            contacts_filter: String::new(),
            ahead: None,
            notified: VecDeque::new(),
        };
        app.reload();
        app.reload_outbox();
        tracing::info!(
            accounts = app.accounts.len(),
            hidden = flags.without_window(),
            "app ready"
        );
        let title = match app.core.main_window_id() {
            Some(id) => app.set_window_title(app.window_title(), id),
            None => Task::none(),
        };
        let sync = app.sync_all();
        // The folders shown or hidden, as they were left.
        app.show_sidebar = !app.settings.folders_collapsed;
        // "Download all older mail" became a choice per folder: those who
        // had it on keep every folder whole.
        if app.settings.full_history
            && let Ok(service) = &app.service
        {
            match service.keep_all_folders() {
                Ok(()) => {
                    app.settings.full_history = false;
                    app.settings.save();
                }
                Err(e) => tracing::warn!("could not carry over full history: {e}"),
            }
        }
        let watch = match app.service.clone() {
            Ok(service) => cosmic::task::future(async move {
                service.watch_all();
                service.run_outbox();
                Message::Done(Ok(()))
            }),
            Err(_) => Task::none(),
        };
        let mailto = match (&flags.mailto, flags.open, flags.calendar) {
            (Some(url), ..) => app.compose_mailto(url),
            (None, Some(id), _) => app.open_from_outside(id),
            _ if flags.compose => app.compose_new(),
            (.., Some(day)) => app.open_calendar_day(day),
            _ => Task::none(),
        };
        // `--quit` with nothing running: nothing to stop.
        if flags.quit {
            return (app, cosmic::iced::exit());
        }
        let tour = if crate::screenshots::dir().is_some() {
            cosmic::task::future(async {
                tokio::time::sleep(crate::screenshots::START).await;
                Message::Tour(0)
            })
        } else if crate::screenshots::record_dir().is_some() {
            Task::batch([
                cosmic::task::future(async {
                    tokio::time::sleep(crate::screenshots::START).await;
                    Message::Scene(0)
                }),
                cosmic::task::future(async {
                    tokio::time::sleep(crate::screenshots::START).await;
                    Message::Frame
                }),
            ])
        } else {
            Task::none()
        };
        (app, Task::batch([title, sync, watch, mailto, tour]))
    }

    /// ☰, in the corner above the bar of spaces when that has no names.
    fn header_start(&self) -> Vec<Element<'_, Message>> {
        if self.settings.rail_labels || !self.shows_rail() {
            return Vec::new();
        }
        vec![self.folders_button()]
    }

    /// Search, in the middle of the header bar.
    fn header_center(&self) -> Vec<Element<'_, Message>> {
        if self.accounts.is_empty() || self.section == Section::Calendar {
            return Vec::new();
        }
        let mut search = widget::text_input::search_input(fl!("search-placeholder"), &self.search)
            .id(search_id())
            .on_input(Message::Search)
            .width(Length::Fixed(420.0));
        if !self.search.is_empty() {
            search = search.on_clear(Message::Search(String::new()));
        }
        vec![search.into()]
    }

    fn dialog(&self) -> Option<Element<'_, Message>> {
        if let Some(id) = self.confirm_unsubscribe {
            let sender = self
                .conversation
                .iter()
                .find(|m| m.id == id)
                .map(|m| m.from.display().into_owned())
                .unwrap_or_default();
            return Some(
                widget::dialog()
                    .title(fl!("unsubscribe-title", sender = sender))
                    .body(fl!("unsubscribe-body"))
                    .primary_action(
                        widget::button::destructive(fl!("unsubscribe"))
                            .on_press(Message::Unsubscribe(id)),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                    )
                    .into(),
            );
        }
        if let Some((_, name)) = &self.renaming {
            let can = self.new_folder_name().is_some();
            return Some(
                widget::dialog()
                    .title(fl!("rename-folder-title"))
                    .control(
                        widget::text_input(fl!("rename-folder-name"), name)
                            .id(super::accounts::rename_id())
                            .on_input(Message::FolderNameInput)
                            .on_submit(|_| Message::RenameFolder),
                    )
                    .primary_action(
                        widget::button::suggested(fl!("rename"))
                            .on_press_maybe(can.then_some(Message::RenameFolder)),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                    )
                    .into(),
            );
        }
        if let Some(id) = self.confirm_delete_folder
            && let Some(folder) = self.folders.values().flatten().find(|f| f.id == id)
        {
            let gmail = self
                .accounts
                .iter()
                .find(|a| a.id == folder.account_id)
                .is_some_and(|a| a.config.imap.host.to_ascii_lowercase().contains("gmail"));
            let body = if gmail {
                fl!("delete-label-body")
            } else {
                fl!("delete-folder-body")
            };
            return Some(
                widget::dialog()
                    .title(fl!(
                        "delete-folder-title",
                        name = sidebar::folder_label(folder)
                    ))
                    .body(body)
                    .primary_action(
                        widget::button::destructive(fl!("delete"))
                            .on_press(Message::DeleteFolder(id)),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                    )
                    .into(),
            );
        }
        let Some(id) = self.confirm_remove else {
            return self.settings_dialog();
        };
        let email = self
            .accounts
            .iter()
            .find(|a| a.id == id)?
            .config
            .email
            .as_str();
        Some(
            widget::dialog()
                .title(fl!("remove-account-title"))
                .body(fl!("remove-account-body", email = email))
                .primary_action(
                    widget::button::destructive(fl!("remove")).on_press(Message::RemoveAccount(id)),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                )
                .into(),
        )
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            cosmic::iced::time::every(SYNC_INTERVAL).map(|_| Message::Refresh),
            cosmic::iced::time::every(Duration::from_secs(60)).map(|_| Message::SnoozeTick),
            cosmic::iced::time::every(Duration::from_secs(30))
                .map(|_| Message::Reminders(RemindMsg::Tick)),
            cosmic::iced::event::listen_with(|event, _, id| match event {
                cosmic::iced::Event::Window(cosmic::iced::window::Event::Resized(size)) => {
                    Some(Message::WindowResized(id, size.width))
                }
                cosmic::iced::Event::Window(cosmic::iced::window::Event::Opened {
                    size, ..
                }) => Some(Message::WindowOpened(id, size.width)),
                cosmic::iced::Event::Window(cosmic::iced::window::Event::Rescaled(scale)) => {
                    Some(Message::DisplayScale(id, scale))
                }
                _ => None,
            }),
            // Windows do not close by themselves (see main.rs): close them
            // here, then WindowClosed decides whether the app keeps running.
            cosmic::iced::event::listen_with(|event, _, id| match event {
                cosmic::iced::Event::Window(cosmic::iced::window::Event::CloseRequested) => {
                    Some(Message::CloseRequested(id))
                }
                _ => None,
            }),
        ];
        subs.push(cosmic::iced::event::listen_with(
            |event, status, _| match event {
                // Backspace also when a text input took it: in an empty
                // recipient input it removes the last recipient.
                cosmic::iced::Event::Keyboard(cosmic::iced::keyboard::Event::KeyPressed {
                    key:
                        cosmic::iced::keyboard::Key::Named(
                            cosmic::iced::keyboard::key::Named::Backspace,
                        ),
                    ..
                }) => Some(Message::Composer(composer::Msg::Backspace)),
                cosmic::iced::Event::Keyboard(cosmic::iced::keyboard::Event::KeyPressed {
                    key,
                    modifiers,
                    ..
                }) => shortcut_for(
                    &key,
                    modifiers,
                    status == cosmic::iced::event::Status::Captured,
                )
                .map(Message::Shortcut),
                cosmic::iced::Event::Keyboard(cosmic::iced::keyboard::Event::ModifiersChanged(
                    modifiers,
                )) => Some(Message::ModifiersChanged(modifiers)),

                _ => None,
            },
        ));
        // Following the pointer while an event is dragged.
        if self.calendar.drag.as_ref().is_some_and(|d| d.following()) {
            subs.push(cosmic::iced::event::listen_with(
                |event, _, _| match event {
                    cosmic::iced::Event::Mouse(cosmic::iced::mouse::Event::CursorMoved {
                        position,
                    }) => Some(Message::Calendar(CalMsg::DragMove(position.x, position.y))),
                    cosmic::iced::Event::Mouse(cosmic::iced::mouse::Event::ButtonReleased(
                        cosmic::iced::mouse::Button::Left,
                    )) => Some(Message::Calendar(CalMsg::DragEnd)),
                    _ => None,
                },
            ));
        }
        // And while a favourite folder is.
        if self.favourite_drag.is_some() {
            subs.push(cosmic::iced::event::listen_with(|event, _, _| {
                use cosmic::iced::{mouse, touch};
                let msg = match event {
                    cosmic::iced::Event::Mouse(mouse::Event::CursorMoved { position }) => {
                        FavouriteMsg::DragMove(position.y)
                    }
                    // A finger scrolls the folders instead.
                    cosmic::iced::Event::Mouse(mouse::Event::ButtonReleased(
                        mouse::Button::Left,
                    ))
                    | cosmic::iced::Event::Touch(
                        touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. },
                    ) => FavouriteMsg::DragEnd,
                    _ => return None,
                };
                Some(Message::Favourite(msg))
            }));
        }
        if self.resizing.is_some() {
            subs.push(cosmic::iced::event::listen_with(
                |event, _, _| match event {
                    cosmic::iced::Event::Mouse(cosmic::iced::mouse::Event::CursorMoved {
                        position,
                    }) => Some(Message::PointerMoved(position.x)),
                    cosmic::iced::Event::Mouse(cosmic::iced::mouse::Event::ButtonReleased(
                        cosmic::iced::mouse::Button::Left,
                    )) => Some(Message::EndResize),
                    _ => None,
                },
            ));
        }
        subs.push(Subscription::run(|| {
            futures::StreamExt::map(crate::resume::wakeups(), |()| Message::Resumed)
        }));
        // The network coming back: sync, reconnect push, send the outbox.
        subs.push(Subscription::run(|| {
            futures::StreamExt::map(crate::resume::network_up(), |()| Message::Resumed)
        }));
        if let Ok(service) = &self.service {
            subs.push(Subscription::run_with(Events(service.clone()), |events| {
                futures::stream::unfold(events.0.subscribe(), |mut rx| async move {
                    loop {
                        match rx.recv().await {
                            Ok(event) => return Some((Message::Core(event), rx)),
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                })
            }));
        }
        Subscription::batch(subs)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let started = std::time::Instant::now();
        // Only the kind of message is logged, never what it carries.
        let kind = slow_log_enabled().then(|| message_kind(&message));
        let task = self.update_inner(message);
        let handled = started.elapsed();
        // Render (or re-render) open HTML messages whose inputs changed.
        let render = self.render_missing();
        let previews = self.load_previews();
        let logos = Task::batch([self.load_logos(), self.load_photos()]);
        let badge = self.update_badge();
        let composer = self.sync_composer_window();
        let unlock = self.unlock_missing();
        let spelling = self.sync_spelling();
        let total = started.elapsed();
        if let Some(kind) = kind
            && total > SLOW_UI
        {
            tracing::warn!(
                message = kind,
                handled_ms = handled.as_millis() as u64,
                total_ms = total.as_millis() as u64,
                "slow update: the window could not respond meanwhile"
            );
        }
        Task::batch([
            task, render, previews, logos, badge, composer, unlock, spelling,
        ])
    }

    fn view_window(&self, id: cosmic::iced::window::Id) -> Element<'_, Message> {
        match &self.composer {
            Some(composer) if self.composer_window == Some(id) => {
                widget::container(composer.view().map(Message::Composer))
                    .class(cosmic::theme::Container::Background)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
            // A window closing after its message was sent or discarded.
            _ => widget::space::horizontal().into(),
        }
    }

    fn on_close_requested(&self, id: cosmic::iced::window::Id) -> Option<Message> {
        Some(Message::WindowClosed(id))
    }

    fn dbus_connection(&mut self, connection: zbus::Connection) -> Task<Message> {
        self.dbus = Some(connection);
        self.badge = None;
        self.update_badge()
    }

    fn dbus_activation(&mut self, message: cosmic::dbus_activation::Message) -> Task<Message> {
        use cosmic::dbus_activation::Details;
        match message.msg {
            // Another hidden start (login) while already running.
            Details::ActivateAction { action, .. } if action == HIDDEN_ACTION => Task::none(),
            Details::ActivateAction { action, args } if action == COMPOSE_ACTION => {
                match args.first() {
                    Some(url) => self.compose_mailto(url),
                    None => self.compose_new(),
                }
            }
            // `Args` are strings: the id is sent as one (see `Flags::args`).
            Details::ActivateAction { action, args } if action == OPEN_ACTION => {
                match args.first().and_then(|id| id.parse().ok()) {
                    Some(id) => self.open_from_outside(id),
                    None => self.show_window(),
                }
            }
            Details::ActivateAction { action, args } if action == CALENDAR_ACTION => {
                match args.first().and_then(|day| day.parse().ok()) {
                    Some(day) => self.open_calendar_day(day),
                    None => self.show_window(),
                }
            }
            Details::ActivateAction { action, .. } if action == REFRESH_ACTION => self.sync_all(),
            Details::ActivateAction { action, .. } if action == QUIT_ACTION => self.quit(),
            Details::Open { url } => {
                match url
                    .iter()
                    .find(|u| u.scheme().eq_ignore_ascii_case("mailto"))
                {
                    Some(url) => self.compose_mailto(url.as_str()),
                    None => self.show_window(),
                }
            }
            // Launched again: show the window.
            _ => self.show_window(),
        }
    }

    fn context_drawer(&self) -> ContextDrawer<'_, Message> {
        // Settings and the account form are dialogs.
        match self.drawer.filter(|_| self.core.show_context()) {
            Some(Drawer::Outbox) => {
                context_drawer(self.outbox_view(), Message::CloseDrawer).title(fl!("outbox"))
            }
            Some(Drawer::Contacts) => {
                context_drawer(self.contacts_view(), Message::CloseDrawer).title(fl!("contacts"))
            }
            Some(Drawer::Event) => {
                context_drawer(self.event_view(), Message::CloseDrawer).title(fl!("event"))
            }
            Some(Drawer::EventEdit) => {
                let editing = self
                    .calendar
                    .form
                    .as_ref()
                    .is_some_and(super::event_form::EventForm::editing);
                let title = if editing {
                    fl!("event-edit-title")
                } else {
                    fl!("event-new")
                };
                context_drawer(self.event_form_view(), Message::Calendar(CalMsg::CloseForm))
                    .title(title)
            }
            None => context_drawer_disabled(),
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let started = std::time::Instant::now();
        let view = self.main_view();
        let took = started.elapsed();
        if took > SLOW_UI && slow_log_enabled() {
            tracing::warn!(
                ms = took.as_millis() as u64,
                "slow view: building the window took long"
            );
        }
        view
    }

    fn on_escape(&mut self) -> Task<Message> {
        if self.form.is_some() {
            // Settings (if it was open) shows again.
            self.form = None;
        } else if self.renaming.take().is_some() {
            // The folder keeps its name.
        } else if self.settings_open {
            self.settings_open = false;
        } else if self.folder_menu.take().is_some() {
            // Back to the folders.
        } else if self.move_menu {
            self.move_menu = false;
        } else if self.message_menu.take().is_some() || self.source.take().is_some() {
            // Back to the conversation.
        } else if self.core.show_context() {
            self.drawer = None;
            self.core.set_show_context(false);
        } else if self.composer.as_ref().is_some_and(Composer::is_blank) {
            self.composer = None;
        } else {
            self.selected = None;
            self.clear_reader();
        }
        Task::none()
    }
}

/// Hashable handle so the event subscription is created once.
pub(super) struct Events(MailService);

impl Hash for Events {
    fn hash<H: Hasher>(&self, state: &mut H) {
        "mail-core-events".hash(state);
    }
}
