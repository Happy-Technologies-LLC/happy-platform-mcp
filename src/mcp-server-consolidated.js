/**
 * Happy MCP Server - MCP Tool Registration
 *
 * Copyright (c) 2025 Happy Technologies LLC
 * Licensed under the MIT License - see LICENSE file for details
 */

import { Server } from '@modelcontextprotocol/sdk/server/index.js';
import { AsyncLocalStorage } from 'async_hooks';
import { ListToolsRequestSchema, CallToolRequestSchema, ListResourcesRequestSchema, ReadResourceRequestSchema } from '@modelcontextprotocol/sdk/types.js';
import fs from 'fs/promises';
import path from 'path';
import { configManager, instanceToClientOptions } from './config-manager.js';
import { ServiceNowClient } from './servicenow-client.js';
import { syncScript, syncAllScripts, SCRIPT_TYPES } from './script-sync.js';
import { PACKAGE_NAME, PACKAGE_VERSION } from './package-info.js';
import { parseNaturalLanguage, getSupportedPatterns } from './natural-language.js';
import {
  DATE_TIME_PATTERN,
  MAX_BATCH_OPERATIONS,
  MAX_NAME_LENGTH,
  MAX_OPERATION_DATA_BYTES,
  MAX_SCRIPT_BYTES,
  MAX_UPDATE_SET_RECORD_IDS,
  MAX_WORKFLOW_ACTIVITIES,
  MAX_WORKFLOW_INPUT_BYTES,
  MAX_WORKFLOW_TRANSITIONS,
  SAVE_AS_PATTERN,
  SYS_ID_PATTERN,
  TABLE_NAME_PATTERN
} from './bulk-limits.js';
import { docsToolDefinitions } from './docs/tool-definitions.js';
import { handleDocsTool } from './docs/tool-handlers.js';
import { InstanceCredentialStore } from './instance-credential-store.js';
import { defaultUsageTracker } from './usage-telemetry.js';
import {
  buildFixScriptFileContent,
  fileTimestamp,
  toFileNameFragment,
  toJavaScriptLiteral,
  validateFixScriptName,
  writeFixScriptFile
} from './generated-scripts.js';
import {
  instanceToolDefinitions,
  isInstanceSetupTool,
  handleInstanceSetupTool
} from './instance-tools.js';
import {
  NOT_RUN as SCRIPT_PROCESSOR_NOT_RUN,
  UNKNOWN_OUTCOME as SCRIPT_PROCESSOR_UNKNOWN_OUTCOME
} from './script-processor.js';
import { createAtfToolDefinitions, handleAtfTool } from './cicd-atf.js';
import { ToolArgumentError, validateToolArguments } from './tool-arguments.js';

const INSTANCE_MANAGEMENT_TOOLS = new Set([
  'SN-Set-Instance',
  'SN-Get-Current-Instance'
]);

const QUERY_TABLE_INPUT_SCHEMA = Object.freeze({
  type: 'object',
  properties: {
    table_name: {
      type: 'string',
      description: 'ServiceNow table name (e.g., "incident", "sys_user", "cmdb_ci") (required)'
    },
    query: {
      type: 'string',
      description: 'ServiceNow encoded query string (e.g., "state=1^priority=1") (optional)'
    },
    fields: {
      type: 'string',
      description: 'Comma-separated list of fields to return (optional)'
    },
    limit: {
      type: 'number',
      description: 'Maximum number of records to return (default: 25)',
      default: 25
    },
    offset: {
      type: 'number',
      description: 'Number of records to skip for pagination (optional)'
    },
    order_by: {
      type: 'string',
      description: 'Field to sort by (e.g., "created_on" or "-priority" for descending) (optional)'
    }
  },
  required: ['table_name']
});

const INSTANCE_PARAMETER_SCHEMA = Object.freeze({
  type: 'string',
  description: 'Configured ServiceNow instance name. Optional; uses the current instance when omitted.'
});

function addInstanceParameter(tools) {
  for (const tool of tools) {
    if (tool.name.startsWith('SN-Docs-') || INSTANCE_MANAGEMENT_TOOLS.has(tool.name) || isInstanceSetupTool(tool.name)) {
      continue;
    }

    tool.inputSchema.properties.instance = INSTANCE_PARAMETER_SCHEMA;
  }

  return tools;
}

