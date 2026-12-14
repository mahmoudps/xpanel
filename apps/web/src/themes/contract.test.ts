import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { navigation, registeredDocumentAliases } from '@xpanel/catalog'
import { renderWebApp } from '../app.ts'
import { checkConformance, controllerContractsForRoute, loginContract, matchesHook, parseMarkup, registeredThemeDocuments, REVERSE_PROXY_CONTROLLER, routeContracts } from './contract.ts'
import { renderAccountReverseProxyWorkspace } from '../board-port/account-reverse-proxy-workspace.ts'

describe('parseMarkup', () => {
  it('records nesting, attributes and template ancestry', () => {
    const nodes = parseMarkup('<main id="m"><template data-xp-template="row"><li data-xp-slot="name"><b>x</b></li></template><p data-a=\'1\' data-b=2 hidden></p></main>')
    expect(nodes.map(node => node.tag)).toEqual(['main', 'template', 'li', 'b', 'p'])
    expect(nodes[2]).toMatchObject({ parent: 1, template: 1 })
    expect(nodes[3]).toMatchObject({ parent: 2, template: 1 })
    expect(nodes[4]).toMatchObject({ parent: 0, template: -1 })
    expect([...nodes[4]!.attrs]).toEqual([['data-a', '1'], ['data-b', '2'], ['hidden', '']])
  })

  it('skips script, style and comment contents, keeps void elements flat and decodes values', () => {
    const nodes = parseMarkup('<!-- <i data-x> --><script>const s = "<div data-fake>"</script><style>[data-y]{}</style><input data-v="a&amp;b"><span></span>')
    expect(nodes.map(node => node.tag)).toEqual(['script', 'style', 'input', 'span'])
    expect(nodes[3]!.parent).toBe(-1)
    expect(nodes[2]!.attrs.get('data-v')).toBe('a&b')
  })
})

describe('matchesHook', () => {
  const [node] = parseMarkup('<button id="go" data-action="logout" data-ready>')
  it('matches names, exact values and ids', () => {
    expect(matchesHook(node!, '[data-ready]')).toBe(true)
    expect(matchesHook(node!, '[data-action="logout"]')).toBe(true)
    expect(matchesHook(node!, '[data-action="open-cmdk"]')).toBe(false)
    expect(matchesHook(node!, '#go')).toBe(true)
    const [field] = parseMarkup('<input name="password" role="textbox">')
    expect(matchesHook(field!, '[name="password"]')).toBe(true)
    expect(matchesHook(field!, '[role="textbox"]')).toBe(true)
  })
  it('rejects selectors outside the hook grammar', () => {
    expect(() => matchesHook(node!, '[data-a] [data-b]' as '[data-a]')).toThrow(/Unsupported/)
  })
})

describe('checkConformance', () => {
  const requirement = {
    hooks: ['[data-list]', '#main-content'] as const,
    templates: [{ name: 'log-entry', slots: ['time', 'message', 'details'], actions: ['expand'], templates: [{ name: 'log-fact', slots: ['label', 'value'], actions: [] }] }],
  }
  const entry = (inner: string) => `<template data-xp-template="log-entry"><li><time data-xp-slot="time"></time><p data-xp-slot="message"></p><button data-xp-action="expand"></button><dl data-xp-slot="details"></dl>${inner}</li></template>`

  it('passes a complete document', () => {
    const html = `<main id="main-content"><ul data-list></ul>${entry('<template data-xp-template="log-fact"><dt data-xp-slot="label"></dt><dd data-xp-slot="value"></dd></template>')}</main>`
    expect(checkConformance(html, requirement)).toEqual([])
  })

  it('names each missing hook, template, slot and action', () => {
    const html = `<main><template data-xp-template="x"><i data-list></i></template><template data-xp-template="log-entry"><li><time data-xp-slot="time"></time></li></template></main>`
    expect(checkConformance(html, requirement)).toEqual([
      { kind: 'hook', name: '[data-list]' },
      { kind: 'hook', name: '#main-content' },
      { kind: 'slot', name: 'message', template: 'log-entry' },
      { kind: 'slot', name: 'details', template: 'log-entry' },
      { kind: 'action', name: 'expand', template: 'log-entry' },
      { kind: 'template', name: 'log-fact', template: 'log-entry' },
    ])
  })

  it('requires HTML controls and HTML templates while accepting controls in SVG foreignObject', () => {
    const control = { hooks: [], elements: [{ hook: '[data-control]' as const, tag: 'button' }] }
    expect(checkConformance('<svg><button data-control></button></svg>', control)).toEqual([{ kind: 'element', name: '[data-control]' }])
    expect(checkConformance('<svg><foreignObject><button data-control></button></foreignObject></svg>', control)).toEqual([])
    expect(checkConformance('<svg><template data-xp-template="row"><path data-xp-slot="label" /></template></svg>', { hooks: [], templates: [{ name: 'row', slots: ['label'], actions: [] }] })).toEqual([{ kind: 'template', name: 'row' }])
  })

  it('requires a nested template inside its parent and checks every copy', () => {
    const fact = '<template data-xp-template="log-fact"><dt data-xp-slot="label"></dt><dd data-xp-slot="value"></dd></template>'
    const outside = `<main id="main-content" data-list>${entry('')}${fact}</main>`
    expect(checkConformance(outside, requirement)).toEqual([{ kind: 'template', name: 'log-fact', template: 'log-entry' }])
    const brokenCopy = `<main id="main-content" data-list>${entry(fact)}${entry('<template data-xp-template="log-fact"><dt data-xp-slot="label"></dt></template>')}</main>`
    expect(checkConformance(brokenCopy, requirement)).toEqual([{ kind: 'slot', name: 'value', template: 'log-fact' }])
  })
})

