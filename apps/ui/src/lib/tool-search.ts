import { toAsciiDigits } from './formatters.ts'

// Normalize only the index and query. Displayed labels, routes and IDs stay unchanged.
export function normalizeToolSearch(text: string): string {
  return toAsciiDigits(text.normalize('NFKD').toLowerCase())
    .replace(/[\p{M}\u0640\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069]/gu, '')
    .replace(/ٱ/g, 'ا')
    .replace(/ى/g, 'ي')
    .replace(/ة/g, 'ه')
    .replace(/[^\p{L}\p{N}]+/gu, ' ')
    .trim()
}

export function matchesToolSearch(text: string, query: string): boolean {
  // Keep the order and separators in a pasted path. Matching its words across
  // unrelated section and tool labels could select a different destination.
  const path = query.trim()
  if (path.startsWith('/')) return text.toLowerCase().includes(path.toLowerCase())
  const needle = normalizeToolSearch(query)
  if (!needle) return text.includes(query.trim())
  const index = normalizeToolSearch(text)
  return needle.split(' ').every(term => index.includes(term))
}
