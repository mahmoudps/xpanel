// Writes the request fields of the published API operations from the calls the interface makes
// itself, read with the TypeScript checker. `check` fails when the file no longer matches the code.
import { readFileSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { API, SymbolFlags, TypeFlags } from 'typescript/unstable/sync'
import { isCallExpression, isIdentifier, isNoSubstitutionTemplateLiteral, isStringLiteral, isTemplateExpression } from 'typescript/unstable/ast/is'

const UI = resolve(fileURLToPath(import.meta.url), '../..')
const ROOT = resolve(UI, '../..')
const OUTPUT = resolve(ROOT, 'rust/crates/xpanel-contract/src/request_bodies.json')
const METHODS = { apiPost: 'POST', apiPut: 'PUT', apiPatch: 'PATCH', apiDelete: 'DELETE' }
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

/** The paths a call can name: a value that is not known stands as `{param}`. */
function pathsOf(node) {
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

const sent = new Map()
for (const file of program.getSourceFileNames()) {
  if (!file.startsWith(resolve(UI, 'src')) || /\.test\.tsx?$/.test(file)) continue
  const visit = node => {
    if (isCallExpression(node) && isIdentifier(node.expression) && METHODS[node.expression.text] && node.arguments[1]) {
      const type = checker.getTypeAtLocation(node.arguments[1])
      for (const path of type ? pathsOf(node.arguments[0]) : []) {
        const key = `${METHODS[node.expression.text]} ${path.split('?')[0]}`
        if (published.has(key)) sent.set(key, [...(sent.get(key) ?? []), ...union(type).filter(t => t.flags & TypeFlags.Object)])
      }
    }
    node.forEachChild(visit)
  }
  visit(program.getSourceFile(file))
}
const bodies = [...sent]
  .sort(([a], [b]) => (a < b ? -1 : 1))
  .map(([key, types]) => [key, fields(types)])
  .filter(([, body]) => body)
api.close()
const text = `{\n${bodies.map(([key, body]) => `${JSON.stringify(key)}: ${JSON.stringify(body)}`).join(',\n')}\n}\n`
if (process.argv[2] === 'check') {
  if (readFileSync(OUTPUT, 'utf8') !== text) {
    console.error('request_bodies.json is out of date: run pnpm --filter @xpanel/ui request-bodies')
    process.exit(1)
  }
} else writeFileSync(OUTPUT, text)
console.log(`${bodies.length} of ${[...published].filter(key => !key.startsWith('GET ')).length} changing operations with their fields`)
