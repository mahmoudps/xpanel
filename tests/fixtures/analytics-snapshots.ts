// Explicit diagnostic fixtures only. Never import this module from a production entry point.
export interface WebsiteAnalyticsTotals {
  readonly requests: number
  readonly bytes: number
  readonly uniqueVisitors: number
  readonly cacheHitRatioPercent: number
  readonly errorRatePercent: number
  readonly avgRequestTimeMs: number
  readonly p95RequestTimeMs: number
  readonly avgUpstreamTimeMs: number
  readonly status2xx: number
  readonly status3xx: number
  readonly status4xx: number
  readonly status5xx: number
}

export interface WebsiteAnalyticsPoint {
  readonly at: string
  readonly requests: number
  readonly bytes: number
  readonly status2xx: number
  readonly status3xx: number
  readonly status4xx: number
  readonly status5xx: number
  readonly cacheHit: number
  readonly cacheMiss: number
  readonly cacheBypass: number
  readonly avgRequestTimeMs: number
  readonly p95RequestTimeMs: number
  readonly avgUpstreamTimeMs: number
}

export interface WebsiteAnalyticsBreakdownEntry {
  readonly key: string
  readonly requests: number
  readonly bytes: number
  readonly errors5xx: number
}

export interface WebsiteAnalyticsSnapshot {
  readonly domain: string
  readonly accountId: string
  readonly at: string
  readonly totals: WebsiteAnalyticsTotals
  readonly series: readonly WebsiteAnalyticsPoint[]
  readonly topPaths: readonly WebsiteAnalyticsBreakdownEntry[]
  readonly topReferrers: readonly WebsiteAnalyticsBreakdownEntry[]
  readonly topClientIps: readonly WebsiteAnalyticsBreakdownEntry[]
}

export interface IoSamplePoint {
  readonly at: string
  readonly readBytesPerSec: number
  readonly writeBytesPerSec: number
  readonly readIops: number
  readonly writeIops: number
  readonly awaitMs: number
  readonly psiSomeAvg10: number
  readonly psiFullAvg10: number
  readonly cpuPercent: number
  readonly memoryUsedBytes: number
  readonly memoryTotalBytes: number
  readonly loadAvg1m: number
}

export interface IoAccountUsage {
  readonly accountId: string
  readonly username: string
  readonly uid: number
  readonly readBytesPerSec: number
  readonly writeBytesPerSec: number
  readonly readIops: number
  readonly writeIops: number
  readonly memoryCurrentBytes: number
  readonly memoryLimitMb: number
  readonly pidsCurrent: number
  readonly pidsLimit: number
  readonly cpuPercent: number
  readonly statusLevel: 'ok' | 'warn' | 'bad'
}

export interface IoAnalyticsSnapshot {
  readonly at: string
  readonly current: IoSamplePoint
  readonly history: readonly IoSamplePoint[]
  readonly accounts: readonly IoAccountUsage[]
}

