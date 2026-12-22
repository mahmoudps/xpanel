import { Download, Plus, Trash2, Upload } from 'lucide-react'
import { useState, type FormEvent } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  Switch,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { parseApiFailure } from './shared.tsx'
import './messages.ts'

interface InstalledPlugin {
  readonly name: string
  readonly items: readonly { readonly id: string; readonly name: string }[]
  readonly installedAt?: string
  readonly installedBy?: string
}

interface PluginPackage {
  readonly name: string
}

/** Saves a plugin package as the file that installs it on another server. */
function savePackage(pkg: PluginPackage): void {
  const url = URL.createObjectURL(new Blob([JSON.stringify(pkg, null, 2)], { type: 'application/json' }))
  const link = document.createElement('a')
  link.href = url
  link.download = `${pkg.name}.xpanel-plugin.json`
  link.click()
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export async function iconOf(file: File): Promise<{ type: string; data: string }> {
  const bytes = new Uint8Array(await file.arrayBuffer())
  return { type: file.type, data: btoa(Array.from(bytes, byte => String.fromCharCode(byte)).join('')) }
}

const EMPTY_LINK = { plugin: '', id: '', name: '', group: '', priority: '50', uri: 'https://', limited: false }

/** Panel plugins: links an administrator adds to every account's home. */
export function PluginsSection() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const route = '/api/server/plugins'
  const { data, error: loadError, reload } = useLiveResource(signal => apiGet<{ plugins: InstalledPlugin[] }>(route, { signal }))
  const [file, setFile] = useState<File | null>(null)
  const [overwrite, setOverwrite] = useState(false)
  const [creating, setCreating] = useState(false)
  const [form, setForm] = useState(EMPTY_LINK)
  const [icon, setIcon] = useState<File | null>(null)
  const [removing, setRemoving] = useState<InstalledPlugin | null>(null)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<{ at: 'list' | 'create'; message: string } | null>(null)

  const run = async (at: 'list' | 'create', work: () => Promise<string | void>) => {
    setBusy(true)
    setProblem(null)
    try {
      const done = await work()
      if (done) pushToast({ tone: 'ok', title: done })
    } catch (err) {
      setProblem({ at, message: err instanceof SyntaxError ? translate(locale, 'xwhmSoftware.pluginsSection.fileNotPluginPackage') : parseApiFailure(err, locale).message })
    } finally {
      setBusy(false)
    }
  }
  const importFile = () => run('list', async () => {
    if (!file) return
    await apiPost(route, { package: JSON.parse(await file.text()) as unknown, overwrite })
    setFile(null)
    await reload()
    return translate(locale, 'xwhmSoftware.pluginsSection.pluginInstalled')
  })
  const download = (name: string) => run('list', async () => {
    savePackage(await apiGet<PluginPackage>(`${route}/${encodeURIComponent(name)}/package`))
  })
  const closeCreate = () => {
    setCreating(false)
    setForm(EMPTY_LINK)
    setIcon(null)
    setProblem(null)
  }
  const create = (install: boolean) => run('create', async () => {
    if (!icon) return
    const pkg = await apiPost<PluginPackage>('/api/server/plugin-generator', {
      name: form.plugin.trim(),
      overwrite: false,
      items: [{
        id: form.id.trim(),
        name: form.name.trim(),
        group: form.group.trim(),
        priority: Number(form.priority),
        uri: form.uri.trim(),
        feature: form.limited ? `plugin:${form.id.trim()}` : null,
        icon: await iconOf(icon),
      }],
    })
    if (install) {
      await apiPost(route, { package: pkg, overwrite: false })
      await reload()
    } else {
      savePackage(pkg)
    }
    closeCreate()
    return install ? translate(locale, 'xwhmSoftware.pluginsSection.pluginInstalled') : translate(locale, 'xwhmSoftware.pluginsSection.pluginPackageSaved')
  })

  if (!data) {
    return loadError
      ? <ErrorState message={parseApiFailure(loadError, locale).message} onRetry={() => void reload()} />
      : <TableSkeleton rows={3} columns={4} />
  }

  const columns: readonly DataTableColumn<InstalledPlugin>[] = [
    { id: 'name', header: translate(locale, 'xwhmSoftware.pluginsSection.plugin'), mobileRole: 'primary', sortValue: row => row.name, cell: row => <Bdi className="font-medium">{row.name}</Bdi> },
    { id: 'items', header: translate(locale, 'xwhmSoftware.pluginsSection.links'), mobileRole: 'secondary', cell: row => <span dir="auto">{row.items.map(item => item.name).join(', ')}</span> },
    { id: 'count', header: translate(locale, 'xwhmSoftware.pluginsSection.numberLinks'), align: 'end', numeric: true, sortValue: row => row.items.length, cell: row => formatNumber(row.items.length, locale) },
    {
      id: 'installed',
      header: translate(locale, 'xwhmSoftware.pluginsSection.installed'),
      sortValue: row => row.installedAt ?? '',
      cell: row => <Bdi>{row.installedAt ? `${formatDateTime(row.installedAt, locale)} ${row.installedBy ?? ''}` : '-'}</Bdi>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex justify-end gap-2">
          <Button size="sm" variant="secondary" iconOnly disabled={busy} aria-label={translate(locale, 'xwhmSoftware.pluginsSection.downloadName', { name: row.name })} onClick={() => void download(row.name)}><Download className="size-4" aria-hidden="true" /></Button>
          <Button size="sm" variant="danger" iconOnly disabled={busy} aria-label={`${t('common.delete')} ${row.name}`} onClick={() => setRemoving(row)}><Trash2 className="size-4" aria-hidden="true" /></Button>
        </div>
      ),
    },
  ]
  const text = (key: 'plugin' | 'id' | 'name' | 'group' | 'uri', label: string, hint?: string, ltr = false) => (
    <Field label={label} hint={hint} required>
      {({ id, describedBy }) => (
        <Input id={id} aria-describedby={describedBy} technicalLtr={ltr} value={form[key]} onChange={event => setForm(current => ({ ...current, [key]: event.target.value }))} />
      )}
    </Field>
  )

  return (
    <div className="space-y-6">
      {problem?.at === 'list' && <ErrorState message={problem.message} />}
      <DataTable
        rows={data.plugins}
        columns={columns}
        getRowId={row => row.name}
        getRowLabel={row => row.name}
        toolbarExtra={<Button variant="secondary" leadingIcon={<Plus className="size-4" />} onClick={() => setCreating(true)}>{translate(locale, 'xwhmSoftware.pluginsSection.createPlugin')}</Button>}
        emptyTitle={translate(locale, 'xwhmSoftware.pluginsSection.noPluginsInstalled')}
        emptyDescription={translate(locale, 'xwhmSoftware.pluginsSection.createPluginInstallPackageBelow')}
      />
      <Card>
        <CardHeader
          title={translate(locale, 'xwhmSoftware.pluginsSection.installPackage')}
          subtitle={translate(locale, 'xwhmSoftware.pluginsSection.pluginAddsLinksIconsAccount')}
        />
        <CardBody className="space-y-4">
          <input
            type="file"
            accept="application/json,.json"
            disabled={busy}
            onChange={event => setFile(event.target.files?.[0] ?? null)}
            aria-label={translate(locale, 'xwhmSoftware.pluginsSection.pluginPackageFile')}
            className="ds-input max-w-md"
          />
          <Switch checked={overwrite} onCheckedChange={setOverwrite} disabled={busy} label={translate(locale, 'xwhmSoftware.pluginsSection.replaceExistingPluginSameName')} />
          <Button variant="primary" leadingIcon={<Upload className="size-4" />} disabled={busy || !file} onClick={() => void importFile()}>{translate(locale, 'xwhmSoftware.common.install')}</Button>
        </CardBody>
      </Card>

      <Dialog
        open={creating}
        onOpenChange={(open) => { if (!open) closeCreate() }}
        busy={busy}
        title={translate(locale, 'xwhmSoftware.pluginsSection.createPlugin')}
        footer={
          <>
            <Button variant="secondary" disabled={busy || !icon} onClick={() => void create(false)}>{translate(locale, 'xwhmSoftware.pluginsSection.savePackageFile')}</Button>
            <Button type="submit" form="plugin-form" variant="primary" loading={busy} disabled={!icon}>{translate(locale, 'xwhmSoftware.common.install')}</Button>
          </>
        }
      >
        <form id="plugin-form" className="ds-form" noValidate onSubmit={(event: FormEvent) => { event.preventDefault(); void create(true) }}>
          {problem?.at === 'create' && <ErrorState message={problem.message} />}
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            {text('plugin', translate(locale, 'xwhmSoftware.pluginsSection.pluginName'), translate(locale, 'xwhmSoftware.pluginsSection.lowercaseLettersDigits'), true)}
            {text('id', translate(locale, 'xwhmSoftware.pluginsSection.linkId'), translate(locale, 'xwhmSoftware.pluginsSection.lowercaseLettersDigits'), true)}
            {text('name', translate(locale, 'xwhmSoftware.pluginsSection.linkName'))}
            {text('group', translate(locale, 'xwhmSoftware.common.group'))}
          </div>
          {text('uri', translate(locale, 'xwhmSoftware.pluginsSection.address'), translate(locale, 'xwhmSoftware.pluginsSection.panelPathHttpsAddress'), true)}
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field label={translate(locale, 'xwhmSoftware.pluginsSection.order199')}>
              {({ id }) => <Input id={id} type="number" min={1} max={99} technicalLtr value={form.priority} onChange={event => setForm(current => ({ ...current, priority: event.target.value }))} />}
            </Field>
            <Field label={translate(locale, 'xwhmSoftware.pluginsSection.icon')} hint={translate(locale, 'xwhmSoftware.pluginsSection.pngPlainSvg4848')} required>
              {({ id, describedBy }) => (
                <input id={id} aria-describedby={describedBy} type="file" accept="image/png,image/svg+xml" className="ds-input" onChange={event => setIcon(event.target.files?.[0] ?? null)} />
              )}
            </Field>
          </div>
          <Switch
            checked={form.limited}
            onCheckedChange={limited => setForm(current => ({ ...current, limited }))}
            label={translate(locale, 'xwhmSoftware.pluginsSection.letHostingPlansTurnLink')}
          />
        </form>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={translate(locale, 'xwhmSoftware.pluginsSection.removePlugin')}
        description={translate(locale, 'xwhmSoftware.pluginsSection.linksDisappearEveryAccountCannot')}
        targetLabel={removing?.name ?? ''}
        destructive
        onConfirm={async () => {
          if (!removing) return
          await apiDelete(`${route}/${encodeURIComponent(removing.name)}`)
          await reload()
          pushToast({ tone: 'ok', title: translate(locale, 'xwhmSoftware.pluginsSection.pluginRemoved') })
        }}
      />
    </div>
  )
}
