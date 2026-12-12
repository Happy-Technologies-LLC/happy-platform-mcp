import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, test } from '@jest/globals';
import { lintWorkflow, lintWorkflowsDir } from '../scripts/release/lint-npm-keyless.mjs';

const workflowsDirectory = join(fileURLToPath(new URL('..', import.meta.url)), '.github', 'workflows');
const read = (name) => readFileSync(join(workflowsDirectory, name), 'utf8');

describe('npm keyless guard (HAP-3507)', () => {
  test('every workflow in the repository passes', () => {
    expect(lintWorkflowsDir(workflowsDirectory)).toEqual([]);
  });

  test('a token line re-added to publish-npm.yml fails', () => {
    const mutated = read('publish-npm.yml').replace(
      '          V: ${{ steps.version.outputs.version }}\n        run: |\n          set -euo pipefail\n          mkdir -p packs',
      '          V: ${{ steps.version.outputs.version }}\n          NODE_AUTH_TOKEN: ${{ secrets.NPM_TOKEN }}\n        run: |\n          set -euo pipefail\n          mkdir -p packs'
    );
    expect(mutated).not.toBe(read('publish-npm.yml'));
    const errors = lintWorkflow('publish-npm.yml', mutated);
    expect(errors.some((e) => /NPM_TOKEN/.test(e))).toBe(true);
    expect(errors.some((e) => /auth token set from an expression/.test(e))).toBe(true);
  });

  test('NODE_AUTH_TOKEN from any other secret fails', () => {
    const errors = lintWorkflow('x.yml', 'jobs:\n  a:\n    steps:\n      - run: echo\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.OTHER }}\n');
    expect(errors).toHaveLength(1);
  });

  test('a restored workflow_call NPM_TOKEN secret fails', () => {
    const mutated = read('publish-npm.yml').replace('        type: string\n', '        type: string\n    secrets:\n      NPM_TOKEN:\n        required: true\n');
    expect(lintWorkflow('publish-npm.yml', mutated).some((e) => /NPM_TOKEN/.test(e))).toBe(true);
  });

  test.each([
    ['publish.yml', '      id-token: write\n', '', /without `id-token: write`/],
    ['publish.yml', '    environment: release\n    outputs:\n      npm_tag', '    outputs:\n      npm_tag', /without an `environment:`/],
    ['publish.yml', 'npm install -g npm@11.21.0', 'npm install -g npm@10.9.0', /pinned `npm install -g npm@<version>`/],
    ['promote.yml', '      id-token: write   # npm trusted publishing (OIDC) authorises `npm dist-tag`\n', '', /promote-npm publishes to npm without `id-token: write`/]
  ])('%s without a required publish property fails', (file, from, to, expected) => {
    const original = read(file);
    expect(original).toContain(from);
    // Replace only the first occurrence: the publish job in publish.yml / promote-npm in promote.yml.
    const mutated = original.replace(from, to);
    const errors = lintWorkflow(file, mutated);
    expect(errors.some((e) => expected.test(e))).toBe(true);
  });

  test('release.yml must give the publish-npm caller id-token: write', () => {
    const original = read('release.yml');
    const at = original.indexOf('\n  custom-publish-npm:\n');
    expect(at).toBeGreaterThan(-1);
    const mutated = original.slice(0, at) + original.slice(at).replace('"id-token": "write"\n', '"id-token": "none"\n');
    expect(mutated).not.toBe(original);
    expect(lintWorkflow('release.yml', mutated).some((e) => /calls publish-npm.yml/.test(e))).toBe(true);
  });
});
