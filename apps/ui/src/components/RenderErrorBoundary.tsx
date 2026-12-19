import { Component, type ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'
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

  override render(): ReactNode {
    return this.state.failed ? <RenderFailure /> : this.props.children
  }
}

function RenderFailure() {
  const { t } = useI18n()
  return (
    <div className="mx-auto max-w-2xl p-4 sm:p-6">
      <ErrorState
        message={t('states.errorDefaultBody')}
        action={<Button autoFocus onClick={() => window.location.reload()}>{t('states.reloadPage')}</Button>}
      />
    </div>
  )
}
