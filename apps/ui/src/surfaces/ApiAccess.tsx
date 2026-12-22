import { KeyRound, Plus, ShieldOff } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  CodeBlock,
  ConfirmDialog,
  DataTable,
  DateCell,
  Dialog,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  useToast,
  type DataTableColumn,
  type PageHeaderProps,
} from '../components/index.ts'
import { ApiError, apiGet, apiPost } from '../lib/api-client.ts'
import { isNetwork } from '../lib/form-rules.ts'
import { formatDateTime } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { useLiveResource } from '../lib/live-resource.ts'

/** The roles a token can carry, as `GET /api/auth/api-tokens` names them. */
type TokenRole = 'root' | 'reseller' | 'user' | 'team' | 'mailbox'

interface TokenRow {
  readonly id: string
  readonly name: string
  readonly scopes: readonly string[]
  readonly allowedIps: readonly string[]
  readonly accounts: readonly string[]
  readonly domains: readonly string[]
  readonly createdAt: string
  readonly expiresAt: string | null
  readonly lastUsedAt: string | null
  readonly lastUsedIp: string | null
  readonly state: 'active' | 'revoked' | 'expired'
}

interface TokensView {
  readonly tokens: readonly TokenRow[]
  readonly role: TokenRole | null
  readonly resources: readonly string[]
}

type Grant = 'none' | 'read' | 'write'

const splitList = (text: string) => text.split(/[\s,]+/).map((s) => s.trim()).filter(Boolean)

