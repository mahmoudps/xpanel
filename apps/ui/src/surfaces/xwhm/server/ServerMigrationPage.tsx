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
  bi,
  extractErrorInfo,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { TRANSFER_SETUP_STATES, TransferSessionWizard, type TransferSessionEntry } from './TransferSessionWizard.tsx'
import { TRANSFER_FINAL_STATES, TransferRunPanel, sessionStateTone } from './TransferRunPanel.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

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
    case '1': return bi(locale, 'One hour', 'ساعة واحدة')
    case '24': return bi(locale, 'One day', 'يوم واحد')
    case '168': return bi(locale, 'Seven days', 'سبعة أيام')
    default: return bi(locale, 'Until I withdraw it', 'حتى أسحبه')
  }
}

function sectionLabel(locale: LocaleCode, id: string): string {
  switch (id) {
    case 'tweak-settings': return bi(locale, 'Panel settings', 'إعدادات اللوحة')
    case 'update-preferences': return bi(locale, 'Update preferences', 'تفضيلات التحديث')
    case 'maintenance-schedule': return bi(locale, 'Maintenance schedule', 'جدول الصيانة')
    case 'sign-in-policy': return bi(locale, 'Sign-in policy', 'سياسة تسجيل الدخول')
    case 'feature-lists': return bi(locale, 'Feature lists', 'قوائم الميزات')
    case 'plans': return bi(locale, 'Hosting plans', 'خطط الاستضافة')
    case 'php-defaults': return bi(locale, 'PHP defaults', 'إعدادات PHP الافتراضية')
    case 'web-defaults': return bi(locale, 'Web server defaults', 'إعدادات خادم الويب الافتراضية')
    case 'mail-policy': return bi(locale, 'Mail and spam settings', 'إعدادات البريد والبريد المزعج')
    case 'backup-schedule': return bi(locale, 'Backup schedule and retention', 'جدول النسخ الاحتياطي ومدة الاحتفاظ')
    case 'branding': return bi(locale, 'Branding and default theme', 'الهوية البصرية والسمة الافتراضية')
    default: return id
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
      pushToast({ title: bi(locale, 'The source server was read', 'تمت قراءة الخادم المصدر'), tone: 'ok' })
    } catch (err) {
      fail(bi(locale, 'The migration did not start', 'لم يبدأ الترحيل'), err)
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
      pushToast({ title: bi(locale, 'Migration allowed', 'تم السماح بالترحيل'), tone: 'ok' })
      setGrantFor(null)
    } catch (err) {
      fail(bi(locale, 'Migration was not allowed', 'لم يُسمح بالترحيل'), err)
    } finally {
      setBusy(false)
      await reload()
    }
  }

  const withdraw = async (node: MigrationNode) => {
    try {
      const res = await apiDelete<{ peerNotified: boolean }>(`/api/server/nodes/${node.id}/migration-grant`)
      pushToast({
        title: bi(locale, 'Migration access withdrawn', 'تم سحب صلاحية الترحيل'),
        description: res.peerNotified ? undefined : bi(locale, 'The other server did not answer; its access already ended here.', 'لم يُجب الخادم الآخر؛ انتهت صلاحيته هنا بالفعل.'),
        tone: res.peerNotified ? 'ok' : 'warn',
      })
    } catch (err) {
      fail(bi(locale, 'Access was not withdrawn', 'لم تُسحب الصلاحية'), err)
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
      fail(bi(locale, 'The settings could not be read', 'تعذرت قراءة الإعدادات'), err)
    } finally {
      setBusy(false)
    }
  }

  const takeSettings = async (node: MigrationNode, digest: string) => {
    setBusy(true)
    try {
      await apiPost(`/api/transfers/server-settings/${node.id}`, { sections: picked, digest })
      pushToast({ title: bi(locale, 'Server settings taken', 'تم أخذ إعدادات الخادم'), tone: 'ok' })
    } catch (err) {
      fail(bi(locale, 'The settings were not taken', 'لم تُؤخذ الإعدادات'), err)
    } finally {
      setBusy(false)
      await compareSettings(node)
    }
  }

  const rollbackSettings = async (node: MigrationNode, version: number) => {
    try {
      await apiDelete(`/api/transfers/server-settings/${node.id}`, { version, overwrite: false })
      pushToast({ title: bi(locale, 'The previous settings are back', 'عادت الإعدادات السابقة'), tone: 'ok' })
    } catch (err) {
      fail(bi(locale, 'The settings were not put back', 'لم تُستعد الإعدادات'), err)
    } finally {
      await compareSettings(node)
    }
  }

  const columns: DataTableColumn<MigrationNode>[] = [
    {
      id: 'server',
      header: bi(locale, 'Server', 'الخادم'),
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
      header: bi(locale, 'Migrate from it to here', 'الترحيل منه إلى هنا'),
      cell: n => n.migrationReceived ? (
        <div className="space-y-1">
          <StatusBadge tone="ok" label={bi(locale, 'Allowed', 'مسموح')} />
          <p className="text-[12px] text-muted">
            {bi(locale, 'Until', 'حتى')} <Bdi>{formatTimestamp(n.migrationReceived.expiresAt, locale)}</Bdi>
          </p>
        </div>
      ) : (
        <div className="space-y-1">
          <StatusBadge tone="neutral" label={bi(locale, 'Not allowed yet', 'غير مسموح بعد')} />
          <p className="text-[12px] text-muted">
            {bi(locale, 'Allow it on that server, on this same page.', 'اسمح به من الخادم الآخر، من هذه الصفحة نفسها.')}
          </p>
        </div>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'to',
      header: bi(locale, 'It may migrate from here', 'يمكنه الترحيل من هنا'),
      cell: n => n.migrationGrant ? (
        <div className="space-y-1">
          <StatusBadge tone="warn" label={n.migrationGrant.standing ? bi(locale, 'Until withdrawn', 'حتى السحب') : bi(locale, 'Allowed', 'مسموح')} />
          {!n.migrationGrant.standing && (
            <p className="text-[12px] text-muted">
              {bi(locale, 'Until', 'حتى')} <Bdi>{formatTimestamp(n.migrationGrant.expiresAt, locale)}</Bdi>
            </p>
          )}
        </div>
      ) : <StatusBadge tone="neutral" label={bi(locale, 'No', 'لا')} />,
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
              {bi(locale, 'Open', 'فتح')}
            </Button>
          )}
          {n.migrationGrant ? (
            <Button size="sm" variant="ghost" onClick={() => setWithdrawFor(n)}>
              {bi(locale, 'Withdraw access', 'سحب الصلاحية')}
            </Button>
          ) : (
            <Button size="sm" variant="ghost" leadingIcon={<KeyRound className="size-4" />} onClick={() => { setGrantWindow('24'); setGrantFor(n) }}>
              {bi(locale, 'Allow migration from here', 'السماح بالترحيل من هنا')}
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
          title={bi(locale, 'No linked servers', 'لا توجد خوادم مرتبطة')}
          description={bi(
            locale,
            'Link the old xPanel server under Server nodes first. For a cPanel server, use the Transfer tool.',
            'اربط خادم xPanel القديم من عقد الخوادم أولاً. لخادم cPanel استخدم أداة النقل.',
          )}
          action={
            <Link to="/whm/server/nodes" className="ds-btn ds-btn--primary">
              <span>{bi(locale, 'Open Server nodes', 'فتح عقد الخوادم')}</span>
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
            emptyTitle={bi(locale, 'No linked servers', 'لا توجد خوادم مرتبطة')}
          />

          {chosen?.migrationReceived && (
            <>
              {(!session || sessionDone) && (
                <Card>
                  <CardHeader
                    title={bi(locale, `Migrate from ${chosen.label}`, `الترحيل من ${chosen.label}`)}
                    subtitle={bi(
                      locale,
                      'Reads the source accounts. Then choose one, several or all of them, settle the clashes and check this server before the copy.',
                      'يقرأ حسابات المصدر. ثم اختر حساباً أو عدة حسابات أو جميعها، وحلّ التعارضات وافحص هذا الخادم قبل النسخ.',
                    )}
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
                      {session ? bi(locale, 'Start a new migration', 'بدء ترحيل جديد') : bi(locale, 'Read the source server', 'قراءة الخادم المصدر')}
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
                  title={bi(locale, 'Server settings', 'إعدادات الخادم')}
                  subtitle={bi(
                    locale,
                    'Compare the portable settings of the source with this server, take the ones you choose and put them back if needed.',
                    'قارن الإعدادات القابلة للنقل في المصدر مع هذا الخادم، وخذ ما تختاره منها، وأعدها كما كانت عند الحاجة.',
                  )}
                  actions={
                    <Button variant="secondary" size="sm" loading={busy} disabled={busy} onClick={() => void compareSettings(chosen)}>
                      {settings ? bi(locale, 'Compare again', 'مقارنة مجدداً') : bi(locale, 'Compare settings', 'مقارنة الإعدادات')}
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
                                    ? bi(locale, 'Not valid here', 'غير صالح هنا')
                                    : !s.changed
                                      ? bi(locale, 'Same as here', 'مطابق لما هنا')
                                      : s.sourceDefault
                                        ? bi(locale, 'Defaults on the source', 'الافتراضي في المصدر')
                                        : bi(locale, 'Differs', 'مختلف')}
                                />
                              </span>
                            </label>
                          </li>
                        )
                      })}
                    </ul>
                    <p className="text-sm text-muted">
                      {bi(locale,
                        'Move firewall rules with Export and Import on the firewall page, where each change is confirmed.',
                        'انقل قواعد الجدار الناري بالتصدير والاستيراد من صفحته، حيث يُؤكَّد كل تغيير.')}
                    </p>
                    <div className="flex flex-wrap items-center gap-4">
                      <Button variant="primary" loading={busy} disabled={busy || picked.length === 0} onClick={() => void takeSettings(chosen, settings.digest)}>
                        {bi(locale, 'Take the chosen settings', 'أخذ الإعدادات المختارة')}
                      </Button>
                      {settings.lastApplied && (
                        <>
                          <span className="text-sm text-muted">
                            {bi(locale, 'Last taken', 'آخر أخذ')} <Bdi>{formatTimestamp(settings.lastApplied.appliedAt, locale)}</Bdi>
                          </span>
                          <Button variant="ghost" leadingIcon={<RotateCcw className="size-4" />} disabled={busy} onClick={() => setRollbackOpen(true)}>
                            {bi(locale, 'Put the previous settings back', 'إعادة الإعدادات السابقة')}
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
                title={bi(locale, 'Put the previous settings back', 'إعادة الإعدادات السابقة')}
                description={bi(
                  locale,
                  'The settings the last take replaced come back exactly. A file changed here since then is not overwritten.',
                  'تعود الإعدادات التي استبدلها آخر أخذ كما كانت تماماً. لا يُستبدل ملف تغيّر هنا بعد ذلك.',
                )}
                confirmLabel={bi(locale, 'Put back', 'إعادة')}
                onConfirm={async () => {
                  if (settings?.lastApplied) await rollbackSettings(chosen, settings.lastApplied.version)
                }}
              />
            </>
          )}
        </>
      )}

      <Dialog
        open={grantFor !== null}
        onOpenChange={open => { if (!open) setGrantFor(null) }}
        title={bi(locale, 'Allow migration from here', 'السماح بالترحيل من هنا')}
        description={bi(
          locale,
          `${grantFor?.label ?? ''} can read the accounts here, copy their content and read the portable server settings. It cannot change anything here.`,
          `يستطيع ${grantFor?.label ?? ''} قراءة الحسابات هنا ونسخ محتواها وقراءة إعدادات الخادم القابلة للنقل. لا يستطيع تغيير أي شيء هنا.`,
        )}
        footer={
          <>
            <Button variant="ghost" onClick={() => setGrantFor(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={busy} disabled={busy} onClick={() => void grant()}>
              {bi(locale, 'Allow', 'سماح')}
            </Button>
          </>
        }
      >
        <Field label={bi(locale, 'For how long', 'لأي مدة')}>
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
        title={bi(locale, 'Withdraw migration access', 'سحب صلاحية الترحيل')}
        description={bi(
          locale,
          `${withdrawFor?.label ?? ''} can no longer read the accounts or settings here. A copy in progress can no longer read from here.`,
          `لن يستطيع ${withdrawFor?.label ?? ''} قراءة الحسابات أو الإعدادات هنا. ولا يستطيع أي نسخ جارٍ القراءة من هنا.`,
        )}
        targetLabel={withdrawFor?.label}
        confirmLabel={bi(locale, 'Withdraw', 'سحب')}
        destructive
        onConfirm={async () => { if (withdrawFor) await withdraw(withdrawFor) }}
      />
    </div>
  )
}
