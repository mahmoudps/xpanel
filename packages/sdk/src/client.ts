import { accountOperations, serverOperations, mailboxOperations } from './operations.ts';

/** `account`: the xPanel account API (port 2083). `server`: the xWHM server API (port 2087). Mailbox clients use xMail on port 2096. */
export type Surface = 'account' | 'server' | 'mailbox';
export type Operations<S extends Surface> = S extends 'account'
  ? typeof accountOperations
  : S extends 'mailbox' ? typeof mailboxOperations : typeof serverOperations;
export type OperationId<S extends Surface> = keyof Operations<S> & string;
export type Operation = {
  readonly method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
  readonly path: string;
  readonly scope: string;
  readonly effect: 'read' | 'write' | 'destructive';
  readonly idempotent: boolean;
  readonly roles: readonly string[];
  readonly summary: string;
};

type ParamNames<P> = P extends `${string}{${infer N}}${infer R}` ? N | ParamNames<R> : never;
type PathOf<S extends Surface, Id extends OperationId<S>> = Operations<S>[Id] extends { path: infer P }
  ? P
  : never;
export type Page = { nextCursor?: string | null; [key: string]: unknown };
export type Query = Record<string, string | number | boolean | undefined>;
type Common = {
  query?: Query;
  body?: Record<string, unknown>;
  signal?: AbortSignal;
  /** Makes a `POST` or `PATCH` safe to repeat for a day, so it is retried like a read. */
  idempotencyKey?: string;
};
/** A call's arguments: `path` names every `{param}` of the operation's path. */
export type CallArgs<P> = [ParamNames<P>] extends [never]
  ? Common & { path?: undefined }
  : Common & { path: Record<ParamNames<P>, string | number> };
type ArgsTuple<P> = [ParamNames<P>] extends [never] ? [args?: CallArgs<P>] : [args: CallArgs<P>];

export type ClientOptions<S extends Surface> = {
  surface: S;
  /** For example `https://panel.example.com:2087`. */
  baseUrl: string;
  /** An API token (`xp_...`). It carries its issuer's role, narrowed by its scopes. */
  token: string;
  /** Retries of an idempotent call after 429, 502, 503, 504 or a network failure. Default 2. */
  retries?: number;
  /** Per attempt. Default 60000. */
  timeoutMs?: number;
  fetch?: typeof fetch;
};

/** An RFC 9457 problem the API answered, or a call whose outcome is unknown. */
export class XpanelApiError extends Error {
  override readonly name = 'XpanelApiError';
  /** The HTTP status; 0 when no answer came. */
  readonly status: number;
  /** A stable machine code, such as FORBIDDEN or VALIDATION. */
  readonly code: string;
  /** The whole problem body. */
  readonly problem: Record<string, unknown>;
  constructor(status: number, code: string, message: string, problem: Record<string, unknown> = {}) {
    super(message);
    this.status = status;
    this.code = code;
    this.problem = problem;
  }
  /** Field messages of a validation problem. */
  get fields(): Record<string, unknown> | undefined {
    return this.problem['fields'] as Record<string, unknown> | undefined;
  }
  /** False when the server is sure it changed nothing. */
  get stateChanged(): boolean | undefined {
    return this.problem['stateChanged'] as boolean | undefined;
  }
  /** True when a change may or may not have happened: read the state before trying again. */
  get unknownOutcome(): boolean {
    return this.problem['unknownOutcome'] === true;
  }
}

const RETRY_STATUS = new Set([429, 502, 503, 504]);

/** Fills `{param}` segments; a wildcard (`{rest}`, `{path}` at the end) keeps its slashes. */
export function fillPath(template: string, params: Record<string, string | number> = {}): string {
  return template.replace(/\{([^}]+)\}/g, (_, name: string) => {
    const raw = params[name];
    if (raw === undefined) throw new TypeError(`the path parameter ${name} is missing`);
    const value = String(raw);
    const wildcard = template.endsWith(`{${name}}`) && (name === 'rest' || name === 'path');
    const parts = wildcard ? value.split('/') : [value];
    if (parts.some((p) => p === '' || p === '.' || p === '..')) {
      throw new TypeError(`the path parameter ${name} must not be empty, . or ..`);
    }
    return parts.map(encodeURIComponent).join('/');
  });
}

function retryDelay(attempt: number, retryAfter: string | null): number {
  const seconds = retryAfter === null ? NaN : Number(retryAfter);
  if (Number.isFinite(seconds) && seconds >= 0) return Math.min(seconds, 30) * 1000;
  return Math.min(250 * 2 ** attempt, 4000);
}

