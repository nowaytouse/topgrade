#![cfg(windows)]

use std::{fs, process::Command};

#[test]
fn daily_and_preview_run_once_without_the_legacy_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("topgrade.toml");
    fs::write(
        &config,
        r#"
[commands]
daily = 'pwsh.exe -NoProfile -File "$env:APPDATA\topgrade\Update-DotnetDaily.ps1"'
preview = 'pwsh.exe -NoProfile -File "$env:APPDATA\topgrade\Update-DotnetupPreview.ps1"'
"#,
    )
    .unwrap();

    for selection in [
        &["--only", "custom_commands", "--custom-commands", "daily", "preview"][..],
        &["--only", "custom_commands", "dotnet_daily", "dotnetup_preview"][..],
    ] {
        #[expect(
            clippy::disallowed_methods,
            reason = "integration test launches the Topgrade executable"
        )]
        let output = Command::new(env!("CARGO_BIN_EXE_topgrade"))
            .current_dir(dir.path())
            .env("APPDATA", dir.path())
            .args(["--dry-run", "--no-ask-retry", "--notify-end", "never", "--config"])
            .arg(&config)
            .args(selection)
            .output()
            .unwrap();
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{log}");
        assert_eq!(
            log.matches("Would update and verify the isolated daily SDK").count(),
            1,
            "{log}"
        );
        assert_eq!(
            log.matches("Would update and verify dotnetup preview").count(),
            1,
            "{log}"
        );
        assert!(
            !log.contains("Update-DotnetDaily.ps1") && !log.contains("Update-DotnetupPreview.ps1"),
            "{log}"
        );
    }
}

#[test]
fn configured_tool_skip_does_not_skip_other_rolling_adapters_or_check_only() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("topgrade.toml");
    fs::write(&config, "[misc]\nskip_tool_updates = ['llvm_head', 'dotnet_daily']\n").unwrap();
    for check_only in [false, true] {
        #[expect(
            clippy::disallowed_methods,
            reason = "integration test launches isolated dry-run CLI"
        )]
        let output = Command::new(env!("CARGO_BIN_EXE_topgrade"))
            .current_dir(dir.path())
            .env("APPDATA", dir.path())
            .args(["--dry-run", "--no-ask-retry", "--notify-end", "never", "--config"])
            .arg(&config)
            .args(["--only", "dotnet_daily", "dotnetup_preview"])
            .args(check_only.then_some("--dotnet-daily-check-only"))
            .output()
            .unwrap();
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{log}");
        assert!(!log.contains("Would update and verify the isolated daily SDK"), "{log}");
        assert_eq!(log.contains("Skipped  dotnet_daily (configured)"), !check_only, "{log}");
        assert_eq!(log.contains("Would check the isolated daily SDK"), check_only, "{log}");
        assert!(log.contains("Would update and verify dotnetup preview"), "{log}");
    }
}
