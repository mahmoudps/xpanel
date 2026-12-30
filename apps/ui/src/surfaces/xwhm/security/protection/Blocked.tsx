import { Ban as BanIcon, ShieldOff } from 'lucide-react'
import { useId, useMemo, useState } from 'react'
import {
  Bdi, Button, Card, CardBody, CardHeader, DataTable, Dialog, EmptyState, Field, Form, Input, ScrollRegion, Segmented, useForm,
  type DataTableColumn,
} from '../../../../components/index.ts'
import { apiDelete, apiPost } from '../../../../lib/api-client.ts'
import { isNetwork } from '../../../../lib/form-rules.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { HostNoticeCard } from '../shared.tsx'
import type { Bans, Change, Firewall } from './firewall.ts'

/** The most addresses one request may unblock. */
const UNBLOCK_LIMIT = 64

/** An address nobody lets in now: by itself for a while, or by a rule somebody wrote. */
export interface BlockedAddress {
  readonly address: string
  readonly seconds: number | null
  readonly why: string
  readonly rule?: string
}

/** The blocked addresses, the ones that end first on top; null when the host did not answer. */
export function useBlocked(fw: Firewall | null, bans: Bans | null): readonly BlockedAddress[] | null {
  const { t } = useSecurityText()
  return useMemo(() => {
    if (!fw || bans?.state !== 'read' || !bans.bans) return null
    const held = bans.bans.map((ban): BlockedAddress => ({
      address: ban.address, seconds: ban.expiresSec ?? ban.timeoutSec ?? null,
      why: ban.reason === 'flood' ? t('xwhmSecurity.protection.whyFlood')
        : ban.reason === 'hand' ? t('xwhmSecurity.protection.whyByHand') : t('xwhmSecurity.protection.whySignIn'),
    }))
    const byHand = fw.rules
      .filter(rule => rule.enabled && rule.kind === 'ip' && rule.action !== 'allow' && !rule.port && rule.source)
      .map((rule): BlockedAddress => ({
        address: rule.source!, seconds: null, why: rule.comment || t('xwhmSecurity.protection.whyByHand'), rule: rule.id,
      }))
    return [...held.toSorted((a, b) => (a.seconds ?? Infinity) - (b.seconds ?? Infinity)), ...byHand]
  }, [fw, bans, t])
}

/** Lets addresses in again: an automatic block ends, a rule somebody wrote is deleted. */
export async function unblock(rows: readonly BlockedAddress[], revision: string) {
  const held = rows.filter(row => !row.rule).map(row => row.address)
  for (let at = 0; at < held.length; at += UNBLOCK_LIMIT) {
    await apiPost('/api/firewall/bans/unban', { addresses: held.slice(at, at + UNBLOCK_LIMIT) })
  }
  let expectedRevision = revision
  for (const row of rows) {
    if (!row.rule) continue
    const next = await apiDelete<{ readonly revision: string }>(`/api/firewall/rules/${encodeURIComponent(row.rule)}`, { expectedRevision })
    expectedRevision = next.revision
  }
}

interface BlockedProps {
  readonly rows: readonly BlockedAddress[] | null
  readonly fw: Firewall
  readonly locked: boolean
  readonly change: Change
  readonly onBlock: () => void
  readonly onReload: () => void
}

