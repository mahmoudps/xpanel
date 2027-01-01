//! What opens a mailbox besides its password, and who else sees it: the device passwords of
//! its devices and the mailboxes of the account it is shared with. The account's owner manages
//! both at `/api/service-users/{id}/…`; the mailbox manages its device passwords itself at
//! `/api/webmail/security/app-passwords`.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use rand::RngExt;
use serde_json::{Map, Value, json};
use xpanel_core::{EntryPoint, ErrorCode, Result, TeamRole, XpanelError};
use xpanel_state::mail_access::{self, AppPassword, MAX_APP_PASSWORDS, MailShare};
use xpanel_state::{MutationOptions, StateStore, StoredServiceUser};

use crate::AppState;
use crate::routes::{
    ApiError, CallerContext, is_canonical_uuid, json_response, json_status, parse_json_object,
    reject_unknown_keys, require_any_entry_point,
};
use crate::session::{RequestMeta, sha256_hex};

/// Letters and digits that no one mistakes for another when a password is typed on a phone.
const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
/// 20 letters of 32 are 100 bits: guessing is out of reach, so the digest needs no slow hash.
const PASSWORD_LETTERS: usize = 20;

fn new_password() -> String {
    let mut rng = rand::rng();
    (0..PASSWORD_LETTERS)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

/// Whether a mail, calendar or contacts program may sign in with `password`: a device
/// password, or the mailbox password unless the mailbox takes device passwords only.
pub(crate) async fn opens_device(
    password: &str,
    user: &StoredServiceUser,
) -> std::result::Result<bool, ApiError> {
    let given = sha256_hex(password);
    let access = &user.mail_access;
    if access.app_passwords.iter().any(|p| p.digest == given) {
        return Ok(true);
    }
    let main = crate::auth::verify_service_password(password, &user.password_hash).await?;
    Ok(main && !access.app_passwords_only)
}

fn passwords_view(user: &StoredServiceUser) -> Value {
    let list: Vec<Value> = (user.mail_access.app_passwords.iter())
        .map(|p| json!({ "id": p.id, "label": p.label, "createdAt": p.created_at }))
        .collect();
    json!({
        "mailbox": user.login,
        "passwords": list,
        "appPasswordsOnly": user.mail_access.app_passwords_only,
        "limit": MAX_APP_PASSWORDS,
    })
}

pub(crate) fn mailbox(store: &StateStore, id: &str) -> Result<StoredServiceUser> {
    store
        .get_service_user(id)?
        .filter(|u| u.services.email)
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "mailbox not found"))
}

/// The shares of a mailbox, what others share with it, and the mailboxes it can be shared with.
fn shares_view(store: &StateStore, id: &str) -> Result<Value> {
    let user = mailbox(store, id)?;
    let mut others = store.list_stored_service_users(Some(&user.account_id))?;
    others.retain(|u| u.services.email && u.id != user.id);
    let known = |address: &str| others.iter().any(|u| u.login == address);
    let shares: Vec<&MailShare> = (user.mail_access.shares.iter())
        .filter(|s| known(&s.with))
        .collect();
    let owners = others.iter().map(|u| (u.login.as_str(), &u.mail_access));
    let received: Vec<Value> = mail_access::shared_with(&user.login, owners)
        .iter()
        .flat_map(|s| s.shares.iter().map(move |share| (s, share)))
        .map(|(s, share)| {
            json!({
                "owner": s.owner,
                "shownAs": format!("{}{}", xpanel_os::mail::SHARED_PREFIX, s.name),
                "folder": share.folder,
                "rights": share.rights,
                "sendAs": share.send_as,
            })
        })
        .collect();
    let mut mailboxes: Vec<&str> = others.iter().map(|u| u.login.as_str()).collect();
    mailboxes.sort_unstable();
    Ok(json!({
        "mailbox": user.login,
        "shares": shares,
        "received": received,
        "mailboxes": mailboxes,
        "limit": mail_access::MAX_SHARES,
    }))
}

