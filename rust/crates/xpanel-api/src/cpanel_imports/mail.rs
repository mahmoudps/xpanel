//! Import the reviewed addresses from the archive only. Forwarding and catch-all rules
//! can send future mail elsewhere, so root must explicitly choose whether to enable them.

use super::{invalid, list_ref, unchanged};
use crate::mail_routing::{context, default_address_record, forwarder_record, records};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Limit, Result};
use xpanel_os::mail_routing::{RoutingContext, check_change};
use xpanel_state::{MailRoutingState, MutationOptions, StateStore, StoredAccount};

pub(super) fn select(plan: &mut Value, body: &Value) -> Result<()> {
    let offered = list_ref(&plan["mail"]).next().is_some();
    let enabled = match body.get("importMailRouting") {
        Some(Value::Bool(choice)) if offered || !*choice => *choice,
        None if !offered => false,
        Some(Value::Bool(_)) => {
            return Err(invalid(
                "this archive has no mail routing to import; send importMailRouting false or leave it out",
            ));
        }
        _ => {
            return Err(invalid(
                "choose whether to import the reviewed mail routing: importMailRouting true or false",
            ));
        }
    };
    plan["importMailRouting"] = json!(enabled);
    Ok(())
}

pub(super) fn apply(
    store: &StateStore,
    account: &StoredAccount,
    plan: &Value,
    opts: &MutationOptions,
) -> Result<(usize, usize)> {
    if plan["importMailRouting"] != true {
        return Ok((0, 0));
    }
    let package = store
        .get_plan(&account.plan_id)?
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "plan not found"))?;
    let limit = xpanel_state::validate::effective_plan(&package, account)
        .caps
        .forwarders;
    let ctx = context(store)?;
    store.update_mail_routing(opts, |routing| {
        append(routing, &ctx, &account.id, limit, &plan["mail"])
    })
}

/// The state store commits the complete set or none of it. Check the combined plan so
/// loops across different domains and conflicts with existing records are also refused.
fn append(
    routing: &mut MailRoutingState,
    ctx: &RoutingContext,
    account: &str,
    limit: Limit,
    mail: &Value,
) -> Result<(usize, usize)> {
    let scope = Some([account.to_owned()].into());
    let before = routing.clone();
    let used = before
        .forwarders
        .iter()
        .filter(|row| row["accountId"] == account)
        .count();
    let conflict = || {
        unchanged(
            ErrorCode::Conflict,
            "a mail route for this address already exists",
        )
    };
    for row in list_ref(mail) {
        let domain = row["domain"].as_str().unwrap_or_default();
        let default = &row["defaultAddress"];
        let rec = default_address_record(
            ctx,
            &scope,
            &json!({
                "domain": domain, "kind": default["kind"], "destination": default["to"][0]
            }),
        )?;
        if routing
            .default_addresses
            .iter()
            .any(|r| r["domain"] == rec["domain"])
        {
            return Err(conflict());
        }
        if rec["kind"] != "reject" {
            routing.default_addresses.push(rec);
        }
        for f in list_ref(&row["forwarders"]) {
            let local = f["local"].as_str().unwrap_or_default();
            let rec = forwarder_record(
                ctx,
                &scope,
                &json!({
                    "sourceAddress": format!("{local}@{domain}"), "destinations": f["to"]
                }),
            )?;
            if !limit.fits(
                used as u64,
                (routing.forwarders.len() - before.forwarders.len()) as u64 + 1,
            ) {
                return Err(unchanged(
                    ErrorCode::LimitExceeded,
                    "The account forwarder limit has been reached",
                ));
            }
            if routing
                .forwarders
                .iter()
                .any(|r| r["sourceAddress"] == rec["sourceAddress"])
            {
                return Err(conflict());
            }
            routing.forwarders.push(rec);
        }
    }
    check_change(ctx, &records(&before), &records(routing))?;
    Ok((
        routing.forwarders.len() - before.forwarders.len(),
        routing.default_addresses.len() - before.default_addresses.len(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn importing_addresses_requires_an_explicit_choice_bound_to_the_review() {
        let mut plan = json!({"mail":[{"domain":"example.test"}]});
        for body in [
            json!({}),
            json!({"importMailRouting":"yes"}),
            json!({"importMailRouting":[]}),
        ] {
            assert!(select(&mut plan, &body).is_err());
        }
        select(&mut plan, &json!({"importMailRouting":false})).unwrap();
        assert_eq!(plan["importMailRouting"], false);
        assert!(select(&mut json!({"mail":[]}), &json!({"importMailRouting":true})).is_err());
        assert!(select(&mut json!({"mail":[]}), &json!({})).is_ok());
    }

    #[test]
    fn mail_import_checks_owner_limits_duplicates_and_loops_in_the_destination_plan() {
        let ctx = RoutingContext {
            domain_owner: [
                ("one.test".to_owned(), "A".to_owned()),
                ("two.test".to_owned(), "B".to_owned()),
            ]
            .into(),
            ..RoutingContext::default()
        };
        let mail = json!([{
            "domain":"one.test", "defaultAddress":{"kind":"discard"},
            "forwarders":[{"local":"news","to":["desk@one.test"]}]
        }]);
        let run = |account: &str, limit, m: &Value| {
            append(&mut MailRoutingState::default(), &ctx, account, limit, m)
        };
        assert_eq!(run("A", Limit::Bounded(1), &mail).unwrap(), (1, 1));
        assert!(run("B", Limit::Unlimited, &mail).is_err());
        assert!(run("A", Limit::Bounded(0), &mail).is_err());
        let mut looped = mail.clone();
        looped[0]["forwarders"][0]["to"] = json!(["news@one.test"]);
        assert!(run("A", Limit::Unlimited, &looped).is_err());
        let mut routing = MailRoutingState::default();
        append(&mut routing, &ctx, "A", Limit::Unlimited, &mail).unwrap();
        let original = routing.clone();
        assert!(append(&mut routing, &ctx, "A", Limit::Unlimited, &mail).is_err());
        assert_eq!(original, routing);
    }
}
