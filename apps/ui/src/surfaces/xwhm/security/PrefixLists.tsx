import { Plus } from 'lucide-react'
import { useState } from 'react'
import {
  Bdi, Button, Card, CardBody, CardFooter, CardHeader, ConfirmDialog, Field, Input, LiveFormNotice, ScrollRegion, Select,
  StatusBadge, useForm, useToast,
} from '../../../components/index.ts'
import { ApiError, apiPut } from '../../../lib/api-client.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import './messages.ts'
import {
  editDraft, isEdited, joinSaved, LIST_NAME, listRequest, NEW_LIST, openList, removedEntries, rulesOf, shownDraft, takenBy,
  type PrefixList, type PrefixListDraft, type PrefixListRule,
} from './prefix-lists.ts'
import { ListTextareaField } from './shared.tsx'

const FORM = 'prefix-list-form'

/** How many of the removed addresses the question before a save names; it counts all of them. */
const NAMED = 10

interface PrefixListsProps {
  readonly lists: readonly PrefixList[]
  readonly rules: readonly PrefixListRule[]
  readonly draft: PrefixListDraft
  readonly onDraft: (draft: PrefixListDraft) => void
}

function RuleBadges({ rules }: { readonly rules: readonly PrefixListRule[] }) {
  const { t } = useSecurityText()
  if (!rules.length) return <StatusBadge tone="neutral" label={t('xwhmSecurity.prefixLists.noRule')} />
  return rules.map(rule => {
    const label = {
      allow: t('security.firewallAction.allow'),
      deny: t('security.firewallAction.deny'),
      reject: t('security.firewallAction.reject'),
    }[rule.action]
    return rule.enabled
      ? <StatusBadge key={rule.id} tone={rule.action === 'allow' ? 'ok' : 'bad'} label={label} />
      : <StatusBadge key={rule.id} tone="neutral" label={`${label} · ${t('common.disabled')}`} />
  })
}

/** The saved lists with the rule of each; one opens in the form beside them. */
export function SavedPrefixLists({ lists, rules, draft, onDraft }: PrefixListsProps) {
  const { t, formatNum } = useSecurityText()
  const [next, setNext] = useState<PrefixListDraft | null>(null)
  const [query, setQuery] = useState('')
  const found = lists.filter(list => list.name.includes(query.trim().toLowerCase()))
  const title = t('xwhmSecurity.prefixLists.savedLists')
  const show = (wanted: PrefixListDraft) => {
    onDraft(wanted)
    // On a phone the form stands below this card.
    requestAnimationFrame(() => document.getElementById(FORM)?.focus())
  }
  const open = (wanted: PrefixListDraft) => isEdited(shownDraft(draft, lists)) ? setNext(wanted) : show(wanted)
  return (
    <>
      <Card>
        <CardHeader
          title={title}
          actions={
            <Button variant="secondary" size="sm" leadingIcon={<Plus className="size-3.5" aria-hidden="true" />} onClick={() => open(NEW_LIST)}>
              {t('xwhmSecurity.prefixLists.newList')}
            </Button>
          }
        />
        <CardBody>
          {lists.length === 0 ? <p className="text-[13px] text-muted">{t('xwhmSecurity.prefixLists.noLists')}</p> : (
            <ScrollRegion label={title} count={found.length} query={query} onQuery={setQuery}>
              <ul className="divide-y divide-line">
                {found.map(list => (
                  <li key={list.name} className="flex items-center gap-3 py-2 first:pt-0 last:pb-0">
                    <div className="min-w-0 flex-1">
                      <Bdi className="font-mono font-medium text-text wrap-anywhere">{list.name}</Bdi>
                      <div className="text-[13px] text-muted">{t('xwhmSecurity.prefixLists.entriesCount', { count: formatNum(list.entries.length) })}</div>
                    </div>
                    <RuleBadges rules={rulesOf(list.name, rules)} />
                    <Button
                      variant="secondary"
                      size="sm"
                      aria-label={t('xwhmSecurity.prefixLists.editName', { name: list.name })}
                      onClick={() => open(openList(list))}
                    >
                      {t('common.edit')}
                    </Button>
                  </li>
                ))}
              </ul>
            </ScrollRegion>
          )}
        </CardBody>
      </Card>
      <ConfirmDialog
        open={next !== null}
        onOpenChange={(open) => { if (!open) setNext(null) }}
        title={t('states.discardEdits')}
        description={t('xwhmSecurity.prefixLists.typedIsLost')}
        targetLabel={draft.name}
        reversible={false}
        destructive
        confirmLabel={t('common.discard')}
        onConfirm={() => {
          // Closed here: the dialog belongs to the text it names, and that is replaced now.
          setNext(null)
          if (next) show(next)
        }}
      />
    </>
  )
}

