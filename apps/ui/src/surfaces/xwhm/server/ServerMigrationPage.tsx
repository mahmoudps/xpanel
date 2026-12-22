import { ArrowRight, KeyRound, Play, RefreshCw, RotateCcw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Link } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Dialog,
  EmptyState,
  ErrorState,
  Field,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  extractErrorInfo,
  formatTimestamp,
  sectionLabel,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { InplaceMigrations } from './InplaceMigrations.tsx'
import { TRANSFER_SETUP_STATES, TransferSessionWizard, type TransferSessionEntry } from './TransferSessionWizard.tsx'
import { TRANSFER_FINAL_STATES, TransferRunPanel, sessionStateTone } from './TransferRunPanel.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface MigrationNode {
  readonly id: string
  readonly label: string
  readonly hostname: string
  readonly port: number
  // This server lets the node read its accounts and settings until then.
  readonly migrationGrant: { readonly expiresAt: string; readonly standing: boolean; readonly grantedAt: string } | null
  // The node lets this server migrate from it until then.
  readonly migrationReceived: { readonly expiresAt: string } | null
}

interface SettingsPreview {
  readonly digest: string
  readonly sections: readonly { readonly id: string; readonly changed: boolean; readonly valid: boolean; readonly sourceDefault: boolean }[]
  readonly lastApplied: { readonly version: number; readonly appliedAt: string; readonly sections: readonly string[] } | null
}

interface WorkspaceResponse {
  readonly sessions: readonly TransferSessionEntry[]
  readonly capabilities: { readonly discover: boolean; readonly execute: boolean }
}

const GRANT_WINDOWS = ['1', '24', '168', 'standing'] as const

function windowLabel(locale: LocaleCode, w: string): string {
  switch (w) {
    case '1': return translate(locale, 'xwhmServer.serverMigration.oneHour')
    case '24': return translate(locale, 'xwhmServer.serverMigration.oneDay')
    case '168': return translate(locale, 'xwhmServer.serverMigration.sevenDays')
    default: return translate(locale, 'xwhmServer.serverMigration.untilIWithdraw')
  }
}

const nodeUrl = (n: MigrationNode) => `https://${n.hostname}:${n.port}`

