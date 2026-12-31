//! Wire contract shared by the Studio supervisor and the Topgrade engine.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const REQUEST_SCHEMA: u32 = 1;
/// The writer and live/final readers enforce the same byte budget.
pub const EVENT_LIMIT: u64 = 16 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    BrewLinkageAudit,
    CliVersions,
    GithubCliExtensions,
    GithubCliSkills,
    Helm,
    LlvmHead,
    LlvmStable,
    Tldr,
}

impl Step {
    pub const ALL: [Self; 8] = [
        Self::BrewLinkageAudit,
        Self::CliVersions,
        Self::GithubCliExtensions,
        Self::GithubCliSkills,
        Self::Helm,
        Self::LlvmHead,
        Self::LlvmStable,
        Self::Tldr,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::BrewLinkageAudit => "brew_linkage_audit",
            Self::CliVersions => "cli_versions",
            Self::GithubCliExtensions => "github_cli_extensions",
            Self::GithubCliSkills => "github_cli_skills",
            Self::Helm => "helm",
            Self::LlvmHead => "llvm_head",
            Self::LlvmStable => "llvm_stable",
            Self::Tldr => "tldr",
        }
    }

    pub fn find(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|step| step.id() == id)
    }

    pub fn manual_llvm(self) -> bool {
        matches!(self, Self::LlvmHead | Self::LlvmStable)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::BrewLinkageAudit => "Homebrew Linkage Audit",
            Self::CliVersions => "CLI Tool Versions",
            Self::GithubCliExtensions => "GitHub CLI Extensions",
            Self::GithubCliSkills => "GitHub CLI Skills",
            Self::Helm => "Helm Repositories",
            Self::LlvmHead => "LLVM HEAD",
            Self::LlvmStable => "LLVM Stable",
            Self::Tldr => "tldr Cache",
        }
    }

    pub fn tools(self) -> &'static [&'static str] {
        match self {
            Self::BrewLinkageAudit | Self::LlvmHead | Self::LlvmStable => &["brew"],
            Self::CliVersions => &[],
            Self::GithubCliExtensions | Self::GithubCliSkills => &["gh"],
            Self::Helm => &["helm", "curl"],
            Self::Tldr => &["tldr"],
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema_version: u32,
    pub run_id: String,
    pub steps: Vec<Step>,
    pub review_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llvm_plan_digest: Option<String>,
}

pub use studio_core::revision::valid_hex;

/// Only the managed macOS engine uses this v1 installation receipt.
/// Keep its wire format independent of the platform's acquisition method.
pub const ENGINE_ASSETS: [&str; 5] = [
    ".config/topgrade.toml",
    ".config/topgrade.d/90-brew-headsync.toml",
    ".config/topgrade.d/90-skills-coverage.toml",
    ".config/topgrade.d/90-xcode-beta-select.toml",
    ".config/topgrade.d/95-skills-unattended.toml",
];
pub const ENGINE_RECEIPT_XATTR: &std::ffi::CStr = c"org.devenv-studio.topgrade-engine";
pub const ENGINE_RECEIPT_LIMIT: usize = 64 * 1024;

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineReceipt {
    pub schema_version: u32,
    pub studio_commit: String,
    pub component_tree: String,
    pub binary_sha256: String,
    pub profile_sha256: String,
    pub profile_version: u32,
    pub assets: std::collections::BTreeMap<String, String>,
}

/// Also valid for a historical identity whose binary no longer exists.
/// Path, installed bytes and the upstream version need their own checks.
pub fn valid_provenance(
    commit: &str,
    tree: &str,
    binary: &str,
    profile: &str,
    profile_version: u32,
) -> bool {
    profile_version == 1
        && valid_hex(commit, 40)
        && valid_hex(tree, 40)
        && valid_hex(binary, 64)
        && valid_hex(profile, 64)
}

impl EngineReceipt {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= ENGINE_RECEIPT_LIMIT,
            "Engine receipt exceeds its byte limit"
        );
        let receipt: Self = studio_core::json::decode(bytes)?;
        receipt.validate()?;
        Ok(receipt)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1
                && valid_provenance(
                    &self.studio_commit,
                    &self.component_tree,
                    &self.binary_sha256,
                    &self.profile_sha256,
                    self.profile_version
                ),
            "Invalid engine receipt provenance"
        );
        ensure!(
            self.assets.len() == ENGINE_ASSETS.len()
                && ENGINE_ASSETS.iter().all(|key| self
                    .assets
                    .get(*key)
                    .is_some_and(|hash| valid_hex(hash, 64))),
            "Unexpected managed engine asset set"
        );
        Ok(())
    }
}

