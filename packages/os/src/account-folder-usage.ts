import { lstat, readdir } from 'node:fs/promises'
import { join } from 'node:path'

const MAX_FOLDER_SCAN_ENTRIES = 2000
const MAX_FOLDER_SCAN_DEPTH = 2
const MAX_FOLDER_ROWS = 12

export interface AccountFolderUsageItem {
  path: string
  sizeBytes: number
  sharePercent: number
  itemCount: number
}

export interface AccountFolderUsageReport {
  state: 'read' | 'unavailable'
  totalBytes: number | null
  truncated: boolean
  folders: AccountFolderUsageItem[]
}

/**
 * Computes a bounded top-level folder size breakdown for one account home directory,
 * rejecting symlinks at every traversal step via `lstat`.
 */
export async function scanAccountFolderUsage(homeDir: string): Promise<AccountFolderUsageReport> {
  let homeStat
  try {
    homeStat = await lstat(homeDir)
  } catch {
    return { state: 'unavailable', totalBytes: null, truncated: false, folders: [] }
  }
  if (homeStat.isSymbolicLink() || !homeStat.isDirectory()) {
    return { state: 'unavailable', totalBytes: null, truncated: false, folders: [] }
  }

  let visited = 0
  let truncated = false
  let rootFilesBytes = 0
  let rootFilesCount = 0
  let totalBytes = 0
  const buckets = new Map<string, { sizeBytes: number; itemCount: number }>()

  async function walk(currentDir: string, topFolder: string | null, depth: number): Promise<void> {
    if (visited >= MAX_FOLDER_SCAN_ENTRIES) {
      truncated = true
      return
    }
    let entries
    try {
      entries = await readdir(currentDir, { withFileTypes: true })
    } catch {
      return
    }
    for (const entry of entries) {
      if (visited >= MAX_FOLDER_SCAN_ENTRIES) {
        truncated = true
        return
      }
      visited++
      if (entry.isSymbolicLink()) continue
      const fullPath = join(currentDir, entry.name)
      let st
      try {
        st = await lstat(fullPath)
      } catch {
        continue
      }
      if (st.isSymbolicLink()) continue
      if (topFolder === null) {
        if (st.isFile()) {
          rootFilesBytes += st.size
          rootFilesCount++
          totalBytes += st.size
        } else if (st.isDirectory()) {
          if (!buckets.has(entry.name)) buckets.set(entry.name, { sizeBytes: 0, itemCount: 0 })
          if (depth < MAX_FOLDER_SCAN_DEPTH) {
            await walk(fullPath, entry.name, depth + 1)
          } else {
            truncated = true
          }
        }
      } else {
        const bucket = buckets.get(topFolder)!
        if (st.isFile()) {
          bucket.sizeBytes += st.size
          bucket.itemCount++
          totalBytes += st.size
        } else if (st.isDirectory()) {
          bucket.itemCount++
          if (depth < MAX_FOLDER_SCAN_DEPTH) {
            await walk(fullPath, topFolder, depth + 1)
          } else {
            truncated = true
          }
        }
      }
    }
  }

  await walk(homeDir, null, 0)

  const list = [...buckets.entries()].map(([name, info]) => ({
    path: `~/${name}`,
    sizeBytes: info.sizeBytes,
    itemCount: info.itemCount,
  }))
  if (rootFilesCount > 0) {
    list.push({ path: '~/(root files)', sizeBytes: rootFilesBytes, itemCount: rootFilesCount })
  }
  list.sort((a, b) => b.sizeBytes - a.sizeBytes || a.path.localeCompare(b.path))
  const capped = list.slice(0, MAX_FOLDER_ROWS).map(item => ({
    ...item,
    sharePercent: totalBytes > 0 ? Math.round((item.sizeBytes / totalBytes) * 1000) / 10 : 0,
  }))
  return { state: 'read', totalBytes, truncated, folders: capped }
}
