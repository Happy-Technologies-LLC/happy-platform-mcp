#!/usr/bin/env node
// Keyless npm guard (HAP-3507). Every npm publish path must authenticate with npm trusted
// publishing (OIDC); no npm token exists any more. Fails when a workflow file:
//   1. mentions NPM_TOKEN (secret reference, workflow_call secret declaration, passed secret);
//   2. sets NODE_AUTH_TOKEN from a `${{ ... }}` expression, or writes an `_authToken` in any
//      form (`npm config set //host/:_authToken ...`, `echo ... >> .npmrc` / `~/.npmrc`);
//   3. has a publish/dist-tag job (`npm publish`, `npm stage publish`, `npm dist-tag add|rm`,
//      `npx|npm exec ... npm@x publish|dist-tag`) that
//      - lacks `id-token: write` (job level, else workflow level), or
//      - lacks `environment: release` (any other environment fails), or
//      - lacks, BEFORE its first publish/dist-tag step, an own step running
//        `npm install -g npm@<v>` with v >= 11.21.0 (11.x) or >= 12.2.0 (trusted publishing,
//        OIDC dist-tag), not hidden in a comment and not soft-failed (`|| true`, `if:`,
//        `continue-on-error: true`), followed by an own step that runs `npm --version` and
//        compares it with the pinned version;
//   4. calls publish-npm.yml from a job without `id-token: write`.
//
// Usage: node scripts/release/lint-npm-keyless.mjs [workflows-dir]   (default .github/workflows)
import { readdirSync, readFileSync, realpathSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const PUBLISH_RE =
  /\b(?:npm\s+(?:stage\s+)?publish|npm\s+dist-tag\s+(?:add|rm|remove)|pnpm\s+publish|yarn\s+npm\s+publish)\b/;
// `npx -y npm@11 publish`, `npm exec --package npm@x -- npm publish` run a different npm than the pinned one.
const NPX_PUBLISH_RE = /\b(?:npx|npm\s+exec|pnpm\s+dlx)\b[^\n]*\bnpm@\S+[^\n]*\b(?:publish|dist-tag)\b/;
const SOFT_FAIL_RE = /\|\|\s*(?:true\b|:(?=\s|$)|exit\s+0\b)|;\s*true\b|^\s*(?:-\s+)?if:|^\s*continue-on-error:\s*true/m;
// Must sit at command position (line start after `run:` / `- `, or after `&&` / `;`), not inside a string.
const NPM_PIN_RE = /(?:^|&&\s*|;\s*)npm\s+(?:install|i)\s+(?:-g|--global)\s+['"]?npm@(\d+)\.(\d+)\.(\d+)['"]?(?:\s|$)/m;
// A registry read-back (`npm view`) right after a write can be served stale (about 0.2 s after a dist-tag add in
// the 2026-12-12 probe), so after a publish/dist-tag in the same step it must sit inside a retry loop.
const WRITE_RE = /\bnpm\s+(?:(?:stage\s+)?publish|dist-tag\s+(?:add|rm|remove))\b/;
const LOOP_OPEN_RE = /^\s*(?:for|while|until)\b/;
const LOOP_CLOSE_RE = /^\s*done\b/;
// A loop is a real retry when it is a while/until, or a `for` over a count (`seq`, `{1..N}`, literal numbers),
// and it sleeps between tries. A loop that does one `npm view` per package is not.
const COUNTED_FOR_RE = /^\s*for\s+\w+\s+in\s+(?:\$\(\s*seq\b|\{\d+\.\.\d+\}|(?:\d+\s+)+\d+\b)/;
const isRetryLoop = (header) => /^\s*(?:while|until)\b/.test(header) || COUNTED_FOR_RE.test(header);
const stepLines = (step) => step.split('\n').map((raw) => raw.replace(RUN_PREFIX_RE, '')).filter((l) => !/^\s*#/.test(l));
const stepWrites = (step) => stepLines(step).some((l) => WRITE_RE.test(l) || NPX_PUBLISH_RE.test(l));
// True when an `npm view` read-back after a write (earlier in this step, or `wrote` from the previous step) is not
// inside a retry loop (innermost loop is a count/while/until that sleeps).
function badReadBack(step, wrote = false) {
  const stack = [];
  let bad = false;
  for (const line of stepLines(step)) {
    if (LOOP_OPEN_RE.test(line)) stack.push({ retry: isRetryLoop(line), sleep: false, views: 0 });
    if (stack.length && /\bsleep\b/.test(line)) stack[stack.length - 1].sleep = true;
    if (wrote && /\bnpm\s+view\b/.test(line)) {
      if (stack.length) stack[stack.length - 1].views++;
      else bad = true;
    }
    if (WRITE_RE.test(line) || NPX_PUBLISH_RE.test(line)) wrote = true;
    if (LOOP_CLOSE_RE.test(line) && stack.length) {
      const loop = stack.pop();
      if (loop.views && !(loop.retry && loop.sleep)) bad = true;
    }
  }
  return bad;
}
const RUN_PREFIX_RE = /^\s*(?:-\s+)?(?:run:\s*(?:[|>][-+]?\s*)?)?/;

const indentOf = (line) => line.length - line.trimStart().length;
const isCommentOrBlank = (line) => /^\s*(#|$)/.test(line);

export function npmVersionOk(major, minor) {
  return (major === 11 && minor >= 21) || (major === 12 && minor >= 2) || major > 12;
}

// Steps of a job: blocks starting at `      - ` under the job's `steps:` key.
function stepsOf(job) {
  const at = job.lines.findIndex((l) => /^ {4}steps:\s*$/.test(l));
  if (at < 0) return [];
  const steps = [];
  for (let j = at + 1; j < job.lines.length; j++) {
    const l = job.lines[j];
    if (/^ {6}-\s/.test(l)) steps.push([l]);
    else if (steps.length && !isCommentOrBlank(l)) steps[steps.length - 1].push(l);
  }
  // Code lines of a step: no `name:` line, no trailing shell comment.
  return steps.map((lines) => lines.filter((l) => !/^\s*(-\s+)?name:/.test(l)).map((l) => l.replace(/\s#.*$/, '')).join('\n'));
}

function environmentOf(job) {
  const at = job.lines.findIndex((l) => /^ {4}environment:/.test(l));
  if (at < 0) return undefined;
  const inline = job.lines[at].replace(/^ {4}environment:\s*/, '').replace(/\s#.*$/, '').trim();
  if (inline) return inline.replace(/^['"]|['"]$/g, '');
  for (let j = at + 1; j < job.lines.length && (isCommentOrBlank(job.lines[j]) || indentOf(job.lines[j]) > 4); j++) {
    const m = job.lines[j].match(/^\s+name:\s*(\S+)/);
    if (m) return m[1].replace(/^['"]|['"]$/g, '');
  }
  return '';
}

// Splits a workflow into its top-level `permissions:` block and its jobs (indent-2 keys under `jobs:`).
function parseWorkflow(text) {
  const lines = text.split('\n');
  const top = { permissions: null };
  const jobs = [];
  let i = 0;
  const childBlock = (start, parentIndent) => {
    const body = [];
    let j = start + 1;
    for (; j < lines.length; j++) {
      if (isCommentOrBlank(lines[j])) { body.push(lines[j]); continue; }
      if (indentOf(lines[j]) <= parentIndent) break;
      body.push(lines[j]);
    }
    return { body, end: j };
  };
  const permissionsOf = (line, body) => {
    const inline = line.replace(/^\s*permissions:\s*/, '').trim();
    if (inline === 'write-all') return { writeAll: true, idToken: 'write' };
    const m = body.map((l) => l.match(/^\s*["']?id-token["']?:\s*["']?([A-Za-z-]+)["']?\s*(?:#.*)?$/)).find(Boolean);
    return { writeAll: false, idToken: m ? m[1] : undefined };
  };
  while (i < lines.length) {
    const line = lines[i];
    if (/^permissions:/.test(line)) {
      const { body, end } = childBlock(i, 0);
      top.permissions = permissionsOf(line, body);
      i = end;
      continue;
    }
    if (/^jobs:\s*$/.test(line)) {
      const { body, end } = childBlock(i, 0);
      let current = null;
      for (const l of body) {
        const m = l.match(/^ {2}([A-Za-z0-9_-]+):\s*$/);
        if (m) { current = { name: m[1], lines: [] }; jobs.push(current); continue; }
        if (current) current.lines.push(l);
      }
      i = end;
      continue;
    }
    i++;
  }
  for (const job of jobs) {
    const own = job.lines.findIndex((l) => /^ {4}permissions:/.test(l));
    job.permissions = null;
    if (own >= 0) {
      const body = [];
      for (let j = own + 1; j < job.lines.length; j++) {
        if (isCommentOrBlank(job.lines[j])) continue;
        if (indentOf(job.lines[j]) <= 4) break;
        body.push(job.lines[j]);
      }
      job.permissions = permissionsOf(job.lines[own], body);
    }
    job.hasEnvironment = job.lines.some((l) => /^ {4}environment:\s*\S/.test(l) || /^ {4}environment:\s*$/.test(l));
    job.uses = (job.lines.map((l) => l.match(/^ {4}uses:\s*(\S+)/)).find(Boolean) || [])[1];
  }
  return { top, jobs };
}

export function lintWorkflow(name, text) {
  const errors = [];
  const code = text.split('\n').map((l) => (/^\s*#/.test(l) ? '' : l));
  code.forEach((line, n) => {
    if (/\bNPM_TOKEN\b/.test(line)) {
      errors.push(`${name}:${n + 1}: NPM_TOKEN is gone; npm publishes through trusted publishing (OIDC)`);
    }
    if (/NODE_AUTH_TOKEN['"]?\s*[:=].*\$\{\{/.test(line)) {
      errors.push(`${name}:${n + 1}: npm auth token set from an expression; use trusted publishing (OIDC)`);
    }
    if (/_authToken/.test(line)) {
      errors.push(`${name}:${n + 1}: _authToken written; use trusted publishing (OIDC), never an npm token`);
    }
  });

  const { top, jobs } = parseWorkflow(code.join('\n'));
  for (const job of jobs) {
    const perms = job.permissions || top.permissions;
    const idTokenWrite = Boolean(perms && perms.idToken === 'write');
    if (job.uses && /(^|\/)publish-npm\.yml$/.test(job.uses) && !idTokenWrite) {
      errors.push(`${name}: job ${job.name} calls publish-npm.yml without \`id-token: write\``);
    }
    const steps = stepsOf(job);
    const publishAt = steps.findIndex((t) => PUBLISH_RE.test(t) || NPX_PUBLISH_RE.test(t));
    if (publishAt < 0) continue;
    steps.forEach((t, i) => {
      if (badReadBack(t, i > 0 && stepWrites(steps[i - 1]))) {
        errors.push(`${name}: job ${job.name} reads the registry with \`npm view\` right after an npm write without a retry (reads can be stale for seconds); wrap it in a counted \`for\`/\`while\`/\`until\` loop that sleeps between tries and fail only after the last try`);
      }
    });
    if (!idTokenWrite) errors.push(`${name}: job ${job.name} publishes to npm without \`id-token: write\``);
    const env = environmentOf(job);
    if (env === undefined) errors.push(`${name}: job ${job.name} publishes to npm without an \`environment:\``);
    else if (env !== 'release') errors.push(`${name}: job ${job.name} publishes to npm in environment '${env}', not 'release'`);
    // The last pin step before the first publish step is the npm that publishes.
    let pinAt = -1;
    let pin = null;
    for (let k = 0; k < publishAt; k++) {
      const m = steps[k].split('\n').map((l) => l.replace(RUN_PREFIX_RE, '').match(NPM_PIN_RE)).find(Boolean);
      if (m) { pinAt = k; pin = m; }
    }
    const pinned = pin ? `${pin[1]}.${pin[2]}.${pin[3]}` : null;
    for (const t of steps) {
      for (const line of stepLines(t)) {
        const m = NPX_PUBLISH_RE.test(line) && line.match(/\bnpm@([^\s'"]+)/);
        if (m && m[1] !== pinned) {
          errors.push(`${name}: job ${job.name} publishes with \`npm@${m[1]}\` through npx/npm exec, not the pinned npm ${pinned ?? '(none)'}`);
        }
      }
    }
    if (!pin || !npmVersionOk(Number(pin[1]), Number(pin[2])) || SOFT_FAIL_RE.test(steps[pinAt])) {
      errors.push(
        `${name}: job ${job.name} needs its own step before the publish step running \`npm install -g npm@<version>\` ` +
          'with 11.21.0+ / 12.2.0+ (trusted publishing and OIDC dist-tag), without `|| true`, `if:` or `continue-on-error`'
      );
      continue;
    }
    const version = `${pin[1]}.${pin[2]}.${pin[3]}`;
    const verified = steps.slice(pinAt + 1, publishAt).some(
      (t) => /\bnpm\s+(?:--version|-v)\b/.test(t) && t.includes(version) && !SOFT_FAIL_RE.test(t)
    );
    if (!verified) {
      errors.push(`${name}: job ${job.name} needs a step after the npm pin and before publishing that runs \`npm --version\` and compares it with ${version}`);
    }
  }
  return errors;
}

export function lintWorkflowsDir(dir) {
  const files = readdirSync(dir).filter((f) => /\.ya?ml$/.test(f)).sort();
  return files.flatMap((f) => lintWorkflow(f, readFileSync(path.join(dir, f), 'utf8')));
}

export function isMainModule(argv1, moduleUrl) {
  if (!argv1) return false;
  try {
    return realpathSync(path.resolve(argv1)) === realpathSync(fileURLToPath(moduleUrl));
  } catch {
    return false;
  }
}

if (isMainModule(process.argv[1], import.meta.url)) {
  const dir = process.argv[2] || path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '.github', 'workflows');
  const errors = lintWorkflowsDir(dir);
  if (errors.length) {
    for (const e of errors) console.error(`::error::${e}`);
    process.exit(1);
  }
  console.log(`npm keyless lint: ${dir} ok`);
}