/** Writes a new list or the opened one. It never replaces a list whose entries it does not show. */
export function PrefixListForm({ lists, rules, draft: kept, onDraft, revision, locked, reload }: PrefixListsProps & {
  readonly revision: string
  readonly locked: boolean
  readonly reload: () => Promise<void>
}) {
  const { locale, t, formatNum } = useSecurityText()
  const { pushToast } = useToast()
  const check = useForm()
  const [saving, setSaving] = useState(false)
  const [asking, setAsking] = useState(false)

  const draft = shownDraft(kept, lists)
  const name = draft.name.trim()
  const taken = takenBy(draft, lists)
  const removed = removedEntries(draft)
  const own = draft.saved ? rulesOf(name, rules) : []
  const edit = (change: Parameters<typeof editDraft>[1]) => onDraft(editDraft(draft, change, revision))

  const send = async () => {
    const request = listRequest(draft, rules, revision)
    try {
      await apiPut(`/api/firewall/prefix-lists/${encodeURIComponent(name)}`, request)
    } catch (err) {
      // Another change came first. A new list has nothing to lose by it: once the page has read the lists again and
      // the name is still free, it can be saved.
      if (!draft.saved && err instanceof ApiError && err.status === 409) onDraft({ ...draft, revision: null })
      await reload()
      throw err
    }
    setAsking(false)
    onDraft(openList({ name, entries: request.entries }))
    await reload()
    pushToast({ tone: 'ok', title: t('xwhmSecurity.firewall.prefixListUpdated') })
  }

  const save = async () => {
    if (locked || saving || taken || !check.check()) return
    if (removed.length) {
      setAsking(true)
      return
    }
    setSaving(true)
    try {
      await send()
    } catch (err) {
      pushToast({ tone: 'bad', title: t('xwhmSecurity.firewall.prefixListFailed'), description: describeApiError(err, locale).message })
    } finally {
      setSaving(false)
    }
  }

  const effect = own.some(rule => rule.enabled)
    ? own.some(rule => rule.action === 'allow') ? 'xwhmSecurity.prefixLists.removedLoseAccess' : 'xwhmSecurity.prefixLists.removedNotBlocked'
    : 'xwhmSecurity.prefixLists.removedNoRule'

  return (
    <Card form={check} id={FORM} tabIndex={-1}>
      <CardHeader
        title={t('xwhmSecurity.firewall.ipPrefixListRule')}
        subtitle={t('xwhmSecurity.firewall.uploadNamedCidrListAllow')}
      />
      <CardBody>
        <div className="ds-form">
          <LiveFormNotice
            form={{
              changedUnderneath: draft.saved !== null && draft.revision !== null && draft.revision !== revision,
              discard: () => { if (draft.saved) onDraft(openList(draft.saved)) },
            }}
          />
          <div className="grid gap-4 sm:grid-cols-2">
            <Field
              label={t('xwhmSecurity.firewall.listName')}
              hint={draft.saved ? undefined : t('xwhmSecurity.prefixLists.nameRule')}
              required={!draft.saved}
              problem={LIST_NAME.test(name) ? null : t('xwhmSecurity.prefixLists.nameRule')}
              error={taken ? t('xwhmSecurity.prefixLists.nameTaken') : null}
            >
              {({ id }) => (
                <Input id={id} value={draft.name} disabled={saving || draft.saved !== null} onChange={(e) => edit({ name: e.target.value })} technicalLtr />
              )}
            </Field>
            {own.length > 0 ? (
              <div className="ds-field">
                <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text">{t('xwhmSecurity.firewall.ruleAction')}</span>
                <span className="flex min-h-10 flex-wrap items-center gap-2"><RuleBadges rules={own} /></span>
                <span className="text-[13px] text-muted">{t('xwhmSecurity.prefixLists.ruleDecides')}</span>
              </div>
            ) : (
              <Field label={t('xwhmSecurity.firewall.ruleAction')}>
                {({ id }) => (
                  <Select
                    id={id}
                    disabled={saving}
                    value={draft.action}
                    onValueChange={(action) => edit({ action: action as PrefixListDraft['action'] })}
                    options={[
                      { value: 'allow', label: t('xwhmSecurity.firewall.allow') },
                      { value: 'deny', label: t('xwhmSecurity.firewall.deny') },
                      { value: '', label: t('xwhmSecurity.prefixLists.noRule') },
                    ]}
                  />
                )}
              </Field>
            )}
          </div>
          {taken && (
            <div>
              <Button variant="secondary" size="sm" onClick={() => onDraft(joinSaved(draft, taken, revision))}>
                {t('xwhmSecurity.prefixLists.openName', { name: taken.name })}
              </Button>
            </div>
          )}
          <ListTextareaField
            label={t('xwhmSecurity.firewall.ipv4Ipv6AddressesCidrsOne')}
            value={draft.text}
            onChange={(text) => edit({ text })}
            hint={name && !draft.text.trim() ? t('xwhmSecurity.prefixLists.emptyList') : undefined}
            placeholder={'203.0.113.0/24\n2001:db8::/32'}
            disabled={saving}
            rows={8}
          />
          <p role="status" className="text-[13px] font-medium text-warn empty:hidden">
            {removed.length > 0 && t('xwhmSecurity.prefixLists.removesCount', { count: formatNum(removed.length) })}
          </p>
        </div>
      </CardBody>
      <CardFooter>
        <Button variant="secondary" loading={saving} disabled={locked || Boolean(taken) || (draft.saved !== null && !isEdited(draft))} onClick={() => void save()}>
          {t('xwhmSecurity.firewall.savePrefixList')}
        </Button>
      </CardFooter>
      <ConfirmDialog
        open={asking}
        onOpenChange={setAsking}
        title={t('xwhmSecurity.prefixLists.removeTitle', { name, count: formatNum(removed.length) })}
        description={t(effect)}
        targetLabel={[...removed.slice(0, NAMED), ...(removed.length > NAMED ? [`+${formatNum(removed.length - NAMED)}`] : [])].join('\n')}
        reversible
        destructive
        confirmLabel={t('xwhmSecurity.firewall.savePrefixList')}
        onConfirm={send}
      />
    </Card>
  )
}
