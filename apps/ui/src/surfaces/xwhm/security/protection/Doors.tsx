import { AlertTriangle, DoorClosed, DoorOpen, KeyRound, UserPlus } from 'lucide-react'
import { useId, useMemo, useState } from 'react'
import { Bdi, Button, Card, CardBody, CardHeader, Drawer, Form, OptionCards, useForm } from '../../../../components/index.ts'
import { apiDelete, apiPut } from '../../../../lib/api-client.ts'
import { isNetwork } from '../../../../lib/form-rules.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { HostNoticeCard, ListTextareaField } from '../shared.tsx'
import { entrances, linesOf, type Change, type DoorMode, type Entrance, type Firewall } from './firewall.ts'
import { PORT_NAMES, useNames } from './names.ts'

const ICON = { look: AlertTriangle, open: DoorOpen, chosen: KeyRound, closed: DoorClosed } as const

export interface DoorsProps {
  readonly fw: Firewall
  readonly locked: boolean
  readonly change: Change
  readonly onReload: () => void
}

/** What an entrance is called: its service, or the note of the rule that opens it. */
function useEntranceName() {
  const { t } = useSecurityText()
  const names = useNames()
  return (one: Entrance): string => {
    if (one.kind === 'door') return names.door(one.id)
    if (one.kind === 'passage') {
      return {
        database: t('xwhmSecurity.protection.passageDatabase'),
        shared_folders: t('xwhmSecurity.protection.passageFolders'),
        program: t('xwhmSecurity.protection.passageProgram'),
      }[one.reason ?? 'program']
    }
    if (one.answers === false) return t('xwhmSecurity.protection.nobodyAnswers')
    return one.rule?.comment || PORT_NAMES[one.ports[0] ?? ''] || t('xwhmSecurity.protection.openedByRule')
  }
}

/** Every way into the server and for whom it stands open. A press on one changes it. */
export function Doors({ fw, locked, change, onReload }: DoorsProps) {
  const { t } = useSecurityText()
  const nameOf = useEntranceName()
  const [open, setOpen] = useState<Entrance | null>(null)
  const list = useMemo(() => entrances(fw), [fw])
  if (!fw.observation?.doors) {
    return (
      <HostNoticeCard title={t('xwhmSecurity.protection.whoCanComeIn')} message={t('xwhmSecurity.protection.doorsNotRead')} onRefresh={onReload} />
    )
  }
  const legend = [
    [DoorOpen, t('xwhmSecurity.protection.everyone'), 'text-ok'],
    [KeyRound, t('xwhmSecurity.protection.chosenAddresses'), 'text-accent'],
    [DoorClosed, t('xwhmSecurity.protection.closed'), 'text-muted'],
  ] as const
  const access = (one: Entrance) => {
    if (one.state === 'look') return t('xwhmSecurity.protection.openCloseIt')
    if (one.state === 'open') return t('xwhmSecurity.protection.everyone')
    if (one.state === 'closed') return t('xwhmSecurity.protection.closed')
    return t('xwhmSecurity.protection.addressCount', { count: one.sources ?? 0 })
  }
  return (
    <>
      <Card>
        <CardHeader className="border-b-0 pb-0" title={t('xwhmSecurity.protection.whoCanComeIn')}
          actions={
            <ul className="flex flex-wrap gap-x-4 gap-y-2 text-[13px] leading-(--ds-lh-13) text-text-2">
              {legend.map(([Icon, label, tone]) => (
                <li key={label} className="flex items-center gap-2"><Icon className={`size-4 ${tone}`} aria-hidden="true" />{label}</li>
              ))}
            </ul>
          } />
        <CardBody>
          <div className="ds-doors">
            {list.map(one => {
              const Icon = ICON[one.state]
              return (
                <button key={`${one.kind}-${one.id}`} type="button" className="ds-door" data-state={one.state} onClick={() => setOpen(one)}>
                  <span aria-hidden="true"><Icon className="size-5" /></span>
                  <strong>{one.ports.map(port => <Bdi key={port}>{port}</Bdi>)}{one.udp && <Bdi>UDP</Bdi>}</strong>
                  <small>{nameOf(one)}</small>
                  <em>{access(one)}</em>
                </button>
              )
            })}
          </div>
        </CardBody>
      </Card>
      {open && <DoorDrawer key={open.id} one={open} name={nameOf(open)} fw={fw} locked={locked} change={change} onClose={() => setOpen(null)} />}
    </>
  )
}

