#!/usr/bin/env node
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { dirname, extname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { injectTestScript, recordCspViolations } from '../browser/csp-violations.mjs'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../..')
const DEFAULT_DIST_DIR = resolve(ROOT, 'apps/ui/dist')
const NON_ASCII_DIGIT_RE = /[\u0660-\u0669\u06F0-\u06F9]/
const CSP_HEADER =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'self' https:;"

const CONTENT_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.woff2': 'font/woff2',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
}

const SURFACE_ROUTES = {
  xpanel: { loginHome: '/home', dashboard: '/home', list: '/domains' },
  xwhm: { loginHome: '/whm', dashboard: '/whm', list: '/whm/accounts' },
  xmail: { loginHome: '/mail/inbox', dashboard: '/mail/overview', list: '/mail/contacts' },
}

function buildContextPayload(surface) {
  return {
    surface,
    entryPoint: surface,
    mfaMode: 'disabled',
    supportEmail: 'support@example.test',
    publicOrigin: null,
    defaultLocale: 'en',
    externalProviders: [],
    branding: {
      companyName: 'xPanel QA',
      productName: surface === 'xwhm' ? 'xWHM' : surface === 'xmail' ? 'xMail' : 'xPanel',
      footerText: '',
      defaultTheme: 'light',
      defaultDensity: 'comfortable',
      logoUrl: null,
      faviconUrl: null,
    },
    offlineMode: false,
    offlineMessage: null,
    handoffFailed: false,
  }
}

function buildMePayload(surface, state) {
  const principal =
    surface === 'xwhm'
      ? { kind: 'root', id: 'root', username: 'root', login: 'root' }
      : { kind: 'user', id: 'acct-1', accountId: 'acct-1', username: 'owner', login: 'owner' }
  return {
    entryPoint: surface,
    surface,
    home: SURFACE_ROUTES[surface].dashboard,
    principal,
    ...(surface === 'xmail' ? { mailbox: 'owner@example.test' } : {}),
    totpEnabled: false,
    mfaMode: 'disabled',
    passwordChangeRequired: false,
    mfaEnrollmentRequired: false,
    csrfToken: state.csrfToken,
    impersonation: null,
    personalPreferences: {
      locale: state.locale,
      notifications: { announcements: true },
      revision: state.prefRevision,
    },
    adminPreferences: {
      language: state.locale,
      theme: state.theme,
      density: 'comfortable',
      revision: state.prefRevision,
    },
    qualificationMode: false,
    activeGeneration: { id: 'gen-smoke-1', activatedAt: '2026-12-14T00:00:00Z' },
  }
}

async function readJsonBody(req) {
  const chunks = []
  for await (const chunk of req) chunks.push(chunk)
  const raw = Buffer.concat(chunks).toString('utf8')
  if (!raw.trim()) return {}
  return JSON.parse(raw)
}

