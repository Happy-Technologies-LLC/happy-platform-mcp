// Update-set / application pickers and batch failures against a local fake
// ServiceNow. The fake models the real UI picker: state lives in a cookie
// session, a request without the session cookie lands in a fresh session, and
// the legacy preferences endpoint answers HTTP 400 (observed on live instances).
import http from 'node:http';
import { afterEach, describe, expect, jest, test } from '@jest/globals';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { ServiceNowClient } from '../src/servicenow-client.js';
import { collectBatchCreateSuppliedIds, collectSuppliedSysIds } from '../src/bulk-limits.js';
import { createMcpServer } from '../src/mcp-server-consolidated.js';

const SET_A = 'a'.repeat(32);
const SET_DEFAULT = 'd'.repeat(32);
const APP_X = 'b'.repeat(32);

const USER_ID = 'c'.repeat(32);

async function fakeServiceNow({ ignorePickerWrites = false, failPickerWrites = false, failPrefWrites = false, batchFailAt = null, undeletable = [], seedPrefs = [], createIds = null, failWith = 403 } = {}) {
  // The update set picker stores a per-user preference, so it persists across UI
  // sessions. The application picker only changes the cookie session (observed on a
  // live instance): a fresh session starts in the scope held by the user preference
  // apps.current_app, which this fake keeps in the sys_user_preference table.
  const user = { updateSet: { sysId: SET_DEFAULT, name: 'Default' } };
  const sessionApps = new Map();
  const prefs = [...seedPrefs];
  const deleted = [];
  const requests = [];
  let nextSession = 0;
  let created = 0;
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', (chunk) => { body += chunk; });
    req.on('end', () => {
      const url = new URL(req.url, 'http://fake');
      requests.push({ method: req.method, path: url.pathname, cookie: req.headers.cookie || null });
      const json = (status, payload, headers = {}) => {
        res.writeHead(status, { 'content-type': 'application/json', ...headers });
        res.end(JSON.stringify(payload));
      };
      const session = user;
      const cookie = req.headers.cookie || '';
      const startApp = () => prefs.find((p) => p.name === 'apps.current_app' && p.user === USER_ID)?.value || 'global';

      if (req.method === 'GET' && url.pathname === '/') {
        const id = `s${++nextSession}`;
        res.writeHead(200, { 'content-type': 'text/html', 'set-cookie': `JSESSIONID=${id}; Path=/; HttpOnly` });
        res.end('<html></html>');
        return;
      }
      if (url.pathname === '/api/now/ui/preferences/sys_update_set' || url.pathname === '/api/now/ui/preferences/apps.current') {
        json(400, { error: { message: 'Requested URI does not represent any resource' } });
        return;
      }
      if (url.pathname === '/api/now/ui/concoursepicker/updateset') {
        if (req.method === 'GET') return json(200, { result: { current: session.updateSet } });
        if (failPickerWrites) return json(500, { error: { message: 'picker unavailable' } });
        if (!ignorePickerWrites) {
          const { sysId, name } = JSON.parse(body);
          session.updateSet = { sysId, name };
        }
        return json(200, { result: { success: true } });
      }
      if (url.pathname === '/api/now/ui/concoursepicker/application') {
        if (req.method === 'GET') {
          return json(200, { result: { current: sessionApps.get(cookie) ?? startApp(), list: [{ sysId: 'global', name: 'Global' }, { sysId: APP_X, name: 'App X' }] } });
        }
        if (!ignorePickerWrites) sessionApps.set(cookie, JSON.parse(body).app_id);
        return json(200, { result: { app_id: sessionApps.get(cookie) } });
      }
      if (req.method === 'GET' && url.pathname === '/api/now/ui/user/current_user') {
        return json(200, { result: { user_sys_id: USER_ID, user_name: 'admin' } });
      }
      if (url.pathname.startsWith('/api/now/table/sys_user_preference')) {
        if (req.method === 'GET' && url.pathname !== '/api/now/table/sys_user_preference') {
          const row = prefs.find((p) => p.sys_id === url.pathname.split('/').pop());
          return row ? json(200, { result: row }) : json(404, { error: { message: 'No Record found' } });
        }
        if (req.method === 'GET') {
          const query = url.searchParams.get('sysparm_query') || '';
          const wanted = Object.fromEntries(query.split('^').map((part) => part.split('=')));
          let rows = prefs.filter((p) => p.name === wanted.name && p.user === wanted.user);
          // Without an explicit order the instance returns rows in an arbitrary order
          // (the oldest first here).
          rows = query.includes('ORDERBYDESCsys_updated_on')
            ? [...rows].sort((a, b) => String(b.sys_updated_on).localeCompare(String(a.sys_updated_on)))
            : [...rows].sort((a, b) => String(a.sys_updated_on).localeCompare(String(b.sys_updated_on)));
          return json(200, { result: rows.slice(0, Number(url.searchParams.get('sysparm_limit')) || rows.length) });
        }
        if (failPrefWrites) return json(403, { error: { message: 'ACL denied' } });
        if (req.method === 'POST') {
          const row = { sys_id: `f${prefs.length}`.padEnd(32, '0'), ...JSON.parse(body) };
          prefs.push(row);
          return json(201, { result: row });
        }
        if (req.method === 'PUT' || req.method === 'PATCH') {
          const row = prefs.find((p) => p.sys_id === url.pathname.split('/').pop());
          Object.assign(row, JSON.parse(body));
          return json(200, { result: row });
        }
      }
      if (req.method === 'GET' && url.pathname === `/api/now/table/sys_update_set/${SET_A}`) {
        return json(200, { result: { sys_id: SET_A, name: 'Story set' } });
      }
      if (req.method === 'GET' && url.pathname === '/api/now/table/sys_scope/global') {
        return json(200, { result: { sys_id: 'global', name: 'Global', scope: 'global' } });
      }
      if (req.method === 'GET' && url.pathname === `/api/now/table/sys_app/${APP_X}`) {
        return json(200, { result: { sys_id: APP_X, name: 'App X', scope: 'x_app' } });
      }
      if (req.method === 'POST' && url.pathname === '/api/now/table/incident') {
        created += 1;
        if (batchFailAt === created) {
          if (failWith === 'drop') { res.socket.destroy(); return; }
          return json(failWith, { error: { message: failWith === 403 ? 'ACL denied' : 'instance error' } });
        }
        const supplied = body ? JSON.parse(body).sys_id : undefined;
        const sysId = createIds ? createIds(created, supplied) : (supplied ?? String(created).padStart(32, '0'));
        return json(201, { result: { sys_id: sysId } });
      }
      if (req.method === 'DELETE' && url.pathname.startsWith('/api/now/table/incident/')) {
        const id = url.pathname.split('/').pop();
        if (undeletable.includes(id)) return json(403, { error: { message: 'ACL denied on delete' } });
        deleted.push(id);
        res.writeHead(204);
        res.end();
        return;
      }
      if (req.method === 'PATCH' || req.method === 'PUT') {
        if (url.pathname.startsWith('/api/now/table/incident/')) {
          return batchFailAt ? json(403, { error: { message: 'ACL denied' } }) : json(200, { result: { sys_id: url.pathname.split('/').pop() } });
        }
      }
      json(404, { error: { message: `unhandled ${req.method} ${url.pathname}` } });
    });
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const url = `http://127.0.0.1:${server.address().port}`;
  return {
    url,
    requests,
    prefs,
    deleted,
    client: new ServiceNowClient(url, 'admin', 'inert-test-password'),
    close: () => new Promise((resolve) => { server.closeAllConnections?.(); server.close(resolve); })
  };
}

