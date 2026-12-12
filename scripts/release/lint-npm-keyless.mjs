#!/usr/bin/env node
// Keyless npm guard (HAP-3507). Every npm publish path must authenticate with npm trusted
// publishing (OIDC); no npm token exists any more. Fails when a workflow file:
//   1. mentions NPM_TOKEN (secret reference, workflow_call secret declaration, passed secret);
//   2. sets NODE_AUTH_TOKEN (or an `_authToken` .npmrc line) from a `${{ ... }}` expression;
//   3. has a job that runs `npm publish` / `npm stage publish` / `npm dist-tag add|rm` without
//      `id-token: write` (job level, else workflow level) and an `environment:`;
//   4. has such a job without a pinned `npm install -g npm@<version>` new enough for trusted
//      publishing (11.21.0 or later 11.x, or 12.2.0 or later; dist-tag over OIDC needs these);
//   5. calls ./.github/workflows/publish-npm.yml from a job without `id-token: write`
//      (a reusable workflow cannot raise its caller's permissions).
//
// Usage: node scripts/release/lint-npm-keyless.mjs [workflows-dir]   (default .github/workflows)
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const PUBLISH_RE =
  /\b(?:npm\s+(?:stage\s+)?publish|npm\s+dist-tag\s+(?:add|rm|remove)|pnpm\s+publish|yarn\s+npm\s+publish)\b/;
const NPM_PIN_RE = /\bnpm\s+(?:install|i)\s+(?:-g|--global)\s+['"]?npm@(\d+)\.(\d+)\.(\d+)['"]?(?:\s|$)/;

const indentOf = (line) => line.length - line.trimStart().length;
const isCommentOrBlank = (line) => /^\s*(#|$)/.test(line);

function npmVersionOk(major, minor) {
  return (major === 11 && minor >= 21) || (major === 12 && minor >= 2) || major > 12;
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
    if (/NODE_AUTH_TOKEN['"]?\s*[:=].*\$\{\{/.test(line) || /_authToken\s*=.*\$\{\{/.test(line)) {
      errors.push(`${name}:${n + 1}: npm auth token set from an expression; use trusted publishing (OIDC)`);
    }
  });

  const { top, jobs } = parseWorkflow(code.join('\n'));
  for (const job of jobs) {
    const perms = job.permissions || top.permissions;
    const idTokenWrite = Boolean(perms && perms.idToken === 'write');
    const body = job.lines.join('\n');
    if (job.uses && /(^|\/)publish-npm\.yml$/.test(job.uses) && !idTokenWrite) {
      errors.push(`${name}: job ${job.name} calls publish-npm.yml without \`id-token: write\``);
    }
    if (!job.lines.some((l) => !/^\s*(-\s+)?name:/.test(l) && PUBLISH_RE.test(l))) continue;
    if (!idTokenWrite) errors.push(`${name}: job ${job.name} publishes to npm without \`id-token: write\``);
    if (!job.hasEnvironment) errors.push(`${name}: job ${job.name} publishes to npm without an \`environment:\``);
    const pin = body.match(NPM_PIN_RE);
    if (!pin || !npmVersionOk(Number(pin[1]), Number(pin[2]))) {
      errors.push(
        `${name}: job ${job.name} publishes to npm without a pinned \`npm install -g npm@<version>\` ` +
          'of 11.21.0+ / 12.2.0+ (trusted publishing and OIDC dist-tag)'
      );
    }
  }
  return errors;
}

export function lintWorkflowsDir(dir) {
  const files = readdirSync(dir).filter((f) => /\.ya?ml$/.test(f)).sort();
  return files.flatMap((f) => lintWorkflow(f, readFileSync(path.join(dir, f), 'utf8')));
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const dir = process.argv[2] || path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '.github', 'workflows');
  const errors = lintWorkflowsDir(dir);
  if (errors.length) {
    for (const e of errors) console.error(`::error::${e}`);
    process.exit(1);
  }
  console.log(`npm keyless lint: ${dir} ok`);
}
