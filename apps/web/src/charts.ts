// Interactive SVG charts and dense resource ranking tables for Real-Time Server IO Monitor
// (cgroup v2 + Linux PSI) and Real-Time Website Traffic/Cache/Status Analytics.

import type {
  AccountIoRank,
  IoAnalyticsSnapshot,
  WebsiteAnalyticsSnapshot,
  WebsiteTopEntry,
} from '@xpanel/core'
import { parseWebsiteAnalyticsSnapshot, type WebsiteAnalyticsWindow } from './models/website-analytics.ts'
export { parseWebsiteAnalyticsSnapshot, WEBSITE_ANALYTICS_WINDOWS, type WebsiteAnalyticsWindow } from './models/website-analytics.ts'
import { localeDirection, translator, type Locale, type MessageValues } from './i18n.ts'
import {
  escapeHtml,
  formatAsciiNumber,
  formatBytes,
  formatAsciiRate,
  formatDisplayDateTime,
  getThresholdLevel,
  renderLtrValue,
  renderStatusBadge,
  renderThresholdMeter,
} from './tokens.ts'

const CHART_WIDTH = 760
const CHART_HEIGHT = 220
const PAD_LEFT = 48
const PAD_RIGHT = 24
const PAD_TOP = 20
const PAD_BOTTOM = 32

function buildSvgPolylineAndArea(
  values: number[],
  maxVal: number,
): { linePoints: string; areaPoints: string; coords: { x: number; y: number; value: number }[] } {
  const safeMax = maxVal > 0 ? maxVal : 1
  const plotW = CHART_WIDTH - PAD_LEFT - PAD_RIGHT
  const plotH = CHART_HEIGHT - PAD_TOP - PAD_BOTTOM
  const baselineY = PAD_TOP + plotH

  const normalized =
    values.length === 0
      ? [0, 0]
      : values.length === 1
        ? [values[0] ?? 0, values[0] ?? 0]
        : values

  const stepX = plotW / Math.max(1, normalized.length - 1)
  const coords = normalized.map((raw, idx) => {
    const val = Number.isFinite(raw) && raw >= 0 ? raw : 0
    const ratio = Math.min(1, val / safeMax)
    const x = Math.round((PAD_LEFT + idx * stepX) * 10) / 10
    const y = Math.round((baselineY - ratio * plotH) * 10) / 10
    return { x, y, value: val }
  })

  const linePoints = coords.map((pt) => `${pt.x},${pt.y}`).join(' ')
  const firstX = coords[0]?.x ?? PAD_LEFT
  const lastX = coords[coords.length - 1]?.x ?? PAD_LEFT + plotW
  const areaPoints = `${firstX},${baselineY} ${linePoints} ${lastX},${baselineY}`

  return { linePoints, areaPoints, coords }
}

const suppliedPositive = (value: number): number | undefined =>
  Number.isFinite(value) && value > 0 && value <= Number.MAX_SAFE_INTEGER ? value : undefined

const suppliedPositiveCounter = (value: number): number | undefined => Number.isSafeInteger(value) ? suppliedPositive(value) : undefined

const suppliedRate = (value: number, divisor: number, unit: string, locale: Locale): string => {
  if (suppliedPositive(value) === undefined) return translator(locale)('Unavailable')
  // Byte rates use the product byte format; other units (IOPS) stay plain counts.
  return divisor === 1024 * 1024 ? formatAsciiRate(value) : `${formatAsciiNumber(value / divisor)} ${unit}`
}

