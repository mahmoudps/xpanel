import { useCallback, useMemo, useState } from 'react'
import { RefreshCw, Save, Search, ShieldOff } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  CutNotice,
  DataTable,
  Dialog,
  Field,
  Input,
  LiveFormNotice,
  RunningBadge,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, describeReconcile, useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import { autobanState, type AutobanEnforcement, type WorkspacePageProps } from './types.ts'
import './messages.ts'

interface SshAutobanEntry {
  readonly address: string
  readonly since: string | null
  readonly until: string | null
  readonly reason: string
  readonly jail: string
}

interface SshAutobanResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly enforcement: AutobanEnforcement
  readonly policy: {
    readonly enabled: boolean
    readonly failures: number
    readonly windowMin: number
    readonly banMin: number
    /** Refused mail sign-ins count too. */
    readonly mailSignIns?: boolean
  } | null
  readonly revision: string
  readonly banned: readonly SshAutobanEntry[]
  readonly source: 'agent' | 'state' | 'not_connected'
}

interface Fail2banJailView {
  readonly name: string
  readonly state: 'read' | 'unavailable'
  readonly currentlyFailed: number | null
  readonly totalFailed: number | null
  readonly currentlyBanned: number | null
  readonly totalBanned: number | null
  readonly banned: readonly string[]
  readonly truncated: boolean
}

interface IntrusionRead {
  readonly state: 'read' | 'not_installed' | 'unavailable'
  readonly observedAt: string
  readonly jails: readonly Fail2banJailView[]
  readonly unsupportedJails: number
  readonly jailsTruncated: boolean
}

