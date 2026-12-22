import { useCallback, useMemo, useState } from 'react'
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
  useForm,
  useToast,
  type DataTableBulkAction,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { runOnAll } from './bulk.ts'
import { describeApiError, describeReconcile, useSecurityText } from './i18n.ts'
import { SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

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

/** The most accounts one request may change. */
const CACHE_LIMIT = 100

export function NginxProxyPage(props: WorkspacePageProps) {
  const { locale, t, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'accounts' | 'domains'>('accounts')
  const [saving, setSaving] = useState(false)
  const { data: overview, loading, error, reload: loadOverview } = useLiveResource((signal) =>
    apiGet<NginxProxyOverview>('/api/server/nginx-proxy', { signal }),
  )

  const [activeDomain, setActiveDomain] = useState<string | null>(null)
  const [domainLoading, setDomainLoading] = useState(false)
  const [domainDetail, setDomainDetail] = useState<DomainProxyDetail | null>(null)

  // Add rule form inside Drawer
  const [rulePath, setRulePath] = useState('/api')
  const [ruleTarget, setRuleTarget] = useState('http://127.0.0.1:8080')
  const [ruleWebsocket, setRuleWebsocket] = useState(true)
  const [ruleHostHeader, setRuleHostHeader] = useState(true)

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
        title: t('xwhmSecurity.nginxProxy.failedLoadDomainProxyRules'),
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
        const outcome = await runOnAll(
          rows,
          CACHE_LIMIT,
          batch => apiPost<NginxProxyOverview & { changed: number; reconcile?: string | null }>('/api/server/nginx-proxy/cache', {
            op,
            accounts: batch.map((r) => ({ username: r.username, expectedRevision: r.cache.revision })),
          }),
          (row) => row.username,
          (replies) => {
            const reconcile = replies.at(-1)?.reconcile
            return {
              tone: 'ok',
              title: t('xwhmSecurity.nginxProxy.edgeCacheUpdatedCountAccounts', {
                count: formatNum(replies.reduce((sum, reply) => sum + reply.changed, 0)),
              }),
              description: reconcile ? describeReconcile(reconcile, locale).label : undefined,
            }
          },
          t('xwhmSecurity.nginxProxy.cacheUpdateFailed'),
          locale,
        )
        await loadOverview()
        pushToast(outcome)
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: t('xwhmSecurity.nginxProxy.cacheUpdateFailed'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [locale, t, formatNum, pushToast, loadOverview],
  )

  const ruleForm = useForm()
  const handleAddRule = async () => {
    if (!activeDomain || !domainDetail || !ruleForm.check()) return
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
            hostHeader: ruleHostHeader ? 'client' : 'upstream',
          },
        },
      )
      setDomainDetail(res)
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.nginxProxy.proxyRuleAdded'),
        description: rulePath.trim(),
      })
      await loadOverview()
    } catch (err) {
      if (ruleForm.refuse(err)) return
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.ruleRefused'),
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
        title: t('xwhmSecurity.nginxProxy.proxyRuleRemoved'),
        description: pathToRemove,
      })
      await loadOverview()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.removeFailed'),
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
        header: t('xwhmSecurity.common.account'),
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
        header: t('xwhmSecurity.nginxProxy.proxyRules'),
        numeric: true,
        sortValue: (row) => row.rules ?? 0,
        mobileRole: 'secondary',
        cell: (row) => (row.rules !== null ? formatNum(row.rules) : '—'),
      },
      {
        id: 'cache',
        header: t('xwhmSecurity.nginxProxy.responseCache'),
        sortValue: (row) => String(row.cache.enabled),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.cache.enabled === true ? 'ok' : row.cache.enabled === false ? 'neutral' : 'warn'}
            label={
              row.cache.enabled === true
                ? t('common.enabled')
                : row.cache.enabled === false
                  ? t('common.disabled')
                  : t('xwhmSecurity.nginxProxy.invalid')
            }
          />
        ),
      },
      {
        id: 'purged',
        header: t('xwhmSecurity.nginxProxy.lastPurged'),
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
        header: t('xwhmSecurity.common.actions'),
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
              {t('xwhmSecurity.nginxProxy.purge')}
            </Button>
            <Button
              variant="ghost"
              size="sm"
              onClick={() => void openDomain(row.primaryDomain)}
            >
              {t('xwhmSecurity.nginxProxy.rules')}
            </Button>
          </div>
        ),
      },
    ],
    [t, formatNum, formatTs, saving, handleBulkCache],
  )

  const bulkActions = useMemo<DataTableBulkAction<ProxyAccountRow>[]>(
    () => [
      {
        id: 'purge',
        label: t('xwhmSecurity.nginxProxy.purgeCache'),
        onAction: (rows) => void handleBulkCache('purge', rows),
      },
      {
        id: 'enable',
        label: t('xwhmSecurity.nginxProxy.enableCache'),
        onAction: (rows) => void handleBulkCache('enable', rows),
      },
      {
        id: 'disable',
        label: t('xwhmSecurity.nginxProxy.disableCache'),
        variant: 'danger',
        onAction: (rows) => void handleBulkCache('disable', rows),
      },
    ],
    [t, handleBulkCache],
  )

  const domainColumns = useMemo<DataTableColumn<ProxyDomainRow>[]>(
    () => [
      {
        id: 'name',
        header: t('xwhmSecurity.common.domain'),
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
        header: t('xwhmSecurity.common.account'),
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
        header: t('xwhmSecurity.common.actions'),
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
              {t('xwhmSecurity.nginxProxy.manageRules')}
            </Button>
          </div>
        ),
      },
    ],
    [t],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadOverview()}
      primaryAction={{
        label: t('common.refresh'),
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
            label: t('xwhmSecurity.nginxProxy.accountsEdgeCacheCount', {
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
                searchPlaceholder={t('xwhmSecurity.nginxProxy.searchAccounts')}
                searchMatcher={(row, q) =>
                  row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)
                }
              />
            ),
          },
          {
            value: 'domains',
            label: t('xwhmSecurity.nginxProxy.domainProxyRulesCount', {
              count: formatNum(overview?.domains.length ?? 0),
            }),
            content: (
              <DataTable
                rows={overview?.domains ?? []}
                columns={domainColumns}
                getRowId={(row) => row.name}
                getRowLabel={(row) => row.name}
                searchPlaceholder={t('xwhmSecurity.common.searchDomains')}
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
        form={ruleForm}
        onOpenChange={(open) => {
          if (!open) setActiveDomain(null)
        }}
        title={t('xwhmSecurity.nginxProxy.reverseProxyRules')}
        description={activeDomain ?? undefined}
      >
        {domainLoading ? (
          <p className="text-[14px] text-muted">{t('xwhmSecurity.nginxProxy.loadingRules')}</p>
        ) : domainDetail ? (
          <div className="space-y-6">
            <div className="space-y-3">
              <div className="text-[14px] font-semibold text-text">
                {t('xwhmSecurity.nginxProxy.configuredRoutesCountLimit', {
                  count: formatNum(domainDetail.rules.length),
                  limit: formatNum(domainDetail.limit),
                })}
              </div>
              {domainDetail.rules.length === 0 ? (
                <p className="text-[13px] text-muted">
                  {t('xwhmSecurity.nginxProxy.noCustomProxyRoutesDomain')}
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
                        aria-label={t('xwhmSecurity.common.removeRule')}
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
              <div className="text-[14px] font-semibold text-text">{t('xwhmSecurity.nginxProxy.addProxyRule')}</div>
              <Field
                label={t('xwhmSecurity.nginxProxy.locationPath')}
                name="path"
                required
                problem={rulePath.trim().startsWith('/') ? null : t('xwhmSecurity.nginxProxy.pathStartsSlash')}
              >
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
              <Field
                label={t('xwhmSecurity.nginxProxy.upstreamTargetUrl')}
                name="target"
                required
                problem={/^https?:\/\/[^\s/]/i.test(ruleTarget.trim()) ? null : t('forms.url')}
              >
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
                label={t('xwhmSecurity.nginxProxy.proxyWebsocketUpgrades')}
              />
              <Switch
                checked={ruleHostHeader}
                onCheckedChange={setRuleHostHeader}
                label={t('xwhmSecurity.nginxProxy.preserveHostHeader')}
              />
              <Button
                variant="primary"
                leadingIcon={<Plus className="size-4" aria-hidden="true" />}
                loading={saving}
                onClick={() => void handleAddRule()}
              >
                {t('xwhmSecurity.common.addRule')}
              </Button>
            </div>
          </div>
        ) : null}
      </Drawer>
    </SecurityPageShell>
  )
}
