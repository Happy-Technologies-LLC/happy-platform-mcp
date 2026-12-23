#!/usr/bin/env node

/**
 * Happy MCP Server - Stdio Transport
 *
 * Copyright (c) 2025 Happy Technologies LLC
 * Licensed under the MIT License - see LICENSE file for details
 */

import './tls-groups.js';
import dotenv from 'dotenv';
import { pathToFileURL } from 'url';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import { ServiceNowClient } from './servicenow-client.js';
import { createMcpServer } from './mcp-server-consolidated.js';
import { configManager as defaultConfigManager, instanceToClientOptions } from './config-manager.js';
import { InstanceCredentialStore } from './instance-credential-store.js';
import { installProcessCrashGuards } from './process-guards.js';
import { updatesHint } from './project-links.js';
import { defaultUsageTracker } from './usage-telemetry.js';

// Load environment variables
dotenv.config();

// Guards the whole process against a single unhandled rejection or
// uncaught exception taking down every concurrent MCP session — see
// process-guards.js for the full rationale. Registration happens once
// per process (module-scoped flag), so whichever entrypoint imports
// this module first wins the label.
installProcessCrashGuards('stdio-server');

function booleanEnv(value) {
  return ['true', '1', 'yes'].includes(String(value || '').toLowerCase());
}

function hasServiceNowEnvCredentials(env = process.env) {
  // Passwordless OAuth grants (client_credentials, authorization_code) don't set
  // USERNAME/PASSWORD — an instance URL + a passwordless grant is a real intent
  // to connect, so a config error should surface rather than fall to docs-only.
  const grant = env.SERVICENOW_OAUTH_GRANT_TYPE;
  const passwordlessGrant = grant === 'client_credentials' || grant === 'authorization_code';
  if (env.SERVICENOW_INSTANCE_URL && passwordlessGrant) {
    return true;
  }
  return Boolean(env.SERVICENOW_INSTANCE_URL && env.SERVICENOW_USERNAME && env.SERVICENOW_PASSWORD);
}

export function shouldUseDocsOnlyMode(env = process.env) {
  return booleanEnv(env.HAPPY_MCP_DOCS_ONLY);
}

// The SDK transport drops a line that is not JSON and tells nobody, so the client
// waits for a reply that never comes. JSON-RPC 2.0 section 5.1 wants a -32700
// response with id null. Only a SyntaxError from JSON.parse is a parse error;
// a line that is JSON but not a JSON-RPC message (a ZodError) keeps the SDK behavior.
// The SDK keeps reading after the bad line, so later lines are still served.
export const PARSE_ERROR_RESPONSE = Object.freeze({
  jsonrpc: '2.0',
  id: null,
  error: Object.freeze({ code: -32700, message: 'Parse error' })
});

export class ParseErrorReplyingStdioTransport extends StdioServerTransport {
  // The SDK Protocol assigns `onerror` when the server connects; wrap that handler.
  get onerror() {
    return this._onerrorWithReply;
  }

  set onerror(handler) {
    this._onerrorWithReply = (error) => {
      if (error instanceof SyntaxError) {
        console.error(`Malformed JSON-RPC line on stdio, replied -32700: ${error.message}`);
        this.send(PARSE_ERROR_RESPONSE).catch(() => {});
      }
      handler?.(error);
    };
  }
}

function docsOnlyExplicitlyDisabled(env = process.env) {
  return String(env.HAPPY_MCP_DOCS_ONLY || '').toLowerCase() === 'false';
}

function shouldFallbackToDocsOnly(error, env = process.env) {
  return !docsOnlyExplicitlyDisabled(env) &&
    !hasServiceNowEnvCredentials(env) &&
    /Missing ServiceNow credentials|servicenow-instances\.json not found/i.test(error.message);
}

export async function createConfiguredMcpServer({
  env = process.env,
  docsOnly: forceDocsOnly = false,
  manager,
  configManager: injectedConfigManager,
  instanceRegistry,
  registry,
  credentialStore,
  ServiceNowClientClass = ServiceNowClient,
  createServer = createMcpServer
} = {}) {
  const selectedConfigManager = injectedConfigManager || manager || defaultConfigManager;
  const selectedRegistry = instanceRegistry || registry || selectedConfigManager?.registry;
  const selectedCredentialStore = credentialStore || new InstanceCredentialStore();
  const serverDependencies = {
    configManager: selectedConfigManager,
    instanceRegistry: selectedRegistry,
    credentialStore: selectedCredentialStore
  };
  const startDocsOnly = async () => {
    console.error('📚 Starting Happy MCP in docs-only mode');
    return {
      server: await createServer(null, { docsOnly: true, ...serverDependencies }),
      docsOnly: true,
      instance: null
    };
  };

  // `--docs-only` on the command line wins over the environment, including
  // HAPPY_MCP_DOCS_ONLY=false and instance credentials in the environment.
  if (forceDocsOnly === true || shouldUseDocsOnlyMode(env)) {
    return startDocsOnly();
  }

  // Get instance configuration (from SERVICENOW_INSTANCE env var or default)
  let instance;
  try {
    instance = selectedConfigManager.getInstanceOrDefault(env.SERVICENOW_INSTANCE);
  } catch (error) {
    if (shouldFallbackToDocsOnly(error, env)) {
      return startDocsOnly();
    }
    throw error;
  }

  console.error(`🔗 Default ServiceNow instance: ${instance.name} (${instance.url})`);
  console.error(`💡 Use SN-Set-Instance tool to switch instances during session`);

  // Create ServiceNow client
  const serviceNowClient = new ServiceNowClientClass(
    instance.url,
    instance.username,
    instance.password,
    instanceToClientOptions(instance, { credentialStore: selectedCredentialStore })
  );
  serviceNowClient.currentInstanceName = instance.name;

  return {
    server: await createServer(serviceNowClient, serverDependencies),
    docsOnly: false,
    instance
  };
}

export async function main({ docsOnly: forceDocsOnly = false } = {}) {
  try {
    const { server, docsOnly, instance } = await createConfiguredMcpServer({ docsOnly: forceDocsOnly });

    // Create stdio transport
    const transport = new ParseErrorReplyingStdioTransport();

    // Connect server to transport
    await server.connect(transport);

    console.error('Happy MCP Server (stdio) started successfully');
    if (docsOnly) {
      console.error('Mode: docs-only');
    } else {
      console.error(`Instance: ${instance.name} - ${instance.url}`);
    }
    console.error(updatesHint());
    const usage = defaultUsageTracker();
    usage.setTransport('stdio');
    if (usage.enabled) {
      console.error(usage.describe());
    }
  } catch (error) {
    console.error('Failed to start Happy MCP Server:', error);
    process.exit(1);
  }
}

const isDirectRun = process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href;
if (isDirectRun) {
  main();
}
