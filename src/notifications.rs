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
                m.from.display().to_owned(),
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
    cosmic::task::future(async move {
        let result = tokio::task::spawn_blocking(move || {
            let handle = build(&summary, &body, message.is_some()).show()?;
            let mut chosen = String::new();
            handle.wait_for_action(|action| chosen = action.to_owned());
            Ok::<_, notify_rust::error::Error>(chosen)
        })
        .await;
        match result {
            Ok(Ok(action)) => action_message(account, folder, message, &action),
            Ok(Err(e)) => {
                tracing::warn!("could not show notification: {e}");
                Message::Done(Ok(()))
            }
            Err(e) => {
                tracing::warn!("notification task failed: {e}");
                Message::Done(Ok(()))
            }
        }
    })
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
    cosmic::task::future(async move {
        let has_link = meeting.is_some();
        let result = tokio::task::spawn_blocking(move || {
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
            if has_link {
                n.action(ACTION_JOIN, &fl!("meeting-join"));
            }
            n.action(
                ACTION_SNOOZE,
                &fl!("meeting-snooze", minutes = crate::app::SNOOZE_MINUTES),
            );
            let handle = n.show()?;
            let mut chosen = String::new();
            handle.wait_for_action(|action| chosen = action.to_owned());
            Ok::<_, notify_rust::error::Error>(chosen)
        })
        .await;
        match result {
            Ok(Ok(action)) => match action.as_str() {
                "default" => Message::Reminders(RemindMsg::Show(Box::new(item))),
                ACTION_JOIN => match meeting {
                    Some(link) => Message::OpenLink(link),
                    None => Message::Done(Ok(())),
                },
                ACTION_SNOOZE => Message::Reminders(RemindMsg::Snooze(Box::new(item))),
                _ => Message::Done(Ok(())),
            },
            Ok(Err(e)) => {
                tracing::warn!("could not show reminder: {e}");
                Message::Done(Ok(()))
            }
            Err(e) => {
                tracing::warn!("reminder task failed: {e}");
                Message::Done(Ok(()))
            }
        }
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
            action_message(1, 3, Some(7), "__closed"),
            Message::Done(Ok(()))
        ));
        assert!(matches!(
            action_message(1, 3, None, ACTION_READ),
            Message::Done(Ok(()))
        ));
    }
}
