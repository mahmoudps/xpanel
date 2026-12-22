import { Download } from 'lucide-react'
import { useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  ErrorState,
  Select,
  Skeleton,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorInfo } from '../server/shared.tsx'
import { pick } from './i18n.ts'

interface RawLogs {
  readonly server: string
  readonly directory: string
  readonly state: 'read' | 'unavailable'
  readonly files: readonly {
    readonly name: string
    readonly sizeBytes: number
    readonly mtime: string | null
    readonly compressed: boolean
    readonly downloadable: boolean
  }[]
}

/** The log files the web servers write, as they are on the disk. */
export function RawLogFiles() {
  const { locale, t } = useI18n()
  const [server, setServer] = useState('nginx')
  const path = `/api/server/logs/raw/${server}`
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<RawLogs>(path, { signal }),
    { deps: [path, locale], topics: ['state'] },
  )
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  return (
    <DataTable
      rows={data.files}
      getRowId={(row) => row.name}
      getRowLabel={(row) => row.name}
      searchable
      toolbarExtra={
        <Select
          ariaLabel={pick(locale, 'Web server', 'خادم الويب')}
          value={server}
          onValueChange={setServer}
          options={[{ value: 'nginx', label: 'nginx' }, { value: 'apache', label: 'Apache' }]}
        />
      }
      emptyTitle={data.state === 'read'
        ? pick(locale, 'No log files', 'لا توجد ملفات سجلات')
        : pick(locale, 'This web server has no log folder here', 'ليس لخادم الويب هذا مجلد سجلات هنا')}
      columns={[
        { id: 'name', header: pick(locale, 'File', 'الملف'), mobileRole: 'primary', sortValue: (row) => row.name, cell: (row) => <Bdi className="font-mono text-text">{row.name}</Bdi> },
        { id: 'size', header: pick(locale, 'Size', 'الحجم'), numeric: true, mobileRole: 'metric', sortValue: (row) => row.sizeBytes, cell: (row) => formatBytes(row.sizeBytes, locale) },
        { id: 'mtime', header: pick(locale, 'Last written', 'آخر كتابة'), mobileRole: 'secondary', sortValue: (row) => row.mtime ?? '', cell: (row) => <Bdi>{row.mtime ? formatDateTime(row.mtime, locale) : '—'}</Bdi> },
        {
          id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
          cell: (row) => row.downloadable
            ? (
                <a className="ds-btn ds-btn-secondary ds-btn-sm" href={`${path}/${encodeURIComponent(row.name)}`} download={row.name}>
                  <Download className="size-4 me-1.5" />
                  {pick(locale, 'Download', 'تنزيل')}
                </a>
              )
            : <span className="text-[12px] text-muted">{row.sizeBytes === 0 ? pick(locale, 'Empty', 'فارغ') : pick(locale, 'Too large to download', 'أكبر من حد التنزيل')}</span>,
        },
      ]}
    />
  )
}

interface LogSettings {
  readonly archive: boolean
  /** `null` keeps a log until it is removed by hand. */
  readonly retentionDays: number | null
}

interface RetentionView {
  readonly serverDefaults: LogSettings
  readonly rotation:
    | { readonly state: 'unavailable' }
    | {
      readonly state: 'read'
      readonly lastRun: string | null
      readonly failures: readonly unknown[]
      readonly pending: readonly unknown[]
      readonly hold: { readonly days: number; readonly maxBytes: number }
    }
  readonly accounts: readonly {
    readonly accountId: string
    readonly username: string
    readonly domain: string
    readonly settings: LogSettings
    readonly source: 'account' | 'server'
  }[]
}

/** How long each account's site logs are kept, and how the last rotation went. */
export function LogRetention() {
  const { locale, t } = useI18n()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<RetentionView>('/api/server/logs/retention', { signal }),
    { deps: [locale], topics: ['state'] },
  )
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const { rotation } = data
  return (
    <DataTable
      rows={data.accounts}
      getRowId={(row) => row.accountId}
      getRowLabel={(row) => row.username}
      searchable
      toolbarExtra={rotation.state === 'read'
        ? (
            <div className="flex flex-wrap items-center gap-2 text-[13px] text-text-2">
              <span>{pick(locale, 'Last rotation', 'آخر تدوير')} <Bdi>{rotation.lastRun ? formatDateTime(rotation.lastRun, locale) : '—'}</Bdi></span>
              {rotation.failures.length > 0 && <StatusBadge tone="bad" label={`${pick(locale, 'Failed', 'فشل')}: ${formatNumber(rotation.failures.length, locale)}`} />}
            </div>
          )
        : <StatusBadge tone="warn" label={pick(locale, 'The rotation state could not be read', 'تعذّرت قراءة حالة التدوير')} />}
      emptyTitle={pick(locale, 'No accounts', 'لا توجد حسابات')}
      columns={[
        {
          id: 'account', header: pick(locale, 'Account', 'الحساب'), mobileRole: 'primary', sortValue: (row) => row.username,
          cell: (row) => (
            <div>
              <Bdi className="font-medium text-text">{row.username}</Bdi>
              <div className="text-[12px] text-text-2"><Bdi>{row.domain}</Bdi></div>
            </div>
          ),
        },
        {
          id: 'days', header: pick(locale, 'Kept for', 'تُحفظ لمدة'), mobileRole: 'metric', sortValue: (row) => row.settings.retentionDays ?? 0,
          cell: (row) => row.settings.retentionDays === null
            ? pick(locale, 'Until removed', 'حتى تُحذف')
            : pick(locale, `${row.settings.retentionDays} days`, `${row.settings.retentionDays} يومًا`),
        },
        {
          id: 'archives', header: pick(locale, 'Monthly archives', 'الأرشيف الشهري'),
          cell: (row) => row.settings.archive ? t('common.enabled') : t('common.disabled'),
        },
        {
          id: 'source', header: pick(locale, 'Set by', 'مصدر الإعداد'), mobileRole: 'secondary',
          cell: (row) => row.source === 'account' ? pick(locale, 'The account', 'الحساب') : pick(locale, 'Server default', 'افتراضي الخادم'),
        },
      ]}
    />
  )
}

