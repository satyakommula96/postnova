// SPDX-License-Identifier: GPL-3.0-only

//! COSMIC panel applet: Postnova's icon with the inboxes' unread count.
//! Clicking it shows the newest unread messages (click one to read it),
//! the coming events of today and tomorrow (click one to see its day in the
//! calendar), and New message, Check for new mail, Open Postnova and Quit
//! Postnova (which stops its background checks too).
//!
//! The mail comes from Postnova's database (read-only), the events from
//! the `upcoming.json` the app saves beside it each time it reads them;
//! both are read at start, every half minute and when the popup opens. The
//! count also follows the app at once through the launcher badge signal it
//! sends (`com.canonical.Unity.LauncherEntry`). Actions start
//! `cosmic-ext-postnova` with an option, which a running app receives (it
//! is a single-instance app).
//!
//! On Wayland an app comes to the front only with an activation token from
//! what was clicked. The applet asks the compositor for one, over the
//! connection the panel gives applets with `X-HostWaylandDisplay` in their
//! desktop entry, and hands it to Postnova.

use std::time::Duration;

use cosmic::Element;
use cosmic::app::{Core, Task};
use cosmic::applet::token::subscription::{
    TokenRequest, TokenUpdate, activation_token_subscription,
};
use cosmic::cctk::sctk::reexports::calloop;
use cosmic::iced::window::Id;
use cosmic::iced::{Alignment, Length, Rectangle, Subscription};
use cosmic::surface::action::{app_popup, destroy_popup};
use cosmic::widget;
use futures::StreamExt;

const APP_ID: &str = "io.github.satyakommula96.Postnova.Applet";
const MAIL_ID: &str = "io.github.satyakommula96.Postnova";
/// Where the panel puts its connection to the compositor.
const HOST_SOCKET: &str = "X_PRIVILEGED_WAYLAND_SOCKET";
const REFRESH: Duration = Duration::from_secs(30);
/// Unread messages listed in the popup.
const RECENT: usize = 5;
/// Coming events listed in the popup.
const EVENTS: usize = 4;
/// Postnova's own symbolic icon (an envelope): the icon theme's mail
/// status icons are plain circles in COSMIC's theme.
const ICON: &[u8] = include_bytes!(
    "../../../resources/icons/hicolor/symbolic/apps/io.github.satyakommula96.Postnova-symbolic.svg"
);

