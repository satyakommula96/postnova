// SPDX-License-Identifier: GPL-3.0-only

//! Rules for new mail: move it, mark it read or star it as it arrives.
//!
//! A mail server that takes filters (Sieve) runs them itself, also while
//! Postnova is closed (see `sync_filters`). For the others the app does,
//! when it finds new mail in the inbox.

use super::*;
use crate::models::{Rule, RuleId};

impl MailService {
    /// Every account's rules, in the order they apply.
    pub fn rules(&self) -> Result<Vec<Rule>> {
        locked(&self.reads).rules()
    }

    /// Adds a rule (`id` 0) or changes one. It is for mail that arrives
    /// from now on; [`Self::rule_matches`] finds what is there already.
    pub async fn save_rule(&self, rule: &Rule) -> Result<()> {
        locked(&self.db).save_rule(rule)?;
        self.rules_changed().await;
        Ok(())
    }

    pub async fn delete_rule(&self, id: RuleId) -> Result<()> {
        locked(&self.db).delete_rule(id)?;
        self.rules_changed().await;
        Ok(())
    }

    async fn rules_changed(&self) {
        // Until the servers have the new ones, the app applies them.
        self.forget_server_filters();
        self.sync_filters().await;
    }

    /// The messages in the inbox the rule would change if it ran now.
    pub fn rule_matches(&self, id: RuleId) -> Result<Vec<MessageId>> {
        let db = locked(&self.db);
        let rule = db
            .rules()?
            .into_iter()
            .find(|r| r.id == id && r.works())
            .ok_or(Error::NotFound("rule"))?;
        let Some(inbox) = db.folder_by_role(rule.account_id, FolderRole::Inbox)? else {
            return Ok(Vec::new());
        };
        Ok(db
            .messages(inbox.id, i64::MAX as usize)?
            .iter()
            .filter(|m| rule.matches(m) && rule.changes(m))
            .map(|m| m.id)
            .collect())
    }

    /// Runs a rule on these messages, as [`Self::rule_matches`] gave them.
    pub async fn run_rule(&self, id: RuleId, messages: &[MessageId]) -> Result<()> {
        let rule = self
            .rules()?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or(Error::NotFound("rule"))?;
        self.apply_rule(&rule, messages).await
    }

    async fn apply_rule(&self, rule: &Rule, messages: &[MessageId]) -> Result<()> {
        // Flags first: a moved message has another number in its folder.
        if rule.mark_read {
            self.set_unread_many(messages, false).await?;
        }
        if rule.star {
            for id in messages {
                self.set_flagged(*id, true).await?;
            }
        }
        if let Some(folder) = rule.folder {
            self.move_messages(messages, Destination::Folder(folder))
                .await?;
        }
        Ok(())
    }

    /// Takes the inbox's new mail through the account's rules, the first
    /// that fits each. Returns the messages that need no notice: those
    /// moved away or marked read.
    pub(super) fn sort_new_mail(
        &self,
        account: AccountId,
        inbox: &Folder,
    ) -> Result<std::collections::HashSet<MessageId>> {
        let on_server = locked(&self.server_filters).contains(&account);
        let mut quiet = std::collections::HashSet::new();
        let mut work: Vec<(Rule, Vec<MessageId>)> = Vec::new();
        {
            let db = locked(&self.db);
            // Also without rules, so one made later leaves this mail alone.
            let new = db.take_unsorted(inbox.id)?;
            if on_server || new.is_empty() {
                return Ok(quiet);
            }
            let blocked = db.blocked_senders()?;
            work.extend(
                db.rules()?
                    .into_iter()
                    .filter(|r| r.account_id == account && r.works())
                    .map(|r| (r, Vec::new())),
            );
            // Mail read already, on another device, is left where it is.
            for m in new.iter().filter(|m| m.unread) {
                if crate::models::is_blocked(&blocked, &m.from.email) {
                    continue;
                }
                let Some((rule, ids)) = work.iter_mut().find(|(r, _)| r.matches(m)) else {
                    continue;
                };
                if let Some(message_id) = &m.message_id {
                    // Sorted before, and put back into the inbox since.
                    if db.is_sorted(account, message_id)? {
                        continue;
                    }
                    db.mark_sorted(account, message_id)?;
                }
                ids.push(m.id);
                if rule.moves || rule.mark_read {
                    quiet.insert(m.id);
                }
            }
        }
        work.retain(|(_, ids)| !ids.is_empty());
        if !work.is_empty() {
            let service = self.clone();
            // Not here: this sync has the account's connection.
            tokio::spawn(async move {
                for (rule, ids) in work {
                    tracing::info!(account, rule = rule.id, count = ids.len(), "mail sorted");
                    if let Err(e) = service.apply_rule(&rule, &ids).await {
                        tracing::warn!(rule = rule.id, "could not apply a rule: {e}");
                    }
                }
            });
        }
        Ok(quiet)
    }

    /// Notes messages the user puts into the inbox, which rules then leave
    /// there.
    pub(super) fn keep_in_inbox(&self, ids: &[MessageId], dest: Destination) -> Result<()> {
        let db = locked(&self.db);
        let inbox = match dest {
            Destination::Inbox => true,
            Destination::Folder(id) => db.folder(id)?.role == Some(FolderRole::Inbox),
            _ => false,
        };
        if inbox {
            for id in ids {
                let m = db.message(*id)?;
                if let Some(message_id) = &m.message_id {
                    db.mark_sorted(m.account_id, message_id)?;
                }
            }
        }
        Ok(())
    }
}
