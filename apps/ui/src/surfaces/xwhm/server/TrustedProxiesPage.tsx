import { CheckCircle2, RefreshCw, Save, ShieldCheck } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ErrorState,
  Field,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatStrip,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'

interface TrustedProxiesPolicy {
  readonly cidrs: readonly string[]
  readonly header: string
}

interface TrustedProxiesResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly policy: TrustedProxiesPolicy | null
  readonly updatedAt: string | null
  readonly revision: string
  readonly observation: {
    readonly state: 'read' | 'unavailable'
    readonly active: {
      readonly cidrs?: readonly string[]
      readonly header?: string
      readonly revision?: string
    } | null
    readonly activation: 'available' | 'unavailable'
    readonly reason: string | null
  }
  readonly application: string
}

// The edge restores the client address from X-Forwarded-For only; the API accepts no other header.
const FORWARDED_HEADER = 'X-Forwarded-For'

export default function TrustedProxiesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadData } = useLiveResource((signal) =>
    apiGet<TrustedProxiesResponse>('/api/server/trusted-proxies', { signal }),
  )
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedPolicy = useMemo(
    () => (data ? { cidrsText: (data.policy?.cidrs ?? []).join('\n'), revision: data.revision } : null),
    [data],
  )
  const policyForm = useLiveForm(savedPolicy, { cidrsText: '', revision: '' })
  const { cidrsText } = policyForm.values
  const setCidrsText = (value: string) => policyForm.set('cidrsText', value)
  const [saving, setSaving] = useState(false)
  const [applying, setApplying] = useState(false)

  const handleSave = async () => {
    if (!data) return
    setSaving(true)
    try {
      const cidrs = parseCommaOrLineList(cidrsText)
      await apiPut<TrustedProxiesResponse>('/api/server/trusted-proxies', {
        policy: { cidrs, header: FORWARDED_HEADER },
        expectedRevision: policyForm.values.revision,
      })
      policyForm.markSaved()
      await loadData()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Trusted proxies policy saved', 'تم حفظ سياسة الوكلاء الموثوقين'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save trusted proxies', 'تعذر حفظ الوكلاء الموثوقين'),
        description: parsed.message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleApply = async () => {
    if (!data) return
    setApplying(true)
    try {
      const expectedActiveRevision = data.observation.active?.revision ?? data.revision
      await apiPost<Record<string, unknown>>('/api/server/trusted-proxies/apply', {
        expectedRevision: data.revision,
        expectedActiveRevision,
      })
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Trusted proxy rules applied', 'تم تطبيق قواعد الوكلاء الموثوقين'),
      })
      await loadData()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Apply failed', 'فشل التطبيق'),
        description: parsed.message,
      })
    } finally {
      setApplying(false)
    }
  }

  const savedCount = data?.policy?.cidrs.length ?? 0
  const activeCount = data?.observation.active?.cidrs?.length ?? 0
  const activationAvailable = data?.observation.activation === 'available'

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save policy', 'حفظ السياسة'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSave(),
          disabled: loading || saving || !data,
        }}
        secondaryActions={[
          {
            id: 'apply',
            label: bi(locale, 'Apply to host proxy', 'تطبيق على خادم الوكيل'),
            onSelect: () => void handleApply(),
            disabled: loading || applying || !data || !activationAvailable,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadData(),
          },
        ]}
      />

      {loading ? (
        <Skeleton heightClass="h-56" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadData()}
        />
      ) : (
        <div className="space-y-6">
          <StatStrip
            items={[
              {
                id: 'policy-state',
                label: bi(locale, 'Policy status', 'حالة السياسة'),
                value: data?.state === 'saved'
                  ? bi(locale, 'Saved', 'محفوظة')
                  : data?.state === 'invalid'
                    ? bi(locale, 'Invalid', 'غير صالحة')
                    : bi(locale, 'Default', 'افتراضية'),
                badge: {
                  tone: data?.state === 'saved' ? 'ok' : data?.state === 'invalid' ? 'bad' : 'neutral',
                  label: stateLabel(locale, data?.state ?? 'default'),
                },
              },
              {
                id: 'cidr-count',
                label: bi(locale, 'Configured CIDRs', 'نطاقات CIDR المكونة'),
                value: formatCount(savedCount, locale),
                helper: data?.policy?.header ?? FORWARDED_HEADER,
              },
              {
                id: 'active-count',
                label: bi(locale, 'Host active CIDRs', 'نطاقات CIDR النشطة'),
                value: data?.observation.state === 'read' ? formatCount(activeCount, locale) : '—',
                badge: {
                  tone: data?.observation.state === 'read' ? 'ok' : 'warn',
                  label: data?.observation.state === 'read'
                    ? bi(locale, 'Live', 'متزامن')
                    : bi(locale, 'Unavailable', 'غير متاح'),
                },
              },
              {
                id: 'updated-at',
                label: bi(locale, 'Last saved', 'آخر حفظ'),
                value: formatTimestamp(data?.updatedAt, locale),
              },
            ]}
          />

          <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
            <Card className="lg:col-span-7">
              <CardHeader
                title={bi(locale, 'Reverse proxy trust policy', 'سياسة الثقة بالوكيل العكسي')}
                subtitle={bi(
                  locale,
                  'Only requests arriving from these proxy addresses or CIDR subnets may supply the forwarded client IP header.',
                  'يُسمح فقط للطلبات القادمة من عناوين أو شبكات الوكيل هذه بتمرير ترويسة عنوان IP الحقيقي للعميل.',
                )}
              />
              <CardBody className="ds-form">
                <LiveFormNotice form={policyForm} />
                <Field
                  label={bi(locale, 'Trusted proxy networks in CIDR form (one per line)', 'شبكات الوكلاء الموثوقة بصيغة CIDR (واحدة لكل سطر)')}
                  hint={bi(
                    locale,
                    'Public IPv4 or IPv6 networks such as 203.0.113.0/24 or 2001:db8::/48. Private and local networks, and networks wider than /16 (IPv4) or /32 (IPv6), are refused.',
                    'شبكات IPv4 أو IPv6 عامة مثل 203.0.113.0/24 أو 2001:db8::/48. تُرفض الشبكات الخاصة والمحلية والشبكات الأوسع من /16 في IPv4 أو /32 في IPv6.',
                  )}
                >
                  {({ id }) => (
                    <textarea
                      id={id}
                      rows={7}
                      dir="ltr"
                      value={cidrsText}
                      onChange={(e) => setCidrsText(e.target.value)}
                      placeholder={'127.0.0.1\n10.0.0.0/8'}
                      className="ds-input font-mono"
                    />
                  )}
                </Field>
              </CardBody>
              <CardFooter className="flex flex-wrap items-center gap-3">
                <Button
                  variant="primary"
                  leadingIcon={<Save className="size-4" />}
                  loading={saving}
                  onClick={() => void handleSave()}
                >
                  {bi(locale, 'Save policy', 'حفظ السياسة')}
                </Button>
                <Button
                  variant="secondary"
                  leadingIcon={<CheckCircle2 className="size-4" />}
                  loading={applying}
                  disabled={!activationAvailable}
                  onClick={() => void handleApply()}
                >
                  {bi(locale, 'Apply to host proxy', 'تطبيق على الخادم')}
                </Button>
              </CardFooter>
            </Card>

            <Card className="lg:col-span-5">
              <CardHeader
                title={bi(locale, 'Host observation & activation', 'مراقبة الخادم والتفعيل')}
                actions={
                  <StatusBadge
                    tone={activationAvailable ? 'ok' : 'warn'}
                    label={activationAvailable
                      ? bi(locale, 'Apply ready', 'جاهز للتطبيق')
                      : bi(locale, 'Host gated', 'مقيد بالخادم')}
                  />
                }
              />
              <CardBody className="space-y-4 text-[14px]">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-text-2">{bi(locale, 'Observation state', 'حالة المراقبة')}</span>
                  <span className="font-medium">
                    {data?.observation.state === 'read'
                      ? bi(locale, 'Verified on host', 'متحقق منه على الخادم')
                      : bi(locale, 'Unavailable', 'غير متاح')}
                  </span>
                </div>
                <div className="flex items-center justify-between gap-2">
                  <span className="text-text-2">{bi(locale, 'Active header', 'الترويسة النشطة')}</span>
                  <span className="font-mono">
                    <Bdi>{data?.observation.active?.header ?? '—'}</Bdi>
                  </span>
                </div>
                <div className="flex items-center justify-between gap-2">
                  <span className="text-text-2">{bi(locale, 'Application mode', 'وضع التطبيق')}</span>
                  <span>{stateLabel(locale, data?.application ?? 'saved_only')}</span>
                </div>
                {data?.observation.reason ? (
                  <p className="text-[13px] text-text-2 border-t border-border-1 pt-3">
                    {reasonLabel(locale, data.observation.reason)}
                  </p>
                ) : null}

                {data?.observation.active?.cidrs && data.observation.active.cidrs.length > 0 ? (
                  <div className="border-t border-border-1 pt-3 space-y-2">
                    <div className="flex items-center gap-2 text-[13px] font-medium text-text-2">
                      <ShieldCheck className="size-4" />
                      <span>{bi(locale, 'Active host CIDRs', 'نطاقات CIDR النشطة على الخادم')}</span>
                    </div>
                    <ul className="space-y-1 font-mono text-[13px]">
                      {data.observation.active.cidrs.map((cidr) => (
                        <li key={cidr}><Bdi>{cidr}</Bdi></li>
                      ))}
                    </ul>
                  </div>
                ) : null}
              </CardBody>
            </Card>
          </div>
        </div>
      )}
    </div>
  )
}
