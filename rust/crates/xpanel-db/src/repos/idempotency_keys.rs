use crate::client::Db;
use crate::errors::SqliteResultExt;
use crate::validation::format_iso_ms;
use rusqlite::params;
use time::{Duration, OffsetDateTime};
use xpanel_core::Result;

/// How long a key keeps its change from running again.
pub const IDEMPOTENCY_KEY_TTL: Duration = Duration::hours(24);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdempotencyClaim {
    /// The key is new: the change may run.
    New,
    /// The same change: the status it ended with, or `None` when it did not finish.
    Same(Option<u16>),
    /// The key belongs to another change.
    Other,
}

/// Takes `key` for one change of a token; only the first caller gets `New`.
pub fn claim_idempotency_key(
    db: &Db,
    token_id: &str,
    key: &str,
    request_hash: &str,
) -> Result<IdempotencyClaim> {
    let now = OffsetDateTime::now_utc();
    let oldest = format_iso_ms(now - IDEMPOTENCY_KEY_TTL);
    let now = format_iso_ms(now);
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM idempotency_keys WHERE created_at < ?1",
            params![oldest],
        )
        .map_db()?;
        let added = tx
            .execute(
                "INSERT INTO idempotency_keys (token_id, key, request_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                params![token_id, key, request_hash, now],
            )
            .map_db()?;
        if added == 1 {
            return Ok(IdempotencyClaim::New);
        }
        let (hash, status): (String, Option<u16>) = tx
            .query_row(
                "SELECT request_hash, status FROM idempotency_keys WHERE token_id = ?1 AND key = ?2",
                params![token_id, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_db()?;
        Ok(if hash == request_hash {
            IdempotencyClaim::Same(status)
        } else {
            IdempotencyClaim::Other
        })
    })
}

/// Records how the change ended; `None` gives the key back, because nothing changed.
pub fn finish_idempotency_key(
    db: &Db,
    token_id: &str,
    key: &str,
    status: Option<u16>,
) -> Result<()> {
    db.transaction(|tx| {
        match status {
            Some(status) => tx.execute(
                "UPDATE idempotency_keys SET status = ?3 WHERE token_id = ?1 AND key = ?2",
                params![token_id, key, status],
            ),
            None => tx.execute(
                "DELETE FROM idempotency_keys WHERE token_id = ?1 AND key = ?2",
                params![token_id, key],
            ),
        }
        .map_db()?;
        Ok(())
    })
}
