import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import type { Account, FeatureList, Plan, ServiceUser } from '@xpanel/core'
import { createTestDb, createUserPrincipal, type Db } from '@xpanel/db'
import type { StateSnapshot, StateStore } from '@xpanel/state'
import type { AuthenticatedCaller } from '../auth.ts'
import { establishHandoffMailboxSession, establishMailboxSession, type MailboxTransport } from './inbox.ts'
import { handleMailContextRoutes, type MailContextRoutesPorts } from './context-routes.ts'

const SERVER_SECRET = 'mail-context-routes-test-secret-32-bytes'
const ACCOUNT_ID = '11111111-1111-4111-8111-111111111111'
const SERVICE_USER_ID = '22222222-2222-4222-8222-222222222222'
const PLAN_ID = '33333333-3333-4333-8333-333333333333'
const FEATURE_LIST_ID = '44444444-4444-4444-8444-444444444444'
const MAILBOX = 'alice@example.test'

const account: Account = {
  id: ACCOUNT_ID,
  username: 'alice',
  uid: 1001,
  gid: 1001,
  home: '/home/alice',
  primaryDomain: 'example.test',
  planId: PLAN_ID,
  ownerId: null,
  status: 'active',
  suspendReason: null,
  contactEmail: 'alice@example.test',
  ipv4: '192.0.2.10',
  shell: 'jailed',
  createdAt: '2026-10-01T00:00:00.000Z',
}

const serviceUser: ServiceUser = {
  id: SERVICE_USER_ID,
  accountId: ACCOUNT_ID,
  login: MAILBOX,
  services: { email: true, ftp: false, webdisk: false },
  mailboxQuotaMb: 500,
  ftpDir: 'public_html',
}

const plan: Plan = {
  id: PLAN_ID,
  name: 'Starter',
  ownerId: null,
  featureListId: FEATURE_LIST_ID,
  resources: { diskMb: 10240, bandwidthMbMonth: 102400, ioReadBps: 50_000_000, ioWriteBps: 50_000_000, ioReadIops: 2000, ioWriteIops: 2000, memoryMb: 1024, maxProcesses: 64, cpuPercent: 200 },
  caps: { addonDomains: 5, aliasDomains: 5, subdomains: 10, mailboxes: 10, forwarders: 10, mailingLists: 2, ftpAccounts: 5, databases: 5, phpWorkers: 4 },
  dedicatedIp: false,
  shell: 'jailed',
  defaultMailboxQuotaMb: 500,
}

const featureList: FeatureList = {
  id: FEATURE_LIST_ID,
  name: 'Standard',
  ownerId: null,
  disabled: [],
}

let db: Db
let closeDb: () => Promise<void>
let rootDir: string
let caller: AuthenticatedCaller
let handoffCaller: AuthenticatedCaller
let store: StateStore

const mockTransport = (listSpy = vi.fn(async () => [])): MailboxTransport => ({
  verify: async () => undefined,
  list: listSpy,
  read: async (_mailbox, _password, uid, folder) => ({
    uid,
    from: 'sender@other.test',
    fromName: 'Sender Name',
    to: `${MAILBOX}, colleague@other.test`,
    cc: 'manager@other.test',
    subject: 'Quarterly Update',
    receivedAt: '2026-11-01T10:00:00.000Z',
    unread: false,
    sizeBytes: 120,
    body: 'Line one\nLine two',
    ...(folder === 'Sent' ? { subject: 'Sent Subject' } : {}),
  }),
  remove: async () => undefined,
  counts: async () => [{ folder: 'INBOX', total: 4, unread: 1 }],
  quota: async () => ({ usedMb: 12.5, usedBytes: 13_107_200 }),
  send: async () => ({ messageId: '<1@example.test>', savedToSent: true }),
})

