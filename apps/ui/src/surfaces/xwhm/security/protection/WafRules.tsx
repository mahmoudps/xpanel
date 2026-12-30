import { Pencil, Plus, Rocket, Trash2, Undo2 } from 'lucide-react'
import { useId, useState } from 'react'
import {
  Bdi, Button, Card, CardBody, CardHeader, ConfirmDialog, Drawer, EmptyState, Field, Form, Input, OptionCards, SearchField, SortableList, Switch, useForm,
} from '../../../../components/index.ts'
import { apiPost, apiPut } from '../../../../lib/api-client.ts'
import { isWholeNumber } from '../../../../lib/form-rules.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Change } from './firewall.ts'
import { modeOf, type Mode, type OwnRule, type RulesPolicy, type RulesView, type WafView } from './waf.ts'

const RULES = '/api/server/sec/waf-rules'
const SEARCH_FROM = 10
const FIRST_ID = 90001

const sameRules = (a: readonly OwnRule[], b: readonly OwnRule[]) => JSON.stringify(a) === JSON.stringify(b)
/** Whether rules are written that no website has yet. */
export const waitingRules = (policy: RulesPolicy) => !sameRules(policy.staged, policy.deployed)

/** Puts the mode and the written rules in force on the websites, in one go. */
export async function putInForce(waf: WafView, rules: RulesView | null, mode: Mode) {
  const { policy, revision } = rules ?? {}
  const engine = mode === 'stop' ? 'On' : 'DetectionOnly'
  if (policy && revision && (waitingRules(policy) || (mode !== 'off' && policy.deployedEngine !== engine))) {
    const draft = await apiPut<RulesView>(RULES, { expectedRevision: revision, policy: mode === 'off' ? policy : { ...policy, engine } })
    await apiPost(`${RULES}/deploy`, { expectedRevision: draft.revision })
  }
  if (waf.policy && waf.policy.modsecurity !== (mode !== 'off')) {
    await apiPut('/api/server/sec/waf', { expectedRevision: waf.revision, policy: { ...waf.policy, modsecurity: mode !== 'off' } })
  }
}

