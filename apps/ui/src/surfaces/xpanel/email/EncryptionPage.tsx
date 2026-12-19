import { Download, Eye, KeyRound, Plus, RefreshCw, Trash2, Upload } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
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
  generateStrongPassword,
  getErrorDetail,
  LtrCode,
  useEmailTx,
} from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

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
  const { t } = useI18n()
  const { locale, tx } = useEmailTx()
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
      setGenError(tx('Passphrase must be at least 12 characters.', 'يجب أن تتكون عبارة المرور من 12 حرفاً على الأقل.'))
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
        title: tx('OpenPGP key pair generated', 'تم توليد زوج مفاتيح OpenPGP'),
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
      pushToast({ title: tx('OpenPGP key imported', 'تم استيراد مفتاح OpenPGP'), tone: 'ok' })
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
      setImportError(tx('Key file exceeds 256 KiB limit.', 'يتجاوز حجم ملف المفتاح الحد الأقصى 256 KiB.'))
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
      header: tx('Identity & Fingerprint', 'الهوية والبصمة'),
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
      header: tx('Algorithm', 'الخوارزمية'),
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
      header: tx('Created / Expires', 'الإنشاء / الانتهاء'),
      cell: row => (
        <div className="text-[12px] text-text-2 tabular-nums space-y-0.5" data-ds-ts="true">
          <div><LtrCode>{formatDateTime(row.created, locale)}</LtrCode></div>
          <div className="text-muted">
            {row.expires ? <LtrCode>{formatDateTime(row.expires, locale)}</LtrCode> : tx('No expiration', 'بدون انتهاء')}
          </div>
        </div>
      ),
    },
    {
      id: 'kind',
      header: tx('Key type', 'نوع المفتاح'),
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={row.hasSecret ? 'ok' : 'info'}
          label={row.hasSecret ? tx('Public + Private', 'عام + خاص') : tx('Public only', 'عام فقط')}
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
            {tx('Public key', 'المفتاح العام')}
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
  ], [locale, t, tx])

  return (
    <EmailPageShell
      {...props}
      primaryAction={{
        label: tx('Generate key', 'توليد مفتاح'),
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
          label: tx('Import key (.asc)', 'استيراد مفتاح (.asc)'),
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
          onRetry={() => {
            void loadKeys()
          }}
        />
      ) : (
        <DataTable
          rows={view?.keys ?? []}
          columns={columns}
          getRowId={r => r.fingerprint}
          getRowLabel={r => r.uids[0] ?? r.fingerprint}
          searchable
          searchPlaceholder={tx('Search keys or fingerprints...', 'ابحث في المفاتيح أو البصمات...')}
          searchMatcher={(r, q) =>
            r.fingerprint.toLowerCase().includes(q) || r.uids.some(u => u.toLowerCase().includes(q))
          }
          emptyTitle={tx('No OpenPGP keys in keyring', 'لا توجد مفاتيح OpenPGP بعد')}
          emptyDescription={tx(
            'Generate a new GnuPG key pair or import an existing armored key for your account mailboxes.',
            'قم بتوليد زوج مفاتيح GnuPG جديد أو استيراد مفتاح موجود لصناديق بريد حسابك.',
          )}
          emptyAction={
            <div className="flex flex-wrap gap-2">
              <Button
                variant="primary"
                size="sm"
                leadingIcon={<KeyRound className="size-4" />}
                disabled={!view?.capabilities.generate}
                onClick={() => openGenerate()}
              >
                {tx('Generate key', 'توليد مفتاح')}
              </Button>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Upload className="size-4" />}
                disabled={!view?.capabilities.import}
                onClick={() => openImport()}
              >
                {tx('Import key', 'استيراد مفتاح')}
              </Button>
            </div>
          }
        />
      )}

      {/* Generate Key Drawer */}
      <Drawer
        open={genOpen}
        onOpenChange={setGenOpen}
        title={tx('Generate OpenPGP key pair', 'توليد زوج مفاتيح OpenPGP')}
        description={tx(
          'Private keys remain in your account GnuPG keyring; the passphrase is never stored by the panel.',
          'تبقى المفاتيح الخاصة في حلقة مفاتيح GnuPG للحساب؛ ولا تحفظ اللوحة عبارة المرور.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setGenOpen(false)} disabled={genPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="pgp-gen-form" variant="primary" loading={genPending}>
              {tx('Generate key', 'توليد المفتاح')}
            </Button>
          </>
        }
      >
        <form id="pgp-gen-form" className="ds-form" onSubmit={e => { void handleGenerate(e) }}>
          <Field label={tx('Identity name', 'الاسم')} required>
            {({ id }) => (
              <Input
                id={id}
                value={genName}
                onChange={e => setGenName(e.target.value)}
                placeholder={tx('Security Team', 'فريق الأمان')}
                required
              />
            )}
          </Field>

          <Field label={tx('Mailbox address', 'عنوان البريد')} required>
            {({ id }) => (
              <Select
                id={id}
                value={genAddress}
                onValueChange={setGenAddress}
                options={(view?.mailboxes ?? []).map(mb => ({ value: mb, label: mb }))}
              />
            )}
          </Field>

          <Field label={tx('Algorithm', 'الخوارزمية')}>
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

          <Field label={tx('Expires in (days)', 'ينتهي خلال (أيام)')} required>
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
            label={tx('Passphrase', 'عبارة المرور')}
            required
            hint={tx('At least 12 characters.', '12 حرفاً على الأقل.')}
          >
            {({ id }) => (
              <div className="space-y-2">
                <Input
                  id={id}
                  type="password"
                  allowPasswordToggle
                  technicalLtr
                  minLength={12}
                  value={genPassphrase}
                  onChange={e => setGenPassphrase(e.target.value)}
                  autoComplete="new-password"
                  required
                />
                <Button variant="ghost" size="sm" onClick={() => setGenPassphrase(generateStrongPassword(20))}>
                  {tx('Generate strong passphrase', 'توليد عبارة مرور قوية')}
                </Button>
              </div>
            )}
          </Field>
          {genError && <ErrorState message={genError} />}
        </form>
      </Drawer>

      {/* Import Key Drawer */}
      <Drawer
        open={importOpen}
        onOpenChange={setImportOpen}
        title={tx('Import OpenPGP key', 'استيراد مفتاح OpenPGP')}
        description={tx(
          'Import an ASCII-armored public or private key matching one of your account mailboxes.',
          'استورد مفتاحاً عاماً أو خاصاً بتنسيق ASCII يتطابق مع أحد صناديق بريد حسابك.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setImportOpen(false)} disabled={importPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="pgp-import-form" variant="primary" loading={importPending}>
              {tx('Import key', 'استيراد المفتاح')}
            </Button>
          </>
        }
      >
        <form id="pgp-import-form" className="ds-form" onSubmit={e => { void handleImport(e) }}>
          <Field label={tx('Upload .asc file (optional)', 'رفع ملف .asc (اختياري)')}>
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

          <Field label={tx('Armored PGP key block', 'نص المفتاح (ASCII Armor)')} required>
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
        </form>
      </Drawer>

      {/* Public Key Export Drawer */}
      <Drawer
        open={Boolean(exportKey)}
        onOpenChange={(open) => {
          if (!open) setExportKey(null)
        }}
        title={tx('Public key export', 'تصدير المفتاح العام')}
        description={exportKey?.fingerprint}
        footer={
          exportArmor && exportKey ? (
            <div className="flex flex-wrap gap-2">
              <CopyButton value={exportArmor} label={tx('Copy public key', 'نسخ المفتاح العام')} size="md" />
              <a
                href={`/api/account/pgp/${encodeURIComponent(exportKey.fingerprint)}/public`}
                download={`openpgp-${exportKey.fingerprint}.asc`}
                className="ds-btn ds-btn--primary"
              >
                <Download className="size-4" aria-hidden="true" />
                <span>{tx('Download .asc', 'تحميل .asc')}</span>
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
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={tx('Delete OpenPGP key', 'حذف مفتاح OpenPGP')}
        description={tx(
          'Type the full fingerprint to permanently remove this key (including private material if present) from the keyring.',
          'اكتب البصمة الكاملة لحذف هذا المفتاح (بما في ذلك المفتاح الخاص إن وجد) نهائياً من حلقة المفاتيح.',
        )}
        targetLabel={deleteTarget?.fingerprint}
        requireTypedTarget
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
            title: tx('OpenPGP key deleted', 'تم حذف مفتاح OpenPGP'),
            description: deleteTarget.fingerprint,
            tone: 'ok',
          })
        }}
      />
    </EmailPageShell>
  )
}
