// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::time::Duration;

use cosmic::app::{Core, Task};
use cosmic::iced::{Alignment, Length, Subscription};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use cosmic::widget::{ContextDrawer, context_drawer, context_drawer_disabled};
use mail_core::MailService;
use mail_core::events::Event;
use mail_core::models::*;
use mail_core::service::Destination;

use crate::fl;
use crate::pages::add_account::{self, Form};
use crate::pages::composer::{self, Composer};
use crate::pages::html_view::{Again, PageState, ReadyPage};
use crate::pages::sidebar::{self, Mailbox};
use crate::pages::source_view::Source;
use crate::pages::{message_list, reader};
use crate::settings::Settings;
use mail_core::compose::ReplyKind;

pub const APP_ID: &str = "io.github.satyakommula96.Postnova";
const LIST_LIMIT: usize = 500;
const SYNC_INTERVAL: Duration = Duration::from_secs(5 * 60);
const LOOKUP_DEBOUNCE: Duration = Duration::from_millis(700);
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);
/// How far (in logical pixels) the pointer moves with the button down
/// before a click on a message becomes a drag that selects text.
const DRAG_DISTANCE: f32 = 6.0;
/// Work on the UI thread longer than this is logged: the window cannot
/// respond meanwhile.
const SLOW_UI: Duration = Duration::from_millis(50);

/// Slow updates are logged unless `POSTNOVA_SLOW_LOG=0`.
fn slow_log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("POSTNOVA_SLOW_LOG").map_or(true, |v| v != "0"))
}

/// Ends the process once Postnova's own work is done. Letting the windowing
/// and graphics libraries tear down could crash (a segfault after the
/// window closed); nothing of ours needs it: settings still being written
/// are waited for, the log is written straight to its file, and the
/// database is consistent without being closed.
fn exit_now() -> ! {
    crate::settings::Settings::flush();
    tracing::info!("Postnova quitting");
    std::process::exit(0)
}

/// Decodes `%XX` escapes (as in `mailto:` addresses).
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = text.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod percent_tests {
    #[test]
    fn mailto_addresses_are_decoded() {
        assert_eq!(
            super::percent_decode("j%2Edoe%40example.com"),
            "j.doe@example.com"
        );
        assert_eq!(
            super::percent_decode("plain@example.com"),
            "plain@example.com"
        );
        assert_eq!(super::percent_decode("odd%zz"), "odd%zz");
    }
}

/// A message's variant name, without the data it carries.
fn message_kind(message: &Message) -> String {
    let text = format!("{message:?}");
    let end = text.find(['(', ' ', '{']).unwrap_or(text.len());
    text[..end].to_owned()
}
/// Drafts save this long after typing stops.
const AUTOSAVE_AFTER: Duration = Duration::from_secs(10);
const SEARCH_LIMIT: usize = 300;
/// Bodies loaded when a conversation opens (newest first).
const CONVERSATION_PRELOAD: usize = 25;

pub enum BodyState {
    Loading,
    /// The body, its blocks for the simple view, and the blocks of just the
    /// new text when the message quotes earlier ones.
    Loaded(
        MessageBody,
        Vec<mail_core::document::Block>,
        Option<Vec<mail_core::document::Block>>,
    ),
    Failed(String),
}

impl BodyState {
    /// Parses the body for display (HTML when present, else plain text).
    fn loaded(body: MessageBody) -> Self {
        let blocks = match &body.html {
            Some(html) => mail_core::document::from_html(html),
            None => mail_core::document::from_plain(&body.text),
        };
        let reply_only = match &body.html {
            Some(html) => mail_core::document::strip_quoted_html(html)
                .map(|h| mail_core::document::from_html(&h)),
            None => mail_core::parse::reply_only(&body.text)
                .map(|reply| mail_core::document::from_plain(&reply)),
        };
        BodyState::Loaded(body, blocks, reply_only)
    }
}

/// What a deferred list action does when its undo window closes.
#[derive(Debug, Clone, Copy)]
enum PendingKind {
    Move(Destination),
    Delete,
    /// Mark all as read: shown read at once, flagged on the server after.
    MarkRead,
}

/// An archive/move/delete waiting out its undo window.
struct Pending {
    generation: u64,
    ids: Vec<MessageId>,
    kind: PendingKind,
}

/// How long Undo is offered before an action reaches the server.
const UNDO_WINDOW: Duration = Duration::from_secs(5);