const open = [];
afterEach(async () => {
  jest.restoreAllMocks();
  for (const fake of open.splice(0)) await fake.close();
});
async function fake(options) {
  const f = await fakeServiceNow(options);
  open.push(f);
  return f;
}
async function mcpClient(serviceNowClient) {
  const server = await createMcpServer(serviceNowClient);
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  const client = new Client({ name: 'session-picker-test', version: '1.0.0' });
  await client.connect(clientTransport);
  return client;
}
const textOf = (result) => result.content.map((c) => c.text).join('\n');

describe('current update set', () => {
  test('reads the picker instead of the preferences endpoint that answers 400', async () => {
    const f = await fake();
    const result = await f.client.getCurrentUpdateSet();
    expect(result.result).toEqual({ name: 'Default', value: SET_DEFAULT, sys_id: SET_DEFAULT });
    expect(f.requests.some((r) => r.path.startsWith('/api/now/ui/preferences/'))).toBe(false);
  });

  test('SN-Get-Current-Update-Set returns the current set through MCP', async () => {
    const f = await fake();
    const client = await mcpClient(f.client);
    const result = await client.callTool({ name: 'SN-Get-Current-Update-Set', arguments: {} });
    expect(result.isError).toBeFalsy();
    expect(textOf(result)).toContain(SET_DEFAULT);
  });
});