interface CleanupCategory {
  readonly id: string
  readonly files: number | null
  readonly bytes: number | null
  readonly largest: readonly { readonly path: string; readonly bytes: number }[]
}

const CATEGORIES: Readonly<Record<string, readonly [string, string]>> = {
  web: ['Rotated web server logs', 'سجلات خادم الويب المدوَّرة'],
  mail: ['Rotated mail logs', 'سجلات البريد المدوَّرة'],
  system: ['Rotated system logs', 'سجلات النظام المدوَّرة'],
  site: ['Current site error logs', 'سجلات أخطاء المواقع الحالية'],
  journal: ['System journal above 64 MB', 'سجل النظام فوق 64 م.ب'],
}

/** Frees the space that server logs take, by category. */
export function LogCleanup() {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<{ categories: readonly CleanupCategory[] }>('/api/server/host-tools/log-cleanup', { signal }),
    { deps: [locale], topics: ['state'] },
  )
  const [chosen, setChosen] = useState<readonly string[]>([])
  const [confirming, setConfirming] = useState(false)
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const label = (id: string) => {
    const names = CATEGORIES[id]
    return names ? pick(locale, names[0], names[1]) : id
  }
  const clean = async () => {
    const answer = await apiPost<{ freedBytes: number; failed: number }>('/api/server/host-tools/log-cleanup', { categories: chosen })
    setChosen([])
    pushToast({
      tone: answer.failed > 0 ? 'warn' : 'ok',
      title: pick(locale, `Freed ${formatBytes(answer.freedBytes, locale)}`, `حُرّرت ${formatBytes(answer.freedBytes, locale)}`),
      description: answer.failed > 0
        ? pick(locale, `Not cleaned: ${formatNumber(answer.failed, locale)}`, `لم يُنظَّف: ${formatNumber(answer.failed, locale)}`)
        : undefined,
    })
    await reload()
  }
  return (
    <Card>
      <CardHeader
        title={pick(locale, 'Free the space of old server logs', 'تحرير مساحة سجلات الخادم القديمة')}
        subtitle={pick(locale, 'Rotated files are removed. Site error logs are emptied, and the web server keeps writing to them.', 'تُزال الملفات المدوَّرة. وتُفرَّغ سجلات أخطاء المواقع ويستمر خادم الويب في الكتابة إليها.')}
      />
      <CardBody>
        <fieldset className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <legend className="sr-only">{pick(locale, 'Log categories', 'فئات السجلات')}</legend>
          {data.categories.map(row => (
            <label key={row.id} className="flex items-start gap-2 min-h-[44px] cursor-pointer">
              <input
                type="checkbox"
                className="mt-1 size-4 accent-accent shrink-0"
                checked={chosen.includes(row.id)}
                disabled={row.bytes === 0}
                onChange={(event) => {
                  const on = event.currentTarget.checked
                  setChosen(list => on ? [...list, row.id] : list.filter(id => id !== row.id))
                }}
              />
              <span className="grid gap-1 min-w-0">
                <span className="text-text">{label(row.id)}</span>
                <span className="text-[13px] text-text-2 tabular-nums">
                  {row.bytes === null ? pick(locale, 'Size not known', 'الحجم غير معروف') : formatBytes(row.bytes, locale)}
                  {row.files !== null && ` · ${pick(locale, `${row.files} files`, `${row.files} ملفات`)}`}
                </span>
              </span>
            </label>
          ))}
        </fieldset>
      </CardBody>
      <CardFooter>
        <Button variant="danger" disabled={chosen.length === 0} onClick={() => setConfirming(true)}>
          {pick(locale, 'Clean the chosen logs', 'تنظيف السجلات المختارة')}
        </Button>
      </CardFooter>
      <ConfirmDialog
        reversible={false}
        open={confirming}
        onOpenChange={setConfirming}
        title={pick(locale, 'Clean these logs?', 'تنظيف هذه السجلات؟')}
        description={pick(locale, 'What they hold is lost and cannot be brought back. Download a file first when you still need it.', 'يُفقد محتواها ولا يمكن استرجاعه. نزّل الملف أولًا إن كنت لا تزال تحتاجه.')}
        targetLabel={chosen.map(label).join(pick(locale, ', ', '، '))}
        confirmLabel={pick(locale, 'Clean', 'تنظيف')}
        destructive
        onConfirm={clean}
      />
    </Card>
  )
}
