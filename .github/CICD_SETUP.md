# CI/CD Setup Guide

This project uses GitHub Actions for automated publishing to npm and Docker Hub.

## Required Secrets

Configure the following secrets in your GitHub repository settings:

### npm Publishing

There is no npm token. Every npm publish and dist-tag move in CI authenticates with npm Trusted Publishing (OIDC): the job needs `id-token: write`, runs in the `release` environment, and first installs and checks npm 11.21.0 (its own steps; trusted publishing needs 11.5.1+, dist-tag over OIDC needs 11.21.0+). `scripts/release/lint-npm-keyless.mjs` (run by `release-lint.yml` and `tests/npm-keyless-lint.test.js`) fails CI if a workflow references `NPM_TOKEN`, sets `NODE_AUTH_TOKEN` from an expression, writes any `_authToken`, has a publish/dist-tag job without OIDC, `environment: release`, or the pinned-and-verified npm steps before the publish step, runs `npx`/`npm exec` with an npm other than the pin, or reads the registry after a write (anywhere later in the job) without a counted, sleeping retry loop of more than one attempt. The guard tokenizes each `run:` script like a shell (quotes, escapes, continuations, separators only outside quotes, `$( )` and `( )` recursed into, heredocs and `bash -c` / `eval` strings re-parsed) and applies its rules to real commands, so quoted text cannot hide or fake a pin, version check, sleep or publish; it resolves npm's subcommand past options and quoting (`npm --loglevel info dist-tag add`, `npm 'dist-tag' add`), treats `npm view|show|info|v` as registry reads, fails a command named by a shell variable (`$N dist-tag add`), and fails any `.npmrc` write or `npm config set` whose assembled text contains `_auth`.

Known limits of the guard (it reads workflow text, it does not run anything):

- It cannot see inside repo scripts (`bash script.sh`, `node script.mjs`, `npm run publish`, `curl ... | bash`); keep every publish and dist-tag command written out in the workflow.
- Every step's `run:` text is read as shell. The variable-command rule applies only to Bourne shells. PowerShell and Python syntax isn't understood, so commands or `.npmrc` writes inside their calls and strings are missed.
- Workflow files must keep the indentation the repo uses (jobs 2 spaces under `jobs:`, job keys 4, steps 6); a job written with another indent (for example 4-space job names) is not recognised as a job.
- Credentials written indirectly (a path held in a variable, a file assembled at run time, `NODE_AUTH_TOKEN` taken from a file) are not tracked; only an `_auth` that appears in the text written to `.npmrc` or passed to `npm config set` is.
- An alias chain is followed at most 16 aliases deep; a longer chain, or one that loops, is not resolved to the end.
- A registry read-back hidden in a shell function body is only seen where the body stands, not at each call.
- `uses:` is read only in the plain `uses: owner/action@ref` form: a flow-map (`- {uses: ...}`) or quoted key is not seen, local actions (`./.github/actions/x`) are not opened, and only the listed marketplace publish actions fail.
- Other tools that publish (`npx semantic-release`, `npx changeset publish`, `lerna publish`) are not recognised as npm writes.
- The version check needs the pinned version text next to a real `npm --version` output; it does not prove the comparison can fail the step, and `sort -V`/`>=` style comparisons are not evaluated.
- `node -e` code is read through its string literals, so strings built at run time (`'np' + 'm'`, `String.fromCharCode`) are not seen; Python and other runtimes are not read at all.

npm checks the **top-level (calling) workflow file**, not a reusable workflow, and trusted-publisher entries are **per package** (up to 10 each). Six packages are touched: `happy-platform-mcp` and `@happy-technologies/happy-platform-mcp-{darwin-arm64,darwin-x64,linux-x64-gnu,linux-arm64-gnu,win32-x64}`. Entries (Organization `Happy-Technologies-LLC`, Repository `happy-platform-mcp`):

| Package | Workflow file | Environment | Tick |
| --- | --- | --- | --- |
| `happy-platform-mcp` | `publish.yml` (6.x line; the old entry was deleted 2026-12-12, create it fresh before the 6.2.1 publish) | `release` | **npm publish** |
| each of the 6 packages | `release.yml` (calls `publish-npm.yml`) | `release` | **npm publish** |
| each of the 6 packages | `promote.yml` | `release` | **Allow npm dist-tag** (not publish) |

