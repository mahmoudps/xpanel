//! The bans of linked servers. Each minute, while the administrator has turned them on, this server
//! asks every linked one for the bans it made itself and gives them to its own agent. What a server
//! got from another it never passes on, so a ban does not travel in circles.

use std::time::Duration;

use axum::http::Method;
use serde_json::{Value, json};
use xpanel_core::EntryPoint;
use xpanel_state::paths::server_file;

use crate::AppState;
use crate::routes::ApiError;
use crate::server_nodes::{call_node, nodes};

const PATH: &str = "/api/server/nodes/peer/bans";
const EVERY: Duration = Duration::from_secs(60);

fn wanted(state: &AppState) -> bool {
    let path = state
        .store
        .root()
        .join(server_file("security-tools/bad-addresses.json"));
    std::fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .is_some_and(|policy| policy["sources"]["linked"].is_string())
}

/// `GET /api/server/nodes/peer/bans`: the running bans of this server, for a linked one.
pub async fn own(state: &AppState) -> Result<Value, ApiError> {
    state
        .forward_agent_json(
            None,
            Method::GET,
            "/host/security-tools/bad-addresses/own-bans",
            None,
        )
        .await
}

async fn exchange(state: &AppState) {
    let Ok(list) = nodes(&state.store) else {
        return;
    };
    let answers = list.iter().map(|node| async move {
        let answer = call_node(state, node, "GET", PATH, None).await;
        json!({
            "name": node["hostname"],
            // Null keeps what that server said last until it runs out.
            "bans": answer.map_or(Value::Null, |a| a["bans"].clone()),
        })
    });
    let servers = futures::future::join_all(answers).await;
    let taken = state
        .forward_agent_json(
            None,
            Method::POST,
            "/host/security-tools/bad-addresses/linked-bans",
            Some(json!({ "servers": servers })),
        )
        .await;
    if let Err(e) = taken {
        tracing::warn!(error = ?e, "the bans of linked servers were not kept");
    }
}

pub fn spawn(state: AppState, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(EVERY);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if wanted(&state) {
                        crate::LISTENER_ENTRY_POINT
                            .scope(EntryPoint::Xwhm, exchange(&state))
                            .await;
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
            }
        }
    });
}
