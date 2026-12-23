import { mkdtempSync, readFileSync, rmSync, symlinkSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, test } from '@jest/globals';
import { commandsOf, isMainModule, lintWorkflow, lintWorkflowsDir, npmVersionOk } from '../scripts/release/lint-npm-keyless.mjs';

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

// HAP-3514: the guard tokenizes shell instead of matching regular expressions, so quoted text cannot hide or fake a command.
describe('shell-aware tokenizer (HAP-3514)', () => {
  const PIN = '      - run: npm install -g npm@11.21.0\n';
  const CHECK = '      - run: test "$(npm --version)" = "11.21.0"\n';
  const step = (body) => `      - run: |\n${body.split('\n').map((l) => `          ${l}`).join('\n')}\n`;
  const workflow = (steps, { idToken = true, environment = 'release' } = {}) =>
    [
      'permissions:',
      idToken ? '  id-token: write' : '  contents: read',
      'jobs:',
      '  a:',
      '    runs-on: ubuntu-latest',
      ...(environment ? [`    environment: ${environment}`] : []),
      '    steps:',
      ...steps.map((s) => s.replace(/\n$/, '')),
      ''
    ].join('\n');
  const lint = (steps, options) => lintWorkflow('x.yml', workflow(steps, options));
  const WRITE = 'npm dist-tag add "$p@$V" latest';
  const messages = (errors) => errors.join('\n');

  test('a well-formed publish job passes (control)', () => {
    expect(lint([PIN, CHECK, step(WRITE)])).toEqual([]);
    expect(lint([PIN, CHECK, step('npm publish --access public')])).toEqual([]);
  });

  describe('quote-aware command positions', () => {
    const words = (body) => commandsOf(step(body)).map((c) => c.words.map((w) => w.text));

    test('separators inside quotes do not split; unquoted ones do', () => {
      expect(words('echo "a; b && c | d" \'e; f\'; echo g')).toEqual([['echo', 'a; b && c | d', 'e; f'], ['echo', 'g']]);
    });

    test('quotes, escapes and continuations assemble one word', () => {
      expect(words("n'p'm \\\n  \"dist\"\\-tag $'a\\x62'")).toEqual([['npm', 'dist-tag', 'ab']]);
    });

    test('substitutions, subshells and function bodies are recursed into', () => {
      expect(words('x=$(npm view a "$(echo b)"); (cd d && npm publish)\ndo_it() {\n  npm pack\n}')).toEqual([
        ['x=$(npm view a "$(echo b)")'], ['npm', 'view', 'a', '$(echo b)'], ['echo', 'b'], ['cd', 'd'], ['npm', 'publish'], ['{'], ['npm', 'pack'], ['}']
      ]);
    });

    test('a comment, and a word that only mentions a command, is not a command', () => {
      expect(words('# npm publish\necho npm#publish # npm publish')).toEqual([['echo', 'npm#publish']]);
    });
  });

  test('1. an echoed pin cannot fake the npm pin', () => {
    for (const fake of ['echo "skip; npm install -g npm@11.21.0"', "echo 'npm install -g npm@11.21.0'", 'printf "%s" "x && npm install -g npm@11.21.0"']) {
      expect(messages(lint([step(fake), CHECK, step(WRITE)]))).toMatch(/needs its own step before the publish step/);
    }
  });

  test('2. an echoed `npm --version 11.21.0` cannot fake the version check', () => {
    for (const fake of ['echo "npm --version 11.21.0"', 'echo npm --version; echo 11.21.0', 'npm --version', 'test 11.21.0 = 11.21.0', 'echo "$(npm --version) 11.21.0"']) {
      expect(messages(lint([PIN, step(fake), step(WRITE)]))).toMatch(/runs `npm --version` and compares it with 11\.21\.0/);
    }
    expect(lint([PIN, step('v="$(npm --version)"\n[[ "$v" == 11.21.0 ]]'), step(WRITE)])).toEqual([]);
    expect(lint([PIN, step('npm --version | grep -qx 11.21.0'), step(WRITE)])).toEqual([]);
  });

  test.each([
    ['--loglevel info', 'npm --loglevel info dist-tag add "$p@$V" latest'],
    ['--otp 123456', 'npm --otp 123456 dist-tag rm "$p" next'],
    ['-g --registry=https://r.example dist-tag remove', 'npm -g --registry=https://r.example dist-tag remove "$p" next'],
    ['--prefix dir publish', 'npm --prefix dir publish ./x.tgz'],
    ['an unknown option with a value', 'npm --frobnicate info dist-tag add "$p@$V" latest'],
    ['npm stage publish', 'npm --loglevel info stage publish ./x.tgz'],
    ['an abbreviated publish', 'npm pub ./x.tgz'],
    ['dist-tags', 'npm dist-tags add "$p@$V" latest'],
    ['an absolute path and a wrapper', 'env FOO=1 timeout 60 /usr/bin/npm -w pkg publish']
  ])('3. options before the subcommand do not hide a write (%s)', (_label, command) => {
    expect(messages(lint([PIN, CHECK, step(command)], { idToken: false }))).toMatch(/publishes to npm without `id-token: write`/);
    expect(messages(lint([PIN, CHECK, step(command)], { environment: null }))).toMatch(/without an `environment:`/);
    expect(lint([PIN, CHECK, step(command)])).toEqual([]);
  });

  test.each([
    ['N=npm; $N dist-tag add "$p@$V" latest', '$N'],
    ['N=npm\n${N} publish ./x.tgz', '${N}'],
    ['N=npm\n"$N" publish ./x.tgz', '$N'],
    ['$(command -v npm) publish ./x.tgz', '$(command -v npm)'],
    ['`echo npm` publish ./x.tgz', '`echo npm`'],
    ['command $N publish', '$N'],
    ['for t in a; do N$t=1; "${CMD}" publish; done', '${CMD}']
  ])('4. a command named by a variable expansion fails closed (%s)', (body, shown) => {
    const errors = lint([PIN, CHECK, step(body)]);
    expect(errors.some((e) => e.includes('named by a shell variable') && e.includes(`\`${shown}\``))).toBe(true);
  });

  test('4b. variables as arguments, assignments and PowerShell steps are fine', () => {
    expect(lint([PIN, CHECK, step(`out="$(npm view x@1 version)"; echo $N "\${M}" > "$F"\nN=npm\n${WRITE}`)])).toEqual([]);
    const pwsh = '      - shell: pwsh\n        run: |\n          $ErrorActionPreference = \'Stop\'\n          $x = 1\n';
    expect(lint([PIN, CHECK, pwsh, step(WRITE)])).toEqual([]);
  });

  test.each([
    ["npm 'dist-tag' add \"$p@$V\" latest"],
    ['npm "dist"-tag add "$p@$V" latest'],
    ['npm dist\\-tag add "$p@$V" latest'],
    ["npm 'publ'ish ./x.tgz"],
    ["n'p'm publish ./x.tgz"],
    ['npm \\\n  dist-tag \\\n  add "$p@$V" latest']
  ])('5. a quoted or escaped subcommand is still a write (%s)', (command) => {
    expect(messages(lint([PIN, CHECK, step(command)], { idToken: false }))).toMatch(/publishes to npm without `id-token: write`/);
    expect(lint([PIN, CHECK, step(command)])).toEqual([]);
  });

  describe('6. a read-back right after a write needs a real retry loop', () => {
    const RETRY = (view) => `for try in $(seq 1 15); do\n  [ "$(${view})" = "$V" ] && break\n  sleep 2\ndone`;
    test.each([['npm show'], ['npm info'], ['npm v'], ['npm vi'], ['npm view'], ['npm --loglevel warn show'], ['npm dist-tag ls']])('%s', (read) => {
      const view = `${read} "$p" dist-tags.latest`;
      for (const oneShot of [`[ "$(${view})" = "$V" ]`, `seen="$(${view})"`, view]) {
        expect(messages(lint([PIN, CHECK, step(WRITE), step(oneShot)]))).toMatch(/without a retry/);
        expect(messages(lint([PIN, CHECK, step(`${WRITE}\n${oneShot}`)]))).toMatch(/without a retry/);
      }
      expect(lint([PIN, CHECK, step(WRITE), step(RETRY(view))])).toEqual([]);
      expect(lint([PIN, CHECK, step(`${WRITE}\n${RETRY(view)}`)])).toEqual([]);
    });

    test('a read before the write, or in a non-npm command, is fine', () => {
      expect(lint([PIN, CHECK, step(`npm show "$p" version\n${WRITE}\necho "npm show $p"`)])).toEqual([]);
    });
  });

  test.each([
    ['printf with adjacent quotes', "printf '//registry.npmjs.org/:_auth''Token=%s\\n' \"$T\" >> ~/.npmrc"],
    ['double quotes split the word', 'echo "//registry.npmjs.org/:_a""uthToken=$T" | tee -a .npmrc'.replace('_a""uth', '_au""th')],
    ['an escape in the word', 'echo "//r/:_au\\th" > "$HOME/.npmrc"'.replace('\\th', 'th')],
    ['a heredoc body', 'cat > .npmrc <<EOF\n_auth=$T\nEOF'],
    ['npm config set with a split key', 'npm config set "//r/:_au"\'thToken\' "$T"'],
    ['npm set', 'npm set _auth="$T"'],
    ['sed -i', 'sed -i "s/^/_auth=x/" .npmrc'],
    ['an ANSI-C quoted key', "echo $'_a\\x75th=x' >> .npmrc"]
  ])('7. an `_auth` write assembled from quoted pieces fails (%s)', (_label, command) => {
    const errors = lint([PIN, CHECK, step(command), step(WRITE)]);
    expect(messages(errors)).toMatch(/writes an npm credential/);
  });

  test('7b. other .npmrc and npm config uses are fine', () => {
    for (const ok of ['echo "registry=https://registry.npmjs.org/" >> .npmrc', 'npm config set registry https://registry.npmjs.org/', 'npm config get _auth', 'grep -q _auth .npmrc || true', 'echo _auth > notes.txt']) {
      expect(lint([PIN, CHECK, step(ok), step(WRITE)])).toEqual([]);
    }
  });

  describe('8. quoted separators inside a retry loop', () => {
    const loop = (inner) => `for try in $(seq 1 15); do\n  [ "$(npm view "$p" dist-tags.latest)" = "$V" ] && break\n${inner}\ndone`;
    test.each([
      ['echo "waiting; sleep 2"'],
      ["echo 'retry; sleep 2'; true"],
      ['echo "sleep"']
    ])('a quoted `sleep` is not a sleep (%s)', (inner) => {
      expect(messages(lint([PIN, CHECK, step(WRITE), step(loop(inner))]))).toMatch(/without a retry/);
    });

    test.each([['echo "waiting; done"'], ["echo 'try; do; done' >&2"], ['echo "retry; sleep 2 && done"']])('a quoted `done` does not end the loop early (%s)', (note) => {
      expect(lint([PIN, CHECK, step(WRITE), step(loop(`  ${note}\n  sleep 2`))])).toEqual([]);
    });

    test('a quoted `;` in a loop header does not end the header', () => {
      const until = 'until [ "$(npm view "$p" dist-tags.latest)" = "$V; do" ]; do\n  sleep 2\ndone';
      expect(lint([PIN, CHECK, step(WRITE), step(until)])).toEqual([]);
      const counted = 'for try in "1; do" 2 3; do\n  [ "$(npm view "$p" dist-tags.latest)" = "$V" ] && break\n  sleep 2\ndone';
      expect(messages(lint([PIN, CHECK, step(WRITE), step(counted)]))).toMatch(/without a retry/);
    });
  });

  describe('9. scripts passed as strings or heredocs are still scanned', () => {
    test.each([
      ['bash -c "npm publish"'],
      ["sh -c 'npm dist-tag add \"$p@$V\" latest'"],
      ['bash -ec "set -e; npm publish"'],
      ['bash -o pipefail -c "npm publish"'],
      ['/bin/bash -lc "npm publish"'],
      ['eval "npm publish"'],
      ["eval 'np''m' publish"],
      ['eval npm dist-tag add "$p@$V" latest'],
      ['bash <<EOF\nnpm publish\nEOF'],
      ["bash <<'EOF'\nnpm dist-tag add \"$p@$V\" latest\nEOF"],
      ['sh <<-EOF\n\tnpm publish\n\tEOF'],
      ['bash -s <<EOF\nnpm publish\nEOF'],
      ['bash <<< "npm publish"'],
      ['echo "npm publish" | bash'],
      ["cat <<EOF | sh\nnpm publish\nEOF"],
      ['x=$(npm publish)'],
      ['x=`npm publish`'],
      ['( npm publish )'],
      ['{ npm publish; }'],
      ['if true; then npm publish; fi'],
      ['xargs -n1 npm publish'],
      ['sudo -E npm publish'],
      ['echo ok && bash -c \'bash -c "npm publish"\'']
    ])('%s', (body) => {
      expect(messages(lint([PIN, CHECK, step(body)], { idToken: false }))).toMatch(/publishes to npm without `id-token: write`/);
      expect(lint([PIN, CHECK, step(body)])).toEqual([]);
    });

    test('text that only mentions a publish is not a publish', () => {
      for (const text of ['echo "npm publish"', "echo 'npm dist-tag add x latest'", 'cat <<EOF\nnpm publish\nEOF', '# npm publish', 'grep -r "npm publish" docs', 'bash script.sh', 'bash -c "echo npm publish"']) {
        expect(lint([step(text)], { idToken: false, environment: null })).toEqual([]);
      }
    });
  });
  // HAP-3514 review follow-ups: scripts run through other launchers, and the gaps the first tokenizer left open.
  describe('10. scripts run through other launchers', () => {
    const publishes = (body) => {
      expect(messages(lint([PIN, CHECK, step(body)], { idToken: false }))).toMatch(/publishes to npm without `id-token: write`/);
      expect(lint([PIN, CHECK, step(body)])).toEqual([]);
    };
    test.each([
      ['npx -y -c "npm publish"'],
      ["npm exec -c 'npm dist-tag add x latest'"],
      ['npm x --call="npm publish"'],
      ['npx --yes -c "bash -c \'npm publish\'"'],
      ['npm exec --package=npm@11.21.0 -c "npm publish"']
    ])('npx / npm exec -c string: %s', publishes);

    test('npm exec --package=npm@X with another npm than the pin fails, with or without -c', () => {
      for (const body of ['npm exec --package=npm@10.9.0 -c "npm publish"', 'npx --package=npm@10.9.0 -c "npm dist-tag add x latest"', 'npm exec --package=npm@10.9.0 -- npm publish', 'npx -p npm@latest -c "npm publish"']) {
        expect(messages(lint([PIN, CHECK, step(body)]))).toMatch(/through npx\/npm exec, not the pinned npm 11\.21\.0/);
      }
      expect(lint([PIN, CHECK, step('npm exec --package=npm@11.21.0 -- npm publish')])).toEqual([]);
    });

    test.each([
      ['find . -name package.json -exec npm publish \\;'],
      ['find . -execdir npm dist-tag add x latest +'],
      ["find . -exec bash -c 'npm publish' \\;"],
      ['find . -type d -ok npm publish {} \\;']
    ])('find -exec: %s', publishes);

    test('find -exec of a harmless command is fine', () => {
      for (const text of ['find . -exec echo npm publish \\;', 'find . -name x -exec ls {} \\; -exec npm pack {} +', 'find . -name "npm publish"']) {
        expect(lint([step(text)], { idToken: false, environment: null })).toEqual([]);
      }
    });

    test.each([
      ["source <(echo 'npm publish')"],
      ["bash <(echo 'npm dist-tag add x latest')"],
      ['. <(printf "npm publish\\n")'],
      ["bash < <(echo 'npm publish')"],
      ["source /dev/stdin < <(echo 'npm publish')"]
    ])('process substitution fed to a shell: %s', publishes);

    test('a sourced process substitution that prints no publish is fine', () => {
      expect(lint([step("source <(echo 'echo hi')")], { idToken: false, environment: null })).toEqual([]);
    });

    test.each([
      ['node -e "require(\'child_process\').execSync(\'npm publish\')"'],
      ['node --eval "execFileSync(\'npm\', [\'dist-tag\', \'add\', \'x\', \'latest\'])"'],
      ["node -p \"spawnSync('npm', ['publish']).status\""],
      ['node --eval="execSync(`npm publish`)"']
    ])('node -e code: %s', publishes);

    test('node -e code counts only writes: a read-back string is not a read', () => {
      const read = `node -e "console.log(require('child_process').execSync('npm view x version').toString())"`;
      expect(lint([PIN, CHECK, step(WRITE), step(read)])).toEqual([]);
      expect(lint([step('node -e "console.log(1)"')], { idToken: false, environment: null })).toEqual([]);
    });
  });

  describe('11. a pin that installs nothing does not count', () => {
    test.each([['--dry-run'], ['--help'], ['-h'], ['--dry-run=true']])('npm install -g npm@11.21.0 %s', (flag) => {
      const noop = `      - run: npm install -g npm@11.21.0 ${flag}\n`;
      expect(messages(lint([noop, CHECK, step(WRITE)]))).toMatch(/needs its own step before the publish step/);
      expect(lint([noop, PIN, CHECK, step(WRITE)])).toEqual([]);
    });
    test('--dry-run=false still installs', () => {
      expect(lint(['      - run: npm install -g npm@11.21.0 --dry-run=false\n', CHECK, step(WRITE)])).toEqual([]);
    });
  });

  describe('12. only bash and sh steps are checked for variable commands', () => {
    const shellStep = (shell, body) => `      - shell: ${shell}\n        run: |\n${body.split('\n').map((l) => `          ${l}`).join('\n')}\n`;
    test.each([['bash'], ['sh'], ['bash -e {0}'], ['"bash"']])('shell: %s', (shell) => {
      expect(messages(lint([shellStep(shell, 'N=npm\n$N dist-tag add "$p@$V" latest')]))).toMatch(/command named by a shell variable/);
    });
    test('pwsh and python steps hold other languages', () => {
      expect(lint([shellStep('pwsh', "$ErrorActionPreference = 'Stop'\n$x = 1")])).toEqual([]);
    });
  });

  describe('13. aliases and functions that wrap npm', () => {
    const publishes = (body) => {
      expect(messages(lint([PIN, CHECK, step(body)], { idToken: false }))).toMatch(/publishes to npm without `id-token: write`/);
      expect(lint([PIN, CHECK, step(body)])).toEqual([]);
    };
    test.each([
      ['alias n=npm\nn dist-tag add "$p@$V" latest'],
      ["alias pub='npm publish'\npub"],
      ["alias n='npm --loglevel info'\nn publish"],
      ['f() { npm "$@"; }\nf publish'],
      ['f() {\n  npm "$@"\n}\nf dist-tag add x latest'],
      ['function f { npm "$@"; }\nf publish'],
      ['function f() { npm "$1" "$2"; }\nf dist-tag add'],
      ['f() ( npm "$@" )\nf publish'],
      ['f() { g "$@"; }\ng() { npm "$@"; }\nf publish']
    ])('%s', publishes);

    test('a function that runs its first argument is a variable command', () => {
      expect(messages(lint([step('f() { "$1" publish; }\nf npm')]))).toMatch(/command named by a shell variable/);
    });

    test('wrappers that run no write are fine', () => {
      for (const text of ["alias ll='ls -l'\nll", 'f() { npm pack "$@"; }\nf --silent', 'f() { f "$@"; }\nf x', 'f() { echo "$@"; }\nf npm publish']) {
        expect(lint([step(text)], { idToken: false, environment: null })).toEqual([]);
      }
    });
  });

  describe('14. other npm clients and publish actions', () => {
    test.each([['bun publish'], ['pnpm publish --no-git-checks'], ['yarn npm publish'], ['yarn publish'], ['yarn npm tag add x@1 latest'], ['bun publish --access public']])('%s is a write', (body) => {
      expect(messages(lint([PIN, CHECK, step(body)], { idToken: false }))).toMatch(/publishes to npm without `id-token: write`/);
      expect(lint([PIN, CHECK, step(body)])).toEqual([]);
      expect(messages(lint([PIN, CHECK, step(body), step('npm view "$p" dist-tags.latest')]))).toMatch(/without a retry/);
    });
    test('reads and installs through those clients are not writes', () => {
      for (const text of ['bun install', 'pnpm install --frozen-lockfile', 'yarn install', 'yarn npm info x']) {
        expect(lint([step(text)], { idToken: false, environment: null })).toEqual([]);
      }
    });
    test.each([['JS-DevTools/npm-publish@v3'], ['mikeal/merge-release@master'], ['cycjimmy/semantic-release-action@v4'], ['changesets/action@v1']])('uses: %s fails', (action) => {
      const text = workflow(['      - name: Publish\n        uses: ' + action + '\n']);
      expect(messages(lintWorkflow('x.yml', text))).toMatch(/publishes to npm with its own npm/);
    });
    test('other actions are fine', () => {
      expect(lint(['      - uses: actions/setup-node@v4\n', '      - uses: actions/checkout@v4\n'])).toEqual([]);
    });
  });

  describe('15. the version check compares the output of npm --version', () => {
    const failsCheck = (check) => expect(messages(lint([PIN, step(check), step(WRITE)]))).toMatch(/needs a step after the npm pin and before publishing/);
    const passesCheck = (check) => expect(lint([PIN, step(check), step(WRITE)])).toEqual([]);
    test.each([
      ['npm --version; test 11.21.0 = 11.21.0'],
      ['npm --version\ntest 11.21.0 = 11.21.0'],
      ['echo "$(npm --version)"\n[ x = 11.21.0 ]'],
      ['v=$(npm --version)\ntest 11.21.0 = 11.21.0'],
      ['npm --version >/dev/null\ngrep -q 11.21.0 notes.txt'],
      ['npm --version | cat\ntest 11.21.0 = 11.21.0']
    ])('%s fails', failsCheck);
    test.each([
      ['[ "$(npm --version)" = "11.21.0" ]'],
      ['test "$(npm -v)" = 11.21.0'],
      ['v=$(npm --version)\ntest "$v" = 11.21.0'],
      ['v="$(npm --version)"\n[[ "${v}" == 11.21.0 ]]'],
      ['export v="$(npm --version)"\n[ "$v" = 11.21.0 ]'],
      ['npm --version | grep -qx 11.21.0'],
      ['npm -v > v.txt\ngrep -qx 11.21.0 v.txt'],
      ['grep -qx 11.21.0 <<<"$(npm --version)"']
    ])('%s passes', passesCheck);
  });
  describe('16. review follow-ups: shells, argv form, function layouts, alias chains', () => {
    const publishes = (body) => {
      expect(messages(lint([PIN, CHECK, step(body)], { idToken: false }))).toMatch(/publishes to npm without `id-token: write`/);
      expect(lint([PIN, CHECK, step(body)])).toEqual([]);
    };
    const shellStep = (shell, body) => `      - shell: ${shell}\n        run: |\n${body.split('\n').map((l) => `          ${l}`).join('\n')}\n`;

    test.each([['zsh'], ['ksh'], ['dash'], ['ash'], ['/bin/bash'], ['bash --noprofile --norc -eo pipefail {0}'], ['sh -e {0}']])('shell: %s is checked for variable commands', (shell) => {
      expect(messages(lint([shellStep(shell, 'N=npm\n$N dist-tag add "$p@$V" latest')]))).toMatch(/command named by a shell variable/);
    });
    test.each([['pwsh'], ['python'], ['cmd']])('shell: %s is not', (shell) => {
      expect(lint([shellStep(shell, '$N = 1\n$N x')])).toEqual([]);
    });

    test.each([
      ["node -e \"const { execFileSync } = require('child_process'); execFileSync('npm', ['publish'])\""],
      ["node -e \"require('child_process').spawnSync('npm', ['dist-tag', 'add', 'x', 'latest'], { stdio: 'inherit' })\""],
      ["node --eval \"require('node:child_process').execFileSync('/usr/bin/npm', ['publish', '--access', 'public'])\""],
      ["node -e \"require('child_process').execFileSync('pnpm', ['publish'])\""]
    ])('argv-form child process in node -e: %s', publishes);

    test('node -e literals before the npm literal and unrelated ones after do not hide or invent a write', () => {
      expect(lint([step("node -e \"require('child_process').execFileSync('npm', ['pack'])\"")], { idToken: false, environment: null })).toEqual([]);
      expect(lint([step("node -e \"require('fs').writeFileSync('notes.txt', 'publish')\"")], { idToken: false, environment: null })).toEqual([]);
    });

    test.each([
      ['f()\n{\n  npm "$@"\n}\nf publish'],
      ['function f\n{\n  npm "$@"\n}\nf dist-tag add x latest'],
      ['function f()\n{\n  npm "$1"\n}\nf publish'],
      ['f() { npm "${@}"; }\nf publish'],
      ['f() { npm "${*}"; }\nf publish'],
      ['f() { npm "${@:1}"; }\nf publish'],
      ['f() { npm "${@:2}"; }\nf ignored publish'],
      ['f() { npm ${1} "${2}"; }\nf dist-tag add'],
      ['f() { npm "${1:-publish}"; }\nf'],
      ['f() { npm "${1:-pack}"; }\nf publish']
    ])('function layouts and argument forms: %s', publishes);

    test('argument forms that do not reach npm as a write are fine', () => {
      for (const text of ['f()\n{\n  npm pack "$@"\n}\nf --silent', 'f() { npm pack "${@:2}"; }\nf x --silent', 'f() { npm "${1:-pack}"; }\nf', 'f() { npm "${@:1:1}"; }\nf pack publish']) {
        expect(lint([step(text)], { idToken: false, environment: null })).toEqual([]);
      }
    });

    test.each([
      ['alias a=b\nalias b=n\nalias n=npm\na publish'],
      ["alias a=b\nalias b='npm --loglevel info'\na dist-tag add x latest"],
      ["alias npm='npm --loglevel info'\nnpm publish"],
      ['alias n=npm\nalias a=n\nalias b=a\nb publish']
    ])('alias chains resolve to a fixed point: %s', publishes);

    test('an alias cycle ends and runs nothing', () => {
      expect(lint([step('alias a=b\nalias b=a\na publish\nb x')], { idToken: false, environment: null })).toEqual([]);
    });
  });
  describe('17. Windows suffixes and env-launched shells', () => {
    const shellStep = (shell, body) => `      - shell: ${shell}\n        run: |\n${body.split('\n').map((l) => `          ${l}`).join('\n')}\n`;
    test.each([
      ['npm.cmd publish'],
      ['npm.exe dist-tag add "$p@$V" latest'],
      ['C:/tools/npm.CMD publish'],
      ['C:/node/NPM.CMD dist-tag add "$p@$V" latest'],
      ['Npm.Exe publish'],
      ["node -e \"require('child_process').execFileSync('npm.cmd', ['publish'])\""]
    ])('%s is an npm write', (body) => {
      expect(messages(lint([PIN, CHECK, step(body)], { idToken: false }))).toMatch(/publishes to npm without `id-token: write`/);
      expect(lint([PIN, CHECK, step(body)])).toEqual([]);
    });
    test.each([['env zsh {0}'], ['env -S zsh -e {0}'], ['env -i FOO=1 bash {0}'], ['"env -S bash -e"'], ['/usr/bin/env sh {0}']])('shell: %s is a Bourne shell', (shell) => {
      expect(messages(lint([shellStep(shell, 'N=npm\n$N dist-tag add "$p@$V" latest')]))).toMatch(/command named by a shell variable/);
    });
    test.each([['env -u VAR zsh {0}'], ['env --unset VAR bash {0}'], ['env -C /tmp sh {0}'], ['env --chdir /tmp dash {0}'], ['env --unset=VAR zsh {0}']])('shell: %s skips the value of the option', (shell) => {
      expect(messages(lint([shellStep(shell, 'N=npm\n$N dist-tag add "$p@$V" latest')]))).toMatch(/command named by a shell variable/);
    });
    test('an env option value is not taken for the shell, and the real shell can still be PowerShell', () => {
      expect(lint([shellStep('env -u VAR pwsh {0}', '$N = 1\n$N x')])).toEqual([]);
    });
    test.each([['env pwsh {0}'], ['env -S python {0}'], ['env']])('shell: %s is not', (shell) => {
      expect(lint([shellStep(shell, '$N = 1\n$N x')])).toEqual([]);
    });
  });
});
