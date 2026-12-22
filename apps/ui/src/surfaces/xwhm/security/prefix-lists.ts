import { joinLineList, parseLineList } from './shared.tsx'

export interface PrefixList {
  readonly name: string
  readonly entries: readonly string[]
}

/** The rule that decides about the addresses of a list. */
export interface PrefixListRule {
  readonly id: string
  readonly list: string | null
  readonly action: 'allow' | 'deny' | 'reject'
  readonly enabled: boolean
}

export interface PrefixListDraft {
  /** The saved list the form changes, as the form took it; null for a new list. */
  readonly saved: PrefixList | null
  readonly name: string
  readonly text: string
  /** The rule a list without one gets; empty leaves it without. */
  readonly action: 'allow' | 'deny' | ''
  /** The firewall revision the first edit was based on, so a concurrent change is refused (409); null before it. */
  readonly revision: string | null
}

export const NEW_LIST: PrefixListDraft = { saved: null, name: '', text: '', action: 'allow', revision: null }

export const LIST_NAME = /^[a-z][a-z0-9_]{0,23}$/

/** A list nobody asked a rule for gets none: a change of its addresses must not open or close anything else. */
export const openList = (list: PrefixList): PrefixListDraft =>
  ({ saved: list, name: list.name, text: joinLineList(list.entries), action: '', revision: null })

/**
 * What the form shows: until its first edit an opened list follows the saved one. When that is gone, because the
 * change was not confirmed in time, the text stays as a new list.
 */
export function shownDraft(draft: PrefixListDraft, lists: readonly PrefixList[]): PrefixListDraft {
  if (!draft.saved || draft.revision !== null) return draft
  const saved = lists.find(list => list.name === draft.name)
  return saved ? openList(saved) : { ...draft, saved: null }
}

export const editDraft = (
  draft: PrefixListDraft,
  change: Partial<Pick<PrefixListDraft, 'name' | 'text' | 'action'>>,
  revision: string,
): PrefixListDraft => ({ ...draft, ...change, revision: draft.revision ?? revision })

export const isEdited = (draft: PrefixListDraft) => draft.saved
  ? draft.text !== joinLineList(draft.saved.entries) || draft.action !== ''
  : draft.name.trim() !== '' || draft.text.trim() !== ''

/** The saved list a new list would replace. */
export const takenBy = (draft: PrefixListDraft, lists: readonly PrefixList[]) =>
  draft.saved ? undefined : lists.find(list => list.name === draft.name.trim())

/** Opens the saved list of that name and adds what was typed for the new one. */
export function joinSaved(draft: PrefixListDraft, list: PrefixList, revision: string): PrefixListDraft {
  const typed = parseLineList(draft.text).filter(entry => !list.entries.includes(entry))
  const opened = openList(list)
  return typed.length ? editDraft(opened, { text: joinLineList([...list.entries, ...typed]) }, revision) : opened
}

export function removedEntries(draft: PrefixListDraft): readonly string[] {
  const kept = new Set(parseLineList(draft.text))
  return draft.saved?.entries.filter(entry => !kept.has(entry)) ?? []
}

export const rulesOf = <R extends Pick<PrefixListRule, 'list'>>(name: string, rules: readonly R[]) => rules.filter(rule => rule.list === name)

/** What a save sends. The rule of a list keeps its action, so none is sent for it. */
export const listRequest = (draft: PrefixListDraft, rules: readonly PrefixListRule[], revision: string) => ({
  entries: parseLineList(draft.text),
  ...(draft.action && !rulesOf(draft.name.trim(), rules).length ? { action: draft.action } : {}),
  expectedRevision: draft.revision ?? revision,
})