/// A message sent from the composer, waiting out its undo window.
struct Outgoing {
    generation: u64,
    composer: Composer,
    /// Handed to the server; it can no longer be undone.
    sending: bool,
}

pub use calendar::{CalMsg, Section};
pub use favourites::FavouriteMsg;
pub use flags::Flags;
use flags::*;
use layout::*;
use reading::*;
pub use reminders::{RemindMsg, SNOOZE_MINUTES};
pub use rules::RuleMsg;
use sending::*;

mod accounts;
mod application;
mod calendar;
mod compose;
mod event_form;
mod favourites;
mod flags;
mod keys;
mod layout;
mod lifecycle;
mod list_actions;
mod mailbox;
mod offline;
mod panels;
mod reading;
mod reminders;
mod rendering;
mod rules;
mod sending;
mod settings_page;
mod spelling;
mod tabs;
mod update;
mod window;

pub use crate::shortcuts::Shortcut;
use crate::shortcuts::shortcut_for;

/// Narrows the message list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListFilter {
    #[default]
    All,
    Unread,
    Starred,
}

/// A draggable column divider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Splitter {
    /// Between the sidebar and the message list.
    Sidebar,
    /// Between the message list and the reader.
    List,
}

/// Width of a draggable divider, in logical pixels.
const SPLITTER: f32 = 7.0;
// Below 240 px an account's address and longer folder names no longer
// fit beside their icons.
const SIDEBAR_RANGE: (f32, f32) = (240.0, 440.0);
const LIST_MIN: f32 = 300.0;
/// Room always left for the reader while resizing.
const READER_MIN: f32 = 360.0;

/// The message that opens next with `j` / ↓, rendered while the current
/// one is read.
#[derive(Debug, Clone, Copy)]
struct Ahead {
    /// Newest message of the next conversation: the one shown expanded.
    id: MessageId,
    /// Conversation length (replies render without their quoted part).
    messages: usize,
    /// Its remote images load without asking.
    images: bool,
}

/// Where the source and issues live.
const REPOSITORY: &str = "https://github.com/satyakommula96/postnova";

/// The settings menu's entries, under the gear at the foot of the bar
/// of spaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Settings,
    Quit,
}

impl cosmic::widget::menu::action::MenuAction for MenuAction {
    type Message = Message;

    fn message(&self) -> Message {
        match self {
            Self::Settings => Message::OpenSettings,
            Self::Quit => Message::Quit,
        }
    }
}

/// A signed or encrypted message being checked, or the result.
#[derive(Debug, Clone)]
pub enum Secure {
    Opening,
    Opened {
        encrypted: bool,
        signature: Option<mail_core::crypto::SigStatus>,
    },
    Failed(String),
}

/// What a message's PDF is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfFor {
    /// Saved where the user chooses.
    Save,
    /// Opened in the document viewer, to print from there.
    Print,
}

/// What the side panel (context drawer) shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drawer {
    Outbox,
    Contacts,
    /// The calendar's chosen event.
    Event,
    /// Adding or changing an event.
    EventEdit,
}

/// When a snoozed conversation comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozeUntil {
    /// In three hours.
    LaterToday,
    /// Tomorrow at 8:00.
    Tomorrow,
    /// Next Monday at 8:00.
    NextWeek,
}

