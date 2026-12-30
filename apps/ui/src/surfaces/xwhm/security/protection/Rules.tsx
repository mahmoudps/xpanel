import { Pencil, Save, Trash2, Undo2 } from 'lucide-react'
import { useEffect, useId, useRef, useState } from 'react'
import {
  Bdi, Button, Card, CardBody, CardHeader, ConfirmDialog, Drawer, EmptyState, Field, Form, Input, SearchField, Segmented, Select,
  SortableList, StatusBadge, Switch, useForm,
} from '../../../../components/index.ts'
import { apiDelete, apiPatch, apiPost, apiPut } from '../../../../lib/api-client.ts'
import { isNetwork, isPortRange } from '../../../../lib/form-rules.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { isShipped, type Change, type Firewall, type FirewallRule } from './firewall.ts'
import { portName } from './names.ts'

/** From how many rules on the list can be searched. */
const SEARCH_FROM = 10

function useRuleText() {
  const { t } = useSecurityText()
  return {
    what: (rule: FirewallRule): string => {
      if (rule.kind === 'prefix-list') return `@${rule.list ?? ''}`
      if (rule.kind === 'icmp') return 'ICMP'
      if (rule.kind === 'forward') return `${rule.port ?? ''} → ${rule.forwardTo ?? ''}`
      if (!rule.port) return t('xwhmSecurity.protection.everyPort')
      return portName(rule.port)
    },
    action: (rule: FirewallRule): string => ({
      allow: t('xwhmSecurity.protection.letsIn'), deny: t('xwhmSecurity.protection.blocks'), reject: t('xwhmSecurity.protection.refuses'),
    })[rule.action],
  }
}

/**
 * The rules in the order the firewall asks them: the first that fits a connection decides. Dragging makes a draft; one
 * press saves the whole order, so one confirmation covers it.
 */
