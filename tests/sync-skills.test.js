import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterAll, describe, expect, test } from '@jest/globals';
import { bundle, bundleFromCheckout, main } from '../scripts/sync-skills.mjs';

const temps = [];
const temp = () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sync-skills-'));
  temps.push(dir);
  return dir;
};
afterAll(() => temps.forEach((dir) => fs.rmSync(dir, { recursive: true, force: true })));

const skillMd = (frontmatter = 'name: demo\ndescription: A demo.', body = '# Demo\n') =>
  `---\n${frontmatter}\n---\n\n${body}`;

/** `bundle` of one `demo` skill with these files. */
const demo = (files) => [
  { name: 'demo', path: 'skills/admin/demo', files: new Map(Object.entries(files).map(([f, t]) => [f, Buffer.from(t)])) },
];
const build = (files) => bundle({ version: '0' }, demo(files));

describe('vendored skills', () => {
  test('the committed copy matches its manifest and keeps every rule', () => {
    expect(main(['--check'])).toMatch(/is up to date/);
  });

  test('frontmatter is recorded as JSON with the digest and size of each file', () => {
    const text = skillMd('name: demo\ndescription: A demo.\nversion: 1.0.0\ntools:\n  mcp: [SN-Query-Table]');
    const out = build({ 'SKILL.md': text, 'references/a.md': '# A\n[back](../SKILL.md#demo)\n' });
    const [entry] = JSON.parse(out.get('manifest.json')).skills;
    expect(entry.frontmatter).toEqual({
      name: 'demo',
      description: 'A demo.',
      version: '1.0.0',
      tools: { mcp: ['SN-Query-Table'] },
    });
    expect(entry.files[0]).toEqual({
      path: 'SKILL.md',
      size: Buffer.byteLength(text),
      digest: `sha256:${createHash('sha256').update(text).digest('hex')}`,
    });
    expect(out.get('demo/SKILL.md').toString()).toBe(text);
  });

  test.each([
    ['a link out of the folder', { 'SKILL.md': skillMd(undefined, '[x](../other/SKILL.md)\n') }, /inside the skill folder/],
    ['a link to a missing file', { 'SKILL.md': skillMd(undefined, '[x](references/no.md)\n') }, /inside the skill folder/],
    ['a root-relative link', { 'SKILL.md': skillMd(undefined, '[x]: /docs/a.md\n') }, /inside the skill folder/],
    ['a pinned server release', { 'SKILL.md': skillMd(undefined, 'npx happy-platform-mcp@7.3.1\n') }, /pins a server release/],
    ['another name', { 'SKILL.md': skillMd('name: other\ndescription: d') }, /not the folder name/],
    ['no description', { 'SKILL.md': skillMd('name: demo') }, /no description/],
    ['no frontmatter', { 'SKILL.md': '# Demo\n' }, /frontmatter/],
    ['a YAML anchor', { 'SKILL.md': skillMd('name: &n demo\ndescription: *n') }, /anchor/],
    ['retypable YAML', { 'SKILL.md': skillMd('name: demo\ndescription: d\nmanual: yes') }, /retype/],
    ['dashes in a value', { 'SKILL.md': skillMd('name: demo\ndescription: "a --- b"') }, /contains "---"/],
    ['"&" before a word', { 'SKILL.md': skillMd('name: demo\ndescription: "read &write"') }, /space after "&"/],
    ['"&" in a nested value', { 'SKILL.md': skillMd('name: demo\ndescription: d\ntags: ["a&&b"]') }, /space after "&"/],
    ['tools.mcp that is not a list', { 'SKILL.md': skillMd('name: demo\ndescription: d\ntools:\n  mcp: SN-Query-Table') }, /tools\.mcp/],
    ['an archive', { 'SKILL.md': skillMd(), 'a.zip': 'x' }, /not served/],
    ['a hidden file', { 'SKILL.md': skillMd(), '.env': 'x' }, /do not start with/],
    ['an oversized SKILL.md', { 'SKILL.md': skillMd(undefined, 'x'.repeat(1024 * 1024)) }, /over 1048576 bytes/],
    ['no SKILL.md', { 'README.md': '# Demo\n' }, /no SKILL\.md/],
  ])('refuses %s', (_case, files, message) => {
    expect(() => build(files)).toThrow(message);
  });

  test('"&" may sit inside a word or before a space', () => {
    expect(() => build({ 'SKILL.md': skillMd('name: demo\ndescription: "R&D & more"') })).not.toThrow();
  });

  test('a link written as code or with a scheme is not a file reference', () => {
    const body = '`[x](../a.md)`\n\n```md\n[y](../b.md)\n```\n\n[z](https://example.com) [w](#demo)\n';
    expect(() => build({ 'SKILL.md': skillMd(undefined, body) })).not.toThrow();
  });

  const SELECTION = '{"schema":1,"skills":[{"name":"demo","path":"skills/admin/demo"}]}';

  /** A committed skills checkout with one `demo` skill, and ways to change it. */
  const checkout = () => {
    const source = temp();
    const put = (file, text) => {
      fs.mkdirSync(path.dirname(path.join(source, file)), { recursive: true });
      fs.writeFileSync(path.join(source, file), text);
    };
    const git = (...args) =>
      execFileSync('git', ['-C', source, '-c', 'user.name=t', '-c', 'user.email=t@example.com', ...args], { stdio: 'pipe' });
    const commit = () => {
      git('add', '-A');
      git('commit', '--quiet', '-m', 'x');
    };
    put('package.json', '{"version":"9.9.9"}');
    put('contracts/mcp-hosted-skills.json', SELECTION);
    put('skills/admin/demo/SKILL.md', skillMd());
    git('init', '--quiet');
    commit();
    return { source, put, commit };
  };

  test.each([
    [
      'a gitignored file in a skill folder',
      ({ put, commit }) => {
        put('.gitignore', '*.log\n');
        commit();
        put('skills/admin/demo/debug.log', 'local\n');
      },
      /uncommitted changes[\s\S]*debug\.log/,
    ],
    [
      'an uncommitted selection',
      ({ put }) => put('contracts/mcp-hosted-skills.json', `${SELECTION}\n`),
      /uncommitted changes[\s\S]*mcp-hosted-skills\.json/,
    ],
    [
      'a committed link to a skill folder outside the checkout',
      ({ source, commit }) => {
        const outside = path.join(temp(), 'demo');
        const folder = path.join(source, 'skills/admin/demo');
        fs.renameSync(folder, outside);
        fs.symlinkSync(outside, folder, 'junction');
        commit();
      },
      /skills\/admin\/demo: links are not served/,
    ],
  ])('a checkout with %s is refused', (_case, change, message) => {
    const repo = checkout();
    change(repo);
    expect(() => bundleFromCheckout(repo.source)).toThrow(message);
  });

  test('a script started through a link still runs', () => {
    const link = path.join(temp(), 'scripts');
    fs.symlinkSync(fileURLToPath(new URL('../scripts', import.meta.url)), link, 'junction');
    const output = execFileSync(process.execPath, [path.join(link, 'sync-skills.mjs'), '--check'], { encoding: 'utf8' });
    expect(output).toMatch(/is up to date/);
  });

  test('a checkout is copied only as committed, and --check reports a difference', () => {
    const { source, put } = checkout();
    // Never copied, so it does not count as a change.
    put('skills/admin/demo/.DS_Store', 'finder');

    const root = temp();
    expect(main(['--from', source], root)).toMatch(/^wrote /);
    expect(main(['--from', source, '--check'], root)).toMatch(/up to date/);
    const manifest = JSON.parse(fs.readFileSync(path.join(root, 'crates/hpm-tools/skills/manifest.json'), 'utf8'));
    expect(manifest.source.version).toBe('9.9.9');
    expect(manifest.source.commit).toMatch(/^[0-9a-f]{40}$/);

    fs.appendFileSync(path.join(root, 'crates/hpm-tools/skills/demo/SKILL.md'), 'edited\n');
    expect(() => main(['--check'], root)).toThrow(/out of date/);
    expect(() => main(['--from', source, '--check'], root)).toThrow(/demo\/SKILL\.md/);

    put('skills/admin/demo/SKILL.md', skillMd(undefined, '# Changed\n'));
    expect(() => bundleFromCheckout(source)).toThrow(/uncommitted changes/);
  });
});