/** What the attack rules do on this server, and the rules somebody wrote for it, in the order they are asked. */
export function WafRules({ waf, rules, gated, locked, change }: {
  readonly waf: WafView
  readonly rules: RulesView | null
  /** The attack rules are not installed here. */
  readonly gated: boolean
  readonly locked: boolean
  readonly change: Change
}) {
  const { t } = useSecurityText()
  const saved = modeOf(waf.policy?.modsecurity ?? true, rules?.policy?.deployedEngine)
  const [chosen, setChosen] = useState<Mode | null>(null)
  const [query, setQuery] = useState('')
  const [editing, setEditing] = useState<{ readonly rule: OwnRule | null } | null>(null)
  const [deleting, setDeleting] = useState<OwnRule | null>(null)
  const listId = useId()
  const policy = rules?.policy ?? null
  const mode = chosen ?? saved
  const waiting = mode !== saved || (policy !== null && waitingRules(policy))
  const asked = query.trim().toLowerCase()
  const staged = policy?.staged ?? []
  const found = asked ? staged.filter(rule => [String(rule.id), rule.note, rule.text].some(part => part.toLowerCase().includes(asked))) : staged

  const write = (next: readonly OwnRule[]) => change(
    () => apiPut(RULES, { expectedRevision: rules?.revision, policy: { ...policy, staged: next } }),
    t('xwhmSecurity.protection.ruleWritten'),
  )
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.attackRules')} subtitle={t('xwhmSecurity.protection.attackRulesHint')} />
      <CardBody>
        <div className="grid gap-8">
          <OptionCards inRow legend={t('xwhmSecurity.protection.whatTheyDo')} value={mode} disabled={locked} onChange={setChosen}
            options={[
              { value: 'off', title: t('xwhmSecurity.protection.modeOff'), note: t('xwhmSecurity.protection.modeOffHint') },
              { value: 'watch', title: t('xwhmSecurity.protection.modeWatch'), note: t('xwhmSecurity.protection.modeWatchHint'), disabled: gated },
              { value: 'stop', title: t('xwhmSecurity.protection.modeStop'), note: t('xwhmSecurity.protection.modeStopHint'), disabled: gated },
            ]} />
          <section className="space-y-4" aria-labelledby={`${listId}-title`}>
            <div className="flex flex-wrap items-center justify-between gap-4">
              <div className="min-w-0 grow basis-64">
                <h3 id={`${listId}-title`} className="text-[16px] leading-(--ds-lh-16) font-semibold text-text">{t('xwhmSecurity.protection.ownRules')}</h3>
                <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.ownRulesHint')}</p>
              </div>
              <Button variant="secondary" size="sm" disabled={locked || !policy} leadingIcon={<Plus className="size-4" aria-hidden="true" />}
                onClick={() => setEditing({ rule: null })}>
                {t('xwhmSecurity.protection.writeRule')}
              </Button>
            </div>
            {staged.length > SEARCH_FROM && (
              <div className="max-w-md">
                <SearchField value={query} onChange={setQuery} controls={listId} placeholder={t('xwhmSecurity.protection.searchRules')} onClear={() => setQuery('')} />
              </div>
            )}
            {staged.length === 0
              ? <EmptyState title={t('xwhmSecurity.protection.noOwnRules')} description={t('xwhmSecurity.protection.noOwnRulesHint')} />
              : found.length === 0 ? <p className="text-[14px] text-text-2">{t('xwhmSecurity.protection.noRuleFound')}</p> : (
                <div id={listId}>
                  <SortableList label={t('xwhmSecurity.protection.ownRules')} items={found} getId={rule => String(rule.id)} disabled={locked || asked !== ''}
                    getLabel={rule => `${rule.id} ${rule.note}`}
                    onOrder={ids => void write(ids.flatMap(id => staged.find(rule => String(rule.id) === id) ?? []))}
                    renderItem={rule => (
                      <div className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-2" data-off={!rule.enabled || undefined}>
                        <div className="min-w-0 grow basis-56">
                          <p className="font-medium text-text wrap-anywhere"><Bdi className="font-mono">{String(rule.id)}</Bdi> · <bdi>{rule.note}</bdi></p>
                          <p className="font-mono text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere"><Bdi>{rule.text}</Bdi></p>
                        </div>
                        <div className="flex items-center gap-1">
                          <Switch checked={rule.enabled} labelHidden disabled={locked} label={t('xwhmSecurity.protection.ruleOn', { rule: String(rule.id) })}
                            onCheckedChange={enabled => void write(staged.map(one => one.id === rule.id ? { ...one, enabled } : one))} />
                          <Button variant="ghost" size="sm" disabled={locked} aria-label={t('xwhmSecurity.protection.editRule', { rule: String(rule.id) })}
                            onClick={() => setEditing({ rule })}>
                            <Pencil className="size-4" aria-hidden="true" />
                          </Button>
                          <Button variant="ghost" size="sm" disabled={locked} aria-label={t('xwhmSecurity.protection.deleteRule', { rule: String(rule.id) })}
                            onClick={() => setDeleting(rule)}>
                            <Trash2 className="size-4 text-bad" aria-hidden="true" />
                          </Button>
                        </div>
                      </div>
                    )} />
                </div>
              )}
          </section>
        </div>
      </CardBody>
      {waiting && (
        <div className="ds-savebar" role="status">
          <p>{t('xwhmSecurity.protection.notInForce')}</p>
          <Button variant="secondary" size="sm" disabled={locked} leadingIcon={<Undo2 className="size-4" aria-hidden="true" />}
            onClick={() => {
              setChosen(null)
              if (policy && waitingRules(policy)) void write(policy.deployed)
            }}>
            {t('common.discard')}
          </Button>
          <Button variant="primary" size="sm" disabled={locked} leadingIcon={<Rocket className="size-4" aria-hidden="true" />}
            onClick={() => void change(() => putInForce(waf, rules, mode), t('xwhmSecurity.protection.rulesInForce')).then(ok => { if (ok) setChosen(null) })}>
            {t('xwhmSecurity.protection.putInForce')}
          </Button>
        </div>
      )}
      <ConfirmDialog open={deleting !== null} onOpenChange={open => { if (!open) setDeleting(null) }} reversible destructive
        title={t('xwhmSecurity.protection.deleteOwnRule')} description={t('xwhmSecurity.protection.deleteOwnRuleHint')}
        targetLabel={deleting ? `${deleting.id} ${deleting.note}` : ''} confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (deleting) await write(staged.filter(rule => rule.id !== deleting.id))
          setDeleting(null)
        }} />
      {editing && (
        <OwnRuleDrawer key={editing.rule?.id ?? 'new'} rule={editing.rule} taken={staged.map(rule => rule.id)} onClose={() => setEditing(null)}
          onSave={next => write(editing.rule ? staged.map(rule => rule.id === editing.rule!.id ? next : rule) : [...staged, next])} />
      )}
    </Card>
  )
}