function buildSmokeFixtures() {
  const plan = {
    id: 'plan-starter',
    name: 'Starter',
    ownerId: null,
    featureListId: 'default',
    resources: {
      diskMb: 10240,
      bandwidthMbMonth: 102400,
      ioReadBps: 52428800,
      ioWriteBps: 26214400,
      ioReadIops: 1000,
      ioWriteIops: 500,
      memoryMb: 1024,
      maxProcesses: 50,
      cpuPercent: 100,
      phpWorkers: 4,
    },
    caps: {
      addonDomains: 10,
      aliasDomains: 10,
      subdomains: 20,
      mailboxes: 25,
      forwarders: 25,
      mailingLists: 5,
      ftpAccounts: 10,
      databases: 10,
      phpWorkers: 4,
    },
    dedicatedIp: false,
    shell: 'jailed',
    defaultMailboxQuotaMb: 1024,
    enforceBandwidth: true,
  }

  const account1 = {
    id: 'acct-1',
    username: 'owner',
    uid: 1001,
    gid: 1001,
    home: '/home/owner',
    primaryDomain: 'example.com',
    planId: 'plan-starter',
    ownerId: null,
    status: 'active',
    suspendReason: null,
    contactEmail: 'owner@example.test',
    ipv4: '192.0.2.10',
    ipv6: null,
    shell: 'jailed',
    createdAt: '2026-12-01T00:00:00Z',
  }

  const account2 = {
    id: 'acct-2',
    username: 'client2',
    uid: 1002,
    gid: 1002,
    home: '/home/client2',
    primaryDomain: 'client2.example.test',
    planId: 'plan-starter',
    ownerId: null,
    status: 'active',
    suspendReason: null,
    contactEmail: 'client2@example.test',
    ipv4: '192.0.2.11',
    ipv6: null,
    shell: 'none',
    createdAt: '2026-12-02T00:00:00Z',
  }

  const phpDefaults = {
    version: '8.4',
    handler: 'fpm',
    fpm: {
      mode: 'ondemand',
      maxChildren: 8,
      startServers: 2,
      minSpareServers: 1,
      maxSpareServers: 3,
      maxRequests: 500,
      processIdleTimeoutSec: 30,
    },
    ini: {},
  }

  const domains = [
    {
      id: 'dom-1',
      accountId: 'acct-1',
      name: 'example.com',
      kind: 'primary',
      parentId: null,
      docRoot: '/home/owner/public_html',
      siteType: 'php',
      upstream: null,
      redirect: null,
      php: phpDefaults,
      wildcard: false,
      certificateId: 'cert-1',
      suspended: false,
      expiresAt: null,
      pathQuotaMb: 'unlimited',
      forceHttps: true,
    },
    {
      id: 'dom-2',
      accountId: 'acct-1',
      name: 'blog.example.com',
      kind: 'addon',
      parentId: null,
      docRoot: '/home/owner/domains/blog.example.com/public_html',
      siteType: 'php',
      upstream: null,
      redirect: null,
      php: phpDefaults,
      wildcard: false,
      certificateId: null,
      suspended: false,
      expiresAt: null,
      pathQuotaMb: 'unlimited',
      forceHttps: false,
    },
  ]

  const certificates = [
    {
      id: 'cert-1',
      accountId: 'acct-1',
      names: ['example.com'],
      source: 'acme',
      challenge: 'http-01',
      notAfter: '2027-03-01T00:00:00Z',
      autoRenew: true,
    },
  ]

  return {
    accountHome: {
      account: account1,
      plan,
      domains,
      certificates,
      generationId: 15,
      generationActivatedAt: '2026-12-14T00:00:00Z',
      autoSsl: {
        state: 'active',
        nextRunAt: '2026-12-15T02:00:00Z',
        lastRunAt: '2026-12-14T02:00:00Z',
        reason: null,
        renewDays: 30,
      },
      usage: {
        phpVersion: '8.4',
        diskBytes: 268435456,
        memoryBytes: 134217728,
        processCount: 3,
        bandwidth: 'unmeasured',
        bandwidthMonth: {
          month: '2026-12',
          totalBytes: 536870912,
          limitBytes: 107374182400,
          usedPercent: 1,
          enforced: true,
          limited: false,
        },
      },
      databases: [],
      databaseUsers: [],
      serviceUsers: [
        {
          id: 'su-1',
          accountId: 'acct-1',
          login: 'owner@example.com',
          services: { email: true, ftp: false, webdisk: false },
          mailboxQuotaMb: 1024,
          ftpDir: '/home/owner',
        },
      ],
      lastSignInAt: '2026-12-13T18:00:00Z',
      recentAudit: [],
      announcements: [],
      plugins: [],
    },
    domainsWorkspace: {
      context: { accountId: 'acct-1', home: '/home/owner' },
      revision: 'dom-rev-1',
      domains,
      limits: { addonDomains: 10, aliasDomains: 10, subdomains: 20 },
      removals: [
        { domainId: 'dom-1', childCount: 0, serviceUserCount: 1, canRemove: false },
        { domainId: 'dom-2', childCount: 0, serviceUserCount: 0, canRemove: true },
      ],
    },
    serverHealth: {
      observedAt: '2026-12-14T00:00:00.000Z',
      host: 'read',
      thresholds: {},
      counts: { ok: 1, warning: 1, problem: 0, unavailable: 0 },
      checks: [
        { id: 'load', state: 'ok', reason: 'load_ok', facts: { load1: 0.42, load5: 0.35, load15: 0.28, processors: 4, perProcessor: 0.09 } },
        { id: 'reboot', state: 'warning', reason: 'reboot_required', facts: {} },
      ],
    },
    serverOverview: {
      hostname: 'panel.example.test',
      panelHostname: 'panel.example.test',
      hostSample: {
        hostname: 'panel.example.test',
        load1: 0.42,
        load5: 0.35,
        load15: 0.28,
        cores: 4,
        memory: { totalBytes: 8589934592, availableBytes: 5368709120 },
        disk: { mount: '/', totalBytes: 107374182400, usedBytes: 21474836480, availableBytes: 85899345920 },
        system: 'Ubuntu 24.04 LTS',
        uptimeSeconds: 86400,
        cpuModel: null,
        inodes: null,
        kernel: null,
        engine: null,
        panelVersion: null,
        panelDomain: null,
        sampledAt: '2026-12-14T00:00:00Z',
        enforcedLimits: null,
        observedLimits: null,
      },
      services: [
        { id: 'nginx', label: 'nginx', unit: 'nginx.service', state: 'active' },
        { id: 'mariadb', label: 'MariaDB', unit: 'mariadb.service', state: 'active' },
      ],
      driftCount: 0,
      driftCheckedAt: '2026-12-14T00:00:00Z',
      autoSsl: {
        state: 'active',
        nextRunAt: '2026-12-15T02:00:00Z',
        lastRunAt: '2026-12-14T02:00:00Z',
        reason: null,
        renewDays: 30,
      },
      certificates: 1,
      generationId: 15,
      generationActivatedAt: '2026-12-14T00:00:00Z',
      rollbackGenerationId: 14,
      performanceHistory: {
        from: '2026-12-13T00:00:00Z',
        to: '2026-12-14T00:00:00Z',
        cpuPercent: [12, 15, 14, 18],
        memoryMb: [2048, 2100, 2080, 2120],
      },
      recentAudit: [],
    },
    accountsResponse: {
      accounts: [account1, account2],
      accountUsage: {
        'acct-1': {
          disk: { state: 'read', bytes: 268435456, observedAt: '2026-12-14T00:00:00Z', unmeasured: 0 },
          traffic: { state: 'read', bytes: 536870912, observedAt: '2026-12-14T00:00:00Z', unmeasured: 0 },
        },
        'acct-2': {
          disk: { state: 'read', bytes: 134217728, observedAt: '2026-12-14T00:00:00Z', unmeasured: 0 },
          traffic: { state: 'read', bytes: 268435456, observedAt: '2026-12-14T00:00:00Z', unmeasured: 0 },
        },
      },
    },
    plansResponse: { plans: [plan] },
    resellersResponse: { resellers: [] },
    webmailContext: {
      mailbox: 'owner@example.test',
      quotaUsedMb: 128,
      quotaUsedBytes: 134217728,
      quotaLimitMb: 2048,
      folderCounts: [
        { folder: 'INBOX', total: 12, unread: 2 },
        { folder: 'Sent', total: 4, unread: 0 },
      ],
      vacationEnabled: false,
      sieveRules: [
        { id: 'rule-1', name: 'Newsletters', enabled: true, conditions: [{ field: 'from', comparator: 'contains', value: 'news' }] },
      ],
      identityDkim: true,
      identitySpf: true,
      identitySizeBytes: 26214400,
      preferences: {
        density: 'comfortable',
        messagesPerPage: 25,
        replyIdentityId: null,
        dateFormat: 'local',
      },
    },
    webmailFolders: {
      mailbox: 'owner@example.test',
      observedAt: '2026-12-14T00:00:00Z',
      subscriptionsObserved: true,
      statusComplete: true,
      folders: [
        {
          folder: 'INBOX',
          name: 'Inbox',
          nameDecoded: true,
          leaf: 'INBOX',
          parent: null,
          depth: 0,
          delimiter: '/',
          specialUse: '\\Inbox',
          system: true,
          selectable: true,
          subscribed: true,
          children: 0,
          messages: 1,
          unseen: 1,
        },
        {
          folder: 'Sent',
          name: 'Sent',
          nameDecoded: true,
          leaf: 'Sent',
          parent: null,
          depth: 0,
          delimiter: '/',
          specialUse: '\\Sent',
          system: true,
          selectable: true,
          subscribed: true,
          children: 0,
          messages: 0,
          unseen: 0,
        },
      ],
    },
    webmailInbox: {
      mailbox: 'owner@example.test',
      folder: 'INBOX',
      complete: true,
      capabilities: { move: true, flag: true },
      total: 1,
      offset: 0,
      hasMore: false,
      nextOffset: null,
      messages: [
        {
          uid: 101,
          uidValidity: 1,
          uidValidityObserved: true,
          from: 'alerts@example.test',
          fromName: 'System Alerts',
          to: 'owner@example.test',
          subject: 'Daily summary',
          receivedAt: '2026-12-14T10:00:00Z',
          preview: 'All hosting services are operating normally.',
          unread: true,
          flagged: false,
          sizeBytes: 1024,
        },
      ],
    },
    webmailInboxDetail: {
      mailbox: 'owner@example.test',
      folder: 'INBOX',
      message: {
        uid: 101,
        uidValidity: 1,
        uidValidityObserved: true,
        from: 'alerts@example.test',
        fromName: 'System Alerts',
        to: 'owner@example.test',
        subject: 'Daily summary',
        receivedAt: '2026-12-14T10:00:00Z',
        unread: true,
        flagged: false,
        sizeBytes: 1024,
        body: 'All hosting services are operating normally.',
        attachments: [],
      },
    },
    webmailContacts: {
      context: { mailbox: 'owner@example.test' },
      contacts: [
        {
          id: 'contact-1',
          owner: 'owner@example.test',
          fullName: 'Nadia Haddad',
          email: 'nadia@example.test',
          phone: '+970-59-000-0001',
          organization: 'Example Hosting',
          title: 'Operations Lead',
          groups: ['Operations'],
          shares: [],
          vcard: 'BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Nadia Haddad\r\nEMAIL:nadia@example.test\r\nEND:VCARD',
          createdAt: '2026-12-10T00:00:00Z',
          revision: 'contact-rev-1',
        },
        {
          id: 'contact-2',
          owner: 'owner@example.test',
          fullName: 'Tariq Mansour',
          email: 'tariq@example.test',
          phone: '+970-59-000-0002',
          organization: 'Example Hosting',
          title: 'Systems Engineer',
          groups: [],
          shares: [],
          vcard: 'BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Tariq Mansour\r\nEMAIL:tariq@example.test\r\nEND:VCARD',
          createdAt: '2026-12-11T00:00:00Z',
          revision: 'contact-rev-2',
        },
      ],
    },
    webmailContactGroups: {
      context: { mailbox: 'owner@example.test' },
      groups: [{ name: 'Operations', contactIds: ['contact-1'], revision: 'grp-rev-1' }],
      revision: 'grp-rev-1',
      capacity: { ownedContacts: 2, maxContacts: 1000, groups: 1, maxGroups: 50, maxGroupsPerContact: 10 },
    },
  }
}

