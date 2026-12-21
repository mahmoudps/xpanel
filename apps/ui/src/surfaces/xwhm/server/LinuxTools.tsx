import { CornerDownLeft, HardDrive } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  Combobox,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  Skeleton,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { PackageLogs, PackageResult } from '../software/package-jobs.tsx'
import { RecordList, type RecordsView } from './RecordList.tsx'
import { bi, extractErrorInfo, formatCount, formatTimestamp } from './shared.tsx'

const MB = 1024 * 1024

export function TimeZoneCard() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<{ timezone: string; zones: readonly string[]; observedAt: string }>('/api/server/host-tools/timezone', { signal }),
    { deps: [locale] },
  )
  const saved = useMemo(() => (data ? { timezone: data.timezone } : null), [data])
  const form = useLiveForm(saved, { timezone: '' })
  const [saving, setSaving] = useState(false)
  if (!data) return <Waiting error={error} reload={reload} />
  const save = async () => {
    setSaving(true)
    try {
      await apiPut('/api/server/host-tools/timezone', form.values)
      form.markSaved()
      pushToast({ tone: 'ok', title: bi(locale, 'Time zone changed', 'تغيّرت المنطقة الزمنية') })
    } catch (err) {
      pushToast({ tone: 'bad', title: bi(locale, 'The time zone was not changed', 'لم تتغيّر المنطقة الزمنية'), description: extractErrorInfo(err, locale).message })
    } finally {
      setSaving(false)
    }
    await reload()
  }
  return (
    <Card>
      <CardHeader
        title={bi(locale, 'Time zone', 'المنطقة الزمنية')}
        subtitle={bi(locale, 'Logs and programs on the server use it. The panel keeps showing UTC.', 'تستخدمها السجلات والبرامج على الخادم، وتبقى اللوحة تعرض UTC.')}
      />
      <CardBody className="ds-form">
        <LiveFormNotice form={form} />
        <Field label={bi(locale, 'Server time zone', 'المنطقة الزمنية للخادم')}>
          {({ id }) => (
            <Combobox
              id={id}
              value={form.values.timezone}
              onChange={(value) => form.set('timezone', value)}
              options={data.zones.map(zone => ({ value: zone, label: zone }))}
            />
          )}
        </Field>
      </CardBody>
      <CardFooter>
        <Button variant="primary" loading={saving} disabled={!form.dirty} onClick={() => void save()}>{t('common.save')}</Button>
      </CardFooter>
    </Card>
  )
}

interface SwapView {
  readonly sizeMb: number
  readonly savedMb: number | null
  readonly areas: readonly { readonly path: string; readonly sizeMb: number; readonly usedMb: number; readonly managed: boolean }[]
  readonly minMb: number
  readonly maxMb: number
  readonly freeMb: number | null
}

export function SwapCard() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<SwapView>('/api/server/host-tools/swap', { signal }),
    { deps: [locale] },
  )
  const saved = useMemo(() => (data ? { size: String(data.sizeMb) } : null), [data])
  const form = useLiveForm(saved, { size: '0' })
  const [saving, setSaving] = useState(false)
  const [job, setJob] = useState<string | null>(null)
  const [log, setLog] = useState<string | null>(null)
  if (!data) return <Waiting error={error} reload={reload} />
  const save = async () => {
    setSaving(true)
    try {
      const answer = await apiPut<{ job: { id: string } }>('/api/server/host-tools/swap', { sizeMb: Number(form.values.size) })
      form.markSaved()
      setJob(answer.job.id)
    } catch (err) {
      pushToast({ tone: 'bad', title: bi(locale, 'The swap file was not changed', 'لم يتغيّر ملف التبديل'), description: extractErrorInfo(err, locale).message })
    } finally {
      setSaving(false)
    }
    await reload()
  }
  return (
    <Card>
      <CardHeader
        title={bi(locale, 'Swap file', 'ملف التبديل')}
        subtitle={bi(locale, 'Disk space the server uses when its memory is full.', 'مساحة قرص يستخدمها الخادم عند امتلاء الذاكرة.')}
      />
      <CardBody className="space-y-4">
        <LiveFormNotice form={form} />
        {data.areas.length > 0 ? (
          <ul className="grid gap-2 text-[14px]">
            {data.areas.map(area => (
              <li key={area.path} className="flex flex-wrap items-center justify-between gap-2">
                <span className="flex flex-wrap items-center gap-2">
                  <Bdi className="font-mono">{area.path}</Bdi>
                  {!area.managed && <StatusBadge tone="neutral" label={bi(locale, 'Not made by the panel', 'لم تنشئها اللوحة')} />}
                </span>
                <span className="tabular-nums">{formatBytes(area.usedMb * MB, locale)} / {formatBytes(area.sizeMb * MB, locale)}</span>
              </li>
            ))}
          </ul>
        ) : <p className="text-[14px] text-text-2">{bi(locale, 'The server uses no swap.', 'لا يستخدم الخادم أي مساحة تبديل.')}</p>}
        <Field
          label={bi(locale, 'Size of the swap file (MB)', 'حجم ملف التبديل (م.ب)')}
          hint={bi(
            locale,
            `0 removes it; otherwise ${data.minMb} to ${data.maxMb}. Free on the disk: ${data.freeMb === null ? '—' : formatBytes(data.freeMb * MB, locale)}.`,
            `القيمة 0 تزيله، وإلا فمن ${data.minMb} إلى ${data.maxMb}. المتاح على القرص: ${data.freeMb === null ? '—' : formatBytes(data.freeMb * MB, locale)}.`,
          )}
        >
          {({ id, describedBy }) => (
            <Input id={id} aria-describedby={describedBy} type="number" min={0} max={data.maxMb} technicalLtr value={form.values.size} onChange={(event) => form.set('size', event.target.value)} />
          )}
        </Field>
        {job && <PackageResult id={job} onLog={setLog} />}
      </CardBody>
      <CardFooter>
        <Button variant="primary" loading={saving} disabled={!form.dirty} onClick={() => void save()}>{t('common.save')}</Button>
      </CardFooter>
      {log && <PackageLogs id={log} onClose={() => setLog(null)} />}
    </Card>
  )
}

