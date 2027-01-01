// SPDX-License-Identifier: GPL-3.0-only

//! Meeting invitations and the accounts' calendars over CalDAV.

use super::*;

impl MailService {
    /// Answers the meeting invitation in message `id`: an iTIP reply to its
    /// organizer from the account it arrived in (as the invited address,
    /// when the account has several). `subject` and `text` are the
    /// human-readable part, e.g. "Accepted: Design review".
    ///
    /// The meeting also goes into the account's calendar, when it has one
    /// over CalDAV (or leaves it, when declined): `true` when that happened.
    /// The answer counts as sent even when the calendar could not be
    /// changed.
    pub async fn respond_to_invite(
        &self,
        id: MessageId,
        status: crate::calendar::PartStat,
        subject: String,
        text: String,
    ) -> Result<bool> {
        let body = self
            .cached_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        let invite = body.invite.ok_or(Error::NotFound("invitation"))?;
        let organizer = invite
            .organizer
            .clone()
            .ok_or(Error::NotFound("meeting organizer"))?;
        let (account, _, _) = self.locate(id)?;
        let me = invite
            .attendee(&account.config.addresses())
            .map(|a| a.address.clone())
            .unwrap_or_else(|| Address {
                name: Some(account.config.name.clone()).filter(|n| !n.is_empty()),
                email: account.config.email.clone(),
            });
        let out = Outgoing {
            from: account.config.owns(&me.email).then(|| me.email.clone()),
            to: vec![organizer],
            subject,
            text,
            calendar: Some(invite.reply(&me, status)),
            ..Default::default()
        };
        self.send(account.id, out).await?;
        tracing::info!(status = status.as_ical(), "answered an invitation");
        let me = [me.email];
        match self.file_invite(&account, &invite, &me, status).await {
            Ok(filed) => Ok(filed),
            Err(e) => {
                tracing::info!("the answer is not in a calendar: {e}");
                Ok(false)
            }
        }
    }

    /// The account's calendars over CalDAV, signed in; `None` when its
    /// provider has none Postnova can use.
    pub(super) async fn calendars(
        &self,
        account: &Account,
    ) -> Result<Option<(crate::dav::Dav, Vec<url::Url>)>> {
        let config = &account.config;
        let service = crate::dav::Service::CalDav;
        if self.dav_known_absent(account, service) {
            return Ok(None);
        }
        let Some(start) = crate::dav::account_start(config, service) else {
            return Ok(None);
        };
        let start = start?;
        let credential = self.credential(account).await?;
        let dav = crate::dav::Dav::new(&config.username, &credential)?;
        match crate::caldav::calendars(&dav, &start).await {
            Ok(calendars) => Ok(Some((dav, calendars))),
            Err(e) => {
                self.dav_absent_at_guess(account, service, dav_denied(account, e))?;
                Ok(None)
            }
        }
    }

