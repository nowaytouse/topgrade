//! Validate Gradle input and plan text changes without running a wrapper or build.
use super::dependencies::name as name_of;
use color_eyre::eyre::{Result, ensure};
use regex::{Captures, Regex};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::LazyLock,
};

#[cfg(target_os = "macos")]
pub(crate) const API: &str = "https://services.gradle.org/versions/nightly";
pub(crate) const WRAPPER: &str = "gradle/wrapper/gradle-wrapper.properties";

pub(crate) static VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9]+(?:\.[0-9]+){1,2}-[0-9]{14}\+[0-9]{4}").expect("static Gradle version pattern")
});

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Nightly {
    pub(crate) version: String,
    pub(crate) download_url: String,
    pub(crate) checksum: String,
}

pub(crate) fn valid_version(version: &str) -> bool {
    version.len() <= 96 && VERSION.find(version).is_some_and(|found| found.as_str() == version)
}

impl Nightly {
    pub(crate) fn validate(mut self) -> Result<Self> {
        ensure!(valid_version(&self.version), "Invalid Gradle Nightly version");
        self.checksum.make_ascii_lowercase();
        ensure!(
            crate::input::lower_hex_256(&self.checksum),
            "Invalid Gradle Nightly SHA-256"
        );
        ensure!(
            self.download_url
                == format!(
                    "https://services.gradle.org/distributions-snapshots/gradle-{}-bin.zip",
                    self.version
                ),
            "Gradle Nightly metadata did not name its official immutable ZIP"
        );
        Ok(self)
    }
}

pub(crate) fn wrapper_distribution(properties: &str) -> Result<bool> {
    // Java Properties accepts escapes, alternate separators and continuation
    // lines. Do not validate one URL and let Java select a second definition.
    for line in properties.lines() {
        ensure!(!line.contains(['\r', '\0']), "Invalid Gradle wrapper line boundary");
        let body = line.trim_start();
        if body.starts_with(['#', '!']) || body.is_empty() {
            continue;
        }
        let key = body.split(['=', ':', ' ', '\t', '\x0c']).next().unwrap_or_default();
        ensure!(
            !key.contains('\\') && !line.ends_with('\\'),
            "Ambiguous Gradle wrapper property"
        );
        if matches!(key, "distributionUrl" | "distributionSha256Sum") {
            ensure!(
                line.strip_prefix(key).is_some_and(|v| v.starts_with('=')),
                "Non-canonical Gradle wrapper property"
            );
        }
    }
    let urls = properties
        .lines()
        .filter_map(|line| line.strip_prefix("distributionUrl="))
        .collect::<Vec<_>>();
    let checksums = properties
        .lines()
        .filter_map(|line| line.strip_prefix("distributionSha256Sum="))
        .collect::<Vec<_>>();
    let [url] = urls.as_slice() else {
        color_eyre::eyre::bail!("Ambiguous Gradle wrapper distribution URL");
    };
    ensure!(
        Regex::new(r"^https://(?:services|downloads)\.gradle\.org/distributions(?:-snapshots)?/gradle-[0-9][A-Za-z0-9.+-]*-(?:bin|all)\.zip$")?
            .is_match(&url.replace("\\:", ":")),
        "Gradle wrapper distribution is outside the approved official URLs"
    );
    match checksums.as_slice() {
        [] => Ok(false),
        [digest] if digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()) => Ok(true),
        _ => color_eyre::eyre::bail!("Invalid or duplicate Gradle wrapper checksum"),
    }
}

pub(crate) fn rewrite_wrapper(old: &str, metadata: &[u8]) -> Result<String> {
    wrapper_distribution(old)?;
    let nightly = crate::strict_json::decode::<Nightly>(metadata)?.validate()?;
    let url = nightly.download_url.as_str();
    let mut text = String::new();
    let mut urls = 0;
    let mut checksums = 0;
    let newline = if old.contains("\r\n") { "\r\n" } else { "\n" };
    for line in old.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        if body.starts_with("distributionUrl=") {
            urls += 1;
            text.push_str(&format!("distributionUrl={}{newline}", url.replace(':', "\\:")));
        } else if body.starts_with("distributionSha256Sum=") {
            checksums += 1;
            text.push_str(&format!("distributionSha256Sum={}{newline}", nightly.checksum));
        } else {
            text.push_str(line);
        }
    }
    ensure!(
        urls == 1 && checksums <= 1,
        "Ambiguous Gradle wrapper distribution properties"
    );
    if checksums == 0 {
        if !text.ends_with('\n') {
            text.push_str(newline);
        }
        text.push_str(&format!("distributionSha256Sum={}{newline}", nightly.checksum));
    }
    ensure!(wrapper_distribution(&text)?, "Unverified wrapper candidate");
    Ok(text)
}