/// How the toolkit draws, when the environment says.
const BACKEND: &str = "ICED_BACKEND";
/// Drawn by the processor: an icon and a small popup need no graphics
/// card, and its drivers took some 75 MB, all day.
const SOFTWARE: &str = "tiny-skia";
/// Set when the applet chose [`SOFTWARE`] itself, for itself only.
static CHOSE_BACKEND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn main() -> cosmic::iced::Result {
    if std::env::var_os(BACKEND).is_none() {
        // SAFETY: nothing else runs yet that could read the environment.
        unsafe { std::env::set_var(BACKEND, SOFTWARE) };
        CHOSE_BACKEND.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    cosmic::applet::run::<Applet>(())
}

/// An unread message, for the popup.
#[derive(Debug, Clone, PartialEq)]
struct Unread {
    id: i64,
    from: String,
    subject: String,
    date: chrono::DateTime<chrono::Local>,
}

/// What the database says.
#[derive(Debug, Clone, Default, PartialEq)]
struct Mail {
    count: u32,
    recent: Vec<Unread>,
}

/// A coming event, as the app saved it.
#[derive(Debug, Clone, PartialEq)]
struct Coming {
    title: String,
    start: chrono::DateTime<chrono::Local>,
    end: chrono::DateTime<chrono::Local>,
    all_day: bool,
    /// The day it starts on (YYYY-MM-DD), to open the calendar there.
    day: String,
}

struct Applet {
    core: Core,
    mail: Mail,
    events: Vec<Coming>,
    popup: Option<Id>,
    /// Whether Postnova is running (it owns its name on the session bus).
    /// When it is not, no mail is checked and the count may be old.
    running: bool,
    /// Asks the compositor for activation tokens; `None` when the panel
    /// gave no connection for it.
    tokens: Option<calloop::channel::Sender<TokenRequest>>,
}

#[derive(Debug, Clone)]
enum Message {
    /// Read the database again.
    Refresh,
    /// The count Postnova just announced.
    Count(u32),
    /// Postnova started or stopped.
    Running(bool),
    Surface(cosmic::surface::Action<Message>),
    PopupClosed(Id),
    /// Run `cosmic-ext-postnova` with these options, closing the popup.
    Launch(Vec<String>),
    /// An activation token, for the options it was asked with.
    Token(TokenUpdate),
}

impl cosmic::Application for Applet {
    type Executor = cosmic::SingleThreadExecutor;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, _flags: ()) -> (Self, Task<Message>) {
        let mail = read_mail().unwrap_or_default();
        (
            Self {
                core,
                mail,
                events: read_events(),
                popup: None,
                // Until the bus says otherwise.
                running: true,
                tokens: None,
            },
            Task::none(),
        )
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Refresh => {
                if let Some(mail) = read_mail() {
                    self.mail = mail;
                }
                self.events = read_events();
            }
            Message::Count(n) => {
                tracing::debug!(n, "Postnova announced its unread count");
                // The list catches up when it is next read.
                if n != self.mail.count {
                    self.mail.count = n;
                    if let Some(mail) = read_mail() {
                        self.mail = mail;
                    }
                }
            }
            Message::Running(running) => {
                tracing::debug!(running, "Postnova running");
                self.running = running;
            }
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
            Message::PopupClosed(id) => {
                if self.popup == Some(id) {
                    self.popup = None;
                }
            }
            Message::Launch(args) => {
                self.launch_in_front(&args);
                if let Some(id) = self.popup.take() {
                    return self.update(Message::Surface(destroy_popup(id)));
                }
            }
            Message::Token(TokenUpdate::Init(tokens)) => self.tokens = Some(tokens),
            Message::Token(TokenUpdate::Finished) => self.tokens = None,
            Message::Token(TokenUpdate::ActivationToken { token, exec }) => {
                match serde_json::from_str::<Vec<String>>(&exec) {
                    Ok(args) => launch(&args, token.as_deref()),
                    Err(e) => tracing::warn!("unreadable launch request: {e}"),
                }
            }
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let applet = &self.core.applet;
        let (size, _) = applet.suggested_size(true);
        let (h_pad, v_pad) = applet.suggested_padding(true);
        let mut icon = widget::icon::from_svg_bytes(ICON);
        icon.symbolic = true;
        let mut glyph = widget::icon(icon).size(size);
        // Unread mail: the icon takes the accent colour, seen at a glance.
        if self.mail.count > 0 {
            glyph = glyph.class(cosmic::theme::Svg::Custom(std::rc::Rc::new(
                |theme: &cosmic::Theme| cosmic::iced::widget::svg::Style {
                    color: Some(theme.cosmic().accent_color().into()),
                },
            )));
        }
        let mut content = widget::row::with_capacity(2)
            .spacing(4)
            .align_y(Alignment::Center)
            .push(glyph);
        if self.mail.count > 0 {
            content = content.push(applet.text(count_label(self.mail.count)));
        }
        let popup = self.popup;
        let button = widget::button::custom(content)
            .padding([v_pad, h_pad])
            .class(cosmic::theme::Button::AppletIcon)
            .on_press_with_rectangle(move |offset, bounds| match popup {
                Some(id) => Message::Surface(destroy_popup(id)),
                None => Message::Surface(app_popup::<Applet>(
                    |_| Default::default(),
                    move |state: &mut Applet| {
                        // Fresh mail and events when the popup opens.
                        if let Some(mail) = read_mail() {
                            state.mail = mail;
                        }
                        state.events = read_events();
                        let id = Id::unique();
                        state.popup = Some(id);
                        let mut settings = state.core.applet.get_popup_settings(
                            state
                                .core
                                .main_window_id()
                                .expect("the panel button's window"),
                            id,
                            None,
                            None,
                            None,
                        );
                        settings.positioner.anchor_rect = Rectangle {
                            x: (bounds.x - offset.x) as i32,
                            y: (bounds.y - offset.y) as i32,
                            width: bounds.width as i32,
                            height: bounds.height as i32,
                        };
                        settings
                    },
                    Some(Box::new(|state: &Applet| {
                        Element::from(state.core.applet.popup_container(state.popup_view()))
                            .map(cosmic::Action::App)
                    })),
                )),
            });
        let mut tip = if self.mail.count == 0 {
            "Postnova".to_owned()
        } else {
            format!("Postnova: {} unread", self.mail.count)
        };
        if !self.running {
            tip.push_str(" (not running)");
        }
        // The panel's window follows the button: kept at the icon's size,
        // it cut off the icon's right edge and the unread count.
        applet
            .autosize_window(applet.applet_tooltip(
                button,
                tip,
                self.popup.is_some(),
                Message::Surface,
                None,
            ))
            .into()
    }

    fn view_window(&self, _id: Id) -> Element<'_, Message> {
        // Popups are drawn by their own view (see `view`).
        widget::space::horizontal().into()
    }

    fn subscription(&self) -> Subscription<Message> {
        // Without the panel's connection (an older desktop entry) there is
        // no compositor to ask.
        let tokens = if std::env::var_os(HOST_SOCKET).is_some() {
            activation_token_subscription(0).map(Message::Token)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            tokens,
            cosmic::iced::time::every(REFRESH).map(|_| Message::Refresh),
            Subscription::run(|| announced_counts().map(Message::Count)),
            Subscription::run(|| running_changes().map(Message::Running)),
        ])
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

