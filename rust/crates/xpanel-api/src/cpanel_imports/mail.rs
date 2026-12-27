//! Import the reviewed addresses from the archive only. Forwarding and catch-all rules
//! can send future mail elsewhere, so root must explicitly choose whether to enable them.

use super::{invalid, list_ref, taken, unchanged};
use crate::mail_routing::{
    context, default_address_record, domain_forwarder_record, forwarder_record, records,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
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

/// What [`apply`] added, and each route it left out with the reason, by its [`route_name`].
#[derive(Debug, Default, PartialEq)]
pub(super) struct Applied {
    pub(super) forwarders: usize,
    pub(super) default_addresses: usize,
    pub(super) refused: BTreeMap<String, String>,
}

/// How the import names a route: the forwarder's address, or `* (kind)` of the domain for its
/// default address.
pub(super) fn route_name(local: Option<&Value>, default_kind: &Value, domain: &str) -> String {
    match local.and_then(Value::as_str) {
        Some(local) => format!("{local}@{domain}"),
        None => format!("* ({})@{domain}", default_kind.as_str().unwrap_or_default()),
    }
}

pub(super) fn apply(
    store: &StateStore,
    account: &StoredAccount,
    plan: &Value,
    opts: &MutationOptions,
) -> Result<Applied> {
    if plan["importMailRouting"] != true {
        return Ok(Applied::default());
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

/// Adds the routes this server takes; one it refuses is left out and named, and the others go on.
fn append(
    routing: &mut MailRoutingState,
    ctx: &RoutingContext,
    account: &str,
    limit: Limit,
    mail: &Value,
) -> Result<Applied> {
    let scope = Some([account.to_owned()].into());
    let before = routing.clone();
    let mut done = Applied::default();
    let mut routes = Vec::new();
    for row in list_ref(mail) {
        let domain = row["domain"].as_str().unwrap_or_default();
        if let Some(to) = row["forwardDomain"].as_str() {
            let made = domain_forwarder_record(ctx, &scope, domain, to);
            let name = route_name(None, &json!("domain"), domain);
            routes.push((name, Kind::Domain, taken(made)?));
        }
        let default = &row["defaultAddress"];
        let made = default_address_record(
            ctx,
            &scope,
            &json!({
                "domain": domain, "kind": default["kind"], "destination": default["to"][0]
            }),
        );
        match taken(made)? {
            Ok(rec) if rec["kind"] == "reject" => {}
            made => routes.push((
                route_name(None, &default["kind"], domain),
                Kind::Default,
                made,
            )),
        }
        for f in list_ref(&row["forwarders"]) {
            let name = route_name(Some(&f["local"]), &Value::Null, domain);
            let made = forwarder_record(
                ctx,
                &scope,
                &json!({ "sourceAddress": name, "destinations": f["to"] }),
            );
            routes.push((name, Kind::Forwarder, taken(made)?));
        }
    }
    let mut fresh = Vec::new();
    for (name, kind, made) in routes {
        match made.and_then(|rec| add(routing, account, limit, kind, &rec).map(|()| rec)) {
            Ok(rec) => fresh.push((name, kind, rec)),
            Err(why) => {
                done.refused.insert(name, why);
            }
        }
    }
    if check_change(ctx, &records(&before), &records(routing)).is_err() {
        // One route closes a loop or pushes another out: each is checked with those before it.
        *routing = before.clone();
        for (name, kind, rec) in fresh {
            let kept = routing.clone();
            let why = add(routing, account, limit, kind, &rec).and_then(|()| {
                check_change(ctx, &records(&kept), &records(routing)).map_err(|e| e.message)
            });
            if let Err(why) = why {
                *routing = kept;
                done.refused.insert(name, why);
            }
        }
    }
    done.forwarders = routing.forwarders.len() - before.forwarders.len();
    done.default_addresses = routing.default_addresses.len() - before.default_addresses.len();
    Ok(done)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Forwarder,
    /// All mail of a domain that no mailbox or forwarder takes, to the same name of another one.
    Domain,
    Default,
}

/// Adds one route, or says why the account cannot have it.
fn add(
    routing: &mut MailRoutingState,
    account: &str,
    limit: Limit,
    kind: Kind,
    rec: &Value,
) -> std::result::Result<(), String> {
    let (rows, key) = match kind {
        Kind::Forwarder => (&mut routing.forwarders, "sourceAddress"),
        Kind::Domain => (&mut routing.domain_forwarders, "sourceDomain"),
        Kind::Default => (&mut routing.default_addresses, "domain"),
    };
    if rows.iter().any(|r| r[key] == rec[key]) {
        return Err("a mail route for this address already exists".to_owned());
    }
    let used = rows.iter().filter(|r| r["accountId"] == account).count();
    if kind == Kind::Forwarder && !limit.fits(used as u64, 1) {
        return Err("The account forwarder limit has been reached".to_owned());
    }
    rows.push(rec.clone());
    Ok(())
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
    fn a_route_this_server_refuses_is_left_out_and_the_others_go_on() {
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
            "forwarders":[
                {"local":"news","to":["desk@one.test"]},
                {"local":"team","to":["one@example.test"]},
            ]
        }]);
        let run = |account: &str, limit, m: &Value| {
            let mut routing = MailRoutingState::default();
            let done = append(&mut routing, &ctx, account, limit, m).unwrap();
            let refused: Vec<String> = done.refused.into_keys().collect();
            (done.forwarders, done.default_addresses, refused)
        };
        assert_eq!(run("A", Limit::Bounded(2), &mail), (2, 1, vec![]));
        assert_eq!(
            run("A", Limit::Bounded(1), &mail),
            (1, 1, vec!["team@one.test".to_owned()])
        );
        assert_eq!(run("B", Limit::Unlimited, &mail).2.len(), 3);
        // The route that closes a loop goes, its neighbours stay.
        let mut looped = mail.clone();
        looped[0]["forwarders"][0]["to"] = json!(["news@one.test"]);
        assert_eq!(
            run("A", Limit::Unlimited, &looped),
            (1, 1, vec!["news@one.test".to_owned()])
        );
        // An address that is routed here already keeps its route.
        let mut routing = MailRoutingState::default();
        append(&mut routing, &ctx, "A", Limit::Unlimited, &mail).unwrap();
        let original = routing.clone();
        let again = append(&mut routing, &ctx, "A", Limit::Unlimited, &mail).unwrap();
        assert_eq!((again.forwarders, again.refused.len()), (0, 3));
        assert_eq!(original, routing);
    }
}