That is 13 new entries (12 plus `publish.yml`). The old `publish.yml` entry on `happy-platform-mcp` had no environment, so a branch run that dropped `environment:` could have published without the `release` approval; it was **already deleted on 2026-12-12**. Create it fresh (environment `release`, tick **npm publish**) before the 6.2.1 publish; until then `publish.yml` fails at npm (fail-closed). The temporary probe entry from run 48979396048 was also deleted on 2026-12-12 (operator verified "Trusted Publisher connection successfully deleted"). New entries default to stage-publish only, so tick the allowed action explicitly on every one: **npm publish** on each `release.yml` and `publish.yml` entry, **Allow npm dist-tag** (not publish) on each `promote.yml` entry. Check all 6 packages on the first keyless release and the first promotion.

#### Rollout runbook (when to create the entries)

A new entry that has not completed a first successful use within **2 days** expires and must be deleted and recreated, so the entries are NOT created when this change merges:

1. **Just before pushing the release tag:** create the 6 `release.yml` entries (environment `release`, tick **npm publish** only). The release's publish validates each one.
2. **Just before the first promotion:** create the 6 `promote.yml` entries (environment `release`, tick only **Allow npm dist-tag**). The first promote's `npm dist-tag add` validates each entry; later promotions need no new entries. The 2-day limit applies only until that first use, so if a `promote.yml` entry expired before the promote ran, delete and recreate it.
3. Before the 6.2.1 publish: create the `publish.yml` entry on `happy-platform-mcp` fresh (environment `release`, tick **npm publish**). The old entry is already deleted (2026-12-12), so until it exists `publish.yml` fails at npm (fail-closed).
4. Check all 6 packages after the first release and after the first promotion.

What 7.3.1 showed:

- A missing `release.yml` trusted publisher entry appears as `E404` on the `PUT` of the first platform package, and nothing is published.
- When you tick **npm publish**, npm adds the **npm stage publish** permission itself.

