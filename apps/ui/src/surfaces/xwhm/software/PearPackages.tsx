import { ArrowUpCircle, Download, Search, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { ActionMenu, Bdi, Button, ConfirmDialog, DataTable, EmptyState, ErrorState, Input, Select, Skeleton, StatusBadge, useToast } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { bi, extractErrorInfo } from '../server/shared.tsx'
import { PackageLogs, PackageResult } from './package-jobs.tsx'

interface PearView {
  readonly version: string | null
  readonly versions: readonly string[]
  readonly state: 'read' | 'not_installed' | 'unavailable'
  readonly requiredPackage?: string
  readonly packages: readonly PearPackage[]
}

interface PearPackage {
  readonly name: string
  readonly version: string
  readonly state?: string
  readonly summary?: string
}

type Operation = 'setup' | 'install' | 'upgrade' | 'uninstall'

const BASE = '/api/server/services/pear'

/** PEAR packages every account can use, for one PHP version at a time. */
export function PearPackages() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [chosen, setChosen] = useState('')
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<PearView>(chosen ? `${BASE}?version=${chosen}` : BASE, { signal }),
    { deps: [chosen, locale], topics: ['state', 'job'] },
  )
  const [term, setTerm] = useState('')
  const [results, setResults] = useState<readonly PearPackage[] | null>(null)
  const [busy, setBusy] = useState(false)
  const [job, setJob] = useState<string | null>(null)
  const [log, setLog] = useState<string | null>(null)
  const [removing, setRemoving] = useState<string | null>(null)
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const { version } = data
  if (!version) {
    return <EmptyState title={bi(locale, 'No PHP version is installed', 'لا يوجد إصدار PHP مثبّت')} />
  }

  const start = async (operation: Operation, name?: string) => {
    setBusy(true)
    try {
      const answer = await apiPost<{ job: { id: string } }>(`${BASE}/change`, { version, operation, name })
      setJob(answer.job.id)
      setResults(null)
    } catch (err) {
      pushToast({ tone: 'bad', title: bi(locale, 'PEAR was not changed', 'لم يتغيّر PEAR'), description: extractErrorInfo(err, locale).message })
    } finally {
      setBusy(false)
    }
  }
  const search = async () => {
    setBusy(true)
    try {
      setResults((await apiPost<{ results: PearPackage[] }>(`${BASE}/search`, { version, name: term.trim() })).results)
    } catch (err) {
      pushToast({ tone: 'bad', title: bi(locale, 'The search failed', 'فشل البحث'), description: extractErrorInfo(err, locale).message })
    } finally {
      setBusy(false)
    }
  }
  const have = new Set(data.packages.map(row => row.name.toLowerCase()))

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        <Select
          ariaLabel={bi(locale, 'PHP version', 'إصدار PHP')}
          value={version}
          onValueChange={(next) => { setChosen(next); setResults(null) }}
          options={data.versions.map(value => ({ value, label: `PHP ${value}`, technical: true }))}
        />
        {data.state === 'read' && (
          <form className="flex flex-wrap items-center gap-2" onSubmit={(event) => { event.preventDefault(); void search() }}>
            <Input
              aria-label={bi(locale, 'Package name on the PEAR channel', 'اسم الحزمة في قناة PEAR')}
              placeholder="Mail_Mime"
              technicalLtr
              value={term}
              onChange={(event) => setTerm(event.target.value)}
            />
            <Button type="submit" leadingIcon={<Search className="size-4" />} loading={busy} disabled={!term.trim()}>{t('common.search')}</Button>
          </form>
        )}
      </div>
      {job && <PackageResult id={job} onLog={setLog} />}

      {results && (
        <DataTable
          rows={results}
          getRowId={(row) => row.name}
          getRowLabel={(row) => row.name}
          emptyTitle={bi(locale, 'No package matches', 'لا توجد حزمة مطابقة')}
          columns={[
            { id: 'name', header: bi(locale, 'Search result', 'نتيجة البحث'), mobileRole: 'primary', cell: (row) => <div><Bdi className="font-mono font-medium text-text">{row.name}</Bdi><div className="text-[12px] text-text-2" dir="ltr">{row.summary}</div></div> },
            { id: 'version', header: bi(locale, 'Version', 'الإصدار'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono">{row.version}</Bdi> },
            {
              id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
              cell: (row) => have.has(row.name.toLowerCase())
                ? <StatusBadge tone="ok" label={bi(locale, 'Installed', 'مثبّتة')} />
                : <Button size="sm" variant="primary" disabled={busy} leadingIcon={<Download className="size-4" />} onClick={() => void start('install', row.name)}>{bi(locale, 'Install', 'تثبيت')}</Button>,
            },
          ]}
        />
      )}

      {data.state === 'not_installed' ? (
        <EmptyState
          title={bi(locale, `PEAR is not installed for PHP ${version}`, `لم يُثبَّت PEAR لإصدار PHP ${version}`)}
          description={data.requiredPackage && bi(locale, `The server installs the package ${data.requiredPackage}.`, `يثبّت الخادم الحزمة ${data.requiredPackage}.`)}
          action={<Button variant="primary" loading={busy} leadingIcon={<Download className="size-4" />} onClick={() => void start('setup')}>{bi(locale, 'Install PEAR', 'تثبيت PEAR')}</Button>}
        />
      ) : data.state === 'unavailable' ? (
        <ErrorState message={bi(locale, 'The PEAR packages of this PHP version could not be read.', 'تعذّرت قراءة حزم PEAR لهذا الإصدار من PHP.')} onRetry={() => void reload()} />
      ) : (
        <DataTable
          rows={data.packages}
          getRowId={(row) => row.name}
          getRowLabel={(row) => row.name}
          searchable
          emptyTitle={bi(locale, 'No PEAR packages', 'لا توجد حزم PEAR')}
          columns={[
            { id: 'name', header: bi(locale, 'Installed package', 'الحزمة المثبّتة'), mobileRole: 'primary', sortValue: (row) => row.name, cell: (row) => <Bdi className="font-mono font-medium text-text">{row.name}</Bdi> },
            { id: 'version', header: bi(locale, 'Version', 'الإصدار'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono">{row.version}</Bdi> },
            {
              id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
              cell: (row) => (
                <ActionMenu
                  label={`${t('common.actions')}: ${row.name}`}
                  items={[
                    { id: 'upgrade', label: bi(locale, 'Upgrade', 'ترقية'), icon: <ArrowUpCircle className="size-4" />, disabled: busy, onSelect: () => void start('upgrade', row.name) },
                    { id: 'delete', label: t('common.delete'), icon: <Trash2 className="size-4" />, destructive: true, disabled: busy, onSelect: () => setRemoving(row.name) },
                  ]}
                />
              ),
            },
          ]}
        />
      )}
      {log && <PackageLogs id={log} onClose={() => setLog(null)} />}
      <ConfirmDialog
        reversible
        open={removing !== null}
        onOpenChange={(next) => { if (!next) setRemoving(null) }}
        title={bi(locale, 'Remove this PEAR package?', 'إزالة حزمة PEAR هذه؟')}
        description={bi(locale, 'Sites that load it from the server library stop finding it. You can install it again.', 'لن تجدها المواقع التي تحمّلها من مكتبة الخادم. يمكنك تثبيتها من جديد.')}
        targetLabel={removing ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => { if (removing) await start('uninstall', removing) }}
      />
    </div>
  )
}
