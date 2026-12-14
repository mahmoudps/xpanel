import { execFile } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { agentCallerHeaders } from '@xpanel/agent'
import { fail, type Limit, type Locale } from '@xpanel/core'
import type { Db } from '@xpanel/db'
import type { StateStore } from '@xpanel/state'
import type { AuthenticatedCaller } from '../auth.ts'
import { assertAccountFeatures, isMailboxPrincipal } from '../authorization.ts'
import { isMailboxPrincipalUsername, type EntryPoint } from '../entry-points.ts'
import {
  composeDraftFromMessage,
  loadMailDocument,
  messageSizeLimitBytes,
  messageSizeLimitFromPostconf,
  type DkimProbeStatus,
  type MailComposeDraft,
  type MailDocumentFolderCount,
  type MailDocumentRule,
} from './document.ts'
import { mailboxFolderUid, selectedMailboxFolder } from './folder-workspace.ts'
import {
  authorizeMailboxSessionBinding,
  createLocalMailboxTransport,
  openAuthorizedMailboxSession,
  type MailboxTransport,
} from './inbox.ts'
import { readMailboxPreferenceValues, type MailboxPreferenceFields } from './mailbox-preferences.ts'

export const WEBMAIL_CONTEXT_PATH = '/api/webmail/context'
export const WEBMAIL_COMPOSE_DRAFT_PATH = '/api/webmail/compose-draft'

const unchanged = { stateChanged: false } as const

const jsonResponse = (body: unknown, status = 200): Response =>
  new Response(JSON.stringify(body), {
    status,
    headers: {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'private, no-store',
      'x-content-type-options': 'nosniff',
      'referrer-policy': 'same-origin',
    },
  })

const methodNotAllowed = (allow: string): Response =>
  new Response(null, { status: 405, headers: { allow, 'cache-control': 'no-store' } })

const defaultResolveLocale = (url: URL, req: Request): Locale => {
  const queryLang = url.searchParams.get('lang')
  if (queryLang === 'ar' || queryLang === 'en') return queryLang
  const accept = req.headers.get('accept-language')?.toLowerCase() ?? ''
  return /\bar\b/.test(accept) ? 'ar' : 'en'
}

const defaultReadPostfixMain = (): string | null => {
  try {
    return readFileSync('/etc/postfix/main.cf', 'utf8')
  } catch {
    return null
  }
}

const defaultReadDkimSigning = (): Readonly<Record<string, { selector: string; dnsTxt: string }>> => {
  const dkimByDomain: Record<string, { selector: string; dnsTxt: string }> = {}
  try {
    const parsed = JSON.parse(readFileSync('/etc/opendkim/signing.json', 'utf8')) as {
      domains?: Record<string, { selector?: unknown; dnsTxt?: unknown }>
    }
    for (const [name, row] of Object.entries(parsed.domains ?? {})) {
      if (row && typeof row.selector === 'string' && typeof row.dnsTxt === 'string') {
        dkimByDomain[name] = { selector: row.selector, dnsTxt: row.dnsTxt }
      }
    }
  } catch {
    /* No published signing material; probe status remains the label. */
  }
  return dkimByDomain
}

const defaultReadPostconfSizeLimit = async (): Promise<number | null> => {
  try {
    const output = await new Promise<string>((resolve, reject) => {
      execFile(
        '/usr/sbin/postconf',
        ['-h', 'message_size_limit'],
        { encoding: 'utf8', timeout: 2000, maxBuffer: 1024, windowsHide: true },
        (error, stdout) => {
          if (error) reject(error)
          else resolve(stdout)
        },
      )
    })
    return messageSizeLimitFromPostconf(output)
  } catch {
    return null
  }
}

export interface WebmailContextPayload {
  mailbox: string
  quotaUsedMb: number | null
  quotaUsedBytes: number | null
  quotaLimitMb: Limit | null
  folderCounts: MailDocumentFolderCount[] | null
  vacationEnabled: boolean | null
  sieveRules: MailDocumentRule[] | null
  identityDkim: string | null
  identitySpf: string | null
  identitySize: string | null
  identitySizeBytes: number | null
  preferences: MailboxPreferenceFields | null
  mailListFailed?: boolean
}