/** The first blocked addresses, each with its reason and what is left of its time. */
export function BlockedNow({ rows, fw, locked, change, onBlock, onReload }: BlockedProps) {
  const { t, formatDur } = useSecurityText()
  const [query, setQuery] = useState('')
  const title = t('xwhmSecurity.protection.blockedNow')
  if (!rows) return <HostNoticeCard title={title} message={t('xwhmSecurity.protection.blockedNotRead')} onRefresh={onReload} />
  const found = rows.filter(row => row.address.includes(query.trim().toLowerCase()))
  return (
    <Card held={rows.length > 0}>
      <CardHeader title={title} actions={
        <Button variant="secondary" size="sm" disabled={locked} leadingIcon={<BanIcon className="size-4" aria-hidden="true" />} onClick={onBlock}>
          {t('xwhmSecurity.protection.blockAddress')}
        </Button>
      } />
      {rows.length === 0
        ? <CardBody><EmptyState title={t('xwhmSecurity.protection.nobodyBlocked')} description={t('xwhmSecurity.protection.nobodyBlockedHint')} /></CardBody>
        : (
          <CardBody>
          <ScrollRegion label={title} count={found.length} query={query} onQuery={setQuery}>
            <ul className="divide-y divide-line">
              {found.map(row => (
                <li key={`${row.address}-${row.rule ?? ''}`} className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 py-3 @min-[24rem]/page:grid-cols-[minmax(0,1fr)_auto_auto]">
                  <Bdi className={`font-mono font-medium text-text ${row.address.includes(':') ? 'wrap-anywhere' : 'whitespace-nowrap'}`}>{row.address}</Bdi>
                  <span className="col-start-1 text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">{row.why}</span>
                  <span className="col-start-1 text-[13px] leading-(--ds-lh-13) text-text-2 tabular-nums @min-[24rem]/page:col-start-2 @min-[24rem]/page:row-span-2 @min-[24rem]/page:row-start-1">
                    {row.seconds === null ? t('xwhmSecurity.protection.noEnd') : t('xwhmSecurity.protection.timeLeft', { time: formatDur(row.seconds) })}
                  </span>
                  <Button variant="secondary" size="sm" disabled={locked && Boolean(row.rule)}
                    className="col-start-2 row-span-3 row-start-1 @min-[24rem]/page:col-start-3 @min-[24rem]/page:row-span-2 @min-[24rem]/page:row-start-1"
                    aria-label={t('xwhmSecurity.protection.unblockName', { address: row.address })}
                    onClick={() => void change(() => unblock([row], fw.revision), t('xwhmSecurity.protection.unblocked', { address: row.address }))}>
                    {t('xwhmSecurity.protection.unblock')}
                  </Button>
                </li>
              ))}
            </ul>
          </ScrollRegion>
          </CardBody>
        )}
    </Card>
  )
}

/** Every blocked address, to search and to let in several at once. */
export function BlockedTable({ rows, fw, locked, change, onBlock, onReload }: BlockedProps) {
  const { t, formatDur } = useSecurityText()
  const columns = useMemo<DataTableColumn<BlockedAddress>[]>(() => [
    {
      id: 'address', header: t('xwhmSecurity.protection.address'), sortValue: row => row.address, mobileRole: 'primary',
      cell: row => <Bdi className="font-mono font-semibold text-text">{row.address}</Bdi>,
    },
    { id: 'why', header: t('xwhmSecurity.protection.reason'), sortValue: row => row.why, mobileRole: 'secondary', phone: 'under', cell: row => row.why },
    {
      id: 'left', header: t('xwhmSecurity.protection.left'), sortValue: row => row.seconds ?? Number.MAX_SAFE_INTEGER, mobileRole: 'metric', phone: 'under', phoneLabel: true,
      cell: row => <span className="tabular-nums">{row.seconds === null ? t('xwhmSecurity.protection.noEnd') : formatDur(row.seconds)}</span>,
    },
  ], [t, formatDur])
  if (!rows) {
    return <HostNoticeCard title={t('xwhmSecurity.protection.blockedNow')} message={t('xwhmSecurity.protection.blockedNotRead')} onRefresh={onReload} />
  }
  const letIn = (picked: readonly BlockedAddress[]) => void change(
    () => unblock(picked, fw.revision),
    t('xwhmSecurity.protection.unblocked', { address: picked.map(row => row.address).slice(0, 3).join(', ') }),
  )
  const block = (
    <Button variant="secondary" size="sm" disabled={locked} leadingIcon={<BanIcon className="size-4" aria-hidden="true" />} onClick={onBlock}>
      {t('xwhmSecurity.protection.blockAddress')}
    </Button>
  )
  return (
    <DataTable
      rows={rows}
      columns={columns}
      getRowId={row => `${row.address} ${row.rule ?? ''}`}
      getRowLabel={row => row.address}
      rowActions={[{
        id: 'unblock',
        action: row => (
          <Button variant="secondary" size="sm" disabled={locked && Boolean(row.rule)} leadingIcon={<ShieldOff className="size-4" aria-hidden="true" />} onClick={() => letIn([row])}>
            {t('xwhmSecurity.protection.unblock')}
          </Button>
        ),
      }]}
      selectable
      bulkActions={[{ id: 'unblock', label: t('xwhmSecurity.protection.unblock'), onAction: letIn }]}
      searchPlaceholder={t('xwhmSecurity.protection.searchBlocked')}
      searchMatcher={(row, query) => row.address.includes(query) || row.why.toLowerCase().includes(query)}
      toolbarExtra={block}
      emptyTitle={t('xwhmSecurity.protection.nobodyBlocked')}
      emptyDescription={t('xwhmSecurity.protection.nobodyBlockedHint')}
    />
  )
}

