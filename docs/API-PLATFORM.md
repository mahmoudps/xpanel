# API platform: contract, tokens, SDK and MCP

This document describes how programs reach xPanel: the HTTP API, the API tokens that authenticate them, the
OpenAPI contract that describes the API, the TypeScript SDK generated from it, and the Model Context Protocol (MCP)
server that offers the same functions to AI agents. All four come from one source, the route catalog, and all four
go through the same authorization path as the web interface.

## 1. What exists

### Surfaces

| Surface | Port | Who | Contract | Command line |
|---|---|---|---|---|
| xPanel, the account API | 2083 | account owners and team members within their grants | `/api/account/developer/openapi` | `xuapi` |
| xWHM, the server API | 2087 | root and resellers | `/api/server/panel/developer/openapi` | `xwhmapi` |
| xMail | 2096 | mailbox logins | `/api/webmail/developer/openapi` | none |

One router serves every listener. `xpanel_core::authz::entry_point_allows_api_route` confines each route to its
listeners, so a route that is not on a surface answers 404 there.

### The canonical sources

- **Route catalog** (`rust/crates/xpanel-cli/src/functions.rs`): every route a token may call, as
  `module`, `function`, method and path. `xuapi` and `xwhmapi` read it; so do the contract, the SDK and MCP.
- **Route policy** (`xpanel_core::authz::policy_for_request`): for a path and method, the resource, the scope
  (`resource:read` or `resource:write`), the reseller ACL, whether only root may call it and the tool features it
  needs. A route without a policy is refused to every token (fail closed).
- **Contract** (`rust/crates/xpanel-contract`): joins the two. Each operation gets its scope, roles, reseller
  ACL, effect (`read`, `write`, `destructive`) and idempotency. Operations without a policy are left out.

`xpanel-contract`'s tests keep the three in step: every token route of the router is in the catalog, no catalog
path is a phantom, every operation has a policy and a role, and the published OpenAPI files are current.

### Authentication and authorization

| Credential | Where | Notes |
|---|---|---|
| Session cookie + CSRF | browser | Origin and `Sec-Fetch-Site` checked on every change |
| API token (`Authorization: Bearer xp_...`) | the issuing listener | refused with a cookie, and on `/api/auth/*`, `/api/handoff/*`, `/api/security/*` |
| Local socket (`SO_PEERCRED`) | `/run/xpanel-api/{xuapi,xwhmapi}.sock` | the OS user is the caller; root may act as an account or reseller |

A bearer request passes these checks in `AppState::resolve_caller` and `AppState::authorize_token_subject`.

1. The token hash exists, is active and has not expired.
2. The client address is in the token's allow-list, when it has one.
3. The principal is enabled on this listener and has no pending password change.
4. The route admits the caller's role and scope. The token's own `/api/access` and `/api/mcp` routes need no scope.
5. The reseller must be active and have the route's ACL. An account requires an active plan with the API token
   feature and the route's features enabled. Team membership, expiry, grants, the team feature and the member
   credential are checked again. A mailbox requires the same email service user, account, login and password revision.
6. Each operation must target an account and domain within the grant's limits.
7. Successful authentication appends an `api.token_call` audit entry with the grant UUID
   (`grantId`), method and path before the handler runs. A failed audit write blocks the call.
   Credential text and user-supplied token names are excluded. Malformed stored grant identities and restrictions fail closed.

Then the handler runs the same ownership, reseller ACL, feature and suspension checks as for a session, because the
token's caller is its principal.

`GET /api/accounts` returns the active account on xPanel, the reseller's own accounts on xWHM and the full
list only for root. The same boundary applies to sessions and tokens. Selecting `accountId` for a domain or
database list on xWHM requires access to the selected account before any records are returned.

## 2. Tokens carry their role

A token belongs to the person who made it and acts with their role. It can only narrow that role:

