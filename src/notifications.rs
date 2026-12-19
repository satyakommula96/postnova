// SPDX-License-Identifier: GPL-3.0-only

//! New-mail notifications through the desktop's notification service
//! (`org.freedesktop.Notifications`, provided by cosmic-notifications on
//! COSMIC). Clicking one opens the message; single-message notifications
//! also offer Reply (opens the reply), and Mark as read and Archive
//! without opening the app.

use mail_core::models::{Account, AccountId, FolderId, MessageId, MessageSummary};
use mail_core::service::Destination;
use notify_rust::{Hint, Notification, Timeout};

use crate::app::{APP_ID, Message};
use crate::fl;

/// More than this many new messages are summarised in one notification.
const MAX_SEPARATE: usize = 3;
const BODY_CHARS: usize = 120;
const ACTION_ARCHIVE: &str = "archive";
const ACTION_READ: &str = "read";
const ACTION_REPLY: &str = "reply";

/// Shows notifications for `messages` (all from one folder, which a click
/// opens); each task resolves when its notification is clicked or dismissed.
pub fn new_mail(account: &Account, messages: &[MessageSummary]) -> Vec<cosmic::app::Task<Message>> {
    let Some(folder) = messages.first().map(|m| m.folder_id) else {
        return Vec::new();
    };
    if messages.len() > MAX_SEPARATE {
        let summary = fl!("new-messages", count = messages.len());
        return vec![show(
            account.id,
            folder,
            None,
            summary,
            account.config.email.clone(),
        )];
    }
    messages
        .iter()
        .map(|m| {
            let mut body = m.subject.clone();
            if !m.preview.is_empty() {
                body.push('\n');
                body.extend(m.preview.chars().take(BODY_CHARS));
            }
            show(
                account.id,
                m.folder_id,
                Some(m.id),
                m.from.display().into_owned(),
                body,
            )
        })
        .collect()
}

fn show(
    account: AccountId,
    folder: FolderId,
    message: Option<MessageId>,
    summary: String,
    body: String,
) -> cosmic::app::Task<Message> {
    let notification = build(&summary, &body, message.is_some());
    answered(notification, move |action| {
        action_message(account, folder, message, action)
    })
}

/// What was picked on a notification.
#[derive(Debug, Default, PartialEq)]
struct Answer {
    /// Empty when it was dismissed.
    action: String,
    /// Lets the app come to the front: on Wayland a window cannot do that
    /// by itself. The notification service sends it just before the action.
    token: Option<String>,
}

impl Answer {
    /// Takes in a signal of the notification service; true when it ends the
    /// wait for notification `id`.
    fn take(&mut self, id: u32, signal: &zbus::Message) -> bool {
        let header = signal.header();
        let Some(member) = header.member() else {
            return false;
        };
        let body = signal.body();
        match member.as_str() {
            "ActivationToken" => {
                if let Ok((of, token)) = body.deserialize::<(u32, String)>()
                    && of == id
                    && !token.is_empty()
                {
                    self.token = Some(token);
                }
                false
            }
            "ActionInvoked" => match body.deserialize::<(u32, String)>() {
                Ok((of, action)) if of == id => {
                    self.action = action;
                    true
                }
                _ => false,
            },
            "NotificationClosed" => body
                .deserialize::<(u32, u32)>()
                .is_ok_and(|(of, _)| of == id),
            _ => false,
        }
    }
}

/// Shows `notification` and waits until it is clicked or dismissed. The
/// signals are read here because notify-rust leaves the token out.
async fn ask(notification: Notification) -> Result<Answer, String> {
    use futures::StreamExt;
    let connection = zbus::Connection::session()
        .await
        .map_err(|e| e.to_string())?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.Notifications")
        .build()
        .map_err(|e| e.to_string())?;
    // Before it is shown, so that no answer is missed.
    let mut signals = zbus::MessageStream::for_match_rule(rule, &connection, None)
        .await
        .map_err(|e| e.to_string())?;
    // Kept until answered: some services close a notification whose sender
    // has left the bus.
    let handle = tokio::task::spawn_blocking(move || notification.show())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let mut answer = Answer::default();
    while let Some(signal) = signals.next().await {
        if signal.is_ok_and(|s| answer.take(handle.id(), &s)) {
            break;
        }
    }
    Ok(answer)
}

