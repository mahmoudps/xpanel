//! Mail that waits to go out. The mail services themselves are steps of [`super::services`].

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use xpanel_core::Result;

use super::{Found, Need, Outcome, Step, failed};
use crate::routes::AgentAppState;

const POSTQUEUE: &str = "/usr/sbin/postqueue";

pub(super) async fn look(state: &AgentAppState) -> Result<Found> {
    if !Path::new(POSTQUEUE).exists() {
        return Ok(Found::new(Vec::new(), json!({ "waiting": null })));
    }
    let queue = crate::mail_queue::listing(&state.executor).await?;
    let waiting = queue["counts"]["deferred"].as_u64();
    let offer = waiting.filter(|n| *n > 0).map(|n| Step {
        count: Some(n),
        chosen: true,
        ..Step::new("mail-waiting", "", Need::Offer)
    });
    let facts = json!({ "waiting": waiting });
    Ok(Found::new(offer.into_iter().collect(), facts))
}

/// Asks the mail server to try every waiting message again now.
pub(super) async fn act(state: &Arc<AgentAppState>, _: &Step) -> Result<Outcome> {
    let argv = [POSTQUEUE, "-f"].map(str::to_owned);
    let done = state.executor.run_command(&argv).await?;
    match done.ok {
        true => Ok(Outcome::default()),
        false => Err(failed("queue_refused", done.stderr.trim())),
    }
}
