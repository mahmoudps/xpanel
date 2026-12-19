import { useCallback, useMemo, useState } from 'react'
import { RefreshCw, Save, Search, ShieldOff } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  Dialog,
  Field,
  Input,
  LiveFormNotice,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, describeReconcile, useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

interface SshAutobanEntry {
  readonly address: string
  readonly since: string | null
  readonly until: string | null
  readonly reason: string
  readonly jail: string
}

interface SshAutobanResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly policy: {
    readonly enabled: boolean
    readonly failures: number
    readonly windowMin: number
    readonly banMin: number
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
  const { locale, text, formatTs, formatNum } = useSecurityText()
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
    ? text('Fail2ban not installed', 'لم يُثبّت Fail2ban')
    : text('Fail2ban status unavailable', 'تعذّر التحقق من حالة Fail2ban')

  // Policy form
  const savedPolicy = useMemo(
    () =>
      autoban
        ? {
            enabled: autoban.policy?.enabled ?? false,
            failures: autoban.policy ? String(autoban.policy.failures) : '5',
            windowMin: autoban.policy ? String(autoban.policy.windowMin) : '10',
            banMin: autoban.policy ? String(autoban.policy.banMin) : '60',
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
    revision: '',
  })
  const { enabled, failures, windowMin, banMin } = policyForm.values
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
          },
        },
      )
      policyForm.markSaved()
      const rec = describeReconcile(res.reconcile ?? 'requested', locale)
      pushToast({
        tone: rec.tone === 'bad' ? 'warn' : 'ok',
        title: text('SSH auto-ban policy saved', 'تم حفظ سياسة الحظر التلقائي لـ SSH'),
        description: rec.label,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Save failed', 'فشل الحفظ'),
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
          title: result.ok ? text('Address unbanned', 'تم رفع الحظر عن العنوان') : text('Unban not confirmed', 'تعذّر تأكيد رفع الحظر'),
          description: address,
        })
        await loadData()
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: text('Unban failed', 'فشل رفع الحظر'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [locale, text, pushToast, loadData],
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
        header: text('Blocked IP address', 'عنوان IP المحظور'),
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
        header: text('Jail / source', 'السجن / المصدر'),
        sortValue: (row) => row.jail,
        mobileRole: 'secondary',
        cell: (row) => <StatusBadge tone="info" label={row.jail} />,
      },
      {
        id: 'until',
        header: text('Expires', 'ينتهي في'),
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
              disabled={saving || stale}
              leadingIcon={<ShieldOff className="size-3.5" aria-hidden="true" />}
              onClick={() => void handleUnban(row.address, row.jail)}
            >
              {text('Unban', 'إلغاء الحظر')}
            </Button>
          </div>
        ),
      },
    ],
    [text, formatTs, saving, stale, handleUnban],
  )

  const jailColumns = useMemo<DataTableColumn<Fail2banJailView>[]>(
    () => [
      {
        id: 'name',
        header: text('Fail2ban jail', 'سجن Fail2ban'),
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
        header: text('Failures (current / total)', 'المحاولات الفاشلة (حالي / إجمالي)'),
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
        header: text('Banned (current / total)', 'المحظورون (حالي / إجمالي)'),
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
        header: text('Status', 'الحالة'),
        sortValue: (row) => row.state,
        cell: (row) => {
          const tone: StatusTone = row.state === 'read' ? 'ok' : 'warn'
          return <StatusBadge tone={tone} label={row.state === 'read' ? text('Active', 'نشط') : text('Unavailable', 'غير متاح')} />
        },
      },
    ],
    [text, formatNum],
  )

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        !stale && autoban?.policy ? (
          <StatusBadge
            tone={autoban.policy.enabled ? 'ok' : 'warn'}
            label={
              autoban.policy.enabled
                ? text('SSH auto-ban enabled', 'الحظر التلقائي لاتصالات SSH مفعّل')
                : text('SSH auto-ban disabled', 'الحظر التلقائي لاتصالات SSH معطّل')
            }
          />
        ) : <StatusBadge tone="neutral" label={loading ? text('Checking SSH policy', 'جارٍ التحقق من سياسة SSH') : text('SSH policy unavailable', 'تعذّر التحقق من سياسة SSH')} />
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Check an address', 'فحص عنوان IP'),
        icon: <Search className="size-4" aria-hidden="true" />,
        onClick: () => setLookupOpen(true),
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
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
            label: complete ? text('Banned addresses ({count})', 'العناوين المحظورة ({count})', {
              count: formatNum(bannedRows.length),
            }) : text('Banned addresses', 'العناوين المحظورة'),
            content: (
              <DataTable
                rows={bannedRows}
                columns={bannedColumns}
                getRowId={(row) => `${row.jail}-${row.address}`}
                getRowLabel={(row) => row.address}
                searchPlaceholder={text('Search banned IPs or jails...', 'ابحث بالعناوين أو السجون...')}
                searchMatcher={(row, q) =>
                  row.address.toLowerCase().includes(q) || row.jail.toLowerCase().includes(q)
                }
                emptyTitle={complete ? text('No addresses currently banned', 'لا توجد عناوين محظورة حاليًا') : text('Ban list incomplete', 'قائمة الحظر غير مكتملة')}
                emptyDescription={complete
                  ? text('This list shows addresses blocked by the available services.', 'تعرض هذه القائمة العناوين التي حظرتها الخدمات المتاحة.')
                  : text('Refresh to check the available sources again.', 'حدّث الصفحة للتحقق من مصادر الحظر المتاحة.')}
              />
            ),
          },
          {
            value: 'jails',
            label: intrusion?.state === 'read'
              ? text('Fail2ban jails ({count})', 'قواعد حظر Fail2ban ({count})', {
                  count: formatNum(intrusion.jails.length),
                })
              : fail2banState,
            content:
              intrusion && intrusion.state === 'read' ? (
                <DataTable
                  rows={intrusion.jails}
                  columns={jailColumns}
                  getRowId={(row) => row.name}
                  getRowLabel={(row) => row.name}
                  searchPlaceholder={text('Search jails...', 'ابحث في السجون...')}
                  searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
                />
              ) : (
                <HostNoticeCard
                  title={fail2banState}
                  message={absent
                    ? text('The panel manages SSH auto-ban separately.', 'تدير اللوحة الحظر التلقائي لاتصالات SSH بشكل مستقل.')
                    : text('Refresh to check the service and its jails again.', 'حدّث الصفحة للتحقق من الخدمة وقواعد الحظر.')}
                  onRefresh={() => void loadData()}
                />
              ),
          },
          {
            value: 'policy',
            label: text('SSH auto-ban policy', 'سياسة الحظر التلقائي لـ SSH'),
            content: (
              <Card>
                <CardHeader
                  title={text('SSH brute-force auto-ban', 'الحظر التلقائي لمحاولات SSH الفاشلة')}
                  subtitle={text(
                    'Automatically block addresses exceeding failed SSH authentication thresholds.',
                    'حظر العناوين التي تتجاوز حد محاولات الدخول الفاشلة عبر SSH تلقائيًا.',
                  )}
                />
                <CardBody>
                  <div className="ds-form max-w-xl">
                    <LiveFormNotice form={policyForm} />
                    <Switch
                      checked={enabled}
                      onCheckedChange={setEnabled}
                      label={text('Enable SSH auto-ban', 'تفعيل الحظر التلقائي لـ SSH')}
                    />
                    <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                      <Field label={text('Failure threshold', 'حد المحاولات الفاشلة')}>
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
                      <Field label={text('Detection window (min)', 'نافذة الرصد (دقيقة)')}>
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
                      <Field label={text('Ban duration (min)', 'مدة الحظر (دقيقة)')}>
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
                  </div>
                </CardBody>
                <CardFooter>
                  <Button
                    variant="primary"
                    leadingIcon={<Save className="size-4" aria-hidden="true" />}
                    loading={saving}
                    onClick={() => void handleSavePolicy()}
                  >
                    {text('Save policy', 'حفظ السياسة')}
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
        title={text('Check an IP address', 'فحص عنوان IP')}
        description={text(
          'Check the address against the available ban lists.',
          'تحقّق من العنوان في قوائم الحظر المتاحة.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setLookupOpen(false)}>
              {text('Close', 'إغلاق')}
            </Button>
            {lookupIp.trim() && canUnbanSshd && (
              <Button
                variant="primary"
                loading={saving}
                onClick={() => void handleUnban(lookupIp.trim(), 'sshd')}
              >
                {text('Unban address', 'إلغاء حظر العنوان')}
              </Button>
            )}
          </>
        }
      >
        <div className="ds-form">
          <Field label={text('IPv4 or IPv6 address', 'عنوان IPv4 أو IPv6')}>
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
                    {text('Blocked in {count} active entries:', 'محظور في {count} سجل نشط:', {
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
                    ? text('This address is absent from the current ban lists.', 'هذا العنوان غير مدرج في قوائم الحظر الحالية.')
                    : text('The available lists show no match. Some sources could not be checked.', 'لم يظهر العنوان في القوائم المتاحة. تعذّر التحقق من بعض المصادر.')}
                </span>
              )}
            </div>
          )}
        </div>
      </Dialog>
    </SecurityPageShell>
  )
}
