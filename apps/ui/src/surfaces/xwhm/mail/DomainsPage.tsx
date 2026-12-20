import { Plus, RefreshCw, ShieldAlert, Trash2 } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs, type TabItem } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx'

interface WhmAccount {
  readonly id: string
  readonly username: string
  readonly home: string
  readonly status: string
}

interface WhmDomain {
  readonly id: string
  readonly accountId: string
  readonly name: string
  readonly kind: 'primary' | 'addon' | 'alias' | 'subdomain'
  readonly parentId: string | null
  readonly docRoot: string
  readonly siteType: string
  readonly php: { readonly version: string; readonly handler: string }
  readonly wildcard: boolean
  readonly certificateId: string | null
  readonly suspended: boolean
  readonly expiresAt: string | null
  readonly site?: { readonly category?: string }
}

interface DomainWorkspaceResponse {
  readonly revision: string
  readonly domains: readonly WhmDomain[]
  readonly removals: readonly {
    readonly domainId: string
    readonly childCount: number
    readonly serviceUserCount: number
    readonly canRemove: boolean
  }[]
}

interface DefaultSiteConfigResponse {
  readonly configuration: {
    readonly policy: {
      readonly response: 'reject' | 'redirect' | 'site'
      readonly redirectTo: string | null
      readonly site?: string | null
      readonly refuseHttps: boolean
    }
    readonly revision: string
  }
  readonly actions: { readonly save: boolean }
}

interface DefaultSiteRequestRow {
  readonly at: string
  readonly host: string
  readonly address: string
  readonly status: number
}

interface DefaultSiteRequestsResponse {
  readonly observation: {
    readonly state: 'read' | 'partial' | 'unavailable'
    readonly observedAt: string
    readonly items: readonly DefaultSiteRequestRow[]
    readonly truncated: boolean
  }
}

