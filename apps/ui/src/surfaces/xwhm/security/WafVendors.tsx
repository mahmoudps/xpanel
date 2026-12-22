import { ArrowUpCircle, Plus, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { ActionMenu, Bdi, Button, ConfirmDialog, DataTable, Dialog, Drawer, ErrorState, Field, Input, Skeleton, StatusBadge, Switch, useToast } from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { bi, extractErrorInfo } from '../server/shared.tsx'

interface Vendor {
  readonly id: string
  readonly name: string
  readonly description: string
  readonly docsUrl: string | null
  readonly metadataUrl: string
  readonly version: string
  readonly enabled: boolean
  readonly autoUpdate: boolean
  readonly disabledFiles: readonly string[]
}

interface VendorsView {
  readonly revision: string
  readonly policy: { readonly crsDisabledFiles: readonly string[]; readonly vendors: readonly Vendor[] }
  readonly files: Readonly<Record<string, readonly string[]>>
  readonly crsFiles: readonly string[]
}

/** The rule set of the distribution's package. It updates with the system and is not removed here. */
const PACKAGED = 'crs'

interface Preview {
  readonly revision: string
  readonly url: string
  readonly vendor: { readonly id: string; readonly name: string; readonly description: string; readonly version: string }
  readonly files: readonly string[]
  readonly installedVersion: string | null
}

const BASE = '/api/server/sec/waf-vendors'

/** Rule sets of other publishers that ModSecurity loads beside the OWASP rules. */
export function WafVendors() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<VendorsView>(BASE, { signal }),
    { deps: [locale] },
  )
  const [busy, setBusy] = useState(false)
  const [url, setUrl] = useState<string | null>(null)
  const [preview, setPreview] = useState<Preview | null>(null)
  const [refused, setRefused] = useState<string | null>(null)
  const [filesOf, setFilesOf] = useState<string | null>(null)
  const [removing, setRemoving] = useState<Vendor | null>(null)
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />

  const packaged: Vendor = {
    id: PACKAGED,
    name: 'OWASP CRS',
    description: bi(locale, 'Installed with ModSecurity from the system packages.', 'مثبّتة مع ModSecurity من حزم النظام.'),
    docsUrl: null,
    metadataUrl: '',
    version: '—',
    enabled: data.policy.crsDisabledFiles.length < data.crsFiles.length,
    autoUpdate: false,
    disabledFiles: data.policy.crsDisabledFiles,
  }
  const sets = data.crsFiles.length > 0 ? [packaged, ...data.policy.vendors] : data.policy.vendors
  const filesIn = (id: string) => (id === PACKAGED ? data.crsFiles : data.files[id] ?? [])

  const change = async (id: string, next: Partial<Vendor>) => {
    setBusy(true)
    try {
      const policy = id === PACKAGED
        ? { ...data.policy, crsDisabledFiles: next.disabledFiles ?? (next.enabled ? [] : data.crsFiles) }
        : { ...data.policy, vendors: data.policy.vendors.map(vendor => (vendor.id === id ? { ...vendor, ...next } : vendor)) }
      await apiPut(BASE, { policy, expectedRevision: data.revision })
    } catch (err) {
      pushToast({ tone: 'bad', title: bi(locale, 'The rule set was not changed', 'لم تتغيّر مجموعة القواعد'), description: extractErrorInfo(err, locale).message })
    } finally {
      setBusy(false)
    }
    await reload()
  }

  const ask = async (address: string) => {
    setBusy(true)
    setRefused(null)
    try {
      setPreview(await apiPost<Preview>(`${BASE}/preview`, { url: address.trim() }))
    } catch (err) {
      setRefused(extractErrorInfo(err, locale).message)
    } finally {
      setBusy(false)
    }
  }

  const install = async () => {
    if (!preview) return
    setBusy(true)
    setRefused(null)
    try {
      await apiPost(`${BASE}/install`, { url: preview.url, expectedRevision: preview.revision })
      setUrl(null)
      pushToast({ tone: 'ok', title: bi(locale, 'Rule set installed', 'ثُبّتت مجموعة القواعد'), description: preview.vendor.name })
      await reload()
    } catch (err) {
      setRefused(extractErrorInfo(err, locale).message)
    } finally {
      setBusy(false)
    }
  }

  const open = (address: string) => {
    setPreview(null)
    setRefused(null)
    setUrl(address)
    if (address) void ask(address)
  }

  const shown = sets.find(vendor => vendor.id === filesOf)
  const add = <Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={() => open('')}>{bi(locale, 'Add vendor', 'إضافة مزوّد')}</Button>
  return (
    <>
      <DataTable
        rows={sets}
        getRowId={(row) => row.id}
        getRowLabel={(row) => row.name}
        searchable
        toolbarExtra={sets.length > 0 ? add : null}
        emptyTitle={bi(locale, 'No rule vendors', 'لا يوجد مزوّدو قواعد')}
        emptyDescription={bi(locale, 'Add a vendor by the address of its metadata file.', 'أضف مزوّدًا بعنوان ملف بياناته.')}
        emptyAction={add}
        columns={[
          {
            id: 'name', header: bi(locale, 'Rule set', 'مجموعة القواعد'), mobileRole: 'primary', sortValue: (row) => row.name,
            cell: (row) => (
              <div>
                <div className="font-medium text-text">{row.name}</div>
                <div className="text-[12px] text-text-2">{row.description}</div>
              </div>
            ),
          },
          { id: 'version', header: bi(locale, 'Version', 'الإصدار'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono">{row.version}</Bdi> },
          {
            id: 'files', header: bi(locale, 'Rule files', 'ملفات القواعد'), numeric: true,
            cell: (row) => {
              const count = filesIn(row.id).length
              return <Bdi>{count - row.disabledFiles.length} / {count}</Bdi>
            },
          },
          {
            id: 'state', header: bi(locale, 'Status', 'الحالة'), mobileRole: 'metric',
            cell: (row) => (
              <div className="flex flex-wrap gap-2">
                <StatusBadge tone={row.enabled ? 'ok' : 'neutral'} label={row.enabled ? t('common.enabled') : t('common.disabled')} />
                {row.autoUpdate && <StatusBadge tone="info" label={bi(locale, 'Updates nightly', 'يتحدث كل ليلة')} />}
              </div>
            ),
          },
          {
            id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
            cell: (row) => (
              <ActionMenu
                label={`${t('common.actions')}: ${row.name}`}
                items={[
                  { id: 'files', label: bi(locale, 'Settings and rule files', 'الإعدادات وملفات القواعد'), onSelect: () => setFilesOf(row.id) },
                  { id: 'update', label: bi(locale, 'Check for an update', 'البحث عن تحديث'), icon: <ArrowUpCircle className="size-4" />, disabled: !row.metadataUrl, onSelect: () => open(row.metadataUrl) },
                  ...(row.id === PACKAGED ? [] : [{ id: 'delete', label: t('common.delete'), icon: <Trash2 className="size-4" />, destructive: true, onSelect: () => setRemoving(row) }]),
                ]}
              />
            ),
          },
        ]}
      />

      <Dialog
        open={url !== null}
        onOpenChange={(next) => { if (!next) setUrl(null) }}
        title={bi(locale, 'Install a rule set', 'تثبيت مجموعة قواعد')}
        description={bi(locale, 'The server downloads the files, checks the published digest and tests the web server before it uses them.', 'ينزّل الخادم الملفات ويتحقق من البصمة المنشورة ويختبر خادم الويب قبل استخدامها.')}
        footer={
          <div className="flex flex-wrap justify-end gap-2">
            <Button variant="ghost" onClick={() => setUrl(null)}>{t('common.cancel')}</Button>
            {preview
              ? <Button variant="primary" loading={busy} onClick={() => void install()}>{preview.installedVersion ? bi(locale, 'Install this version', 'تثبيت هذا الإصدار') : bi(locale, 'Install', 'تثبيت')}</Button>
              : <Button variant="primary" loading={busy} disabled={!url?.trim()} onClick={() => void ask(url ?? '')}>{bi(locale, 'Review', 'مراجعة')}</Button>}
          </div>
        }
      >
        <div className="ds-form">
          {refused && <ErrorState message={refused} />}
          <Field label={bi(locale, 'Address of the vendor metadata', 'عنوان بيانات المزوّد')} hint={bi(locale, 'An https address that ends in .yaml (cPanel format) or .json.', 'عنوان https ينتهي بـ ‎.yaml (صيغة cPanel) أو ‎.json.')} required>
            {({ id, describedBy }) => (
              <Input id={id} aria-describedby={describedBy} technicalLtr value={url ?? ''} onChange={(event) => { setUrl(event.target.value); setPreview(null) }} />
            )}
          </Field>
          {preview && (
            <div className="grid gap-2 text-[14px]">
              <div className="font-medium text-text">{preview.vendor.name} <Bdi className="font-mono">{preview.vendor.version}</Bdi></div>
              <p className="text-text-2">{preview.vendor.description}</p>
              {preview.installedVersion && <p>{bi(locale, 'Installed now:', 'المثبّت الآن:')} <Bdi className="font-mono">{preview.installedVersion}</Bdi></p>}
              <details>
                <summary className="cursor-pointer py-2 text-accent">{bi(locale, `${preview.files.length} rule files`, `${preview.files.length} ملفات قواعد`)}</summary>
                <ul dir="ltr" className="font-mono text-[12px]">{preview.files.map(file => <li key={file}>{file}</li>)}</ul>
              </details>
            </div>
          )}
        </div>
      </Dialog>

      <Drawer
        open={shown !== undefined}
        onOpenChange={(next) => { if (!next) setFilesOf(null) }}
        title={shown?.name ?? ''}
        footer={<Button variant="primary" onClick={() => setFilesOf(null)}>{t('common.close')}</Button>}
      >
        {shown && (
          <div className="ds-form">
            <Switch checked={shown.enabled} disabled={busy} onCheckedChange={(enabled) => void change(shown.id, { enabled })} label={bi(locale, 'Use this rule set', 'استخدام مجموعة القواعد هذه')} />
            {shown.id !== PACKAGED && <Switch checked={shown.autoUpdate} disabled={busy} onCheckedChange={(autoUpdate) => void change(shown.id, { autoUpdate })} label={bi(locale, 'Update it every night', 'تحديثها كل ليلة')} />}
            {filesIn(shown.id).map(file => (
              <Switch
                key={file}
                checked={!shown.disabledFiles.includes(file)}
                disabled={busy}
                onCheckedChange={(on) => void change(shown.id, {
                  disabledFiles: on ? shown.disabledFiles.filter(name => name !== file) : [...shown.disabledFiles, file],
                })}
                label={file}
              />
            ))}
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={removing !== null}
        onOpenChange={(next) => { if (!next) setRemoving(null) }}
        title={bi(locale, 'Remove this rule set?', 'إزالة مجموعة القواعد هذه؟')}
        description={bi(locale, 'Sites lose the protection of its rules and its files are deleted. This cannot be undone, but you can add the set again.', 'تفقد المواقع حماية قواعدها وتُحذف ملفاتها. لا يمكن التراجع، لكن يمكنك إضافة المجموعة من جديد.')}
        targetLabel={removing?.name ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removing) return
          await apiPost(`${BASE}/remove`, { id: removing.id, expectedRevision: data.revision })
          await reload()
        }}
      />
    </>
  )
}