export function IntrusionDetectionPage(props: WorkspacePageProps) {
  const { locale, t, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'banned' | 'jails' | 'policy'>('banned')
  const [saving, setSaving] = useState(false)

  const { data, loading, error, stale, reload: loadData } = useLiveResource(
    async (signal) => {
      const [abRes, f2bRes] = await Promise.allSettled([
        apiGet<SshAutobanResponse>('/api/server/sec/ssh-autoban', { signal }),
        apiGet<IntrusionRead>('/api/server/security-tools/intrusion', { signal }),
      ])
      if (abRes.status === 'rejected' && f2bRes.status === 'rejected') throw abRes.reason
      return {
        autoban: abRes.status === 'fulfilled' ? abRes.value : null,
        intrusion: f2bRes.status === 'fulfilled' ? f2bRes.value : null,
      }
    },
    { topics: ['state', 'job', 'host:ssh'] },
  )
  const autoban = data?.autoban ?? null
  const intrusion = stale ? null : data?.intrusion ?? null
  const absent = intrusion?.state === 'not_installed'
  const canUnbanSshd = intrusion?.state === 'read' && intrusion.jails.some(j => j.name === 'sshd' && j.state === 'read')
  const complete = Boolean(!stale && autoban && (absent || (
    intrusion?.state === 'read' && !intrusion.jailsTruncated && !intrusion.unsupportedJails &&
    intrusion.jails.every(j => j.state === 'read' && !j.truncated)
  )))
  const fail2banState = absent
    ? t('xwhmSecurity.intrusionDetection.fail2banNotInstalled')
    : t('xwhmSecurity.intrusionDetection.fail2banStatusUnavailable')

  // Policy form
  const savedPolicy = useMemo(
    () =>
      autoban
        ? {
            enabled: autoban.policy?.enabled ?? false,
            failures: autoban.policy ? String(autoban.policy.failures) : '5',
            windowMin: autoban.policy ? String(autoban.policy.windowMin) : '10',
            banMin: autoban.policy ? String(autoban.policy.banMin) : '60',
            mailSignIns: autoban.policy?.mailSignIns ?? false,
            revision: autoban.revision,
          }
        : null,
    [autoban],
  )
  const policyForm = useLiveForm(savedPolicy, {
    enabled: false,
    failures: '5',
    windowMin: '10',
    banMin: '60',
    mailSignIns: false,
    revision: '',
  })
  const { enabled, failures, windowMin, banMin, mailSignIns } = policyForm.values
  const setEnabled = (value: boolean) => policyForm.set('enabled', value)
  const setFailures = (value: string) => policyForm.set('failures', value)
  const setWindowMin = (value: string) => policyForm.set('windowMin', value)
  const setBanMin = (value: string) => policyForm.set('banMin', value)

  // Address check / quick unban dialog
  const [lookupOpen, setLookupOpen] = useState(false)
  const [lookupIp, setLookupIp] = useState('')

  const handleSavePolicy = async () => {
    if (!autoban) return
    setSaving(true)
    try {
      const res = await apiPut<SshAutobanResponse & { reconcile?: string }>(
        '/api/server/sec/ssh-autoban',
        {
          expectedRevision: policyForm.values.revision,
          policy: {
            enabled,
            failures: Number(failures),
            windowMin: Number(windowMin),
            banMin: Number(banMin),
            mailSignIns,
          },
        },
      )
      policyForm.markSaved()
      const rec = describeReconcile(res.reconcile ?? 'requested', locale)
      pushToast({
        tone: rec.tone === 'bad' ? 'warn' : 'ok',
        title: t('xwhmSecurity.intrusionDetection.sshAutobanPolicySaved'),
        description: rec.label,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.saveFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleUnban = useCallback(
    async (address: string, jail: string) => {
      setSaving(true)
      try {
        const result = await apiPost<{ ok: boolean }>('/api/server/sec/ssh-autoban/unban', { address, jail })
        pushToast({
          tone: result.ok ? 'ok' : 'warn',
          title: result.ok ? t('xwhmSecurity.intrusionDetection.addressUnbanned') : t('xwhmSecurity.intrusionDetection.unbanNotConfirmed'),
          description: address,
        })
        await loadData()
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: t('xwhmSecurity.intrusionDetection.unbanFailed'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [locale, t, pushToast, loadData],
  )

  const bannedRows = useMemo<SshAutobanEntry[]>(() => {
    const map = new Map<string, SshAutobanEntry>()
    for (const b of autoban?.banned ?? []) {
      if (b.jail !== 'xpanel' && intrusion?.state !== 'read') continue
      map.set(`${b.jail}:${b.address}`, b)
    }
    for (const jail of intrusion?.jails ?? []) {
      for (const addr of jail.banned) {
        const key = `${jail.name}:${addr}`
        if (!map.has(key)) {
          map.set(key, {
            address: addr,
            since: null,
            until: null,
            reason: jail.name,
            jail: jail.name,
          })
        }
      }
    }
    return [...map.values()]
  }, [autoban, intrusion])

  const lookupMatches = useMemo(() => {
    const needle = lookupIp.trim()
    if (!needle) return []
    return bannedRows.filter((r) => r.address === needle)
  }, [bannedRows, lookupIp])

  const bannedColumns = useMemo<DataTableColumn<SshAutobanEntry>[]>(
    () => [
      {
        id: 'address',
        header: t('xwhmSecurity.common.blockedIpAddress'),
        sortValue: (row) => row.address,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.address}</Bdi>
          </span>
        ),
      },
      {
        id: 'jail',
        header: t('xwhmSecurity.intrusionDetection.jailSource'),
        sortValue: (row) => row.jail,
        mobileRole: 'secondary',
        cell: (row) => <StatusBadge tone="info" label={row.jail} />,
      },
      {
        id: 'until',
        header: t('xwhmSecurity.intrusionDetection.expires'),
        sortValue: (row) => row.until ?? '',
        mobileRole: 'metric',
        cell: (row) =>
          row.until ? (
            <span className="text-[13px] text-text-2" data-ds-ts="true">
              <Bdi>{formatTs(row.until)}</Bdi>
            </span>
          ) : (
            <span className="text-muted">—</span>
          ),
      },
    ],
    [t, formatTs],
  )

  const bannedActions: readonly RowAction<SshAutobanEntry>[] = [
    {
      id: 'unban',
      action: (row) => (
        <Button
          variant="secondary"
          size="sm"
          disabled={saving || stale}
          leadingIcon={<ShieldOff className="size-3.5" aria-hidden="true" />}
          onClick={() => void handleUnban(row.address, row.jail)}
        >
          {t('xwhmSecurity.common.unban')}
        </Button>
      ),
    },
  ]

  const jailColumns = useMemo<DataTableColumn<Fail2banJailView>[]>(
    () => [
      {
        id: 'name',
        header: t('xwhmSecurity.intrusionDetection.fail2banJail'),
        sortValue: (row) => row.name,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.name}</Bdi>
          </span>
        ),
      },
      {
        id: 'failed',
        header: t('xwhmSecurity.intrusionDetection.failuresCurrentTotal'),
        numeric: true,
        sortValue: (row) => row.currentlyFailed ?? 0,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="tabular-nums text-text-2">
            {row.currentlyFailed !== null
              ? `${formatNum(row.currentlyFailed)} / ${row.totalFailed === null ? '—' : formatNum(row.totalFailed)}`
              : '—'}
          </span>
        ),
      },
      {
        id: 'banned',
        header: t('xwhmSecurity.intrusionDetection.bannedCurrentTotal'),
        numeric: true,
        sortValue: (row) => row.currentlyBanned ?? 0,
        mobileRole: 'metric',
        cell: (row) => (
          <span className="tabular-nums font-semibold text-text">
            {row.currentlyBanned !== null
              ? `${formatNum(row.currentlyBanned)} / ${row.totalBanned === null ? '—' : formatNum(row.totalBanned)}`
              : '—'}
          </span>
        ),
      },
      {
        id: 'state',
        header: t('common.status'),
        sortValue: (row) => row.state,
        cell: (row) => {
          const tone: StatusTone = row.state === 'read' ? 'ok' : 'warn'
          return <StatusBadge tone={tone} label={row.state === 'read' ? t('common.active') : t('common.unavailable')} />
        },
      },
    ],
    [t, formatNum],
  )

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        !stale && autoban?.policy ? (
          <RunningBadge
            state={autobanState[autoban.enforcement]}
            running={t('xwhmSecurity.intrusionDetection.sshAutobanEnabled')}
            off={t('xwhmSecurity.intrusionDetection.sshAutobanDisabled')}
          />
        ) : <StatusBadge tone="neutral" label={loading ? t('xwhmSecurity.intrusionDetection.checkingSshPolicy') : t('xwhmSecurity.intrusionDetection.sshPolicyUnavailable')} />
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: t('xwhmSecurity.intrusionDetection.checkAddress'),
        icon: <Search className="size-4" aria-hidden="true" />,
        onClick: () => setLookupOpen(true),
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as 'banned' | 'jails' | 'policy')}
        items={[
          {
            value: 'banned',
            label: complete ? t('xwhmSecurity.intrusionDetection.bannedAddressesCount', {
              count: formatNum(bannedRows.length),
            }) : t('xwhmSecurity.intrusionDetection.bannedAddresses'),
            content: (
              <DataTable
                rows={bannedRows}
                columns={bannedColumns}
                rowActions={bannedActions}
                getRowId={(row) => `${row.jail}-${row.address}`}
                toolbarExtra={!complete && bannedRows.length > 0 && (
                  <StatusBadge tone="warn" label={t('xwhmSecurity.intrusionDetection.banListIncomplete')} />
                )}
                getRowLabel={(row) => row.address}
                searchPlaceholder={t('xwhmSecurity.intrusionDetection.searchBannedIpsJails')}
                searchMatcher={(row, q) =>
                  row.address.toLowerCase().includes(q) || row.jail.toLowerCase().includes(q)
                }
                emptyTitle={complete ? t('xwhmSecurity.intrusionDetection.noAddressesCurrentlyBanned') : t('xwhmSecurity.intrusionDetection.banListIncomplete')}
                emptyDescription={complete
                  ? t('xwhmSecurity.intrusionDetection.listShowsAddressesBlockedAvailable')
                  : t('xwhmSecurity.intrusionDetection.refreshCheckAvailableSourcesAgain')}
              />
            ),
          },
          {
            value: 'jails',
            label: intrusion?.state === 'read'
              ? t('xwhmSecurity.intrusionDetection.fail2banJailsCount', {
                  count: formatNum(intrusion.jails.length),
                })
              : fail2banState,
            content:
              intrusion && intrusion.state === 'read' ? (
                <DataTable
                  rows={intrusion.jails}
                  columns={jailColumns}
                  getRowId={(row) => row.name}
                  toolbarExtra={intrusion.jailsTruncated && <CutNotice shown={intrusion.jails.length} />}
                  getRowLabel={(row) => row.name}
                  searchPlaceholder={t('xwhmSecurity.intrusionDetection.searchJails')}
                  searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
                />
              ) : (
                <HostNoticeCard
                  title={fail2banState}
                  message={absent
                    ? t('xwhmSecurity.intrusionDetection.panelManagesSshAutobanSeparately')
                    : t('xwhmSecurity.intrusionDetection.refreshCheckServiceJailsAgain')}
                  onRefresh={() => void loadData()}
                />
              ),
          },
          {
            value: 'policy',
            label: t('xwhmSecurity.intrusionDetection.sshAutobanPolicy'),
            content: (
              <Card>
                <CardHeader
                  title={t('xwhmSecurity.intrusionDetection.sshBruteforceAutoban')}
                  subtitle={t('xwhmSecurity.intrusionDetection.automaticallyBlockAddressesExceedingFailed')}
                />
                <CardBody>
                  <LiveFormNotice form={policyForm} className="mb-4" />
                  <div className="grid items-end gap-4 sm:grid-cols-2 @min-[50rem]/page:grid-cols-4">
                    <Switch
                      checked={enabled}
                      onCheckedChange={setEnabled}
                      label={t('xwhmSecurity.intrusionDetection.enableSshAutoban')}
                    />
                    <Field label={t('xwhmSecurity.intrusionDetection.failureThreshold')}>
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          min={1}
                          max={500}
                          value={failures}
                          onChange={(e) => setFailures(e.target.value)}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <Field label={t('xwhmSecurity.intrusionDetection.detectionWindowMin')}>
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          min={1}
                          max={1440}
                          value={windowMin}
                          onChange={(e) => setWindowMin(e.target.value)}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <Field label={t('xwhmSecurity.intrusionDetection.banDurationMin')}>
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          min={1}
                          max={10080}
                          value={banMin}
                          onChange={(e) => setBanMin(e.target.value)}
                          technicalLtr
                        />
                      )}
                    </Field>
                  </div>
                  <div className="mt-4">
                    <Switch
                      checked={mailSignIns}
                      disabled={!enabled}
                      onCheckedChange={(value) => policyForm.set('mailSignIns', value)}
                      label={t('xwhmSecurity.intrusionDetection.countRefusedMailSignIns')}
                      description={t('xwhmSecurity.intrusionDetection.countRefusedMailSignInsHelp')}
                    />
                  </div>
                </CardBody>
                <CardFooter>
                  <Button
                    variant="primary"
                    leadingIcon={<Save className="size-4" aria-hidden="true" />}
                    loading={saving}
                    onClick={() => void handleSavePolicy()}
                  >
                    {t('xwhmSecurity.common.savePolicy')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
        ]}
      />

      <Dialog
        open={lookupOpen}
        onOpenChange={setLookupOpen}
        title={t('xwhmSecurity.intrusionDetection.checkIpAddress')}
        description={t('xwhmSecurity.intrusionDetection.checkAddressAgainstAvailableBan')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setLookupOpen(false)}>
              {t('common.close')}
            </Button>
            {lookupIp.trim() && canUnbanSshd && (
              <Button
                variant="primary"
                loading={saving}
                onClick={() => void handleUnban(lookupIp.trim(), 'sshd')}
              >
                {t('xwhmSecurity.intrusionDetection.unbanAddress')}
              </Button>
            )}
          </>
        }
      >
        <div className="ds-form">
          <Field label={t('xwhmSecurity.intrusionDetection.ipv4Ipv6Address')}>
            {({ id }) => (
              <Input
                id={id}
                value={lookupIp}
                onChange={(e) => setLookupIp(e.target.value)}
                placeholder="203.0.113.10"
                technicalLtr
                autoFocus
              />
            )}
          </Field>
          {lookupIp.trim() && (
            <div className="rounded-control border border-line bg-subtle p-3 text-[13px]">
              {lookupMatches.length > 0 ? (
                <div className="space-y-1">
                  <div className="font-semibold text-bad">
                    {t('xwhmSecurity.intrusionDetection.blockedCountActiveEntries', {
                      count: formatNum(lookupMatches.length),
                    })}
                  </div>
                  {lookupMatches.map((m) => (
                    <div key={`${m.jail}-${m.address}`} className="font-mono text-text-2">
                      <Bdi>{`${m.address} (${m.jail})`}</Bdi>
                    </div>
                  ))}
                </div>
              ) : (
                <span className={complete ? 'text-ok' : 'text-warn'}>
                  {complete
                    ? t('xwhmSecurity.intrusionDetection.addressAbsentCurrentBanLists')
                    : t('xwhmSecurity.intrusionDetection.availableListsShowNoMatch')}
                </span>
              )}
            </div>
          )}
        </div>
      </Dialog>
    </SecurityPageShell>
  )
}