function OwnRuleDrawer({ rule, taken, onSave, onClose }: {
  readonly rule: OwnRule | null
  readonly taken: readonly number[]
  readonly onSave: (rule: OwnRule) => Promise<boolean>
  readonly onClose: () => void
}) {
  const { t } = useSecurityText()
  const id = useId()
  const form = useForm()
  const free = Math.max(FIRST_ID - 1, ...taken) + 1
  const [number, setNumber] = useState(String(rule?.id ?? free))
  const [note, setNote] = useState(rule?.note ?? '')
  const [text, setText] = useState(rule?.text ?? `SecRule REQUEST_HEADERS:User-Agent "@contains example-bot" "id:${free},phase:1,deny,status:403"`)
  const [busy, setBusy] = useState(false)
  const used = Number(number) !== rule?.id && taken.includes(Number(number))
  return (
    <Drawer open onOpenChange={open => { if (!open) onClose() }} busy={busy}
      title={rule ? t('xwhmSecurity.protection.editOwnRule') : t('xwhmSecurity.protection.writeRule')}
      description={t('xwhmSecurity.protection.writeRuleHint')}
      footer={<>
        <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" type="submit" form={id} loading={busy}>{t('common.save')}</Button>
      </>}>
      <Form id={id} form={form} onSubmit={event => {
        event.preventDefault()
        setBusy(true)
        void onSave({ id: Number(number), note: note.trim(), text: text.trim(), enabled: rule?.enabled ?? true })
          .then(ok => { setBusy(false); if (ok) onClose() })
      }}>
        <div className="ds-form">
          <Field label={t('xwhmSecurity.protection.ruleNumber')} hint={t('xwhmSecurity.protection.ruleNumberHint')} required
            problem={!isWholeNumber(number, 1, 99999) ? t('forms.range', { min: '1', max: '99999' }) : used ? t('xwhmSecurity.protection.ruleNumberTaken') : null}>
            {field => <Input id={field.id} value={number} onChange={event => setNumber(event.target.value)} inputMode="numeric" technicalLtr autoComplete="off" />}
          </Field>
          <Field label={t('xwhmSecurity.protection.whatItDoes')} required>
            {field => <Input id={field.id} value={note} onChange={event => setNote(event.target.value)} maxLength={200} autoComplete="off" />}
          </Field>
          <Field label="SecRule" required>
            {field => (
              <textarea id={field.id} rows={6} value={text} onChange={event => setText(event.target.value)} dir="ltr" spellCheck={false}
                className="ds-input py-2 font-mono" />
            )}
          </Field>
        </div>
      </Form>
    </Drawer>
  )
}
