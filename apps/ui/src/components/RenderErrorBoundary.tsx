import { Component, useEffect, useRef, type ReactNode } from 'react'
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
 * A render error or a code file that cannot load would otherwise unmount everything around it.
 * This shows the error in place of its children only, with a retry that renders them again and a
 * reload that fetches the page anew. It surrounds each page and each tab panel, so the navigation
 * and the other tabs keep working. Give it a `key` that changes on navigation so another page
 * starts clean.
 */
export class RenderErrorBoundary extends Component<RenderErrorBoundaryProps, RenderErrorBoundaryState> {
  override state: RenderErrorBoundaryState = { failed: false }

  static getDerivedStateFromError(): RenderErrorBoundaryState {
    return { failed: true }
  }

  override render(): ReactNode {
    return this.state.failed
      ? <RenderFailure onRetry={() => this.setState({ failed: false })} />
      : this.props.children
  }
}

function RenderFailure({ onRetry }: { readonly onRetry: () => void }) {
  const { t } = useI18n()
  const reload = useRef<HTMLButtonElement>(null)
  useEffect(() => {
    // The control in use disappeared with what failed; a tab that opened it keeps the focus.
    if (document.activeElement === document.body) reload.current?.focus()
  }, [])
  return (
    <div className="mx-auto max-w-2xl p-4 sm:p-6">
      <ErrorState
        title={t('states.renderFailedTitle')}
        message={t('states.renderFailedBody')}
        onRetry={onRetry}
        action={<Button ref={reload} size="sm" onClick={() => window.location.reload()}>{t('states.reloadPage')}</Button>}
      />
    </div>
  )
}
