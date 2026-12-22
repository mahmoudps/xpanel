import { Pencil, Plus, RefreshCw, ShieldCheck, Trash2, Unplug } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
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
  bi,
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
import { FolderPathField } from './FolderPathField.tsx'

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
      apiGet<{ serviceUsers: ServiceUserRow[] }>('/api/service-users', { signal }),
      canReadDomains ? apiGet<{ domains: DomainItem[] }>('/api/domains', { signal }) : { domains: [] },
      // Optional: without the account summary the FTP host shown is the account's first domain.
      apiGet<AccountContextPayload>('/api/account/home', { silentAuth: true, signal }).catch(() => null),
    ])
    return {
      users: suRes.serviceUsers.filter(u => u.services.ftp),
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
      ? bi(locale, 'The FTP server’s journal could not be read, so this month’s transfers are unknown.', 'تعذرت قراءة سجل خادم FTP، لذلك تحويلات هذا الشهر غير معروفة.')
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
      setFormError(bi(locale, 'Enter a valid account-relative directory without leading slashes or spaces.', 'أدخل مسار مجلد نسبي صالح بدون شرطة مائلة في البداية أو مسافات.'))
      return
    }
    const parsedQuota: LimitValue = unlimitedQuota ? 'unlimited' : Number.parseInt(quotaMb.trim(), 10)
    if (!unlimitedQuota && (!Number.isSafeInteger(parsedQuota) || (parsedQuota as number) < 1)) {
      setFormError(bi(locale, 'Quota must be at least 1 MiB or unlimited.', 'يجب أن تكون الحصة 1 MiB على الأقل أو غير محدودة.'))
      return
    }

    if (editingUser) {
      if (password && password.length < 8) {
        setFormError(bi(locale, 'Password must be at least 8 characters.', 'كلمة المرور يجب أن تكون 8 أحرف على الأقل.'))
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
        pushToast({ title: bi(locale, 'FTP account updated', 'تم تحديث حساب FTP'), description: editingUser.login, tone: 'ok' })
      } catch (err) {
        setFormError(formatApiError(err, locale).message)
      } finally {
        setFormBusy(false)
      }
      return
    }

    const cleanLocal = localPart.trim().toLowerCase()
    if (!LOCAL_PART_RE.test(cleanLocal)) {
      setFormError(bi(locale, 'Enter a valid FTP username.', 'أدخل اسم مستخدم FTP صالحاً.'))
      return
    }
    if (!domainName) {
      setFormError(bi(locale, 'Select a domain.', 'اختر نطاقاً.'))
      return
    }
    if (password.length < 8) {
      setFormError(bi(locale, 'Password must be at least 8 characters.', 'كلمة المرور يجب أن تكون 8 أحرف على الأقل.'))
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
      pushToast({ title: bi(locale, 'FTP account created', 'تم إنشاء حساب FTP'), description: login, tone: 'ok' })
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
      title: bi(locale, 'FTP account removed', 'تمت إزالة حساب FTP'),
      description: deleteTarget.login,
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
      title: bi(locale, 'FTP session disconnected', 'تم قطع جلسة FTP'),
      description: bi(locale, `${formatNumber(res.disconnected, locale)} session(s) closed`, `تم إنهاء ${formatNumber(res.disconnected, locale)} جلسة`),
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
      pushToast({ title: bi(locale, 'Anonymous FTP updated', 'تم تحديث FTP المجهول'), tone: 'ok' })
    } catch (err) {
      setAnonError(formatApiError(err, locale).message)
    } finally {
      setAnonBusy(false)
    }
  }

  const accountColumns = useMemo<DataTableColumn<ServiceUserRow>[]>(() => [
    {
      id: 'login',
      header: bi(locale, 'FTP login', 'حساب FTP'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <Bdi className="font-mono text-[13px] leading-[20px] font-semibold text-text block truncate">
            {row.login}
          </Bdi>
          <div className="flex flex-wrap gap-1">
            {row.services.email && <StatusBadge tone="neutral" label={bi(locale, 'Email', 'بريد')} />}
            {row.services.webdisk && <StatusBadge tone="neutral" label={bi(locale, 'Web Disk', 'قرص الويب (Web Disk)')} />}
          </div>
        </div>
      ),
    },
    {
      id: 'ftpDir',
      header: bi(locale, 'Home directory', 'المجلد الرئيسي'),
      sortValue: row => row.ftpDir,
      mobileRole: 'secondary',
      cell: row => <Bdi className="font-mono text-[13px] leading-[20px] text-text-2">{row.ftpDir || '/'}</Bdi>,
    },
    {
      id: 'quota',
      header: bi(locale, 'Quota', 'الحصة'),
      sortValue: row => (row.mailboxQuotaMb === 'unlimited' ? Number.MAX_SAFE_INTEGER : row.mailboxQuotaMb),
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2 tabular-nums">
          {!row.services.email
            ? bi(locale, 'Account quota', 'حصة الحساب')
            : row.mailboxQuotaMb === 'unlimited'
              ? bi(locale, 'Unlimited', 'غير محدود')
              : <Bdi>{formatBytes(row.mailboxQuotaMb * 1024 * 1024, locale)}</Bdi>}
        </span>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button variant="secondary" size="sm" onClick={() => setConfigUser(row)}>
            {bi(locale, 'Configure FTP', 'إعداد العميل')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            aria-label={bi(locale, `Edit ${row.login}`, `تعديل ${row.login}`)}
            onClick={() => openEditDrawer(row)}
          >
            <Pencil className="size-3.5" />
          </Button>
          <Button
            variant="ghost"
            size="sm"
            className="text-bad hover:bg-bad-soft"
            aria-label={bi(locale, `Delete ${row.login}`, `حذف ${row.login}`)}
            onClick={() => setDeleteTarget(row)}
          >
            <Trash2 className="size-3.5" />
          </Button>
        </div>
      ),
    },
  ], [locale, t, openEditDrawer])

  const sessionColumns = useMemo<DataTableColumn<FtpSessionRow>[]>(() => [
    {
      id: 'login',
      header: bi(locale, 'Login', 'الحساب'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      cell: row => <Bdi className="font-mono text-[13px] leading-[20px] font-semibold text-text">{row.login}</Bdi>,
    },
    {
      id: 'client',
      header: bi(locale, 'Client IP', 'عنوان العميل'),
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
            row.state === 'download' ? bi(locale, 'Downloading', 'تنزيل')
              : row.state === 'upload' ? bi(locale, 'Uploading', 'رفع')
                : row.state === 'active' ? t('common.active')
                  : bi(locale, 'Idle', 'خامل')
          }
        />
      ),
    },
    {
      id: 'duration',
      header: bi(locale, 'Connected', 'المدة'),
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
      cell: row => <Bdi className="font-mono text-[12px] text-muted tabular-nums">{formatNumber(row.pid, locale)}</Bdi>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button
          variant="ghost"
          size="sm"
          className="text-bad hover:bg-bad-soft"
          leadingIcon={<Unplug className="size-3.5" />}
          onClick={() => setDisconnectTarget(row.pid)}
        >
          {bi(locale, 'Disconnect', 'قطع الاتصال')}
        </Button>
      ),
    },
  ], [locale, t])

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Create FTP account', 'إنشاء حساب FTP'),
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
            label: bi(locale, 'FTP accounts', 'حسابات FTP'),
            content: loadingAccounts ? (
              <FilesTableLoading rows={5} columns={4} />
            ) : accountsError ? (
              <FilesLoadError error={accountsError} onRetry={loadAccounts} />
            ) : (
              <DataTable
                rows={users}
                columns={accountColumns}
                getRowId={row => row.id}
                getRowLabel={row => row.login}
                searchable
                searchPlaceholder={bi(locale, 'Search FTP accounts...', 'بحث في حسابات FTP...')}
                searchMatcher={(row, q) => row.login.toLowerCase().includes(q) || row.ftpDir.toLowerCase().includes(q)}
                pageSize={25}
                emptyTitle={bi(locale, 'No FTP accounts yet', 'لا توجد حسابات FTP بعد')}
                emptyDescription={bi(
                  locale,
                  'Create an FTP account scoped to a directory inside your hosting home.',
                  'أنشئ حساب FTP مخصصاً لمجلد محدد داخل استضافتك.',
                )}
                emptyAction={
                  <Button variant="primary" size="sm" onClick={openCreateDrawer} disabled={domains.length === 0}>
                    {bi(locale, 'Create FTP account', 'إنشاء حساب FTP')}
                  </Button>
                }
              />
            ),
          },
          {
            value: 'sessions',
            label: bi(locale, 'Active FTP sessions', 'جلسات FTP النشطة'),
            content: loadingSessions && !sessionsView ? (
              <FilesTableLoading rows={4} columns={6} />
            ) : sessionsError ? (
              <FilesLoadError error={sessionsError} onRetry={loadSessions} />
            ) : (
              <DataTable
                rows={sessionsView?.sessions ?? []}
                columns={sessionColumns}
                getRowId={row => String(row.pid)}
                getRowLabel={row => `${row.login} (${row.client})`}
                searchable
                searchPlaceholder={bi(locale, 'Filter active sessions...', 'تصفية الجلسات النشطة...')}
                searchMatcher={(row, q) => row.login.toLowerCase().includes(q) || row.client.toLowerCase().includes(q)}
                pageSize={25}
                emptyTitle={
                  sessionsView?.state === 'unavailable'
                    ? bi(locale, 'FTP session monitor unavailable', 'مراقب جلسات FTP غير متاح')
                    : bi(locale, 'No open FTP sessions', 'لا توجد جلسات FTP مفتوحة')
                }
                emptyDescription={
                  sessionsView?.state === 'unavailable'
                    ? bi(locale, 'The host FTP daemon did not report live session state.', 'لم يُبلغ خادم FTP بحالة الجلسات الحية.')
                    : bi(locale, 'Active pure-ftpd connections for this account appear here.', 'تظهر اتصالات pure-ftpd النشطة لهذا الحساب هنا.')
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
                      {bi(locale, 'Disconnect all', 'قطع جميع الجلسات')}
                    </Button>
                  </div>
                }
              />
            ),
          },
          {
            value: 'anonymous',
            label: canUseAnonymous && canReadReports
              ? bi(locale, 'Anonymous FTP & report', 'FTP المجهول والتقرير')
              : canUseAnonymous ? bi(locale, 'Anonymous FTP', 'دخول FTP المجهول') : bi(locale, 'FTP report', 'تقرير FTP'),
            content: loadingReport && !anonView && !report ? (
              <FilesCardLoading lines={5} />
            ) : (
              <div className="space-y-6">
                {canUseAnonymous && <Card>
                  <CardHeader
                    title={bi(locale, 'Anonymous FTP', 'دخول FTP المجهول')}
                    subtitle={bi(locale, 'Public read/incoming access under public_ftp when enabled by server policy.', 'وصول عام لمجلد public_ftp عند تفعيله في سياسة الخادم.')}
                    actions={
                      anonView && (!anonView.server.enabled || !anonView.server.anonymous) ? (
                        <StatusBadge tone="warn" label={bi(locale, 'Disabled by server policy', 'معطل بسياسة الخادم')} />
                      ) : undefined
                    }
                  />
                  <CardBody className="space-y-4">
                    <LiveFormNotice form={anonForm} />
                    {anonView ? (
                      <>
                        <Switch
                          checked={anonEnabled}
                          onCheckedChange={setAnonEnabled}
                          disabled={!anonView.server.enabled || !anonView.server.anonymous || anonBusy}
                          label={bi(locale, 'Allow anonymous downloads from public_ftp', 'السماح بالتنزيل المجهول من public_ftp')}
                        />
                        <Switch
                          checked={anonUploads}
                          onCheckedChange={setAnonUploads}
                          disabled={!anonView.server.enabled || !anonView.server.anonymous || !anonEnabled || !anonView.server.anonymousUploads || anonBusy}
                          label={bi(locale, 'Allow anonymous uploads to public_ftp/incoming', 'السماح بالرفع المجهول إلى public_ftp/incoming')}
                        />
                        <Field label={bi(locale, 'Welcome banner message', 'رسالة الترحيب')}>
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
                            {bi(locale, 'Anonymous logins:', 'بيانات الدخول المجهول:')}{' '}
                            <Bdi className="font-mono">{anonView.logins.join(', ')}</Bdi>
                          </div>
                        )}
                        {anonError && <ErrorState message={anonError} />}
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
                        {bi(locale, 'Anonymous FTP configuration is unavailable for this account.', 'إعدادات FTP المجهول غير متاحة لهذا الحساب.')}
                      </p>
                    )}
                  </CardBody>
                </Card>}

                {canReadReports && <div className="space-y-4">
                  <div className="flex flex-wrap items-end justify-between gap-4">
                    <h2 className="text-[20px] leading-[26px] font-semibold text-text">
                      {bi(locale, 'Monthly FTP transfer summary', 'ملخص نقل FTP الشهري')}
                    </h2>
                    <div className="flex items-end gap-2">
                      <Field label={bi(locale, 'Month (YYYY-MM)', 'الشهر (YYYY-MM)')}>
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
                            label: bi(locale, 'Total transfers', 'إجمالي التحويلات'),
                            value: formatNumber(report.totals.transfers, locale),
                          },
                          {
                            id: 'downloads',
                            label: bi(locale, 'Downloads', 'التنزيلات'),
                            value: formatNumber(report.totals.downloads, locale),
                          },
                          {
                            id: 'uploads',
                            label: bi(locale, 'Uploads', 'الرفوعات'),
                            value: formatNumber(report.totals.uploads, locale),
                          },
                          {
                            id: 'bytes',
                            label: bi(locale, 'Volume', 'الحجم المنقول'),
                            value: formatBytes(report.totals.bytes, locale),
                            badge: {
                              tone: report.state === 'read' ? 'ok' : 'warn',
                              label: report.state === 'read' ? t('states.verified') : bi(locale, 'Only what the journal still holds', 'ما بقي في السجل فقط'),
                            },
                          },
                        ]}
                      />

                      <DataTable
                        rows={report.users}
                        columns={[
                          {
                            id: 'user',
                            header: bi(locale, 'FTP user', 'مستخدم FTP'),
                            sortValue: row => row.user,
                            mobileRole: 'primary',
                            cell: row => <Bdi className="font-mono text-[13px] font-medium">{row.user}</Bdi>,
                          },
                          {
                            id: 'downloads',
                            header: bi(locale, 'Downloads', 'تنزيلات'),
                            sortValue: row => row.downloads,
                            align: 'end',
                            numeric: true,
                            cell: row => <Bdi className="tabular-nums">{formatNumber(row.downloads, locale)}</Bdi>,
                          },
                          {
                            id: 'uploads',
                            header: bi(locale, 'Uploads', 'رفوعات'),
                            sortValue: row => row.uploads,
                            align: 'end',
                            numeric: true,
                            cell: row => <Bdi className="tabular-nums">{formatNumber(row.uploads, locale)}</Bdi>,
                          },
                          {
                            id: 'bytes',
                            header: bi(locale, 'Bytes', 'الحجم'),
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
                        emptyTitle={bi(locale, 'No FTP transfers recorded', 'لا توجد تحويلات FTP مسجلة')}
                        emptyDescription={bi(locale, 'No upload or download events matched this month.', 'لا توجد عمليات رفع أو تنزيل لهذا الشهر.')}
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
            ? bi(locale, `Edit ${editingUser.login}`, `تعديل ${editingUser.login}`)
            : bi(locale, 'Create FTP account', 'إنشاء حساب FTP')
        }
        description={bi(locale, 'FTP accounts access files over FTP/FTPS inside the specified directory.', 'تصل حسابات FTP إلى الملفات عبر FTP/FTPS داخل المجلد المحدد.')}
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
              <Field label={bi(locale, 'Username', 'اسم المستخدم')} required>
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
              <Field label={bi(locale, 'Domain', 'النطاق')} required>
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
                ? bi(locale, 'New password (optional)', 'كلمة مرور جديدة (اختياري)')
                : bi(locale, 'Password', 'كلمة المرور')
            }
            required={!editingUser}
            hint={
              editingUser
                ? bi(locale, 'Leave empty to keep the existing password.', 'اتركه فارغاً للإبقاء على كلمة المرور الحالية.')
                : bi(locale, 'Minimum 8 characters.', '8 أحرف على الأقل.')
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
            label={bi(locale, 'Home directory', 'المجلد الرئيسي')}
            required
            hint={bi(locale, 'Relative to account home.', 'مسار نسبي داخل مجلد الحساب.')}
            value={ftpDir}
            onChange={setFtpDir}
          />

          {(!editingUser || editingUser.services.email) && (
            <div className="space-y-3 pt-2 border-t border-line">
              <Switch
                checked={unlimitedQuota}
                onCheckedChange={setUnlimitedQuota}
                label={bi(locale, 'Unlimited service quota', 'حصة غير محدودة')}
              />
              {!unlimitedQuota && (
                <Field label={bi(locale, 'Quota (MiB)', 'الحصة (MiB)')}>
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
        description={bi(locale, 'Manual FTP/FTPS client settings for FileZilla, Cyberduck, or WinSCP.', 'إعدادات عميل FTP/FTPS اليدوية.')}
        footer={
          <Button variant="primary" onClick={() => setConfigUser(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {configUser && (
          <div className="space-y-2">
            <FactRow
              label={bi(locale, 'FTP server host', 'مضيف FTP')}
              value={<Bdi className="font-mono">{primaryDomain || configUser.login.split('@')[1] || window.location.hostname}</Bdi>}
              actions={
                <CopyValueButton
                  value={primaryDomain || configUser.login.split('@')[1] || window.location.hostname}
                  locale={locale}
                />
              }
            />
            <FactRow
              label={bi(locale, 'FTP username', 'اسم المستخدم')}
              value={<Bdi className="font-mono">{configUser.login}</Bdi>}
              actions={<CopyValueButton value={configUser.login} locale={locale} />}
            />
            <FactRow
              label={bi(locale, 'Port & encryption', 'المنفذ والتشفير')}
              value={
                <span className="inline-flex items-center gap-2">
                  <StatusBadge tone="ok" label={bi(locale, 'Explicit FTP over TLS', 'FTP صريح عبر TLS')} icon={<ShieldCheck className="size-3.5" />} />
                  <Bdi className="font-mono">21</Bdi>
                </span>
              }
            />
            <FactRow
              label={bi(locale, 'Root directory', 'المجلد الجذري')}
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
        title={bi(locale, 'Remove FTP account?', 'إزالة حساب FTP؟')}
        description={
          deleteTarget && (deleteTarget.services.email || deleteTarget.services.webdisk)
            ? bi(
                locale,
                'This login can no longer use FTP. Its email and Web Disk keep working and the files stay in place.',
                'لن يتمكن هذا الحساب من استخدام FTP، ويستمر بريده وWeb Disk وتبقى الملفات في مكانها.',
              )
            : bi(
                locale,
                'The FTP account is deleted and its login stops working. The files stay in place.',
                'يُحذف حساب FTP ويتوقف الدخول به، وتبقى الملفات في مكانها.',
              )
        }
        targetLabel={deleteTarget?.login ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleConfirmDelete}
      />

      <ConfirmDialog
        targetLabel={disconnectTarget === 'all' ? t('ftpSessions.all') : `PID ${disconnectTarget ?? ''}`}
        reversible={false}
        open={disconnectTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDisconnectTarget(null)
        }}
        title={bi(locale, 'Disconnect FTP session?', 'قطع جلسة FTP؟')}
        description={
          disconnectTarget === 'all'
            ? bi(locale, 'Every open FTP session of this account ends and running transfers stop. Users can connect again.', 'تنتهي جميع جلسات FTP المفتوحة لهذا الحساب ويتوقف النقل الجاري. يمكن للمستخدمين الاتصال من جديد.')
            : bi(locale, `FTP session PID ${disconnectTarget} ends and its running transfers stop. The user can connect again.`, `تنتهي جلسة FTP رقم ${disconnectTarget} ويتوقف نقلها الجاري. يمكن للمستخدم الاتصال من جديد.`)
        }
        confirmLabel={bi(locale, 'Disconnect', 'قطع الاتصال')}
        destructive
        onConfirm={handleConfirmDisconnect}
      />
    </div>
  )
}
