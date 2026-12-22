import { useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  useToast,
} from '../../../components/index.ts'
import { apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm } from '../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import './messages.ts'

const LISTENERS = ['xpanel', 'xwhm', 'xmail'] as const
type Listener = (typeof LISTENERS)[number]
const NAMES: Record<Listener, string> = { xpanel: 'xPanel', xwhm: 'xWHM', xmail: 'xMail' }
const ROUTE = '/api/server/panel-access/binding'

interface Binding {
  readonly ports: Record<Listener, number>
  readonly hosts: Record<Listener, string | null>
}

/** The host's saved panel address; `null` when the host agent could not report it. */
export interface PanelBindingView {
  readonly available: boolean
  readonly binding: Binding
  readonly trial: { readonly deadline: string; readonly previous: Binding } | null
  readonly applying: boolean
}

interface Applied {
  readonly deadline: string
  readonly origins: Record<Listener, string>
}

const formOf = ({ ports, hosts }: Binding) => ({
  ports: { xpanel: String(ports.xpanel), xwhm: String(ports.xwhm), xmail: String(ports.xmail) },
  hosts: { xpanel: hosts.xpanel ?? '', xwhm: hosts.xwhm ?? '', xmail: hosts.xmail ?? '' },
})

/** The public port and name of each panel. A move reverts by itself unless it is confirmed on the new address. */
export function PanelAddress({ host, onChanged }: { readonly host: PanelBindingView | null; readonly onChanged: () => Promise<void> }) {
  const { locale, t, formatTs } = useSecurityText()
  const { pushToast } = useToast()
  const form = useLiveForm(host ? formOf(host.binding) : null, formOf({
    ports: { xpanel: 2083, xwhm: 2087, xmail: 2096 },
    hosts: { xpanel: null, xwhm: null, xmail: null },
  }))
  const { ports, hosts } = form.values
  const [confirming, setConfirming] = useState(false)
  const [applied, setApplied] = useState<Applied | null>(null)
  const [busy, setBusy] = useState<'confirm' | 'revert' | null>(null)

  if (!host) return <ErrorState tone="warn" message={t('xwhmSecurity.panelAddress.serverAgentDidNotReport')} onRetry={() => void onChanged()} />
  if (!host.available) return <ErrorState tone="warn" message={t('xwhmSecurity.panelAddress.panelAddressMoveOnlyAfter')} />

  const settle = async (action: 'confirm' | 'revert') => {
    if (busy) return
    setBusy(action)
    try {
      await apiPost(`${ROUTE}/${action}`, {})
      setApplied(null)
      await onChanged()
      pushToast({ tone: 'ok', title: action === 'confirm' ? t('xwhmSecurity.panelAddress.newAddressKept') : t('xwhmSecurity.panelAddress.returningPreviousAddress') })
    } catch (err) {
      pushToast({ tone: 'bad', title: describeApiError(err, locale).message })
    } finally {
      setBusy(null)
    }
  }

  const moving = host.trial !== null || host.applying
  const deadline = host.trial?.deadline ?? applied?.deadline
  return (
    <div className="space-y-6">
      {(moving || applied) && (
        <Card className="border-warn-line bg-warn-soft">
          <CardHeader
            title={t('xwhmSecurity.panelAddress.confirmNewAddress')}
            subtitle={deadline && <>{t('xwhmSecurity.panelAddress.withoutConfirmationPreviousAddressReturns')} <Bdi>{formatTs(deadline)}</Bdi></>}
            actions={
              <div className="flex flex-wrap gap-2">
                <Button variant="secondary" loading={busy === 'revert'} onClick={() => void settle('revert')}>{t('xwhmSecurity.panelAddress.returnPreviousAddress')}</Button>
                <Button variant="primary" loading={busy === 'confirm'} disabled={host.applying} onClick={() => void settle('confirm')}>{t('xwhmSecurity.panelAddress.keepAddress')}</Button>
              </div>
            }
          />
          <CardBody className="space-y-2">
            <p>{t('xwhmSecurity.panelAddress.openXwhmNewAddressSign')}</p>
            {applied && <a className="inline-flex min-h-10 items-center font-medium text-accent" href={`${applied.origins.xwhm}/security/panel-access`}><Bdi>{applied.origins.xwhm}</Bdi></a>}
          </CardBody>
        </Card>
      )}
      <Card>
        <CardHeader title={t('xwhmSecurity.panelAddress.panelAddress')} subtitle={t('xwhmSecurity.panelAddress.leaveNameEmptyUseServers')} />
        <CardBody className="space-y-4">
          <LiveFormNotice form={form} />
          {LISTENERS.map(name => (
            <div key={name} className="grid grid-cols-[minmax(0,1fr)_112px] gap-4">
              <Field label={t('xwhmSecurity.panelAddress.nameName', { name: NAMES[name] })}>
                {({ id }) => <Input id={id} technicalLtr disabled={moving} maxLength={253} value={hosts[name]} onChange={event => form.set('hosts', { ...hosts, [name]: event.target.value.trim().toLowerCase() })} />}
              </Field>
              <Field label={t('xwhmSecurity.panelAddress.port')}>
                {({ id }) => <Input id={id} type="number" technicalLtr min={1024} max={65535} disabled={moving} value={ports[name]} onChange={event => form.set('ports', { ...ports, [name]: event.target.value })} />}
              </Field>
            </div>
          ))}
        </CardBody>
        <CardFooter>
          <Button variant="primary" disabled={moving || !form.dirty} onClick={() => setConfirming(true)}>{t('xwhmSecurity.panelAddress.movePanel')}</Button>
        </CardFooter>
      </Card>
      <ConfirmDialog
        reversible
        open={confirming}
        onOpenChange={setConfirming}
        title={t('xwhmSecurity.panelAddress.movePanelAddress')}
        description={t('xwhmSecurity.panelAddress.openSessionsOldAddressEnd')}
        targetLabel={`xWHM :${ports.xwhm}`}
        destructive
        onConfirm={async () => {
          const number = (name: Listener) => Number(ports[name])
          const result = await apiPut<Applied>(ROUTE, {
            ports: { xpanel: number('xpanel'), xwhm: number('xwhm'), xmail: number('xmail') },
            hosts: { xpanel: hosts.xpanel || null, xwhm: hosts.xwhm || null, xmail: hosts.xmail || null },
          })
          setApplied(result)
          form.markSaved()
          // The old address may already be gone; the notice above links to the new one.
          await onChanged().catch(() => undefined)
        }}
      />
    </div>
  )
}
