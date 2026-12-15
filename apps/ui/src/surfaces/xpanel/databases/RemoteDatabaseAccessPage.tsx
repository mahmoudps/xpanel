import { AlertTriangle, Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import {
  fetchRemoteDbAccess,
  hasWildcardOrBroadCidr,
  isGlobalAnyHostWildcard,
  mutateRemoteDbAccess,
  normalizeRemoteHostInput,
} from './api.ts'
import { useDbI18n } from './i18n.ts'
import type { RemoteDbAccessEntry, RemoteDbAccessResponse, WorkspacePageProps } from './types.ts'

export function RemoteDatabaseAccessPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection, td } = useDbI18n()
  const { pushToast } = useToast()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [policy, setPolicy] = useState<RemoteDbAccessResponse | null>(null)

  // Add / Edit Dialog
  const [editorOpen, setEditorOpen] = useState(false)
  const [editTarget, setEditTarget] = useState<RemoteDbAccessEntry | null>(null)
  const [hostInput, setHostInput] = useState('')
  const [commentInput, setCommentInput] = useState('')
  const [formError, setFormError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)

  // Remove Confirm
  const [removeTarget, setRemoveTarget] = useState<RemoteDbAccessEntry | null>(null)

  const loadPolicy = useCallback(async (isInitial = false) => {
    if (isInitial) setLoading(true)
    else setRefreshing(true)
    setLoadError(null)
    try {
      const data = await fetchRemoteDbAccess()
      setPolicy(data)
    } catch (err) {
      setLoadError({
        message: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        unknownOutcome: err instanceof ApiError ? err.unknownOutcome : false,
      })
    } finally {
      setLoading(false)
      setRefreshing(false)
    }
  }, [t])

  useEffect(() => {
    void loadPolicy(true)
  }, [loadPolicy])

  const canChange = policy?.capability.canChange === true
  const entries = policy?.entries ?? []

  const capabilityState: CapabilityState = useMemo(() => {
    if (!policy) return loadError ? 'unavailable' : (page.disposition ?? 'verified')
    if (policy.capability.canChange) return 'verified'
    if (policy.capability.reason === 'native_drift') return 'host-gated'
    return 'unavailable'
  }, [policy, loadError, page.disposition])

  const openAddDialog = useCallback(() => {
    setEditTarget(null)
    setHostInput('')
    setCommentInput('')
    setFormError(null)
    setEditorOpen(true)
  }, [])

  const openEditDialog = useCallback((entry: RemoteDbAccessEntry) => {
    setEditTarget(entry)
    setHostInput(entry.host)
    setCommentInput(entry.comment)
    setFormError(null)
    setEditorOpen(true)
  }, [])

  const showGlobalBlocked = isGlobalAnyHostWildcard(hostInput)
  const showWildcardWarning = !showGlobalBlocked && hasWildcardOrBroadCidr(hostInput)

  const handleSaveHost = async (e: FormEvent) => {
    e.preventDefault()
    if (!policy || !canChange || saving) return
    if (isGlobalAnyHostWildcard(hostInput)) {
      setFormError(td('remote.anyHostBlocked'))
      return
    }
    const normalized = normalizeRemoteHostInput(hostInput)
    if (!normalized) {
      setFormError(td('remote.invalidHost'))
      return
    }
    const cleanComment = commentInput.trim()
    setSaving(true)
    setFormError(null)
    try {
      const updated = editTarget
        ? await mutateRemoteDbAccess({
            action: 'edit',
            expectedRevision: policy.revision,
            host: editTarget.host,
            replacement: normalized,
            comment: cleanComment,
          })
        : await mutateRemoteDbAccess({
            action: 'add',
            expectedRevision: policy.revision,
            host: normalized,
            comment: cleanComment,
          })
      setPolicy(updated)
      pushToast({
        title: editTarget
          ? td('remote.hostUpdated', { host: normalized })
          : td('remote.hostAdded', { host: normalized }),
        tone: 'ok',
      })
      setEditorOpen(false)
    } catch (err) {
      setFormError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setSaving(false)
    }
  }

  const columns = useMemo<DataTableColumn<RemoteDbAccessEntry>[]>(() => [
    {
      id: 'host',
      header: td('remote.hostLabel'),
      sortValue: row => row.host,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.host}</Bdi>
        </span>
      ),
    },
    {
      id: 'comment',
      header: td('remote.commentLabel'),
      sortValue: row => row.comment,
      mobileRole: 'secondary',
      cell: row => <span className="text-[13px] text-text-2">{row.comment || '—'}</span>,
    },
    {
      id: 'firewall',
      header: td('remote.firewall'),
      cell: row =>
        row.firewall === 'verified'
          ? <StatusBadge tone="ok" label={td('remote.tcpVerified')} />
          : <StatusBadge tone="neutral" label={t('common.unavailable')} />,
    },
    {
      id: 'grants',
      header: td('remote.grants'),
      mobileRole: 'metric',
      cell: row =>
        row.grants === 'verified'
          ? <StatusBadge tone="ok" label={td('remote.verified')} />
          : <StatusBadge tone="neutral" label={t('common.unavailable')} />,
    },
    {
      id: 'createdAt',
      header: td('remote.addedAt'),
      sortValue: row => row.createdAt,
      cell: row => (
        <span className="text-[13px] text-text-2 tabular-nums">
          <Bdi>{formatDateTime(row.createdAt, locale)}</Bdi>
        </span>
      ),
    },
    {
      id: 'actions',
      header: td('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Pencil className="size-3.5" />}
            disabled={!canChange}
            onClick={() => openEditDialog(row)}
          >
            {t('common.edit')}
          </Button>
          <Button
            variant="danger"
            size="sm"
            leadingIcon={<Trash2 className="size-3.5" />}
            disabled={!canChange}
            onClick={() => setRemoveTarget(row)}
          >
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ], [canChange, locale, openEditDialog, t, td])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: td('remote.addHost'),
          icon: <Plus className="size-4" />,
          disabled: !canChange || entries.length >= (policy?.limit ?? 100),
          onClick: openAddDialog,
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            disabled: refreshing,
            onSelect: () => { void loadPolicy(false) },
          },
        ]}
      />

      {loadError && (
        <ErrorState
          message={loadError.message}
          unknownOutcome={loadError.unknownOutcome}
          onRetry={() => { void loadPolicy(true) }}
        />
      )}

      {!loading && policy && !canChange && (
        <ErrorState
          unknownOutcome={policy.capability.reason === 'native_drift'}
          message={td('remote.capabilityBlocked', { reason: policy.capability.reason })}
          onRetry={() => { void loadPolicy(false) }}
        />
      )}

      {loading ? (
        <TableSkeleton rows={4} columns={5} />
      ) : (
        <DataTable
          rows={entries}
          columns={columns}
          getRowId={row => row.host}
          getRowLabel={row => row.host}
          searchPlaceholder={td('common.searchHosts')}
          searchMatcher={(row, q) =>
            row.host.toLowerCase().includes(q) || row.comment.toLowerCase().includes(q)
          }
          toolbarExtra={
            policy ? (
              <span className="text-[13px] leading-[20px] text-muted tabular-nums">
                {td('remote.scopeSummary', {
                  users: formatNumber(policy.users, locale),
                  databases: formatNumber(policy.databases, locale),
                  count: formatNumber(entries.length, locale),
                  limit: formatNumber(policy.limit, locale),
                })}
              </span>
            ) : undefined
          }
          emptyTitle={td('remote.noHostsTitle')}
          emptyDescription={td('remote.noHostsDesc')}
          emptyAction={
            canChange ? (
              <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openAddDialog}>
                {td('remote.addHost')}
              </Button>
            ) : undefined
          }
        />
      )}

      {/* Add / Edit Host Dialog */}
      <Dialog
        open={editorOpen}
        onOpenChange={(open) => {
          if (!saving) setEditorOpen(open)
        }}
        title={editTarget ? td('remote.editHost') : td('remote.addHost')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditorOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              form="remote-host-form"
              variant="primary"
              loading={saving}
              disabled={saving || showGlobalBlocked}
            >
              {editTarget ? t('common.save') : td('remote.addHost')}
            </Button>
          </>
        }
      >
        <form id="remote-host-form" className="ds-form" onSubmit={(e) => { void handleSaveHost(e) }} noValidate>
          {formError && <ErrorState message={formError} />}

          {showGlobalBlocked && (
            <ErrorState message={td('remote.anyHostBlocked')} />
          )}

          {showWildcardWarning && (
            <div
              role="status"
              className="rounded-card border border-warn-line bg-warn-soft p-3 flex items-start gap-3 text-text"
            >
              <AlertTriangle className="size-4 shrink-0 mt-0.5 text-warn" aria-hidden="true" />
              <div className="min-w-0 space-y-0.5">
                <p className="m-0 text-[13px] leading-[20px] font-semibold">{td('remote.wildcardWarningTitle')}</p>
                <p className="m-0 text-[12px] leading-[18px] text-text-2">{td('remote.wildcardWarningBody')}</p>
              </div>
            </div>
          )}

          <Field label={td('remote.hostLabel')} required hint={td('remote.hostHelp')}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                value={hostInput}
                onChange={e => setHostInput(e.target.value)}
                placeholder={td('remote.hostPlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || showGlobalBlocked || undefined}
                technicalLtr
                maxLength={64}
                autoFocus
                required
              />
            )}
          </Field>

          <Field label={td('remote.commentLabel')}>
            {({ id, invalid }) => (
              <Input
                id={id}
                value={commentInput}
                onChange={e => setCommentInput(e.target.value)}
                placeholder={td('remote.commentPlaceholder')}
                aria-invalid={invalid || undefined}
                maxLength={200}
              />
            )}
          </Field>
        </form>
      </Dialog>

      {/* Remove Host Confirm */}
      <ConfirmDialog
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={td('remote.removeTitle')}
        description={removeTarget ? td('remote.removeDesc', { host: removeTarget.host }) : ''}
        targetLabel={removeTarget?.host}
        requireTypedTarget
        confirmLabel={td('remote.removeHost')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !policy) return
          const updated = await mutateRemoteDbAccess({
            action: 'remove',
            expectedRevision: policy.revision,
            host: removeTarget.host,
          })
          setPolicy(updated)
          pushToast({ title: td('remote.hostRemoved', { host: removeTarget.host }), tone: 'ok' })
        }}
      />
    </div>
  )
}

export default RemoteDatabaseAccessPage
