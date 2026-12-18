import { useMemo, useState } from 'react'
import { RefreshCw, RotateCcw, Save } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  Field,
  Input,
  LiveFormNotice,
  StatusBadge,
  Switch,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, describeReconcile, useSecurityText } from './i18n.ts'
import { FactGrid, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

interface SecFloodPolicy {
  readonly enabled: boolean
  readonly connectionsPerAddress: number | null
  readonly newConnectionsPerSecond: number | null
  readonly newConnectionsBurst: number | null
  readonly pingPerSecond: number | null
  readonly webConnectionsPerAddress: number | null
}

interface SecFloodObservation {
  readonly observedAt: string
  readonly state: 'read' | 'not_installed' | 'not_applied' | 'unavailable'
  readonly reason: string | null
  readonly rules: { readonly connections: number; readonly rate: number; readonly ping: number }
  readonly tracked: readonly { readonly set: string; readonly elements: number }[]
}

interface FloodResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly policy: SecFloodPolicy | null
  readonly updatedAt: string | null
  readonly revision: string
  readonly observation?: SecFloodObservation | null
}

export function FloodProtectionPage(props: WorkspacePageProps) {
  const { locale, text, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [saving, setSaving] = useState(false)
  const { data, loading, error, reload: loadData } = useLiveResource((signal) =>
    apiGet<FloodResponse>('/api/server/sec/flood', { signal }),
  )
  const [resetOpen, setResetOpen] = useState(false)

  const savedPolicy = useMemo(() => {
    if (!data) return null
    const policy = data.policy
    const field = (value: number | null | undefined) => (value === null || value === undefined ? '' : String(value))
    return {
      enabled: policy?.enabled ?? false,
      connPerAddr: field(policy?.connectionsPerAddress),
      newConnRate: field(policy?.newConnectionsPerSecond),
      newConnBurst: field(policy?.newConnectionsBurst),
      pingPerSec: field(policy?.pingPerSecond),
      webConnPerAddr: field(policy?.webConnectionsPerAddress),
      revision: data.revision,
    }
  }, [data])
  const floodForm = useLiveForm(savedPolicy, {
    enabled: false,
    connPerAddr: '',
    newConnRate: '',
    newConnBurst: '',
    pingPerSec: '',
    webConnPerAddr: '',
    revision: '',
  })
  const { enabled, connPerAddr, newConnRate, newConnBurst, pingPerSec, webConnPerAddr } = floodForm.values
  const setEnabled = (value: boolean) => floodForm.set('enabled', value)
  const setConnPerAddr = (value: string) => floodForm.set('connPerAddr', value)
  const setNewConnRate = (value: string) => floodForm.set('newConnRate', value)
  const setNewConnBurst = (value: string) => floodForm.set('newConnBurst', value)
  const setPingPerSec = (value: string) => floodForm.set('pingPerSec', value)
  const setWebConnPerAddr = (value: string) => floodForm.set('webConnPerAddr', value)

  const numOrNull = (val: string): number | null => {
    const trimmed = val.trim()
    return trimmed === '' ? null : Number(trimmed)
  }

  const handleSave = async () => {
    if (!data) return
    const rate = numOrNull(newConnRate)
    const burst = rate === null ? null : numOrNull(newConnBurst)
    setSaving(true)
    try {
      const res = await apiPut<FloodResponse & { reconcile?: string }>('/api/server/sec/flood', {
        expectedRevision: floodForm.values.revision,
        policy: {
          enabled,
          connectionsPerAddress: numOrNull(connPerAddr),
          newConnectionsPerSecond: rate,
          newConnectionsBurst: burst,
          pingPerSecond: numOrNull(pingPerSec),
          webConnectionsPerAddress: numOrNull(webConnPerAddr),
        },
      })
      floodForm.markSaved()
      const rec = describeReconcile(res.reconcile ?? 'requested', locale)
      pushToast({
        tone: rec.tone === 'bad' ? 'warn' : 'ok',
        title: text('Flood protection saved', 'تم حفظ إعدادات الحماية من الإغراق'),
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

  const handleReset = async () => {
    if (!data) return
    await apiPost<FloodResponse & { reconcile?: string }>('/api/server/sec/flood/reset', {
      expectedRevision: data.revision,
    })
    // The reset replaces any unsaved edits with the defaults the server now holds.
    floodForm.discard()
    pushToast({
      tone: 'ok',
      title: text('Flood protection reset to defaults', 'تمت إعادة الحماية من الإغراق إلى الافتراضي'),
    })
    await loadData()
  }

  const obs = data?.observation

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        data?.policy ? (
          <StatusBadge
            tone={data.policy.enabled ? 'ok' : 'neutral'}
            label={data.policy.enabled ? text('Enabled', 'مفعّل') : text('Disabled', 'معطّل')}
          />
        ) : undefined
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Review & apply', 'مراجعة وتطبيق'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving || !data,
        onClick: () => void handleSave(),
      }}
      secondaryActions={[
        {
          id: 'reset',
          label: text('Reset defaults', 'إعادة الافتراضي'),
          icon: <RotateCcw className="size-4" aria-hidden="true" />,
          destructive: true,
          disabled: !data,
          onSelect: () => setResetOpen(true),
        },
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      <div className="space-y-6">
        {obs && (
          <FactGrid
            columns={4}
            items={[
              {
                id: 'nft-state',
                label: text('Kernel nftables state', 'حالة nftables على النواة'),
                value: obs.state,
                badge: {
                  tone: obs.state === 'read' ? 'ok' : obs.state === 'not_applied' ? 'warn' : 'neutral',
                  label: obs.reason ?? stateLabel(locale, obs.state),
                },
              },
              {
                id: 'conn-rules',
                label: text('Connection limit rules', 'قواعد حد الاتصال'),
                value: formatNum(obs.rules.connections),
              },
              {
                id: 'rate-rules',
                label: text('Rate & ICMP rules', 'قواعد المعدل وICMP'),
                value: `${formatNum(obs.rules.rate)} / ${formatNum(obs.rules.ping)}`,
              },
              {
                id: 'tracked',
                label: text('Tracked addresses', 'العناوين المتتبعة'),
                value: formatNum(obs.tracked.reduce((acc, item) => acc + item.elements, 0)),
              },
            ]}
          />
        )}

        <Card>
          <CardHeader
            title={text('Connection & SYN flood limits', 'حدود الاتصالات والحماية من إغراق SYN')}
            subtitle={text(
              'Enforced at the kernel nftables ingress layer and NGINX edge connection pool. Leave blank to disable a limit.',
              'تُطبق في طبقة nftables بالنواة وحافة NGINX. اترك الحقل فارغًا لتعطيل الحد.',
            )}
          />
          <CardBody>
            <div className="ds-form">
              <LiveFormNotice form={floodForm} />
              <Switch
                checked={enabled}
                onCheckedChange={setEnabled}
                label={text('Enable kernel flood protection', 'تفعيل الحماية من الإغراق في النواة')}
              />

              <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
                <Field label={text('Concurrent connections per IP', 'الاتصالات المتزامنة لكل IP')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      min={1}
                      max={100000}
                      value={connPerAddr}
                      onChange={(e) => setConnPerAddr(e.target.value)}
                      placeholder={text('Unlimited', 'غير محدود')}
                      technicalLtr
                    />
                  )}
                </Field>
                <Field label={text('New connections / second', 'اتصالات جديدة / ثانية')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      min={1}
                      max={100000}
                      value={newConnRate}
                      onChange={(e) => setNewConnRate(e.target.value)}
                      placeholder={text('Unlimited', 'غير محدود')}
                      technicalLtr
                    />
                  )}
                </Field>
                <Field label={text('New connection burst', 'اندفاع الاتصالات الجديدة')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      min={1}
                      max={100000}
                      value={newConnBurst}
                      onChange={(e) => setNewConnBurst(e.target.value)}
                      disabled={newConnRate.trim() === ''}
                      placeholder={text('Requires rate', 'يتطلب معدلًا')}
                      technicalLtr
                    />
                  )}
                </Field>
                <Field label={text('ICMP ping / second', 'طلبات Ping / ثانية')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      min={1}
                      max={10000}
                      value={pingPerSec}
                      onChange={(e) => setPingPerSec(e.target.value)}
                      placeholder={text('Unlimited', 'غير محدود')}
                      technicalLtr
                    />
                  )}
                </Field>
                <Field label={text('Web server connections per IP', 'اتصالات خادم الويب لكل IP')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      min={1}
                      max={100000}
                      value={webConnPerAddr}
                      onChange={(e) => setWebConnPerAddr(e.target.value)}
                      placeholder={text('Unlimited', 'غير محدود')}
                      technicalLtr
                    />
                  )}
                </Field>
              </div>

              {obs?.observedAt && (
                <p className="text-[12px] text-muted" data-ds-ts="true">
                  {text('Observed:', 'آخر رصد:')} <Bdi>{formatTs(obs.observedAt)}</Bdi>
                </p>
              )}
            </div>
          </CardBody>
          <CardFooter>
            <Button variant="primary" loading={saving} onClick={() => void handleSave()}>
              {text('Review & apply', 'مراجعة وتطبيق')}
            </Button>
          </CardFooter>
        </Card>
      </div>

      <ConfirmDialog
        open={resetOpen}
        onOpenChange={setResetOpen}
        title={text('Reset flood protection', 'إعادة ضبط الحماية من الإغراق')}
        description={text(
          'This removes custom rate thresholds and returns flood protection to defaults.',
          'سيؤدي هذا إلى إزالة حدود المعدل المخصصة وإعادة الحماية إلى الإعدادات الافتراضية.',
        )}
        destructive
        confirmLabel={text('Reset', 'إعادة ضبط')}
        onConfirm={handleReset}
      />
    </SecurityPageShell>
  )
}