function renderIoAccountRow(rank: AccountIoRank, locale: Locale): string {
  const text = (message: string, values?: MessageValues) => translator(locale)(message, values)
  const unavailable = text('Unavailable')
  const number = (value: number) => suppliedPositive(value) === undefined ? unavailable : formatAsciiNumber(value)
  const directional = (read: number, write: number, unit: string) => renderLtrValue(`R: ${number(read)} / W: ${number(write)} ${unit}`, 'xp-chart-technical-value')
  // Current producer zeroes cannot distinguish missing counters from measured zero.
  // Its unlimited fallback cannot distinguish a missing plan from explicit policy.
  const memoryLimit = typeof rank.memoryLimitMb === 'number' && Number.isSafeInteger(rank.memoryLimitMb) ? rank.memoryLimitMb : undefined
  const pidsLimit = typeof rank.pidsLimit === 'number' && Number.isSafeInteger(rank.pidsLimit) ? rank.pidsLimit : undefined
  const memory = suppliedPositiveCounter(rank.memoryCurrentBytes)
  return `<tr data-account-id="${escapeHtml(rank.accountId)}" data-uid="${rank.uid}">
    <td><strong>${escapeHtml(rank.username)}</strong><div class="xp-mono xp-tabular">${renderLtrValue(`xpanel-${rank.uid}.slice (UID ${rank.uid})`, 'xp-chart-technical-value')}</div></td>
    <td data-numeric="true" class="xp-tabular"><div class="xp-mono">${renderLtrValue(`R: ${suppliedRate(rank.readBytesPerSec, 1024 * 1024, 'MiB/s', locale)} / W: ${suppliedRate(rank.writeBytesPerSec, 1024 * 1024, 'MiB/s', locale)}`, 'xp-chart-technical-value')}</div></td>
    <td data-numeric="true" class="xp-tabular xp-mono">${directional(rank.readIops, rank.writeIops, 'IOPS')}</td>
    <td data-numeric="true" class="xp-tabular">${renderThresholdMeter(memory === undefined ? undefined : memory / (1024 * 1024), memoryLimit, { locale, unit: 'MiB', label: text('Memory'), configuredLimit: true })}</td>
    <td data-numeric="true" class="xp-tabular">${suppliedPositive(rank.cpuPercent) === undefined ? escapeHtml(unavailable) : renderLtrValue(`${formatAsciiNumber(rank.cpuPercent)}% (1 core)`, 'xp-chart-technical-value')}</td>
    <td data-numeric="true" class="xp-tabular">${renderThresholdMeter(suppliedPositiveCounter(rank.pidsCurrent), pidsLimit, { locale, unit: 'PIDs', label: text('Processes'), configuredLimit: true })}</td>
  </tr>`
}

/** Supplied account values and configured caps; no host observation or enforcement attestation. */
export function renderServerIoMonitorChart(snapshot: IoAnalyticsSnapshot, locale: Locale = 'en'): string {
  const text = (message: string, values?: MessageValues) => translator(locale)(message, values)
  const unavailable = text('Unavailable')
  const rate = (value: number, divisor: number, unit: string) => suppliedRate(value, divisor, unit, locale)
  const current = snapshot.current
  const kpi = (label: string, value: string, key?: string) => `<div class="xp-card xp-field"><div class="xp-label">${escapeHtml(label)}</div><div class="xp-kpi__value xp-tabular"${key ? ` data-resource-observation="${key}"` : ''}>${value === unavailable ? escapeHtml(value) : renderLtrValue(value)}</div></div>`
  const rows = snapshot.accounts.map(account => renderIoAccountRow(account, locale)).join('')
  // The old wire shape supplies synthetic defaults for host RAM/PSI/await and no
  // rate-availability metadata. Keep those observations unavailable until cutover.
  return `<style>.xp-io-monitor .xp-card>.xp-card__header{margin-block-end:var(--xp-space-group,24px)}.xp-io-monitor__history{gap:var(--xp-space-group,24px)}</style><section class="xp-io-monitor" dir="${localeDirection(locale)}" data-surface-widget="io-monitor" aria-label="${text('Resource usage')}">
    <header class="xp-card__header"><div><h2>${text('Resource usage')}</h2><p class="xp-prose">${text('Account resources and configured limits.')}</p></div><time class="xp-mono xp-tabular" datetime="${escapeHtml(snapshot.at)}">${renderLtrValue(formatDisplayDateTime(snapshot.at))}</time></header>
    <p class="xp-help" role="status" data-resource-observation-state="incomplete">${text('Some measurements are unavailable.')}</p>
    <div class="xp-kpi-grid">
      ${kpi(text('Account read total'), rate(current.readBytesPerSec, 1024 * 1024, 'MiB/s'), 'io-read')}
      ${kpi(text('Account write total'), rate(current.writeBytesPerSec, 1024 * 1024, 'MiB/s'), 'io-write')}
      ${kpi(text('Account IOPS total'), current.readIops > 0 && current.writeIops > 0 ? rate(current.readIops + current.writeIops, 1, 'IOPS') : unavailable, 'io-iops')}
      ${kpi(text('Disk latency'), unavailable)}
      ${kpi(text('IO pressure'), unavailable)}
      ${kpi(text('Host CPU and memory'), unavailable)}
    </div>
    <div class="xp-card xp-field xp-io-monitor__history"><h3>${text('Read and write history')}</h3><p class="xp-resource-history-unavailable" role="status">${escapeHtml(unavailable)}</p></div>
    <div class="xp-card"><div class="xp-card__header"><h3>${text('Account resources')}</h3></div><div class="xp-table-wrap"><table class="xp-table"><thead><tr>
      <th>${text('Account')}</th><th>${text('Read / write')}</th><th>IOPS</th><th>${text('Memory')}</th><th>${text('CPU (% of 1 core)')}</th><th>${text('Processes')}</th>
    </tr></thead><tbody>${rows || `<tr><td colspan="6">${escapeHtml(unavailable)}</td></tr>`}</tbody></table></div></div>
  </section>`
}

