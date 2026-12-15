// SPDX-License-Identifier: GPL-3.0-only

//! Full-text search and conversations.

use super::*;
use std::collections::HashMap;

impl Db {
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<MessageSummary>> {
        let q = crate::search::Query::parse(query);
        let mut conditions: Vec<String> = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        let arg = |args: &mut Vec<rusqlite::types::Value>, v: rusqlite::types::Value| {
            args.push(v);
            args.len()
        };
        let like = |t: &str| {
            rusqlite::types::Value::Text(format!(
                "%{}%",
                t.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            ))
        };
        // A term in any of `columns`; plain words also match message
        // text, as a word prefix.
        let matches =
            |args: &mut Vec<rusqlite::types::Value>, columns: &[&str], term: &str, text: bool| {
                let n = arg(args, like(term));
                let mut any: Vec<String> = columns
                    .iter()
                    .map(|c| format!("{c} LIKE ?{n} ESCAPE '\\'"))
                    .collect();
                if text {
                    let n = arg(
                        args,
                        rusqlite::types::Value::Text(format!("\"{}\"*", term.replace('"', "\"\""))),
                    );
                    any.push(format!(
                        "m.id IN (SELECT rowid FROM message_text WHERE message_text MATCH ?{n})"
                    ));
                }
                format!("({})", any.join(" OR "))
            };
        const ANYWHERE: &[&str] = &[
            "m.subject",
            "m.from_addr",
            "m.to_addr",
            "m.cc_addr",
            "m.preview",
        ];
        for w in &q.words {
            conditions.push(matches(&mut args, ANYWHERE, w, true));
        }
        for w in &q.without {
            let c = matches(&mut args, ANYWHERE, w, true);
            conditions.push(format!("NOT {c}"));
        }
        for v in &q.from {
            conditions.push(matches(&mut args, &["m.from_addr"], v, false));
        }
        for v in &q.to {
            conditions.push(matches(&mut args, &["m.to_addr", "m.cc_addr"], v, false));
        }
        for v in &q.cc {
            conditions.push(matches(&mut args, &["m.cc_addr"], v, false));
        }
        for v in &q.subject {
            conditions.push(matches(&mut args, &["m.subject"], v, false));
        }
        if q.has_attachment {
            conditions.push("m.has_attachments".into());
        }
        match q.unread {
            Some(true) => conditions.push("m.unread".into()),
            Some(false) => conditions.push("NOT m.unread".into()),
            None => {}
        }
        if q.starred {
            conditions.push("m.flagged".into());
        }
        if let Some(ts) = q.before_ts() {
            let n = arg(&mut args, ts.into());
            conditions.push(format!("m.date < ?{n}"));
        }
        if let Some(ts) = q.after_ts() {
            let n = arg(&mut args, ts.into());
            conditions.push(format!("m.date >= ?{n}"));
        }
        if let Some(folder) = &q.folder {
            // A role (`in:sent`) or a folder name or path (`in:jira`).
            let n = arg(&mut args, folder.clone().into());
            conditions.push(format!(
                "(f.role = ?{n} OR lower(f.name) = ?{n} OR lower(f.path) = ?{n})"
            ));
        }
        if conditions.is_empty() {
            return Ok(vec![]);
        }
        let sql = format!(
            "WITH hits AS (
                 SELECT m.id,
                        ROW_NUMBER() OVER (
                            PARTITION BY f.account_id, COALESCE(m.message_id, 'id:' || m.id)
                            ORDER BY (f.role = 'inbox') DESC, m.id
                        ) AS rn
                 FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE {}
             )
             SELECT {SUMMARY_COLUMNS}, 1, m.unread
             FROM hits h JOIN messages m ON m.id = h.id JOIN folders f ON f.id = m.folder_id
             WHERE h.rn = 1
             ORDER BY m.date DESC LIMIT {}",
            conditions.join(" AND "),
            limit
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every message of the conversation `id` belongs to, oldest first, one
    /// copy each (Gmail shows a message in several folders). Trash and Junk
    /// are left out unless the message itself is there.
    pub fn conversation(&self, id: MessageId) -> Result<Vec<MessageSummary>> {
        let head = self.message(id)?;
        let Some(key) = head.thread_key.clone() else {
            return Ok(vec![head]);
        };
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS}, 1, m.unread
             FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.thread_key = ?1 AND f.account_id = ?2
               AND (COALESCE(f.role, '') NOT IN ('trash', 'junk') OR m.folder_id = ?3)
             ORDER BY m.date ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let all: Vec<MessageSummary> = stmt
            .query_map(
                params![key, head.account_id, head.folder_id],
                summary_from_row,
            )?
            .collect::<rusqlite::Result<_>>()?;
        // Keep one copy per Message-ID, preferring the one in the head's folder.
        let mut out: Vec<MessageSummary> = Vec::with_capacity(all.len());
        for m in all {
            let dup = out
                .iter()
                .position(|o| o.message_id.is_some() && o.message_id == m.message_id);
            match dup {
                Some(i) if m.folder_id == head.folder_id => out[i] = m,
                Some(_) => {}
                None => out.push(m),
            }
        }
        Ok(out)
    }

    /// The message each message of `conversation` replies to, when that
    /// one is in the conversation too: of the messages it references
    /// (`In-Reply-To`, `References`), the newest that is not newer than
    /// itself. Messages that reference none of the others are left out.
    pub fn reply_parents(
        &self,
        conversation: &[MessageSummary],
    ) -> Result<HashMap<MessageId, MessageId>> {
        let mut parents = HashMap::new();
        if conversation.len() < 2 {
            return Ok(parents);
        }
        let by_id: HashMap<String, &MessageSummary> = conversation
            .iter()
            .filter_map(|m| Some((m.message_id.as_deref()?.to_lowercase(), m)))
            .collect();
        let list = vec!["?"; conversation.len()].join(",");
        let mut stmt = self.conn.prepare(&format!(
            "SELECT message_id, ref FROM refs WHERE message_id IN ({list})"
        ))?;
        let ids: Vec<MessageId> = conversation.iter().map(|m| m.id).collect();
        let rows = stmt.query_map(rusqlite::params_from_iter(ids.iter()), |r| {
            Ok((r.get::<_, MessageId>(0)?, r.get::<_, String>(1)?))
        })?;
        let date_of: HashMap<MessageId, &MessageSummary> =
            conversation.iter().map(|m| (m.id, m)).collect();
        let mut best: HashMap<MessageId, &MessageSummary> = HashMap::new();
        for row in rows {
            let (id, reference) = row?;
            let (Some(child), Some(&parent)) =
                (date_of.get(&id), by_id.get(&reference.to_lowercase()))
            else {
                continue;
            };
            if parent.id == id || parent.date > child.date {
                continue;
            }
            if best.get(&id).is_none_or(|b| parent.date > b.date) {
                best.insert(id, parent);
            }
        }
        parents.extend(best.into_iter().map(|(id, p)| (id, p.id)));
        Ok(parents)
    }
}
