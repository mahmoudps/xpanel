export const UI_LOCALES_DIR: string
export const UI_SOURCE_DIR: string
export function flattenLocaleMessages(tree: unknown, prefix?: string, out?: Record<string, unknown>): Record<string, unknown>
export function extractStaticTranslationKeys(source: string): Set<string>
export function extractNamespaceKeyReferences(source: string, namespaces: ReadonlySet<string>): { keys: Set<string>; prefixes: Set<string> }
export function findArabicInCode(source: string): { text: string; line: number }[]
export function findLocaleTextBranches(source: string): { text: string; line: number }[]
export function checkCatalogPair(enFlat: Record<string, unknown>, arFlat: Record<string, unknown>): string[]
export function checkI18nCatalog(root?: string): {
  passed: boolean
  namespaceCount?: number
  enKeyCount?: number
  arKeyCount?: number
  usedKeyCount?: number
  errors: string[]
}
