# Migrating to happy-platform-mcp 7.0

7.0 is a Rust rewrite of the server. It keeps all 60 tools of 6.2.0 (7.3 adds four more, 64 in all, section 4), their names, their arguments (one optional argument is added, section 6) and their normal output, and it keeps your instance registry and saved credentials. This page says how to get 7.x, what you must do once, and what looks different.

Each 7.x release goes to the npm `next` tag and the Docker `:next` tag first. The `latest` tags move to it when it is promoted, a separate step; until a 7.x release is promoted, `latest` is 6.x. 7.3.0 was tagged but never published to npm (no package, image or GitHub Release exists), so use 7.3.1 or newer.

It is written for people who run happy-platform-mcp on their own machine or server and keep its credentials in the OS keychain. For install commands see the README ("Install 7.x"); to check a download see [VERIFYING_RELEASES.md](VERIFYING_RELEASES.md).

## Install and upgrade

### A. Which channel you are on

| You run | What you get | To get 7.x before promotion | To stay on 6.x |
|---|---|---|---|
| `npx -y happy-platform-mcp` (no tag) | 6.x until a 7.x release is promoted, then 7.x | `npx -y happy-platform-mcp@next` | pin `@6` |
| `npx -y happy-platform-mcp@6` | the JavaScript 6.x server; a 7.x release never matches `@6` | n/a | nothing to do |
| `npm install -g happy-platform-mcp` | 6.x until promotion | `npm install -g happy-platform-mcp@next` | `npm install -g happy-platform-mcp@6` |
| `docker run nczitzer/happy-platform-mcp:latest` | 6.x until promotion | `:next`, `:7.3.1`, or pin the digest | pin the `:6` tag |
| Homebrew | 7.x only | `brew install happy-technologies-llc/tap/happy-platform-mcp` | n/a |
| Release archive | 7.x only | download from the GitHub Release, for example `v7.3.1` | n/a |

