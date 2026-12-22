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
  useForm,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { isNetwork } from '../../../lib/form-rules.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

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
  const checks = useForm()
  const [applying, setApplying] = useState(false)

  const handleSave = async () => {
    if (!data || !checks.check()) return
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
        title: translate(locale, 'xwhmServer.trustedProxies.trustedProxiesPolicySaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.trustedProxies.failedSaveTrustedProxies'),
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
        title: translate(locale, 'xwhmServer.trustedProxies.trustedProxyRulesApplied'),
      })
      await loadData()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.common.applyFailed'),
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
          label: translate(locale, 'xwhmServer.trustedProxies.savePolicy'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSave(),
          disabled: loading || saving || !data,
        }}
        secondaryActions={[
          {
            id: 'apply',
            label: translate(locale, 'xwhmServer.trustedProxies.applyHostProxy'),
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
                label: translate(locale, 'xwhmServer.trustedProxies.policyStatus'),
                value: data?.state === 'saved'
                  ? translate(locale, 'xwhmServer.trustedProxies.saved')
                  : data?.state === 'invalid'
                    ? translate(locale, 'xwhmServer.common.invalid')
                    : translate(locale, 'xwhmServer.common.default'),
                badge: {
                  tone: data?.state === 'saved' ? 'ok' : data?.state === 'invalid' ? 'bad' : 'neutral',
                  label: stateLabel(locale, data?.state ?? 'default'),
                },
              },
              {
                id: 'cidr-count',
                label: translate(locale, 'xwhmServer.trustedProxies.configuredCidrs'),
                value: formatCount(savedCount, locale),
                helper: data?.policy?.header ?? FORWARDED_HEADER,
              },
              {
                id: 'active-count',
                label: translate(locale, 'xwhmServer.trustedProxies.hostActiveCidrs'),
                value: data?.observation.state === 'read' ? formatCount(activeCount, locale) : '—',
                badge: {
                  tone: data?.observation.state === 'read' ? 'ok' : 'warn',
                  label: data?.observation.state === 'read'
                    ? translate(locale, 'xwhmServer.trustedProxies.live')
                    : translate(locale, 'common.unavailable'),
                },
              },
              {
                id: 'updated-at',
                label: translate(locale, 'xwhmServer.trustedProxies.lastSaved'),
                value: formatTimestamp(data?.updatedAt, locale),
              },
            ]}
          />

          <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
            <Card className="lg:col-span-7" form={checks}>
              <CardHeader
                title={translate(locale, 'xwhmServer.trustedProxies.reverseProxyTrustPolicy')}
                subtitle={translate(locale, 'xwhmServer.trustedProxies.onlyRequestsArrivingProxyAddresses')}
              />
              <CardBody className="ds-form">
                <LiveFormNotice form={policyForm} />
                <Field
                  label={translate(locale, 'xwhmServer.trustedProxies.trustedProxyNetworksCidrForm')}
                  hint={translate(locale, 'xwhmServer.trustedProxies.publicIpv4Ipv6NetworksSuch')}
                  problem={parseCommaOrLineList(cidrsText).every(isNetwork) ? null : t('forms.networkList')}
                >
                  {({ id }) => (
                    <textarea
                      id={id}
                      rows={7}
                      dir="ltr"
                      value={cidrsText}
                      onChange={(e) => setCidrsText(e.target.value)}
                      placeholder={'203.0.113.7\n198.51.100.0/24'}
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
                  {translate(locale, 'xwhmServer.trustedProxies.savePolicy')}
                </Button>
                <Button
                  variant="secondary"
                  leadingIcon={<CheckCircle2 className="size-4" />}
                  loading={applying}
                  disabled={!activationAvailable}
                  onClick={() => void handleApply()}
                >
                  {translate(locale, 'xwhmServer.trustedProxies.applyHostProxyButton')}
                </Button>
              </CardFooter>
            </Card>

            <Card className="lg:col-span-5">
              <CardHeader
                title={translate(locale, 'xwhmServer.trustedProxies.hostObservationActivation')}
                actions={
                  <StatusBadge
                    tone={activationAvailable ? 'ok' : 'warn'}
                    label={activationAvailable
                      ? translate(locale, 'xwhmServer.trustedProxies.applyReady')
                      : translate(locale, 'xwhmServer.trustedProxies.hostGated')}
                  />
                }
              />
              <CardBody className="space-y-4 text-[14px]">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-text-2">{translate(locale, 'xwhmServer.trustedProxies.observationState')}</span>
                  <span className="font-medium">
                    {data?.observation.state === 'read'
                      ? translate(locale, 'xwhmServer.trustedProxies.verifiedHost')
                      : translate(locale, 'common.unavailable')}
                  </span>
                </div>
                <div className="flex items-center justify-between gap-2">
                  <span className="text-text-2">{translate(locale, 'xwhmServer.trustedProxies.activeHeader')}</span>
                  <span className="font-mono">
                    <Bdi>{data?.observation.active?.header ?? '—'}</Bdi>
                  </span>
                </div>
                <div className="flex items-center justify-between gap-2">
                  <span className="text-text-2">{translate(locale, 'xwhmServer.trustedProxies.applicationMode')}</span>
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
                      <span>{translate(locale, 'xwhmServer.trustedProxies.activeHostCidrs')}</span>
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