describe('set current update set', () => {
  test('reports the previous set and verifies the change', async () => {
    const f = await fake();
    const result = await f.client.setCurrentUpdateSet(SET_A);
    expect(result).toMatchObject({
      success: true, sys_id: SET_A, update_set: 'Story set', verified: true, method: 'ui_api',
      previous_update_set: { sys_id: SET_DEFAULT, name: 'Default' }
    });
  });

  test('a verified change is what later calls see', async () => {
    const f = await fake();
    await f.client.setCurrentUpdateSet(SET_A);
    const later = await f.client.getCurrentUpdateSet();
    expect(later.result.sys_id).toBe(SET_A);
    await f.client.setCurrentApplication(APP_X);
    const next = await f.client.setCurrentApplication('global');
    expect(next.previous_scope).toEqual({ sys_id: APP_X, name: 'App X' });
  });

  test('fails instead of reporting success when the change does not take effect', async () => {
    const f = await fake({ ignorePickerWrites: true });
    await expect(f.client.setCurrentUpdateSet(SET_A)).rejects.toThrow(/verification failed/i);
  });

  test('never falls back to an unverified scheduled job', async () => {
    const f = await fake({ failPickerWrites: true });
    jest.spyOn(console, 'log').mockImplementation(() => {});
    await expect(f.client.setCurrentUpdateSet(SET_A)).rejects.toThrow();
    expect(f.requests.some((r) => r.path.startsWith('/api/now/table/sys_trigger'))).toBe(false);
  });

  test.each(['', 'not-a-sys-id', `${SET_A}x`, '../sys_user'])('rejects invalid sys_id %p before any request', async (id) => {
    const f = await fake();
    await expect(f.client.setCurrentUpdateSet(id)).rejects.toThrow(/sys_id/i);
    expect(f.requests).toHaveLength(0);
  });
});

describe('set current application', () => {
  test('accepts the platform Global identity and verifies it in the same session', async () => {
    const f = await fake();
    await f.client.setCurrentApplication(APP_X);
    const result = await f.client.setCurrentApplication('global');
    expect(result).toMatchObject({ success: true, application: 'Global', sys_id: 'global', verified: true });
    expect(f.requests.some((r) => r.path === '/api/now/table/sys_scope/global')).toBe(true);
    expect(f.requests.some((r) => r.path.startsWith('/api/now/ui/preferences/'))).toBe(false);
  });

  test('reports the previous scope from the picker', async () => {
    const f = await fake();
    const result = await f.client.setCurrentApplication(APP_X);
    expect(result).toMatchObject({ verified: true, previous_scope: { sys_id: 'global', name: 'Global' } });
  });

  test('SN-Set-Current-Application marks failures as MCP errors and shows verification on success', async () => {
    const f = await fake();
    jest.spyOn(console, 'error').mockImplementation(() => {});
    const client = await mcpClient(f.client);
    const ok = await client.callTool({ name: 'SN-Set-Current-Application', arguments: { app_sys_id: 'global' } });
    expect(ok.isError).toBeFalsy();
    expect(textOf(ok)).toMatch(/Verification: passed/);
    expect(textOf(ok)).toMatch(/Persisted: user preference apps\.current_app inserted and read back as global/);
    const bad = await client.callTool({ name: 'SN-Set-Current-Application', arguments: { app_sys_id: 'nope' } });
    expect(bad.isError).toBe(true);
  });
});

