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
  Form,
  Input,
  Switch,
  TableSkeleton,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { ALL_RESELLER_ACLS } from '../accounts/reseller-acls.ts'
import { extractErrorInfo } from './shared.tsx'
import './messages.ts'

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
  const names = new Map(ALL_RESELLER_ACLS.map(acl => [acl.key as string, translate(locale, acl.label)]))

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
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.registeredAppsSection.applicationSaved') })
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
      header: translate(locale, 'xwhmServer.registeredAppsSection.application'),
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
      header: translate(locale, 'xwhmServer.registeredAppsSection.shown'),
      mobileRole: 'secondary',
      cell: row => row.acls.length === 0
        ? translate(locale, 'xwhmServer.registeredAppsSection.rootOnly')
        : `${translate(locale, 'xwhmServer.registeredAppsSection.rootResellers')}: ${row.acls.map(acl => names.get(acl) ?? acl).join(', ')}`,
    },
  ]

  const rowActions: readonly RowAction<RegisteredApp>[] = [
    {
      id: 'edit',
      action: row => <Button size="sm" variant="secondary" iconOnly aria-label={`${t('common.edit')} ${row.displayName}`} onClick={() => setEditing({ app: row, saved: true })}><Pencil className="size-4" aria-hidden="true" /></Button>,
    },
    {
      id: 'delete',
      action: row => <Button size="sm" variant="ghost" iconOnly aria-label={`${t('common.delete')} ${row.displayName}`} onClick={() => setRemoving(row)}><Trash2 className="size-4 text-bad" aria-hidden="true" /></Button>,
    },
  ]

  return (
    <>
      <DataTable
        rows={data.apps}
        columns={columns}
        rowActions={rowActions}
        getRowId={row => row.name}
        getRowLabel={row => row.displayName}
        toolbarExtra={<Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={() => setEditing({ app: NEW_APP, saved: false })}>{translate(locale, 'xwhmServer.registeredAppsSection.registerApplication')}</Button>}
        emptyTitle={translate(locale, 'xwhmServer.registeredAppsSection.noApplicationsRegistered')}
        emptyDescription={translate(locale, 'xwhmServer.registeredAppsSection.registeredApplicationLinkXwhmHome')}
      />
      <Dialog
        open={editing !== null}
        onOpenChange={(open) => { if (!open) close() }}
        busy={busy}
        title={editing?.saved ? translate(locale, 'xwhmServer.registeredAppsSection.editApplication') : translate(locale, 'xwhmServer.registeredAppsSection.registerApplication')}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={close}>{t('common.cancel')}</Button>
            <Button type="submit" form="registered-app-form" variant="primary" loading={busy}>{t('common.save')}</Button>
          </>
        }
      >
        {editing && (
          <Form id="registered-app-form" className="ds-form" onSubmit={event => void save(event)}>
            {problem && <ErrorState message={problem} />}
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label={translate(locale, 'xwhmServer.registeredAppsSection.displayName')} required>
                {({ id }) => <Input id={id} maxLength={80} value={editing.app.displayName} onChange={event => change({ displayName: event.target.value })} />}
              </Field>
              <Field label={translate(locale, 'xwhmServer.registeredAppsSection.name')} hint={translate(locale, 'xwhmServer.registeredAppsSection.lowercaseLettersDigits')} required>
                {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr maxLength={64} disabled={editing.saved} value={editing.app.name} onChange={event => change({ name: event.target.value })} />}
              </Field>
            </div>
            <Field label={translate(locale, 'xwhmServer.common.address')} required>
              {({ id }) => <Input id={id} type="url" technicalLtr value={editing.app.url} onChange={event => change({ url: event.target.value.trim() })} />}
            </Field>
            <fieldset className="space-y-2">
              <legend className="text-[13px] font-medium text-text">{translate(locale, 'xwhmServer.registeredAppsSection.alsoShowResellersAnyPrivileges')}</legend>
              <div className="grid grid-cols-1 gap-x-8 gap-y-2 sm:grid-cols-2">
                {ALL_RESELLER_ACLS.map(acl => (
                  <Switch
                    key={acl.key}
                    label={translate(locale, acl.label)}
                    checked={editing.app.acls.includes(acl.key)}
                    onCheckedChange={on => change({ acls: on ? [...editing.app.acls, acl.key] : editing.app.acls.filter(key => key !== acl.key) })}
                  />
                ))}
              </div>
            </fieldset>
          </Form>
        )}
      </Dialog>
      <ConfirmDialog
        reversible
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={translate(locale, 'xwhmServer.registeredAppsSection.removeApplication')}
        description={translate(locale, 'xwhmServer.registeredAppsSection.linkDisappearsXwhmHomeAdd')}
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
