use super::*;
use std::sync::Mutex;
use xpanel_contract::{Role, Surface};

type RecordedCall = (String, String, Option<Map<String, Value>>);

#[derive(Default)]
struct Recorder(Mutex<Vec<RecordedCall>>);

impl Dispatch for Recorder {
    async fn call(&self, method: &str, path: &str, body: Option<Map<String, Value>>) -> Reply {
        self.0
            .lock()
            .unwrap()
            .push((method.to_owned(), path.to_owned(), body));
        Reply {
            status: 200,
            body: json!({ "ok": true }),
        }
    }
}

fn access(role: Role, scopes: &[&str]) -> AccessView {
    AccessView {
        role,
        username: "who".to_owned(),
        surface: Surface::for_role(role),
        via: "token".to_owned(),
        token_id: None,
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
        accounts: Vec::new(),
        domains: Vec::new(),
        team_roles: Vec::new(),
        reseller_acl: (role == Role::Reseller).then(Vec::new),
    }
}

async fn all_tools(server: &Server<'_, Recorder>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut cursor = Value::Null;
    loop {
        let reply = server
            .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "cursor": cursor } }))
            .await
            .unwrap();
        let result = &reply["result"];
        out.extend(result["tools"].as_array().unwrap().iter().cloned());
        match result.get("nextCursor") {
            Some(c) => cursor = c.clone(),
            None => return out,
        }
    }
}

fn names(tools: &[Value]) -> Vec<String> {
    tools
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn each_role_lists_only_its_own_operations() {
    let d = Recorder::default();
    let root = access(Role::Root, &["*"]);
    let reseller = access(Role::Reseller, &["*"]);
    let user = access(Role::User, &["*"]);
    let tools = |a| Server {
        access: a,
        mode: ToolMode::Operations,
        dispatch: &d,
    };
    let root_tools = names(&all_tools(&tools(&root)).await);
    let reseller_tools = names(&all_tools(&tools(&reseller)).await);
    let user_tools = names(&all_tools(&tools(&user)).await);

    let server_ops = xpanel_contract::operations(Surface::Server);
    assert_eq!(root_tools.len(), server_ops.len());
    assert!(reseller_tools.len() < root_tools.len());
    for op in server_ops.iter().filter(|o| o.root_only) {
        assert!(
            !reseller_tools.contains(&op.id),
            "{} reached a reseller",
            op.id
        );
    }
    // An account owner never sees a server tool; the account surface is its whole world.
    assert_eq!(
        user_tools.len(),
        xpanel_contract::operations(Surface::Account).len()
    );
    let server_only: Vec<&String> = root_tools
        .iter()
        .filter(|n| n.starts_with("server."))
        .collect();
    assert!(!server_only.is_empty());
    assert!(server_only.iter().all(|n| !user_tools.contains(n)));

    let narrow = access(Role::User, &["dns:read"]);
    let narrow_tools = all_tools(&tools(&narrow)).await;
    assert!(!narrow_tools.is_empty());
    assert!(
        narrow_tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == json!(true))
    );

    let mut limited = access(Role::Root, &["*"]);
    limited.accounts = vec!["00000000-0000-4000-8000-000000000001".to_owned()];
    let limited_tools = all_tools(&tools(&limited)).await;
    assert!(limited_tools.iter().any(|t| t["name"] == "access.get"));
    assert!(limited_tools.iter().any(|t| t["name"] != "access.get"));
    assert!(limited_tools.iter().all(|t| {
        t["name"] == "access.get"
            || t["description"]
                .as_str()
                .unwrap()
                .contains(" /api/accounts/{")
    }));
}

#[tokio::test]
async fn both_protocol_eras_are_answered() {
    let d = Recorder::default();
    let a = access(Role::User, &["*"]);
    let s = Server {
        access: &a,
        mode: ToolMode::Catalog,
        dispatch: &d,
    };
    let init = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } }))
        .await
        .unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("(user)")
    );
    let old = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": "2024-11-05" } }))
        .await
        .unwrap();
    assert_eq!(old["result"]["protocolVersion"], PRIOR_PROTOCOL_VERSIONS[0]);
    assert!(
        s.handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await
            .is_none()
    );

    let meta = json!({ "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION, "io.modelcontextprotocol/clientCapabilities": {} });
    let discover = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "server/discover", "params": { "_meta": meta } }))
        .await
        .unwrap();
    assert_eq!(discover["result"]["resultType"], "complete");
    assert_eq!(discover["result"]["cacheScope"], "private");
    assert_eq!(
        discover["result"]["supportedVersions"],
        json!([PROTOCOL_VERSION])
    );
    let wrong = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": "1900-01-01" } } }))
        .await
        .unwrap();
    assert_eq!(wrong["error"]["code"], UNSUPPORTED_VERSION);
    let unknown = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 5, "method": "sampling/createMessage" }))
        .await
        .unwrap();
    assert_eq!(unknown["error"]["code"], METHOD_NOT_FOUND);
}

fn call(id: i64, name: &str, arguments: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } })
}