export interface WebmailComposeDraftPayload {
  mailbox: string
  folder: string
  uid: number
  mode: 'reply' | 'reply-all' | 'forward'
  composeDraft: MailComposeDraft
}

export interface MailContextRoutesPorts {
  entryPoint?: EntryPoint
  db: Db
  store: StateStore
  serverSecret: string
  requireCaller(req: Request): Promise<AuthenticatedCaller>
  mailboxTransport?: MailboxTransport
  mailboxEnvironment?: Readonly<NodeJS.ProcessEnv>
  agentApp?: { fetch: (req: Request) => Promise<Response> } | null
  agentToken?: string
  readPostfixMain?: () => string | null
  readDkimSigning?: () => Readonly<Record<string, { selector: string; dnsTxt: string }>>
  readPostconfSizeLimit?: () => Promise<number | null>
  resolveLocale?: (url: URL, req: Request) => Locale
}

const assertMailboxCaller = (caller: AuthenticatedCaller): void => {
  if (
    !isMailboxPrincipal(caller)
    && !(caller.principal.kind === 'user' && isMailboxPrincipalUsername(caller.principal.username))
  ) {
    fail('FORBIDDEN', 'a signed-in sealed mailbox is required', unchanged)
  }
}

/**
 * xMail metadata context and compose-draft JSON endpoints:
 * - `GET /api/webmail/context`
 * - `GET /api/webmail/compose-draft?mode=reply|reply-all|forward&uid=<n>&folder=<f>`
 */
