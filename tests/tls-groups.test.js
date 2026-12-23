import { jest } from '@jest/globals';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import https from 'node:https';
import os from 'node:os';
import path from 'node:path';
import tls from 'node:tls';
import { DEFAULT_TLS_GROUPS, applyTlsGroups, hasMlkemGroup, opensslSupportsMlkem } from '../src/tls-groups.js';

/**
 * PQC policy (HAP-3277): the Node client prefers ML-KEM-1024. Importing src/tls-groups.js (the first
 * import of every entrypoint and of the ServiceNow client) sets tls.DEFAULT_ECDH_CURVE.
 */
describe('tls-groups', () => {
  test('policy list is ML-KEM-1024, hybrid, classical', () => {
    expect(DEFAULT_TLS_GROUPS).toBe('MLKEM1024:X25519MLKEM768:X25519');
  });

  test('applyTlsGroups sets the default curve and honours TLS_GROUPS', () => {
    const fake = {};
    const validate = jest.fn();
    expect(applyTlsGroups({ tlsModule: fake, env: {}, opensslVersion: '3.5.4', validate })).toBe(DEFAULT_TLS_GROUPS);
    expect(fake.DEFAULT_ECDH_CURVE).toBe(DEFAULT_TLS_GROUPS);
    expect(validate).toHaveBeenCalledWith(DEFAULT_TLS_GROUPS);

    const override = {};
    applyTlsGroups({ tlsModule: override, env: { TLS_GROUPS: 'MLKEM1024' }, opensslVersion: '3.6.0', validate });
    expect(override.DEFAULT_ECDH_CURVE).toBe('MLKEM1024');

    expect(opensslSupportsMlkem('3.4.9')).toBe(false);
    expect(opensslSupportsMlkem('3.5.0')).toBe(true);
    expect(opensslSupportsMlkem('4.1.0')).toBe(true);
  });

  test('only the built-in default is skipped on an OpenSSL without ML-KEM', () => {
    const old = {};
    const warn = jest.fn();
    const validate = jest.fn();
    expect(applyTlsGroups({ tlsModule: old, env: {}, opensslVersion: '3.0.13', warn, validate })).toBeNull();
    expect(old.DEFAULT_ECDH_CURVE).toBeUndefined();
    expect(validate).not.toHaveBeenCalled();
    expect(warn).toHaveBeenCalledTimes(1);
  });

  test('an explicit TLS_GROUPS is applied whatever the OpenSSL version, so a bad value cannot stay classical', () => {
    // OpenSSL 3.0 has no MLKEM: the real validator must throw, not warn and continue.
    const rejectUnknown = (groups) => {
      if (/MLKEM|BOGUS/.test(groups)) throw new Error('Failed to set ECDH curve');
    };
    for (const TLS_GROUPS of ['MLKEM1024', 'BOGUS']) {
      const tlsModule = {};
      expect(() => applyTlsGroups({
        tlsModule, env: { TLS_GROUPS }, opensslVersion: '3.0.13', validate: rejectUnknown, warn: jest.fn(),
      })).toThrow(new RegExp(`invalid TLS group list "${TLS_GROUPS}".*Failed to set ECDH curve`));
      expect(tlsModule.DEFAULT_ECDH_CURVE).toBeUndefined();
    }
    // An explicit list the old OpenSSL does know is applied (classical operator choice).
    const classical = {};
    const warn = jest.fn();
    applyTlsGroups({ tlsModule: classical, env: { TLS_GROUPS: 'X25519' }, opensslVersion: '3.0.13', validate: rejectUnknown, warn });
    expect(classical.DEFAULT_ECDH_CURVE).toBe('X25519');
    expect(warn).toHaveBeenCalledWith(expect.stringContaining('no ML-KEM group'));
  });

  test('a bad TLS_GROUPS fails at import with the real OpenSSL validator, not at the first connection', () => {
    expect(() => applyTlsGroups({ tlsModule: {}, env: { TLS_GROUPS: 'BOGUS' }, warn: jest.fn() }))
      .toThrow(/invalid TLS group list "BOGUS"/);
    const tlsModule = {};
    const warn = jest.fn();
    applyTlsGroups({ tlsModule, env: { TLS_GROUPS: 'X25519' }, warn });
    expect(tlsModule.DEFAULT_ECDH_CURVE).toBe('X25519');
    expect(warn).toHaveBeenCalledTimes(1);
    expect(hasMlkemGroup('X25519MLKEM768:X25519')).toBe(true);
    expect(hasMlkemGroup('X25519:prime256v1')).toBe(false);
  });

  // Importing src/tls-groups.js applies the policy, so it must be the first import of every entry point
  // (ES modules evaluate imports in order: anything imported earlier may open a connection first).
  test.each(['src/cli.js', 'src/server.js', 'src/stdio-server.js', 'src/servicenow-client.js'])(
    '%s imports ./tls-groups.js before any other module',
    (file) => {
      const source = fs.readFileSync(new URL(`../${file}`, import.meta.url), 'utf8');
      const firstImport = source
        .replace(/^#!.*\n/, '')
        .replace(/\/\*[\s\S]*?\*\//g, '')
        .replace(/^\s*\/\/.*$/gm, '')
        .match(/^\s*import\s+(?:[^;]*?\s+from\s+)?['"]([^'"]+)['"]/m);
      expect(firstImport?.[1]).toBe('./tls-groups.js');
    }
  );

  const haveOpenssl = (() => {
    try {
      execFileSync('openssl', ['version'], { stdio: 'ignore' });
      return true;
    } catch {
      return false;
    }
  })();
  const live = opensslSupportsMlkem() && haveOpenssl ? test : test.skip;

  live('a default https client completes a handshake with an ML-KEM-1024-only server and negotiates MLKEM1024', async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tls-groups-'));
    const keyFile = path.join(dir, 'k.pem');
    const certFile = path.join(dir, 'c.pem');
    execFileSync(
      'openssl',
      ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', keyFile, '-out', certFile,
        '-days', '1', '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost'],
      { stdio: 'ignore' }
    );
    const cert = fs.readFileSync(certFile);
    const server = https.createServer(
      { key: fs.readFileSync(keyFile), cert, ecdhCurve: 'MLKEM1024', minVersion: 'TLSv1.3' },
      (req, res) => res.end('ok')
    );
    await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
    try {
      expect(tls.DEFAULT_ECDH_CURVE).toBe(process.env.TLS_GROUPS || DEFAULT_TLS_GROUPS);
      const request = (extra = {}) => new Promise((resolve, reject) => {
        const req = https.request(
          { host: 'localhost', port: server.address().port, ca: cert, agent: false, ...extra },
          (res) => {
            res.resume();
            resolve(res.socket.getEphemeralKeyInfo());
          }
        );
        req.on('error', reject);
        req.end();
      });
      // The server offers ONLY MLKEM1024 on TLS 1.3, so completing the handshake proves it was
      // negotiated. Node 26 also names the group; Node 22/24 report an empty object for ML-KEM.
      const info = await request();
      if (info.name) expect(info.name).toBe('MLKEM1024');
      // Control: a client pinned to a classical curve cannot reach this server.
      await expect(request({ ecdhCurve: 'prime256v1' })).rejects.toThrow(/handshake failure|alert/);
    } finally {
      await new Promise((resolve) => server.close(resolve));
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});