function renderTopEntriesTable(
  title: string,
  entries: WebsiteTopEntry[],
  locale: Locale,
): string {
  const rows =
    entries.length > 0
      ? entries
          .map((item) => {
            const err5xx = item.errors5xx ?? 0
            const errBadge =
              err5xx > 0
                ? renderStatusBadge('critical', `${err5xx} 5xx`)
                : renderStatusBadge('ok', '0 5xx')
            return (
              `<tr>` +
              `<td class="xp-mono xp-tabular">${renderLtrValue(item.country ? `${item.key} ${item.country}` : item.key, 'xp-chart-technical-value')}</td>` +
              `<td data-numeric="true" class="xp-tabular">${item.requests.toLocaleString('en-US')}</td>` +
              `<td data-numeric="true" class="xp-tabular">${renderLtrValue(formatBytes(item.bytes), 'xp-chart-technical-value')}</td>` +
              `<td data-numeric="true" class="xp-tabular">${errBadge}</td>` +
              `</tr>`
            )
          })
          .join('')
      : `<tr><td colspan="4" class="xp-chart-empty-cell">${escapeHtml(translator(locale)('No records match the current filter.'))}</td></tr>`

  return (
    `<div class="xp-card">` +
    `<div class="xp-card__header"><strong>${escapeHtml(title)}</strong></div>` +
    `<div class="xp-table-wrap">` +
    `<table class="xp-table xp-table--compact xp-table--columns">` +
    `<thead>` +
    `<tr>` +
    `<th>${escapeHtml(translator(locale)('Resource / Identifier'))}</th>` +
    `<th>${escapeHtml(translator(locale)('Requests'))}</th>` +
    `<th>${escapeHtml(translator(locale)(msgctxt('analytics', 'Bandwidth')))}</th>` +
    `<th>${escapeHtml(translator(locale)('5xx Faults'))}</th>` +
    `</tr>` +
    `</thead>` +
    `<tbody>${rows}</tbody>` +
    `</table>` +
    `</div>` +
    `</div>`
  )
}

const windowCopy = (window: WebsiteAnalyticsWindow, locale: Locale): string => {
  const labels: Record<WebsiteAnalyticsWindow, string> = {
    '1h': msgid('last hour'),
    '24h': msgid('last 24 hours'),
    '7d': msgid('last 7 days'),
    '30d': msgid('last 30 days'),
  }
  return translator(locale)(labels[window])
}