beforeAll(async () => {
  const testDb = await createTestDb()
  db = testDb.db
  closeDb = testDb.close
  rootDir = await mkdtemp(join(tmpdir(), 'xp-mail-ctx-'))

  const snapshot: StateSnapshot = {
    revision: 1,
    checksum: 'a'.repeat(64),
    uidAllocator: { nextUid: 1002, allocated: [] },
    accounts: [{ ...account, suspendedAt: null }],
    plans: [plan],
    featureLists: [featureList],
    resellers: [],
    domains: [],
    databases: [],
    databaseUsers: [],
    serviceUsers: [{
      ...serviceUser,
      domainId: '55555555-5555-4555-8555-555555555555',
      localPart: 'alice',
      passwordHash: 'hash',
    }],
    certificates: [],
    zones: [{
      id: 'z1',
      name: 'example.test',
      accountId: ACCOUNT_ID,
      serial: 2026110101,
      records: [
        { id: 'r1', zone: 'example.test', name: '@', type: 'TXT', ttl: 3600, content: 'v=spf1 a mx ~all', priority: null },
        { id: 'r2', zone: 'example.test', name: '_dmarc', type: 'TXT', ttl: 3600, content: 'v=DMARC1; p=reject', priority: null },
      ],
    }],
    cronJobs: [],
    firewall: { rules: [], prefixLists: [] },
    server: null,
  }

  store = {
    rootDir,
    readSnapshot: async () => snapshot,
    getServiceUser: async (id: string) => (id === SERVICE_USER_ID ? serviceUser : null),
    getServiceUserByLogin: async (login: string) => (login.toLowerCase() === MAILBOX ? serviceUser : null),
    getAccount: async (id: string) => (id === ACCOUNT_ID ? account : null),
    getPlan: async (id: string) => (id === PLAN_ID ? plan : null),
    getFeatureList: async (id: string) => (id === FEATURE_LIST_ID ? featureList : null),
  } as unknown as StateStore

  const established = await establishMailboxSession({
    db,
    store,
    serverSecret: SERVER_SECRET,
    transport: mockTransport(),
    entryPoint: 'xmail',
    mailbox: MAILBOX,
    password: 'mailbox-password',
    ip: '127.0.0.1',
    userAgent: 'vitest',
  })

  caller = {
    principal: established.principal,
    principalRecord: established.principalRecord,
    sessionId: established.session.id,
    sessionToken: established.rawToken,
    apiTokenId: null,
    scopes: [],
    csrfValid: true,
    mfaVerified: true,
  }

  const ownerPrincipal = await createUserPrincipal(db, {
    username: 'alice',
    accountId: ACCOUNT_ID,
    passwordHash: '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg',
  })

  const handedOff = await establishHandoffMailboxSession({
    db,
    entryPoint: 'xmail',
    mailbox: MAILBOX,
    serviceUserId: SERVICE_USER_ID,
    accountId: ACCOUNT_ID,
    impersonator: { principalId: ownerPrincipal.id, login: 'alice' },
    ttlMs: 60_000,
    ip: '127.0.0.1',
    userAgent: 'vitest',
  })

  handoffCaller = {
    principal: handedOff.principal,
    principalRecord: handedOff.principalRecord,
    sessionId: handedOff.session.id,
    sessionToken: handedOff.rawToken,
    apiTokenId: null,
    scopes: [],
    csrfValid: true,
    mfaVerified: true,
  }

  await mkdir(join(rootDir, 'extended', 'webmail', 'preferences'), { recursive: true })
  await writeFile(join(rootDir, 'extended', 'webmail', 'preferences', `${encodeURIComponent(MAILBOX)}.json`), JSON.stringify({
    mailbox: MAILBOX,
    ownerAuthority: { accountId: ACCOUNT_ID, serviceUserId: SERVICE_USER_ID, mailbox: MAILBOX },
    density: 'compact',
    messagesPerPage: 50,
    replyIdentityId: null,
    dateFormat: 'utc',
    updatedAt: '2026-11-01T00:00:00.000Z',
  }))
})

afterAll(async () => {
  await rm(rootDir, { recursive: true, force: true })
  await closeDb()
})

const makePorts = (over: Partial<MailContextRoutesPorts> = {}): MailContextRoutesPorts => ({
  entryPoint: 'xmail',
  db,
  store,
  serverSecret: SERVER_SECRET,
  requireCaller: async () => caller,
  mailboxTransport: mockTransport(),
  agentApp: {
    fetch: async () => Response.json({ status: 'signing' }),
  },
  agentToken: 'a'.repeat(64),
  readPostfixMain: () => 'message_size_limit = 26214400\n',
  readDkimSigning: () => ({ 'example.test': { selector: 'default', dnsTxt: 'v=DKIM1; k=rsa;' } }),
  ...over,
})

