// SPDX-License-Identifier: GPL-3.0-only

//! Saving drafts and sending.

use super::*;

impl MailService {
    /// Saves a draft to the account's Drafts folder, replacing the previous
    /// save with the same `draft_id`.
    pub async fn save_draft(
        &self,
        account: AccountId,
        out: &Outgoing,
        draft_id: &str,
    ) -> Result<()> {
        let account = locked(&self.db).account(account)?;
        let drafts = locked(&self.db)
            .folder_by_role(account.id, FolderRole::Drafts)?
            .ok_or(Error::NotFound("Drafts folder"))?;
        let message = smtp::build_draft(&account.config, out, draft_id)?;
        let started = Instant::now();
        let mut session = self.session(&account).await?;
        let result = async {
            self.remove_saved_draft(&mut session, &drafts, draft_id)
                .await?;
            session
                .save_draft(&drafts.path, &message.formatted())
                .await?;
            self.resync_drafts(&mut session, account.id, &drafts).await
        }
        .await;
        self.release(account.id, session, &result);
        result?;
        tracing::info!(
            account = account.id,
            ms = started.elapsed().as_millis() as u64,
            "draft saved"
        );
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Deletes the earlier saves of a draft: by the UIDs already known
    /// here (no search on the server), else by searching for its
    /// Message-ID.
    async fn remove_saved_draft(
        &self,
        session: &mut Connection,
        drafts: &Folder,
        draft_id: &str,
    ) -> Result<()> {
        let known = locked(&self.db).uids_with_message_id(drafts.id, draft_id)?;
        if known.is_empty() {
            session.delete_by_message_id(&drafts.path, draft_id).await?;
        } else {
            session.delete_messages(&drafts.path, &known).await?;
        }
        Ok(())
    }

    /// Reads Drafts again after a change, recording its state so the next
    /// sync need not go through it again.
    async fn resync_drafts(
        &self,
        session: &mut Connection,
        account: AccountId,
        drafts: &Folder,
    ) -> Result<()> {
        let condstore = self.has_condstore(account, session).await;
        self.full_sync(session, account, drafts, condstore).await
    }

    /// Removes a saved draft.
    pub async fn delete_draft(&self, account: AccountId, draft_id: &str) -> Result<()> {
        let account = locked(&self.db).account(account)?;
        let Some(drafts) = locked(&self.db).folder_by_role(account.id, FolderRole::Drafts)? else {
            return Ok(());
        };
        let mut session = self.session(&account).await?;
        let result = async {
            self.remove_saved_draft(&mut session, &drafts, draft_id)
                .await?;
            self.resync_drafts(&mut session, account.id, &drafts).await
        }
        .await;
        self.release(account.id, session, &result);
        result?;
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Sends a message and files a copy in the Sent folder.
    pub async fn send(&self, account: AccountId, out: Outgoing) -> Result<()> {
        let account = locked(&self.db).account(account)?;
        let credential = self.credential(&account).await?;
        // Building runs GnuPG (signing and encrypting may wait for the
        // user's passphrase; the Autocrypt header needs the user's key):
        // off the async threads.
        let message = {
            let config = account.config.clone();
            let out = out.clone();
            tokio::task::spawn_blocking(move || smtp::build(&config, &out))
                .await
                .map_err(|e| Error::Message(e.to_string()))??
        };
        tracing::info!(
            account = account.id,
            recipients = out.to.len() + out.cc.len() + out.bcc.len(),
            "sending message"
        );
        smtp::send(&account.config, &credential, &message).await?;
        if let Some(original) = &out.in_reply_to {
            self.mark_answered(account.id, original).await;
        }
        if let Some(draft) = &out.draft_id
            && let Err(e) = self.delete_draft(account.id, draft).await
        {
            tracing::warn!("sent, but the draft was not removed: {e}");
        }

        // Gmail files sent mail itself; elsewhere the client must.
        if account.config.smtp.host.ends_with("gmail.com") {
            return Ok(());
        }
        let sent = locked(&self.db).folder_by_role(account.id, FolderRole::Sent)?;
        if let Some(sent) = sent {
            let result = async {
                let mut session = self.session(&account).await?;
                let result = session.append(&sent.path, &message.formatted()).await;
                self.release(account.id, session, &result);
                result
            }
            .await;
            if let Err(e) = result {
                tracing::warn!("sent, but could not save to Sent: {e}");
            }
        }
        Ok(())
    }
}
