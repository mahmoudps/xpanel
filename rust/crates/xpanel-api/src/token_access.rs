//! Identity and domain restrictions on bearer credentials. The account principal alone never
//! identifies a team member or proves that a mailbox still exists.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use xpanel_contract::Role;
use xpanel_core::{
    Account, AccountStatus, EntryPoint, ErrorCode, Principal, TeamPrincipal, TeamRole, authz,
};
use xpanel_db::repos::{
    api_tokens::{ApiTokenRecord, TokenDomain, TokenSubject},
    mailbox_sessions::get_mailbox_session,
    team::get_team_credential,
};
use xpanel_state::{StoredServiceUser, TeamMemberStatus};

use crate::AppState;
use crate::config::is_mailbox_principal_username;
use crate::routes::{ApiError, AppResult, CallerContext, is_canonical_uuid};
use crate::session::{now_ms, parse_iso_ms, sha256_hex, unseal_mailbox_password};

fn denied() -> ApiError {
    ApiError::unchanged(
        ErrorCode::Forbidden,
        "the API token issuer is no longer authorized",
    )
}

fn unavailable(_: tokio::task::JoinError) -> ApiError {
    ApiError::unchanged(ErrorCode::ServiceUnavailable, "token lookup failed")
}

fn unexpired(expiry: Option<&str>) -> bool {
    expiry.is_none_or(|date| parse_iso_ms(date).is_some_and(|time| time > now_ms()))
}

impl CallerContext {
    pub(crate) fn token_role(&self) -> Role {
        match self.principal {
            Principal::Root { .. } => Role::Root,
            Principal::Reseller { .. } => Role::Reseller,
            Principal::User { .. } if self.is_mailbox => Role::Mailbox,
            Principal::User { .. } if self.team.is_some() => Role::Team,
            Principal::User { .. } => Role::User,
        }
    }

    pub(crate) fn token_team_roles(&self) -> &[TeamRole] {
        self.team.as_ref().map_or(&[], |t| t.roles.as_slice())
    }

    pub(crate) fn token_username(&self) -> &str {
        self.team
            .as_ref()
            .map(|t| t.login.as_str())
            .or(self.mailbox.as_deref())
            .unwrap_or_else(|| self.username())
    }

    /// The team exception applies only to the member's own credentials.
    pub(crate) fn manages_own_tokens(&self) -> bool {
        self.mfa_verified
            && !self.force_password_change
            && (self.in_person()
                || (self.team.is_some()
                    && self.session_id.is_some()
                    && !self.cli_peer
                    && self.impersonator.is_none()
                    && self.api_token_id.is_none()))
    }

    pub(crate) fn owns_token_subject(&self, subject: &TokenSubject) -> bool {
        match subject {
            TokenSubject::Principal => self.team.is_none() && !self.is_mailbox,
            TokenSubject::Team {
                member_id,
                account_id,
                ..
            } => {
                self.team
                    .as_ref()
                    .is_some_and(|team| team.id == *member_id && team.account_id == *account_id)
                    && self.account_id() == Some(account_id.as_str())
            }
            TokenSubject::Mailbox {
                service_user_id,
                account_id,
                ..
            } => {
                self.is_mailbox
                    && self.mailbox_user_id.as_deref() == Some(service_user_id.as_str())
                    && self.account_id() == Some(account_id.as_str())
            }
        }
    }
}

impl AppState {
    async fn team_binding(
        &self,
        account: &Account,
        id: &str,
    ) -> AppResult<(TeamPrincipal, TokenSubject)> {
        let db = self.require_db()?;
        let store = self.store.clone();
        let mid = id.to_owned();
        let aid = account.id.clone();
        let (file, credential) = tokio::task::spawn_blocking(move || {
            Ok::<_, xpanel_core::XpanelError>((
                store.get_account_team(&aid)?,
                get_team_credential(&db, &mid)?,
            ))
        })
        .await
        .map_err(unavailable)?
        .map_err(ApiError::from_xpanel)?;
        let member = file
            .members
            .into_iter()
            .find(|m| {
                m.id == id
                    && m.status == TeamMemberStatus::Active
                    && !m.roles.is_empty()
                    && unexpired(m.expires_at.as_deref())
            })
            .ok_or_else(denied)?;
        let password_set_at = credential
            .filter(|c| c.account_id == account.id && c.password_hash.is_some())
            .and_then(|c| c.password_set_at)
            .ok_or_else(denied)?;
        let subject = TokenSubject::Team {
            member_id: member.id.clone(),
            account_id: account.id.clone(),
            roles: member.roles.clone(),
            changed_at: member.updated_at,
            password_set_at,
        };
        Ok((
            TeamPrincipal {
                kind: "team".to_owned(),
                id: member.id,
                login: format!("{}@{}", member.username, account.primary_domain),
                username: member.username,
                account_id: account.id.clone(),
                roles: member.roles,
            },
            subject,
        ))
    }

