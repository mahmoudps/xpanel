import { KeyRound, Plus, RefreshCw, ShieldOff } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatusBadge,
  Switch,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import {
  bi,
  extractErrorInfo,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

interface ApiTokenRow {
  readonly id: string
  readonly name: string
  readonly scopes: readonly string[]
  readonly allowedIps: readonly string[]
  readonly createdAt: string
  readonly expiresAt: string | null
  readonly lastUsedAt: string | null
  readonly lastUsedIp: string | null
  readonly revokedAt: string | null
  readonly state: 'active' | 'revoked' | 'expired'
}

interface ApiTokensResponse {
  readonly tokens: readonly ApiTokenRow[]
  readonly usageRecorded?: boolean
  readonly availableScopes?: readonly string[]
}

const DEFAULT_SCOPE_OPTIONS = [
  'accounts:read',
  'accounts:write',
  'dns:read',
  'dns:write',
  'backups:read',
  'backups:write',
  'metrics:read',
  'nodes:read',
  'nodes:write',
]

export default function ApiTokensPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [data, setData] = useState<ApiTokensResponse | null>(null)

  const [drawerOpen, setDrawerOpen] = useState(false)
  const [tokenName, setTokenName] = useState('')
  const [selectedScopes, setSelectedScopes] = useState<string[]>(['accounts:read', 'metrics:read'])
  const [extraScopesText, setExtraScopesText] = useState('')
  const [expiresInDays, setExpiresInDays] = useState('90')
  const [allowedIpsText, setAllowedIpsText] = useState('')
  const [creating, setCreating] = useState(false)

  const [revealedSecret, setRevealedSecret] = useState<{ name: string; secret: string } | null>(null)
  const [revokeTarget, setRevokeTarget] = useState<ApiTokenRow | null>(null)

  const loadTokens = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<ApiTokensResponse>('/api/server/panel/api-tokens')
      setData(res)
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadTokens()
  }, [loadTokens])

  const scopeChoices = useMemo(() => {
    const base = data?.availableScopes?.length ? data.availableScopes : DEFAULT_SCOPE_OPTIONS
    return [...base]
  }, [data?.availableScopes])

  const handleCreateToken = async () => {
    if (!tokenName.trim()) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Token name is required', 'اسم الرمز مطلوب'),
      })
      return
    }
    const scopes = [...new Set([...selectedScopes, ...parseCommaOrLineList(extraScopesText)])]
    if (scopes.length === 0) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Select at least one API scope', 'اختر صلاحية API واحدة على الأقل'),
      })
      return
    }

    const daysNum = expiresInDays.trim() ? Number.parseInt(expiresInDays, 10) : null
    if (daysNum !== null && (!Number.isSafeInteger(daysNum) || daysNum < 1 || daysNum > 3650)) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Expiration days must be between 1 and 3650', 'يجب أن تكون مدة الصلاحية بين 1 و 3650 يوماً'),
      })
      return
    }

    setCreating(true)
    try {
      const res = await apiPost<{ token: ApiTokenRow; secret: string }>('/api/server/panel/api-tokens', {
        name: tokenName.trim(),
        scopes,
        expiresInDays: daysNum,
        allowedIps: parseCommaOrLineList(allowedIpsText),
      })
      setDrawerOpen(false)
      setTokenName('')
      setExtraScopesText('')
      setAllowedIpsText('')
      setRevealedSecret({ name: res.token.name, secret: res.secret })
      pushToast({
        tone: 'ok',
        title: bi(locale, 'API token created', 'تم إنشاء رمز API'),
      })
      await loadTokens()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to create token', 'تعذر إنشاء الرمز'),
        description: parsed.message,
      })
    } finally {
      setCreating(false)
    }
  }

  const handleRevokeToken = async () => {
    if (!revokeTarget) return
    await apiPost(`/api/server/panel/api-tokens/${encodeURIComponent(revokeTarget.id)}/revoke`)
    pushToast({
      tone: 'ok',
      title: bi(locale, 'API token revoked', 'تم إلغاء صلاحية رمز API'),
    })
    await loadTokens()
  }

  const columns = useMemo<DataTableColumn<ApiTokenRow>[]>(
    () => [
      {
        id: 'name',
        header: bi(locale, 'Token name', 'اسم الرمز'),
        mobileRole: 'primary',
        sortValue: (row) => row.name,
        cell: (row) => (
          <div>
            <div className="font-medium text-text-1">{row.name}</div>
            <div className="text-[12px] text-text-2 font-mono">
              <Bdi>{row.scopes.join(', ')}</Bdi>
            </div>
          </div>
        ),
      },
      {
        id: 'state',
        header: bi(locale, 'State', 'الحالة'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.state === 'active' ? 'ok' : row.state === 'expired' ? 'warn' : 'bad'}
            label={
              row.state === 'active'
                ? bi(locale, 'Active', 'نشط')
                : row.state === 'expired'
                  ? bi(locale, 'Expired', 'منتهي')
                  : bi(locale, 'Revoked', 'ملغى')
            }
          />
        ),
      },
      {
        id: 'lastUsed',
        header: bi(locale, 'Last used', 'آخر استخدام'),
        mobileRole: 'secondary',
        cell: (row) => (
          <div className="text-[13px]">
            <Bdi>{formatTimestamp(row.lastUsedAt, locale)}</Bdi>
            {row.lastUsedIp ? (
              <div className="font-mono text-[12px] text-text-2"><Bdi>{row.lastUsedIp}</Bdi></div>
            ) : null}
          </div>
        ),
      },
      {
        id: 'expiresAt',
        header: bi(locale, 'Expires', 'تاريخ الانتهاء'),
        cell: (row) => <Bdi>{row.expiresAt ? formatTimestamp(row.expiresAt, locale) : bi(locale, 'Never', 'دائم')}</Bdi>,
      },
      {
        id: 'actions',
        header: t('common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <Button
            size="sm"
            variant="ghost"
            disabled={row.state !== 'active'}
            onClick={() => setRevokeTarget(row)}
          >
            <ShieldOff className="size-4 me-1" />
            {bi(locale, 'Revoke', 'إلغاء')}
          </Button>
        ),
      },
    ],
    [locale, t],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Issue API token', 'إصدار رمز API'),
          icon: <Plus className="size-4" />,
          onClick: () => setDrawerOpen(true),
          disabled: loading,
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadTokens(),
          },
        ]}
      />

      {loading ? (
        <Skeleton heightClass="h-56" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadTokens()}
        />
      ) : (
        <DataTable
          rows={[...(data?.tokens ?? [])]}
          columns={columns}
          getRowId={(r) => r.id}
          getRowLabel={(r) => r.name}
          searchable
          searchPlaceholder={bi(locale, 'Filter API tokens…', 'تصفية رموز API…')}
          searchMatcher={(r, q) =>
            r.name.toLowerCase().includes(q) || r.scopes.some((s) => s.toLowerCase().includes(q))
          }
          emptyTitle={bi(locale, 'No root API tokens issued', 'لم تُصدر رموز API للجذر')}
          emptyDescription={bi(
            locale,
            'Issue scoped bearer tokens with optional IP allowlists for automation and monitoring.',
            'أصدر رموز مصادقة محددة الصلاحيات مع قوائم IP اختيارية للأتمتة والمراقبة.',
          )}
          emptyAction={
            <Button variant="primary" onClick={() => setDrawerOpen(true)}>
              {bi(locale, 'Issue API token', 'إصدار رمز API')}
            </Button>
          }
        />
      )}

      <Drawer
        open={drawerOpen}
        onOpenChange={setDrawerOpen}
        title={bi(locale, 'Issue scoped API token', 'إصدار رمز API محدد الصلاحيات')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setDrawerOpen(false)}>{t('common.cancel')}</Button>
            <Button
              variant="primary"
              leadingIcon={<KeyRound className="size-4" />}
              loading={creating}
              onClick={() => void handleCreateToken()}
            >
              {bi(locale, 'Issue token', 'إصدار الرمز')}
            </Button>
          </div>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Token label', 'تسمية الرمز')} required>
            {({ id }) => (
              <Input
                id={id}
                value={tokenName}
                onChange={(e) => setTokenName(e.target.value)}
                placeholder={bi(locale, 'prometheus-scraper', 'جامع-القياسات')}
              />
            )}
          </Field>

          <Field
            label={bi(locale, 'Expiration (days, optional)', 'الصلاحية بالأيام (اختياري)')}
            hint={bi(locale, 'Leave empty for a non-expiring token.', 'اتركه فارغاً لرمز بدون انتهاء صلاحية.')}
          >
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                type="number"
                min={1}
                max={3650}
                value={expiresInDays}
                onChange={(e) => setExpiresInDays(e.target.value)}
              />
            )}
          </Field>

          <Field label={bi(locale, 'Allowed IP / CIDR addresses (optional, one per line)', 'عناوين IP المسموحة (اختياري)')}>
            {({ id }) => (
              <textarea
                id={id}
                rows={3}
                dir="ltr"
                value={allowedIpsText}
                onChange={(e) => setAllowedIpsText(e.target.value)}
                className="ds-input font-mono"
              />
            )}
          </Field>

          <div className="space-y-2 pt-2 border-t border-border-1">
            <div className="text-[14px] font-medium">
              {bi(locale, 'Granted API scopes', 'نطاقات الصلاحيات الممنوحة')}
            </div>
            {scopeChoices.map((scope) => (
              <Switch
                key={scope}
                checked={selectedScopes.includes(scope)}
                onCheckedChange={(checked) =>
                  setSelectedScopes((prev) =>
                    checked ? [...new Set([...prev, scope])] : prev.filter((item) => item !== scope),
                  )
                }
                label={scope}
              />
            ))}
          </div>

          <Field label={bi(locale, 'Additional scopes (optional, comma-separated)', 'نطاقات إضافية (اختياري)')}>
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                value={extraScopesText}
                onChange={(e) => setExtraScopesText(e.target.value)}
              />
            )}
          </Field>
        </div>
      </Drawer>

      <Dialog
        open={revealedSecret !== null}
        onOpenChange={(open) => {
          if (!open) setRevealedSecret(null)
        }}
        title={bi(locale, 'New API bearer token', 'رمز المصادقة الجديد')}
        footer={
          <Button variant="primary" onClick={() => setRevealedSecret(null)}>
            {t('common.close')}
          </Button>
        }
      >
        <div className="space-y-3 text-[14px]">
          <p className="text-text-2">
            {bi(
              locale,
              `Store the secret for "${revealedSecret?.name ?? ''}" now. It cannot be shown again.`,
              `احفظ الرمز السري الخاص بـ "${revealedSecret?.name ?? ''}" الآن. لن يظهر مرة أخرى.`,
            )}
          </p>
          <pre dir="ltr" className="ds-code text-[13px] break-all whitespace-pre-wrap">
            {revealedSecret?.secret ?? ''}
          </pre>
        </div>
      </Dialog>

      <ConfirmDialog
        open={revokeTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRevokeTarget(null)
        }}
        title={bi(locale, 'Revoke API token', 'إلغاء رمز API')}
        description={bi(
          locale,
          `Immediately revoke token "${revokeTarget?.name ?? ''}"?`,
          `هل تريد إلغاء الرمز "${revokeTarget?.name ?? ''}" فوراً؟`,
        )}
        confirmLabel={bi(locale, 'Revoke token', 'إلغاء الرمز')}
        destructive
        onConfirm={handleRevokeToken}
      />
    </div>
  )
}
