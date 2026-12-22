import { Download, Eye, KeyRound, Plus, RefreshCw, Trash2, Upload } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  CopyButton,
  EmailPageShell,
  getErrorDetail,
  LtrCode,
} from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface PgpKey {
  readonly fingerprint: string
  readonly uids: readonly string[]
  readonly algorithm: string
  readonly bits: number
  readonly created: string
  readonly expires: string | null
  readonly hasSecret: boolean
  readonly encryption: boolean
}

interface PgpView {
  readonly revision: string
  readonly keys: readonly PgpKey[]
  readonly mailboxes: readonly string[]
  readonly capabilities: {
    readonly generate: boolean
    readonly import: boolean
    readonly export: boolean
    readonly delete: boolean
  }
}

export function EncryptionPage(props: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const { data: view, loading, error: loadError, reload: loadKeys } = useLiveResource(
    signal => apiGet<PgpView>('/api/account/pgp', { signal }),
    { topics: ['state', 'job'] },
  )
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )

  // Generate key drawer
  const [genOpen, setGenOpen] = useState(false)
  const [genName, setGenName] = useState('')
  const [genAddressChoice, setGenAddress] = useState('')
  const genAddress = genAddressChoice || (view?.mailboxes[0] ?? '')
  const [genAlgo, setGenAlgo] = useState<'ed25519' | 'rsa3072'>('ed25519')
  const [genDays, setGenDays] = useState('365')
  const [genPassphrase, setGenPassphrase] = useState('')
  const [genPending, setGenPending] = useState(false)
  const [genError, setGenError] = useState<string | null>(null)

  // Import key drawer
  const [importOpen, setImportOpen] = useState(false)
  const [importArmor, setImportArmor] = useState('')
  const [importPending, setImportPending] = useState(false)
  const [importError, setImportError] = useState<string | null>(null)

  // Public key drawer
  const [exportKey, setExportKey] = useState<PgpKey | null>(null)
  const [exportArmor, setExportArmor] = useState<string>('')
  const [exportLoading, setExportLoading] = useState(false)
  const [exportError, setExportError] = useState<string | null>(null)

  // Delete dialog
  const [deleteTarget, setDeleteTarget] = useState<PgpKey | null>(null)

  // The key store revision when a drawer opened; a concurrent change then gets a 409.
  const [drawerRevision, setDrawerRevision] = useState('')
  const openGenerate = () => {
    setDrawerRevision(view?.revision ?? '')
    setGenOpen(true)
  }
  const openImport = () => {
    setDrawerRevision(view?.revision ?? '')
    setImportOpen(true)
  }

  const handleGenerate = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!view || genPending) return
    if (genPassphrase.length < 12) {
      setGenError(t('xpanelEmail.encryption.passphraseMustLeast12Characters'))
      return
    }
    setGenPending(true)
    setGenError(null)
    try {
      await apiPost<PgpView>('/api/account/pgp', {
        op: 'generate',
        expectedRevision: drawerRevision,
        name: genName.trim(),
        address: genAddress.trim().toLowerCase(),
        algorithm: genAlgo,
        days: Math.min(3650, Math.max(1, Math.round(Number(genDays) || 365))),
        passphrase: genPassphrase,
      })
      await loadKeys()
      pushToast({
        title: t('xpanelEmail.encryption.openpgpKeyPairGenerated'),
        description: genAddress,
        tone: 'ok',
      })
      setGenOpen(false)
      setGenName('')
      setGenPassphrase('')
    } catch (err) {
      setGenError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setGenPending(false)
    }
  }

  const handleImport = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!view || importPending) return
    setImportPending(true)
    setImportError(null)
    try {
      await apiPost<PgpView>('/api/account/pgp', {
        op: 'import',
        expectedRevision: drawerRevision,
        armor: importArmor.trim(),
      })
      await loadKeys()
      pushToast({ title: t('xpanelEmail.encryption.openpgpKeyImported'), tone: 'ok' })
      setImportOpen(false)
      setImportArmor('')
    } catch (err) {
      setImportError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setImportPending(false)
    }
  }

  const handleFileImport = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0]
    if (!file) return
    if (file.size > 256 * 1024) {
      setImportError(t('xpanelEmail.encryption.keyFileExceeds256Kib'))
      return
    }
    setImportArmor(await file.text())
    setImportError(null)
  }

  const openPublicKey = async (key: PgpKey) => {
    setExportKey(key)
    setExportArmor('')
    setExportLoading(true)
    setExportError(null)
    try {
      const armor = await apiGet<string>(`/api/account/pgp/${encodeURIComponent(key.fingerprint)}/public`)
      setExportArmor(typeof armor === 'string' ? armor : '')
    } catch (err) {
      setExportError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setExportLoading(false)
    }
  }

  const columns = useMemo<DataTableColumn<PgpKey>[]>(() => [
    {
      id: 'identity',
      header: t('xpanelEmail.encryption.identityFingerprint'),
      sortValue: row => row.uids[0] ?? row.fingerprint,
      mobileRole: 'primary',
      cell: row => (
        <div className="space-y-1 min-w-0">
          <div className="font-medium text-text break-all">{row.uids.join(', ')}</div>
          <div className="text-[12px] text-muted break-all">
            <LtrCode>{row.fingerprint}</LtrCode>
          </div>
        </div>
      ),
    },
    {
      id: 'algorithm',
      header: t('xpanelEmail.encryption.algorithm'),
      sortValue: row => row.algorithm,
      mobileRole: 'secondary',
      cell: row => (
        <span className="tabular-nums text-[13px]">
          <LtrCode>{row.algorithm} ({formatNumber(row.bits, locale)})</LtrCode>
        </span>
      ),
    },
    {
      id: 'dates',
      header: t('xpanelEmail.encryption.createdExpires'),
      cell: row => (
        <div className="text-[12px] text-text-2 tabular-nums space-y-0.5" data-ds-ts="true">
          <div><LtrCode>{formatDateTime(row.created, locale)}</LtrCode></div>
          <div className="text-muted">
            {row.expires ? <LtrCode>{formatDateTime(row.expires, locale)}</LtrCode> : t('xpanelEmail.encryption.noExpiration')}
          </div>
        </div>
      ),
    },
    {
      id: 'kind',
      header: t('xpanelEmail.encryption.keyType'),
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={row.hasSecret ? 'ok' : 'info'}
          label={row.hasSecret ? t('xpanelEmail.encryption.publicPrivate') : t('xpanelEmail.encryption.publicOnly')}
        />
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex flex-wrap items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Eye className="size-3.5" />}
            onClick={() => { void openPublicKey(row) }}
          >
            {t('xpanelEmail.encryption.publicKey')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteTarget(row)}
          >
            <Trash2 className="size-4 text-bad" />
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  return (
    <EmailPageShell
      {...props}
      primaryAction={{
        label: t('xpanelEmail.encryption.generateKey'),
        icon: <Plus className="size-4" />,
        disabled: !view?.capabilities.generate,
        onClick: () => {
          setGenError(null)
          openGenerate()
        },
      }}
      secondaryActions={[
        {
          id: 'import',
          label: t('xpanelEmail.encryption.importKeyAsc'),
          icon: <Upload className="size-4" />,
          disabled: !view?.capabilities.import,
          onSelect: () => {
            setImportError(null)
            openImport()
          },
        },
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => {
            void loadKeys()
          },
        },
      ]}
    >
      {loading ? (
        <TableSkeleton rows={4} columns={5} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          hostGated={loadError instanceof ApiError && loadError.hostGated}
          onRetry={loadKeys}
        />
      ) : (
        <DataTable
          rows={view?.keys ?? []}
          columns={columns}
          getRowId={r => r.fingerprint}
          getRowLabel={r => r.uids[0] ?? r.fingerprint}
          searchable
          searchPlaceholder={t('xpanelEmail.encryption.searchKeysFingerprints')}
          searchMatcher={(r, q) =>
            r.fingerprint.toLowerCase().includes(q) || r.uids.some(u => u.toLowerCase().includes(q))
          }
          emptyTitle={t('xpanelEmail.encryption.noOpenpgpKeysKeyring')}
          emptyDescription={t('xpanelEmail.encryption.generateNewGnupgKeyPair')}
          emptyAction={
            <div className="flex flex-wrap gap-2">
              <Button
                variant="primary"
                size="sm"
                leadingIcon={<KeyRound className="size-4" />}
                disabled={!view?.capabilities.generate}
                onClick={() => openGenerate()}
              >
                {t('xpanelEmail.encryption.generateKey')}
              </Button>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Upload className="size-4" />}
                disabled={!view?.capabilities.import}
                onClick={() => openImport()}
              >
                {t('xpanelEmail.encryption.importKey')}
              </Button>
            </div>
          }
        />
      )}

      {/* Generate Key Drawer */}
      <Drawer
        open={genOpen}
        onOpenChange={setGenOpen}
        title={t('xpanelEmail.encryption.generateOpenpgpKeyPair')}
        description={t('xpanelEmail.encryption.privateKeysRemainAccountGnupg')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setGenOpen(false)} disabled={genPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="pgp-gen-form" variant="primary" loading={genPending}>
              {t('xpanelEmail.encryption.generateKeyButton')}
            </Button>
          </>
        }
      >
        <Form id="pgp-gen-form" className="ds-form" onSubmit={e => { void handleGenerate(e) }}>
          <Field label={t('xpanelEmail.encryption.identityName')} required>
            {({ id }) => (
              <Input
                id={id}
                value={genName}
                onChange={e => setGenName(e.target.value)}
                placeholder={t('xpanelEmail.encryption.securityTeam')}
                required
              />
            )}
          </Field>

          <Field label={t('xpanelEmail.encryption.mailboxAddress')} required>
            {({ id }) => (
              <Select
                id={id}
                value={genAddress}
                onValueChange={setGenAddress}
                options={(view?.mailboxes ?? []).map(mb => ({ value: mb, label: mb }))}
              />
            )}
          </Field>

          <Field label={t('xpanelEmail.encryption.algorithm')}>
            {({ id }) => (
              <Select
                id={id}
                value={genAlgo}
                onValueChange={v => setGenAlgo(v === 'rsa3072' ? 'rsa3072' : 'ed25519')}
                options={[
                  { value: 'ed25519', label: 'Ed25519 / Curve25519' },
                  { value: 'rsa3072', label: 'RSA 3072-bit' },
                ]}
              />
            )}
          </Field>

          <Field label={t('xpanelEmail.encryption.expiresDays')} required>
            {({ id }) => (
              <Input
                id={id}
                type="number"
                min={1}
                max={3650}
                technicalLtr
                value={genDays}
                onChange={e => setGenDays(e.target.value)}
                required
              />
            )}
          </Field>

          <Field
            label={t('xpanelEmail.encryption.passphrase')}
            required
            hint={t('xpanelEmail.encryption.least12Characters')}
          >
            {({ id }) => (
              <Input
                id={id}
                type="password"
                technicalLtr
                minLength={12}
                value={genPassphrase}
                onChange={e => setGenPassphrase(e.target.value)}
                autoComplete="new-password"
                required
                onGenerate={setGenPassphrase}
              />
            )}
          </Field>
          {genError && <ErrorState message={genError} />}
        </Form>
      </Drawer>

      {/* Import Key Drawer */}
      <Drawer
        open={importOpen}
        onOpenChange={setImportOpen}
        title={t('xpanelEmail.encryption.importOpenpgpKey')}
        description={t('xpanelEmail.encryption.importAsciiarmoredPublicPrivateKey')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setImportOpen(false)} disabled={importPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="pgp-import-form" variant="primary" loading={importPending}>
              {t('xpanelEmail.encryption.importKeyButton')}
            </Button>
          </>
        }
      >
        <Form id="pgp-import-form" className="ds-form" onSubmit={e => { void handleImport(e) }}>
          <Field label={t('xpanelEmail.encryption.uploadAscFileOptional')}>
            {({ id }) => (
              <input
                id={id}
                type="file"
                accept=".asc,application/pgp-keys,text/plain"
                className="ds-input"
                onChange={e => { void handleFileImport(e) }}
              />
            )}
          </Field>

          <Field label={t('xpanelEmail.encryption.armoredPgpKeyBlock')} required>
            {({ id }) => (
              <textarea
                id={id}
                rows={8}
                dir="ltr"
                className="ds-input font-mono text-[12px]"
                value={importArmor}
                onChange={e => setImportArmor(e.target.value)}
                placeholder="-----BEGIN PGP PUBLIC KEY BLOCK-----"
                required
              />
            )}
          </Field>
          {importError && <ErrorState message={importError} />}
        </Form>
      </Drawer>

      {/* Public Key Export Drawer */}
      <Drawer
        open={Boolean(exportKey)}
        onOpenChange={(open) => {
          if (!open) setExportKey(null)
        }}
        title={t('xpanelEmail.encryption.publicKeyExport')}
        description={exportKey?.fingerprint}
        footer={
          exportArmor && exportKey ? (
            <div className="flex flex-wrap gap-2">
              <CopyButton value={exportArmor} label={t('xpanelEmail.encryption.copyPublicKey')} size="md" />
              <a
                href={`/api/account/pgp/${encodeURIComponent(exportKey.fingerprint)}/public`}
                download={`openpgp-${exportKey.fingerprint}.asc`}
                className="ds-btn ds-btn--primary"
              >
                <Download className="size-4" aria-hidden="true" />
                <span>{t('xpanelEmail.encryption.downloadAsc')}</span>
              </a>
            </div>
          ) : undefined
        }
      >
        {exportLoading ? (
          <TableSkeleton rows={3} columns={1} />
        ) : exportError ? (
          <ErrorState message={exportError} />
        ) : (
          <pre
            tabIndex={0}
            dir="ltr"
            className="rounded-control bg-code text-code-text p-3 text-[12px] leading-[18px] font-mono overflow-x-auto"
          >
            <LtrCode>{exportArmor}</LtrCode>
          </pre>
        )}
      </Drawer>

      {/* Delete Key Confirm */}
      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={t('xpanelEmail.encryption.deleteOpenpgpKey')}
        description={t('xpanelEmail.encryption.keyDeletedPrivatePartHas')}
        targetLabel={deleteTarget?.fingerprint ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget || !view) return
          await apiDelete<PgpView>('/api/account/pgp', {
            op: 'delete',
            expectedRevision: view.revision,
            fingerprint: deleteTarget.fingerprint,
            confirmation: deleteTarget.fingerprint,
          })
          await loadKeys()
          pushToast({
            title: t('xpanelEmail.encryption.openpgpKeyDeleted'),
            description: deleteTarget.fingerprint,
            tone: 'ok',
          })
        }}
      />
    </EmailPageShell>
  )
}
