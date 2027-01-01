//! Identity and domain restrictions on bearer credentials. The account principal alone never
//! identifies a team member or proves that a mailbox still exists.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use xpanel_contract::Role;
use xpanel_core::{
    Account, AccountStatus, EntryPoint, ErrorCode, Principal, TeamPrincipal, TeamRole, authz,
    authz::{ResellerAcl, RoutePolicy},
};
use xpanel_db::repos::{
    api_tokens::{ApiTokenRecord, TokenDomain, TokenSubject},
    mailbox_sessions::get_mailbox_session,
    principals::{PrincipalKind, find_principal_by_username},
    team::get_team_credential,
};
use xpanel_state::{StoredServiceUser, TeamMemberStatus};

use crate::AppState;
use crate::config::is_mailbox_principal_username;
use crate::routes::{ApiError, AppResult, CallerContext, is_canonical_uuid};
use crate::session::{mailbox_principal_username, unseal_mailbox_password};

fn denied() -> ApiError {
    ApiError::unchanged(
        ErrorCode::Forbidden,
        "the API token issuer is no longer authorized",
    )
}

/// The password given at the installation or by an administrator still waits for its user's own.
fn password_first(root: bool) -> ApiError {
    let message = if root {
        format!(
            "an API token works only after root has a new password; set one in xWHM, or on the server with this command: {}",
            xpanel_core::protocol::ROOT_PASSWORD_COMMAND
        )
    } else {
        "an API token works only after its user has a new password".to_owned()
    };
    let mut e = ApiError::unchanged(ErrorCode::PreconditionFailed, message);
    let reason = serde_json::json!("password_change_required");
    e.detail.insert("reason".to_owned(), reason);
    e
}

fn unavailable(_: tokio::task::JoinError) -> ApiError {
    ApiError::unchanged(ErrorCode::ServiceUnavailable, "token lookup failed")
}

fn assert_token_scope(scopes: &[String], policy: &RoutePolicy, method: &str) -> AppResult<()> {
    let scope = authz::required_scope(policy, method);
    if authz::has_api_scope(scopes, &scope) {
        return Ok(());
    }
    Err(ApiError::unchanged(
        ErrorCode::Forbidden,
        format!("the API token lacks the {scope} scope"),
    ))
}

/// What the key or the team roles of `caller` say about another request.
fn also_allowed(caller: &CallerContext, path: &str, method: &str) -> AppResult<RoutePolicy> {
    let policy = authz::policy_for_request(path, method).map_err(ApiError::from_xpanel)?;
    if caller.api_token_id.is_some() {
        assert_token_scope(&caller.scopes, &policy, method)?;
    }
    if let Some(team) = &caller.team {
        authz::assert_team_request_allowed(team, path, method).map_err(ApiError::from_xpanel)?;
    }
    Ok(policy)
}

/// Whether an end date is still ahead; a date nobody can read has passed.
pub(crate) fn unexpired(expiry: Option<&str>) -> bool {
    expiry.is_none_or(|date| {
        xpanel_state::parse_iso_utc(date, "expiresAt")
            .is_ok_and(|end| end > xpanel_state::now_iso_utc())
    })
}

/// Whether a team member may use the account now: not suspended, and before its end date.
pub(crate) fn member_admitted(member: &xpanel_state::TeamMember) -> bool {
    member.status == TeamMemberStatus::Active && unexpired(member.expires_at.as_deref())
}

