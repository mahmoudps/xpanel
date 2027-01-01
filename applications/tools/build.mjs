// Writes applications/dist/index.payload.json: every application whose last check passed and whose description is
// still the one that was checked.
//
//   node applications/tools/build.mjs --sequence <n>
//
// Every published index has a higher number than the one before: a panel refuses an older one.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { parseArgs } from 'node:util'
import { applications, built, fingerprint, known, problems, read } from './lib.mjs'

const { values } = parseArgs({ options: { sequence: { type: 'string' } } })
const sequence = Number(values.sequence)
if (!Number.isSafeInteger(sequence) || sequence < 1) throw new Error('--sequence <n>: a whole number above the last published one')

const taken = []
for (const id of known()) {
  const app = read(id)
  const file = join(applications, id, 'result.json')
  const result = existsSync(file) ? JSON.parse(readFileSync(file, 'utf8')) : null
  const why = app.id !== id ? 'its id is not the name of its folder'
    : problems(app)[0]
      ?? (!result ? 'never checked'
        : !result.passed ? `its check failed (${result.failure?.stage})`
          : result.description !== fingerprint(app) ? 'changed since its check'
            : null)
  console.log(why ? `left out  ${id}: ${why}` : `taken     ${id} ${app.releases[0].version}`)
  if (!why) taken.push(app)
}
if (!taken.length) throw new Error('no application passed')

const payload = JSON.stringify({ schemaVersion: 1, sequence, issuedAt: new Date().toISOString(), applications: taken })
// The panel reads at most 900 KiB.
if (Buffer.byteLength(payload) > 900 * 1024) throw new Error('the index is larger than the panel reads')
mkdirSync(dirname(built), { recursive: true })
writeFileSync(built, payload)
console.log(`${taken.length} applications, ${Math.ceil(Buffer.byteLength(payload) / 1024)} KiB: ${built}`)