#[derive(Deserialize)]
struct Report {
    outdated: Dependencies<Dependency>,
    unresolved: Dependencies<BTreeMap<String, serde_json::Value>>,
    skipped: Configurations,
    gradle: Channels,
}

#[derive(Deserialize)]
struct Dependencies<T> {
    count: usize,
    dependencies: Vec<T>,
}

#[derive(Deserialize)]
struct Configurations {
    count: usize,
    configurations: Vec<BTreeMap<String, serde_json::Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Channels {
    enabled: bool,
    running: Option<Channel>,
    current: Option<Channel>,
    release_candidate: Option<Channel>,
    nightly: Option<Channel>,
}

#[derive(Deserialize)]
struct Channel {
    #[serde(rename = "isFailure")]
    failure: bool,
}

#[derive(Deserialize)]
struct Dependency {
    group: String,
    name: String,
    version: String,
    available: Available,
    #[serde(default)]
    configurations: Vec<String>,
    #[serde(default)]
    contributed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Available {
    pre_release: Option<String>,
    integration: Option<String>,
    milestone: Option<String>,
    release: Option<String>,
}

impl Report {
    fn check(&self) -> Result<()> {
        ensure!(
            self.outdated.count == self.outdated.dependencies.len()
                && self.unresolved.count == self.unresolved.dependencies.len()
                && self.skipped.count == self.skipped.configurations.len(),
            "Gradle report section counts do not match their contents"
        );
        ensure!(
            self.unresolved.count == 0
                && self.skipped.count == 0
                && (!self.gradle.enabled || self.gradle.nightly.is_some())
                && [
                    self.gradle.running.as_ref(),
                    self.gradle.current.as_ref(),
                    self.gradle.release_candidate.as_ref(),
                    self.gradle.nightly.as_ref(),
                ]
                .into_iter()
                .flatten()
                .all(|channel| !channel.failure),
            "Gradle report contains unverified dependencies, configurations, or channels"
        );
        Ok(())
    }
}

impl Dependency {
    fn target(&self, edge: bool) -> Option<&str> {
        let target = if edge {
            [
                &self.available.pre_release,
                &self.available.integration,
                &self.available.milestone,
                &self.available.release,
            ]
            .into_iter()
            .find_map(Option::as_deref)?
        } else {
            let target = self.available.release.as_deref()?;
            let major = |value: &str| value.split('.').next().and_then(|part| part.parse::<u32>().ok());
            if major(&self.version).is_none() || major(&self.version) != major(target) {
                return None;
            }
            target
        };
        (target != self.version).then_some(target)
    }

