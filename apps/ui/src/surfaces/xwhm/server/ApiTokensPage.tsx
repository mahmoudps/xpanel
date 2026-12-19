import { ApiAccessPanel } from '../../ApiAccess.tsx'
import { usePageIdentity, type WorkspacePageProps } from './shared.tsx'

export default function ApiTokensPage(props: WorkspacePageProps) {
  const { pageTitle, breadcrumbs } = usePageIdentity(props)
  return <ApiAccessPanel surface="server" header={{ title: pageTitle, breadcrumbs }} />
}