describe('set current application persists across sessions (#103)', () => {
  const currentInFreshSession = async (f) => {
    const session = await f.client._openUiPickerSession();
    return (await session.get('/api/now/ui/concoursepicker/application')).data.result.current;
  };

  test('writes the apps.current_app user preference so a fresh session starts in the scope', async () => {
    const f = await fake();
    expect(await currentInFreshSession(f)).toBe('global');
    const result = await f.client.setCurrentApplication(APP_X);
    expect(result).toMatchObject({ verified: true, persisted: true });
    expect(result.preference).toMatchObject({ name: 'apps.current_app', action: 'inserted', value: APP_X, persisted: true });
    expect(f.prefs).toEqual([expect.objectContaining({ name: 'apps.current_app', user: USER_ID, value: APP_X })]);
    expect(await currentInFreshSession(f)).toBe(APP_X);
  });

  test('updates the existing preference row instead of inserting a second one', async () => {
    const f = await fake();
    await f.client.setCurrentApplication(APP_X);
    const result = await f.client.setCurrentApplication('global');
    expect(result.preference).toMatchObject({ action: 'updated', value: 'global', persisted: true });
    expect(f.prefs).toHaveLength(1);
    expect(f.prefs[0].value).toBe('global');
  });

  test('reports session-only, as an MCP error, when the preference cannot be written', async () => {
    const f = await fake({ failPrefWrites: true });
    jest.spyOn(console, 'error').mockImplementation(() => {});
    const result = await f.client.setCurrentApplication(APP_X);
    expect(result).toMatchObject({ verified: true, persisted: false });
    expect(result.warnings.join(' ')).toMatch(/this session only/);
    const client = await mcpClient(f.client);
    const response = await client.callTool({ name: 'SN-Set-Current-Application', arguments: { app_sys_id: APP_X } });
    expect(response.isError).toBe(true);
    expect(textOf(response)).toMatch(/Persisted: no/);
    expect(textOf(response)).toMatch(/this session only/);
  });

  test('the tool description says the scope is saved as the apps.current_app preference', async () => {
    const f = await fake();
    const client = await mcpClient(f.client);
    const tool = (await client.listTools()).tools.find((t) => t.name === 'SN-Set-Current-Application');
    expect(tool.description).toMatch(/apps\.current_app/);
    expect(tool.description).toMatch(/write access to sys_user_preference/);
  });

  test('does not touch the preference when the picker change is not verified', async () => {
    const f = await fake({ ignorePickerWrites: true });
    jest.spyOn(console, 'error').mockImplementation(() => {});
    const result = await f.client.setCurrentApplication(APP_X);
    expect(result).toMatchObject({ verified: false, persisted: false });
    expect(result.preference.error).toBe('not attempted (picker change not verified)');
    expect(f.requests.filter((r) => r.path.includes('sys_user_preference') || r.path.includes('current_user'))).toEqual([]);
    expect(f.prefs).toEqual([]);
    const client = await mcpClient(f.client);
    const response = await client.callTool({ name: 'SN-Set-Current-Application', arguments: { app_sys_id: APP_X } });
    expect(response.isError).toBe(true);
    expect(textOf(response)).toContain('not attempted (picker change not verified)');
  });

  test('with duplicate preference rows it updates the newest row and reads back that same row', async () => {
    const old = { sys_id: 'a'.repeat(32), name: 'apps.current_app', user: USER_ID, value: 'global', sys_updated_on: '2026-01-01 00:00:00' };
    const newest = { sys_id: 'e'.repeat(32), name: 'apps.current_app', user: USER_ID, value: 'global', sys_updated_on: '2026-06-01 00:00:00' };
    const f = await fake({ seedPrefs: [old, newest] });
    const result = await f.client.setCurrentApplication(APP_X);
    expect(result.preference).toMatchObject({ action: 'updated', row_sys_id: newest.sys_id, value: APP_X, persisted: true });
    expect(f.prefs.find((p) => p.sys_id === newest.sys_id).value).toBe(APP_X);
    expect(f.prefs.find((p) => p.sys_id === old.sys_id).value).toBe('global');
    expect(f.requests.some((r) => r.method === 'GET' && r.path.endsWith(`/sys_user_preference/${newest.sys_id}`))).toBe(true);
  });
});

