# Topgrade

[简体中文](README.md) · English

Topgrade is a Rust desktop workbench for backing up, reviewing, and redeploying development environments on macOS, Windows, and Linux. The current development baseline is **0.11.0**.

On macOS and Windows the desktop launcher opens the update center. Linux starts on the environment page. Select **Update center** in the sidebar to inspect local Homebrew versions, links, and pins. Linux updates run in the terminal. Use `topgrade` for terminal updates and `topgrade-gui` for the desktop.

Topgrade leaves managed Krita updates off by default. To resume the update steps you selected, set `krita_updates = true` under `[misc]` in the engine configuration. Remove this setting or set it to `false` to freeze them again. See the [update guide](docs/TOPGRADE_MAINTENANCE.md) for coverage and package manager behavior.

## What you can do

- **Back up and inspect tools.** Capture a bounded inventory of the supported tools on the current host. The app distinguishes complete and partial inventories, unavailable tools, and failed checks. Save the resulting inventory to a private JSON file.
- **Review and redeploy.** Start from an inventory or choose individual tools. All three platforms support Rust toolchains, mise, Cargo and uv tools, global npm packages, and VS Code extensions. The desktop also supports Homebrew Bundle on macOS and WinGet, Scoop, and Pip workflows on Windows. Each action requires review and confirmation.
- **Work with Windows LTSC.** Select system settings, packages, optional features, or maintenance tasks. Native system configuration is restricted to Windows 10 Enterprise LTSC 2021 and Windows 11 (IoT) Enterprise LTSC 2024. Preview mode uses the selected Windows target.
- **Review updates and recovery evidence.** View the Topgrade update catalog and back up explicitly selected configuration files. The app preserves recorded originals for supported Windows settings and maintains separate deployment history.
- **Choose your language.** Switch between Simplified Chinese and English in application settings. Package identities, commands, and exported plans use the canonical catalog.

## Build and run

Use the repository's rolling nightly Rust toolchain. On Windows x64, open PowerShell 7 in the repository and initialize the process-local Microsoft C++ build environment before running Cargo.

```powershell
& .\scripts\Enter-DevEnvironment.ps1
cargo run --locked -p devenv-studio --bin topgrade-gui
```

Install [Smart Build](https://github.com/nowaytouse/smart-build) 0.12.1 or newer for local builds. Packaging CI uses the tested revision in `.github/smart-build-revision`.

```sh
cargo install --git https://github.com/nowaytouse/smart-build.git smart-build
smart-build --config packaging/desktop-binaries.toml
smart-build --config packaging/desktop-binaries.toml --check
```

For a local macOS bundle, use `smart-build --stage` to inspect the signed candidate, `smart-build` to refresh `Topgrade.app`, and `smart-build --check` to verify it. Use `smart-build --adopt` once for a trusted existing app without a receipt, keeping its backup.

To run a development build on macOS, use Cargo.

```sh
cargo run --locked -p devenv-studio --bin topgrade-gui
```

The compatibility command `ltsc-studio` still starts the same implementation. The installed app continues to use the existing `LTSC Studio` data directory.

## Contribute

- Read the [integration contracts](docs/ENVIRONMENT_SOURCES.md) and [release and Windows build notes](docs/RELEASING.md).
- Edit the [GUI translation resource](data/locales/ui.json) for messages using `t(...)`. Each entry pairs the exact Simplified Chinese source text with an English translation. Preserve format placeholders. The [English catalog overlay](data/locales/en-US.json) is separate from the executable catalog.
- Keep user inventories, credentials, machine-specific files, and raw logs outside source control. Use synthetic fixtures for tests.

```sh
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
```

The [Chinese README](README.md) contains the detailed feature guide, CLI examples, and platform constraints.
