import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
// @ts-expect-error: the generator is a plain script without types.
import { render } from '../scripts/generate.mjs';
import { createClient, fillPath, XpanelApiError } from '../src/index.ts';

type Seen = { url: string; method: string; headers: Record<string, string>; body: string | undefined };

function fakeFetch(answers: Array<Response | Error>) {
  const seen: Seen[] = [];
  const fn = (async (url: URL, init: RequestInit) => {
    seen.push({
      url: String(url),
      method: String(init.method),
      headers: init.headers as Record<string, string>,
      body: init.body as string | undefined,
    });
    const next = answers.shift();
    if (!next) throw new Error('no answer left');
    if (next instanceof Error) throw next;
    return next;
  }) as unknown as typeof fetch;
  return { fn, seen };
}

const json = (status: number, body: unknown, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json', ...headers } });

test('the generated operations match the published OpenAPI documents', () => {
  assert.equal(readFileSync(new URL('../src/operations.ts', import.meta.url), 'utf8'), render());
});

test('a call fills its path, sends the token and answers the body', async () => {
  const { fn, seen } = fakeFetch([json(200, { username: 'alice' })]);
  const xwhm = createClient({ surface: 'server', baseUrl: 'https://panel.example.test:2087/', token: 'xp_t', fetch: fn });
  const account = (await xwhm.call('accounts.get', { path: { id: 'alice' } })) as { username: string };
  assert.equal(account.username, 'alice');
  assert.equal(seen[0]?.url, 'https://panel.example.test:2087/api/accounts/alice');
  assert.equal(seen[0]?.headers['authorization'], 'Bearer xp_t');
  assert.equal(seen[0]?.method, 'GET');
  assert.equal(seen[0]?.body, undefined);
});

test('only an idempotent call is retried', async () => {
  const busy = () => json(503, { code: 'SERVICE_UNAVAILABLE', detail: 'busy' }, { 'retry-after': '0' });
  const read = fakeFetch([busy(), new TypeError('reset'), json(200, { accounts: [] })]);
  const xwhm = createClient({ surface: 'server', baseUrl: 'https://h:2087', token: 't', fetch: read.fn });
  assert.deepEqual(await xwhm.call('accounts.list'), { accounts: [] });
  assert.equal(read.seen.length, 3);

  const write = fakeFetch([json(503, { code: 'SERVICE_UNAVAILABLE', detail: 'busy', unknownOutcome: true })]);
  const writer = createClient({ surface: 'server', baseUrl: 'https://h:2087', token: 't', fetch: write.fn });
  await assert.rejects(
    writer.call('accounts.bulk_owner', { body: { accounts: ['alice'], owner: 'root' } }),
    (err: unknown) => err instanceof XpanelApiError && err.status === 503 && err.unknownOutcome,
  );
  assert.equal(write.seen.length, 1);
  assert.equal(write.seen[0]?.body, JSON.stringify({ accounts: ['alice'], owner: 'root' }));
});

test('a problem becomes a typed error', async () => {
  const { fn } = fakeFetch([
    json(400, { code: 'VALIDATION', detail: 'bad name', stateChanged: false, fields: { name: 'too long' } }),
  ]);
  const client = createClient({ surface: 'account', baseUrl: 'https://h:2083', token: 't', fetch: fn });
  await assert.rejects(client.call('accounts.list'), (err: unknown) => {
    assert.ok(err instanceof XpanelApiError);
    assert.equal(err.code, 'VALIDATION');
    assert.equal(err.message, 'bad name');
    assert.equal(err.stateChanged, false);
    assert.deepEqual(err.fields, { name: 'too long' });
    return true;
  });
});

test('pages follow nextCursor', async () => {
  const { fn, seen } = fakeFetch([json(200, { entries: [1], nextCursor: 'c2' }), json(200, { entries: [2], nextCursor: null })]);
  const xwhm = createClient({ surface: 'server', baseUrl: 'https://h:2087', token: 't', fetch: fn });
  const pages = [];
  for await (const page of xwhm.pages('audit.get', { query: { limit: 1 } })) pages.push(page);
  assert.equal(pages.length, 2);
  assert.equal(seen[1]?.url, 'https://h:2087/api/audit?limit=1&cursor=c2');
});

test('a path parameter cannot leave its segment', () => {
  assert.equal(fillPath('/api/files/{rest}', { rest: 'a b/c' }), '/api/files/a%20b/c');
  assert.equal(fillPath('/api/accounts/{id}', { id: 'a/b' }), '/api/accounts/a%2Fb');
  assert.throws(() => fillPath('/api/files/{rest}', { rest: 'a/../b' }));
  assert.throws(() => fillPath('/api/accounts/{id}', { id: '..' }));
  assert.throws(() => fillPath('/api/accounts/{id}', {}));
});

test('operation ids and path parameters are checked by the compiler', () => {
  const client = createClient({ surface: 'account', baseUrl: 'https://h:2083', token: 't', fetch: fakeFetch([]).fn });
  assert.equal(client.operation('accounts.get').path, '/api/accounts/{id}');
  if (Math.random() > 2) {
    // @ts-expect-error: not an operation of the account API.
    void client.call('resellers.list');
    // @ts-expect-error: the path names {id}.
    void client.call('accounts.get');
  }
});
