use std::io::Write;
use std::path::Path;
use std::process::Output;

use color_eyre::eyre::Result;

use crate::execution_context::ExecutionContext;
use crate::executor::ExecutorOutput;
use crate::step::Step;
use crate::terminal::print_warning;
use crate::utils::which;

use super::decode_text;
use super::winget::{self, UPDATE_NOT_APPLICABLE};

fn prefer_winget(pre_release: bool, enabled: bool) -> bool {
    enabled && !pre_release
}

pub(super) fn run(ctx: &ExecutionContext, wsl: &Path) -> Result<()> {
    let pre_release = ctx.config().wsl_update_pre_release();
    if prefer_winget(pre_release, ctx.config().wsl_update_prefer_winget()) {
        if let Some(winget) = which("winget")? {
            println!("Checking Microsoft.WSL stable via WinGet.");
            return update_stable(ctx, &winget);
        }
        print_warning("WinGet unavailable. Using wsl --update.");
    }
    let ExecutorOutput::Wet(output) = ctx
        .execute(wsl)
        .arg("--update")
        .arg_if(pre_release, "--pre-release")
        .arg_if(ctx.config().wsl_update_use_web_download(), "--web-download")
        .output()?
    else {
        return Ok(());
    };
    if output.status.success() {
        return replay(&output);
    }
    let Some(status) = stable_fallback_status(pre_release, &output) else {
        replay(&output)?;
        return Err(process_error(&output, "wsl --update"));
    };
    let Some(winget) = which("winget")? else {
        replay(&output)?;
        return Err(process_error(&output, "wsl --update; WinGet fallback unavailable"));
    };
    if ctx.config().verbose() {
        replay(&output)?;
    }
    print_warning(format!(
        "WSL update service returned HTTP {status}. Checking Microsoft.WSL stable via WinGet."
    ));
    update_stable(ctx, &winget)
}

fn update_stable(ctx: &ExecutionContext, winget: &Path) -> Result<()> {
    let mut command = if ctx.config().winget_use_sudo() {
        ctx.require_sudo()?.execute(ctx, winget)?
    } else {
        ctx.execute(winget)
    };
    let ExecutorOutput::Wet(fallback) = command
        .args([
            "upgrade",
            "--id",
            "Microsoft.WSL",
            "--exact",
            "--source",
            "winget",
            "--silent",
            "--disable-interactivity",
        ])
        .arg_if(ctx.config().yes(Step::WslUpdate), "--accept-package-agreements")
        .output()?
    else {
        return Ok(());
    };
    replay(&fallback)?;
    verify_fallback(&fallback)?;
    winget::verify_exact_after_upgrade(ctx, winget, "Microsoft.WSL")
}

fn stable_fallback_status(pre_release: bool, output: &Output) -> Option<u16> {
    if pre_release || output.status.success() {
        return None;
    }
    // These HRESULT symbol names are invariant machine error codes, unlike
    // translated error prose. Do not mask permissions, install or other errors.
    [&output.stdout, &output.stderr].into_iter().find_map(|stream| {
        let text = decode_text(stream);
        if text.contains("HTTP_E_STATUS_FORBIDDEN") {
            Some(403)
        } else if text.contains("HTTP_E_STATUS_TOO_MANY_REQUESTS") {
            Some(429)
        } else {
            None
        }
    })
}

fn replay(output: &Output) -> Result<()> {
    std::io::stdout()
        .lock()
        .write_all(decode_text(&output.stdout).as_bytes())?;
    std::io::stderr()
        .lock()
        .write_all(decode_text(&output.stderr).as_bytes())?;
    Ok(())
}

fn process_error(output: &Output, command: &str) -> color_eyre::eyre::Report {
    crate::command::output_error_with(output, command, decode_text)
}

fn verify_fallback(output: &Output) -> Result<()> {
    if output.status.success()
        || output
            .status
            .code()
            .is_some_and(|code| code as u32 == UPDATE_NOT_APPLICABLE)
    {
        Ok(())
    } else {
        Err(process_error(
            output,
            "winget upgrade --id Microsoft.WSL --exact --source winget",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::ExitStatusExt;
    use std::process::ExitStatus;

    #[test]
    fn winget_first_requires_opt_in_and_a_stable_channel() {
        assert!(prefer_winget(false, true));
        assert!(!prefer_winget(false, false));
        assert!(!prefer_winget(true, false));
        assert!(!prefer_winget(true, true));
    }

    fn output(code: u32, stdout: Vec<u8>) -> Output {
        Output {
            status: ExitStatus::from_raw(code),
            stdout,
            stderr: Vec::new(),
        }
    }

    #[test]
    fn http_rejection_can_fallback_but_prerelease_and_other_errors_cannot() {
        for (code, status) in [
            ("HTTP_E_STATUS_FORBIDDEN", 403),
            ("HTTP_E_STATUS_TOO_MANY_REQUESTS", 429),
        ] {
            let rejection = output(u32::MAX, format!("Wsl/UpdatePackage/{code}").into_bytes());
            assert_eq!(stable_fallback_status(false, &rejection), Some(status));
            assert_eq!(stable_fallback_status(true, &rejection), None);
        }
        assert_eq!(
            stable_fallback_status(false, &output(5, b"Access denied".to_vec())),
            None
        );
        assert_eq!(
            stable_fallback_status(false, &output(0, b"HTTP_E_STATUS_FORBIDDEN".to_vec())),
            None
        );
    }

    #[test]
    fn utf16_wsl_error_codes_and_non_ascii_text_are_preserved() {
        let text = "更新失败: Wsl/UpdatePackage/HTTP_E_STATUS_FORBIDDEN\r\n";
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_text(&bytes), text);
        let mut failed = output(u32::MAX, bytes.clone());
        failed.stderr = "路径: 工具".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let error = process_error(&failed, "wsl --update");
        let Some(crate::error::TopgradeError::ProcessFailedWithOutput(_, status, details)) =
            error.downcast_ref::<crate::error::TopgradeError>()
        else {
            panic!("missing WSL failure");
        };
        assert_eq!(*status, failed.status);
        assert_eq!(details, &format!("{text}路径: 工具"));
        assert_eq!(stable_fallback_status(false, &output(u32::MAX, bytes)), Some(403));
    }

    #[test]
    fn only_success_or_no_applicable_upgrade_completes_the_exact_fallback() {
        for code in [0, UPDATE_NOT_APPLICABLE] {
            assert!(verify_fallback(&output(code, Vec::new())).is_ok());
        }
        for code in [0x8A15_0014, 5] {
            assert!(verify_fallback(&output(code, b"diagnostic".to_vec())).is_err());
        }
    }
}
