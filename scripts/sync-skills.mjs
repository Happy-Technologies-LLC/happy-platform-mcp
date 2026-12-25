#!/usr/bin/env node
/**
 * Vendors the skills the MCP server serves (Skills extension, SEP-2640) from
 * happy-platform-skills into crates/hpm-tools/skills/, which the binary embeds.
 * The skills repo owns the selection: contracts/mcp-hosted-skills.json.
 *
 *   node scripts/sync-skills.mjs --from <dir|tag>          rewrite the vendored copy
 *   node scripts/sync-skills.mjs --from <dir|tag> --check  fail if it differs from that source
 *   node scripts/sync-skills.mjs --check                   fail if the committed copy was edited
 *                                                          by hand or breaks a rule (offline)
 *
 * <dir> is a git checkout of happy-platform-skills; <tag> is cloned from GitHub.
 * A source that breaks a rule of hosted skills is refused, and nothing is written.
 */
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { isDeepStrictEqual, TextDecoder } from 'node:util';
import { isAlias, parseDocument, visit } from 'yaml';

export const REPOSITORY = 'https://github.com/Happy-Technologies-LLC/happy-platform-skills';
const CONTRACT = 'contracts/mcp-hosted-skills.json';
const OUT = 'crates/hpm-tools/skills';

/** Limits of https://claude.com/docs/connectors/building/skills.md */
export const LIMITS = {
  skills: 100,
  listBytes: 512 * 1024,
  files: 512,
  skillBytes: 16 * 1024 * 1024,
  skillMdBytes: 1024 * 1024,
  frontmatterBytes: 32 * 1024,
  pathBytes: 400,
  pathSegments: 10,
};

const NAME = /^[a-z0-9]+(-[a-z0-9]+)*$/;
const SEGMENT = /^[A-Za-z0-9_-][A-Za-z0-9._-]*$/;
const REFUSED_FILE = /\.(zip|tar|gz|tgz|bz2|xz|7z|rar|jar|class|so|dylib|dll|exe|wasm|pyc|node)$|\.min\.(js|css)$/i;

export class SyncError extends Error {}

function fail(message) {
  throw new SyncError(message);
}

const sha256 = (bytes) => `sha256:${createHash('sha256').update(bytes).digest('hex')}`;

/** The text of `bytes`, or `null` when it is not UTF-8. */
function utf8(bytes) {
  try {
    return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch {
    return null;
  }
}

/** The SKILL.md frontmatter as JSON values that mean the same in every YAML dialect. */
function frontmatter(skill, text) {
  const match = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/.exec(text);
  if (!match) fail(`${skill}/SKILL.md: must begin with YAML frontmatter`);
  const parse = (options) => {
    const doc = parseDocument(match[1], { uniqueKeys: true, ...options });
    const problem = doc.errors[0] ?? doc.warnings[0];
    if (problem) fail(`${skill}/SKILL.md: frontmatter: ${problem.message}`);
    return doc;
  };
  const doc = parse({ version: '1.2', schema: 'core' });
  visit(doc, (_key, node) => {
    if (isAlias(node) || node?.anchor) fail(`${skill}/SKILL.md: frontmatter uses a YAML anchor or alias`);
  });
  const value = doc.toJS();
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    fail(`${skill}/SKILL.md: frontmatter is not a mapping`);
  }
  // YAML 1.1 readers retype plain `yes`, `12:30`, `0755`, dates; those need quotes.
  if (!isDeepStrictEqual(value, parse({ version: '1.1' }).toJS())) {
    fail(`${skill}/SKILL.md: frontmatter has text that YAML can retype; quote it`);
  }
  if (!isDeepStrictEqual(value, JSON.parse(JSON.stringify(value)))) {
    fail(`${skill}/SKILL.md: frontmatter has a value JSON cannot hold`);
  }
  // Client rules for text: no `---`, and `&` needs a space after it unless inside a word (`R&D`).
  const checkText = (v) => {
    if (typeof v === 'string') {
      if (v.includes('---')) fail(`${skill}/SKILL.md: frontmatter value contains "---"`);
      if (/&(?!\s|(?<=[\p{L}\p{N}]&)[\p{L}\p{N}])/u.test(v)) fail(`${skill}/SKILL.md: put a space after "&" in frontmatter`);
    }
    if (v !== null && typeof v === 'object') Object.entries(v).flat().forEach(checkText);
  };
  checkText(value);
  return value;
}

