// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { FILE_WORKSPACE_CLIENT_BINDING } from './file-workspace-client.ts'
import { filePresentation } from './themes/v2/pages/xpanel/files/templates.ts'
import type { Locale, Translate } from './i18n.ts'

const timestamp = '2026-10-29T12:00:00.000Z'
const row = '<tr class="theme-row"><td><input type="checkbox" data-xp-slot="select" disabled></td><td><bdi dir="ltr" data-xp-slot="name"></bdi><span data-xp-slot="kind"></span></td><td><bdi dir="ltr" data-xp-slot="size"></bdi></td><td><time data-xp-slot="modified"></time></td><td><bdi dir="ltr" data-xp-slot="mode"></bdi></td><td><span data-xp-slot="owner"></span></td><td class="theme-actions" data-xp-slot="actions"></td></tr>'
const templates = `<template data-xp-template="file-row">${row}</template><template data-xp-template="trash-row">${row}</template><template data-xp-template="file-action"><button type="button" class="theme-action" data-xp-slot="label"></button></template><template data-xp-template="trash-action"><button type="button" class="theme-restore" data-xp-slot="label"></button></template><template data-xp-template="trash-purge-action"><button type="button" class="theme-purge" data-xp-slot="label"></button></template><template data-xp-template="file-empty-row"><tr class="theme-empty"><td colspan="7" data-xp-slot="message"></td></tr></template><template data-xp-template="file-upload-row"><li><bdi data-xp-slot="name"></bdi><bdi data-xp-slot="bytes"></bdi><span data-xp-slot="state"></span><div data-xp-slot="progress" role="progressbar" hidden></div><button type="button" data-xp-slot="dismiss" data-capability-unavailable="true" disabled></button></li></template>`
const listeners: EventListener[] = []

function mount(mode: 'browse' | 'trash', send: (method: string, path: string, body: Record<string, unknown>) => Promise<unknown>, markup = templates, beforeBoot?: () => void, ask: (options: Record<string, unknown>) => Promise<unknown> = vi.fn(async () => true)) {
  const locale: Locale = 'en'
  const text: Translate = Object.assign((value: string) => value, { locale })
  const view = filePresentation(text, 'controls') + filePresentation(text, 'details') + (mode === 'browse' ? filePresentation(text, 'closed') + '<div data-file-editor-panel hidden><textarea id="jailed-code-editor"></textarea><button type="button" data-file-editor-close>Close</button></div>' + filePresentation(text, 'uploads') : '')
  document.body.innerHTML = `<section data-file-manager="${mode}" data-account-username="alice" data-account-home="/home/alice"><button type="button" data-action="refresh-files"></button><button type="button" data-action="upload-file">Upload</button><input type="file" data-file-upload><button type="button" data-capability-unavailable disabled>Copy</button><p data-file-status hidden></p><div class="theme-table" data-file-table-wrap><table data-file-manager-table><thead><tr><th><input type="checkbox" data-file-select-all disabled></th>${'<th>Column</th>'.repeat(6)}</tr></thead><tbody></tbody></table></div><div data-trash-empty hidden></div><span data-file-current-path></span><span data-file-selected-path></span>${view}${markup}</section>`
  beforeBoot?.()
  ;(window as Window & { xpanelSessionRequest?: unknown }).xpanelSessionRequest = send
  const original = window.addEventListener.bind(window)
  vi.spyOn(window, 'addEventListener').mockImplementation((name, listener, options) => {
    if (name === 'beforeunload') listeners.push(listener as EventListener)
    original(name, listener, options)
  })
  new Function('return ' + FILE_WORKSPACE_CLIENT_BINDING)()(ask)
  return document.querySelector<HTMLElement>('[data-file-manager]')!
}

afterEach(() => {
  for (const listener of listeners.splice(0)) window.removeEventListener('beforeunload', listener)
  vi.restoreAllMocks()
  delete (window as Window & { xpanelSessionRequest?: unknown }).xpanelSessionRequest
  document.body.replaceChildren()
})