export async function createSpaSmokeServer({ distDir = DEFAULT_DIST_DIR, surface = 'xpanel' } = {}) {
  const absDistDir = resolve(ROOT, distDir)
  const indexPath = resolve(absDistDir, 'index.html')
  if (!existsSync(indexPath)) {
    throw new Error(`Built SPA not found at ${indexPath}. Build @xpanel/ui first or pass baseUrl.`)
  }
  const fixtures = buildSmokeFixtures()
  const state = {
    authenticated: false,
    csrfToken: 'smoke-csrf-token-1',
    locale: 'en',
    theme: 'light',
    prefRevision: 'rev-1',
  }

  const openSockets = new Set()
  const server = createServer(async (req, res) => {
    try {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1')
      const pathname = url.pathname

      if (pathname === '/api/auth/context') {
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
        res.end(JSON.stringify(buildContextPayload(surface)))
        return
      }
      if (pathname === '/api/auth/me') {
        if (!state.authenticated) {
          res.writeHead(401, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
          res.end(JSON.stringify({ code: 'UNAUTHORIZED', message: 'Not authenticated' }))
          return
        }
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
        res.end(JSON.stringify(buildMePayload(surface, state)))
        return
      }
      if (pathname === '/api/auth/login' && req.method === 'POST') {
        const body = await readJsonBody(req)
        if (!body.username || !body.password) {
          res.writeHead(400, { 'content-type': 'application/json; charset=utf-8' })
          res.end(JSON.stringify({ code: 'INVALID_CREDENTIALS', message: 'Missing credentials' }))
          return
        }
        state.authenticated = true
        const me = buildMePayload(surface, state)
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
        res.end(
          JSON.stringify({
            principal: me.principal,
            mailbox: me.mailbox,
            entryPoint: surface,
            home: me.home,
            session: { id: 'sess-smoke', expiresAt: '2026-12-15T00:00:00Z', mfaVerified: true },
            csrfToken: state.csrfToken,
            totpEnabled: false,
            mfaMode: 'disabled',
            passwordChangeRequired: false,
            mfaEnrollmentRequired: false,
          }),
        )
        return
      }
      if (pathname === '/api/auth/logout' && req.method === 'POST') {
        state.authenticated = false
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' })
        res.end(JSON.stringify({ ok: true }))
        return
      }
      // The account's theme choice: the default until one is saved, then the saved one.
      if (pathname === '/api/auth/ui-preferences' && (req.method === 'GET' || req.method === 'PUT')) {
        if (req.method === 'PUT') {
          const body = await readJsonBody(req)
          if (body.uiTheme === 'tools-grid' || body.uiTheme === 'standard') state.uiTheme = body.uiTheme
        }
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
        res.end(JSON.stringify({
          state: state.uiTheme ? 'saved' : 'default',
          uiTheme: state.uiTheme ?? 'tools-grid',
          stylesheet: null,
          choices: [{ id: 'tools-grid' }, { id: 'standard' }],
          revision: `ui-preferences-${state.uiTheme ?? 'default'}`,
          updatedAt: null,
        }))
        return
      }
      if (
        pathname === '/api/auth/personal-preferences'
        || pathname === '/api/admin/preferences'
        || pathname === '/api/webmail/preferences'
      ) {
        if (req.method === 'PUT') {
          const body = await readJsonBody(req)
          if (body.locale === 'en' || body.locale === 'ar') state.locale = body.locale
          if (body.language === 'en' || body.language === 'ar') state.locale = body.language
          if (body.theme === 'light' || body.theme === 'dark') state.theme = body.theme
          state.prefRevision = `rev-${Date.now()}`
        }
        const me = buildMePayload(surface, state)
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
        res.end(
          JSON.stringify({
            revision: state.prefRevision,
            ...me.personalPreferences,
            ...me.adminPreferences,
            preferences: { density: 'comfortable', messagesPerPage: 25, replyIdentityId: null, dateFormat: 'local' },
          }),
        )
        return
      }
      if (pathname === '/branding/favicon' || pathname === '/branding/logo') {
        res.writeHead(200, { 'content-type': 'image/svg+xml', 'cache-control': 'no-store' })
        res.end('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16" rx="3" fill="#0A6A5F"/></svg>')
        return
      }
      if (req.method === 'GET') {
        const mockDataRoutes = {
          '/api/account/home': fixtures.accountHome,
          '/api/account/plugins': { items: [] },
          '/api/admin/favorites': { routes: [] },
          ...headerAlertReplies,
          '/api/domains': fixtures.domainsWorkspace,
          '/api/server/overview': fixtures.serverOverview,
          '/api/server/server-health': fixtures.serverHealth,
          '/api/accounts': fixtures.accountsResponse,
          '/api/plans': fixtures.plansResponse,
          '/api/resellers': fixtures.resellersResponse,
          '/api/webmail/context': fixtures.webmailContext,
          '/api/webmail/folders': fixtures.webmailFolders,
          '/api/webmail/inbox': fixtures.webmailInbox,
          '/api/webmail/inbox/101': fixtures.webmailInboxDetail,
          '/api/webmail/contacts': fixtures.webmailContacts,
          '/api/webmail/contact-groups': fixtures.webmailContactGroups,
        }
        if (Object.hasOwn(mockDataRoutes, pathname)) {
          res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
          res.end(JSON.stringify(mockDataRoutes[pathname]))
          return
        }
      }
      if (pathname.startsWith('/api/')) {
        res.writeHead(404, { 'content-type': 'application/json; charset=utf-8' })
        res.end(JSON.stringify({ code: 'NOT_FOUND', message: `Unhandled mock route ${pathname}` }))
        return
      }

      // Serve built static assets cleanly inside absDistDir, falling back to index.html for SPA routes.
      const cleanRel = pathname.replace(/^\/+/, '')
      const candidate = resolve(absDistDir, cleanRel)
      const isStaticAsset =
        cleanRel.length > 0
        && candidate.startsWith(`${absDistDir}/`)
        && existsSync(candidate)
        && (pathname.startsWith('/assets/') || pathname.startsWith('/fonts/'))
      // The scripts that stand beside index.html keep their names, so they are never cached for long.
      const isRootScript = /^\/[\w-]+\.js$/.test(pathname) && existsSync(candidate)

      const targetFile = isStaticAsset || isRootScript ? candidate : indexPath
      const ext = extname(targetFile)
      const contentType = CONTENT_TYPES[ext] ?? 'application/octet-stream'
      res.writeHead(200, {
        'content-type': contentType,
        'cache-control': isStaticAsset ? 'public, max-age=31536000, immutable' : 'no-store',
        'content-security-policy': CSP_HEADER,
        'x-content-type-options': 'nosniff',
        'x-frame-options': 'SAMEORIGIN',
      })
      res.end(readFileSync(targetFile))
    } catch (error) {
      res.writeHead(500, { 'content-type': 'text/plain; charset=utf-8' })
      res.end(error instanceof Error ? error.message : 'Smoke server error')
    }
  })

  server.on('connection', (socket) => {
    openSockets.add(socket)
    socket.on('close', () => openSockets.delete(socket))
  })

  // Minimal RFC 6455 upgrade handler for /api/ws so LiveWsClient connects cleanly with zero console errors.
  server.on('upgrade', (req, socket) => {
    openSockets.add(socket)
    socket.on('close', () => openSockets.delete(socket))
    const url = new URL(req.url ?? '/', 'http://127.0.0.1')
    const key = req.headers['sec-websocket-key']
    if (url.pathname !== '/api/ws' || typeof key !== 'string') {
      socket.destroy()
      return
    }
    const accept = createHash('sha1')
      .update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
      .digest('base64')
    socket.write(
      'HTTP/1.1 101 Switching Protocols\r\n'
        + 'Upgrade: websocket\r\n'
        + 'Connection: Upgrade\r\n'
        + `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
    )
    socket.on('error', () => {})
  })

  await new Promise((resolveListen, rejectListen) => {
    server.once('error', rejectListen)
    server.listen(0, '127.0.0.1', resolveListen)
  })
  const address = server.address()
  const baseUrl = `http://127.0.0.1:${address.port}`

  return {
    baseUrl,
    setAuthenticated(value) {
      state.authenticated = value
    },
    close: () =>
      new Promise((resolveClose, rejectClose) => {
        for (const s of openSockets) s.destroy()
        openSockets.clear()
        server.closeAllConnections?.()
        if (!server.listening) {
          resolveClose()
          return
        }
        server.close(err => (err ? rejectClose(err) : resolveClose()))
      }),
  }
}

async function runAxeAndGeometryAudit(page, expected) {
  await page.evaluate(async () => {
    await document.fonts.ready
    // An endless animation, such as a loading pulse, never finishes: wait only for the ones that end.
    await Promise.all(document.getAnimations().filter(a => a.effect?.getComputedTiming().iterations !== Infinity).map(a => a.finished.catch(() => {})))
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))
  })
  const result = await page.evaluate(async (exp) => {
    const html = document.documentElement
    const bodyText = document.body.innerText ?? ''
    const hasNonAsciiDigits = /[\u0660-\u0669\u06F0-\u06F9]/.test(bodyText)
    const overflowX = html.scrollWidth > window.innerWidth + 1
    const h1Count = document.querySelectorAll('h1').length

    const topbarEl = document.querySelector('header[data-topbar], .ds-topbar')
    const topbarHeight = topbarEl ? topbarEl.getBoundingClientRect().height : 0

    const theadEl = document.querySelector('table thead')
    const theadTop = theadEl ? theadEl.getBoundingClientRect().top : 0

    const firstRowEl = document.querySelector('table tbody tr:not([hidden])')
    const firstRowTop = firstRowEl ? firstRowEl.getBoundingClientRect().top : 0

    const dashboardPrimaryEl = document.querySelector('main section, main .ds-card, [data-ds-wizard]')
    const dashboardPrimaryTop = dashboardPrimaryEl ? dashboardPrimaryEl.getBoundingClientRect().top : 0

    const emptyBulkBarVisible = Array.from(document.querySelectorAll('[data-bulk-bar]')).some((bar) => {
      const s = getComputedStyle(bar)
      const r = bar.getBoundingClientRect()
      const selected = document.querySelectorAll('input[type="checkbox"][data-row-select]:checked').length
      return selected === 0 && !bar.hasAttribute('hidden') && s.display !== 'none' && s.visibility !== 'hidden' && r.height > 0
    })

    const axe = await window.axe.run(document, {
      runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
    })
    const axeViolations = axe.violations
      .filter(v => v.impact === 'serious' || v.impact === 'critical')
      .map((v) => {
        const details = v.nodes
          .slice(0, 2)
          .map((n) => {
            const target = n.target.join(' ')
            const summary = (n.failureSummary ?? '').replace(/\s+/g, ' ').trim().slice(0, 140)
            return summary ? `${target} [${summary}]` : target
          })
          .join('; ')
        return `${v.id}:${v.nodes.length}(${details})`
      })

    return {
      lang: html.lang,
      dir: html.dir,
      theme: html.dataset.theme ?? '',
      surface: html.dataset.surface ?? '',
      h1Count,
      hasNonAsciiDigits,
      overflowX,
      topbarHeight,
      theadTop,
      firstRowTop,
      dashboardPrimaryTop,
      emptyBulkBarVisible,
      axeViolations,
      expected: exp,
    }
  }, expected)

  assert.equal(result.lang, expected.locale, `Expected lang=${expected.locale}, got ${result.lang}`)
  assert.equal(result.dir, expected.locale === 'ar' ? 'rtl' : 'ltr', `Expected dir for ${expected.locale}`)
  assert.equal(result.theme, expected.theme, `Expected data-theme=${expected.theme}, got ${result.theme}`)
  assert.equal(result.h1Count, 1, `Expected single h1, got ${result.h1Count}`)
  assert.equal(result.hasNonAsciiDigits, false, 'Non-ASCII digits detected in rendered body')
  assert.equal(result.overflowX, false, 'Horizontal overflow detected')
  assert.equal(result.emptyBulkBarVisible, false, 'Bulk bar must remain hidden with 0 selected rows')
  assert.deepEqual(result.axeViolations, [], `axe-core WCAG 2.2 AA violations: ${result.axeViolations.join(', ')}`)

  if (expected.desktop) {
    if (result.topbarHeight > 0) {
      assert.ok(result.topbarHeight <= 68, `Topbar height ${result.topbarHeight}px exceeds 68px`)
    }
    if (expected.kind === 'dashboard' && result.dashboardPrimaryTop > 0) {
      assert.ok(
        result.dashboardPrimaryTop <= 260,
        `Dashboard primary workspace top ${result.dashboardPrimaryTop}px exceeds 260px Y-budget`,
      )
    }
    if (expected.kind === 'list') {
      assert.ok(result.theadTop > 0 && result.theadTop <= 290, `Table thead top ${result.theadTop}px exceeds 290px Y-budget`)
      assert.ok(
        result.firstRowTop > 0 && result.firstRowTop <= 340,
        `Table first row top ${result.firstRowTop}px exceeds 340px Y-budget`,
      )
    }
  }

  return result
}

// The disposable Rust fixture has no Dovecot or per-account DAV socket. Only the
// engine's explicit read-only response can account for a browser resource error.
// The reply body is read in Node before the page gets it: a body read from the browser can be
// gone once the page moves on.
async function collectMailAvailability(page, fixtureOrigin) {
  const reads = new Set(['/api/webmail/folders', '/api/webmail/inbox', '/api/webmail/contacts', '/api/webmail/contact-groups'])
  const replies = []
  const notices = []
  await page.route(url => url.origin === fixtureOrigin && reads.has(url.pathname), async route => {
    if (route.request().method() !== 'GET') return route.fallback()
    const response = await route.fetch()
    if (!response.ok()) {
      const body = await response.json().catch(() => ({}))
      replies.push({ url: response.url(), status: response.status(), code: body.code, changed: body.stateChanged })
    }
    await route.fulfill({ response })
  })
  return {
    resourceNotice(message) {
      if (!/^Failed to load resource: .*409 \(Conflict\)$/.test(message.text())) return false
      notices.push(message.location().url)
      return true
    },
    async verify() {
      const results = replies
      const pending = results.map(result => result.url)
      for (const result of results) {
        assert.equal(result.status, 409)
        assert.equal(result.code, 'ENGINE_UNAVAILABLE')
        // Read errors can omit mutation metadata. They must never claim a write.
        if (result.changed !== undefined) assert.equal(result.changed, false)
      }
      for (const url of notices) {
        const index = pending.indexOf(url)
        assert.ok(index >= 0, 'Unmatched mailbox resource error')
        pending.splice(index, 1)
      }
      return [...new Set(results.map(result => new URL(result.url).pathname))].sort()
    },
  }
}

async function attachErrorCollectors(page, mailAvailability) {
  const consoleErrors = []
  const pageErrors = []
  const cspViolations = []

  await recordCspViolations(page, cspViolations)
  page.on('console', (msg) => {
    if (msg.type() === 'error' && !mailAvailability?.resourceNotice(msg)) consoleErrors.push(msg.text())
  })
  page.on('pageerror', err => pageErrors.push(err.message))

  return {
    consoleErrors,
    pageErrors,
    cspViolations,
    assertClean(label) {
      const unexpectedConsole = consoleErrors.filter(text => !/401 \(Unauthorized\)/.test(text))
      assert.deepEqual(unexpectedConsole, [], `${label} console errors: ${unexpectedConsole.join(' | ')}`)
      assert.deepEqual(pageErrors, [], `${label} page errors: ${pageErrors.join(' | ')}`)
      assert.deepEqual(cspViolations, [], `${label} CSP violations: ${JSON.stringify(cspViolations)}`)
    },
  }
}

async function checkPhpAssignments(page, origin) {
  const names = Array.from({ length: 26 }, (_, i) => `web${i + 1}.example.test`)
  const domain = (name, account) => ({ name, account, version: '8.2', handler: 'fpm', inherited: true })
  const domains = [...names.map(name => domain(name, 'alice')), domain('other.example.test', 'alice'), domain('web.example.test', 'bob')]
  const versions = ['8.2', '8.3'].map(version => ({
    version, fpmInstalled: true, lifecycle: { state: 'active' }, extensions: [],
    domainCount: version === '8.2' ? domains.length : 0, accountCount: version === '8.2' ? 2 : 0,
  }))
  const changes = []
  await page.route('**/api/server/php/*', async route => {
    const request = route.request()
    if (request.method() === 'POST' && request.url().endsWith('/assign')) {
      changes.push(request.postDataJSON())
      return route.fulfill({ json: { changed: names, unchanged: [] } })
    }
    return route.fulfill({ json: request.url().endsWith('/manage')
      ? { state: 'read', revision: 'php-rev', defaultVersion: '8.3', versions, domains, installable: [], exceptions: [] }
      : {} })
  })

  await page.goto(`${origin}/whm/software/php?ui=standard&lang=en&theme=light`)
  await page.getByRole('tab', { name: 'Domain assignments' }).click()
  const selectPage = page.getByRole('checkbox', { name: 'Select all rows on this page' })
  const selection = page.locator('[data-bulk-bar]')
  await selectPage.check()
  assert.equal(await selection.getAttribute('aria-label'), '25 selected')
  await page.getByRole('button', { name: 'Filter by account' }).click()
  await page.getByRole('option', { name: 'alice' }).click()
  await selection.waitFor({ state: 'hidden' })
  await selectPage.check()
  await page.getByRole('searchbox', { name: 'Search domains...' }).fill('web')
  await selection.waitFor({ state: 'hidden' })
  await selectPage.check()
  assert.equal(await selection.getAttribute('aria-label'), '25 selected')
  await page.getByRole('button', { name: 'Select all matching domains (26)' }).press('Enter')
  assert.equal(await selection.getAttribute('aria-label'), '26 selected')
  await page.getByRole('button', { name: /Next page/ }).click()
  const last = page.getByRole('checkbox', { name: `Select ${names.at(-1)}` })
  await last.uncheck()
  assert.equal(await selection.getAttribute('aria-label'), '25 selected')
  await selection.getByRole('button', { name: 'Apply' }).click()
  await page.getByRole('dialog', { name: 'Move 25 domains to PHP 8.3?' }).getByRole('button', { name: 'Cancel' }).click()
  assert.deepEqual(changes, [])
  await last.check()
  await selection.getByRole('button', { name: 'Apply' }).click()
  await page.getByRole('dialog', { name: 'Move 26 domains to PHP 8.3?' }).getByRole('button', { name: 'Move domains' }).click()
  await selection.waitFor({ state: 'hidden' })
  assert.deepEqual(changes, [{ domains: names, version: '8.3', expectedRevision: 'php-rev' }])
}

export async function runSpaSmoke({
  baseUrl,
  distDir = DEFAULT_DIST_DIR,
  surface = 'xpanel',
  useRustFixture = false,
  credentials,
  outputDir,
} = {}) {
  process.env.PLAYWRIGHT_BROWSERS_PATH ??= join(ROOT, '.tools/playwright-browsers')
  const { chromium } = await import('@playwright/test')
  const axePath = fileURLToPath(import.meta.resolve('axe-core/axe.min.js'))
  const axeSource = readFileSync(axePath, 'utf8')

  // Before the panel's programs start: they would go on running after a browser that does not.
  const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath() })
  let ownedServer = null
  let rustFixture = null
  let resolvedCredentials = credentials ?? { username: 'owner', password: 'SmokePassword123!' }
  let targetOrigin = baseUrl
  if (!targetOrigin && useRustFixture) {
    const { createBrowserFixture } = await import('../browser/fixture.mjs')
    rustFixture = await createBrowserFixture({ distDir, rootForcePasswordChange: false })
    if (surface === 'xwhm') {
      targetOrigin = rustFixture.whmBaseUrl
      resolvedCredentials = credentials ?? { username: 'root', password: rustFixture.rootPassword }
    } else if (surface === 'xmail') {
      targetOrigin = rustFixture.mailBaseUrl
      resolvedCredentials = credentials ?? { username: 'owner@browserowner.test', password: rustFixture.ownerPassword }
    } else {
      targetOrigin = rustFixture.baseUrl
      resolvedCredentials = credentials ?? { username: 'browserowner', password: rustFixture.ownerPassword }
    }
  } else if (!targetOrigin) {
    ownedServer = await createSpaSmokeServer({ distDir, surface })
    targetOrigin = ownedServer.baseUrl
  }
  const report = {
    baseUrl: targetOrigin,
    surface,
    mode: baseUrl ? 'live-url' : useRustFixture ? 'rust-fixture' : 'standalone-mock',
    checkedAt: new Date().toISOString(),
    checks: [],
  }

  try {
    // 1. /login matrix: EN/AR (LTR/RTL) x Light/Dark across desktop (1440x900) and mobile (390x844)
    const loginModes = [
      { locale: 'en', theme: 'light', width: 1440, height: 900, desktop: true },
      { locale: 'ar', theme: 'dark', width: 1440, height: 900, desktop: true },
      { locale: 'ar', theme: 'light', width: 390, height: 844, desktop: false },
      { locale: 'en', theme: 'dark', width: 390, height: 844, desktop: false },
    ]

    for (const mode of loginModes) {
      const context = await browser.newContext({
        viewport: { width: mode.width, height: mode.height },
        colorScheme: mode.theme,
      })
      try {
        const page = await context.newPage()
        page.setDefaultTimeout(10_000)
        const collectors = await attachErrorCollectors(page)
        await page.goto(`${targetOrigin}/login?lang=${mode.locale}&theme=${mode.theme}`, { waitUntil: 'networkidle' })
        await page.locator('[data-login-form="true"]').waitFor({ state: 'visible', timeout: 10_000 })
        await injectTestScript(page, axeSource)
        const audit = await runAxeAndGeometryAudit(page, { ...mode, kind: 'login' })

        // Verify in-page EN<->AR and Light<->Dark interactive toggles on /login
        if (mode.desktop && mode.locale === 'en') {
          await page.locator('[data-lang-toggle="true"], button[aria-label*="Switch language"], button[aria-label*="تبديل اللغة"]').click()
          await page.waitForFunction(() => document.documentElement.dir === 'rtl' && document.documentElement.lang === 'ar', undefined, { timeout: 10_000 })
          await page.locator('button[aria-label="Switch theme"], button[aria-label="تبديل المظهر"]').click()
          await page.waitForFunction(() => document.documentElement.dataset.theme === 'dark', undefined, { timeout: 10_000 })
        }

        collectors.assertClean(`login-${mode.locale}-${mode.theme}-${mode.width}`)
        report.checks.push({ step: `login-${mode.locale}-${mode.theme}-${mode.width}`, passed: true, audit })
      } finally {
        await context.close()
      }
    }

    // 2. Authenticated shell: sign in, verify dashboard Y-budget (<= 260px), list Y-budget (thead <= 290px),
    //    EN/AR + Light/Dark toggles, CommandPalette Ctrl+K, and axe-core WCAG 2.2 AA.
    const authContext = await browser.newContext({ viewport: { width: 1440, height: 900 }, colorScheme: 'light' })
    try {
      const page = await authContext.newPage()
      page.setDefaultTimeout(10_000)
      const mailAvailability = rustFixture && surface === 'xmail' ? await collectMailAvailability(page, rustFixture.mailBaseUrl) : null
      const collectors = await attachErrorCollectors(page, mailAvailability)

      await page.goto(`${targetOrigin}/login?lang=en&theme=light`, { waitUntil: 'networkidle' })
      await page.locator('#login-username').fill(resolvedCredentials.username)
      await page.locator('#login-password').fill(resolvedCredentials.password)
      await page.locator('[data-login-form="true"] button[type="submit"]').click()

      const routes = SURFACE_ROUTES[surface] ?? SURFACE_ROUTES.xpanel
      await page.waitForURL(url => new URL(url).pathname === routes.loginHome, { timeout: 10_000 })
      // Without a saved choice the account opens in the default theme, tools-grid.
      await page.locator('.tg-shell .tg-header').waitFor({ state: 'visible', timeout: 10_000 })
      report.checks.push({ step: 'default-theme-tools-grid', passed: true })
      // The checks below measure the standard theme, chosen explicitly.
      await page.goto(`${targetOrigin}${routes.loginHome}?ui=standard&lang=en&theme=light`, { waitUntil: 'networkidle' })
      await page.locator('header[data-topbar="true"]').waitFor({ state: 'visible', timeout: 10_000 })
      if (routes.dashboard !== routes.loginHome) {
        await page.goto(`${targetOrigin}${routes.dashboard}?lang=en&theme=light`, { waitUntil: 'networkidle' })
      }
      await page.locator('[data-ds-metric="true"]').first().waitFor({ state: 'visible', timeout: 10_000 })
      await injectTestScript(page, axeSource)

      const dashboardAudit = await runAxeAndGeometryAudit(page, {
        locale: 'en',
        theme: 'light',
        desktop: true,
        kind: 'dashboard',
      })
      report.checks.push({ step: 'dashboard-en-light', passed: true, audit: dashboardAudit })

      // Navigate to a DataTable list route and verify thead <= 290px Y-budget + axe-core
      await page.goto(`${targetOrigin}${routes.list}?lang=en&theme=light`, { waitUntil: 'networkidle' })
      if (mailAvailability && (await mailAvailability.verify()).includes('/api/webmail/contacts')) {
        await page.locator('main [role="status"]').filter({ hasText: 'Not available on this server' }).first().waitFor()
        assert.equal(await page.locator('main table').count(), 0)
        assert.ok(await page.getByRole('button', { name: 'Add contact' }).isDisabled())
        await page.locator('.ds-page-head').getByRole('button', { name: 'More actions' }).click()
        assert.ok(await page.getByRole('menuitem', { name: 'Import vCard' }).isDisabled())
        await page.keyboard.press('Escape')
        report.checks.push({ step: 'contacts-unavailable', passed: true })

        // Exercise the same list geometry and keyboard checks with a real, fixture-only identity.
        await page.goto(`${rustFixture.mailBaseUrl}/mail/settings/identities?lang=en&theme=light`, { waitUntil: 'networkidle' })
        await page.getByRole('button', { name: 'Add identity' }).first().click()
        await page.getByRole('dialog').getByLabel('Display name').fill('Browser fixture')
        await page.locator('button[type="submit"][form="xmail-identity-form"]').click()
        await page.locator('table tbody').getByText('Browser fixture', { exact: true }).waitFor()
        report.checks.push({ step: 'mailbox-identity', passed: true })
      }
      await page.locator('table thead').waitFor({ state: 'visible', timeout: 10_000 })
      await page.locator('table tbody tr').first().waitFor({ state: 'visible', timeout: 10_000 })
      await injectTestScript(page, axeSource)
      const listEnLight = await runAxeAndGeometryAudit(page, {
        locale: 'en',
        theme: 'light',
        desktop: true,
        kind: 'list',
      })
      report.checks.push({ step: 'list-en-light', passed: true, audit: listEnLight })

      // Toggle EN -> AR (RTL) and Light -> Dark in the authenticated AppShell
      await page.locator('header[data-topbar="true"] [data-lang-toggle="true"], header[data-topbar="true"] button[aria-label*="Switch language"], header[data-topbar="true"] button[aria-label*="تبديل اللغة"]').click()
      await page.waitForFunction(() => document.documentElement.lang === 'ar' && document.documentElement.dir === 'rtl', undefined, { timeout: 10_000 })
      await page.locator('header[data-topbar="true"] button[aria-label="Switch theme"], header[data-topbar="true"] button[aria-label="تبديل المظهر"]').click()
      await page.waitForFunction(() => document.documentElement.dataset.theme === 'dark', undefined, { timeout: 10_000 })
      const listArDark = await runAxeAndGeometryAudit(page, {
        locale: 'ar',
        theme: 'dark',
        desktop: true,
        kind: 'list',
      })
      report.checks.push({ step: 'list-ar-dark', passed: true, audit: listArDark })

      // CommandPalette Ctrl+K keyboard open, filter, axe-core check, and Escape close
      await page.keyboard.press('Control+k')
      const palette = page.locator('[role="dialog"].ds-palette')
      await palette.waitFor({ state: 'visible', timeout: 10_000 })

      const paletteAxe = await page.evaluate(async () => {
        const axe = await window.axe.run(document, {
          runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
        })
        return axe.violations
          .filter(v => v.impact === 'serious' || v.impact === 'critical')
          .map((v) => {
            const details = v.nodes
              .slice(0, 2)
              .map((n) => {
                const target = n.target.join(' ')
                const summary = (n.failureSummary ?? '').replace(/\s+/g, ' ').trim().slice(0, 140)
                return summary ? `${target} [${summary}]` : target
              })
              .join('; ')
            return `${v.id}:${v.nodes.length}(${details})`
          })
      })
      assert.deepEqual(paletteAxe, [], `CommandPalette axe violations: ${paletteAxe.join(', ')}`)

      const paletteInput = palette.locator('input[type="text"]')
      await paletteInput.fill(routes.dashboard)
      assert.ok((await palette.locator('[role="listbox"] [role="option"]').count()) >= 1, 'CommandPalette must filter matching routes')
      await page.keyboard.press('Escape')
      await palette.waitFor({ state: 'hidden', timeout: 10_000 })
      report.checks.push({ step: 'command-palette-ctrl-k', passed: true })

      if (ownedServer && surface === 'xwhm') {
        await checkPhpAssignments(page, targetOrigin)
        report.checks.push({ step: 'php-domain-selection', passed: true })
      }

      // The tools-grid theme on a phone: the menu button opens the navigation drawer on screen,
      // and following a link in it closes the drawer, also a group link that changes only the hash.
      const toolsHome = { xpanel: '/home', xwhm: '/whm', xmail: '/mail' }[surface] ?? '/home'
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`${targetOrigin}${toolsHome}?ui=tools-grid&lang=en&theme=light`, { waitUntil: 'networkidle' })
      await page.goto(`${targetOrigin}${toolsHome}`, { waitUntil: 'networkidle' })
      await page.locator('.tg-header__menu').click()
      const drawer = page.locator('#tg-nav')
      await page.waitForFunction(() => {
        const nav = document.querySelector('#tg-nav')
        const r = nav?.getBoundingClientRect()
        return Boolean(r && nav.dataset.open === 'true' && r.left >= 0 && r.right <= window.innerWidth && getComputedStyle(nav).transform === 'none')
      }, undefined, { timeout: 10_000 })
      if (surface === 'xwhm') await drawer.locator('.tg-tree__toggle').first().click()
      await drawer.locator(surface === 'xwhm' ? '.tg-tree__link:visible' : '.tg-rail__link').nth(surface === 'xwhm' ? 0 : 1).click()
      await page.waitForFunction(() => document.querySelector('#tg-nav')?.dataset.open === 'false', undefined, { timeout: 10_000 })
      report.checks.push({ step: 'tools-grid-mobile-drawer', passed: true })

      if (mailAvailability) report.hostGated = await mailAvailability.verify()
      collectors.assertClean('authenticated-shell')
    } finally {
      await authContext.close()
    }
  } finally {
    await browser.close()
    if (ownedServer) await ownedServer.close()
    if (rustFixture) await rustFixture.close()
  }

  report.passed = report.checks.every(c => c.passed)
  if (outputDir) {
    mkdirSync(resolve(outputDir), { recursive: true })
    writeFileSync(resolve(outputDir, 'spa-smoke-report.json'), `${JSON.stringify(report, null, 2)}\n`)
  }
  return report
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2)
  const flag = name => args.find(a => a.startsWith(`--${name}=`))?.slice(name.length + 3)
  const username = flag('username') ?? process.env.XPANEL_AUDIT_USER
  const password = flag('password') ?? process.env.XPANEL_AUDIT_PASS
  const report = await runSpaSmoke({
    baseUrl: flag('url'),
    distDir: flag('dist') ?? DEFAULT_DIST_DIR,
    surface: flag('surface') ?? 'xpanel',
    useRustFixture: args.includes('--rust'),
    ...(username && password ? { credentials: { username, password } } : {}),
    outputDir: flag('output'),
  })
  console.log(JSON.stringify({ passed: report.passed, checks: report.checks.length, hostGated: report.hostGated }, null, 2))
  if (!report.passed) process.exit(1)
}