/// A team member needs the email role, as for every other setting of a mailbox.
fn assert_team(caller: &CallerContext) -> Result<()> {
    let refused = caller.team.as_ref().is_some_and(|t| {
        !t.roles.contains(&TeamRole::Administrator) && !t.roles.contains(&TeamRole::Email)
    });
    if refused {
        return Err(XpanelError::new(
            ErrorCode::Forbidden,
            "team member roles do not allow email service users",
        ));
    }
    Ok(())
}

/// The saved changes, `mail_access.*`. Returns the view the page shows next.
pub(crate) fn mutate(
    store: &StateStore,
    caller: &CallerContext,
    op: &str,
    params: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    assert_team(caller)?;
    let text = |key: &str| params[key].as_str().unwrap_or_default().to_owned();
    let id = text("id");
    let user = mailbox(store, &id)?;
    crate::check_service_user_features(store, caller, &user.account_id, &[user.services])?;
    match op {
        "mail_access.password_add" => {
            let added = AppPassword {
                id: text("passwordId"),
                label: mail_access::assert_label(&text("label"))?,
                digest: text("_digest"),
                created_at: xpanel_state::atomic::now_iso_utc(),
            };
            let user = store.change_mail_access(&id, opts, |access| {
                access.app_passwords.push(added);
                Ok(())
            })?;
            Ok(passwords_view(&user))
        }
        "mail_access.password_remove" => {
            let gone = text("passwordId");
            let user = store.change_mail_access(&id, opts, |access| {
                let held = access.app_passwords.len();
                access.app_passwords.retain(|p| p.id != gone);
                if access.app_passwords.len() == held {
                    return Err(XpanelError::new(
                        ErrorCode::NotFound,
                        "device password not found",
                    ));
                }
                // Without one the mailbox password would open nothing, and no program could sign in.
                access.app_passwords_only &= !access.app_passwords.is_empty();
                Ok(())
            })?;
            Ok(passwords_view(&user))
        }
        "mail_access.passwords_only" => {
            let only = params["appPasswordsOnly"].as_bool().ok_or_else(|| {
                XpanelError::new(ErrorCode::Validation, "appPasswordsOnly must be a boolean")
            })?;
            let user = store.change_mail_access(&id, opts, |access| {
                access.app_passwords_only = only;
                Ok(())
            })?;
            Ok(passwords_view(&user))
        }
        "mail_access.share_remove" => {
            let gone = text("shareId");
            store.change_mail_access(&id, opts, |access| {
                let held = access.shares.len();
                access.shares.retain(|s| s.id != gone);
                if access.shares.len() == held {
                    return Err(XpanelError::new(ErrorCode::NotFound, "share not found"));
                }
                Ok(())
            })?;
            shares_view(store, &id)
        }
        "mail_access.share_save" => {
            let share: MailShare =
                serde_json::from_value(params["share"].clone()).map_err(|_| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "a share needs the mailbox it is with, and the rights read or write",
                    )
                })?;
            store.change_mail_access(&id, opts, |access| {
                access.share(share);
                Ok(())
            })?;
            shares_view(store, &id)
        }
        _ => Err(XpanelError::new(ErrorCode::NotFound, "unknown change")),
    }
}

/// Ends what is open in `mailboxes`, now that the server has the change. The change stands when
/// this fails; the reply then says that a program may stay connected until it reconnects.
pub(crate) async fn end_open(
    state: &AppState,
    caller: &CallerContext,
    account_id: &str,
    mailboxes: Vec<String>,
) -> bool {
    let body = json!({ "accountId": account_id, "mailboxes": mailboxes });
    let path = "/mail/op/mailbox.access.changed";
    match state
        .forward_agent_json(Some(caller), Method::POST, path, Some(body))
        .await
    {
        Ok(done) => done["unconfirmed"].as_array().is_some_and(Vec::is_empty),
        Err(e) => {
            tracing::warn!(error = e.message, "open mail connections were not ended");
            false
        }
    }
}

pub(crate) async fn read<T: Send + 'static>(
    state: &AppState,
    run: impl FnOnce(&StateStore) -> Result<T> + Send + 'static,
) -> std::result::Result<T, ApiError> {
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || run(&store))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "store read failed"))?
        .map_err(ApiError::from_xpanel)
}

