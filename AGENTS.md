# Topgrade contributor instructions

- Rust owns the catalog, plan validation, Windows mutations, recovery and GUI state.
- Windows 10 Enterprise LTSC 2021 and Windows 11 (IoT) Enterprise LTSC 2024 are distinct targets. Do not infer support from a Windows major version alone.
- macOS/Linux preview must never claim to have inspected or changed a Windows machine.
- All configuration actions are opt-in. Preserve original raw values before writing and verify results. Stop on journal, readback and unsupported-host failures.
- Do not execute downloaded scripts, disable security/update components, embed credentials or include personal data.
- Pin source revisions, keep provenance per action and preserve relevant third-party notices.
- Keep existing user work, stage explicit paths, and report local tests, target compilation, CI and device acceptance separately.
- Before relying on a local project index, compare its full commit with `git rev-parse HEAD` and check `generated_at` (UTC) in `${XDG_STATE_HOME:-$HOME/.local/state}/project-indexes/<checkout-name>/latest.json`. Refresh with `~/.local/bin/topgrade-project-indexes.py <checkout>` when stale. Treat `history/` and `quarantine/` as evidence only. Consult `serena.json` for the separate native-cache inventory. Index metadata stays local.
- Use synthetic fixtures and an isolated temporary home for QA. Exclude real exports, credentials, personal paths and raw user logs from fixtures and debug artifacts.
- Use cargo fmt --all -- --check, cargo test --workspace and cargo clippy --workspace --all-targets -- -D warnings for this workspace. Windows adapter changes also need a Windows target check when available.
- Do not monitor CI unless the user requests it.
- Keep changes under Unreleased and do not bump package versions, create tags or publish releases for each task or conversation turn. Choose a version only at an explicitly authorized release checkpoint; follow docs/RELEASING.md.
- Topgrade is the product name. topgrade is the update CLI, topgrade-gui is the desktop launcher, and devenv-studio remains the automation interface. Preserve intentional legacy CLI aliases, storage locations, bundle identity, schema fields, catalog IDs and authenticated history unless a separately reviewed migration requires changing them.

## Commit attribution

When Codex contributes to a change, include `Co-authored-by: Codex <267193182+codex@users.noreply.github.com>` once in the commit trailers. Omit it for changes made without Codex. Preserve existing authors and co-authors.
