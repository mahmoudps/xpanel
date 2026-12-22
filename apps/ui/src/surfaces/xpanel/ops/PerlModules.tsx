import { Download, RefreshCw, Trash2 } from 'lucide-react'
import { useEffect, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatApiError, TechnicalCode, tr } from './shared.tsx'

interface PerlView {
  readonly library: string
  readonly useLine: string
  readonly engine: boolean
  readonly job: 'running' | 'failed' | 'none' | null
  readonly modules: readonly { readonly name: string; readonly version: string }[]
}

interface CpanModule {
  readonly name: string
  readonly version: string | null
  readonly description: string
}

type PerlAction = 'install' | 'reinstall' | 'uninstall'

const ROUTE = '/api/account/perl-modules'

/** CPAN modules in the account's own library; each change runs in the background as the account. */
export function PerlModules() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error: loadError, reload } = useLiveResource(signal => apiGet<PerlView>(ROUTE, { signal }))
  useEffect(() => {
    if (data?.job !== 'running') return
    const timer = window.setInterval(() => void reload(), 3000)
    return () => window.clearInterval(timer)
  }, [data?.job, reload])
  const [query, setQuery] = useState('')
  const [found, setFound] = useState<readonly CpanModule[] | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [removing, setRemoving] = useState<string | null>(null)
  const [log, setLog] = useState<readonly string[] | null>(null)
  const message = (err: unknown) => formatApiError(err, t('states.errorDefaultBody')).message

  const run = async (action: PerlAction, module: string) => {
    await apiPost(ROUTE, { action, module })
    await reload()
    pushToast({ tone: 'info', title: tr(locale, 'Started in the background', 'بدأت العملية في الخلفية'), description: module })
  }
  const start = async (key: string, task: () => Promise<void>) => {
    if (busy) return
    setBusy(key)
    try {
      await task()
    } catch (err) {
      pushToast({ tone: 'bad', title: message(err) })
    } finally {
      setBusy(null)
    }
  }

  if (!data) {
    return loadError
      ? <ErrorState message={message(loadError)} onRetry={() => void reload()} />
      : <TableSkeleton rows={4} columns={3} />
  }

  const locked = !data.engine || data.job === 'running' || busy !== null
  const installed = new Set(data.modules.map(module => module.name))
  const foundColumns: readonly DataTableColumn<CpanModule>[] = [
    {
      id: 'name',
      header: tr(locale, 'Available module', 'الوحدة المتاحة'),
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0">
          <TechnicalCode>{row.name}</TechnicalCode>
          {row.description && <div className="text-[13px] text-muted" dir="auto">{row.description}</div>}
        </div>
      ),
    },
    { id: 'version', header: tr(locale, 'Version', 'الإصدار'), mobileRole: 'metric', cell: row => <Bdi>{row.version ?? '—'}</Bdi> },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => installed.has(row.name)
        ? <StatusBadge tone="ok" label={tr(locale, 'Installed', 'مثبّتة')} />
        : <Button size="sm" variant="primary" disabled={locked} loading={busy === row.name} leadingIcon={<Download className="size-4" />} onClick={() => void start(row.name, () => run('install', row.name))}>{tr(locale, 'Install', 'تثبيت')}</Button>,
    },
  ]
  const installedColumns: readonly DataTableColumn<PerlView['modules'][number]>[] = [
    { id: 'name', header: tr(locale, 'Module', 'الوحدة'), mobileRole: 'primary', sortValue: row => row.name, cell: row => <TechnicalCode>{row.name}</TechnicalCode> },
    { id: 'version', header: tr(locale, 'Version', 'الإصدار'), mobileRole: 'metric', cell: row => <Bdi>{toAsciiDigits(row.version || '—')}</Bdi> },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex justify-end gap-2">
          <Button size="sm" variant="secondary" disabled={locked} loading={busy === row.name} onClick={() => void start(row.name, () => run('install', row.name))}>{tr(locale, 'Update', 'تحديث')}</Button>
          <Button size="sm" variant="secondary" iconOnly disabled={locked} aria-label={`${tr(locale, 'Reinstall', 'إعادة تثبيت')} ${row.name}`} onClick={() => void start(row.name, () => run('reinstall', row.name))}><RefreshCw className="size-4" aria-hidden="true" /></Button>
          <Button size="sm" variant="danger" iconOnly disabled={locked} aria-label={`${t('common.delete')} ${row.name}`} onClick={() => setRemoving(row.name)}><Trash2 className="size-4" aria-hidden="true" /></Button>
        </div>
      ),
    },
  ]

  return (
    <div className="space-y-6">
      {!data.engine && (
        <ErrorState tone="warn" title={t('common.unavailable')} message={tr(locale, 'The CPAN client (cpanminus) or make is not installed on this server.', 'عميل CPAN ‏(cpanminus) أو make غير مثبّت على هذا الخادم.')} />
      )}
      <Card>
        <CardHeader
          title={tr(locale, 'Module library', 'مكتبة الوحدات')}
          actions={
            <div className="flex items-center gap-2">
              {data.job === 'running' && <StatusBadge tone="info" label={tr(locale, 'Running', 'قيد التنفيذ')} />}
              {data.job === 'failed' && <StatusBadge tone="bad" label={tr(locale, 'Last operation failed', 'فشلت آخر عملية')} />}
              <Button size="sm" variant="secondary" loading={busy === 'log'} onClick={() => void start('log', async () => setLog((await apiGet<{ lines: string[] }>(`${ROUTE}/log`)).lines))}>{tr(locale, 'Operation log', 'سجل العمليات')}</Button>
            </div>
          }
        />
        <CardBody className="space-y-4">
          <CodeBlock title={tr(locale, 'Add to your scripts', 'أضفه إلى سكربتاتك')} language="Perl" code={data.useLine} />
          <form
            className="flex flex-wrap items-end gap-4"
            onSubmit={(event: FormEvent) => {
              event.preventDefault()
              if (query.trim()) void start('search', async () => setFound((await apiGet<{ modules: CpanModule[] }>(`${ROUTE}/search?q=${encodeURIComponent(query.trim())}`)).modules))
            }}
          >
            <div className="min-w-[220px] flex-1">
              <Field label={tr(locale, 'Search CPAN', 'بحث في CPAN')}>
                {({ id }) => <Input id={id} technicalLtr maxLength={100} placeholder="JSON::Tiny" value={query} onChange={event => setQuery(event.target.value)} />}
              </Field>
            </div>
            <Button type="submit" variant="primary" loading={busy === 'search'}>{t('common.search')}</Button>
          </form>
        </CardBody>
      </Card>
      {found && (
        <DataTable
          rows={found}
          columns={foundColumns}
          getRowId={row => row.name}
          getRowLabel={row => row.name}
          emptyTitle={tr(locale, 'No modules match this search', 'لا توجد وحدات مطابقة')}
          emptyDescription={tr(locale, 'Try another word or the full module name.', 'جرّب كلمة أخرى أو اسم الوحدة كاملًا.')}
        />
      )}
      <DataTable
        rows={data.modules}
        columns={installedColumns}
        getRowId={row => row.name}
        getRowLabel={row => row.name}
        emptyTitle={tr(locale, 'No Perl modules installed', 'لا توجد وحدات Perl مثبّتة')}
        emptyDescription={tr(locale, 'Search CPAN and install the module your program needs.', 'ابحث في CPAN وثبّت الوحدة التي يحتاجها برنامجك.')}
      />
      <ConfirmDialog
        reversible
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={tr(locale, 'Remove module', 'إزالة الوحدة')}
        description={tr(locale, 'Scripts that use this module stop working. You can install it again.', 'ستتوقف السكربتات التي تستخدم هذه الوحدة. يمكنك تثبيتها من جديد.')}
        targetLabel={removing ?? ''}
        destructive
        onConfirm={async () => { if (removing) await run('uninstall', removing) }}
      />
      <Dialog open={log !== null} onOpenChange={(open) => { if (!open) setLog(null) }} title={tr(locale, 'Operation log', 'سجل العمليات')}>
        <CodeBlock title="cpanm" language="log" code={log?.join('\n') || tr(locale, 'The log is empty.', 'السجل فارغ.')} />
      </Dialog>
    </div>
  )
}
