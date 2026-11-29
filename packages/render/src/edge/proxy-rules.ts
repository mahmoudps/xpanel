import { assertProxyOptions, MANAGEMENT_BACKEND_PORTS, MANAGEMENT_PUBLIC_PORTS } from '@xpanel/core'
import type { ProxyOptions, ServerSettings } from '@xpanel/core'
import { block, extras } from './nginx-syntax.ts'
import { assertBackendPort, classifyIp, formatCidr, parseCidr, parseUpstream } from './validate.ts'

/** One reverse proxy rule of a site (NGINX Reverse Proxy Manager or account proxy project). */
export interface ProxyRule {
  /** '/' replaces the site; any other path keeps the rest of the site on its backend */
  path: string
  /** http(s)://host[:port] without a path: the upstream receives the request path unchanged */
  target: string
  options: ProxyOptions
  /** Validated public IP pinned at save time so nginx never re-resolves hostname targets dynamically. */
  pinnedAddress?: string
}

export type ProxyRuleRefusal = 'invalid' | 'loopback' | 'forbidden_range' | 'panel_port' | 'resolver_unavailable' | 'unpinned_hostname'
export const PROXY_RULE_PATH = /^\/(?:[a-z0-9][a-z0-9._-]{0,62}(?:\/[a-z0-9][a-z0-9._-]{0,62}){0,3})?$/
const APP_FRONT_SOCKET_RE = /^\/run\/xpanel-app-proxy\/[a-z][a-z0-9]{0,15}-[a-z0-9][a-z0-9-]{0,31}\.sock$/

/** Resolver addresses for the nginx directive; a block or an unreadable entry would fail the configuration test of every site. */
const usableResolvers = (settings: ServerSettings): string[] => {
  try { const list = (extras(settings).resolvers ?? []).map(entry => formatCidr(parseCidr(entry, 'resolver'))); return list.some(entry => entry.includes('/')) ? [] : list } catch { return [] }
}
const panelPorts = (settings: ServerSettings): number[] => [settings.panelPort, assertBackendPort(settings), settings.backendTlsPort, ...MANAGEMENT_PUBLIC_PORTS, ...MANAGEMENT_BACKEND_PORTS]

export interface ProxyRuleEvalOptions {
  loopbackPortSockets?: Readonly<Record<number, string>>
  pinnedAddress?: string
  requirePinnedNames?: boolean
}

/**
 * Why a target may not be proxied, or null. Owned loopback app ports route through their root-owned
 * front socket rather than raw loopback TCP; panel ports are always refused.
 */
export const proxyRuleRefusal = (
  target: unknown,
  settings: ServerSettings,
  opts?: ProxyRuleEvalOptions,
): ProxyRuleRefusal | null => {
  let upstream: ReturnType<typeof parseUpstream>
  try { upstream = parseUpstream(target, 'proxy rule target') } catch { return 'invalid' }
  if (upstream.path) return 'invalid'
  if (upstream.addressClass === 'forbidden') return 'forbidden_range'
  if (panelPorts(settings).includes(upstream.port)) return 'panel_port'
  if (upstream.addressClass === 'loopback') {
    const sock = opts?.loopbackPortSockets?.[upstream.port]
    return upstream.scheme === 'http' && typeof sock === 'string' && APP_FRONT_SOCKET_RE.test(sock) ? null : 'loopback'
  }
  if (upstream.hostKind === 'name') {
    if (opts?.pinnedAddress !== undefined) {
      try { return classifyIp(opts.pinnedAddress) === 'public' ? null : 'forbidden_range' } catch { return 'forbidden_range' }
    }
    if (opts?.requirePinnedNames) return 'unpinned_hostname'
    return !usableResolvers(settings).length ? 'resolver_unavailable' : null
  }
  return null
}

interface Locations { paths: string[]; root: string[] | null }
export interface ProxyRuleTarget { url: string; tls: boolean; options: ProxyOptions; pre?: string[]; host?: string; sslName?: string }

const ruleTarget = (rule: ProxyRule, settings: ServerSettings, loopbackPortSockets?: Readonly<Record<number, string>>): ProxyRuleTarget => {
  const upstream = parseUpstream(rule.target, 'proxy rule target'), options = assertProxyOptions(rule.options), tls = upstream.scheme === 'https'
  if (upstream.addressClass === 'loopback') {
    const socket = loopbackPortSockets![upstream.port]!
    return { url: `http://unix:${socket}:`, tls: false, options }
  }
  if (upstream.hostKind === 'ip') return { url: upstream.url, tls, options }
  if (rule.pinnedAddress) {
    const ipLit = rule.pinnedAddress.includes(':') ? `[${rule.pinnedAddress}]` : rule.pinnedAddress
    const defaultPort = tls ? 443 : 80
    const url = `${upstream.scheme}://${ipLit}:${upstream.port}`
    const upstreamHost = upstream.port === defaultPort ? upstream.host : `${upstream.host}:${upstream.port}`
    return {
      url,
      tls,
      options,
      ...(options.hostHeader === 'upstream' ? { host: upstreamHost } : {}),
      ...(tls ? { sslName: upstream.host } : {}),
    }
  }
  return { url: upstream.url + '$request_uri', tls, options, pre: [`resolver ${usableResolvers(settings).map(entry => entry.includes(':') ? `[${entry}]` : entry).join(' ')} valid=300s;`, 'resolver_timeout 5s;'] }
}

/**
 * Adds a site's rules to its application locations. A rule the server no longer admits, or a path something else
 * already answers, is left out with a comment: a duplicate location would fail the configuration test of every site.
 */
export const withProxyRules = (
  apps: Locations,
  served: readonly string[],
  rules: readonly ProxyRule[] | undefined,
  settings: ServerSettings,
  locate: (target: ProxyRuleTarget, at: string) => string[],
  opts?: { loopbackPortSockets?: Readonly<Record<number, string>>; requirePinnedNames?: boolean },
): Locations => {
  const taken = new Set([...served, ...apps.paths].map(line => line.trim()))
  let root = apps.root
  const paths = [...apps.paths]
  for (const rule of rules ?? []) {
    const refusal = PROXY_RULE_PATH.test(rule.path)
      ? proxyRuleRefusal(rule.target, settings, {
        loopbackPortSockets: opts?.loopbackPortSockets,
        ...(rule.pinnedAddress !== undefined ? { pinnedAddress: rule.pinnedAddress } : {}),
        requirePinnedNames: opts?.requirePinnedNames,
      })
      : 'invalid'
    const heads = [`location = ${rule.path} {`, `location ^~ ${rule.path}/ {`]
    if (refusal || (rule.path === '/' ? root : heads.some(head => taken.has(head)))) { paths.push(`# proxy rule skipped: ${PROXY_RULE_PATH.test(rule.path) ? rule.path : 'invalid path'} (${refusal ?? 'path already served'})`); continue }
    if (rule.path === '/') root = locate(ruleTarget(rule, settings, opts?.loopbackPortSockets), '/')
    else paths.push(...block(`location = ${rule.path}`, [`return 308 ${rule.path}/$is_args$args;`]), ...locate(ruleTarget(rule, settings, opts?.loopbackPortSockets), rule.path))
  }
  return { paths, root }
}
