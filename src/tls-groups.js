/**
 * TLS key-exchange policy (PQC migration, HAP-3277): prefer ML-KEM-1024, then the hybrid and
 * classical groups third parties (ServiceNow, GitHub, the telemetry endpoint) still require.
 *
 * Node reads `tls.DEFAULT_ECDH_CURVE` at connect time for every client that goes through
 * `tls.connect`: `https`, axios and the global `fetch`. Setting it once, before the first
 * connection, is therefore enough. This module applies the policy on import, so it is the first
 * import of every entrypoint and of the ServiceNow client.
 *
 * `TLS_GROUPS` overrides the list (colon separated OpenSSL group names).
 * Needs OpenSSL >= 3.5 (Node 24 LTS, or Node >= 22.20); on an older runtime the group names are
 * unknown to OpenSSL and would break every handshake, so the policy is skipped with one warning.
 */
import tls from 'node:tls';

export const DEFAULT_TLS_GROUPS = 'MLKEM1024:X25519MLKEM768:X25519';

/** True when an `openssl` version string (e.g. "3.5.4") is at least 3.5. */
export function opensslSupportsMlkem(version = process.versions.openssl) {
  const [major, minor] = String(version ?? '').split('.').map(Number);
  return major > 3 || (major === 3 && minor >= 5);
}

export function applyTlsGroups({
  tlsModule = tls,
  env = process.env,
  opensslVersion = process.versions.openssl,
  warn = (message) => process.stderr.write(`${message}\n`),
} = {}) {
  const groups = env.TLS_GROUPS || DEFAULT_TLS_GROUPS;
  if (!opensslSupportsMlkem(opensslVersion)) {
    warn(
      `happy-platform-mcp: Node's OpenSSL ${opensslVersion} has no ML-KEM; TLS key exchange stays classical. ` +
      'Use Node 24 LTS (or Node >= 22.20).'
    );
    return null;
  }
  tlsModule.DEFAULT_ECDH_CURVE = groups;
  return groups;
}

applyTlsGroups();
