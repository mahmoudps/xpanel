import { useEffect, useState } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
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
import { formatDateTime } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { extractErrorInfo, sectionLabel } from './shared.tsx'
import './messages.ts'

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
          title={translate(locale, 'xwhmServer.common.noLinkedServers')}
          description={translate(locale, 'xwhmServer.configCluster.linkServerFirstSendSettings')}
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
      pushToast({ tone: parsed.unknownOutcome ? 'warn' : 'bad', title: translate(locale, 'xwhmServer.configCluster.changeNotSaved'), description: parsed.message })
    } finally {
      setBusy(null)
    }
  }

  const columns: DataTableColumn<Version>[] = [
    {
      id: 'number',
      header: translate(locale, 'xwhmServer.configCluster.version'),
      cell: row => (
        <div>
          <div className="font-medium text-text">{row.number}{row.note && <> · <span dir="auto">{row.note}</span></>}</div>
          <div className="text-[13px] text-muted"><Bdi>{formatDateTime(row.createdAt, locale)}</Bdi> · <Bdi>{row.actor}</Bdi></div>
        </div>
      ),
      mobileRole: 'primary',
    },
    { id: 'sections', header: translate(locale, 'xwhmServer.configCluster.settings'), cell: row => row.sections.map(id => sectionLabel(locale, id)).join(translate(locale, 'common.listSeparator')) },
    {
      id: 'pushes',
      header: translate(locale, 'xwhmServer.configCluster.servers'),
      cell: (row) => {
        const entries = Object.entries(row.pushes)
        if (entries.length === 0) return <span className="text-muted">{translate(locale, 'xwhmServer.configCluster.notSent')}</span>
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
  ]

  const rowActions: readonly RowAction<Version>[] = [
    {
      id: 'menu',
      action: row => (
        <ActionMenu
          label={t('common.actions')}
          items={[
            { id: 'push', label: translate(locale, 'xwhmServer.configCluster.sendMembers'), disabled: data.members.length === 0 || running, onSelect: () => setPushing(row) },
            ...Object.entries(row.pushes).filter(([, push]) => push.state === 'applied').flatMap(([id]) => [false, true].map(overwrite => ({
              id: `undo-${id}-${overwrite}`,
              label: overwrite
                ? translate(locale, 'xwhmServer.configCluster.undoNodeLaterChanges', { node: nodeName(id) })
                : translate(locale, 'xwhmServer.configCluster.undoNode', { node: nodeName(id) }),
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
      <Columns split="4:8">
        <Card>
          <CardHeader title={translate(locale, 'xwhmServer.configCluster.members')} subtitle={translate(locale, 'xwhmServer.configCluster.linkedServersReceiveSettingsOne')} />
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
              }, translate(locale, 'xwhmServer.configCluster.membersSaved'))}
            >
              {t('common.save')}
            </Button>
          </CardFooter>
        </Card>
        <Card>
          <CardHeader title={translate(locale, 'xwhmServer.configCluster.newVersion')} subtitle={translate(locale, 'xwhmServer.configCluster.copyChosenSettingsTheyNow')} />
          <CardBody className="ds-form">
            <div className="grid grid-cols-1 gap-x-8 gap-y-1 sm:grid-cols-2 @min-[60rem]/page:grid-cols-3">
              {data.sections.map(id => (
                <Switch key={id} label={sectionLabel(locale, id)} checked={sections.includes(id)} onCheckedChange={on => setSections(toggle(sections, id, on))} />
              ))}
            </div>
            <Field label={translate(locale, 'xwhmServer.configCluster.note')}>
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
              }, translate(locale, 'xwhmServer.configCluster.versionCreated'))}
            >
              {translate(locale, 'xwhmServer.configCluster.createVersion')}
            </Button>
          </CardFooter>
        </Card>
      </Columns>

      <DataTable
        rows={[...data.versions]}
        columns={columns}
        rowActions={rowActions}
        getRowId={row => String(row.number)}
        getRowLabel={row => translate(locale, 'xwhmServer.configCluster.versionNumber', { number: String(row.number) })}
        emptyTitle={translate(locale, 'xwhmServer.configCluster.noVersionsYet')}
        emptyDescription={translate(locale, 'xwhmServer.configCluster.createVersionSendMembers')}
      />

      <ConfirmDialog
        targetLabel={pushing ? translate(locale, 'xwhmServer.configCluster.versionNumber', { number: String(pushing.number) }) : ''}
        reversible
        open={pushing !== null}
        onOpenChange={(open) => { if (!open) setPushing(null) }}
        title={translate(locale, 'xwhmServer.configCluster.sendSettingsMembers')}
        description={translate(locale, 'xwhmServer.configCluster.serversReplaceTheirOwnSettings', { map: data.members.map(nodeName).join(translate(locale, 'common.listSeparator')) })}
        destructive
        confirmLabel={translate(locale, 'xwhmServer.configCluster.send')}
        onConfirm={async () => {
          if (!pushing) return
          await apiPost(`${CLUSTER}/versions/${pushing.number}/push`, { members: data.members })
          await reload()
        }}
      />

      <ConfirmDialog
        reversible={false}
        open={undo !== null}
        onOpenChange={(open) => { if (!open) setUndo(null) }}
        title={translate(locale, 'xwhmServer.configCluster.undoServer')}
        description={undo?.overwrite
          ? translate(locale, 'xwhmServer.configCluster.serverGoesBackSettingsHad')
          : translate(locale, 'xwhmServer.configCluster.serverGoesBackSettingsHadBefore')}
        targetLabel={undo ? nodeName(undo.member) : ''}
        destructive
        confirmLabel={translate(locale, 'common.undo')}
        onConfirm={async () => {
          if (!undo) return
          await apiPost(`${CLUSTER}/versions/${undo.version.number}/rollback`, { member: undo.member, overwrite: undo.overwrite })
          await reload()
        }}
      />
    </div>
  )
}
