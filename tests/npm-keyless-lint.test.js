import { mkdtempSync, readFileSync, rmSync, symlinkSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, test } from '@jest/globals';
import { isMainModule, lintWorkflow, lintWorkflowsDir, npmVersionOk } from '../scripts/release/lint-npm-keyless.mjs';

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
    ['publish.yml', 'npm install -g npm@11.21.0', 'npm install -g npm@10.9.0', /needs its own step before the publish step/],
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

  describe('hardening cases', () => {
    const PUBLISH_STEP = '      - name: Publish platform packages, then the wrapper (tag next)\n';
    const PIN = '      - name: Use npm with trusted publishing support\n        run: npm install -g npm@11.21.0\n';
    const CHECK = '      - name: Check npm is 11.21.0\n        run: test "$(npm --version)" = "11.21.0"\n';
    const mutate = (from, to, file = 'publish-npm.yml') => {
      const original = read(file);
      expect(original).toContain(from);
      return original.replace(from, to);
    };
    const failsWith = (mutated, pattern, file = 'publish-npm.yml') => {
      const errors = lintWorkflow(file, mutated);
      expect(errors.some((e) => pattern.test(e))).toBe(true);
    };

    test.each([
      ['npm config set', '          npm config set //registry.npmjs.org/:_authToken "$X"\n'],
      ['echo >> .npmrc', '          echo "//registry.npmjs.org/:_authToken=abc" >> .npmrc\n'],
      ['echo >> ~/.npmrc', '          printf "%s" "_authToken=abc" >> ~/.npmrc\n']
    ])('any _authToken write fails (%s)', (_label, line) => {
      const mutated = mutate('          set -euo pipefail\n          mkdir -p packs\n', `          set -euo pipefail\n${line}          mkdir -p packs\n`);
      failsWith(mutated, /_authToken written/);
    });

    test.each([
      ['staging', /in environment 'staging', not 'release'/],
      ['"${{ inputs.env }}"', /not 'release'/]
    ])('environment %s instead of release fails', (value, pattern) => {
      failsWith(mutate('    environment: release\n', `    environment: ${value}\n`), pattern);
    });

    test('environment given as a mapping must still be release', () => {
      failsWith(mutate('    environment: release\n', '    environment:\n      name: staging\n'), /in environment 'staging'/);
      expect(lintWorkflow('publish-npm.yml', mutate('    environment: release\n', '    environment:\n      name: release\n'))).toEqual([]);
    });

    test('the npm pin in a comment does not count', () => {
      const mutated = mutate(PIN, '      # npm install -g npm@11.21.0\n      - name: other\n        run: echo hi # npm install -g npm@11.21.0\n');
      failsWith(mutated, /needs its own step before the publish step/);
    });

    test('the npm pin inside a quoted string does not count', () => {
      failsWith(mutate(PIN, '      - name: Use npm with trusted publishing support\n        run: echo "npm install -g npm@11.21.0"\n'), /needs its own step before the publish step/);
    });

    test('the npm pin after the publish step does not count', () => {
      const mutated = mutate(PIN + CHECK, '').replace(
        '          publish npm-out/happy-platform-mcp\n',
        '          publish npm-out/happy-platform-mcp\n' + PIN.replace('      - name', '      - name').replace(/^/, '')
      );
      failsWith(mutated, /needs its own step before the publish step/);
    });

    test.each([
      ['|| true', '        run: npm install -g npm@11.21.0 || true\n'],
      ['|| :', '        run: npm install -g npm@11.21.0 || :\n'],
      ['continue-on-error', '        continue-on-error: true\n        run: npm install -g npm@11.21.0\n'],
      ['if', '        if: always()\n        run: npm install -g npm@11.21.0\n']
    ])('a soft-failing pin step fails (%s)', (_label, body) => {
      const mutated = mutate(PIN, '      - name: Use npm with trusted publishing support\n' + body);
      failsWith(mutated, /without `\|\| true`/);
    });

    test('the pin must be inside the publish job, as its own step', () => {
      const mutated = mutate(PIN, '').replace(
        '          set -euo pipefail\n          mkdir -p packs\n',
        '          set -euo pipefail\n          npm install -g npm@11.21.0\n          mkdir -p packs\n'
      );
      // Same step as the publish: not "before" it.
      failsWith(mutated, /needs its own step before the publish step/);
    });

    test('a step that checks npm --version must follow the pin', () => {
      failsWith(mutate(CHECK, ''), /runs `npm --version` and compares it with 11\.21\.0/);
      failsWith(mutate(CHECK, '      - name: Check npm is 11.21.0\n        run: test "$(npm --version)" = "11.21.0" || true\n'), /runs `npm --version`/);
      failsWith(mutate(CHECK, '      - name: Check\n        run: npm --version\n'), /runs `npm --version`/);
    });

    test.each([
      ['npx -y npm@11.21.0 publish ./x.tgz', 'publish'],
      ['npx --yes npm@latest dist-tag add pkg@1.0.0 latest', 'dist-tag'],
      ['npm exec --package=npm@11.21.0 -- npm publish', 'exec']
    ])('npx / npm exec publish site is detected (%s)', (command) => {
      const text = [
        'jobs:',
        '  a:',
        '    runs-on: ubuntu-latest',
        '    steps:',
        '      - run: ' + command,
        ''
      ].join('\n');
      const errors = lintWorkflow('x.yml', text);
      expect(errors.some((e) => /publishes to npm without `id-token: write`/.test(e))).toBe(true);
      expect(errors.some((e) => /without an `environment:`/.test(e))).toBe(true);
    });

    test.each([
      [11, 5, false],
      [11, 20, false],
      [11, 21, true],
      [11, 30, true],
      [12, 1, false],
      [12, 2, true],
      [13, 0, true],
      [10, 99, false]
    ])('npm %i.%i trusted-publishing version check is %s', (major, minor, ok) => {
      expect(npmVersionOk(major, minor)).toBe(ok);
    });

    test('a pin below 11.21.0 in a workflow fails (11.5.1, 11.20.0)', () => {
      for (const v of ['11.5.1', '11.20.0']) {
        const mutated = mutate(PIN, PIN.replace('11.21.0', v)).replace('"11.21.0"', `"${v}"`);
        failsWith(mutated, /with 11\.21\.0\+ \/ 12\.2\.0\+/);
      }
    });

    test('a single-shot read-back right after a dist-tag write fails; the polling loop passes', () => {
      const poll = read('promote.yml');
      expect(lintWorkflow('promote.yml', poll)).toEqual([]);
      const mutated = poll.replace(/          # Read-back:[\s\S]*?\n          done\n(?=\n  promote-image:)/, '          [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ]\n');
      expect(mutated).not.toBe(poll);
      failsWith(mutated, /without a retry/, 'promote.yml');
    });

    const READ_BACK = /          # Read-back:[\s\S]*?\n          done\n(?=\n  promote-image:)/;
    const promoteWith = (replacement) => {
      const poll = read('promote.yml');
      expect(poll).toMatch(READ_BACK);
      return poll.replace(READ_BACK, replacement);
    };
    const NEXT_STEP = (body) => `      - name: Read back\n        run: |\n${body}`;

    test.each([
      ['per-package loop, one view, no retry', '          for pkg in $NPM_PLATFORM_PACKAGES "$NPM_WRAPPER"; do\n            [ "$(npm view "$pkg" dist-tags.latest)" = "$VERSION" ] || exit 1\n          done\n'],
      ['per-package loop with a sleep but no retry', '          for pkg in $NPM_PLATFORM_PACKAGES "$NPM_WRAPPER"; do\n            [ "$(npm view "$pkg" dist-tags.latest)" = "$VERSION" ] || exit 1\n            sleep 2\n          done\n'],
      ['counted retry loop without a sleep', '          for try in $(seq 1 15); do\n            [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ] && break\n          done\n']
    ])('a read-back that is not a real retry fails (%s)', (_label, body) => {
      failsWith(promoteWith(body), /without a retry/, 'promote.yml');
    });

    test('a per-package loop with an inner counted retry that sleeps passes', () => {
      expect(lintWorkflow('promote.yml', read('promote.yml'))).toEqual([]);
      const until = '          until [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ]; do\n            sleep 2\n          done\n';
      expect(lintWorkflow('promote.yml', promoteWith(until))).toEqual([]);
    });

    test('a single-shot npm view in the step right after a write step fails', () => {
      const oneShot = promoteWith('').replace('\n  promote-image:', NEXT_STEP('          [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ]\n') + '\n  promote-image:');
      failsWith(oneShot, /without a retry/, 'promote.yml');
      const retried = promoteWith('').replace(
        '\n  promote-image:',
        NEXT_STEP('          for try in $(seq 1 15); do\n            [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ] && break\n            sleep 2\n          done\n') + '\n  promote-image:'
      );
      expect(lintWorkflow('promote.yml', retried)).toEqual([]);
    });

    test.each([
      ['npx -y npm@10 dist-tag add "$pkg@$VERSION" latest', /`npm@10` through npx\/npm exec, not the pinned npm 11\.21\.0/],
      ['npx --yes npm@latest dist-tag add "$pkg@$VERSION" latest', /`npm@latest`/],
      ['npm exec --package=npm@12.0.0 -- npm dist-tag add "$pkg@$VERSION" latest', /`npm@12\.0\.0`/],
      ['npx -y npm@11.20.0 dist-tag add "$pkg@$VERSION" latest', /`npm@11\.20\.0`/]
    ])('npx / npm exec with an npm other than the pinned one fails (%s)', (command, pattern) => {
      const original = read('promote.yml');
      const mutated = original.replace('npm dist-tag add "$pkg@$VERSION" latest', command);
      expect(mutated).not.toBe(original);
      failsWith(mutated, pattern, 'promote.yml');
    });

    test('npx / npm exec with exactly the pinned npm is allowed', () => {
      const original = read('promote.yml');
      const mutated = original.replace('npm dist-tag add "$pkg@$VERSION" latest', 'npx -y npm@11.21.0 dist-tag add "$pkg@$VERSION" latest');
      expect(lintWorkflow('promote.yml', mutated)).toEqual([]);
    });

    test('a one-line per-package read-back fails; a one-line real retry passes', () => {
      failsWith(
        promoteWith('          for pkg in $NPM_PLATFORM_PACKAGES "$NPM_WRAPPER"; do [ "$(npm view "$pkg" dist-tags.latest)" = "$VERSION" ] || exit 1; done\n'),
        /without a retry/,
        'promote.yml'
      );
      const oneLineRetry = '          for try in $(seq 1 15); do [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ] && break; sleep 2; done\n';
      expect(lintWorkflow('promote.yml', promoteWith(oneLineRetry))).toEqual([]);
    });

    test('a harmless one-line loop does not hide a later single-shot read', () => {
      const body =
        '          for x in a b; do echo "$x"; done\n          [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ]\n';
      failsWith(promoteWith(body), /without a retry/, 'promote.yml');
    });

    test.each([
      ['seq 1 1', '$(seq 1 1)'],
      ['seq 1', '$(seq 1)'],
      ['{1..1}', '{1..1}'],
      ['a literal single value', '1']
    ])('a retry loop with a single attempt fails (%s)', (_label, list) => {
      const body = `          for try in ${list}; do\n            [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ] && break\n            sleep 2\n          done\n`;
      failsWith(promoteWith(body), /without a retry/, 'promote.yml');
    });

    test.each([['$(seq 1 2)'], ['{1..3}'], ['1 2 3'], ['$(seq 1 "$TRIES")']])('a retry loop over %s passes', (list) => {
      const body = `          for try in ${list}; do\n            [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ] && break\n            sleep 2\n          done\n`;
      expect(lintWorkflow('promote.yml', promoteWith(body))).toEqual([]);
    });

    test('the write carries to every later step of the job, not only the next one', () => {
      const unrelated = NEXT_STEP('          echo unrelated\n') + NEXT_STEP('          [ "$(npm view "$NPM_WRAPPER" dist-tags.latest)" = "$VERSION" ]\n');
      failsWith(promoteWith('').replace('\n  promote-image:', unrelated + '\n  promote-image:'), /without a retry/, 'promote.yml');
    });

    test('npx / npm exec split over a backslash continuation is caught', () => {
      const original = read('promote.yml');
      const split = original.replace('npm dist-tag add "$pkg@$VERSION" latest', 'npx -y \\\n              npm@10 \\\n              dist-tag add "$pkg@$VERSION" latest');
      expect(split).not.toBe(original);
      failsWith(split, /`npm@10` through npx\/npm exec/, 'promote.yml');
      const splitExec = original.replace('npm dist-tag add "$pkg@$VERSION" latest', 'npm exec --package=npm@11.20.0 \\\n              -- npm dist-tag add "$pkg@$VERSION" latest');
      failsWith(splitExec, /`npm@11\.20\.0`/, 'promote.yml');
    });

    test('a publish split over a backslash continuation is still a publish site', () => {
      const text = ['jobs:', '  a:', '    runs-on: ubuntu-latest', '    steps:', '      - run: npx -y \\', '          npm@11.21.0 publish', ''].join('\n');
      const errors = lintWorkflow('x.yml', text);
      expect(errors.some((e) => /without `id-token: write`/.test(e))).toBe(true);
      expect(errors.some((e) => /without an `environment:`/.test(e))).toBe(true);
    });

    test('a read before the publish in the same step is fine', () => {
      expect(lintWorkflow('publish-npm.yml', read('publish-npm.yml'))).toEqual([]);
    });

    test('the main-module check follows symlinks', () => {
      const dir = mkdtempSync(join(tmpdir(), 'keyless-lint-'));
      try {
        const script = fileURLToPath(new URL('../scripts/release/lint-npm-keyless.mjs', import.meta.url));
        const link = join(dir, 'linked-lint.mjs');
        symlinkSync(script, link);
        expect(isMainModule(link, new URL(`file://${script}`).href)).toBe(true);
        expect(isMainModule(join(dir, 'missing.mjs'), new URL(`file://${script}`).href)).toBe(false);
        const run = spawnSync(process.execPath, [link, workflowsDirectory], { encoding: 'utf8' });
        expect(run.status).toBe(0);
        expect(run.stdout).toMatch(/npm keyless lint: .* ok/);
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    });
  });
});