const analyticsShell = (
  snapshot: { domain: string; at: string },
  locale: Locale,
  state: 'loaded' | 'empty',
): { dir: string; open: string; close: string } => {
  const dir = localeDirection(locale)
  return {
    dir,
    open: `<style>.xp-website-analytics{display:flex;flex-direction:column;gap:var(--xp-space-group,24px);min-inline-size:0}.xp-website-analytics>.xp-card__header{margin-block-end:0}.xp-website-analytics .xp-card>.xp-card__header{margin-block-end:var(--xp-space-group,24px)}.xp-website-analytics>.xp-kpi-grid{align-items:start}.xp-website-analytics .xp-kpi__value{margin:0}.xp-analytics-title{margin:0;font-size:1.2rem}.xp-analytics-subtitle{margin:8px 0 0;color:var(--xp-text-secondary);font-size:0.88rem}.xp-analytics-empty-title{margin:0;font-size:1rem}.xp-analytics-empty-copy{margin:0}.xp-analytics-kpi-label{font-size:0.82rem;color:var(--xp-text-secondary)}.xp-analytics-kpi-value{font-size:1.45rem;font-weight:700;margin:0}.xp-analytics-kpi-value--latency{font-size:1.35rem;font-weight:700;margin:0}.xp-analytics-kpi-sub{font-size:0.78rem;color:var(--xp-text-muted)}.xp-chart-empty-cell{text-align:center;color:var(--xp-text-muted)}.xp-chart-swatch--2xx{background:var(--xp-chart-2xx)}.xp-chart-swatch--4xx{background:var(--xp-chart-4xx)}.xp-chart-swatch--5xx{background:var(--xp-chart-5xx)}.xp-chart-swatch--latency{background:var(--xp-chart-latency)}</style><section class="xp-website-analytics" dir="${dir}" data-surface-widget="website-analytics" data-domain="${escapeHtml(snapshot.domain)}" data-chart-state="${state}" aria-label="${escapeHtml(translator(locale)('Real-Time Website Traffic, Cache & Upstream Analytics'))}">`,
    close: '</section>',
  }
}

const analyticsHeader = (
  snapshot: { domain: string; at: string },
  locale: Locale,
  window?: WebsiteAnalyticsWindow,
): string => {
  const text = (message: string, values?: MessageValues) => translator(locale)(message, values)
  const range = window
    ? `<p class="xp-help" data-analytics-range="${window}">${escapeHtml(text('Range: {value}.', { value: windowCopy(window, locale) }))}</p>`
    : ''
  return `<header class="xp-card__header"><div><h2 class="xp-analytics-title">${escapeHtml(translator(locale)('Real-Time Website Traffic, Cache & Upstream Analytics'))} — <span class="xp-mono">${renderLtrValue(snapshot.domain)}</span></h2><p class="xp-prose xp-analytics-subtitle">${escapeHtml(translator(locale)('Derived incrementally from Nginx edge access logs without external tracking scripts.'))}</p>${range}</div><time class="xp-mono xp-tabular" datetime="${escapeHtml(snapshot.at)}">${renderLtrValue(formatDisplayDateTime(snapshot.at))}</time></header>`
}

const analyticsInvalid = (locale: Locale): string => {
  const text = (message: string, values?: MessageValues) => translator(locale)(message, values)
  return `<section class="xp-card xp-screen-state" dir="${localeDirection(locale)}" data-surface-widget="website-analytics" data-chart-state="unavailable" role="status"><h3>${escapeHtml(text('Traffic analytics unavailable'))}</h3><p class="xp-prose">${escapeHtml(text('The supplied traffic observation is incomplete or invalid, so no series, totals or chart is shown. An empty read is not assumed.'))}</p></section>`
}

/**
 * Renders the Real-Time Website Traffic, Cache & HTTP Status Analytics view:
 * 1. KPI summary cards (Total Requests, Bandwidth, Unique Visitors, Cache Hit Ratio %, 5xx Error Rate %, Avg & P95 Latency ms)
 * 2. Interactive SVG Traffic & HTTP Status Breakdown chart (`2xx`, `3xx`, `4xx`, `5xx` + Cache Hit/Miss/Bypass + P95 latency overlay)
 * 3. Top Paths, Top Referrers, and Top Client IPs tables with tabular numerals and 5xx badges
 *
 * Only supplied observations are rendered. A malformed read is unavailable and an
 * empty series is an explicit empty state; no fallback point is synthesized from totals.
 */
