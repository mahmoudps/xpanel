import { Pencil, Plus, RefreshCw, ShieldCheck, Trash2, Unplug, X } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatStrip } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  CopyValueButton,
  FactRow,
  FilesCardLoading,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  useFilePageMeta,
  type AccountContextPayload,
  type LimitValue,
  type WorkspacePageProps,
} from './shared.tsx'
import { FolderPathField, ftpFolderHint } from './FolderPathField.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface ServiceUserRow {
  readonly id: string
  readonly accountId: string
  readonly login: string
  readonly services: {
    readonly email: boolean
    readonly ftp: boolean
    readonly webdisk: boolean
  }
  readonly mailboxQuotaMb: LimitValue
  readonly ftpDir: string
  /** The name a moved login had at its old server, which signs in too. */
  readonly ftpLogin?: string
}

interface DomainItem {
  readonly id: string
  readonly name: string
}

interface FtpSessionRow {
  readonly pid: number
  readonly login: string
  readonly seconds: number
  readonly state: 'idle' | 'download' | 'upload' | 'active'
  readonly file: string | null
  readonly client: string
}

interface FtpSessionsView {
  readonly state: 'read' | 'unavailable'
  readonly observedAt: string
  readonly sessions: readonly FtpSessionRow[]
}

interface AnonymousFtpView {
  readonly revision: string
  readonly server: {
    readonly enabled: boolean
    readonly anonymous: boolean
    readonly anonymousUploads: boolean
  }
  readonly enabled: boolean
  readonly uploads: boolean
  readonly welcome: string | null
  readonly logins: readonly string[]
  readonly directory: string
}

interface FtpMonthlyReport {
  readonly state: 'read' | 'partial' | 'unavailable'
  readonly month: string
  readonly observedAt: string
  readonly totals: {
    readonly transfers: number
    readonly downloads: number
    readonly uploads: number
    readonly bytes: number
  }
  readonly days: readonly { readonly day: string; readonly transfers: number; readonly bytes: number }[]
  readonly users: readonly {
    readonly user: string
    readonly transfers: number
    readonly downloads: number
    readonly uploads: number
    readonly bytes: number
  }[]
}

const LOCAL_PART_RE = /^[a-z0-9][a-z0-9._+-]{0,63}$/
const DIR_RE = /^[^\s/][^\s]{0,239}$/

function anonymousFormValues(view: AnonymousFtpView) {
  return { enabled: view.enabled, uploads: view.uploads, welcome: view.welcome ?? '', revision: view.revision }
}

