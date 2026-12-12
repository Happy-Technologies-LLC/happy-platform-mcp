/**
 * Tool argument validation. The SDK's low-level tools/call handler does not check
 * arguments against a tool's inputSchema, so a handler sees whatever the client sent.
 *
 * A failed check is a JSON-RPC -32602 (Invalid params) error, not an isError tool
 * result, with the same messages the 7.x server uses:
 *   missing required property: table_name
 *   argument /limit must be of type number
 *   arguments must be of type object
 * Several type errors are joined with "; ".
 */

export const INVALID_PARAMS = -32602;

export class ToolArgumentError extends Error {
  constructor(message) {
    super(message);
    this.name = 'ToolArgumentError';
    // The SDK builds the JSON-RPC error from `code` and `message` of a thrown error.
    this.code = INVALID_PARAMS;
  }
}

const TYPE_CHECKS = {
  string: (value) => typeof value === 'string',
  number: (value) => typeof value === 'number' && Number.isFinite(value),
  integer: (value) => Number.isInteger(value),
  boolean: (value) => typeof value === 'boolean',
  object: (value) => value !== null && typeof value === 'object' && !Array.isArray(value),
  array: (value) => Array.isArray(value)
};

/**
 * Checks the top level of `args` against `schema` (`required` and the `type` of each
 * declared property). Returns nothing; throws ToolArgumentError.
 */
export function validateToolArguments(schema, args) {
  const input = args === undefined || args === null ? {} : args;
  if (!TYPE_CHECKS.object(input)) {
    throw new ToolArgumentError('arguments must be of type object');
  }

  for (const key of schema.required || []) {
    if (!Object.hasOwn(input, key)) {
      throw new ToolArgumentError(`missing required property: ${key}`);
    }
  }

  const problems = [];
  for (const [key, definition] of Object.entries(schema.properties || {})) {
    if (!Object.hasOwn(input, key)) continue;
    const check = TYPE_CHECKS[definition.type];
    if (check && !check(input[key])) {
      problems.push(`argument /${key} must be of type ${definition.type}`);
    }
  }
  if (problems.length > 0) {
    throw new ToolArgumentError(problems.join('; '));
  }
}