impl Applet {
    /// Starts Postnova with `args`, with a token to come to the front when
    /// they show its window.
    fn launch_in_front(&self, args: &[String]) {
        if shows_window(args)
            && let Some(tokens) = &self.tokens
            && let Ok(exec) = serde_json::to_string(args)
            && tokens
                .send(TokenRequest {
                    app_id: MAIL_ID.to_owned(),
                    exec,
                })
                .is_ok()
        {
            // Launched when the token comes (see `Message::Token`).
            return;
        }
        launch(args, None);
    }

    /// The popup: newest unread messages, then actions.
    fn popup_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let launch =
            |args: &[&str]| Message::Launch(args.iter().map(|a| (*a).to_owned()).collect());
        let menu_item = |icon: &'static str, label: &'static str, message: Message| {
            widget::button::custom(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .align_y(Alignment::Center)
                    .push(widget::icon::from_name(icon).size(16))
                    .push(widget::text::body(label)),
            )
            .class(cosmic::theme::Button::MenuItem)
            .padding([spacing.space_xxs, spacing.space_s])
            .width(Length::Fill)
            .on_press(message)
        };
        let heading = match self.mail.count {
            0 => "No unread mail".to_owned(),
            1 => "1 unread message".to_owned(),
            n => format!("{n} unread messages"),
        };
        let mut column = widget::column::with_capacity(RECENT + EVENTS + 8)
            .spacing(spacing.space_xxxs)
            .padding([spacing.space_xs, 0])
            .width(Length::Fixed(340.0))
            .push(
                widget::container(widget::text::heading(heading))
                    .padding([spacing.space_xxs, spacing.space_s]),
            );
        if !self.running {
            column = column.push(
                widget::container(widget::text::caption(
                    "Postnova is not running, so new mail is not being checked.",
                ))
                .padding([0, spacing.space_s, spacing.space_xxs, spacing.space_s]),
            );
        }
        for m in &self.mail.recent {
            column = column.push(
                widget::button::custom(
                    widget::column::with_capacity(2)
                        .push(
                            widget::row::with_capacity(2)
                                .spacing(spacing.space_xs)
                                .push(
                                    widget::text::body(m.from.clone())
                                        .font(cosmic::font::semibold())
                                        .wrapping(cosmic::iced::widget::text::Wrapping::None)
                                        .width(Length::Fill),
                                )
                                .push(widget::text::caption(when(m.date))),
                        )
                        .push(
                            widget::text::caption(m.subject.clone())
                                .wrapping(cosmic::iced::widget::text::Wrapping::None),
                        ),
                )
                .class(cosmic::theme::Button::MenuItem)
                .padding([spacing.space_xxs, spacing.space_s])
                .width(Length::Fill)
                .on_press(launch(&["--open", &m.id.to_string()])),
            );
        }
        if self.mail.count as usize > self.mail.recent.len() && !self.mail.recent.is_empty() {
            let more = self.mail.count as usize - self.mail.recent.len();
            column = column.push(
                widget::container(widget::text::caption(format!("and {more} more")))
                    .padding([0, spacing.space_s]),
            );
        }
        let now = chrono::Local::now();
        let (coming, unlisted) = listed(&self.events, now);
        if !coming.is_empty() {
            column = column.push(widget::divider::horizontal::light()).push(
                widget::container(widget::text::heading("Coming up"))
                    .padding([spacing.space_xxs, spacing.space_s]),
            );
        }
        for event in coming {
            column = column.push(
                widget::button::custom(
                    widget::row::with_capacity(2)
                        .spacing(spacing.space_s)
                        .align_y(Alignment::Center)
                        .push(
                            widget::text::caption(event_time(event, now))
                                .width(Length::Fixed(96.0))
                                .wrapping(cosmic::iced::widget::text::Wrapping::None),
                        )
                        .push(
                            widget::text::body(event.title.clone())
                                .wrapping(cosmic::iced::widget::text::Wrapping::None)
                                .width(Length::Fill),
                        ),
                )
                .class(cosmic::theme::Button::MenuItem)
                .padding([spacing.space_xxs, spacing.space_s])
                .width(Length::Fill)
                .on_press(launch(&["--calendar", &event.day])),
            );
        }
        if unlisted > 0 {
            column = column.push(
                widget::container(widget::text::caption(format!("and {unlisted} more")))
                    .padding([0, spacing.space_s]),
            );
        }
        column
            .push(widget::divider::horizontal::light())
            .push(menu_item(
                "mail-message-new-symbolic",
                "New message",
                launch(&["--compose"]),
            ))
            .push(menu_item(
                "view-refresh-symbolic",
                "Check for new mail",
                launch(&["--refresh"]),
            ))
            .push(menu_item(
                "mail-folder-inbox-symbolic",
                "Open Postnova",
                launch(&[]),
            ))
            .push_maybe(self.running.then(widget::divider::horizontal::light))
            .push_maybe(self.running.then(|| {
                menu_item(
                    "application-exit-symbolic",
                    "Quit Postnova",
                    launch(&["--quit"]),
                )
            }))
            .into()
    }
}

