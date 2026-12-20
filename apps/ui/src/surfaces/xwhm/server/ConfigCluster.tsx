import { useEffect, useState } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { bi, extractErrorInfo } from './shared.tsx'

const CLUSTER = '/api/server/cluster'
const PUSH_REFRESH_MS = 3000

interface Push {
  readonly state: 'pushing' | 'applied' | 'failed' | 'rolled_back' | 'interrupted'
  readonly at: string
  readonly reason: string | null
}

interface Version {
  readonly number: number
  readonly createdAt: string
  readonly actor: string
  readonly note: string
  readonly sections: readonly string[]
  readonly pushes: Readonly<Record<string, Push>>
}

interface Cluster {
  readonly revision: string
  readonly sections: readonly string[]
  readonly members: readonly string[]
  readonly nodes: readonly { readonly id: string; readonly label: string; readonly hostname: string }[]
  readonly versions: readonly Version[]
}

const TONES: Readonly<Record<Push['state'], StatusTone>> = { pushing: 'info', applied: 'ok', failed: 'bad', rolled_back: 'neutral', interrupted: 'warn' }

function sectionName(locale: LocaleCode, id: string): string {
  switch (id) {
    case 'tweak-settings': return bi(locale, 'Tweak settings', 'إعدادات الضبط')
    case 'update-preferences': return bi(locale, 'Update preferences', 'تفضيلات التحديث')
    case 'maintenance-schedule': return bi(locale, 'Maintenance schedule', 'جدول الصيانة')
    case 'sign-in-policy': return bi(locale, 'Sign-in policy', 'سياسة الدخول')
    default: return id
  }
}

