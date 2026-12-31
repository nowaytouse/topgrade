# Windows maintenance profiles

## Microsoft daily SDK and preview manager

The Studio build of Topgrade can update the isolated x64 daily SDK and the dotnetup preview manager directly. Enable the steps in the existing Windows configuration:

~~~toml
[windows]
dotnet_daily = true
dotnetup_preview = true
~~~

A one-time run also works without these settings:

~~~powershell
topgrade --only dotnet_daily dotnetup_preview -y
~~~

To check the installed SDK and save its report without updating the SDK or querying its release feed:

~~~powershell
topgrade --only dotnet_daily --dotnet-daily-check-only
~~~

The steps expect the existing Microsoft manager at `%USERPROFILE%\.local\bin\dotnetup.exe`. The daily SDK uses `D:\DevTools\DotnetDaily\managed` and the adjacent `dotnetup-manifest.json` in its parent directory. Topgrade verifies the manager's Authenticode signature and publisher. The daily check compares the resolved SDK version to the manager's inventory and atomically writes `DotnetDaily-latest.json` under `%LOCALAPPDATA%\Topgrade\reports`. Preview self-update verifies the updated manager and runs its version command.

When migrating from the supplied scripts, updating `topgrade.exe` is sufficient for the standard `pwsh.exe -NoProfile -File "..."` entries pointing to `%APPDATA%\topgrade\Update-DotnetDaily.ps1` and `Update-DotnetupPreview.ps1`. Topgrade recognizes these entries even when the scripts are absent and honors the existing custom-command name filter. After enabling the two native settings you can remove the old launcher entries and their matching `no_auto_retry_commands` entries. Customized commands with additional arguments continue to run as written.

Only an exact dotnetup TLS error resolving the Microsoft x64 daily or preview channel qualifies for recovery. Topgrade probes the public HTTPS redirect with HEAD at most twice. It retries the same update once if connectivity has returned, the manager is unchanged and, for the SDK, the unchanged manifest has one explicitly requested daily SDK in one root. The outer step does not automatically retry. A failed verification or second update is reported as a failure.

## Rolling applications and Python launcher

The Windows x64 profile can maintain eight additional steps. Add the selected names to the existing Windows section. Remove the corresponding old commands and Python post-command when enabling their native equivalents.

~~~toml
[windows]
profile_steps = [
    "windows_krita_next", "windows_krita_resources", "windows_power_toys_preview", "windows_scoop_rolling",
    "windows_nushell_plugins", "windows_ollama_models", "windows_python_preview",
    "windows_python_launcher", "windows_rake",
]
~~~