    /// A keyed revision changes on a password reset, a login change or a server secret rotation.
    /// No password, password verifier or sealed session value is copied into the token store.
    fn mailbox_binding(
        &self,
        caller: &CallerContext,
        user: &StoredServiceUser,
    ) -> AppResult<TokenSubject> {
        let login_hash = sha256_hex(&format!("mailbox:{}", user.login));
        if caller.account_id() != Some(user.account_id.as_str())
            || caller.username() != format!("mbx{}", &login_hash[..28])
            || !user.services.email
            || self.server_secret().is_empty()
        {
            return Err(denied());
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(self.server_secret().as_bytes())
            .map_err(|_| denied())?;
        mac.update(b"xpanel-mailbox-grant\0");
        mac.update(user.id.as_bytes());
        mac.update(user.password_hash.as_bytes());
        Ok(TokenSubject::Mailbox {
            account_id: user.account_id.clone(),
            service_user_id: user.id.clone(),
            revision: hex::encode(mac.finalize().into_bytes()),
        })
    }

    pub(crate) async fn issuance_subject(&self, caller: &CallerContext) -> AppResult<TokenSubject> {
        if !caller.manages_own_tokens() {
            return Err(denied());
        }
        if let Some(team) = &caller.team {
            let account = self
                .assert_can_access_account(caller, &team.account_id, "api_tokens.create", true)
                .await?;
            let (live, subject) = self.team_binding(&account, &team.id).await?;
            if live != *team {
                return Err(denied());
            }
            return Ok(subject);
        }
        if !caller.is_mailbox {
            return Ok(TokenSubject::Principal);
        }
        let db = self.require_db()?;
        let sid = caller.session_id.clone().ok_or_else(denied)?;
        let binding = tokio::task::spawn_blocking(move || get_mailbox_session(&db, &sid))
            .await
            .map_err(unavailable)?
            .map_err(ApiError::from_xpanel)?
            .filter(|m| {
                Some(m.mailbox.as_str()) == caller.mailbox.as_deref()
                    && Some(m.service_user_id.as_str()) == caller.mailbox_user_id.as_deref()
                    && Some(m.account_id.as_str()) == caller.account_id()
            })
            .ok_or_else(denied)?;
        let user = self
            .find_service_user_by_login(&binding.mailbox)
            .await?
            .filter(|u| u.id == binding.service_user_id)
            .ok_or_else(denied)?;
        let sealed = binding.sealed_password.ok_or_else(denied)?;
        let password = unseal_mailbox_password(&sealed, self.server_secret())?;
        if !crate::auth::verify_service_password(&password, &user.password_hash).await? {
            return Err(denied());
        }
        self.mailbox_binding(caller, &user)
    }

    pub(crate) async fn authorize_token_subject(
        &self,
        caller: &mut CallerContext,
        token: &ApiTokenRecord,
        path: &str,
        method: &str,
    ) -> AppResult<()> {
        if caller.force_password_change || token.scopes.is_empty() {
            return Err(denied());
        }
        let own_route = authz::is_token_self_route(path, method);
        if let TokenSubject::Mailbox {
            service_user_id, ..
        } = &token.subject
        {
            if self.entry_point() != Some(EntryPoint::Xmail)
                || !token.accounts.is_empty()
                || !token.domains.is_empty()
                || (!own_route && !authz::mailbox_token_route(path))
            {
                return Err(denied());
            }
            let store = self.store.clone();
            let id = service_user_id.clone();
            let user = tokio::task::spawn_blocking(move || store.get_service_user(&id))
                .await
                .map_err(unavailable)?
                .map_err(ApiError::from_xpanel)?
                .ok_or_else(denied)?;
            if self.mailbox_binding(caller, &user)? != token.subject {
                return Err(denied());
            }
            caller.is_mailbox = true;
            caller.mailbox = Some(user.login);
            caller.mailbox_user_id = Some(user.id);
            self.authorize_mailbox(caller, &["api-tokens"]).await?;
            return Ok(());
        }
        if is_mailbox_principal_username(caller.username())
            || self.entry_point() == Some(EntryPoint::Xmail)
        {
            return Err(denied());
        }
        if let Some(account_id) = caller.account_id() {
            let account = self
                .assert_can_access_account(caller, account_id, "api_tokens.use", true)
                .await?;
            if account.username != caller.username()
                || self.entry_point() != Some(EntryPoint::Xpanel)
            {
                return Err(denied());
            }
            self.assert_account_features(caller, &account, &["api-tokens"])
                .await?;
            if let TokenSubject::Team { member_id, .. } = &token.subject {
                self.assert_account_features(caller, &account, &["manage-team"])
                    .await?;
                let (team, live) = self.team_binding(&account, member_id).await?;
                if live != token.subject {
                    return Err(denied());
                }
                authz::assert_team_request_allowed(&team, path, method)
                    .map_err(ApiError::from_xpanel)?;
                caller.team = Some(team);
            }
        }
        if !caller.owns_token_subject(&token.subject) {
            return Err(denied());
        }
        if !token.domains.is_empty() && !own_route {
            let target = authz::token_domain_target(path, method).ok_or_else(domain_denied)?;
            let domain = self.token_domain(caller, target).await?;
            if !token.domains.contains(&domain) {
                return Err(domain_denied());
            }
        }
        Ok(())
    }

    pub(crate) async fn token_domain(
        &self,
        caller: &CallerContext,
        target: &str,
    ) -> AppResult<TokenDomain> {
        let store = self.store.clone();
        let target = target.to_owned();
        let domain = tokio::task::spawn_blocking(move || {
            if is_canonical_uuid(&target) {
                store.get_domain_by_id(&target)
            } else {
                store.get_domain(&target)
            }
        })
        .await
        .map_err(unavailable)?
        .map_err(ApiError::from_xpanel)?
        .filter(|d| !d.suspended && unexpired(d.expires_at.as_deref()))
        .ok_or_else(domain_denied)?;
        let account = self
            .assert_can_access_account(caller, &domain.account_id, "api_tokens.domain", true)
            .await?;
        if account.status != AccountStatus::Active {
            return Err(domain_denied());
        }
        Ok(TokenDomain {
            id: domain.id,
            account_id: account.id,
        })
    }
}

fn domain_denied() -> ApiError {
    ApiError::unchanged(
        ErrorCode::Forbidden,
        "this API token requires an authorized domain",
    )
}