const HOURS = ['1', '24', '168', 'ever'] as const

/** Blocks one address on every port for a while, or an address or a network until somebody lets it in again. */
export function BlockDialog({ fw, first = '', change, onClose }: {
  readonly fw: Firewall
  readonly first?: string
  readonly change: Change
  readonly onClose: () => void
}) {
  const { t } = useSecurityText()
  const id = useId()
  const form = useForm()
  const [address, setAddress] = useState(first)
  const [comment, setComment] = useState('')
  const [hours, setHours] = useState<typeof HOURS[number]>('24')
  const [busy, setBusy] = useState(false)
  const source = address.trim()
  const ever = hours === 'ever'
  // A block with an end holds one visitor; a network needs a rule.
  const network = isNetwork(source) && source.includes('/')
  const mine = source !== '' && source === fw.session.ip
  const names = {
    1: t('xwhmSecurity.protection.oneHour'), 24: t('xwhmSecurity.protection.oneDay'),
    168: t('xwhmSecurity.protection.sevenDays'), ever: t('xwhmSecurity.protection.untilLetIn'),
  }
  return (
    <Dialog open onOpenChange={open => { if (!open) onClose() }} title={t('xwhmSecurity.protection.blockAddress')}
      description={t('xwhmSecurity.protection.blockHint')} busy={busy}
      footer={<>
        <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" type="submit" form={id} loading={busy}>{t('xwhmSecurity.protection.block')}</Button>
      </>}>
      <Form id={id} form={form} onSubmit={event => {
        event.preventDefault()
        setBusy(true)
        void (ever
          ? change(() => apiPost('/api/firewall/rules', {
            kind: 'ip', action: 'deny', protocol: null, port: null, source, forwardTo: null, list: null, comment: comment.trim(), enabled: true,
            position: 0, expectedRevision: fw.revision,
          }))
          : change(() => apiPost('/api/firewall/bans', { addresses: [source], hours: Number(hours) }), t('xwhmSecurity.protection.addressBlocked', { address: source }))
        ).then(ok => { setBusy(false); if (ok) onClose() })
      }}>
        <div className="ds-form">
          <Field label={t('xwhmSecurity.protection.addressOrNetwork')} required
            problem={mine ? t('xwhmSecurity.protection.thisIsYou') : !isNetwork(source) ? t('forms.network')
              : network && !ever ? t('xwhmSecurity.protection.networkNeedsRule') : null}>
            {field => <Input id={field.id} value={address} onChange={event => setAddress(event.target.value)} placeholder="203.0.113.7" technicalLtr autoComplete="off" />}
          </Field>
          <div className="ds-field">
            <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text" aria-hidden="true">{t('xwhmSecurity.protection.forHowLong')}</span>
            <Segmented label={t('xwhmSecurity.protection.forHowLong')} value={hours} onChange={setHours}
              options={HOURS.map(value => ({ value, label: names[value] }))} />
          </div>
          {ever && (
            <Field label={t('xwhmSecurity.protection.noteOptional')}>
              {field => <Input id={field.id} value={comment} onChange={event => setComment(event.target.value)} maxLength={200} />}
            </Field>
          )}
        </div>
      </Form>
    </Dialog>
  )
}
