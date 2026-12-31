//! Exact managed rolling-tool identifiers shared by platform adapters.
//! This does not pin, uninstall, or change package-manager configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolUpdate {
    LlvmHead,
    GradleNightly,
    DotnetDaily,
    DotnetupPreview,
}

#[cfg(any(windows, target_os = "macos", test))]
impl ToolUpdate {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::LlvmHead => "llvm_head",
            Self::GradleNightly => "gradle_nightly",
            Self::DotnetDaily => "dotnet_daily",
            Self::DotnetupPreview => "dotnetup_preview",
        }
    }

    pub(crate) fn skipped(self, configured: &[Self]) -> bool {
        configured.contains(&self)
    }

    /// Call only at the boundary of a new update, after any required recovery.
    /// A skip is intentional and must not be represented as current or failed.
    pub(crate) fn skip_if_configured(self, configured: &[Self]) -> bool {
        if !self.skipped(configured) {
            return false;
        }
        println!("Skipped {} (configured in skip_tool_updates)", self.id());
        crate::summary::configured_skip(self.id());
        true
    }

    /// Shared boundary for an optional nested update in a larger maintenance
    /// phase. The selected tool's callback never runs when it is excluded.
    pub(crate) fn run_if_enabled<T>(
        self,
        configured: &[Self],
        update: impl FnOnce() -> color_eyre::Result<T>,
    ) -> color_eyre::Result<Option<T>> {
        if self.skip_if_configured(configured) {
            return Ok(None);
        }
        update().map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_only_the_selected_tool_and_records_intent() {
        // The future Windows LLVM adapter must use this same boundary, not a
        // platform-specific config key or a package-manager pin.
        let selected = [ToolUpdate::LlvmHead];
        let (_, facts) = crate::summary::capture(|| {
            assert!(
                ToolUpdate::LlvmHead
                    .run_if_enabled(&selected, || -> color_eyre::Result<()> {
                        panic!("excluded LLVM upgrade ran")
                    })
                    .unwrap()
                    .is_none()
            );
            assert!(!ToolUpdate::GradleNightly.skip_if_configured(&selected));
            assert!(!ToolUpdate::DotnetDaily.skip_if_configured(&selected));
            assert!(!ToolUpdate::DotnetupPreview.skip_if_configured(&selected));
            crate::summary::verified("other", "1", "2");
        });
        assert_eq!(
            facts.lines().collect::<Vec<_>>(),
            ["Updated  other 1 → 2", "Skipped  llvm_head (configured)"]
        );
        assert!(!ToolUpdate::LlvmHead.skipped(&[]));
        assert_eq!(ToolUpdate::LlvmHead.run_if_enabled(&[], || Ok(42)).unwrap(), Some(42));
        assert!(
            ToolUpdate::LlvmHead
                .run_if_enabled(&[], || -> color_eyre::Result<()> {
                    color_eyre::eyre::bail!("actual update failed")
                })
                .is_err()
        );
    }
}