describe('xMail context and compose-draft routes', { tags: ['feature'] }, () => {
  it('returns consolidated /api/webmail/context metadata without fetching message bodies', async () => {
    const listSpy = vi.fn(async () => [])
    const url = new URL('https://mail.example.test:2096/api/webmail/context')
    const res = await handleMailContextRoutes(new Request(url), url, 'GET', makePorts({
      mailboxTransport: mockTransport(listSpy),
    }))
    expect(res?.status).toBe(200)
    expect(listSpy).not.toHaveBeenCalled()
    const body = await res!.json() as Record<string, any>
    expect(body).toMatchObject({
      mailbox: MAILBOX,
      quotaUsedMb: 12.5,
      quotaUsedBytes: 13_107_200,
      quotaLimitMb: 500,
      folderCounts: [{ folder: 'INBOX', total: 4, unread: 1 }],
      vacationEnabled: false,
      sieveRules: [],
      identitySize: '25 MB',
      identitySizeBytes: 26214400,
      preferences: { density: 'compact', messagesPerPage: 50, replyIdentityId: null, dateFormat: 'utc' },
    })
    expect(body.identityDkim).toContain('default')
    expect(body.identitySpf).toContain('v=spf1 a mx ~all')
    expect(body.identitySpf).toContain('v=DMARC1; p=reject')
  })

  it('builds reply, reply-all, and forward compose drafts from /api/webmail/compose-draft', async () => {
    const replyUrl = new URL('https://mail.example.test:2096/api/webmail/compose-draft?mode=reply&uid=42&folder=INBOX')
    const replyRes = await handleMailContextRoutes(new Request(replyUrl), replyUrl, 'GET', makePorts())
    expect(replyRes?.status).toBe(200)
    expect(await replyRes!.json()).toEqual({
      mailbox: MAILBOX,
      folder: 'INBOX',
      uid: 42,
      mode: 'reply',
      composeDraft: {
        to: 'Sender Name <sender@other.test>',
        cc: '',
        subject: 'Re: Quarterly Update',
        body: '\n\n> Line one\n> Line two',
      },
    })

    const replyAllUrl = new URL('https://mail.example.test:2096/api/webmail/compose-draft?mode=reply-all&uid=42')
    const replyAllRes = await handleMailContextRoutes(new Request(replyAllUrl), replyAllUrl, 'GET', makePorts())
    expect(await replyAllRes!.json()).toMatchObject({
      folder: 'INBOX',
      mode: 'reply-all',
      composeDraft: {
        to: 'Sender Name <sender@other.test>',
        cc: 'colleague@other.test, manager@other.test',
        subject: 'Re: Quarterly Update',
      },
    })

    const fwdUrl = new URL('https://mail.example.test:2096/api/webmail/compose-draft?mode=forward&uid=7&folder=Sent')
    const fwdRes = await handleMailContextRoutes(new Request(fwdUrl), fwdUrl, 'GET', makePorts())
    expect(await fwdRes!.json()).toMatchObject({
      folder: 'Sent',
      uid: 7,
      mode: 'forward',
      composeDraft: {
        to: '',
        cc: '',
        subject: 'Fwd: Sent Subject',
      },
    })
  })

  it('refuses handed-off sessions for compose-draft, non-mailbox callers, wrong entryPoint, and invalid selectors', async () => {
    const ctxUrl = new URL('https://mail.example.test:2096/api/webmail/context')
    await expect(handleMailContextRoutes(new Request(ctxUrl), ctxUrl, 'GET', makePorts({ entryPoint: 'xpanel' }))).rejects.toMatchObject({ code: 'NOT_FOUND' })
    expect((await handleMailContextRoutes(new Request(ctxUrl, { method: 'POST' }), ctxUrl, 'POST', makePorts()))!.status).toBe(405)

    const badCtxQuery = new URL('https://mail.example.test:2096/api/webmail/context?mailbox=bob@example.test')
    await expect(handleMailContextRoutes(new Request(badCtxQuery), badCtxQuery, 'GET', makePorts())).rejects.toMatchObject({ code: 'VALIDATION' })

    await expect(handleMailContextRoutes(new Request(ctxUrl), ctxUrl, 'GET', makePorts({
      requireCaller: async () => ({ ...caller, principal: { kind: 'user', id: caller.principal.id, username: 'alice', accountId: ACCOUNT_ID } }),
    }))).rejects.toMatchObject({ code: 'FORBIDDEN' })

    const draftUrl = new URL('https://mail.example.test:2096/api/webmail/compose-draft?mode=reply&uid=1')
    await expect(handleMailContextRoutes(new Request(draftUrl), draftUrl, 'GET', makePorts({
      requireCaller: async () => handoffCaller,
    }))).rejects.toMatchObject({ code: 'SERVICE_UNAVAILABLE', detail: { mailboxCredential: 'unavailable' } })

    const badMode = new URL('https://mail.example.test:2096/api/webmail/compose-draft?mode=delete&uid=1')
    await expect(handleMailContextRoutes(new Request(badMode), badMode, 'GET', makePorts())).rejects.toMatchObject({ code: 'VALIDATION' })

    const badUid = new URL('https://mail.example.test:2096/api/webmail/compose-draft?mode=reply&uid=0')
    await expect(handleMailContextRoutes(new Request(badUid), badUid, 'GET', makePorts())).rejects.toMatchObject({ code: 'VALIDATION' })

    const other = new URL('https://mail.example.test:2096/api/webmail/inbox')
    expect(await handleMailContextRoutes(new Request(other), other, 'GET', makePorts())).toBeNull()
  })
})