export const SYNTHETIC_WEBSITE_ANALYTICS: WebsiteAnalyticsSnapshot = {
  domain: 'alice-shop.com',
  accountId: 'acc-alice',
  at: '2026-10-22T14:05:00Z',
  totals: {
    requests: 48920,
    bytes: 1.84 * 1024 * 1024 * 1024,
    uniqueVisitors: 6410,
    cacheHitRatioPercent: 84.6,
    errorRatePercent: 0.12,
    avgRequestTimeMs: 18.4,
    p95RequestTimeMs: 62.0,
    avgUpstreamTimeMs: 14.2,
    status2xx: 45120,
    status3xx: 3180,
    status4xx: 562,
    status5xx: 58,
  },
  series: [
    {
      at: '2026-10-22T14:01:00Z',
      requests: 9200,
      bytes: 340 * 1024 * 1024,
      status2xx: 8510,
      status3xx: 580,
      status4xx: 98,
      status5xx: 12,
      cacheHit: 7780,
      cacheMiss: 1120,
      cacheBypass: 300,
      avgRequestTimeMs: 17.2,
      p95RequestTimeMs: 58.0,
      avgUpstreamTimeMs: 13.5,
    },
    {
      at: '2026-10-22T14:02:00Z',
      requests: 9840,
      bytes: 375 * 1024 * 1024,
      status2xx: 9090,
      status3xx: 620,
      status4xx: 118,
      status5xx: 12,
      cacheHit: 8320,
      cacheMiss: 1200,
      cacheBypass: 320,
      avgRequestTimeMs: 18.0,
      p95RequestTimeMs: 61.0,
      avgUpstreamTimeMs: 14.0,
    },
    {
      at: '2026-10-22T14:03:00Z',
      requests: 10450,
      bytes: 410 * 1024 * 1024,
      status2xx: 9640,
      status3xx: 670,
      status4xx: 124,
      status5xx: 16,
      cacheHit: 8850,
      cacheMiss: 1240,
      cacheBypass: 360,
      avgRequestTimeMs: 19.4,
      p95RequestTimeMs: 66.0,
      avgUpstreamTimeMs: 15.1,
    },
    {
      at: '2026-10-22T14:04:00Z',
      requests: 9610,
      bytes: 360 * 1024 * 1024,
      status2xx: 8860,
      status3xx: 630,
      status4xx: 110,
      status5xx: 10,
      cacheHit: 8140,
      cacheMiss: 1160,
      cacheBypass: 310,
      avgRequestTimeMs: 18.6,
      p95RequestTimeMs: 63.0,
      avgUpstreamTimeMs: 14.4,
    },
    {
      at: '2026-10-22T14:05:00Z',
      requests: 9820,
      bytes: 370 * 1024 * 1024,
      status2xx: 9020,
      status3xx: 680,
      status4xx: 112,
      status5xx: 8,
      cacheHit: 8300,
      cacheMiss: 1210,
      cacheBypass: 310,
      avgRequestTimeMs: 18.1,
      p95RequestTimeMs: 62.0,
      avgUpstreamTimeMs: 14.0,
    },
  ],
  topPaths: [
    { key: '/products/ergonomic-desk', requests: 12480, bytes: 420 * 1024 * 1024, errors5xx: 0 },
    { key: '/api/v1/cart/summary', requests: 8920, bytes: 64 * 1024 * 1024, errors5xx: 2 },
    { key: '/static-assets/bundle.js', requests: 7640, bytes: 512 * 1024 * 1024, errors5xx: 0 },
  ],
  topReferrers: [
    { key: 'https://www.google.com/', requests: 18400, bytes: 610 * 1024 * 1024, errors5xx: 0 },
    { key: 'direct', requests: 14200, bytes: 490 * 1024 * 1024, errors5xx: 0 },
    { key: 'https://alice-blog.net/', requests: 5120, bytes: 195 * 1024 * 1024, errors5xx: 0 },
  ],
  topClientIps: [
    { key: '198.51.100.42', requests: 640, bytes: 24 * 1024 * 1024, errors5xx: 0 },
    { key: '203.0.113.88', requests: 510, bytes: 19 * 1024 * 1024, errors5xx: 1 },
    { key: '2001:db8:85a3::8a2e:370:7334', requests: 430, bytes: 16 * 1024 * 1024, errors5xx: 0 },
  ],
}

