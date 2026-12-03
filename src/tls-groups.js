/**
 * TLS key-exchange policy (PQC migration, HAP-3277): prefer ML-KEM-1024, then the hybrid and
 * classical groups third parties (ServiceNow, GitHub, the telemetry endpoint) still require.
 *
 * Node reads `tls.DEFAULT_ECDH_CURVE` at connect time for every client that goes through
 * `tls.connect`: `https`, axios and the global `fetch`. Setting it once, before the first
 * connection, is therefore enough. This module applies the policy on import, so it is the first
 * import of every entrypoint and of the ServiceNow client.
 *
 * `TLS_GROUPS` overrides the list (colon separated OpenSSL group names). An explicit list is always
 * applied and validated at import with `tls.createSecureContext`, whatever the OpenSSL version: a
 * group OpenSSL does not know (a typo, or MLKEM on an OpenSSL < 3.5) makes the import throw instead
 * of silently staying classical or failing at the first connection. A list without any ML-KEM group
 * is applied but warned about.
 *
 * Only the built-in default list needs OpenSSL >= 3.5 (Node 24 LTS, or Node >= 22.20); on an older
 * runtime the default is skipped with one warning, because its group names would break every handshake.
 */
import tls from 'node:tls';

export const DEFAULT_TLS_GROUPS = 'MLKEM1024:X25519MLKEM768:X25519';

/** True when an `openssl` version string (e.g. "3.5.4") is at least 3.5. */
export function opensslSupportsMlkem(version = process.versions.openssl) {
  const [major, minor] = String(version ?? '').split('.').map(Number);
  return major > 3 || (major === 3 && minor >= 5);
}

/** True when a colon separated group list names at least one ML-KEM group. */
export function hasMlkemGroup(groups) {
  return String(groups ?? '').split(':').some((group) => /mlkem/i.test(group));
}

function validateGroups(groups) {
  tls.createSecureContext({ ecdhCurve: groups });
}

export function applyTlsGroups({
  tlsModule = tls,
  env = process.env,
  opensslVersion = process.versions.openssl,
  warn = (message) => process.stderr.write(`${message}\n`),
  validate = validateGroups,
} = {}) {
  const explicit = (env.TLS_GROUPS ?? '').trim();
  if (!explicit && !opensslSupportsMlkem(opensslVersion)) {
    warn(
      `happy-platform-mcp: Node's OpenSSL ${opensslVersion} has no ML-KEM; TLS key exchange stays classical. ` +
      'Use Node 24 LTS (or Node >= 22.20).'
    );
    return null;
  }
  const groups = explicit || DEFAULT_TLS_GROUPS;
  try {
    validate(groups);
  } catch (error) {
    throw new Error(
      `happy-platform-mcp: invalid TLS group list "${groups}" (OpenSSL ${opensslVersion}): ${error.message}`,
      { cause: error }
    );
  }
  if (!hasMlkemGroup(groups)) {
    warn(`happy-platform-mcp: TLS_GROUPS "${groups}" has no ML-KEM group; TLS key exchange stays classical.`);
  }
  tlsModule.DEFAULT_ECDH_CURVE = groups;
  return groups;
}

applyTlsGroups();
