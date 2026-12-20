import { describe, expect, it } from 'vitest'
import { relocateProblem, type FileEntry } from '../surfaces/xpanel/files/FileManagerPage.tsx'
import { checkFolder, folderAccepted, folderSuggestions, withoutHome } from '../surfaces/xpanel/files/FolderPathField.tsx'

const entry = (path: string, kind: FileEntry['kind'] = 'directory'): FileEntry =>
  ({ name: path.split('/').at(-1)!, path, kind, sizeBytes: 0, mode: 0o750, mtime: '2026-01-01T00:00:00Z' })
const tree: Record<string, readonly FileEntry[]> = {
  '': [entry('.config'), entry('mail'), entry('public_ftp'), entry('public_html'), entry('public_html2'), entry('notes.txt', 'file'), entry('www', 'symlink')],
  public_html: [entry('public_html/.well-known'), entry('public_html/index.html', 'file'), entry('public_html/assets')],
  'public_html/assets': [],
}
const read = async (path: string) => tree[path] ?? null
const check = (path: string) => checkFolder(path, read)

describe('account folder path', () => {
  it('reports what the server holds at each path', async () => {
    const states = Object.fromEntries(await Promise.all(
      ['', 'public_html', 'public_html/assets', 'public_html/new', 'nowhere/new', 'notes.txt', 'www'].map(async path => [path, (await check(path)).state]),
    ))
    expect(states).toEqual({
      '': 'folder', public_html: 'folder', 'public_html/assets': 'folder', 'public_html/new': 'missing',
      'nowhere/new': 'no-parent', 'notes.txt': 'file', www: 'link',
    })
    await expect(checkFolder('mail', async () => { throw new Error('refused') })).rejects.toThrow('refused')
  })

  it('suggests matching folders while typing and the folders inside an existing one', async () => {
    expect(folderSuggestions(await check('pub'))).toEqual(['public_ftp', 'public_html', 'public_html2'])
    expect(folderSuggestions(await check('HTML'))).toEqual(['public_html', 'public_html2'])
    expect(folderSuggestions(await check('public_html'))).toEqual(['public_html/assets', 'public_html/.well-known', 'public_html2'])
    expect(folderSuggestions(await check(''))).toEqual(['mail', 'public_ftp', 'public_html', 'public_html2', '.config'])
  })

  it('accepts a path by what the form needs and never blocks on an unanswered check', () => {
    expect(['folder', 'missing', 'file', 'no-parent'].map(state => folderAccepted(state as 'folder', 'folder'))).toEqual([true, false, false, false])
    expect(['folder', 'missing', 'file', 'no-parent'].map(state => folderAccepted(state as 'folder', 'new'))).toEqual([false, true, false, false])
    expect(['folder', 'missing', 'file', 'no-parent'].map(state => folderAccepted(state as 'folder', 'any'))).toEqual([true, true, false, false])
    for (const expectation of ['folder', 'new', 'any'] as const) {
      expect(folderAccepted('checking', expectation) && folderAccepted('unknown', expectation)).toBe(true)
    }
  })

  it('reads a pasted absolute path inside the home only', () => {
    expect(withoutHome('/home/alice/public_html', '/home/alice')).toBe('public_html')
    expect(withoutHome('/home/alice', '/home/alice/')).toBe('')
    expect(withoutHome('/home/alice2/public_html', '/home/alice')).toBe('/home/alice2/public_html')
    expect(withoutHome('/x', '')).toBe('/x')
  })

  it('refuses a name that is already there and a folder moved into itself', async () => {
    const root = await check('public_html')
    expect(relocateProblem('en', 'copy', [entry('mail/index.html', 'file')], root)).toBe('Already in this folder: index.html')
    expect(relocateProblem('en', 'copy', [entry('mail/new.html', 'file')], root)).toBeNull()
    expect(relocateProblem('en', 'move', [entry('public_html')], await check('public_html/assets'))).toBe('A folder cannot move into itself')
    expect(relocateProblem('en', 'move', [entry('public_html')], await check('public_html2'))).toBeNull()
    expect(relocateProblem('ar', 'move', [entry('public')], root)).toBeNull()
  })
})
