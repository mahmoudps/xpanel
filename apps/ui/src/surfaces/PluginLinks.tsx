import { apiGet } from '../lib/api-client.ts'
import { useAuth } from '../lib/auth-context.tsx'
import { useLiveResource } from '../lib/live-resource.ts'
import { isLimitedMember } from '../lib/member-role.ts'

export interface PluginLink {
  readonly plugin: string
  readonly id: string
  readonly name: string
  readonly group: string
  readonly uri: string
}

/** The links an administrator's plugins add to this account, in the server's order; null until they are read. A team member reads them as administrator only. */
export function usePluginLinks(): readonly PluginLink[] | null {
  const { principal } = useAuth()
  const { data } = useLiveResource(async signal =>
    isLimitedMember(principal) ? { items: [] } : apiGet<{ items: PluginLink[] }>('/api/account/plugins', { signal }).catch(() => ({ items: [] as PluginLink[] })))
  return data?.items ?? null
}

/** One plugin link with its icon, in a box of its own with `iconClassName`; an address outside the panel opens in its own tab. */
export function PluginAnchor({ link, className, iconClassName = 'contents' }: { readonly link: PluginLink; readonly className?: string; readonly iconClassName?: string }) {
  const external = link.uri.startsWith('https://')
  return (
    <a href={link.uri} className={className} {...(external ? { target: '_blank', rel: 'noopener noreferrer' } : {})}>
      <span className={iconClassName}>
        <img
          src={`/api/account/plugins/${encodeURIComponent(link.plugin)}/${encodeURIComponent(link.id)}/icon`}
          alt=""
          width={24}
          height={24}
          loading="lazy"
        />
      </span>
      <span dir="auto">{link.name}</span>
    </a>
  )
}