export const SYNTHETIC_WHM_IO_SNAPSHOT: IoAnalyticsSnapshot = {
  at: '2026-10-22T14:05:00Z',
  current: {
    at: '2026-10-22T14:05:00Z',
    readBytesPerSec: 28 * 1024 * 1024,
    writeBytesPerSec: 16 * 1024 * 1024,
    readIops: 640,
    writeIops: 410,
    awaitMs: 1.8,
    psiSomeAvg10: 2.4,
    psiFullAvg10: 0.3,
    cpuPercent: 34,
    memoryUsedBytes: 2.4 * 1024 * 1024 * 1024,
    memoryTotalBytes: 8 * 1024 * 1024 * 1024,
    loadAvg1m: 0.42,
  },
  history: [
    {
      at: '2026-10-22T14:01:00Z',
      readBytesPerSec: 18 * 1024 * 1024,
      writeBytesPerSec: 11 * 1024 * 1024,
      readIops: 420,
      writeIops: 290,
      awaitMs: 1.2,
      psiSomeAvg10: 1.4,
      psiFullAvg10: 0.1,
      cpuPercent: 26,
      memoryUsedBytes: 2.2 * 1024 * 1024 * 1024,
      memoryTotalBytes: 8 * 1024 * 1024 * 1024,
      loadAvg1m: 0.34,
    },
    {
      at: '2026-10-22T14:02:00Z',
      readBytesPerSec: 24 * 1024 * 1024,
      writeBytesPerSec: 14 * 1024 * 1024,
      readIops: 510,
      writeIops: 340,
      awaitMs: 1.5,
      psiSomeAvg10: 1.9,
      psiFullAvg10: 0.2,
      cpuPercent: 31,
      memoryUsedBytes: 2.3 * 1024 * 1024 * 1024,
      memoryTotalBytes: 8 * 1024 * 1024 * 1024,
      loadAvg1m: 0.38,
    },
    {
      at: '2026-10-22T14:03:00Z',
      readBytesPerSec: 36 * 1024 * 1024,
      writeBytesPerSec: 21 * 1024 * 1024,
      readIops: 790,
      writeIops: 520,
      awaitMs: 2.3,
      psiSomeAvg10: 3.1,
      psiFullAvg10: 0.5,
      cpuPercent: 42,
      memoryUsedBytes: 2.5 * 1024 * 1024 * 1024,
      memoryTotalBytes: 8 * 1024 * 1024 * 1024,
      loadAvg1m: 0.51,
    },
    {
      at: '2026-10-22T14:04:00Z',
      readBytesPerSec: 31 * 1024 * 1024,
      writeBytesPerSec: 18 * 1024 * 1024,
      readIops: 690,
      writeIops: 440,
      awaitMs: 1.9,
      psiSomeAvg10: 2.6,
      psiFullAvg10: 0.3,
      cpuPercent: 37,
      memoryUsedBytes: 2.4 * 1024 * 1024 * 1024,
      memoryTotalBytes: 8 * 1024 * 1024 * 1024,
      loadAvg1m: 0.45,
    },
    {
      at: '2026-10-22T14:05:00Z',
      readBytesPerSec: 28 * 1024 * 1024,
      writeBytesPerSec: 16 * 1024 * 1024,
      readIops: 640,
      writeIops: 410,
      awaitMs: 1.8,
      psiSomeAvg10: 2.4,
      psiFullAvg10: 0.3,
      cpuPercent: 34,
      memoryUsedBytes: 2.4 * 1024 * 1024 * 1024,
      memoryTotalBytes: 8 * 1024 * 1024 * 1024,
      loadAvg1m: 0.42,
    },
  ],
  accounts: [
    {
      accountId: 'acc-alice',
      username: 'alice',
      uid: 20014,
      readBytesPerSec: 14.2 * 1024 * 1024,
      writeBytesPerSec: 8.4 * 1024 * 1024,
      readIops: 310,
      writeIops: 195,
      memoryCurrentBytes: 620 * 1024 * 1024,
      memoryLimitMb: 1024,
      pidsCurrent: 38,
      pidsLimit: 128,
      cpuPercent: 28,
      statusLevel: 'ok',
    },
    {
      accountId: 'acc-omar',
      username: 'omar',
      uid: 20016,
      readBytesPerSec: 9.8 * 1024 * 1024,
      writeBytesPerSec: 5.2 * 1024 * 1024,
      readIops: 220,
      writeIops: 140,
      memoryCurrentBytes: 860 * 1024 * 1024,
      memoryLimitMb: 1024,
      pidsCurrent: 108,
      pidsLimit: 128,
      cpuPercent: 84,
      statusLevel: 'warn',
    },
    {
      accountId: 'acc-rania',
      username: 'rania',
      uid: 20010,
      readBytesPerSec: 4.0 * 1024 * 1024,
      writeBytesPerSec: 2.4 * 1024 * 1024,
      readIops: 110,
      writeIops: 75,
      memoryCurrentBytes: 1240 * 1024 * 1024,
      memoryLimitMb: 4096,
      pidsCurrent: 42,
      pidsLimit: 256,
      cpuPercent: 18,
      statusLevel: 'ok',
    },
  ],
}
