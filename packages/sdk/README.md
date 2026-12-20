# @xpanel/sdk

Typed client for the xPanel account API (port 2083), xWHM server API (port 2087) and xMail mailbox API (port 2096). The operations are
generated from the OpenAPI documents in `openapi/`, which the Rust contract crate (`xpanel-contract`) keeps
current. See [docs/API-PLATFORM.md](../../docs/API-PLATFORM.md) for tokens, roles and scopes.

Import the contract for your listener from `@xpanel/sdk/openapi/account.json`,
`@xpanel/sdk/openapi/server.json` or `@xpanel/sdk/openapi/mailbox.json`. Node.js requires
the `with { type: 'json' }` import attribute for these documents.

```ts
import { createClient, XpanelApiError } from '@xpanel/sdk'

const api = createClient({
  surface: 'server', // 'account' for xPanel or 'mailbox' for xMail
  baseUrl: 'https://panel.example.com:2087',
  token: process.env.XPANEL_TOKEN!, // an API token: your role, narrowed by its scopes
})

const access = await api.call('access.get') // who the token is and what it reaches
const account = await api.call('accounts.get', { path: { id: 'alice' } })
for await (const page of api.pages('audit.get', { query: { limit: 100 } })) {
  console.log(page)
}

try {
  await api.call('accounts.create', { body: { username: 'bob' } })
} catch (err) {
  if (err instanceof XpanelApiError && err.unknownOutcome) {
    // The change may have happened: read the state before trying again.
  }
}
```

- Operation ids (`module.function`) and path parameters are checked by the compiler.
- Errors are RFC 9457 problems as `XpanelApiError`: `status`, `code`, `fields`, `stateChanged`, `unknownOutcome`.
- Only idempotent calls (`GET`, `PUT`, `DELETE`) are retried, after 429, 502, 503, 504 or a network failure.
- Bodies and replies are typed `unknown`; the OpenAPI documents list the fields the panel itself sends to each operation and the fields of each reply it reads.

Commands: `pnpm --filter @xpanel/sdk generate` (after the OpenAPI files change), `typecheck`, `test`.
The package runs from its TypeScript sources on Node 26 and in any bundler.

Call `access.get` on any surface to check the token role and restrictions. Account tokens may be limited to
a team member and to particular domain ids. Mailbox clients use the xMail host with a mailbox-issued token.
For example, `mail.call('webmail.context_get')` requires `webmail:read` and always addresses the caller's mailbox.
