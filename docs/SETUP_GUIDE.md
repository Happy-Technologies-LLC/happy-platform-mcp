# ServiceNow MCP Server Setup Guide

## Install

```bash
# npm (needs Node.js 20 or newer)
npm install -g happy-platform-mcp

# or Homebrew
brew install happy-technologies-llc/tap/happy-platform-mcp
```

See [README: Install 7.x](../README.md#install-7x) for Docker, release archives and platform limits, and [Migrating to 7.0](MIGRATING_TO_7.md) if you are coming from 6.x.

## Two Server Modes

This MCP server can run in two different modes:

### 1. HTTP/SSE Mode (Port 3000) - For Claude Code & Testing
- **Command**: `happy-platform-mcp-http` (requires `HAPPY_MCP_API_TOKEN`)
- **Port**: 3000 (configurable via PORT env var)
- **Usage**: Claude Code integration, API testing, web-based access, for **one trusted operator**
- **Endpoint**: http://localhost:3000/mcp (every request needs `Authorization: Bearer <token>`)

### 2. STDIO Mode - For Claude Desktop App
- **Command**: `happy-platform-mcp`
- **Usage**: Claude Desktop app integration
- **No port required** (uses standard input/output)

## Configuration for Claude Desktop

Add to your Claude Desktop configuration (`~/Library/Application Support/Claude/claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "servicenow": {
      "command": "npx",
      "args": ["-y", "happy-platform-mcp"],
      "env": {
        "SERVICENOW_INSTANCE_URL": "https://your-instance.service-now.com",
        "SERVICENOW_USERNAME": "your-username",
        "SERVICENOW_PASSWORD": "your-password"
      }
    }
  }
}
```

## Configuration for Claude Code

The HTTP server runs on port 3000 and refuses to start without a bearer token:
```bash
export HAPPY_MCP_API_TOKEN="$(openssl rand -hex 32)"
happy-platform-mcp-http
```

Configure your MCP client to send `Authorization: Bearer <token>` on both the SSE `GET /mcp` request and the message `POST` requests.

## Running Both Simultaneously

You can run both servers at the same time:

1. **Terminal 1** - HTTP Server for Claude Code:
```bash
happy-platform-mcp-http
```

2. **Claude Desktop** - Will automatically start stdio server when needed

## Testing the Servers

### Test HTTP Server:
```bash
# Health check (401 without the bearer token)
curl -H "Authorization: Bearer $HAPPY_MCP_API_TOKEN" http://localhost:3000/health

# Test MCP endpoint (prints the endpoint event, then keepalive comments)
curl -N -H "Authorization: Bearer $HAPPY_MCP_API_TOKEN" http://localhost:3000/mcp
```

### Test STDIO Server:
```bash
# Run directly to see output
happy-platform-mcp
# Press Ctrl+C to exit
```

## Common Issues

1. **Port 3000 already in use**: Kill existing process:
```bash
pkill -f happy-platform-mcp-http
```

2. **Claude Desktop not connecting**:
- Restart Claude Desktop after updating config
- Check the path in config matches your actual path
- Ensure credentials in config are correct

3. **Both trying to use same port**:
- HTTP server uses port 3000
- STDIO server doesn't use any port
- They can run simultaneously without conflict

## Environment Variables

The stdio and HTTP servers read a `.env` file in the working directory, but only these keys: `SERVICENOW_INSTANCE`, `SERVICENOW_INSTANCE_URL`, `SERVICENOW_AUTH_TYPE`, `SERVICENOW_USERNAME`, `SERVICENOW_PASSWORD`, `SERVICENOW_CLIENT_ID`, `SERVICENOW_CLIENT_SECRET`, `SERVICENOW_OAUTH_GRANT_TYPE` and `HAPPY_MCP_API_TOKEN`. Set every other variable in the process environment (shell, MCP host `env` block, service manager or container). See [Migrating to 7.0, section 12](MIGRATING_TO_7.md#12-env-files-a-short-list-of-keys-is-loaded).

A `.env` file for a single instance:
```
SERVICENOW_INSTANCE_URL=https://your-instance.service-now.com
SERVICENOW_USERNAME=admin
SERVICENOW_PASSWORD=your-password
```

### HTTP transport security

The HTTP/SSE transport serves a single trusted operator; shared multi-user hosting is unsupported. Every HTTP listener, including loopback, requires `HAPPY_MCP_API_TOKEN`: 32 random bytes as 64 hex characters (or 43 base64url). Startup fails if it's missing or malformed. Stdio mode doesn't use it.

```bash
# Generate once and keep it out of version control
openssl rand -hex 32
```

The token may go in `.env`; set the optional variables in the process environment:

```
HAPPY_MCP_API_TOKEN=<64 hex characters from openssl rand -hex 32>
# Optional: listen beyond loopback (prefer a TLS reverse proxy)
HAPPY_MCP_BIND_HOST=127.0.0.1
# Optional: extra Host authorities, e.g. the public name your reverse proxy forwards
HAPPY_MCP_ALLOWED_HOSTS=mcp.example.com
# Optional: exact browser origins; unset rejects any request carrying Origin
HAPPY_MCP_ALLOWED_ORIGINS=https://console.example.com
```

`/health`, `/instances` and `/mcp` all require the bearer token. Requests whose `Host` doesn't name the listener or an approved authority, or whose `Origin` isn't approved, get `403`. Ten failed attempts from one address within a minute trigger `429`. See [HTTP Transport Security](../README.md#http-transport-security) for limits, reverse-proxy setup and client migration.

### OAuth Environment Variables (Optional)

For OAuth authentication via `.env` (single-instance fallback), add:
```
SERVICENOW_AUTH_TYPE=oauth
SERVICENOW_CLIENT_ID=your-oauth-client-id
SERVICENOW_CLIENT_SECRET=your-oauth-client-secret
```

For per-user Authorization Code with PKCE, configure a ServiceNow public client and add (the URL, redirect port and callback path must be in the process environment, not only in `.env`):
```
SERVICENOW_AUTH_TYPE=oauth
SERVICENOW_OAUTH_GRANT_TYPE=authorization_code
SERVICENOW_CLIENT_ID=your-public-client-id
SERVICENOW_OAUTH_AUTHORIZE_URL=https://your-instance.service-now.com/oauth_auth.do
SERVICENOW_OAUTH_TOKEN_URL=https://your-instance.service-now.com/oauth_token.do
SERVICENOW_OAUTH_REDIRECT_PORT=8202
SERVICENOW_OAUTH_CALLBACK_PATH=/callback
```

Register `http://127.0.0.1:8202/callback` as the public client's redirect URL. Do not set `SERVICENOW_CLIENT_SECRET` for a public client.

For multi-instance setups, configure OAuth per instance with `happy-platform-mcp instance add` instead. See [Multi-Instance Configuration](MULTI_INSTANCE_CONFIGURATION.md#oauth-authentication).

### Trusted external OAuth identity providers

Authorize and token URLs must be on the instance origin unless you approve an
external IdP origin in the environment (never in the registry). Set it for the
MCP server **and** export it in the shell that runs `happy-platform-mcp instance
…`; the CLI does not read `.env`, and a registry that uses an unapproved external
IdP fails to load for every CLI command, including `instance remove`:

```
export SERVICENOW_OAUTH_TRUSTED_ORIGINS=https://login.example.com
```

List exact comma-separated origins: HTTPS (loopback HTTP only for local
testing), no path, query, fragment, credentials, or wildcard. Malformed entries
fail closed. Approval is checked at configuration load/registration and again
immediately before each token request, and token requests never follow
redirects. Endpoints on an unapproved external origin are rejected before any
client secret, authorization code, or refresh token is sent.

### Reauthorization after upgrading

Refresh tokens are stored under an identity key derived from the local OS user,
canonical instance URL, OAuth client ID, and the effective authorize/token
endpoints — not the instance name. Tokens stored by earlier versions under
`<os-user>@<instance-name>` are never read or migrated: each authorization-code
instance opens the browser sign-in once after upgrading, and the old entry is
deleted once the new sign-in succeeds. Changing the instance URL, client ID, or
authorize/token URL is a new identity that signs in again. `instance remove` and
identity-changing `instance update` delete the previous identity's refresh token
from both the OS keychain and the file token store before changing the registry,
and stop if either store reports an error. When the server uses the file store
with a custom `XDG_CONFIG_HOME`, export the same value for the CLI. Unlock the
keychain before removing: a locked keychain may report a failed delete as "no
entry", and an unavailable keychain stops the command. Where no keychain works
(for example containers that block `keyctl`), delete the token files under
`$XDG_CONFIG_HOME/happy-platform-mcp/` and the registry entry by hand.

### Refresh-token storage

Authorization-code refresh tokens default to the OS keychain. Leave
`SERVICENOW_TOKEN_STORE` unset or set it to `keychain` (also the supported Windows
choice). An unavailable keychain fails rather than silently falling back to files.

On a trusted POSIX filesystem, explicitly opt in by adding this to the server
process environment:

```sh
SERVICENOW_TOKEN_STORE=file
```

Tokens are plaintext files at `$XDG_CONFIG_HOME/happy-platform-mcp/token-<sha256-hex>`
or `~/.config/happy-platform-mcp/token-<sha256-hex>` if XDG is unset, where the name is
the lowercase SHA-256 hex of the account key. Keys differing only by case therefore
never share a file on case-insensitive filesystems such as default macOS APFS. Older
`token-<account>` files are not read or migrated; authorize again (you may delete them).
If overriding XDG, use an absolute trusted directory. New storage is created private;
existing storage must already be owned by the current OS user with mode 0700, and
existing token files must be regular, singly linked, current-user-owned files with
mode 0600. Before creating any directory, every existing ancestor is resolved
(symlinked ancestors are followed) and checked: each must be a directory owned by the
current user or root and not group/world-writable unless sticky (like `/tmp`). The
error names the offending path; for example, a group-writable `~/.config` from umask
002 needs `chmod go-w ~/.config`. Missing intermediate directories are created one at
a time and re-checked. Unsafe symlinks, types, ownership and permissions are rejected;
permission/setup failures are not ignored. Inspect any existing directory and its
contents before manually making it private. Do not select file storage on
shared/network filesystems with untrusted ownership or ACL policies.
Windows is rejected because POSIX chmod cannot establish private Windows ACLs.

This opt-in trades keychain isolation for access by every process of the same OS
user. Exclude token storage from shared/cloud backups and version control, or
encrypt and restrict backups as secrets. No token migration occurs when switching
stores; authorize again. Instance passwords/client secrets still use the keychain.

Unique exclusive temporary files (0600) and atomic same-directory rename protect
complete file replacement during concurrent writes, not cross-process OAuth
refresh-token rotation or power-loss durability. Run only one refreshing process
per identity; no distributed locking or refresh-rotation guarantee is provided.
