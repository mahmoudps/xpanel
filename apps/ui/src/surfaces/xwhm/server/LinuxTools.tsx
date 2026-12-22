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
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { PackageLogs, PackageResult } from '../software/package-jobs.tsx'
import { RecordList, type RecordsView } from './RecordList.tsx'
import { extractErrorInfo, formatCount, formatTimestamp } from './shared.tsx'
import './messages.ts'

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
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.linuxTools.timeZoneChanged') })
    } catch (err) {
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmServer.linuxTools.timeZoneNotChanged'), description: extractErrorInfo(err, locale).message })
    } finally {
      setSaving(false)
    }
    await reload()
  }
  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmServer.linuxTools.timeZone')}
        subtitle={translate(locale, 'xwhmServer.linuxTools.logsProgramsServerUsePanel')}
      />
      <CardBody className="ds-form">
        <LiveFormNotice form={form} />
        <Field label={translate(locale, 'xwhmServer.linuxTools.serverTimeZone')}>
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
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmServer.linuxTools.swapFileNotChanged'), description: extractErrorInfo(err, locale).message })
    } finally {
      setSaving(false)
    }
    await reload()
  }
  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmServer.linuxTools.swapFile')}
        subtitle={translate(locale, 'xwhmServer.linuxTools.diskSpaceServerUsesWhen')}
      />
      <CardBody className="space-y-4">
        <LiveFormNotice form={form} />
        {data.areas.length > 0 ? (
          <ul className="grid gap-2 text-[14px]">
            {data.areas.map(area => (
              <li key={area.path} className="flex flex-wrap items-center justify-between gap-2">
                <span className="flex flex-wrap items-center gap-2">
                  <Bdi className="font-mono">{area.path}</Bdi>
                  {!area.managed && <StatusBadge tone="neutral" label={translate(locale, 'xwhmServer.linuxTools.notMadePanel')} />}
                </span>
                <span className="tabular-nums">{formatBytes(area.usedMb * MB, locale)} / {formatBytes(area.sizeMb * MB, locale)}</span>
              </li>
            ))}
          </ul>
        ) : <p className="text-[14px] text-text-2">{translate(locale, 'xwhmServer.linuxTools.serverUsesNoSwap')}</p>}
        <Field
          label={translate(locale, 'xwhmServer.linuxTools.sizeSwapFileMb')}
          hint={translate(locale, 'xwhmServer.linuxTools.0RemovesOtherwiseMinmbMaxmb', { minMb: data.minMb, maxMb: data.maxMb, freeMb: data.freeMb === null ? '—' : formatBytes(data.freeMb * MB, locale) })}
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
        { id: 'domain', kind: 'technical', initial: '', required: true, label: translate(locale, 'xwhmServer.common.domain') },
        { id: 'ip', kind: 'technical', initial: '', required: true, label: translate(locale, 'xwhmServer.linuxTools.addressIpv4Ipv6') },
        { id: 'enabled', kind: 'switch', initial: true, label: translate(locale, 'xwhmServer.linuxTools.use') },
        { id: 'remark', kind: 'text', initial: '', label: translate(locale, 'xwhmServer.common.remark') },
      ]}
      columns={() => [
        {
          id: 'domain', header: translate(locale, 'xwhmServer.common.domain'), mobileRole: 'primary', sortValue: (row) => row.domain,
          cell: (row) => (
            <div>
              <Bdi className="font-medium text-text">{row.domain}</Bdi>
              {row.remark && <div className="text-[12px] text-text-2">{row.remark}</div>}
            </div>
          ),
        },
        { id: 'ip', header: translate(locale, 'xwhmServer.common.address'), mobileRole: 'secondary', sortValue: (row) => row.ip, cell: (row) => <Bdi className="font-mono">{row.ip}</Bdi> },
        {
          id: 'state', header: translate(locale, 'common.status'), mobileRole: 'metric',
          cell: (row) => <StatusBadge tone={row.enabled ? 'ok' : 'neutral'} label={row.enabled ? translate(locale, 'xwhmServer.linuxTools.use') : translate(locale, 'xwhmServer.common.paused')} />,
        },
      ]}
      toolbar={(view) => view.application === 'drift'
        ? <StatusBadge tone="warn" label={translate(locale, 'xwhmServer.linuxTools.fileChangedOutsidePanel')} />
        : null}
      addLabel={translate(locale, 'xwhmServer.linuxTools.addName')}
      emptyTitle={translate(locale, 'xwhmServer.linuxTools.noNamesHostsFile')}
      emptyDescription={translate(locale, 'xwhmServer.linuxTools.serverAnswersNamesAddressBefore')}
      removeDescription={translate(locale, 'xwhmServer.linuxTools.serverAsksDnsNameAgain')}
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
        { id: 'name', kind: 'technical', initial: '', required: true, label: translate(locale, 'xwhmServer.common.name'), hint: translate(locale, 'xwhmServer.linuxTools.lowercaseLettersDigits') },
        {
          id: 'sizeMb', kind: 'number', initial: 64, min: 16, label: translate(locale, 'xwhmServer.linuxTools.sizeMb'),
          hint: translate(locale, 'xwhmServer.linuxTools.allRamDisksTogetherUse', { memoryMb: formatCount(view.memoryMb, locale) }),
        },
      ]}
      columns={() => [
        { id: 'path', header: translate(locale, 'xwhmServer.linuxTools.folder'), mobileRole: 'primary', sortValue: (row) => row.path, cell: (row) => <Bdi className="font-mono">{row.path}</Bdi> },
        { id: 'size', header: translate(locale, 'xwhmServer.common.size'), numeric: true, mobileRole: 'secondary', cell: (row) => formatBytes(row.sizeMb * MB, locale) },
        { id: 'used', header: translate(locale, 'xwhmServer.linuxTools.used'), numeric: true, cell: (row) => row.usedBytes === null ? '—' : formatBytes(row.usedBytes, locale) },
        {
          id: 'state', header: translate(locale, 'common.status'), mobileRole: 'metric',
          cell: (row) => <StatusBadge tone={row.mounted ? 'ok' : 'warn'} label={row.mounted ? translate(locale, 'xwhmServer.linuxTools.mounted') : translate(locale, 'xwhmServer.linuxTools.notMounted')} />,
        },
      ]}
      actions={[{
        id: 'mount',
        path: '',
        label: translate(locale, 'xwhmServer.linuxTools.mount'),
        icon: <HardDrive className="size-4" />,
        done: translate(locale, 'xwhmServer.linuxTools.mountedDone'),
        disabled: (row) => row.mounted,
      }]}
      addLabel={translate(locale, 'xwhmServer.linuxTools.addRamDisk')}
      emptyTitle={translate(locale, 'xwhmServer.linuxTools.noRamDisks')}
      emptyDescription={translate(locale, 'xwhmServer.linuxTools.ramDiskFastFolderMemory')}
      removeDescription={translate(locale, 'xwhmServer.linuxTools.allFilesRamDiskLost')}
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
        { id: 'name', kind: 'text', initial: '', required: true, label: translate(locale, 'xwhmServer.common.name') },
        { id: 'content', kind: 'lines', initial: '', required: true, label: translate(locale, 'xwhmServer.common.command') },
      ]}
      columns={() => [
        { id: 'name', header: translate(locale, 'xwhmServer.common.name'), mobileRole: 'primary', sortValue: (row) => row.name, cell: (row) => <span className="font-medium text-text">{row.name}</span> },
        { id: 'content', header: translate(locale, 'xwhmServer.common.command'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono text-[12px] wrap-anywhere">{row.content}</Bdi> },
        {
          id: 'insert', header: translate(locale, 'xwhmServer.linuxTools.terminal'),
          cell: (row) => (
            <Button size="sm" disabled={!onInsert} leadingIcon={<CornerDownLeft className="size-4" />} onClick={() => onInsert?.(row.content)}>
              {translate(locale, 'xwhmServer.linuxTools.insert')}
            </Button>
          ),
        },
      ]}
      addLabel={translate(locale, 'xwhmServer.linuxTools.saveCommand')}
      emptyTitle={translate(locale, 'xwhmServer.linuxTools.noSavedCommands')}
      emptyDescription={translate(locale, 'xwhmServer.linuxTools.keepCommandsUseOftenInsert')}
      removeDescription={translate(locale, 'xwhmServer.linuxTools.onlySavedTextRemovedCannot')}
    />
  )
}
