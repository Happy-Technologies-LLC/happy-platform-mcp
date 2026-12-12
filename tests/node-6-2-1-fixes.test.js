/**
 * 6.2.1 fixes: #100 SN-Create-Workflow, #101 SN-Query-Table validation,
 * #102 stdio parse errors, #105 --docs-only. (#103 and #104 live in
 * session-picker-and-batch-errors.test.js next to their fake ServiceNow.)
 */
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, jest, test } from '@jest/globals';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { ServiceNowClient } from '../src/servicenow-client.js';
import { createMcpServer } from '../src/mcp-server-consolidated.js';

const root = fileURLToPath(new URL('..', import.meta.url));
const textOf = (result) => result.content.map((c) => c.text).join('\n');

afterEach(() => jest.restoreAllMocks());

async function connect(serviceNowClient) {
  jest.spyOn(console, 'error').mockImplementation(() => {});
  const server = await createMcpServer(serviceNowClient);
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  const client = new Client({ name: 'fixes-test', version: '1.0.0' });
  await client.connect(clientTransport);
  return client;
}

describe('SN-Create-Workflow (#100)', () => {
  test('reports the sys_ids createCompleteWorkflow really returns instead of throwing a TypeError', async () => {
    // The real createCompleteWorkflow runs; only its HTTP-level steps are stubbed.
    const sn = new ServiceNowClient('https://dev.service-now.com', 'admin', 'inert-test-password');
    const id = (c) => c.repeat(32);
    let activity = 0;
    sn.createWorkflow = async () => ({ workflow_sys_id: id('1') });
    sn.createWorkflowVersion = async () => ({ version_sys_id: id('2') });
    sn.createActivity = async () => ({ activity_sys_id: id(String(3 + activity++)) });
    sn.createTransition = async () => ({ transition_sys_id: id('9') });
    sn.publishWorkflow = async () => ({});
    const client = await connect(sn);

    const result = await client.callTool({
      name: 'SN-Create-Workflow',
      arguments: {
        name: 'Approval flow',
        table: 'incident',
        activities: [{ id: 'start', name: 'Start' }, { id: 'end', name: 'End' }],
        transitions: [{ from: 'start', to: 'end' }]
      }
    });

    expect(result.isError).toBeFalsy();
    const text = textOf(result);
    expect(text).not.toMatch(/Cannot read properties/);
    expect(text).toContain(`Workflow sys_id: ${id('1')}`);
    expect(text).toContain(`Version sys_id: ${id('2')}`);
    expect(text).toContain(`start (${id('3')})`);
    expect(text).toContain(`end (${id('4')})`);
    expect(text).toContain(`- ${id('9')}`);
    expect(text).toMatch(/Activities created: 2/);
    expect(text).toMatch(/Transitions created: 1/);
  });
});

describe('SN-Query-Table validation (#101)', () => {
  const sn = () => {
    const client = new ServiceNowClient('https://dev.service-now.com', 'admin', 'inert-test-password');
    client.getRecords = jest.fn(async () => [{ sys_id: 'x' }]);
    return client;
  };

  test.each([
    ['a missing table_name', {}, 'missing required property: table_name'],
    ['a table_name that is not a string', { table_name: 42 }, 'argument /table_name must be of type string'],
    ['a limit that is not a number', { table_name: 'incident', limit: 'not-a-number' }, 'argument /limit must be of type number']
  ])('rejects %s with JSON-RPC -32602 before any request', async (_label, args, message) => {
    const serviceNow = sn();
    const client = await connect(serviceNow);
    const error = await client.callTool({ name: 'SN-Query-Table', arguments: args }).catch((e) => e);
    expect(error.code).toBe(-32602);
    expect(error.message).toBe(`MCP error -32602: ${message}`);
    expect(serviceNow.getRecords).not.toHaveBeenCalled();
  });

  test('a valid call still queries the table', async () => {
    const serviceNow = sn();
    const client = await connect(serviceNow);
    const result = await client.callTool({ name: 'SN-Query-Table', arguments: { table_name: 'incident', limit: 3 } });
    expect(result.isError).toBeFalsy();
    expect(textOf(result)).toContain('Found 1 records in incident');
    expect(serviceNow.getRecords).toHaveBeenCalledWith('incident', expect.objectContaining({ sysparm_limit: 3 }));
  });
});

