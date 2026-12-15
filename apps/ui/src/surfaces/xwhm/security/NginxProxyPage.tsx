import { useCallback, useEffect, useMemo, useState } from 'react'
import { Globe, Plus, RefreshCw, Trash2 } from 'lucide-react'
import {
  Bdi,
  Button,
  DataTable,
  Drawer,
  Field,
  Input,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableBulkAction,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { describeApiError, describeReconcile, useSecurityText } from './i18n.ts'
import { SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

interface ProxyAccountRow {
  readonly id: string
  readonly username: string
  readonly primaryDomain: string
  readonly rules: number | null
  readonly cache: {
    readonly state: 'default' | 'saved' | 'invalid'
    readonly revision: string
    readonly enabled: boolean | null
    readonly purgedAt: string | null
  }
}

interface ProxyDomainRow {
  readonly name: string
  readonly account: string
}

interface NginxProxyOverview {
  readonly accounts: readonly ProxyAccountRow[]
  readonly domains: readonly ProxyDomainRow[]
}

interface DomainRuleRow {
  readonly path: string
  readonly target: string
  readonly websocket: boolean
  readonly hostHeader: string
  readonly refusal: string | null
}

interface DomainProxyDetail {
  readonly domain: { readonly name: string; readonly account: string; readonly siteType: string }
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly limit: number
  readonly updatedAt: string | null
  readonly rules: readonly DomainRuleRow[]
}

export function NginxProxyPage(props: WorkspacePageProps) {
  const { locale, text, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'accounts' | 'domains'>('accounts')
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [overview, setOverview] = useState<NginxProxyOverview | null>(null)

  const [activeDomain, setActiveDomain] = useState<string | null>(null)
  const [domainLoading, setDomainLoading] = useState(false)
  const [domainDetail, setDomainDetail] = useState<DomainProxyDetail | null>(null)

  // Add rule form inside Drawer
  const [rulePath, setRulePath] = useState('/api')
  const [ruleTarget, setRuleTarget] = useState('http://127.0.0.1:8080')
  const [ruleWebsocket, setRuleWebsocket] = useState(true)
  const [ruleHostHeader, setRuleHostHeader] = useState(true)

  const loadOverview = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<NginxProxyOverview>('/api/server/nginx-proxy')
      setOverview(res)
    } catch (err) {
      setError(err)
      setOverview(null)
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    void loadOverview()
  }, [loadOverview])

  const openDomain = async (domainName: string) => {
    setActiveDomain(domainName)
    setDomainDetail(null)
    setDomainLoading(true)
    try {
      const res = await apiGet<DomainProxyDetail>(`/api/server/nginx-proxy/domains/${encodeURIComponent(domainName)}`)
      setDomainDetail(res)
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Failed to load domain proxy rules', 'تعذر تحميل قواعد الوكيل للنطاق'),
        description: describeApiError(err, locale).message,
      })
      setActiveDomain(null)
    } finally {
      setDomainLoading(false)
    }
  }

  const handleBulkCache = useCallback(
    async (op: 'purge' | 'enable' | 'disable', rows: readonly ProxyAccountRow[]) => {
      setSaving(true)
      try {
        const res = await apiPost<NginxProxyOverview & { changed: number; reconcile?: string | null }>(
          '/api/server/nginx-proxy/cache',
          {
            op,
            accounts: rows.map((r) => ({ username: r.username, expectedRevision: r.cache.revision })),
          },
        )
        setOverview({ accounts: res.accounts, domains: res.domains })
        const rec = res.reconcile ? describeReconcile(res.reconcile, locale) : null
        pushToast({
          tone: 'ok',
          title: text('Edge cache updated ({count} accounts)', 'تم تحديث ذاكرة الحافة ({count} حساب)', {
            count: formatNum(res.changed),
          }),
          description: rec?.label,
        })
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: text('Cache update failed', 'فشل تحديث ذاكرة التخزين المؤقت'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [locale, text, formatNum, pushToast],
  )

  const handleAddRule = async () => {
    if (!activeDomain || !domainDetail) return
    setSaving(true)
    try {
      const res = await apiPost<DomainProxyDetail & { reconcile?: string }>(
        `/api/server/nginx-proxy/domains/${encodeURIComponent(activeDomain)}`,
        {
          expectedRevision: domainDetail.revision,
          add: {
            path: rulePath.trim(),
            target: ruleTarget.trim(),
            websocket: ruleWebsocket,
            hostHeader: ruleHostHeader ? 'preserve' : 'upstream',
          },
        },
      )
      setDomainDetail(res)
      pushToast({
        tone: 'ok',
        title: text('Proxy rule added', 'تمت إضافة قاعدة الوكيل'),
        description: rulePath.trim(),
      })
      await loadOverview()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Rule refused', 'تم رفض القاعدة'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRemoveRule = async (pathToRemove: string) => {
    if (!activeDomain || !domainDetail) return
    setSaving(true)
    try {
      const res = await apiPost<DomainProxyDetail>(
        `/api/server/nginx-proxy/domains/${encodeURIComponent(activeDomain)}`,
        {
          expectedRevision: domainDetail.revision,
          remove: pathToRemove,
        },
      )
      setDomainDetail(res)
      pushToast({
        tone: 'ok',
        title: text('Proxy rule removed', 'تمت إزالة قاعدة الوكيل'),
        description: pathToRemove,
      })
      await loadOverview()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Remove failed', 'فشلت الإزالة'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const accountColumns = useMemo<DataTableColumn<ProxyAccountRow>[]>(
    () => [
      {
        id: 'username',
        header: text('Account', 'الحساب'),
        sortValue: (row) => row.username,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-mono font-semibold text-text">
              <Bdi>{row.username}</Bdi>
            </span>
            <span className="font-mono text-[12px] text-muted">
              <Bdi>{row.primaryDomain}</Bdi>
            </span>
          </div>
        ),
      },
      {
        id: 'rules',
        header: text('Proxy rules', 'قواعد الوكيل'),
        numeric: true,
        sortValue: (row) => row.rules ?? 0,
        mobileRole: 'secondary',
        cell: (row) => (row.rules !== null ? formatNum(row.rules) : '—'),
      },
      {
        id: 'cache',
        header: text('Response cache', 'ذاكرة الاستجابة'),
        sortValue: (row) => String(row.cache.enabled),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.cache.enabled === true ? 'ok' : row.cache.enabled === false ? 'neutral' : 'warn'}
            label={
              row.cache.enabled === true
                ? text('Enabled', 'مفعّل')
                : row.cache.enabled === false
                  ? text('Disabled', 'معطّل')
                  : text('Invalid', 'غير صالح')
            }
          />
        ),
      },
      {
        id: 'purged',
        header: text('Last purged', 'آخر إفراغ'),
        cell: (row) =>
          row.cache.purgedAt ? (
            <span className="text-[13px] text-text-2" data-ds-ts="true">
              <Bdi>{formatTs(row.cache.purgedAt)}</Bdi>
            </span>
          ) : (
            <span className="text-muted">—</span>
          ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end gap-2">
            <Button
              variant="secondary"
              size="sm"
              disabled={saving}
              onClick={() => void handleBulkCache('purge', [row])}
            >
              {text('Purge', 'إفراغ')}
            </Button>
            <Button
              variant="ghost"
              size="sm"
              onClick={() => void openDomain(row.primaryDomain)}
            >
              {text('Rules', 'القواعد')}
            </Button>
          </div>
        ),
      },
    ],
    [text, formatNum, formatTs, saving, handleBulkCache],
  )

  const bulkActions = useMemo<DataTableBulkAction<ProxyAccountRow>[]>(
    () => [
      {
        id: 'purge',
        label: text('Purge cache', 'إفراغ الذاكرة'),
        onAction: (rows) => void handleBulkCache('purge', rows),
      },
      {
        id: 'enable',
        label: text('Enable cache', 'تفعيل الذاكرة'),
        onAction: (rows) => void handleBulkCache('enable', rows),
      },
      {
        id: 'disable',
        label: text('Disable cache', 'تعطيل الذاكرة'),
        variant: 'danger',
        onAction: (rows) => void handleBulkCache('disable', rows),
      },
    ],
    [text, handleBulkCache],
  )

  const domainColumns = useMemo<DataTableColumn<ProxyDomainRow>[]>(
    () => [
      {
        id: 'name',
        header: text('Domain', 'النطاق'),
        sortValue: (row) => row.name,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.name}</Bdi>
          </span>
        ),
      },
      {
        id: 'account',
        header: text('Account', 'الحساب'),
        sortValue: (row) => row.account,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-text-2">
            <Bdi>{row.account}</Bdi>
          </span>
        ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<Globe className="size-3.5" aria-hidden="true" />}
              onClick={() => void openDomain(row.name)}
            >
              {text('Manage rules', 'إدارة القواعد')}
            </Button>
          </div>
        ),
      },
    ],
    [text],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadOverview()}
      primaryAction={{
        label: text('Refresh', 'تحديث'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadOverview(),
      }}
    >
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as 'accounts' | 'domains')}
        items={[
          {
            value: 'accounts',
            label: text('Accounts & edge cache ({count})', 'الحسابات وذاكرة الحافة ({count})', {
              count: formatNum(overview?.accounts.length ?? 0),
            }),
            content: (
              <DataTable
                rows={overview?.accounts ?? []}
                columns={accountColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.username}
                selectable
                bulkActions={bulkActions}
                searchPlaceholder={text('Search accounts...', 'ابحث في الحسابات...')}
                searchMatcher={(row, q) =>
                  row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)
                }
              />
            ),
          },
          {
            value: 'domains',
            label: text('Domain proxy rules ({count})', 'قواعد الوكيل للنطاقات ({count})', {
              count: formatNum(overview?.domains.length ?? 0),
            }),
            content: (
              <DataTable
                rows={overview?.domains ?? []}
                columns={domainColumns}
                getRowId={(row) => row.name}
                getRowLabel={(row) => row.name}
                searchPlaceholder={text('Search domains...', 'ابحث في النطاقات...')}
                searchMatcher={(row, q) =>
                  row.name.toLowerCase().includes(q) || row.account.toLowerCase().includes(q)
                }
              />
            ),
          },
        ]}
      />

      <Drawer
        open={Boolean(activeDomain)}
        onOpenChange={(open) => {
          if (!open) setActiveDomain(null)
        }}
        title={text('Reverse proxy rules', 'قواعد الوكيل العكسي')}
        description={activeDomain ?? undefined}
      >
        {domainLoading ? (
          <p className="m-0 text-[14px] text-muted">{text('Loading rules...', 'جارٍ تحميل القواعد...')}</p>
        ) : domainDetail ? (
          <div className="space-y-6">
            <div className="space-y-3">
              <div className="text-[14px] font-semibold text-text">
                {text('Configured routes ({count}/{limit})', 'المسارات المكونة ({count}/{limit})', {
                  count: formatNum(domainDetail.rules.length),
                  limit: formatNum(domainDetail.limit),
                })}
              </div>
              {domainDetail.rules.length === 0 ? (
                <p className="m-0 text-[13px] text-muted">
                  {text('No custom proxy routes for this domain yet.', 'لا توجد مسارات وكيل مخصصة لهذا النطاق بعد.')}
                </p>
              ) : (
                <div className="space-y-2">
                  {domainDetail.rules.map((rule) => (
                    <div
                      key={rule.path}
                      className="flex items-center justify-between gap-3 rounded-control border border-line bg-subtle px-3 py-2"
                    >
                      <div className="min-w-0 flex-1">
                        <div className="font-mono text-[13px] font-semibold text-text">
                          <Bdi>{rule.path}</Bdi>
                        </div>
                        <div className="font-mono text-[12px] text-muted truncate">
                          <Bdi>{rule.target}</Bdi>
                        </div>
                      </div>
                      <Button
                        variant="ghost"
                        size="sm"
                        aria-label={text('Remove rule', 'إزالة القاعدة')}
                        disabled={saving}
                        onClick={() => void handleRemoveRule(rule.path)}
                      >
                        <Trash2 className="size-4 text-bad" aria-hidden="true" />
                      </Button>
                    </div>
                  ))}
                </div>
              )}
            </div>

            <div className="border-t border-line pt-4 ds-form">
              <div className="text-[14px] font-semibold text-text">{text('Add proxy rule', 'إضافة قاعدة وكيل')}</div>
              <Field label={text('Location path', 'مسار الموقع')}>
                {({ id }) => (
                  <Input
                    id={id}
                    value={rulePath}
                    onChange={(e) => setRulePath(e.target.value)}
                    placeholder="/api"
                    technicalLtr
                  />
                )}
              </Field>
              <Field label={text('Upstream target URL', 'عنوان الوجهة الخلفية')}>
                {({ id }) => (
                  <Input
                    id={id}
                    value={ruleTarget}
                    onChange={(e) => setRuleTarget(e.target.value)}
                    placeholder="http://127.0.0.1:8080"
                    technicalLtr
                  />
                )}
              </Field>
              <Switch
                checked={ruleWebsocket}
                onCheckedChange={setRuleWebsocket}
                label={text('Proxy WebSocket upgrades', 'تمرير ترقيات WebSocket')}
              />
              <Switch
                checked={ruleHostHeader}
                onCheckedChange={setRuleHostHeader}
                label={text('Preserve Host header', 'الاحتفاظ بترويسة Host')}
              />
              <Button
                variant="primary"
                leadingIcon={<Plus className="size-4" aria-hidden="true" />}
                loading={saving}
                onClick={() => void handleAddRule()}
              >
                {text('Add rule', 'إضافة قاعدة')}
              </Button>
            </div>
          </div>
        ) : null}
      </Drawer>
    </SecurityPageShell>
  )
}