/** Saves settings of this server as a version and applies it on the chosen linked servers. */
export function ConfigCluster() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, loading, reload } = useLiveResource(signal => apiGet<Cluster>(CLUSTER, { signal }))
  const members = useLiveForm(data && { ids: data.members, revision: data.revision }, { ids: [] as readonly string[], revision: '' })
  const [sections, setSections] = useState<readonly string[]>([])
  const [note, setNote] = useState('')
  const [busy, setBusy] = useState<'members' | 'version' | null>(null)
  const [pushing, setPushing] = useState<Version | null>(null)
  const [undo, setUndo] = useState<{ readonly version: Version; readonly member: string; readonly overwrite: boolean } | null>(null)

  const running = data?.versions.some(version => Object.values(version.pushes).some(push => push.state === 'pushing')) ?? false
  useEffect(() => {
    if (!running) return
    const timer = setInterval(() => void reload(), PUSH_REFRESH_MS)
    return () => clearInterval(timer)
  }, [running, reload])

  if (loading && !data) return <Skeleton heightClass="h-56" />
  if (error || !data) return <ErrorState message={error ? extractErrorInfo(error, locale).message : t('states.errorDefaultBody')} onRetry={reload} />
  if (data.nodes.length === 0) {
    return (
      <Card>
        <EmptyState
          title={bi(locale, 'No linked servers', 'لا توجد خوادم مرتبطة')}
          description={bi(locale, 'Link a server first, then send it the settings of this one.', 'اربط خادماً أولاً، ثم أرسل إليه إعدادات هذا الخادم.')}
        />
      </Card>
    )
  }

  const nodeName = (id: string) => data.nodes.find(node => node.id === id)?.hostname ?? id
  const toggle = (list: readonly string[], id: string, on: boolean) => (on ? [...list, id] : list.filter(item => item !== id))

  const run = async (what: 'members' | 'version', work: () => Promise<unknown>, done: string) => {
    setBusy(what)
    try {
      await work()
      await reload()
      pushToast({ tone: 'ok', title: done })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({ tone: parsed.unknownOutcome ? 'warn' : 'bad', title: bi(locale, 'The change was not saved', 'لم يُحفظ التغيير'), description: parsed.message })
    } finally {
      setBusy(null)
    }
  }

  const columns: DataTableColumn<Version>[] = [
    {
      id: 'number',
      header: bi(locale, 'Version', 'الإصدار'),
      cell: row => (
        <div>
          <div className="font-medium text-text">{formatNumber(row.number, locale)}{row.note && <> · <span dir="auto">{row.note}</span></>}</div>
          <div className="text-[13px] text-muted"><Bdi>{formatDateTime(row.createdAt, locale)}</Bdi> · <Bdi>{row.actor}</Bdi></div>
        </div>
      ),
      mobileRole: 'primary',
    },
    { id: 'sections', header: bi(locale, 'Settings', 'الإعدادات'), cell: row => row.sections.map(id => sectionName(locale, id)).join(locale === 'ar' ? '، ' : ', ') },
    {
      id: 'pushes',
      header: bi(locale, 'Servers', 'الخوادم'),
      cell: (row) => {
        const entries = Object.entries(row.pushes)
        if (entries.length === 0) return <span className="text-muted">{bi(locale, 'Not sent', 'لم يُرسل')}</span>
        return (
          <ul className="space-y-2">
            {entries.map(([id, push]) => (
              <li key={id} className="flex flex-wrap items-center gap-2">
                <Bdi className="font-mono text-[13px]">{nodeName(id)}</Bdi>
                <StatusBadge tone={TONES[push.state]} label={stateLabel(locale, push.state)} />
                {push.reason && <span className="text-[13px] text-muted">{stateLabel(locale, push.reason)}</span>}
              </li>
            ))}
          </ul>
        )
      },
    },
    {
      id: 'actions',
      header: t('common.actions'),
      cell: row => (
        <ActionMenu
          label={t('common.actions')}
          items={[
            { id: 'push', label: bi(locale, 'Send to members', 'إرسال إلى الأعضاء'), disabled: data.members.length === 0 || running, onSelect: () => setPushing(row) },
            ...Object.entries(row.pushes).filter(([, push]) => push.state === 'applied').flatMap(([id]) => [false, true].map(overwrite => ({
              id: `undo-${id}-${overwrite}`,
              label: overwrite
                ? bi(locale, `Undo on ${nodeName(id)}, with later changes`, `تراجع على ${nodeName(id)} مع التغييرات اللاحقة`)
                : bi(locale, `Undo on ${nodeName(id)}`, `تراجع على ${nodeName(id)}`),
              destructive: true,
              onSelect: () => setUndo({ version: row, member: id, overwrite }),
            }))),
          ]}
        />
      ),
    },
  ]

  return (
    <div className="space-y-6">
      <div className="grid grid-cols-1 gap-6 lg:grid-cols-2">
        <Card>
          <CardHeader title={bi(locale, 'Members', 'الأعضاء')} subtitle={bi(locale, 'Linked servers that receive settings from this one.', 'الخوادم المرتبطة التي تستقبل الإعدادات من هذا الخادم.')} />
          <CardBody className="ds-form">
            <LiveFormNotice form={members} />
            {data.nodes.map(node => (
              <Switch
                key={node.id}
                label={node.label === node.hostname ? node.hostname : `${node.label} (${node.hostname})`}
                checked={members.values.ids.includes(node.id)}
                onCheckedChange={on => members.set('ids', toggle(members.values.ids, node.id, on))}
              />
            ))}
          </CardBody>
          <CardFooter>
            <Button
              variant="primary"
              loading={busy === 'members'}
              disabled={!members.dirty}
              onClick={() => void run('members', async () => {
                await apiPut(`${CLUSTER}/members`, { members: members.values.ids, expectedRevision: members.values.revision })
                members.markSaved()
              }, bi(locale, 'Members saved', 'تم حفظ الأعضاء'))}
            >
              {t('common.save')}
            </Button>
          </CardFooter>
        </Card>
        <Card>
          <CardHeader title={bi(locale, 'New version', 'إصدار جديد')} subtitle={bi(locale, 'A copy of the chosen settings as they are now.', 'نسخة من الإعدادات المختارة كما هي الآن.')} />
          <CardBody className="ds-form">
            {data.sections.map(id => (
              <Switch key={id} label={sectionName(locale, id)} checked={sections.includes(id)} onCheckedChange={on => setSections(toggle(sections, id, on))} />
            ))}
            <Field label={bi(locale, 'Note', 'ملاحظة')}>
              {({ id }) => <Input id={id} dir="auto" maxLength={200} value={note} onChange={event => setNote(event.target.value)} />}
            </Field>
          </CardBody>
          <CardFooter>
            <Button
              variant="primary"
              loading={busy === 'version'}
              disabled={sections.length === 0}
              onClick={() => void run('version', async () => {
                await apiPost(`${CLUSTER}/versions`, { sections, note: note.trim() })
                setSections([])
                setNote('')
              }, bi(locale, 'Version created', 'تم إنشاء الإصدار'))}
            >
              {bi(locale, 'Create version', 'إنشاء إصدار')}
            </Button>
          </CardFooter>
        </Card>
      </div>

      <DataTable
        rows={[...data.versions]}
        columns={columns}
        getRowId={row => String(row.number)}
        getRowLabel={row => bi(locale, `Version ${formatNumber(row.number, locale)}`, `الإصدار ${formatNumber(row.number, locale)}`)}
        emptyTitle={bi(locale, 'No versions yet', 'لا توجد إصدارات بعد')}
        emptyDescription={bi(locale, 'Create a version, then send it to the members.', 'أنشئ إصداراً ثم أرسله إلى الأعضاء.')}
      />

      <ConfirmDialog
        open={pushing !== null}
        onOpenChange={(open) => { if (!open) setPushing(null) }}
        title={bi(locale, 'Send settings to members', 'إرسال الإعدادات إلى الأعضاء')}
        description={bi(
          locale,
          `These servers replace their own settings with this version: ${data.members.map(nodeName).join(', ')}. Each keeps what it had, so you can undo.`,
          `تستبدل هذه الخوادم إعداداتها بهذا الإصدار: ${data.members.map(nodeName).join('، ')}. يحتفظ كل خادم بما كان لديه ليمكنك التراجع.`,
        )}
        destructive
        confirmLabel={bi(locale, 'Send', 'إرسال')}
        onConfirm={async () => {
          if (!pushing) return
          await apiPost(`${CLUSTER}/versions/${pushing.number}/push`, { members: data.members })
          await reload()
        }}
      />

      <ConfirmDialog
        open={undo !== null}
        onOpenChange={(open) => { if (!open) setUndo(null) }}
        title={bi(locale, 'Undo on this server', 'التراجع على هذا الخادم')}
        description={undo?.overwrite
          ? bi(locale, 'The server goes back to the settings it had before this version. Changes made there since are lost.', 'يعود الخادم إلى الإعدادات التي كانت لديه قبل هذا الإصدار، وتُفقد التغييرات التي جرت هناك بعده.')
          : bi(locale, 'The server goes back to the settings it had before this version. It refuses if they were changed there since.', 'يعود الخادم إلى الإعدادات التي كانت لديه قبل هذا الإصدار، ويرفض ذلك إذا تغيّرت هناك بعده.')}
        targetLabel={undo ? nodeName(undo.member) : undefined}
        destructive
        confirmLabel={bi(locale, 'Undo', 'تراجع')}
        onConfirm={async () => {
          if (!undo) return
          await apiPost(`${CLUSTER}/versions/${undo.version.number}/rollback`, { member: undo.member, overwrite: undo.overwrite })
          await reload()
        }}
      />
    </div>
  )
}
