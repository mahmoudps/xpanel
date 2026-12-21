import { AlertingWorkspace } from '../../alerting/AlertingWorkspace.tsx'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useWhmPageMeta } from './hooks.ts'
import type { WorkspacePageProps } from './types.ts'

export default function AlertsPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { principal } = useAuth()
  return <AlertingWorkspace scope={principal?.kind === 'root' ? 'server' : 'reseller'} title={title} breadcrumbs={breadcrumbs} />
}