export function Rules({ fw, locked, change, onEdit }: {
  readonly fw: Firewall
  readonly locked: boolean
  readonly change: Change
  readonly onEdit: (rule: FirewallRule) => void
}) {
  const { t, formatNum } = useSecurityText()
  const text = useRuleText()
  const [order, setOrder] = useState<readonly string[] | null>(null)
  const [query, setQuery] = useState('')
  const listId = useId()
  const search = useRef<HTMLInputElement>(null)
  const [deleting, setDeleting] = useState<FirewallRule | null>(null)
  const saved = fw.rules.map(rule => rule.id)
  // A rule that came or went meanwhile ends the draft: its places would mean other rules.
  const same = order !== null && order.length === saved.length && order.every(id => saved.includes(id))
  useEffect(() => { if (order && !same) setOrder(null) }, [order, same])
  const ids = same ? order : saved
  const moved = ids.some((id, place) => id !== saved[place])
  const rules = ids.flatMap(id => fw.rules.find(rule => rule.id === id) ?? [])
  const asked = query.trim().toLowerCase()
  const found = asked
    ? rules.filter(rule => [text.what(rule), rule.source, rule.comment, text.action(rule)].some(part => part?.toLowerCase().includes(asked)))
    : rules

  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.ruleOrder')} subtitle={t('xwhmSecurity.protection.ruleOrderHint')} />
      <CardBody>
        {rules.length > SEARCH_FROM && (
          <div className="mb-4 max-w-md">
            <SearchField ref={search} value={query} onChange={setQuery} controls={listId} placeholder={t('xwhmSecurity.protection.searchRules')}
              onClear={() => { setQuery(''); search.current?.focus() }} />
          </div>
        )}
        {rules.length === 0 && <EmptyState title={t('xwhmSecurity.protection.noRules')} description={t('xwhmSecurity.protection.noRulesHint')} />}
        {rules.length > 0 && found.length === 0 && <p className="text-[14px] text-text-2">{t('xwhmSecurity.protection.noRuleFound')}</p>}
        {found.length > 0 && (
          <div id={listId}><SortableList label={t('xwhmSecurity.protection.ruleOrder')} items={found} getId={rule => rule.id} disabled={locked || asked !== ''}
            getLabel={rule => `${text.action(rule)} ${text.what(rule)} ${rule.source ?? ''}`.trim()} onOrder={setOrder}
            renderItem={rule => (
              <div className="ds-rule" data-off={!rule.enabled || undefined}>
                <StatusBadge tone={rule.action === 'allow' ? 'ok' : 'bad'} label={text.action(rule)} />
                <div className="min-w-0">
                  <p className="font-medium text-text wrap-anywhere">
                    <Bdi className="font-mono">{text.what(rule)}</Bdi>
                    {rule.kind === 'port' && rule.protocol !== 'tcp' && <> <Bdi className="text-[13px] text-text-2">{rule.protocol === 'udp' ? 'UDP' : 'TCP + UDP'}</Bdi></>}
                  </p>
                  {rule.comment && <p className="text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">{rule.comment}</p>}
                </div>
                <p className="text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">
                  {rule.source ? <Bdi className="font-mono">{rule.source}</Bdi> : rule.kind === 'prefix-list'
                    ? t('xwhmSecurity.protection.addressesOfList') : t('xwhmSecurity.protection.everyone')}
                </p>
                <div className="flex items-center justify-end gap-1">
                  <Switch checked={rule.enabled} labelHidden disabled={locked || moved || isShipped(rule)}
                    label={t('xwhmSecurity.protection.ruleOn', { rule: text.what(rule) })}
                    onCheckedChange={enabled => void change(() => apiPatch(`/api/firewall/rules/${encodeURIComponent(rule.id)}`, { enabled, expectedRevision: fw.revision }))} />
                  <Button variant="ghost" size="sm" disabled={locked || moved || isShipped(rule) || !['port', 'ip'].includes(rule.kind)}
                    aria-label={t('xwhmSecurity.protection.editRule', { rule: text.what(rule) })} onClick={() => onEdit(rule)}>
                    <Pencil className="size-4" aria-hidden="true" />
                  </Button>
                  <Button variant="ghost" size="sm" disabled={locked || moved || isShipped(rule)}
                    aria-label={t('xwhmSecurity.protection.deleteRule', { rule: text.what(rule) })} onClick={() => setDeleting(rule)}>
                    <Trash2 className={`size-4 ${isShipped(rule) ? '' : 'text-bad'}`} aria-hidden="true" />
                  </Button>
                </div>
              </div>
            )} /></div>
        )}
      </CardBody>
      {moved && (
        <div className="ds-savebar" role="status">
          <p>{t('xwhmSecurity.protection.orderChanged')}</p>
          <Button variant="secondary" size="sm" leadingIcon={<Undo2 className="size-4" aria-hidden="true" />} onClick={() => setOrder(null)}>
            {t('common.discard')}
          </Button>
          <Button variant="primary" size="sm" disabled={locked} leadingIcon={<Save className="size-4" aria-hidden="true" />}
            onClick={() => void change(() => apiPut('/api/firewall/order', { ids, expectedRevision: fw.revision })).then(ok => { if (ok) setOrder(null) })}>
            {t('xwhmSecurity.protection.saveOrder')}
          </Button>
        </div>
      )}
      <ConfirmDialog open={deleting !== null} onOpenChange={open => { if (!open) setDeleting(null) }} reversible destructive
        title={t('xwhmSecurity.firewall.deleteFirewallRule')} description={t('xwhmSecurity.firewall.firewallChangesOnceRuleComes')}
        targetLabel={deleting ? [text.action(deleting), text.what(deleting), deleting.source].filter(Boolean).join(' ') : ''}
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleting) return
          await change(() => apiDelete(`/api/firewall/rules/${encodeURIComponent(deleting.id)}`, { expectedRevision: fw.revision }))
          setDeleting(null)
        }} />
      <p className="sr-only" role="status">{asked ? formatNum(found.length) : ''}</p>
    </Card>
  )
}