    /// Adds, changes or deletes an event in one of the account's
    /// calendars. A change is refused (412) when the event changed on the
    /// server since it was read.
    pub async fn change_event(
        &self,
        account: AccountId,
        change: EventChange,
        wording: &InviteWording,
    ) -> Result<usize> {
        use crate::calendar::edit;
        let account = locked(&self.db).account(account)?;
        let config = &account.config;
        let credential = self.credential(&account).await?;
        let dav = crate::dav::Dav::new(&config.username, &credential)?;
        let now = chrono::Utc::now();
        let url = |calendar: &str| {
            url::Url::parse(calendar).map_err(|e| Error::Web(format!("calendar address: {e}")))
        };
        let found = |calendar: url::Url, uid: String| {
            let (dav, account) = (&dav, &account);
            async move {
                crate::caldav::find_event(dav, &[calendar], &uid)
                    .await
                    .map_err(|e| dav_denied(account, e))?
                    .ok_or(Error::NotFound("event"))
            }
        };
        let put = |stored: crate::caldav::Stored, ics: String| {
            let dav = &dav;
            async move {
                let mut headers: Vec<(&str, &str)> = Vec::new();
                if let Some(etag) = stored.etag.as_deref() {
                    headers.push(("If-Match", etag));
                }
                let body = Some(("text/calendar; charset=utf-8", ics));
                let (_, status, _) = dav.request_with("PUT", &stored.url, &headers, body).await?;
                if status.is_success() {
                    Ok(())
                } else {
                    Err(Error::Dav(status.as_u16()))
                }
            }
        };
        // The event before and after, for its guests.
        let (calendar, before, after) = match change {
            EventChange::Create { calendar, draft } => {
                let uid = edit::new_uid();
                let ics = edit::new_event(&uid, &draft, now);
                crate::caldav::put_event(&dav, &[url(&calendar)?], &uid, ics.clone())
                    .await
                    .map_err(|e| dav_denied(&account, e))?;
                (calendar, None, Some(ics))
            }
            EventChange::Edit {
                calendar,
                uid,
                occurrence,
                shown,
                scope,
                draft,
            } => {
                let stored = found(url(&calendar)?, uid.clone()).await?;
                let before = stored.data.clone();
                let ics = edit::edit(&stored.data, &uid, occurrence, &shown, scope, &draft, now)
                    .ok_or(Error::NotFound("event"))?;
                put(stored, ics.clone()).await?;
                (calendar, Some(before), Some(ics))
            }
            EventChange::Delete {
                calendar,
                uid,
                occurrence,
                scope,
            } => {
                let stored = found(url(&calendar)?, uid.clone()).await?;
                let before = stored.data.clone();
                let after = match (occurrence, scope) {
                    (Some(at), edit::Scope::One) => {
                        match edit::remove_occurrence(&stored.data, &uid, at, now) {
                            Some(ics) => {
                                put(stored, ics.clone()).await?;
                                Some(ics)
                            }
                            // Only this occurrence is in the calendar.
                            None => {
                                crate::caldav::delete(&dav, &stored).await?;
                                None
                            }
                        }
                    }
                    _ => {
                        crate::caldav::delete(&dav, &stored).await?;
                        None
                    }
                };
                (calendar, Some(before), after)
            }
        };
        tracing::info!(account = account.id, "event saved");
        let emailed = match self
            .tell_guests(
                &account,
                &dav,
                &calendar,
                before.as_deref(),
                after.as_deref(),
                wording,
            )
            .await
        {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!("guests not told: {e}");
                return Err(Error::Web(format!("{}: {e}", wording.not_sent)));
            }
        };
        Ok(emailed)
    }

    /// Emails the guests of a meeting the account's owner organizes:
    /// the invitation or update, and a cancellation to those no longer
    /// invited (or all, when it is gone). Nothing when the calendar's
    /// server sends them itself (RFC 6638 `calendar-auto-schedule`, and
    /// Google's). How many were emailed.
    async fn tell_guests(
        &self,
        account: &Account,
        dav: &crate::dav::Dav,
        calendar: &str,
        before: Option<&str>,
        after: Option<&str>,
        wording: &InviteWording,
    ) -> Result<usize> {
        use crate::calendar::{Invite, edit};
        let me = account.config.email.to_lowercase();
        let organized = |ics: &str| {
            Invite::parse(ics).filter(|e| {
                e.organizer
                    .as_ref()
                    .is_some_and(|o| o.email.to_lowercase() == me)
            })
        };
        let guests = |e: &Invite| -> Vec<Address> {
            e.attendees
                .iter()
                .map(|a| a.address.clone())
                .filter(|a| a.email.to_lowercase() != me)
                .collect()
        };
        let old = before.and_then(organized);
        let new = after.and_then(organized);
        let old_guests = old.as_ref().map(guests).unwrap_or_default();
        let new_guests = new.as_ref().map(guests).unwrap_or_default();
        if old_guests.is_empty() && new_guests.is_empty() {
            return Ok(0);
        }
        let url = url::Url::parse(calendar).map_err(|e| Error::Web(e.to_string()))?;
        let server_sends = url.host_str() == Some("apidata.googleusercontent.com")
            || dav
                .classes(&url)
                .await
                .is_ok_and(|c| c.contains("calendar-auto-schedule"));
        if server_sends {
            return Ok(0);
        }
        let summary = |e: &Invite| {
            let (start, end) = (e.start.as_ref(), e.end.as_ref());
            let local = |w: &crate::calendar::When| {
                crate::calendar::instant(w)
                    .with_timezone(&chrono::Local)
                    .format("%A, %B %-d, %Y %H:%M")
                    .to_string()
            };
            let mut text = e.summary.clone();
            if let Some(start) = start {
                text.push_str(&format!("\n{}", local(start)));
                if let Some(end) = end {
                    text.push_str(&format!(" – {}", local(end)));
                }
            }
            if let Some(place) = &e.location {
                text.push_str(&format!("\n{place}"));
            }
            text
        };
        let mut emailed = 0;
        // Those no longer invited, or everyone when the meeting is gone.
        let dropped: Vec<Address> = old_guests
            .iter()
            .filter(|g| {
                !new_guests
                    .iter()
                    .any(|n| n.email.eq_ignore_ascii_case(&g.email))
            })
            .cloned()
            .collect();
        if let (Some(old), Some(before), false) = (&old, before, dropped.is_empty()) {
            let out = Outgoing {
                to: dropped.clone(),
                subject: format!("{}: {}", wording.cancelled, old.summary),
                text: summary(old),
                calendar: Some(edit::itip(before, "CANCEL")),
                ..Default::default()
            };
            self.send(account.id, out).await?;
            emailed += dropped.len();
        }
        if let (Some(new), Some(after), false) = (&new, after, new_guests.is_empty()) {
            let prefix = if old.is_some() {
                &wording.updated
            } else {
                &wording.invitation
            };
            let out = Outgoing {
                to: new_guests.clone(),
                subject: format!("{prefix}: {}", new.summary),
                text: summary(new),
                calendar: Some(edit::itip(after, "REQUEST")),
                ..Default::default()
            };
            self.send(account.id, out).await?;
            emailed += new_guests.len();
        }
        tracing::info!(account = account.id, emailed, "guests told");
        Ok(emailed)
    }

    /// Every account's calendars, and their events between `from` and `to`
    /// (earliest first), for the calendar view. Accounts whose calendars
    /// cannot be reached are left out; `Err` only when none could be read.
    pub async fn calendar_range(
        &self,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    ) -> Result<(
        Vec<crate::caldav::AccountCalendar>,
        Vec<crate::caldav::AgendaItem>,
    )> {
        let mut calendars = Vec::new();
        let mut items = Vec::new();
        let mut read = 0;
        let mut last_error = None;
        for account in self.accounts()? {
            let found = async {
                let config = &account.config;
                let service = crate::dav::Service::CalDav;
                if self.dav_known_absent(&account, service) {
                    return Ok(None);
                }
                let Some(start) = crate::dav::account_start(config, service) else {
                    return Ok(None);
                };
                let start = start?;
                let credential = self.credential(&account).await?;
                let dav = crate::dav::Dav::new(&config.username, &credential)?;
                let mut list = match crate::caldav::calendar_list(&dav, &start).await {
                    Ok(list) => list,
                    Err(e) => {
                        self.dav_absent_at_guess(&account, service, dav_denied(&account, e))?;
                        return Ok(None);
                    }
                };
                // Google's CalDAV lists only the account's own calendar.
                if let Credential::Token(token) = &credential
                    && config.auth == crate::config::Auth::Google
                {
                    match crate::google_calendar::calendars(token).await {
                        Ok(all) if !all.is_empty() => list = all,
                        Ok(_) => {}
                        Err(e) => {
                            tracing::info!(account = account.id, "only the own calendar: {e}");
                        }
                    }
                }
                let urls: Vec<url::Url> = list.iter().map(|c| c.url.clone()).collect();
                let events =
                    crate::caldav::events_between(&dav, account.id, &urls, from, to).await?;
                Ok::<_, Error>(Some((list, events)))
            };
            match found.await {
                Ok(Some((list, events))) => {
                    read += 1;
                    calendars.extend(list.into_iter().map(|c| crate::caldav::AccountCalendar {
                        account: account.id,
                        id: c.url.to_string(),
                        name: c.name,
                        color: c.color,
                        writable: c.writable,
                    }));
                    items.extend(events);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::info!(account = account.id, "no calendar: {e}");
                    last_error = Some(e);
                }
            }
        }
        if read == 0
            && let Some(e) = last_error
        {
            return Err(e);
        }
        items.sort_by_key(|i| (i.span().0, i.summary.clone()));
        Ok((calendars, items))
    }

    /// The events between `from` and `to` in every account's calendars,
    /// earliest first. Accounts whose calendars cannot be reached are
    /// left out; `Err` only when none could be read.
    pub async fn agenda(
        &self,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<crate::caldav::AgendaItem>> {
        let mut items = Vec::new();
        let mut read = 0;
        let mut last_error = None;
        for account in self.accounts()? {
            let found = async {
                let Some((dav, calendars)) = self.calendars(&account).await? else {
                    return Ok(None);
                };
                crate::caldav::events_between(&dav, account.id, &calendars, from, to)
                    .await
                    .map(Some)
            };
            match found.await {
                Ok(Some(found)) => {
                    read += 1;
                    items.extend(found);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::info!(account = account.id, "no calendar: {e}");
                    last_error = Some(e);
                }
            }
        }
        if read == 0
            && let Some(e) = last_error
        {
            return Err(e);
        }
        items.sort_by_key(|i| (i.span().0, i.summary.clone()));
        Ok(items)
    }

    /// Takes a cancelled meeting (the cancellation in message `id`) out of
    /// the account's calendar. Only a cancellation from the meeting's own
    /// organizer does. `true` when it was there and is gone.
    pub async fn remove_cancelled_meeting(&self, id: MessageId) -> Result<bool> {
        let body = self
            .cached_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        let invite = body.invite.ok_or(Error::NotFound("invitation"))?;
        if invite.method != crate::calendar::Method::Cancel {
            return Err(Error::Message("this meeting was not cancelled".into()));
        }
        let (account, _, _) = self.locate(id)?;
        let Some((dav, calendars)) = self.calendars(&account).await? else {
            return Ok(false);
        };
        let Some(stored) = crate::caldav::find_event(&dav, &calendars, &invite.uid).await? else {
            return Ok(false);
        };
        let organizer = |i: &crate::calendar::Invite| {
            i.organizer.as_ref().map(|o| o.email.to_ascii_lowercase())
        };
        let theirs = crate::calendar::Invite::parse(&stored.data);
        if theirs.as_ref().and_then(organizer) != organizer(&invite) {
            return Err(Error::Message(
                "the cancellation is not from the meeting's organizer".into(),
            ));
        }
        crate::caldav::delete(&dav, &stored).await?;
        tracing::info!("cancelled meeting taken out of the calendar");
        Ok(true)
    }

    /// Puts an answered meeting into the account's calendar (CalDAV), with
    /// the answer, or takes it out when declined. `true` when the calendar
    /// changed.
    async fn file_invite(
        &self,
        account: &Account,
        invite: &crate::calendar::Invite,
        me: &[String],
        status: crate::calendar::PartStat,
    ) -> Result<bool> {
        let Some((dav, calendars)) = self.calendars(account).await? else {
            return Ok(false);
        };
        if status == crate::calendar::PartStat::Declined {
            return crate::caldav::remove_event(&dav, &calendars, &invite.uid).await;
        }
        let Some(event) = invite.calendar_object(me, status) else {
            return Ok(false);
        };
        crate::caldav::put_event(&dav, &calendars, &invite.uid, event).await?;
        tracing::info!(status = status.as_ical(), "meeting put in the calendar");
        Ok(true)
    }
}