pub(crate) async fn passwords(state: &AppState, id: &str) -> std::result::Result<Value, ApiError> {
    let id = id.to_owned();
    read(state, move |store| {
        Ok(passwords_view(&mailbox(store, &id)?))
    })
    .await
}

/// Makes a password for one device. The reply is the only place that ever shows it.
pub(crate) async fn add_password(
    state: &AppState,
    caller: &CallerContext,
    account_id: &str,
    id: &str,
    body: &Map<String, Value>,
) -> std::result::Result<Value, ApiError> {
    let password = new_password();
    let mut view = state
        .store_mutate(
            caller,
            "mail_access.password_add",
            json!({
                "accountId": account_id,
                "id": id,
                "passwordId": uuid::Uuid::new_v4().to_string(),
                "label": body.get("label"),
                "_digest": sha256_hex(&password),
            }),
        )
        .await?;
    view["password"] = json!(password);
    Ok(view)
}

pub(crate) async fn remove_password(
    state: &AppState,
    caller: &CallerContext,
    account_id: &str,
    id: &str,
    password_id: &str,
) -> std::result::Result<Value, ApiError> {
    let params = json!({ "accountId": account_id, "id": id, "passwordId": password_id });
    let mut view = state
        .store_mutate(caller, "mail_access.password_remove", params)
        .await?;
    let mailbox = view["mailbox"].as_str().unwrap_or_default().to_owned();
    view["connectionsEnded"] = json!(end_open(state, caller, account_id, vec![mailbox]).await);
    Ok(view)
}

pub(crate) async fn set_only(
    state: &AppState,
    caller: &CallerContext,
    account_id: &str,
    id: &str,
    body: &Map<String, Value>,
) -> std::result::Result<Value, ApiError> {
    let only = body.get("appPasswordsOnly");
    let params = json!({ "accountId": account_id, "id": id, "appPasswordsOnly": only });
    let mut view = state
        .store_mutate(caller, "mail_access.passwords_only", params)
        .await?;
    if view["appPasswordsOnly"] == true {
        let mailbox = view["mailbox"].as_str().unwrap_or_default().to_owned();
        view["connectionsEnded"] = json!(end_open(state, caller, account_id, vec![mailbox]).await);
    }
    Ok(view)
}

// ---------------------------------------------------------------------------------------------
// `/api/service-users/{id}/…`: the account's owner, their team and the administrator

/// The caller and the account of mailbox `id`.
pub(crate) async fn manager(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    id: &str,
    action: &str,
) -> std::result::Result<(CallerContext, String), ApiError> {
    require_any_entry_point(state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "mailbox not found",
        ));
    }
    let caller = state.authenticate_request(headers, meta).await?;
    let tools = &["user-manager"];
    let account =
        crate::routes::xpanel::assert_service_user_access(state, &caller, id, action, tools)
            .await?;
    assert_team(&caller).map_err(ApiError::from_xpanel)?;
    Ok((caller, account.id))
}

fn body_with(
    body: &Bytes,
    keys: &[&str],
    what: &str,
) -> std::result::Result<Map<String, Value>, ApiError> {
    let map = parse_json_object(body)?;
    reject_unknown_keys(&map, keys, what)?;
    Ok(map)
}

pub(crate) async fn passwords_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> std::result::Result<Response, ApiError> {
    manager(&state, &headers, meta.as_deref(), &id, "service_users.read").await?;
    Ok(json_response(passwords(&state, &id).await?))
}

