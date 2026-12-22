import { Bdi, Button, Card, CardBody, CardHeader } from '../../../components/index.ts'
import {
  adjustments, hasTrafficReport, protocols, trafficChange, type Adjustment, type FloodResponse,
} from './flood-policy.ts'
import { useSecurityText } from './i18n.ts'
import './messages.ts'

interface Props {
  data: FloodResponse
  now: number
  disabled: boolean
  dirty: boolean
  review: (scope: Adjustment) => void
}

export function TrafficEvidence({ data, now, disabled, dirty, review }: Props) {
  const { t, formatTs, formatNum } = useSecurityText()
  const traffic = data.traffic
  const heading = t('xwhmSecurity.trafficEvidence.observedTraffic')
  const missing = t('common.unavailable')
  const shared = <p className="text-sm text-text-2">{t('xwhmSecurity.floodProtection.peopleBehindProxyNatMay')}</p>
  if (!hasTrafficReport(traffic)) return <Card><CardHeader title={heading} subtitle={missing} /><CardBody>{shared}</CardBody></Card>
  const old = traffic.observedAt !== null && (now < traffic.observedAt || now - traffic.observedAt > 90)
  const actions = adjustments.filter(action => trafficChange(data, action, now))
  const names = {
    echo: t('xwhmSecurity.trafficEvidence.icmpEchoL3'),
    tcp: t('xwhmSecurity.trafficEvidence.passiveTcpOpensL4'),
    udp: t('xwhmSecurity.trafficEvidence.udpDatagramsL4'),
    web: t('xwhmSecurity.trafficEvidence.nginxRequestsL7'),
  }
  const descriptions = {
    missing, stale: t('xwhmSecurity.trafficEvidence.outdated'),
    learning: t('xwhmSecurity.trafficEvidence.collectingSamples'),
    steady: t('xwhmSecurity.trafficEvidence.belowAlertThreshold'),
    spike: t('xwhmSecurity.trafficEvidence.briefIncrease'),
    sustained: t('xwhmSecurity.trafficEvidence.sustainedIncrease'),
  }
  const labels = {
    'adapt-echo': t('xwhmSecurity.trafficEvidence.reviewIcmpLimit'),
    'adapt-transport': t('xwhmSecurity.trafficEvidence.reviewTransportLimits'),
    'adapt-web': t('xwhmSecurity.trafficEvidence.reviewWebsiteLimit'),
  }
  const elevated = !old && protocols.some(key => traffic[key].state === 'sustained')
  const unavailable = protocols.every(key => traffic[key].state === 'missing')
  return <Card>
    <CardHeader title={heading} subtitle={<>
      {old ? descriptions.stale : unavailable ? missing : elevated ? descriptions.sustained
        : t('xwhmSecurity.trafficEvidence.samplesCollected')} {!old && !unavailable && !elevated && <Bdi>{formatNum(traffic.samples)}</Bdi>}
    </>} />
    <CardBody className="space-y-4">
      {traffic.observedAt !== null && <p className="text-sm text-text-2" data-ds-ts="true">
        {t('xwhmSecurity.trafficEvidence.latestSample')} <Bdi>{formatTs(traffic.observedAt * 1000)}</Bdi>
      </p>}
      <p className="text-sm text-text-2">{t('xwhmSecurity.trafficEvidence.hostTotalsPerSecondInclude')}</p>
      <dl className="grid gap-4 @min-[28rem]/page:grid-cols-2 @min-[56rem]/page:grid-cols-1">
        {protocols.map(key => {
          const signal = traffic[key]
          const state = old ? 'stale' : signal.state
          const measured = state === 'steady' || state === 'spike' || state === 'sustained'
          const shown = (rate: number | null) => measured && rate !== null ? formatNum(rate) : '—'
          return <div key={key} className="min-w-0 space-y-2 text-sm">
            <dt className="font-medium">{names[key]}</dt>
            <dd className="space-y-1">
              <p>{descriptions[state]}</p>
              <p className="text-text-2">
                {t('xwhmSecurity.trafficEvidence.latest')} <Bdi>{shown(signal.rate)}</Bdi> · {t('xwhmSecurity.trafficEvidence.baseline')} <Bdi>{shown(signal.baseline)}</Bdi>
              </p>
            </dd>
          </div>
        })}
      </dl>
      {elevated && !actions.length && !data.pending && <p className="text-sm text-text-2">{t('xwhmSecurity.trafficEvidence.noTighterLimitAvailablePolicy')}</p>}
      {actions.length > 0 && <>
        {dirty && <p className="text-sm">{t('xwhmSecurity.trafficEvidence.saveDiscardDraftBeforeReviewing')}</p>}
        <div className="flex flex-wrap gap-2">
          {actions.map(action => <Button key={action} type="button" variant="secondary" disabled={disabled || dirty}
            onClick={() => review(action)}>{labels[action]}</Button>)}
        </div>
      </>}
      {shared}
    </CardBody>
  </Card>
}