/// The events to list, soonest first, and how many are left out. Those at
/// a time come before whole days: a few people's days off would otherwise
/// take all the room, and hide the meeting tonight.
fn listed(events: &[Coming], now: chrono::DateTime<chrono::Local>) -> (Vec<&Coming>, usize) {
    let mut coming: Vec<&Coming> = events.iter().filter(|e| e.end > now).collect();
    let left_out = coming.len().saturating_sub(EVENTS);
    coming.sort_by_key(|e| (e.all_day, e.start));
    coming.truncate(EVENTS);
    coming.sort_by_key(|e| e.start);
    (coming, left_out)
}

/// "3", or "99+" for many.
fn count_label(n: u32) -> String {
    if n > 99 {
        "99+".to_owned()
    } else {
        n.to_string()
    }
}

/// "14:05" today, else "Mon 3".
fn when(date: chrono::DateTime<chrono::Local>) -> String {
    if date.date_naive() == chrono::Local::now().date_naive() {
        date.format("%H:%M").to_string()
    } else {
        date.format("%a %-d").to_string()
    }
}

/// When an event is, shortly: "Now", "14:05", "Tomorrow 09:30", "All day"
/// or "Tomorrow".
fn event_time(event: &Coming, now: chrono::DateTime<chrono::Local>) -> String {
    let today = now.date_naive();
    let tomorrow = today.succ_opt().unwrap_or(today);
    let day = event.start.date_naive();
    if event.all_day {
        return match day {
            d if d <= today => "All day".to_owned(),
            d if d == tomorrow => "Tomorrow".to_owned(),
            d => d.format("%a %-d").to_string(),
        };
    }
    if event.start <= now {
        return "Now".to_owned();
    }
    let time = event.start.format("%H:%M");
    match day {
        d if d == today => time.to_string(),
        d if d == tomorrow => format!("Tomorrow {time}"),
        d => format!("{} {time}", d.format("%a")),
    }
}