export async function createMcpServer(serviceNowClient, options = {}) {
  const instanceConfigManager = options.configManager || configManager;
  const instanceRegistry = options.instanceRegistry || options.registry || instanceConfigManager?.registry;
  const instanceCredentialStore = options.credentialStore || new InstanceCredentialStore();
  const docsOnly = options.docsOnly === true;
  const createServiceNowClient = options.createServiceNowClient || ((instance) => {
    const client = new ServiceNowClient(
      instance.url,
      instance.username,
      instance.password,
      instanceToClientOptions(instance, { credentialStore: instanceCredentialStore })
    );
    client.currentInstanceName = instance.name;
    return client;
  });
  const instanceClients = new Map();
  const server = new Server(
    {
      name: PACKAGE_NAME,
      version: PACKAGE_VERSION,
    },
    {
      capabilities: {
        tools: {},
        resources: {},
        prompts: {}
      }
    }
  );
  // Per-request progress state. The MCP progressToken and the monotonically
  // increasing `progress` counter belong to a single in-flight tool call,
  // not to the (memoized, cross-request-shared) ServiceNow client instance.
  // AsyncLocalStorage threads that per-request store through every `await`
  // inside the handler -- including deep inside servicenow-client.js's
  // notifyProgress() calls -- without adding a signature parameter anywhere.
  const progressContext = new AsyncLocalStorage();

  const configureProgressNotifications = (client) => {
    if (!client?.setProgressCallback) {
      return;
    }

    client.setProgressCallback((message, current, total) => {
      const ctx = progressContext.getStore();

      // Per MCP spec, progress notifications are only valid for requests
      // that opted in with a progressToken. Without one, send nothing.
      // Likewise, once this request's own notification has failed to send,
      // stop retrying for the rest of this request only.
      if (!ctx || ctx.token === null || ctx.token === undefined || ctx.failed) {
        return;
      }

      let progress = Number.isFinite(current) ? current : ctx.lastProgress + 1;
      if (progress <= ctx.lastProgress) {
        progress = ctx.lastProgress + 1;
      }
      ctx.lastProgress = progress;

      const params = {
        progressToken: ctx.token,
        progress,
        message
      };

      if (Number.isFinite(total)) {
        params.total = total;
      }

      try {
        const result = server.notification({
          method: 'notifications/progress',
          params
        });

        if (result && typeof result.then === 'function') {
          result.catch((error) => {
            console.error('Progress notification dropped:', error.message);
            // Stop the doomed retry loop for this request only. Other
            // concurrent (and future) requests keep their own store entry
            // and are unaffected.
            ctx.failed = true;
          });
        }
      } catch (error) {
        console.error('Failed to send progress notification:', error.message);
      }
    });
  };

  configureProgressNotifications(serviceNowClient);

  const resolveClient = (instanceName) => {
    if (!instanceName) {
      return serviceNowClient;
    }

    if (!instanceClients.has(instanceName)) {
      const instance = instanceConfigManager.getInstance(instanceName);
      const client = createServiceNowClient(instance);
      client.currentInstanceName = instance.name;
      configureProgressNotifications(client);
      instanceClients.set(instanceName, client);
    }

    return instanceClients.get(instanceName);
  };

  // Load table metadata
  let tableMetadata = {};
  try {
    const metadataPath = path.resolve(path.dirname(import.meta.url.replace('file://', '')), 'config/comprehensive-table-definitions.json');
    const rawData = await fs.readFile(metadataPath, 'utf-8');
    const fullData = JSON.parse(rawData);

    // Extract just the table definitions, filtering out metadata
    Object.entries(fullData).forEach(([key, value]) => {
      if (!key.startsWith('_') && typeof value === 'object' && value.table) {
        tableMetadata[key] = value;
      }
    });

    console.error(`✅ Loaded metadata for ${Object.keys(tableMetadata).length} ServiceNow tables`);
  } catch (error) {
    console.error('⚠️  Failed to load table metadata:', error.message);
  }

  // Set up consolidated tool handlers
  const listTools = async () => {
    console.error(`📋 Tool list requested by Claude Code`);

    if (docsOnly) {
      console.error(`✅ Returning ${instanceToolDefinitions.length + docsToolDefinitions.length} docs-only tools to Claude Code`);
      return { tools: [...instanceToolDefinitions, ...docsToolDefinitions] };
    }

    const tools = [
      {
        name: 'SN-Set-Instance',
        description: 'Switch to a different ServiceNow instance. Use this at the start of your session to target a specific instance (dev, test, prod, etc.). Lists available instances if no name provided.',
        inputSchema: {
          type: 'object',
          properties: {
            instance_name: {
              type: 'string',
              description: 'Name of the instance to switch to (e.g., "dev", "prod", "test"). Leave empty to list available instances.'
            }
          }
        }
      },
      {
        name: 'SN-Get-Current-Instance',
        description: 'Get information about the currently active ServiceNow instance',
        inputSchema: {
          type: 'object',
          properties: {}
        }
      },
      {
        name: 'SN-Query-Table',
        description: 'Query any ServiceNow table by name with flexible filtering',
        inputSchema: structuredClone(QUERY_TABLE_INPUT_SCHEMA)
      },
      {
        name: 'SN-Create-Record',
        description: 'Create a record in any ServiceNow table by name. WARNING: For catalog_ui_policy_action table, fields ui_policy and catalog_variable cannot be set via REST API - use SN-Execute-Background-Script with setValue() after creation.',
        inputSchema: {
          type: 'object',
          properties: {
            table_name: {
              type: 'string',
              description: 'ServiceNow table name (e.g., "incident", "sys_user", "cmdb_ci") (required)'
            },
            data: {
              type: 'object',
              description: 'Record data as key-value pairs (e.g., {"short_description": "Test", "priority": 1}) (required)'
            }
          },
          required: ['table_name', 'data']
        }
      },
      {
        name: 'SN-Get-Record',
        description: 'Get a specific record from any ServiceNow table by sys_id',
        inputSchema: {
          type: 'object',
          properties: {
            table_name: {
              type: 'string',
              description: 'ServiceNow table name (e.g., "incident", "sys_user", "cmdb_ci") (required)'
            },
            sys_id: {
              type: 'string',
              description: 'System ID of the record to retrieve (required)'
            },
            fields: {
              type: 'string',
              description: 'Comma-separated list of fields to return (optional)'
            }
          },
          required: ['table_name', 'sys_id']
        }
      },
      {
        name: 'SN-Update-Record',
        description: 'Update a record in any ServiceNow table by sys_id',
        inputSchema: {
          type: 'object',
          properties: {
            table_name: {
              type: 'string',
              description: 'ServiceNow table name (e.g., "incident", "sys_user", "cmdb_ci") (required)'
            },
            sys_id: {
              type: 'string',
              description: 'System ID of the record to update (required)'
            },
            data: {
              type: 'object',
              description: 'Record data to update as key-value pairs (e.g., {"state": 6, "resolution_notes": "Fixed"}) (required)'
            }
          },
          required: ['table_name', 'sys_id', 'data']
        }
      },
      {
        name: 'SN-Get-Table-Schema',
        description: 'Get the schema/metadata for any ServiceNow table including required fields, common fields, and field descriptions',
        inputSchema: {
          type: 'object',
          properties: {
            table_name: {
              type: 'string',
              description: 'ServiceNow table name (required)'
            }
          },
          required: ['table_name']
        }
      },
      {
        name: 'SN-List-Available-Tables',
        description: 'List all available ServiceNow tables with their descriptions and capabilities',
        inputSchema: {
          type: 'object',
          properties: {
            category: {
              type: 'string',
              description: 'Filter by category: "core_itsm", "platform", "service_catalog", "cmdb", or "all" (optional)'
            }
          },
          required: []
        }
      },
      // Convenience tools for most common operations
      {
        name: 'SN-List-Incidents',
        description: 'List Incident records with filtering and pagination',
        inputSchema: {
          type: 'object',
          properties: {
            state: {
              type: 'string',
              description: 'Filter by state (e.g., "New", "In Progress", "Resolved") (optional)'
            },
            priority: {
              type: 'number',
              description: 'Filter by priority (1-5) (optional)'
            },
            query: {
              type: 'string',
              description: 'ServiceNow encoded query string (e.g., "state=1^priority=1") (optional)'
            },
            limit: {
              type: 'number',
              description: 'Maximum number of records to return (default: 25)',
              default: 25
            },
            offset: {
              type: 'number',
              description: 'Number of records to skip for pagination (optional)'
            },
            fields: {
              type: 'string',
              description: 'Comma-separated list of fields to return (optional)'
            },
            order_by: {
              type: 'string',
              description: 'Field to sort by (e.g., "created_on" or "-priority" for descending) (optional)'
            }
          },
          required: []
        }
      },
      {
        name: 'SN-Create-Incident',
        description: 'Create a new Incident',
        inputSchema: {
          type: 'object',
          properties: {
            short_description: { type: 'string', description: 'short description (required)' },
            description: { type: 'string', description: 'description (optional)' },
            caller_id: { type: 'string', description: 'caller id (optional)' },
            category: { type: 'string', description: 'category (optional)' },
            subcategory: { type: 'string', description: 'subcategory (optional)' },
            urgency: { type: 'string', description: 'urgency (optional)' },
            impact: { type: 'string', description: 'impact (optional)' },
            priority: { type: 'string', description: 'priority (optional)' },
            assigned_to: { type: 'string', description: 'assigned to (optional)' },
            assignment_group: { type: 'string', description: 'assignment group (optional)' },
            state: { type: 'string', description: 'state (optional)' },
            work_notes: { type: 'string', description: 'work notes (optional)' },
            sys_created_by: { type: 'string', description: 'sys created by (optional)' },
            sys_created_on: { type: 'string', description: 'sys created on (optional)' },
            sys_updated_by: { type: 'string', description: 'sys updated by (optional)' },
            sys_updated_on: { type: 'string', description: 'sys updated on (optional)' }
          },
          required: ['short_description']
        }
      },
      {
        name: 'SN-Get-Incident',
        description: 'Get a Incident by ID',
        inputSchema: {
          type: 'object',
          properties: {
            sys_id: { type: 'string', description: 'System ID' }
          },
          required: ['sys_id']
        }
      },
      {
        name: 'SN-List-SysUsers',
        description: 'List Sys User records with filtering and pagination',
        inputSchema: {
          type: 'object',
          properties: {
            query: {
              type: 'string',
              description: 'ServiceNow encoded query string (e.g., "state=1^priority=1") (optional)'
            },
            limit: {
              type: 'number',
              description: 'Maximum number of records to return (default: 25)',
              default: 25
            },
            offset: {
              type: 'number',
              description: 'Number of records to skip for pagination (optional)'
            },
            fields: {
              type: 'string',
              description: 'Comma-separated list of fields to return (optional)'
            },
            order_by: {
              type: 'string',
              description: 'Field to sort by (e.g., "created_on" or "-priority" for descending) (optional)'
            }
          },
          required: []
        }
      },
      {
        name: 'SN-List-CmdbCis',
        description: 'List Cmdb Ci records with filtering and pagination',
        inputSchema: {
          type: 'object',
          properties: {
            query: {
              type: 'string',
              description: 'ServiceNow encoded query string (e.g., "state=1^priority=1") (optional)'
            },
            limit: {
              type: 'number',
              description: 'Maximum number of records to return (default: 25)',
              default: 25
            },
            offset: {
              type: 'number',
              description: 'Number of records to skip for pagination (optional)'
            },
            fields: {
              type: 'string',
              description: 'Comma-separated list of fields to return (optional)'
            },
            order_by: {
              type: 'string',
              description: 'Field to sort by (e.g., "created_on" or "-priority" for descending) (optional)'
            }
          },
          required: []
        }
      },
      {
        name: 'SN-List-SysUserGroups',
        description: 'List Sys User Group records with filtering and pagination',
        inputSchema: {
          type: 'object',
          properties: {
            query: {
              type: 'string',
              description: 'ServiceNow encoded query string (e.g., "state=1^priority=1") (optional)'
            },
            limit: {
              type: 'number',
              description: 'Maximum number of records to return (default: 25)',
              default: 25
            },
            offset: {
              type: 'number',
              description: 'Number of records to skip for pagination (optional)'
            },
            fields: {
              type: 'string',
              description: 'Comma-separated list of fields to return (optional)'
            },
            order_by: {
              type: 'string',
              description: 'Field to sort by (e.g., "created_on" or "-priority" for descending) (optional)'
            }
          },
          required: []
        }
      },
      {
        name: 'SN-List-ChangeRequests',
        description: 'List Change Request records with filtering and pagination',
        inputSchema: {
          type: 'object',
          properties: {
            state: {
              type: 'string',
              description: 'Filter by change state (optional)'
            },
            type: {
              type: 'string',
              description: 'Filter by change type (e.g., "Normal", "Emergency") (optional)'
            },
            query: {
              type: 'string',
              description: 'ServiceNow encoded query string (e.g., "state=1^priority=1") (optional)'
            },
            limit: {
              type: 'number',
              description: 'Maximum number of records to return (default: 25)',
              default: 25
            },
            offset: {
              type: 'number',
              description: 'Number of records to skip for pagination (optional)'
            },
            fields: {
              type: 'string',
              description: 'Comma-separated list of fields to return (optional)'
            },
            order_by: {
              type: 'string',
              description: 'Field to sort by (e.g., "created_on" or "-priority" for descending) (optional)'
            }
          },
          required: []
        }
      },
      {
        name: 'SN-Set-Update-Set',
        description: 'Set the current update set through the ServiceNow UI picker and verify, in the same session, that it took effect. If the automated change fails or cannot be verified, a fix script is written to ./scripts for manual execution instead.',
        inputSchema: {
          type: 'object',
          properties: {
            update_set_sys_id: {
              type: 'string',
              description: 'sys_id of the update set to make current: 32 lowercase hexadecimal characters (required)'
            }
          },
          required: ['update_set_sys_id']
        }
      },
      {
        name: 'SN-Get-Current-Update-Set',
        description: 'Get the currently active update set',
        inputSchema: {
          type: 'object',
          properties: {},
          required: []
        }
      },
      {
        name: 'SN-List-Update-Sets',
        description: 'List available update sets',
        inputSchema: {
          type: 'object',
          properties: {
            query: {
              type: 'string',
              description: 'ServiceNow encoded query string (e.g., "state=in progress") (optional)'
            },
            limit: {
              type: 'number',
              description: 'Maximum number of records to return (default: 25)',
              default: 25
            },
            offset: {
              type: 'number',
              description: 'Number of records to skip for pagination (optional)'
            },
            fields: {
              type: 'string',
              description: 'Comma-separated list of fields to return (optional)'
            },
            order_by: {
              type: 'string',
              description: 'Field to sort by (e.g., "created_on" or "-sys_created_on" for descending) (optional)'
            }
          },
          required: []
        }
      },
      {
        name: 'SN-Set-Current-Application',
        description: 'Set the current application scope using the UI picker and verify the change in the same session. The picker alone is session-only, so this also saves the scope in the session user\'s apps.current_app user preference (sys_user_preference; updated if it exists, otherwise inserted) and reads it back. Needs write access to sys_user_preference for the session user (the saved preference is not attempted when the picker change is not verified). Reports the previous scope; returns an error if the change or the saved preference cannot be verified.',
        inputSchema: {
          type: 'object',
          properties: {
            app_sys_id: {
              type: 'string',
              description: 'sys_id of the sys_app record to make current, or "global" for the Global scope (required)'
            }
          },
          required: ['app_sys_id']
        }
      },
      {
        name: 'SN-List-Problems',
        description: 'List Problem records with filtering and pagination',
        inputSchema: {
          type: 'object',
          properties: {
            query: {
              type: 'string',
              description: 'ServiceNow encoded query string (e.g., "state=1^priority=1") (optional)'
            },
            limit: {
              type: 'number',
              description: 'Maximum number of records to return (default: 25)',
              default: 25
            },
            offset: {
              type: 'number',
              description: 'Number of records to skip for pagination (optional)'
            },
            fields: {
              type: 'string',
              description: 'Comma-separated list of fields to return (optional)'
            },
            order_by: {
              type: 'string',
              description: 'Field to sort by (e.g., "created_on" or "-priority" for descending) (optional)'
            }
          },
          required: []
        }
      },
      {
        name: 'SN-Natural-Language-Search',
        description: 'Search ServiceNow records using natural language queries. Converts human-readable queries into ServiceNow encoded queries and executes them. Supports: Priority (P1-P5, high/low), Assignment (assigned to me, unassigned, assigned to <name>), Dates (created today, last 7 days, recent), States (new/open/closed/in progress), Content (about SAP, containing error), Impact/Urgency (high/medium/low), Numbers (number is INC0012345). Examples: "find all P1 incidents", "show recent problems assigned to me", "high priority changes created last week", "open incidents about SAP", "unassigned P2 incidents created today". Returns both the parsed encoded query and matching records with pattern analysis.',
        inputSchema: {
          type: 'object',
          properties: {
            query: {
              type: 'string',
              maxLength: 2048,
              description: 'Natural language query, at most 2048 characters (e.g., "high priority incidents assigned to me", "recent problems about database") (required)'
            },
            table: {
              type: 'string',
              description: 'Target ServiceNow table name (default: "incident"). Common tables: incident, problem, change_request, sys_user, cmdb_ci',
              default: 'incident'
            },
            limit: {
              type: 'number',
              description: 'Maximum number of records to return (default: 25)',
              default: 25
            },
            fields: {
              type: 'string',
              description: 'Comma-separated list of fields to return (optional)'
            },
            order_by: {
              type: 'string',
              description: 'Field to sort by (e.g., "sys_created_on" or "-priority" for descending) (optional)'
            },
            show_patterns: {
              type: 'boolean',
              description: 'Include pattern matching details in response (default: true)',
              default: true
            }
          },
          required: ['query']
        }
      },
      {
        name: 'SN-Execute-Background-Script',
        description: 'Executes server-side JavaScript the way Scripts - Background does. Use for complex GlideRecord operations the CRUD tools cannot express. By default (wait: true) the script is POSTed once to the instance\'s /sys.scripts.do processor as the authenticated user, and the response is parsed into success/failure, output lines, errors, the scope it ran in, and links to its Script Execution History and rollback context. Requires the admin role. A rollback context is recorded by default (record_for_rollback), so the run\'s record changes can be rolled back from that context. The processor runs in the authenticated user\'s own session, so that user\'s current update set is expected to capture tracked configuration writes, and `scope` picks the application scope. The script request is never retried: a timeout, 5xx, or dropped connection is reported as an unknown outcome (check Script Execution History; do not re-run blindly). Only when the processor provably did not run the script (HTTP 401/403/404, a login page, or a connection error before sending) does it fall back to a sys_trigger job, and the response says so. The sys_trigger path (that fallback, or wait: false) runs in the scheduler\'s own session, not the caller\'s: tracked configuration writes may be captured into the Default update set (verify sys_update_xml and move rows with SN-Move-Records-To-Update-Set), GlideUpdateSet calls in it cannot change the update set other tools or the UI use (use SN-Set-Update-Set), and no rollback context is recorded. As a fallback it polls syslog for a correlation marker and reports "completed", "failed", or "timeout" (not a success); wait: false returns only trigger scheduling metadata immediately (see issue #40).',
        inputSchema: {
          type: 'object',
          properties: {
            script: {
              type: 'string',
              description: 'JavaScript code to execute (required)'
            },
            description: {
              type: 'string',
              description: 'Why the script is being run (optional). Flattened to one line and appended to the script as a trailing comment, so it is recorded on the run\'s Script Execution History record.'
            },
            scope: {
              type: 'string',
              maxLength: 100,
              description: 'Application scope to run in: an application sys_id, a scope name (e.g. "x_acme_app"), or "global" (optional; the processor default applies when omitted). Unknown scopes are rejected before anything runs. Only supported with wait: true; a non-global scope also rules out the sys_trigger fallback.'
            },
            record_for_rollback: {
              type: 'boolean',
              description: 'Record a rollback context so the run\'s record changes can be reverted (default true). Applies to the /sys.scripts.do path only.',
              default: true
            },
            wait: {
              type: 'boolean',
              description: 'If true (default), run through /sys.scripts.do and return the parsed result. If false, schedule a sys_trigger job and return immediately with only trigger scheduling metadata (fire-and-forget).',
              default: true
            }
          },
          required: ['script']
        }
      },
      {
        name: 'SN-Create-Fix-Script',
        description: '⚠️ CREATES (not executes) a fix script file for MANUAL execution. ServiceNow REST API does NOT support direct script execution. This tool generates a .js file in /scripts/ directory with full instructions and optional auto-delete flag. You MUST manually copy and run the script in ServiceNow UI: System Definition → Scripts - Background. Use for: linking UI Policy Actions, setting update sets, complex GlideRecord operations that cannot be done via REST API.',
        inputSchema: {
          type: 'object',
          properties: {
            script_name: {
              type: 'string',
              description: 'Base name for the script file, without path or extension: 1-100 letters, digits, ".", "_" or "-", starting with a letter or digit, and not a Windows device name such as CON, NUL, COM1 or LPT1 (e.g., "link_ui_policy_actions") (required)',
              pattern: '^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$'
            },
            script_content: {
              type: 'string',
              description: 'JavaScript code content (required)'
            },
            description: {
              type: 'string',
              description: 'Description of what the script does (optional)'
            },
            auto_delete: {
              type: 'boolean',
              description: 'If true, script file will be deleted after you confirm execution (default: false)',
              default: false
            }
          },
          required: ['script_name', 'script_content']
        }
      },
      ...createAtfToolDefinitions(),
      {
        name: 'SN-Discover-Table-Schema',
        description: 'Deep schema introspection with ServiceNow-specific metadata including type codes, choice tables, and relationships',
        inputSchema: {
          type: 'object',
          properties: {
            table_name: {
              type: 'string',
              description: 'ServiceNow table name (required)'
            },
            include_type_codes: {
              type: 'boolean',
              description: 'Show internal type codes (e.g., 1=Choice, 5=Select Box) (optional)',
              default: false
            },
            include_choice_tables: {
              type: 'boolean',
              description: 'Show which choice tables to use (optional)',
              default: false
            },
            include_relationships: {
              type: 'boolean',
              description: 'Show parent/child table relationships (optional)',
              default: false
            },
            include_ui_policies: {
              type: 'boolean',
              description: 'Show UI policies affecting this table (optional)',
              default: false
            },
            include_business_rules: {
              type: 'boolean',
              description: 'Show business rules for this table (optional)',
              default: false
            },
            include_field_constraints: {
              type: 'boolean',
              description: 'Show field validations and defaults (optional)',
              default: false
            }
          },
          required: ['table_name']
        }
      },
      {
        name: 'SN-Batch-Create',
        description: 'Create multiple related records in one operation with variable references. Reports progress during execution. The ServiceNow Table API has no multi-record transaction: with transaction: true (default) the first failure stops the batch and the records this call already created are deleted, newest first, as a best-effort rollback. Records whose data supplied a sys_id are never deleted (they may already have existed) and are listed under not_rolled_back. The result names the failed operation, the rolled-back sys_ids and any sys_ids that could not be deleted.',
        inputSchema: {
          type: 'object',
          properties: {
            operations: {
              type: 'array',
              maxItems: MAX_BATCH_OPERATIONS,
              description: `Array of at most ${MAX_BATCH_OPERATIONS} create operations, validated as a whole before any write. Each operation can reference IDs saved by earlier operations via \${save_as_name} (or \${operation_N}); unknown or later names stay literal.`,
              items: {
                type: 'object',
                properties: {
                  table: { type: 'string', pattern: TABLE_NAME_PATTERN, description: 'Table name' },
                  data: { type: 'object', description: `Record data (at most ${MAX_OPERATION_DATA_BYTES} bytes as JSON)` },
                  save_as: { type: 'string', pattern: SAVE_AS_PATTERN, description: 'Variable name to save sys_id as (optional)' }
                },
                required: ['table', 'data']
              }
            },
            transaction: {
              type: 'boolean',
              description: 'Stop at the first failure and make a best-effort rollback of the records already created (default: true). Not an atomic transaction. With false, later operations still run and nothing is deleted.',
              default: true
            },
            progress: {
              type: 'boolean',
              description: 'Report progress notifications (default: true)',
              default: true
            }
          },
          required: ['operations']
        }
      },
      {
        name: 'SN-Batch-Update',
        description: 'Update multiple records efficiently in a single operation. Reports progress during execution.',
        inputSchema: {
          type: 'object',
          properties: {
            updates: {
              type: 'array',
              maxItems: MAX_BATCH_OPERATIONS,
              description: `Array of at most ${MAX_BATCH_OPERATIONS} update operations, validated as a whole before any write`,
              items: {
                type: 'object',
                properties: {
                  table: { type: 'string', pattern: TABLE_NAME_PATTERN, description: 'Table name' },
                  sys_id: { type: 'string', pattern: SYS_ID_PATTERN, description: 'Record sys_id (32 lowercase hex characters)' },
                  data: { type: 'object', description: `Fields to update (at most ${MAX_OPERATION_DATA_BYTES} bytes as JSON)` }
                },
                required: ['table', 'sys_id', 'data']
              }
            },
            stop_on_error: {
              type: 'boolean',
              description: 'Stop processing on first error (default: false)',
              default: false
            },
            progress: {
              type: 'boolean',
              description: 'Report progress notifications (default: true)',
              default: true
            }
          },
          required: ['updates']
        }
      },
      {
        name: 'SN-Explain-Field',
        description: 'Get comprehensive explanation of a specific field including type, constraints, and known issues',
        inputSchema: {
          type: 'object',
          properties: {
            table: {
              type: 'string',
              description: 'Table name (required)'
            },
            field: {
              type: 'string',
              description: 'Field name (required)'
            },
            include_examples: {
              type: 'boolean',
              description: 'Include usage examples (default: true)',
              default: true
            }
          },
          required: ['table', 'field']
        }
      },
      {
        name: 'SN-Validate-Configuration',
        description: 'Validate catalog item configuration including variables, UI policies, and business rules',
        inputSchema: {
          type: 'object',
          properties: {
            catalog_item: {
              type: 'string',
              description: 'Catalog item sys_id (required)'
            },
            checks: {
              type: 'object',
              description: 'Validation checks to perform',
              properties: {
                variables: {
                  type: 'object',
                  properties: {
                    check_linked: { type: 'boolean' },
                    check_types: { type: 'boolean' },
                    check_choices: { type: 'boolean' },
                    check_mandatory: { type: 'boolean' }
                  }
                },
                ui_policies: {
                  type: 'object',
                  properties: {
                    check_conditions: { type: 'boolean' },
                    check_actions_linked: { type: 'boolean' },
                    check_variables_exist: { type: 'boolean' }
                  }
                }
              }
            }
          },
          required: ['catalog_item']
        }
      },
      {
        name: 'SN-Inspect-Update-Set',
        description: 'Inspect update set contents and verify completeness',
        inputSchema: {
          type: 'object',
          properties: {
            update_set: {
              type: 'string',
              description: 'Update set sys_id (required)'
            },
            show_components: {
              type: 'boolean',
              description: 'Show component breakdown (default: true)',
              default: true
            },
            show_dependencies: {
              type: 'boolean',
              description: 'Show missing dependencies (default: false)',
              default: false
            }
          },
          required: ['update_set']
        }
      },
      {
        name: 'SN-Create-Workflow',
        description: `Create a complete ServiceNow workflow with activities, transitions, and conditions. This tool orchestrates the entire workflow creation process: base workflow → version → activities → transitions → publish. Reports progress during creation. Limits: ${MAX_WORKFLOW_ACTIVITIES} activities, ${MAX_WORKFLOW_TRANSITIONS} transitions, ${MAX_SCRIPT_BYTES} bytes per script, ${MAX_WORKFLOW_INPUT_BYTES} bytes total; the whole input is validated before any write.`,
        inputSchema: {
          type: 'object',
          properties: {
            name: {
              type: 'string',
              maxLength: MAX_NAME_LENGTH,
              description: 'Workflow name (required)'
            },
            description: {
              type: 'string',
              description: 'Workflow description (optional)'
            },
            table: {
              type: 'string',
              pattern: TABLE_NAME_PATTERN,
              description: 'Table this workflow runs against (e.g., "incident", "change_request")'
            },
            condition: {
              type: 'string',
              maxLength: MAX_SCRIPT_BYTES,
              description: 'Condition for workflow to trigger (e.g., "state=1^priority=1") (optional)'
            },
            activities: {
              type: 'array',
              maxItems: MAX_WORKFLOW_ACTIVITIES,
              description: 'Array of activity definitions',
              items: {
                type: 'object',
                properties: {
                  id: { type: 'string', maxLength: MAX_NAME_LENGTH, description: 'Optional unique reference used by transitions and start_activity' },
                  name: { type: 'string', maxLength: MAX_NAME_LENGTH, description: 'Activity name' },
                  script: { type: 'string', maxLength: MAX_SCRIPT_BYTES, description: 'JavaScript code to execute' },
                  activity_definition_sys_id: { type: 'string', pattern: SYS_ID_PATTERN, description: 'Activity type sys_id (optional)' }
                },
                required: ['name']
              }
            },
            transitions: {
              type: 'array',
              maxItems: MAX_WORKFLOW_TRANSITIONS,
              description: 'Array of transition definitions (connects activities)',
              items: {
                type: 'object',
                properties: {
                  from: { type: 'string', maxLength: MAX_NAME_LENGTH, description: 'From activity: a declared activity id, a unique activity name, or an existing activity sys_id' },
                  to: { type: 'string', maxLength: MAX_NAME_LENGTH, description: 'To activity: a declared activity id, a unique activity name, or an existing activity sys_id' },
                  condition_script: { type: 'string', maxLength: MAX_SCRIPT_BYTES, description: 'JavaScript condition (optional)' }
                },
                required: ['from', 'to']
              }
            },
            publish: {
              type: 'boolean',
              description: 'Publish workflow after creation (default: false)',
              default: false
            },
            progress: {
              type: 'boolean',
              description: 'Report progress notifications (default: true)',
              default: true
            }
          },
          required: ['name', 'table', 'activities']
        }
      },
      {
        name: 'SN-Create-Activity',
        description: 'Create a single workflow activity with embedded JavaScript code. Use this for adding activities to existing workflows.',
        inputSchema: {
          type: 'object',
          properties: {
            workflow_version_sys_id: {
              type: 'string',
              description: 'Workflow version sys_id (required)'
            },
            name: {
              type: 'string',
              description: 'Activity name (required)'
            },
            script: {
              type: 'string',
              description: 'JavaScript code to execute in this activity (optional)'
            },
            activity_definition_sys_id: {
              type: 'string',
              description: 'Activity type sys_id (optional - defaults to generic activity)'
            },
            x: {
              type: 'number',
              description: 'X coordinate on canvas (default: 100)'
            },
            y: {
              type: 'number',
              description: 'Y coordinate on canvas (default: 100)'
            }
          },
          required: ['workflow_version_sys_id', 'name']
        }
      },
      {
        name: 'SN-Create-Transition',
        description: 'Create a transition between two workflow activities with optional condition',
        inputSchema: {
          type: 'object',
          properties: {
            from_activity_sys_id: {
              type: 'string',
              description: 'From activity sys_id (required)'
            },
            to_activity_sys_id: {
              type: 'string',
              description: 'To activity sys_id (required)'
            },
            condition_script: {
              type: 'string',
              description: 'JavaScript condition for this transition (optional)'
            },
            order: {
              type: 'number',
              description: 'Transition order (default: 1)'
            }
          },
          required: ['from_activity_sys_id', 'to_activity_sys_id']
        }
      },
      {
        name: 'SN-Publish-Workflow',
        description: 'Publish a workflow version, setting the start activity and making it active',
        inputSchema: {
          type: 'object',
          properties: {
            version_sys_id: {
              type: 'string',
              description: 'Workflow version sys_id (required)'
            },
            start_activity_sys_id: {
              type: 'string',
              description: 'Starting activity sys_id (required)'
            }
          },
          required: ['version_sys_id', 'start_activity_sys_id']
        }
      },
      {
        name: 'SN-Move-Records-To-Update-Set',
        description: 'Move sys_update_xml records to a different update set. Supports filtering by sys_ids, time range, or source update set. Extremely useful when records end up in wrong update set (e.g., "Default" instead of custom set). Reports progress during move operation.',
        inputSchema: {
          type: 'object',
          properties: {
            update_set_id: {
              type: 'string',
              pattern: SYS_ID_PATTERN,
              description: 'Target update set sys_id to move records to (required)'
            },
            record_sys_ids: {
              type: 'array',
              maxItems: MAX_UPDATE_SET_RECORD_IDS,
              description: `Array of at most ${MAX_UPDATE_SET_RECORD_IDS} sys_update_xml sys_ids to move (optional)`,
              items: { type: 'string', pattern: SYS_ID_PATTERN }
            },
            time_range: {
              type: 'object',
              description: 'Time range to filter records (optional - format: YYYY-MM-DD HH:MM:SS)',
              properties: {
                start: { type: 'string', pattern: DATE_TIME_PATTERN, description: 'Start time (e.g., "2025-09-29 20:00:00")' },
                end: { type: 'string', pattern: DATE_TIME_PATTERN, description: 'End time (e.g., "2025-09-29 20:03:31")' }
              }
            },
            source_update_set: {
              type: 'string',
              maxLength: MAX_NAME_LENGTH,
              description: 'Filter by source update set name (e.g., "Default") (optional)'
            },
            table: {
              type: 'string',
              pattern: TABLE_NAME_PATTERN,
              description: 'Table name (default: sys_update_xml)',
              default: 'sys_update_xml'
            },
            progress: {
              type: 'boolean',
              description: 'Report progress notifications (default: true)',
              default: true
            }
          },
          required: ['update_set_id']
        }
      },
      {
        name: 'SN-Clone-Update-Set',
        description: 'Clone an entire update set with all its sys_update_xml records. Creates a complete copy for backup, testing, or branching development work. Reports progress during cloning operation.',
        inputSchema: {
          type: 'object',
          properties: {
            source_update_set_id: {
              type: 'string',
              pattern: SYS_ID_PATTERN,
              description: 'Source update set sys_id to clone (required)'
            },
            new_name: {
              type: 'string',
              maxLength: MAX_NAME_LENGTH,
              description: 'Name for the new cloned update set (required)'
            },
            progress: {
              type: 'boolean',
              description: 'Report progress notifications (default: true)',
              default: true
            }
          },
          required: ['source_update_set_id', 'new_name']
        }
      },
      // Incident convenience tools
      {
        name: 'SN-Add-Comment',
        description: 'Add a comment to an incident. Accepts incident number for better UX.',
        inputSchema: {
          type: 'object',
          properties: {
            incident_number: {
              type: 'string',
              description: 'Incident number (e.g., "INC0012345") (required)'
            },
            comment: {
              type: 'string',
              description: 'Comment text to add (required)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['incident_number', 'comment']
        }
      },
      {
        name: 'SN-Add-Work-Notes',
        description: 'Add work notes to an incident. Accepts incident number for better UX.',
        inputSchema: {
          type: 'object',
          properties: {
            incident_number: {
              type: 'string',
              description: 'Incident number (e.g., "INC0012345") (required)'
            },
            work_notes: {
              type: 'string',
              description: 'Work notes text to add (required)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['incident_number', 'work_notes']
        }
      },
      {
        name: 'SN-Assign-Incident',
        description: 'Assign an incident to a user and/or group. Resolves user names automatically.',
        inputSchema: {
          type: 'object',
          properties: {
            incident_number: {
              type: 'string',
              description: 'Incident number (e.g., "INC0012345") (required)'
            },
            assigned_to: {
              type: 'string',
              description: 'User name or sys_id to assign to (required)'
            },
            assignment_group: {
              type: 'string',
              description: 'Assignment group name or sys_id (optional)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['incident_number', 'assigned_to']
        }
      },
      {
        name: 'SN-Resolve-Incident',
        description: 'Resolve an incident with resolution notes and code.',
        inputSchema: {
          type: 'object',
          properties: {
            incident_number: {
              type: 'string',
              description: 'Incident number (e.g., "INC0012345") (required)'
            },
            resolution_notes: {
              type: 'string',
              description: 'Resolution notes describing the fix (required)'
            },
            resolution_code: {
              type: 'string',
              description: 'Resolution code (e.g., "Solved (Permanently)", "Solved (Work Around)") (optional)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['incident_number', 'resolution_notes']
        }
      },
      {
        name: 'SN-Close-Incident',
        description: 'Close an incident with close notes and code.',
        inputSchema: {
          type: 'object',
          properties: {
            incident_number: {
              type: 'string',
              description: 'Incident number (e.g., "INC0012345") (required)'
            },
            close_notes: {
              type: 'string',
              description: 'Close notes (required)'
            },
            close_code: {
              type: 'string',
              description: 'Close code (e.g., "Solved (Permanently)", "Solved (Work Around)") (optional)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['incident_number', 'close_notes']
        }
      },
      // Change Request convenience tools
      {
        name: 'SN-Add-Change-Comment',
        description: 'Add a comment to a change request. Accepts change number for better UX.',
        inputSchema: {
          type: 'object',
          properties: {
            change_number: {
              type: 'string',
              description: 'Change request number (e.g., "CHG0012345") (required)'
            },
            comment: {
              type: 'string',
              description: 'Comment text to add (required)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['change_number', 'comment']
        }
      },
      {
        name: 'SN-Assign-Change',
        description: 'Assign a change request to a user and/or group.',
        inputSchema: {
          type: 'object',
          properties: {
            change_number: {
              type: 'string',
              description: 'Change request number (e.g., "CHG0012345") (required)'
            },
            assigned_to: {
              type: 'string',
              description: 'User name or sys_id to assign to (required)'
            },
            assignment_group: {
              type: 'string',
              description: 'Assignment group name or sys_id (optional)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['change_number', 'assigned_to']
        }
      },
      {
        name: 'SN-Approve-Change',
        description: 'Approve a change request.',
        inputSchema: {
          type: 'object',
          properties: {
            change_number: {
              type: 'string',
              description: 'Change request number (e.g., "CHG0012345") (required)'
            },
            approval_comments: {
              type: 'string',
              description: 'Comments for the approval (optional)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['change_number']
        }
      },
      // Problem convenience tools
      {
        name: 'SN-Add-Problem-Comment',
        description: 'Add a comment to a problem. Accepts problem number for better UX.',
        inputSchema: {
          type: 'object',
          properties: {
            problem_number: {
              type: 'string',
              description: 'Problem number (e.g., "PRB0012345") (required)'
            },
            comment: {
              type: 'string',
              description: 'Comment text to add (required)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['problem_number', 'comment']
        }
      },
      {
        name: 'SN-Close-Problem',
        description: 'Close a problem with resolution information.',
        inputSchema: {
          type: 'object',
          properties: {
            problem_number: {
              type: 'string',
              description: 'Problem number (e.g., "PRB0012345") (required)'
            },
            resolution_notes: {
              type: 'string',
              description: 'Resolution notes (required)'
            },
            resolution_code: {
              type: 'string',
              description: 'Resolution code (optional)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['problem_number', 'resolution_notes']
        }
      },
      {
        name: 'SN-Catalog-Get-Item',
        description: 'Retrieve full form context for a Service Catalog item or record producer. Returns item metadata, all variables with human-readable type names, choice options, variable sets, UI policy conditions/effects, and client script names. Use this before SN-Catalog-Submit to understand exactly which fields to fill and what values are valid.',
        inputSchema: {
          type: 'object',
          properties: {
            sys_id: {
              type: 'string',
              description: 'Catalog item or record producer sys_id (required)'
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['sys_id']
        }
      },
      {
        name: 'SN-Catalog-Search-Items',
        description: 'Search or browse Service Catalog items and record producers. Use this to discover available forms before calling SN-Catalog-Get-Item to get full form details.',
        inputSchema: {
          type: 'object',
          properties: {
            keyword: {
              type: 'string',
              description: 'Keyword to match against item name or short description (optional)'
            },
            category: {
              type: 'string',
              description: 'Category sys_id to filter results (optional)'
            },
            active: {
              type: 'boolean',
              description: 'Filter by active status (default: true)',
              default: true
            },
            limit: {
              type: 'integer',
              description: 'Maximum number of results to return (default: 25)',
              default: 25
            },
            include_producers: {
              type: 'boolean',
              description: 'Also search record producers in addition to catalog items (default: true)',
              default: true
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          }
        }
      },
      {
        name: 'SN-Catalog-Submit',
        description: 'Submit a Service Catalog form (catalog item or record producer). Provide the catalog item sys_id and a map of variable names to values. Use SN-Catalog-Get-Item first to discover required variables, their types, and valid choices. Returns the resulting request/task numbers.',
        inputSchema: {
          type: 'object',
          properties: {
            sys_id: {
              type: 'string',
              description: 'Catalog item or record producer sys_id (required)'
            },
            variables: {
              type: 'object',
              description: 'Map of variable name to value, e.g. { "requested_for": "jsmith", "justification": "Need access for project X" } (required)',
              additionalProperties: true
            },
            requested_for: {
              type: 'string',
              description: 'User sys_id or username to request on behalf of (optional, defaults to authenticated user)'
            },
            quantity: {
              type: 'integer',
              description: 'Quantity to order (default: 1)',
              default: 1
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          },
          required: ['sys_id', 'variables']
        }
      },
      {
        name: 'SN-Catalog-Get-Categories',
        description: 'List Service Catalog categories so you can browse available form families. Use the returned sys_ids with SN-Catalog-Search-Items to filter forms by category.',
        inputSchema: {
          type: 'object',
          properties: {
            query: {
              type: 'string',
              description: 'Encoded query to filter categories (optional, e.g. "active=true")'
            },
            limit: {
              type: 'integer',
              description: 'Maximum number of results to return (default: 50)',
              default: 50
            },
            instance: {
              type: 'string',
              description: 'Instance name (optional, uses default if not specified)'
            }
          }
        }
      },
      ...instanceToolDefinitions,
      ...docsToolDefinitions
    ];

    console.error(`✅ Returning ${tools.length} consolidated tools to Claude Code`);
    return { tools: addInstanceParameter(tools) };
  };
  server.setRequestHandler(ListToolsRequestSchema, listTools);

  const dispatchToolCall = async (request) => {
    const { name, arguments: args } = request.params;
    let requestClient = null;

    try {
      if (isInstanceSetupTool(name)) {
        return await handleInstanceSetupTool(name, args, {
          docsOnly,
          configManager: instanceConfigManager,
          instanceRegistry,
          credentialStore: instanceCredentialStore,
          diagnosticLogger: options.instanceDiagnosticLogger,
          onConfigReload: options.onConfigReload || (() => {
            instanceClients.clear();
          })
        });
      }

      if (name.startsWith('SN-Docs-')) {
        return await handleDocsTool(name, args);
      }

      if (docsOnly) {
        throw new Error(`Tool ${name} is unavailable in docs-only mode`);
      }

      requestClient = resolveClient(args?.instance);

      switch (name) {
        case 'SN-Set-Instance': {
          const { instance_name } = args;

          // If no instance name provided, list available instances
          if (!instance_name) {
            const instances = instanceConfigManager.listInstances();
            return {
              content: [{
                type: 'text',
                text: JSON.stringify({
                  message: 'Available ServiceNow instances',
                  current_instance: serviceNowClient.getCurrentInstance(),
                  instances: instances
                }, null, 2)
              }]
            };
          }

          // Get instance configuration
          const instance = instanceConfigManager.getInstance(instance_name);

          // Switch the client to the new instance
          serviceNowClient.setInstance(
            instance.url,
            instance.username,
            instance.password,
            instance.name,
            instanceToClientOptions(instance, { credentialStore: instanceCredentialStore })
          );

          console.error(`🔄 Switched to instance: ${instance.name} (${instance.url})`);

          return {
            content: [{
              type: 'text',
              text: JSON.stringify({
                success: true,
                message: `Switched to ServiceNow instance: ${instance.name}`,
                instance: {
                  name: instance.name,
                  url: instance.url,
                  description: instance.description
                }
              }, null, 2)
            }]
          };
        }

        case 'SN-Get-Current-Instance': {
          const currentInstance = serviceNowClient.getCurrentInstance();
          return {
            content: [{
              type: 'text',
              text: JSON.stringify({
                current_instance: currentInstance,
                message: `Currently connected to: ${currentInstance.name} (${currentInstance.url})`
              }, null, 2)
            }]
          };
        }

        case 'SN-Query-Table': {
          validateToolArguments(QUERY_TABLE_INPUT_SCHEMA, args);
          const { table_name, query, fields, limit = 25, offset, order_by } = args;

          const queryParams = {
            sysparm_limit: limit,
            sysparm_query: query,
            sysparm_fields: fields,
            sysparm_offset: offset
          };

          if (order_by) {
            queryParams.sysparm_order_by = order_by;
          }

          const results = await requestClient.getRecords(table_name, queryParams);

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} records in ${table_name}:\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        case 'SN-Create-Record': {
          const { table_name, data } = args;
          const result = await requestClient.createRecord(table_name, data);

          const metadata = tableMetadata[table_name];
          const keyField = metadata?.key_field || 'sys_id';
          const identifier = result[keyField] || result.sys_id;

          return {
            content: [{
              type: 'text',
              text: `Created ${metadata?.label || table_name} successfully: ${identifier}\n${JSON.stringify(result, null, 2)}`
            }]
          };
        }

        case 'SN-Get-Record': {
          const { table_name, sys_id, fields } = args;

          const queryParams = {};
          if (fields) queryParams.sysparm_fields = fields;

          const result = await requestClient.getRecord(table_name, sys_id, queryParams);

          return {
            content: [{
              type: 'text',
              text: JSON.stringify(result, null, 2)
            }]
          };
        }

        case 'SN-Update-Record': {
          const { table_name, sys_id, data } = args;
          const result = await requestClient.updateRecord(table_name, sys_id, data);

          const metadata = tableMetadata[table_name];
          const keyField = metadata?.key_field || 'sys_id';
          const identifier = result[keyField] || sys_id;

          return {
            content: [{
              type: 'text',
              text: `Updated ${metadata?.label || table_name} ${identifier} successfully\n${JSON.stringify(result, null, 2)}`
            }]
          };
        }

        case 'SN-Get-Table-Schema': {
          const { table_name } = args;
          const schema = tableMetadata[table_name];

          if (!schema) {
            // FALLBACK: Try to fetch schema from ServiceNow API
            console.error(`⚠️  Table "${table_name}" not in local metadata, attempting API fallback...`);
            try {
              const apiSchema = await requestClient.discoverTableSchema(table_name, {
                include_type_codes: false,
                include_choice_tables: false,
                include_relationships: false
              });

              return {
                content: [{
                  type: 'text',
                  text: `Schema for ${table_name} (fetched from ServiceNow API):\n${JSON.stringify({
                    table_name,
                    label: apiSchema.label,
                    fields: apiSchema.fields,
                    source: 'live_api',
                    note: 'This table is not in local metadata. Consider adding it to comprehensive-table-definitions.json for faster lookups.'
                  }, null, 2)}`
                }]
              };
            } catch (error) {
              return {
                content: [{
                  type: 'text',
                  text: `No schema metadata found for table "${table_name}" in local cache, and API lookup failed: ${error.message}. The table may not exist or you may not have permissions. Use SN-Query-Table to attempt to query it.`
                }],
                isError: false
              };
            }
          }

          return {
            content: [{
              type: 'text',
              text: JSON.stringify({
                table_name,
                label: schema.label,
                key_field: schema.key_field,
                display_field: schema.display_field,
                required_fields: schema.required_fields || [],
                common_fields: schema.common_fields || [],
                operations: schema.operations || ['create', 'read', 'update', 'list'],
                description: schema.description,
                package: schema.package,
                source: 'local_cache'
              }, null, 2)
            }]
          };
        }

        case 'SN-List-Available-Tables': {
          const { category } = args;

          const categories = {
            core_itsm: ['incident', 'change_request', 'problem', 'change_task', 'problem_task'],
            platform: ['sys_user', 'sys_user_group', 'sys_db_object', 'sys_dictionary', 'sys_properties'],
            service_catalog: ['sc_request', 'sc_req_item', 'sc_cat_item', 'sc_category'],
            cmdb: ['cmdb_ci', 'cmdb_ci_computer', 'cmdb_ci_server', 'cmdb_rel_ci']
          };

          let tablesToList = Object.keys(tableMetadata);

          if (category && category !== 'all' && categories[category]) {
            tablesToList = tablesToList.filter(t => categories[category].includes(t));
          }

          const tableList = tablesToList.map(tableName => {
            const meta = tableMetadata[tableName];
            return {
              table_name: tableName,
              label: meta.label,
              description: meta.description,
              key_field: meta.key_field,
              priority: meta.priority,
              package: meta.package
            };
          });

          return {
            content: [{
              type: 'text',
              text: `Available ServiceNow tables (${tableList.length} total):\n${JSON.stringify(tableList, null, 2)}`
            }]
          };
        }

        // Convenience tool handlers
        case 'SN-List-Incidents': {
          const { state, priority, query, limit = 25, offset, fields, order_by } = args;

          let finalQuery = query || '';
          if (state && !finalQuery.includes('state')) {
            finalQuery += (finalQuery ? '^' : '') + `state=${state}`;
          }
          if (priority && !finalQuery.includes('priority')) {
            finalQuery += (finalQuery ? '^' : '') + `priority=${priority}`;
          }

          const queryParams = {
            sysparm_limit: limit,
            sysparm_query: finalQuery || undefined,
            sysparm_fields: fields,
            sysparm_offset: offset
          };

          if (order_by) {
            queryParams.sysparm_order_by = order_by;
          }

          const results = await requestClient.getRecords('incident', queryParams);

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} Incident(s):\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        case 'SN-Create-Incident': {
          const { instance: _instance, ...incidentData } = args;
          const result = await requestClient.createRecord('incident', incidentData);
          return {
            content: [{
              type: 'text',
              text: `Created Incident: ${result.number}\n${JSON.stringify(result, null, 2)}`
            }]
          };
        }

        case 'SN-Get-Incident': {
          const result = await requestClient.getRecord('incident', args.sys_id);
          return {
            content: [{
              type: 'text',
              text: JSON.stringify(result, null, 2)
            }]
          };
        }

        case 'SN-List-SysUsers': {
          const { query, limit = 25, offset, fields, order_by } = args;

          const queryParams = {
            sysparm_limit: limit,
            sysparm_query: query,
            sysparm_fields: fields,
            sysparm_offset: offset
          };

          if (order_by) {
            queryParams.sysparm_order_by = order_by;
          }

          const results = await requestClient.getRecords('sys_user', queryParams);

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} Sys User(s):\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        case 'SN-List-CmdbCis': {
          const { query, limit = 25, offset, fields, order_by } = args;

          const queryParams = {
            sysparm_limit: limit,
            sysparm_query: query,
            sysparm_fields: fields,
            sysparm_offset: offset
          };

          if (order_by) {
            queryParams.sysparm_order_by = order_by;
          }

          const results = await requestClient.getRecords('cmdb_ci', queryParams);

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} Cmdb Ci(s):\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        case 'SN-List-SysUserGroups': {
          const { query, limit = 25, offset, fields, order_by } = args;

          const queryParams = {
            sysparm_limit: limit,
            sysparm_query: query,
            sysparm_fields: fields,
            sysparm_offset: offset
          };

          if (order_by) {
            queryParams.sysparm_order_by = order_by;
          }

          const results = await requestClient.getRecords('sys_user_group', queryParams);

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} Sys User Group(s):\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        case 'SN-List-ChangeRequests': {
          const { state, type, query, limit = 25, offset, fields, order_by } = args;

          let finalQuery = query || '';
          if (state && !finalQuery.includes('state')) {
            finalQuery += (finalQuery ? '^' : '') + `state=${state}`;
          }
          if (type && !finalQuery.includes('type')) {
            finalQuery += (finalQuery ? '^' : '') + `type=${type}`;
          }

          const queryParams = {
            sysparm_limit: limit,
            sysparm_query: finalQuery || undefined,
            sysparm_fields: fields,
            sysparm_offset: offset
          };

          if (order_by) {
            queryParams.sysparm_order_by = order_by;
          }

          const results = await requestClient.getRecords('change_request', queryParams);

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} Change Request(s):\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        case 'SN-List-Problems': {
          const { query, limit = 25, offset, fields, order_by } = args;

          const queryParams = {
            sysparm_limit: limit,
            sysparm_query: query,
            sysparm_fields: fields,
            sysparm_offset: offset
          };

          if (order_by) {
            queryParams.sysparm_order_by = order_by;
          }

          const results = await requestClient.getRecords('problem', queryParams);

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} Problem(s):\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        case 'SN-Natural-Language-Search': {
          const { query, table = 'incident', limit = 25, fields, order_by, show_patterns = true } = args;

          console.error(`🔍 Natural language search (${typeof query === 'string' ? query.length : 0} chars) on ${String(table).slice(0, MAX_NAME_LENGTH)}`);

          // Parse natural language query
          const parseResult = parseNaturalLanguage(query, table);

          // Check if parsing succeeded
          if (!parseResult.encodedQuery) {
            return {
              content: [{
                type: 'text',
                text: `❌ Unable to parse query: "${query}"

${parseResult.suggestions.join('\n')}

Unmatched text: "${parseResult.unmatchedText}"

${show_patterns ? `\n## Supported Patterns:\n${JSON.stringify(getSupportedPatterns(), null, 2)}` : ''}`
              }]
            };
          }

          // Execute the encoded query
          const queryParams = {
            sysparm_limit: limit,
            sysparm_query: parseResult.encodedQuery,
            sysparm_fields: fields,
            sysparm_offset: 0
          };

          if (order_by) {
            queryParams.sysparm_order_by = order_by;
          }

          const results = await requestClient.getRecords(table, queryParams);

          // Build response
          let responseText = `✅ Natural Language Search Results

**Original Query:** "${query}"
**Target Table:** ${table}
**Parsed Encoded Query:** \`${parseResult.encodedQuery}\`
**Records Found:** ${results.length}/${limit}

`;

          // Add pattern matching details if requested
          if (show_patterns && parseResult.matchedPatterns.length > 0) {
            responseText += `## Matched Patterns:\n`;
            parseResult.matchedPatterns.forEach((p, idx) => {
              responseText += `${idx + 1}. **"${p.matched}"** → \`${p.condition}\`\n`;
            });
            responseText += `\n`;
          }

          // Add warnings for unmatched text
          if (parseResult.unmatchedText && parseResult.unmatchedText.length > 3) {
            responseText += `⚠️ **Unrecognized:** "${parseResult.unmatchedText}"\n\n`;
          }

          // Add results
          if (results.length > 0) {
            responseText += `## Results:\n\`\`\`json\n${JSON.stringify(results, null, 2)}\n\`\`\``;
          } else {
            responseText += `## No records found matching the query.\n\nTry adjusting your search criteria or use SN-Query-Table for more control.`;
          }

          return {
            content: [{
              type: 'text',
              text: responseText
            }]
          };
        }

        case 'SN-Set-Update-Set': {
          const { update_set_sys_id } = args;

          console.error(`🔄 Setting current update set to: ${update_set_sys_id}`);

          try {
            // UI picker write, verified in the same session; throws if the
            // change did not take effect.
            const result = await requestClient.setCurrentUpdateSet(update_set_sys_id);
            const previous = result.previous_update_set;
            return {
              content: [{
                type: 'text',
                text: `✅ Update set set to current: ${result.update_set}

🔧 Method: UI API endpoint (/api/now/ui/concoursepicker/updateset)
✅ Verification: passed${previous ? `\n↩️ Previous update set: ${previous.name || 'unknown'} (${previous.sys_id || 'unknown'})` : ''}

The update set has been set as your current update set. Refresh your ServiceNow browser to see the change in the top bar.`
              }]
            };
          } catch (error) {
            if (/must be a 32-character/.test(error.message)) {
              return { content: [{ type: 'text', text: `❌ ${error.message}` }], isError: true };
            }
            // Automated change failed or did not verify: fall back to a fix script.
            console.error('⚠️  Direct update set change failed, creating fix script...');

            const updateSet = await requestClient.getRecord('sys_update_set', update_set_sys_id);

            const scriptsDir = path.resolve(process.cwd(), 'scripts');
            const fileName = `set_update_set_${toFileNameFragment(updateSet.name)}_${fileTimestamp()}.js`;

            const fileContent = buildFixScriptFileContent({
              title: 'Fix Script: Set Current Update Set',
              createdAt: new Date().toISOString(),
              notes: [
                'Note: Automated methods failed. Manual execution required.',
                '',
                'ALTERNATIVE: Manual UI Method',
                'Navigate to System Update Sets → Local Update Sets, open the update set',
                'whose sys_id is in updateSetSysId below, and click "Make this my current set".'
              ],
              instructions: [
                'Copy the script below this comment',
                'Navigate to ServiceNow: System Definition → Scripts - Background',
                'Paste the script',
                'Click "Run script"',
                'Verify output: "Update set changed to: " followed by the update set name',
                'Refresh your browser to see the update set in the top bar'
              ],
              body: `// Set current update set using GlideUpdateSet API
var updateSetSysId = ${toJavaScriptLiteral(String(update_set_sys_id))};
var updateSetName = ${toJavaScriptLiteral(String(updateSet.name ?? ''))};
var gus = new GlideUpdateSet();
gus.set(updateSetSysId);
gs.info('✅ Update set changed to: ' + updateSetName);`
            });

            const filePath = await writeFixScriptFile(scriptsDir, fileName, fileContent);

            return {
              content: [{
                type: 'text',
                text: `⚠️ Automated update set change not available.
Created fix script for manual execution: ${filePath}

Update Set: ${updateSet.name}
Sys ID: ${update_set_sys_id}

🔧 To Apply:
1. Open: ${filePath}
2. Copy the GlideUpdateSet script
3. Run in ServiceNow: System Definition → Scripts - Background
4. Refresh browser to see change

💡 Alternative: Set manually in UI (System Update Sets → Local Update Sets → Make Current)`
              }]
            };
          }
        }

        case 'SN-Get-Current-Update-Set': {
          const result = await requestClient.getCurrentUpdateSet();

          return {
            content: [{
              type: 'text',
              text: `Current update set:\n${JSON.stringify(result, null, 2)}`
            }]
          };
        }

        case 'SN-List-Update-Sets': {
          const { query, limit = 25, offset, fields, order_by } = args;

          const queryParams = {
            sysparm_limit: limit,
            sysparm_query: query,
            sysparm_fields: fields,
            sysparm_offset: offset
          };

          if (order_by) {
            queryParams.sysparm_order_by = order_by;
          }

          const results = await requestClient.listUpdateSets(queryParams);

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} Update Set(s):\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        case 'SN-Set-Current-Application': {
          const { app_sys_id } = args;

          console.error(`🔄 Setting current application to: ${app_sys_id}`);

          try {
            const result = await requestClient.setCurrentApplication(app_sys_id);

            return {
              content: [{
                type: 'text',
                text: `${result.verified ? '✅ Application set to current' : '⚠️ Application change requested but not verified'}: ${result.application}

🔧 Method: UI API endpoint (/api/now/ui/concoursepicker/application), then the apps.current_app user preference
${result.verified ? '✅ Verification: passed' : `❌ Verification: failed${result.verification_error ? ` (${result.verification_error})` : ''}`}
${result.persisted ? `✅ Persisted: user preference ${result.preference.name} ${result.preference.action} and read back as ${result.preference.value}` : `❌ Persisted: no (${result.preference.error}). The scope applies to this session only.`}${result.previous_scope ? `\n↩️ Previous scope: ${result.previous_scope.name || 'unknown'} (${result.previous_scope.sys_id})` : ''}

${result.verified && result.persisted ? 'The application scope has been set as your current application and saved for later sessions. Refresh your ServiceNow browser to see the change in the top bar.' : result.verified ? 'The scope is set for this session only. Retry, or set the apps.current_app user preference yourself, before relying on it in a new session.' : 'Check the application picker in the ServiceNow UI before making changes.'}`
              }],
              isError: result.verified !== true || result.persisted !== true
            };
          } catch (error) {
            console.error('❌ Failed to set current application:', error.message);
            return {
              content: [{
                type: 'text',
                text: `❌ Failed to set current application: ${error.message}

Please verify:
1. The app_sys_id is valid
2. You have permissions to access the application
3. The application exists in your instance`
              }],
              isError: true
            };
          }
        }

        case 'SN-Execute-Background-Script': {
          const { script, description, wait = true, scope, record_for_rollback = true } = args;

          if (typeof script !== 'string' || script.trim().length === 0) {
            return { content: [{ type: 'text', text: '❌ script must be a non-empty string' }], isError: true };
          }
          if (typeof wait !== 'boolean' || typeof record_for_rollback !== 'boolean') {
            return { content: [{ type: 'text', text: '❌ wait and record_for_rollback must be booleans' }], isError: true };
          }
          if (scope !== undefined && scope !== 'global' && !wait) {
            return {
              content: [{ type: 'text', text: '❌ scope is only supported when wait is true: the wait:false sys_trigger path cannot run a script in an application scope.' }],
              isError: true
            };
          }

          const renderLogs = (result) => {
            if (!result.logs) {
              return '';
            }
            if (result.logsWindowUnverified) {
              // This run's own completion marker wasn't found inside the
              // log-collection window — most likely clock skew between
              // this host and the instance shifted the lower bound past
              // the script's real timestamps. An empty/partial `logs`
              // here is NOT proof the script printed nothing.
              const captured = result.logs.length > 0
                ? `Captured anyway (may be incomplete):\n${result.logs.map(line => `  ${line}`).join('\n')}`
                : 'Nothing was captured — this does NOT mean the script produced no output.';
              return `\n⚠️ Script logs could not be verified (possible clock skew between this host and the instance). ${captured}\n`;
            }
            if (result.logs.length === 0) {
              return '\n📜 Script logs: (none captured)\n';
            }
            const truncatedNote = result.logsTruncated
              ? `\n(truncated to the first ${result.logs.length} lines)`
              : '';
            return `\n📜 Script logs:\n${result.logs.map(line => `  ${line}`).join('\n')}${truncatedNote}\n`;
          };

          // sys_trigger path: wait:false (fire-and-forget) and the fallback
          // when the processor provably did not run the script. `notice`
          // explains a fallback at the top of every response.
          const runViaTrigger = async (notice = '') => {
            console.error(`🚀 Executing background script via sys_trigger...`);
            try {
              const result = await requestClient.executeScriptViaTrigger(script, description, true, { wait });

              if (result.status === 'completed') {
                return {
                  content: [{
                    type: 'text',
                    text: `${notice}✅ Script executed successfully!

${description ? `Description: ${description}\n` : ''}
📊 Trigger Details:
- Trigger sys_id: ${result.trigger_sys_id}
- Trigger name: ${result.trigger_name}
- Ran at: ${result.next_action}
- Auto-delete: ${result.auto_delete ? 'Yes' : 'No'}
${renderLogs(result)}
📤 Output:
${JSON.stringify(result.output, null, 2)}`
                  }],
                  isError: false
                };
              }

              if (result.status === 'failed') {
                return {
                  content: [{
                    type: 'text',
                    text: `${notice}❌ Script threw an error during execution — the script did NOT complete successfully.

${description ? `Description: ${description}\n` : ''}
📊 Trigger Details:
- Trigger sys_id: ${result.trigger_sys_id}
- Trigger name: ${result.trigger_name}
- Ran at: ${result.next_action}
${renderLogs(result)}
🧨 Error: ${result.error}
${result.stack ? `\nStack:\n${result.stack}` : ''}`
                  }],
                  isError: true
                };
              }

              if (result.status === 'timeout') {
                return {
                  content: [{
                    type: 'text',
                    text: `${notice}⏱️ Timed out waiting for the script to report completion — this is NOT a success.

${description ? `Description: ${description}\n` : ''}
📊 Trigger Details:
- Trigger sys_id: ${result.trigger_sys_id}
- Trigger name: ${result.trigger_name}
- Scheduled time: ${result.next_action}

${result.message}

Check manually in:
- System Logs → System Log → All (search for "${result.trigger_sys_id}" or the trigger name)
- System Definition → Scheduled Jobs (filter by name: ${result.trigger_name})`
                  }],
                  isError: true
                };
              }

              // result.status === 'scheduled' — caller passed wait: false, fire-and-forget.
              return {
                content: [{
                  type: 'text',
                  text: `${notice}✅ Script scheduled for execution via sys_trigger!

${description ? `Description: ${description}\n` : ''}
📊 Trigger Details:
- Trigger sys_id: ${result.trigger_sys_id}
- Trigger name: ${result.trigger_name}
- Scheduled time: ${result.next_action}
- Auto-delete: ${result.auto_delete ? 'Yes' : 'No'}

${result.message}

The script will execute in ~1 second. You can monitor execution in:
- System Logs → System Log → All
- System Definition → Scheduled Jobs (filter by name: ${result.trigger_name})`
                }],
                isError: false
              };
            } catch (triggerError) {
              // Fallback: Create fix script if sys_trigger fails
              console.error('⚠️  Trigger method failed, creating fix script...', triggerError.message);

              // Fallback: Create fix script file
              const scriptsDir = path.resolve(process.cwd(), 'scripts');
              const fileName = `background_script_${fileTimestamp()}.js`;

              const fileContent = buildFixScriptFileContent({
                title: 'Background Script (Manual Execution Required)',
                createdAt: new Date().toISOString(),
                notes: [
                  'Note: Direct execution failed due to authentication requirements.',
                  'This script must be executed manually in ServiceNow UI.'
                ],
                instructions: [
                  'Copy the script below',
                  'Navigate to ServiceNow: System Definition → Scripts - Background',
                  'Paste the script',
                  'Click "Run script"',
                  'Verify output in the output panel'
                ],
                metadata: { description },
                body: script
              });

              const filePath = await writeFixScriptFile(scriptsDir, fileName, fileContent);

              return {
                content: [{
                  type: 'text',
                  text: `${notice}⚠️ Direct execution not available (requires UI session).
Created fix script for manual execution: ${filePath}

📋 To Execute Manually:
1. Open: ${filePath}
2. Copy the script content
3. In ServiceNow: System Definition → Scripts - Background
4. Paste and click "Run script"

Script Preview:
${script.substring(0, 200)}${script.length > 200 ? '...' : ''}`
                }]
              };
            }
          };

          if (!wait) {
            return runViaTrigger();
          }

          console.error('🚀 Executing background script via /sys.scripts.do...');
          let result;
          try {
            result = await requestClient.executeScriptViaProcessor(script, {
              scope,
              recordForRollback: record_for_rollback,
              reason: description
            });
          } catch (error) {
            if (error?.code === SCRIPT_PROCESSOR_NOT_RUN) {
              if (scope !== undefined && scope !== 'global') {
                return {
                  content: [{
                    type: 'text',
                    text: `❌ The script was NOT run. The /sys.scripts.do processor did not run it (${error.reason}), and the sys_trigger fallback was not used because it cannot run a script in the requested scope '${scope}'.`
                  }],
                  isError: true
                };
              }
              console.error(`⚠️  ${error.message}; falling back to sys_trigger`);
              return runViaTrigger(`↪️ Method: sys_trigger fallback. The /sys.scripts.do processor did not run the script (${error.reason}), so it was handed to a sys_trigger job instead. That job runs in the scheduler's session, not yours: tracked configuration writes may be captured into the Default update set (verify sys_update_xml and move rows with SN-Move-Records-To-Update-Set), and no rollback context is recorded${record_for_rollback ? ' (record_for_rollback could not be honored)' : ''}.

`);
            }
            if (error?.code === SCRIPT_PROCESSOR_UNKNOWN_OUTCOME) {
              return {
                content: [{
                  type: 'text',
                  text: `⚠️ Unknown outcome — the script may or may not have run (method: /sys.scripts.do processor; ${error.reason}).

Do NOT re-run it blindly. First check System Definition → Script Execution History (/sys_script_execution_history_list.do?sysparm_query=ORDERBYDESCsys_created_on) for this run and its result${description ? ` (look for the reason comment "${description.replace(/\s+/g, ' ').trim().slice(0, 200)}")` : ''}. No fallback was attempted, because running a script that may already have executed a second time is unsafe.`
                }],
                isError: true
              };
            }
            return {
              content: [{ type: 'text', text: `❌ The script was NOT run: ${error.message}` }],
              isError: true
            };
          }

          const lines = [
            result.ok
              ? '✅ Script executed successfully.'
              : '❌ Script reported errors — it did NOT complete successfully.',
            '',
            'Method: /sys.scripts.do processor (ran as the authenticated user, in that user\'s own session)',
            ...(description ? [`Description: ${description}`] : []),
            `Scope: ${result.scope}${result.scopeId && result.scopeId !== result.scope ? ` (${result.scopeId})` : ''}`,
            '',
            '📤 Output:',
            ...(result.output.length > 0 ? result.output.map(line => `  ${line}`) : ['  (none)'])
          ];
          if (result.errors.length > 0) {
            lines.push('', '🧨 Errors:', ...result.errors.map(message => `  - ${message}`));
          }
          if (result.warnings.length > 0) {
            lines.push('', ...result.warnings.map(message => `⚠️ ${message}`));
          }
          lines.push('');
          lines.push(result.links.executionHistory
            ? `🧾 Execution history: ${result.links.executionHistory}`
            : '🧾 Execution history: not reported by the instance');
          if (result.links.rollbackContext) {
            lines.push(`↩️ Rollback context: ${result.links.rollbackContext} — this run's record changes can be rolled back from this rollback context (or its Script Execution History record).`);
          } else if (!result.recordForRollback) {
            lines.push('↩️ Rollback: not recorded (record_for_rollback: false).');
          } else {
            lines.push('↩️ Rollback: no rollback context was found for this run, so there is nothing to roll back from here.');
          }

          return {
            content: [{ type: 'text', text: lines.join('\n') }],
            isError: !result.ok
          };
        }

        case 'SN-Create-Fix-Script': {
          const { script_name, script_content, description, auto_delete = false } = args;

          validateFixScriptName(script_name);
          if (typeof script_content !== 'string') {
            throw new Error('Invalid script_content: must be a string');
          }

          console.error(`📝 Creating fix script: ${script_name}`);

          const scriptsDir = path.resolve(process.cwd(), 'scripts');
          const fileName = `${script_name}_${fileTimestamp()}.js`;

          const fileContent = buildFixScriptFileContent({
            title: 'Fix Script (Manual Execution Required)',
            createdAt: new Date().toISOString(),
            instructions: [
              'Copy the entire script below',
              'Navigate to ServiceNow: System Definition → Scripts - Background',
              'Paste the script',
              'Click "Run script"',
              'Verify output in the output panel',
              ...(auto_delete ? ['Delete this file after successful execution'] : [])
            ],
            metadata: { script_name, description },
            body: script_content
          });

          const filePath = await writeFixScriptFile(scriptsDir, fileName, fileContent);

          return {
            content: [{
              type: 'text',
              text: `✅ Fix script created: ${filePath}

📋 Next Steps:
1. Open the file: ${filePath}
2. Copy the entire script content
3. In ServiceNow, navigate to: System Definition → Scripts - Background
4. Paste and run the script
5. Verify the output${auto_delete ? '\n6. Delete the file after successful execution' : ''}

Script Preview (first 200 chars):
${script_content.substring(0, 200)}${script_content.length > 200 ? '...' : ''}`
            }]
          };
        }

        case 'SN-Run-ATF-Test':
        case 'SN-Run-ATF-Suite':
        case 'SN-Get-CICD-Progress':
        case 'SN-Get-ATF-Results':
        case 'SN-Get-ATF-Test-Logs':
          return await handleAtfTool(name, args, requestClient);

        case 'SN-Discover-Table-Schema': {
          const {
            table_name,
            include_type_codes = false,
            include_choice_tables = false,
            include_relationships = false,
            include_ui_policies = false,
            include_business_rules = false,
            include_field_constraints = false
          } = args;

          console.error(`🔍 Discovering enhanced schema for ${table_name}`);
          const schema = await requestClient.discoverTableSchema(table_name, {
            include_type_codes,
            include_choice_tables,
            include_relationships,
            include_ui_policies,
            include_business_rules,
            include_field_constraints
          });

          return {
            content: [{
              type: 'text',
              text: `Enhanced schema for ${table_name}:\n${JSON.stringify(schema, null, 2)}`
            }]
          };
        }

        case 'SN-Batch-Create': {
          const { operations, transaction = true, progress = true } = args;

          console.error(`📦 Batch creating ${operations.length} records (transaction: ${transaction}, progress: ${progress})`);
          let result;
          try {
            result = await requestClient.batchCreate(operations, transaction, progress);
          } catch (error) {
            if (!error.batchResult) throw error;
            // Failure after the batch started: report the rollback, not just the message.
            return {
              content: [{
                type: 'text',
                text: `Batch create failed (best-effort rollback made):\n${error.message}\n${JSON.stringify(error.batchResult, null, 2)}`
              }],
              isError: true
            };
          }

          return {
            content: [{
              type: 'text',
              text: `Batch create ${result.success ? 'completed' : 'failed'}:\n${JSON.stringify(result, null, 2)}`
            }],
            isError: result.success !== true
          };
        }

        case 'SN-Batch-Update': {
          const { updates, stop_on_error = false, progress = true } = args;

          console.error(`📦 Batch updating ${updates.length} records (progress: ${progress})`);
          const result = await requestClient.batchUpdate(updates, stop_on_error, progress);

          return {
            content: [{
              type: 'text',
              text: `Batch update ${result.success ? 'completed' : 'completed with errors'}:\n${JSON.stringify(result, null, 2)}`
            }],
            isError: result.success !== true
          };
        }

        case 'SN-Explain-Field': {
          const { table, field, include_examples = true } = args;

          console.error(`📖 Explaining field ${table}.${field}`);
          const explanation = await requestClient.explainField(table, field, include_examples);

          return {
            content: [{
              type: 'text',
              text: `Field explanation for ${table}.${field}:\n${JSON.stringify(explanation, null, 2)}`
            }]
          };
        }

        case 'SN-Validate-Configuration': {
          const { catalog_item, checks = {} } = args;

          console.error(`✅ Validating catalog item ${catalog_item}`);
          const validation = await requestClient.validateCatalogConfiguration(catalog_item, checks);

          return {
            content: [{
              type: 'text',
              text: `Validation ${validation.valid ? 'PASSED' : 'FAILED'}:\n${JSON.stringify(validation, null, 2)}`
            }]
          };
        }

        case 'SN-Inspect-Update-Set': {
          const { update_set, show_components = true, show_dependencies = false } = args;

          console.error(`🔎 Inspecting update set ${update_set}`);
          const inspection = await requestClient.inspectUpdateSet(update_set, {
            show_components,
            show_dependencies
          });

          return {
            content: [{
              type: 'text',
              text: `Update set inspection:\n${JSON.stringify(inspection, null, 2)}`
            }]
          };
        }

        case 'SN-Create-Workflow': {
          const { name, description, table, condition, activities, transitions, publish = false, progress = true } = args;

          console.error(`🔄 Creating workflow: ${name} (progress: ${progress})`);

          // Build workflow specification
          const workflowSpec = {
            name,
            description,
            table,
            condition,
            activities,
            transitions,
            publish
          };

          const result = await requestClient.createCompleteWorkflow(workflowSpec, progress);

          // createCompleteWorkflow returns sys_ids only: activity_sys_ids is a map of
          // activity key -> sys_id, transition_sys_ids is an array, in creation order.
          const activityEntries = Object.entries(result.activity_sys_ids || {});
          const transitionIds = result.transition_sys_ids || [];

          return {
            content: [{
              type: 'text',
              text: `✅ Workflow created successfully!

Workflow: ${name}
Workflow sys_id: ${result.workflow_sys_id}
Version sys_id: ${result.version_sys_id}
Status: ${result.published ? 'Published' : 'Draft'}

Activities created: ${activityEntries.length}
${activityEntries.map(([key, sysId]) => `  - ${key} (${sysId})`).join('\n')}

Transitions created: ${transitionIds.length}
${transitionIds.map(sysId => `  - ${sysId}`).join('\n')}

${result.published ? '✅ Workflow is published and ready to use!' : '⚠️ Workflow is in draft mode. Use SN-Publish-Workflow to publish it.'}

Full result:
${JSON.stringify(result, null, 2)}`
            }]
          };
        }

        case 'SN-Create-Activity': {
          const { workflow_version_sys_id, name, script, activity_definition_sys_id, x, y } = args;

          console.error(`➕ Creating activity: ${name}`);

          const activityData = {
            workflow_version_sys_id,
            name,
            script,
            activity_definition_sys_id,
            x,
            y
          };

          const result = await requestClient.createActivity(activityData);

          return {
            content: [{
              type: 'text',
              text: `✅ Activity created successfully!

Activity: ${result.name}
Activity sys_id: ${result.activity_sys_id}

You can now:
- Create transitions to/from this activity using SN-Create-Transition
- Add this activity to workflow canvas in ServiceNow UI`
            }]
          };
        }

        case 'SN-Create-Transition': {
          const { from_activity_sys_id, to_activity_sys_id, condition_script, order } = args;

          console.error(`🔗 Creating transition`);

          const transitionData = {
            from_activity_sys_id,
            to_activity_sys_id,
            order
          };

          // If condition script provided, create condition first
          let condition_sys_id = null;
          if (condition_script) {
            const conditionData = {
              activity_sys_id: from_activity_sys_id,
              name: 'Transition Condition',
              condition: condition_script
            };
            const conditionResult = await requestClient.createCondition(conditionData);
            condition_sys_id = conditionResult.condition_sys_id;
            transitionData.condition_sys_id = condition_sys_id;
          }

          const result = await requestClient.createTransition(transitionData);

          return {
            content: [{
              type: 'text',
              text: `✅ Transition created successfully!

Transition sys_id: ${result.transition_sys_id}
From activity: ${from_activity_sys_id}
To activity: ${to_activity_sys_id}
${condition_sys_id ? `Condition sys_id: ${condition_sys_id}` : 'No condition (always transitions)'}

The workflow will now transition from the source activity to the target activity${condition_script ? ' when the condition is met' : ''}.`
            }]
          };
        }

        case 'SN-Publish-Workflow': {
          const { version_sys_id, start_activity_sys_id } = args;

          console.error(`🚀 Publishing workflow version ${version_sys_id}`);

          const result = await requestClient.publishWorkflow(version_sys_id, start_activity_sys_id);

          return {
            content: [{
              type: 'text',
              text: `✅ Workflow published successfully!

Version sys_id: ${result.version_sys_id}
Start activity: ${result.start_activity}
Status: Published

The workflow is now active and will trigger based on its configured conditions.`
            }]
          };
        }

        case 'SN-Move-Records-To-Update-Set': {
          const { update_set_id, record_sys_ids, time_range, source_update_set, table, progress = true } = args;

          console.error(`📦 Moving records to update set ${update_set_id} (progress: ${progress})`);

          const result = await requestClient.moveRecordsToUpdateSet(update_set_id, {
            record_sys_ids,
            time_range,
            source_update_set,
            table,
            reportProgress: progress
          });

          return {
            content: [{
              type: 'text',
              text: `✅ Records moved to update set!

Moved: ${result.moved} records
Failed: ${result.failed} records

${result.records.length > 0 ? `\nMoved records:\n${result.records.map(r => `  - ${r.type}: ${r.name} (${r.sys_id})`).join('\n')}` : ''}

${result.errors.length > 0 ? `\n❌ Errors:\n${result.errors.map(e => `  - ${e.sys_id}: ${e.error}`).join('\n')}` : ''}

Full result:
${JSON.stringify(result, null, 2)}`
            }]
          };
        }

        case 'SN-Clone-Update-Set': {
          const { source_update_set_id, new_name, progress = true } = args;

          console.error(`🔄 Cloning update set ${source_update_set_id} (progress: ${progress})`);

          const result = await requestClient.cloneUpdateSet(source_update_set_id, new_name, progress);

          return {
            content: [{
              type: 'text',
              text: `✅ Update set cloned successfully!

Source Update Set: ${result.source_update_set_name}
Source sys_id: ${result.source_update_set_id}

New Update Set: ${result.new_update_set_name}
New sys_id: ${result.new_update_set_id}

Records cloned: ${result.records_cloned} / ${result.total_source_records}

The cloned update set is now in "In Progress" state and ready for use.`
            }]
          };
        }

        // Incident convenience tool handlers
        case 'SN-Add-Comment': {
          const { incident_number, comment } = args;

          // Look up incident by number
          const incidents = await requestClient.getRecords('incident', {
            sysparm_query: `number=${incident_number}`,
            sysparm_limit: 1
          });

          if (!incidents || incidents.length === 0) {
            throw new Error(`Incident ${incident_number} not found`);
          }

          const incident = incidents[0];

          // Update comments field
          const result = await requestClient.updateRecord('incident', incident.sys_id, {
            comments: comment
          });

          return {
            content: [{
              type: 'text',
              text: `✅ Comment added to ${incident_number}

Incident: ${incident_number}
sys_id: ${incident.sys_id}
Comment: ${comment}
Updated: ${new Date().toISOString()}

The comment has been successfully added to the incident.`
            }]
          };
        }

        case 'SN-Add-Work-Notes': {
          const { incident_number, work_notes } = args;

          // Look up incident by number
          const incidents = await requestClient.getRecords('incident', {
            sysparm_query: `number=${incident_number}`,
            sysparm_limit: 1
          });

          if (!incidents || incidents.length === 0) {
            throw new Error(`Incident ${incident_number} not found`);
          }

          const incident = incidents[0];

          // Update work_notes field
          const result = await requestClient.updateRecord('incident', incident.sys_id, {
            work_notes: work_notes
          });

          return {
            content: [{
              type: 'text',
              text: `✅ Work notes added to ${incident_number}

Incident: ${incident_number}
sys_id: ${incident.sys_id}
Work Notes: ${work_notes}
Updated: ${new Date().toISOString()}

The work notes have been successfully added to the incident.`
            }]
          };
        }

        case 'SN-Assign-Incident': {
          const { incident_number, assigned_to, assignment_group } = args;

          // Look up incident by number
          const incidents = await requestClient.getRecords('incident', {
            sysparm_query: `number=${incident_number}`,
            sysparm_limit: 1
          });

          if (!incidents || incidents.length === 0) {
            throw new Error(`Incident ${incident_number} not found`);
          }

          const incident = incidents[0];

          // Resolve user if not a sys_id (32 character hex string)
          let assignedToId = assigned_to;
          if (!/^[0-9a-f]{32}$/i.test(assigned_to)) {
            const users = await requestClient.getRecords('sys_user', {
              sysparm_query: `name=${assigned_to}^ORuser_name=${assigned_to}`,
              sysparm_limit: 1
            });

            if (!users || users.length === 0) {
              throw new Error(`User "${assigned_to}" not found`);
            }

            assignedToId = users[0].sys_id;
          }

          // Resolve group if provided and not a sys_id
          let assignmentGroupId = assignment_group;
          if (assignment_group && !/^[0-9a-f]{32}$/i.test(assignment_group)) {
            const groups = await requestClient.getRecords('sys_user_group', {
              sysparm_query: `name=${assignment_group}`,
              sysparm_limit: 1
            });

            if (!groups || groups.length === 0) {
              throw new Error(`Group "${assignment_group}" not found`);
            }

            assignmentGroupId = groups[0].sys_id;
          }

          // Update assignment fields
          const updateData = {
            assigned_to: assignedToId
          };

          if (assignmentGroupId) {
            updateData.assignment_group = assignmentGroupId;
          }

          const result = await requestClient.updateRecord('incident', incident.sys_id, updateData);

          return {
            content: [{
              type: 'text',
              text: `✅ ${incident_number} assigned successfully

Incident: ${incident_number}
sys_id: ${incident.sys_id}
Assigned To: ${result.assigned_to?.display_value || assignedToId}
${assignmentGroupId ? `Assignment Group: ${result.assignment_group?.display_value || assignmentGroupId}` : ''}
Updated: ${new Date().toISOString()}

The incident has been assigned successfully.`
            }]
          };
        }

        case 'SN-Resolve-Incident': {
          const { incident_number, resolution_notes, resolution_code } = args;

          // Look up incident by number
          const incidents = await requestClient.getRecords('incident', {
            sysparm_query: `number=${incident_number}`,
            sysparm_limit: 1
          });

          if (!incidents || incidents.length === 0) {
            throw new Error(`Incident ${incident_number} not found`);
          }

          const incident = incidents[0];

          // Update to resolved state (6)
          const updateData = {
            state: 6,
            close_notes: resolution_notes
          };

          if (resolution_code) {
            updateData.close_code = resolution_code;
          }

          const result = await requestClient.updateRecord('incident', incident.sys_id, updateData);

          return {
            content: [{
              type: 'text',
              text: `✅ ${incident_number} resolved successfully

Incident: ${incident_number}
sys_id: ${incident.sys_id}
State: Resolved (6)
Resolution Notes: ${resolution_notes}
${resolution_code ? `Resolution Code: ${resolution_code}` : ''}
Updated: ${new Date().toISOString()}

The incident has been resolved successfully.`
            }]
          };
        }

        case 'SN-Close-Incident': {
          const { incident_number, close_notes, close_code } = args;

          // Look up incident by number
          const incidents = await requestClient.getRecords('incident', {
            sysparm_query: `number=${incident_number}`,
            sysparm_limit: 1
          });

          if (!incidents || incidents.length === 0) {
            throw new Error(`Incident ${incident_number} not found`);
          }

          const incident = incidents[0];

          // Update to closed state (7)
          const updateData = {
            state: 7,
            close_notes: close_notes
          };

          if (close_code) {
            updateData.close_code = close_code;
          }

          const result = await requestClient.updateRecord('incident', incident.sys_id, updateData);

          return {
            content: [{
              type: 'text',
              text: `✅ ${incident_number} closed successfully

Incident: ${incident_number}
sys_id: ${incident.sys_id}
State: Closed (7)
Close Notes: ${close_notes}
${close_code ? `Close Code: ${close_code}` : ''}
Updated: ${new Date().toISOString()}

The incident has been closed successfully.`
            }]
          };
        }

        // Change Request convenience tool handlers
        case 'SN-Add-Change-Comment': {
          const { change_number, comment } = args;

          // Look up change by number
          const changes = await requestClient.getRecords('change_request', {
            sysparm_query: `number=${change_number}`,
            sysparm_limit: 1
          });

          if (!changes || changes.length === 0) {
            throw new Error(`Change request ${change_number} not found`);
          }

          const change = changes[0];

          // Update comments field
          const result = await requestClient.updateRecord('change_request', change.sys_id, {
            comments: comment
          });

          return {
            content: [{
              type: 'text',
              text: `✅ Comment added to ${change_number}

Change Request: ${change_number}
sys_id: ${change.sys_id}
Comment: ${comment}
Updated: ${new Date().toISOString()}

The comment has been successfully added to the change request.`
            }]
          };
        }

        case 'SN-Assign-Change': {
          const { change_number, assigned_to, assignment_group } = args;

          // Look up change by number
          const changes = await requestClient.getRecords('change_request', {
            sysparm_query: `number=${change_number}`,
            sysparm_limit: 1
          });

          if (!changes || changes.length === 0) {
            throw new Error(`Change request ${change_number} not found`);
          }

          const change = changes[0];

          // Resolve user if not a sys_id
          let assignedToId = assigned_to;
          if (!/^[0-9a-f]{32}$/i.test(assigned_to)) {
            const users = await requestClient.getRecords('sys_user', {
              sysparm_query: `name=${assigned_to}^ORuser_name=${assigned_to}`,
              sysparm_limit: 1
            });

            if (!users || users.length === 0) {
              throw new Error(`User "${assigned_to}" not found`);
            }

            assignedToId = users[0].sys_id;
          }

          // Resolve group if provided and not a sys_id
          let assignmentGroupId = assignment_group;
          if (assignment_group && !/^[0-9a-f]{32}$/i.test(assignment_group)) {
            const groups = await requestClient.getRecords('sys_user_group', {
              sysparm_query: `name=${assignment_group}`,
              sysparm_limit: 1
            });

            if (!groups || groups.length === 0) {
              throw new Error(`Group "${assignment_group}" not found`);
            }

            assignmentGroupId = groups[0].sys_id;
          }

          // Update assignment fields
          const updateData = {
            assigned_to: assignedToId
          };

          if (assignmentGroupId) {
            updateData.assignment_group = assignmentGroupId;
          }

          const result = await requestClient.updateRecord('change_request', change.sys_id, updateData);

          return {
            content: [{
              type: 'text',
              text: `✅ ${change_number} assigned successfully

Change Request: ${change_number}
sys_id: ${change.sys_id}
Assigned To: ${result.assigned_to?.display_value || assignedToId}
${assignmentGroupId ? `Assignment Group: ${result.assignment_group?.display_value || assignmentGroupId}` : ''}
Updated: ${new Date().toISOString()}

The change request has been assigned successfully.`
            }]
          };
        }

        case 'SN-Approve-Change': {
          const { change_number, approval_comments } = args;

          // Look up change by number
          const changes = await requestClient.getRecords('change_request', {
            sysparm_query: `number=${change_number}`,
            sysparm_limit: 1
          });

          if (!changes || changes.length === 0) {
            throw new Error(`Change request ${change_number} not found`);
          }

          const change = changes[0];

          // Update approval field and add comments
          const updateData = {
            approval: 'approved'
          };

          if (approval_comments) {
            updateData.comments = approval_comments;
          }

          const result = await requestClient.updateRecord('change_request', change.sys_id, updateData);

          return {
            content: [{
              type: 'text',
              text: `✅ ${change_number} approved successfully

Change Request: ${change_number}
sys_id: ${change.sys_id}
Approval: approved
${approval_comments ? `Comments: ${approval_comments}` : ''}
Updated: ${new Date().toISOString()}

The change request has been approved successfully.`
            }]
          };
        }

        // Problem convenience tool handlers
        case 'SN-Add-Problem-Comment': {
          const { problem_number, comment } = args;

          // Look up problem by number
          const problems = await requestClient.getRecords('problem', {
            sysparm_query: `number=${problem_number}`,
            sysparm_limit: 1
          });

          if (!problems || problems.length === 0) {
            throw new Error(`Problem ${problem_number} not found`);
          }

          const problem = problems[0];

          // Update comments field
          const result = await requestClient.updateRecord('problem', problem.sys_id, {
            comments: comment
          });

          return {
            content: [{
              type: 'text',
              text: `✅ Comment added to ${problem_number}

Problem: ${problem_number}
sys_id: ${problem.sys_id}
Comment: ${comment}
Updated: ${new Date().toISOString()}

The comment has been successfully added to the problem.`
            }]
          };
        }

        case 'SN-Close-Problem': {
          const { problem_number, resolution_notes, resolution_code } = args;

          // Look up problem by number
          const problems = await requestClient.getRecords('problem', {
            sysparm_query: `number=${problem_number}`,
            sysparm_limit: 1
          });

          if (!problems || problems.length === 0) {
            throw new Error(`Problem ${problem_number} not found`);
          }

          const problem = problems[0];

          // Update to resolved/closed state
          const updateData = {
            state: 3, // Resolved/Closed state for problem
            resolution_notes: resolution_notes
          };

          if (resolution_code) {
            updateData.resolution_code = resolution_code;
          }

          const result = await requestClient.updateRecord('problem', problem.sys_id, updateData);

          return {
            content: [{
              type: 'text',
              text: `✅ ${problem_number} closed successfully

Problem: ${problem_number}
sys_id: ${problem.sys_id}
State: Resolved/Closed (3)
Resolution Notes: ${resolution_notes}
${resolution_code ? `Resolution Code: ${resolution_code}` : ''}
Updated: ${new Date().toISOString()}

The problem has been closed successfully.`
            }]
          };
        }

        case 'SN-Catalog-Get-Item': {
          const { sys_id } = args;

          console.error(`🗂️  Fetching catalog item detail for: ${sys_id}`);
          const detail = await requestClient.getCatalogItemDetail(sys_id);

          return {
            content: [{
              type: 'text',
              text: `Catalog item details for ${detail.name}:\n${JSON.stringify(detail, null, 2)}`
            }]
          };
        }

        case 'SN-Catalog-Search-Items': {
          const { keyword, category, active = true, limit = 25, include_producers = true } = args;

          console.error(`🔍 Searching catalog items (keyword: ${keyword || 'none'}, category: ${category || 'all'})`);
          const results = await requestClient.searchCatalogItems({ keyword, category, active, limit, include_producers });

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} catalog item(s):\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        case 'SN-Catalog-Submit': {
          const { sys_id, variables = {}, requested_for, quantity = 1 } = args;

          console.error(`📋 Submitting catalog form: ${sys_id}`);
          const result = await requestClient.submitCatalogForm(sys_id, variables, { requested_for, quantity });

          const requestNumber = result?.request_number || result?.number || result?.sys_id || 'unknown';
          return {
            content: [{
              type: 'text',
              text: `✅ Catalog form submitted successfully!\n\nRequest: ${requestNumber}\n\nFull result:\n${JSON.stringify(result, null, 2)}`
            }]
          };
        }

        case 'SN-Catalog-Get-Categories': {
          const { query, limit = 50 } = args;

          console.error(`📂 Fetching catalog categories`);
          const results = await requestClient.getCatalogCategories({
            sysparm_query: query || 'active=true',
            sysparm_fields: 'sys_id,title,description,parent,active',
            sysparm_limit: limit
          });

          return {
            content: [{
              type: 'text',
              text: `Found ${results.length} catalog categorie(s):\n${JSON.stringify(results, null, 2)}`
            }]
          };
        }

        default:
          throw new Error(`Unknown tool: ${name}`);
      }
    } catch (error) {
      // A malformed call is a protocol error (-32602), not a failed tool run.
      if (error instanceof ToolArgumentError) {
        throw error;
      }
      return {
        content: [{
          type: 'text',
          text: `Error: ${error.message}`
        }],
        isError: true
      };
    }
  };

  // Opt-in, anonymous: counts the tool name only. See usage-telemetry.js.
  const usageTracker = options.usageTracker || defaultUsageTracker();

  server.setRequestHandler(CallToolRequestSchema, async (request) => {
    usageTracker.record(request.params?.name);
    const progressToken = request.params?._meta?.progressToken;
    return progressContext.run(
      { token: progressToken ?? null, lastProgress: 0, failed: false },
      () => dispatchToolCall(request)
    );
  });

  // Add resources
  server.setRequestHandler(ListResourcesRequestSchema, async () => {
    return {
      resources: [
        {
          uri: 'servicenow://instance',
          mimeType: 'application/json',
          name: 'ServiceNow Instance Info',
          description: 'Information about the connected ServiceNow instance'
        },
        {
          uri: 'servicenow://tables/all',
          mimeType: 'application/json',
          name: 'All ServiceNow Tables',
          description: 'Complete list of available ServiceNow tables with metadata'
        }
      ]
    };
  });

  server.setRequestHandler(ReadResourceRequestSchema, async (request) => {
    const { uri } = request.params;

    if (uri === 'servicenow://instance') {
      const config = {
        server_info: {
          name: 'Happy MCP Server (Consolidated)',
          version: PACKAGE_VERSION,
          description: 'Consolidated ServiceNow integration with metadata-driven schema lookups'
        },
        instance_info: {
          url: process.env.SERVICENOW_INSTANCE_URL,
          username: process.env.SERVICENOW_USERNAME
        },
        capabilities: {
          total_tables: Object.keys(tableMetadata).length,
          operations: ['create', 'read', 'update', 'query', 'schema_lookup'],
          tools: (await listTools()).tools.length
        }
      };

      return {
        contents: [{
          uri: uri,
          mimeType: 'application/json',
          text: JSON.stringify(config, null, 2)
        }]
      };
    }

    if (uri === 'servicenow://tables/all') {
      return {
        contents: [{
          uri: uri,
          mimeType: 'application/json',
          text: JSON.stringify(tableMetadata, null, 2)
        }]
      };
    }

    throw new Error(`Unknown resource: ${uri}`);
  });

  return server;
}
