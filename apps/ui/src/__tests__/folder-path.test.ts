import { describe, expect, it } from 'vitest'
import { relocateProblem, type FileEntry } from '../surfaces/xpanel/files/FileManagerPage.tsx'
import { checkFolder, folderAccepted, folderSuggestions, ftpFolderHint, readFolder, scopedPath, scopedValue, withoutHome } from '../surfaces/xpanel/files/FolderPathField.tsx'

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

  it('finds a name in a folder too large for one answer', async () => {
    const all = Array.from({ length: 30_000 }, (_, i) => entry(`new/letter-${i}`, 'file')).concat(entry('new/zebra'))
    const browse = async (search: string) => {
      const found = all.filter(item => item.name.includes(search))
      return { entries: found.slice(0, 100), total: found.length, paged: true, unlisted: 0 }
    }
    const read = (path: string, name?: string) => path === 'new' ? readFolder(browse, name) : Promise.resolve([entry('new')])
    expect((await checkFolder('new/zebra', read)).state).toBe('folder')
    expect((await checkFolder('new/letter-29999', read)).state).toBe('file')
    expect((await checkFolder('new/nothing', read)).state).toBe('missing')
    expect((await checkFolder('new', read)).children).toHaveLength(100)
    await expect(checkFolder('new/letter', read)).rejects.toThrow('too many names')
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
    expect(['folder', 'missing', 'file', 'no-parent'].map(state => folderAccepted(state as 'folder', 'any'))).toEqual([true, true, false, true])
    for (const expectation of ['folder', 'new', 'any'] as const) {
      expect(folderAccepted('checking', expectation) && folderAccepted('unknown', expectation)).toBe(true)
    }
  })

  it('lists files after folders when the field takes a file, and accepts only an existing file', async () => {
    expect(folderSuggestions(await check('public_html'), true)).toEqual(['public_html/assets', 'public_html/.well-known', 'public_html/index.html', 'public_html2'])
    expect(folderSuggestions(await check('no'), true)).toEqual(['notes.txt'])
    expect(['file', 'folder', 'missing', 'link'].map(state => folderAccepted(state as 'file', 'file'))).toEqual([true, false, false, false])
  })

  it('reads a value relative to a site root, a rooted URL path or a server path', () => {
    const site = { base: 'public_html', rooted: false }
    expect([scopedPath('', site), scopedPath('blog', site), scopedPath('../etc', site)]).toEqual(['public_html', 'public_html/blog', null])
    expect(scopedValue('public_html/blog', site)).toBe('blog')
    expect(scopedValue('public_html', site)).toBe('')
    const url = { base: 'public_html', rooted: true }
    expect([scopedPath('/404.html', url), scopedPath('404.html', url)]).toEqual(['public_html/404.html', null])
    expect(scopedValue('public_html/errors/404.html', url)).toBe('/errors/404.html')
    const server = { base: '', rooted: true }
    expect([scopedPath('/', server), scopedPath('/srv/backups', server), scopedPath('srv', server), scopedPath('/srv/../etc', server)])
      .toEqual(['', 'srv/backups', null, null])
    expect(scopedValue('srv/backups', server)).toBe('/srv/backups')
    expect(scopedValue('', server)).toBe('/')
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

describe('ftpFolderHint', () => {
  it('says what the server does with links, and nothing about them when it is not known', () => {
    expect(ftpFolderHint('en', false)).toContain('do not open over FTP')
    expect(ftpFolderHint('en', true)).toContain('FTP follows links')
    expect(ftpFolderHint('en', null)).toBe('Relative to account home.')
  })
})
