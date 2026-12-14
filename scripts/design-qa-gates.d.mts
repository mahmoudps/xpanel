export interface StaticDesignMetrics {
  notReadCount: number;
  notObservedCount: number;
  importantCount: number;
  inlineStyleCount: number;
  rawHexCount: number;
  physicalCssViolations: number;
  namingViolations: number;
  rawSecondsConcatCount: number;
}

export interface StaticDesignViolation {
  gate: string;
  file: string;
  detail: string;
}

export interface StaticDesignResult {
  scope: string;
  gates: Record<string, boolean>;
  metrics: StaticDesignMetrics;
  violations: StaticDesignViolation[];
  passed: boolean;
}

export function scanStaticDesignCompliance(options?: {
  root?: string;
  scope?: 'ratchet' | 'strict' | 'design-system';
}): StaticDesignResult;

export function classifySpacingScale(
  pxValues: number[],
  allowed?: number[],
): { valid: boolean; offScale: number[] };

export function pickEffectiveTouchTarget(
  selfRect: { width: number; height: number } | null | undefined,
  labelRects?: readonly { width: number; height: number }[],
): { width: number; height: number } | null;

export function evaluateVisualBaseline(options: {
  baselinePath: string | null;
  screenshotBuffer: Buffer;
  updateBaselines?: boolean;
  strictG16?: boolean;
  pngModule: unknown;
  pixelmatchFn: unknown;
}): { passed: boolean; status: string; ratio?: number };

export function buildAuditUrl(
  baseUrl: string,
  route: string,
  locale: string,
  theme: string,
): string;

export function checkRouteNavigation(options: {
  expectedRoute: string;
  baseUrl: string;
  finalUrl: string;
  status: number;
}): { expectedPath: string; actualPath: string; unexpectedRedirect: boolean; ok: boolean };

export function runBrowserGates(options: {
  baseUrl: string;
  routes: readonly string[];
  baselinesDir?: string;
  updateBaselines?: boolean;
  outputDir?: string;
  strictG16?: boolean;
  storageState?: unknown;
  credentials?: { username: string; password: string; loginPath?: string };
}): Promise<unknown>;
