import { Component, type ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { ErrorState } from './ErrorState.tsx'

interface RenderErrorBoundaryProps {
  readonly children: ReactNode
}

interface RenderErrorBoundaryState {
  readonly failed: boolean
}

/**
 * A render error or a code file that cannot load would otherwise unmount the whole app and
 * leave a blank page. This shows the error in place, with a reload that fetches the page anew.
 * Give it a `key` that changes on navigation so another page starts clean.
 */
export class RenderErrorBoundary extends Component<RenderErrorBoundaryProps, RenderErrorBoundaryState> {
  override state: RenderErrorBoundaryState = { failed: false }

  static getDerivedStateFromError(): RenderErrorBoundaryState {
    return { failed: true }
  }

  override componentDidCatch(error: unknown): void {
    console.error('A page failed to render', error)
  }

  override render(): ReactNode {
    return this.state.failed ? <RenderFailure /> : this.props.children
  }
}

function RenderFailure() {
  const { t } = useI18n()
  return (
    <div className="p-6">
      <ErrorState message={t('states.errorDefaultBody')} onRetry={() => window.location.reload()} />
    </div>
  )
}
