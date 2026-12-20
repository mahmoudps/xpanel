// Writes the request fields and the reply fields of the published API operations from the calls the
// interface makes itself, read with the TypeScript checker: what each call sends, and the type it
// declares for the reply. `check` fails when a file no longer matches the code.
import { readFileSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { API, SymbolFlags, TypeFlags } from 'typescript/unstable/sync'
import { isCallExpression, isIdentifier, isNoSubstitutionTemplateLiteral, isStringLiteral, isTemplateExpression } from 'typescript/unstable/ast/is'

const UI = resolve(fileURLToPath(import.meta.url), '../..')
const ROOT = resolve(UI, '../..')
const CONTRACT = resolve(ROOT, 'rust/crates/xpanel-contract/src')
const METHODS = { apiGet: 'GET', apiPost: 'POST', apiPut: 'PUT', apiPatch: 'PATCH', apiDelete: 'DELETE' }
const DEPTH = 4

const api = new API({ cwd: UI })
const project = api.updateSnapshot({ openProjects: [resolve(UI, 'tsconfig.json')] }).getProjects()[0]
const { program, checker } = project

const union = type => (type.flags & TypeFlags.Union ? type.getTypes() : [type])

/** The JSON Schema of a type as far as the interface states it; `{}` where it does not. */
function schema(type, depth = 0) {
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
    return typed('array', item && depth < DEPTH ? { items: schema(item, depth + 1) } : {})
  }
  if (!(only.flags & TypeFlags.Object)) return {}
  return typed('object', depth < DEPTH ? (fields([only], depth + 1) ?? {}) : {})
}

/** The fields of every body sent to one operation, and the ones each of them has; null when a body
 *  is built under names the checker cannot see. */
function fields(types, depth = 0) {
  if (!types.length || types.some(type => checker.getIndexInfosOfType(type).length)) return null
  const seen = new Map()
  for (const type of types) {
    for (const property of checker.getPropertiesOfType(type)) {
      const of = checker.getTypeOfSymbol(property)
      const entry = seen.get(property.name) ?? { in: 0, schemas: new Map() }
      if (!(property.flags & SymbolFlags.Optional) && !union(of).some(t => t.flags & TypeFlags.Undefined)) entry.in++
      const described = schema(of, depth)
      entry.schemas.set(JSON.stringify(described), described)
      seen.set(property.name, entry)
    }
  }
  const names = [...seen.keys()].sort()
  return {
    properties: Object.fromEntries(names.map(name => {
      const all = [...seen.get(name).schemas.values()]
      return [name, all.length === 1 ? all[0] : { anyOf: all }]
    })),
    ...(!depth && { always: names.filter(name => seen.get(name).in === types.length) }),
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
  if (!isTemplateExpression(node)) return texts(checker.getTypeAtLocation(node))
  return node.templateSpans.reduce(
    (paths, span) => {
      const values = texts(checker.getTypeAtLocation(span.expression))
      return paths.flatMap(path => values.map(value => path + value + span.literal.text))
    },
    [node.head.text],
  )
}

const published = new Set()
for (const surface of ['account', 'server', 'mailbox']) {
  const { paths } = JSON.parse(readFileSync(resolve(ROOT, `packages/sdk/openapi/${surface}.json`), 'utf8'))
  for (const [path, methods] of Object.entries(paths)) {
    for (const method of Object.keys(methods)) published.add(`${method.toUpperCase()} ${path.replace(/\{[^}]*\}/g, '{param}')}`)
  }
}

/** The reply a call declares: `T` of its `Promise<T>`; none when it states no shape. */
function replyOf(call) {
  const promise = checker.getTypeAtLocation(call)
  const [reply] = promise?.isTypeReference() ? checker.getTypeArguments(promise) : []
  const known = reply ? union(reply).filter(t => !(t.flags & (TypeFlags.Any | TypeFlags.Unknown | TypeFlags.Void | TypeFlags.Undefined | TypeFlags.Never))) : []
  return known.length ? reply : undefined
}

/** One schema for every reply type the interface declares for an operation; `required` holds the
 *  fields each of them relies on. */
function replySchema(types) {
  const objects = types.filter(t => union(t).every(part => part.flags & (TypeFlags.Object | TypeFlags.Null)))
  if (objects.length === types.length) {
    const nullable = types.some(t => union(t).some(part => part.flags & TypeFlags.Null))
    const parts = types.flatMap(t => union(t).filter(part => part.flags & TypeFlags.Object))
    if (parts.every(part => !checker.isArrayType(part) && !checker.isTupleType(part))) {
      const known = fields(parts)
      if (!known) return null
      const { always, ...rest } = known
      return { type: nullable ? ['object', 'null'] : 'object', ...rest, ...(always.length && { required: always }) }
    }
  }
  const all = new Map(types.map(t => [JSON.stringify(schema(t)), schema(t)]))
  const [only, ...more] = [...all.values()]
  return more.length || !Object.keys(only).length ? null : only
}

const sent = new Map()
const replies = new Map()
const add = (map, key, items) => map.set(key, [...(map.get(key) ?? []), ...items])
for (const file of program.getSourceFileNames()) {
  if (!file.startsWith(resolve(UI, 'src')) || /\.test\.tsx?$/.test(file)) continue
  const visit = node => {
    if (isCallExpression(node) && isIdentifier(node.expression) && METHODS[node.expression.text]) {
      const method = METHODS[node.expression.text]
      const body = method !== 'GET' && node.arguments[1] ? checker.getTypeAtLocation(node.arguments[1]) : undefined
      const reply = replyOf(node)
      for (const path of body || reply ? pathsOf(node.arguments[0]) : []) {
        const key = `${method} ${path.split('?')[0]}`
        if (!published.has(key)) continue
        if (body) add(sent, key, union(body).filter(t => t.flags & TypeFlags.Object))
        if (reply) add(replies, key, [reply])
      }
    }
    node.forEachChild(visit)
  }
  visit(program.getSourceFile(file))
}
const table = (map, describe) => [...map]
  .sort(([a], [b]) => (a < b ? -1 : 1))
  .map(([key, types]) => [key, describe(types)])
  .filter(([, described]) => described)
const outputs = [
  ['request_bodies.json', table(sent, fields)],
  ['reply_bodies.json', table(replies, replySchema)],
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
if (stale) process.exit(1)
const [[, requests], [, answers]] = outputs
console.log(`${requests.length} of ${[...published].filter(key => !key.startsWith('GET ')).length} changing operations with their fields, ${answers.length} of ${published.size} operations with their reply`)
