import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../../../components/Toast.tsx'
import { I18nProvider } from '../../../lib/i18n.tsx'
import {
  editDraft, isEdited, joinSaved, listRequest, NEW_LIST, openList, removedEntries, shownDraft, takenBy, type PrefixListDraft,
} from './prefix-lists.ts'
import { PrefixListForm, SavedPrefixLists } from './PrefixLists.tsx'

const office = { name: 'office', entries: ['203.0.113.0/24', '198.51.100.7'] }
const partners = { name: 'partners', entries: ['2001:db8::/32'] }
const lists = [office, partners]
const allow = { id: 'list-office', list: 'office', action: 'allow', enabled: true } as const
const typed = editDraft(NEW_LIST, { name: 'office', text: '192.0.2.9\n198.51.100.7' }, 'r1')

describe('a prefix list', () => {
  it('starts without a name, so a save never aims at a list nobody named', () => {
    expect(NEW_LIST).toMatchObject({ saved: null, name: '', text: '' })
  })

  it('under a saved name is recognised, also when that list appeared after the first letter', () => {
    expect(takenBy(typed, [partners])).toBeUndefined()
    expect(takenBy(typed, lists)).toBe(office)
    expect(takenBy(openList(office), lists)).toBeUndefined()
    // The server compares with the first edit, so a list the page has not seen yet is refused there.
    expect(listRequest(typed, [], 'r2').expectedRevision).toBe('r1')
  })

  it('keeps the saved addresses when a new list of its name is opened, and adds the typed ones once', () => {
    const joined = joinSaved(typed, office, 'r2')
    expect(listRequest(joined, [allow], 'r2')).toEqual({
      entries: ['203.0.113.0/24', '198.51.100.7', '192.0.2.9'], expectedRevision: 'r2',
    })
    expect(removedEntries(joined)).toEqual([])
  })

  it('sends old and new addresses of an opened list and counts the removed ones', () => {
    const opened = openList(office)
    expect(isEdited(opened)).toBe(false)
    const more = editDraft(opened, { text: `${opened.text}\n192.0.2.9` }, 'r1')
    expect(listRequest(more, [allow], 'r2').entries).toEqual([...office.entries, '192.0.2.9'])
    expect(removedEntries(more)).toEqual([])
    expect(removedEntries(editDraft(more, { text: '192.0.2.9' }, 'r3'))).toEqual(office.entries)
  })

  it('sends no action for a list its rule decides about, and none a list without a rule was not given', () => {
    const choice: PrefixListDraft = { ...openList(office), action: 'deny' }
    expect(listRequest(choice, [allow], 'r')).not.toHaveProperty('action')
    expect(listRequest(choice, [], 'r')).toHaveProperty('action', 'deny')
    expect(listRequest(openList(office), [], 'r')).not.toHaveProperty('action')
  })

  it('follows the saved list until the first edit, and keeps the text of one that is gone', () => {
    const later = { name: 'office', entries: ['203.0.113.0/24'] }
    expect(shownDraft(openList(office), [later]).text).toBe('203.0.113.0/24')
    const edited = editDraft(openList(office), { text: 'mine' }, 'r1')
    expect(shownDraft(edited, [later])).toBe(edited)
    expect(shownDraft(openList(office), [])).toMatchObject({ saved: null, name: 'office', text: openList(office).text })
  })
})

const html = (draft: PrefixListDraft, revision = 'r1') => renderToStaticMarkup(
  <I18nProvider><ToastProvider>
    <SavedPrefixLists lists={lists} rules={[allow]} draft={draft} onDraft={vi.fn()} />
    <PrefixListForm lists={lists} rules={[allow]} draft={draft} onDraft={vi.fn()} revision={revision} locked={false} reload={async () => {}} />
  </ToastProvider></I18nProvider>,
)
const text = (page: string) => page.replace(/<[^>]+>/g, ' ')
const saveDisabled = (page: string) => page.match(/<button(?=[^>]* disabled="")[^>]*>(?:(?!<\/button>).)*Save prefix list/) !== null

describe('the prefix list form', () => {
  it('shows each saved list with its size and its rule', () => {
    expect(text(html(NEW_LIST))).toMatch(/office\s.*Addresses: 2.*Allow.*partners\s.*Addresses: 1.*No rule/)
  })

  it('does not save over a saved name, says so and offers to open it', () => {
    const page = html(typed)
    expect(page).toContain('This list is already saved.')
    expect(page).toContain('Open office')
    expect(saveDisabled(page)).toBe(true)
    expect(saveDisabled(html(editDraft(typed, { name: 'home' }, 'r1')))).toBe(false)
  })

  it('shows the rule of a list as a fact and not as a choice', () => {
    const choices = (page: string) => page.match(/role="combobox"/g)?.length ?? 0
    expect(choices(html(openList(office)))).toBe(0)
    expect(html(openList(office))).toContain('delete the rule under Firewall rules')
    expect(choices(html(openList(partners)))).toBe(1)
  })

  it('says how many saved addresses a save removes, and what an empty list does', () => {
    expect(html(editDraft(openList(office), { text: '203.0.113.0/24' }, 'r1'))).toContain('Saved addresses this removes: 1')
    expect(html(editDraft(openList(office), { text: '' }, 'r1'))).toContain('An empty list matches no address')
  })

  it('keeps the text after another change came first, and offers the latest values', () => {
    const page = html(editDraft(openList(office), { text: 'mine' }, 'r1'), 'r2')
    expect(page).toContain('mine</textarea>')
    expect(page).toContain('Discard edits and load latest')
  })
})
