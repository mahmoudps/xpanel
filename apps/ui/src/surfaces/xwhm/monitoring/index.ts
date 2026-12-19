import { lazy, type ComponentType } from 'react'
import type { WorkspacePageProps } from './types.ts'

const DashboardPage = lazy(() => import('./DashboardPage.tsx'))
const JobsPage = lazy(() => import('./JobsPage.tsx'))
const AuditLogPage = lazy(() => import('./AuditLogPage.tsx'))
const SupportPage = lazy(() => import('./SupportPage.tsx'))
const ServerHealthPage = lazy(() => import('./ServerHealthPage.tsx'))
const AlertsPage = lazy(() => import('./AlertsPage.tsx'))
const RepairCenterPage = lazy(() => import('./RepairCenterPage.tsx'))
const PerformanceHistoryPage = lazy(() => import('./PerformanceHistoryPage.tsx'))
const TrafficMonitorPage = lazy(() => import('./TrafficMonitorPage.tsx'))
const IoMonitorPage = lazy(() => import('./IoMonitorPage.tsx'))
const ResourceLimitsPage = lazy(() => import('./ResourceLimitsPage.tsx'))
const ProcessesPage = lazy(() => import('./ProcessesPage.tsx'))
const DiskUsagePage = lazy(() => import('./DiskUsagePage.tsx'))
const LogsPage = lazy(() => import('./LogsPage.tsx'))
const WebStatusPage = lazy(() => import('./WebStatusPage.tsx'))
const ServerInformationPage = lazy(() => import('./ServerInformationPage.tsx'))
const PerformanceBenchmarkPage = lazy(() => import('./PerformanceBenchmarkPage.tsx'))

export const whmMonitoringPages: Record<string, ComponentType<WorkspacePageProps>> = {
  dashboard: DashboardPage,
  jobs: JobsPage,
  'audit-log': AuditLogPage,
  support: SupportPage,
  'server-health': ServerHealthPage,
  alerts: AlertsPage,
  'repair-center': RepairCenterPage,
  'performance-history': PerformanceHistoryPage,
  'traffic-monitor': TrafficMonitorPage,
  'io-monitor': IoMonitorPage,
  'resource-limits': ResourceLimitsPage,
  processes: ProcessesPage,
  'disk-usage': DiskUsagePage,
  logs: LogsPage,
  'web-status': WebStatusPage,
  'server-information': ServerInformationPage,
  'performance-benchmark': PerformanceBenchmarkPage,
}

export type { WorkspacePageProps } from './types.ts'
