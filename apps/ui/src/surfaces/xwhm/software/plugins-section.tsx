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
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { bi, parseApiFailure } from './shared.tsx'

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
      setProblem({ at, message: err instanceof SyntaxError ? bi(locale, 'The file is not a plugin package.', 'الملف ليس حزمة إضافة.') : parseApiFailure(err, locale).message })
    } finally {
      setBusy(false)
    }
  }
  const importFile = () => run('list', async () => {
    if (!file) return
    await apiPost(route, { package: JSON.parse(await file.text()) as unknown, overwrite })
    setFile(null)
    await reload()
    return bi(locale, 'Plugin installed', 'ثُبتت الإضافة')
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
    return install ? bi(locale, 'Plugin installed', 'ثُبتت الإضافة') : bi(locale, 'Plugin package saved', 'حُفظت حزمة الإضافة')
  })

  if (!data) {
    return loadError
      ? <ErrorState message={parseApiFailure(loadError, locale).message} onRetry={() => void reload()} />
      : <TableSkeleton rows={3} columns={4} />
  }

  const columns: readonly DataTableColumn<InstalledPlugin>[] = [
    { id: 'name', header: bi(locale, 'Plugin', 'الإضافة'), mobileRole: 'primary', sortValue: row => row.name, cell: row => <Bdi className="font-medium">{row.name}</Bdi> },
    { id: 'items', header: bi(locale, 'Links', 'الروابط'), mobileRole: 'secondary', cell: row => <span dir="auto">{row.items.map(item => item.name).join(', ')}</span> },
    { id: 'count', header: bi(locale, 'Number of links', 'عدد الروابط'), align: 'end', numeric: true, sortValue: row => row.items.length, cell: row => formatNumber(row.items.length, locale) },
    {
      id: 'installed',
      header: bi(locale, 'Installed', 'التثبيت'),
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
          <Button size="sm" variant="secondary" iconOnly disabled={busy} aria-label={bi(locale, `Download ${row.name}`, `تنزيل ${row.name}`)} onClick={() => void download(row.name)}><Download className="size-4" aria-hidden="true" /></Button>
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
        toolbarExtra={<Button variant="secondary" leadingIcon={<Plus className="size-4" />} onClick={() => setCreating(true)}>{bi(locale, 'Create plugin', 'إنشاء إضافة')}</Button>}
        emptyTitle={bi(locale, 'No plugins installed', 'لا توجد إضافات مثبتة')}
        emptyDescription={bi(locale, 'Create a plugin or install a package below.', 'أنشئ إضافة أو ثبّت حزمة من الأسفل.')}
      />
      <Card>
        <CardHeader
          title={bi(locale, 'Install a package', 'تثبيت حزمة')}
          subtitle={bi(locale, 'A plugin adds links and icons to the account home. No third-party code runs.', 'تضيف الإضافة روابط وأيقونات إلى الصفحة الرئيسية للحساب، ولا تُنفَّذ أي شيفرة خارجية.')}
        />
        <CardBody className="space-y-4">
          <input
            type="file"
            accept="application/json,.json"
            disabled={busy}
            onChange={event => setFile(event.target.files?.[0] ?? null)}
            aria-label={bi(locale, 'Plugin package file', 'ملف حزمة الإضافة')}
            className="ds-input max-w-md"
          />
          <Switch checked={overwrite} onCheckedChange={setOverwrite} disabled={busy} label={bi(locale, 'Replace existing plugin of the same name', 'استبدال الإضافة الموجودة بنفس الاسم')} />
          <Button variant="primary" leadingIcon={<Upload className="size-4" />} disabled={busy || !file} onClick={() => void importFile()}>{bi(locale, 'Install', 'تثبيت')}</Button>
        </CardBody>
      </Card>

      <Dialog
        open={creating}
        onOpenChange={(open) => { if (!open) closeCreate() }}
        busy={busy}
        title={bi(locale, 'Create plugin', 'إنشاء إضافة')}
        footer={
          <>
            <Button variant="secondary" disabled={busy || !icon} onClick={() => void create(false)}>{bi(locale, 'Save package file', 'حفظ ملف الحزمة')}</Button>
            <Button type="submit" form="plugin-form" variant="primary" loading={busy} disabled={!icon}>{bi(locale, 'Install', 'تثبيت')}</Button>
          </>
        }
      >
        <form id="plugin-form" className="ds-form" noValidate onSubmit={(event: FormEvent) => { event.preventDefault(); void create(true) }}>
          {problem?.at === 'create' && <ErrorState message={problem.message} />}
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            {text('plugin', bi(locale, 'Plugin name', 'اسم الإضافة'), bi(locale, 'Lowercase letters, digits, - and _.', 'أحرف إنجليزية صغيرة وأرقام و- و_.'), true)}
            {text('id', bi(locale, 'Link id', 'معرّف الرابط'), bi(locale, 'Lowercase letters, digits, - and _.', 'أحرف إنجليزية صغيرة وأرقام و- و_.'), true)}
            {text('name', bi(locale, 'Link name', 'اسم الرابط'))}
            {text('group', bi(locale, 'Group', 'المجموعة'))}
          </div>
          {text('uri', bi(locale, 'Address', 'العنوان'), bi(locale, 'A panel path or an https address.', 'مسار في اللوحة أو عنوان https.'), true)}
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field label={bi(locale, 'Order (1 to 99)', 'الترتيب (1 إلى 99)')}>
              {({ id }) => <Input id={id} type="number" min={1} max={99} technicalLtr value={form.priority} onChange={event => setForm(current => ({ ...current, priority: event.target.value }))} />}
            </Field>
            <Field label={bi(locale, 'Icon', 'الأيقونة')} hint={bi(locale, 'PNG or plain SVG, 48 by 48 pixels.', 'PNG أو SVG بسيط بحجم 48 في 48 بكسل.')} required>
              {({ id, describedBy }) => (
                <input id={id} aria-describedby={describedBy} type="file" accept="image/png,image/svg+xml" className="ds-input" onChange={event => setIcon(event.target.files?.[0] ?? null)} />
              )}
            </Field>
          </div>
          <Switch
            checked={form.limited}
            onCheckedChange={limited => setForm(current => ({ ...current, limited }))}
            label={bi(locale, 'Let hosting plans turn this link off', 'السماح لخطط الاستضافة بإيقاف هذا الرابط')}
          />
        </form>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={bi(locale, 'Remove plugin', 'إزالة الإضافة')}
        description={bi(locale, 'Its links disappear from every account. This cannot be undone, but you can install it again.', 'تختفي روابطها من كل الحسابات. لا يمكن التراجع، لكن يمكنك تثبيتها من جديد.')}
        targetLabel={removing?.name ?? ''}
        destructive
        onConfirm={async () => {
          if (!removing) return
          await apiDelete(`${route}/${encodeURIComponent(removing.name)}`)
          await reload()
          pushToast({ tone: 'ok', title: bi(locale, 'Plugin removed', 'أُزيلت الإضافة') })
        }}
      />
    </div>
  )
}