describe('batch create rollback (#104)', () => {
  const ops = (n) => Array.from({ length: n }, (_, i) => ({ table: 'incident', data: { short_description: `op ${i}` } }));
  const id = (n) => String(n).padStart(32, '0');

  test('deletes the records it created, newest first, and reports them', async () => {
    const f = await fake({ batchFailAt: 3 });
    const error = await f.client.batchCreate(ops(4), true, false).catch((e) => e);
    expect(error.message).toMatch(/operation 2/);
    expect(f.deleted).toEqual([id(2), id(1)]);
    const report = error.batchResult;
    expect(report.failed_operation).toMatchObject({ operation_index: 2, table: 'incident' });
    expect(report.rolled_back.map((r) => r.sys_id)).toEqual([id(2), id(1)]);
    expect(report.rollback_failed).toEqual([]);
    expect(report.created_count).toBe(0);
  });

  test('names the sys_ids it could not delete and still deletes the rest', async () => {
    const f = await fake({ batchFailAt: 3, undeletable: [id(2)] });
    const error = await f.client.batchCreate(ops(3), true, false).catch((e) => e);
    expect(error.batchResult.rolled_back.map((r) => r.sys_id)).toEqual([id(1)]);
    expect(error.batchResult.rollback_failed).toEqual([expect.objectContaining({ table: 'incident', sys_id: id(2) })]);
    expect(error.message).toContain(id(2));
    expect(f.deleted).toEqual([id(1)]);
  });

  test('never deletes a record whose data supplied a sys_id, and reports it', async () => {
    const existing = 'ab'.repeat(16);
    const f = await fake({ batchFailAt: 3 });
    const operations = [{ table: 'incident', data: { sys_id: existing, short_description: 'maybe pre-existing' } }, ...ops(2)];
    const error = await f.client.batchCreate(operations, true, false).catch((e) => e);
    expect(f.deleted).toEqual([id(2)]);
    expect(f.deleted).not.toContain(existing);
    expect(error.batchResult.rolled_back.map((r) => r.sys_id)).toEqual([id(2)]);
    expect(error.batchResult.not_rolled_back).toEqual([{ table: 'incident', sys_id: existing, reason: 'caller-supplied sys_id' }]);
    expect(error.message).toContain(existing);
  });

  const GEN = 'ab'.repeat(16);
  const forms = [
    ['an uppercase string', GEN.toUpperCase()],
    ['a {value} object', { value: GEN.toUpperCase() }],
    ['a display-value object', { value: GEN.toUpperCase(), display_value: 'INC0010001' }],
    ['a {value} object in mixed case', { value: `${GEN.slice(0, 5).toUpperCase()}${GEN.slice(5)}` }]
  ];

  test.each(forms)('a generated id equal to a sys_id a later op supplied as %s is not deleted', async (_name, supplied) => {
    const f = await fake({ batchFailAt: 3, createIds: (n) => (n === 1 ? GEN : id(n)) });
    const operations = [...ops(1), { table: 'incident', data: { sys_id: supplied } }, ...ops(1)];
    const error = await f.client.batchCreate(operations, true, false).catch((e) => e);
    expect(f.deleted).not.toContain(GEN);
    expect(error.batchResult.not_rolled_back.map((r) => r.sys_id)).toContain(GEN);
    expect(error.batchResult.rolled_back.map((r) => r.sys_id)).not.toContain(GEN);
  });

  test.each(forms)('a generated id equal to a sys_id the FAILED op supplied as %s is not deleted', async (_name, supplied) => {
    const f = await fake({ batchFailAt: 2, createIds: (n) => (n === 1 ? GEN : id(n)) });
    const operations = [...ops(1), { table: 'incident', data: { sys_id: supplied } }];
    const error = await f.client.batchCreate(operations, true, false).catch((e) => e);
    expect(f.deleted).toEqual([]);
    expect(error.batchResult.not_rolled_back).toEqual([{ table: 'incident', sys_id: GEN, reason: 'caller-supplied sys_id' }]);
  });

  test('an id the instance returned for an op that supplied its own sys_id is kept even when a later op returns it too', async () => {
    const SUPPLIED = 'e'.repeat(32);
    const RETURNED = 'f'.repeat(32);
    const f = await fake({ batchFailAt: 3, createIds: (n) => (n <= 2 ? RETURNED : id(n)) });
    const operations = [{ table: 'incident', data: { sys_id: SUPPLIED } }, ...ops(2)];
    const error = await f.client.batchCreate(operations, true, false).catch((e) => e);
    expect(f.deleted).toEqual([]);
    expect(error.batchResult.rolled_back).toEqual([]);
    expect(error.batchResult.not_rolled_back.map((r) => r.sys_id)).toEqual([RETURNED, RETURNED]);
  });

  test('a supplied sys_id nested six levels deep is still protected', async () => {
    const f = await fake({ batchFailAt: 2, createIds: (n) => (n === 1 ? GEN : id(n)) });
    const deep = { a: { b: { c: { d: { e: { value: GEN.toUpperCase() } } } } } };
    const operations = [...ops(1), { table: 'incident', data: { sys_id: deep } }];
    const error = await f.client.batchCreate(operations, true, false).catch((e) => e);
    expect(f.deleted).toEqual([]);
    expect(error.batchResult.not_rolled_back.map((r) => r.sys_id)).toEqual([GEN]);
  });

  test('a supplied sys_id nested 5,000 deep neither overflows the stack nor lets the rollback delete the protected record', async () => {
    const f = await fake({ batchFailAt: 3, createIds: (n) => (n === 1 ? GEN : id(n)) });
    let deep = GEN.toUpperCase();
    for (let i = 0; i < 5000; i++) deep = [deep];
    const operations = [...ops(1), { table: 'incident', data: { sys_id: deep } }, ...ops(1)];
    const error = await f.client.batchCreate(operations, true, false).catch((e) => e);
    const posts = f.requests.filter((r) => r.method === 'POST' && r.path === '/api/now/table/incident').length;
    // Either the whole batch is refused before any write, or the record is protected.
    expect(error).toBeInstanceOf(Error);
    expect(error.message).not.toMatch(/call stack/i);
    expect(f.deleted).not.toContain(GEN);
    // The depth validation accepts differs by stack size: refused up front (0 writes, the
    // error names operations[1].data) on a small stack, protected on a large one.
    if (posts === 0) {
      expect(error.message).toMatch(/operations\[1\]\.data/);
      expect(f.deleted).toEqual([]);
    }
  });

  test('the supplied-id walk uses no recursion: 200,000 levels and a cycle both finish', () => {
    const found = new Set();
    let deep = 'AB'.repeat(16);
    for (let i = 0; i < 200000; i++) deep = [deep];
    collectSuppliedSysIds(deep, found);
    const cyclic = { value: 'CD'.repeat(16) };
    cyclic.self = cyclic;
    collectSuppliedSysIds(cyclic, found);
    expect([...found].sort()).toEqual(['ab'.repeat(16), 'cd'.repeat(16)]);
  });

  test('the pre-pass collects every operation\'s supplied ids before any write', () => {
    const found = collectBatchCreateSuppliedIds([
      JSON.stringify({ short_description: 'plain' }),
      JSON.stringify({ SYS_ID: { value: 'EF'.repeat(16), display_value: 'INC1' } })
    ]);
    expect([...found].sort()).toEqual(['INC1'.toLowerCase(), 'ef'.repeat(16)].sort());
  });

  test('an unrelated generated id is still rolled back next to a supplied one', async () => {
    const f = await fake({ batchFailAt: 3, createIds: (n) => (n === 1 ? GEN : id(n)) });
    const operations = [...ops(1), { table: 'incident', data: { sys_id: { value: id(9) } } }, ...ops(1)];
    await f.client.batchCreate(operations, true, false).catch((e) => e);
    expect(f.deleted).toEqual([GEN]);
  });

  test('treats the sys_id key case-insensitively (SYS_ID)', async () => {
    const existing = 'cd'.repeat(16);
    const f = await fake({ batchFailAt: 3 });
    const operations = [{ table: 'incident', data: { SYS_ID: existing, short_description: 'maybe pre-existing' } }, ...ops(2)];
    const error = await f.client.batchCreate(operations, true, false).catch((e) => e);
    // The fake only honors a lowercase sys_id, so op 0 answers with a generated id.
    expect(f.deleted).toEqual([id(2)]);
    expect(f.deleted).not.toContain(id(1));
    expect(error.batchResult.not_rolled_back).toEqual([{ table: 'incident', sys_id: id(1), reason: 'caller-supplied sys_id' }]);
  });

  test.each([[503], [500], [408]])('a failed create with HTTP %i is marked outcome unknown (the record may exist)', async (status) => {
    const f = await fake({ batchFailAt: 2, failWith: status });
    const error = await f.client.batchCreate(ops(2), true, false).catch((e) => e);
    expect(error.batchResult.failed_operation).toMatchObject({
      operation_index: 1,
      outcome: 'unknown',
      note: expect.stringMatching(/may exist/)
    });
    expect(error.message).toMatch(/outcome is unknown/);
    expect(f.deleted).toEqual([id(1)]);
  });

  test('a failed create whose connection drops is marked outcome unknown', async () => {
    const f = await fake({ batchFailAt: 1, failWith: 'drop' });
    const error = await f.client.batchCreate(ops(1), true, false).catch((e) => e);
    expect(error.batchResult.failed_operation.outcome).toBe('unknown');
  });

  test.each([[403], [400], [404], [422]])('a definite failure (HTTP %i) carries no outcome marker', async (status) => {
    const f = await fake({ batchFailAt: 1, failWith: status });
    const error = await f.client.batchCreate(ops(1), true, false).catch((e) => e);
    expect(error.batchResult.failed_operation).toEqual({ operation_index: 0, table: 'incident', error: expect.any(String) });
    expect(error.message).not.toMatch(/outcome is unknown/);
  });

  test('a sys_id supplied through a ${ref} is not deleted either', async () => {
    const f = await fake({ batchFailAt: 3 });
    const operations = [
      { table: 'incident', save_as: 'first', data: { short_description: 'first' } },
      { table: 'incident', data: { sys_id: '${first}', short_description: 'reuses the id' } },
      ...ops(1)
    ];
    const error = await f.client.batchCreate(operations, true, false).catch((e) => e);
    expect(f.deleted).toEqual([]);
    expect(error.batchResult.not_rolled_back.map((r) => r.reason)).toEqual(['caller-supplied sys_id', 'caller-supplied sys_id']);
  });

  test('deletes a sys_id returned twice only once', async () => {
    const f = await fake({ batchFailAt: 3, createIds: () => id(7) });
    const error = await f.client.batchCreate(ops(3), true, false).catch((e) => e);
    expect(f.deleted).toEqual([id(7)]);
    expect(error.batchResult.rolled_back).toEqual([{ table: 'incident', sys_id: id(7) }]);
  });

  test('never puts a malformed response sys_id into a DELETE URL', async () => {
    const f = await fake({ batchFailAt: 3, createIds: (n) => (n === 1 ? '../sys_user/' + id(1) : id(n)) });
    const error = await f.client.batchCreate(ops(3), true, false).catch((e) => e);
    expect(f.requests.filter((r) => r.method === 'DELETE').map((r) => r.path)).toEqual([`/api/now/table/incident/${id(2)}`]);
    expect(error.batchResult.rollback_failed).toEqual([expect.objectContaining({ sys_id: '../sys_user/' + id(1) })]);
  });

  test('transaction: false keeps what was created and deletes nothing', async () => {
    const f = await fake({ batchFailAt: 2 });
    const result = await f.client.batchCreate(ops(3), false, false);
    expect(result.created_count).toBe(2);
    expect(f.deleted).toEqual([]);
  });

  test('SN-Batch-Create returns the rollback report and never claims to be transactional', async () => {
    const f = await fake({ batchFailAt: 2 });
    jest.spyOn(console, 'error').mockImplementation(() => {});
    const client = await mcpClient(f.client);
    const failed = await client.callTool({ name: 'SN-Batch-Create', arguments: { operations: ops(3) } });
    expect(failed.isError).toBe(true);
    expect(textOf(failed)).toMatch(/best-effort rollback/i);
    expect(textOf(failed)).toContain('"rolled_back"');
    expect(textOf(failed)).toContain(id(1));
    const tool = (await client.listTools()).tools.find((t) => t.name === 'SN-Batch-Create');
    const text = JSON.stringify(tool);
    expect(text).toMatch(/best-effort rollback/i);
    expect(text).not.toMatch(/transactional|all-or-nothing/i);
  });
});