pub(crate) async fn passwords_post(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> std::result::Result<Response, ApiError> {
    let (caller, account) = manager(
        &state,
        &headers,
        meta.as_deref(),
        &id,
        "service_users.update",
    )
    .await?;
    let map = body_with(&body, &["label"], "a device password")?;
    let view = add_password(&state, &caller, &account, &id, &map).await?;
    Ok(json_status(view, StatusCode::CREATED))
}

pub(crate) async fn passwords_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> std::result::Result<Response, ApiError> {
    let (caller, account) = manager(
        &state,
        &headers,
        meta.as_deref(),
        &id,
        "service_users.update",
    )
    .await?;
    let map = body_with(&body, &["appPasswordsOnly"], "the mailbox sign-in")?;
    let view = set_only(&state, &caller, &account, &id, &map).await?;
    Ok(json_response(view))
}

pub(crate) async fn passwords_delete(
    State(state): State<AppState>,
    Path((id, password_id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> std::result::Result<Response, ApiError> {
    let (caller, account) = manager(
        &state,
        &headers,
        meta.as_deref(),
        &id,
        "service_users.update",
    )
    .await?;
    let view = remove_password(&state, &caller, &account, &id, &password_id).await?;
    Ok(json_response(view))
}

/// The shares, with the mailbox's folders as the mail server lists them; null when it cannot.
pub(crate) async fn shares_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> std::result::Result<Response, ApiError> {
    let (caller, account) =
        manager(&state, &headers, meta.as_deref(), &id, "service_users.read").await?;
    let mut view = read(&state, move |store| shares_view(store, &id)).await?;
    let asked = json!({ "mailbox": view["mailbox"], "accountId": account });
    let listed = state
        .mailbox_op(Some(&caller), "webmail.folders.list", asked)
        .await;
    view["folders"] = match listed {
        // A folder that is itself shared with this mailbox is not its own to share.
        Ok(l) => (l["folders"].as_array().into_iter().flatten())
            .filter(|f| f["sharedBy"].is_null())
            .map(|f| f["folder"].clone())
            .collect(),
        Err(_) => Value::Null,
    };
    Ok(json_response(view))
}

/// Shares the mailbox or one folder of it, or changes the rights of that share.
pub(crate) async fn shares_post(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> std::result::Result<Response, ApiError> {
    let (caller, account) = manager(
        &state,
        &headers,
        meta.as_deref(),
        &id,
        "service_users.update",
    )
    .await?;
    let mut share = body_with(
        &body,
        &["with", "folder", "rights", "sendAs"],
        "a mailbox share",
    )?;
    // The whole mailbox, as a form sends it.
    share.retain(|key, value| key != "folder" || (!value.is_null() && value != ""));
    share.insert("id".to_owned(), json!(uuid::Uuid::new_v4().to_string()));
    let guest = share.get("with").and_then(Value::as_str);
    let guest = guest.unwrap_or_default().trim().to_ascii_lowercase();
    let params = json!({ "accountId": account, "id": id, "share": share });
    let mut view = state
        .store_mutate(&caller, "mail_access.share_save", params)
        .await?;
    view["connectionsEnded"] = json!(end_open(&state, &caller, &account, vec![guest]).await);
    Ok(json_response(view))
}

pub(crate) async fn shares_delete(
    State(state): State<AppState>,
    Path((id, share_id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> std::result::Result<Response, ApiError> {
    let (caller, account) = manager(
        &state,
        &headers,
        meta.as_deref(),
        &id,
        "service_users.update",
    )
    .await?;
    let (owner, gone) = (id.clone(), share_id.clone());
    let guest = read(&state, move |store| {
        let shares = mailbox(store, &owner)?.mail_access.shares;
        Ok(shares.into_iter().find(|s| s.id == gone).map(|s| s.with))
    })
    .await?;
    let params = json!({ "accountId": account, "id": id, "shareId": share_id });
    let mut view = state
        .store_mutate(&caller, "mail_access.share_remove", params)
        .await?;
    let guests = guest.into_iter().collect();
    view["connectionsEnded"] = json!(end_open(&state, &caller, &account, guests).await);
    Ok(json_response(view))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_password_is_long_random_and_easy_to_type() {
        let (a, b) = (new_password(), new_password());
        assert_ne!(a, b);
        assert_eq!(a.len(), PASSWORD_LETTERS);
        assert!(a.bytes().all(|c| ALPHABET.contains(&c)));
        assert_eq!(ALPHABET.len(), 32);
        assert!(!ALPHABET.iter().any(|c| b"0o1l".contains(c)));
    }
}
