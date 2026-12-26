import { createContext, useCallback, useMemo, useState } from 'react'

export interface PageReads {
  /** True while the server does not answer a read of the page. */
  readonly fails: boolean
  readonly report: (read: string, fails: boolean) => void
}

/** The live reads of the page on screen. */
export const PageReadsContext = createContext<PageReads | null>(null)

/** Inside the header of a page one of whose reads fails: what stands there instead of a good state. */
export const HeaderReadFails = createContext<string | null>(null)

export function usePageReads(): PageReads {
  const [failing, setFailing] = useState<ReadonlySet<string>>(new Set<string>())
  const report = useCallback((read: string, fails: boolean) => {
    setFailing(current => {
      if (current.has(read) === fails) return current
      const next = new Set(current)
      if (fails) next.add(read)
      else next.delete(read)
      return next
    })
  }, [])
  const fails = failing.size > 0
  return useMemo(() => ({ fails, report }), [fails, report])
}