/** Moves one, several or all accounts and the portable server settings from a linked xPanel server. */
export default function ServerMigrationPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()
  const { data, loading, error: loadError, reload } = useLiveResource(async (signal) => {
    const [nodes, workspace, plans] = await Promise.all([
      apiGet<{ config: { nodes: readonly MigrationNode[] } }>('/api/server/nodes', { signal }),
      apiGet<WorkspaceResponse>('/api/transfers/sessions', { signal }),
      apiGet<{ plans: readonly { readonly name: string }[] }>('/api/plans', { signal }),
    ])
    return { nodes: nodes.config.nodes, workspace, plans: plans.plans.map(p => p.name) }
  })
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const nodes = useMemo(() => data?.nodes ?? [], [data])
  const sessions = useMemo(() => data?.workspace.sessions ?? [], [data])

  const [chosenId, setChosenId] = useState('')
  const chosen = nodes.find(n => n.id === chosenId) ?? nodes.find(n => n.migrationReceived) ?? null
  // The newest session from the chosen node; sessions are listed newest first.
  const session = chosen ? sessions.find(s => s.summary.source === nodeUrl(chosen)) ?? null : null

  const [busy, setBusy] = useState(false)
  const [grantFor, setGrantFor] = useState<MigrationNode | null>(null)
  const [grantWindow, setGrantWindow] = useState<string>('24')
  const [withdrawFor, setWithdrawFor] = useState<MigrationNode | null>(null)
  const [preview, setPreview] = useState<{ readonly nodeId: string; readonly value: SettingsPreview } | null>(null)
  const [picked, setPicked] = useState<readonly string[]>([])
  const [rollbackOpen, setRollbackOpen] = useState(false)

  const fail = (title: string, err: unknown) => {
    const info = extractErrorInfo(err, locale)
    pushToast({ title, description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
  }

  const startMigration = async (node: MigrationNode) => {
    setBusy(true)
    setChosenId(node.id)
    try {
      const res = await apiPost<{ session: { id: string }; revision: string }>('/api/transfers/sessions', {
        auth: { kind: 'node', nodeId: node.id },
        live: false,
      })
      await apiPatch(`/api/transfers/sessions/${res.session.id}`, { expectedRevision: res.revision, action: 'discover' })
      pushToast({ title: translate(locale, 'xwhmServer.serverMigration.sourceServerRead'), tone: 'ok' })
    } catch (err) {
      fail(translate(locale, 'xwhmServer.serverMigration.migrationDidNotStart'), err)
    } finally {
      setBusy(false)
      await reload()
    }
  }

  const grant = async () => {
    if (!grantFor) return
    setBusy(true)
    try {
      await apiPost(`/api/server/nodes/${grantFor.id}/migration-grant`, grantWindow === 'standing' ? { standing: true } : { hours: Number(grantWindow) })
      pushToast({ title: translate(locale, 'xwhmServer.serverMigration.migrationAllowed'), tone: 'ok' })
      setGrantFor(null)
    } catch (err) {
      fail(translate(locale, 'xwhmServer.serverMigration.migrationNotAllowed'), err)
    } finally {
      setBusy(false)
      await reload()
    }
  }

  const withdraw = async (node: MigrationNode) => {
    try {
      const res = await apiDelete<{ peerNotified: boolean }>(`/api/server/nodes/${node.id}/migration-grant`)
      pushToast({
        title: translate(locale, 'xwhmServer.serverMigration.migrationAccessWithdrawn'),
        description: res.peerNotified ? undefined : translate(locale, 'xwhmServer.serverMigration.otherServerDidNotAnswer'),
        tone: res.peerNotified ? 'ok' : 'warn',
      })
    } catch (err) {
      fail(translate(locale, 'xwhmServer.serverMigration.accessNotWithdrawn'), err)
    } finally {
      await reload()
    }
  }

  const compareSettings = async (node: MigrationNode) => {
    setBusy(true)
    try {
      const value = await apiGet<SettingsPreview>(`/api/transfers/server-settings/${node.id}`)
      setPreview({ nodeId: node.id, value })
      setPicked(value.sections.filter(s => s.changed && s.valid).map(s => s.id))
    } catch (err) {
      fail(translate(locale, 'xwhmServer.serverMigration.settingsCouldNotRead'), err)
    } finally {
      setBusy(false)
    }
  }

  const takeSettings = async (node: MigrationNode, digest: string) => {
    setBusy(true)
    try {
      await apiPost(`/api/transfers/server-settings/${node.id}`, { sections: picked, digest })
      pushToast({ title: translate(locale, 'xwhmServer.serverMigration.serverSettingsTaken'), tone: 'ok' })
    } catch (err) {
      fail(translate(locale, 'xwhmServer.serverMigration.settingsNotTaken'), err)
    } finally {
      setBusy(false)
      await compareSettings(node)
    }
  }

  const rollbackSettings = async (node: MigrationNode, version: number) => {
    try {
      await apiDelete(`/api/transfers/server-settings/${node.id}`, { version, overwrite: false })
      pushToast({ title: translate(locale, 'xwhmServer.serverMigration.previousSettingsBack'), tone: 'ok' })
    } catch (err) {
      fail(translate(locale, 'xwhmServer.serverMigration.settingsNotPutBack'), err)
    } finally {
      await compareSettings(node)
    }
  }

  const columns: DataTableColumn<MigrationNode>[] = [
    {
      id: 'server',
      header: translate(locale, 'xwhmServer.serverMigration.server'),
      cell: n => (
        <div>
          <div className="font-medium">{n.label}</div>
          <div className="text-[12px] text-muted font-mono"><Bdi>{`${n.hostname}:${n.port}`}</Bdi></div>
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'from',
      header: translate(locale, 'xwhmServer.serverMigration.migrateHere'),
      cell: n => n.migrationReceived ? (
        <div className="space-y-1">
          <StatusBadge tone="ok" label={translate(locale, 'xwhmServer.serverMigration.allowed')} />
          <p className="text-[12px] text-muted">
            {translate(locale, 'xwhmServer.serverMigration.until')} <Bdi>{formatTimestamp(n.migrationReceived.expiresAt, locale)}</Bdi>
          </p>
        </div>
      ) : (
        <div className="space-y-1">
          <StatusBadge tone="neutral" label={translate(locale, 'xwhmServer.serverMigration.notAllowedYet')} />
          <p className="text-[12px] text-muted">
            {translate(locale, 'xwhmServer.serverMigration.allowServerSamePage')}
          </p>
        </div>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'to',
      header: translate(locale, 'xwhmServer.serverMigration.mayMigrateHere'),
      cell: n => n.migrationGrant ? (
        <div className="space-y-1">
          <StatusBadge tone="warn" label={n.migrationGrant.standing ? translate(locale, 'xwhmServer.serverMigration.untilWithdrawn') : translate(locale, 'xwhmServer.serverMigration.allowed')} />
          {!n.migrationGrant.standing && (
            <p className="text-[12px] text-muted">
              {translate(locale, 'xwhmServer.serverMigration.until')} <Bdi>{formatTimestamp(n.migrationGrant.expiresAt, locale)}</Bdi>
            </p>
          )}
        </div>
      ) : <StatusBadge tone="neutral" label={translate(locale, 'common.no')} />,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: n => (
        <div className="inline-flex flex-wrap justify-end gap-2">
          {n.migrationReceived && (
            <Button size="sm" variant={chosen?.id === n.id ? 'primary' : 'secondary'} onClick={() => setChosenId(n.id)}>
              {translate(locale, 'xwhmServer.common.open')}
            </Button>
          )}
          {n.migrationGrant ? (
            <Button size="sm" variant="ghost" onClick={() => setWithdrawFor(n)}>
              {translate(locale, 'xwhmServer.serverMigration.withdrawAccess')}
            </Button>
          ) : (
            <Button size="sm" variant="ghost" leadingIcon={<KeyRound className="size-4" />} onClick={() => { setGrantWindow('24'); setGrantFor(n) }}>
              {translate(locale, 'xwhmServer.serverMigration.allowMigrationHere')}
            </Button>
          )}
        </div>
      ),
    },
  ]

  const settings = chosen && preview?.nodeId === chosen.id ? preview.value : null
  const sessionDone = session && TRANSFER_FINAL_STATES.includes(session.session.state)

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          { id: 'refresh', label: t('common.refresh'), icon: <RefreshCw className="size-4" />, onSelect: () => void reload() },
        ]}
      />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void reload()} />
      ) : loading && !data ? (
        <Skeleton heightClass="h-64" />
      ) : nodes.length === 0 ? (
        <EmptyState
          title={translate(locale, 'xwhmServer.common.noLinkedServers')}
          description={translate(locale, 'xwhmServer.serverMigration.linkOldXpanelServerUnder')}
          action={
            <Link to="/whm/server/nodes" className="ds-btn ds-btn--primary">
              <span>{translate(locale, 'xwhmServer.serverMigration.openServerNodes')}</span>
              <ArrowRight className="size-4 rtl:-scale-x-100" aria-hidden="true" />
            </Link>
          }
        />
      ) : (
        <>
          <DataTable
            rows={nodes}
            columns={columns}
            getRowId={n => n.id}
            getRowLabel={n => n.label}
            searchable={nodes.length > 10}
            emptyTitle={translate(locale, 'xwhmServer.common.noLinkedServers')}
          />

          {chosen?.migrationReceived && (
            <>
              {(!session || sessionDone) && (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.serverMigration.migrateLabel', { label: chosen.label })}
                    subtitle={translate(locale, 'xwhmServer.serverMigration.readsSourceAccountsChooseOne')}
                    actions={session && <StatusBadge tone={sessionStateTone(session.session.state)} label={stateLabel(locale, session.session.state)} />}
                  />
                  <CardBody>
                    <Button
                      variant="primary"
                      leadingIcon={<Play className="size-4" />}
                      loading={busy}
                      disabled={busy || !data?.workspace.capabilities.discover}
                      onClick={() => void startMigration(chosen)}
                    >
                      {session ? translate(locale, 'xwhmServer.serverMigration.startNewMigration') : translate(locale, 'xwhmServer.serverMigration.readSourceServer')}
                    </Button>
                  </CardBody>
                </Card>
              )}

              {session && TRANSFER_SETUP_STATES.includes(session.session.state) && (
                <TransferSessionWizard
                  key={session.session.id}
                  entry={session}
                  locale={locale}
                  canDiscover={data?.workspace.capabilities.discover ?? false}
                  canRun={data?.workspace.capabilities.execute ?? false}
                  localPlans={data?.plans ?? []}
                  onChanged={reload}
                />
              )}
              {session && !TRANSFER_SETUP_STATES.includes(session.session.state) && (
                <TransferRunPanel key={session.session.id} entry={session} locale={locale} onChanged={reload} />
              )}

              <Card>
                <CardHeader
                  title={translate(locale, 'xwhmServer.serverMigration.serverSettings')}
                  subtitle={translate(locale, 'xwhmServer.serverMigration.comparePortableSettingsSourceServer')}
                  actions={
                    <Button variant="secondary" size="sm" loading={busy} disabled={busy} onClick={() => void compareSettings(chosen)}>
                      {settings ? translate(locale, 'xwhmServer.serverMigration.compareAgain') : translate(locale, 'xwhmServer.serverMigration.compareSettings')}
                    </Button>
                  }
                />
                {settings && (
                  <CardBody className="space-y-4">
                    <ul className="grid grid-cols-1 sm:grid-cols-2 gap-4 p-0 list-none">
                      {settings.sections.map(s => {
                        const can = s.changed && s.valid
                        return (
                          <li key={s.id}>
                            <label className={`flex items-start gap-2 rounded-control border border-line p-4 ${can ? 'cursor-pointer' : 'opacity-70'}`}>
                              <input
                                type="checkbox"
                                className="size-4 mt-0.5 accent-accent"
                                disabled={!can}
                                checked={picked.includes(s.id)}
                                onChange={() => setPicked(p => p.includes(s.id) ? p.filter(x => x !== s.id) : [...p, s.id])}
                              />
                              <span className="space-y-1">
                                <span className="block text-sm font-medium text-text">{sectionLabel(locale, s.id)}</span>
                                <StatusBadge
                                  tone={!s.valid ? 'bad' : s.changed ? 'info' : 'ok'}
                                  label={!s.valid
                                    ? translate(locale, 'xwhmServer.serverMigration.notValidHere')
                                    : !s.changed
                                      ? translate(locale, 'xwhmServer.serverMigration.sameHere')
                                      : s.sourceDefault
                                        ? translate(locale, 'xwhmServer.serverMigration.defaultsSource')
                                        : translate(locale, 'xwhmServer.serverMigration.differs')}
                                />
                              </span>
                            </label>
                          </li>
                        )
                      })}
                    </ul>
                    <p className="text-sm text-muted">
                      {translate(locale, 'xwhmServer.serverMigration.moveFirewallRulesExportImport')}
                    </p>
                    <div className="flex flex-wrap items-center gap-4">
                      <Button variant="primary" loading={busy} disabled={busy || picked.length === 0} onClick={() => void takeSettings(chosen, settings.digest)}>
                        {translate(locale, 'xwhmServer.serverMigration.takeChosenSettings')}
                      </Button>
                      {settings.lastApplied && (
                        <>
                          <span className="text-sm text-muted">
                            {translate(locale, 'xwhmServer.serverMigration.lastTaken')} <Bdi>{formatTimestamp(settings.lastApplied.appliedAt, locale)}</Bdi>
                          </span>
                          <Button variant="ghost" leadingIcon={<RotateCcw className="size-4" />} disabled={busy} onClick={() => setRollbackOpen(true)}>
                            {translate(locale, 'xwhmServer.serverMigration.putPreviousSettingsBack')}
                          </Button>
                        </>
                      )}
                    </div>
                  </CardBody>
                )}
              </Card>

              <ConfirmDialog
                open={rollbackOpen}
                onOpenChange={setRollbackOpen}
                title={translate(locale, 'xwhmServer.serverMigration.putPreviousSettingsBack')}
                description={translate(locale, 'xwhmServer.serverMigration.settingsLastTakeReplacedCome')}
                confirmLabel={translate(locale, 'xwhmServer.serverMigration.putBack')}
                onConfirm={async () => {
                  if (settings?.lastApplied) await rollbackSettings(chosen, settings.lastApplied.version)
                }}
              />
            </>
          )}
        </>
      )}

      <InplaceMigrations locale={locale} />

      <Dialog
        open={grantFor !== null}
        onOpenChange={open => { if (!open) setGrantFor(null) }}
        title={translate(locale, 'xwhmServer.serverMigration.allowMigrationHere')}
        description={translate(locale, 'xwhmServer.serverMigration.labelReadAccountsHereCopy', { label: grantFor?.label ?? '' })}
        footer={
          <>
            <Button variant="ghost" onClick={() => setGrantFor(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={busy} disabled={busy} onClick={() => void grant()}>
              {translate(locale, 'xwhmServer.serverMigration.allow')}
            </Button>
          </>
        }
      >
        <Field label={translate(locale, 'xwhmServer.serverMigration.howLong')}>
          {({ id }) => (
            <Select
              id={id}
              value={grantWindow}
              onValueChange={setGrantWindow}
              options={GRANT_WINDOWS.map(w => ({ value: w, label: windowLabel(locale, w) }))}
            />
          )}
        </Field>
      </Dialog>

      <ConfirmDialog
        open={withdrawFor !== null}
        onOpenChange={open => { if (!open) setWithdrawFor(null) }}
        title={translate(locale, 'xwhmServer.serverMigration.withdrawMigrationAccess')}
        description={translate(locale, 'xwhmServer.serverMigration.labelNoLongerReadAccounts', { label: withdrawFor?.label ?? '' })}
        targetLabel={withdrawFor?.label}
        confirmLabel={translate(locale, 'xwhmServer.serverMigration.withdraw')}
        destructive
        onConfirm={async () => { if (withdrawFor) await withdraw(withdrawFor) }}
      />
    </div>
  )
}