interface HostEntry {
  readonly id: string
  readonly ip: string
  readonly domain: string
  readonly remark: string
  readonly enabled: boolean
}

interface HostsView extends RecordsView<HostEntry> {
  readonly application: 'applied' | 'drift'
  readonly other: readonly string[]
}

export function HostsFileList() {
  const { locale } = useI18n()
  return (
    <RecordList<HostEntry, HostsView>
      endpoint="/api/server/host-tools/hosts-file"
      nameOf={(row) => row.domain}
      fields={() => [
        { id: 'domain', kind: 'technical', initial: '', required: true, label: bi(locale, 'Domain', 'النطاق') },
        { id: 'ip', kind: 'technical', initial: '', required: true, label: bi(locale, 'Address (IPv4 or IPv6)', 'العنوان (IPv4 أو IPv6)') },
        { id: 'enabled', kind: 'switch', initial: true, label: bi(locale, 'In use', 'مستخدم') },
        { id: 'remark', kind: 'text', initial: '', label: bi(locale, 'Remark', 'ملاحظة') },
      ]}
      columns={() => [
        {
          id: 'domain', header: bi(locale, 'Domain', 'النطاق'), mobileRole: 'primary', sortValue: (row) => row.domain,
          cell: (row) => (
            <div>
              <Bdi className="font-medium text-text">{row.domain}</Bdi>
              {row.remark && <div className="text-[12px] text-text-2">{row.remark}</div>}
            </div>
          ),
        },
        { id: 'ip', header: bi(locale, 'Address', 'العنوان'), mobileRole: 'secondary', sortValue: (row) => row.ip, cell: (row) => <Bdi className="font-mono">{row.ip}</Bdi> },
        {
          id: 'state', header: bi(locale, 'Status', 'الحالة'), mobileRole: 'metric',
          cell: (row) => <StatusBadge tone={row.enabled ? 'ok' : 'neutral'} label={row.enabled ? bi(locale, 'In use', 'مستخدم') : bi(locale, 'Paused', 'متوقف')} />,
        },
      ]}
      toolbar={(view) => view.application === 'drift'
        ? <StatusBadge tone="warn" label={bi(locale, 'The file was changed outside the panel', 'تغيّر الملف من خارج اللوحة')} />
        : null}
      addLabel={bi(locale, 'Add name', 'إضافة اسم')}
      emptyTitle={bi(locale, 'No names in the hosts file', 'لا توجد أسماء في ملف hosts')}
      emptyDescription={bi(locale, 'This server answers these names with your address before it asks DNS. Lines written by hand stay as they are.', 'يجيب هذا الخادم عن هذه الأسماء بعنوانك قبل أن يسأل DNS. وتبقى الأسطر المكتوبة يدويًا كما هي.')}
      removeDescription={bi(locale, 'The server asks DNS for this name again. You can add the entry again.', 'يعود الخادم إلى سؤال DNS عن هذا الاسم. يمكنك إضافة المدخل من جديد.')}
    />
  )
}

interface RamDisk {
  readonly id: string
  readonly name: string
  readonly sizeMb: number
  readonly path: string
  readonly mounted: boolean
  readonly usedBytes: number | null
}

interface RamDisksView extends RecordsView<RamDisk> {
  readonly memoryMb: number | null
}