/// Shows `notification`; the task ends with the message `then` gives for
/// the action picked on it ("" when dismissed).
fn answered(
    notification: Notification,
    then: impl FnOnce(&str) -> Message + Send + 'static,
) -> cosmic::app::Task<Message> {
    let answer = async move {
        match ask(notification).await {
            Ok(Answer { action, token }) => {
                let message = then(&action);
                (token.filter(|_| shows_window(&message)), message)
            }
            Err(e) => {
                tracing::warn!("could not show notification: {e}");
                (None, Message::Done(Ok(())))
            }
        }
    };
    cosmic::iced::Task::perform(answer, |answer| answer).then(|(token, message)| {
        let message = cosmic::iced::Task::done(cosmic::action::app(message));
        match token {
            Some(token) => {
                let raise = cosmic::action::cosmic(cosmic::app::Action::Activate(token));
                cosmic::iced::Task::done(raise).chain(message)
            }
            None => message,
        }
    })
}

/// Whether `message` is one that shows the window: only those bring it to
/// the front, not Archive or Snooze.
fn shows_window(message: &Message) -> bool {
    matches!(
        message,
        Message::NotificationClicked(..)
            | Message::NotificationReply(..)
            | Message::Reminders(crate::app::RemindMsg::Show(_))
    )
}

/// Maps the action the user picked on a notification to an app message.
fn action_message(
    account: AccountId,
    folder: FolderId,
    message: Option<MessageId>,
    action: &str,
) -> Message {
    tracing::debug!(account, ?message, action, "notification action");
    match (action, message) {
        ("default", _) => Message::NotificationClicked(account, folder, message),
        (ACTION_ARCHIVE, Some(id)) => Message::Move(id, Destination::Archive),
        (ACTION_READ, Some(id)) => Message::SetUnread(id, false),
        (ACTION_REPLY, Some(id)) => Message::NotificationReply(account, folder, id),
        _ => Message::Done(Ok(())),
    }
}

fn build(summary: &str, body: &str, single: bool) -> Notification {
    let mut n = Notification::new();
    n.appname(&fl!("app-title"))
        .icon(APP_ID)
        .summary(summary)
        .body(&escape(body))
        .action("default", &fl!("open"))
        .hint(Hint::Category("email.arrived".into()))
        .hint(Hint::DesktopEntry(APP_ID.into()))
        .timeout(Timeout::Default);
    if single {
        n.action(ACTION_REPLY, &fl!("reply"))
            .action(ACTION_READ, &fl!("mark-read"))
            .action(ACTION_ARCHIVE, &fl!("archive"));
    }
    n
}

const ACTION_JOIN: &str = "join";
const ACTION_SNOOZE: &str = "snooze";

/// A meeting reminder: when it starts and where, with Join (for a video
/// meeting) and Snooze; a click shows it in the calendar.
pub fn meeting(
    item: mail_core::caldav::AgendaItem,
    now: chrono::DateTime<chrono::Utc>,
) -> cosmic::app::Task<Message> {
    use crate::app::RemindMsg;
    let (start, end) = item.span();
    // Rounded up: a meeting 9½ minutes away is "in 10 minutes".
    let minutes = ((start - now).num_seconds() + 59) / 60;
    let when = if start <= now {
        fl!("meeting-now")
    } else {
        fl!("meeting-in", minutes = minutes)
    };
    let local = |t: chrono::DateTime<chrono::Utc>| t.with_timezone(&chrono::Local).format("%H:%M");
    let mut body = format!("{when} · {} – {}", local(start), local(end));
    if let Some(place) = item.location.as_ref().filter(|p| !p.trim().is_empty()) {
        body.push('\n');
        body.push_str(place);
    }
    let summary = if item.summary.trim().is_empty() {
        fl!("invite-untitled")
    } else {
        item.summary.clone()
    };
    let meeting = item.meeting.clone();
    let mut n = Notification::new();
    n.appname(&fl!("app-title"))
        .icon("x-office-calendar")
        .summary(&summary)
        .body(&escape(&body))
        .action("default", &fl!("open"))
        .hint(Hint::Category("x-calendar.reminder".into()))
        .hint(Hint::DesktopEntry(APP_ID.into()))
        // Stays until answered.
        .timeout(Timeout::Never);
    if meeting.is_some() {
        n.action(ACTION_JOIN, &fl!("meeting-join"));
    }
    n.action(
        ACTION_SNOOZE,
        &fl!("meeting-snooze", minutes = crate::app::SNOOZE_MINUTES),
    );
    answered(n, move |action| match action {
        "default" => Message::Reminders(RemindMsg::Show(Box::new(item))),
        ACTION_JOIN => match meeting {
            Some(link) => Message::OpenLink(link),
            None => Message::Done(Ok(())),
        },
        ACTION_SNOOZE => Message::Reminders(RemindMsg::Snooze(Box::new(item))),
        _ => Message::Done(Ok(())),
    })
}