export type Client<S extends Surface> = {
  readonly surface: S;
  operation<Id extends OperationId<S>>(id: Id): Operations<S>[Id];
  /** Calls one operation and answers its JSON body (the contract does not type bodies yet). */
  call<Id extends OperationId<S>>(id: Id, ...args: ArgsTuple<PathOf<S, Id>>): Promise<unknown>;
  /** Pages of a list that answers `nextCursor`; each next page asks with `cursor`. */
  pages<Id extends OperationId<S>>(id: Id, ...args: ArgsTuple<PathOf<S, Id>>): AsyncGenerator<Page>;
};

export function createClient<S extends Surface>(options: ClientOptions<S>): Client<S> {
  const table = ({ account: accountOperations, server: serverOperations, mailbox: mailboxOperations }[options.surface]) as unknown as Record<
    string,
    Operation
  >;
  const send = options.fetch ?? fetch;
  const base = options.baseUrl.replace(/\/+$/, '');
  const retries = options.retries ?? 2;
  const timeoutMs = options.timeoutMs ?? 60_000;

  function lookup(id: string): Operation {
    const op = table[id];
    if (!op) throw new TypeError(`${id} is not an operation of the ${options.surface} API`);
    return op;
  }

  async function call(id: string, args: Common & { path?: Record<string, string | number> } = {}) {
    const op = lookup(id);
    const url = new URL(base + fillPath(op.path, args.path));
    for (const [key, value] of Object.entries(args.query ?? {})) {
      if (value !== undefined) url.searchParams.set(key, String(value));
    }
    const headers: Record<string, string> = {
      authorization: `Bearer ${options.token}`,
      accept: 'application/json',
    };
    let body: string | undefined;
    if (op.method !== 'GET') {
      headers['content-type'] = 'application/json';
      body = JSON.stringify(args.body ?? {});
    }
    const keyed = args.idempotencyKey !== undefined && (op.method === 'POST' || op.method === 'PATCH');
    if (keyed) headers['idempotency-key'] = args.idempotencyKey as string;
    const repeatable = op.idempotent || keyed;
    for (let attempt = 0; ; attempt += 1) {
      const signals = [AbortSignal.timeout(timeoutMs), ...(args.signal ? [args.signal] : [])];
      let response: Response;
      let parsed: unknown;
      try {
        response = await send(url, {
          method: op.method, headers, body, signal: AbortSignal.any(signals),
          credentials: 'omit', redirect: 'error',
        });
        if (repeatable && attempt < retries && !args.signal?.aborted && RETRY_STATUS.has(response.status)) {
          await response.body?.cancel();
          await new Promise((r) => setTimeout(r, retryDelay(attempt, response.headers.get('retry-after'))));
          continue;
        }
        // Headers alone do not prove completion. A connection can close while the body
        // is still arriving, even after a successful status.
        const text = await response.text();
        try {
          parsed = text === '' ? null : JSON.parse(text);
        } catch (cause) {
          if (response.ok && response.headers.get('content-type')?.includes('application/json')) throw cause;
          parsed = text;
        }
      } catch {
        if (repeatable && attempt < retries && !args.signal?.aborted) {
          await new Promise((r) => setTimeout(r, retryDelay(attempt, null)));
          continue;
        }
        throw new XpanelApiError(0, 'NETWORK', `${id}: the response could not be verified`, {
          unknownOutcome: op.method !== 'GET',
        });
      }
      if (response.ok) return parsed;
      const problem = typeof parsed === 'object' && parsed !== null ? (parsed as Record<string, unknown>) : {};
      if (op.method !== 'GET' && (response.status === 408 || response.status >= 500) && problem['stateChanged'] !== false) {
        problem['unknownOutcome'] = true;
      }
      throw new XpanelApiError(
        response.status,
        typeof problem['code'] === 'string' ? problem['code'] : `HTTP_${response.status}`,
        typeof problem['detail'] === 'string' ? problem['detail'] : response.statusText,
        problem,
      );
    }
  }

  async function* pages(id: string, args: Common & { path?: Record<string, string | number> } = {}) {
    if (lookup(id).method !== 'GET') throw new TypeError(`${id} is not a list`);
    let cursor: string | undefined;
    do {
      const query = cursor === undefined ? args.query : { ...args.query, cursor };
      const page = (await call(id, { ...args, query })) as { nextCursor?: string | null };
      yield page;
      cursor = typeof page?.nextCursor === 'string' && page.nextCursor !== '' ? page.nextCursor : undefined;
    } while (cursor !== undefined);
  }

  return {
    surface: options.surface,
    operation: (id) => lookup(id) as never,
    call: call as Client<S>['call'],
    pages: pages as Client<S>['pages'],
  };
}
