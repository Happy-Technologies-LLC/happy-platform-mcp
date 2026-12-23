'use strict';
// Thin launcher shared by every bin of the `happy-platform-mcp` npm wrapper. It finds the
// per-platform package installed through optionalDependencies and runs the native binary with
// inherited stdio (the MCP stdio transport must pass through untouched), forwarding signals and
// passing the child's exit code or terminating signal through to the caller.
const { spawn, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

// Platform package name = PACKAGE_PREFIX + id (npm/platforms.json "packagePrefix").
const PACKAGE_PREFIX = '@happy-technologies/happy-platform-mcp-';
const EXIT_NOT_FOUND = 127;
const EXIT_CANNOT_EXECUTE = 126;
const FORWARDED_SIGNALS = ['SIGINT', 'SIGTERM', 'SIGHUP'];
// Signals whose default action terminates Node, so re-raising reproduces the child's death.
// Others (SIGPIPE is ignored by Node, SIGUSR1 starts the inspector) are mapped to 128+n.
const RERAISE_SIGNALS = new Set(['SIGINT', 'SIGTERM', 'SIGHUP', 'SIGQUIT', 'SIGABRT', 'SIGKILL']);
// Hosts with a published platform package (npm/platforms.json).
const SUPPORTED = new Set(['darwin-arm64', 'darwin-x64', 'linux-x64', 'linux-arm64', 'win32-x64']);
// Highest GLIBC_ symbol version the released Linux binaries require (release.yml builds them).
const MIN_GLIBC = [2, 34];
const IMAGE_HINT = 'use the nczitzer/happy-platform-mcp container image';

function glibcTooOld(version) {
  const [major, minor] = version.split('.').map(Number);
  return major < MIN_GLIBC[0] || (major === MIN_GLIBC[0] && minor < MIN_GLIBC[1]);
}

// Node's diagnostic report, or undefined when it cannot be produced.
function hostReport() {
  try {
    process.report.excludeNetwork = true; // network enumeration can take seconds
    return process.report.getReport();
  } catch {
    return undefined;
  }
}

// glibcVersionRuntime is only present in Node's diagnostic report header on glibc hosts.
function detectLibc(report) {
  if (report === undefined) return 'glibc'; // no report: let the loader decide
  return report && report.header && report.header.glibcVersionRuntime ? 'glibc' : 'musl';
}

// npm package id for a host, or an error string when the host is unsupported.
// `glibc` is the host's glibc version when it is known.
function packageId(platform, arch, libc, glibc) {
  if (!SUPPORTED.has(`${platform}-${arch}`)) {
    return {
      error:
        `happy-platform-mcp: unsupported platform ${platform}/${arch}. Native builds exist for ` +
        'darwin/arm64, darwin/x64, linux/x64, linux/arm64 (glibc) and win32/x64. ' +
        'Build from source and set HPM_BINARY_PATH, or use the container image.'
    };
  }
  if (platform === 'linux') {
    if (libc !== 'glibc') {
      return {
        error:
          `happy-platform-mcp: unsupported C library "${libc}" on linux/${arch}. ` +
          'Release 7 ships glibc builds only (x86_64/aarch64-unknown-linux-gnu); musl ' +
          '(e.g. Alpine) is not supported. Use a glibc-based distribution or the ' +
          'nczitzer/happy-platform-mcp container image, or set HPM_BINARY_PATH.'
      };
    }
    if (glibc && glibcTooOld(glibc)) {
      return {
        error:
          `happy-platform-mcp: glibc ${glibc} on linux/${arch} is too old. The native build needs ` +
          `glibc ${MIN_GLIBC.join('.')} or newer (for example Ubuntu 22.04, Debian 12 or RHEL 9). ` +
          `Upgrade the system, ${IMAGE_HINT}, or set HPM_BINARY_PATH to a build from source.`
      };
    }
    return { id: `linux-${arch}-gnu` };
  }
  return { id: `${platform}-${arch}` };
}

// Resolve the native binary for bin `name`. Returns { bin } or { error, code }.
function resolveBinary(name, ctx = {}) {
  const env = ctx.env || process.env;
  if (env.HPM_BINARY_PATH) return { bin: env.HPM_BINARY_PATH };
  const platform = ctx.platform || process.platform;
  const arch = ctx.arch || process.arch;
  let libc;
  let glibc;
  if (platform === 'linux') {
    const report = ctx.report === undefined ? hostReport() : ctx.report;
    libc = detectLibc(report);
    glibc = report?.header?.glibcVersionRuntime;
  }
  const p = packageId(platform, arch, libc, glibc);
  if (p.error) return { error: p.error, code: EXIT_NOT_FOUND };
  const pkg = `${PACKAGE_PREFIX}${p.id}`;
  const exe = platform === 'win32' ? `${name}.exe` : name;
  let why;
  try {
    const pkgJson = require.resolve(`${pkg}/package.json`, { paths: [ctx.from || __dirname] });
    const bin = path.join(path.dirname(pkgJson), 'bin', exe);
    if (fs.existsSync(bin)) return { bin };
    why = `${pkg} is installed but has no bin/${exe}`;
  } catch {
    why = `${pkg} is not installed`;
  }
  return {
    error:
      `happy-platform-mcp: no native binary for ${platform}/${arch}: ${why}.\n` +
      'Reinstall without --no-optional / --omit=optional, or set HPM_BINARY_PATH.',
    code: EXIT_NOT_FOUND
  };
}

// The Linux dynamic loader exits 127 when a shared library is missing. Its own message went to
// the inherited stderr, so run the binary once more to read it and say what to install.
function loaderHint(bin, platform = process.platform) {
  if (platform !== 'linux') return undefined;
  const probe = spawnSync(bin, ['--version'], {
    stdio: ['ignore', 'ignore', 'pipe'],
    encoding: 'utf8',
    timeout: 5000
  });
  if (!/libdbus-1\.so\.3: cannot open shared object file/.test(probe.stderr || '')) return undefined;
  return (
    'happy-platform-mcp: the system library libdbus-1.so.3 is missing. Install it with ' +
    '`apt-get install libdbus-1-3` (Debian, Ubuntu) or `dnf install dbus-libs` (Fedora, RHEL), ' +
    `or ${IMAGE_HINT}.`
  );
}

function main(name) {
  const r = resolveBinary(name);
  if (r.error) {
    process.stderr.write(r.error + '\n');
    process.exit(r.code);
  }
  const child = spawn(r.bin, process.argv.slice(2), { stdio: 'inherit', windowsHide: true });
  const forward = (sig) => {
    if (child.exitCode === null && child.signalCode === null) child.kill(sig);
  };
  for (const sig of FORWARDED_SIGNALS) process.on(sig, forward);
  child.on('error', (err) => {
    process.stderr.write(`happy-platform-mcp: failed to launch ${r.bin}: ${err.message}\n`);
    process.exit(err.code === 'ENOENT' ? EXIT_NOT_FOUND : EXIT_CANNOT_EXECUTE);
  });
  child.on('exit', (code, signal) => {
    if (signal) {
      const status = 128 + (os.constants.signals[signal] || 0);
      if (RERAISE_SIGNALS.has(signal)) {
        // Re-raise so the parent (MCP client) observes the same termination cause.
        for (const sig of FORWARDED_SIGNALS) process.removeListener(sig, forward);
        try {
          process.kill(process.pid, signal);
        } catch {
          // fall through to the exit status below
        }
        // Still alive (signal not delivered synchronously or handled): exit like a shell would.
        setTimeout(() => process.exit(status), 100);
        return;
      }
      process.exit(status);
    }
    if (code === EXIT_NOT_FOUND) {
      const hint = loaderHint(r.bin);
      if (hint) process.stderr.write(hint + '\n');
    }
    process.exit(code === null ? 1 : code);
  });
}

module.exports = { detectLibc, packageId, resolveBinary, loaderHint, main, PACKAGE_PREFIX };