/// What the composer starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeKind {
    New,
    Reply(MessageId, ReplyKind),
    Forward(MessageId),
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The compositor asked to close a window (e.g. Super+Q).
    CloseRequested(cosmic::iced::window::Id),
    /// A window has closed.
    WindowClosed(cosmic::iced::window::Id),
    SetRunInBackground(bool),
    /// A retry while offline is due (its generation).
    RetrySync(u64),
    /// Retry now, from the offline bar.
    RetryNow,
    /// Typing in the chat view's reply bar.
    QuickReplyEdit(String),
    /// Send what is in the reply bar to everyone in the conversation.
    QuickReplySend,
    /// A settings tab was picked.
    SettingsTab(settings_page::SettingsTab),
    /// Show or hide the list of folders that can notify.
    ToggleNotifyFolders,
    /// Show one message dark or light (or back to the setting).
    ToggleMessageTheme(MessageId),
    /// A popup (right-click menu) asks libcosmic to show or hide itself.
    Surface(cosmic::surface::Action<Message>),
    /// Copy an email address to the clipboard.
    CopyAddress(String),
    /// Save the message as an .eml file, exactly as received.
    SaveEml(MessageId),
    /// Make a PDF of the message: to save, or to print.
    MakePdf(MessageId, PdfFor),
    /// Hide a conversation until a later time.
    Snooze(MessageId, SnoozeUntil),
    Unsnooze(MessageId),
    /// Once a minute: bring back snoozed messages that are due.
    SnoozeTick,
    /// Send this sender's mail to Junk, now and from now on.
    BlockSender(String),
    UnblockSender(String),
    /// Rules for new mail.
    Rule(rules::RuleMsg),
    /// The servers' filters have the blocked senders.
    FiltersSynced,
    SenderBlocked(String, Result<usize, String>),
    /// Write a new message to this address.
    ComposeTo(String),
    /// A signed or encrypted message was checked / opened.
    Unlocked(MessageId, Result<mail_core::crypto::Unlocked, String>),
    OpenOutbox,
    /// Shows the address books' contacts.
    OpenContacts,
    ContactsLoaded(Result<Vec<BookContact>, String>),
    /// What the contacts panel is narrowed to.
    ContactsFilter(String),
    /// Searches the mail for this address.
    ShowMailWith(String),
    /// Switches between the mail and the calendar.
    ShowSection(Section),
    SetWeekStartsSunday(bool),
    Calendar(CalMsg),
    Reminders(RemindMsg),
    SetMeetingReminders(bool),
    /// Takes the meeting cancelled in this message out of the calendar.
    RemoveCancelled(MessageId),
    CancelledRemoved(MessageId, Result<bool, String>),
    OutboxSendNow(i64),
    OutboxEdit(i64),
    OutboxCancel(i64),
    /// Answer the invitation in a message.
    RespondInvite(MessageId, mail_core::calendar::PartStat),
    /// An invitation was answered; `true` when the account's calendar
    /// changed too.
    InviteAnswered(
        MessageId,
        mail_core::calendar::PartStat,
        Result<bool, String>,
    ),
    /// The computer woke up from suspend.
    Resumed,
    SetNotifyFolder(FolderId, bool),
    SetStartAtLogin(bool),
    Core(Event),
    Refresh,
    Done(Result<(), String>),
    Open(MessageId),
    /// Show or hide one message of the open conversation.
    ToggleExpand(MessageId),
    /// Open or close a conversation's tree of replies in the list.
    ToggleThread(MessageId),
    /// Show one message of an open tree of replies.
    OpenInThread(MessageId),
    BodyLoaded(MessageId, Result<MessageBody, String>),
    BodiesLoaded(Vec<MessageBody>),
    SetUnread(MessageId, bool),
    SetFlagged(MessageId, bool),
    OpenAddAccount,
    /// The welcome screen's "Continue with …" buttons.
    OpenAddAccountWith(add_account::Choice),
    CloseDrawer,
    Form(add_account::Msg),
    /// Debounce finished for lookup generation `u64`.
    StartLookup(u64),
    /// Boxed: the settings found are large.
    Discovered(u64, Box<mail_core::autoconfig::Discovered>),
    SubmitAccount,
    AccountAdded(Result<Account, String>),
    EditAccount(AccountId),
    AccountUpdated(Result<Account, String>),
    DismissNotice,
    /// A new-mail notification was clicked: its account, folder and
    /// message (none for a summary of several).
    NotificationClicked(AccountId, FolderId, Option<MessageId>),
    /// Reply was picked on a new-mail notification.
    NotificationReply(AccountId, FolderId, MessageId),
    Move(MessageId, Destination),
    Delete(MessageId),
    SyncAccount(AccountId),
    AskRemoveAccount(AccountId),
    /// Ask before deleting a folder (a label, on Gmail), then delete it.
    AskDeleteFolder(mail_core::models::FolderId),
    /// Opens or closes a folder's menu, where it was asked for.
    ToggleFolderMenu(sidebar::Section, mail_core::models::FolderId),
    /// Closes that folder's menu, not one opened since.
    CloseFolderMenu(sidebar::Section, mail_core::models::FolderId),
    /// The pointer came over a folder, or left it.
    HoverFolder(sidebar::Section, mail_core::models::FolderId, bool),
    /// The pointer came over a message in the list, or pressed on it.
    PointAtRow(MessageId),
    /// A message's right-click menu opened, or closed.
    RowMenuOpen(Option<MessageId>),
    /// A conversation is dragged over a folder, or off it again.
    DragOverFolder(sidebar::Section, mail_core::models::FolderId, bool),
    /// And dropped on it.
    DroppedOnFolder(mail_core::models::FolderId, Vec<u8>),
    Favourite(FavouriteMsg),
    /// Sets or clears a folder's (or label's) colour.
    SetFolderColor(mail_core::models::FolderId, Option<[u8; 3]>),
    /// Sets how much of a folder is kept offline.
    SetFolderOffline(mail_core::models::FolderId, mail_core::models::Offline),
    DeleteFolder(mail_core::models::FolderId),
    /// Asks for a folder's (or label's) new name.
    AskRenameFolder(mail_core::models::FolderId),
    FolderNameInput(String),
    RenameFolder,
    /// The old name, and how it went.
    FolderRenamed(String, Result<(), String>),
    FolderDeleted(String, Result<(), String>),
    RemoveAccount(AccountId),
    CancelDialog,
    CloseSettings,
    /// Closes the account form (back to Settings, if it was open).
    CloseAccountForm,
    /// Settings, on the keyboard shortcuts tab.
    OpenHelp,
    OpenLink(String),
    Compose(ComposeKind),
    /// The same from one message of a conversation, not its newest.
    ComposeFrom(ComposeKind),
    Composer(composer::Msg),
    /// Screenshot tour: show step `usize` ([`crate::screenshots`]).
    Tour(usize),
    /// Screenshot tour: capture the window for step `usize`.
    TourShot(usize),
    TourSaved(usize, cosmic::iced::window::Screenshot),
    /// Recording: play scene `usize` ([`crate::screenshots::SCENES`]).
    Scene(usize),
    /// Recording: capture a frame, and one saved.
    Frame,
    FrameSaved(cosmic::iced::window::Screenshot),
    /// What the keyring says for the message being written.
    KeysChecked(composer::KeyCheck, (bool, String)),
    /// The result of sending the outbox message of this generation: its
    /// account, and whether it was kept for later (no connection).
    Sent(u64, Result<(AccountId, bool), String>),
    /// The undo window of an outbox message closed: send it.
    SendNow(u64),
    UndoSend(u64),
    CloseToast(widget::ToastId),
    OpenSettings,
    /// Quit the app, even when it would keep running in the background.
    Quit,
    SetNotifications(bool),
    SetNotificationSound(bool),
    /// A new-mail sound picked, by its place in the picker.
    SetMailSound(usize),
    /// A reminder sound picked, by its place in the picker.
    SetReminderSound(usize),
    Search(String),
    /// Debounce finished for search generation `u64`.
    RunSearch(u64),
    SearchServer,
    ServerSearchDone(Result<usize, String>),
    SelectMailbox(Mailbox),
    /// The list read for an opened mailbox (`App::load_messages`), with
    /// the request's number.
    ListLoaded(u64, Vec<MessageSummary>),
    ToggleAccount(AccountId),
    FolderFilter(String),
    ToggleSidebar,
    /// Open the previous (-1) or next (+1) conversation in the list.
    Step(i32),
    CloseReader,
    Shortcut(Shortcut),
    CopyCode(String),
    LoadImages(MessageId),
    ToggleSimpleView(MessageId),
    /// Show the message in the web browser, as safely as in the reader.
    OpenInBrowser(MessageId),
    ToggleActualSize(MessageId),
    ToggleQuoted(MessageId),
    ToggleSelectText(MessageId),
    SelectTextAction(MessageId, cosmic::iced::widget::text_editor::Action),
    CopyText(MessageId),
    AskUnsubscribe(MessageId),
    Unsubscribe(MessageId),
    Unsubscribed(Result<Option<String>, String>),
    Undo(u64),
    CommitPending(u64),
    /// A click in the message list (Ctrl/Shift pick several).
    ListClick(MessageId),
    ModifiersChanged(cosmic::iced::keyboard::Modifiers),
    ClearPicked,
    PickAll,
    /// Move picked conversations (`None` deletes them).
    BulkMove(Option<Destination>),
    BulkRead(bool),
    ToggleSelecting,
    MarkAllRead,
    MoveTo(MessageId, FolderId),
    OpenAttachment(MessageId, usize),
    /// Pick a key file and import it.
    ImportKey,
    /// Import the key attached to a message.
    ImportKeyAttachment(MessageId, usize),
    /// Key file name and contents to import (`None`: nothing picked).
    ImportKeyData(Option<Result<(String, Vec<u8>), String>>),
    KeyImported(Result<mail_core::crypto::Imported, String>),
    SaveAttachment(MessageId, usize),
    /// An attachment is being dragged out: write it to the path offered.
    DragAttachment(MessageId, usize, std::path::PathBuf),
    PreviewLoaded(MessageId, usize, crate::previews::Preview),
    /// Preview a PDF attachment's first page (asked for: see `previews`).
    PreviewPdf(MessageId, usize),
    PageHover(MessageId, cosmic::iced::Point),
    /// Left button down on a message body.
    PageClick(MessageId),
    /// Left button up on a message body: a click, unless it became a drag.
    PageRelease(MessageId),
    /// The renderer applied a selection to a page (render generation).
    PageSelected(MessageId, u64, Result<mail_render::Selection, String>),
    /// Copies the text selected in a rendered message.
    CopySelection,
    /// The pointer left a message body.
    PageLeave(MessageId),
    /// Whether the pointer over a page is on a link (for the cursor).
    HoverLink(MessageId, bool),
    /// Show a message as selectable text (a drag or a right click).
    SelectText(MessageId),
    /// Right click on a rendered page: copies the link under the pointer
    /// (just the address for an email link), else selects text.
    PageRightClick(MessageId),
    LinkToCopy(MessageId, Option<String>),
    /// Pointer over the subject, button down on it, and leaving it.
    SubjectHover(cosmic::iced::Point),
    SubjectPress(String),
    SubjectLeave,
    /// Show the subject as selectable text, or go back.
    SelectSubject(String),
    SubjectDone,
    SubjectAction(cosmic::iced::widget::text_editor::Action),
    PageRendered(
        MessageId,
        mail_render::Options,
        Result<mail_render::Page, String>,
    ),
    /// The part of a message's page on screen changed.
    PageSeen(MessageId, crate::pages::html_view::Seen),
    /// Strips of a long page, painted as it is scrolled, and the render
    /// generation ([`mail_render::Page::generation`]) they belong to.
    PageStrips(MessageId, u64, Result<mail_render::Strips, String>),
    /// A window's new width (only the main window's is used).
    WindowResized(cosmic::iced::window::Id, f32),
    /// A window's display scale (physical pixels per logical pixel), as the
    /// compositor sets it: asked for when the window opens, and told when it
    /// changes (another monitor, another scale in the settings).
    DisplayScale(cosmic::iced::window::Id, f32),
    /// A window opened: its display scale is asked for.
    WindowOpened(cosmic::iced::window::Id, f32),
    SetComposerWindow(bool),
    /// A spell-checking language picked, by its place in the picker.
    SetSpelling(usize),
    /// The dictionary read for this setting, if there is one.
    SpellingLoaded(String, Option<std::sync::Arc<crate::spelling::Checker>>),
    StartResize(Splitter),
    PointerMoved(f32),
    EndResize,
    ToggleRecipients(MessageId),
    /// The reader width stopped changing (debounce generation).
    SettleWidth(u64),
    SetCompactList(bool),
    SetRailLabels(bool),
    SetEmailTheme(usize),
    SetRemoteImages(usize),
    SetChatView(bool),
    SetConversationTree(bool),
    SetSenderLogos(bool),
    SetAttachmentPreviews(bool),
    OpenInTab(MessageId),
    ToggleMoveMenu,
    /// Opens the menu of a message in the conversation, or closes it.
    ShowMessageMenu(Option<MessageId>),
    /// Something was picked in it: closes it and does that.
    PickFromMenu(Box<Message>),
    /// Marks a message and those after it in the conversation unread, and
    /// closes the conversation.
    UnreadFromHere(MessageId),
    /// Shows a message exactly as it arrived.
    ShowSource(MessageId),
    SourceLoaded(MessageId, Result<Vec<u8>, String>),
    SourceAction(cosmic::iced::widget::text_editor::Action),
    CopySource,
    CloseSource,
    ShowAllMessages,
    CloseMoveMenu,
    CloseTab(MessageId),
    LogoLoaded(String, Option<Vec<u8>>),
    /// A contact photo, as square RGBA pixels, for an address.
    PhotoLoaded(String, Option<Vec<u8>>),
    SignatureAccount(usize),
    AliasesEdit(AccountId, String),
    SaveAliases(AccountId),
    SignatureEdit(cosmic::iced::widget::text_editor::Action),
    SaveSignature,
    /// A draft was saved: its id, the result, and whether asked for.
    DraftSaved(String, Result<(), String>, bool),
    /// Autosave timer for edit generation `u64`.
    AutoSave(u64),
    EditDraft(MessageSummary, Result<MessageBody, String>),
    FilesAttached(Result<Vec<mail_core::models::OutgoingAttachment>, String>),
    ToggleFilters,
    /// Always load remote images from this sender (or domain when `true`).
    TrustImages(String, bool),
    ForgetTrustedImages,
    SetFilter(ListFilter),
}

