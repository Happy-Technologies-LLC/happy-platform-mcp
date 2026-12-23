# Claude Desktop Setup Guide

**Complete guide for integrating ServiceNow MCP Server with Claude Desktop**

---

## 🔧 Setup Steps

### 1. Install

```bash
# npm (needs Node.js 20 or newer)
npm install -g happy-platform-mcp

# or Homebrew
brew install happy-technologies-llc/tap/happy-platform-mcp
```

With npm you can skip the install and let Claude Desktop run the package through `npx` (Option A below).

Coming from 6.x? Read [Migrating to 7.0](MIGRATING_TO_7.md) first.

### 2. Register Your Instances

```bash
happy-platform-mcp instance add
happy-platform-mcp instance test dev
```

`instance add` prompts for the instance name, URL and credentials. The secrets go into the operating system keychain; the registry file holds metadata only. Run `instance add` again for each further instance. If you did not install globally, use `npx -y happy-platform-mcp instance add`.

### 3. Open Claude Desktop Config

The file is `~/Library/Application Support/Claude/claude_desktop_config.json`.

```bash
# Open in your default editor
open ~/Library/Application\ Support/Claude/claude_desktop_config.json

# Or use nano
nano ~/Library/Application\ Support/Claude/claude_desktop_config.json
```

### 4. Choose Configuration Method

#### Option A: `npx`

```json
{
  "mcpServers": {
    "happy-mcp-server": {
      "command": "npx",
      "args": ["-y", "happy-platform-mcp"]
    }
  }
}
```

#### Option B: Installed Command

```json
{
  "mcpServers": {
    "happy-mcp-server": {
      "command": "happy-platform-mcp"
    }
  }
}
```

If Claude Desktop cannot find the command, use the full path that `which happy-platform-mcp` (or `which npx`) prints.

#### Single Instance from Environment Variables

If no registry file exists, the server takes one instance from the environment. Prefer `instance add`: these values are stored in plaintext in the config file.

```json
{
  "mcpServers": {
    "happy-mcp-server": {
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

### 5. Restart Claude Desktop

**Complete restart required:**
1. Quit Claude Desktop (⌘Q)
2. Wait 2-3 seconds
3. Reopen Claude Desktop

---

## 🌐 Multi-Instance Runtime Switching

With more than one instance registered, you can switch **during your conversation** without restarting:

```
You: "Switch to prod instance"
Claude: Uses SN-Set-Instance({ instance_name: "prod" })

You: "List incidents"
Claude: Queries the prod instance
```

The instance marked `"default": true` is used at startup; set `SERVICENOW_INSTANCE` in the config's `env` block to start with another one. See [Multi-Instance Configuration](MULTI_INSTANCE_CONFIGURATION.md).

---

## ✅ Verification

### 1. Check Tools Are Loaded

After restarting Claude Desktop, you should see 64 MCP tools, such as `SN-Query-Table` and `SN-Create-Record`.

### 2. Test a Tool

Try this in Claude Desktop:

```
List 5 incidents from ServiceNow
```

### 3. Test Instance Switching (Multi-Instance Only)

```
Show me available ServiceNow instances
```

Claude uses: `SN-Set-Instance()` (no params = list instances)

```
What instance am I on?
```

Claude uses: `SN-Get-Current-Instance()`

### 4. Check Server Logs

The stdio server logs to stderr, which Claude Desktop captures. Open Help → Developer → Open Developer Console.

---

## 🔍 Troubleshooting

### Claude Desktop Doesn't Show ServiceNow Tools

**Cause:** Config file has errors or Claude hasn't restarted properly

**Fix:**
1. Validate JSON syntax: `cat ~/Library/Application\ Support/Claude/claude_desktop_config.json | jq`
2. Kill all Claude processes: `pkill -9 Claude`
3. Restart Claude Desktop
4. Wait 5-10 seconds for tools to load

---

### "Command not found" Error

**Cause:** Claude Desktop does not have the command on its `PATH`

**Fix:** Use the full path that `which npx` or `which happy-platform-mcp` prints as `command`. With `npx`, Node.js 20 or newer must be installed (`which node`).

---

### Authentication Errors

**Cause:** Wrong credentials or instance URL

**Fix:**
1. Run the safe local CLI check:
   ```bash
   happy-platform-mcp instance test <instance-name>
   ```
2. If testing the ServiceNow API directly, use an approved secret manager or
   an interactive API client; do not put credentials in shell history,
   command arguments, or documentation.
3. Verify the instance URL, username, OAuth metadata, and keychain credential
   reference.

---

### Tools Work But Return Errors

**Cause:** ServiceNow permissions or instance issues

**Fix:**
1. Check user has required roles (admin, rest_api_explorer)
2. Verify instance is accessible
3. Check ServiceNow system logs for API errors

---

## 📋 Comparison: Claude Desktop vs HTTP Clients

| Feature | Claude Desktop | HTTP clients |
|---------|---------------|-------------|
| **Transport** | STDIO | HTTP (SSE) |
| **Server command** | `happy-platform-mcp` | `happy-platform-mcp-http` |
| **Server Start** | Auto-starts on demand | Manual |
| **Port** | None (stdio) | 3000 (HTTP) |
| **Authentication to the server** | None | `HAPPY_MCP_API_TOKEN` bearer token |

Both can run **simultaneously** without conflict.

---

## 🚀 Quick Reference

### Restart Claude
```bash
pkill -9 Claude && open -a Claude
```

### Validate JSON
```bash
cat ~/Library/Application\ Support/Claude/claude_desktop_config.json | jq
```

### Test Server Manually
```bash
happy-platform-mcp
# Should wait for MCP JSON-RPC messages on stdin; press Ctrl+C to exit
```

---

## 📚 Additional Resources

- **Main README:** `../README.md`
- **API Reference:** `API_REFERENCE.md`
- **Multi-Instance Config:** `MULTI_INSTANCE_CONFIGURATION.md`
