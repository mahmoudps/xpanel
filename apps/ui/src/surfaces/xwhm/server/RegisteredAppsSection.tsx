import { Pencil, Plus, Trash2 } from 'lucide-react'
import { useState, type FormEvent } from 'react'
import {
  Bdi,
  Button,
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
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { ALL_RESELLER_ACLS } from '../accounts/shared.tsx'
import { bi, extractErrorInfo } from './shared.tsx'

interface RegisteredApp {
  readonly name: string
  readonly displayName: string
  readonly url: string
  readonly acls: readonly string[]
}

const NEW_APP: RegisteredApp = { name: '', displayName: '', url: 'https://', acls: [] }

/** Links to other administration tools, shown on the xWHM home to root and to chosen resellers. */
export function RegisteredAppsSection() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const route = '/api/server/registered-apps'
  const { data, error: loadError, reload } = useLiveResource(signal => apiGet<{ apps: RegisteredApp[] }>(route, { signal }))
  const [editing, setEditing] = useState<{ app: RegisteredApp; saved: boolean } | null>(null)
  const [removing, setRemoving] = useState<RegisteredApp | null>(null)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const names = new Map(ALL_RESELLER_ACLS.map(acl => [acl.key as string, bi(locale, acl.en, acl.ar)]))

  const close = () => {
    setEditing(null)
    setProblem(null)
  }
  const change = (next: Partial<RegisteredApp>) => setEditing(current => current && { ...current, app: { ...current.app, ...next } })
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (!editing || busy) return
    setBusy(true)
    setProblem(null)
    try {
      await apiPost(route, editing.app)
      close()
      await reload()
      pushToast({ tone: 'ok', title: bi(locale, 'Application saved', 'حُفظ التطبيق') })
    } catch (err) {
      setProblem(extractErrorInfo(err, locale).message)
    } finally {
      setBusy(false)
    }
  }

  if (!data) {
    return loadError
      ? <ErrorState message={extractErrorInfo(loadError, locale).message} onRetry={() => void reload()} />
      : <TableSkeleton rows={3} columns={3} />
  }

  const columns: readonly DataTableColumn<RegisteredApp>[] = [
    {
      id: 'name',
      header: bi(locale, 'Application', 'التطبيق'),
      mobileRole: 'primary',
      sortValue: row => row.displayName,
      cell: row => (
        <div className="min-w-0">
          <div className="font-medium text-text" dir="auto">{row.displayName}</div>
          <Bdi className="block truncate text-[13px] text-muted">{row.url}</Bdi>
        </div>
      ),
    },
    {
      id: 'acls',
      header: bi(locale, 'Shown to', 'يظهر لـ'),
      mobileRole: 'secondary',
      cell: row => row.acls.length === 0
        ? bi(locale, 'Root only', 'الجذر فقط')
        : `${bi(locale, 'Root and resellers with', 'الجذر والموزعون بصلاحية')}: ${row.acls.map(acl => names.get(acl) ?? acl).join(', ')}`,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex justify-end gap-2">
          <Button size="sm" variant="secondary" iconOnly aria-label={`${t('common.edit')} ${row.displayName}`} onClick={() => setEditing({ app: row, saved: true })}><Pencil className="size-4" aria-hidden="true" /></Button>
          <Button size="sm" variant="danger" iconOnly aria-label={`${t('common.delete')} ${row.displayName}`} onClick={() => setRemoving(row)}><Trash2 className="size-4" aria-hidden="true" /></Button>
        </div>
      ),
    },
  ]

  return (
    <>
      <DataTable
        rows={data.apps}
        columns={columns}
        getRowId={row => row.name}
        getRowLabel={row => row.displayName}
        toolbarExtra={<Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={() => setEditing({ app: NEW_APP, saved: false })}>{bi(locale, 'Register application', 'تسجيل تطبيق')}</Button>}
        emptyTitle={bi(locale, 'No applications registered', 'لا توجد تطبيقات مسجلة')}
        emptyDescription={bi(locale, 'A registered application is a link on the xWHM home.', 'التطبيق المسجل رابط في الصفحة الرئيسية لـ xWHM.')}
      />
      <Dialog
        open={editing !== null}
        onOpenChange={(open) => { if (!open) close() }}
        busy={busy}
        title={editing?.saved ? bi(locale, 'Edit application', 'تعديل التطبيق') : bi(locale, 'Register application', 'تسجيل تطبيق')}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={close}>{t('common.cancel')}</Button>
            <Button type="submit" form="registered-app-form" variant="primary" loading={busy}>{t('common.save')}</Button>
          </>
        }
      >
        {editing && (
          <form id="registered-app-form" className="ds-form" noValidate onSubmit={event => void save(event)}>
            {problem && <ErrorState message={problem} />}
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label={bi(locale, 'Display name', 'الاسم الظاهر')} required>
                {({ id }) => <Input id={id} maxLength={80} value={editing.app.displayName} onChange={event => change({ displayName: event.target.value })} />}
              </Field>
              <Field label={bi(locale, 'Name', 'المعرّف')} hint={bi(locale, 'Lowercase letters, digits, - and _.', 'أحرف إنجليزية صغيرة وأرقام و- و_.')} required>
                {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr maxLength={64} disabled={editing.saved} value={editing.app.name} onChange={event => change({ name: event.target.value })} />}
              </Field>
            </div>
            <Field label={bi(locale, 'Address', 'العنوان')} required>
              {({ id }) => <Input id={id} type="url" technicalLtr value={editing.app.url} onChange={event => change({ url: event.target.value.trim() })} />}
            </Field>
            <fieldset className="space-y-2">
              <legend className="text-[13px] font-medium text-text">{bi(locale, 'Also show to resellers with any of these privileges', 'إظهاره أيضًا للموزعين بأي من هذه الصلاحيات')}</legend>
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                {ALL_RESELLER_ACLS.map(acl => (
                  <Switch
                    key={acl.key}
                    label={bi(locale, acl.en, acl.ar)}
                    checked={editing.app.acls.includes(acl.key)}
                    onCheckedChange={on => change({ acls: on ? [...editing.app.acls, acl.key] : editing.app.acls.filter(key => key !== acl.key) })}
                  />
                ))}
              </div>
            </fieldset>
          </form>
        )}
      </Dialog>
      <ConfirmDialog
        reversible
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={bi(locale, 'Remove application', 'إزالة التطبيق')}
        description={bi(locale, 'Its link disappears from the xWHM home. You can add the application again.', 'يختفي رابطه من الصفحة الرئيسية لـ xWHM. يمكنك إضافة التطبيق من جديد.')}
        targetLabel={removing?.displayName ?? ''}
        destructive
        onConfirm={async () => {
          if (!removing) return
          await apiDelete(`${route}/${encodeURIComponent(removing.name)}`)
          await reload()
        }}
      />
    </>
  )
}