describe('route registry', () => {
  it('has one entry per registered page and no stale entries', () => {
    const canonical = navigation.flatMap(surface => surface.sections.flatMap(section => section.pages.map(page => page.route)))
    const routes = [...canonical, ...registeredDocumentAliases.map(alias => alias.route)]
    expect(canonical).toHaveLength(200)
    expect(routes).toHaveLength(218)
    expect(routeContracts().map(contract => contract.route)).toEqual(routes)
    expect(registeredThemeDocuments().map(doc => doc.route)).toEqual(routes)
  })
})

describe('required controller contracts', () => {
  const proxy = () => renderAccountReverseProxyWorkspace({
    lang: 'en', accountId: '11111111-1111-4111-8111-111111111111', home: '/home/contractuser', canManage: true,
  })
  const required = { hooks: [], controllers: controllerContractsForRoute('/domains/reverse-proxy') }
  const keys = ['status', 'rows', 'application', 'refresh', 'mode', 'upstream', 'upstream-field', 'error', 'save', 'cancel', 'selected', 'current', 'root', 'options', 'websocket', 'host', 'header-rows', 'add-header', 'headers-error']

  it('covers every control selected by the reverse proxy controller, including concatenated selectors', () => {
    const source = readFileSync(new URL('../account-reverse-proxy-client.ts', import.meta.url), 'utf8')
    const selected = [...source.matchAll(/\bfind(?:<[^>]+>)?\('([^']+)'\)/g)].map(match => `[data-rp-${match[1]}]`)
    expect(new Set(selected)).toEqual(new Set(REVERSE_PROXY_CONTROLLER.hooks))
    expect(selected).toHaveLength(19)
    expect(checkConformance(proxy(), required)).toEqual([])
  })

  it.each(keys)('detects a missing required %s control even when regeneration could omit it', key => {
    const missing = proxy().replace(new RegExp(`\\bdata-rp-${key}(?=[\\s=>])`), 'data-omitted-control')
    expect(checkConformance(missing, required).some(issue => issue.name === `[data-rp-${key}]`)).toBe(true)
  })

  it('requires a control inside the controller root rather than accepting an unrelated global hook', () => {
    const html = proxy().replace('data-rp-save', 'data-omitted-save') + '<button type="button" data-rp-save></button>'
    expect(checkConformance(html, required)).toContainEqual({ kind: 'hook', name: '[data-rp-save]', controller: 'account-reverse-proxy' })
  })

  it('checks semantic control types instead of accepting a same-named non-control', () => {
    const html = proxy().replace(/<select(?=[^>]*data-rp-mode)[^>]*>[\s\S]*?<\/select>/, '<span data-rp-mode></span>')
    expect(checkConformance(html, required)).toContainEqual({ kind: 'element', name: '[data-rp-mode]', controller: 'account-reverse-proxy' })
  })
})

describe('sign-in document contract', () => {
  it.each(['xpanel', 'xwhm', 'xmail'] as const)('sign-in %s', audience => {
    expect(checkConformance(renderWebApp({ uiTheme: 'v2', surface: 'login', locale: 'ar', login: { audience } }), loginContract(audience))).toEqual([])
  })

  it.each(['xpanel', 'xwhm', 'xmail'] as const)('development disabled sign-in %s preserves the intentional absence of factor controls', audience => {
    const html = renderWebApp({ uiTheme: 'v2', surface: 'login', locale: 'en', mfaRuntimeMode: 'disabled', login: { audience } })
    expect(parseMarkup(html).some(node => node.attrs.has('data-auth-mfa-fields'))).toBe(false)
    expect(checkConformance(html, loginContract(audience))).toEqual([])
  })

  it('detects a missing named sign-in field independently of data hooks', () => {
    const html = renderWebApp({ uiTheme: 'v2', surface: 'login', locale: 'en', login: { audience: 'xwhm' } }).replace('name="password"', 'name="omittedPassword"')
    expect(checkConformance(html, loginContract('xwhm'))).toContainEqual({ kind: 'hook', name: '[name="password"]' })
  })
})

describe('contract boundary', () => {
  const modules = ['contract.ts', 'markup.ts', 'controller-conformance.ts']
  it.each(modules)('%s imports only peer core-contract modules', file => {
    const source = readFileSync(new URL(file, import.meta.url), 'utf8')
    const specifiers = [...source.matchAll(/\bfrom\s+'([^']+)'/g)].map(match => match[1]!)
    expect(specifiers.filter(specifier => specifier.startsWith('./') && !modules.includes(specifier.slice(2)))).toEqual([])
  })
})
