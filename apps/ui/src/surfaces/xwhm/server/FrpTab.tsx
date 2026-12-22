import { Download, FileText } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, StatusBadge, useToast } from '../../../components/index.ts'
import { apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { UnitStatus, type UnitObservation } from './DaemonList.tsx'
import { PolicyCard, type PolicyView } from './PolicyCard.tsx'
import { RecordList, RecordLog, type RecordField, type RecordsView } from './RecordList.tsx'
import { extractErrorInfo } from './shared.tsx'
import './messages.ts'

interface FrpView extends PolicyView {
  readonly installed: boolean
  readonly version: string
  readonly observed: UnitObservation
}

interface Tunnel {
  readonly id: string
  readonly name: string
  readonly localPort: number
  readonly remotePort: number
}

const BASE = '/api/server/host-tools'

/** frp publishes a service of a server without a public address through one that has it. */
export function FrpTab() {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const [installing, setInstalling] = useState(false)
  const [log, setLog] = useState<'server' | 'client' | null>(null)

  const install = async (reload: () => Promise<void>) => {
    setInstalling(true)
    try {
      await apiPost(`${BASE}/frp-install`, {})
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.frpTab.frpInstalled') })
    } catch (err) {
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmServer.frpTab.frpNotInstalled'), description: extractErrorInfo(err, locale).message })
    } finally {
      setInstalling(false)
    }
    await reload()
  }

  const token = (view: FrpView): RecordField => ({
    id: 'token', kind: 'technical', initial: '', label: translate(locale, 'xwhmServer.frpTab.token'),
    hint: view.policy.tokenSet === true
      ? translate(locale, 'xwhmServer.frpTab.tokenSavedLeaveFieldEmpty')
      : translate(locale, 'xwhmServer.frpTab.16128LettersDigitsHyphens'),
  })
  const enabled: RecordField = { id: 'enabled', kind: 'switch', initial: false, label: translate(locale, 'xwhmServer.frpTab.runServer') }

  const observed = (view: FrpView) => (
    <div className="flex flex-wrap items-center gap-2">
      {view.installed
        ? <UnitStatus unit={view.observed} />
        : <StatusBadge tone="neutral" label={translate(locale, 'xwhmServer.frpTab.notInstalled')} />}
      <Bdi className="font-mono text-[12px] text-text-2">frp {view.version}</Bdi>
    </div>
  )
  const actions = (side: 'server' | 'client') => (view: FrpView, reload: () => Promise<void>) => view.installed
    ? <Button size="sm" leadingIcon={<FileText className="size-4" />} onClick={() => setLog(side)}>{translate(locale, 'xwhmServer.common.showLog')}</Button>
    : <Button size="sm" variant="primary" loading={installing} leadingIcon={<Download className="size-4" />} onClick={() => void install(reload)}>{translate(locale, 'xwhmServer.frpTab.installFrp')}</Button>

  return (
    <div className="space-y-6">
      <div className="grid gap-6 lg:grid-cols-2 items-start">
        <PolicyCard<FrpView>
          endpoint={`${BASE}/frp-server`}
          title={translate(locale, 'xwhmServer.frpTab.publicSideFrpServer')}
          subtitle={translate(locale, 'xwhmServer.frpTab.acceptsTunnelsServersWithoutPublic')}
          observed={observed}
          actions={actions('server')}
          fields={(view) => [
            enabled,
            { id: 'bindPort', kind: 'number', initial: 7000, min: 1024, max: 65535, label: translate(locale, 'xwhmServer.frpTab.servicePort') },
            { id: 'portMin', kind: 'number', initial: 7100, min: 1024, max: 65535, label: translate(locale, 'xwhmServer.frpTab.firstTunnelPort') },
            { id: 'portMax', kind: 'number', initial: 7199, min: 1024, max: 65535, label: translate(locale, 'xwhmServer.frpTab.lastTunnelPort') },
            token(view),
          ]}
        />
        <PolicyCard<FrpView>
          endpoint={`${BASE}/frp-client`}
          title={translate(locale, 'xwhmServer.frpTab.privateSideFrpClient')}
          subtitle={translate(locale, 'xwhmServer.frpTab.connectsServerPublicFrpServer')}
          observed={observed}
          actions={actions('client')}
          fields={(view) => [
            enabled,
            { id: 'serverAddr', kind: 'technical', initial: '', label: translate(locale, 'xwhmServer.frpTab.addressFrpServer') },
            { id: 'serverPort', kind: 'number', initial: 7000, min: 1, max: 65535, label: translate(locale, 'xwhmServer.frpTab.servicePortLabel') },
            token(view),
          ]}
        />
      </div>
      <RecordList<Tunnel, RecordsView<Tunnel>>
        endpoint={`${BASE}/frp-tunnels`}
        nameOf={(row) => row.name}
        fields={() => [
          { id: 'name', kind: 'technical', initial: '', required: true, label: translate(locale, 'xwhmServer.common.name'), hint: translate(locale, 'xwhmServer.common.lowercaseLettersDigitsHyphens') },
          { id: 'localPort', kind: 'number', initial: 80, min: 1, max: 65535, label: translate(locale, 'xwhmServer.frpTab.portServer') },
          { id: 'remotePort', kind: 'number', initial: 7100, min: 1024, max: 65535, label: translate(locale, 'xwhmServer.frpTab.portPublicServer') },
        ]}
        columns={() => [
          { id: 'name', header: translate(locale, 'xwhmServer.frpTab.tunnel'), mobileRole: 'primary', sortValue: (row) => row.name, cell: (row) => <Bdi className="font-mono font-medium text-text">{row.name}</Bdi> },
          { id: 'local', header: translate(locale, 'xwhmServer.frpTab.portHere'), numeric: true, mobileRole: 'secondary', cell: (row) => <Bdi>{row.localPort}</Bdi> },
          { id: 'remote', header: translate(locale, 'xwhmServer.frpTab.publicPort'), numeric: true, mobileRole: 'metric', cell: (row) => <Bdi>{row.remotePort}</Bdi> },
        ]}
        addLabel={translate(locale, 'xwhmServer.frpTab.addTunnel')}
        emptyTitle={translate(locale, 'xwhmServer.frpTab.noTunnels')}
        emptyDescription={translate(locale, 'xwhmServer.frpTab.tunnelClientPublishesOneLocal')}
        removeDescription={translate(locale, 'xwhmServer.frpTab.publicPortClosesWhenClient')}
      />
      {log && (
        <RecordLog
          path={`${BASE}/frp-${log}/log`}
          title={log === 'server' ? translate(locale, 'xwhmServer.frpTab.frpServerLog') : translate(locale, 'xwhmServer.frpTab.frpClientLog')}
          onClose={() => setLog(null)}
        />
      )}
    </div>
  )
}