/** Scoped API tokens of the signed-in owner, and how to connect the API, the SDK and MCP. */
export function ApiAccessPanel({
  surface,
  header,
  sectionTitle,
  canManage = true,
}: {
  readonly surface: 'account' | 'server' | 'mailbox'
  readonly header?: Pick<PageHeaderProps, 'title' | 'breadcrumbs'>
  readonly sectionTitle?: string
  /** False when the plan or session lets the owner see tokens but not issue or revoke them. */
  readonly canManage?: boolean
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, loading, error, stale, reload } = useLiveResource((signal) =>
    apiGet<TokensView>('/api/auth/api-tokens', { signal }),
  )

  const [open, setOpen] = useState(false)
  const [name, setName] = useState('')
  const [days, setDays] = useState('90')
  const [ips, setIps] = useState('')
  const [accounts, setAccounts] = useState('')
  const [domains, setDomains] = useState('')
  const [everything, setEverything] = useState(false)
  const [grants, setGrants] = useState<Record<string, Grant>>({})
  const [busy, setBusy] = useState(false)
  const [secret, setSecret] = useState<string | null>(null)
  const [revoking, setRevoking] = useState<TokenRow | null>(null)

  const role = data?.role ?? null
  const createAction = {
    label: t('apiAccess.create'),
    icon: <Plus className="size-4" aria-hidden="true" />,
    onClick: () => setOpen(true),
    disabled: loading || stale || !role || !canManage,
  }
  const roleLabel = role ? t(`apiAccess.role.${role}`) : '—'
  const roleNote = (
    <p className="min-w-0 max-w-md text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">
      {t('apiAccess.roleNote', { role: roleLabel })}
    </p>
  )
  const sectionHeading = sectionTitle && <h2 className="text-[16px] font-semibold wrap-anywhere">{sectionTitle}</h2>
  const origin = typeof window === 'undefined' ? '' : window.location.origin
  const openapi = {
    account: '/api/account/developer/openapi',
    server: '/api/server/panel/developer/openapi',
    mailbox: '/api/webmail/developer/openapi',
  }[surface]
  const canLimitAccounts = role === 'root' || role === 'reseller'
  const canLimitDomains = role !== null && role !== 'mailbox'

  const grantOptions = useMemo(
    () => (['none', 'read', 'write'] as const).map((g) => ({ value: g, label: t(`apiAccess.grant.${g}`) })),
    [t],
  )

  const scopes = useMemo(() => {
    if (everything) return ['*']
    return Object.entries(grants)
      .filter(([, g]) => g !== 'none')
      .map(([resource, g]) => `${resource}:${g === 'write' ? '*' : 'read'}`)
  }, [everything, grants])

  const create = async () => {
    setBusy(true)
    try {
      const res = await apiPost<{ secret: string }>('/api/auth/api-tokens', {
        name: name.trim(),
        scopes,
        expiresInDays: Number.parseInt(days, 10),
        allowedIps: splitList(ips),
        ...(canLimitAccounts && accounts.trim() ? { accounts: splitList(accounts) } : {}),
        ...(canLimitDomains && domains.trim() ? { domains: splitList(domains) } : {}),
      })
      setSecret(res.secret)
      setOpen(false)
      setName('')
      setIps('')
      setAccounts('')
      setDomains('')
      setGrants({})
      setEverything(false)
      pushToast({ tone: 'ok', title: t('apiAccess.created') })
      await reload()
    } catch (err) {
      pushToast({
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
        title: t('apiAccess.createFailed'),
        description: err instanceof Error ? err.message : undefined,
      })
    } finally {
      setBusy(false)
    }
  }

  const columns = useMemo<DataTableColumn<TokenRow>[]>(
    () => [
      {
        id: 'name',
        header: t('apiAccess.column.name'),
        mobileRole: 'primary',
        sortValue: (row) => row.name,
        cell: (row) => (
          <div>
            <div className="font-medium text-text-1"><Bdi>{row.name}</Bdi></div>
            <div className="text-[12px] text-text-2 font-mono"><Bdi>{row.scopes.join(', ')}</Bdi></div>
          </div>
        ),
      },
      {
        id: 'state',
        header: t('apiAccess.column.state'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.state === 'active' ? 'ok' : row.state === 'expired' ? 'warn' : 'bad'}
            label={t(`apiAccess.state.${row.state}`)}
          />
        ),
      },
      {
        id: 'reach',
        header: t('apiAccess.column.reach'),
        cell: (row) => (
          <div className="text-[13px] text-text-2">
            <div>{row.accounts.length ? t('apiAccess.reach.accounts', { count: row.accounts.length }) : roleLabel}</div>
            {row.domains.length ? <div>{t('apiAccess.reach.domains', { count: row.domains.length })}</div> : null}
            {row.allowedIps.length ? <div className="font-mono text-[12px]"><Bdi>{row.allowedIps.join(', ')}</Bdi></div> : null}
          </div>
        ),
      },
      {
        id: 'lastUsed',
        header: t('apiAccess.column.lastUsed'),
        mobileRole: 'secondary',
        cell: (row) => (
          <div className="text-[13px]">
            <DateCell>{row.lastUsedAt ? formatDateTime(row.lastUsedAt, locale) : '—'}</DateCell>
            {row.lastUsedIp ? <div className="font-mono text-[12px] text-text-2"><Bdi>{row.lastUsedIp}</Bdi></div> : null}
          </div>
        ),
      },
      {
        id: 'expiresAt',
        header: t('apiAccess.column.expires'),
        cell: (row) => <DateCell>{row.expiresAt ? formatDateTime(row.expiresAt, locale) : '—'}</DateCell>,
      },
      {
        id: 'actions',
        header: t('common.actions'),
        align: 'end',
        mobileRole: 'actions',
        // A revoked or expired token has nothing left to do.
        cell: (row) => row.state === 'active' && canManage && (
          <Button size="sm" variant="ghost" onClick={() => setRevoking(row)}>
            <ShieldOff className="size-4 me-1" />
            {t('apiAccess.revoke')}
          </Button>
        ),
      },
    ],
    [canManage, locale, roleLabel, t],
  )

  const snippets = {
    curl: {
      language: 'Shell',
      title: t('apiAccess.snippet.curl'),
      code: ['curl -H "Authorization: Bearer $XPANEL_TOKEN" \\', `  "${origin}/api/access"`].join('\n'),
    },
    sdk: {
      language: 'TypeScript',
      title: t('apiAccess.snippet.sdk'),
      code: [
        "import { createClient } from '@xpanel/sdk'",
        '',
        'const token = process.env.XPANEL_TOKEN',
        "if (!token) throw new Error('Set XPANEL_TOKEN')",
        '',
        'const api = createClient({',
        `  surface: '${surface}',`,
        `  baseUrl: '${origin}',`,
        '  token,',
        '})',
        '',
        "const access = await api.call('access.get')",
      ].join('\n'),
    },
    mcp: {
      language: 'JSON',
      title: t('apiAccess.snippet.mcp'),
      code: JSON.stringify(
        { mcpServers: { xpanel: { type: 'http', url: `${origin}/api/mcp`, headers: { Authorization: 'Bearer ${XPANEL_TOKEN}' } } } },
        null,
        2,
      ),
    },
    stdio: {
      language: 'Shell',
      title: t('apiAccess.snippet.stdio'),
      code: surface === 'server' ? 'xpanel-mcp server' : 'xpanel-mcp account',
    },
  }
  const onServer = (surface === 'server' && role === 'root') || (surface === 'account' && role === 'user')

  return (
    <div className="min-w-0 space-y-6">
      {header && (
        <PageHeader
          {...header}
          statusPill={!loading && <LiveReadState state={error || stale || !data ? 'unavailable' : 'verified'} />}
          primaryAction={createAction}
        />
      )}
      {(loading || error || stale || !data) && sectionHeading}
      {loading ? (
        <Skeleton heightClass="h-56" />
      ) : error || stale || !data ? (
        <ErrorState
          message={stale ? t('states.stale') : error instanceof Error ? error.message : t('states.errorDefaultBody')}
          unknownOutcome={error instanceof ApiError && error.unknownOutcome}
          onRetry={reload}
        />
      ) : (
        <DataTable
          rows={data.tokens}
          columns={columns}
          getRowId={(r) => r.id}
          getRowLabel={(r) => r.name}
          searchable={data.tokens.length > 1}
          toolbarExtra={
            <>
              {sectionHeading || roleNote}
              {!header && (
                <Button variant="primary" size="sm" leadingIcon={createAction.icon} onClick={createAction.onClick} disabled={createAction.disabled}>
                  {createAction.label}
                </Button>
              )}
            </>
          }
          emptyTitle={t('apiAccess.emptyTitle')}
          emptyDescription={t('apiAccess.emptyBody')}
          scrollRegionLabel={sectionTitle ?? header?.title ?? t('apiAccess.title')}
        />
      )}
      {sectionTitle && !loading && !error && !stale && data && roleNote}

      <Card>
        <CardHeader
          title={t('apiAccess.connectTitle')}
          subtitle={t('apiAccess.connectBody')}
          actions={
            <a className="text-[14px] text-accent underline underline-offset-2" href={openapi} target="_blank" rel="noreferrer">
              {t('apiAccess.openapi')}
            </a>
          }
        />
        <CardBody>
          <div className="grid grid-cols-1 items-start gap-4 @min-[50rem]/page:grid-cols-2">
            <div className="min-w-0 @min-[50rem]/page:col-span-2">
              <CodeBlock {...snippets.curl} />
            </div>
            <CodeBlock {...snippets.sdk} />
            <div className="min-w-0 space-y-4">
              <CodeBlock {...snippets.mcp} />
              {onServer && <CodeBlock {...snippets.stdio} />}
            </div>
          </div>
        </CardBody>
      </Card>

      <Drawer
        open={open}
        onOpenChange={setOpen}
        title={t('apiAccess.create')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setOpen(false)}>{t('common.cancel')}</Button>
            <Button
              variant="primary"
              leadingIcon={<KeyRound className="size-4" />}
              loading={busy}
              disabled={createAction.disabled || !name.trim() || scopes.length === 0 || !/^\d+$/.test(days) || Number(days) < 1 || Number(days) > 365
                || Boolean(accounts.trim() && splitList(accounts).length === 0)
                || Boolean(domains.trim() && splitList(domains).length === 0)
                || Boolean(ips.trim() && splitList(ips).length === 0)}
              onClick={() => void create()}
            >
              {t('apiAccess.createButton')}
            </Button>
          </div>
        }
      >
        <div className="ds-form">
          <p className="text-[14px] text-text-2">{t('apiAccess.roleNote', { role: roleLabel })}</p>
          <Field label={t('apiAccess.field.name')} hint={t('apiAccess.field.nameHint')} required>
            {({ id }) => <Input id={id} value={name} onChange={(e) => setName(e.target.value)} placeholder="ci-deploy" technicalLtr />}
          </Field>
          <Field label={t('apiAccess.field.expiry')} hint={t('apiAccess.field.expiryHint')} required>
            {({ id }) => (
              <Input id={id} type="number" min={1} max={365} value={days} onChange={(e) => setDays(e.target.value)} technicalLtr />
            )}
          </Field>
          <Field label={t('apiAccess.field.ips')} hint={t('apiAccess.field.ipsHint')} problem={splitList(ips).every(isNetwork) ? null : t('forms.network')}>
            {({ id }) => <Input id={id} value={ips} onChange={(e) => setIps(e.target.value)} placeholder="198.51.100.10/32" technicalLtr />}
          </Field>
          {canLimitAccounts ? (
            <Field label={t('apiAccess.field.accounts')} hint={t('apiAccess.field.accountsHint')}>
              {({ id }) => <Input id={id} value={accounts} onChange={(e) => setAccounts(e.target.value)} technicalLtr />}
            </Field>
          ) : null}
          {canLimitDomains ? (
            <Field label={t('apiAccess.field.domains')} hint={t('apiAccess.field.domainsHint')}>
              {({ id }) => <Input id={id} value={domains} onChange={(e) => setDomains(e.target.value)} placeholder="example.com" technicalLtr />}
            </Field>
          ) : null}
          <fieldset className="space-y-4">
            <legend className="text-[14px] font-medium text-text-1">{t('apiAccess.field.scopes')}</legend>
            <Switch checked={everything} onCheckedChange={setEverything} label={t('apiAccess.field.everything', { role: roleLabel })} />
            {everything ? null : (
              <div className="grid gap-2 sm:grid-cols-2">
                {(data?.resources ?? []).map((resource) => (
                  <div key={resource} className="flex items-center justify-between gap-4 min-h-[36px] text-[13px]">
                    <Bdi>{resource}</Bdi>
                    <Select
                      className="w-auto"
                      ariaLabel={resource}
                      value={grants[resource] ?? 'none'}
                      onValueChange={(value) => setGrants((prev) => ({ ...prev, [resource]: value as Grant }))}
                      options={grantOptions}
                    />
                  </div>
                ))}
              </div>
            )}
          </fieldset>
        </div>
      </Drawer>

      <Dialog
        open={secret !== null}
        onOpenChange={(next) => {
          if (!next) setSecret(null)
        }}
        title={t('apiAccess.secretTitle')}
        footer={
          <Button variant="primary" onClick={() => setSecret(null)}>{t('common.close')}</Button>
        }
      >
        <div className="space-y-4 text-[14px]">
          <p className="text-text-2">{t('apiAccess.secretBody')}</p>
          {secret && <CodeBlock title={t('apiAccess.column.name')} language="Bearer" code={secret} />}
        </div>
      </Dialog>

      <ConfirmDialog
        targetLabel={revoking?.name ?? ''}
        reversible={false}
        open={revoking !== null}
        onOpenChange={(next) => {
          if (!next) setRevoking(null)
        }}
        title={t('apiAccess.revokeTitle')}
        description={t('apiAccess.revokeBody', { name: revoking?.name ?? '' })}
        confirmLabel={t('apiAccess.revoke')}
        destructive
        onConfirm={async () => {
          if (!revoking) return
          await apiPost(`/api/auth/api-tokens/${encodeURIComponent(revoking.id)}/revoke`, {})
          pushToast({ tone: 'ok', title: t('apiAccess.revoked') })
          await reload()
        }}
      />
    </div>
  )
}
