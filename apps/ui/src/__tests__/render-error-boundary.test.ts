import type { ReactElement } from 'react'
import { describe, expect, it } from 'vitest'
import { RenderErrorBoundary } from '../components/RenderErrorBoundary.tsx'

describe('RenderErrorBoundary', () => {
  it('renders the page until it fails, then the error in its place', () => {
    const boundary = new RenderErrorBoundary({ children: 'page' })
    expect(boundary.render()).toBe('page')
    boundary.state = RenderErrorBoundary.getDerivedStateFromError()
    const failure = boundary.render() as ReactElement
    expect(failure).not.toBe('page')
    expect(typeof failure.type).toBe('function')
  })
})
