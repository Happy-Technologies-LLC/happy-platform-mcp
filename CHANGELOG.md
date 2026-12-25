# Changelog

## 7.4.0 - 2026-12-24 (npm `next` first; `latest` moves when promoted)

### Added

- Skills over MCP (the `io.modelcontextprotocol/skills` extension, SEP-2640) for protocol `2026-07-28`: `skills/list`, `skills/get` and `resources/read` of `skill://<name>/...` serve skills from `happy-platform-skills`, built into the binaries. A skill is offered only when every tool it names is registered. Claude Code 2.1.331 or later loads them in interactive sessions (not `claude -p`), as does VS Code; other clients use the `happy-platform-skills` npm package. `HAPPY_MCP_SKILLS=false` turns them off. Earlier protocol versions and `resources/list` are unchanged.
- For embedders: each skill file is the policy subject `skill://<name>/<file>` with the `Read` action. `skills/list` shows a skill only when the caller may see all its files, a skill the caller may not see answers `skills/get` like an unknown one, and `resources/read` goes through admission, limits and audit. Skill requests resolve no instance, so policy and audit see none. Skill content is static and is not passed to the `DataProtector`. New API: `hpm_tools::skills`, and `Dispatcher::{skills, skill_file, skill_visible, read_skill_file, without_skills}`.

### Fixed