export default function DomainsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()
  const isRoot = principal?.kind === 'root'

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const domainsResource = useLiveResource(async (signal) => {
    const [domRes, accRes] = await Promise.all([
      apiGet<{ domains: WhmDomain[] }>('/api/domains', { signal }),
      apiGet<{ accounts: WhmAccount[] }>('/api/accounts', { signal }),
    ])
    return { domains: domRes.domains ?? [], accounts: accRes.accounts ?? [] }
  })
  const { loading, reload: loadData } = domainsResource
  const error = domainsResource.error ? extractErrorMessage(domainsResource.error, locale) : null
  const domains: readonly WhmDomain[] = domainsResource.data?.domains ?? []
  const accounts: readonly WhmAccount[] = domainsResource.data?.accounts ?? []
  const [kindFilter, setKindFilter] = useState<string>('all')
  const [accountFilter, setAccountFilter] = useState<string>('all')

  // Create domain dialog state
  const [createOpen, setCreateOpen] = useState(false)
  const [createAccountChoice, setCreateAccountId] = useState('')
  const createAccountId = createAccountChoice || accounts[0]?.id || ''
  const [createKind, setCreateKind] = useState<'addon' | 'alias' | 'subdomain'>('alias')
  const [createName, setCreateName] = useState('')
  const [createParentId, setCreateParentId] = useState('')
  const [createDocRoot, setCreateDocRoot] = useState('')
  const [createSiteType, setCreateSiteType] = useState<'php' | 'static'>('php')
  const [createSubmitting, setCreateSubmitting] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)

  // Manage drawer state
  const [activeDomain, setActiveDomain] = useState<WhmDomain | null>(null)
  const [drawerWorkspace, setDrawerWorkspace] = useState<DomainWorkspaceResponse | null>(null)
  const [drawerLoading, setDrawerLoading] = useState(false)
  const [editDocRoot, setEditDocRoot] = useState('')
  const [savingDocRoot, setSavingDocRoot] = useState(false)
  const [deleteTarget, setDeleteTarget] = useState<WhmDomain | null>(null)

  // Bulk delete confirm state
  const [bulkDeleteRows, setBulkDeleteRows] = useState<readonly WhmDomain[] | null>(null)

  // Default site policy state (root only)
  // Loaded on first visit to the default-site tab, then kept live.
  const [defaultSiteRequested, setDefaultSiteRequested] = useState(false)
  const defaultSiteResource = useLiveResource(
    async (signal) => {
      if (!isRoot || !defaultSiteRequested) return null
      try {
        const [config, requests] = await Promise.all([
          apiGet<DefaultSiteConfigResponse>('/api/server/default-site', { signal }),
          apiGet<DefaultSiteRequestsResponse>('/api/server/default-site/requests', { signal }),
        ])
        return { config, requests: requests.observation }
      } catch (err) {
        if (!signal.aborted) {
          const info = extractErrorMessage(err, locale)
          pushToast({ title: bi(locale, 'Default site unavailable', 'تعذر تحميل الموقع الافتراضي'), description: info.message, tone: 'warn' })
        }
        throw err
      }
    },
    { deps: [isRoot, defaultSiteRequested] },
  )
  const defaultSiteLoading = defaultSiteRequested && defaultSiteResource.loading
  const defaultSiteConfig = defaultSiteResource.data?.config ?? null
  const defaultSiteRequests = defaultSiteResource.data?.requests ?? null
  const loadDefaultSite = async () => {
    if (!isRoot) return
    if (defaultSiteRequested) await defaultSiteResource.reload()
    else setDefaultSiteRequested(true)
  }
  const savedDefaultSite = useMemo(
    () =>
      defaultSiteConfig
        ? {
            response: defaultSiteConfig.configuration.policy.response,
            target: defaultSiteConfig.configuration.policy.redirectTo ?? defaultSiteConfig.configuration.policy.site ?? '',
            refuseHttps: defaultSiteConfig.configuration.policy.refuseHttps,
            revision: defaultSiteConfig.configuration.revision,
          }
        : null,
    [defaultSiteConfig],
  )
  const defaultSiteForm = useLiveForm(savedDefaultSite, {
    response: 'reject' as 'reject' | 'redirect' | 'site',
    target: '',
    refuseHttps: false,
    revision: '',
  })
  const { response: dsResponse, target: dsTarget, refuseHttps: dsRefuseHttps } = defaultSiteForm.values
  const setDsResponse = (value: 'reject' | 'redirect' | 'site') => defaultSiteForm.set('response', value)
  const setDsTarget = (value: string) => defaultSiteForm.set('target', value)
  const setDsRefuseHttps = (value: boolean) => defaultSiteForm.set('refuseHttps', value)
  const [dsSaving, setDsSaving] = useState(false)

  const accountMap = useMemo(
    () => new Map(accounts.map(acc => [acc.id, acc])),
    [accounts],
  )

  const openManageDrawer = async (domain: WhmDomain) => {
    setActiveDomain(domain)
    setEditDocRoot(domain.docRoot)
    setDrawerLoading(true)
    setDrawerWorkspace(null)
    try {
      const ws = await apiGet<DomainWorkspaceResponse>(`/api/domains?workspace=1&accountId=${encodeURIComponent(domain.accountId)}`)
      setDrawerWorkspace(ws)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: domain.name, description: info.message, tone: 'bad' })
    } finally {
      setDrawerLoading(false)
    }
  }

  const handleSaveDocRoot = async () => {
    if (!activeDomain || !drawerWorkspace || savingDocRoot) return
    setSavingDocRoot(true)
    try {
      await apiPatch(`/api/domains/${encodeURIComponent(activeDomain.id)}`, {
        docRoot: editDocRoot.trim(),
        expectedRevision: drawerWorkspace.revision,
      })
      pushToast({
        title: bi(locale, 'Document root updated', 'تم تحديث مجلد الجذر'),
        description: activeDomain.name,
        tone: 'ok',
      })
      setActiveDomain(null)
      await loadData()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Failed to update document root', 'فشل تحديث مجلد الجذر'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingDocRoot(false)
    }
  }

  const handleDeleteDomain = async () => {
    if (!deleteTarget) return
    const ws = drawerWorkspace && drawerWorkspace.domains.some(d => d.id === deleteTarget.id)
      ? drawerWorkspace
      : await apiGet<DomainWorkspaceResponse>(`/api/domains?workspace=1&accountId=${encodeURIComponent(deleteTarget.accountId)}`)
    await apiDelete(`/api/domains/${encodeURIComponent(deleteTarget.id)}`, {
      confirmName: deleteTarget.name,
      expectedRevision: ws.revision,
    })
    pushToast({
      title: bi(locale, 'Domain removed', 'تم حذف النطاق'),
      description: deleteTarget.name,
      tone: 'ok',
    })
    setDeleteTarget(null)
    setActiveDomain(null)
    await loadData()
  }

  const parentCandidates = useMemo(() => {
    return domains.filter(d => d.accountId === createAccountId && d.kind !== 'alias')
  }, [domains, createAccountId])

  useEffect(() => {
    if ((createKind === 'alias' || createKind === 'subdomain') && !parentCandidates.some(p => p.id === createParentId)) {
      setCreateParentId(parentCandidates[0]?.id ?? '')
    }
  }, [createKind, parentCandidates, createParentId])

  const handleCreateDomain = async () => {
    if (createSubmitting) return
    const trimmedName = createName.trim().toLowerCase()
    if (!createAccountId || !trimmedName) {
      setCreateError(bi(locale, 'Select an account and enter a domain name.', 'اختر حساباً وأدخل اسم النطاق.'))
      return
    }
    setCreateSubmitting(true)
    setCreateError(null)
    try {
      const ws = await apiGet<DomainWorkspaceResponse>(`/api/domains?workspace=1&accountId=${encodeURIComponent(createAccountId)}`)
      const payload: Record<string, unknown> = {
        accountId: createAccountId,
        kind: createKind,
        name: trimmedName,
        expectedRevision: ws.revision,
      }
      if (createKind === 'alias' || createKind === 'subdomain') {
        payload.parentId = createParentId
      }
      if (createKind !== 'alias') {
        if (createDocRoot.trim()) payload.docRoot = createDocRoot.trim()
        payload.siteType = createSiteType
      }
      await apiPost('/api/domains', payload)
      pushToast({
        title: bi(locale, 'Domain created', 'تم إنشاء النطاق'),
        description: trimmedName,
        tone: 'ok',
      })
      setCreateOpen(false)
      setCreateName('')
      setCreateDocRoot('')
      await loadData()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      setCreateError(info.message)
    } finally {
      setCreateSubmitting(false)
    }
  }

  const runBulkAction = async (
    action: 'stop' | 'start' | 'backup' | 'delete',
    selectedRows: readonly WhmDomain[],
  ) => {
    const targets = selectedRows.slice(0, 25).map(row => (
      action === 'delete' ? { id: row.id, confirmName: row.name } : { id: row.id }
    ))
    try {
      const res = await apiPost<{
        summary: { applied: number; refused: number; reviewRequired: number; notAttempted: number }
      }>('/api/domains/bulk-actions', {
        action,
        domains: targets,
      })
      const { applied, refused, reviewRequired } = res.summary
      pushToast({
        title: bi(locale, 'Bulk domain action completed', 'اكتمل الإجراء الجماعي للنطاقات'),
        description: bi(
          locale,
          `Applied: ${formatNumber(applied, locale)}, Refused: ${formatNumber(refused, locale)}, Review: ${formatNumber(reviewRequired, locale)}`,
          `المطبّق: ${formatNumber(applied, locale)}، المرفوض: ${formatNumber(refused, locale)}، للمراجعة: ${formatNumber(reviewRequired, locale)}`,
        ),
        tone: reviewRequired > 0 || refused > 0 ? 'warn' : 'ok',
      })
      await loadData()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Bulk action failed', 'فشل الإجراء الجماعي'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    }
  }

  const saveDefaultSite = async () => {
    if (!defaultSiteConfig || dsSaving) return
    setDsSaving(true)
    try {
      const policy = {
        response: dsResponse,
        redirectTo: dsResponse === 'redirect' ? dsTarget.trim() || null : null,
        ...(dsResponse === 'site' ? { site: dsTarget.trim() } : {}),
        refuseHttps: dsRefuseHttps,
      }
      await apiPut('/api/server/default-site', {
        policy,
        expectedRevision: defaultSiteForm.values.revision,
      })
      defaultSiteForm.markSaved()
      pushToast({
        title: bi(locale, 'Default site policy saved', 'تم حفظ سياسة الموقع الافتراضي'),
        tone: 'ok',
      })
      await loadDefaultSite()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Failed to save default site', 'فشل حفظ الموقع الافتراضي'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setDsSaving(false)
    }
  }

  const filteredDomains = useMemo(() => {
    return domains.filter((d) => {
      if (kindFilter !== 'all' && d.kind !== kindFilter) return false
      if (accountFilter !== 'all' && d.accountId !== accountFilter) return false
      return true
    })
  }, [domains, kindFilter, accountFilter])

  const columns = useMemo<DataTableColumn<WhmDomain>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Domain & root', 'النطاق ومجلد الجذر'),
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <div className="font-medium text-text font-mono text-[13px] leading-[20px]">
            <Bdi>{row.name}</Bdi>
          </div>
          <div className="text-[12px] leading-[18px] text-muted font-mono truncate max-w-[260px]">
            <Bdi>{row.docRoot}</Bdi>
          </div>
        </div>
      ),
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => (
        <span className="text-text-2 font-mono text-[13px]">
          <Bdi>{accountMap.get(row.accountId)?.username ?? row.accountId}</Bdi>
        </span>
      ),
      sortValue: row => accountMap.get(row.accountId)?.username ?? row.accountId,
      mobileRole: 'secondary',
    },
    {
      id: 'kind',
      header: bi(locale, 'Kind', 'النوع'),
      cell: (row) => {
        const label = row.kind === 'primary'
          ? bi(locale, 'Primary', 'رئيسي')
          : row.kind === 'addon'
            ? bi(locale, 'Addon', 'إضافي')
            : row.kind === 'alias'
              ? bi(locale, 'Alias', 'مستعار')
              : bi(locale, 'Subdomain', 'نطاق فرعي')
        return <StatusBadge tone="neutral" label={label} />
      },
      sortValue: row => row.kind,
    },
    {
      id: 'php',
      header: bi(locale, 'PHP / Runtime', 'PHP / بيئة التشغيل'),
      cell: row => (
        <span className="font-mono text-[13px] text-text-2">
          <Bdi>{row.siteType === 'php' ? `${row.php.version} (${row.php.handler})` : row.siteType}</Bdi>
        </span>
      ),
      sortValue: row => row.siteType === 'php' ? row.php.version : row.siteType,
    },
    {
      id: 'ssl',
      header: 'SSL',
      cell: row => (
        <StatusBadge
          tone={row.certificateId ? 'ok' : 'warn'}
          label={row.certificateId ? bi(locale, 'Assigned', 'مُعيَّنة') : bi(locale, 'Unassigned', 'غير مُعيَّنة')}
        />
      ),
      sortValue: row => (row.certificateId ? 1 : 0),
    },
    {
      id: 'status',
      header: t('common.status'),
      cell: row => (
        <StatusBadge
          tone={row.suspended ? 'bad' : 'ok'}
          label={row.suspended ? bi(locale, 'Stopped', 'متوقف') : t('common.active')}
        />
      ),
      sortValue: row => (row.suspended ? 0 : 1),
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            onClick={() => {
              void openManageDrawer(row)
            }}
          >
            {bi(locale, 'Manage', 'إدارة')}
          </Button>
          <ActionMenu
            label={bi(locale, `Actions for ${row.name}`, `إجراءات ${row.name}`)}
            items={[
              {
                id: 'edit-root',
                label: bi(locale, 'Edit document root', 'تعديل مجلد الجذر'),
                onSelect: () => {
                  void openManageDrawer(row)
                },
              },
              ...(row.kind !== 'primary'
                ? [{
                    id: 'delete',
                    label: t('common.delete'),
                    destructive: true,
                    onSelect: () => setDeleteTarget(row),
                  }]
                : []),
            ]}
          />
        </div>
      ),
    },
  ], [locale, t, accountMap])

  const bulkActions = useMemo<DataTableBulkAction<WhmDomain>[]>(() => {
    if (!isRoot) return []
    return [
      {
        id: 'stop',
        label: bi(locale, 'Stop sites', 'إيقاف المواقع'),
        onAction: rows => void runBulkAction('stop', rows),
      },
      {
        id: 'start',
        label: bi(locale, 'Start sites', 'تشغيل المواقع'),
        onAction: rows => void runBulkAction('start', rows),
      },
      {
        id: 'backup',
        label: bi(locale, 'Back up', 'نسخ احتياطي'),
        onAction: rows => void runBulkAction('backup', rows),
      },
      {
        id: 'delete',
        label: t('common.delete'),
        variant: 'danger',
        onAction: rows => setBulkDeleteRows(rows),
      },
    ]
  }, [isRoot, locale, t])

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'primary',
      label: bi(locale, 'Primary domains', 'النطاقات الرئيسية'),
      value: formatNumber(domains.filter(d => d.kind === 'primary').length, locale),
    },
    {
      id: 'addon',
      label: bi(locale, 'Addon domains', 'النطاقات الإضافية'),
      value: formatNumber(domains.filter(d => d.kind === 'addon').length, locale),
    },
    {
      id: 'alias',
      label: bi(locale, 'Alias domains', 'النطاقات المستعارة'),
      value: formatNumber(domains.filter(d => d.kind === 'alias').length, locale),
    },
    {
      id: 'subdomain',
      label: bi(locale, 'Subdomains', 'النطاقات الفرعية'),
      value: formatNumber(domains.filter(d => d.kind === 'subdomain').length, locale),
    },
  ], [domains, locale])

  const drawerRemoval = drawerWorkspace?.removals.find(r => r.domainId === activeDomain?.id)

  const mainContent = loading ? (
    <TableSkeleton rows={6} columns={6} />
  ) : error ? (
    <ErrorState
      message={error.message}
      unknownOutcome={error.unknownOutcome}
      onRetry={() => void loadData()}
    />
  ) : (
    <div className="space-y-6">
      <DataTable
        rows={filteredDomains}
        columns={columns}
        getRowId={r => r.id}
        getRowLabel={r => r.name}
        selectable={isRoot}
        bulkActions={bulkActions}
        searchable
        searchPlaceholder={bi(locale, 'Search domain or root...', 'ابحث عن نطاق أو مجلد...')}
        searchMatcher={(row, q) =>
          row.name.toLowerCase().includes(q)
          || row.docRoot.toLowerCase().includes(q)
          || (accountMap.get(row.accountId)?.username.toLowerCase().includes(q) ?? false)}
        emptyTitle={bi(locale, 'No hosted domains found', 'لا توجد نطاقات مستضافة')}
        emptyDescription={bi(locale, 'Add an addon, alias, or subdomain to populate this list.', 'أضف نطاقاً إضافياً أو مستعاراً أو فرعياً لعرضه هنا.')}
        emptyAction={
          <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setCreateOpen(true)}>
            {bi(locale, 'Add domain', 'إضافة نطاق')}
          </Button>
        }
        toolbarExtra={
          <div className="flex flex-wrap items-center gap-2">
            <Select
              value={kindFilter}
              onValueChange={setKindFilter}
              ariaLabel={bi(locale, 'Filter by kind', 'تصفية حسب النوع')}
              className="w-36"
              options={[
                { value: 'all', label: bi(locale, 'All kinds', 'كل الأنواع') },
                { value: 'primary', label: bi(locale, 'Primary', 'رئيسي') },
                { value: 'addon', label: bi(locale, 'Addon', 'إضافي') },
                { value: 'alias', label: bi(locale, 'Alias', 'مستعار') },
                { value: 'subdomain', label: bi(locale, 'Subdomain', 'نطاق فرعي') },
              ]}
            />
            <Select
              value={accountFilter}
              onValueChange={setAccountFilter}
              ariaLabel={bi(locale, 'Filter by account', 'تصفية حسب الحساب')}
              className="w-40"
              options={[
                { value: 'all', label: bi(locale, 'All accounts', 'كل الحسابات') },
                ...accounts.map(acc => ({ value: acc.id, label: acc.username })),
              ]}
            />
          </div>
        }
      />

      <StatStrip items={stats} />
    </div>
  )

  const defaultSiteTab = (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title={bi(locale, 'Default site for unbound hostnames', 'الموقع الافتراضي للأسماء غير المرتبطة')}
          subtitle={bi(locale, 'Controls how requests for unconfigured domains are handled.', 'يحدد كيفية معالجة الطلبات للنطاقات غير المرتبطة بموقع.')}
          actions={
            <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void loadDefaultSite()} loading={defaultSiteLoading}>
              {t('common.refresh')}
            </Button>
          }
        />
        <CardBody>
          {!defaultSiteConfig && !defaultSiteLoading ? (
            <Button variant="secondary" onClick={() => void loadDefaultSite()}>
              {bi(locale, 'Load default site settings', 'تحميل إعدادات الموقع الافتراضي')}
            </Button>
          ) : (
            <div className="ds-form">
              <LiveFormNotice form={defaultSiteForm} />
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                <Field label={bi(locale, 'Response action', 'إجراء الاستجابة')}>
                  {({ id, describedBy, invalid }) => (
                    <Select
                      id={id}
                      ariaDescribedBy={describedBy}
                      invalid={invalid}
                      value={dsResponse}
                      onValueChange={val => setDsResponse(val as 'reject' | 'redirect' | 'site')}
                      options={[
                        { value: 'reject', label: bi(locale, 'Reject unbound names', 'رفض الأسماء غير المرتبطة') },
                        { value: 'redirect', label: bi(locale, 'Redirect to URL', 'إعادة التوجيه إلى رابط') },
                        { value: 'site', label: bi(locale, 'Serve a hosted site', 'تقديم موقع مستضاف') },
                      ]}
                    />
                  )}
                </Field>
                {dsResponse !== 'reject' && (
                  <Field label={dsResponse === 'redirect' ? bi(locale, 'Redirect URL', 'رابط إعادة التوجيه') : bi(locale, 'Hosted domain', 'النطاق المستضاف')}>
                    {({ id, describedBy, invalid }) => (
                      <Input
                        id={id}
                        aria-describedby={describedBy}
                        aria-invalid={invalid || undefined}
                        technicalLtr
                        value={dsTarget}
                        onChange={e => setDsTarget(e.target.value)}
                        placeholder={dsResponse === 'redirect' ? 'https://example.com' : 'example.com'}
                      />
                    )}
                  </Field>
                )}
              </div>
              <Switch
                checked={dsRefuseHttps}
                onCheckedChange={setDsRefuseHttps}
                label={bi(locale, 'Refuse HTTPS for unknown names', 'رفض HTTPS للأسماء غير المعروفة')}
                description={bi(locale, 'Reject TLS handshakes when no matching site certificate exists.', 'رفض مصافحات TLS عند عدم وجود شهادة مطابقة.')}
              />
            </div>
          )}
        </CardBody>
        {defaultSiteConfig && (
          <CardFooter>
            <Button variant="primary" loading={dsSaving} disabled={!defaultSiteConfig.actions.save} onClick={() => void saveDefaultSite()}>
              {t('common.save')}
            </Button>
          </CardFooter>
        )}
      </Card>

      {defaultSiteRequests && (
        <Card>
          <CardHeader
            title={bi(locale, 'Recent unbound requests', 'الطلبات الأخيرة غير المرتبطة')}
            subtitle={bi(locale, `Observed at ${formatTimestamp(defaultSiteRequests.observedAt, locale)}`, `رُصدت في ${formatTimestamp(defaultSiteRequests.observedAt, locale)}`)}
          />
          <CardBody>
            <DataTable
              rows={defaultSiteRequests.items}
              getRowId={(r, ) => `${r.at}-${r.host}-${r.address}`}
              getRowLabel={r => r.host}
              searchable={false}
              columns={[
                {
                  id: 'at',
                  header: bi(locale, 'Time', 'الوقت'),
                  cell: r => <Bdi data-ds-ts="true">{formatTimestamp(r.at, locale)}</Bdi>,
                  mobileRole: 'secondary',
                },
                {
                  id: 'host',
                  header: bi(locale, 'Requested host', 'المضيف المطلوب'),
                  cell: r => <Bdi className="font-mono text-[13px]">{r.host}</Bdi>,
                  mobileRole: 'primary',
                },
                {
                  id: 'address',
                  header: bi(locale, 'Client IP', 'عنوان العميل'),
                  cell: r => <Bdi className="font-mono text-[13px]">{r.address}</Bdi>,
                },
                {
                  id: 'status',
                  header: t('common.status'),
                  numeric: true,
                  cell: r => <StatusBadge tone={r.status >= 400 ? 'warn' : 'info'} label={formatNumber(r.status, locale)} />,
                  mobileRole: 'metric',
                },
              ]}
            />
          </CardBody>
        </Card>
      )}
    </div>
  )

  const tabs: TabItem[] = isRoot
    ? [
        { value: 'domains', label: bi(locale, 'Hosted domains', 'النطاقات المستضافة'), content: mainContent },
        { value: 'default-site', label: bi(locale, 'Default site', 'الموقع الافتراضي'), content: defaultSiteTab },
      ]
    : []

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state="verified" />}
        primaryAction={{
          label: bi(locale, 'Add domain', 'إضافة نطاق'),
          icon: <Plus className="size-4" />,
          onClick: () => setCreateOpen(true),
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadData()
            },
          },
        ]}
      />

      {isRoot ? (
        <Tabs
          items={tabs}
          onValueChange={(val) => {
            if (val === 'default-site' && !defaultSiteConfig) {
              void loadDefaultSite()
            }
          }}
        />
      ) : (
        mainContent
      )}

      <Dialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={bi(locale, 'Add domain to account', 'إضافة نطاق إلى حساب')}
        description={bi(locale, 'Create an addon domain, alias, or subdomain under an existing hosting account.', 'إنشاء نطاق إضافي أو مستعار أو فرعي ضمن حساب استضافة حالي.')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={createSubmitting}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={createSubmitting} onClick={() => void handleCreateDomain()}>
              {t('common.create')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Account', 'الحساب')} required>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                value={createAccountId}
                onValueChange={setCreateAccountId}
                options={accounts.map(acc => ({ value: acc.id, label: acc.username }))}
              />
            )}
          </Field>

          <Field label={bi(locale, 'Domain kind', 'نوع النطاق')} required>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                value={createKind}
                onValueChange={val => setCreateKind(val as 'addon' | 'alias' | 'subdomain')}
                options={[
                  { value: 'alias', label: bi(locale, 'Alias domain', 'نطاق مستعار') },
                  { value: 'addon', label: bi(locale, 'Addon domain', 'نطاق إضافي') },
                  { value: 'subdomain', label: bi(locale, 'Subdomain', 'نطاق فرعي') },
                ]}
              />
            )}
          </Field>

          {(createKind === 'alias' || createKind === 'subdomain') && (
            <Field label={bi(locale, 'Parent domain', 'النطاق الرئيسي')} required>
              {({ id, describedBy, invalid }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  invalid={invalid}
                  value={createParentId}
                  onValueChange={setCreateParentId}
                  options={parentCandidates.map(d => ({ value: d.id, label: d.name }))}
                />
              )}
            </Field>
          )}

          <Field label={bi(locale, 'Domain name', 'اسم النطاق')} required>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                technicalLtr
                value={createName}
                onChange={e => setCreateName(e.target.value)}
                placeholder={createKind === 'subdomain' ? 'app.example.com' : 'example.org'}
              />
            )}
          </Field>

          {createKind !== 'alias' && (
            <>
              <Field
                label={bi(locale, 'Document root (optional)', 'مجلد الجذر (اختياري)')}
                hint={bi(locale, 'Leave blank to use the default path under the account home.', 'اتركه فارغاً لاستخدام المسار الافتراضي تحت الحساب.')}
              >
                {({ id, describedBy, invalid }) => (
                  <Input
                    id={id}
                    aria-describedby={describedBy}
                    aria-invalid={invalid || undefined}
                    technicalLtr
                    value={createDocRoot}
                    onChange={e => setCreateDocRoot(e.target.value)}
                    placeholder="domains/example.org/public_html"
                  />
                )}
              </Field>
              <Field label={bi(locale, 'Site type', 'نوع الموقع')}>
                {({ id, describedBy, invalid }) => (
                  <Select
                    id={id}
                    ariaDescribedBy={describedBy}
                    invalid={invalid}
                    value={createSiteType}
                    onValueChange={val => setCreateSiteType(val as 'php' | 'static')}
                    options={[
                      { value: 'php', label: 'PHP' },
                      { value: 'static', label: bi(locale, 'Static files', 'ملفات ثابتة') },
                    ]}
                  />
                )}
              </Field>
            </>
          )}

          {createError && <ErrorState message={createError} />}
        </div>
      </Dialog>

      <Drawer
        open={Boolean(activeDomain)}
        onOpenChange={(open) => {
          if (!open) setActiveDomain(null)
        }}
        title={activeDomain?.name ?? ''}
        description={activeDomain ? `${bi(locale, 'Account', 'الحساب')}: ${accountMap.get(activeDomain.accountId)?.username ?? activeDomain.accountId}` : undefined}
        footer={
          activeDomain && (
            <>
              {activeDomain.kind !== 'primary' && (
                <Button
                  variant="danger"
                  leadingIcon={<Trash2 className="size-4" />}
                  disabled={drawerRemoval ? !drawerRemoval.canRemove : false}
                  onClick={() => setDeleteTarget(activeDomain)}
                >
                  {t('common.delete')}
                </Button>
              )}
              <Button variant="secondary" onClick={() => setActiveDomain(null)}>
                {t('common.close')}
              </Button>
              {activeDomain.kind !== 'alias' && (
                <Button
                  variant="primary"
                  loading={savingDocRoot}
                  disabled={!drawerWorkspace || drawerLoading}
                  onClick={() => void handleSaveDocRoot()}
                >
                  {t('common.save')}
                </Button>
              )}
            </>
          )
        }
      >
        {activeDomain && (
          <div className="space-y-4">
            <dl className="grid grid-cols-2 gap-3 text-[13px] leading-[20px]">
              <div>
                <dt className="text-muted">{bi(locale, 'Kind', 'النوع')}</dt>
                <dd className="font-medium text-text">{activeDomain.kind}</dd>
              </div>
              <div>
                <dt className="text-muted">{bi(locale, 'Site type', 'نوع الموقع')}</dt>
                <dd className="font-medium text-text">{activeDomain.siteType}</dd>
              </div>
              <div>
                <dt className="text-muted">PHP</dt>
                <dd className="font-mono text-text"><Bdi>{activeDomain.php.version} ({activeDomain.php.handler})</Bdi></dd>
              </div>
              <div>
                <dt className="text-muted">{bi(locale, 'Wildcard', 'نطاق شامل')}</dt>
                <dd className="font-medium text-text">{activeDomain.wildcard ? t('common.yes') : t('common.no')}</dd>
              </div>
            </dl>

            <Field
              label={bi(locale, 'Document root', 'مجلد الجذر')}
              hint={
                activeDomain.kind === 'alias'
                  ? bi(locale, 'Alias domains inherit their parent domain document root.', 'النطاقات المستعارة ترث مجلد جذر النطاق الرئيسي.')
                  : bi(locale, 'Updating this setting changes configuration only without moving files.', 'يغيّر هذا الإعداد التهيئة فقط دون نقل الملفات.')
              }
            >
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  disabled={activeDomain.kind === 'alias' || drawerLoading}
                  value={editDocRoot}
                  onChange={e => setEditDocRoot(e.target.value)}
                />
              )}
            </Field>

            {drawerRemoval && !drawerRemoval.canRemove && activeDomain.kind !== 'primary' && (
              <div className="rounded-control border border-warn-line bg-warn-soft p-3 text-[13px] leading-[20px] text-text flex items-start gap-2">
                <ShieldAlert className="size-4 text-warn shrink-0 mt-0.5" aria-hidden="true" />
                <span>
                  {bi(
                    locale,
                    `Cannot remove while ${formatNumber(drawerRemoval.childCount, locale)} child domain(s) and ${formatNumber(drawerRemoval.serviceUserCount, locale)} service user(s) depend on it.`,
                    `لا يمكن الحذف لوجود ${formatNumber(drawerRemoval.childCount, locale)} نطاقات فرعية و ${formatNumber(drawerRemoval.serviceUserCount, locale)} حسابات خدمة مرتبطة به.`,
                  )}
                </span>
              </div>
            )}
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={bi(locale, 'Remove domain', 'حذف النطاق')}
        description={bi(locale, 'The site stops working and the domain settings are deleted. The files stay on disk. This cannot be undone.', 'يتوقف الموقع وتُحذف إعدادات النطاق، وتبقى الملفات على القرص. لا يمكن التراجع.')}
        targetLabel={deleteTarget?.name}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteDomain}
      />

      <ConfirmDialog
        open={Boolean(bulkDeleteRows)}
        onOpenChange={(open) => {
          if (!open) setBulkDeleteRows(null)
        }}
        title={bi(locale, 'Delete selected domains', 'حذف النطاقات المحددة')}
        description={bi(
          locale,
          `${formatNumber(bulkDeleteRows?.length ?? 0, locale)} domain(s) stop working and their settings are deleted. The files stay on disk. A domain that others depend on is refused. This cannot be undone.`,
          `تتوقف النطاقات المحددة (${formatNumber(bulkDeleteRows?.length ?? 0, locale)}) وتُحذف إعداداتها، وتبقى الملفات على القرص. يُرفض حذف نطاق تعتمد عليه نطاقات أخرى. لا يمكن التراجع.`,
        )}
        targetLabel={bulkDeleteRows?.map(r => r.name).join(', ')}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (bulkDeleteRows) {
            await runBulkAction('delete', bulkDeleteRows)
            setBulkDeleteRows(null)
          }
        }}
      />
    </div>
  )
}