| Step | Managed installation and checks |
| --- | --- |
| Krita Next | Official KDE CI x64 build, signed installer, build revision, closed application and preference backup. Removes verified preference backups after a successful update; preserves them on verification failure. Retains the verified installer on the staging drive. |
| Krita Plugins and Brushes | [Verified updates for installed Krita 6 forks and brushes](#krita-plugins-and-brushes), including shared preset packs. |
| PowerToys preview | Official per-user x64 release, preview policy, release checksum, Microsoft signature and module preferences. |
| Scoop rolling | Existing, unheld versions-bucket Node nightly and Bun canary, package checksums, downgrade guard and runtime readback. |
| Ruby tools (Rake) | Replace the custom `gem.cmd update rake --no-document` entry with `windows_rake` if Rake is already installed and RubyGems.org is the only configured source. Queries the individual release, checks its SHA-256 before a single local install, then verifies the loaded version. Only remote reads can retry. |
| Nushell plugins | Checks the five bundled plugins against the active Nushell executable and version, including standalone Nightly. Falls back to Scoop when nu.exe is absent from PATH. Stages stale registrations before replacing the registry. |
| Local Ollama models | Pulls only models already present on the loopback server. Rechecks inventory before each pull and releases a temporary server after use. Select this profile instead of the general Ollama updater to avoid duplicate pulls. |
| Python preview | Selects an Astral Windows x64 CPython prerelease from uv metadata and verifies the default runtime, standard library and launcher. |
| Python launcher | Checks the uv registration and any existing Scoop python-beta installation. Repairs only its owned version key after saving the prior registry state. |

Bun Canary uses moving download URLs. Before a pending update, Topgrade checks the x64 ZIPs against the Versions bucket pins. It consults the official `SHASUMS256.txt` only for missing or mismatched cache entries. If a required release digest has changed, the step reports `PARTIAL` and preserves the installed runtime. Refresh the bucket with `scoop update`, then rerun `topgrade --only windows_scoop_rolling -y`. Unavailable or malformed release metadata leaves Scoop's normal checksum checks in charge. The release list never replaces the bucket pins.

For an installed Bun revision that differs from its label while a newer build is pending, Topgrade requires a matching manifest in the last 16 local Versions changes to that package, a pinned ZIP, and an identical executable inside it. Missing proof fails verification. Check-only mode inspects the installed runtime without contacting the release service.

Run one or more steps with `topgrade --only <step> -y`. Add `--windows-profile-check-only` to inspect version, inventory or registration and save a local report. The Ollama inventory check may start a temporary loopback server. Use `--dry-run` to preview the selected steps without accessing services or writing reports. Status reports default to %LOCALAPPDATA%\Topgrade\reports. An explicit report_dir in windows-maintenance.toml still selects the destination for @studio commands. The Scoop, uv and Nushell installations retain ownership of their files.

PowerToysPreview-latest.json and PythonPreview-latest.json now sit alongside the other native reports. Before an update, PowerToys saves the original settings.json and directs the installer log to a new PowerToys-before-* folder under %LOCALAPPDATA%\Topgrade\rollback. Python exports each legacy registration separately in Python-registration-* there. Krita Next keeps KritaNext-before-* if recovery is needed. Old desktop reports and recovery files are neither imported nor deleted. Keep recovery files until you no longer need them.

## Krita plugins and brushes

Krita Next and resource updates are frozen by default, even for existing profiles or explicit step selection. The read-only check below still works. To allow selected updates, set `krita_updates = true` under `[misc]` in the active configuration. Remove it or set it to false to freeze them again. Topgrade leaves package-manager pins untouched. WinGet defers the entire bulk upgrade if Krita is pending because it cannot exclude a single package.

Use `topgrade --only windows_krita_resources --windows-profile-check-only` to preview a run. Run `topgrade --only windows_krita_resources -y` once to register matching files. Add `"windows_krita_resources"` to the existing `[windows].profile_steps` array for subsequent `topgrade -y` runs. The native Rust step shares its lock with Krita Next. It needs neither a checkout nor a script interpreter. The first verification may download several hundred MB, including Pigment.O. Check-only still writes the normal Topgrade report, but leaves the resource library and registration untouched.

The step manages existing files in the default Windows library at `%APPDATA%\krita`. It verifies the [Krita 6 forks](https://github.com/nowaytouse/krita-plugins/releases/latest) against both GitHub attachment digests and SHA256SUMS. It registers exact matches, preserves unknown or edited copies, and rejects older releases or a changed ZIP at the same version. It never runs plugin code or edits kritarc.

The [reviewed source list](../../src/steps/os/windows/profile/krita/sources.json) derives from [krita-plugins at 588a97b](https://github.com/nowaytouse/krita-plugins/blob/588a97b82c4a84682f962cd9b3a4a6ffb921f6eb/brushes.json) under GPL-3.0. Each run resolves main to a commit before reading the catalog. Only approved origins, filenames and archive members are accepted. Shipped bundles come from the registered KDE installation after publisher verification. Existing resources and tags must survive updates. New filenames cannot collide with loose files or other packs. Split presets retain their shared links. Topgrade checks the shared pool and reads its SQLite index without changing it.

For a manual update, place a complete same-name bundle in `%APPDATA%\krita-plugin-maintenance\incoming`. Only matching installed packs are eligible. A successfully processed input is recorded by hash. Do not put Krita_Shared.bundle here. Close Krita before applying updates. Topgrade stages replacements and installed.json together, verifies readback and rolls back on failure. If a crash leaves `pending-update`, inspect journal.json and the numbered originals before recovering the library and receipt. The next run stops until the journal directory is resolved.