**Support for 6.x ends when 7.x becomes npm `latest`.** Until then 6.x gets fixes. After that you can still stay on 6.x, pinned as above, but it gets no more fixes, security fixes included. Wherever this page says to stay on 6.x, that applies. See [SECURITY.md](../SECURITY.md#supported-versions).

### B. npm

The npm package is a small Node launcher that starts the Rust binary for your platform. It pulls in one of five platform packages (`@happy-technologies/happy-platform-mcp-darwin-arm64`, `-darwin-x64`, `-linux-x64-gnu`, `-linux-arm64-gnu`, `-win32-x64`) and provides all three command names: `happy-platform-mcp`, `servicenow-mcp-server` and `happy-platform-mcp-http`. Node is needed only to run that launcher; the Homebrew, archive and image installs do not need it.

`happy-platform-mcp@6` is the JavaScript server, not a 7.0 install, and still needs Node 20 or newer.

### C. Docker

- `docker run` keeps using an image it already cached; it does not pull a newer one on its own. Run `docker pull nczitzer/happy-platform-mcp:<tag>` when you want a newer image.
- Before promotion a 7.x image has only its version tag (for example `7.3.1`) and `next`, plus a digest. `latest` does not move until promotion, so an existing launcher that runs `:latest` keeps running 6.x.
- The `7` and `7.0` tags still point at 7.0.3, an old release with known vulnerabilities (fixed in 7.2.3 and 7.2.4). Do not use `7.0`, and do not use `7` until a promotion has moved it.
- To test 7.x use `:next`, or pin the digest: `nczitzer/happy-platform-mcp@sha256:<digest>`. The digest is in the GitHub Release notes. Pinning the digest is the safer choice, because `next` moves with each 7.x release.
- The image is built on a glibc base (`gcr.io/distroless/cc-debian12:nonroot`) and has no shell. A container has no OS keychain session, so pass credentials as environment variables (`SERVICENOW_INSTANCE_URL`, `SERVICENOW_USERNAME`, `SERVICENOW_PASSWORD`), as with the 6.x image. Section 12 lists the keys a `.env` file still loads.
- The HTTP server still requires `HAPPY_MCP_API_TOKEN`, as since 6.0.
- The default command is still the HTTP server on port 3000, as in 6.x. For stdio (Claude Desktop and other MCP clients), run `docker run -i --rm nczitzer/happy-platform-mcp:next servicenow-mcp-server`.
- The container runs as the distroless `nonroot` user (uid 65532), not root. Mounted files, such as `/app/config/servicenow-instances.json`, must be readable by uid 65532. Generated fix scripts are written to `/app/scripts`, which uid 65532 owns; mount a host directory there that uid 65532 can write to if you want to keep them.
- **Replace `node` health probes.** The 7.x image has no Node.js or shell, so a 6.x compose `healthcheck` or Kubernetes `exec` probe that runs `node` always fails: the container turns unhealthy, and a failing liveness probe restarts the pod again and again. From 7.3.1 use the binary's own check, `happy-platform-mcp-http healthcheck`. It sends the authenticated `GET /health` on loopback with the container's `PORT` and `HAPPY_MCP_API_TOKEN`, and exits 0 or 1. The image's `HEALTHCHECK` and the repository's `docker-compose.yml` already use it. In compose: `test: ["CMD", "happy-platform-mcp-http", "healthcheck"]`. In Kubernetes (which ignores the image's `HEALTHCHECK`):

  ```yaml
  livenessProbe:
    exec:
      command: ["happy-platform-mcp-http", "healthcheck"]
    periodSeconds: 30
    timeoutSeconds: 5
  ```
- A stdio container (`servicenow-mcp-server`) serves no HTTP, so Docker reports it as unhealthy. It still works; pass `--no-healthcheck` to `docker run` to turn the check off.

### D. macOS: a keychain prompt may appear

7.x reads the credentials that 6.x saved, under the same keychain service name (`happy-platform-mcp`) and account names. macOS may ask you to allow the new binary to read items that 6.x created. Approve the prompt for your own `happy-platform-mcp` binary. From 7.3.1 the macOS binaries are signed with the Developer ID of Happy Technologies LLC and notarized by Apple. Releases up to 7.2.4 are unsigned, so with those macOS may ask again after each upgrade.

### E. Linux

- glibc only: `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`. There is no musl or Alpine build. The npm launcher on a musl system prints a clear error and exits with 127.
- The keychain is the Secret Service over D-Bus (GNOME Keyring, KWallet and similar). The binary needs the system library `libdbus-1` at run time (`libdbus-1-3` on Debian and Ubuntu, `dbus-libs` on Fedora and RHEL) and glibc 2.34 or newer (for example Ubuntu 22.04, Debian 12 or RHEL 9). Slim base images often lack `libdbus-1`. From 7.3.1 the npm launcher names what is missing. The Docker image already contains both.
- A headless server or container with no running Secret Service answers `KEYCHAIN_UNAVAILABLE` (section 9) and never falls back to a file. Set the credentials through the environment there.
- Difference from 6.x: the 6.x README says that without a Secret Service the JavaScript binding falls back to the Linux kernel keyring. 7.0 has no such fallback.

### F. Windows

Credentials are kept in Windows Credential Manager. The Windows binaries are Authenticode-signed from 7.3.1; earlier 7.x releases are not, so Windows may warn when you first run one.

There is a native build for Windows x64 only. The JavaScript 6.x server also ran on Windows ARM64; on that platform the 7.x npm launcher exits with an error, so stay on `happy-platform-mcp@6`.

### G. Homebrew and release archives

- `brew install happy-technologies-llc/tap/happy-platform-mcp`
- Archives: `happy-platform-mcp-<target>.tar.xz` (`.zip` on Windows) with a `.sha256` file each, for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` and `x86_64-pc-windows-msvc`. Each archive holds all three binaries. They are attached to each GitHub Release (for example `v7.3.1`), which is marked as a prerelease until promotion.
- Each release also carries `SHA256SUMS`, its Sigstore bundle `SHA256SUMS.sigstore.json` and a CycloneDX SBOM (`happy-platform-mcp.cdx.json`); the archives have build provenance. See [VERIFYING_RELEASES.md](VERIFYING_RELEASES.md).

### H. Same files, same credentials

7.0 uses the same instance registry as 6.x: the file named by `HAPPY_CONFIG_PATH`, else `~/.config/happy-platform-mcp/instances.json`, else the legacy `config/servicenow-instances.json` (read only). Your instances carry over. Saved secrets carry over too, but need the one-time bind in section 1.

## What you must do

### 1. Bind your saved credentials once (only if you saved them with 6.x)

7.0 ties every saved password or client secret to the instance it was saved for. The secret is sent to that instance's address and nowhere else.

Secrets saved by 6.x have no tie yet. 7.0 will not send them. Run this once for each instance, in a terminal:

```
happy-platform-mcp instance credential bind <name>
```

If you run the server with `npx` and have no `happy-platform-mcp` command on your `PATH`, use:

```
npx -y happy-platform-mcp instance credential bind <name>
```

While `latest` is still 6.x, which has no `bind` command, add the tag: `npx -y happy-platform-mcp@next instance credential bind <name>`. The error messages below print the short form.

What the command does:

- It needs an interactive terminal. It refuses to run from a script or a pipe.
- It asks `Re-enter the saved <password|client secret> for '<name>' to bind it:` (input hidden). It binds only if what you type matches the saved secret, so a program that cannot see the secret cannot bind it to an address of its choosing. A mismatch stops with `CREDENTIAL_SECRET_MISMATCH` and nothing is bound.
- It asks `Bind the saved credentials for '<name>' to <address>? They will only ever be sent there.` The address comes from the instance's current registry entry. Check it before you confirm.
- The default answer is No.
- It stops with an error if the secret is already bound to a different address. In that case use `instance credential set <name>` (see section 3).
- Secrets you save with 7.0 (`instance add`, `instance credential set`, `instance migrate`) are bound at that moment, so you only need `bind` for secrets that 6.x saved.
- Every check of the re-entered secret waits a fixed 1 second before it answers, whether it matches or not. This stops the command from being used as a fast guess oracle. Do not wrap it in a tight loop.
- Instances that use environment variables (`SERVICENOW_INSTANCE_URL`, `SERVICENOW_USERNAME`, `SERVICENOW_PASSWORD`) are not affected. Nothing is read from the keychain.

`instance credential bind` is listed in `instance --help`: 7.0 adds one line right after the 6.2.0 usage text, `happy-platform-mcp instance credential bind <name>   (7.0: bind a secret saved by 6.x to the registered URL)`. The rest of the usage text is kept word for word as in 6.2.0, so scripts that compare it still work if they ignore that one line. The error messages below name the command.

### 2. Two new credential errors

If a call fails with one of these, nothing was sent to ServiceNow.

| Error code | What it means | What to do |
|---|---|---|
| `CREDENTIAL_ORIGIN_UNBOUND` | The saved credential for this instance has no address binding. This is normal for secrets saved by 6.x. | Run `happy-platform-mcp instance credential bind <name>`. |
| `CREDENTIAL_ORIGIN_MISMATCH` | The credential was saved for one address, but the instance now points at another. Someone changed the URL in the registry file, or an agent changed it. | First check the instance URL. If the new address is not your instance, put the old URL back. Only if the instance really moved, run `happy-platform-mcp instance credential set <name>` and confirm the new address. |

Only the address (scheme, host and port) is compared. The path is not.

The `SN-Register-Instance` tool follows the same rule. An agent can register a name only if a credential for that name is already stored and bound to the same address. If it is bound to a different address, the tool returns `CREDENTIAL_ORIGIN_MISMATCH` and lists the command to run in your terminal.

### 3. `instance credential set` now shows the target and asks you to confirm

Before it asks for the password, `instance credential set <name>` prints:

```
Saving the credential for <address>; it will only ever be sent there.
```

If the secret is not yet bound to that address, or is bound to a different one, you get a confirm question and the default is No:

- no binding yet: `Bind the credential for '<name>' to <address>?`
- bound elsewhere: `The saved credential for '<name>' is bound to <old address>. Check the instance URL: re-bind it to <new address>?`

Answer No and nothing changes. This is on purpose: it stops anyone who edits the registry file from getting you to type a password for the wrong host.

`instance add` and `instance migrate` also bind at save time.

## What looks different in tool output

### 4. Tool annotations

`tools/list` now carries MCP annotations (such as `readOnlyHint`) on all 64 tools. 30 tools are marked read-only. The 60 names from 6.2.0 are unchanged. One input schema gains an optional argument: `allow_trigger_fallback` on SN-Execute-Background-Script (section 6). Three descriptions change for 7.0/7.3: SN-Batch-Create (section 5), SN-Batch-Update and SN-Execute-Background-Script (section 6).

**7.3 adds four tools.** `SN-Bulk-Update` and `SN-Bulk-Delete` change or delete every record that an encoded query matches, so a model no longer has to write a background script for "update/delete all records where ...". They are two-step: a dry run (the default) returns the match count and a sample; a real run (`dry_run: false`) must pass `expected_count`, and the server refuses, writing nothing, if the recount differs. At most 1000 records per call. To steer models away from background scripts for data changes, the descriptions of SN-Batch-Create, SN-Batch-Update and SN-Execute-Background-Script now say what the batch and bulk tools take and when to use them. Nothing else about those three tools changes. See [API_REFERENCE.md](API_REFERENCE.md).

`SN-Aggregate` (read-only) returns counts, sums, averages, minimums and maximums over a table, optionally grouped, through the Aggregate API, so a model does not write a `GlideAggregate` script for a number. `SN-Upsert-Records` creates or updates a JSON manifest of records by key fields: it matches on every key field, refuses ambiguous matches, display strings in reference fields and records owned by another application scope, can run as a dry run, and reports whether each written record was captured in the current update set. See [API_REFERENCE.md](API_REFERENCE.md).

The hints are advice for the client, for example to skip a confirmation for a read. The server never uses them to decide what is allowed. Older clients ignore them.

### 5. SN-Batch-Create: the `transaction` wording

The 6.2.0 description called `transaction` "All-or-nothing". It never was. 6.2.0 stopped at the first failed operation and did not roll anything back. 7.0 says so:

> Stop at the first failed operation (default: true). Not all-or-nothing: a mid-batch failure can leave records created by earlier operations in place; the error reports them.

The error text is longer. It keeps the 6.2.0 sentence. From 7.3.1 the server also deletes the records the call had already created, in reverse order, and reports the outcome. This is a best-effort rollback, not a database transaction:

```
Error: Batch create failed at operation 2: <reason>
Best-effort rollback of the records this call created (deleted in reverse order; ServiceNow has no multi-record transaction):
{
  "failed_operation": {"operation_index": 2, "table": "<table>", "error": "<reason>"},
  "rolled_back": [{"operation_index": 1, "name": "<save_as>", "table": "<table>", "sys_id": "<sys_id>"}],
  "rollback_failed": []
}
```

Cancelling a transactional batch rolls it back the same way. The cancel takes effect between operations: the create already in flight is allowed to finish, so that its record can be deleted too. A client that cancelled gets no response from the server, as with any cancelled MCP request.

`rolled_back` lists the records that were deleted. `rollback_failed` lists any record that could not be deleted (with the reason), which is still in ServiceNow. `not_rolled_back` lists records the rollback left alone on purpose: an operation whose data supplied its own `sys_id` (directly or through a `${ref}`) may point at a record that existed before the call, so it is never deleted (reason `caller-supplied sys_id`). A record whose generated sys_id equals a sys_id that any operation of the batch supplied itself (a string or an object such as `{"value": ...}`, compared without regard to case) is left alone too, because it may have existed before the call; both records are listed. A sys_id that is not 32 lowercase hex characters is never used in a delete, and a sys_id returned twice is deleted once. If the failed create itself had an unknown result (a 5xx or a timeout), `failed_operation` has `"outcome": "unknown"` and a note: that record may exist, and nothing deleted it. Check these lists before you re-run the batch. In 7.0 to 7.3.0 the error said `Already created and not rolled back: {...}`; that text no longer appears.

### 6. "Outcome unknown" for 408 and 5xx on writes

When a tool changes data and ServiceNow answers 408 (timeout) or any 5xx, or the connection fails after the request left, 7.0 does not say "failed". The change may have been applied. The tool returns an error with this fixed text:

> The request reached ServiceNow but its result could not be confirmed. Do not retry; check the affected records first.

It applies to every tool that writes or runs code, including SN-Run-ATF-Test and SN-Run-ATF-Suite. Only a definite refusal (a 4xx answer other than 408) is reported as a plain failure. If a call fails before anything is sent (a bad argument, a missing credential), you get the normal error and nothing was changed. If part of a multi-step change was applied and part was not, you get a fixed "Some changes were committed ... Do not re-run the whole call" message.

For automation: do not retry a write on this message without checking the record first.

SN-Execute-Background-Script backup route: the tool normally runs scripts through Scripts - Background (`/sys.scripts.do`) and never retries. Only when that route certainly did not run the script does it fall back to a scheduled job (`sys_trigger`). In 6.2.0, if creating that job failed, the tool always wrote a fix script and told you to run it by hand, even when the job might already exist and run seconds later. In 7.0 the fix script is written only when the job certainly was not created. When the outcome is unknown, the error names the scheduled job and tells you to check it and the System Log, and not to re-run the script.

**The scheduled-job fallback is opt-in.** That fallback runs the script as a scheduled job in the scheduler's session, not yours: no rollback context is recorded, and tracked configuration writes can land in the Default update set. In 6.2.0 the tool used it on its own whenever `/sys.scripts.do` refused the script. 7.0 does not. If the processor refuses, the call stops, says the script was not run, and names the two ways to allow the fallback:

- pass `allow_trigger_fallback: true` on the call (a new optional argument), or
- set `HAPPY_MCP_ALLOW_TRIGGER_FALLBACK=1` in the server environment.

An explicit `allow_trigger_fallback: false` on a call overrides the environment variable. The fallback is used only when `/sys.scripts.do` certainly did not run the script: HTTP 401, 403 or 404, a login page, a "not authorized" answer, or a connection error before sending. The tool description gains one sentence: "The sys_trigger fallback is opt-in (allow_trigger_fallback or HAPPY_MCP_ALLOW_TRIGGER_FALLBACK=1)."

A call with a `scope` argument never falls back to the scheduled job, even when the fallback is allowed: the job cannot run in an application scope. If the processor did not run such a script, the call stops and says the script was not run. With `wait: false`, `scope` is refused.

**SN-Set-Update-Set.** The tool changes the update set through the UI picker. If that change was sent and the answer was 408 or 5xx, 7.0 writes no fix script and does not say the change is unavailable. The update set may already be current. The message says so and tells you how to check (SN-Get-Current-Update-Set, or the picker in the UI after a browser refresh). If the change was accepted but the check afterwards reads back a different update set, the message names the set the instance reports (for example `'Default'`) and the fix script is written, as in 6.2.0; the audit record says "unknown". If the call fails before anything was sent, or ServiceNow refuses it clearly (a 4xx answer other than 408), you still get the 6.2.0 fix script.

**Client cancel stops a REST request.** When the client cancels a call, 7.0 stops the REST request that is running for it. If the request has not been sent yet, nothing was sent. If it was already sent, the outcome is unknown: the request may have been applied. The audit record says "unknown" in that case. A cancelled request is never retried.

### 7. Encoded queries refuse `^` and control characters

Many tools put one of your arguments into a ServiceNow encoded query: record numbers, user and group names, catalog items, keywords and similar. In 6.2.0 a value such as `INC0010001^ORnumberSTARTSWITHINC` was pasted in as it was, so it could add conditions and change which records a tool acted on.

7.0 refuses these values before sending anything. The error is an invalid-parameters error such as:

```
incident_number must not contain '^' (it would add encoded-query conditions)
assigned_to must not contain line breaks or other control characters
```

Refused: `^`, line breaks, tabs and all other control characters, including the Unicode line and paragraph separators. Arguments that are meant to be an encoded query (the `query` argument of the list tools, SN-Query-Table and the like) are still sent as given.

### 8. SN-Create-Workflow: numeric transition endpoints are refused

In 6.2.0, a transition whose `from` or `to` was a number (an activity position) got past the input check. The tool then wrote seven records and crashed with `Cannot read properties of undefined`, leaving a half-built workflow.

7.0 refuses the call up front with an invalid-parameters error (code -32602) and writes nothing. Give `from` and `to` as strings: a declared activity `id`, a unique activity name, or an existing activity sys_id.

A valid call also differs from 6.2.0, which crashed with the same `Cannot read properties of undefined` after creating everything, even when the input was fine. From 7.3.1 it reports the sys_ids it created: the workflow, its version, each activity and each transition.

### 9. Smaller changes

- **Number-like text is accepted where a number is expected** (for example `"2"` or `"1e3"`), and the boolean-like values that 6.2.0 accepted where an object is expected are still accepted. Text with spaces, line breaks or a `+` sign, such as `" 2"`, `"2\n"` or `"+2"`, is refused. This includes `SN-Query-Table`'s `limit`: `"10"` is accepted, as in 6.2.0 (6.2.1 rejects it), and `"abc"` is rejected.
- **Connection errors name the cause.** The tool text keeps the transport code and the underlying reason (for example a connect timeout) instead of only "error sending request".
- **`servicenow://instance`** reports the number of tools this server actually lists: 64, or fewer in docs-only mode. The published 6.2.0 package always reported 6.
- **`--version`:** `happy-platform-mcp --version` (or `-V`), `servicenow-mcp-server --version` and `happy-platform-mcp-http --version` print the version and exit 0. 6.2.0 answered "Unknown command" with exit code 2.
- **No usable keychain:** when the system keychain cannot be opened (for example a headless session or an isolated `HOME`), SN-Register-Instance and credential lookups report `KEYCHAIN_UNAVAILABLE` rather than "credential not found". Nothing is written; set the credentials through the environment or run where the keychain is available.
- **Scope mismatch now fails.** `SN-Execute-Background-Script` with a `scope` argument checks the scope that the script really ran in. If it ran in another scope, the result is `ok: false`, `status: "scope_mismatch"` and `scopeMismatch: {"requested": ..., "ran": ...}`. 6.2.0 reported success.
- **Stricter table and sys_id checks.** `SN-Query-Table`, `SN-Natural-Language-Search`, `SN-Get-Record`, `SN-Create-Record` and `SN-Update-Record` refuse a `table_name` that is not 1-80 letters, digits or underscores, with an invalid-parameters error, before anything is sent. `SN-Get-Record` and `SN-Update-Record` also refuse a `sys_id` that is not 32 lowercase hexadecimal characters. 6.2.0 sent such values to ServiceNow and relayed its error.
- **Failed ATF tests say why.** When a test result is `failure` or `error`, `SN-Get-ATF-Results` and `SN-Run-ATF-Test` add `failing_steps` (up to 5 rows from `sys_atf_test_result_step`) and `failure_message` (the first message found). This costs one extra read, on failed tests only. If that read fails, the result carries `failing_steps_error` and the call still succeeds. `start_time` in a step row is in the instance's display time zone, without a zone marker.
- **`servicenow://instance` no longer shows the instance URL or the user name (7.2.3).** `instance_info` is always `{}`. 6.2.0 and 7.0.0 to 7.2.2 returned `instance_info.url` and `instance_info.username` to any client that read the resource (GHSA-cmrc-rrgj-4v7m). Read the instance address from your own configuration, or with `happy-platform-mcp instance list`. Between 7.0.0 and 7.2.2 the URL was shown without any `user:password@` part.
- **The failed-authentication throttle only limits failed attempts (7.2.4).** 6.2.0 and 7.0.2 to 7.2.3 refused every request from a peer address with `429` once it had made 10 failed attempts in a minute, valid token or not, so clients sharing an address (a reverse proxy, NAT, Docker port publishing) could lock each other out. Now a request whose token validates is never refused, a request with no bearer credential (no `Authorization` header, another scheme, or an empty `Bearer`) gets the normal `401` challenge and is not counted, and only requests with a token that fails validation get `429` once the budget is spent. A foreign `Host` or `Origin` is `403` before the throttle is consulted. The throttle no longer slows token guessing; generate the token with `openssl rand -hex 32` and rate-limit per client at the proxy if you need that. Embedders with their own `HttpAuthenticator`: `AuthChallenge::credentials_missing` is the new 401 that does not count, and an authenticator that returns `unauthorized` for a missing header keeps the old counting for it. Count only credentials that could be guesses (an expired, revoked or disabled-principal credential should not count: build an `AuthChallenge` with `counts_as_failure: false` that keeps `error="invalid_token"`, or a client behind a locked shared address gets `429` instead of the `401` that makes it refresh its token), and, because the authenticator now runs for locked peers too, cache rejected tokens and limit outbound identity-provider calls.
- **Fix scripts are written under the start-up directory.** 7.0 writes `scripts/<file>.js` under the directory the server was started in, not wherever the current directory happens to be at that moment. If that directory cannot be resolved (for example it was deleted), the server still starts, and the tool answers with the script text inline and writes no file.

## Things that were removed or work differently

### 10. The JavaScript files are gone, including script-sync

The 7.x npm package holds only the launcher: it has no `src/` directory. A client configuration or script that runs a file inside the package, such as `node .../node_modules/happy-platform-mcp/src/stdio-server.js`, stops working. Use a command name instead: `happy-platform-mcp` or `servicenow-mcp-server` for stdio (or `npx` with `"args": ["-y", "happy-platform-mcp"]`), and `happy-platform-mcp-http` in place of `src/server.js`.

The 6.2.0 package also contained `script-sync.js` (sync and watch for scripts). It was never a tool and nothing called it. 7.0 does not include it. If you used it directly from the 6.x package, stay on 6.x for that.

### 11. Usage telemetry counts registered tool names only

Telemetry is still off by default. You turn it on with `HAPPY_MCP_TELEMETRY=1` (also `true`, `on`, `yes`). When it is on, the server prints one line saying so and where it sends data (on stderr for stdio, on stdout for HTTP).

One thing changed. 6.2.0 counted every name a client sent, including names the server did not know, so a client could put its own text into the report. 7.0 counts a name only after the server has found that tool. Unknown names are not counted at all. The report still contains only tool names and counts, a random session id, version, platform and transport. It never contains arguments, results, instance URLs or user names.

Other telemetry details that differ from 6.2.0: an override URL (`HAPPY_MCP_TELEMETRY_URL`) must be https, or plain http to the local machine only; any other value switches telemetry off and prints a note; redirects are not followed; the startup line shows the override URL without user name, password or query; and a send takes at most 3 seconds and is never retried.

### 12. `.env` files: a short list of keys is loaded

6.2.0 read a `.env` file in the working directory at start-up and took every key in it. 7.0 reads the same file, but only a fixed list of keys, and only on the server paths: the stdio server and the HTTP server. The `instance` commands and `--help` do not read it.

- **Where:** `.env` in the working directory of the process.
- **Which keys are loaded:** `SERVICENOW_INSTANCE`, `SERVICENOW_INSTANCE_URL`, `SERVICENOW_AUTH_TYPE`, `SERVICENOW_USERNAME`, `SERVICENOW_PASSWORD`, `SERVICENOW_CLIENT_ID`, `SERVICENOW_CLIENT_SECRET`, `SERVICENOW_OAUTH_GRANT_TYPE` and `HAPPY_MCP_API_TOKEN`.
- **Every other key is ignored**, even if 6.2.0 used it: the bind host, the allowed hosts and origins, the telemetry switch and URL, `HAPPY_CONFIG_PATH`, `PORT` and so on. Set those in the real environment.
- **The real environment wins.** A key that is already set in the process environment is not replaced by `.env`, even if its value is empty.
- **The file must be:** a regular file (a symlink to one is followed), at most 64 KiB, valid UTF-8. A UTF-8 byte-order mark at the start is stripped. Anything else is not loaded at all and the server prints one warning.
- **Warnings go to stderr, never stdout.** A malformed line is reported by its line number only; the line text is never printed, so a secret in it is not echoed. If `SERVICENOW_INSTANCE_URL` comes from `.env`, the server also prints a note that `happy-platform-mcp instance add` is the better place for it.

If you keep only `SERVICENOW_*` credentials or `HAPPY_MCP_API_TOKEN` in `.env`, nothing changes for you. If you keep any other setting in `.env`, move it to the process environment (service manager, container or shell) before you upgrade.

### 13. Local docs index after a downgrade

7.0 reads the same local docs index as 6.x (`index.sqlite`) and keeps its own vector index in it. If you go back to 6.x after 7.0 re-synced a docs family, semantic (vector) results for that family can be missing under 6.x. Run `SN-Docs-Sync` again under 6.x for those families. Keyword search is not affected.

### 14. Set-Instance and registration

- `SN-Set-Instance` switches the default instance for the running server. On HTTP, all sessions of the same server share that choice, as in 6.2.0.
- `SN-Register-Instance` in a docs-only server reports that a restart is needed.
- Instances registered by an agent follow the credential rules in section 2.

### 15. Protocol answers that differ from 6.2.0

These are about the MCP wire protocol. Normal clients do not notice them.

- **Unknown resource address (SEP-2164).** 6.2.0 answered `resources/read` of an unknown URI with JSON-RPC `-32603` (internal error). 7.0 answers `-32602` (invalid params) with the URI in `data.uri`, on every protocol version.
- **Batches are refused.** A JSON-RPC batch (an array of requests) gets `-32600` ("Batch requests are not supported") on stdio, streamable HTTP and the legacy SSE transport.
- **`prompts/list`.** The server declares no prompts. A client on the new protocol version (`2026-07-28`) gets `-32601` (method not found), as 6.2.0 always answered. Older clients get an empty list.
- **Unknown session id.** A request that carries a session id the server does not know (or has not bound) gets HTTP 404.
- **Connections that never authenticate.** An HTTP connection must send an authenticated request within 10 seconds or it is closed. One remote address may hold at most 16 connections that have not authenticated yet; a new one evicts the oldest. IPv6 addresses count by /64. `X-Forwarded-For` is never trusted, so behind a reverse proxy all clients share the proxy's address. Connections that did authenticate (a proxy's keep-alive pool) count only against the overall connection cap.
- **SN-Set-Current-Application keeps the scope (7.3.1).** 6.2.0 moved only the application picker, which lasts for the session, so the next session came back in the old scope (verified against a live instance). 7.3.1 also writes the user preference `apps.current_app` (value = the app's sys_id) once the picker change is verified: the most recently updated row is updated by its sys_id, or a row is inserted, and the same row is read back by its sys_id. The user needs write access to `sys_user_preference`. If the write or read-back fails, the tool reports the change as not verified.
- **Legacy SSE.** Closing the event stream does not cancel running tool calls. A `notifications/cancelled` message does.

### 16. Start-up messages and docs-only mode

- The stdio server prints the same start-up lines on stderr as 6.2.0: the default instance, "started", the mode and instance, and the release-notes hint. An instance URL with a `user:password@` part is refused when the configuration loads, so these lines never show one.
- Two 6.2.0 stderr lines are **not** printed in 7.0: `✅ Loaded metadata for 94 ServiceNow tables` and the per-request `📋 Tool list requested…` lines. They were diagnostics only. Nothing reads them on stdout, and stdout is unchanged.
- `HAPPY_MCP_DOCS_ONLY` applies to the stdio server only, as in 6.2.0. The HTTP server does not read it.
- **`--docs-only` now works (7.3.1).** In 6.2.0 the flag was accepted as the only argument and ignored: with credentials in the environment the server still listed all tools. In 7.3.1 it lists only the docs and no-instance tools, `SN-Register-Instance`, `SN-Docs-Families`, `SN-Docs-Status`, `SN-Docs-Sync`, `SN-Docs-Search` and `SN-Docs-Get` (6 of 64), whatever the credentials say, and it wins over `HAPPY_MCP_DOCS_ONLY=false`. Without the flag nothing changes.
- **A line on stdin that is not JSON now gets an answer (7.3.1).** The server replies `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}` and keeps reading. 6.2.0 and 7.0 to 7.2.4 stayed silent. Valid JSON of the wrong shape still gets `-32600`.
- **A blank line on stdin is skipped** in 7.x, as in 6.2.0. 6.2.1 answers it with the `-32700` parse error.
- Claude Code skips the `oneOf` form of the `SN-Register-Instance` schema. This is the same as with 6.2.0; the schema is unchanged.

### 17. Known risk we accept for now

When 7.0 saves a credential it deletes the old keychain item and then creates a new one. The `keyring` library has no create-only write (the macOS `SecItemAdd` call that fails if the item exists). So there is a short gap between delete and create. A local program running as the same user could create the item in that gap, and 7.0 would then write into an item that program made. We accept this for 7.0. The fix is a create-only write, planned for a later release.

### 18. TLS: private certificate authorities and key-exchange groups

7.x ships its own list of public certificate authorities and does not read the operating system's trust store. If your connection goes through a TLS-inspecting proxy, or your endpoint has a certificate from a private CA, point one of these variables at a PEM file that holds the CA certificate:

- `NODE_EXTRA_CA_CERTS`, the variable you may already have set for 6.x.
- `SSL_CERT_FILE`.

The certificates are **added** to the built-in ones, never used instead of them, for every outbound connection (ServiceNow, docs sync, telemetry, `instance` connection tests). Set the variable in the process environment; a `.env` file cannot set it. An unset or blank variable changes nothing.

Only CA certificates are used: those with `basicConstraints` `CA:TRUE` and, as with OpenSSL, self-signed X.509 version 1 roots. Any other certificate in the file is skipped with a warning that names its subject. A **self-signed server certificate does not work** when you list it directly, whether it is marked `CA:TRUE` or `CA:FALSE` (6.x accepted it): issue the server certificate from a separate CA and list that CA.

Problems with the file are warnings on stderr that name the variable and the path, never a start-up error. A malformed or unusable block is skipped and the other certificates are still used. A file that cannot be read, or holds no certificate, is ignored.

The default key-exchange list is `MLKEM1024`, `X25519MLKEM768`, `X25519`, `P-256`, `P-384`, in that order, so an endpoint or proxy that offers only the NIST curves is still reached.

`TLS_GROUPS` still replaces the key-exchange list: group names separated by colons, in order of preference. The names are `MLKEM1024`, `X25519MLKEM768`, `SecP256r1MLKEM768`, `MLKEM768`, `X25519`, `P-256` (or `prime256v1`, `secp256r1`) and `P-384` (or `secp384r1`). Any other name, including the OpenSSL groups 7.x does not have (such as `P-521` or `X448`), stops the server at start-up. A list without an ML-KEM group works but prints a warning.