/// Postnova's data folder. Before the app first starts as Postnova, its
/// cache is still in the old folder ("COSMIC Mail").
fn data_folder() -> Option<std::path::PathBuf> {
    let data = dirs::data_dir()?;
    [data.join("postnova"), data.join("cosmic-mail")]
        .into_iter()
        .find(|dir| dir.join("mail.sqlite3").exists())
}

/// The coming events the app saved, soonest first: none when it has not
/// saved any (no calendar, or an older version).
fn read_events() -> Vec<Coming> {
    let Some(text) = data_folder().and_then(|d| std::fs::read(d.join("upcoming.json")).ok()) else {
        return Vec::new();
    };
    events_in(&text)
}

fn events_in(json: &[u8]) -> Vec<Coming> {
    let value: serde_json::Value = serde_json::from_slice(json).unwrap_or_default();
    let local = |v: &serde_json::Value| {
        chrono::DateTime::from_timestamp(v.as_i64()?, 0).map(|t| t.with_timezone(&chrono::Local))
    };
    value["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Coming {
                title: e["title"].as_str()?.to_owned(),
                start: local(&e["start"])?,
                end: local(&e["end"])?,
                all_day: e["all_day"].as_bool().unwrap_or(false),
                day: e["day"].as_str()?.to_owned(),
            })
        })
        .collect()
}

/// Unread inbox mail from Postnova's database. `None` when it cannot be
/// read (not set up yet).
fn read_mail() -> Option<Mail> {
    let path = data_folder()?.join("mail.sqlite3");
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(Duration::from_secs(2)).ok()?;
    mail_in(&conn)
        .map_err(|e| tracing::debug!("could not read unread mail: {e}"))
        .ok()
}

