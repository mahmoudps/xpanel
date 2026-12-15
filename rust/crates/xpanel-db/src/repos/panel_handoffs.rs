use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_validation};
use crate::validation::{
    assert_id, assert_iso_date, assert_line, assert_sha256_hex, format_iso_ms, now_iso,
    parse_iso_ms,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use time::Duration;
use xpanel_core::{Id, Result};

pub const PANEL_HANDOFF_TTL_MS: i64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelHandoffAudience {
    Xpanel,
    Xmail,
}

impl PanelHandoffAudience {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xpanel => "xpanel",
            Self::Xmail => "xmail",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelHandoffLanding {
    Home,
    Calendar,
    Contacts,
}

impl PanelHandoffLanding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Calendar => "calendar",
            Self::Contacts => "contacts",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelHandoffIssuerEntryPoint {
    Xwhm,
    Xpanel,
}

impl PanelHandoffIssuerEntryPoint {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xwhm => "xwhm",
            Self::Xpanel => "xpanel",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PanelHandoffTarget {
    AccountOwner {
        #[serde(rename = "accountId")]
        account_id: Id,
        #[serde(rename = "principalId")]
        principal_id: Id,
    },
    Mailbox {
        #[serde(rename = "accountId")]
        account_id: Id,
        #[serde(rename = "serviceUserId")]
        service_user_id: Id,
        mailbox: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelHandoffIssuer {
    pub principal_id: Id,
    pub entry_point: PanelHandoffIssuerEntryPoint,
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_member_id: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelHandoffRecord {
    pub token_hash: String,
    pub audience: PanelHandoffAudience,
    pub target: PanelHandoffTarget,
    pub landing: PanelHandoffLanding,
    pub issuer: PanelHandoffIssuer,
    pub created_at: String,
    pub expires_at: String,
    pub consumed_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelHandoffRefusal {
    Unknown,
    Expired,
    Consumed,
    Audience,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsumePanelHandoffResult {
    Consumed(Box<PanelHandoffRecord>),
    Refused(PanelHandoffRefusal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuePanelHandoffInput {
    pub token_hash: String,
    pub audience: PanelHandoffAudience,
    pub target: PanelHandoffTarget,
    pub landing: PanelHandoffLanding,
    pub issuer: PanelHandoffIssuer,
}

const HANDOFF_COLS: &str = "token_hash, audience, target_kind, target_account_id, target_principal_id, target_service_user_id, target_mailbox, landing, issuer_principal_id, issuer_entry_point, issuer_team_member_id, issuer_login, created_at, expires_at, consumed_at";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PanelHandoffRecord> {
    let audience_s: String = row.get(1)?;
    let audience = if audience_s == "xpanel" {
        PanelHandoffAudience::Xpanel
    } else {
        PanelHandoffAudience::Xmail
    };
    let target_kind: String = row.get(2)?;
    let target_account_id: String = row.get(3)?;
    let target_principal_id: Option<String> = row.get(4)?;
    let target_service_user_id: Option<String> = row.get(5)?;
    let target_mailbox: Option<String> = row.get(6)?;
    let target = if target_kind == "account-owner" {
        PanelHandoffTarget::AccountOwner {
            account_id: target_account_id,
            principal_id: target_principal_id.unwrap_or_default(),
        }
    } else {
        PanelHandoffTarget::Mailbox {
            account_id: target_account_id,
            service_user_id: target_service_user_id.unwrap_or_default(),
            mailbox: target_mailbox.unwrap_or_default(),
        }
    };
    let landing_s: String = row.get(7)?;
    let landing = match landing_s.as_str() {
        "calendar" => PanelHandoffLanding::Calendar,
        "contacts" => PanelHandoffLanding::Contacts,
        _ => PanelHandoffLanding::Home,
    };
    let entry_s: String = row.get(9)?;
    let entry_point = if entry_s == "xwhm" {
        PanelHandoffIssuerEntryPoint::Xwhm
    } else {
        PanelHandoffIssuerEntryPoint::Xpanel
    };
    Ok(PanelHandoffRecord {
        token_hash: row.get(0)?,
        audience,
        target,
        landing,
        issuer: PanelHandoffIssuer {
            principal_id: row.get(8)?,
            entry_point,
            login: row.get(11)?,
            team_member_id: row.get(10)?,
        },
        created_at: row.get(12)?,
        expires_at: row.get(13)?,
        consumed_at: row.get(14)?,
    })
}

fn purge_expired_tx(conn: &Connection, now: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM panel_handoffs WHERE expires_at <= ?1",
        params![now],
    )
    .map_db()?;
    Ok(())
}

pub fn issue_panel_handoff(
    db: &Db,
    input: &IssuePanelHandoffInput,
    now: Option<&str>,
) -> Result<PanelHandoffRecord> {
    let token_hash = assert_sha256_hex(&input.token_hash, "tokenHash")?;
    let (target_kind, account_id, principal_id, service_user_id, mailbox) = match &input.target {
        PanelHandoffTarget::AccountOwner {
            account_id,
            principal_id,
        } => (
            "account-owner",
            assert_id(account_id, "targetAccountId")?,
            Some(assert_id(principal_id, "targetPrincipalId")?),
            None,
            None,
        ),
        PanelHandoffTarget::Mailbox {
            account_id,
            service_user_id,
            mailbox,
        } => (
            "mailbox",
            assert_id(account_id, "targetAccountId")?,
            None,
            Some(assert_id(service_user_id, "targetServiceUserId")?),
            Some(assert_line(mailbox, 254, "targetMailbox", false)?.to_ascii_lowercase()),
        ),
    };
    let issuer_id = assert_id(&input.issuer.principal_id, "issuerPrincipalId")?;
    let team_member_id = input
        .issuer
        .team_member_id
        .as_deref()
        .map(|id| assert_id(id, "issuerTeamMemberId"))
        .transpose()?;
    let login = assert_line(&input.issuer.login, 254, "issuerLogin", false)?;
    let created_at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    let created_dt = parse_iso_ms(&created_at, "createdAt")?;
    let expires_at = format_iso_ms(created_dt + Duration::milliseconds(PANEL_HANDOFF_TTL_MS));

    db.transaction(|tx| {
        purge_expired_tx(tx, &created_at)?;
        tx.query_row(
            &format!(
                "INSERT INTO panel_handoffs (
                   token_hash, audience, target_kind, target_account_id, target_principal_id,
                   target_service_user_id, target_mailbox, landing, issuer_principal_id,
                   issuer_entry_point, issuer_team_member_id, issuer_login, created_at, expires_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 RETURNING {HANDOFF_COLS}"
            ),
            params![
                token_hash,
                input.audience.as_str(),
                target_kind,
                account_id,
                principal_id,
                service_user_id,
                mailbox,
                input.landing.as_str(),
                issuer_id,
                input.issuer.entry_point.as_str(),
                team_member_id,
                login,
                created_at,
                expires_at,
            ],
            from_row,
        )
        .map_db()
    })
}

pub fn consume_panel_handoff(
    db: &Db,
    token_hash: &str,
    audience: PanelHandoffAudience,
    now: Option<&str>,
) -> Result<ConsumePanelHandoffResult> {
    if token_hash.len() != 64 || !token_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(ConsumePanelHandoffResult::Refused(
            PanelHandoffRefusal::Unknown,
        ));
    }
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    let lower = token_hash.to_ascii_lowercase();
    if lower != token_hash {
        // Schema matches exact lowercase hex
        return Ok(ConsumePanelHandoffResult::Refused(
            PanelHandoffRefusal::Unknown,
        ));
    }
    if token_hash.is_empty() {
        return Err(fail_validation("tokenHash required"));
    }

    db.transaction(|tx| {
        let updated = tx
            .query_row(
                &format!(
                    "UPDATE panel_handoffs SET consumed_at = ?1
                     WHERE token_hash = ?2 AND audience = ?3 AND consumed_at IS NULL AND expires_at > ?1
                     RETURNING {HANDOFF_COLS}"
                ),
                params![at, token_hash, audience.as_str()],
                from_row,
            )
            .optional()
            .map_db()?;
        if let Some(rec) = updated {
            purge_expired_tx(tx, &at)?;
            return Ok(ConsumePanelHandoffResult::Consumed(Box::new(rec)));
        }

        let existing = tx
            .query_row(
                &format!("SELECT {HANDOFF_COLS} FROM panel_handoffs WHERE token_hash = ?1"),
                params![token_hash],
                from_row,
            )
            .optional()
            .map_db()?;
        purge_expired_tx(tx, &at)?;
        let Some(ex) = existing else {
            return Ok(ConsumePanelHandoffResult::Refused(
                PanelHandoffRefusal::Unknown,
            ));
        };
        if ex.audience != audience {
            return Ok(ConsumePanelHandoffResult::Refused(
                PanelHandoffRefusal::Audience,
            ));
        }
        if ex.consumed_at.is_some() {
            Ok(ConsumePanelHandoffResult::Refused(
                PanelHandoffRefusal::Consumed,
            ))
        } else {
            Ok(ConsumePanelHandoffResult::Refused(
                PanelHandoffRefusal::Expired,
            ))
        }
    })
}
