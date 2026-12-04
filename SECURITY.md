# Security

Security fixes target the latest development branch and latest release. Older versions do not have a separate maintenance commitment.

## Reporting a vulnerability

Report vulnerabilities privately to the repository owner, [C-ZW](https://github.com/C-ZW), through an existing private collaborator channel. Do not post vulnerabilities, credentials, private keys, or device data in ordinary issues or pull requests. If you do not have a private channel, ask the maintainer to arrange one without including vulnerability details. No dedicated security email or response-time guarantee is currently provided.

Include the affected version or commit, host and target environment, reproduction steps using disposable data, expected impact, and any suggested mitigation. Coordinate disclosure with the maintainer.

## Trust model

The application runs commands with the connected account's permissions. Connect only to devices you are authorized to manage, verify SSH fingerprints, and review custom or HTML app commands before use. Capability declarations are not an operating-system sandbox for shell commands. See the [README](README.md) and [HTML app documentation](docs/html-apps.md) for boundaries and known limitations.

## Web front end

`shell-projection-web` serves the UI to a browser on the same PC. It listens on `127.0.0.1` only, accepts only the Host `127.0.0.1:PORT` (and, for the WebSocket, the matching Origin), sets no cookies, and protects the WebSocket with a random access token that is printed once in an address (`#token=...`) and moves from the URL fragment into the tab's `sessionStorage`. The full model, with the Content-Security-Policy, is in [web front end](docs/web.md#security-model). In short:

- **The token is equivalent to a shell** on this PC and on every device the profiles can reach. Anyone who holds it and can reach the port controls Shell Projection. It passes through the address bar once.
- Installed HTML apps and custom apps are trusted, executable content with the authority of the bound sessions.
- Not covered: malware or other processes running as the same user, browser extensions, network exposure (there is no TLS; remote access is unsupported), and multiple users.

Report a bypass of the Host, Origin or token checks, or a way to make the server accept a non-loopback request, as a vulnerability.
