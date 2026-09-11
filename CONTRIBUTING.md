# Contributing

Shell Projection is maintained by [C-ZW](https://github.com/C-ZW). The repository is currently private; collaborators need access before cloning or opening issues and pull requests.

## Development

Follow the [installation guide](docs/install.md) for macOS prerequisites, then run:

```sh
git clone https://github.com/C-ZW/shell-projection.git
cd shell-projection
npm ci
npm start
```

Create a branch for your change. Keep changes focused and preserve the separation between operations, sources, targets, and transports. Never include device credentials, personal settings, private keys, or private device data in commits or logs.

## Validation and pull requests

Run `npm run check` and `npm test`. Run the relevant native UI, MCP, or Docker SSH checks when those paths change; [testing documentation](docs/testing.md) explains the available commands and requirements. Add regression coverage for behavior changes. Keep English and Traditional Chinese UI strings in sync.

Open a pull request explaining the problem, resulting behavior, and actual validation results. Include screenshots or a short recording for visible changes, and update documentation when setup or behavior changes. Record tests you could not run and why.

## Issues and conduct

Use [GitHub Issues](https://github.com/C-ZW/shell-projection/issues) for reproducible bugs and feature proposals. Include the app version, host OS, connection type, target OS and shell, reproduction steps, and expected versus actual behavior. Sanitize logs. Report vulnerabilities using [SECURITY.md](SECURITY.md).

Be respectful, give actionable feedback, and discuss changes on their technical merits. Contributions are provided under the project's [MIT License](LICENSE).
