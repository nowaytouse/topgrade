# Windows DriverCheck

`driver_check` is an opt-in Windows step in Topgrade. It uses ConfigMgr, SetupAPI
and the Windows Update Agent directly. It needs no helper scripts, third-party
driver database or model-specific configuration. It never accepts, downloads or
installs a driver, including with `-y`.

```text
topgrade --only driver_check --driver-check-offline
topgrade --only driver_check --driver-check-online
topgrade --only driver_check --driver-check-inventory --driver-check-offline
```

The first command checks present devices for problem codes and identifies
precision touchpads by HID usage, following at most two parent links. A disabled
device (22) is listed for information. Other problem codes request review.
For tracked devices, the report includes provider, INF, version and any failure
to verify the INF with SetupAPI. A verification failure is not proof of malware.
Inventory adds the current driver details of other devices with an INF.
The tool cannot exercise gestures or prove hardware compatibility.

Online mode lists applicable driver candidates returned by the computer's
configured update service. This can take a while. A failed or incomplete query
is reported as a failure, never as zero candidates. An available driver alone
does not mean that installing it is advisable. The separate Windows Update
step has its own installation policy.

## Use with regular upgrades

Add the desired entries under the existing `[windows]` section of topgrade.toml.
Local checks and online discovery are both off by default in regular runs.
The CLI mode switches override the online preference for that run.

```toml
[windows]
driver_check = true
driver_check_online = true
# Keep the separate Windows Update step limited to software.
updates_exclude_drivers = true
# Optional. Missing report directories are created. Only driver-check.txt is replaced.
# driver_check_report_dir = 'C:\Maintenance'
# driver_check_baseline = 'C:\Maintenance\drivers.json'
```

Use an absolute report path without `..`. Keep the baseline and its backup files
separate from reports that you archive. DriverCheck never recreates a missing baseline.
The report is local. Device descriptions can include identifying information.
Review before sharing. A dry run does not inspect devices, contact the update
service or write a report. To migrate a former custom command, remove its
entry and retry settings after verifying the native step.

## Optional device reference

An absolute path can point to a UTF-8 JSON reference. Construct it only from a
known-good installation. Inspect device properties with Device Manager or
[PnPUtil](https://learn.microsoft.com/windows-hardware/drivers/devtest/pnputil-command-syntax).
The synthetic example below illustrates the format. Replace every sample value.

```json
{
  "checks": [{
    "label": "Example input",
    "key": "HID\\EXAMPLE&COL02",
    "provider": "Example",
    "inf": "input.inf",
    "version": "1.0",
    "matching": "HID_DEVICE_UP:000D_U:0005",
    "sha": "0000000000000000000000000000000000000000000000000000000000000000",
    "parent": "ACPI\\EXAMPLE"
  }],
  "backup": []
}
```

- `key` is the device instance path with its last backslash and instance
  component removed. The optional parent uses the same form. Each key must
  identify exactly one present device. Missing or ambiguous results, changed
  providers, INF names or digests, matching IDs and unexpected parents request
  review. A version change alone is informational. OEM INF numbers can change
  on reinstall. Compare the actual device before updating your reference.
- `sha` is the SHA-256 of the installed INF in the Windows INF directory.
  Optional `backup` entries contain `file` (relative path beneath the JSON
  directory) and `hash` (SHA-256). Keep trusted copies independently.
- Optional top-level `driver_booster: true` reads the current user's Driver
  Booster auto-install preference. Set `require_ignore: true` on a check
  to verify its current instance is ignored. This integration depends on the
  vendor's INI format. Topgrade does not write to that file.
- A mismatch yields PARTIAL. A broken reference or failed inspection produces
  a failure. Neither triggers automatic retries. Reports and checks never
  rewrite the reference, change the driver store or reboot the machine.
