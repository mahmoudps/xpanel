//! The record an account's creation leaves in Jobs: a row that runs while the server creates the
//! account and ends with each step's outcome and the error, so root can trace it afterwards. A
//! request refused before anything is saved leaves none.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Locale, StoredMessage, XpanelError};
use xpanel_db::Db;
use xpanel_db::repos::jobs::{
    EnqueueDurableJobInput, JobQuery, JobStatus, SUMMARY_MESSAGE_KEY, enqueue_durable_job,
    finish_job, get_job, list_jobs, update_job_detail, update_job_progress,
};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};
use crate::session::now_iso_utc;

pub(crate) const KIND: &str = "account.provision";

/// The steps in order, with their share of the progress once done.
const STEPS: [(&str, &str, i64); 3] = [
    ("save", "Save the account and its xPanel login", 20),
    ("host", "Create the account on the server", 90),
    ("files", "Copy the skeleton files", 100),
];

/// Runs `work` on the job store; a job that cannot be recorded never stops the account.
async fn record<T: Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&Db) -> xpanel_core::Result<T> + Send + 'static,
) -> Option<T> {
    let db = state.db.clone()?;
    match tokio::task::spawn_blocking(move || work(&db)).await {
        Ok(Ok(done)) => Some(done),
        Ok(Err(e)) => {
            tracing::warn!(error = %e.message, "the account creation job was not recorded");
            None
        }
        Err(_) => None,
    }
}

/// Opens the job of an account that was just saved; its creation on the server runs next.
pub(crate) async fn begin(
    state: &AppState,
    caller: &CallerContext,
    account: &Value,
) -> Option<String> {
    let summary = StoredMessage::new(
        "Create the hosting account {account}",
        json!({ "account": account["username"] }),
    );
    let now = now_iso_utc();
    let steps: Vec<Value> = STEPS
        .iter()
        .enumerate()
        .map(|(n, (id, title, _))| {
            let title = StoredMessage::new(title, json!({}));
            let state = ["succeeded", "running", "pending"][n];
            json!({
                "id": id, "title": title.render(Locale::En), "titleMessage": title,
                "state": state, "exitCode": null,
                "startedAt": (n < 2).then_some(&now), "finishedAt": (n == 0).then_some(&now),
            })
        })
        .collect();
    let input = EnqueueDurableJobInput {
        kind: KIND.to_owned(),
        account_id: account["id"].as_str().map(str::to_owned),
        actor: caller.username().to_owned(),
        summary: Some(summary.render(Locale::En)),
        detail: BTreeMap::from([
            (SUMMARY_MESSAGE_KEY.to_owned(), json!(summary)),
            ("steps".to_owned(), json!(steps)),
        ]),
        ..EnqueueDurableJobInput::default()
    };
    record(state, move |db| {
        let id = enqueue_durable_job(db, &input)?.job.id;
        update_job_progress(db, &id, STEPS[0].2, None)?;
        Ok(id)
    })
    .await
}

/// Ends the step `at`; without an error the next one starts, and the last one ends the job. An
/// error ends the job there.
pub(crate) async fn step_done(state: &AppState, id: &str, at: &str, error: Option<&ApiError>) {
    let (id, at) = (id.to_owned(), at.to_owned());
    let error = error.map(|e| {
        let class = if e.detail.get("unknownOutcome") == Some(&Value::Bool(true)) {
            "unknown_outcome"
        } else {
            "permanent"
        };
        (e.message.clone(), class)
    });
    record(state, move |db| {
        let job = get_job(db, &id)?
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "job not found"))?;
        let mut detail = job.detail;
        let index = STEPS.iter().position(|(step, ..)| *step == at).unwrap_or(0);
        let now = now_iso_utc();
        if let Some(steps) = detail.get_mut("steps").and_then(Value::as_array_mut) {
            steps[index]["state"] = json!(if error.is_some() {
                "failed"
            } else {
                "succeeded"
            });
            steps[index]["finishedAt"] = json!(now);
            for (n, step) in steps.iter_mut().enumerate().skip(index + 1) {
                if error.is_some() {
                    step["state"] = json!("skipped");
                } else if n == index + 1 {
                    step["state"] = json!("running");
                    step["startedAt"] = json!(now);
                }
            }
        }
        match error {
            Some((message, class)) => {
                detail.insert("failureClass".to_owned(), json!(class));
                finish_job(
                    db,
                    &id,
                    JobStatus::Failed,
                    Some(&message),
                    None,
                    Some(&detail),
                )?;
            }
            None if index + 1 == STEPS.len() => {
                finish_job(db, &id, JobStatus::Succeeded, None, None, Some(&detail))?;
            }
            None => {
                update_job_detail(db, &id, &detail)?;
                update_job_progress(db, &id, STEPS[index].2, None)?;
            }
        }
        Ok(())
    })
    .await;
}

/// A creation still running when the API starts belonged to a process that stopped: its outcome
/// is unknown, and it says so instead of running for ever.
pub(crate) async fn settle_interrupted(state: AppState) {
    record(&state, |db| {
        let left = list_jobs(
            db,
            &JobQuery {
                status: Some(JobStatus::Running),
                kind_prefix: Some(KIND.to_owned()),
                limit: Some(500),
                ..JobQuery::default()
            },
        )?;
        for job in left {
            let mut detail = job.detail;
            detail.insert("failureClass".to_owned(), json!("unknown_outcome"));
            for step in detail
                .get_mut("steps")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
                .filter(|s| s["state"] == "running")
            {
                step["state"] = json!("unknown");
            }
            finish_job(
                db,
                &job.id,
                JobStatus::Failed,
                Some("The panel stopped while it created this account; check the account before you create it again"),
                None,
                Some(&detail),
            )?;
        }
        Ok(())
    })
    .await;
}