Evidence that a dist-tag-only entry validates without a publish: live test 2026-12-12, run [48979396048](https://github.com/Happy-Technologies-LLC/happy-platform-mcp/actions/runs/48979396048) on a temporary `promote.yml` branch against `@happy-technologies/happy-platform-mcp-win32-x64`. With an entry limited to `promote.yml`, dist-tag only, no environment, `npm dist-tag add ... oidc-probe` over OIDC succeeded and `dist-tag rm` succeeded; the entry went from "Pending validation" to Valid after the dist-tag. When checking a tag after `npm dist-tag rm`, retry: `npm view` can show the removed tag for about a second (CDN cache).

### Docker Hub Publishing
1. **DOCKERHUB_USERNAME**
   - Your Docker Hub username
   - Add to GitHub Secrets

2. **DOCKERHUB_TOKEN**
   - Go to https://hub.docker.com/settings/security
   - Create a new access token with "Read, Write, Delete" permissions
   - Copy the token and add it to GitHub Secrets as `DOCKERHUB_TOKEN`

### Homebrew Publishing

`release.yml` (job `publish-homebrew-formula`) pushes the formula to `Happy-Technologies-LLC/homebrew-tap` with a short-lived token that each run mints from a GitHub App. No personal access token is stored.

- **App:** `happytech-homebrew-tap`, installed on `homebrew-tap` only, repository permission **Contents: read and write**, no webhook.
- **Variable:** `HOMEBREW_APP_CLIENT_ID` (the app's Client ID), in the `release` environment.
- **Secret:** `HOMEBREW_APP_PRIVATE_KEY` (the whole `.pem` file), in the `release` environment.

To rotate the private key:

1. In the organization settings, open Developer settings → GitHub Apps → `happytech-homebrew-tap` → **Private keys** and generate a new key. A `.pem` file downloads.
2. Store it and delete the download: `gh secret set HOMEBREW_APP_PRIVATE_KEY --env release < key.pem && rm key.pem`
3. Delete the old key on the same app page once a `publish-homebrew-formula` run has succeeded with the new one. If the old key may have leaked, delete it right away.

## Workflows

### 1. Publish Workflow (`publish.yml`)

This workflow and the Security Patch Workflow release the 6.x line. 6.x is supported only until 7.x is npm `latest` ([SECURITY.md](../SECURITY.md#supported-versions)); after that it gets no more fixes. The 6.x rules below about not moving `latest` are safeguards, not a promise of further 6.x releases.

**Triggers:**
- Push to `main` branch when:
  - `package.json` changes
  - Files in `src/` change
  - `Dockerfile` changes
- Manual dispatch via GitHub Actions UI

**Behavior:**
- Only publishes when `package.json` version number changes
- Runs tests before publishing
- Performs security audit
- Publishes to npm through Trusted Publishing
- Publishes to Docker Hub (multi-platform: amd64, arm64)
- Creates GitHub Release with tag
- Updates Docker Hub repository description

**Version Strategy:**
- Automatically detects version from `package.json`
- Always pushes the immutable tag `X.Y.Z` (and `mcp-servicenow-nodejs:X.Y.Z`)
- Moves `X.Y`, `X` and `latest` only while this release owns npm `latest` (see below); nothing adds `latest` implicitly (`flavor: latest=false`)
- Only publishes if version number increased

**Moving Docker tags wait for npm:**
`npm publish` returns before the registry serves the release ("may take a few minutes"), so `publish-docker` polls `dist-tags.latest` (and requires `versions` to list the release) every 20 s for up to 15 min (`scripts/release/npm-promotion.mjs wait`):
- `latest` equals this version: promote `X.Y`, `X`, `latest` (and `mcp-servicenow-nodejs:latest`).
- `latest` is another major (7.x) or a newer 6.x: stop waiting, push only the immutable tag (notice, job green). A 6.x patch never takes Docker `latest` from 7.x.
- Timeout: the immutable tags are still pushed, then the job **fails** with an `::error::` so a missed promotion is visible. Recover as below.

**Promote-only recovery (`promote_only`):**
Use when `publish-docker` failed on the promotion timeout, or moving tags were otherwise missed. It builds and publishes nothing.

1. Wait until npm shows the release as latest: `npm view happy-platform-mcp dist-tags.latest` equals `package.json`'s version on `main` (a 6.x).
2. Dispatch on `main`: `gh workflow run publish.yml -f promote_only=true` (Actions UI: Run workflow, tick `promote_only`), and approve the `release` environment.
3. `check-version` emits `should-publish=false`; `test`, `publish-npm`, `create-release` and `publish-docker` are skipped. The `promote-docker` job:
   - fails unless npm `latest` equals `package.json`'s version with major 6;
   - resolves the existing `:X.Y.Z` index digest of `happy-platform-mcp` and `mcp-servicenow-nodejs`, failing if either tag is missing or lacks `linux/amd64` and `linux/arm64`;
   - runs `docker buildx imagetools create` to point `X.Y`, `X`, `latest` (new image) and `latest` (old image) at those exact digests, then re-reads every tag and fails on a mismatch.
4. Check: `docker buildx imagetools inspect docker.io/<user>/happy-platform-mcp:X.Y --format '{{.Manifest.Digest}}'` equals the `:X.Y.Z` digest.

`promote-docker` re-checks npm `latest` right before it moves any tag, and shares the `promote` concurrency group with `promote.yml` (the 7.x retag), so the two never move `happy-platform-mcp:latest` at the same time.

A plain dispatch (without `promote_only`) keeps the full publish behavior.

### 2. Security Patch Workflow (`security-patch.yml`)

**Triggers:**
- Push to `main` branch when `package-lock.json` changes
- Merged PRs with "security" in the title

**Behavior:**
- Checks for vulnerabilities using `npm audit`
- Automatically applies `npm audit fix` if vulnerabilities found
- Bumps patch version
- Runs tests to ensure nothing breaks
- Creates a pull request for review

## Publishing a New Version

### Automated (Recommended for patches)

For security patches, the system auto-detects and can auto-patch:

1. Vulnerabilities are detected
2. Security workflow creates a PR with fixes
3. Review and merge the PR
4. Version is auto-bumped
5. Publish workflow triggers on merge to main

### Manual Version Bump

1. Update the version in `package.json`:
   ```bash
   npm version patch  # 2.1.5 -> 2.1.6
   npm version minor  # 2.1.5 -> 2.2.0
   npm version major  # 2.1.5 -> 3.0.0
   ```

2. Commit and push to `main`:
   ```bash
   git add package.json package-lock.json
   git commit -m "chore: bump version to X.Y.Z"
   git push origin main
   ```

3. GitHub Actions automatically:
   - Runs tests
   - Publishes to npm
   - Builds and pushes Docker images
   - Creates GitHub release

## Docker Image Tags

The Docker image is published with multiple tags:

- `latest` - Newest 6.x release, once npm `latest` is that release (never moved by a patch after a 7.x takes npm `latest`)
- `2.1.5` - Full semantic version
- `2.1` - Minor version (gets updated on patches)
- `2` - Major version (gets updated on minor/patch)

Example usage:
```bash
# Always get the latest
docker pull USERNAME/mcp-servicenow-nodejs:latest

# Pin to specific version
docker pull USERNAME/mcp-servicenow-nodejs:2.1.5

# Pin to minor version (receives patches)
docker pull USERNAME/mcp-servicenow-nodejs:2.1
```

## Setting Up Secrets

### Via GitHub UI
1. Go to repository Settings → Secrets and variables → Actions
2. Click "New repository secret"
3. Add each secret from the list above

### Via GitHub CLI
```bash
# Set Docker Hub credentials
gh secret set DOCKERHUB_USERNAME
gh secret set DOCKERHUB_TOKEN
```

## Workflow Status

Check workflow status:
```bash
# List recent workflow runs
gh run list

# View specific run
gh run view RUN_ID

# Watch a running workflow
gh run watch
```

## Troubleshooting

### npm Publish Fails
- Verify the package has a trusted publisher entry (not expired) for `Happy-Technologies-LLC/happy-platform-mcp`, the workflow file that started the run (`publish.yml`, `release.yml` or `promote.yml`) and, where set, environment `release`; see the table above. A mismatch fails with an OIDC / `E404` / `ENEEDAUTH` error
- Confirm the job runs on a GitHub-hosted runner, has `id-token: write` and `environment: release`, and that npm is 11.21.0 or later
- `npm dist-tag` in `promote.yml` needs **Allow npm dist-tag** ticked on that package's `promote.yml` entry
- Ensure version number increased
- Check package name is available on npm
- Verify you have publish permissions
- `EOTP` means npm fell back to interactive authentication instead of OIDC; check the items above

### Docker Push Fails
- Verify `DOCKERHUB_USERNAME` and `DOCKERHUB_TOKEN` are set
- Ensure Docker Hub repository exists
- Check token has Read, Write, Delete permissions
- Verify repository name matches in workflow

### Tests Fail
- Workflows will not publish if tests fail
- Fix tests locally first
- Push fix to main

### Version Not Detected
- Ensure `package.json` version field changed
- Git diff must show version change
- Use `npm version` command to ensure consistency

## Security Best Practices

1. **Keyless npm**: CI publishes with npm Trusted Publishing (short-lived OIDC credentials); no npm token is stored anywhere.
2. **Minimal Permissions**: Grant only necessary permissions.
3. **Monitor Runs**: Regularly check workflow run logs.
4. **Security Scanning**: Workflows include automated security audits.

## Multi-Platform Docker Builds

The workflow builds for both amd64 and arm64 architectures:
- Works on Intel/AMD servers
- Works on Apple Silicon (M1/M2/M3)
- Works on ARM servers

Build cache is enabled for faster builds.

## Future Enhancements

Potential additions:
- [ ] Automated dependency updates via Dependabot
- [ ] Integration tests in CI
- [ ] Performance benchmarking
- [ ] Automated changelog generation
- [ ] Slack/Discord notifications on publish
- [ ] Rollback mechanism for failed deploys
