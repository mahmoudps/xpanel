use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_validation};
use crate::validation::{
    assert_int_range, assert_ip, assert_iso_date, assert_line, format_iso_ms, now_iso, parse_iso_ms,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use time::Duration;
use uuid::Uuid;
use xpanel_core::{Id, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginSurface {
    Panel,
    Api,
    Webmail,
}

impl LoginSurface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Panel => "panel",
            Self::Api => "api",
            Self::Webmail => "webmail",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginAttemptRecord {
    pub id: i64,
    pub at: String,
    pub surface: LoginSurface,
    pub username: String,
    pub ip: String,
    pub success: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockoutRecord {
    pub id: Id,
    pub username: Option<String>,
    pub ip: Option<String>,
    pub failures: i64,
    pub reason: String,
    pub locked_until: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailureLimits {
    pub threshold: i64,
    pub window_ms: i64,
    pub lockout_duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginFailureInput {
    pub username: String,
    pub ip: String,
    pub limits: FailureLimits,
    pub ip_limits: Option<FailureLimits>,
    pub surface: LoginSurface,
    pub reason: Option<String>,
    pub now: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginFailureResult {
    pub username_failures: i64,
    pub ip_failures: i64,
    pub locked_until: Option<String>,
}

fn from_lockout_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LockoutRecord> {
    Ok(LockoutRecord {
        id: row.get(0)?,
        username: row.get(1)?,
        ip: row.get(2)?,
        failures: row.get(3)?,
        reason: row.get(4)?,
        locked_until: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn from_attempt_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LoginAttemptRecord> {
    let surface_str: String = row.get(2)?;
    let surface = match surface_str.as_str() {
        "api" => LoginSurface::Api,
        "webmail" => LoginSurface::Webmail,
        _ => LoginSurface::Panel,
    };
    let success: i64 = row.get(5)?;
    Ok(LoginAttemptRecord {
        id: row.get(0)?,
        at: row.get(1)?,
        surface,
        username: row.get(3)?,
        ip: row.get(4)?,
        success: success != 0,
        reason: row.get(6)?,
    })
}

fn record_login_attempt_tx(
    conn: &Connection,
    surface: LoginSurface,
    username: &str,
    ip: &str,
    success: bool,
    reason: Option<&str>,
    at: Option<&str>,
) -> Result<LoginAttemptRecord> {
    let uname = assert_line(username, 128, "username", false)?.to_ascii_lowercase();
    let clean_ip = assert_ip(ip, "ip")?;
    let clean_reason = reason
        .map(|r| assert_line(r, 255, "reason", true))
        .transpose()?;
    let stamp = match at {
        Some(s) => assert_iso_date(s, "at")?,
        None => now_iso(),
    };

    conn.query_row(
        "INSERT INTO login_attempts (at, surface, username, ip, success, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         RETURNING id, at, surface, username, ip, success, reason",
        params![
            stamp,
            surface.as_str(),
            uname,
            clean_ip,
            if success { 1i64 } else { 0i64 },
            clean_reason,
        ],
        from_attempt_row,
    )
    .map_db()
}

pub fn record_login_attempt(
    db: &Db,
    surface: LoginSurface,
    username: &str,
    ip: &str,
    success: bool,
    reason: Option<&str>,
    at: Option<&str>,
) -> Result<LoginAttemptRecord> {
    db.transaction(|tx| record_login_attempt_tx(tx, surface, username, ip, success, reason, at))
}

pub fn check_lockout(
    db: &Db,
    username: Option<&str>,
    ip: Option<&str>,
    now: Option<&str>,
) -> Result<Option<LockoutRecord>> {
    let uname = username
        .map(|u| u.trim().to_ascii_lowercase())
        .filter(|u| !u.is_empty());
    let clean_ip = ip.map(|raw| assert_ip(raw.trim(), "ip")).transpose()?;
    if uname.is_none() && clean_ip.is_none() {
        return Ok(None);
    }
    let at = match now {
        Some(s) => s.to_string(),
        None => now_iso(),
    };

    db.with_conn(|conn| {
        let mut hit: Option<LockoutRecord> = None;
        if let Some(ref u) = uname {
            hit = conn
                .query_row(
                    "SELECT id, username, ip, failures, reason, locked_until, created_at
                     FROM lockouts WHERE lower(username) = ?1 AND locked_until > ?2
                     ORDER BY locked_until DESC LIMIT 1",
                    params![u, at],
                    from_lockout_row,
                )
                .optional()
                .map_db()?;
        }
        if let Some(ref addr) = clean_ip {
            let ip_hit: Option<LockoutRecord> = conn
                .query_row(
                    "SELECT id, username, ip, failures, reason, locked_until, created_at
                     FROM lockouts WHERE ip = ?1 AND locked_until > ?2
                     ORDER BY locked_until DESC LIMIT 1",
                    params![addr, at],
                    from_lockout_row,
                )
                .optional()
                .map_db()?;
            if let Some(cand) = ip_hit {
                let replace = hit
                    .as_ref()
                    .is_none_or(|prev| cand.locked_until > prev.locked_until);
                if replace {
                    hit = Some(cand);
                }
            }
        }
        Ok(hit)
    })
}

fn replace_lockout_tx(
    conn: &Connection,
    username: Option<&str>,
    ip: Option<&str>,
    failures: i64,
    reason: &str,
    locked_until: &str,
    created_at: &str,
) -> Result<LockoutRecord> {
    if let Some(u) = username {
        conn.execute(
            "DELETE FROM lockouts WHERE lower(username) = ?1",
            params![u],
        )
        .map_db()?;
    } else if let Some(addr) = ip {
        conn.execute("DELETE FROM lockouts WHERE ip = ?1", params![addr])
            .map_db()?;
    }
    let id = Uuid::new_v4().to_string();
    conn.query_row(
        "INSERT INTO lockouts (id, username, ip, failures, reason, locked_until, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         RETURNING id, username, ip, failures, reason, locked_until, created_at",
        params![id, username, ip, failures, reason, locked_until, created_at],
        from_lockout_row,
    )
    .map_db()
}

pub fn upsert_lockout(
    db: &Db,
    username: Option<&str>,
    ip: Option<&str>,
    failures: i64,
    reason: &str,
    locked_until: &str,
) -> Result<LockoutRecord> {
    if username.is_some() == ip.is_some() {
        return Err(fail_validation(
            "lockout must target either username or ip, not both",
        ));
    }
    let uname = username
        .map(|u| assert_line(u, 128, "username", false).map(|s| s.to_ascii_lowercase()))
        .transpose()?;
    let clean_ip = ip.map(|addr| assert_ip(addr.trim(), "ip")).transpose()?;
    let failures = assert_int_range(failures, 0, 1_000_000, "failures")?;
    let clean_reason = assert_line(reason, 255, "reason", true)?;
    let locked_until = assert_iso_date(locked_until, "lockedUntil")?;
    let now = now_iso();

    db.transaction(|tx| {
        replace_lockout_tx(
            tx,
            uname.as_deref(),
            clean_ip.as_deref(),
            failures,
            &clean_reason,
            &locked_until,
            &now,
        )
    })
}

pub fn clear_lockout(db: &Db, username: Option<&str>, ip: Option<&str>) -> Result<usize> {
    let uname = username
        .map(|u| u.trim().to_ascii_lowercase())
        .filter(|u| !u.is_empty());
    let clean_ip = ip.map(|raw| assert_ip(raw.trim(), "ip")).transpose()?;

    db.transaction(|tx| {
        let mut cleared = 0usize;
        if let Some(ref u) = uname {
            tx.execute(
                "DELETE FROM login_failure_counters WHERE subject_kind = 'username' AND subject_value = ?1",
                params![u],
            )
            .map_db()?;
            cleared += tx
                .execute("DELETE FROM lockouts WHERE lower(username) = ?1", params![u])
                .map_db()?;
        }
        if let Some(ref addr) = clean_ip {
            tx.execute(
                "DELETE FROM login_failure_counters WHERE subject_kind = 'ip' AND subject_value = ?1",
                params![addr],
            )
            .map_db()?;
            cleared += tx
                .execute("DELETE FROM lockouts WHERE ip = ?1", params![addr])
                .map_db()?;
        }
        Ok(cleared)
    })
}

struct FailurePolicy {
    threshold: i64,
    window_ms: i64,
    now: String,
    locked_until: String,
}

fn build_policy(limits: FailureLimits, now: &str) -> Result<FailurePolicy> {
    let threshold = assert_int_range(limits.threshold, 1, 1_000_000, "threshold")?;
    let window_ms = assert_int_range(limits.window_ms, 1, 604_800_000, "windowMs")?;
    let duration_ms = assert_int_range(
        limits.lockout_duration_ms,
        1,
        604_800_000,
        "lockoutDurationMs",
    )?;
    let now_dt = parse_iso_ms(now, "now")?;
    let locked_until = format_iso_ms(now_dt + Duration::milliseconds(duration_ms));
    Ok(FailurePolicy {
        threshold,
        window_ms,
        now: now.to_string(),
        locked_until,
    })
}

fn advance_failure_counter_tx(
    conn: &Connection,
    kind: &str,
    value: &str,
    policy: &FailurePolicy,
) -> Result<(i64, Option<String>)> {
    let lock_col = if kind == "username" {
        "lower(username)"
    } else {
        "ip"
    };
    let lock: Option<LockoutRecord> = conn
        .query_row(
            &format!(
                "SELECT id, username, ip, failures, reason, locked_until, created_at
                 FROM lockouts WHERE {lock_col} = ?1"
            ),
            params![value],
            from_lockout_row,
        )
        .optional()
        .map_db()?;

    if let Some(ref l) = lock
        && l.locked_until > policy.now
    {
        return Ok((l.failures, Some(l.locked_until.clone())));
    }

    let current: Option<(i64, String)> = conn
        .query_row(
            "SELECT failures, window_started_at
             FROM login_failure_counters WHERE subject_kind = ?1 AND subject_value = ?2",
            params![kind, value],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_db()?;

    let now_dt = parse_iso_ms(&policy.now, "now")?;
    let (failures, started_at) = match current {
        Some((prev_failures, prev_start_raw)) if lock.is_none() => {
            let prev_start_iso = assert_iso_date(&prev_start_raw, "failure window start")?;
            let prev_dt = parse_iso_ms(&prev_start_iso, "failure window start")?;
            let elapsed_ms = (now_dt - prev_dt).whole_milliseconds();
            if elapsed_ms >= i128::from(policy.window_ms) {
                (1, policy.now.clone())
            } else {
                (prev_failures + 1, prev_start_iso)
            }
        }
        _ => (1, policy.now.clone()),
    };

    if lock.is_some() {
        conn.execute(
            &format!("DELETE FROM lockouts WHERE {lock_col} = ?1"),
            params![value],
        )
        .map_db()?;
    }

    conn.execute(
        "INSERT INTO login_failure_counters (subject_kind, subject_value, failures, window_started_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (subject_kind, subject_value) DO UPDATE SET
           failures = excluded.failures,
           window_started_at = excluded.window_started_at",
        params![kind, value, failures, started_at],
    )
    .map_db()?;

    if failures < policy.threshold {
        return Ok((failures, None));
    }

    replace_lockout_tx(
        conn,
        if kind == "username" {
            Some(value)
        } else {
            None
        },
        if kind == "ip" { Some(value) } else { None },
        failures,
        "excessive_failed_logins",
        &policy.locked_until,
        &policy.now,
    )?;

    Ok((failures, Some(policy.locked_until.clone())))
}

pub fn record_login_failure(db: &Db, input: &LoginFailureInput) -> Result<LoginFailureResult> {
    let trimmed = assert_line(&input.username, 128, "username", false)?
        .trim()
        .to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err(fail_validation("username must not be empty"));
    }
    let ip = assert_ip(&input.ip, "ip")?;
    let now = match input.now.as_deref() {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    let user_policy = build_policy(input.limits, &now)?;
    let ip_policy = build_policy(input.ip_limits.unwrap_or(input.limits), &now)?;

    db.transaction(|tx| {
        record_login_attempt_tx(
            tx,
            input.surface,
            &trimmed,
            &ip,
            false,
            input.reason.as_deref(),
            Some(&now),
        )?;
        let (user_failures, user_locked) =
            advance_failure_counter_tx(tx, "username", &trimmed, &user_policy)?;
        let (ip_failures, ip_locked) = advance_failure_counter_tx(tx, "ip", &ip, &ip_policy)?;
        let locked_until = match (user_locked, ip_locked) {
            (Some(a), Some(b)) => Some(if a >= b { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        Ok(LoginFailureResult {
            username_failures: user_failures,
            ip_failures,
            locked_until,
        })
    })
}

pub fn list_lockouts(db: &Db, now: Option<&str>) -> Result<Vec<LockoutRecord>> {
    let at = match now {
        Some(s) => s.to_string(),
        None => now_iso(),
    };
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT id, username, ip, failures, reason, locked_until, created_at
                 FROM lockouts WHERE locked_until > ?1 ORDER BY locked_until DESC",
            )
            .map_db()?;
        let rows = stmt.query_map(params![at], from_lockout_row).map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}