/// `cosmic-ext-postnova --test-notification`: shows a sample and reports the result.
pub fn test() -> Result<(), notify_rust::error::Error> {
    let info = notify_rust::get_server_information()?;
    println!(
        "notification server: {} {} ({})",
        info.name, info.version, info.vendor
    );
    let handle = build(
        "Ada Lovelace",
        "Test notification from Postnova\nClick or pick an action to check they work.",
        true,
    )
    .show()?;
    println!("shown (id {}); waiting for click or dismiss…", handle.id());
    handle.wait_for_action(|action| println!("action: {action}"));
    Ok(())
}

/// Notification bodies may contain simple markup; show text as typed.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal<B: serde::Serialize + zbus::zvariant::DynamicType>(
        member: &str,
        body: &B,
    ) -> zbus::Message {
        zbus::Message::signal(
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            member,
        )
        .build(body)
        .unwrap()
    }

    #[test]
    fn an_answer_carries_its_own_token() {
        let mut answer = Answer::default();
        // Another notification's signals are not this one's.
        assert!(!answer.take(5, &signal("ActivationToken", &(4u32, "other"))));
        assert!(!answer.take(5, &signal("ActionInvoked", &(4u32, "default"))));
        assert!(!answer.take(5, &signal("NotificationClosed", &(4u32, 2u32))));
        assert_eq!(answer, Answer::default());
        assert!(!answer.take(5, &signal("ActivationToken", &(5u32, "abc"))));
        assert!(answer.take(5, &signal("ActionInvoked", &(5u32, "default"))));
        assert_eq!(answer.action, "default");
        assert_eq!(answer.token.as_deref(), Some("abc"));
        // Dismissed.
        let mut answer = Answer::default();
        assert!(answer.take(5, &signal("NotificationClosed", &(5u32, 2u32))));
        assert_eq!(answer, Answer::default());
    }

    #[test]
    fn only_opening_brings_the_window_forward() {
        assert!(shows_window(&Message::NotificationClicked(1, 3, None)));
        assert!(shows_window(&Message::NotificationReply(1, 3, 7)));
        assert!(!shows_window(&Message::SetUnread(7, false)));
        assert!(!shows_window(&Message::Move(7, Destination::Archive)));
    }

    #[test]
    fn actions_map_to_messages() {
        assert!(matches!(
            action_message(1, 3, Some(7), "default"),
            Message::NotificationClicked(1, 3, Some(7))
        ));
        assert!(matches!(
            action_message(1, 3, Some(7), ACTION_ARCHIVE),
            Message::Move(7, Destination::Archive)
        ));
        assert!(matches!(
            action_message(1, 3, Some(7), ACTION_READ),
            Message::SetUnread(7, false)
        ));
        assert!(matches!(
            action_message(1, 3, Some(7), ACTION_REPLY),
            Message::NotificationReply(1, 3, 7)
        ));
        // Dismissed, or an action without a message: nothing to do.
        assert!(matches!(
            action_message(1, 3, Some(7), ""),
            Message::Done(Ok(()))
        ));
        assert!(matches!(
            action_message(1, 3, None, ACTION_READ),
            Message::Done(Ok(()))
        ));
    }
}
