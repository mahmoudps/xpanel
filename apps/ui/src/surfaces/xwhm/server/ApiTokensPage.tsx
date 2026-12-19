import { LiveReadState, PageHeader } from '../../../components/index.ts'
import { ApiAccessPanel } from '../../ApiAccess.tsx'
import { usePageIdentity, type WorkspacePageProps } from './shared.tsx'

export default function ApiTokensPage(props: WorkspacePageProps) {
  const { pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  return (
    <div className="space-y-6">
      <PageHeader title={pageTitle} breadcrumbs={breadcrumbs} statusPill={<LiveReadState state={capabilityState} />} />
      <ApiAccessPanel surface="server" />
    </div>
  )
}
