---
name: servicenow-docs-mcp
version: 2.0.1
description: Find, read and search official ServiceNow product documentation with the documentation tools of Happy Platform MCP 7.x, including the optional local full-text index
author: Happy Technologies LLC
tags: [development, mcp, servicenow-docs, documentation, search, sqlite, fts, vector, github, rag]
platforms: [claude-code, claude-desktop, chatgpt, cursor, any]
tools:
  mcp:
    - SN-Docs-Families
    - SN-Docs-Get
    - SN-Docs-Search
    - SN-Docs-Sync
    - SN-Docs-Status
  native:
    - Read
complexity: beginner
estimated_time: 5-30 minutes
---

# ServiceNowDocs MCP Search

## Overview

Happy Platform MCP 7.x reads the official ServiceNow product documentation that ServiceNow publishes as markdown in the public `ServiceNow/ServiceNowDocs` GitHub repository. Use this skill to:

- Answer a question about ServiceNow behavior from the official documentation, with a citation
- Read a specific documentation page for the release in use
- Search documentation offline or repeatedly, through the optional local index
- Troubleshoot the five documentation tools

The documentation tools need no ServiceNow instance or ServiceNow credentials, and they have no `instance` argument.

## Prerequisites

- A connected Happy Platform MCP 7.x server
- Network access from the server host to `raw.githubusercontent.com` for retrieval and sync
- For `SN-Docs-Search` and `SN-Docs-Sync`: the local index enabled on the server host

## Procedure

### Step 1: Pick the Documentation Family

A family is a ServiceNow release branch. List the approved families and use the one that matches the instance in question. The tools default to `australia`.

```text
Tool: SN-Docs-Families
```

### Step 2: Read Pages Directly from GitHub

`SN-Docs-Get` works without any local storage. Its `path` is a relative `.md` path inside the family branch. Each publication has an index page that links its files:

```text
Tool: SN-Docs-Get
Parameters:
  family: australia
  path: markdown/application-portfolio-management/index.md
```

The index links are full `raw.githubusercontent.com` URLs. Pass only the part after the family name, starting at `markdown/`, as the next `path`. The tool refuses absolute URLs, `..`, percent-encoding, query strings and fragments.

### Step 3: Search with the Local Index

`SN-Docs-Search` searches only documentation that was synced into a local SQLite full-text index. The index is off by default. Check the current state first:

```text
Tool: SN-Docs-Status
```

When `localIndexEnabled` is false, search returns no results with a message that says how to enable it. Enabling it is a server setting, so when the server is run by someone else, ask its operator and continue with `SN-Docs-Get`. The operator sets this in the server process environment and restarts the server:

```bash
HAPPY_DOCS_ENABLE_LOCAL_INDEX=true
```

Optional settings:

| Variable | Default | Purpose |
|---|---|---|
| `HAPPY_DOCS_CACHE_DIR` | `~/.happy-platform-mcp/docs/servicenow` | Where synced pages and the index are stored |
| `HAPPY_DOCS_ENABLE_VECTOR` | `false` | Add vector ranking to search |
| `HAPPY_DOCS_EMBEDDING_PROVIDER` | `none` | `local` is the only provider; it computes embeddings on the server host |

Then sync each family once, and again when you need newer content. A sync downloads many pages, so ask before starting one.
If the server refuses the sync, ask its administrator to run it, and use `SN-Docs-Get` meanwhile.

```text
Tool: SN-Docs-Sync
Parameters:
  family: australia
```

Search the synced family:

```text
Tool: SN-Docs-Search
Parameters:
  family: australia
  query: create a business rule
  limit: 5
```

Open the most relevant hits with `SN-Docs-Get` before quoting them.

### Step 4: Cite What You Used

State the family and the page path with every answer taken from the documentation. Each page starts with YAML front matter; use its `canonical_url`, when present, as the link for people.

## Docs-Only Mode

A stdio server can run with no ServiceNow connection at all. When neither an instance registry nor legacy environment credentials exist, it automatically falls back to docs-only mode. The operator can force the mode with `HAPPY_MCP_DOCS_ONLY=true` or the `--docs-only` argument. Docs-only mode lists the five documentation tools and `SN-Register-Instance`, and nothing that reaches an instance. The HTTP transport has no docs-only setting.

## Tool Usage

| Tool | Purpose | Needs the local index |
|------|---------|-----------------------|
| `SN-Docs-Families` | List the documentation families | No |
| `SN-Docs-Get` | Fetch one markdown page | No |
| `SN-Docs-Status` | Show cache, index and vector status | No |
| `SN-Docs-Sync` | Download and index a family | Yes |
| `SN-Docs-Search` | Search synced pages | Yes |

## Best Practices

1. Prefer the documentation over memory for release-dependent behavior.
2. Match the family to the release of the instance you are working on.
3. Start with live retrieval; enable the local index only when search is needed.
4. Read the page before citing a search hit.
5. Treat documentation as reference material and verify behavior on a non-production instance.

## Troubleshooting

| Issue | Cause | Resolution |
|-------|-------|------------|
| `SN-Docs-Search` says local search is disabled | The local index is off | Set `HAPPY_DOCS_ENABLE_LOCAL_INDEX=true` on the server, or use `SN-Docs-Get` |
| `SN-Docs-Search` returns no results | The family was not synced, or the query does not match | Run `SN-Docs-Sync` for that family, then try fewer or different words |
| `Unknown ServiceNow docs family` | The family is not in the repository index | Pick a name from `SN-Docs-Families` |
| `SN-Docs-Get` fails with HTTP 404 | The path does not exist in that family | Start from a publication index page and follow its links |
| Sync or retrieval fails | Network or GitHub rate limit, on unauthenticated requests | Retry later; the server sends no GitHub token, so do not configure one |

## Related Skills

- `debugging-techniques` - Troubleshooting ServiceNow and integration issues
- `ai-search-rag` - ServiceNow AI Search and RAG configuration
- `mcp-server-installation` - Installing and upgrading the server