    fn plugin_managed(&self) -> bool {
        self.contributed
            || (!self.configurations.is_empty()
                && self.configurations.iter().all(|config| {
                    matches!(
                        config.as_str(),
                        "kotlinCompilerClasspath"
                            | "kotlinBuildToolsApiClasspath"
                            | "kotlinAbiValidationCompatClasspath"
                            | "kotlinKlibCommonizerClasspath"
                            | "kotlinBouncyCastleConfiguration"
                            | "androidLintTool"
                    ) || config.starts_with("unified-test-platform-")
                        || (config.starts_with("kotlinCompilerPluginClasspath")
                            && config != "kotlinCompilerPluginClasspath")
                }))
    }
}

pub(crate) fn rewrite_report(bytes: &[u8], sources: &mut BTreeMap<PathBuf, String>, edge: bool) -> Result<Vec<String>> {
    let report: Report = crate::strict_json::decode(bytes)?;
    report.check()?;
    let mut notes = Vec::new();
    let mut selected = BTreeMap::new();
    for dependency in &report.outdated.dependencies {
        crate::ctrlc::check()?;
        let Some(target) = dependency.target(edge) else {
            continue;
        };
        let key = (&dependency.group, &dependency.name);
        let request = (&dependency.version, target);
        if let Some(previous) = selected.insert(key, request) {
            ensure!(
                previous == request,
                "Conflicting targets for the same Gradle coordinate"
            );
            continue;
        }
        if !rewrite_dependency(sources, dependency, target)? && !dependency.plugin_managed() {
            notes.push(format!(
                "No unambiguous Gradle declaration for {}:{} ({} -> {})",
                dependency.group, dependency.name, dependency.version, target
            ));
        }
    }
    Ok(notes)
}

fn replace(text: &mut String, expression: &str, version: &str) -> Result<bool> {
    let expression = Regex::new(expression)?;
    let updated = expression.replace_all(text, |matched: &Captures<'_>| {
        format!("{}{version}{}", &matched[1], &matched[2])
    });
    if updated == *text {
        return Ok(false);
    }
    *text = updated.into_owned();
    Ok(true)
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
}

fn rewrite_dependency(sources: &mut BTreeMap<PathBuf, String>, dependency: &Dependency, version: &str) -> Result<bool> {
    let Dependency {
        group,
        name,
        version: current,
        ..
    } = dependency;
    ensure!(
        [group.as_str(), name.as_str(), current.as_str(), version]
            .into_iter()
            .all(token),
        "Invalid coordinate or version in Gradle report"
    );
    let coordinate = format!("{group}:{name}");
    let direct = regex::escape(&format!("{coordinate}:"));
    let old = regex::escape(current);
    let plugin = (name == &format!("{group}.gradle.plugin")).then(|| regex::escape(group));
    let variable = Regex::new(&format!(r#"{direct}\$\{{?([A-Za-z_][A-Za-z0-9_.-]*)\}}?"#))?;
    let mut variables = BTreeSet::new();
    let mut changed = false;
    for source in sources.values() {
        variables.extend(variable.captures_iter(source).map(|match_| match_[1].to_owned()));
    }
    // A variable shared with another declaration cannot be changed safely.
    // Count the one assignment and one reference, including uses outside
    // dependency syntax. A false positive simply requires human review.
    variables.retain(|variable| {
        sources
            .values()
            .flat_map(|text| text.matches(variable.as_str()))
            .take(3)
            .count()
            == 2
    });
    for (path, text) in sources.iter_mut() {
        if name_of(path) == "libs.versions.toml" {
            changed |= rewrite_catalog(text, dependency, version)?;
            continue;
        }
        changed |= replace(text, &format!(r#"(["']{direct}){old}(["'])"#), version)?;
        if let Some(plugin) = &plugin {
            changed |= replace(
                text,
                &format!(r#"(\bid\s*\(?\s*["']{plugin}["']\s*\)?\s*\.?version\s*\(?\s*["']){old}(["'])"#),
                version,
            )?;
        }
        for variable in &variables {
            let key = regex::escape(variable);
            if name_of(path) == "gradle.properties" {
                changed |= replace(
                    text,
                    &format!(r"(?m)^([ \t]*{key}[ \t]*[=:][ \t]*){old}([ \t]*(?:\r)?$)"),
                    version,
                )?;
            } else {
                changed |= replace(
                    text,
                    &format!(r#"(?m)^([ \t]*(?:(?:val|var|def)[ \t]+)?{key}[ \t]*=[ \t]*["']){old}(["'])"#),
                    version,
                )?;
            }
        }
    }
    Ok(changed)
}

fn rewrite_catalog(text: &mut String, dependency: &Dependency, version: &str) -> Result<bool> {
    let catalog: toml::Table =
        toml::from_str(text).map_err(|_| color_eyre::eyre::eyre!("Invalid Gradle version catalog"))?;
    let mut expected = catalog.clone();
    let mut candidate = text.clone();
    let coordinate = format!("{}:{}", dependency.group, dependency.name);
    let plugin =
        (dependency.name == format!("{}.gradle.plugin", dependency.group)).then_some(dependency.group.as_str());
    let mut relevant = Vec::new();
    let shorthand = format!("{coordinate}:{}", dependency.version);
    let mut reference_counts = BTreeMap::<String, usize>::new();
    for section in ["libraries", "plugins"] {
        if let Some(entries) = catalog.get(section).and_then(toml::Value::as_table) {
            for (alias, entry) in entries {
                if section == "libraries" && entry.as_str() == Some(&shorthand) {
                    expected[section][alias] = toml::Value::String(format!("{coordinate}:{version}"));
                    continue;
                }
                let reference = entry
                    .get("version")
                    .and_then(|version| version.get("ref"))
                    .and_then(toml::Value::as_str);
                if let Some(reference) = reference {
                    *reference_counts.entry(reference.into()).or_default() += 1;
                }
                let matches = if section == "plugins" {
                    plugin.is_some_and(|id| entry.get("id").and_then(toml::Value::as_str) == Some(id))
                } else {
                    entry.get("module").and_then(toml::Value::as_str) == Some(coordinate.as_str())
                        || (entry.get("group").and_then(toml::Value::as_str) == Some(&dependency.group)
                            && entry.get("name").and_then(toml::Value::as_str) == Some(&dependency.name))
                };
                if matches {
                    relevant.push((section, alias, reference));
                }
            }
        }
    }
    let old = regex::escape(&dependency.version);
    let coord = regex::escape(&format!("{coordinate}:"));
    let mut changed = replace(&mut candidate, &format!(r#"(["']{coord}){old}(["'])"#), version)?;
    for (section, alias, reference) in relevant {
        if let Some(reference) = reference {
            // A shared catalog key may also control a dependency absent from the report.
            if reference_counts.get(reference) == Some(&1)
                && catalog
                    .get("versions")
                    .and_then(|versions| versions.get(reference))
                    .and_then(toml::Value::as_str)
                    == Some(&dependency.version)
            {
                expected["versions"][reference] = toml::Value::String(version.to_owned());
                let key = regex::escape(reference);
                changed |= replace(
                    &mut candidate,
                    &format!(r#"(?m)^([ \t]*(?:{key}|"{key}"|'{key}')[ \t]*=[ \t]*["']){old}(["'][^\n]*$)"#),
                    version,
                )?;
            }
        } else if catalog[section][alias].get("version").and_then(toml::Value::as_str) == Some(&dependency.version) {
            expected[section][alias]["version"] = toml::Value::String(version.to_owned());
            let alias = regex::escape(alias);
            changed |= replace(
                &mut candidate,
                &format!(
                    r#"(?m)^([ \t]*(?:{alias}|"{alias}"|'{alias}')[ \t]*=[ \t]*\{{[^}}\n]*\bversion[ \t]*=[ \t]*["']){old}(["'][^}}\n]*\}}[^\n]*$)"#
                ),
                version,
            )?;
        }
    }
    if changed {
        let actual: toml::Table = toml::from_str(&candidate)
            .map_err(|_| color_eyre::eyre::eyre!("Updated Gradle version catalog is invalid"))?;
        // Regexes preserve layout, but the same alias can occur in multiple
        // sections. Only accept the exact reviewed set of semantic edits.
        if actual != expected || actual == catalog {
            return Ok(false);
        }
        *text = candidate;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapper_bootstrap_requires_a_pinned_official_distribution() -> Result<()> {
        let source = "distributionUrl=https\\://services.gradle.org/distributions/gradle-9.8.2-bin.zip\n";
        assert!(!wrapper_distribution(source)?);
        assert!(wrapper_distribution(&format!(
            "{source}distributionSha256Sum={}\n",
            "a".repeat(64)
        ))?);
        assert!(wrapper_distribution(&source.replace("services.gradle.org", "example.org")).is_err());
        assert!(wrapper_distribution(&source.repeat(2)).is_err());
        Ok(())
    }

    #[test]
    fn wrapper_rejects_java_override_syntax_and_checks_metadata_identity() -> Result<()> {
        let source = "distributionUrl=https\\://services.gradle.org/distributions/gradle-9.8-bin.zip\r\nzipStoreBase=GRADLE_USER_HOME";
        for hidden in [
            " distributionUrl=other",
            "distributionUrl:other",
            "# comment\rdistributionUrl=other",
            "distributionSha256Sum other",
            r"distributionU\u0072l=other",
            "unrelated=continued\\",
        ] {
            assert!(
                wrapper_distribution(&format!("{source}\r\n{hidden}\r\n")).is_err(),
                "{hidden}"
            );
        }
        let version = "9.10.0-20261104002831+0000";
        let url = format!("https://services.gradle.org/distributions-snapshots/gradle-{version}-bin.zip");
        let metadata = serde_json::json!({"version":version,"downloadUrl":url,"checksum":"B".repeat(64)}).to_string();
        let result = rewrite_wrapper(source, metadata.as_bytes())?;
        assert!(result.contains(&format!("distributionSha256Sum={}\r\n", "b".repeat(64))));
        assert!(result.contains("zipStoreBase=GRADLE_USER_HOME\r\n"));
        assert_eq!(result, rewrite_wrapper(&result, metadata.as_bytes())?);
        assert!(
            rewrite_wrapper(
                source,
                metadata.replace("services.gradle.org", "example.org").as_bytes()
            )
            .is_err()
        );
        assert!(rewrite_wrapper(source, metadata.replace(&"B".repeat(64), "invalid").as_bytes()).is_err());
        assert!(
            rewrite_wrapper(
                source,
                metadata.replacen('{', r#"{"junk":true,"junk":false,"#, 1).as_bytes()
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn report_does_not_update_another_alias_or_shared_build_variable() -> Result<()> {
        let dep: Dependency = serde_json::from_str(
            r#"{"group":"org.example","name":"core","version":"1.2","available":{"release":"1.3","preRelease":"2.0-rc1"}}"#,
        )?;
        assert_eq!(dep.target(false), Some("1.3"));
        assert_eq!(dep.target(true), Some("2.0-rc1"));
        let original = r#"[libraries]
core = { module = "org.example:core", version = "1.2" }
[plugins]
core = { id = "unrelated", version = "1.2" }
"#;
        let mut catalog = original.to_owned();
        assert!(!rewrite_catalog(&mut catalog, &dep, "1.3")?);
        assert_eq!(catalog, original);
        let mut shorthand = String::from("[libraries]\ncore = \"org.example:core:1.2\"\n");
        assert!(rewrite_catalog(&mut shorthand, &dep, "1.3")?);
        assert!(shorthand.contains("org.example:core:1.3"));
        let script = PathBuf::from("build.gradle.kts");
        let owned = "val coreVersion = \"1.2\"\nimplementation(\"org.example:core:$coreVersion\")\n";
        let mut sources = BTreeMap::from([(
            script.clone(),
            format!("{owned}implementation(\"org.other:lib:$coreVersion\")\n"),
        )]);
        let before = sources.clone();
        assert!(!rewrite_dependency(&mut sources, &dep, "1.3")?);
        assert_eq!(before, sources);
        sources.insert(script.clone(), owned.to_string());
        assert!(rewrite_dependency(&mut sources, &dep, "1.3")?);
        assert_eq!(sources[&script], owned.replace("1.2", "1.3"));
        Ok(())
    }

    #[test]
    fn conflicting_targets_require_another_report() {
        let report = serde_json::json!({
            "outdated":{"count":2,"dependencies":[
                {"group":"org","name":"lib","version":"1.1","available":{"release":"1.2"}},
                {"group":"org","name":"lib","version":"1.1","available":{"release":"1.3"}}
            ]},
            "unresolved":{"count":0,"dependencies":[]},
            "skipped":{"count":0,"configurations":[]},
            "gradle":{"enabled":false}
        });
        let error = rewrite_report(report.to_string().as_bytes(), &mut BTreeMap::new(), false).unwrap_err();
        assert!(error.to_string().contains("Conflicting targets"));
    }

    #[test]
    fn incomplete_report_prevents_version_changes() -> Result<()> {
        let report: Report = serde_json::from_str(
            r#"{
          "outdated":{"count":0,"dependencies":[]},
          "unresolved":{"count":1,"dependencies":[{"group":"test"}]},
          "skipped":{"count":0,"configurations":[]},
          "gradle":{"enabled":true,"nightly":{"isFailure":false}}
        }"#,
        )?;
        assert!(report.check().is_err());
        Ok(())
    }

    #[test]
    fn catalog_changes_exact_owned_declarations_but_not_shared_version_refs() -> Result<()> {
        let dep: Dependency = serde_json::from_str(
            r#"{
          "group":"example","name":"one","version":"1.2","available":{"release":"1.3"}
        }"#,
        )?;
        let mut catalog = r#"[versions]
shared = "1.2"
[libraries]
one = { module = "example:one", version.ref = "shared" }
two = { module = "example:two", version.ref = "shared" }
direct = { module = "example:one", version = "1.2" }
"#
        .to_owned();
        assert!(rewrite_catalog(&mut catalog, &dep, "1.3")?);
        assert!(catalog.contains(r#"shared = "1.2""#));
        assert!(catalog.contains(r#"direct = { module = "example:one", version = "1.3" }"#));
        assert!(!rewrite_catalog(&mut catalog, &dep, "1.3")?);
        Ok(())
    }
}