describe('batch tool failures', () => {
  test('SN-Batch-Create marks a failed batch as an MCP error', async () => {
    const f = await fake({ batchFailAt: 2 });
    jest.spyOn(console, 'error').mockImplementation(() => {});
    const client = await mcpClient(f.client);
    const ops = [{ table: 'incident', data: { short_description: 'one' } }, { table: 'incident', data: { short_description: 'two' } }];
    const failed = await client.callTool({ name: 'SN-Batch-Create', arguments: { operations: ops } });
    expect(failed.isError).toBe(true);
    const f2 = await fake();
    const ok = await (await mcpClient(f2.client)).callTool({ name: 'SN-Batch-Create', arguments: { operations: ops } });
    expect(ok.isError).toBeFalsy();
  });

  test('SN-Batch-Update marks a failed batch as an MCP error', async () => {
    const f = await fake({ batchFailAt: 1 });
    jest.spyOn(console, 'error').mockImplementation(() => {});
    const client = await mcpClient(f.client);
    const failed = await client.callTool({
      name: 'SN-Batch-Update',
      arguments: { updates: [{ table: 'incident', sys_id: '1'.repeat(32), data: { state: '2' } }] }
    });
    expect(failed.isError).toBe(true);
  });

  test('a batch that keeps going after failures still reports failure (create, transaction: false)', async () => {
    const f = await fake({ batchFailAt: 1 });
    const result = await f.client.batchCreate([{ table: 'incident', data: { a: 1 } }, { table: 'incident', data: { a: 2 } }], false, false);
    expect(result.created_count).toBe(1);
    expect(result.errors).toHaveLength(1);
    expect(result.success).toBe(false);
  });

  test('a batch that keeps going after failures still reports failure (update, stop_on_error: false)', async () => {
    const f = await fake({ batchFailAt: 1 });
    const result = await f.client.batchUpdate([{ table: 'incident', sys_id: '1'.repeat(32), data: { state: '2' } }], false, false);
    expect(result.errors).toHaveLength(1);
    expect(result.success).toBe(false);
  });
});
