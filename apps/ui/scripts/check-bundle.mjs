#!/usr/bin/env node
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { dirname, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { gzipSync } from 'node:zlib'

const UI_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const DIST_DIR = resolve(UI_ROOT, 'dist')

const BUDGETS = {
  initialJsGzipBytes: 200 * 1024,
  lazyChunkJsGzipBytes: 60 * 1024,
  cssGzipBytes: 40 * 1024,
}

function collectFiles(dir) {
  if (!existsSync(dir)) return []
  const out = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = resolve(dir, entry.name)
    if (entry.isDirectory()) out.push(...collectFiles(full))
    else out.push(full)
  }
  return out
}

function gzipSize(filePath) {
  return gzipSync(readFileSync(filePath), { level: 9 }).byteLength
}

function kb(bytes) {
  return `${(bytes / 1024).toFixed(2)} KB`
}

if (!existsSync(DIST_DIR) || !existsSync(resolve(DIST_DIR, 'index.html'))) {
  console.error('dist/index.html not found. Run `vite build` first.')
  process.exit(1)
}

const indexHtml = readFileSync(resolve(DIST_DIR, 'index.html'), 'utf8')
const initialJsFiles = new Set()
const initialCssFiles = new Set()

for (const match of indexHtml.matchAll(/<script[^>]+src="([^"]+)"/g)) {
  const rel = match[1].replace(/^\/+/, '')
  initialJsFiles.add(resolve(DIST_DIR, rel))
}
for (const match of indexHtml.matchAll(/<link[^>]+rel="modulepreload"[^>]+href="([^"]+)"/g)) {
  const rel = match[1].replace(/^\/+/, '')
  initialJsFiles.add(resolve(DIST_DIR, rel))
}
for (const match of indexHtml.matchAll(/<link[^>]+rel="stylesheet"[^>]+href="([^"]+)"/g)) {
  const rel = match[1].replace(/^\/+/, '')
  initialCssFiles.add(resolve(DIST_DIR, rel))
}

const allAssets = collectFiles(resolve(DIST_DIR, 'assets'))
const allJs = allAssets.filter(file => file.endsWith('.js'))
const allCss = allAssets.filter(file => file.endsWith('.css'))

let initialJsTotal = 0
for (const file of initialJsFiles) {
  if (existsSync(file)) initialJsTotal += gzipSize(file)
}

let cssTotal = 0
for (const file of allCss) {
  cssTotal += gzipSize(file)
}

const lazyViolations = []
const lazyChunks = []
const initialSet = new Set([...initialJsFiles])
for (const file of allJs) {
  if (initialSet.has(file)) continue
  const rel = relative(DIST_DIR, file).replaceAll('\\', '/')
  const size = gzipSize(file)
  lazyChunks.push({ file: rel, gzipBytes: size })
  // terminal-vendor (@xterm/*) is an isolated heavy terminal emulator loaded only on /terminal routes.
  const isTerminalVendor = rel.includes('terminal-vendor')
  if (!isTerminalVendor && size > BUDGETS.lazyChunkJsGzipBytes) {
    lazyViolations.push({ file: rel, gzipBytes: size, limitBytes: BUDGETS.lazyChunkJsGzipBytes })
  }
}

const violations = []
if (initialJsTotal > BUDGETS.initialJsGzipBytes) {
  violations.push(`Initial JS gzip ${kb(initialJsTotal)} exceeds budget ${kb(BUDGETS.initialJsGzipBytes)}`)
}
if (cssTotal > BUDGETS.cssGzipBytes) {
  violations.push(`Total CSS gzip ${kb(cssTotal)} exceeds budget ${kb(BUDGETS.cssGzipBytes)}`)
}
for (const item of lazyViolations) {
  violations.push(`Lazy chunk ${item.file} gzip ${kb(item.gzipBytes)} exceeds budget ${kb(item.limitBytes)}`)
}

const report = {
  passed: violations.length === 0,
  budgets: {
    initialJsGzip: kb(BUDGETS.initialJsGzipBytes),
    lazyChunkJsGzip: kb(BUDGETS.lazyChunkJsGzipBytes),
    cssGzip: kb(BUDGETS.cssGzipBytes),
  },
  measured: {
    initialJsFiles: [...initialJsFiles].map(f => relative(DIST_DIR, f).replaceAll('\\', '/')),
    initialJsGzip: kb(initialJsTotal),
    cssGzip: kb(cssTotal),
    lazyChunks: lazyChunks.map(c => ({ file: c.file, gzip: kb(c.gzipBytes) })),
  },
  violations,
}

console.log(JSON.stringify(report, null, 2))
if (!report.passed) process.exit(1)
