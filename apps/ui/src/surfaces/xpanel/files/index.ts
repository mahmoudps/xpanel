import type { ComponentType } from 'react'
import { BackupWizardPage } from './BackupWizardPage.tsx'
import { DirectoryPrivacyPage } from './DirectoryPrivacyPage.tsx'
import { FileManagerPage } from './FileManagerPage.tsx'
import { FtpAccountsPage } from './FtpAccountsPage.tsx'
import { GitDeploymentsPage } from './GitDeploymentsPage.tsx'
import type { WorkspacePageProps } from './shared.tsx'
import { TrashPage } from './TrashPage.tsx'
import { WebDiskPage } from './WebDiskPage.tsx'

export const filePages: Record<string, ComponentType<WorkspacePageProps>> = {
  'file-manager': FileManagerPage,
  trash: TrashPage,
  'directory-privacy': DirectoryPrivacyPage,
  'web-disk': WebDiskPage,
  ftp: FtpAccountsPage,
  backup: BackupWizardPage,
  git: GitDeploymentsPage,
}

export {
  BackupWizardPage,
  DirectoryPrivacyPage,
  FileManagerPage,
  FtpAccountsPage,
  GitDeploymentsPage,
  TrashPage,
  WebDiskPage,
}
export type { WorkspacePageProps }
