# Security

Security fixes target the latest development branch and latest release. Older versions do not have a separate maintenance commitment.

## Reporting a vulnerability

Report vulnerabilities privately to the repository owner, [C-ZW](https://github.com/C-ZW), through an existing private collaborator channel. Do not post vulnerabilities, credentials, private keys, or device data in ordinary issues or pull requests. If you do not have a private channel, ask the maintainer to arrange one without including vulnerability details. No dedicated security email or response-time guarantee is currently provided.

Include the affected version or commit, host and target environment, reproduction steps using disposable data, expected impact, and any suggested mitigation. Coordinate disclosure with the maintainer.

## Trust model

The application runs commands with the connected account's permissions. Connect only to devices you are authorized to manage, verify SSH fingerprints, and review custom or HTML app commands before use. Capability declarations are not an operating-system sandbox for shell commands. See the [README](README.md) and [HTML app documentation](docs/html-apps.md) for boundaries and known limitations.