fn mail_in(conn: &rusqlite::Connection) -> rusqlite::Result<Mail> {
    const INBOX_UNREAD: &str = "FROM messages m JOIN folders f ON f.id = m.folder_id
                                WHERE f.role = 'inbox' AND m.unread";
    let count: u32 =
        conn.query_row(&format!("SELECT COUNT(*) {INBOX_UNREAD}"), [], |r| r.get(0))?;
    let mut stmt = conn.prepare(&format!(
        "SELECT m.id, m.from_addr, m.subject, m.date {INBOX_UNREAD} ORDER BY m.date DESC LIMIT {RECENT}"
    ))?;
    let recent = stmt
        .query_map([], |r| {
            let from: String = r.get(1)?;
            let date: i64 = r.get(3)?;
            Ok(Unread {
                id: r.get(0)?,
                from: sender(&from),
                subject: r.get(2)?,
                date: chrono::DateTime::from_timestamp(date, 0)
                    .unwrap_or_default()
                    .with_timezone(&chrono::Local),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Mail { count, recent })
}

/// The name in a stored address (`{"name": …, "email": …}`), or its email.
fn sender(json: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    value["name"]
        .as_str()
        .filter(|n| !n.trim().is_empty())
        .or_else(|| value["email"].as_str())
        .unwrap_or_default()
        .to_owned()
}

/// Whether Postnova shows its window for `args`. Given a token, it comes to
/// the front whatever it was asked, so checking for mail goes without one.
fn shows_window(args: &[String]) -> bool {
    !args.iter().any(|a| a == "--refresh" || a == "--quit")
}

/// Starts `cosmic-ext-postnova` with `args`; it hands them to a running app,
/// with the activation `token` that lets it come to the front.
/// From an AppImage, the AppImage itself (`$APPIMAGE`) is Postnova.
fn launch(args: &[String], token: Option<&str>) {
    let chose = CHOSE_BACKEND.load(std::sync::atomic::Ordering::Relaxed);
    match postnova(args, token, chose).spawn() {
        // Reaped off the UI thread; the launch hands over and exits.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => tracing::warn!("could not start Postnova: {e}"),
    }
}

/// The command for [`launch`]. Without the applet's own way of drawing
/// (`chose_backend`): Postnova's window uses the graphics card.
fn postnova(args: &[String], token: Option<&str>, chose_backend: bool) -> std::process::Command {
    let program = std::env::var_os("APPIMAGE")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "cosmic-ext-postnova".into());
    let mut command = std::process::Command::new(program);
    command.args(args).env_remove(HOST_SOCKET);
    if let Some(token) = token {
        command
            .env("XDG_ACTIVATION_TOKEN", token)
            .env("DESKTOP_STARTUP_ID", token);
    }
    if chose_backend {
        command.env_remove(BACKEND);
    }
    command
}

/// Counts Postnova sends on the session bus as it changes.
fn announced_counts() -> impl futures::Stream<Item = u32> {
    futures::stream::once(async {
        match listen().await {
            Ok(stream) => stream,
            Err(e) => {
                tracing::info!("not following Postnova's count: {e}");
                futures::stream::empty().boxed()
            }
        }
    })
    .flatten()
}

/// Whether Postnova is running: now, then each time it starts or stops.
fn running_changes() -> impl futures::Stream<Item = bool> {
    futures::stream::once(async {
        match watch_running().await {
            Ok(stream) => stream,
            Err(e) => {
                tracing::info!("not following whether Postnova runs: {e}");
                futures::stream::empty().boxed()
            }
        }
    })
    .flatten()
}

async fn watch_running() -> zbus::Result<futures::stream::BoxStream<'static, bool>> {
    let connection = zbus::Connection::session().await?;
    let bus = zbus::fdo::DBusProxy::new(&connection).await?;
    let name = zbus::names::BusName::try_from(MAIL_ID)?;
    // Subscribe first, so a start between the two is not missed.
    let changes = bus
        .receive_name_owner_changed_with_args(&[(0, MAIL_ID)])
        .await?;
    let now = bus.name_has_owner(name).await?;
    Ok(futures::stream::once(async move { now })
        .chain(changes.filter_map(|signal| async move {
            let args = signal.args().ok()?;
            Some(args.new_owner().is_some())
        }))
        .boxed())
}

async fn listen() -> zbus::Result<futures::stream::BoxStream<'static, u32>> {
    let connection = zbus::Connection::session().await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("com.canonical.Unity.LauncherEntry")
        .member("Update")
        .build()?;
    let messages = zbus::MessageStream::for_match_rule(rule, &connection, None).await?;
    let app_uri = format!("application://{MAIL_ID}.desktop");
    Ok(messages
        .filter_map(move |message| {
            let app_uri = app_uri.clone();
            async move {
                let message = message.ok()?;
                let (uri, properties): (
                    String,
                    std::collections::HashMap<String, zbus::OwnedVariant>,
                ) = message.body().deserialize().ok()?;
                if uri != app_uri {
                    return None;
                }
                let count = properties.get("count")?;
                i64::try_from(count)
                    .ok()
                    .map(|n| n.clamp(0, u32::MAX.into()) as u32)
            }
        })
        .boxed())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_short() {
        assert_eq!(count_label(7), "7");
        assert_eq!(count_label(120), "99+");
    }

    #[test]
    fn postnova_does_not_draw_as_the_applet_does() {
        let removed = |chose| {
            postnova(&[], None, chose)
                .get_envs()
                .any(|(name, value)| name == BACKEND && value.is_none())
        };
        assert!(removed(true));
        assert!(!removed(false), "the user's own choice is passed on");
    }

    #[test]
    fn only_what_shows_the_window_brings_it_forward() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(shows_window(&args(&[])));
        assert!(shows_window(&args(&["--open", "7"])));
        assert!(shows_window(&args(&["--compose"])));
        assert!(!shows_window(&args(&["--refresh"])));
        assert!(!shows_window(&args(&["--quit"])));
    }

    #[test]
    fn reads_saved_events() {
        let json = br#"{"saved":1,"events":[
            {"title":"Standup","start":1765530000,"end":1765530900,"all_day":false,"day":"2025-12-12"},
            {"title":"Broken"}]}"#;
        let events = events_in(json);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "Standup");
        assert_eq!(events[0].day, "2025-12-12");
        assert!(events_in(b"not json").is_empty());
    }

    #[test]
    fn days_off_do_not_hide_a_meeting() {
        let now = chrono::Local::now();
        let event = |title: &str, start: i64, hours: i64, all_day| Coming {
            title: title.to_owned(),
            start: now + chrono::Duration::hours(start),
            end: now + chrono::Duration::hours(start + hours),
            all_day,
            day: String::new(),
        };
        let mut events: Vec<Coming> = ["A", "B", "C", "D"]
            .iter()
            .map(|who| event(who, -9, 24, true))
            .collect();
        events.push(event("Over", -2, 1, false));
        events.push(event("Town hall", 6, 1, false));
        let (coming, left_out) = listed(&events, now);
        let titles: Vec<&str> = coming.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["A", "B", "C", "Town hall"]);
        assert_eq!(left_out, 1);
    }

    #[test]
    fn event_times_are_short() {
        use chrono::TimeZone;
        let now = chrono::Local
            .with_ymd_and_hms(2026, 12, 14, 10, 0, 0)
            .unwrap();
        let at = |d: u32, h: u32, m: u32, all_day: bool| Coming {
            title: String::new(),
            start: chrono::Local
                .with_ymd_and_hms(2026, 12, d, h, m, 0)
                .unwrap(),
            end: chrono::Local
                .with_ymd_and_hms(2026, 12, d, h + 1, m, 0)
                .unwrap(),
            all_day,
            day: String::new(),
        };
        assert_eq!(event_time(&at(14, 9, 30, false), now), "Now");
        assert_eq!(event_time(&at(14, 14, 5, false), now), "14:05");
        assert_eq!(event_time(&at(15, 9, 30, false), now), "Tomorrow 09:30");
        assert_eq!(event_time(&at(14, 0, 0, true), now), "All day");
        assert_eq!(event_time(&at(15, 0, 0, true), now), "Tomorrow");
    }

    #[test]
    fn reads_unread_inbox_mail() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"CREATE TABLE folders (id INTEGER PRIMARY KEY, role TEXT);
               CREATE TABLE messages (id INTEGER PRIMARY KEY, folder_id INTEGER, from_addr TEXT,
                                      subject TEXT, date INTEGER, unread INTEGER);
               INSERT INTO folders VALUES (1, 'inbox'), (2, NULL);
               INSERT INTO messages VALUES
                 (10, 1, '{"name":"Ada Lovelace","email":"ada@x.org"}', 'Old', 100, 1),
                 (11, 1, '{"name":null,"email":"bob@y.org"}', 'New', 200, 1),
                 (12, 1, '{"name":"Read","email":"r@x.org"}', 'Seen', 300, 0),
                 (13, 2, '{"name":"Label","email":"l@x.org"}', 'Elsewhere', 400, 1);"#,
        )
        .unwrap();
        let mail = mail_in(&conn).unwrap();
        assert_eq!(mail.count, 2);
        let list: Vec<(i64, &str, &str)> = mail
            .recent
            .iter()
            .map(|m| (m.id, m.from.as_str(), m.subject.as_str()))
            .collect();
        assert_eq!(
            list,
            [(11, "bob@y.org", "New"), (10, "Ada Lovelace", "Old")]
        );
    }
}
