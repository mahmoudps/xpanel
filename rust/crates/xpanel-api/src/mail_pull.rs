//! Bringing the mail of a mailbox elsewhere into one here. The mailbox does it for itself at
//! `/api/webmail/import-mail`, the account's owner for each mailbox at
//! `/api/service-users/{id}/import-mail`. The password of the other server only passes through:
//! it is neither saved nor part of an answer or of the audit log.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Map, json};

use crate::AppState;
use crate::mailbox_access::manager;
use crate::routes::xmail::own_mailbox;
use crate::routes::{
    ApiError, CallerContext, json_response, json_status, parse_json_object, reject_unknown_keys,
};
use crate::session::RequestMeta;

type Answer = Result<Response, ApiError>;
type Meta = Option<Extension<RequestMeta>>;

const SOURCE: &[&str] = &["host", "port", "user", "password"];

#[derive(Clone, Copy)]
enum Step {
    Status,
    Check,
    Start,
    Stop,
}

/// Who asks, and the mailbox it is for.
struct Target {
    caller: CallerContext,
    account: String,
    mailbox: String,
}

impl Target {
    async fn of_owner(
        state: &AppState,
        headers: &HeaderMap,
        meta: Meta,
        id: String,
        action: &str,
    ) -> Result<Self, ApiError> {
        let (caller, account) = manager(state, headers, meta.as_deref(), &id, action).await?;
        let mailbox = crate::mailbox_access::read(state, move |store| {
            Ok(crate::mailbox_access::mailbox(store, &id)?.login)
        })
        .await?;
        Ok(Self {
            caller,
            account,
            mailbox,
        })
    }

    async fn of_mailbox(
        state: &AppState,
        headers: &HeaderMap,
        meta: Meta,
    ) -> Result<Self, ApiError> {
        let (caller, account, mailbox) = own_mailbox(state, headers, meta.as_deref()).await?;
        Ok(Self {
            caller,
            account,
            mailbox,
        })
    }

    async fn run(self, state: &AppState, step: Step, body: Option<&Bytes>) -> Answer {
        let map = body
            .map(parse_json_object)
            .transpose()?
            .unwrap_or_else(Map::new);
        let (op, keys): (_, &[&str]) = match step {
            Step::Status => ("webmail.pull.status", &[]),
            Step::Check => ("webmail.pull.check", SOURCE),
            Step::Start => (
                "webmail.pull.start",
                &["host", "port", "user", "password", "exclude"],
            ),
            Step::Stop => ("webmail.pull.stop", &[]),
        };
        reject_unknown_keys(&map, keys, "a mail import")?;
        let detail = json!({ "server": map.get("host"), "user": map.get("user") });
        let actor = if self.caller.is_mailbox {
            self.mailbox.clone()
        } else {
            self.caller.username().to_owned()
        };
        let asked = json!({
            "mailbox": self.mailbox, "accountId": self.account, "actor": actor, "body": map,
        });
        let view = state.mailbox_op(Some(&self.caller), op, asked).await?;
        let action = match step {
            Step::Status => return Ok(json_response(view)),
            Step::Check => "mail_pull.checked",
            Step::Start => "mail_pull.started",
            Step::Stop => "mail_pull.stopped",
        };
        let detail = if matches!(step, Step::Stop) {
            json!({})
        } else {
            detail
        };
        crate::domain_ops::audit(state, &self.caller, action, self.mailbox, detail).await;
        let status = match step {
            Step::Start => StatusCode::ACCEPTED,
            _ => StatusCode::OK,
        };
        Ok(json_status(view, status))
    }
}

pub(crate) async fn status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Meta,
) -> Answer {
    let target = Target::of_owner(&state, &headers, meta, id, "service_users.read").await?;
    target.run(&state, Step::Status, None).await
}

pub(crate) async fn check(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Meta,
    body: Bytes,
) -> Answer {
    let target = Target::of_owner(&state, &headers, meta, id, "service_users.update").await?;
    target.run(&state, Step::Check, Some(&body)).await
}

pub(crate) async fn start(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Meta,
    body: Bytes,
) -> Answer {
    let target = Target::of_owner(&state, &headers, meta, id, "service_users.update").await?;
    target.run(&state, Step::Start, Some(&body)).await
}

pub(crate) async fn stop(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Meta,
) -> Answer {
    let target = Target::of_owner(&state, &headers, meta, id, "service_users.update").await?;
    target.run(&state, Step::Stop, None).await
}

pub(crate) async fn own_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Meta,
) -> Answer {
    let target = Target::of_mailbox(&state, &headers, meta).await?;
    target.run(&state, Step::Status, None).await
}

pub(crate) async fn own_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Meta,
    body: Bytes,
) -> Answer {
    let target = Target::of_mailbox(&state, &headers, meta).await?;
    target.run(&state, Step::Check, Some(&body)).await
}

pub(crate) async fn own_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Meta,
    body: Bytes,
) -> Answer {
    let target = Target::of_mailbox(&state, &headers, meta).await?;
    target.run(&state, Step::Start, Some(&body)).await
}

pub(crate) async fn own_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Meta,
) -> Answer {
    let target = Target::of_mailbox(&state, &headers, meta).await?;
    target.run(&state, Step::Stop, None).await
}
