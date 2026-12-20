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
  const { locale, text, formatTs } = useSecurityText()
  const { pushToast } = useToast()
  const form = useLiveForm(host ? formOf(host.binding) : null, formOf({
    ports: { xpanel: 2083, xwhm: 2087, xmail: 2096 },
    hosts: { xpanel: null, xwhm: null, xmail: null },
  }))
  const { ports, hosts } = form.values
  const [confirming, setConfirming] = useState(false)
  const [applied, setApplied] = useState<Applied | null>(null)
  const [busy, setBusy] = useState<'confirm' | 'revert' | null>(null)

  if (!host) return <ErrorState tone="warn" message={text('The server agent did not report the panel address.', 'لم يُبلغ وكيل الخادم عن عنوان اللوحة.')} onRetry={() => void onChanged()} />
  if (!host.available) return <ErrorState tone="warn" message={text('The panel address can move only after the panel certificate is set up on this server.', 'لا يمكن نقل عنوان اللوحة إلا بعد إعداد شهادة اللوحة على هذا الخادم.')} />

  const settle = async (action: 'confirm' | 'revert') => {
    if (busy) return
    setBusy(action)
    try {
      await apiPost(`${ROUTE}/${action}`, {})
      setApplied(null)
      await onChanged()
      pushToast({ tone: 'ok', title: action === 'confirm' ? text('New address kept', 'اعتُمد العنوان الجديد') : text('Returning to the previous address', 'تجري العودة إلى العنوان السابق') })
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
            title={text('Confirm the new address', 'أكّد العنوان الجديد')}
            subtitle={deadline && <>{text('Without confirmation the previous address returns at', 'بدون تأكيد يعود العنوان السابق في')} <Bdi>{formatTs(deadline)}</Bdi></>}
            actions={
              <div className="flex flex-wrap gap-2">
                <Button variant="secondary" loading={busy === 'revert'} onClick={() => void settle('revert')}>{text('Return to the previous address', 'العودة إلى العنوان السابق')}</Button>
                <Button variant="primary" loading={busy === 'confirm'} disabled={host.applying} onClick={() => void settle('confirm')}>{text('Keep this address', 'اعتماد هذا العنوان')}</Button>
              </div>
            }
          />
          <CardBody className="space-y-2">
            <p>{text('Open xWHM on the new address, sign in if asked, and confirm from there.', 'افتح xWHM على العنوان الجديد، وسجّل الدخول إن طُلب منك، ثم أكّد من هناك.')}</p>
            {applied && <a className="inline-flex min-h-10 items-center font-medium text-accent" href={`${applied.origins.xwhm}/security/panel-access`}><Bdi>{applied.origins.xwhm}</Bdi></a>}
          </CardBody>
        </Card>
      )}
      <Card>
        <CardHeader title={text('Panel address', 'عنوان اللوحة')} subtitle={text('Leave a name empty to use the server’s own name.', 'اترك الاسم فارغًا لاستخدام اسم الخادم.')} />
        <CardBody className="space-y-4">
          <LiveFormNotice form={form} />
          {LISTENERS.map(name => (
            <div key={name} className="grid grid-cols-[minmax(0,1fr)_112px] gap-4">
              <Field label={text('{name} name', 'اسم {name}', { name: NAMES[name] })}>
                {({ id }) => <Input id={id} technicalLtr disabled={moving} maxLength={253} value={hosts[name]} onChange={event => form.set('hosts', { ...hosts, [name]: event.target.value.trim().toLowerCase() })} />}
              </Field>
              <Field label={text('Port', 'المنفذ')}>
                {({ id }) => <Input id={id} type="number" technicalLtr min={1024} max={65535} disabled={moving} value={ports[name]} onChange={event => form.set('ports', { ...ports, [name]: event.target.value })} />}
              </Field>
            </div>
          ))}
        </CardBody>
        <CardFooter>
          <Button variant="primary" disabled={moving || !form.dirty} onClick={() => setConfirming(true)}>{text('Move the panel', 'نقل اللوحة')}</Button>
        </CardFooter>
      </Card>
      <ConfirmDialog
        open={confirming}
        onOpenChange={setConfirming}
        title={text('Move the panel address', 'نقل عنوان اللوحة')}
        description={text('Open sessions on the old address end. You have two minutes to confirm on the new one; otherwise the old address returns.', 'تنتهي الجلسات المفتوحة على العنوان القديم. لديك دقيقتان للتأكيد على العنوان الجديد، وإلا عاد العنوان القديم.')}
        targetLabel={`xWHM :${ports.xwhm}`}
        requireTypedTarget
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