export async function handleMailContextRoutes(
  req: Request,
  url: URL,
  method: string,
  ports: MailContextRoutesPorts,
): Promise<Response | null> {
  if (url.pathname !== WEBMAIL_CONTEXT_PATH && url.pathname !== WEBMAIL_COMPOSE_DRAFT_PATH) {
    return null
  }
  if (ports.entryPoint !== undefined && ports.entryPoint !== 'xmail') {
    return fail('NOT_FOUND', 'route is unavailable on this entry point', unchanged)
  }
  if (method !== 'GET') return methodNotAllowed('GET')

  const caller = await ports.requireCaller(req)
  assertMailboxCaller(caller)

  const transport = ports.mailboxTransport ?? createLocalMailboxTransport(ports.mailboxEnvironment)

  if (url.pathname === WEBMAIL_CONTEXT_PATH) {
    for (const key of url.searchParams.keys()) {
      if (key !== 'lang' || url.searchParams.getAll(key).length !== 1) {
        return fail('VALIDATION', 'webmail context accepts no unsupported query selectors', unchanged)
      }
    }
    const langParam = url.searchParams.get('lang')
    if (langParam !== null && langParam !== 'en' && langParam !== 'ar') {
      return fail('VALIDATION', 'unsupported language selector', unchanged)
    }

    let binding: Awaited<ReturnType<typeof authorizeMailboxSessionBinding>>
    try {
      binding = await authorizeMailboxSessionBinding(ports.db, ports.store, caller)
    } catch (error) {
      if (error instanceof Error && 'code' in error && error.code === 'NOT_FOUND') {
        return fail('FORBIDDEN', 'mailbox authorization is unavailable', unchanged)
      }
      throw error
    }
    const locale = (ports.resolveLocale ?? defaultResolveLocale)(url, req)

    let postfixMain = (ports.readPostfixMain ?? defaultReadPostfixMain)()
    if (postfixMain !== null && messageSizeLimitBytes(postfixMain) === null) {
      const bytes = await (ports.readPostconfSizeLimit ?? defaultReadPostconfSizeLimit)()
      if (bytes !== null) postfixMain = `${postfixMain}\nmessage_size_limit = ${bytes}\n`
    }

    let dkimProbe: DkimProbeStatus = 'unknown'
    if (ports.agentApp && ports.agentToken) {
      try {
        const probeRes = await ports.agentApp.fetch(new Request('http://agent.local/host/dkim-probe', {
          headers: agentCallerHeaders({ principalId: caller.principal.id, token: ports.agentToken }),
        }))
        if (probeRes.ok) {
          const probeBody = await probeRes.json() as { status?: unknown }
          if (probeBody.status === 'signing' || probeBody.status === 'refused' || probeBody.status === 'unknown') {
            dkimProbe = probeBody.status
          }
        }
      } catch {
        /* Unread probe stays unknown. */
      }
    }

    const dkimByDomain = (ports.readDkimSigning ?? defaultReadDkimSigning)()
    let snap: Awaited<ReturnType<StateStore['readSnapshot']>>
    let preferences: MailboxPreferenceFields | null
    try {
      ;[snap, preferences] = await Promise.all([
        ports.store.readSnapshot(),
        readMailboxPreferenceValues(ports.store, binding.mailbox).catch(() => null),
      ])
    } catch (error) {
      if (error instanceof Error && 'code' in error && error.code === 'NOT_FOUND') {
        return fail('FORBIDDEN', 'mailbox authorization is unavailable', unchanged)
      }
      throw error
    }

    const metadataTransport: MailboxTransport = {
      ...transport,
      list: async () => [],
    }

    const loaded = await loadMailDocument({
      readFirst: false,
      db: ports.db,
      store: ports.store,
      serverSecret: ports.serverSecret,
      sessionId: caller.sessionId,
      transport: metadataTransport,
      postfixMain,
      dkimProbe,
      dkimByDomain,
      zones: snap.zones.map(zone => ({
        name: zone.name,
        records: zone.records.map(record => ({ name: record.name, type: record.type, content: record.content })),
      })),
      locale,
    })

    const payload: WebmailContextPayload = {
      mailbox: loaded.mailbox,
      quotaUsedMb: loaded.quotaUsedMb ?? null,
      quotaUsedBytes: loaded.quotaUsedBytes ?? null,
      quotaLimitMb: loaded.quotaLimitMb ?? null,
      folderCounts: loaded.folderCounts ?? null,
      vacationEnabled: loaded.vacationEnabled ?? null,
      sieveRules: loaded.sieveRules ?? null,
      identityDkim: loaded.identityDkim ?? null,
      identitySpf: loaded.identitySpf ?? null,
      identitySize: loaded.identitySize ?? null,
      identitySizeBytes: loaded.identitySizeBytes ?? null,
      preferences,
      ...(loaded.mailListFailed ? { mailListFailed: true } : {}),
    }
    return jsonResponse(payload)
  }

  for (const key of url.searchParams.keys()) {
    if (!['mode', 'uid', 'folder'].includes(key) || url.searchParams.getAll(key).length !== 1) {
      return fail('VALIDATION', 'compose-draft accepts only mode, uid, and optional folder', unchanged)
    }
  }
  const modeRaw = url.searchParams.get('mode')
  if (modeRaw !== 'reply' && modeRaw !== 'reply-all' && modeRaw !== 'forward') {
    return fail('VALIDATION', 'mode must be reply, reply-all, or forward', unchanged)
  }
  const uid = mailboxFolderUid(url.searchParams.get('uid'))
  const folder = selectedMailboxFolder(url.searchParams.get('folder'))

  let opened: Awaited<ReturnType<typeof openAuthorizedMailboxSession>>
  try {
    opened = await openAuthorizedMailboxSession(ports.db, ports.store, ports.serverSecret, caller)
  } catch (error) {
    if (error instanceof Error && 'code' in error && error.code === 'NOT_FOUND') {
      return fail('FORBIDDEN', 'mailbox authorization is unavailable', unchanged)
    }
    throw error
  }
  const account = await ports.store.getAccount(opened.record.accountId)
  if (!account || account.status !== 'active') {
    return fail('FORBIDDEN', 'mailbox account is unavailable', unchanged)
  }
  await assertAccountFeatures(ports.store, caller, account, ['email-accounts', 'webmail-compose'])

  const source = await transport.read(opened.record.mailbox, opened.password, uid, folder, {
    authorize: async () => {
      await openAuthorizedMailboxSession(ports.db, ports.store, ports.serverSecret, caller)
    },
  })

  const payload: WebmailComposeDraftPayload = {
    mailbox: opened.record.mailbox,
    folder,
    uid,
    mode: modeRaw,
    composeDraft: composeDraftFromMessage({
      mode: modeRaw,
      mailbox: opened.record.mailbox,
      from: source.from,
      ...(source.fromName ? { fromName: source.fromName } : {}),
      to: source.to,
      ...(source.cc ? { cc: source.cc } : {}),
      subject: source.subject,
      body: source.body,
    }),
  }
  return jsonResponse(payload)
}
