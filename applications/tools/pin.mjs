#!/usr/bin/env node
// Prints the pinned entry of an archive: node applications/tools/pin.mjs <https address> [folder] [to] [inner]
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdirSync, readFileSync, renameSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'

const [url, folder, to, inner] = process.argv.slice(2)
const cache = join(process.env.XDG_CACHE_HOME ?? join(homedir(), '.cache'), 'xpanel-applications')
mkdirSync(cache, { recursive: true })
const part = join(cache, `pin-${process.pid}`)
execFileSync('curl', ['-sSfL', '--proto', '=https', '--max-time', '600', '-o', part, url])
const bytes = readFileSync(part)
const sha256 = createHash('sha256').update(bytes).digest('hex')
renameSync(part, join(cache, sha256))
console.log(JSON.stringify({ url, sha256, bytes: bytes.length, ...(inner && { inner }), ...(folder && { folder }), ...(to && { to }) }))
