# Security

Please report vulnerabilities privately through [GitHub's security advisories](https://github.com/sarvesh4396/regatta/security/advisories/new), not in a public issue. Only the latest release gets fixes.

Two things to know when judging a report:

- `regatta.toml` can hold shell commands (tasks and hooks), so treat one from someone else as you would their Makefile.
- The MCP server's `exec` tool runs any shell command the connected agent asks for, with your permissions.