pub fn valid_run_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Request {
    pub fn validate(&self, run_id: &str) -> Result<()> {
        ensure!(
            self.schema_version == REQUEST_SCHEMA && self.run_id == run_id && valid_run_id(run_id),
            "Invalid Studio request identity"
        );
        ensure!(
            valid_hex(&self.review_digest, 64),
            "Invalid reviewed receipt digest"
        );
        ensure!(
            (1..=Step::ALL.len()).contains(&self.steps.len())
                && self
                    .steps
                    .windows(2)
                    .all(|pair| pair[0].id() < pair[1].id()),
            "Select distinct supported Studio steps"
        );
        let manual = self.steps.iter().any(|step| step.manual_llvm());
        ensure!(
            match &self.llvm_plan_digest {
                Some(digest) => manual && self.steps.len() == 1 && valid_hex(digest, 64),
                None => !manual,
            },
            "LLVM changes require a single reviewed candidate"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_requires_exact_sources_revisions_and_five_canonical_assets() {
        let receipt = EngineReceipt {
            schema_version: 1,
            studio_commit: "a".repeat(40),
            component_tree: "b".repeat(40),
            binary_sha256: "c".repeat(64),
            profile_sha256: "d".repeat(64),
            profile_version: 1,
            assets: ENGINE_ASSETS
                .iter()
                .map(|key| ((*key).into(), "e".repeat(64)))
                .collect(),
        };
        let wire = serde_json::to_string(&receipt).unwrap();
        assert_eq!(EngineReceipt::decode(wire.as_bytes()).unwrap(), receipt);
        for changed in [
            wire.replace(r#""schema_version":1"#, r#""schema_version":2"#),
            wire.replace(r#""profile_version":1"#, r#""profile_version":0"#),
            wire.replace(&"a".repeat(40), &"a".repeat(7)),
            wire.replace(&"b".repeat(40), &"b".repeat(64)),
            wire.replace(&"c".repeat(64), &"C".repeat(64)),
            wire.replace(&"d".repeat(64), &"d".repeat(63)),
            wire.replace(&"e".repeat(64), &"x".repeat(64)),
            wire.replace(ENGINE_ASSETS[0], "another/file"),
            wire.replace(ENGINE_ASSETS[0], ENGINE_ASSETS[1]),
            wire.replace(
                r#""assets":{"#,
                r#""assets":{".config/topgrade.tom\u006c":"hidden","#,
            ),
            wire.replace(r#""assets":{"#, r#""other":true,"assets":{"#),
            wire.clone() + &" ".repeat(ENGINE_RECEIPT_LIMIT),
        ] {
            assert_ne!(changed, wire);
            assert!(EngineReceipt::decode(changed.as_bytes()).is_err());
        }
    }

    #[test]
    fn reviewed_request_is_the_same_wire_contract_on_every_platform() {
        let mut request = Request {
            schema_version: REQUEST_SCHEMA,
            run_id: "run-42".into(),
            steps: vec![Step::GithubCliSkills, Step::Helm],
            review_digest: "b".repeat(64),
            llvm_plan_digest: None,
        };
        let wire = serde_json::to_value(&request).unwrap();
        assert_eq!(
            wire["steps"],
            serde_json::json!(["github_cli_skills", "helm"])
        );
        assert!(wire.get("llvm_plan_digest").is_none());
        assert!(request.validate("run-42").is_ok());
        assert!(request.validate("another-run").is_err());
        for selection in [
            vec![Step::Helm, Step::Helm],
            vec![Step::Helm, Step::CliVersions],
            vec![Step::LlvmHead],
        ] {
            request.steps = selection;
            assert!(request.validate("run-42").is_err());
        }
        request.llvm_plan_digest = Some("c".repeat(64));
        assert!(request.validate("run-42").is_ok());
        assert!(
            Step::ALL
                .iter()
                .all(|step| Step::find(step.id()) == Some(*step))
        );
    }
}
