#!/usr/bin/env node
// Decides whether a 6.x release may move the Docker tags `<major>.<minor>`, `<major>` and `latest`.
//
// The 6.x line owns those tags only while npm `latest` is that 6.x release. npm publish returns before
// the registry serves the new version ("may take a few minutes"), so a one-shot read right after the
// publish sees the previous release (HAP-3510, run 49025064457). `wait` polls instead.
//
//   npm-promotion.mjs wait    --version X.Y.Z [--timeout 900] [--interval 20]
//   npm-promotion.mjs require --version X.Y.Z                (one read; exit 1 unless promotable)
//
// `wait` writes promote=true|false and timed_out=true|false to $GITHUB_OUTPUT (stdout when unset).
// It exits 0 on every decision, including a timeout, so the caller can still push the immutable tag and
// fail afterwards. Registry reads that fail are treated as "not yet" until the deadline.

import { appendFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

export const REGISTRY_URL = 'https://registry.npmjs.org/happy-platform-mcp';
export const PROMOTABLE_MAJOR = 6;

const STRICT_SEMVER = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

export function parseStrictSemver(value) {
  const match = typeof value === 'string' ? STRICT_SEMVER.exec(value) : null;
  return match ? match.slice(1).map(Number) : null;
}

function compare(a, b) {
  for (let i = 0; i < 3; i += 1) {
    if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
  }
  return 0;
}

/**
 * @returns {{ decision: 'promote' | 'skip' | 'pending', reason: string }}
 *   promote: npm latest is exactly this 6.x release and the registry lists it.
 *   skip:    this release can never promote from the current registry state (decide now, do not wait).
 *   pending: the registry has not caught up with this release yet (keep polling).
 */
export function classify({ version, latest, versions }) {
  const wanted = parseStrictSemver(version);
  if (!wanted) {
    return { decision: 'skip', reason: `version ${JSON.stringify(version)} is not a plain X.Y.Z release` };
  }
  if (wanted[0] !== PROMOTABLE_MAJOR) {
    return { decision: 'skip', reason: `version ${version} is not a ${PROMOTABLE_MAJOR}.x release` };
  }
  const current = parseStrictSemver(latest);
  if (!current) {
    return { decision: 'pending', reason: `npm latest is ${JSON.stringify(latest)}` };
  }
  if (current[0] !== PROMOTABLE_MAJOR) {
    return { decision: 'skip', reason: `npm latest is ${latest}, owned by another major` };
  }
  const order = compare(current, wanted);
  if (order > 0) {
    return { decision: 'skip', reason: `npm latest ${latest} is newer than ${version}` };
  }
  if (order < 0) {
    return { decision: 'pending', reason: `npm latest is still ${latest}` };
  }
  if (!Array.isArray(versions) || !versions.includes(version)) {
    return { decision: 'pending', reason: `npm latest is ${latest} but versions does not list it yet` };
  }
  return { decision: 'promote', reason: `npm latest is ${version}` };
}

export async function fetchRegistryState(fetchImpl = fetch, url = REGISTRY_URL) {
  const response = await fetchImpl(url, {
    headers: { accept: 'application/vnd.npm.install-v1+json' },
    cache: 'no-store',
    signal: AbortSignal.timeout(30_000)
  });
  if (!response.ok) {
    throw new Error(`registry answered HTTP ${response.status}`);
  }
  const document = await response.json();
  const latest = document?.['dist-tags']?.latest;
  if (typeof latest !== 'string') {
    throw new TypeError('registry document has no dist-tags.latest string');
  }
  return { latest, versions: Object.keys(document.versions ?? {}) };
}

/**
 * Polls until the release is promotable, can never be promotable, or the deadline passes.
 * @returns {Promise<{ decision: 'promote' | 'skip' | 'timeout', reason: string, polls: number }>}
 */
export async function waitForPromotion({
  version,
  timeoutMs,
  intervalMs,
  read = fetchRegistryState,
  sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  now = Date.now,
  log = () => {}
}) {
  const deadline = now() + timeoutMs;
  let polls = 0;
  let last = 'no registry answer yet';
  for (;;) {
    polls += 1;
    try {
      const verdict = classify({ version, ...(await read()) });
      last = verdict.reason;
      if (verdict.decision !== 'pending') {
        return { decision: verdict.decision, reason: verdict.reason, polls };
      }
      log(`poll ${polls}: ${verdict.reason}`);
    } catch (error) {
      last = `registry read failed: ${error.message}`;
      log(`poll ${polls}: ${last}`);
    }
    if (now() + intervalMs > deadline) {
      return { decision: 'timeout', reason: last, polls };
    }
    await sleep(intervalMs);
  }
}

function parseArgs(argv) {
  const [mode, ...rest] = argv;
  const options = { mode, timeout: 900, interval: 20 };
  for (let i = 0; i < rest.length; i += 2) {
    const key = rest[i];
    const value = rest[i + 1];
    if (!['--version', '--timeout', '--interval'].includes(key) || value === undefined) {
      throw new Error(`unexpected argument: ${key}`);
    }
    options[key.slice(2)] = key === '--version' ? value : Number(value);
  }
  if (!['wait', 'require'].includes(mode)) throw new Error('mode must be "wait" or "require"');
  if (!options.version) throw new Error('--version is required');
  if (![options.timeout, options.interval].every((n) => Number.isFinite(n) && n >= 0)) {
    throw new Error('--timeout and --interval must be non-negative numbers of seconds');
  }
  if (options.interval === 0) throw new Error('--interval must be positive');
  return options;
}

function emit(lines) {
  const text = `${lines.join('\n')}\n`;
  if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, text);
  else process.stdout.write(text);
}

export async function main(argv) {
  const options = parseArgs(argv);
  const log = (message) => console.log(message);

  if (options.mode === 'require') {
    const verdict = classify({ version: options.version, ...(await fetchRegistryState()) });
    if (verdict.decision !== 'promote') {
      console.log(`::error::Refusing to promote ${options.version}: ${verdict.reason}`);
      return 1;
    }
    log(`${verdict.reason}; ${options.version} may promote`);
    return 0;
  }

  const result = await waitForPromotion({
    version: options.version,
    timeoutMs: options.timeout * 1000,
    intervalMs: options.interval * 1000,
    log
  });
  if (result.decision === 'promote') {
    log(`${result.reason} after ${result.polls} poll(s); promoting moving tags`);
    emit(['promote=true', 'timed_out=false']);
  } else if (result.decision === 'skip') {
    console.log(`::notice::Publishing immutable Docker tag only: ${result.reason}`);
    emit(['promote=false', 'timed_out=false']);
  } else {
    console.log(
      `::error::npm latest did not become ${options.version} within ${options.timeout}s (${result.reason}). ` +
        'The immutable Docker tag is pushed; moving tags are NOT. Once npm shows the release, run ' +
        '`gh workflow run publish.yml -f promote_only=true`.'
    );
    emit(['promote=false', 'timed_out=true']);
  }
  return 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).then(
    (code) => process.exit(code),
    (error) => {
      console.error(`::error::${error.message}`);
      process.exit(1);
    }
  );
}