pub struct App {
    core: Core,
    service: Result<MailService, String>,
    accounts: Vec<Account>,
    /// Conversations snoozed and not yet back (for the sidebar).
    snoozed: u32,
    /// Blocked senders (addresses and `@domain`s), for the settings.
    blocked: Vec<String>,
    rules: Vec<mail_core::models::Rule>,
    rule_editor: Option<rules::RuleEditor>,
    /// A rule about to run on these messages, once the user says so.
    rule_run: Option<(mail_core::models::RuleId, Vec<MessageId>)>,
    messages: Vec<MessageSummary>,
    /// The conversation head selected in the list.
    selected: Option<MessageId>,
    /// Messages of the open conversation, oldest first.
    conversation: Vec<MessageSummary>,
    bodies: HashMap<MessageId, BodyState>,
    expanded: HashSet<MessageId>,
    /// Conversations opened into trees of replies in the message list.
    threads: crate::pages::message_list::Threads,
    /// A reply picked in such a tree: the reader shows it alone.
    tree_focus: Option<MessageId>,
    /// Syncs under way per account. A count, not a flag: a sync stopped
    /// for a new one may report after the new one has started.
    syncing: HashMap<AccountId, u32>,
    form: Option<Form>,
    notice: Option<String>,
    /// What `notice` said of accounts whose last sync failed, to take it
    /// away once one syncs again.
    sync_errors: HashMap<AccountId, String>,
    /// Folder roles, to offer the right actions (e.g. "Not junk").
    roles: HashMap<FolderId, FolderRole>,
    confirm_remove: Option<AccountId>,
    /// The folder waiting for "Delete folder?" to be answered.
    confirm_delete_folder: Option<mail_core::models::FolderId>,
    /// The folder being renamed, and the name typed for it.
    renaming: Option<(FolderId, String)>,
    composer: Option<Composer>,
    settings: Settings,
    settings_open: bool,
    toasts: widget::toaster::Toasts<Message>,
    search: String,
    search_gen: u64,
    /// What the message list shows.
    active: Mailbox,
    folders: HashMap<AccountId, Vec<Folder>>,
    starred: u32,
    collapsed: HashSet<AccountId>,
    folder_filter: String,
    /// The folder whose menu (colours, Delete) is open in the sidebar.
    folder_menu: Option<(sidebar::Section, FolderId)>,
    /// The folder under the pointer, which shows its "⋮".
    hovered_folder: Option<(sidebar::Section, FolderId)>,
    /// The messages in the list that have a right-click menu ready.
    row_menus: crate::pages::message_list::RowMenus,
    /// The folder a conversation is being dragged over.
    drop_over: Option<(sidebar::Section, FolderId)>,
    favourite_drag: Option<favourites::FavouriteDrag>,
    /// Selection mode in the message list (checkboxes; clicks pick).
    selecting: bool,
    show_sidebar: bool,
    renderer: mail_render::Renderer,
    /// Rendered HTML of open messages.
    pages: HashMap<MessageId, PageState>,
    /// Messages whose remote images the user allowed.
    remote_allowed: HashSet<MessageId>,
    /// HTML messages shown in the simple (native text) view.
    simple_view: HashSet<MessageId>,
    /// HTML messages shown at actual size (scrolling sideways).
    fit_width: HashSet<MessageId>,
    /// Replies whose quoted history is switched from its default (hidden
    /// in a conversation, shown in a lone reply).
    show_quoted: HashSet<MessageId>,
    /// Thumbnails of image attachments, and which have been requested.
    previews: HashMap<(MessageId, usize), crate::previews::Preview>,
    /// Messages shown as selectable text.
    select_text: HashMap<MessageId, cosmic::iced::widget::text_editor::Content>,
    previews_requested: HashSet<(MessageId, usize)>,
    /// Last pointer position over a rendered page, for link clicks.
    hover: Option<(MessageId, cosmic::iced::Point)>,
    /// The page whose link the pointer is on: the cursor is a hand there.
    on_link: Option<MessageId>,
    /// A link lookup for the cursor is on its way, and the pointer moved
    /// since it was asked.
    link_probe: (bool, bool),
    /// Where the left button went down on a message body: a click opens a
    /// link, a drag selects text.
    press: Option<(MessageId, cosmic::iced::Point)>,
    /// Text selected (or being selected) in a rendered message.
    page_select: Option<PageSelect>,
    /// The last press on a message, to tell a double or triple click.
    page_click: Option<(MessageId, cosmic::iced::advanced::mouse::Click)>,
    /// The open conversation's subject as selectable text, while selecting.
    subject_select: Option<(String, cosmic::iced::widget::text_editor::Content)>,
    /// Where the left button went down on the subject, and the pointer.
    subject_press: Option<(String, cosmic::iced::Point)>,
    subject_hover: cosmic::iced::Point,
    window_width: f32,
    /// The main window's display scale (1.25 at 125%), which libcosmic's
    /// own scale factor (an extra zoom, usually 1) does not include. Emails
    /// are painted at both, one painted pixel per screen pixel: painted at
    /// 1 and stretched by the compositor, their text came out uneven.
    display_scale: f32,
    resizing: Option<Splitter>,
    recipients_open: HashSet<MessageId>,
    /// Reader width renders are made for; follows the real width once it
    /// stops changing, so resizing does not re-render at every step.
    render_width: u32,
    width_gen: u64,
    /// A resize is in progress; renders wait until it settles.
    settling: bool,
    my_addresses: Vec<String>,
    /// Real width of the reader pane, measured while drawing.
    reader_measured: std::rc::Rc<std::cell::Cell<f32>>,
    list_filter: ListFilter,
    show_filters: bool,
    server_searching: bool,
    /// Bumped on each composer edit; autosave waits for a quiet moment.
    compose_gen: u64,
    /// The keyring lookup under way for the composer, if any.
    key_check_pending: Option<composer::KeyCheck>,
    /// Signature editor in settings, and which account it is for.
    confirm_unsubscribe: Option<MessageId>,
    signature_editor: cosmic::iced::widget::text_editor::Content,
    signature_account: usize,
    account_labels: Vec<String>,
    /// The accounts' other addresses being edited in the settings.
    alias_edits: HashMap<AccountId, String>,
    email_theme_labels: Vec<String>,
    remote_images_labels: Vec<String>,
    /// The choices of new-mail and reminder sound, in the pickers' order:
    /// see `mail_sound_choices` and `reminder_sound_choices`.
    mail_sound_labels: Vec<String>,
    spelling: spelling::Spelling,
    reminder_sound_labels: Vec<String>,
    /// Downloaded sender logos, and domains already asked for.
    logos: message_list::Logos,
    logos_requested: HashSet<String>,
    /// Contact photos from the address books, and addresses already
    /// looked up (both cleared when the address books change).
    photos: message_list::Photos,
    photos_requested: HashSet<String>,
    /// Open message tabs (head message, subject); the active one is
    /// `selected`.
    tabs: Vec<(MessageId, String)>,
    /// A message was opened in a new tab: the tab bar stays until the
    /// last tab is closed, even with one left.
    tabs_shown: bool,
    /// The reader's "Move to" folder list is open.
    move_menu: bool,
    /// The message whose own menu is open.
    message_menu: Option<MessageId>,
    /// The message source shown in place of the conversation.
    source: Option<Source>,
    /// The open conversation shows every collapsed message.
    show_all_messages: bool,
    pending: Vec<Pending>,
    pending_gen: u64,
    /// Sent messages in their undo window, or being sent.
    outbox: Vec<Outgoing>,
    /// Quit once the outbox is empty (Ctrl+Q while a message was waiting).
    quit_when_sent: bool,
    /// Conversations picked with Ctrl/Shift-click.
    picked: HashSet<MessageId>,
    /// Counts list reads: a list arriving from an older one is dropped.
    list_generation: u64,
    /// The list for the open mailbox is being read.
    list_loading: bool,
    pick_anchor: Option<MessageId>,
    modifiers: cosmic::iced::keyboard::Modifiers,
    /// Per account: folder names and ids, for "Move to".
    move_targets: HashMap<AccountId, (Vec<String>, Vec<FolderId>)>,
    /// Session bus connection (libcosmic's), for the launcher badge.
    dbus: Option<zbus::Connection>,
    /// Unread count last shown on the app icon.
    badge: Option<u32>,
    /// The window the composer is shown in, when it has its own.
    composer_window: Option<cosmic::iced::window::Id>,
    /// The open message was put back in the main window: no window for it.
    composer_docked: bool,
    /// The open message was moved to its own window by hand.
    composer_popped: bool,
    /// What is typed in the chat view's reply bar.
    quick_reply: String,
    /// Accounts whose server could not be reached (no network).
    offline: HashSet<AccountId>,
    /// While offline: when they are tried again.
    retries: offline::Retries,
    /// Older mail being downloaded: folder, cached, total.
    backfill: Option<(String, u32, u32)>,
    /// Messages shown dark (`true`) or light against the email colours
    /// setting.
    dark_override: HashMap<MessageId, bool>,
    /// The settings tab shown (General, Notifications, Mail & privacy,
    /// Accounts).
    settings_tab: settings_page::SettingsTab,
    /// The folders that can notify are listed.
    notify_folders_open: bool,
    /// The About page (libcosmic's about widget) and whether it is shown.
    about: cosmic::widget::about::About,
    /// Messages waiting in the outbox (scheduled, or kept while offline).
    queued: Vec<mail_core::db::Queued>,
    /// Changes (read, starred, moved, deleted) made offline, waiting to be
    /// sent to the server.
    pending_changes: u32,
    /// The side panel shown, if any.
    drawer: Option<Drawer>,
    /// Mail or the calendar.
    section: Section,
    calendar: calendar::CalendarState,
    reminders: reminders::State,
    /// The address books' cards: `None` while they load.
    contacts: Option<Result<Vec<BookContact>, String>>,
    contacts_filter: String,
    /// Signed or encrypted messages: checking, or what was found.
    secure: HashMap<MessageId, Secure>,
    /// Invitations answered this session, and cancelled meetings taken
    /// out of the calendar; `None` while sending.
    invite_answers: HashMap<MessageId, Option<mail_core::calendar::PartStat>>,
    /// The message rendered ahead (see [`App::render_ahead`]), found for
    /// a (selected, next in list) pair.
    ahead: Option<((MessageId, MessageId), Option<Ahead>)>,
    /// Message-IDs already announced, newest last: a Gmail message in the
    /// inbox and a label folder arrives twice.
    notified: VecDeque<String>,
}

