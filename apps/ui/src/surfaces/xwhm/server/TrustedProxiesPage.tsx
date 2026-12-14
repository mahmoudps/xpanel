import { CheckCircle2, RefreshCw, Save, ShieldCheck } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ErrorState,
  Field,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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

const FORWARDED_HEADER_OPTIONS = [
  { value: 'X-Forwarded-For', label: 'X-Forwarded-For' },
  { value: 'X-Real-IP', label: 'X-Real-IP' },
  { value: 'CF-Connecting-IP', label: 'CF-Connecting-IP (Cloudflare)' },
  { value: 'True-Client-IP', label: 'True-Client-IP' },
]

export default function TrustedProxiesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [data, setData] = useState<TrustedProxiesResponse | null>(null)

  const [cidrsText, setCidrsText] = useState('')
  const [header, setHeader] = useState('X-Forwarded-For')
  const [saving, setSaving] = useState(false)
  const [applying, setApplying] = useState(false)

  const loadData = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<TrustedProxiesResponse>('/api/server/trusted-proxies')
      setData(res)
      setCidrsText((res.policy?.cidrs ?? []).join('\n'))
      setHeader(res.policy?.header || 'X-Forwarded-For')
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadData()
  }, [loadData])

  const handleSave = async () => {
    if (!data) return
    setSaving(true)
    try {
      const cidrs = parseCommaOrLineList(cidrsText)
      const res = await apiPut<TrustedProxiesResponse>('/api/server/trusted-proxies', {
        policy: { cidrs, header: header.trim() },
        expectedRevision: data.revision,
      })
      setData(res)
      setCidrsText((res.policy?.cidrs ?? []).join('\n'))
      setHeader(res.policy?.header || 'X-Forwarded-For')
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
                  label: data?.state ?? 'default',
                },
              },
              {
                id: 'cidr-count',
                label: bi(locale, 'Configured CIDRs', 'نطاقات CIDR المكونة'),
                value: formatCount(savedCount, locale),
                helper: data?.policy?.header ?? 'X-Forwarded-For',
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
                <Field
                  label={bi(locale, 'Client IP forwarding header', 'ترويسة تمرير عنوان العميل')}
                  hint={bi(
                    locale,
                    'Header inspected by the edge web server when extracting the client address.',
                    'الترويسة التي يقرأها خادم الويب لاستخراج عنوان العميل.',
                  )}
                >
                  {({ id }) => (
                    <Select
                      id={id}
                      value={header}
                      onValueChange={setHeader}
                      options={FORWARDED_HEADER_OPTIONS}
                    />
                  )}
                </Field>

                <Field
                  label={bi(locale, 'Trusted proxy CIDRs or IPs (one per line)', 'نطاقات CIDR أو عناوين IP الموثوقة (واحد لكل سطر)')}
                  hint={bi(
                    locale,
                    'Supports IPv4 and IPv6 addresses or CIDR prefixes, such as 127.0.0.1 or 10.0.0.0/8.',
                    'يدعم عناوين IPv4 وIPv6 أو بادئات CIDR مثل 127.0.0.1 أو 10.0.0.0/8.',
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
                  <span className="font-mono"><Bdi>{data?.application ?? 'saved_only'}</Bdi></span>
                </div>
                {data?.observation.reason ? (
                  <p className="text-[13px] text-text-2 border-t border-border-1 pt-3">
                    {data.observation.reason}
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