/** A new rule, or one that is there: what it does, to whom, and at which port. */
export function RuleDrawer({ fw, rule, locked, change, onClose }: {
  readonly fw: Firewall
  readonly rule: FirewallRule | null
  readonly locked: boolean
  readonly change: Change
  readonly onClose: () => void
}) {
  const { t } = useSecurityText()
  const id = useId()
  const form = useForm()
  const [revision] = useState(fw.revision)
  const [action, setAction] = useState<'allow' | 'deny'>(rule && rule.action !== 'allow' ? 'deny' : 'allow')
  const [protocol, setProtocol] = useState(rule?.protocol ?? 'tcp')
  const [port, setPort] = useState(rule?.port ?? '')
  const [source, setSource] = useState(rule?.source ?? '')
  const [comment, setComment] = useState(rule?.comment ?? '')
  const [busy, setBusy] = useState(false)
  const from = source.trim()
  const at = port.trim()
  const save = async () => {
    setBusy(true)
    const fields = {
      // Without a port the rule holds an address on all of them.
      kind: at ? 'port' : 'ip', action: rule?.action === 'reject' && action === 'deny' ? 'reject' : action, protocol: at ? protocol : null, port: at || null,
      source: from || null, forwardTo: null, list: null, comment: comment.trim(), enabled: rule?.enabled ?? true, expectedRevision: revision,
    }
    const ok = await change(rule
      ? () => apiPatch(`/api/firewall/rules/${encodeURIComponent(rule.id)}`, fields)
      // A block stands before what lets in, or it would never be asked.
      : () => apiPost('/api/firewall/rules', action === 'deny' ? { ...fields, position: 0 } : fields))
    setBusy(false)
    if (ok) onClose()
  }
  return (
    <Drawer open onOpenChange={open => { if (!open) onClose() }}
      title={rule ? t('xwhmSecurity.protection.changeRule') : action === 'allow' ? t('xwhmSecurity.protection.openPort') : t('xwhmSecurity.protection.addRule')}
      description={t('xwhmSecurity.firewall.selflockoutChecksVerifyCurrentAdmin')}
      footer={<>
        <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" type="submit" form={id} loading={busy} disabled={locked}>{rule ? t('common.save') : t('common.add')}</Button>
      </>}>
      <Form id={id} form={form} onSubmit={event => { event.preventDefault(); void save() }}>
        <div className="ds-form">
          <div className="ds-field">
            <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text" aria-hidden="true">{t('xwhmSecurity.protection.ruleDoes')}</span>
            <Segmented label={t('xwhmSecurity.protection.ruleDoes')} value={action} onChange={setAction} options={[
              { value: 'allow', label: t('xwhmSecurity.protection.letsIn') },
              { value: 'deny', label: t('xwhmSecurity.protection.blocks') },
            ]} />
          </div>
          <Field label={t('xwhmSecurity.firewall.portRange')} required={action === 'allow'}
            hint={action === 'deny' ? t('xwhmSecurity.protection.emptyEveryPort') : t('xwhmSecurity.firewall.example44380008100')}
            problem={isPortRange(at) ? null : t('forms.port')}>
            {field => <Input id={field.id} value={port} onChange={event => setPort(event.target.value)} placeholder="8080" technicalLtr autoComplete="off" />}
          </Field>
          {at && (
            <Field label={t('xwhmSecurity.firewall.protocol')}>
              {field => (
                <Select id={field.id} value={protocol} onValueChange={next => setProtocol(next as typeof protocol)} options={[
                  { value: 'tcp', label: 'TCP' }, { value: 'udp', label: 'UDP' }, { value: 'both', label: 'TCP + UDP' },
                ]} />
              )}
            </Field>
          )}
          <Field label={t('xwhmSecurity.protection.addressOrNetwork')} required={action === 'deny' && !at}
            hint={at ? t('xwhmSecurity.protection.emptyEverybody') : undefined} problem={isNetwork(from) ? null : t('forms.network')}>
            {field => <Input id={field.id} value={source} onChange={event => setSource(event.target.value)} placeholder="198.51.100.0/24" technicalLtr autoComplete="off" />}
          </Field>
          <Field label={t('xwhmSecurity.protection.noteOptional')}>
            {field => <Input id={field.id} value={comment} onChange={event => setComment(event.target.value)} maxLength={200} />}
          </Field>
        </div>
      </Form>
    </Drawer>
  )
}