| Narrowing | How | Checked |
|---|---|---|
| Scopes | `resource:read`, `resource:write`, `resource:*` or `*` | at creation (only the role's resources) and on every call |
| Accounts | up to 64 accounts the issuer may manage (root and resellers) | at creation (ordinary account authorization) and on every call; stored as account ids, so a rename cannot widen it |
| Domains | 1 to 64 hosted names or domain ids, optional for all roles except mailbox | the grant records domain and owning account ids. Authorization checks both again for each domain operation |
| Addresses | up to 16 IP addresses or CIDR ranges | on every call |
| Expiry | 1 to 365 days, required | on every call |

Roles: `root` (server surface, everything), `reseller` (server surface, its own accounts, limited by its ACL),
`user` (account owner, account surface, its own account). The contract computes which resources each role holds
(`xpanel_contract::role_resources`); a reseller cannot ask for a root-only resource, an account owner cannot ask for
a server resource. A `team` token inherits the member's live roles. Even with `*` it cannot administer the
team or obtain an owner credential. The member, other members and the owner have distinct token lists and
cannot change each other's tokens. Editing membership or changing the team password invalidates the grant.

A `mailbox` token can be issued only after a direct sign-in to xMail. The server verifies the sealed session
binding and checks the current mailbox password at issuance. It stores a keyed revision of the credential
and the service user id. Neither the password nor a usable session credential enters the grant. Resetting the
password, removing the mailbox, disabling email or suspending the hosting account blocks subsequent requests.
Mailbox grants serve their own xMail operations, excluding credential settings, list administration requiring
a separate password and attachment links carrying a separate secret. A mailbox grant cannot reach the local
CLI, xPanel or xWHM.

The database migration adds a required subject and domain list to each token. Existing tokens keep the
principal subject and an empty domain list. The earlier account list remains unchanged. The migration
audit checks the ordered migration names, a repeat run and the defaults on the token table.

A domain grant accepts only single-domain paths in `token_domain_target` in the core authorization policy.
These cover site settings, reading custom configuration, HTTPS and redirect settings, domain logs, website
analytics and DNSSEC or zone file reads. A DNS zone must still belong to the same hosting account, even
for a grant issued by root. Lists, bulk changes and operations selecting a domain only through
a body or query are refused. For example, an account session can issue a token with
`{"name":"site","scopes":["domains:read"],"domains":["example.test"],"expiresInDays":7}`,
then use it for `GET /api/domains/{id}/site-settings`. The current account and active domain are verified on
every use, including a tool call through MCP.

Tokens are made, listed, renamed and revoked by a signed-in person through `/api/auth/api-tokens` on xPanel, xWHM or
xMail, or by root's shell (`xwhmapi token create name=ci scopes:='["accounts:read"]' expiresInDays=30`). A token can
never make another token: `/api/auth/*` refuses bearer credentials.
On xPanel the account plan must permit `api-tokens` to list, create or rename tokens. If that permission is
removed, a signed-in owner can still revoke a known token with `POST /api/auth/api-tokens/{id}/revoke`.

A token acts in the role that issued it: the token an account makes on xPanel does not open xWHM, although an account with
reseller access has one login for both, and the token it makes on xWHM does not open xPanel.

`GET /api/audit` and `GET /api/jobs` answer one page with `total` and `nextCursor`; `q` searches the whole list, an audit
entry by its name in either language, its action code, actor, target and address. `GET /api/audit/export?format=csv|json`
streams every entry the same filters match, and `GET /api/audit/integrity` checks the hash chain of the whole log.
A reseller reads the jobs of its own accounts and their logs; any other job answers 404, and only root stops one there.

`GET /api/access` answers who a credential is and how far it reaches: role, username, surface, `via`
(`token`, `session` or `shell`), token id, scopes, account and domain ids, team roles and a reseller's ACL. Any token may call it.

## 3. The OpenAPI contract

- Format: OpenAPI 3.1, generated by `xpanel_contract::openapi::document`.
- Served live at the three contract paths above, and published in the repository as
  `packages/sdk/openapi/account.json`, `packages/sdk/openapi/server.json` and `packages/sdk/openapi/mailbox.json`.
- Each operation has `operationId` (`module_function`), the path parameters, a JSON body for changes, its reply
  and the RFC 9457 problem as its error. Both come from the typed calls of the interface, written by
  `pnpm --filter @xpanel/ui api-bodies` into `rust/crates/xpanel-contract/src/request_bodies.json` and
  `reply_bodies.json`:
  - The body lists the fields the interface sends to that operation, known values as `examples`, and under
    `x-xpanel-always-sent` the fields it never leaves out. An operation the interface does not call with a typed body
    is a plain object: send it once and read the problem, which names the fields it accepts.
  - The `200` reply lists the fields of the type the interface reads it as, in nested objects too. For a read,
    `required` names the fields any caller relies on; for a change, which can answer by what was asked, those every
    caller relies on. Two reads of one field as different types stop the generation. A reply may carry more fields
    than it names. An operation the interface does not read with a typed reply has an empty schema.
  - Every successful reply the API tests receive is checked against what the interface declares for that path
    (`xpanel_contract::reply`): a route with a view in its path or its query has one reply for each view, a path that
    answers each surface with its own fields has one for each, and the routes a token cannot call are checked too.
    One test makes every read of the interface that its fixture can answer
    (`every_read_of_the_interface_fits_its_declared_reply`), so a field the server does not send fails the tests.
  - Extensions: `x-xpanel-function`, `x-xpanel-scope`, `x-xpanel-roles`,
  `x-xpanel-effect`, `x-xpanel-idempotent`, `x-xpanel-reseller-acl`, `x-xpanel-root-only`, `x-xpanel-features`.
- A whole number that can pass 2^53 (`fs.file-max`) travels as text, because JavaScript rounds it: the field uses
  `xpanel_core::exact_integer`, which reads a plain number too. The same check of every reply fails on a larger number.
- After a route change: `XPANEL_WRITE_OPENAPI=1 cargo test -p xpanel-contract`, then
  `pnpm --filter @xpanel/sdk generate`. After a change to what the interface sends or reads: the `api-bodies` command
  above first. The type check and both tests fail while a file is stale.

The API keeps no version numbers before launch: a change is a clean cutover of the contract, the SDK and the UI
together. Errors are RFC 9457 problems with a stable `code`, `detail`, `fields` for validation, `stateChanged: false`
when nothing changed and `unknownOutcome: true` when a change may or may not have happened. A refusal about one input
names it in `fields` as `{ "field": "username" }` (`XpanelError::on_field`), and the form shows the message there.

## 4. TypeScript SDK (`packages/sdk`)

```ts
import { createClient, XpanelApiError } from '@xpanel/sdk'

const api = createClient({ surface: 'server', baseUrl: 'https://panel.example.com:2087', token: process.env.XPANEL_TOKEN! })
const accounts = await api.call('accounts.list')
const one = await api.call('accounts.get', { path: { id: 'alice' } })
for await (const page of api.pages('audit.get', { query: { limit: 100 } })) console.log(page)
```

- Operation ids and path parameters are checked by the compiler (`src/operations.ts`, generated from the OpenAPI
  files by `scripts/generate.mjs`).
- Errors are `XpanelApiError` (`status`, `code`, `fields`, `stateChanged`, `unknownOutcome`).
- Idempotent calls (`GET`, `PUT`, `DELETE`) are retried, after 429, 502, 503, 504 or a network failure,
  honouring `Retry-After`. A `POST` or `PATCH` is repeated only with an `idempotencyKey`; without one, read the state
  after an unknown outcome.
- `pages()` follows `nextCursor`. Bodies are typed `unknown`; their fields are in the OpenAPI files.
- `pnpm --filter @xpanel/sdk typecheck` and `pnpm --filter @xpanel/sdk test` run in the fast lane.

The Python client (`packages/sdk-python`, standard library only) has the same operation ids, errors, retries and pages:
`Client("server", base_url, token).call("accounts.list")`. The same generator writes its `operations.json`.

### Repeating a change, and call limits

- A `POST` or `PATCH` by an API token may carry `Idempotency-Key` (1 to 128 visible ASCII characters, kept 24 hours per
  token). The same request again answers the first reply with `Idempotency-Replayed: true` and does not run. The key with
  a different request is a `409`. A refused change gives its key back.
- Which keys were used is stored, so a restart never lets a change run twice. Replies may hold a new secret and stay in
  memory only: after a restart, or above 64 KiB, the repeat is a `409` with `firstStatus`. When the first call did not
  finish, it is a `409` with `unknownOutcome: true`.
- One token may make 600 calls a minute; above that the answer is `429 RATE_LIMITED` with `Retry-After`.

## 5. MCP server (`rust/crates/xpanel-mcp`)

The signed release includes `xpanel-mcp`. Installation and upgrade both expose it at `/usr/local/bin/xpanel-mcp`.

### Transports

| Transport | Entry | Credential |
|---|---|---|
| Streamable HTTP | `POST https://<host>:2087/api/mcp` (server) `:2083/api/mcp` (account) or `:2096/api/mcp` (mailbox) | API token only; a session cookie is refused |
| stdio | `xpanel-mcp [account [--user=<name>] \| server [--reseller=<name>]]` on the server | the OS user, through the command-line socket |

The HTTP endpoint keeps no session: `GET` and `DELETE` answer 405, a notification answers 202, an `Origin` header
must be the panel's own (403 otherwise), and an `Mcp-Method` header must match the body's method.

### Protocol

Both eras are answered: the stateless **2026-07-28** protocol (version in each request's
`_meta["io.modelcontextprotocol/protocolVersion"]`, `server/discover`, `resultType`, `ttlMs` and `cacheScope` on
list results; an unsupported version is -32022) and the `initialize` handshake of 2025-11-25, 2025-06-18 and
2025-03-26 (with `ping`).

### Tools

The tools are the caller's operations from the contract, filtered by role, scopes, reseller ACL, team grants, account and domain limits.
Mailbox tokens see only their own access and xMail tools. Team and account tokens cannot see server tools. Two shapes:

- `?tools=catalog` (default, for any client): `find_operations`, `describe_operation`, `read` (read-only) and
  `change` (destructive). The agent searches, reads the description, then calls. This keeps the tool list small
  on each surface.
- `?tools=operations` (or `--tools=operations`): one tool per operation, named by its id (`accounts.list`), with
  `readOnlyHint`, `destructiveHint`, `idempotentHint` and an input schema of its path parameters, query and body.

A destructive operation (`DELETE`, or a change whose name or path says delete, suspend, restore, restart, revoke and
so on) runs only when the call carries `confirm` set to the operation id; otherwise the result is an error naming
`confirmation-required` and nothing is sent. Clients should show that to the person before they confirm. Path
parameters are percent-encoded and may not hold `/` (except a trailing wildcard), `.` or `..`.

Each tool call is one ordinary API request as the caller, so authorization, validation, rate limits and audit are
exactly those of the API.

### Resources

`xpanel://access` (the caller's access), `xpanel://op/<id>` for parameterless read operations, and templates
`xpanel://op/<id>/{param}` for the rest. Logs and state are read through these read operations.

### Client configuration

```json
{ "mcpServers": { "xpanel": { "type": "http", "url": "https://panel.example.com:2087/api/mcp",
  "headers": { "Authorization": "Bearer ${XPANEL_TOKEN}" } } } }
```

## 6. The interface

xWHM → Panel & integrations → **API & integrations** (root and resellers) and xPanel → Account security → **API &
integrations** (owners and team members), plus xMail → Security for direct mailbox sessions, show the same panel (`apps/ui/src/surfaces/ApiAccess.tsx`): the role a new token
carries, the token list (scopes, reach, last use, expiry), creation (name, expiry, addresses, accounts for root and
resellers, domains for account and server roles, scopes per resource or the whole role), revocation, the OpenAPI link and snippets for curl, the SDK, MCP
over HTTP. Only the server root and the hosting account's own user see their corresponding local
stdio example. Resellers use their scoped HTTP token. Running the plain server command as root
selects the root identity, regardless of which user is signed in to the browser. The token is shown once.

### Copying an example

Each example has a language label, a focusable left-to-right code pane and its own Copy button.
On a narrow screen, focus the pane and scroll horizontally to inspect long lines. The line numbers
are outside the sample. Copy preserves quotes, indentation and line breaks. It never runs the example.
The confirmation follows a successful clipboard write. If the browser denies access, select the code
and copy it manually. The token dialog uses the same explicit copy action. Pasting a real token
into a shared clipboard or chat can expose the account.

The examples reference XPANEL_TOKEN. They never substitute a token from the dialog. Configure
the environment variable in the calling application. For MCP, use the secret interpolation
mechanism supported by the client. A literal placeholder does not authenticate a request.
Run `node tests/ui/code-block.mjs` after building the interface to exercise the clipboard and
direction checks on local fixtures.

## 7. How others do it, and what was taken

| System | Shape | Taken / left |
|---|---|---|
| cPanel UAPI and WHM API 1 | `Module::function` catalogs; tokens per user; WHM tokens with ACL subsets, expiry and IP lists | the module/function catalog, role-bound tokens with ACL subsets, expiry and IP lists |
| Plesk | REST and XML APIs, API keys bound to an administrator and an address | keys bound to a person, address limits |
| DirectAdmin | login keys with a command allow-list, expiry and address limits | narrowing by allow-list (here: scopes and accounts) |
| Stripe | idempotency keys, cursor pagination, typed errors, a published OpenAPI, signed webhooks | idempotency keys, cursor pagination, typed errors, published OpenAPI, signed webhooks |
| GitHub | fine-grained tokens scoped to resources with required expiry; OpenAPI published; HMAC webhooks | required expiry, resource scopes, published OpenAPI |
| Hosting MCP servers | most expose dozens of hand-written tools, a few expose search-then-call | both shapes, generated from the contract; confirmation for destructive tools |

## 8. Left for later

- Field schemas for the requests and replies of the operations the interface does not call itself.
- Published npm and PyPI packages of the SDKs (both live in the repository today).