/** Refuses a markdown link that leaves the skill folder or names a missing file. */
function checkLinks(skill, file, text, files) {
  const prose = text
    .replace(/^[ \t]*(`{3,}|~{3,})[\s\S]*?^[ \t]*\1[`~]*[ \t]*$/gm, '')
    .replace(/(`+)[^`\n]*?\1/g, '');
  const targets = [
    ...prose.matchAll(/\]\(\s*(<[^>\n]*>|[^)\s]+)/g),
    ...prose.matchAll(/^[ \t]{0,3}\[[^\]\n]+\]:[ \t]*(<[^>\n]*>|\S+)/gm),
  ];
  for (const [, raw] of targets) {
    const target = raw.replace(/^<|>$/g, '');
    if (/^[a-z][a-z0-9+.-]+:/i.test(target) || target.startsWith('#')) continue;
    const relative = target.replace(/[?#].*$/, '');
    const resolved = path.posix.join(path.posix.dirname(file), relative);
    if (target.startsWith('/') || !files.has(resolved)) {
      fail(`${skill}/${file}: link "${target}" does not name a file inside the skill folder`);
    }
  }
}

/** Checks one skill and returns its manifest entry. */
function checkSkill({ name, path: sourcePath, files }) {
  if (files.size > LIMITS.files) fail(`${name}: more than ${LIMITS.files} files`);
  const skillMd = files.get('SKILL.md') ?? fail(`${name}: no SKILL.md`);
  if (skillMd.length > LIMITS.skillMdBytes) fail(`${name}: SKILL.md is over ${LIMITS.skillMdBytes} bytes`);
  let total = 0;
  for (const [file, bytes] of files) {
    total += bytes.length;
    const full = `${name}/${file}`;
    const segments = full.split('/');
    if (!segments.every((s) => SEGMENT.test(s))) {
      fail(`${full}: file names use letters, digits, ".", "-" and "_", and do not start with "."`);
    }
    if (segments.length > LIMITS.pathSegments || Buffer.byteLength(full) > LIMITS.pathBytes) {
      fail(`${full}: path is too long`);
    }
    if (REFUSED_FILE.test(file)) fail(`${full}: archives and compiled or minified code are not served`);
    const text = utf8(bytes);
    if (text === null) continue;
    const pin = /happy-platform-mcp@\d+\.\d+[\w.-]*/.exec(text);
    if (pin) fail(`${full}: "${pin[0]}" pins a server release; hosted text must hold for any 7.x`);
    if (file.endsWith('.md')) checkLinks(name, file, text, files);
  }
  if (total > LIMITS.skillBytes) fail(`${name}: files are over ${LIMITS.skillBytes} bytes`);
  const text = utf8(skillMd) ?? fail(`${name}: SKILL.md is not UTF-8`);
  const meta = frontmatter(name, text);
  if (meta.name !== name) fail(`${name}: frontmatter name is ${JSON.stringify(meta.name)}, not the folder name`);
  if (typeof meta.description !== 'string' || meta.description.length === 0) {
    fail(`${name}: frontmatter has no description`);
  }
  const tools = meta.tools?.mcp;
  if (tools !== undefined && !(Array.isArray(tools) && tools.every((t) => typeof t === 'string'))) {
    fail(`${name}: frontmatter tools.mcp is not a list of tool names`);
  }
  if (Buffer.byteLength(JSON.stringify(meta)) > LIMITS.frontmatterBytes) {
    fail(`${name}: frontmatter is over ${LIMITS.frontmatterBytes} bytes as JSON`);
  }
  return {
    name,
    path: sourcePath,
    frontmatter: meta,
    files: [...files].map(([file, bytes]) => ({ path: file, size: bytes.length, digest: sha256(bytes) })),
  };
}

/** Rejects a selection that is not sorted, unique `skills/<category>/<name>` folders. */
function checkSelection(skills) {
  if (skills.length === 0 || skills.length > LIMITS.skills) {
    fail(`the selection needs 1 to ${LIMITS.skills} skills, not ${skills.length}`);
  }
  let previous = '';
  for (const { name, path: sourcePath } of skills) {
    if (typeof name !== 'string' || name.length > 64 || !NAME.test(name) || name === 'anthropic-skills') {
      fail(`${JSON.stringify(name)} is not a valid skill name`);
    }
    if (name <= previous) fail(`the selection is not sorted by unique name at ${name}`);
    previous = name;
    if (!new RegExp(`^skills/[a-z0-9-]+/${name}$`).test(sourcePath)) {
      fail(`${name}: path ${JSON.stringify(sourcePath)} is not skills/<category>/${name}`);
    }
  }
}

/**
 * The vendored folder for `skills` (`{ name, path, files: Map<relative, Buffer> }`,
 * sorted by name): every output path with its bytes. Throws on a broken rule.
 */
export function bundle(source, skills) {
  checkSelection(skills);
  const entries = skills.map(checkSkill);
  const list = entries.map((e) => ({
    uri: `skill://${e.name}/SKILL.md`,
    frontmatter: e.frontmatter,
    resources: e.files.map((f) => ({ uri: `skill://${e.name}/${f.path}`, digest: f.digest, size: f.size })),
  }));
  const listBytes = Buffer.byteLength(JSON.stringify(list));
  if (listBytes > LIMITS.listBytes) fail(`the skill list is ${listBytes} bytes, over ${LIMITS.listBytes}`);

  const out = new Map();
  out.set('manifest.json', Buffer.from(`${JSON.stringify({ schema: 1, source, skills: entries }, null, 2)}\n`));
  const embed = skills.flatMap(({ name, files }) =>
    [...files.keys()].map((file) => `    ("${name}/${file}", include_bytes!("${name}/${file}")),\n`)
  );
  out.set(
    'embed.rs',
    Buffer.from(`// Generated by scripts/sync-skills.mjs. Do not edit.\n&[\n${embed.join('')}]\n`)
  );
  for (const { name, files } of skills) {
    for (const [file, bytes] of files) out.set(`${name}/${file}`, bytes);
  }
  return out;
}

/** Every regular file under `dir`, by `/`-separated relative path, sorted. */
function readTree(dir) {
  const files = [];
  const walk = (relative) => {
    for (const entry of fs.readdirSync(path.join(dir, relative), { withFileTypes: true })) {
      const child = relative ? `${relative}/${entry.name}` : entry.name;
      if (entry.name === '.DS_Store') continue;
      if (entry.isDirectory()) walk(child);
      else if (entry.isFile()) files.push(child);
      else fail(`${path.join(dir, child)}: links and special files are not served`);
    }
  };
  walk('');
  return new Map(files.sort().map((f) => [f, fs.readFileSync(path.join(dir, f))]));
}

function git(dir, ...args) {
  return execFileSync('git', ['-C', dir, ...args], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
}

/** The bundle of the skills checkout at `dir`. */
export function bundleFromCheckout(dir) {
  const json = (file) => JSON.parse(fs.readFileSync(path.join(dir, file), 'utf8'));
  const contract = json(CONTRACT);
  if (contract.schema !== 1 || !Array.isArray(contract.skills)) fail(`${CONTRACT}: schema 1 with a skills list expected`);
  checkSelection(contract.skills);
  // The recorded commit must hold exactly what is copied: nothing reached through a link,
  // and nothing uncommitted, ignored files included.
  const sources = ['package.json', CONTRACT, ...contract.skills.map((s) => s.path)];
  const real = fs.realpathSync(dir);
  for (const source of sources) {
    if (fs.realpathSync(path.join(real, source)) !== path.join(real, source)) fail(`${source}: links are not served`);
  }
  const dirty = git(dir, 'status', '--porcelain', '--untracked-files=all', '--ignored', '--', ...sources)
    .split('\n')
    // `readTree` skips these, so they are never copied.
    .filter((line) => line && !line.endsWith('/.DS_Store'))
    .join('\n');
  if (dirty) fail(`uncommitted changes in ${dir}:\n${dirty}`);
  const source = { repository: REPOSITORY, version: json('package.json').version, commit: git(dir, 'rev-parse', 'HEAD') };
  const skills = contract.skills.map((s) => ({ name: s.name, path: s.path, files: readTree(path.join(dir, s.path)) }));
  return bundle(source, skills);
}

/** The bundle the committed folder should hold, from its own files. */
function bundleFromVendored(out) {
  const manifest = JSON.parse(fs.readFileSync(path.join(out, 'manifest.json'), 'utf8'));
  const skills = manifest.skills.map((s) => ({ name: s.name, path: s.path, files: readTree(path.join(out, s.name)) }));
  return bundle(manifest.source, skills);
}

/** Output paths that differ between `expected` and the folder `out`. */
export function drift(expected, out) {
  const actual = fs.existsSync(out) ? readTree(out) : new Map();
  const names = new Set([...expected.keys(), ...actual.keys()]);
  return [...names].filter((n) => !(expected.has(n) && actual.has(n) && expected.get(n).equals(actual.get(n)))).sort();
}

function write(files, out) {
  fs.rmSync(out, { recursive: true, force: true });
  for (const [file, bytes] of files) {
    const target = path.join(out, file);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, bytes);
  }
}

export function main(argv, root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')) {
  let from;
  let check = false;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === '--check') check = true;
    else if (argv[i] === '--from' && argv[i + 1]) from = argv[++i];
    else fail('usage: sync-skills.mjs [--from <dir|tag>] [--check]');
  }
  if (from === undefined && !check) fail('usage: sync-skills.mjs [--from <dir|tag>] [--check]');
  const out = path.join(root, OUT);
  let clone;
  try {
    let expected;
    if (from === undefined) {
      expected = bundleFromVendored(out);
    } else {
      let dir = from;
      if (!fs.existsSync(from)) {
        clone = fs.mkdtempSync(path.join(os.tmpdir(), 'hpm-skills-'));
        execFileSync('git', ['clone', '--quiet', '--depth', '1', '--branch', from, '-c', 'core.autocrlf=false', REPOSITORY, clone]);
        dir = clone;
      }
      expected = bundleFromCheckout(dir);
    }
    if (!check) {
      write(expected, out);
      return `wrote ${OUT} (${expected.size} files)`;
    }
    const differs = drift(expected, out);
    if (differs.length) {
      fail(`${OUT} is out of date (re-run sync-skills.mjs --from <dir|tag>):\n  ${differs.join('\n  ')}`);
    }
    return `${OUT} is up to date (${expected.size} files)`;
  } finally {
    if (clone) fs.rmSync(clone, { recursive: true, force: true });
  }
}

// `import.meta.url` is the real path, so a script started through a link must compare as one.
if (process.argv[1] && import.meta.url === pathToFileURL(fs.realpathSync(process.argv[1])).href) {
  try {
    console.log(main(process.argv.slice(2)));
  } catch (error) {
    if (!(error instanceof SyncError)) throw error;
    console.error(`sync-skills: ${error.message}`);
    process.exitCode = 1;
  }
}
