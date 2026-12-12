use std::sync::OnceLock;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::platform::{DesktopPlatform, platform_excluded};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCatalog {
    pub schema_version: u32,
    pub source: AgentCatalogSource,
    pub agents: Vec<AgentCatalogEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCatalogSource {
    pub official_registry: AgentCatalogOfficialRegistrySource,
    pub local_supplement: AgentCatalogLocalSupplementSource,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCatalogOfficialRegistrySource {
    pub url: String,
    pub registry_version: String,
    pub fetched_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCatalogLocalSupplementSource {
    pub path: String,
    pub sha256: String,
    pub fetched_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCatalogEntry {
    pub id: String,
    pub label: String,
    /// Published Registry version or pinned package version, kept as supplied.
    pub version: String,
    pub provenance: AgentCatalogProvenance,
    pub description: String,
    pub repository: Option<String>,
    pub website: Option<String>,
    pub icon_key: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Already installed ACP executable; its arguments exclude the npm launcher/package.
    pub local_launch: Option<LocalAgentLaunch>,
    /// Local Agent CLI whose ACP adapter may be prepared by the controlled setup probe.
    pub installed_command: Option<String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    pub primary_agent_dir: Option<String>,
    #[serde(default)]
    pub project_primary_agent_dir: Option<String>,
    #[serde(default)]
    pub compatible_agent_dirs: Vec<String>,
    #[serde(default)]
    pub supports_system_prompt: bool,
    #[serde(default)]
    pub supports_external_session_sync: bool,
    #[serde(default)]
    pub excluded_platforms: Vec<DesktopPlatform>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AgentCatalogSourceKind {
    OfficialRegistry,
    LocalSupplement,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AgentIntegrationOrigin {
    Official,
    CommunityAdapter,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentCatalogProvenance {
    pub source_kind: AgentCatalogSourceKind,
    pub integration_origin: AgentIntegrationOrigin,
    pub validated_version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAgentLaunch {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

pub fn builtin_agent_catalog() -> &'static AgentCatalog {
    static CATALOG: OnceLock<AgentCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        parse_agent_catalog(include_str!("../resources/agent-catalog.json"))
            .expect("embedded agent-catalog.json is valid")
    })
}

pub fn builtin_agent(id: &str) -> Option<&'static AgentCatalogEntry> {
    builtin_agent_catalog()
        .agents
        .iter()
        .find(|entry| entry.id == id)
}

impl AgentCatalogEntry {
    pub fn supports_platform(&self, platform: DesktopPlatform) -> bool {
        !platform_excluded(&self.excluded_platforms, platform)
    }
}

fn parse_agent_catalog(json: &str) -> Result<AgentCatalog> {
    let catalog: AgentCatalog = serde_json::from_str(json).context("invalid Agent catalog JSON")?;
    anyhow::ensure!(
        catalog.schema_version == 2,
        "unsupported Agent catalog schema"
    );
    anyhow::ensure!(!catalog.agents.is_empty(), "Agent catalog is empty");
    let mut ids = std::collections::BTreeSet::new();
    for entry in &catalog.agents {
        anyhow::ensure!(
            !entry.id.trim().is_empty(),
            "Agent catalog contains an empty id"
        );
        anyhow::ensure!(
            ids.insert(entry.id.as_str()),
            "duplicate Agent catalog id `{}`",
            entry.id
        );
        validate_entry(entry)?;
    }
    Ok(catalog)
}

fn is_exact_calendar_date(version: &str) -> bool {
    version.len() == 10
        && !version.starts_with("0000")
        && version.bytes().enumerate().all(|(i, byte)| match i {
            4 | 7 => byte == b'.',
            _ => byte.is_ascii_digit(),
        })
        && chrono::NaiveDate::parse_from_str(version, "%Y.%m.%d").is_ok()
}

fn validate_entry(entry: &AgentCatalogEntry) -> Result<()> {
    let official = entry.provenance.source_kind == AgentCatalogSourceKind::OfficialRegistry;
    let valid_candidate = if official && entry.id == "cursor" {
        is_exact_calendar_date(&entry.version)
    } else {
        semver::Version::parse(&entry.version).is_ok()
            || (official && is_registry_version(&entry.version))
    };
    ensure!(
        valid_candidate,
        "Agent `{}` has an invalid version: {:?}",
        entry.id,
        entry.version
    );
    ensure!(
        semver::Version::parse(&entry.provenance.validated_version).is_ok(),
        "Agent `{}` has an invalid validated version: validatedVersion={:?}",
        entry.id,
        entry.provenance.validated_version
    );
    ensure!(
        !entry.icon_key.is_empty()
            && !entry.icon_key.contains(['/', '\\'])
            && entry.icon_key != "."
            && entry.icon_key != "..",
        "Agent `{}` has an invalid icon key",
        entry.id
    );
    ensure!(
        !entry.command.is_empty(),
        "Agent `{}` has an empty launch command",
        entry.id
    );
    for directory in entry
        .primary_agent_dir
        .iter()
        .chain(entry.project_primary_agent_dir.iter())
        .chain(entry.compatible_agent_dirs.iter())
    {
        let path = std::path::Path::new(directory);
        ensure!(
            !directory.trim().is_empty()
                && path.is_relative()
                && !path.components().any(|component| {
                    matches!(component.as_os_str().to_str(), Some("." | ".."))
                }),
            "Agent `{}` has an invalid Skill directory",
            entry.id
        );
    }
    let mut excluded = std::collections::BTreeSet::new();
    for platform in &entry.excluded_platforms {
        ensure!(
            excluded.insert(*platform),
            "Agent `{}` has duplicate platform exclusion `{}/{}`",
            entry.id,
            platform.os.as_str(),
            platform.arch.as_str()
        );
    }
    Ok(())
}

fn is_registry_version(version: &str) -> bool {
    let Some((major, rest)) = version.split_once('.') else {
        return false;
    };
    let Some((minor, patch)) = rest.split_once('.') else {
        return false;
    };
    [major, minor, patch]
        .into_iter()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_contains_the_curated_agents() {
        let catalog = builtin_agent_catalog();
        assert_eq!(catalog.agents.len(), 14);
        assert!(builtin_agent("amp-acp").is_some());
        let pi = builtin_agent("pi-acp").unwrap();
        assert_eq!(pi.command, "npx");
        assert!(!pi.version.is_empty());
        assert_eq!(
            pi.args,
            ["-y".to_string(), format!("pi-acp@{}", pi.version)]
        );
        assert_eq!(pi.primary_agent_dir.as_deref(), Some(".pi/agent"));
        assert_eq!(pi.project_primary_agent_dir.as_deref(), Some(".pi"));
        assert_eq!(pi.compatible_agent_dirs, [".agents"]);
        assert!(builtin_agent("glm-acp-agent").is_none());
        let kimi = builtin_agent("kimi").unwrap();
        assert_eq!(kimi.primary_agent_dir.as_deref(), Some(".kimi-code"));
        assert_eq!(kimi.compatible_agent_dirs, [".agents"]);
        let deepseek = builtin_agent("deepseek-harness").unwrap();
        assert_eq!(deepseek.command, "dsh");
        assert_eq!(deepseek.args, ["--profile".to_string(), "acp".to_string()]);
        assert_eq!(
            deepseek.provenance.source_kind,
            AgentCatalogSourceKind::LocalSupplement
        );
        assert_eq!(
            deepseek.provenance.integration_origin,
            AgentIntegrationOrigin::Official
        );
        assert_eq!(deepseek.provenance.validated_version, "0.2.1-rc.2");
        assert_eq!(deepseek.primary_agent_dir.as_deref(), Some(".dsh"));
        assert_eq!(deepseek.compatible_agent_dirs, [".agents"]);
        let qoder = builtin_agent("qoder").unwrap();
        assert_eq!(
            qoder.args,
            [
                "-y".to_string(),
                "@qoder-ai/qodercli@1.1.86".to_string(),
                "--acp".to_string()
            ]
        );
        assert_eq!(qoder.provenance.validated_version, "1.1.86");
        let qoder_local_launch = qoder.local_launch.as_ref().unwrap();
        assert_eq!(qoder_local_launch.command, "qodercli");
        assert_eq!(qoder_local_launch.args, ["--acp".to_string()]);
        assert_eq!(qoder.installed_command.as_deref(), Some("qodercli"));
        assert_eq!(qoder.primary_agent_dir.as_deref(), Some(".qoder"));
        assert_eq!(qoder.compatible_agent_dirs, [".agents"]);
        assert_eq!(
            qoder.excluded_platforms,
            [crate::platform::DesktopPlatform::new(
                crate::platform::DesktopOperatingSystem::Windows,
                crate::platform::DesktopArchitecture::Aarch64,
            )]
        );
        let zcode = builtin_agent("zcode-acp").unwrap();
        assert_eq!(zcode.command, "npx");
        assert_eq!(
            zcode.args,
            ["-y", "--ignore-scripts", "zcode-acp-server@0.84.1"]
        );
        let local = zcode.local_launch.as_ref().unwrap();
        assert_eq!(local.command, "zcode-acp-server");
        assert!(local.args.is_empty());
        assert_eq!(
            zcode.provenance.source_kind,
            AgentCatalogSourceKind::LocalSupplement
        );
        assert_eq!(
            zcode.provenance.integration_origin,
            AgentIntegrationOrigin::CommunityAdapter
        );
        assert_eq!(zcode.provenance.validated_version, "0.84.1");
        assert_eq!(zcode.primary_agent_dir.as_deref(), Some(".zcode"));
        assert_eq!(zcode.project_primary_agent_dir.as_deref(), Some(".agents"));
        assert_eq!(zcode.compatible_agent_dirs, [".agents"]);
        assert!(catalog.agents.iter().all(|entry| {
            let local_supplement = entry.id == "deepseek-harness" || entry.id == "zcode-acp";
            let expected_source_kind = if local_supplement {
                AgentCatalogSourceKind::LocalSupplement
            } else {
                AgentCatalogSourceKind::OfficialRegistry
            };
            let expected_origin = if entry.id == "zcode-acp" {
                AgentIntegrationOrigin::CommunityAdapter
            } else {
                AgentIntegrationOrigin::Official
            };
            entry.provenance.source_kind == expected_source_kind
                && entry.provenance.integration_origin == expected_origin
                && !entry.provenance.validated_version.is_empty()
                && (entry.excluded_platforms.is_empty() || entry.id == "qoder")
        }));
    }

    #[test]
    fn official_cursor_candidate_version_contract() {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/cursor-candidate-versions.json"
        ))
        .unwrap();
        let mut catalog: serde_json::Value =
            serde_json::from_str(include_str!("../resources/agent-catalog.json")).unwrap();
        let cursor = catalog["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == "cursor")
            .unwrap()
            .clone();
        catalog["agents"] = serde_json::json!([cursor]);
        for (group, accepted) in [("valid", true), ("invalid", false)] {
            for version in cases[group].as_array().unwrap() {
                catalog["agents"][0]["version"] = version.clone();
                let result = parse_agent_catalog(&catalog.to_string());
                assert_eq!(result.is_ok(), accepted, "{version}: {result:?}");
            }
        }

        let date = "2026.12.02";
        for (id, source, validated, field) in [
            ("cursor", "local-supplement", "1.2.3", "version"),
            ("cursor", "official-registry", date, "validatedVersion"),
        ] {
            let entry = &mut catalog["agents"][0];
            entry["id"] = id.into();
            entry["version"] = date.into();
            entry["provenance"]["sourceKind"] = source.into();
            entry["provenance"]["validatedVersion"] = validated.into();
            let err = parse_agent_catalog(&catalog.to_string())
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(id) && err.contains(field) && err.contains(&format!("{date:?}")),
                "{err}"
            );
        }
    }

    #[test]
    fn official_registry_version_preserves_zero_padded_components() {
        let mut fixture: serde_json::Value =
            serde_json::from_str(include_str!("../resources/agent-catalog.json")).unwrap();
        let agents = fixture["agents"].as_array_mut().unwrap();
        agents.retain(|entry| entry["id"] == "goose");
        agents[0]["provenance"]["validatedVersion"] = "1.2.3".into();

        for version in ["2026.12.02", "001.02.003", "1.2.3-rc.1+build"] {
            fixture["agents"][0]["version"] = version.into();
            let catalog = parse_agent_catalog(&fixture.to_string()).unwrap();
            assert_eq!(catalog.agents[0].version, version);
            assert_eq!(catalog.agents[0].provenance.validated_version, "1.2.3");
        }

        for version in [
            "",
            "latest",
            "2026.12",
            "2026.12.02.1",
            " 2026.12.02 ",
            "001.02.003\n",
        ] {
            fixture["agents"][0]["version"] = version.into();
            let error = parse_agent_catalog(&fixture.to_string()).unwrap_err();
            assert!(error.to_string().contains("invalid version"), "{version}");
        }
        fixture["agents"][0]["version"] = "2026.12.02".into();

        fixture["agents"][0]["provenance"]["validatedVersion"] = "2026.12.02".into();
        let error = parse_agent_catalog(&fixture.to_string()).unwrap_err();
        assert!(error.to_string().contains("invalid validated version"));
    }

    #[test]
    fn platform_exclusions_are_typed_and_reject_duplicates() {
        let entry = serde_json::from_str::<AgentCatalogEntry>(
            r#"{
              "id": "qoder",
              "label": "Qoder",
              "version": "0.2.14",
              "provenance": {
                "sourceKind": "official-registry",
                "integrationOrigin": "official",
                "validatedVersion": "0.2.14"
              },
              "description": "fixture",
              "repository": null,
              "website": null,
              "iconKey": "qoder",
              "command": "npx",
              "args": ["-y", "@qoder-ai/qodercli@0.2.14", "--acp"],
              "excludedPlatforms": [
                {"os": "windows", "arch": "aarch64"},
                {"os": "windows", "arch": "aarch64"}
              ]
            }"#,
        )
        .unwrap();
        let error = validate_entry(&entry).unwrap_err().to_string();
        assert!(error.contains("duplicate platform exclusion"), "{error}");
    }
}