/// The root sign-in of that name, for work the server does on its word; `None` when it is gone.
pub(crate) async fn root_caller(state: &AppState, username: &str) -> Option<CallerContext> {
    let db = state.db.clone()?;
    let username = username.to_owned();
    let root = tokio::task::spawn_blocking(move || find_principal_by_username(&db, &username))
        .await
        .ok()?
        .ok()??;
    if root.disabled || root.kind != PrincipalKind::Root {
        return None;
    }
    Some(CallerContext {
        principal: Principal::Root {
            id: root.id,
            username: root.username,
        },
        team: None,
        session_id: None,
        api_token_id: None,
        scopes: vec!["*".to_owned()],
        token_accounts: Vec::new(),
        token_domains: Vec::new(),
        mailbox_user_id: None,
        mfa_verified: true,
        force_password_change: false,
        totp_enabled: false,
        is_mailbox: false,
        mailbox: None,
        impersonator: None,
        cli_peer: false,
        ip: None,
    })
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
            TokenSubject::Principal { reseller } => {
                self.team.is_none()
                    && !self.is_mailbox
                    && *reseller == self.principal.is_account_reseller()
            }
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
            .find(|m| m.id == id && !m.roles.is_empty() && member_admitted(m))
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
        if caller.account_id() != Some(user.account_id.as_str())
            || caller.username() != mailbox_principal_username(&user.login)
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
            // A command of the server's shell needs no password, but the key it makes does.
            let (db, id) = (self.require_db()?, caller.principal_id().to_owned());
            let issuer = tokio::task::spawn_blocking(move || {
                xpanel_db::repos::principals::get_principal(&db, &id)
            })
            .await
            .map_err(unavailable)?
            .map_err(ApiError::from_xpanel)?;
            if issuer.is_some_and(|p| p.force_password_change) {
                return Err(password_first(caller.is_root()));
            }
            return Ok(TokenSubject::Principal {
                reseller: caller.principal.is_account_reseller(),
            });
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

    /// Refuses a reseller what root did not grant it: its saved record must be active and hold the
    /// privilege `acl` the route needs. Every other caller passes.
    pub(crate) async fn assert_reseller_privilege(
        &self,
        principal: &Principal,
        acl: Option<ResellerAcl>,
    ) -> AppResult<()> {
        let Principal::Reseller { id, username, .. } = principal else {
            return Ok(());
        };
        let (store, id) = (self.store.clone(), id.clone());
        let reseller = tokio::task::spawn_blocking(move || store.get_reseller(&id))
            .await
            .map_err(unavailable)?
            .map_err(ApiError::from_xpanel)?
            .filter(|r| r.username == *username && !r.suspended.unwrap_or(false))
            .ok_or_else(denied)?;
        if acl.is_some_and(|acl| !reseller.holds(acl)) {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "your reseller privileges do not include this action",
            ));
        }
        Ok(())
    }

    /// For a request that also does the work of another one: the caller must be allowed that too.
    pub(crate) async fn assert_may_also(
        &self,
        caller: &CallerContext,
        path: &str,
        method: &str,
    ) -> AppResult<()> {
        let policy = also_allowed(caller, path, method)?;
        self.assert_reseller_privilege(&caller.principal, policy.acl)
            .await
    }

    pub(crate) async fn authorize_token_subject(
        &self,
        caller: &mut CallerContext,
        token: &ApiTokenRecord,
        path: &str,
        method: &str,
    ) -> AppResult<()> {
        if caller.force_password_change {
            return Err(password_first(caller.is_root()));
        }
        if token.scopes.is_empty() {
            return Err(denied());
        }
        let own_route = authz::is_token_self_route(path, method);
        let policy = if own_route {
            None
        } else {
            let policy = authz::policy_for_request(path, method).map_err(ApiError::from_xpanel)?;
            if policy.root_only && !caller.is_root() {
                return Err(denied());
            }
            assert_token_scope(&token.scopes, &policy, method)?;
            if !token.accounts.is_empty() && token.domains.is_empty() {
                self.assert_token_account_path(&token.accounts, path)
                    .await?;
            }
            Some(policy)
        };
        self.assert_reseller_privilege(&caller.principal, policy.as_ref().and_then(|p| p.acl))
            .await?;
        let mut tools = vec!["api-tokens"];
        if let Some(policy) = &policy {
            tools.extend(policy.tool_ids.iter().map(String::as_str));
        }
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
            self.authorize_mailbox(caller, &tools).await?;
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
            if matches!(token.subject, TokenSubject::Team { .. }) {
                tools.push("manage-team");
            }
            self.assert_account_features(caller, &account, &tools)
                .await?;
            if let TokenSubject::Team { member_id, .. } = &token.subject {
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
            // DNS zones have their own ownership. Even a root grant must still match both.
            if path.starts_with("/api/dns/zones/") {
                let store = self.store.clone();
                let name = target.to_owned();
                let zone = tokio::task::spawn_blocking(move || store.get_zone(&name))
                    .await
                    .map_err(unavailable)?
                    .map_err(ApiError::from_xpanel)?
                    .ok_or_else(domain_denied)?;
                if zone.account_id.as_deref() != Some(&domain.account_id) {
                    return Err(domain_denied());
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_of_another_request_needs_its_scope_and_role() {
        let caller = |token: Option<&str>, scopes: &[&str], role: Option<TeamRole>| CallerContext {
            principal: Principal::User {
                id: "u1".to_owned(),
                username: "alice".to_owned(),
                account_id: "a1".to_owned(),
            },
            team: role.map(|role| TeamPrincipal {
                kind: "team".to_owned(),
                id: "m1".to_owned(),
                username: "alice".to_owned(),
                login: "tom@alice.test".to_owned(),
                account_id: "a1".to_owned(),
                roles: vec![role],
            }),
            session_id: None,
            api_token_id: token.map(str::to_owned),
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            token_accounts: Vec::new(),
            token_domains: Vec::new(),
            mailbox_user_id: None,
            mfa_verified: true,
            force_password_change: false,
            totp_enabled: false,
            is_mailbox: false,
            mailbox: None,
            impersonator: None,
            cli_peer: false,
            ip: None,
        };
        for path in ["/api/account/mailx/routing", "/api/account/mailx/domains"] {
            let may = |c: CallerContext| also_allowed(&c, path, "PUT").is_ok();
            assert!(!may(caller(Some("t"), &["dns:write", "mail:read"], None)));
            assert!(may(caller(Some("t"), &["dns:write", "mail:write"], None)));
            assert!(!may(caller(None, &["*"], Some(TeamRole::Web))), "{path}");
            assert!(may(caller(None, &["*"], Some(TeamRole::Email))), "{path}");
            assert!(may(caller(None, &["*"], None)), "{path}");
        }
    }
}