export function FtpAccountsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, capabilityState, breadcrumbs } = useFilePageMeta(props)
  const { pushToast } = useToast()
  const { me } = useAuth()
  const canReadDomains = me?.disabledFeatures?.includes('domains') === false
  const canViewSessions = me?.disabledFeatures?.includes('ftp-connections') === false
  const canUseAnonymous = me?.disabledFeatures?.includes('anonymous-ftp') === false
  const canReadReports = me?.disabledFeatures?.includes('web-stats-ftp') === false

  const [tab, setTab] = useState('accounts')
  // The sessions and anonymous FTP tabs load the first time they are opened.
  const [sessionsOpened, setSessionsOpened] = useState(false)
  const [anonymousOpened, setAnonymousOpened] = useState(false)
  const selectTab = (next: string) => {
    setTab(next)
    if (next === 'sessions') setSessionsOpened(true)
    if (next === 'anonymous') setAnonymousOpened(true)
  }

  // Accounts state
  const {
    data: accountsData,
    loading: loadingAccounts,
    error: accountsLoadError,
    reload: loadAccounts,
  } = useLiveResource(async (signal) => {
    const [suRes, domRes, home] = await Promise.all([
      apiGet<{ serviceUsers: ServiceUserRow[]; ftpFolderFollowsLinks: boolean | null }>('/api/service-users', { signal }),
      canReadDomains ? apiGet<{ domains: DomainItem[] }>('/api/domains', { signal }) : { domains: [] },
      // Optional: without the account summary the FTP host shown is the account's first domain.
      apiGet<AccountContextPayload>('/api/account/home', { silentAuth: true, signal }).catch(() => null),
    ])
    return {
      users: suRes.serviceUsers.filter(u => u.services.ftp),
      followsLinks: suRes.ftpFolderFollowsLinks,
      domains: domRes.domains,
      primaryDomain: home?.account?.primaryDomain || (domRes.domains[0]?.name ?? ''),
    }
  }, { topics: ['state', 'job'], deps: [canReadDomains] })
  const users = useMemo<readonly ServiceUserRow[]>(() => accountsData?.users ?? [], [accountsData])
  const domains = useMemo<readonly DomainItem[]>(() => accountsData?.domains ?? [], [accountsData])
  const primaryDomain = accountsData?.primaryDomain ?? ''
  const accountsError = useMemo(
    () => (accountsLoadError ? formatApiError(accountsLoadError, locale) : null),
    [accountsLoadError, locale],
  )

  // Create / Edit Drawer
  const [formOpen, setFormOpen] = useState(false)
  const [editingUser, setEditingUser] = useState<ServiceUserRow | null>(null)
  const [localPart, setLocalPart] = useState('')
  const [domainName, setDomainName] = useState('')
  const [password, setPassword] = useState('')
  const [ftpDir, setFtpDir] = useState('public_html')
  const [quotaMb, setQuotaMb] = useState('1024')
  const [unlimitedQuota, setUnlimitedQuota] = useState(false)
  const [formBusy, setFormBusy] = useState(false)
  const [formError, setFormError] = useState<string | null>(null)

  // Client config Drawer
  const [configUser, setConfigUser] = useState<ServiceUserRow | null>(null)

  // Delete ConfirmDialog
  const [deleteTarget, setDeleteTarget] = useState<ServiceUserRow | null>(null)
  const [nameTarget, setNameTarget] = useState<ServiceUserRow | null>(null)

  // Active Sessions state
  const {
    data: sessionsView,
    loading: loadingSessions,
    error: sessionsLoadError,
    reload: loadSessions,
  } = useLiveResource(async (signal) => {
    if (!sessionsOpened || !canViewSessions) return null
    return apiGet<FtpSessionsView>('/api/account/ftp/sessions', { signal })
  }, { topics: ['state', 'job'], deps: [sessionsOpened, canViewSessions] })
  const sessionsError = useMemo(
    () => (sessionsLoadError ? formatApiError(sessionsLoadError, locale) : null),
    [sessionsLoadError, locale],
  )
  const [disconnectTarget, setDisconnectTarget] = useState<number | 'all' | null>(null)

  // Anonymous FTP & Monthly Report
  const [reportMonth, setReportMonth] = useState(() => new Date().toISOString().slice(0, 7))
  const [appliedMonth, setAppliedMonth] = useState(reportMonth)
  const {
    data: anonymousData,
    loading: loadingReport,
    reload: reloadAnonymousAndReport,
  } = useLiveResource(async (signal) => {
    if (!anonymousOpened) return null
    const [anon, rep] = await Promise.all([
      canUseAnonymous
        ? apiGet<AnonymousFtpView>('/api/account/ftp/anonymous', { signal })
            .then(view => ({ view, error: null }), (error: unknown) => ({ view: null, error }))
        : null,
      canReadReports
        ? apiGet<FtpMonthlyReport>(`/api/account/ftp/monthly-report?month=${encodeURIComponent(appliedMonth)}`, { signal })
            .then(report => ({ report, error: null }), (error: unknown) => ({ report: null, error }))
        : null,
    ])
    return { anon: anon?.view ?? null, anonError: anon?.error ?? null, report: rep?.report ?? null, reportError: rep?.error ?? null }
  }, { topics: ['state', 'job'], deps: [anonymousOpened, appliedMonth, canUseAnonymous, canReadReports] })
  const loadAnonymousAndReport = async (month: string) => {
    setAppliedMonth(month)
    await reloadAnonymousAndReport()
  }
  const anonView = anonymousData?.anon ?? null
  const anonReadProblem = anonymousData?.anonError ? formatApiError(anonymousData.anonError, locale) : null
  const report = anonymousData?.report ?? null
  const reportProblem = anonymousData?.reportError
    ? formatApiError(anonymousData.reportError, locale).message
    : report?.state === 'unavailable'
      ? translate(locale, 'xpanelFiles.ftpAccounts.ftpServersJournalCouldNot')
      : null
  const savedAnonymous = useMemo(() => (anonView ? anonymousFormValues(anonView) : null), [anonView])
  const anonForm = useLiveForm(savedAnonymous, { enabled: false, uploads: false, welcome: '', revision: '' })
  const { enabled: anonEnabled, uploads: anonUploads, welcome: anonWelcome } = anonForm.values
  const setAnonEnabled = (value: boolean) => anonForm.set('enabled', value)
  const setAnonUploads = (value: boolean) => anonForm.set('uploads', value)
  const setAnonWelcome = (value: string) => anonForm.set('welcome', value)
  const [anonBusy, setAnonBusy] = useState(false)
  const [anonError, setAnonError] = useState<string | null>(null)

  const openCreateDrawer = useCallback(() => {
    setEditingUser(null)
    setLocalPart('')
    setDomainName(domains[0]?.name ?? primaryDomain)
    setPassword('')
    setFtpDir('public_html')
    setQuotaMb('1024')
    setUnlimitedQuota(false)
    setFormError(null)
    setFormOpen(true)
  }, [domains, primaryDomain])

  const openEditDrawer = useCallback((row: ServiceUserRow) => {
    setEditingUser(row)
    const at = row.login.indexOf('@')
    setLocalPart(at > 0 ? row.login.slice(0, at) : row.login)
    setDomainName(at > 0 ? row.login.slice(at + 1) : '')
    setPassword('')
    setFtpDir(row.ftpDir || 'public_html')
    setUnlimitedQuota(row.mailboxQuotaMb === 'unlimited')
    setQuotaMb(typeof row.mailboxQuotaMb === 'number' ? String(row.mailboxQuotaMb) : '1024')
    setFormError(null)
    setFormOpen(true)
  }, [])

  const handleSaveAccount = async () => {
    if (formBusy) return
    setFormError(null)
    const cleanDir = ftpDir.trim()
    if (!DIR_RE.test(cleanDir)) {
      setFormError(translate(locale, 'xpanelFiles.common.enterValidAccountrelativeDirectoryWithout'))
      return
    }
    const parsedQuota: LimitValue = unlimitedQuota ? 'unlimited' : Number.parseInt(quotaMb.trim(), 10)
    if (!unlimitedQuota && (!Number.isSafeInteger(parsedQuota) || (parsedQuota as number) < 1)) {
      setFormError(translate(locale, 'xpanelFiles.ftpAccounts.quotaMustLeast1Mib'))
      return
    }

    if (editingUser) {
      if (password && password.length < 8) {
        setFormError(translate(locale, 'xpanelFiles.common.passwordMustLeast8Characters'))
        return
      }
      setFormBusy(true)
      try {
        await apiPatch(`/api/service-users/${encodeURIComponent(editingUser.id)}`, {
          ftpDir: cleanDir,
          ...(editingUser.services.email ? { mailboxQuotaMb: parsedQuota } : {}),
          ...(password ? { password } : {}),
        })
        setFormOpen(false)
        await loadAccounts()
        pushToast({ title: translate(locale, 'xpanelFiles.ftpAccounts.ftpAccountUpdated'), description: editingUser.login, tone: 'ok' })
      } catch (err) {
        setFormError(formatApiError(err, locale).message)
      } finally {
        setFormBusy(false)
      }
      return
    }

    const cleanLocal = localPart.trim().toLowerCase()
    if (!LOCAL_PART_RE.test(cleanLocal)) {
      setFormError(translate(locale, 'xpanelFiles.ftpAccounts.enterValidFtpUsername'))
      return
    }
    if (!domainName) {
      setFormError(translate(locale, 'xpanelFiles.common.selectDomain'))
      return
    }
    if (password.length < 8) {
      setFormError(translate(locale, 'xpanelFiles.common.passwordMustLeast8Characters'))
      return
    }

    setFormBusy(true)
    try {
      const login = `${cleanLocal}@${domainName}`
      await apiPost('/api/service-users', {
        login,
        password,
        ftpDir: cleanDir,
        mailboxQuotaMb: parsedQuota,
        services: { email: false, ftp: true, webdisk: false },
      })
      setFormOpen(false)
      await loadAccounts()
      pushToast({ title: translate(locale, 'xpanelFiles.ftpAccounts.ftpAccountCreated'), description: login, tone: 'ok' })
    } catch (err) {
      setFormError(formatApiError(err, locale).message)
    } finally {
      setFormBusy(false)
    }
  }

  const handleConfirmDelete = async () => {
    if (!deleteTarget) return
    const keepsOther = deleteTarget.services.email || deleteTarget.services.webdisk
    if (keepsOther) {
      await apiPatch(`/api/service-users/${encodeURIComponent(deleteTarget.id)}`, {
        services: {
          email: deleteTarget.services.email,
          ftp: false,
          webdisk: deleteTarget.services.webdisk,
        },
      })
    } else {
      await apiDelete(`/api/service-users/${encodeURIComponent(deleteTarget.id)}`)
    }
    await loadAccounts()
    pushToast({
      title: translate(locale, 'xpanelFiles.ftpAccounts.ftpAccountRemoved'),
      description: deleteTarget.login,
      tone: 'ok',
    })
  }

  const handleConfirmRemoveName = async () => {
    if (!nameTarget) return
    await apiPatch(`/api/service-users/${encodeURIComponent(nameTarget.id)}`, { ftpLogin: null })
    await loadAccounts()
    pushToast({
      title: translate(locale, 'xpanelFiles.ftpAccounts.ftpNameRemoved'),
      description: nameTarget.ftpLogin,
      tone: 'ok',
    })
  }

  const handleConfirmDisconnect = async () => {
    if (disconnectTarget === null) return
    const res = await apiPost<{ disconnected: number }>('/api/account/ftp/sessions/disconnect', {
      target: disconnectTarget,
    })
    await loadSessions()
    pushToast({
      title: translate(locale, 'xpanelFiles.ftpAccounts.ftpSessionDisconnected'),
      description: translate(locale, 'xpanelFiles.ftpAccounts.disconnectedSessionSClosed', { disconnected: formatNumber(res.disconnected, locale) }),
      tone: 'ok',
    })
  }

  const handleSaveAnonymous = async () => {
    if (!anonView || anonBusy) return
    setAnonBusy(true)
    setAnonError(null)
    try {
      const updated = await apiPut<AnonymousFtpView>('/api/account/ftp/anonymous', {
        enabled: anonEnabled,
        uploads: anonEnabled && anonUploads,
        welcome: anonWelcome,
        expectedRevision: anonForm.values.revision,
      })
      anonForm.markSaved()
      anonForm.setValues(anonymousFormValues(updated))
      await reloadAnonymousAndReport()
      pushToast({ title: translate(locale, 'xpanelFiles.ftpAccounts.anonymousFtpUpdated'), tone: 'ok' })
    } catch (err) {
      setAnonError(formatApiError(err, locale).message)
    } finally {
      setAnonBusy(false)
    }
  }

  const accountColumns = useMemo<DataTableColumn<ServiceUserRow>[]>(() => [
    {
      id: 'login',
      header: translate(locale, 'xpanelFiles.ftpAccounts.ftpLogin'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <Bdi className="font-mono text-[13px] leading-[20px] font-semibold text-text block truncate">
            {row.login}
          </Bdi>
          {row.ftpLogin && (
            <div className="flex flex-wrap items-center gap-x-1 text-[12px] text-muted">
              <span>
                {translate(locale, 'xpanelFiles.ftpAccounts.alsoSignsInAs')} <Bdi className="font-mono">{row.ftpLogin}</Bdi>
              </span>
              <Button
                variant="ghost"
                size="sm"
                aria-label={translate(locale, 'xpanelFiles.ftpAccounts.removeName', { name: row.ftpLogin })}
                onClick={() => setNameTarget(row)}
              >
                <X className="size-3.5" />
              </Button>
            </div>
          )}
          <div className="flex flex-wrap gap-1">
            {row.services.email && <StatusBadge tone="neutral" label={translate(locale, 'xpanelFiles.ftpAccounts.email')} />}
            {row.services.webdisk && <StatusBadge tone="neutral" label={translate(locale, 'xpanelFiles.ftpAccounts.webDisk')} />}
          </div>
        </div>
      ),
    },
    {
      id: 'ftpDir',
      header: translate(locale, 'xpanelFiles.common.homeDirectory'),
      sortValue: row => row.ftpDir,
      mobileRole: 'secondary',
      cell: row => <Bdi className="font-mono text-[13px] leading-[20px] text-text-2">{row.ftpDir || '/'}</Bdi>,
    },
    {
      id: 'quota',
      header: translate(locale, 'xpanelFiles.ftpAccounts.quota'),
      sortValue: row => (row.mailboxQuotaMb === 'unlimited' ? Number.MAX_SAFE_INTEGER : row.mailboxQuotaMb),
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2 tabular-nums">
          {!row.services.email
            ? translate(locale, 'xpanelFiles.ftpAccounts.accountQuota')
            : row.mailboxQuotaMb === 'unlimited'
              ? translate(locale, 'xpanelFiles.ftpAccounts.unlimited')
              : <Bdi>{formatBytes(row.mailboxQuotaMb * 1024 * 1024, locale)}</Bdi>}
        </span>
      ),
    },
  ], [locale])

  const accountActions = useMemo<readonly RowAction<ServiceUserRow>[]>(() => [
    {
      id: 'configure',
      action: row => (
        <Button variant="secondary" size="sm" onClick={() => setConfigUser(row)}>
          {translate(locale, 'xpanelFiles.ftpAccounts.configureFtp')}
        </Button>
      ),
    },
    {
      id: 'edit',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          aria-label={translate(locale, 'xpanelFiles.common.editLogin', { login: row.login })}
          onClick={() => openEditDrawer(row)}
        >
          <Pencil className="size-3.5" />
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          className="text-bad hover:bg-bad-soft"
          aria-label={translate(locale, 'xpanelFiles.ftpAccounts.deleteLogin', { login: row.login })}
          onClick={() => setDeleteTarget(row)}
        >
          <Trash2 className="size-3.5" />
        </Button>
      ),
    },
  ], [locale, openEditDrawer])

  const sessionColumns = useMemo<DataTableColumn<FtpSessionRow>[]>(() => [
    {
      id: 'login',
      header: translate(locale, 'xpanelFiles.ftpAccounts.login'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      cell: row => <Bdi className="font-mono text-[13px] leading-[20px] font-semibold text-text">{row.login}</Bdi>,
    },
    {
      id: 'client',
      header: translate(locale, 'xpanelFiles.ftpAccounts.clientIp'),
      sortValue: row => row.client,
      mobileRole: 'secondary',
      cell: row => <Bdi className="font-mono text-[13px] leading-[20px] text-text-2">{row.client}</Bdi>,
    },
    {
      id: 'state',
      header: t('common.status'),
      sortValue: row => row.state,
      cell: row => (
        <StatusBadge
          tone={row.state === 'upload' || row.state === 'download' ? 'info' : row.state === 'active' ? 'ok' : 'neutral'}
          label={
            row.state === 'download' ? translate(locale, 'xpanelFiles.ftpAccounts.downloading')
              : row.state === 'upload' ? translate(locale, 'xpanelFiles.ftpAccounts.uploading')
                : row.state === 'active' ? t('common.active')
                  : translate(locale, 'xpanelFiles.ftpAccounts.idle')
          }
        />
      ),
    },
    {
      id: 'duration',
      header: translate(locale, 'xpanelFiles.ftpAccounts.connected'),
      sortValue: row => row.seconds,
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      cell: row => <Bdi className="text-[13px] leading-[20px] text-text-2 tabular-nums">{formatDuration(row.seconds, locale)}</Bdi>,
    },
    {
      id: 'pid',
      header: 'PID',
      sortValue: row => row.pid,
      align: 'end',
      numeric: true,
      cell: row => <Bdi className="font-mono text-[12px] text-muted tabular-nums">{String(row.pid)}</Bdi>,
    },
  ], [locale, t])

  const sessionActions = useMemo<readonly RowAction<FtpSessionRow>[]>(() => [
    {
      id: 'disconnect',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          className="text-bad hover:bg-bad-soft"
          leadingIcon={<Unplug className="size-3.5" />}
          onClick={() => setDisconnectTarget(row.pid)}
        >
          {translate(locale, 'xpanelFiles.ftpAccounts.disconnect')}
        </Button>
      ),
    },
  ], [locale])

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xpanelFiles.ftpAccounts.createFtpAccount'),
          icon: <Plus className="size-4" />,
          disabled: domains.length === 0,
          onClick: openCreateDrawer,
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              if (tab === 'sessions') void loadSessions()
              else if (tab === 'anonymous') void loadAnonymousAndReport(reportMonth)
              else void loadAccounts()
            },
          },
        ]}
      />

      <Tabs
        value={tab}
        onValueChange={selectTab}
        items={[
          {
            value: 'accounts',
            label: translate(locale, 'xpanelFiles.ftpAccounts.ftpAccounts'),
            content: loadingAccounts ? (
              <FilesTableLoading rows={5} columns={4} />
            ) : accountsError ? (
              <FilesLoadError error={accountsError} onRetry={loadAccounts} />
            ) : (
              <DataTable
                rows={users}
                columns={accountColumns}
                rowActions={accountActions}
                getRowId={row => row.id}
                getRowLabel={row => row.login}
                searchable
                searchPlaceholder={translate(locale, 'xpanelFiles.ftpAccounts.searchFtpAccounts')}
                searchMatcher={(row, q) => [row.login, row.ftpLogin ?? '', row.ftpDir].some(v => v.toLowerCase().includes(q))}
                pageSize={25}
                emptyTitle={translate(locale, 'xpanelFiles.ftpAccounts.noFtpAccountsYet')}
                emptyDescription={translate(locale, 'xpanelFiles.ftpAccounts.createFtpAccountScopedDirectory')}
                emptyAction={
                  <Button variant="primary" size="sm" onClick={openCreateDrawer} disabled={domains.length === 0}>
                    {translate(locale, 'xpanelFiles.ftpAccounts.createFtpAccount')}
                  </Button>
                }
              />
            ),
          },
          {
            value: 'sessions',
            label: translate(locale, 'xpanelFiles.ftpAccounts.activeFtpSessions'),
            content: loadingSessions && !sessionsView ? (
              <FilesTableLoading rows={4} columns={6} />
            ) : sessionsError ? (
              <FilesLoadError error={sessionsError} onRetry={loadSessions} />
            ) : (
              <DataTable
                rows={sessionsView?.sessions ?? []}
                columns={sessionColumns}
                rowActions={sessionActions}
                getRowId={row => String(row.pid)}
                getRowLabel={row => `${row.login} (${row.client})`}
                searchable
                searchPlaceholder={translate(locale, 'xpanelFiles.ftpAccounts.filterActiveSessions')}
                searchMatcher={(row, q) => row.login.toLowerCase().includes(q) || row.client.toLowerCase().includes(q)}
                pageSize={25}
                emptyTitle={
                  sessionsView?.state === 'unavailable'
                    ? translate(locale, 'xpanelFiles.ftpAccounts.ftpSessionMonitorUnavailable')
                    : translate(locale, 'xpanelFiles.ftpAccounts.noOpenFtpSessions')
                }
                emptyDescription={
                  sessionsView?.state === 'unavailable'
                    ? translate(locale, 'xpanelFiles.ftpAccounts.hostFtpDaemonDidNot')
                    : translate(locale, 'xpanelFiles.ftpAccounts.activePureftpdConnectionsAccountAppear')
                }
                toolbarExtra={
                  <div className="flex flex-wrap items-center gap-2">
                    {sessionsView?.observedAt && (
                      <Bdi className="text-[12px] text-muted" data-ds-ts="true">
                        {formatDateTime(sessionsView.observedAt, locale)}
                      </Bdi>
                    )}
                    <Button variant="secondary" size="sm" onClick={() => { void loadSessions() }}>
                      {t('common.refresh')}
                    </Button>
                    <Button
                      variant="danger"
                      size="sm"
                      disabled={!sessionsView || sessionsView.sessions.length === 0}
                      onClick={() => setDisconnectTarget('all')}
                    >
                      {translate(locale, 'xpanelFiles.ftpAccounts.disconnectAll')}
                    </Button>
                  </div>
                }
              />
            ),
          },
          {
            value: 'anonymous',
            label: canUseAnonymous && canReadReports
              ? translate(locale, 'xpanelFiles.ftpAccounts.anonymousFtpReport')
              : canUseAnonymous ? translate(locale, 'xpanelFiles.ftpAccounts.anonymousFtp') : translate(locale, 'xpanelFiles.ftpAccounts.ftpReport'),
            content: loadingReport && !anonView && !report ? (
              <FilesCardLoading lines={5} />
            ) : (
              <div className="space-y-6">
                {canUseAnonymous && <Card>
                  <CardHeader
                    title={translate(locale, 'xpanelFiles.ftpAccounts.anonymousFtp')}
                    subtitle={translate(locale, 'xpanelFiles.ftpAccounts.publicReadIncomingAccessUnder')}
                    actions={
                      anonView && (!anonView.server.enabled || !anonView.server.anonymous) ? (
                        <StatusBadge tone="warn" label={translate(locale, 'xpanelFiles.ftpAccounts.disabledServerPolicy')} />
                      ) : undefined
                    }
                  />
                  <CardBody className="space-y-4">
                    <LiveFormNotice form={anonForm} />
                    {anonView ? (
                      <>
                        <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                          <Switch
                            checked={anonEnabled}
                            onCheckedChange={setAnonEnabled}
                            disabled={!anonView.server.enabled || !anonView.server.anonymous || anonBusy}
                            label={translate(locale, 'xpanelFiles.ftpAccounts.allowAnonymousDownloadsPublicFtp')}
                          />
                          <Switch
                            checked={anonUploads}
                            onCheckedChange={setAnonUploads}
                            disabled={!anonView.server.enabled || !anonView.server.anonymous || !anonEnabled || !anonView.server.anonymousUploads || anonBusy}
                            label={translate(locale, 'xpanelFiles.ftpAccounts.allowAnonymousUploadsPublicFtp')}
                          />
                        </div>
                        <Field label={translate(locale, 'xpanelFiles.ftpAccounts.welcomeBannerMessage')}>
                          {({ id }) => (
                            <textarea
                              id={id}
                              rows={3}
                              maxLength={2048}
                              value={anonWelcome}
                              onChange={e => setAnonWelcome(e.target.value)}
                              disabled={!anonView.server.enabled || !anonView.server.anonymous || anonBusy}
                              className="ds-input font-mono text-[13px] leading-[20px]"
                            />
                          )}
                        </Field>
                        {anonView.logins.length > 0 && (
                          <div className="text-[13px] leading-[20px] text-text-2">
                            {translate(locale, 'xpanelFiles.ftpAccounts.anonymousLogins')}{' '}
                            <Bdi className="font-mono">{anonView.logins.join(', ')}</Bdi>
                          </div>
                        )}
                        {anonError && <ErrorState failedAction={t('common.save')} message={anonError} />}
                        <div className="flex justify-end">
                          <Button
                            variant="primary"
                            loading={anonBusy}
                            disabled={!anonView.server.enabled || !anonView.server.anonymous}
                            onClick={() => { void handleSaveAnonymous() }}
                          >
                            {t('common.save')}
                          </Button>
                        </div>
                      </>
                    ) : anonReadProblem ? (
                      <FilesLoadError error={anonReadProblem} onRetry={reloadAnonymousAndReport} />
                    ) : (
                      <p className="text-[13px] text-muted">
                        {translate(locale, 'xpanelFiles.ftpAccounts.anonymousFtpConfigurationUnavailableAccount')}
                      </p>
                    )}
                  </CardBody>
                </Card>}

                {canReadReports && <div className="space-y-6">
                  <div className="flex flex-wrap items-end justify-between gap-4">
                    <h2 className="text-[20px] leading-[26px] font-semibold text-text">
                      {translate(locale, 'xpanelFiles.ftpAccounts.monthlyFtpTransferSummary')}
                    </h2>
                    <div className="flex items-end gap-2">
                      <Field label={translate(locale, 'xpanelFiles.ftpAccounts.monthYyyymm')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            value={reportMonth}
                            onChange={e => setReportMonth(e.target.value)}
                            placeholder="2026-12"
                            technicalLtr
                          />
                        )}
                      </Field>
                      <Button variant="secondary" onClick={() => { void loadAnonymousAndReport(reportMonth) }}>
                        {t('common.apply')}
                      </Button>
                    </div>
                  </div>

                  {reportProblem && (
                    <ErrorState message={reportProblem} onRetry={() => { void reloadAnonymousAndReport() }} />
                  )}

                  {report && !reportProblem && (
                    <>
                      <StatStrip
                        items={[
                          {
                            id: 'transfers',
                            label: translate(locale, 'xpanelFiles.ftpAccounts.totalTransfers'),
                            value: formatNumber(report.totals.transfers, locale),
                          },
                          {
                            id: 'downloads',
                            label: translate(locale, 'xpanelFiles.ftpAccounts.downloads'),
                            value: formatNumber(report.totals.downloads, locale),
                          },
                          {
                            id: 'uploads',
                            label: translate(locale, 'xpanelFiles.ftpAccounts.uploads'),
                            value: formatNumber(report.totals.uploads, locale),
                          },
                          {
                            id: 'bytes',
                            label: translate(locale, 'xpanelFiles.ftpAccounts.volume'),
                            value: formatBytes(report.totals.bytes, locale),
                            badge: {
                              tone: report.state === 'read' ? 'ok' : 'warn',
                              label: report.state === 'read' ? t('states.verified') : translate(locale, 'xpanelFiles.ftpAccounts.onlyWhatJournalStillHolds'),
                            },
                          },
                        ]}
                      />

                      <DataTable
                        rows={report.users}
                        columns={[
                          {
                            id: 'user',
                            header: translate(locale, 'xpanelFiles.ftpAccounts.ftpUser'),
                            sortValue: row => row.user,
                            mobileRole: 'primary',
                            cell: row => <Bdi className="font-mono text-[13px] font-medium">{row.user}</Bdi>,
                          },
                          {
                            id: 'downloads',
                            header: translate(locale, 'xpanelFiles.ftpAccounts.downloadsHeader'),
                            sortValue: row => row.downloads,
                            align: 'end',
                            numeric: true,
                            cell: row => <Bdi className="tabular-nums">{formatNumber(row.downloads, locale)}</Bdi>,
                          },
                          {
                            id: 'uploads',
                            header: translate(locale, 'xpanelFiles.ftpAccounts.uploadsHeader'),
                            sortValue: row => row.uploads,
                            align: 'end',
                            numeric: true,
                            cell: row => <Bdi className="tabular-nums">{formatNumber(row.uploads, locale)}</Bdi>,
                          },
                          {
                            id: 'bytes',
                            header: translate(locale, 'xpanelFiles.ftpAccounts.bytes'),
                            sortValue: row => row.bytes,
                            align: 'end',
                            numeric: true,
                            mobileRole: 'metric',
                            cell: row => <Bdi className="tabular-nums">{formatBytes(row.bytes, locale)}</Bdi>,
                          },
                        ]}
                        getRowId={row => row.user}
                        getRowLabel={row => row.user}
                        searchable={false}
                        pageSize={25}
                        emptyTitle={translate(locale, 'xpanelFiles.ftpAccounts.noFtpTransfersRecorded')}
                        emptyDescription={translate(locale, 'xpanelFiles.ftpAccounts.noUploadDownloadEventsMatched')}
                      />
                    </>
                  )}
                </div>}
              </div>
            ),
          },
        ].filter(item => (item.value !== 'sessions' || canViewSessions)
          && (item.value !== 'anonymous' || canUseAnonymous || canReadReports))}
      />

      {/* Create / Edit FTP Account Drawer */}
      <Drawer
        open={formOpen}
        onOpenChange={(open) => {
          if (!formBusy) setFormOpen(open)
        }}
        title={
          editingUser
            ? translate(locale, 'xpanelFiles.common.editLogin', { login: editingUser.login })
            : translate(locale, 'xpanelFiles.ftpAccounts.createFtpAccount')
        }
        description={translate(locale, 'xpanelFiles.ftpAccounts.ftpAccountsAccessFilesOver')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setFormOpen(false)} disabled={formBusy}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={formBusy} onClick={() => { void handleSaveAccount() }}>
              {editingUser ? t('common.save') : t('common.create')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {!editingUser && (
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={translate(locale, 'xpanelFiles.common.username')} required>
                {({ id }) => (
                  <Input
                    id={id}
                    value={localPart}
                    onChange={e => setLocalPart(e.target.value)}
                    placeholder="deploy"
                    technicalLtr
                  />
                )}
              </Field>
              <Field label={translate(locale, 'xpanelFiles.common.domain')} required>
                {({ id }) => (
                  <Select
                    id={id}
                    value={domainName}
                    onValueChange={setDomainName}
                    options={domains.map(d => ({ value: d.name, label: d.name }))}
                  />
                )}
              </Field>
            </div>
          )}

          <Field
            label={
              editingUser
                ? translate(locale, 'xpanelFiles.common.newPasswordOptional')
                : translate(locale, 'xpanelFiles.common.password')
            }
            required={!editingUser}
            hint={
              editingUser
                ? translate(locale, 'xpanelFiles.ftpAccounts.leaveEmptyKeepExistingPassword')
                : translate(locale, 'xpanelFiles.common.minimum8Characters')
            }
          >
            {({ id, describedBy }) => (
              <Input
                id={id}
                type="password"
                value={password}
                onChange={e => setPassword(e.target.value)}
                aria-describedby={describedBy}
                technicalLtr
                onGenerate={setPassword}
              />
            )}
          </Field>

          <FolderPathField
            label={translate(locale, 'xpanelFiles.common.homeDirectory')}
            required
            hint={ftpFolderHint(locale, accountsData?.followsLinks ?? null)}
            value={ftpDir}
            onChange={setFtpDir}
          />

          {(!editingUser || editingUser.services.email) && (
            <div className="space-y-3 pt-2 border-t border-line">
              <Switch
                checked={unlimitedQuota}
                onCheckedChange={setUnlimitedQuota}
                label={translate(locale, 'xpanelFiles.ftpAccounts.unlimitedServiceQuota')}
              />
              {!unlimitedQuota && (
                <Field label={translate(locale, 'xpanelFiles.ftpAccounts.quotaMib')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      min={1}
                      value={quotaMb}
                      onChange={e => setQuotaMb(e.target.value)}
                      technicalLtr
                    />
                  )}
                </Field>
              )}
            </div>
          )}

          {formError && <ErrorState message={formError} />}
        </div>
      </Drawer>

      {/* FTP Client Configuration Drawer */}
      <Drawer
        open={configUser !== null}
        onOpenChange={(open) => {
          if (!open) setConfigUser(null)
        }}
        title={configUser ? configUser.login : ''}
        description={translate(locale, 'xpanelFiles.ftpAccounts.manualFtpFtpsClientSettings')}
        footer={
          <Button variant="primary" onClick={() => setConfigUser(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {configUser && (
          <div className="space-y-2">
            <FactRow
              label={translate(locale, 'xpanelFiles.ftpAccounts.ftpServerHost')}
              value={<Bdi className="font-mono">{primaryDomain || configUser.login.split('@')[1] || window.location.hostname}</Bdi>}
              actions={
                <CopyValueButton
                  value={primaryDomain || configUser.login.split('@')[1] || window.location.hostname}
                  locale={locale}
                />
              }
            />
            <FactRow
              label={translate(locale, 'xpanelFiles.ftpAccounts.ftpUsername')}
              value={<Bdi className="font-mono">{configUser.login}</Bdi>}
              actions={<CopyValueButton value={configUser.login} locale={locale} />}
            />
            <FactRow
              label={translate(locale, 'xpanelFiles.ftpAccounts.portEncryption')}
              value={
                <span className="inline-flex items-center gap-2">
                  <StatusBadge tone="ok" label={translate(locale, 'xpanelFiles.ftpAccounts.explicitFtpOverTls')} icon={<ShieldCheck className="size-3.5" />} />
                  <Bdi className="font-mono">21</Bdi>
                </span>
              }
            />
            <FactRow
              label={translate(locale, 'xpanelFiles.ftpAccounts.rootDirectory')}
              value={<Bdi className="font-mono">{configUser.ftpDir || '/'}</Bdi>}
            />
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={translate(locale, 'xpanelFiles.ftpAccounts.removeFtpAccount')}
        description={
          deleteTarget && (deleteTarget.services.email || deleteTarget.services.webdisk)
            ? translate(locale, 'xpanelFiles.ftpAccounts.loginNoLongerUseFtp')
            : translate(locale, 'xpanelFiles.ftpAccounts.ftpAccountDeletedLoginStops')
        }
        targetLabel={deleteTarget?.login ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleConfirmDelete}
      />

      <ConfirmDialog
        reversible={false}
        open={nameTarget !== null}
        onOpenChange={(open) => {
          if (!open) setNameTarget(null)
        }}
        title={translate(locale, 'xpanelFiles.ftpAccounts.removeFtpName')}
        description={translate(locale, 'xpanelFiles.ftpAccounts.ftpNameStopsLoginStays')}
        targetLabel={nameTarget?.ftpLogin ?? ''}
        confirmLabel={translate(locale, 'xpanelFiles.ftpAccounts.removeThisName')}
        destructive
        onConfirm={handleConfirmRemoveName}
      />

      <ConfirmDialog
        targetLabel={disconnectTarget === 'all' ? t('ftpSessions.all') : `PID ${disconnectTarget ?? ''}`}
        reversible={false}
        open={disconnectTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDisconnectTarget(null)
        }}
        title={translate(locale, 'xpanelFiles.ftpAccounts.disconnectFtpSession')}
        description={
          disconnectTarget === 'all'
            ? translate(locale, 'xpanelFiles.ftpAccounts.everyOpenFtpSessionAccount')
            : translate(locale, 'xpanelFiles.ftpAccounts.ftpSessionPidDisconnecttargetEnds', { disconnectTarget: disconnectTarget ?? '' })
        }
        confirmLabel={translate(locale, 'xpanelFiles.ftpAccounts.disconnect')}
        destructive
        onConfirm={handleConfirmDisconnect}
      />
    </div>
  )
}
