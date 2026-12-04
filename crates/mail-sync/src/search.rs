//! The storage side of search: the FTS5 document and one query primitive.
//!
//! Contract C07 turns a user string into an FTS5 expression. This module only
//! guarantees the shape of the index, refuses a column that is not indexed, and
//! binds the expression as a parameter so it can never become SQL.

use crate::db::Db;
use crate::error::StorageError;
use crate::store::{folder_code, read_message_row, summary_of, MessageFilter, MESSAGE_SELECT};
use mail_core::{AccountId, FolderKind, MessageSummary};
use rusqlite::{params, ToSql};

/// The four indexed columns of `messages_fts`. The HTML body is not one of them.
pub const FTS_COLUMNS: [&str; 4] = ["subject", "sender", "recipients", "plain"];

/// Quote a literal for an FTS5 phrase. Doubling a `"` is the whole escape rule;
/// without it a stray quote in a subject would change the query grammar.
pub fn fts_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// `sender:"github.com"` over one or more indexed columns.
pub fn fts_columns(columns: &[&str], text: &str) -> Result<String, StorageError> {
    let phrase = fts_escape(text);
    let mut parts = Vec::with_capacity(columns.len());
    for column in columns {
        if !FTS_COLUMNS.contains(column) {
            return Err(StorageError::Corrupt {
                column: "fts_column",
                value: (*column).to_string(),
            });
        }
        parts.push(format!("{column}:{phrase}"));
    }
    Ok(parts.join(" OR "))
}

impl Db {
    /// Ranked hits for an FTS5 expression, limited to one account. An empty
    /// expression matches nothing, which is what an empty free-text term means.
    pub fn search(
        &self,
        account: &AccountId,
        expression: &str,
        filter: &MessageFilter,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let account_text = account.as_str().to_string();
        let expression_text = expression.to_string();
        let mut bound: Vec<&dyn ToSql> = vec![&expression_text, &account_text];
        let mut sql = format!(
            "{MESSAGE_SELECT}
             JOIN messages_fts ON messages_fts.rowid = m.id
             WHERE messages_fts MATCH ?1 AND m.account_id = ?2"
        );
        let mut next = 3;
        if let Some(unread) = &filter.unread {
            sql.push_str(&format!(" AND m.unread = ?{next}"));
            bound.push(unread);
            next += 1;
        }
        if let Some(starred) = &filter.starred {
            sql.push_str(&format!(" AND m.starred = ?{next}"));
            bound.push(starred);
            next += 1;
        }
        let folder = filter.folder.map(folder_code);
        if let Some(kind) = &folder {
            sql.push_str(&format!(" AND m.folder = ?{next}"));
            bound.push(kind);
            next += 1;
        }
        sql.push_str(&format!(" ORDER BY rank LIMIT ?{next}"));
        bound.push(&limit);

        let mut stmt = self.connection().prepare(&sql)?;
        let rows = stmt.query_map(&*bound, read_message_row)?;
        let mut out = Vec::new();
        for row in rows {
            let row = row?;
            out.push(summary_of(account, &row)?);
        }
        Ok(out)
    }

    /// One folder, newest first, for the list panes.
    pub fn folder_summaries(
        &self,
        account: &AccountId,
        kind: FolderKind,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut stmt = self.connection().prepare(&format!(
            "{MESSAGE_SELECT} WHERE m.account_id = ?1 AND m.folder = ?2
             ORDER BY m.internal_date_ms DESC, m.remote_id LIMIT ?3"
        ))?;
        let rows = stmt.query_map(
            params![account.as_str(), folder_code(kind), limit],
            read_message_row,
        )?;
        let mut out = Vec::new();
        for row in rows {
            let row = row?;
            out.push(summary_of(account, &row)?);
        }
        Ok(out)
    }
}