- `order_by` now sorts. `SN-Query-Table`, `SN-Natural-Language-Search`, the `SN-List-*` tools and `SN-List-Update-Sets` sent it as `sysparm_order_by`, which the Table API does not have, so results came back unsorted; it is now sent as `ORDERBY` / `ORDERBYDESC` conditions at the end of `sysparm_query`. It takes comma-separated field names or dot-walks (lowercase letters, digits, `_`, `.`), each optionally prefixed with `-`; any other value is refused with `-32602` before a request is sent. A sort the query itself holds stays ahead of `order_by` (see [API reference](docs/API_REFERENCE.md#sorting-with-order_by)). The schema example `created_on` is now `sys_created_on`.
- The incident, change and problem write tools (`SN-Add-Comment`, `SN-Add-Work-Notes`, `SN-Add-Change-Comment`, `SN-Add-Problem-Comment`, `SN-Assign-Incident`, `SN-Assign-Change`, `SN-Resolve-Incident`, `SN-Close-Incident`, `SN-Close-Problem`) report success only when the record returned by the write shows the change. A value ServiceNow drops is now an error that names it, what was saved and the current state.
- `SN-Close-Problem` no longer reports a problem as closed when it stayed open. It writes state `107` with `fix_notes` and `close_notes` (instead of the nonexistent state `3` and `resolution_notes` field) and accepts `cause_notes`; on a default instance, where the Table API cannot write `problem.state` or `problem.resolution_code`, it says so. It writes nothing when the problem's state number is below 100 (the older problem states). A state number with no choice label, or a field the returned record does not carry, is not reported as success.
- `SN-Approve-Change` approves the caller's own requested approval through the Change Management API instead of writing `change_request.approval` while leaving every approval record pending. It reports success only when the response carries the change record.
- `SN-Create-Incident` warns about each requested value the created record does not have, except comments and work notes, which are not checked.
- `SN-Catalog-Submit` sends record producers to `submit_producer` (`order_now` created their record and then answered `500`) and refuses other item types that cannot be ordered, and items whose type it cannot read.
- `SN-Catalog-Submit` sends `requested_for` as `sysparm_requested_for`, so the order is no longer placed for the caller; an unknown user is refused.
- `SN-Catalog-Get-Item` includes the variables of the item's variable sets, and marks those of multi-row sets with the set's internal name and submit format.
- `SN-Catalog-Get-Item` queries variable choices and UI policy actions with the `IN` operator (`questionIN`, `ui_policyIN`); it sent `question=IN` and `ui_policy=IN`.
- `SN-Catalog-Get-Item` names variable types as the instance's `question.type` choices do (for example `7` is `checkbox`, not `date`; `8` is `reference`, not `date_time`).

## 7.3.1 - 2026-12-23 (npm `next` first; `latest` moves when promoted)

7.3.0 was tagged but never published to npm, so this is the first published release with the 7.3.0 changes below. It is also the first release on npm, Docker and Homebrew whose macOS and Windows binaries are code-signed.

### Security

- Fixes a crash in 7.0.0 to 7.2.4. A crafted message of about 26 KB (nested `$serde_json::private::RawValue` strings) overflowed the stack and terminated the server (RUSTSEC-2026-0650). Over stdio one line was enough; over HTTP it needed a valid API token. `serde_json` is now 1.0.157 (which also fixes RUSTSEC-2026-0649 and RUSTSEC-2026-0659), and the yanked `serde` and `pin-project-lite` versions are replaced.

### Added

- `happy-platform-mcp-http healthcheck`: a health probe for containers that have no shell or `node`. It sends the authenticated `GET /health` over loopback using the server's `PORT`, `HAPPY_MCP_BIND_HOST` and `HAPPY_MCP_API_TOKEN`, and exits 0 for `200`, else 1. The native image declares it as its `HEALTHCHECK`, and `docker-compose.yml` uses it. A Kubernetes `exec` probe that ran `node` must call it instead (see [Migrating to 7.0](docs/MIGRATING_TO_7.md)).
- `SN-Aggregate` (read-only): counts, sums, averages, minimums and maximums over a table, optionally grouped (`group_by`, `having`, `order_by`, `display_value`), through the Aggregate API (`GET /api/now/stats/{table}`). It returns JSON with numbers instead of the API's decimal strings, for both grouped (array) and ungrouped answers, so a model does not write a `GlideAggregate` background script for a number. Adds `PinnedClient::aggregate`.
- `SN-Upsert-Records`: create or update a JSON manifest of records by key fields, so deploys do not need a hand-rolled GlideRecord upsert. Every key field must be present and non-empty (else the call is refused before any request); each record is looked up on all key fields (no match creates, one updates only the fields that differ, more than one is refused as ambiguous); values for reference fields must be sys_ids that exist in the referenced table, with inherited reference fields read through the `super_class` chain (a display string such as `ux_data_broker` is refused with the field and table); a match owned by another application scope is refused unless `allow_cross_scope` is true; `dry_run` returns the plan; key and written fields must be real table columns; a row counts as the match only when its key text is identical (not merely equal ignoring case or trailing spaces); one refused record refuses the whole call with no writes. After writing it reports, per record, whether a `sys_update_xml` row exists in the user's current update set (`captured`, `not_captured`, `not_tracked`, `unverified`). Adds `ServiceNowClient::get_session_context` (current update set and application scope from one picker session). Limits: 100 records and 8 key fields per call.
- Release: the Windows binaries (`x86_64-pc-windows-msvc`) are Authenticode-signed with Azure Artifact Signing (account `happytech-signing`, certificate profile `happytech-public`) in the Windows build leg of `release.yml`, before `dist build` zips them, so the release zip, and the npm `win32-x64` package that is assembled from it, carry the signed files. The leg runs in the `release-signing` environment, which requires reviewer approval (so the Linux build legs, which share it, wait for approval too), and logs in to Azure with OIDC (`AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`). It fails if any of those secrets is missing, if signing fails, or if any `.exe` in the zip does not have a `Valid` signature.

### Fixed

- `SN-Create-Workflow` no longer ends in `Cannot read properties of undefined (reading 'length')` after it has created everything (#100). A valid call reports the sys_ids it created: the workflow, its version, every activity (by `id` or name) and every transition.
- `SN-Batch-Create` with `transaction: true` now deletes the records the call already created, in reverse order, when an operation fails (#104). The error keeps the 6.2.0 sentence and adds a best-effort rollback report: the failed operation, the sys_ids that were rolled back (`rolled_back`), any it could not delete (`rollback_failed`), and records it left alone (`not_rolled_back`). If the failed create itself ended with an unknown result (a 5xx or a timeout), `failed_operation` carries `"outcome": "unknown"` and a note: that record may exist on the instance. It never deletes a record whose operation supplied its own `sys_id` (directly or through a `${ref}`; reported with the reason "caller-supplied sys_id"), nor a record whose generated sys_id equals a sys_id any operation of the batch supplied, in any form (a string, or an object such as `{"value": ...}`) and compared without regard to case (it may have existed before the call; both go under `not_rolled_back`), never uses a sys_id that is not 32 lowercase hex characters in a delete, and deletes a sys_id returned twice only once. It is not a database transaction: a delete can fail, and the report says which. The 7.0 "Already created and not rolled back" error is gone.
- `SN-Batch-Create` rollback (follow-up to HAP-3509): when an operation supplied its own `sys_id` and the server answered with a different one, that response id (a string or an object such as `{"value": ...}`) is protected too, and a `sys_id` key in any letter case counts as supplied (every operation's supplied ids are collected before the first request, so an operation that never ran still protects the record it names), so another operation's record with the same id is not deleted; both go under `not_rolled_back`.
- `SN-Set-Current-Application` now also saves the scope as the ServiceNow user preference `apps.current_app` for the session user (#103). The picker call alone lasted only for the session, so a later session came back in the old scope. The preference is written only after the picker change is verified (otherwise `persistence.persisted` is false, "not attempted"). If several rows exist, the most recently updated one is updated by its sys_id and read back by that sys_id; if none exists it is inserted. The user needs write access to `sys_user_preference`. If the write or read-back fails, the result says the change is not verified.
- `--docs-only` now takes effect (#105): the server lists only the docs and no-instance tools (`SN-Register-Instance`, `SN-Docs-Families`, `SN-Docs-Status`, `SN-Docs-Sync`, `SN-Docs-Search`, `SN-Docs-Get`; 6 of 64), even when instance credentials are set. It also wins over `HAPPY_MCP_DOCS_ONLY=false`. 6.2.0 accepted the flag and ignored it.
- The stdio server answers a line that is not JSON with `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}` and keeps serving later lines (#102). rmcp drops such a line silently, so the stdio transport reads stdin through a small line filter (`hpm-protocol` `serve_io`). Valid JSON of the wrong shape still gets `-32600`, as before.
- `SN-Query-Table` rejects a missing `table_name` and a non-numeric `limit` such as `"abc"` with `-32602` (#101); 7.0 already did this, and the golden deviations pin it. A numeric string such as `"10"` is still accepted, as in 6.2.0; 6.2.1 rejects it.
- The npm launcher says what is wrong on an unsupported Linux system instead of printing only the loader's error: glibc older than 2.34, or a missing `libdbus-1.so.3` (with the package to install).
- `docker-compose.yml` runs the published 7.3.1 image (`nczitzer/happy-platform-mcp:7.3.1`) instead of building the 6.x Node `Dockerfile`, and its health check no longer needs `node`.
- Release: preflight fails a release tag (not a prerelease) when any version in `server.json` differs from the tag, before anything is built or published.
- `NODE_EXTRA_CA_CERTS` and `SSL_CERT_FILE` add private certificate authorities to the built-in roots, so TLS-inspecting proxies and private CAs work again. Only CA certificates are used: unlike 6.x, a self-signed server certificate listed directly does not work. Issue the server certificate from a separate CA and list that CA.
- A CA file with a `BEGIN CERTIFICATE` marker that does not start its own line now prints a warning instead of silently skipping that certificate.
- `TLS_GROUPS` works as in 6.2.1 for the groups 7.x supports.
- Bulk update and delete, upsert schema reads and update-set record selection no longer stop at a page that access controls left short or empty. Pages are sorted by `sys_id`, after any `ORDERBY` of your own. If a move or clone cannot read the whole selection, it now fails instead of acting on part of it.
- `SN-Upsert-Records` marks a write that timed out or got a 5xx with `"outcome": "unknown"`.
- A transactional `SN-Batch-Create` that is cancelled, or runs out of time between operations, now deletes the records it had already created. The rollback is limited to 120 s and lists anything it could not delete.

### Changed

- The default TLS key exchange also offers P-256 and P-384, after the ML-KEM and X25519 groups, so servers that accept only those curves can be reached.
- Support for 6.x ends when 7.x becomes npm `latest`: you can still pin `happy-platform-mcp@6`, but it gets no more fixes, security fixes included (see [SECURITY.md](SECURITY.md#supported-versions)).

## 7.3.1-rc.2 - 2026-12-23 (GitHub prerelease only: proves Windows signing in CI; npm, image and MCP registry are not published)

### Changed

- Release candidate of 7.3.1, with the changes listed under 7.3.1.

## 6.2.1 - 2026-12-12 (Node 6.x patch; npm `latest` while 6.x still owns it)

### Fixed

- `SN-Create-Workflow` no longer throws `TypeError: Cannot read properties of undefined (reading 'length')` after creating the workflow (#100). The handler now reads what `createCompleteWorkflow` returns and reports the workflow sys_id, the version sys_id, the activity sys_ids (by activity key) and the transition sys_ids. Before, a successful create looked like a failure and a retry made a duplicate workflow.
- `SN-Query-Table` validates its arguments (#101). A missing or non-string `table_name`, or a non-number `limit`/`offset`, is answered with JSON-RPC `-32602` (`missing required property: table_name`, `argument /limit must be of type number`) before any request is sent. Before, a call without `table_name` queried `/api/now/table/undefined`.
- stdio: a line that is not JSON now gets `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}` and the server keeps serving later lines (#102). Before, the client got no reply. A line that is JSON but not a JSON-RPC message is still dropped.
- `SN-Set-Current-Application` now persists the scope (#103). The application picker only changes the current UI session, so the tool also writes the session user's `apps.current_app` user preference (`sys_user_preference`; updated if it exists, otherwise inserted, value = the app sys_id) and reads it back. If the preference cannot be saved the tool returns an error that says the scope applies to this session only. If duplicate preference rows exist, the newest (`sys_updated_on`) is updated and read back by its sys_id. Nothing is saved when the picker change could not be verified. The tool needs write access to `sys_user_preference`. The Table API write was tested against a local fake, not a live instance.
- `SN-Batch-Create` no longer leaves partial data behind in `transaction` mode (#104). On the first failure it deletes the records this call already created, newest first, and reports the failed operation, the rolled-back sys_ids and any sys_ids it could not delete. This is a best-effort rollback, not a transaction: the Table API has no multi-record transaction, and a record changed or removed in the meantime can fail to delete. A record whose data supplied a `sys_id` (directly or through a `${ref}`) is never deleted, because it may have existed before the call; it is listed under `not_rolled_back`. A response `sys_id` that is not a valid sys_id is never sent in a DELETE, and a sys_id is deleted at most once. The `sys_id` key is matched case-insensitively, and a record whose generated sys_id equals a sys_id any operation of the batch supplied (the failed one included; compared case-insensitively; as a string, `{value}` or display-value object) is left alone too. If the failed create itself ended with an unknown result (a 5xx, 408, timeout or dropped connection), `failed_operation` carries `"outcome": "unknown"` and a note that the record may exist; a definite failure (for example a 4xx) carries no marker. A sys_id the instance returned for an operation that supplied its own `sys_id` is protected too, even when a later operation returns the same id, and supplied ids are collected for the whole batch before the first write, at any nesting depth (an explicit-stack walk, no recursion). A batch whose data cannot be walked or serialized (nesting deep enough to overflow the stack) is refused with nothing written. The tool description and `transaction` parameter no longer say "transactional" or "all-or-nothing".
- `--docs-only` works (#105). The flag was accepted and ignored; it now starts the server with only the docs tools, even when instance credentials are in the environment and even with `HAPPY_MCP_DOCS_ONLY=false`. The server lists six tools: `SN-Register-Instance`, `SN-Docs-Families`, `SN-Docs-Status`, `SN-Docs-Sync`, `SN-Docs-Search`, `SN-Docs-Get`. As before, the flag is accepted only as the sole argument.

### Client-visible behavior changes

- `SN-Query-Table` now rejects a string `limit` such as `"10"` with `-32602`; 6.2.0 accepted it.
- A blank stdio line now gets the `-32700` parse-error reply.
- `SN-Set-Current-Application` makes extra requests (user lookup, `sys_user_preference` read, write and read-back) and needs write access to `sys_user_preference` for the session user; without it the tool reports the scope as session-only, as an error.
- A failed `SN-Batch-Create` in `transaction` mode deletes records and returns the rollback report with `isError`. `failed_operation` carries `outcome: "unknown"` plus a note when the failed create may still have succeeded (5xx, 408, timeout, dropped connection); a definite failure carries no marker.
- `--docs-only` applies only to the `happy-platform-mcp` CLI (`src/cli.js`), not to the Docker image's `src/server.js`.

## 7.3.1-rc.1 - 2026-12-03 (GitHub prerelease only: carries HAP-3288 ML-KEM-1024 outbound TLS so downstream repos can pin a tag; npm, image and MCP registry are not published)

### Changed

- Outbound TLS offers the ML-KEM-1024 key exchange (HAP-3288, #138): `reqwest` uses rustls with the aws-lc-rs provider and the key-exchange groups `MLKEM1024`, `X25519MLKEM768`, `X25519` (new crate `hpm-tls`), and the Node entry points preload `src/tls-groups.js`. The code is `0aa815e1` of `main`; this tag only changes the version.

## 7.3.0 - 2026-12-01 (tagged but never published: no npm package, image or GitHub Release; use 7.3.1)

### Added

- `SN-Bulk-Update` and `SN-Bulk-Delete`: change or delete every record an encoded query matches, so a model does not have to write a background script for "update/delete all records where ...". They are two-step. A dry run (the default, `dry_run: true`) counts the matches, shows up to 5 of them and prints the call that applies the change; it writes nothing. A real run (`dry_run: false`) must pass `expected_count`: the server counts again and refuses, writing nothing, if the count differs, and it also refuses if the records it reads do not number exactly `expected_count`. At most 1000 records per call; a query that matches more is refused. All matching `sys_id`s are read before the first write, and records are then changed one at a time with progress notifications. There is no rollback: with `stop_on_error` or after a cancel, the result lists the records already changed, and you should run a dry run again rather than re-run the call. `SN-Bulk-Delete` is marked destructive. `tools/list` now has 62 tools; the 60 from 6.2.0 are unchanged apart from the description changes below. Tool text only; ships on npm `next`.

### Changed

- The descriptions of `SN-Batch-Create`, `SN-Batch-Update` and `SN-Execute-Background-Script` now say what the batch and bulk tools take (at most 100 explicit records; `SN-Batch-Update` for different data per `sys_id`; `SN-Bulk-Update` for one change over a query) and point models to them instead of a background script for creating, updating or deleting records. The background script tool stays the choice for logic the other tools cannot express.

### Fixed

- Release: the `announce` job of `release.yml` now runs for a prerelease tag. It still requires `host` and `custom-release-supply-chain` to succeed, and each of `custom-publish-npm` / `custom-publish-image` to succeed or to have been skipped by the prerelease rule (`announcement_is_prerelease && !publish_prereleases`, the same condition those jobs use); any other skip, a failure or a cancellation still blocks it. Before, the by-design skip of the publish jobs also skipped `announce`, so a prerelease (for example `v7.2.5-rc.1`) stayed a draft GitHub release. The fix is in `scripts/release/gen-dist-ci.sh`; `release.yml` is regenerated.

## 7.2.5-rc.1 - 2026-11-30 (GitHub prerelease only: proves macOS signing in CI; npm, image and MCP registry are not published)

### Added

- Release: the macOS binaries (`aarch64-apple-darwin`, `x86_64-apple-darwin`) are signed with the Developer ID Application certificate (hardened runtime, secure timestamp) and notarised by Apple in the Release workflow, so the macOS signing gate in `promote.yml` can pass. The signing logic is `scripts/release/sign-macos.sh`, wired into the generated `release.yml` by `scripts/release/gen-dist-ci.sh`. Bare binaries cannot be stapled; Gatekeeper checks the ticket online.
- Release: the macOS build legs of `release.yml` now run in the `release` environment (it holds the Apple signing secrets), so they wait for the environment reviewer's approval before they start. That is an additional approval round on a release run: first the macOS builds, then `custom-release-supply-chain` (and its signing), then `custom-publish-npm` and `custom-publish-image` together. Other targets stay in `release-signing` and need no approval. Notarisation can take a long time (the step polls up to 60 minutes), so approve and let it run.

## 7.2.4 - 2026-11-28 (npm `next` first; `latest` moves when promoted)

### Changed

- `hpm-protocol`: a POST body is now admitted before it is read, and the memory a request can hold is bounded. After authentication, and before the first body byte is read, the listener checks these `HttpLimits`: `max_inflight_bodies_per_principal` (default 8; the next body from that principal is refused `429` with `Retry-After: 1`), `max_inflight_body_bytes` (default 256 MiB across all principals; a body reserves its declared `Content-Length`, or `max_json_bytes` when none is declared, and one that does not fit is refused `503` with `Retry-After: 1`), a per-principal share of that budget (`max(max_json_bytes, max_inflight_body_bytes / 8)`, not separately configurable; a principal over it is refused `429`, so one principal cannot fill the budget, and at least eight principals are needed to do so), and `body_read_timeout` (default 30 s from the start of the read; the lower of it and `request_timeout` applies, and a body that has not arrived is answered `408`). Nothing queues while holding body memory: the reservation is returned when the request is handed to the MCP engine and its body has been consumed (for a `2026-07-28` request, when the engine has read the body, not when the tool call ends), or when the request fails. A declared length above `max_json_bytes` is answered `413` without a read. A legacy-session POST drops its parsed JSON before it waits for a POST slot or the session's writer, so queued requests hold only the raw body.
- `hpm-protocol`: a request that is still running after its body has been handed to the MCP engine is charged against the principal's share and the global budget for as long as its tool handler runs. The arguments of a call stay in memory for that time (the engine's parse, the handler's arguments and the dispatcher's audit copy), and the count slot alone did not bound them: with the defaults one principal could hold about 1.45 to 2.30 GiB of resident memory in 64 held calls (4 legacy sessions of 16; measured on a debug build), or keep adding calls by opening and closing sessions. The charge lives with the handler, not with the session or the HTTP response: it is held until the handler ends, whatever ends it (a response, a cancel, after which the handler stops, a panic), and it stays when the client disconnects or the session closes, because neither stops a running call (an explicit `notifications/cancelled` does). The estimate is `4 x body bytes + 448 x structural tokens`, clamped to the principal's share and the global budget, so a call that cannot fit is still admitted when it is that principal's only large one. It is deliberately on the high side for the densest bodies (within about 5% of the measured resident memory for 98,000 nested one-element arrays) and about 1.2 to 1.9 times the measured memory for batches of records, so with the default 32 MiB share about ten 85 KiB record batches are admitted at once and the next gets `429` until one finishes. A POST that would take a principal past its share is refused `429` with `Retry-After: 1` (`503` when the global budget is full); the count slot is still returned at handoff, so the cap is on bytes. A request whose charge is 64 KiB or less is not refused for lack of share (it is counted in it, but takes no bytes of the global budget), so a principal that holds its share with large calls can still ping, list tools and open sessions. Every request takes a small-call slot for as long as its handler runs, except the short methods, an explicit list (`ping`, `initialize`, `server/discover`, `tools/list`, `resources/list`, `prompts/list`, `resources/templates/list`, `subscriptions/listen`): `tools/call`, `resources/read`, `prompts/get` and any method an embedder serves all take one, because a handler can run for minutes. A cancelled request keeps its slot until its handler ends, even when the cancel arrives before the handler has started. The process-wide count is derived from existing limits, so no new `HttpLimits` field: `max(max_outstanding_requests, (max_inflight_body_bytes / principal share) x max_outstanding_requests_per_session)`, which is 128 at the defaults. It takes 8 principals (16 slots each) to fill it, as many as to fill the byte budget, so a few principals cannot lock all the others out. A principal may hold `maxOutstandingRequestsPerSession` of those (16 by default) and the process the derived count (128 by default): the next gets `429` (`503` when the process is full) with `Retry-After: 1`. So at the defaults the running small requests hold at most 8 MiB of charge in all, 1 MiB for one principal, whatever the number of sessions opened and abandoned; without the slots a loop that opened a session, started a call and closed it kept every handler running (600 of 600 in the measurement, still growing), and so did a Streamable client that posted a call and hung up (400 of 400); with them 16 run and the rest get `429`. A message that is not a request (a notification, a response) is not charged. The tool handler receives the call arguments by move rather than a copy, and the call's argument digest is computed once, before the handler runs. The dispatcher still keeps one copy for its audit record while the call runs; the estimate includes it.
- `hpm-protocol`: a body is scanned before it is parsed, and one with more than `max_json_nodes` structural tokens (`[`, `{`, `,` and `:` outside strings; default 100 000, override `maxJsonNodes`) is answered `413` `Request body too complex`. A small body made of many tiny values parses into a tree many times its size, which the body byte limits do not bound. Both the listener's parse and the engine's parse are bounded by this scan. Typical MCP requests have tens of tokens.
- `hpm-protocol`: `HttpLimits::validate` checks every limit (positive values, `max_inflight_body_bytes >= max_json_bytes`, `max_json_bytes <= u32::MAX`, `max_inflight_body_bytes <= u32::MAX`: the budget is counted in `u32` units, so a larger value is rejected, and the body budget also clamps its total to `u32::MAX` as a backstop so no charge is returned in a larger amount than it was taken). `with_overrides` uses it, and `HttpApp::with_authenticator` (hence `HttpApp::new`) now panics with `invalid HTTP limits: ...` on directly built limits that would have been refused as overrides. With the default `max_inflight_body_bytes` (256 MiB) this includes `max_json_bytes` above 256 MiB: raise `maxInflightBodyBytes` together with `maxJsonBytes`, or the app refuses to start. The override keys are `maxInflightBodiesPerPrincipal`, `maxInflightBodyBytes`, `bodyReadTimeoutMs` and `maxJsonNodes`. A poisoned body-budget lock no longer refuses requests or leaks a reservation. Normal clients are unaffected: a typical request is a few KiB and arrives at once.
- Remaining exposure: a body that declares a large `Content-Length` and then sends nothing keeps its reservation until `body_read_timeout`; a principal can hold at most its share of the budget that way. A running call holds its charge until its handler ends, so a principal's slow tools hold its share until they finish; a principal can hold at most its share in bodies being read and its share again in running calls, plus the small requests above. The memory used while a body is being processed can be several times its size (measured peak about 5x for a plain 8 MiB JSON string in a debug build), so lowering `maxJsonBytes` (MCP messages are small; 1 MiB is ample) lowers the worst case most.

### Security

- `hpm-protocol`: the failed-authentication throttle no longer refuses callers who present a valid token (GHSA-4g7m-379c-3qpw, CWE-645, high). Requests from one peer address were refused with `429` for the rest of a 60-second window after 10 failed attempts, before the token was looked at, so where clients share an address (a reverse proxy, a load balancer, NAT, Docker port publishing) one client's failures denied service to all of them. Now only a request that presents a token that does not validate is limited: past the budget it gets `429` instead of `401`; a request whose token validates is served; a request with no bearer credential (no `Authorization` header, another scheme, or an empty `Bearer`) is not counted and gets the usual `401` challenge even from a throttled address. The throttle is checked after the Host and Origin checks, so a foreign `Host` or `Origin` is answered `403` rather than `429` from a throttled address. The throttle therefore no longer limits the rate at which tokens can be tried; a token generated with `openssl rand -hex 32` does. Embedders: `AuthChallenge::credentials_missing` is the new non-counting 401; a custom `HttpAuthenticator` that answers a missing header with `unauthorized` keeps the old accounting for it. Count only credentials that could be guesses: an expired, revoked or disabled-principal credential should use a non-counting refusal (an `AuthChallenge` with `counts_as_failure: false` that keeps `error="invalid_token"`), or a client behind a locked shared address gets `429` instead of the `401` that makes it refresh its token. The authenticator now also runs for locked peers, so one that calls an identity provider per token must cache rejected tokens and bound its outbound calls. Releases 6.0.0 to 6.2.0 and 7.0.2 to 7.2.3 are affected; upgrade to 7.2.4.
- `hpm-protocol`: one authenticated principal could exhaust the server's memory through POST bodies and calls still running (GHSA-mr4c-9959-wvfh, CWE-400, medium). The request memory is now bounded per principal and per process, as described under Changed. Releases 7.0.2 to 7.2.3 are affected (the 6.x Node server is not); upgrade to 7.2.4.

## 7.2.3 - 2026-11-27 (npm `next` only; `latest` stays 6.2.0)

### Security

- `hpm-tools`: `servicenow://instance` no longer discloses the instance address or the account name (GHSA-cmrc-rrgj-4v7m, CWE-200, low). `instance_info` carried `url` (from `SERVICENOW_INSTANCE_URL`) and `username` (from `SERVICENOW_USERNAME`) in 6.2.0 and in every 7.x release up to 7.2.2, so any client allowed to read the resource learned both. `instance_info` is now always `{}`; the key stays so a client that reads it keeps working. This is a deliberate divergence from the 6.2.0 behaviour, recorded in `fixtures/compat-manifest.json` and `docs/MIGRATING_TO_7.md`. `crates/hpm-cli/tests/instance_resource_disclosure.rs` sets both variables and asserts neither value, nor `url`/`username`, is in the resource.

## 7.2.2 - 2026-11-25 (npm `next` only; `latest` stays 6.2.0)

### Fixed

- `hpm-protocol`: `tools/list` and `resources/list` now go through `Dispatcher::visible_tools` and `visible_resources` (the 7.2.0 seam), so `PolicyEngine::visible` filters them per caller. The handler listed the whole registry, so a multi-user principal that is allowed nothing still saw all 60 tools. Both lists admit the request first, as `call_tool` does, and fail with the same error class when admission fails (never the unfiltered list). With the single-user `AllowAll` policy the lists, and the `ttlMs`/`cacheScope` fields, are unchanged. `get_tool` stays unfiltered; `call_tool` decides.

## 7.2.1 - 2026-11-25 (npm `next` only; `latest` stays 6.2.0)

### Fixed

- `hpm-tools`/`hpm-core`: a connect-phase transport failure (DNS, TCP or TLS never completed, including a connect timeout) now ends a REST mutation as `NotSent`, as it already did for the `/sys.scripts.do` processor. It was `Unknown` because the REST error mapping dropped `TransportError::connect`. `TransportError::request_not_sent` is the one rule both paths use, and `ClientError::pre_send` carries it. A timeout or reset once connected, and every failure after the `sys_trigger` fallback inserted its trigger, stay `Unknown`.
- `hpm-tools`: the encoded-query analyser trims leading whitespace and control characters at the start of each condition and after the `OR`, `NQ`, `ORDERBY`, `ORDERBYDESC` and `GROUPBY` prefixes (any Unicode whitespace, `%20` and the other escapes through the decoded pass). ServiceNow trims them, so `" descriptionSTARTSWITHa"` and `"ORDERBY description"` filter and order by `description`; the analyser used to report no field for them, which let a field-based data-protection guard miss the condition. A non-empty condition whose field still cannot be read (`=1`, a raw `%20…` form) is now reported as unanalyzable (`*`) instead of being dropped. Empty conditions (`a=1^^b=2`) still add nothing.

## 7.2.0 - 2026-11-24 (npm `next` only; `latest` stays 6.2.0)

7.2.0 adds the seams an embedding application needs to run the server as a multi-user service: visible tool and resource lists, extended audit events, a data-protection tally, an admission limiter for calls, sessions and streams, list-changed notifications, per-principal `/instances`, and an inline fix-script mode. All additions are additive. In the stdio and single-user HTTP servers nothing changes: it has the same 60 tools as 7.1.0, with the same arguments and output. It is published to the npm `next` tag only; `latest` stays on 6.2.0.

### Added

- `hpm-tools`: `Dispatcher::visible_tools` and `visible_resources` list what a caller may see, in registry order, through `PolicyEngine::visible`. When the engine does not enforce (stdio, single-user HTTP) they return every registered item, so the lists do not change. They filter a listing only; `call_tool` still decides.
- `hpm-types`/`hpm-tools`: `AuditAux` and the provided `AuditSink` methods `begin_attempt_with`, `complete_with` and `record_with`. The dispatcher calls them at every audit site, with the request context, tool name, operations, validated arguments, a data-protection summary and the elapsed time. Their defaults delegate to `begin_attempt`, `complete` and `record`, so a sink that implements only those keeps working.
- `hpm-types`: `DpSummary`, `DpKind` and `DpTally`, plus `ProtectionContext::tally`, `with_state` and `state`. A protector records counts and rule ids in the call's tally; the dispatcher snapshots it for the audit aux. `with_state` attaches a typed value (for example a compiled rule set) to the pinned context.
- `hpm-types`/`hpm-tools`: admission limiter. `limits::AdmissionLimiter` (with `Admission`, `AdmissionKind`, `AdmissionPermit`, `LimitExceeded`) and `Dispatcher::with_admission_limiter`. The limiter runs once per tool call and resource read, after the policy `Allow` and before protection and the attempt row. The permit is held until the result is rendered. A refusal calls no handler, writes no attempt row, records an `Exceptional` audit event with the limit code, and answers `ToolError::RateLimited` (`RATE_LIMITED: <scope>`). Without a limiter nothing changes.
- `hpm-types`: `ToolError::RateLimited { scope, retry_after_secs }` (`ToolError` is `#[non_exhaustive]`, so this is not a breaking change).
- `hpm-protocol`: a tool call refused by the admission limiter renders `RATE_LIMITED: <scope>` with ` (retry after N s)` when the wait is known, as an `isError` result.
- `hpm-types`/`hpm-protocol`: public seam PS-2, list-changed. `hpm_types::policy::ListChangeSource` (`epoch`, `changed`) with `McpHandlerBuilder::list_changes`. When set, the server advertises `tools.listChanged` and `resources.listChanged`, a `2026-07-28` `subscriptions/listen` stream receives `notifications/tools/list_changed` and `notifications/resources/list_changed` for the categories it asked for, and every initialized legacy session (stdio, legacy SSE, `2025-*` Streamable HTTP) gets both. A session's push task ends when its peer closes. Without the call nothing is advertised and `subscriptions/listen` still answers `-32601`.
- `hpm-protocol`: public seam PS-3, per-principal `/instances`. `transport::PrincipalInstancesFn` and `HttpApp::with_principal_instances`: `GET /instances` calls it with the verified identity instead of the process-global `InstancesFn`. Unset, `/instances` is unchanged.
- `hpm-types`/`hpm-protocol`: public seam PS-7, session and stream admission. `transport::{SessionAdmission, StreamOpen, StreamKind, StreamPermit}` and `HttpApp::with_session_admission`: a legacy SSE session, a Streamable HTTP session, a session's standalone `GET` stream and a `2026-07-28` `subscriptions/listen` response each ask the admission first; a refusal answers `429` with `Retry-After` and `{"error":"RATE_LIMITED","scope":…}` and creates nothing, and the permit is dropped when the session or stream ends. Without the call nothing is checked. `hpm_types::limits` (shared with PS-6) adds `LimitExceeded`.
- `hpm-tools`: `families::FixScriptMode` (`File`, the default, or `Inline`; `#[non_exhaustive]`) and `FamilyDeps::with_fix_script_mode`. In `Inline` mode `SN-Create-Fix-Script`, the `sys_trigger` fallback of `SN-Execute-Background-Script` and the `SN-Set-Update-Set` fallback return the generated script text in the tool result and never touch the file system (no file, no directory); the outcome is unchanged and the `SN-Create-Fix-Script` description says the script is not written to a file. The default keeps today's behaviour: the file under `<working dir>/scripts`, with byte-identical output. `SingleUser::fix_script_mode` selects it in the single-user composition.

### Changed

- `hpm-tools`: the encoded-query analyser reports exact field names for operator-suffixed conditions. `descriptionLIKEx`, `short_descriptionSTARTSWITHx`, `priorityIN1,2` and `priorityNOT IN1,2` now give `description`, `short_description` and `priority` (they gave the whole token before). A condition whose field is followed by an uppercase run that starts no known operator (`u_Foo=1`) is reported as unanalyzable (`*`). No tool output changes: these fields only feed the policy and data-protection hooks, which allow everything in single-user mode.

## 7.1.0 - 2026-11-24 (npm `next` only; `latest` stays 6.2.0)

7.1.0 adds the enterprise authentication seam and stream expiry. There are no tool changes: it has the same 60 tools as 7.0.3. It is published to the npm `next` tag only; `latest` stays on 6.2.0.

### Added

- `hpm-protocol`: pluggable HTTP authentication seam. `transport::auth::HttpAuthenticator` (with `AuthRequest` and `AuthChallenge`) decides who a request is; `HttpApp::with_authenticator` plugs one in behind the unchanged front rules (failure limiter, Host/Origin checks, deadlines, connection caps, session-to-principal binding). An authenticator that returns protected-resource metadata gets an unauthenticated `GET /.well-known/oauth-protected-resource` route (RFC 9728). `HttpApp::new` keeps the single-user static bearer check, now `StaticBearerAuthenticator`; single-user behaviour is unchanged.
- `hpm-types`/`hpm-protocol`: streams end when the credential expires (threat T-K02). `VerifiedHttpIdentity` has an optional `expires_at` (set with `with_expires_at`); the authenticator includes its clock-skew allowance in it. A legacy SSE stream, a Streamable HTTP `GET` stream or a streaming `POST` response opened under an identity with an expiry ends cleanly at that time. A later request on the same session by the same principal with a newer token moves the deadline to the later expiry; requests from any other principal are still refused by the session binding and never extend it. Identities without an expiry, including the single-user static bearer, are unaffected.

### Security

- Bump `url` to 2.5.9 (RUSTSEC-2026-0592: stack overflow in `Url::origin()` on nested `blob:` URLs).
- Bump the transitive `cookie` (via `reqwest`'s cookie store) to 0.18.3 in `Cargo.lock` (RUSTSEC-2026-0594: private-cookie nonces can repeat after `fork()`; the server does not fork, so it was not exposed).

## 7.0.3 - 2026-11-15 (npm `next` first; `latest` stays 6.2.0 until a separate promotion)

7.0.3 has the same code as 7.0.2. It fixes the promotion workflow, which skipped every promotion step when the signing gate was waived, so 7.0.2 could not be promoted. 7.0.0 and 7.0.1 were tagged but never published: their release runs failed at the npm publish step. The stray, unverified Docker `7.0.0` and `7.0.1` tags are not supported.

7.0 is a rewrite of the server in Rust. It keeps the same 60 tools, tool names, arguments and normal output, the same instance registry and the same keychain service and account names as 6.2.0. Read [Migrating to 7.0](docs/MIGRATING_TO_7.md) before you upgrade.

### Upgrade guide (6.x → 7.0)

1. **Credentials saved by 6.x:** run `happy-platform-mcp instance credential bind <name>` once per instance. 7.0 sends a saved secret only to the address it is bound to, and does not send unbound secrets.
2. **`.env`:** only the `SERVICENOW_*` instance and credential keys and `HAPPY_MCP_API_TOKEN` are read from a `.env` file. Move any other setting (bind host, allowed hosts and origins, telemetry, `HAPPY_CONFIG_PATH`, `PORT`) to the real environment.
3. **Background scripts:** the `sys_trigger` fallback of `SN-Execute-Background-Script` is now opt-in (`allow_trigger_fallback: true` or `HAPPY_MCP_ALLOW_TRIGGER_FALLBACK=1`).
4. **Pinned installs:** `npx -y happy-platform-mcp@6` and Docker `:latest` stay on 6.x. Try 7.0 with `@next`, Docker `:next` (or the image digest), Homebrew or a release archive.

### Added

- `--version` / `-V` on all three binaries (6.2.0 answered "Unknown command", exit 2).

### Changed

- Rust implementation of the stdio and HTTP servers and the `happy-platform-mcp instance` commands. The three commands are the same as before: `happy-platform-mcp`, `servicenow-mcp-server` and `happy-platform-mcp-http`.
- Credentials are bound to the instance address they were saved for; two new errors, `CREDENTIAL_ORIGIN_UNBOUND` and `CREDENTIAL_ORIGIN_MISMATCH`, mean nothing was sent. `instance credential set` shows the target address and asks you to confirm.
- `tools/list` carries MCP annotations (such as `readOnlyHint`) on all 60 tools; one optional argument is added (`allow_trigger_fallback` on `SN-Execute-Background-Script`).
- A 408 or 5xx answer to a write, or a connection failure after the request left, reports "outcome unknown: do not retry; check the affected records first" instead of a plain failure. A client cancel stops the running REST request, and a cancelled request is never retried.
- `SN-Execute-Background-Script` with `scope` fails (`status: "scope_mismatch"`) when the script ran in another scope.
- `SN-Set-Update-Set` no longer writes a fix script or says the change is unavailable when the picker change was sent but could not be confirmed; fix scripts are written under the directory the server was started in.
- Encoded-query arguments (record numbers, user and group names and similar) refuse `^` and control characters before anything is sent.
- `SN-Get-ATF-Results` and `SN-Run-ATF-Test` add `failing_steps` and `failure_message` for failed tests.
- Stricter `table_name` and `sys_id` checks on the generic record tools; the instance URL shown by `servicenow://instance` never includes a login part.
- `SN-Batch-Create` documents that `transaction` is not all-or-nothing (behaviour unchanged) and its error lists the records that stay created.
- Telemetry (still off by default) counts only tool names the server knows; an override URL must be https (or http to the local machine).
- Protocol: an unknown resource URI answers `-32602` with `data.uri` (6.2.0 answered `-32603`); JSON-RPC batches are refused with `-32600`; an unknown session id answers HTTP 404; HTTP connections that never authenticate are closed after 10 seconds and limited per remote address.

### Fixed

- `SN-Create-Workflow` refuses numeric `from` and `to` transition endpoints up front (invalid params) instead of writing seven records and crashing.

### Removed

- `script-sync.js` (never a tool; nothing called it). Stay on 6.x if you used it directly.
- The `✅ Loaded metadata …` and per-request `📋 Tool list requested…` stderr lines.

### Distribution

- Native binaries for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` and `x86_64-pc-windows-msvc`, built once and attached to the GitHub Release as `happy-platform-mcp-<target>.tar.xz` (`.zip` on Windows) with `.sha256` files.
- npm: the existing `happy-platform-mcp` package becomes a launcher for per-platform packages `@happy-technologies/happy-platform-mcp-{darwin-arm64,darwin-x64,linux-x64-gnu,linux-arm64-gnu,win32-x64}`; published on the `next` dist-tag.
- Homebrew: `brew install happy-technologies-llc/tap/happy-platform-mcp`.
- Docker: `nczitzer/happy-platform-mcp` tags `7.0.3` and `next` and a digest, on a glibc base image; `latest`, `7` and `7.0` are not moved until promotion.
- Linux builds are glibc only (no musl or Alpine) and need `libdbus-1` for the keychain. The preview binaries are not signed or notarised yet; signing is added before promotion to `latest`.
- Each release carries `SHA256SUMS` with a keyless signature, a CycloneDX SBOM and build provenance; see [Verifying releases](docs/VERIFYING_RELEASES.md). Verify a download, pinned to the signing workflow and tag:

```bash
cosign verify-blob SHA256SUMS --bundle SHA256SUMS.sigstore.json \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-identity 'https://github.com/Happy-Technologies-LLC/happy-platform-mcp/.github/workflows/release-supply-chain.yml@refs/tags/v7.0.3'
sha256sum -c --ignore-missing SHA256SUMS
gh attestation verify happy-platform-mcp-x86_64-unknown-linux-gnu.tar.xz \
  --repo Happy-Technologies-LLC/happy-platform-mcp \
  --signer-workflow Happy-Technologies-LLC/happy-platform-mcp/.github/workflows/release-supply-chain.yml \
  --source-ref refs/tags/v7.0.3 --deny-self-hosted-runners
```

## 6.2.0 - 2026-11-02

### Added

- Opt-in, anonymous usage telemetry (`HAPPY_MCP_TELEMETRY=on`, off by default). Counts tool calls by tool name and posts them with the package version, transport, Node major version and OS platform every 10 minutes and at exit to `https://build01-lab.tail0490c9.ts.net:10000/api/mcp/telemetry`. No instance URLs, usernames, arguments, results or hostnames. Collector override: `HAPPY_MCP_TELEMETRY_URL`. Payload documented in the README; the dependency-free collector (no IPs or headers stored) is in `collector/`.
- "Who is using Happy MCP" issue template and README table, plus an issue chooser that points questions to GitHub Discussions.
- One-line pointer to release notes and security advisories (https://happy-tech.biz/mcp) after `instance add` succeeds and at server start, on stderr.

### Changed

- The CI and publish `npm audit` gates now check production dependencies only (`--omit=dev`); the weekly security-patch workflow still scans the full tree, development tools included.

## 6.1.0 - 2026-10-26

### Added

- Five ATF tools on the ServiceNow CI/CD REST API (`sn_cicd`, plugin `com.glide.continuousdelivery`): `SN-Run-ATF-Test` and `SN-Run-ATF-Suite` (by sys_id or name; wait with bounded polling and progress notifications, or return a progress id), `SN-Get-CICD-Progress`, `SN-Get-ATF-Results`, and `SN-Get-ATF-Test-Logs` (optional bounded regex filter). Errors name the missing plugin (`CICD_PLUGIN_INACTIVE`), role (`CICD_ROLE_MISSING`, `sn_cicd.sys_ci_automation`), or a disabled ATF runner (`ATF_RUNNER_DISABLED`, property `sn_atf.runner.enabled`). Run tools execute tests on the instance.

### Changed

- `SN-Execute-Background-Script` now runs scripts through the `/sys.scripts.do` processor (the Scripts - Background page) as the authenticated user, the way `now-sdk exec` does. It returns parsed output and errors, the scope the script ran in, and links to its Script Execution History record and rollback context. New parameters: `record_for_rollback` (default `true`), so a run's record changes can be rolled back, and `scope` (`global`, an application scope name, or sys_id). `description` is recorded as a reason comment on the execution history. The script is sent once and never retried. The `sys_trigger` job is used only when the processor provably did not run the script (401/403/404, a login page, a `not authorized` refusal, or a connection refused before sending), and never for a non-global scope. A timeout, 5xx, or unrecognized response reports an unknown outcome and points to Script Execution History instead of re-running. `wait: false` keeps the previous fire-and-forget `sys_trigger` behavior. Requires the admin role.

### Security

- Update dependencies for new advisories: MCP SDK 1.32.2 (bundled), Hono 4.13.14 ([GHSA-5r4p-p66f-jhc7](https://github.com/advisories/GHSA-5r4p-p66f-jhc7)), fast-uri 3.1.9, ip-address 10.7.5, body-parser 2.4.0 ([GHSA-27r3-jxmh-p828](https://github.com/advisories/GHSA-27r3-jxmh-p828)), follow-redirects 1.16.2 ([GHSA-q3jh-wrc6-jgq8](https://github.com/advisories/GHSA-q3jh-wrc6-jgq8), [GHSA-8r9p-f939-6h3c](https://github.com/advisories/GHSA-8r9p-f939-6h3c)), and Zod 4.6.7 ([GHSA-mrhx-c7xc-m3w5](https://github.com/advisories/GHSA-mrhx-c7xc-m3w5)). Hono, fast-uri, ip-address, body-parser and Zod ship inside the npm tarball through the bundled SDK, so users need this release to receive the fixes.

## 6.0.2 - 2026-10-07

### Fixed

- MCP clients now see the server as `happy-platform-mcp` with the installed package version; it previously reported `servicenow-server` 2.0.0.

## 6.0.1 - 2026-10-07

### Fixed

- `SN-Get-Current-Update-Set` reads the update-set picker; the `/api/now/ui/preferences/sys_update_set` endpoint it used answers HTTP 400 on current instances.
- `SN-Set-Update-Set` reads the picker back after the write, in the same UI session, and only reports success when the change took effect, including the previous update set. The choice is stored as a user preference, so later calls see it. An unverified change is never reported as success: the tool falls back to the manual fix script. The unverified scheduled-job (`sys_trigger`) fallback is removed, and an invalid `update_set_sys_id` is rejected before any request (previously it was interpolated into the record URL).
- `SN-Set-Current-Application` accepts `global` for the Global scope, reads the previous scope and verifies the change through the picker in the same session, and returns an MCP error when the change fails or cannot be verified. Its non-fatal warning now goes to stderr instead of the stdio protocol stream.
- `SN-Batch-Create` (`transaction: false`) and `SN-Batch-Update` (`stop_on_error: false`) report `success: false` and an MCP error when any operation failed; previously a batch that kept going past failures reported success.

## 6.0.0 - 2026-10-07

### Upgrade guide (5.x → 6.0)

1. **HTTP/SSE:** generate a token (`openssl rand -hex 32`), set `HAPPY_MCP_API_TOKEN` on the server, and send `Authorization: Bearer <token>` from every HTTP client, probe and health check. Set `HAPPY_MCP_ALLOWED_HOSTS` (and `HAPPY_MCP_ALLOWED_ORIGINS` for browser clients) when clients reach the server through a container port, proxy or other hostname. Stdio users need no change.
2. **Sign in again:** authorization-code refresh tokens are now bound to the OAuth identity; each instance prompts for browser sign-in once after upgrading.
3. **External identity providers:** list their origins in `SERVICENOW_OAUTH_TRUSTED_ORIGINS` for both the server and the `happy-platform-mcp instance` CLI.
4. **Docs:** remove `GITHUB_TOKEN`/`docs.githubToken` docs settings and re-run docs sync; old caches are discarded.
5. **Tool inputs:** rename fix scripts that don't match the new name rules, and split batch/workflow/update-set calls that exceed the new limits.

This release resolves security issue #67 (all 33 findings). The supported HTTP deployment is one trusted operator; shared multi-user hosting is not supported.

### Breaking

- The HTTP/SSE transport now requires `HAPPY_MCP_API_TOKEN` for every listener, loopback and embedded `createHttpApp` use included. The token must be 32 random bytes encoded as 64 hex characters (`openssl rand -hex 32`) or 43 base64url characters; startup or app creation fails when it's missing or malformed. Stdio is unchanged.
- `/health`, `/instances`, `GET /mcp` and `POST /mcp` all require `Authorization: Bearer <token>`. Update curl scripts, monitoring probes, Docker and Kubernetes health checks, and MCP SSE clients (both the event stream and message POSTs). The Docker image now listens on `0.0.0.0` inside the container and authenticates its `HEALTHCHECK`. `docker-compose.yml` requires the token, publishes on `127.0.0.1:3000` and authenticates its health check.
- `Host` must name the listener or match `HAPPY_MCP_ALLOWED_HOSTS`, and a present `Origin` must exactly match `HAPPY_MCP_ALLOWED_ORIGINS`. Containers and reverse proxies must list the authority clients use, for example `HAPPY_MCP_ALLOWED_HOSTS=localhost:3000,127.0.0.1:3000`.
- `validateHttpTransportSecurity` is removed from `src/http-server.js`. Use `loadHttpSecurityConfig(env)` and pass `apiToken`, `allowedHosts` and `allowedOrigins` to `createHttpApp`.
- The supported HTTP deployment is one trusted operator. Shared multi-user hosting behind one server or token is unsupported; ServiceNow ACLs remain the authority for what the configured accounts can do.
- **Input limits.** `SN-Batch-Create`/`SN-Batch-Update`: at most 100 operations, `data` an object of at most 64 KiB as JSON, valid table names, `save_as` matching `^[A-Za-z_][A-Za-z0-9_]{0,63}$`, update `sys_id` 32 lowercase hex characters. `SN-Create-Workflow`: at most 100 activities and 200 transitions, names ≤255 characters, script/condition fields ≤256 KiB, whole input ≤4 MiB, and a valid `table`. `SN-Move-Records-To-Update-Set`: target and record IDs must be 32-character lowercase hex sys_ids, at most 200 record IDs, `time_range` in `YYYY-MM-DD HH:MM:SS`, and `source_update_set` without `^`/control characters; time-range moves and `SN-Clone-Update-Set` fail before any write when more than 10,000 records match. `SN-Clone-Update-Set` fetches all source records before creating the clone. Batch references now replace every occurrence of a saved `${name}` (previously only the first), and still leave unknown or later names literal. `ServiceNowClient` rejects non-`http(s)` instance URLs and URLs with credentials, query or fragment, and trims all trailing slashes.
- **Batch and workflow references.** `SN-Batch-Create` rejects duplicate `save_as` names and the reserved names `__proto__`, `constructor`, `prototype` and `operation_N`; returned `sys_ids`/`activity_sys_ids` are null-prototype objects. `SN-Create-Workflow` transition `from`/`to` and `start_activity` strings must name a declared activity `id`, a unique activity `name`, or an existing activity sys_id (validated before any write); names are now resolved to the created activity sys_ids, and numeric indexes resolve correctly even when activities declare an `id`.
- **Breaking:** docs requests no longer send `GITHUB_TOKEN` or `docs.githubToken`. Remove these settings; authenticated docs retrieval is not supported. Existing local docs caches are discarded on first open and must be re-synced.

### Security

- Windows browser sign-in launches the default browser through the shell URL handler (`rundll32.exe url.dll,FileProtocolHandler <url>`, no shell, URL as one argument); `explorer.exe <url>` silently opened nothing on native Windows. The opener now only hands `http(s)` URLs to any OS handler. A `windows-latest` CI job runs the real sign-in through the system browser against a loopback fake IdP (VULN-004).
- ServiceNow docs tools (VULN-013, -014, -015, -016, -017) only fetch from `raw.githubusercontent.com/ServiceNow/ServiceNowDocs`, reject redirects, and only accept families and branches listed in its `main/llms.txt`. Document paths and sync links are validated before any cache lookup or request. Responses are streamed under size, line, aggregate and time limits, HTTP errors no longer echo response bodies, and cached documents are tied to the branch they came from.
- Compare the bearer token in constant time and reject missing, duplicate or malformed `Authorization` headers before routing, body parsing or session setup. After 10 failed attempts from one peer within a minute, that peer receives `429` with `Retry-After`, even with the right token. The budget is in-process with bounded state, so it resets on restart and isn't shared between processes. Behind a proxy or Docker port publishing, clients can share one address and therefore one budget, so restrict access and rate-limit at the proxy.
- Validate `Host` and `Origin` before parsing or allocating anything (DNS-rebinding protection). `null`, wildcard, malformed and duplicate values are rejected, and `X-Forwarded-*`/`Forwarded` headers are never trusted.
- Bound the SSE lifecycle: 16 pending and 32 active sessions; 30-second setup, 30-minute idle and 12-hour lifetime limits; 8 MiB JSON bodies; one POST at a time per session with up to 8 queued; 8 concurrent POSTs per process; and 16 unanswered JSON-RPC requests per session and 64 per process. A cancelled request keeps its slot until its handler finishes, and its late result is discarded. `HEAD /mcp` is answered with `405` instead of opening a session. Cleanup is registered before setup awaits, so a client that disconnects mid-setup can't leave a ghost session. Unknown or closed session IDs are refused before the SDK sees them, and `src/server.js` closes every session on `SIGTERM`/`SIGINT`.
- Pin MCP SDK 1.32.1 and Axios 1.20.0, refresh affected transitive dependencies, and retain only development-tool overrides. The bundled SDK now supports Hono 2 natively, without a prepack manifest rewrite.
- Restrict npm releases to an explicit runtime, configuration-example, documentation, asset, and consumer-verification allow-list. Docker installs production dependencies from the committed lockfile instead of re-resolving versions.
- Bind persisted authorization-code refresh tokens to the OAuth identity they were issued for: a versioned `identity-v1-<sha256>` key over the local OS user, canonical instance URL, OAuth client ID, and effective authorize/token endpoints, instead of the mutable instance name. Same-named or renamed instances can no longer retrieve or send another identity's refresh token. **Upgrade note:** legacy name-keyed entries are never read or migrated; each authorization-code instance prompts for browser sign-in once, after which the legacy entry is deleted. `instance remove` and identity-changing `instance update` (URL, client ID, authorize/token URL) clear the affected identity and legacy entries from both the OS keychain and the file token store (whichever the server selected; the file store is skipped on Windows only when its directory is absent), print the stores cleaned, and stop before changing the registry if either store reports an error. Hand edits to the registry file do not clean tokens.
- OAuth authorize/token endpoints must share the instance origin unless the operator lists the external IdP origin in `SERVICENOW_OAUTH_TRUSTED_ORIGINS` (comma-separated exact origins). The policy is enforced on registration (CLI and `SN-Register-Instance`), registry/environment load, and immediately before every token request; token requests never follow redirects. Registries that already point at an external IdP fail to load until its origin is approved — export the variable for both the server and the `happy-platform-mcp instance` CLI, which does not read `.env` (likewise any custom `XDG_CONFIG_HOME` used by the file token store).
- Token-request errors redact the authorization `code` and PKCE `code_verifier` from retained request bodies.
- Upgrade `@napi-rs/keyring` to 2.1: locked, denied or inaccessible keychains now raise errors instead of reporting a failed delete as "no entry", so `instance remove`/`update` and stored-credential deletion fail closed rather than reporting success with the token or secret retained. An unavailable keychain still stops `instance remove` (backend absence cannot be told apart from a locked store); the README documents the manual workaround.
- `SN-Set-Current-Application` and its UI-session client return and log only a redacted message, error code, and HTTP status; the raw Axios error (`original_error`, request config, headers) is no longer retained.
- Instance, OAuth endpoint, callback-path and trusted-origin URLs are capped at 4096 characters at registry load, environment fallback, `SN-Register-Instance`, the OAuth endpoint policy and direct `ServiceNowClient` construction; trailing-slash normalization uses linear scans instead of backtracking regexes, so long slash runs are rejected or normalized promptly while the instance origin and path prefix still bound credentialed requests.
- Bulk inputs are validated as a whole before the first ServiceNow write; update-set lookups use bounded `sys_idIN` chunks of at most 100 IDs and paginate instead of silently truncating at 1000/5000 records; batch `${name}` references resolve in one linear pass per operation. `SN-Natural-Language-Search` advertises a 2048-character `query` and logs only its length.
- Confine generated fix-script files to new direct children of `./scripts`, created with mode 0600 on POSIX (VULN-008). `SN-Create-Fix-Script` now rejects a `script_name` that is not 1-100 letters, digits, `.`, `_` or `-` starting with a letter or digit, or that is a Windows reserved device name (`CON`, `NUL`, `COM1`, `LPT1`, …). Every fix-script writer refuses a symlinked or non-directory `scripts` path and never follows or overwrites an existing target. **Breaking:** names containing spaces, path separators or other characters, and device names, must be renamed.
- Serialize update-set names and sys_ids as JavaScript string literals in the `SN-Set-Update-Set` `sys_trigger` and manual fix-script fallbacks, and keep caller/instance-supplied descriptions and names out of generated block comments; they appear only as data literals (`updateSetName`, `fixScriptMetadata`) (VULN-009, VULN-010).
- CI scans the full git history and the exact packed npm tarball (including bundled dependencies) with a pinned, checksum-verified gitleaks before merge and before npm publish. A `servicenow-env-credential` rule detects literal `SERVICENOW_PASSWORD`/`SERVICENOW_CLIENT_SECRET` values; only owner-confirmed rotated historical findings from #67 are baselined by exact fingerprint, so any new occurrence fails.
- `SN-Natural-Language-Search` parsing is now bounded. `parseNaturalLanguage()` rejects non-string queries (`TypeError`) and queries over 2048 characters (`RangeError`, exported as `MAX_NATURAL_LANGUAGE_QUERY_LENGTH`) before any parsing. The overlapping backtracking regexes, which took seconds for 2048-character inputs and grew cubically with length, are replaced by a single-pass tokenizer with linear-time pattern matching. Captured names, search terms and dates can no longer contain `^`, line breaks or other control characters, so a value cannot inject extra encoded-query conditions or `ORDERBY` clauses.
- Intentional natural-language parsing changes that come with the bounded parser: state words now produce valid conditions (`open` → `state=1^ORstate=2^ORstate=3`, `closed` → `state=7`, previously bare `1^OR…`/`7`); captured values end only at whole connector words (`assigned to John Andrews` is no longer cut at `And`); a value cannot be empty or start with `and`/`or`; matched text is removed where it matched rather than at its first occurrence; and `matchedPatterns[].pattern` is a stable pattern id (for example `priority-code`) instead of the regex source. Raw encoded queries are still passed through unchanged when no natural-language pattern matches.

### Changed

- Replace nodemon with the built-in Node.js watcher for `npm run dev`.
- Native SQLite indexing requires dependency install scripts. Use the supported npm 10/11 CI install policy; npm 12 blocks unapproved native install scripts by default and needs explicit operator approval before SQLite can load.

## 5.2.0 - 2026-08-28

### Added

- `SN-Execute-Background-Script` now captures and returns script output: `gs.info`/`gs.print` log lines are recovered from a bounded `syslog` window and returned as `logs`, the thrown error is surfaced on failure (previously swallowed by a bare `try`/`finally` with no `catch`), and three distinguishable outcomes (`completed`, `failed`, `timeout`) replace the old single success-looking response. A `wait: false` opt-out preserves fire-and-forget behavior.
- Per-request `progressToken` isolation via `AsyncLocalStorage` so concurrent tool calls (the project's own guidance recommends 5-10 at once) no longer collide on a shared client instance's token or progress counter.
- Process-level `unhandledRejection`/`uncaughtException` guards in all three entrypoints (`src/server.js`, `src/http-server.js`, `src/stdio-server.js`) via a shared `src/process-guards.js` — a single dropped notification can no longer terminate every concurrent session.

### Security

- Removed tracked ServiceNow credential material from `start-mcp.sh` and deleted the committed `.env.backup`; the startup script now fails closed when required configuration is absent.
- Resolved npm audit failures (brace-expansion, fast-uri, ip-address, js-yaml, hono) that were blocking the `security-audit` CI gate on every PR.

### Fixed

- `notifications/progress` payloads now conform to the MCP spec (`progressToken` required, `progress` numeric, text in `message`); spec-compliant clients like Cursor no longer reject them and drop the connection (#58).
- `server.notification()` rejections are now handled instead of becoming `unhandledRejection` process crashes (#50).
- `sys_trigger` `next_action` is now formatted as UTC instead of local time — scripts were scheduling ~2 hours out (one UTC offset) instead of ~1 second (#52).
- `getRecords()` now forwards `sysparm_offset` and `sysparm_order_by` to the Table API; pagination and sorting were silently ignored for all nine affected tool handlers (#55).
- Removed the false `execution_method` enum from `SN-Execute-Background-Script` — the handler never read it and the advertised `ui` path was dead code that always threw.

## 5.1.0 - 2026-07-27

### Added

- User-owned multi-instance registration with separate dev, test, and production profiles, `HAPPY_CONFIG_PATH` overrides, atomic registry writes, and migration from legacy package-local configuration.
- Interactive `happy-platform-mcp instance` commands for adding, listing, updating, testing, removing, migrating, and securely provisioning credentials.
- Basic, OAuth password, OAuth client-credentials, and public authorization-code registrations backed by operating-system keychain storage rather than registry JSON.
- Metadata-only `SN-Register-Instance` MCP setup support and immediate per-call routing to newly registered instances.

### Security

- Redacted credentials, authorization headers, newly issued OAuth tokens, keychain failures, and registration rollback diagnostics from errors and logs.
- Added strict authentication schemas, credential identity checks, serialized mutations, state-aware rollback, and fail-closed migration source validation.
- Treat empty or whitespace-only keychain values as missing credentials and prevent incomplete instance metadata from being persisted.
- Refreshed and constrained the development test dependency graph to patched globbing packages so release audits remain clean.

### Fixed

- Await asynchronous keychain operations before continuing registration or OAuth flows.
- Preserve canonical missing-path component order while retaining same-file and symlink-alias migration refusal.

## 5.0.0 - 2026-07-23

### Breaking changes

- Raised the minimum supported Node.js runtime from 18 to 20 for the patched HTTP adapter dependency.

### Added

- Optional per-call `instance` routing for every live ServiceNow operation except `SN-Set-Instance`, `SN-Get-Current-Instance`, and `SN-Docs-*`. Named routes use clients cached by instance name, preventing cross-instance and session-switch races without changing the session client's implicit target.

### Security

- Remediated npm advisories by pinning MCP SDK 1.29.0 and Axios 1.18.1, scoping the SDK's HTTP adapter to patched version 2.0.11, and refreshing affected transitive dependencies. `npm audit` now reports zero vulnerabilities.

## 4.0.0 - 2026-07-16

### Breaking changes

- HTTP/SSE deployments on a non-loopback `HAPPY_MCP_BIND_HOST` must set `HAPPY_MCP_API_TOKEN`; clients must send it in `Authorization: Bearer <token>`.

### Added

- Per-user OAuth `authorization_code` authentication with PKCE and a loopback callback. Refresh tokens are stored in the operating system keychain under the current OS user and instance name.

### Contributors

- Thanks to [@cbonitz8](https://github.com/cbonitz8) for the authorization-code OAuth implementation in PR #43.

## 3.3.0 - 2026-07-16

### Security

- HTTP transport now listens on loopback by default. A non-loopback `HAPPY_MCP_BIND_HOST` requires `HAPPY_MCP_API_TOKEN`.
- Each SSE connection now receives its own ServiceNow client, preventing instance and credential state from crossing sessions.

### Fixed

- ServiceNow REST failures now include the response body's message and detail.

### Dependencies

- Updated `express` to `5.2.1`, `form-data` to `4.0.6`, and `hono` to `4.12.30`.

### Contributors

- Thanks to [@OlmsteadNick](https://github.com/OlmsteadNick) for diagnosing and proposing the REST error detail improvement in #39 and PR #42.
- Thanks to [@dependabot](https://github.com/dependabot) for the dependency update alerts in PR #37 and PR #38.

## 3.2.3 - 2026-05-14

- Added env-only OAuth `client_credentials` support through `SERVICENOW_OAUTH_GRANT_TYPE`.
- Updated transitive dependencies: `hono` to `4.12.18` and `fast-uri` to `3.1.2`.
- Thanks to [@davidkarlsen](https://github.com/davidkarlsen) for contributing the OAuth grant-type support in PR #32.
