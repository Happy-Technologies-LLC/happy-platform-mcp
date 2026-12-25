# Security Policy

## Supported Versions

| Version | Supported          |
| ------- | ------------------ |
| 7.4.x   | Yes                |
| 7.3.x   | Until 7.4 is npm `latest` |
| 7.0 to 7.2 | No (preview releases) |
| 6.x     | No (support has ended) |
| < 6.0   | No                 |

Users of 7.0 to 7.2 should upgrade to the newest 7.x release. 7.3.1 and later fix a crash from a crafted message (RUSTSEC-2026-0650). Support for 6.x ended when 7.x became npm `latest`: it gets no more fixes, security fixes included. You can still stay on 6.x by pinning it (`happy-platform-mcp@6`).

## Reporting a Vulnerability

Happy Technologies LLC takes security seriously. If you discover a security vulnerability in this project, please report it responsibly.

### How to Report

**Email:** security@happy-tech.biz

Please include:
- A description of the vulnerability
- Steps to reproduce the issue
- The potential impact
- Any suggested fixes (optional)

### What to Expect

- **Acknowledgment:** We will acknowledge receipt of your report within 48 hours.
- **Assessment:** We will investigate and assess the severity within 5 business days.
- **Resolution:** We aim to release a fix for critical vulnerabilities within 14 days.
- **Disclosure:** We will coordinate public disclosure with you after a fix is available.

### What We Ask

- **Do not** open a public GitHub issue for security vulnerabilities.
- **Do not** exploit the vulnerability beyond what is necessary to demonstrate it.
- **Do** give us reasonable time to address the issue before public disclosure.

## Security Considerations

This project connects to ServiceNow® instances using credentials you provide. Please observe the following best practices:

- **Never commit credentials** to version control. Use environment variables or the `config/servicenow-instances.json` file (which is `.gitignore`d).
- **Use least-privilege accounts** for API access. Avoid using `admin` credentials in production.
- **Rotate credentials** regularly, especially if they may have been exposed.
- **Use HTTPS only** when connecting to ServiceNow® instances.
- **Review ACLs** on your ServiceNow® instance to ensure the API user has appropriate access controls.

## Scope

This security policy covers the Happy MCP Server source code and its direct dependencies. It does not cover:

- Your ServiceNow® instance configuration or security posture
- Third-party plugins or extensions
- Forked or modified versions of this project

## Enterprise release signing key

Releases of the commercial `hpm-enterprise` edition are signed with the key below. Save it as `cosign.pub`. A copy that arrives with a release is not a trust anchor.

```
-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEYopJwmeLAz75SGi7j5iSSBdUvaaS
9/Zix49+F46mqnvfF8LdM8Oc1lPSaP8ZnbwCKyaR4J14SvpwHMBQO4d3ag==
-----END PUBLIC KEY-----
```

SHA-256 of the file: `d616d8fd809f6aa51c0bfaaeee5569e4de7d38312fd7d1f41de64c2f4cdea777`