#[cfg(test)]
mod tests {
    use super::{Shortcut, shortcut_for};
    use cosmic::iced::keyboard::{Key, Modifiers, key::Named};

    fn ch(c: &str) -> Key {
        Key::Character(c.into())
    }

    #[test]
    fn shortcuts_respect_text_fields() {
        assert_eq!(
            shortcut_for(&ch("r"), Modifiers::empty(), false),
            Some(Shortcut::Reply)
        );
        assert_eq!(
            shortcut_for(&ch("r"), Modifiers::empty(), true),
            None,
            "typing in a field"
        );
        assert_eq!(
            shortcut_for(&Key::Named(Named::Enter), Modifiers::CTRL, true),
            Some(Shortcut::Send)
        );
        assert_eq!(
            shortcut_for(&ch("f"), Modifiers::CTRL, false),
            Some(Shortcut::Search)
        );
        assert_eq!(
            shortcut_for(&ch("f"), Modifiers::empty(), false),
            Some(Shortcut::Forward)
        );
        assert_eq!(shortcut_for(&ch("j"), Modifiers::ALT, false), None);
        assert_eq!(
            shortcut_for(&Key::Named(Named::ArrowDown), Modifiers::empty(), false),
            Some(Shortcut::Next)
        );
    }
}

/// [`sending::dropped_paths`], for tests elsewhere in the app.
#[cfg(test)]
pub(crate) fn dropped_paths_for_tests(list: &str) -> Vec<std::path::PathBuf> {
    dropped_paths(list)
}
