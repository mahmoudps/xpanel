// Writes the request fields and the reply fields of the published API operations from the calls the
// interface makes itself, read with the TypeScript checker: what each call sends, and the type it
// declares for the reply. `check` fails when a file no longer matches the code.
import { readFileSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { API, SymbolFlags, TypeFlags } from 'typescript/sync'
import { isCallExpression, isConditionalExpression, isIdentifier, isNoSubstitutionTemplateLiteral, isStringLiteral, isTemplateExpression, isVariableDeclaration } from 'typescript/ast/is'

const UI = resolve(fileURLToPath(import.meta.url), '../..')
const ROOT = resolve(UI, '../..')
const CONTRACT = resolve(ROOT, 'rust/crates/xpanel-contract/src')
const METHODS = { apiGet: 'GET', apiPost: 'POST', apiPut: 'PUT', apiPatch: 'PATCH', apiDelete: 'DELETE' }
const DEPTH = 4

const api = new API({ cwd: UI })
const project = api.createSnapshot({ openProjects: [resolve(UI, 'tsconfig.json')] }).getProjects()[0]
const { program, checker } = project

const union = type => (type.flags & TypeFlags.Union ? type.getTypes() : [type])

/** The JSON Schema of a type as far as the interface states it; `{}` where it does not. A `reply` names
 *  the fields every nested object must have too, since the interface reads them without a check. */
function schema(type, depth = 0, reply = false) {
  const parts = union(type).filter(t => !(t.flags & (TypeFlags.Undefined | TypeFlags.Void)))
  const values = parts.filter(t => !(t.flags & TypeFlags.Null))
  const nullable = values.length < parts.length
  const typed = (name, rest = {}) => ({ type: nullable ? [name, 'null'] : name, ...rest })
  if (!values.length) return nullable ? { type: 'null' } : {}
  const every = flag => values.every(t => t.flags & flag)
  if (every(TypeFlags.BooleanLike)) return typed('boolean')
  if (every(TypeFlags.NumberLike)) return typed('number')
  if (every(TypeFlags.StringLiteral)) {
    return typed('string', nullable ? {} : { examples: [...new Set(values.map(t => t.value))].sort() })
  }
  if (every(TypeFlags.StringLike)) return typed('string')
  if (values.length > 1) return {}
  const [only] = values
  if (checker.isArrayType(only) || checker.isTupleType(only)) {
    const item = checker.isArrayType(only) ? checker.getTypeArguments(only)[0] : undefined
    return typed('array', item && depth < DEPTH ? { items: schema(item, depth + 1, reply) } : {})
  }
  if (!(only.flags & TypeFlags.Object)) return {}
  return typed('object', depth < DEPTH ? (fields([only], depth + 1, reply) ?? {}) : {})
}

/** The fields of every body sent to one operation, and the ones each of them has; null when a body
 *  is built under names the checker cannot see. */
function fields(types, depth = 0, reply = false) {
  if (!types.length || types.some(type => checker.getIndexInfosOfType(type).length)) return null
  const seen = new Map()
  for (const type of types) {
    for (const property of checker.getPropertiesOfType(type)) {
      const of = checker.getTypeOfSymbol(property)
      const entry = seen.get(property.name) ?? { in: 0, schemas: new Map() }
      if (!(property.flags & SymbolFlags.Optional) && !union(of).some(t => t.flags & TypeFlags.Undefined)) entry.in++
      const described = schema(of, depth, reply)
      entry.schemas.set(JSON.stringify(described), described)
      seen.set(property.name, entry)
    }
  }
  const names = [...seen.keys()].sort()
  const always = names.filter(name => seen.get(name).in === types.length)
  return {
    properties: Object.fromEntries(names.map(name => {
      const all = [...seen.get(name).schemas.values()]
      return [name, all.length === 1 ? all[0] : { anyOf: all }]
    })),
    ...(depth ? reply && always.length && { required: always } : { always }),
  }
}

/** The paths a call can name: a value that is not known stands as `{param}`, and one that does not
 *  follow a `/` is a query string, as in `/api/web-stats${query}`. */
function pathsOf(node) {
  return candidatePaths(node).map(path => path.replace(/([^/])\{param\}.*$/, '$1'))
}

function candidatePaths(node) {
  if (isStringLiteral(node) || isNoSubstitutionTemplateLiteral(node)) return [node.text]
  const texts = type => {
    const all = type ? union(type) : []
    return all.length && all.every(t => t.flags & TypeFlags.StringLiteral) ? all.map(t => t.value) : ['{param}']
  }
  if (isConditionalExpression(node)) return [node.whenTrue, node.whenFalse].flatMap(candidatePaths)
  if (!isTemplateExpression(node)) {
    const known = texts(checker.getTypeAtLocation(node))
    // A path kept under a name is as good as one written in the call.
    const kept = isIdentifier(node) && known[0] === '{param}' ? checker.getSymbolAtLocation(node)?.valueDeclaration?.resolve(project) : undefined
    return kept && isVariableDeclaration(kept) && kept.initializer ? candidatePaths(kept.initializer) : known
  }
  return node.templateSpans.reduce(
    (paths, span) => {
      const values = candidatePaths(span.expression)
      return paths.flatMap(path => values.map(value => path + value + span.literal.text))
    },
    [node.head.text],
  )
}

const published = new Set()
const operations = []
for (const surface of ['account', 'server', 'mailbox']) {
  const { paths } = JSON.parse(readFileSync(resolve(ROOT, `packages/sdk/openapi/${surface}.json`), 'utf8'))
  for (const [path, methods] of Object.entries(paths)) {
    // `{rest}` at the end takes every segment that follows, any other name takes one.
    const route = new RegExp(`^${path.replace(/\{rest\}$/, '.+').replace(/\{[^}]*\}/g, '[^/]+')}$`)
    for (const method of Object.keys(methods)) {
      published.add(`${method.toUpperCase()} ${path.replace(/\{[^}]*\}/g, '{param}')}`)
      operations.push([method.toUpperCase(), route])
    }
  }
}

/** The reply a call declares: `T` of its `Promise<T>`; none when it states no shape. */
function replyOf(call) {
  const promise = checker.getTypeAtLocation(call)
  const [reply] = promise?.isTypeReference() ? checker.getTypeArguments(promise) : []
  const known = reply ? union(reply).filter(t => !(t.flags & (TypeFlags.Any | TypeFlags.Unknown | TypeFlags.Void | TypeFlags.Undefined | TypeFlags.Never))) : []
  return known.length ? reply : undefined
}

/** The schema of one declared reply; `{}` when it states no fields. */
function replyShape(type) {
  const parts = union(type)
  if (parts.every(part => part.flags & (TypeFlags.Object | TypeFlags.Null) && !checker.isArrayType(part) && !checker.isTupleType(part))) {
    const objects = parts.filter(part => part.flags & TypeFlags.Object)
    const known = fields(objects, 0, true)
    if (!known) return {}
    const { always, ...rest } = known
    return { type: objects.length < parts.length ? ['object', 'null'] : 'object', ...rest, ...(always.length && { required: always }) }
  }
  return schema(type, 0, true)
}

/** What the readers of one reply rely on together, as each of them declares it. A read has one answer, so a field
 *  that any reader requires is required; a change answers by what was asked, so only one that all of them require is. */
function together(a, b, change) {
  if (JSON.stringify(a) === JSON.stringify(b)) return b
  if (!Object.keys(a).length || !Object.keys(b).length) {
    // One reader states nothing: the answer to its change can lack every field the other names.
    const { required, ...rest } = { ...a, ...b }
    return change || !required ? rest : { ...rest, required }
  }
  const [left, right] = [a, b].map(described => [described.type ?? []].flat())
  const type = left.filter(name => right.includes(name))
  if (!type.length) {
    if (change) return { anyOf: [a, b].flatMap(described => described.anyOf ?? [described]) }
    throw new Error(`two pages read one field as different types: ${JSON.stringify([a, b])}`)
  }
  const names = [...new Set([a, b].flatMap(described => Object.keys(described.properties ?? {})))].sort()
  const [required, examples] = ['required', 'examples'].map(key => [...new Set([a, b].flatMap(described => described[key] ?? []))].sort())
  const always = change ? required.filter(name => a.required?.includes(name) && b.required?.includes(name)) : required
  const both = (left, right) => (left && right ? together(left, right, change) : left ?? right)
  return {
    type: type.length === 1 ? type[0] : type,
    ...(names.length && { properties: Object.fromEntries(names.map(name => [name, both(a.properties?.[name], b.properties?.[name])])) }),
    ...((a.items ?? b.items) && { items: both(a.items, b.items) }),
    ...(always.length && { required: always }),
    ...(examples.length && { examples }),
  }
}

/** The replies by the call that reads them. One path can answer each surface with its own fields, as `/api/domains`
 *  does: then every surface that reads it has a row of its own, named `account GET /api/domains`. */
const SURFACES = { xpanel: 'account', xwhm: 'server', xmail: 'mailbox' }
function surfaceRows(key, readers) {
  const surfaces = [...new Set(readers.map(reader => reader.surface).filter(Boolean))].sort()
  const read = surface => readers.filter(reader => !surface || !reader.surface || reader.surface === surface)
    .map(reader => replyShape(reader.type)).reduce((a, b) => together(a, b, !key.startsWith('GET ')))
  const own = surfaces.map(surface => [`${surface} ${key}`, read(surface)])
  const rows = new Set(own.map(([, described]) => JSON.stringify(described))).size > 1 ? own : [[key, read()]]
  return rows.filter(([, described]) => Object.keys(described).length)
}

/** A path can also answer a query with other fields, as `/api/ips?view=allocation` does, and then has a row for it. */
function replyRows([key, readers]) {
  const plain = readers.filter(reader => !reader.query)
  if (!plain.length) return surfaceRows(key, readers)
  const rows = surfaceRows(key, plain)
  const known = new Set(rows.map(([, described]) => JSON.stringify(described)))
  const queries = [...new Set(readers.map(reader => reader.query).filter(Boolean))].sort()
  return [...rows, ...queries.flatMap(query => surfaceRows(`${key}?${query}`, readers.filter(reader => reader.query === query)))
    .filter(([, described]) => !known.has(JSON.stringify(described)))]
}

/** What the pages call with their own session only and no token may: sign-in, two-factor and mailbox passwords, the
 *  handoffs, the one-time link into a WordPress, the assistants, the account trash, and the two summaries that show the sessions of who is signed in. */
const SESSION_ONLY = /^\/api\/(auth\/|handoff\/|webmail\/security|webmail\/mailing-lists\/admin|server\/account-trash$|server\/assistant|server\/ops-assistant|account\/home$|account\/wordpress\/[^/]+\/sign-in$|account\/security\/summary$|(server\/panel|account)\/developer\/call$)/
const unserved = new Set()
const served = (method, path) => {
  // A call whose last word is chosen at run time, as in `campaigns/${verb}`, is served by the operations for those words.
  const open = new RegExp(`^${method} ${path.replaceAll('{param}', '[^ ]+')}$`)
  return operations.some(([name, route]) => name === method && route.test(path)) || [...published].some(key => open.test(key))
}

const sent = new Map()
const replies = new Map()
const add = (map, key, items) => map.set(key, [...(map.get(key) ?? []), ...items])
for (const file of program.getSourceFileNames()) {
  if (!file.startsWith(resolve(UI, 'src')) || /\.test\.tsx?$/.test(file)) continue
  const surface = SURFACES[/\/surfaces\/(\w+)\//.exec(file)?.[1]]
  const visit = node => {
    if (isCallExpression(node) && isIdentifier(node.expression) && METHODS[node.expression.text]) {
      const method = METHODS[node.expression.text]
      const body = method !== 'GET' && node.arguments[1] ? checker.getTypeAtLocation(node.arguments[1]) : undefined
      const reply = replyOf(node)
      const paths = pathsOf(node.arguments[0])
      const routes = paths.map(path => path.split('?')[0]).filter(route => route.startsWith('/api/') && !SESSION_ONLY.test(route))
      // A path built from a choice names combinations nobody calls: one that is served is enough.
      if (routes.length && !routes.some(route => served(method, route))) unserved.add(`${method} ${routes.join(' or ')}`)
      for (const path of body || reply ? paths : []) {
        const [route, query = ''] = path.split('?')
        const key = `${method} ${route}`
        if (body && published.has(key)) add(sent, key, union(body).filter(t => t.flags & TypeFlags.Object))
        // A route with a view in its path answers each view with its own fields, so the call keeps its name.
        const [named] = /^[\w-]+=[\w-]+(?=&|$)/.exec(query) ?? []
        if (reply && path.startsWith('/api/')) add(replies, key, [{ surface, query: named, type: reply }])
      }
    }
    node.forEachChild(visit)
  }
  visit(program.getSourceFile(file))
}
const table = (map, describe) => [...map]
  .sort(([a], [b]) => (a < b ? -1 : 1))
  .flatMap(entry => {
    try {
      return describe(entry)
    } catch (cause) {
      throw new Error(entry[0], { cause })
    }
  })
const outputs = [
  ['request_bodies.json', table(sent, ([key, types]) => {
    const described = fields(types)
    return described ? [[key, described]] : []
  })],
  ['reply_bodies.json', table(replies, replyRows)],
]
api.close()
let stale = false
for (const [name, rows] of outputs) {
  const file = resolve(CONTRACT, name)
  const text = `{\n${rows.map(([key, value]) => `${JSON.stringify(key)}: ${JSON.stringify(value)}`).join(',\n')}\n}\n`
  if (process.argv[2] !== 'check') writeFileSync(file, text)
  else if (readFileSync(file, 'utf8') !== text) {
    console.error(`${name} is out of date: run pnpm --filter @xpanel/ui api-bodies`)
    stale = true
  }
}
if (unserved.size) {
  console.error(`No published operation serves these calls. Add them to rust/crates/xpanel-cli/src/functions.rs:\n${[...unserved].sort().join('\n')}`)
  stale = true
}
if (stale) process.exit(1)
const [[, requests], [, answers]] = outputs
console.log(`${requests.length} of ${[...published].filter(key => !key.startsWith('GET ')).length} changing operations with their fields, ${answers.length} replies the interface reads`)