#[tokio::test]
async fn a_destructive_call_runs_only_with_its_confirmation() {
    let d = Recorder::default();
    let a = access(Role::Root, &["*"]);
    let s = Server {
        access: &a,
        mode: ToolMode::Catalog,
        dispatch: &d,
    };
    let op = xpanel_contract::operations(Surface::Server)
        .iter()
        .find(|o| o.method == "POST" && o.path == "/api/accounts/{id}/suspend")
        .unwrap();
    let args = json!({ "operation": op.id, "params": { "id": "bob" } });
    let refused = s.handle(&call(1, "change", args.clone())).await.unwrap();
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        refused["result"]["structuredContent"]["error"],
        "confirmation-required"
    );
    assert!(
        d.0.lock().unwrap().is_empty(),
        "nothing is sent unconfirmed"
    );

    let wrong_tool = s.handle(&call(2, "read", args.clone())).await.unwrap();
    assert_eq!(wrong_tool["result"]["isError"], true);

    let mut confirmed = args;
    confirmed["confirm"] = json!(op.id);
    let done = s.handle(&call(3, "change", confirmed)).await.unwrap();
    assert_eq!(done["result"]["isError"], false, "{done}");
    let sent = d.0.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "POST");
    assert_eq!(sent[0].1, "/api/accounts/bob/suspend");
}

#[tokio::test]
async fn operation_tools_carry_annotations_and_send_their_path() {
    let d = Recorder::default();
    let a = access(Role::User, &["*"]);
    let s = Server {
        access: &a,
        mode: ToolMode::Operations,
        dispatch: &d,
    };
    let tools = all_tools(&s).await;
    let delete = tools
        .iter()
        .find(|t| t["annotations"]["destructiveHint"] == json!(true))
        .unwrap();
    assert!(
        delete["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("confirm"))
    );
    let read = xpanel_contract::operations(Surface::Account)
        .iter()
        .find(|o| o.method == "GET" && o.path_params.len() == 1)
        .unwrap();
    let mut args = json!({ "query": { "q": "a b" } });
    args[read.path_params[0]] = json!("x y");
    let reply = s.handle(&call(1, &read.id, args)).await.unwrap();
    assert_eq!(
        reply["result"]["structuredContent"]["status"], 200,
        "{reply}"
    );
    let (_, path, body) = d.0.lock().unwrap()[0].clone();
    assert!(
        path.contains("x%20y") && path.ends_with("?q=a%20b"),
        "{path}"
    );
    assert!(body.is_none());
}

#[tokio::test]
async fn resources_read_state_through_get_operations() {
    let d = Recorder::default();
    let a = access(Role::Root, &["*"]);
    let s = Server {
        access: &a,
        mode: ToolMode::Catalog,
        dispatch: &d,
    };
    let me = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "resources/read", "params": { "uri": "xpanel://access" } }))
        .await
        .unwrap();
    assert!(
        me["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"root\"")
    );
    let templates = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/templates/list" }))
        .await
        .unwrap();
    let template = templates["result"]["resourceTemplates"][0]["uriTemplate"]
        .as_str()
        .unwrap()
        .to_owned();
    let uri = template.split("/{").next().unwrap().to_owned()
        + &"/v".repeat(template.matches("/{").count());
    let read = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/read", "params": { "uri": uri } }))
        .await
        .unwrap();
    assert!(read["result"]["contents"].is_array(), "{read}");
    assert_eq!(d.0.lock().unwrap()[0].0, "GET");
    let missing = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/read", "params": { "uri": "xpanel://op/none" } }))
        .await
        .unwrap();
    assert_eq!(missing["error"]["code"], INVALID_PARAMS);
}

#[test]
fn a_path_parameter_cannot_leave_its_segment() {
    let op = xpanel_contract::operations(Surface::Server)
        .iter()
        .find(|o| o.path == "/api/accounts/{id}/suspend")
        .unwrap();
    let q = Map::new();
    let with = |v: &str| {
        let mut p = Map::new();
        p.insert("id".to_owned(), json!(v));
        request_path(op, &p, &q)
    };
    assert!(with("a/../b").is_err());
    assert!(with("..").is_err());
    assert!(request_path(op, &Map::new(), &q).is_err());
    assert_eq!(with("a?b").unwrap(), "/api/accounts/a%3Fb/suspend");
}

#[tokio::test]
async fn mailbox_and_team_tools_never_inherit_the_accounts_full_catalog() {
    let d = Recorder::default();
    let mailbox = access(Role::Mailbox, &["webmail:read"]);
    let mut team = access(Role::Team, &["*"]);
    team.team_roles = serde_json::from_value(json!(["database"])).unwrap();
    let mut domain = access(Role::User, &["*"]);
    domain.domains = vec!["00000000-0000-4000-8000-000000000001".to_owned()];
    let tools = |a| Server {
        access: a,
        mode: ToolMode::Operations,
        dispatch: &d,
    };
    let mail = all_tools(&tools(&mailbox)).await;
    assert!(!mail.is_empty());
    assert!(mail.iter().all(|t| (t["name"] == "access.get"
        || t["name"].as_str().unwrap().starts_with("webmail."))
        && t["annotations"]["readOnlyHint"] == true));
    let db = names(&all_tools(&tools(&team)).await);
    assert!(db.iter().any(|id| id.starts_with("databases.")));
    assert!(
        !db.iter()
            .any(|id| id.starts_with("domains.") || id.starts_with("server."))
    );
    let narrowed = names(&all_tools(&tools(&domain)).await);
    assert!(narrowed.iter().any(|id| id.starts_with("domains.")));
    assert!(
        !narrowed
            .iter()
            .any(|id| id == "domains.list" || id.starts_with("databases."))
    );
}
