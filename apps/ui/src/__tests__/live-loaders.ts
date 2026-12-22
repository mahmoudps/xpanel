import type { LiveResource } from '../lib/live-resource.ts'

type Loader = (signal: AbortSignal) => Promise<unknown>

// The loaders a render asked for, in call order, and the outcomes the next render gets.
const state: { loaders: Loader[]; results: LiveResource<unknown>[] } = { loaders: [], results: [] }

const pending: LiveResource<unknown> = { data: null, loading: true, error: null, stale: false, reload: async () => {}, apply: () => {} }

/**
 * A `useLiveResource` that records each view's real loader and returns the outcome
 * `renderLoaded` measured for it. Use it from a `vi.mock` factory:
 * `vi.mock('../lib/live-resource.ts', async (original) =>
 *   (await import('./live-loaders.ts')).withRecordedLoaders(await original()))`.
 */
export function withRecordedLoaders<M extends object>(original: M): M {
  return {
    ...original,
    useLiveResource: (loader: Loader) => {
      const index = state.loaders.push(loader) - 1
      return state.results[index] ?? pending
    },
  }
}

/** Renders once to collect the loaders, runs them, then renders again with what they returned or threw. */
export async function renderLoaded(render: () => string): Promise<string> {
  state.loaders = []
  state.results = []
  render()
  const loaders = state.loaders
  state.results = await Promise.all(
    loaders.map(loader =>
      loader(new AbortController().signal).then(
        (data): LiveResource<unknown> => ({ ...pending, data, loading: false }),
        (err: unknown): LiveResource<unknown> => ({
          ...pending,
          loading: false,
          error: err instanceof Error ? err : new Error(String(err)),
        }),
      ),
    ),
  )
  state.loaders = []
  return render()
}
