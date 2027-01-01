/** Why this browser cannot be added; the words are in `alertChannels.cannot`. */
export type PushObstacle = 'insecure' | 'unsupported' | 'homeScreen' | 'blocked' | 'dismissed' | 'refused'

/** What the server needs to reach this browser. */
export interface BrowserSubscription {
  readonly endpoint: string
  readonly p256dh: string
  readonly auth: string
  readonly label: string
}

export class PushRefused extends Error {
  readonly obstacle: PushObstacle
  constructor(obstacle: PushObstacle) {
    super(obstacle)
    this.obstacle = obstacle
  }
}

/** An iPad names itself a Mac, but no Mac has a touch screen. */
function appleSystem(agent: string, touchPoints: number): string | null {
  if (/iPhone|iPod/.test(agent)) return 'iPhone'
  if (/iPad/.test(agent) || (/Macintosh/.test(agent) && touchPoints > 1)) return 'iPad'
  return /Macintosh/.test(agent) ? 'macOS' : null
}

/** What stands in the way before the browser is asked, or null. */
export function pushObstacle(w: Window & typeof globalThis = window): PushObstacle | null {
  if (!w.isSecureContext) return 'insecure'
  const { userAgent, maxTouchPoints } = w.navigator
  if (!('serviceWorker' in w.navigator && 'PushManager' in w && 'Notification' in w)) {
    const system = appleSystem(userAgent, maxTouchPoints)
    return system === 'iPhone' || system === 'iPad' ? 'homeScreen' : 'unsupported'
  }
  return w.Notification.permission === 'denied' ? 'blocked' : null
}

const BROWSERS: readonly (readonly [RegExp, string])[] = [
  [/\bEdg/, 'Edge'], [/\bOPR\//, 'Opera'], [/\bSamsungBrowser\//, 'Samsung Internet'], [/\b(Firefox|FxiOS)\//, 'Firefox'],
  [/\b(Chrome|CriOS)\//, 'Chrome'], [/\bSafari\//, 'Safari'],
]
const SYSTEMS: readonly (readonly [RegExp, string])[] = [
  [/Android/, 'Android'], [/Windows/, 'Windows'], [/CrOS/, 'ChromeOS'], [/Linux/, 'Linux'],
]

/** The browser and its system by their own names, which need no translation. */
export function browserLabel(agent: string, touchPoints = 0): string {
  const named = (list: typeof BROWSERS) => list.find(([pattern]) => pattern.test(agent))?.[1]
  const label = [named(BROWSERS), appleSystem(agent, touchPoints) ?? named(SYSTEMS)].filter(Boolean).join(' · ')
  return label || agent.slice(0, 64) || 'Browser'
}

function sameKey(saved: ArrayBuffer | null, key: Uint8Array): boolean {
  const bytes = new Uint8Array(saved ?? new ArrayBuffer(0))
  return bytes.length === key.length && bytes.every((byte, i) => byte === key[i])
}

/**
 * Asks for permission and subscribes this browser. The question comes first, while the click still
 * counts; `serverKey` reads the server's public key.
 */
export async function subscribeBrowser(serverKey: () => Promise<string>): Promise<BrowserSubscription> {
  const permission = await Notification.requestPermission()
  if (permission !== 'granted') throw new PushRefused(permission === 'denied' ? 'blocked' : 'dismissed')
  const key = Uint8Array.from(atob((await serverKey()).replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0))
  let keys: PushSubscriptionJSON
  try {
    await navigator.serviceWorker.register('/alert-worker.js')
    const { pushManager } = await navigator.serviceWorker.ready
    let current = await pushManager.getSubscription()
    // One made for another key, such as before the server was rebuilt, can no longer be sent to.
    if (current && !sameKey(current.options.applicationServerKey, key)) {
      await current.unsubscribe()
      current = null
    }
    current ??= await pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key })
    keys = current.toJSON()
  } catch {
    throw new PushRefused('refused')
  }
  return {
    endpoint: keys.endpoint ?? '',
    p256dh: keys.keys?.p256dh ?? '',
    auth: keys.keys?.auth ?? '',
    label: browserLabel(navigator.userAgent, navigator.maxTouchPoints),
  }
}