describe('file workspace presentation contract', () => {
  it('preserves theme row, action and technical markup while filling real file facts safely', async () => {
    const request = vi.fn(async (_method: string, _path: string, body: Record<string, unknown>) => {
      expect(body).toEqual({ op: 'list', path: '' })
      return { entries: [{ name: '<note>.txt', path: '<note>.txt', kind: 'file', sizeBytes: 2048, mode: 0o640, mtime: timestamp }] }
    })
    const root = mount('browse', request, templates.replace('data-xp-slot="name"></bdi>', 'data-xp-slot="name"></bdi><bdi dir="ltr" data-xp-slot="path"></bdi>'))
    await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-status]')!.dataset.state).toBe('read'))
    const result = root.querySelector<HTMLElement>('tbody tr')!
    expect(result.className).toBe('theme-row')
    expect(result.dataset.fileKind).toBe('file')
    expect(result.querySelector('[data-xp-slot="name"]')!.textContent).toBe('<note>.txt')
    expect(result.querySelector('[data-xp-slot="path"]')!.textContent).toBe('<note>.txt')
    expect(result.querySelector('note')).toBeNull()
    expect(result.querySelector('[data-xp-slot="size"]')!.textContent).toBe('\u20662.00\u00a0KiB\u2069')
    expect(result.querySelector('time')!.dateTime).toBe(timestamp)
    expect(result.querySelectorAll('.theme-action')).toHaveLength(4)
    expect(result.querySelector('[class^="xp-"]')).toBeNull()
    expect(request).toHaveBeenCalledTimes(1)
  })

  it('offers an entry its own mode, not the page default, and shows its path on its own line', async () => {
    const ask = vi.fn(async (_options: Record<string, unknown>) => null)
    const root = mount('browse', vi.fn(async () => ({ entries: [{ name: 'app', path: 'app', kind: 'directory', sizeBytes: 4096, mode: 0o750, mtime: timestamp }] })), templates, () => {
      document.querySelector('section')!.insertAdjacentHTML('beforeend', '<input id="chmod-octal-input" value="0640">')
    }, ask)
    await vi.waitFor(() => expect(root.querySelector('[data-file-workspace-action="chmod"]')).not.toBeNull())
    root.querySelectorAll<HTMLButtonElement>('[data-file-workspace-action="chmod"]')[0]!.click()
    await vi.waitFor(() => expect(ask).toHaveBeenCalled())
    expect(ask.mock.calls[0]![0]).toMatchObject({ value: '0750', code: 'app' })
  })

  it('uses the theme empty row after an observed empty read', async () => {
    const root = mount('browse', vi.fn(async () => ({ entries: [] })))
    await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-status]')!.dataset.state).toBe('read'))
    expect(root.querySelector('tbody tr')!.className).toBe('theme-empty')
    expect(root.querySelector('tbody')!.textContent).toBe('This directory is empty.')
  })

  it('hides the semantic trash table after verified restore, preserving the theme buttons', async () => {
    const item = { id: '12345678-1234-4234-8234-123456789abc', originalPath: 'note.txt', name: 'note.txt', sizeBytes: 4, deletedAt: timestamp }
    let items = [item]
    const request = vi.fn(async (_method: string, _path: string, body: Record<string, unknown>) => {
      if (body.op === 'list-trash') return { items }
      expect(body).toEqual({ op: 'restore', trashId: item.id, overwrite: false })
      items = []
      return { name: item.name, path: item.originalPath, kind: 'file', sizeBytes: 4, mode: 0o640, mtime: timestamp }
    })
    const root = mount('trash', request)
    await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-status]')!.dataset.state).toBe('read'))
    expect(root.querySelector('[data-file-workspace-action="purge"]')!.className).toBe('theme-purge')
    root.querySelector<HTMLButtonElement>('.theme-restore')!.click()
    await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-status]')!.dataset.state).toBe('saved'))
    expect(root.querySelector<HTMLElement>('[data-file-table-wrap]')!.hidden).toBe(true)
    expect(root.querySelector<HTMLElement>('[data-trash-empty]')!.hidden).toBe(false)
  })

  it.each(['', templates.replace('data-xp-slot="modified"', 'data-missing="modified"'), templates.replace('<time data-xp-slot="modified"></time>', '<span data-xp-slot="modified"></span>'), templates.replace('type="button" class="theme-action"', 'type="submit" class="theme-action"'), templates.replace('data-xp-slot="select"', 'data-missing="select"'), templates.replace('data-xp-slot="owner"', 'data-missing="owner"'), templates.replace('colspan="7"','colspan="6"'), templates.replace('data-xp-slot="dismiss"','data-missing="dismiss"'), templates.replace('role="progressbar" hidden','role="progressbar" aria-valuenow="0" hidden')])('fails closed before network effects when required templates are missing or malformed', markup => {
    const request = vi.fn(async () => ({ entries: [] }))
    const root = mount('browse', request, markup)
    expect(request).not.toHaveBeenCalled()
    expect(root.querySelector<HTMLElement>('[data-file-status]')!.dataset.state).toBe('unavailable')
    expect(root.querySelector<HTMLButtonElement>('button')!.disabled).toBe(true)
  })
})