export function renderWebsiteAnalyticsChart(
  snapshot: WebsiteAnalyticsSnapshot,
  locale: Locale = 'en',
  window?: WebsiteAnalyticsWindow,
): string {
  const text = (message: string, values?: MessageValues) => translator(locale)(message, values)
  const parsed = parseWebsiteAnalyticsSnapshot(snapshot)
  if (!parsed) return analyticsInvalid(locale)
  const { totals } = parsed
  const shell = analyticsShell(parsed, locale, 'empty')
  if (parsed.series.length === 0) {
    const observed = Number.isFinite(Date.parse(parsed.at)) ? renderLtrValue(formatDisplayDateTime(parsed.at)) : escapeHtml(text('Unavailable'))
    return shell.open +
      analyticsHeader(parsed, locale, window) +
      `<div class="xp-card" data-analytics-empty="true" role="status" ><style>[data-analytics-empty]{display:flex;flex-direction:column;gap:var(--xp-space-group,24px)}[data-analytics-empty] .xp-panel-detail__facts{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,200px),1fr));gap:var(--xp-space-field,16px);margin:0}[data-analytics-empty] .xp-panel-detail__facts>div{display:flex;flex-direction:column;gap:var(--xp-space-label,8px);min-inline-size:0}[data-analytics-empty] dd{margin:0}</style><h3 class="xp-analytics-empty-title">${escapeHtml(text('No traffic rows were observed'))}</h3>` +
      `<p class="xp-prose xp-analytics-empty-copy">${escapeHtml(text('The account-scoped analytics read returned no hourly rows for this range. Request, bandwidth and visitor totals are not shown because a missing row is not a measured zero.'))}</p>` +
      `<dl class="xp-panel-detail__facts"><div><dt>${escapeHtml(text('Observed at'))}</dt><dd><time class="xp-mono xp-tabular" datetime="${escapeHtml(parsed.at)}">${observed}</time></dd></div>` +
      (window ? `<div><dt>${escapeHtml(text('Range'))}</dt><dd>${escapeHtml(windowCopy(window, locale))}</dd></div>` : '') +
      `<div><dt>${escapeHtml(text('Series'))}</dt><dd>${escapeHtml(text('Empty observation'))}</dd></div></dl></div>` +
      shell.close
  }
  const buckets = parsed.series
  const maxRequests = Math.max(10, ...buckets.map((b) => b.requests)) * 1.15
  const maxP95 = Math.max(20, ...buckets.map((b) => b.p95RequestTimeMs)) * 1.15

  const s2xxGeom = buildSvgPolylineAndArea(
    buckets.map((b) => b.status2xx),
    maxRequests,
  )
  const s4xxGeom = buildSvgPolylineAndArea(
    buckets.map((b) => b.status4xx),
    maxRequests,
  )
  const s5xxGeom = buildSvgPolylineAndArea(
    buckets.map((b) => b.status5xx),
    maxRequests,
  )
  const p95Geom = buildSvgPolylineAndArea(
    buckets.map((b) => b.p95RequestTimeMs),
    maxP95,
  )

  const totalCacheHit = buckets.reduce((acc, b) => acc + b.cacheHit, 0)
  const totalCacheMiss = buckets.reduce((acc, b) => acc + b.cacheMiss, 0)
  const totalCacheBypass = buckets.reduce((acc, b) => acc + b.cacheBypass, 0)

  const errorLevel =
    totals.errorRatePercent >= 5
      ? 'critical'
      : totals.errorRatePercent >= 1
        ? 'warn'
        : 'ok'
  const cacheLevel =
    totals.cacheHitRatioPercent >= 70
      ? 'ok'
      : totals.cacheHitRatioPercent >= 40
        ? 'warn'
        : 'critical'

  const interactivePoints = s2xxGeom.coords
    .map((pt, idx) => {
      const bucket = buckets[idx] ?? buckets[0]
      if (!bucket) return ''
      const tip = `${formatDisplayDateTime(bucket.at)} — 2xx: ${bucket.status2xx}, 3xx: ${bucket.status3xx}, 4xx: ${bucket.status4xx}, 5xx: ${bucket.status5xx} | Hit: ${bucket.cacheHit}, Miss: ${bucket.cacheMiss} | P95: ${bucket.p95RequestTimeMs.toFixed(1)} ms`
      return `<circle cx="${pt.x}" cy="${pt.y}" r="3.2" fill="var(--xp-chart-2xx)" data-tooltip="${escapeHtml(tip)}"><title>${escapeHtml(tip)}</title></circle>`
    })
    .join('')

  return (
    analyticsShell(parsed, locale, 'loaded').open +
    analyticsHeader(parsed, locale, window) +
    `<div class="xp-kpi-grid" >` +
    `<div class="xp-card xp-field">` +
    `<div class="xp-label xp-analytics-kpi-label">${escapeHtml(translator(locale)('Total Requests'))}</div>` +
    `<div class="xp-kpi__value xp-tabular xp-analytics-kpi-value" data-live-kpi="web-requests">${renderLtrValue(`${totals.requests.toLocaleString('en-US')}`)}</div>` +
    `<div class="xp-mono xp-tabular xp-analytics-kpi-sub">${renderLtrValue(`2xx: ${totals.status2xx} · 3xx: ${totals.status3xx} · 4xx: ${totals.status4xx} · 5xx: ${totals.status5xx}`)}</div>` +
    `</div>` +
    `<div class="xp-card xp-field">` +
    `<div class="xp-label xp-analytics-kpi-label">${escapeHtml(translator(locale)('Edge Bandwidth'))}</div>` +
    `<div class="xp-kpi__value xp-tabular xp-analytics-kpi-value">${renderLtrValue(`${formatBytes(totals.bytes)}`)}</div>` +
    `<div class="xp-mono xp-tabular xp-analytics-kpi-sub">${renderLtrValue(`${totals.bytes.toLocaleString('en-US')}\u00a0B`)}</div>` +
    `</div>` +
    `<div class="xp-card xp-field">` +
    `<div class="xp-label xp-analytics-kpi-label">${escapeHtml(translator(locale)('Unique Visitors'))}</div>` +
    `<div class="xp-kpi__value xp-tabular xp-analytics-kpi-value">${renderLtrValue(`${totals.uniqueVisitors.toLocaleString('en-US')}`)}</div>` +
    `<div class="xp-mono xp-tabular xp-analytics-kpi-sub">Edge log cardinality</div>` +
    `</div>` +
    `<div class="xp-card xp-field">` +
    `<div class="xp-label xp-analytics-kpi-label">${escapeHtml(translator(locale)('Cache Hit Ratio'))}</div>` +
    `<div class="xp-kpi__value xp-tabular xp-analytics-kpi-value" data-live-kpi="web-cache-hit">${renderLtrValue(`${totals.cacheHitRatioPercent.toFixed(1)}%`)}</div>` +
    `<div>${renderStatusBadge(cacheLevel, `Hit ${totalCacheHit} · Miss ${totalCacheMiss} · Bypass ${totalCacheBypass}`)}</div>` +
    `</div>` +
    `<div class="xp-card xp-field">` +
    `<div class="xp-label xp-analytics-kpi-label">${escapeHtml(translator(locale)('5xx Error Rate'))}</div>` +
    `<div class="xp-kpi__value xp-tabular xp-analytics-kpi-value">${renderLtrValue(`${totals.errorRatePercent.toFixed(2)}%`)}</div>` +
    `<div>${renderStatusBadge(errorLevel, `${totals.status5xx} 5xx responses`)}</div>` +
    `</div>` +
    `<div class="xp-card xp-field">` +
    `<div class="xp-label xp-analytics-kpi-label">${escapeHtml(translator(locale)('Avg / P95 Latency'))}</div>` +
    `<div class="xp-kpi__value xp-tabular xp-analytics-kpi-value--latency" data-live-kpi="web-p95">${renderLtrValue(`${totals.avgRequestTimeMs.toFixed(1)} / ${totals.p95RequestTimeMs.toFixed(1)} ms`)}</div>` +
    `<div class="xp-mono xp-tabular xp-analytics-kpi-sub">${renderLtrValue(`Upstream avg: ${totals.avgUpstreamTimeMs.toFixed(1)} ms`)}</div>` +
    `</div>` +
    `</div>` +
    `<div class="xp-card" >` +
    `<div class="xp-card__header">` +
    `<strong>${escapeHtml(translator(locale)('HTTP Status Breakdown (2xx / 3xx / 4xx / 5xx), Cache Ratio & P95 Response Time'))}</strong>` +
    `<div class="xp-chart-legend">` +
    `<span><span class="xp-chart-swatch xp-chart-swatch--2xx"></span>${escapeHtml(translator(locale)('2xx OK'))}</span>` +
    `<span><span class="xp-chart-swatch xp-chart-swatch--4xx"></span>${escapeHtml(translator(locale)('4xx Client Error'))}</span>` +
    `<span><span class="xp-chart-swatch xp-chart-swatch--5xx"></span>${escapeHtml(translator(locale)('5xx Server Error'))}</span>` +
    `<span><span class="xp-chart-swatch xp-chart-swatch--latency"></span>P95 ms</span>` +
    `</div>` +
    `</div>` +
    `<div class="xp-chart-container">` +
    `<svg class="xp-chart-svg" viewBox="0 0 ${CHART_WIDTH} ${CHART_HEIGHT}" role="img" aria-label="${escapeHtml(translator(locale)('HTTP Status Breakdown (2xx / 3xx / 4xx / 5xx), Cache Ratio & P95 Response Time'))}">` +
    `<defs>` +
    `<linearGradient id="xp-web-2xx-grad" x1="0" y1="0" x2="0" y2="1">` +
    `<stop offset="0%" stop-color="var(--xp-chart-2xx)" stop-opacity="0.30"/>` +
    `<stop offset="100%" stop-color="var(--xp-chart-2xx)" stop-opacity="0.02"/>` +
    `</linearGradient>` +
    `</defs>` +
    `<line x1="${PAD_LEFT}" y1="${PAD_TOP}" x2="${CHART_WIDTH - PAD_RIGHT}" y2="${PAD_TOP}" stroke="var(--xp-chart-grid)" stroke-dasharray="4 4"/>` +
    `<line x1="${PAD_LEFT}" y1="${(PAD_TOP + CHART_HEIGHT - PAD_BOTTOM) / 2}" x2="${CHART_WIDTH - PAD_RIGHT}" y2="${(PAD_TOP + CHART_HEIGHT - PAD_BOTTOM) / 2}" stroke="var(--xp-chart-grid)" stroke-dasharray="4 4"/>` +
    `<line x1="${PAD_LEFT}" y1="${CHART_HEIGHT - PAD_BOTTOM}" x2="${CHART_WIDTH - PAD_RIGHT}" y2="${CHART_HEIGHT - PAD_BOTTOM}" stroke="var(--xp-border-strong)"/>` +
    `<polygon points="${s2xxGeom.areaPoints}" fill="url(#xp-web-2xx-grad)"/>` +
    `<polyline points="${s2xxGeom.linePoints}" fill="none" stroke="var(--xp-chart-2xx)" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/>` +
    `<polyline points="${s4xxGeom.linePoints}" fill="none" stroke="var(--xp-chart-4xx)" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>` +
    `<polyline points="${s5xxGeom.linePoints}" fill="none" stroke="var(--xp-chart-5xx)" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"/>` +
    `<polyline points="${p95Geom.linePoints}" fill="none" stroke="var(--xp-chart-latency)" stroke-width="1.8" stroke-dasharray="5 3" stroke-linecap="round"/>` +
    interactivePoints +
    `</svg>` +
    `</div>` +
    `</div>` +
    `<div class="xp-kpi-grid">` +
    renderTopEntriesTable(translator(locale)('Top Requested Paths'), parsed.topPaths, locale) +
    renderTopEntriesTable(translator(locale)('Top Referrers'), parsed.topReferrers, locale) +
    renderTopEntriesTable(translator(locale)('Top Client IP Addresses'), parsed.topClientIps, locale) +
    `</div>` +
    `</section>`
  )
}
