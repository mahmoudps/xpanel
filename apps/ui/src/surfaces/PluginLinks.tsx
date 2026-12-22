import { apiGet } from '../lib/api-client.ts'
import { useLiveResource } from '../lib/live-resource.ts'

export interface PluginLink {
  readonly plugin: string
  readonly id: string
  readonly name: string
  readonly group: string
  readonly uri: string
}

/** The links an administrator's plugins add to this account, in the server's order; null until they are read. */
export function usePluginLinks(): readonly PluginLink[] | null {
  const { data } = useLiveResource(signal =>
    apiGet<{ items: PluginLink[] }>('/api/account/plugins', { signal }).catch(() => ({ items: [] as PluginLink[] })))
  return data?.items ?? null
}

/** One plugin link with its icon; an address outside the panel opens in its own tab. */
export function PluginAnchor({ link, className }: { readonly link: PluginLink; readonly className?: string }) {
  const external = link.uri.startsWith('https://')
  return (
    <a href={link.uri} className={className} {...(external ? { target: '_blank', rel: 'noopener noreferrer' } : {})}>
      <img
        src={`/api/account/plugins/${encodeURIComponent(link.plugin)}/${encodeURIComponent(link.id)}/icon`}
        alt=""
        width={24}
        height={24}
        loading="lazy"
      />
      <span dir="auto">{link.name}</span>
    </a>
  )
}