export function RamDiskList() {
  const { locale } = useI18n()
  return (
    <RecordList<RamDisk, RamDisksView>
      endpoint="/api/server/host-tools/ram-disks"
      nameOf={(row) => row.name}
      fixed
      fields={(view) => [
        { id: 'name', kind: 'technical', initial: '', required: true, label: bi(locale, 'Name', 'الاسم'), hint: bi(locale, 'Lowercase letters and digits.', 'أحرف لاتينية صغيرة وأرقام.') },
        {
          id: 'sizeMb', kind: 'number', initial: 64, min: 16, label: bi(locale, 'Size (MB)', 'الحجم (م.ب)'),
          hint: bi(locale, `All RAM disks together use at most half of the memory (${formatCount(view.memoryMb, locale)} MB).`, `تستخدم أقراص الذاكرة معًا نصف الذاكرة على الأكثر (${formatCount(view.memoryMb, locale)} م.ب).`),
        },
      ]}
      columns={() => [
        { id: 'path', header: bi(locale, 'Folder', 'المجلد'), mobileRole: 'primary', sortValue: (row) => row.path, cell: (row) => <Bdi className="font-mono">{row.path}</Bdi> },
        { id: 'size', header: bi(locale, 'Size', 'الحجم'), numeric: true, mobileRole: 'secondary', cell: (row) => formatBytes(row.sizeMb * MB, locale) },
        { id: 'used', header: bi(locale, 'Used', 'المستخدم'), numeric: true, cell: (row) => row.usedBytes === null ? '—' : formatBytes(row.usedBytes, locale) },
        {
          id: 'state', header: bi(locale, 'Status', 'الحالة'), mobileRole: 'metric',
          cell: (row) => <StatusBadge tone={row.mounted ? 'ok' : 'warn'} label={row.mounted ? bi(locale, 'Mounted', 'موصول') : bi(locale, 'Not mounted', 'غير موصول')} />,
        },
      ]}
      actions={[{
        id: 'mount',
        path: '',
        label: bi(locale, 'Mount', 'وصل'),
        icon: <HardDrive className="size-4" />,
        done: bi(locale, 'Mounted', 'وُصل'),
        disabled: (row) => row.mounted,
      }]}
      addLabel={bi(locale, 'Add RAM disk', 'إضافة قرص ذاكرة')}
      emptyTitle={bi(locale, 'No RAM disks', 'لا توجد أقراص ذاكرة')}
      emptyDescription={bi(locale, 'A RAM disk is a fast folder in memory. Its files are lost when the server restarts.', 'قرص الذاكرة مجلد سريع في الذاكرة، وتُفقد ملفاته عند إعادة تشغيل الخادم.')}
      removeDescription={bi(locale, 'All files on this RAM disk are lost. This cannot be undone.', 'تُفقد كل الملفات على قرص الذاكرة هذا، ولا يمكن التراجع.')}
    />
  )
}

function Waiting({ error, reload }: { readonly error: Error | null; readonly reload: () => Promise<void> }) {
  const { locale } = useI18n()
  return error
    ? <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
    : <Skeleton heightClass="h-60" />
}

interface SavedCommand {
  readonly id: string
  readonly name: string
  readonly content: string
}

/** `onInsert` types the command into the open terminal; absent while none is open. */
export function SavedCommandList({ onInsert }: { readonly onInsert?: (command: string) => void }) {
  const { locale } = useI18n()
  return (
    <RecordList<SavedCommand>
      endpoint="/api/server/host-tools/saved-commands"
      nameOf={(row) => row.name}
      fields={() => [
        { id: 'name', kind: 'text', initial: '', required: true, label: bi(locale, 'Name', 'الاسم') },
        { id: 'content', kind: 'lines', initial: '', required: true, label: bi(locale, 'Command', 'الأمر') },
      ]}
      columns={() => [
        { id: 'name', header: bi(locale, 'Name', 'الاسم'), mobileRole: 'primary', sortValue: (row) => row.name, cell: (row) => <span className="font-medium text-text">{row.name}</span> },
        { id: 'content', header: bi(locale, 'Command', 'الأمر'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono text-[12px] wrap-anywhere">{row.content}</Bdi> },
        {
          id: 'insert', header: bi(locale, 'Terminal', 'الطرفية'),
          cell: (row) => (
            <Button size="sm" disabled={!onInsert} leadingIcon={<CornerDownLeft className="size-4" />} onClick={() => onInsert?.(row.content)}>
              {bi(locale, 'Insert', 'إدراج')}
            </Button>
          ),
        },
      ]}
      addLabel={bi(locale, 'Save a command', 'حفظ أمر')}
      emptyTitle={bi(locale, 'No saved commands', 'لا توجد أوامر محفوظة')}
      emptyDescription={bi(locale, 'Keep the commands you use often, then insert them into the open terminal.', 'احفظ الأوامر التي تستخدمها كثيرًا، ثم أدرجها في الطرفية المفتوحة.')}
      removeDescription={bi(locale, 'Only the saved text is removed. This cannot be undone.', 'يُزال النص المحفوظ فقط، ولا يمكن التراجع.')}
    />
  )
}