describe('observed file selection and upload states', () => {
  const entry = (name = 'alpha.txt') => ({ name, path: name, kind: 'file', sizeBytes: 2, mode: 0o640, mtime: timestamp })
  const settled = async (root: HTMLElement) => { await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-status]')!.dataset.state).toBe('read')) }
  const select = (root: HTMLElement, index = 0) => { const input = root.querySelectorAll<HTMLInputElement>('tbody [data-xp-slot="select"]')[index]!; input.checked = true; input.dispatchEvent(new Event('change', { bubbles: true })) }

  it('selects, filters and clears observed metadata without reading a file or enabling unavailable actions', async () => {
    const request = vi.fn(async () => ({ entries: [entry(), entry('beta.txt')] }))
    const root = mount('browse', request); await settled(root)
    expect(root.querySelectorAll('tbody tr')[0]!.children).toHaveLength(7)
    expect(root.querySelector('[data-capability-unavailable]')!.hasAttribute('disabled')).toBe(true)
    select(root)
    expect(root.querySelector('[data-file-detail="path"]')!.textContent).toBe('/home/alice/alpha.txt')
    expect(root.querySelector('[data-file-detail="owner"]')!.textContent).toBe('Unavailable')
    expect(root.querySelector('[data-file-selection-count]')!.textContent).toBe('1')
    const filter = root.querySelector<HTMLInputElement>('[data-file-filter]')!
    filter.value = 'missing'; filter.dispatchEvent(new Event('input', { bubbles: true }))
    expect(root.querySelector('[data-file-selection-count]')!.textContent).toBe('0')
    expect(root.querySelector<HTMLElement>('[data-file-filter-empty]')!.hidden).toBe(false)
    expect(request).toHaveBeenCalledTimes(1)
  })

  it('clears selection on an actual refreshed listing even when the path remains present', async () => {
    const request = vi.fn(async () => ({ entries: [entry()] }))
    const root = mount('browse', request); await settled(root); select(root)
    root.querySelector<HTMLButtonElement>('[data-action="refresh-files"]')!.click()
    await vi.waitFor(() => expect(request).toHaveBeenCalledTimes(2))
    await vi.waitFor(() => expect(root.querySelector('[data-file-selection-count]')!.textContent).toBe('0'))
  })

  it('opens the editor only after an actual read and keeps a dirty buffer through close/reopen', async () => {
    const request = vi.fn(async (_m: string, _p: string, body: Record<string, unknown>) => body.op === 'list' ? { entries: [entry()] } : { path: 'alpha.txt', content: 'AB', sizeBytes: 2, mtime: timestamp })
    const root = mount('browse', request); await settled(root); select(root)
    expect(request).toHaveBeenCalledTimes(1)
    expect(root.querySelector<HTMLElement>('[data-file-editor-panel]')!.hidden).toBe(true)
    root.querySelector<HTMLButtonElement>('[data-file-detail-primary]')!.click()
    await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-editor-panel]')!.hidden).toBe(false))
    const editor = root.querySelector<HTMLTextAreaElement>('#jailed-code-editor')!
    editor.value = 'draft'; editor.dispatchEvent(new Event('input', { bubbles: true }))
    root.querySelector<HTMLButtonElement>('[data-file-editor-close]')!.click()
    expect(root.querySelector<HTMLElement>('[data-file-editor-panel]')!.hidden).toBe(true)
    root.querySelector<HTMLButtonElement>('[data-file-editor-show]')!.click()
    expect(editor.value).toBe('draft')
    expect(request).toHaveBeenCalledTimes(2)
  })

  it('keeps two trash revisions with the same path separate without displaying opaque identities', async () => {
    const items = ['12345678-1234-4234-8234-123456789abc', '12345678-1234-4234-8234-123456789abd'].map(id => ({ id, originalPath: 'same.txt', name: 'same.txt', sizeBytes: 2, deletedAt: timestamp }))
    const request = vi.fn(async () => ({ items }))
    const root = mount('trash', request); await settled(root); select(root, 0); expect(root.querySelector('[data-file-detail="mode"]')!.textContent).toBe('Not recorded'); select(root, 1)
    expect(root.querySelector('[data-file-selection-count]')!.textContent).toBe('2')
    expect(root.textContent).not.toContain(items[0]!.id)
    expect(root.querySelector('[data-file-detail="mode"]')!.textContent).toBe('Unavailable')
    expect(request).toHaveBeenCalledTimes(1)
  })

  it('reports actual upload read/send/readback completion with indeterminate progress only', async () => {
    let finishRead!: (buffer: ArrayBuffer) => void
    const file = { name: 'alpha.txt', size: 2, arrayBuffer: () => new Promise<ArrayBuffer>(resolve => { finishRead = resolve }) }
    const request = vi.fn(async (_m: string, _p: string, body: Record<string, unknown>) => {
      if (body.op === 'list') return { entries: [] }
      if (body.op === 'put-bytes') return entry()
      if (body.op === 'get-bytes') return { path: 'alpha.txt', contentBase64: 'QUI=', sizeBytes: 2, mtime: timestamp }
      throw new Error('unexpected operation')
    })
    const root = mount('browse', request); await settled(root)
    const picker = root.querySelector<HTMLInputElement>('[data-file-upload]')!
    root.querySelector<HTMLButtonElement>('[data-action="upload-file"]')!.click()
    Object.defineProperty(picker, 'files', { configurable: true, value: [file] }); picker.dispatchEvent(new Event('change', { bubbles: true }))
    expect(root.querySelector('[data-file-uploads]')!.textContent).toContain('Reading upload')
    expect(request).toHaveBeenCalledTimes(1)
    finishRead(new Uint8Array([65, 66]).buffer)
    await vi.waitFor(() => expect(root.querySelector('[data-file-uploads]')!.textContent).toContain('Upload confirmed'))
    expect(root.querySelector('[data-file-uploads] [role="progressbar"]')!.hasAttribute('aria-valuenow')).toBe(false)
    expect(request.mock.calls.map(call => call[2].op)).toEqual(['list', 'put-bytes', 'get-bytes', 'list'])
    const dismiss = root.querySelector<HTMLButtonElement>('[data-file-uploads] [data-xp-slot="dismiss"]')!
    expect(dismiss.disabled).toBe(false); dismiss.click()
    expect(root.querySelector('[data-file-upload-count]')!.textContent).toBe('0')
    expect(request).toHaveBeenCalledTimes(4)
  })

  it('retains uncertainty after a dispatched upload fails and never retries it', async () => {
    const request = vi.fn(async (_m: string, _p: string, body: Record<string, unknown>) => {
      if (body.op === 'list') return { entries: [] }
      throw new Error('connection lost')
    })
    const root = mount('browse', request); await settled(root)
    const picker = root.querySelector<HTMLInputElement>('[data-file-upload]')!
    const start = () => { root.querySelector<HTMLButtonElement>('[data-action="upload-file"]')!.click(); Object.defineProperty(picker, 'files', { configurable: true, value: [{ name: 'alpha.txt', size: 2, arrayBuffer: async () => new Uint8Array([65, 66]).buffer }] }); picker.dispatchEvent(new Event('change', { bubbles: true })) }
    start()
    await vi.waitFor(() => expect(root.querySelector('[data-file-uploads]')!.textContent).toContain('Upload outcome uncertain'))
    start()
    expect(request.mock.calls.filter(call => call[2].op === 'put-bytes')).toHaveLength(1)
    expect(root.dataset.fileUncertain).toBe('true')
  })

  it('keeps a late file read hidden after the workspace identity changes', async () => {
    let finish!: (value: unknown) => void
    const request = vi.fn(async (_m: string, _p: string, body: Record<string, unknown>) => {
      if (body.op === 'list') return { entries: [entry()] }
      return new Promise(resolve => { finish = resolve })
    })
    const root = mount('browse', request); await settled(root)
    root.querySelector<HTMLButtonElement>('[data-file-workspace-action="open"]')!.click()
    await vi.waitFor(() => expect(request.mock.calls.some(call => call[2].op === 'read')).toBe(true))
    expect(typeof finish).toBe('function')
    root.dataset.accountUsername = 'bob'
    finish({ path: 'alpha.txt', content: 'AB', sizeBytes: 2, mtime: timestamp })
    await vi.waitFor(() => expect(root.dataset.fileLoading).toBe('false'))
    expect(root.querySelector<HTMLElement>('[data-file-editor-panel]')!.hidden).toBe(true)
    expect(root.querySelector('[data-file-detail="name"]')!.textContent).toBe('No file selected')
    expect(request.mock.calls.every(call => call[1] === '/api/accounts/alice/files')).toBe(true)
    expect(request).toHaveBeenCalledTimes(2)
  })
})