function DoorDrawer({ one, name, fw, locked, change, onClose }: {
  readonly one: Entrance
  readonly name: string
  readonly fw: Firewall
  readonly locked: boolean
  readonly change: Change
  readonly onClose: () => void
}) {
  const { t } = useSecurityText()
  const formId = useId()
  const form = useForm()
  const saved = fw.doors[one.id]
  const [mode, setMode] = useState<DoorMode>(saved?.mode ?? 'open')
  const [text, setText] = useState((saved?.sources ?? []).join('\n'))
  const [busy, setBusy] = useState(false)
  // The revision the drawer was opened on, so a change made meanwhile is refused and not overwritten.
  const [revision] = useState(fw.revision)
  const sources = linesOf(text)
  const wrong = sources.find(source => !isNetwork(source))
  const problem = mode !== 'chosen' ? null
    : wrong ? t('xwhmSecurity.protection.notAnAddress', { value: wrong })
    : sources.length === 0 ? t('xwhmSecurity.protection.nameOneAddress') : null
  const own = fw.session.ip
  const send = async (request: () => Promise<unknown>) => {
    setBusy(true)
    if (await change(request)) onClose()
    setBusy(false)
  }
  const cancel = <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>

  if (one.kind !== 'door' || one.fixed) {
    const rule = one.rule
    return (
      <Drawer open onOpenChange={open => { if (!open) onClose() }} title={name}
        description={<Bdi>{one.ports.join(', ')}{one.udp ? ' UDP' : ' TCP'}</Bdi>}
        footer={rule ? <>
          {cancel}
          <Button variant="danger" loading={busy} disabled={locked}
            onClick={() => void send(() => apiDelete(`/api/firewall/rules/${encodeURIComponent(rule.id)}`, { expectedRevision: revision }))}>
            {t('xwhmSecurity.protection.closePort')}
          </Button>
        </> : <Button variant="secondary" onClick={onClose}>{t('common.close')}</Button>}>
        <div className="space-y-4 text-[14px] leading-(--ds-lh-14) text-text-2">
          {one.state === 'look' && <p>{t('xwhmSecurity.protection.lookHint')}</p>}
          {rule && one.state !== 'look' && <p>{t('xwhmSecurity.protection.ruleHint')}</p>}
          {rule?.source && <p><Bdi className="font-mono font-medium text-text">{rule.source}</Bdi></p>}
          {rule?.comment && <p>{rule.comment}</p>}
          {one.kind === 'door' && <p>{t('xwhmSecurity.protection.fixedHint')}</p>}
          {one.kind === 'passage' && <p>{t('xwhmSecurity.protection.passageHint')}</p>}
        </div>
      </Drawer>
    )
  }
  return (
    <Drawer open onOpenChange={open => { if (!open) onClose() }} title={name} description={<Bdi>{one.ports.join(', ')}</Bdi>}
      footer={<>
        {cancel}
        <Button variant="primary" type="submit" form={formId} loading={busy} disabled={locked}>{t('common.save')}</Button>
      </>}>
      <Form id={formId} form={form} onSubmit={event => {
        event.preventDefault()
        if (problem) return
        void send(() => apiPut(`/api/firewall/doors/${one.id}`, {
          mode, sources: mode === 'chosen' ? sources : saved?.sources ?? [], expectedRevision: revision,
        }))
      }}>
        <div className="ds-form">
          <OptionCards legend={t('xwhmSecurity.protection.whoEnters')} value={mode} onChange={setMode} options={[
            { value: 'open', title: t('xwhmSecurity.protection.everyone'), note: t('xwhmSecurity.protection.everyoneHint') },
            { value: 'chosen', title: t('xwhmSecurity.protection.chosenAddresses'), note: t('xwhmSecurity.protection.chosenHint') },
            {
              value: 'closed', title: t('xwhmSecurity.protection.closed'), disabled: one.id === 'admin',
              note: one.id === 'admin' ? t('xwhmSecurity.protection.adminStays') : t('xwhmSecurity.protection.closedHint'),
            },
          ]} />
          {mode === 'chosen' && (
            <>
              <ListTextareaField label={t('xwhmSecurity.protection.addressesOnePerLine')} value={text} onChange={setText}
                placeholder={'203.0.113.7\n198.51.100.0/24'} error={text ? problem ?? undefined : undefined} rows={6} />
              {own && !sources.includes(own) && (
                <div>
                  <Button variant="secondary" size="sm" leadingIcon={<UserPlus className="size-4" aria-hidden="true" />}
                    onClick={() => setText([...sources, own].join('\n'))}>
                    <span>{t('xwhmSecurity.protection.addMyAddress')} <Bdi>{own}</Bdi></span>
                  </Button>
                </div>
              )}
              {!text && <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.nameOneAddress')}</p>}
            </>
          )}
        </div>
      </Form>
    </Drawer>
  )
}