/**
 * Runs `node <script> [args]` in an isolated HOME, writes the given lines to its
 * stdin and resolves with the first `expected` stdout lines, parsed.
 */
function runServer(script, args, env, lines, expected) {
  const home = mkdtempSync(path.join(os.tmpdir(), 'hpm-node-fixes-'));
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [path.join(root, script), ...args], {
      cwd: home,
      env: {
        PATH: process.env.PATH,
        HOME: home,
        USERPROFILE: home,
        HAPPY_CONFIG_PATH: path.join(home, 'instances.json'),
        ...env
      },
      stdio: ['pipe', 'pipe', 'pipe']
    });
    const out = [];
    let buffer = '';
    let stderr = '';
    const finish = (error) => {
      clearTimeout(timer);
      child.kill('SIGKILL');
      rmSync(home, { recursive: true, force: true });
      if (error) reject(error); else resolve(out.map((line) => JSON.parse(line)));
    };
    const timer = setTimeout(() => finish(new Error(`timed out with ${out.length}/${expected} replies; stdout ${JSON.stringify(out)}; stderr ${stderr}`)), 15000);
    child.stderr.on('data', (chunk) => { stderr += chunk; });
    child.stdout.on('data', (chunk) => {
      buffer += chunk;
      let index;
      while ((index = buffer.indexOf('\n')) !== -1) {
        out.push(buffer.slice(0, index));
        buffer = buffer.slice(index + 1);
      }
      if (out.length >= expected) finish();
    });
    child.on('error', finish);
    for (const line of lines) child.stdin.write(`${line}\n`);
  });
}

const INITIALIZE = JSON.stringify({
  jsonrpc: '2.0', id: 1, method: 'initialize',
  params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'wire-test', version: '0' } }
});
const INITIALIZED = JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' });
const TOOLS_LIST = JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list' });

describe('stdio parse errors (#102)', () => {
  test('a line that is not JSON gets a -32700 reply and later lines are still served', async () => {
    const replies = await runServer('src/stdio-server.js', [], { HAPPY_MCP_DOCS_ONLY: 'true' },
      ['this is not json', INITIALIZE, INITIALIZED, TOOLS_LIST], 3);
    expect(replies[0]).toEqual({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } });
    expect(replies[1]).toMatchObject({ id: 1, result: { serverInfo: { name: 'happy-platform-mcp' } } });
    expect(replies[2].id).toBe(2);
    expect(replies[2].result.tools.length).toBeGreaterThan(0);
  });
});

describe('--docs-only (#105)', () => {
  const DOCS_ONLY_TOOLS = [
    'SN-Register-Instance',
    'SN-Docs-Families',
    'SN-Docs-Status',
    'SN-Docs-Sync',
    'SN-Docs-Search',
    'SN-Docs-Get'
  ];
  const credentials = {
    SERVICENOW_INSTANCE_URL: 'https://dev.service-now.com',
    SERVICENOW_USERNAME: 'admin',
    SERVICENOW_PASSWORD: 'inert-test-password'
  };

  test('exposes exactly the six docs and registration tools even with instance credentials in the env', async () => {
    const replies = await runServer('src/cli.js', ['--docs-only'], credentials, [INITIALIZE, INITIALIZED, TOOLS_LIST], 2);
    expect(replies[1].result.tools.map((tool) => tool.name)).toEqual(DOCS_ONLY_TOOLS);
  });

  test('without the flag the same environment exposes the instance tools', async () => {
    const replies = await runServer('src/cli.js', [], credentials, [INITIALIZE, INITIALIZED, TOOLS_LIST], 2);
    const names = replies[1].result.tools.map((tool) => tool.name);
    expect(names).toEqual(expect.arrayContaining(['SN-Query-Table', ...DOCS_ONLY_TOOLS]));
    expect(names.length).toBeGreaterThan(DOCS_ONLY_TOOLS.length);
  });

  test('wins over HAPPY_MCP_DOCS_ONLY=false', async () => {
    const replies = await runServer('src/cli.js', ['--docs-only'], { ...credentials, HAPPY_MCP_DOCS_ONLY: 'false' }, [INITIALIZE, INITIALIZED, TOOLS_LIST], 2);
    expect(replies[1].result.tools).toHaveLength(DOCS_ONLY_TOOLS.length);
  });
});