it.each(['headers', 'details', 'foreign-detail'] as const)('fails closed before every POST read for malformed presentation %s', fault => {
  const request = vi.fn(async () => ({ entries: [] }))
  const root = mount('browse', request, templates, () => {
    if (fault === 'headers') document.querySelector('[data-file-manager-table] th')!.remove()
    if (fault === 'details') document.querySelector('[data-file-detail="owner"]')!.remove()
    if (fault === 'foreign-detail') {
      const field = document.querySelector('[data-file-detail="owner"]')!
      const foreign = document.createElement('div'); foreign.setAttribute('data-file-manager', 'browse'); field.replaceWith(foreign); foreign.append(field)
    }
  })
  expect(request).not.toHaveBeenCalled()
  expect(root.querySelector<HTMLElement>('[data-file-status]')!.dataset.state).toBe('unavailable')
})

describe('v2 Explorer view modes, context menu, inline rename, drag-drop, multi-upload and IDE editor', () => {
  const mountFullV2 = async (send: (method: string, path: string, body: Record<string, unknown>) => Promise<unknown>) => {
    const { renderV2FilesPage } = await import('./themes/v2/pages/xpanel/files/index.ts')
    const { v2Messages } = await import('./themes/v2/messages.ts')
    const account = {
      id: 'acc-1', username: 'alice', uid: 20014, gid: 20014, home: '/home/alice',
      primaryDomain: 'alice.test', planId: 'plan-1', ownerId: null, status: 'active' as const,
      suspendReason: null, contactEmail: 'alice@example.test', ipv4: '192.0.2.10', shell: 'none' as const,
      createdAt: '2026-10-29T00:00:00.000Z',
    }
    document.body.innerHTML = renderV2FilesPage(v2Messages.translator('en'), { surface: { account, files: [] }, canManage: true })
    ;(window as Window & { xpanelSessionRequest?: unknown }).xpanelSessionRequest = send
    const ask = vi.fn(async (): Promise<string | boolean> => true)
    new Function('return ' + FILE_WORKSPACE_CLIENT_BINDING)()(ask)
    const root = document.querySelector<HTMLElement>('[data-file-manager="browse"]')!
    await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-status]')!.dataset.state).toBe('read'))
    return { root, ask }
  }

  it('switches between List and Icons Grid views, sorts folders first, and supports double-click + inline F2 rename', async () => {
    const entries = [
      { name: 'notes.txt', path: 'notes.txt', kind: 'file', sizeBytes: 12, mode: 0o640, mtime: timestamp },
      { name: 'public_html', path: 'public_html', kind: 'directory', sizeBytes: 0, mode: 0o750, mtime: timestamp },
      { name: 'wp-config.php', path: 'wp-config.php', kind: 'file', sizeBytes: 42, mode: 0o640, mtime: timestamp },
    ]
    let current = [...entries]
    const request = vi.fn(async (_m: string, _p: string, body: Record<string, unknown>) => {
      if (body.op === 'list') return { entries: current.filter(e => e.path.split('/').slice(0, -1).join('/') === body.path) }
      if (body.op === 'read') return { path: body.path, content: '<?php\necho 1;\n', sizeBytes: 14, mtime: timestamp }
      if (body.op === 'move') {
        const src = current.find(e => e.path === body.path)!
        current = current.filter(e => e.path !== body.path)
        current.push({ ...src, name: String(body.destination).split('/').at(-1)!, path: String(body.destination) })
        return current.find(e => e.path === body.destination)!
      }
      throw new Error('unexpected op ' + String(body.op))
    })
    const { root } = await mountFullV2(request)
    expect([...root.querySelectorAll<HTMLElement>('[data-file-manager-table] tbody tr')].map(r => r.dataset.filePath)).toEqual(['notes.txt', 'public_html', 'wp-config.php'])
    root.querySelector<HTMLButtonElement>('[data-file-sort="name"]')!.click()
    expect([...root.querySelectorAll<HTMLElement>('[data-file-manager-table] tbody tr')].map(r => r.dataset.filePath)).toEqual(['public_html', 'notes.txt', 'wp-config.php'])

    root.querySelector<HTMLButtonElement>('[data-file-view-mode="grid"]')!.click()
    expect(root.querySelector<HTMLElement>('[data-file-table-wrap]')!.hidden).toBe(true)
    expect(root.querySelector<HTMLElement>('[data-file-grid]')!.hidden).toBe(false)
    expect(root.querySelectorAll('[data-file-grid-key]')).toHaveLength(3)

    const gridCard = root.querySelector<HTMLElement>('[data-file-grid-key="notes.txt"]')!
    gridCard.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    root.dispatchEvent(new KeyboardEvent('keydown', { key: 'F2', bubbles: true }))
    const renameInput = root.querySelector<HTMLInputElement>('.v2-file-rename-input')!
    expect(renameInput.value).toBe('notes.txt')
    renameInput.value = 'readme.md'
    renameInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-status]')!.dataset.state).toBe('saved'))
    expect(current.some(e => e.path === 'readme.md')).toBe(true)

    root.querySelector<HTMLButtonElement>('[data-file-view-mode="list"]')!.click()
    root.querySelector<HTMLElement>('tr[data-file-path="wp-config.php"]')!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))
    await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-editor-panel]')!.hidden).toBe(false))
    expect(root.querySelector('[data-editor-lang]')!.textContent).toBe('PHP')
    expect(root.querySelector('[data-editor-gutter]')!.textContent).toContain('2')

    root.querySelector<HTMLButtonElement>('[data-editor-find-toggle]')!.click()
    const findQuery = root.querySelector<HTMLInputElement>('[data-editor-find-query]')!
    const replaceInput = root.querySelector<HTMLInputElement>('[data-editor-replace-value]')!
    findQuery.value = 'echo'; findQuery.dispatchEvent(new Event('input', { bubbles: true }))
    expect(root.querySelector('[data-editor-find-count]')!.textContent).toBe('1 / 1')
    replaceInput.value = 'print'
    root.querySelector<HTMLButtonElement>('[data-editor-replace-all]')!.click()
    expect(root.querySelector<HTMLTextAreaElement>('#jailed-code-editor')!.value).toContain('print 1;')
  })

  it('opens body-level Context Menu on right-click and uploads multiple dropped files sequentially', async () => {
    const uploaded: string[] = []
    const filesMap = new Map<string, Uint8Array>()
    const entries: Array<Record<string, unknown>> = [
      { name: 'docs', path: 'docs', kind: 'directory', sizeBytes: 0, mode: 0o750, mtime: timestamp },
      { name: 'index.php', path: 'index.php', kind: 'file', sizeBytes: 5, mode: 0o640, mtime: timestamp },
    ]
    const request = vi.fn(async (_m: string, _p: string, body: Record<string, unknown>) => {
      if (body.op === 'list') return { entries: entries.filter(e => String(e.path).split('/').slice(0, -1).join('/') === body.path) }
      if (body.op === 'put-bytes') {
        const bytes = Uint8Array.from(atob(String(body.contentBase64)), c => c.charCodeAt(0))
        filesMap.set(String(body.path), bytes)
        uploaded.push(String(body.path))
        const row = { name: String(body.path).split('/').at(-1)!, path: body.path, kind: 'file', sizeBytes: bytes.length, mode: 0o640, mtime: timestamp }
        entries.push(row)
        return row
      }
      if (body.op === 'get-bytes') {
        const bytes = filesMap.get(String(body.path))!
        let bin = ''
        for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]!)
        return { path: body.path, contentBase64: btoa(bin), sizeBytes: bytes.length, mtime: timestamp }
      }
      throw new Error('unexpected op')
    })
    const { root } = await mountFullV2(request)
    const row = root.querySelector<HTMLElement>('tr[data-file-path="index.php"]')!
    row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 120, clientY: 160 }))
    const menu = document.body.querySelector<HTMLElement>('[data-file-context-menu]')!
    expect(menu.hidden).toBe(false)
    expect(menu.closest('main')).toBeNull()
    expect(menu.textContent).toContain('Rename')
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    expect(menu.hidden).toBe(true)

    const f1 = { name: 'one.txt', size: 1, arrayBuffer: async () => new Uint8Array([65]).buffer }
    const f2 = { name: 'two.txt', size: 1, arrayBuffer: async () => new Uint8Array([66]).buffer }
    root.dispatchEvent(new CustomEvent('xpanel:files-dropped', { bubbles: true, cancelable: true, detail: { files: [f1, f2] } }))
    await vi.waitFor(() => expect(uploaded).toEqual(['one.txt', 'two.txt']))
    expect(root.querySelectorAll('[data-file-uploads] li')).toHaveLength(2)
  })

  it('uploads canvas drops once without duplication, moves items via drag-drop onto folders, and supports Ctrl+G go-to-line', async () => {
    const ops: Array<Record<string, unknown>> = []
    let entries: Array<Record<string, unknown>> = [
      { name: 'docs', path: 'docs', kind: 'directory', sizeBytes: 0, mode: 0o750, mtime: timestamp },
      { name: 'app.ts', path: 'app.ts', kind: 'file', sizeBytes: 18, mode: 0o640, mtime: timestamp },
    ]
    const request = vi.fn(async (_m: string, _p: string, body: Record<string, unknown>) => {
      ops.push(body)
      if (body.op === 'list') return { entries: entries.filter(e => String(e.path).split('/').slice(0, -1).join('/') === body.path) }
      if (body.op === 'put-bytes') {
        const row = { name: String(body.path).split('/').at(-1)!, path: body.path, kind: 'file', sizeBytes: 2, mode: 0o640, mtime: timestamp }
        entries.push(row)
        return row
      }
      if (body.op === 'get-bytes') return { path: body.path, contentBase64: btoa('ok'), sizeBytes: 2, mtime: timestamp }
      if (body.op === 'move') {
        const src = entries.find(e => e.path === body.path)!
        entries = entries.filter(e => e.path !== body.path)
        entries.push({ ...src, name: String(body.destination).split('/').at(-1)!, path: String(body.destination) })
        return entries.find(e => e.path === body.destination)!
      }
      if (body.op === 'read') return { path: body.path, content: 'line1\nline2\nline3\n', sizeBytes: 18, mtime: timestamp }
      throw new Error('unexpected op ' + String(body.op))
    })
    const { root, ask } = await mountFullV2(request)
    const canvas = root.querySelector<HTMLElement>('.v2-file-canvas')!
    const dropped = { name: 'solo.txt', size: 2, arrayBuffer: async () => new Uint8Array([111, 107]).buffer }
    const dropEvt = new Event('drop', { bubbles: true, cancelable: true }) as Event & { dataTransfer: unknown }
    Object.defineProperty(dropEvt, 'dataTransfer', { value: { files: [dropped], types: ['Files'] } })
    canvas.dispatchEvent(dropEvt)
    await vi.waitFor(() => expect(ops.filter(o => o.op === 'put-bytes')).toHaveLength(1))

    const fileRow = root.querySelector<HTMLElement>('tr[data-file-path="app.ts"]')!
    const dirRow = root.querySelector<HTMLElement>('tr[data-file-path="docs"]')!
    const ds = new Event('dragstart', { bubbles: true, cancelable: true })
    Object.defineProperty(ds, 'dataTransfer', { value: { effectAllowed: '', setData: vi.fn() } })
    fileRow.dispatchEvent(ds)
    expect(fileRow.hasAttribute('data-dragging')).toBe(true)
    const dr = new Event('drop', { bubbles: true, cancelable: true })
    Object.defineProperty(dr, 'dataTransfer', { value: { files: [], types: [] } })
    dirRow.dispatchEvent(dr)
    await vi.waitFor(() => expect(ops.some(o => o.op === 'move' && o.path === 'app.ts' && o.destination === 'docs/app.ts')).toBe(true))
    fileRow.dispatchEvent(new Event('dragend', { bubbles: true }))

    await root.dispatchEvent(new MouseEvent('click'))
    entries.push({ name: 'sample.txt', path: 'sample.txt', kind: 'file', sizeBytes: 18, mode: 0o640, mtime: timestamp })
    root.querySelector<HTMLButtonElement>('[data-action="refresh-files"]')!.click()
    await vi.waitFor(() => expect(root.querySelector('tr[data-file-path="sample.txt"]')).not.toBeNull())
    root.querySelector<HTMLElement>('tr[data-file-path="sample.txt"]')!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))
    await vi.waitFor(() => expect(root.querySelector<HTMLElement>('[data-file-editor-panel]')!.hidden).toBe(false))
    ask.mockResolvedValueOnce('2')
    const ed = root.querySelector<HTMLTextAreaElement>('#jailed-code-editor')!
    ed.dispatchEvent(new KeyboardEvent('keydown', { key: 'g', ctrlKey: true, bubbles: true, cancelable: true }))
    await vi.waitFor(() => expect(root.querySelector('[data-editor-cursor]')!.textContent).toContain('Ln 2,'))
  })
})
