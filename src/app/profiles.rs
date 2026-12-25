use anyhow::{Context, Result, anyhow, bail};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::warn;
use walkdir::WalkDir;

use crate::channel::{
    ProfileChannelCapability, RELEASE_CHANNEL, profile_channel_capability_enabled,
};
use crate::config::DesktopLanguage;
use crate::frontmatter::{
    FrontmatterUpdate, parse_frontmatter_document, parse_optional_frontmatter_document,
    render_frontmatter_document, update_frontmatter_document,
};
use crate::prompts::{
    LocalizedText, PROFILE_ACCEPT, PROFILE_CICD, PROFILE_CLEAN, PROFILE_DEV, PROFILE_DEV_TEST,
    PROFILE_GRILLME, PROFILE_INTERVIEW, PROFILE_OVERLAY_DEV_TEST_AUTO_COMMIT,
    PROFILE_OVERLAY_REQUIREMENT_IDENTITY, PROFILE_PLAN, PROFILE_REVIEW, PROFILE_TEST,
    PROFILE_WEAPM, PROFILE_WORKFLOW_FORGE, profile_template_validation_contexts,
    prompt_by_language, render,
};
use crate::storage::{GoldBandPaths, ensure_parent_dir};

static PROFILE_ID_COUNTER: AtomicU64 = AtomicU64::new(0);
const BUILT_IN_PROFILE_TIMESTAMP: &str = "2026-05-27 00:00:00";
const IMPORT_PROFILE_FILE_CAP: usize = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProfileScope {
    BuiltIn,
    User,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProfileInput {
    pub name: String,
    pub summary: String,
    pub content: String,
    #[serde(default)]
    pub dynamic_template: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub summary_source: String,
    pub content: String,
    pub dynamic_template: bool,
    pub scope: ProfileScope,
    pub is_built_in: bool,
    /// 由工作流生成（工作流铸造）落库的角色。它随工作流回收：没有任何模板、任务或
    /// 可继续的运行再引用它时自动删除；用户手工建的角色永不自动删除。
    #[serde(default)]
    pub forged: bool,
    pub created_at: String,
    pub updated_at: String,
    pub path: String,
}

/// The Multica catalog lists metadata, never a role's executable content.
#[derive(Debug, Clone)]
pub struct ProfileInventoryEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub is_built_in: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileList {
    pub profiles: Vec<ProfileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProfilesInput {
    pub folder_path: String,
    #[serde(default)]
    pub dynamic_template: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProfileFilesInput {
    pub file_paths: Vec<String>,
    #[serde(default)]
    pub dynamic_template: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportRecordStatus {
    Imported,
    ImportedWithFallbacks,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProfileFieldFallback {
    Name,
    Summary,
    FrontmatterMissing,
    DynamicTemplateDowngraded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportProfileErrorCode {
    ReadFailed,
    InvalidFrontmatter,
    EmptyFile,
    MissingName,
    CreateFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProfileError {
    pub code: ImportProfileErrorCode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedProfileRecord {
    pub source_path: String,
    pub status: ImportRecordStatus,
    pub name: String,
    pub fallbacks: Vec<ProfileFieldFallback>,
    pub imported_id: Option<String>,
    pub error: Option<ImportProfileError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProfilesResult {
    pub total_scanned: usize,
    pub imported: Vec<ImportedProfileRecord>,
    pub failed: Vec<ImportedProfileRecord>,
    pub truncated: bool,
}

struct ParsedProfile {
    id: String,
    name: String,
    summary: String,
    summary_source: String,
    created_at: String,
    updated_at: String,
    content: String,
    dynamic_template: bool,
    forged: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct DefaultProfileIds {
    by_key: BTreeMap<String, String>,
}

impl DefaultProfileIds {
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.by_key.get(key).map(String::as_str)
    }
}

#[derive(Debug, Clone, Copy)]
struct LocalizedProfileText(LocalizedText);

impl LocalizedProfileText {
    const fn all(
        zh_cn: &'static str,
        zh_tw: &'static str,
        en: &'static str,
        ja_jp: &'static str,
        ko_kr: &'static str,
        pt_br: &'static str,
        es: &'static str,
    ) -> Self {
        Self(LocalizedText::all(
            zh_cn, zh_tw, en, ja_jp, ko_kr, pt_br, es,
        ))
    }

    const fn zh_en(zh_cn: &'static str, en: &'static str) -> Self {
        Self(LocalizedText::zh_en(zh_cn, en))
    }

    const fn from_text(text: LocalizedText) -> Self {
        Self(text)
    }

    fn value(self, language: DesktopLanguage) -> &'static str {
        self.0.resolve(language)
    }
}

#[derive(Debug, Clone, Copy)]
struct DefaultProfileSeed {
    key: &'static str,
    id: &'static str,
    required_capability: Option<ProfileChannelCapability>,
    name: LocalizedProfileText,
    summary: LocalizedProfileText,
    dynamic_template: bool,
}

#[derive(Debug, Clone, Copy)]
struct ProfileOverlay {
    target_profile_keys: &'static [&'static str],
    required_capability: ProfileChannelCapability,
    content: LocalizedProfileText,
}

#[derive(Debug, thiserror::Error)]
pub enum ProfileCommandError {
    #[error("profile.readonly-built-in")]
    ReadonlyBuiltIn,
    #[error("profile.built-in-scope-unsupported")]
    BuiltInScopeUnsupported,
    #[error("profile.delete-confirmation-required")]
    DeleteConfirmationRequired {
        template_count: usize,
        task_count: usize,
        run_count: usize,
    },
    #[error("profile.dynamic-template-invalid")]
    InvalidDynamicTemplate { reason: String },
    #[error("profile.import.folder-not-found")]
    ImportFolderNotFound,
    #[error("profile.import.folder-not-directory")]
    ImportFolderNotDirectory,
    #[error("profile.import.folder-read-failed")]
    ImportFolderReadFailed,
    #[error("profile.import.no-markdown-files")]
    ImportNoMarkdownFiles,
    #[error("profile.import.file-not-found")]
    ImportFileNotFound,
    #[error("profile.import.file-not-markdown")]
    ImportFileNotMarkdown,
    #[error("profile.import.no-files")]
    ImportNoFiles,
}

impl ProfileCommandError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ReadonlyBuiltIn => "profile.readonly-built-in",
            Self::BuiltInScopeUnsupported => "profile.built-in-scope-unsupported",
            Self::DeleteConfirmationRequired { .. } => "profile.delete-confirmation-required",
            Self::InvalidDynamicTemplate { .. } => "profile.dynamic-template-invalid",
            Self::ImportFolderNotFound => "profile.import.folder-not-found",
            Self::ImportFolderNotDirectory => "profile.import.folder-not-directory",
            Self::ImportFolderReadFailed => "profile.import.folder-read-failed",
            Self::ImportNoMarkdownFiles => "profile.import.no-markdown-files",
            Self::ImportFileNotFound => "profile.import.file-not-found",
            Self::ImportFileNotMarkdown => "profile.import.file-not-markdown",
            Self::ImportNoFiles => "profile.import.no-files",
        }
    }

    pub fn params(&self) -> serde_json::Value {
        match self {
            Self::ReadonlyBuiltIn
            | Self::BuiltInScopeUnsupported
            | Self::ImportFolderNotFound
            | Self::ImportFolderNotDirectory
            | Self::ImportFolderReadFailed
            | Self::ImportNoMarkdownFiles
            | Self::ImportFileNotFound
            | Self::ImportFileNotMarkdown
            | Self::ImportNoFiles => json!({}),
            Self::DeleteConfirmationRequired {
                template_count,
                task_count,
                run_count,
            } => json!({
                "templateCount": template_count,
                "taskCount": task_count,
                "runCount": run_count,
            }),
            Self::InvalidDynamicTemplate { reason } => json!({ "reason": reason }),
        }
    }
}

const DEFAULT_PROFILE_SEEDS: &[DefaultProfileSeed] = &[
    DefaultProfileSeed {
        key: "plan",
        required_capability: None,
        id: "pf-builtin-plan",
        name: LocalizedProfileText::all("方案", "方案", "Plan", "計画", "계획", "Plano", "Plan"),
        summary: LocalizedProfileText::all(
            "方案角色，用于需求分析和实施方案设计。",
            "方案角色，用於需求分析和實施方案設計。",
            "Planning role for analyzing requirements and designing implementation plans.",
            "要件を分析し、実装計画を設計する Plan ロールです。",
            "요구사항을 분석하고 구현 계획을 설계하는 Plan 역할입니다.",
            "Papel de Plan para analisar requisitos e desenhar planos de implementação.",
            "Rol de Plan para analizar requisitos y diseñar planes de implementación.",
        ),
        dynamic_template: true,
    },
    DefaultProfileSeed {
        key: "dev",
        required_capability: None,
        id: "pf-builtin-dev",
        name: LocalizedProfileText::all(
            "开发",
            "開發",
            "Development",
            "開発",
            "개발",
            "Desenvolvimento",
            "Desarrollo",
        ),
        summary: LocalizedProfileText::all(
            "开发角色，用于实现需求并维护代码质量。",
            "開發角色，用於實現需求並維護程式品質。",
            "Development role for implementing requirements and maintaining code quality.",
            "要件を実装し、コード品質を維持する Development ロールです。",
            "요구사항을 구현하고 코드 품질을 유지하는 Development 역할입니다.",
            "Papel de Development para implementar requisitos e manter a qualidade do código.",
            "Rol de Development para implementar requisitos y mantener la calidad del código.",
        ),
        dynamic_template: true,
    },
    DefaultProfileSeed {
        key: "dev-test",
        required_capability: None,
        id: "pf-builtin-dev-test",
        name: LocalizedProfileText::all(
            "开发测试",
            "開發測試",
            "Development and Testing",
            "開発とテスト",
            "개발 및 테스트",
            "Desenvolvimento e testes",
            "Desarrollo y pruebas",
        ),
        summary: LocalizedProfileText::all(
            "开发测试角色，用于在同一节点完成需求实现、自动化测试与必要回归。",
            "開發測試角色，用於在同一節點完成需求實現、自動化測試與必要回歸。",
            "Development and testing role for implementing requirements and running automated verification in one node.",
            "同一ノードで要件の実装、自動テスト、必要な回帰を行う Development and Testing ロールです。",
            "같은 노드에서 요구사항 구현, 자동화 테스트, 필요한 회귀를 수행하는 Development and Testing 역할입니다.",
            "Papel de Development and Testing para implementar requisitos e executar verificação automatizada no mesmo nó.",
            "Rol de Development and Testing para implementar requisitos y ejecutar la verificación automatizada en el mismo nodo.",
        ),
        dynamic_template: true,
    },
    DefaultProfileSeed {
        key: "review",
        required_capability: None,
        id: "pf-builtin-review",
        name: LocalizedProfileText::all(
            "审查",
            "審查",
            "Review",
            "レビュー",
            "검토",
            "Revisão",
            "Revisión",
        ),
        summary: LocalizedProfileText::all(
            "审查角色，用于检查实现质量、风险和一致性。",
            "審查角色，用於檢查實作品質、風險和一致性。",
            "Review role for checking implementation quality, risks, and consistency.",
            "実装品質、リスク、一貫性を確認する Review ロールです。",
            "구현 품질, 위험, 일관성을 확인하는 Review 역할입니다.",
            "Papel de Review para verificar a qualidade, os riscos e a consistência da implementação.",
            "Rol de Review para comprobar la calidad, los riesgos y la consistencia de la implementación.",
        ),
        dynamic_template: false,
    },
    DefaultProfileSeed {
        key: "test",
        required_capability: None,
        id: "pf-builtin-test",
        name: LocalizedProfileText::all(
            "测试",
            "測試",
            "Testing",
            "テスト",
            "테스트",
            "Testes",
            "Pruebas",
        ),
        summary: LocalizedProfileText::all(
            "测试角色，用于执行验证并反馈质量结果。",
            "測試角色，用於執行驗證並回報品質結果。",
            "Testing role for running verification and reporting quality results.",
            "検証を実行し、品質結果を返す Testing ロールです。",
            "검증을 실행하고 품질 결과를 보고하는 Testing 역할입니다.",
            "Papel de Testing para executar a verificação e reportar os resultados de qualidade.",
            "Rol de Testing para ejecutar la verificación e informar los resultados de calidad.",
        ),
        dynamic_template: false,
    },
    DefaultProfileSeed {
        key: "accept",
        required_capability: None,
        id: "pf-builtin-accept",
        name: LocalizedProfileText::all(
            "验收",
            "驗收",
            "Acceptance",
            "受け入れ",
            "인수",
            "Aceite",
            "Aceptación",
        ),
        summary: LocalizedProfileText::all(
            "验收角色，用于对照需求判断交付是否满足目标。",
            "驗收角色，用於對照需求判斷交付是否滿足目標。",
            "Acceptance role for determining whether the delivery meets the requirements.",
            "要件と照合して、成果物が目標を満たすか判断する Acceptance ロールです。",
            "요구사항과 대조해 전달물이 목표를 충족하는지 판단하는 Acceptance 역할입니다.",
            "Papel de Acceptance para decidir se a entrega atende aos requisitos.",
            "Rol de Acceptance para decidir si la entrega cumple los requisitos.",
        ),
        dynamic_template: false,
    },
    DefaultProfileSeed {
        key: "cicd",
        required_capability: Some(ProfileChannelCapability::Cicd),
        id: "pf-builtin-cicd",
        name: LocalizedProfileText::zh_en("CI/CD", "CI/CD"),
        summary: LocalizedProfileText::zh_en(
            "CI/CD 角色，使用 WeTest 完成构建，并与用户交互确认按构建或包名部署。",
            "CI/CD role for WeTest builds and interactive deployment from a build or by package name.",
        ),
        dynamic_template: false,
    },
    DefaultProfileSeed {
        key: "weapm",
        required_capability: Some(ProfileChannelCapability::Weapm),
        id: "pf-builtin-weapm",
        name: LocalizedProfileText::zh_en("WeAPM", "WeAPM"),
        summary: LocalizedProfileText::zh_en(
            "WeAPM 角色，使用 weapm CLI 查询调用链 Trace 与日志 Log，定位慢调用、错误与超时。",
            "WeAPM role for querying traces and logs with the weapm CLI to locate slow calls, errors, and timeouts.",
        ),
        dynamic_template: false,
    },
    DefaultProfileSeed {
        key: "cleanup",
        required_capability: None,
        id: "pf-builtin-cleanup",
        name: LocalizedProfileText::all(
            "清理",
            "清理",
            "Cleanup",
            "クリーンアップ",
            "정리",
            "Limpeza",
            "Limpieza",
        ),
        summary: LocalizedProfileText::all(
            "清理角色，用于验收成功后的资源释放、收尾和环境清理。",
            "清理角色，用於驗收成功後的資源釋放、收尾和環境清理。",
            "Cleanup role for releasing resources, finalizing handoff notes, and cleaning up the environment after acceptance.",
            "Acceptance 成功後のリソース解放、引き継ぎ、環境のクリーンアップを行う Cleanup ロールです。",
            "Acceptance 성공 후 리소스 해제, 인수인계, 환경 정리를 수행하는 Cleanup 역할입니다.",
            "Papel de Cleanup para liberar recursos, finalizar as notas de handoff e limpar o ambiente após o Acceptance.",
            "Rol de Cleanup para liberar recursos, cerrar las notas de handoff y limpiar el entorno tras el Acceptance.",
        ),
        dynamic_template: false,
    },
    DefaultProfileSeed {
        key: "interview",
        required_capability: None,
        id: "pf-builtin-interview",
        name: LocalizedProfileText::all(
            "访谈",
            "訪談",
            "Interview",
            "インタビュー",
            "인터뷰",
            "Entrevista",
            "Entrevista",
        ),
        summary: LocalizedProfileText::all(
            "访谈角色，用于需求澄清，通过深度访谈把模糊需求转化为清晰规格。",
            "訪談角色，用於需求釐清，透過深度訪談把模糊需求轉化為清晰規格。",
            "Interview role for clarifying requirements and turning ambiguity into clear specifications through deep interviews.",
            "要件を明確にし、深いインタビューで曖昧な要件を明確な仕様へ変える Interview ロールです。",
            "요구사항을 명확히 하고, 심층 인터뷰로 모호한 요구를 명확한 스펙으로 바꾸는 Interview 역할입니다.",
            "Papel de Interview para esclarecer requisitos e transformar ambiguidades em especificações claras.",
            "Rol de Interview para aclarar requisitos y convertir la ambigüedad en especificaciones claras.",
        ),
        dynamic_template: false,
    },
    DefaultProfileSeed {
        key: "grill",
        required_capability: None,
        id: "pf-builtin-grill",
        name: LocalizedProfileText::all(
            "拷问",
            "詰問",
            "Grill",
            "追及",
            "심층 질의",
            "Questionamento",
            "Interrogatorio",
        ),
        summary: LocalizedProfileText::all(
            "拷问角色，围绕计划或决策进行毫不留情的深度访谈，直到达成共同理解。",
            "詰問角色，圍繞計畫或決策進行毫不留情的深度訪談，直到達成共同理解。",
            "Grill role for rigorously challenging plans or decisions through deep interviews until shared understanding is reached.",
            "計画や意思決定を深いインタビューで厳しく問い、共通理解に至るまで詰める Grill ロールです。",
            "계획이나 의사결정을 심층 인터뷰로 엄격히 따져 공통 이해에 도달하는 Grill 역할입니다.",
            "Papel de Grill para questionar planos ou decisões em entrevistas profundas até haver entendimento comum.",
            "Rol de Grill para cuestionar planes o decisiones en entrevistas profundas hasta alcanzar un entendimiento común.",
        ),
        dynamic_template: false,
    },
    DefaultProfileSeed {
        key: "workflow-forge",
        required_capability: None,
        id: "pf-builtin-workflow-forge",
        name: LocalizedProfileText::all(
            "生成", "產生", "Generate", "生成", "생성", "Gerar", "Generar",
        ),
        summary: LocalizedProfileText::all(
            "工作流生成角色：把会话记录或 skill 组合变成带产物契约的工作流草稿，先给完整草稿，再按反馈修订。",
            "工作流產生角色：把會話記錄或 skill 組合變成帶產物契約的工作流草稿，先給完整草稿，再依回饋修訂。",
            "Workflow generation role: turns conversation records or skill sets into a workflow draft with artifact contracts — a complete draft first, then revised on feedback.",
            "会話記録やスキルの組み合わせを、産物契約付きワークフローの下書きに変えるロールです。まず完全な下書きを出し、フィードバックで修正します。",
            "대화 기록이나 스킬 조합을 산출물 계약이 있는 워크플로 초안으로 만드는 역할입니다. 먼저 완전한 초안을 제시하고 피드백으로 수정합니다.",
            "Papel de geração de workflows: transforma registros de conversa ou conjuntos de skills em um rascunho de workflow com contratos de artefato — primeiro o rascunho completo, depois revisões com o feedback.",
            "Rol de generación de workflows: convierte registros de conversación o conjuntos de skills en un borrador de workflow con contratos de artefacto; primero el borrador completo y luego se revisa con el feedback.",
        ),
        dynamic_template: false,
    },
];

const PROFILE_OVERLAYS: &[ProfileOverlay] = &[
    ProfileOverlay {
        target_profile_keys: &["interview", "grill"],
        required_capability: ProfileChannelCapability::RequirementIdentity,
        content: LocalizedProfileText::from_text(PROFILE_OVERLAY_REQUIREMENT_IDENTITY),
    },
    ProfileOverlay {
        target_profile_keys: &["dev-test"],
        required_capability: ProfileChannelCapability::DevTestAutoCommit,
        content: LocalizedProfileText::from_text(PROFILE_OVERLAY_DEV_TEST_AUTO_COMMIT),
    },
];

fn default_profile_seeds_for_channel(
    channel: &str,
) -> impl Iterator<Item = &'static DefaultProfileSeed> + '_ {
    DEFAULT_PROFILE_SEEDS.iter().filter(move |seed| {
        seed.required_capability
            .is_none_or(|capability| profile_channel_capability_enabled(channel, capability))
    })
}

fn available_default_profile_seeds() -> impl Iterator<Item = &'static DefaultProfileSeed> {
    default_profile_seeds_for_channel(RELEASE_CHANNEL)
}

pub(crate) fn ensure_default_user_profiles(_paths: &GoldBandPaths) -> Result<DefaultProfileIds> {
    let by_key = available_default_profile_seeds()
        .map(|seed| (seed.key.to_string(), seed.id.to_string()))
        .collect();
    Ok(DefaultProfileIds { by_key })
}

pub(crate) fn list_profiles(
    paths: &GoldBandPaths,
    language: DesktopLanguage,
) -> Result<ProfileList> {
    let mut profiles = Vec::new();
    profiles.extend(read_profile_files(
        committed_profile_files(paths)?,
        ProfileScope::User,
    ));
    profiles.extend(built_in_profiles(language));
    profiles.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| scope_rank(left.scope).cmp(&scope_rank(right.scope)))
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(ProfileList { profiles })
}

pub(super) fn profile_inventory(
    paths: &GoldBandPaths,
    language: DesktopLanguage,
) -> Result<Vec<ProfileInventoryEntry>> {
    let files = committed_profile_files(paths)?;
    let mut entries = Vec::new();
    for path in files {
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let Some(fields) = crate::frontmatter::read_role_header(file).with_context(|| {
            format!(
                "multica.workflow.local-role-identity-undetermined: {}",
                path.file_name().unwrap_or_default()
            )
        })?
        else {
            continue;
        };
        let Ok(id) = stored_profile_id(&fields, &path) else {
            continue;
        };
        entries.push(ProfileInventoryEntry {
            id,
            name: stored_profile_name(&fields),
            summary: fields
                .get("summary")
                .map(|s| s.trim().to_owned())
                .unwrap_or_default(),
            is_built_in: false,
            updated_at: fields
                .get("updatedAt")
                .map(|s| s.trim().to_owned())
                .unwrap_or_else(local_timestamp),
        });
    }
    entries.extend(
        available_default_profile_seeds().map(|seed| ProfileInventoryEntry {
            id: seed.id.into(),
            name: seed.name.value(language).into(),
            summary: seed.summary.value(language).into(),
            is_built_in: true,
            updated_at: BUILT_IN_PROFILE_TIMESTAMP.into(),
        }),
    );
    entries.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then(b.is_built_in.cmp(&a.is_built_in))
            .then(a.id.cmp(&b.id))
    });
    Ok(entries)
}

pub(crate) fn show_profile(
    paths: &GoldBandPaths,
    id: &str,
    language: DesktopLanguage,
) -> Result<ProfileEntry> {
    lookup_profile(id, language, || committed_profile_files(paths))?
        .ok_or_else(|| anyhow!("profile `{id}` not found"))
}

pub(crate) fn create_profile(paths: &GoldBandPaths, input: ProfileInput) -> Result<ProfileEntry> {
    crate::storage::configuration::with_configuration(&paths.user_gold_band_dir(), || {
        let entry = prepare_profile_entry(paths, input, false)?;
        write_profile(paths, &entry)?;
        show_profile(paths, &entry.id, DesktopLanguage::ZhCn)
    })
}

/// Allocate the exact identity and canonical fields without publishing the profile.
pub(super) fn prepare_profile_entry(
    paths: &GoldBandPaths,
    input: ProfileInput,
    forged: bool,
) -> Result<ProfileEntry> {
    let mut entry = new_profile_entry(next_profile_id(paths)?, input, forged)?;
    entry.path = profile_path(paths, entry.scope, &entry.name, &entry.id)?.to_string();
    Ok(entry)
}

fn new_profile_entry(id: String, input: ProfileInput, forged: bool) -> Result<ProfileEntry> {
    ensure_profile_input(&input)?;
    let now = local_timestamp();
    Ok(ProfileEntry {
        id,
        name: input.name.trim().to_string(),
        summary: input.summary.trim().to_string(),
        summary_source: input.summary.trim().to_string(),
        content: input.content,
        dynamic_template: input.dynamic_template,
        scope: ProfileScope::User,
        is_built_in: false,
        forged,
        created_at: now.clone(),
        updated_at: now,
        path: String::new(),
    })
}

pub(crate) fn import_profiles_from_folder(
    paths: &GoldBandPaths,
    input: ImportProfilesInput,
) -> Result<ImportProfilesResult> {
    let folder = Utf8PathBuf::from(input.folder_path.as_str());
    if !folder.exists() {
        return Err(ProfileCommandError::ImportFolderNotFound.into());
    }
    if !folder.is_dir() {
        return Err(ProfileCommandError::ImportFolderNotDirectory.into());
    }

    let (files, truncated) = collect_md_files(&folder, IMPORT_PROFILE_FILE_CAP)?;
    if files.is_empty() {
        return Err(ProfileCommandError::ImportNoMarkdownFiles.into());
    }

    let existing = list_profiles(paths, DesktopLanguage::ZhCn)?;
    let mut used_names = existing
        .profiles
        .iter()
        .map(|profile| profile.name.clone())
        .collect::<BTreeSet<String>>();

    let mut imported = Vec::new();
    let mut failed = Vec::new();
    for path in &files {
        match import_one_profile(paths, path, input.dynamic_template, &mut used_names) {
            Ok(record) => imported.push(record),
            Err(record) => failed.push(record),
        }
    }

    Ok(ImportProfilesResult {
        total_scanned: files.len(),
        imported,
        failed,
        truncated,
    })
}

pub(crate) fn import_profiles_from_files(
    paths: &GoldBandPaths,
    input: ImportProfileFilesInput,
) -> Result<ImportProfilesResult> {
    if input.file_paths.is_empty() {
        return Err(ProfileCommandError::ImportNoFiles.into());
    }

    let mut files = Vec::with_capacity(input.file_paths.len());
    for raw in &input.file_paths {
        let path = Utf8PathBuf::from(raw.as_str());
        if !path.exists() {
            return Err(ProfileCommandError::ImportFileNotFound.into());
        }
        if !path.is_file() {
            return Err(ProfileCommandError::ImportFileNotMarkdown.into());
        }
        if !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            return Err(ProfileCommandError::ImportFileNotMarkdown.into());
        }
        files.push(path);
    }

    let existing = list_profiles(paths, DesktopLanguage::ZhCn)?;
    let mut used_names = existing
        .profiles
        .iter()
        .map(|profile| profile.name.clone())
        .collect::<BTreeSet<String>>();

    let mut imported = Vec::new();
    let mut failed = Vec::new();
    for path in &files {
        match import_one_profile(paths, path, input.dynamic_template, &mut used_names) {
            Ok(record) => imported.push(record),
            Err(record) => failed.push(record),
        }
    }

    Ok(ImportProfilesResult {
        total_scanned: files.len(),
        imported,
        failed,
        truncated: false,
    })
}

fn import_one_profile(
    paths: &GoldBandPaths,
    path: &Utf8Path,
    dynamic_template: bool,
    used_names: &mut BTreeSet<String>,
) -> Result<ImportedProfileRecord, ImportedProfileRecord> {
    let source = path.to_string();
    let file_stem = path
        .file_stem()
        .map(|stem| stem.to_string())
        .unwrap_or_default();

    let content = match fs::read_to_string(path.as_std_path()) {
        Ok(content) => content,
        Err(_) => {
            return Err(failed_record(
                &source,
                &file_stem,
                ImportProfileErrorCode::ReadFailed,
            ));
        }
    };
    if content.trim().is_empty() {
        return Err(failed_record(
            &source,
            &file_stem,
            ImportProfileErrorCode::EmptyFile,
        ));
    }

    let document = match parse_optional_frontmatter_document(&content) {
        Ok(document) => document,
        Err(_) => {
            return Err(failed_record(
                &source,
                &file_stem,
                ImportProfileErrorCode::InvalidFrontmatter,
            ));
        }
    };

    let mut fallbacks = Vec::new();
    if !content_has_frontmatter(&content) {
        fallbacks.push(ProfileFieldFallback::FrontmatterMissing);
    }

    let name = match first_non_empty(&document.fields, &["name", "title"]) {
        Some(name) => name,
        None => {
            fallbacks.push(ProfileFieldFallback::Name);
            if file_stem.trim().is_empty() {
                return Err(failed_record(
                    &source,
                    &file_stem,
                    ImportProfileErrorCode::MissingName,
                ));
            }
            file_stem.clone()
        }
    };

    let summary = match first_non_empty(&document.fields, &["summary", "description"]) {
        Some(summary) => summary,
        None => {
            fallbacks.push(ProfileFieldFallback::Summary);
            let from_body = summary_from_body(&document.body);
            if from_body.trim().is_empty() {
                name.clone()
            } else {
                from_body
            }
        }
    };

    let body = document.body;
    let mut final_dynamic = dynamic_template;
    if dynamic_template && !dynamic_template_body_renders(&body) {
        fallbacks.push(ProfileFieldFallback::DynamicTemplateDowngraded);
        final_dynamic = false;
    }

    let final_name = resolve_unique_name(&name, used_names);

    let entry = match create_profile(
        paths,
        ProfileInput {
            name: final_name.clone(),
            summary: summary.clone(),
            content: body.clone(),
            dynamic_template: final_dynamic,
        },
    ) {
        Ok(entry) => entry,
        Err(_) => {
            return Err(failed_record(
                &source,
                &file_stem,
                ImportProfileErrorCode::CreateFailed,
            ));
        }
    };
    used_names.insert(final_name.clone());

    let status = if fallbacks.is_empty() {
        ImportRecordStatus::Imported
    } else {
        ImportRecordStatus::ImportedWithFallbacks
    };
    Ok(ImportedProfileRecord {
        source_path: source,
        status,
        name: final_name,
        fallbacks,
        imported_id: Some(entry.id),
        error: None,
    })
}

fn collect_md_files(dir: &Utf8Path, cap: usize) -> Result<(Vec<Utf8PathBuf>, bool)> {
    let mut files = Vec::new();
    let entries = WalkDir::new(dir)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter();
    for entry in entries {
        let entry = entry.map_err(|_| ProfileCommandError::ImportFolderReadFailed)?;
        if !entry.file_type().is_file()
            || !entry
                .path()
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        if files.len() == cap {
            return Ok((files, true));
        }
        let path = Utf8PathBuf::from_path_buf(entry.into_path())
            .map_err(|_| ProfileCommandError::ImportFolderReadFailed)?;
        files.push(path);
    }
    Ok((files, false))
}

fn content_has_frontmatter(content: &str) -> bool {
    let stripped = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    stripped.starts_with("---\n") || stripped.starts_with("---\r\n")
}

fn resolve_unique_name(desired: &str, used: &BTreeSet<String>) -> String {
    let base = desired.trim().to_string();
    if !used.contains(&base) {
        return base;
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("{base}-{index}");
        if !used.contains(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

fn first_non_empty(fields: &BTreeMap<String, String>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = fields.get(*key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// dynamic template 正文在全部校验上下文是否可渲染（文件夹导入与 multica 安装共用的降级判定）。
fn dynamic_template_body_renders(content: &str) -> bool {
    profile_template_validation_contexts()
        .iter()
        .all(|context| render(content, context).is_ok())
}

// ===== multica 角色共享交换（daemon 通道 B 工单；格式转换唯一真源，见《云端工作流与任务交付》附"multica 角色共享的交换格式与转换真源"）=====

/// multica 角色共享的交换文档载荷（wire 字段名即字段名：`name` 恒为 slug、`is_builtin` 保持 snake）。
///
/// multica 只存不改 `content`（完整 `pf-*.md`：frontmatter + 正文）。本地角色的 display name
/// 没有 wire 顶层字段可走（wire `name` 恒为 slug），经 content frontmatter 的 `title` 键往返；
/// `dynamicTemplate` 是本地 bool，同样走 frontmatter——wire 顶层同名可选字段是其他 runtime 的
/// 字符串模板形态，码灵不产出不消费（单一事实源在 content）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MulticaRoleExchange {
    /// slug（multica 商店唯一编号）= 本地 profile.id（canonical 身份；`pf-{base36}` 形态
    /// 天然满足 multica slug 正则 `^[a-z0-9][a-z0-9._-]{0,63}$`）。
    pub name: String,
    /// 一句话描述 = 本地 summary。multica 发布校验必填；解析侧仍宽容缺省（第三方/旧 bundle）。
    #[serde(default)]
    pub description: String,
    /// 完整 md 文档（frontmatter + 正文）。
    pub content: String,
    /// 内置标记（仅目录徽标展示；push-install 侧构成「拷贝不覆盖」语义的一部分）。
    #[serde(default)]
    pub is_builtin: bool,
}

/// 本地角色 → multica 交换文档（export 工单回传 body 的 payload）。
///
/// frontmatter 重写为 multica 发布校验形态：`name` = slug（multica 硬校验规则 2：必须等于
/// item slug）、`description` = summary（规则 3 必填）；`title` 携带 display name 供下载侧
/// 还原；id/createdAt/updatedAt/dynamicTemplate 原样保留（multica 不理解内容，附加键合法）。
pub fn profile_to_multica_exchange(profile: &ProfileEntry) -> MulticaRoleExchange {
    let slug = profile.id.clone();
    // Serialize typed fields so YAML-looking strings (e.g. `null` and `0x10`)
    // keep their identity on every hop, while dynamicTemplate remains a boolean.
    let fields = json!({
        "name": slug, "description": profile.summary, "title": profile.name,
        "id": profile.id, "createdAt": profile.created_at, "updatedAt": profile.updated_at,
        "dynamicTemplate": profile.dynamic_template,
    });
    let header = serde_yaml::to_string(&fields).expect("string fields are YAML serializable");
    let content = format!("---\n{header}---\n{}", profile.content);
    MulticaRoleExchange {
        name: slug,
        description: profile.summary.clone(),
        content,
        is_builtin: profile.is_built_in,
    }
}

/// multica 交换文档 → 本地 [`ProfileInput`]（push-install 落库前的转换）。
///
/// display name 还原顺序：content frontmatter `title`（码灵上传物专有）→ frontmatter `name`
/// （第三方可能放展示名）→ wire slug 兜底；summary：wire description（multica 发布必填）→
/// frontmatter summary/description → display name 兜底。与既有用户角色重名时改名拷贝
/// （`-{n}` 后缀，与文件夹导入同一策略），绝不覆盖既有角色；`pf-builtin-*` / `is_builtin`
/// 推送同样落为**新**用户角色（内置角色只读，ADR-0008 D6 拷贝语义天然成立）。dynamicTemplate
/// 为 true 但正文渲染校验不过时降级为 false（与导入同策略）。
/// multica push-install 的落库形态（#6 安装回报：区分全新/拷贝/复用，multica 反馈 P3——
/// 服务端无法从 id/名称兜底判断「装了副本」还是「全新安装」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MulticaInstallOutcome {
    /// 全新落库：无重名/无同 key 既有用户资产，市场身份直达。
    Created,
    /// 重名改名拷贝（`-{n}` 后缀副本；ADR-0008 D6 用户数据不覆盖）。
    RenamedCopy,
    /// 同 key 既有用户资产原样复用（不新落库，返回既有条目）。
    ReusedExisting,
}

impl MulticaInstallOutcome {
    /// 上报 wire 字面量（daemon → server 安装回报的 `outcome` 字段；服务端消费按需求文档跟进）。
    pub fn as_wire_str(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::RenamedCopy => "renamed-copy",
            Self::ReusedExisting => "reused-existing",
        }
    }
}

pub fn multica_exchange_to_profile_input(
    exchange: &MulticaRoleExchange,
    used_names: &BTreeSet<String>,
) -> Result<(ProfileInput, MulticaInstallOutcome)> {
    // multica 硬校验规则 1 要求 content 必带 frontmatter 块——用严格解析，未闭合/缺失即失败
    // （工单按 failed 上报，不把半成品正文当角色正文落库）。
    let document = parse_frontmatter_document(&exchange.content)
        .context("multica role exchange content is not a valid frontmatter document")?;
    // Standalone third-party role documents may contain a framing blank line.
    let body = document
        .body
        .strip_prefix("\r\n")
        .or_else(|| document.body.strip_prefix('\n'))
        .unwrap_or(&document.body);
    Ok(role_input_from_document(
        exchange,
        &document.fields,
        body,
        used_names,
    ))
}

pub(super) fn is_builtin_role_id(id: &str) -> bool {
    id.starts_with("pf-builtin-")
}

/// Bundled roles (unlike standalone copies) are addressed by an externally supplied ID.
pub(super) fn bundle_role_input(exchange: &MulticaRoleExchange) -> Result<ProfileInput> {
    let id = &exchange.name;
    anyhow::ensure!(
        crate::storage::configuration::is_bundle_slug(id),
        "multica.workflow.invalid-role-id"
    );
    anyhow::ensure!(
        exchange.is_builtin == is_builtin_role_id(id)
            && (!exchange.is_builtin || DEFAULT_PROFILE_SEEDS.iter().any(|s| s.id == id)),
        "multica.workflow.role-scope-mismatch: {id}"
    );
    let document = parse_frontmatter_document(&exchange.content)
        .map_err(|_| anyhow!("multica.workflow.invalid-role-document: {id}"))?;
    anyhow::ensure!(
        document.fields.get("name") == Some(id)
            && (!document.field_sources.contains_key("id")
                || document.fields.get("id") == Some(id))
            && document.fields.get("id").is_none_or(|value| value == id),
        "multica.workflow.role-identity-mismatch: {id}"
    );
    let (input, _) =
        role_input_from_document(exchange, &document.fields, &document.body, &BTreeSet::new());
    anyhow::ensure!(
        input.dynamic_template
            || !document
                .fields
                .get("dynamicTemplate")
                .is_some_and(|v| v.trim() == "true"),
        "multica.workflow.invalid-role-template: {id}"
    );
    Ok(input)
}

pub(super) fn bundle_role_markdown(
    id: &str,
    mut input: ProfileInput,
    used_names: &mut BTreeSet<String>,
) -> Result<String> {
    input.name = resolve_unique_name(&input.name, used_names);
    used_names.insert(input.name.clone());
    let entry = new_profile_entry(id.to_owned(), input, false)?;
    // Imported IDs are not necessarily pf-* (e.g. a quoted YAML numeric slug).
    // Let the YAML serializer preserve all canonical fields as strings.
    let fields: BTreeMap<_, _> = profile_frontmatter_updates(&entry)
        .into_iter()
        .map(|u| (u.key, u.value))
        .collect();
    Ok(format!(
        "---\n{}---\n{}",
        serde_yaml::to_string(&fields)?,
        entry.content
    ))
}

/// Read bounded metadata in one directory pass. Only requested bodies reach the caller,
/// on the same confined, non-link handle used to establish their canonical identity.
pub(super) fn visit_bundle_roles(
    paths: &GoldBandPaths,
    required: &BTreeSet<&str>,
    language: DesktopLanguage,
    visit: impl FnMut(ProfileEntry) -> Result<()>,
) -> Result<BTreeSet<String>> {
    let mut visit = visit;
    Ok(scan_bundle_roles(
        &paths.user_gold_band_dir(),
        required,
        language,
        Some(&mut visit),
    )?
    .names)
}

pub(super) struct BundleRoleInventory {
    pub ids: BTreeSet<String>,
    pub names: BTreeSet<String>,
}

pub(super) fn bundle_role_inventory(
    root: &Utf8Path,
    required: &BTreeSet<&str>,
    language: DesktopLanguage,
) -> Result<BundleRoleInventory> {
    scan_bundle_roles(root, required, language, None)
}

fn scan_bundle_roles(
    root: &Utf8Path,
    required: &BTreeSet<&str>,
    language: DesktopLanguage,
    mut export: Option<&mut dyn FnMut(ProfileEntry) -> Result<()>>,
) -> Result<BundleRoleInventory> {
    use std::io::{Read, Seek};
    let mut inventory = BundleRoleInventory {
        ids: BTreeSet::new(),
        names: BTreeSet::new(),
    };
    for seed in available_default_profile_seeds() {
        inventory.names.insert(seed.name.value(language).to_owned());
        if required.contains(seed.id) {
            inventory.ids.insert(seed.id.into());
            if let Some(visit) = &mut export {
                visit(built_in_profile_by_id(seed.id, language).expect("available seed"))?;
            }
        }
    }
    let path = root.join("context/profiles");
    if required.iter().all(|id| is_builtin_role_id(id)) || !path.try_exists()? {
        return Ok(inventory);
    }
    crate::storage::configuration::check_workflow_bundle_paths(root)?;
    let owner = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
    let dir = owner.open_dir(path.strip_prefix(root)?)?;
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    } // FILE_FLAG_OPEN_REPARSE_POINT
    for entry in dir.entries()? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(filename) = name.to_str().map(Utf8Path::new) else {
            continue;
        };
        if filename.extension() != Some("md") {
            continue;
        }
        let ty = entry.file_type()?;
        anyhow::ensure!(!ty.is_symlink(), "multica.workflow.profile-link");
        if !ty.is_file() {
            continue;
        }
        let mut file = dir.open_with(filename, &options)?;
        let meta = file.metadata()?;
        #[cfg(windows)]
        {
            use cap_std::fs::MetadataExt;
            anyhow::ensure!(
                meta.file_attributes() & 0x400 == 0,
                "multica.workflow.profile-link"
            );
        }
        anyhow::ensure!(meta.is_file(), "multica.workflow.invalid-storage-target");
        let Some(fields) = crate::frontmatter::read_role_header(&mut file).with_context(|| {
            format!("multica.workflow.local-role-identity-undetermined: {filename}")
        })?
        else {
            continue;
        };
        let Ok(id) = stored_profile_id(&fields, filename) else {
            continue;
        };
        inventory.names.insert(stored_profile_name(&fields));
        if !required.contains(id.as_str()) || is_builtin_role_id(&id) {
            continue;
        }
        anyhow::ensure!(
            inventory.ids.insert(id.clone()),
            "multica.workflow.ambiguous-role: {id}"
        );
        let Some(visit) = &mut export else {
            continue;
        };
        let limit = super::MulticaWorkflowExchange::MAX_WIRE_BYTES as u64;
        anyhow::ensure!(meta.len() <= limit, "multica.workflow.profile-read-limit");
        file.rewind()?;
        let mut text = String::new();
        file.take(limit + 1).read_to_string(&mut text)?;
        anyhow::ensure!(
            text.len() as u64 <= limit,
            "multica.workflow.profile-read-limit"
        );
        let local_path = path.join(filename);
        let parsed = parse_profile_text(&local_path, &text)
            .with_context(|| format!("multica.workflow.unreadable-role: {id}"))?;
        anyhow::ensure!(
            parsed.id == id,
            "multica.workflow.local-role-identity-undetermined: {filename}"
        );
        visit(local_profile_entry(parsed, ProfileScope::User, &local_path))?;
    }
    Ok(inventory)
}

fn role_input_from_document(
    exchange: &MulticaRoleExchange,
    fields: &BTreeMap<String, String>,
    body: &str,
    used_names: &BTreeSet<String>,
) -> (ProfileInput, MulticaInstallOutcome) {
    let display_name =
        first_non_empty(fields, &["title", "name"]).unwrap_or_else(|| exchange.name.clone());
    let summary = if !exchange.description.trim().is_empty() {
        exchange.description.trim().to_string()
    } else {
        first_non_empty(fields, &["summary", "description"]).unwrap_or_else(|| display_name.clone())
    };
    let dynamic_template = fields
        .get("dynamicTemplate")
        .is_some_and(|value| value.trim() == "true")
        && dynamic_template_body_renders(body);
    // 重名判定与改名同点发生（单一真源）：resolve 后名字偏离期望展示名 → 改名拷贝。
    let resolved_name = resolve_unique_name(&display_name, used_names);
    let outcome = if resolved_name == display_name {
        MulticaInstallOutcome::Created
    } else {
        MulticaInstallOutcome::RenamedCopy
    };
    (
        ProfileInput {
            name: resolved_name,
            summary,
            content: body.to_string(),
            dynamic_template,
        },
        outcome,
    )
}

fn summary_from_body(body: &str) -> String {
    for block in body.split("\n\n") {
        let cleaned = clean_summary_block(block);
        if !cleaned.is_empty() {
            return truncate_text(&cleaned, 80);
        }
    }
    for line in body.lines() {
        let cleaned = clean_summary_line(line);
        if !cleaned.is_empty() {
            return truncate_text(&cleaned, 80);
        }
    }
    String::new()
}

fn clean_summary_block(block: &str) -> String {
    block
        .lines()
        .map(clean_summary_line)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

fn clean_summary_line(line: &str) -> String {
    line.trim_start_matches('#')
        .trim_start_matches('>')
        .trim()
        .to_string()
}

fn truncate_text(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    let truncated: String = value.chars().take(limit).collect();
    format!("{truncated}…")
}

fn failed_record(source: &str, name: &str, code: ImportProfileErrorCode) -> ImportedProfileRecord {
    ImportedProfileRecord {
        source_path: source.to_string(),
        status: ImportRecordStatus::Failed,
        name: name.to_string(),
        fallbacks: Vec::new(),
        imported_id: None,
        error: Some(ImportProfileError { code }),
    }
}

pub(crate) fn update_profile(
    paths: &GoldBandPaths,
    id: &str,
    input: ProfileInput,
) -> Result<ProfileEntry> {
    crate::storage::configuration::with_configuration(&paths.user_gold_band_dir(), || {
        let existing = show_profile(paths, id, DesktopLanguage::ZhCn)?;
        update_resolved_profile(paths, &existing, input)
    })
}

/// Caller has resolved the canonical role under the configuration writer lock.
pub(super) fn update_resolved_profile(
    paths: &GoldBandPaths,
    existing: &ProfileEntry,
    input: ProfileInput,
) -> Result<ProfileEntry> {
    ensure_profile_input(&input)?;
    if existing.is_built_in {
        return Err(ProfileCommandError::ReadonlyBuiltIn.into());
    }
    let mut entry = ProfileEntry {
        id: existing.id.clone(),
        name: input.name.trim().to_string(),
        summary: input.summary.trim().to_string(),
        summary_source: if input.summary.trim() == existing.summary {
            existing.summary_source.clone()
        } else {
            input.summary.trim().to_string()
        },
        content: input.content,
        dynamic_template: input.dynamic_template,
        scope: ProfileScope::User,
        is_built_in: false,
        forged: existing.forged,
        created_at: existing.created_at.clone(),
        updated_at: local_timestamp(),
        path: String::new(),
    };
    let old_path = Utf8Path::new(&existing.path);
    let dir = paths.user_context_profiles_dir();
    anyhow::ensure!(
        old_path.parent() == Some(&dir),
        "profile path outside user profile directory"
    );
    let metadata = fs::symlink_metadata(old_path)?;
    anyhow::ensure!(
        metadata.is_file() && !metadata.is_symlink(),
        "profile target is not a regular file"
    );
    let old_content = fs::read_to_string(old_path)?;
    let markdown = update_frontmatter_document(
        &old_content,
        &profile_frontmatter_updates(&entry),
        &entry.content,
    )?;
    // Only move display-name-backed files on an actual rename. Imported roles have
    // an ID-based locator; their title is not a filename and can be arbitrarily long.
    let path = if existing.name != entry.name
        && old_path == profile_path(paths, entry.scope, &existing.name, &entry.id)?
    {
        profile_path(paths, entry.scope, &entry.name, &entry.id)?
    } else {
        old_path.to_owned()
    };
    anyhow::ensure!(
        path.parent() == Some(&dir),
        "profile path outside user profile directory"
    );
    let moved = old_path != path;
    if moved {
        if fs::symlink_metadata(&path).is_ok() {
            // Permit a case-only rename of this same path on Windows, never replace another entry.
            anyhow::ensure!(
                path.canonicalize_utf8()? == old_path.canonicalize_utf8()?
                    && !fs::symlink_metadata(&path)?.is_symlink(),
                "profile rename target exists"
            );
        }
        fs::rename(old_path, &path)?;
    }
    if let Err(error) = crate::storage::atomic_write_file(path.as_std_path(), |file| {
        std::io::Write::write_all(file, markdown.as_bytes())
    }) {
        if moved {
            fs::rename(&path, old_path).context("restore original profile path")?;
        }
        return Err(error.into());
    }
    entry.path = path.into_string();
    Ok(entry)
}

pub(crate) fn delete_profile(paths: &GoldBandPaths, id: &str) -> Result<()> {
    crate::storage::configuration::with_configuration(&paths.user_gold_band_dir(), || {
        delete_profile_locked(paths, id)
    })
}

fn delete_profile_locked(paths: &GoldBandPaths, id: &str) -> Result<()> {
    let existing = show_profile(paths, id, DesktopLanguage::ZhCn)?;
    if existing.is_built_in {
        return Err(ProfileCommandError::ReadonlyBuiltIn.into());
    }
    let path = Utf8PathBuf::from(existing.path);
    if path.exists() {
        fs::remove_file(path.as_std_path())?;
    }
    Ok(())
}

pub(crate) fn find_profile_by_id(
    paths: &GoldBandPaths,
    id: &str,
    language: DesktopLanguage,
) -> Result<Option<ProfileEntry>> {
    lookup_profile(id, language, || profile_files(paths, ProfileScope::User))
}

fn lookup_profile(
    id: &str,
    language: DesktopLanguage,
    files: impl FnOnce() -> Result<Vec<Utf8PathBuf>>,
) -> Result<Option<ProfileEntry>> {
    if id.trim().is_empty() {
        return Ok(None);
    }
    if let Some(profile) = built_in_profile_by_id(id, language) {
        return Ok(Some(profile));
    }
    Ok(read_profile_files(files()?, ProfileScope::User).find(|profile| profile.id == id))
}

/// Resolve one authoring batch with at most one pass through the user directory.
/// Filenames are display metadata; the stored ID remains authoritative.
pub(crate) fn find_profiles_by_ids(
    paths: &GoldBandPaths,
    ids: BTreeSet<&str>,
    language: DesktopLanguage,
) -> Result<BTreeMap<String, ProfileEntry>> {
    let mut found: BTreeMap<_, _> = ids
        .iter()
        .filter_map(|id| {
            built_in_profile_by_id(id, language).map(|entry| (entry.id.clone(), entry))
        })
        .collect();
    if found.len() < ids.len() {
        for entry in read_profile_dir(paths, ProfileScope::User)? {
            if ids.contains(entry.id.as_str()) {
                found.entry(entry.id.clone()).or_insert(entry);
            }
        }
    }
    Ok(found)
}

/// A selection is reference material, not a ProfileEntry that can be executed or updated.
/// No paths, dynamic flags, bindings or ownership fields cross this boundary.
pub(super) struct ProfileMaterial {
    pub name: String,
    pub summary: String,
    pub body: String,
}

const MATERIAL_PROFILE_DIRECTORY_CAP: usize = 1_024;

pub(super) fn read_profile_materials(
    paths: &GoldBandPaths,
    scope: ProfileScope,
    ids: &BTreeSet<&str>,
    language: DesktopLanguage,
    body_char_limit: usize,
) -> Result<BTreeMap<String, ProfileMaterial>> {
    use crate::app::forge_service::ForgeMaterialUnavailable;
    use std::io::BufReader;

    let mut found = BTreeMap::new();
    if ids.is_empty() {
        return Ok(found);
    }
    if scope == ProfileScope::BuiltIn {
        for seed in available_default_profile_seeds().filter(|s| ids.contains(s.id)) {
            found.insert(
                seed.id.into(),
                ProfileMaterial {
                    name: seed.name.value(language).into(),
                    summary: seed.summary.value(language).into(),
                    body: if body_char_limit == 0 {
                        String::new()
                    } else {
                        built_in_profile_content(seed.key, language)
                            .chars()
                            .take(body_char_limit)
                            .collect()
                    },
                },
            );
        }
        return Ok(found);
    }
    // Built-in IDs are reserved even if their channel capability is unavailable.
    anyhow::ensure!(
        !DEFAULT_PROFILE_SEEDS.iter().any(|s| ids.contains(s.id)),
        ForgeMaterialUnavailable
    );
    let owner = paths.user_gold_band_dir();
    let dir = paths.user_context_profiles_dir();
    let relative = dir.strip_prefix(&owner)?;
    anyhow::ensure!(
        dir.canonicalize_utf8()? == owner.canonicalize_utf8()?.join(relative),
        ForgeMaterialUnavailable
    );
    let owner =
        cap_std::fs::Dir::open_ambient_dir(owner.as_std_path(), cap_std::ambient_authority())?;
    let directory = owner.open_dir(relative.as_std_path())?;
    let mut open = cap_std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    for (index, entry) in directory.entries()?.enumerate() {
        // Fail closed rather than use the first of possibly duplicate stored IDs.
        anyhow::ensure!(
            index < MATERIAL_PROFILE_DIRECTORY_CAP,
            ForgeMaterialUnavailable
        );
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if Utf8Path::new(name).extension() != Some("md")
            || !entry.file_type().is_ok_and(|ty| ty.is_file())
        {
            continue;
        }
        let Ok(file) = directory.open_with(name, &open) else {
            continue;
        };
        if !file.metadata().is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        // Keep the same open handle through the optional body read. Never reopen by name.
        let mut reader = BufReader::with_capacity(1_024, file);
        let Ok(Some(mut fields)) = crate::frontmatter::read_material_header(&mut reader) else {
            continue;
        };
        let Some(id) = fields.remove("id") else {
            continue;
        };
        let id = id.trim();
        if !ids.contains(id) {
            continue;
        }
        anyhow::ensure!(!found.contains_key(id), ForgeMaterialUnavailable);
        found.insert(
            id.to_owned(),
            ProfileMaterial {
                name: stored_profile_name(&fields),
                summary: fields.remove("summary").unwrap_or_default().trim().into(),
                body: crate::frontmatter::read_material_body(reader, body_char_limit)?,
            },
        );
    }
    Ok(found)
}

fn built_in_profiles(language: DesktopLanguage) -> Vec<ProfileEntry> {
    available_default_profile_seeds()
        .map(|seed| ProfileEntry {
            id: seed.id.to_string(),
            name: seed.name.value(language).to_string(),
            summary: seed.summary.value(language).to_string(),
            summary_source: seed.summary.value(language).to_string(),
            content: built_in_profile_content(seed.key, language),
            dynamic_template: seed.dynamic_template,
            scope: ProfileScope::BuiltIn,
            is_built_in: true,
            forged: false,
            created_at: BUILT_IN_PROFILE_TIMESTAMP.to_string(),
            updated_at: BUILT_IN_PROFILE_TIMESTAMP.to_string(),
            path: format!("builtin://profiles/{}", seed.key),
        })
        .collect()
}

fn built_in_profile_by_id(id: &str, language: DesktopLanguage) -> Option<ProfileEntry> {
    available_default_profile_seeds()
        .find(|seed| seed.id == id)
        .map(|seed| ProfileEntry {
            id: seed.id.to_string(),
            name: seed.name.value(language).to_string(),
            summary: seed.summary.value(language).to_string(),
            summary_source: seed.summary.value(language).to_string(),
            content: built_in_profile_content(seed.key, language),
            dynamic_template: seed.dynamic_template,
            scope: ProfileScope::BuiltIn,
            is_built_in: true,
            forged: false,
            created_at: BUILT_IN_PROFILE_TIMESTAMP.to_string(),
            updated_at: BUILT_IN_PROFILE_TIMESTAMP.to_string(),
            path: format!("builtin://profiles/{}", seed.key),
        })
}

fn built_in_profile_content(key: &str, language: DesktopLanguage) -> String {
    let content = match key {
        "plan" => prompt_by_language(language, PROFILE_PLAN),
        "dev" => prompt_by_language(language, PROFILE_DEV),
        "dev-test" => prompt_by_language(language, PROFILE_DEV_TEST),
        "review" => prompt_by_language(language, PROFILE_REVIEW),
        "test" => prompt_by_language(language, PROFILE_TEST),
        "cicd" => prompt_by_language(language, PROFILE_CICD),
        "weapm" => prompt_by_language(language, PROFILE_WEAPM),
        "accept" => prompt_by_language(language, PROFILE_ACCEPT),
        "cleanup" => prompt_by_language(language, PROFILE_CLEAN),
        "interview" => prompt_by_language(language, PROFILE_INTERVIEW),
        "grill" => prompt_by_language(language, PROFILE_GRILLME),
        "workflow-forge" => prompt_by_language(language, PROFILE_WORKFLOW_FORGE),
        _ => "",
    };
    let mut composed = content.to_string();
    for overlay in PROFILE_OVERLAYS.iter().filter(|overlay| {
        overlay.target_profile_keys.contains(&key)
            && profile_channel_capability_enabled(RELEASE_CHANNEL, overlay.required_capability)
    }) {
        composed.push_str("\n\n");
        composed.push_str(overlay.content.value(language).trim());
    }
    composed
}

fn profile_files(paths: &GoldBandPaths, scope: ProfileScope) -> Result<Vec<Utf8PathBuf>> {
    let dir = profile_dir(paths, scope)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    Ok(fs::read_dir(dir.as_std_path())?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| Utf8PathBuf::from_path_buf(entry.path()).ok())
        .filter(|path| path.extension() == Some("md"))
        .collect())
}

// Snapshot membership after recovery, while no bundle can be partly published. Sorting,
// opening files and reading their content are not part of the configuration transaction.
fn committed_profile_files(paths: &GoldBandPaths) -> Result<Vec<Utf8PathBuf>> {
    crate::storage::configuration::with_configuration(&paths.user_gold_band_dir(), || {
        profile_files(paths, ProfileScope::User)
    })
}

fn read_profile_files(
    mut files: Vec<Utf8PathBuf>,
    scope: ProfileScope,
) -> impl Iterator<Item = ProfileEntry> {
    files.sort();
    files
        .into_iter()
        .filter_map(move |path| match parse_profile_file(&path) {
            Ok(parsed) => Some(local_profile_entry(parsed, scope, &path)),
            Err(error) => {
                warn!("skipping unreadable profile `{path}`: {error:#}");
                None
            }
        })
}

fn read_profile_dir(paths: &GoldBandPaths, scope: ProfileScope) -> Result<Vec<ProfileEntry>> {
    Ok(read_profile_files(profile_files(paths, scope)?, scope).collect())
}

fn local_profile_entry(
    parsed: ParsedProfile,
    scope: ProfileScope,
    path: &Utf8Path,
) -> ProfileEntry {
    ProfileEntry {
        id: parsed.id,
        name: parsed.name,
        summary: parsed.summary,
        summary_source: parsed.summary_source,
        content: parsed.content,
        dynamic_template: parsed.dynamic_template,
        scope,
        is_built_in: false,
        forged: parsed.forged,
        created_at: parsed.created_at,
        updated_at: parsed.updated_at,
        path: path.to_string(),
    }
}

fn stored_profile_id(fields: &BTreeMap<String, String>, path: &Utf8Path) -> Result<String> {
    fields
        .get("id")
        .map(|value| value.trim().to_string())
        .or_else(|| {
            path.file_stem()?
                .rsplit_once('-')
                .map(|(_, id)| id.to_string())
        })
        .ok_or_else(|| anyhow!("profile `{path}` is missing id"))
}

fn stored_profile_name(fields: &BTreeMap<String, String>) -> String {
    fields
        .get("name")
        .map(|name| name.trim())
        .unwrap_or("未命名角色")
        .to_owned()
}

#[cfg(test)]
thread_local! { pub(super) static BEFORE_BODY_READ: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) }; }

fn parse_profile_file(path: &Utf8Path) -> Result<ParsedProfile> {
    #[cfg(test)]
    if let Some(check) = BEFORE_BODY_READ.take() {
        check();
    }
    let content = fs::read_to_string(path.as_std_path())?;
    parse_profile_text(path, &content)
}

fn parse_profile_text(path: &Utf8Path, content: &str) -> Result<ParsedProfile> {
    let document =
        parse_frontmatter_document(content).with_context(|| format!("profile `{path}`"))?;
    let fields = document.fields;
    let id = stored_profile_id(&fields, path)?;
    let now = local_timestamp();
    Ok(ParsedProfile {
        id,
        name: stored_profile_name(&fields),
        summary: fields
            .get("summary")
            .map(|value| value.trim().to_string())
            .unwrap_or_default(),
        summary_source: document
            .field_sources
            .get("summary")
            .cloned()
            .or_else(|| fields.get("summary").cloned())
            .unwrap_or_default(),
        created_at: fields
            .get("createdAt")
            .map(|value| value.trim().to_string())
            .unwrap_or_else(|| now.clone()),
        updated_at: fields
            .get("updatedAt")
            .map(|value| value.trim().to_string())
            .unwrap_or(now),
        content: document.body,
        dynamic_template: fields
            .get("dynamicTemplate")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("true")),
        forged: fields
            .get("forged")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("true")),
    })
}

pub(super) fn write_profile(paths: &GoldBandPaths, profile: &ProfileEntry) -> Result<()> {
    if profile.is_built_in || profile.scope == ProfileScope::BuiltIn {
        return Err(ProfileCommandError::ReadonlyBuiltIn.into());
    }
    let path = profile_path(paths, profile.scope, &profile.name, &profile.id)?;
    ensure_parent_dir(&path)?;
    fs::write(path.as_std_path(), profile_markdown(profile))?;
    Ok(())
}

fn profile_markdown(profile: &ProfileEntry) -> String {
    render_frontmatter_document(&profile_frontmatter_updates(profile), &profile.content)
}

fn profile_frontmatter_updates(profile: &ProfileEntry) -> Vec<FrontmatterUpdate<'_>> {
    let dynamic_template = if profile.dynamic_template {
        "true"
    } else {
        "false"
    };
    let mut updates = vec![
        FrontmatterUpdate {
            key: "id",
            value: &profile.id,
            source: None,
        },
        FrontmatterUpdate {
            key: "name",
            value: &profile.name,
            source: None,
        },
        FrontmatterUpdate {
            key: "summary",
            value: &profile.summary,
            source: Some(&profile.summary_source),
        },
        FrontmatterUpdate {
            key: "createdAt",
            value: &profile.created_at,
            source: None,
        },
        FrontmatterUpdate {
            key: "updatedAt",
            value: &profile.updated_at,
            source: None,
        },
        FrontmatterUpdate {
            key: "dynamicTemplate",
            value: dynamic_template,
            source: None,
        },
    ];
    if profile.forged {
        updates.push(FrontmatterUpdate {
            key: "forged",
            value: "true",
            source: None,
        });
    }
    updates
}

pub(super) fn ensure_profile_input(input: &ProfileInput) -> Result<()> {
    if input.name.trim().is_empty() {
        bail!("profile name cannot be empty");
    }
    if input.summary.trim().is_empty() {
        bail!("profile summary cannot be empty");
    }
    if input.dynamic_template {
        for context in profile_template_validation_contexts() {
            render(&input.content, context).map_err(|error| {
                ProfileCommandError::InvalidDynamicTemplate {
                    reason: error.to_string(),
                }
            })?;
        }
    }
    Ok(())
}

fn profile_dir(paths: &GoldBandPaths, scope: ProfileScope) -> Result<Utf8PathBuf> {
    match scope {
        ProfileScope::User => Ok(paths.user_context_profiles_dir()),
        ProfileScope::BuiltIn => Err(ProfileCommandError::BuiltInScopeUnsupported.into()),
    }
}

fn profile_path(
    paths: &GoldBandPaths,
    scope: ProfileScope,
    name: &str,
    id: &str,
) -> Result<Utf8PathBuf> {
    Ok(profile_dir(paths, scope)?.join(format!("{}-{id}.md", sanitize_profile_name(name))))
}

fn sanitize_profile_name(name: &str) -> String {
    let mut sanitized = String::new();
    for character in name.trim().chars() {
        if character.is_alphanumeric() || matches!(character, '-' | '_' | '.') {
            sanitized.push(character);
        } else if !sanitized.ends_with('-') {
            sanitized.push('-');
        }
    }
    let sanitized = sanitized.trim_matches('-').to_string();
    if sanitized.is_empty() {
        "profile".to_string()
    } else {
        sanitized
    }
}

fn next_profile_id(paths: &GoldBandPaths) -> Result<String> {
    loop {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let counter = PROFILE_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        let id = format!(
            "pf-{}-{}-{}",
            base36(timestamp),
            base36(u128::from(std::process::id())),
            base36(u128::from(counter))
        );
        if find_profile_by_id(paths, &id, DesktopLanguage::ZhCn)?.is_none() {
            return Ok(id);
        }
    }
}

fn base36(mut value: u128) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_string();
    }
    let mut output = Vec::new();
    while value > 0 {
        output.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    output.reverse();
    String::from_utf8(output).expect("base36 uses ascii digits")
}

fn local_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn scope_rank(scope: ProfileScope) -> u8 {
    match scope {
        ProfileScope::BuiltIn => 0,
        ProfileScope::User => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::{PROFILE_CICD_EN, PROFILE_CICD_ZH_CN, PROFILE_PLAN_EN};
    use std::fs;

    #[test]
    fn parse_profile_file_supports_folded_summary_frontmatter() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(tmp.path().join("review-pf-test.md")).unwrap();
        fs::write(
            path.as_std_path(),
            r#"---
id: pf-test
name: review
summary: >
  审查角色，
  用于检查实现质量。
createdAt: 2026-07-09 10:00:00
updatedAt: 2026-07-09 10:00:00
---
profile body
"#,
        )
        .unwrap();

        let profile = parse_profile_file(&path).unwrap();

        assert_eq!(profile.id, "pf-test");
        assert_eq!(profile.name, "review");
        assert_eq!(profile.summary, "审查角色， 用于检查实现质量。");
        assert_eq!(profile.summary_source, "审查角色，\n用于检查实现质量。");
        assert_eq!(profile.content, "profile body\n");
        assert!(!profile.dynamic_template);
    }

    #[test]
    fn multica_review_edit_installed_role_preserves_path_and_original_on_rename_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());
        let dir = paths.user_context_profiles_dir();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shared-pf-role.md");
        let name = "long".repeat(80);
        fs::write(
            &path,
            format!("---\nid: pf-role\nname: {name}\nsummary: s\n---\noriginal"),
        )
        .unwrap();
        let update = |name: &str| ProfileInput {
            name: name.into(),
            summary: "s".into(),
            content: "edited".into(),
            dynamic_template: false,
        };
        let saved = update_profile(&paths, "pf-role", update(&name)).unwrap();
        assert_eq!(saved.path, path.as_str());
        // Local display-name-backed paths keep their normal rename behavior. A failed
        // move to an occupied/non-file destination cannot remove or truncate the source.
        let ordinary = create_profile(&paths, update("Local")).unwrap();
        let original = fs::read(&ordinary.path).unwrap();
        fs::create_dir(dir.join(format!("Occupied-{}.md", ordinary.id))).unwrap();
        assert!(update_profile(&paths, &ordinary.id, update("Occupied")).is_err());
        assert_eq!(fs::read(&ordinary.path).unwrap(), original);
        let renamed = update_profile(&paths, &ordinary.id, update("Available")).unwrap();
        assert_eq!(
            Utf8Path::new(&renamed.path),
            dir.join(format!("Available-{}.md", ordinary.id))
        );
        assert!(!Utf8Path::new(&ordinary.path).exists());
    }

    #[test]
    fn multica_review_unrelated_bad_header_does_not_read_large_body_or_block_bundle() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());
        let dir = paths.user_context_profiles_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("shared-pf-ok.md"),
            "---\nid: pf-ok\nname: Role\n---\nbody",
        )
        .unwrap();
        let path = dir.join("unrelated.md");
        fs::write(&path, "---\nname: [unterminated\n---\n").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(super::super::MulticaWorkflowExchange::MAX_WIRE_BYTES as u64 + 1)
            .unwrap();
        let mut seen = Vec::new();
        visit_bundle_roles(
            &paths,
            &BTreeSet::from(["pf-ok"]),
            DesktopLanguage::ZhCn,
            |entry| {
                seen.push(entry.id);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(seen, ["pf-ok"]);
    }

    #[test]
    fn update_profile_preserves_unknown_frontmatter_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());
        fs::create_dir_all(paths.user_context_profiles_dir().as_std_path()).unwrap();
        let path = paths.user_context_profiles_dir().join("review-pf-test.md");
        fs::write(
            path.as_std_path(),
            "---\nid: pf-test\nname: review\nsummary: >\n  审查角色，\n  用于检查实现质量。\nextra: keep-me\ncreatedAt: 2026-07-09 10:00:00\nupdatedAt: 2026-07-09 10:00:00\n---\nold body\n",
        )
        .unwrap();

        update_profile(
            &paths,
            "pf-test",
            ProfileInput {
                name: "review".to_string(),
                summary: "审查角色，\n用于检查输出质量。".to_string(),
                content: "new body\n".to_string(),
                dynamic_template: false,
            },
        )
        .unwrap();

        let saved = fs::read_to_string(path.as_std_path()).unwrap();
        assert!(saved.contains("extra: keep-me"));
        assert!(saved.contains("summary: >\n  审查角色，\n  用于检查输出质量。\n"));
        assert!(saved.ends_with("---\nnew body\n"));
    }

    #[test]
    fn profile_input_rejects_legacy_scope_field() {
        let err = serde_json::from_str::<ProfileInput>(
            r#"{"scope":"project","name":"role","summary":"summary","content":"body"}"#,
        )
        .unwrap_err();

        assert!(err.to_string().contains("unknown field `scope`"));
    }

    #[test]
    fn read_profile_dir_skips_corrupt_profile_file() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());
        fs::create_dir_all(paths.user_context_profiles_dir().as_std_path()).unwrap();

        let good = paths.user_context_profiles_dir().join("role-pf-good.md");
        fs::write(
            good.as_std_path(),
            "---\nid: pf-good\nname: role\nsummary: ok\ncreatedAt: 2026-07-09 10:00:00\nupdatedAt: 2026-07-09 10:00:00\n---\nbody\n",
        )
        .unwrap();

        let corrupt = paths.user_context_profiles_dir().join("broken-pf-bad.md");
        fs::write(corrupt.as_std_path(), "no front matter here\n").unwrap();

        let profiles = read_profile_dir(&paths, ProfileScope::User).unwrap();

        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "pf-good");
    }

    #[test]
    fn read_profile_dir_reads_bom_prefixed_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());
        fs::create_dir_all(paths.user_context_profiles_dir().as_std_path()).unwrap();

        let path = paths.user_context_profiles_dir().join("role-pf-bom.md");
        fs::write(
            path.as_std_path(),
            "\u{FEFF}---\nid: pf-bom\nname: role\nsummary: bom\ncreatedAt: 2026-07-09 10:00:00\nupdatedAt: 2026-07-09 10:00:00\n---\nbody\n",
        )
        .unwrap();

        let profiles = read_profile_dir(&paths, ProfileScope::User).unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "pf-bom");
    }

    #[test]
    fn profile_dynamic_template_round_trips_through_frontmatter() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());

        let created = create_profile(
            &paths,
            ProfileInput {
                name: "dynamic role".to_string(),
                summary: "renders execution context".to_string(),
                content: "{% if execution.can_route_next %}route{% else %}wait{% endif %}"
                    .to_string(),
                dynamic_template: true,
            },
        )
        .unwrap();

        assert!(created.dynamic_template);
        let saved = fs::read_to_string(created.path).unwrap();
        assert!(saved.contains("dynamicTemplate: true"));
        let loaded = show_profile(&paths, &created.id, DesktopLanguage::ZhCn).unwrap();
        assert!(loaded.dynamic_template);
    }

    #[test]
    fn profile_dynamic_template_rejects_unknown_variables_when_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());

        let error = create_profile(
            &paths,
            ProfileInput {
                name: "broken role".to_string(),
                summary: "invalid template".to_string(),
                content: "{{ execution.unknown }}".to_string(),
                dynamic_template: true,
            },
        )
        .unwrap_err();

        let command_error = error.downcast_ref::<ProfileCommandError>().unwrap();
        assert_eq!(command_error.code(), "profile.dynamic-template-invalid");
        assert!(
            !command_error.params()["reason"]
                .as_str()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn disabled_profile_allows_literal_template_syntax() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());

        let created = create_profile(
            &paths,
            ProfileInput {
                name: "literal role".to_string(),
                summary: "keeps template text".to_string(),
                content: "{{ execution.unknown }}".to_string(),
                dynamic_template: false,
            },
        )
        .unwrap();

        assert_eq!(created.content, "{{ execution.unknown }}");
    }

    #[test]
    fn built_in_profiles_enable_dynamic_templates_only_when_needed() {
        let profiles = built_in_profiles(DesktopLanguage::ZhCn);
        let by_id = profiles
            .iter()
            .map(|profile| (profile.id.as_str(), profile.dynamic_template))
            .collect::<BTreeMap<_, _>>();

        assert_eq!(by_id["pf-builtin-plan"], true);
        assert_eq!(by_id["pf-builtin-dev"], true);
        assert_eq!(by_id["pf-builtin-dev-test"], true);
        assert_eq!(by_id["pf-builtin-review"], false);
        assert_eq!(by_id["pf-builtin-test"], false);
        let cicd_available =
            profile_channel_capability_enabled(RELEASE_CHANNEL, ProfileChannelCapability::Cicd);
        assert_eq!(
            by_id.get("pf-builtin-cicd"),
            cicd_available.then_some(&false)
        );
        assert_eq!(by_id["pf-builtin-accept"], false);
        assert_eq!(by_id["pf-builtin-cleanup"], false);
        assert_eq!(by_id["pf-builtin-interview"], false);
    }

    #[test]
    fn built_in_profile_metadata_localizes_without_changing_profile_ids() {
        let zh_profiles = built_in_profiles(DesktopLanguage::ZhCn);
        let en_profiles = built_in_profiles(DesktopLanguage::En);
        let expected = [
            ("pf-builtin-plan", "方案", "Plan"),
            ("pf-builtin-dev", "开发", "Development"),
            ("pf-builtin-dev-test", "开发测试", "Development and Testing"),
            ("pf-builtin-review", "审查", "Review"),
            ("pf-builtin-test", "测试", "Testing"),
            ("pf-builtin-accept", "验收", "Acceptance"),
            ("pf-builtin-cleanup", "清理", "Cleanup"),
            ("pf-builtin-interview", "访谈", "Interview"),
            ("pf-builtin-grill", "拷问", "Grill"),
        ];

        for (id, zh_name, en_name) in expected {
            let zh = zh_profiles
                .iter()
                .find(|profile| profile.id == id)
                .expect("Chinese built-in profile should exist");
            let en = en_profiles
                .iter()
                .find(|profile| profile.id == id)
                .expect("English built-in profile should exist");

            assert_eq!(zh.id, en.id);
            assert_eq!(zh.name, zh_name);
            assert_eq!(en.name, en_name);
            assert_ne!(zh.summary, en.summary);
        }

        let ja_plan = built_in_profiles(DesktopLanguage::JaJp)
            .into_iter()
            .find(|profile| profile.id == "pf-builtin-plan")
            .expect("Japanese plan role");
        assert_eq!(ja_plan.id, "pf-builtin-plan");
        assert_eq!(ja_plan.name, "計画");
        assert_ne!(ja_plan.content, PROFILE_PLAN_EN);
    }

    #[test]
    fn built_in_profiles_reject_update_and_delete_in_every_channel() {
        // 渠道目录只决定哪些内置角色可见；在当前渠道可见的内置角色都必须只读。
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap());
        let built_ins = built_in_profiles(DesktopLanguage::ZhCn);
        assert!(!built_ins.is_empty());
        for profile in built_ins {
            let input = ProfileInput {
                name: "Edited role".to_string(),
                summary: "Edited role".to_string(),
                content: "Edited content".to_string(),
                dynamic_template: false,
            };
            for error in [
                update_profile(&paths, &profile.id, input).unwrap_err(),
                delete_profile(&paths, &profile.id).unwrap_err(),
            ] {
                assert!(
                    matches!(
                        error.downcast_ref::<ProfileCommandError>(),
                        Some(ProfileCommandError::ReadonlyBuiltIn)
                    ),
                    "built-in profile `{}` must reject writes",
                    profile.id
                );
            }
        }
    }

    #[test]
    fn enabled_built_in_profiles_render_in_all_supported_contexts() {
        for profile in built_in_profiles(DesktopLanguage::ZhCn)
            .into_iter()
            .chain(built_in_profiles(DesktopLanguage::En))
            .filter(|profile| profile.dynamic_template)
        {
            for context in profile_template_validation_contexts() {
                render(&profile.content, context).unwrap_or_else(|error| {
                    panic!("built-in profile {} failed to render: {error}", profile.id)
                });
            }
        }
    }

    #[test]
    fn channel_profile_catalog_preserves_shared_roles_and_restricts_cicd() {
        for channel in ["default", "wb", "enterprise", ""] {
            let profiles = default_profile_seeds_for_channel(channel).collect::<Vec<_>>();
            assert_eq!(profiles.len(), if channel == "wb" { 12 } else { 10 });
            assert_eq!(
                profiles.iter().any(|seed| seed.id == "pf-builtin-cicd"),
                channel == "wb"
            );
            assert_eq!(
                profiles.iter().any(|seed| seed.id == "pf-builtin-weapm"),
                channel == "wb"
            );
            for seed in DEFAULT_PROFILE_SEEDS
                .iter()
                .filter(|seed| seed.required_capability.is_none())
            {
                assert!(profiles.iter().any(|available| available.id == seed.id));
            }
        }
    }

    #[test]
    fn cicd_profile_availability_matches_build_channel() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap());
        let available =
            profile_channel_capability_enabled(RELEASE_CHANNEL, ProfileChannelCapability::Cicd);
        for language in [DesktopLanguage::ZhCn, DesktopLanguage::En] {
            let list = list_profiles(&paths, language).unwrap();
            assert_eq!(
                list.profiles
                    .iter()
                    .any(|profile| profile.id == "pf-builtin-cicd"),
                available,
                "CI/CD visibility must match the profile channel capability"
            );
            assert_eq!(
                find_profile_by_id(&paths, "pf-builtin-cicd", language)
                    .unwrap()
                    .is_some(),
                available
            );
            assert_eq!(
                show_profile(&paths, "pf-builtin-cicd", language).is_ok(),
                available
            );
            assert!(show_profile(&paths, "pf-builtin-dev", language).is_ok());
            let resolved = crate::app::profile_resolver::resolve_profile(
                &paths,
                "cicd-node",
                "pf-builtin-cicd",
                language,
            );
            assert_eq!(resolved.is_ok(), available);
        }
        let ids = ensure_default_user_profiles(&paths).unwrap();
        assert_eq!(ids.get("cicd"), available.then_some("pf-builtin-cicd"));
        assert_eq!(ids.get("dev"), Some("pf-builtin-dev"));
    }

    #[test]
    fn cicd_profile_interfaces_return_localized_builtin_content_without_enabling_default_execution()
    {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());
        let id = "pf-builtin-cicd";
        if !profile_channel_capability_enabled(RELEASE_CHANNEL, ProfileChannelCapability::Cicd) {
            assert!(show_profile(&paths, id, DesktopLanguage::ZhCn).is_err());
            assert!(show_profile(&paths, id, DesktopLanguage::En).is_err());
            return;
        }
        for (language, content) in [
            (DesktopLanguage::ZhCn, PROFILE_CICD_ZH_CN),
            (DesktopLanguage::En, PROFILE_CICD_EN),
        ] {
            let list = list_profiles(&paths, language).unwrap();
            let matches = list
                .profiles
                .iter()
                .filter(|profile| profile.id == id)
                .collect::<Vec<_>>();
            assert_eq!(matches.len(), 1);
            let shown = show_profile(&paths, id, language).unwrap();
            assert_eq!(shown.content, content);
            assert_eq!(matches[0].content, shown.content);
            assert_eq!(shown.name, "CI/CD");
            assert_eq!(shown.scope, ProfileScope::BuiltIn);
            assert!(shown.is_built_in);
            assert!(!shown.dynamic_template);
            assert_eq!(shown.path, "builtin://profiles/cicd");
        }
        assert_ne!(
            show_profile(&paths, id, DesktopLanguage::ZhCn)
                .unwrap()
                .summary,
            show_profile(&paths, id, DesktopLanguage::En)
                .unwrap()
                .summary
        );

        let input = ProfileInput {
            name: "CI/CD".to_string(),
            summary: "Edited role".to_string(),
            content: "Edited content".to_string(),
            dynamic_template: false,
        };
        for error in [
            update_profile(&paths, id, input).unwrap_err(),
            delete_profile(&paths, id).unwrap_err(),
        ] {
            assert!(matches!(
                error.downcast_ref::<ProfileCommandError>(),
                Some(ProfileCommandError::ReadonlyBuiltIn)
            ));
        }
        let ids = ensure_default_user_profiles(&paths).unwrap();
        assert_eq!(ids.get("cicd"), Some(id));
        let workflow = crate::app::default_workflow_dsl(&ids, DesktopLanguage::ZhCn);
        assert!(!serde_json::to_string(&workflow).unwrap().contains(id));
    }

    fn setup_import_dir() -> (tempfile::TempDir, GoldBandPaths, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());
        fs::create_dir_all(paths.user_context_profiles_dir().as_std_path()).unwrap();
        let import_dir = tmp.path().join("import");
        fs::create_dir_all(&import_dir).unwrap();
        (tmp, paths, import_dir)
    }

    #[test]
    fn cicd_profile_requires_interactive_build_and_deploy_without_automatic_extras() {
        for (content, clauses) in [
            (
                PROFILE_CICD_ZH_CN,
                [
                    "默认任务是构建 + 部署",
                    "默认推荐按构建部署",
                    "两种部署方式都必须与用户交互确认",
                    "每次 run 都必须重新确认构建和部署参数",
                    "不能复用上一次 run 的确认",
                    "未选择的附加操作不执行，也不影响构建部署任务完成",
                    "工作空间与任务记忆统一使用字符串 `key/value/desc` 条目",
                    "`wetest <cmd> --help` 动态发现",
                    "查询自由、触发类确认",
                    "不通过试运行触发类命令来探测参数",
                ],
            ),
            (
                PROFILE_CICD_EN,
                [
                    "The default task is build + deploy",
                    "Recommend deployment from a build by default",
                    "Both deployment modes require interactive confirmation with the user",
                    "Every run must freshly confirm its build and deployment parameters",
                    "A confirmation from a previous run cannot be reused",
                    "Unselected optional operations are not executed and do not block completion of build and deployment",
                    "Workspace and task memory share string `key/value/desc` entries",
                    "dynamically discover it with `wetest <cmd> --help`",
                    "queries are free; triggers require confirmation",
                    "never probe parameters by trial-running a trigger command",
                ],
            ),
        ] {
            for clause in clauses {
                assert!(content.contains(clause), "missing CI/CD contract: {clause}");
            }
        }
    }

    #[test]
    fn cicd_profiles_share_task_build_and_subsystem_deployment_keys() {
        let keys = |content: &str| {
            content
                .lines()
                .filter(|line| line.starts_with("| `cicd."))
                .map(|line| line.split('|').nth(1).unwrap().trim().to_owned())
                .collect::<Vec<_>>()
        };
        let zh = keys(PROFILE_CICD_ZH_CN);
        assert_eq!(zh.len(), 14);
        assert_eq!(zh, keys(PROFILE_CICD_EN));
        assert_eq!(
            zh,
            [
                "`cicd.build.jobId`",
                "`cicd.build.branch`",
                "`cicd.build.appList`",
                "`cicd.build.appCoverage`",
                "`cicd.deploy.<S>.selected`",
                "`cicd.deploy.<S>.mode`",
                "`cicd.deploy.<S>.templateId`",
                "`cicd.deploy.<S>.templateName`",
                "`cicd.deploy.<S>.deployType`",
                "`cicd.deploy.<S>.env`",
                "`cicd.deploy.<S>.ips`",
                "`cicd.deploy.<S>.containers`",
                "`cicd.deploy.<S>.pkgNames`",
                "`cicd.deploy.<S>.inputParams`",
            ]
        );
        for content in [PROFILE_CICD_ZH_CN, PROFILE_CICD_EN] {
            assert!(!content.contains("Current-task `memory.json`"));
            assert!(!content.contains("当前 task 的 `memory.json`"));
            assert!(!content.contains("\"targets\""));
        }
    }

    fn run_import(
        paths: &GoldBandPaths,
        import_dir: &std::path::Path,
        dynamic: bool,
    ) -> ImportProfilesResult {
        import_profiles_from_folder(
            paths,
            ImportProfilesInput {
                folder_path: import_dir.to_string_lossy().to_string(),
                dynamic_template: dynamic,
            },
        )
        .unwrap()
    }

    #[test]
    fn import_profile_complete_format() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(
            import_dir.join("role-a.md"),
            "---\nname: 完整角色\nsummary: 完整摘要\n---\n正文内容\n",
        )
        .unwrap();
        let result = run_import(&paths, &import_dir, false);
        assert_eq!(result.total_scanned, 1);
        assert_eq!(result.imported.len(), 1);
        assert!(result.failed.is_empty());
        let record = &result.imported[0];
        assert_eq!(record.name, "完整角色");
        assert_eq!(record.status, ImportRecordStatus::Imported);
        assert!(record.fallbacks.is_empty());
        assert!(record.imported_id.is_some());
    }

    #[test]
    fn import_profile_missing_frontmatter_falls_back() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(
            import_dir.join("plain-role.md"),
            "# 普通角色\n\n这是正文第一段，用于兜底。\n",
        )
        .unwrap();
        let result = run_import(&paths, &import_dir, false);
        let record = &result.imported[0];
        assert_eq!(record.status, ImportRecordStatus::ImportedWithFallbacks);
        assert!(
            record
                .fallbacks
                .contains(&ProfileFieldFallback::FrontmatterMissing)
        );
        assert!(record.fallbacks.contains(&ProfileFieldFallback::Name));
        assert!(record.fallbacks.contains(&ProfileFieldFallback::Summary));
        assert_eq!(record.name, "plain-role");
        let entry = show_profile(
            &paths,
            record.imported_id.as_ref().unwrap(),
            DesktopLanguage::ZhCn,
        )
        .unwrap();
        assert_eq!(entry.summary, "普通角色");
    }

    #[test]
    fn import_profile_missing_name_uses_filename() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(
            import_dir.join("no-name.md"),
            "---\nsummary: 有摘要但无名字\n---\n正文\n",
        )
        .unwrap();
        let result = run_import(&paths, &import_dir, false);
        let record = &result.imported[0];
        assert_eq!(record.name, "no-name");
        assert!(record.fallbacks.contains(&ProfileFieldFallback::Name));
        let entry = show_profile(
            &paths,
            record.imported_id.as_ref().unwrap(),
            DesktopLanguage::ZhCn,
        )
        .unwrap();
        assert_eq!(entry.summary, "有摘要但无名字");
    }

    #[test]
    fn import_profile_missing_summary_uses_body() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(
            import_dir.join("no-summary.md"),
            "---\nname: 有名字\n---\n正文首段内容\n",
        )
        .unwrap();
        let result = run_import(&paths, &import_dir, false);
        let record = &result.imported[0];
        assert!(record.fallbacks.contains(&ProfileFieldFallback::Summary));
        let entry = show_profile(
            &paths,
            record.imported_id.as_ref().unwrap(),
            DesktopLanguage::ZhCn,
        )
        .unwrap();
        assert_eq!(entry.summary, "正文首段内容");
    }

    #[test]
    fn import_profile_compatible_field_names() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(
            import_dir.join("ext-role.md"),
            "---\ntitle: 外部角色\ndescription: 外部描述\n---\n正文\n",
        )
        .unwrap();
        let result = run_import(&paths, &import_dir, false);
        let record = &result.imported[0];
        assert_eq!(record.name, "外部角色");
        assert_eq!(record.status, ImportRecordStatus::Imported);
        assert!(record.fallbacks.is_empty());
        let entry = show_profile(
            &paths,
            record.imported_id.as_ref().unwrap(),
            DesktopLanguage::ZhCn,
        )
        .unwrap();
        assert_eq!(entry.summary, "外部描述");
    }

    #[test]
    fn import_profile_renames_on_conflict() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        create_profile(
            &paths,
            ProfileInput {
                name: "方案".to_string(),
                summary: "预置".to_string(),
                content: "x".to_string(),
                dynamic_template: false,
            },
        )
        .unwrap();
        fs::write(
            import_dir.join("a.md"),
            "---\nname: 方案\nsummary: 导入1\n---\n正文1\n",
        )
        .unwrap();
        fs::write(
            import_dir.join("b.md"),
            "---\nname: 方案\nsummary: 导入2\n---\n正文2\n",
        )
        .unwrap();
        let result = run_import(&paths, &import_dir, false);
        let names: Vec<&str> = result.imported.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains(&"方案-2"));
        assert!(names.contains(&"方案-3"));
        assert!(!names.contains(&"方案"));
    }

    #[test]
    fn import_profile_empty_file_fails() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(import_dir.join("empty.md"), "   \n  ").unwrap();
        let result = run_import(&paths, &import_dir, false);
        assert_eq!(result.failed.len(), 1);
        assert_eq!(
            result.failed[0].error.map(|error| error.code),
            Some(ImportProfileErrorCode::EmptyFile)
        );
    }

    #[test]
    fn import_profile_invalid_frontmatter_returns_typed_error() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(
            import_dir.join("invalid.md"),
            "---\nname: [unterminated\n---\n正文\n",
        )
        .unwrap();

        let result = run_import(&paths, &import_dir, false);

        assert_eq!(result.failed.len(), 1);
        assert_eq!(
            result.failed[0].error.map(|error| error.code),
            Some(ImportProfileErrorCode::InvalidFrontmatter)
        );
    }

    #[test]
    fn collect_md_files_is_deterministic_and_honors_the_cap() {
        let (_tmp, _paths, import_dir) = setup_import_dir();
        fs::write(import_dir.join("c.md"), "c").unwrap();
        fs::write(import_dir.join("a.MD"), "a").unwrap();
        fs::write(import_dir.join("b.md"), "b").unwrap();
        fs::write(import_dir.join("ignored.txt"), "ignored").unwrap();
        fs::write(import_dir.join("ignored.markdown"), "ignored").unwrap();
        let import_dir = Utf8PathBuf::from_path_buf(import_dir).unwrap();

        let (files, truncated) = collect_md_files(&import_dir, 2).unwrap();
        let names = files
            .iter()
            .filter_map(|path| path.file_name())
            .collect::<Vec<_>>();

        assert_eq!(names, vec!["a.MD", "b.md"]);
        assert!(truncated);
    }

    #[cfg(unix)]
    #[test]
    fn collect_md_files_does_not_follow_directory_links() {
        use std::os::unix::fs::symlink;

        let (tmp, _paths, import_dir) = setup_import_dir();
        let linked_dir = tmp.path().join("linked");
        fs::create_dir_all(&linked_dir).unwrap();
        fs::write(linked_dir.join("linked.md"), "linked").unwrap();
        fs::write(import_dir.join("local.md"), "local").unwrap();
        symlink(&linked_dir, import_dir.join("linked-dir")).unwrap();
        let import_dir = Utf8PathBuf::from_path_buf(import_dir).unwrap();

        let (files, truncated) = collect_md_files(&import_dir, IMPORT_PROFILE_FILE_CAP).unwrap();

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_name(), Some("local.md"));
        assert!(!truncated);
    }

    #[test]
    fn import_profile_dynamic_off_ignores_template_syntax() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(
            import_dir.join("tpl.md"),
            "---\nname: 模板角色\nsummary: 摘要\n---\n{% if execution.unknown %}A{% endif %}\n",
        )
        .unwrap();
        let result = run_import(&paths, &import_dir, false);
        let record = &result.imported[0];
        assert_eq!(record.status, ImportRecordStatus::Imported);
        let entry = show_profile(
            &paths,
            record.imported_id.as_ref().unwrap(),
            DesktopLanguage::ZhCn,
        )
        .unwrap();
        assert!(!entry.dynamic_template);
    }

    #[test]
    fn import_profile_dynamic_on_valid_template() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(
            import_dir.join("tpl.md"),
            "---\nname: 模板角色\nsummary: 摘要\n---\n{% if execution.can_route_next %}A{% else %}B{% endif %}\n",
        )
        .unwrap();
        let result = run_import(&paths, &import_dir, true);
        let record = &result.imported[0];
        assert_eq!(record.status, ImportRecordStatus::Imported);
        assert!(record.fallbacks.is_empty());
        let entry = show_profile(
            &paths,
            record.imported_id.as_ref().unwrap(),
            DesktopLanguage::ZhCn,
        )
        .unwrap();
        assert!(entry.dynamic_template);
    }

    #[test]
    fn import_profile_dynamic_on_invalid_downgrades() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        fs::write(
            import_dir.join("tpl.md"),
            "---\nname: 模板角色\nsummary: 摘要\n---\n{% if execution.unknown %}A{% endif %}\n",
        )
        .unwrap();
        let result = run_import(&paths, &import_dir, true);
        let record = &result.imported[0];
        assert!(
            record
                .fallbacks
                .contains(&ProfileFieldFallback::DynamicTemplateDowngraded)
        );
        let entry = show_profile(
            &paths,
            record.imported_id.as_ref().unwrap(),
            DesktopLanguage::ZhCn,
        )
        .unwrap();
        assert!(!entry.dynamic_template);
    }

    #[test]
    fn import_profile_folder_not_found_maps_to_error_code() {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            GoldBandPaths::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());
        let error = import_profiles_from_folder(
            &paths,
            ImportProfilesInput {
                folder_path: "/no/such/gold-band-dir".to_string(),
                dynamic_template: false,
            },
        )
        .unwrap_err();
        let command_error = error.downcast_ref::<ProfileCommandError>().unwrap();
        assert_eq!(command_error.code(), "profile.import.folder-not-found");
    }

    #[test]
    fn import_profiles_from_files_imports_markdown_files() {
        let (_tmp, paths, import_dir) = setup_import_dir();
        let file_a = import_dir.join("role-a.md");
        let file_b = import_dir.join("role-b.MD");
        fs::write(
            &file_a,
            "---\nname: 文件角色A\nsummary: 摘要A\n---\n正文A\n",
        )
        .unwrap();
        fs::write(
            &file_b,
            "---\nname: 文件角色B\nsummary: 摘要B\n---\n正文B\n",
        )
        .unwrap();
        let result = import_profiles_from_files(
            &paths,
            ImportProfileFilesInput {
                file_paths: vec![
                    file_a.to_string_lossy().to_string(),
                    file_b.to_string_lossy().to_string(),
                ],
                dynamic_template: false,
            },
        )
        .unwrap();
        assert_eq!(result.total_scanned, 2);
        assert_eq!(result.imported.len(), 2);
        assert!(result.failed.is_empty());
        assert!(!result.truncated);
        let names = result
            .imported
            .iter()
            .map(|record| record.name.as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"文件角色A"));
        assert!(names.contains(&"文件角色B"));
    }

    #[test]
    fn import_profiles_from_files_rejects_missing_file() {
        let (_tmp, paths, _import_dir) = setup_import_dir();
        let error = import_profiles_from_files(
            &paths,
            ImportProfileFilesInput {
                file_paths: vec!["/no/such/role.md".to_string()],
                dynamic_template: false,
            },
        )
        .unwrap_err();
        let command_error = error.downcast_ref::<ProfileCommandError>().unwrap();
        assert_eq!(command_error.code(), "profile.import.file-not-found");
    }

    #[test]
    fn import_profiles_from_files_rejects_non_markdown() {
        for extension in ["txt", "markdown", "MARKDOWN"] {
            let (_tmp, paths, import_dir) = setup_import_dir();
            let file = import_dir.join(format!("role.{extension}"));
            fs::write(&file, "# Role\n\nRole instructions.\n").unwrap();
            let error = import_profiles_from_files(
                &paths,
                ImportProfileFilesInput {
                    file_paths: vec![file.to_string_lossy().to_string()],
                    dynamic_template: false,
                },
            )
            .unwrap_err();
            let command_error = error.downcast_ref::<ProfileCommandError>().unwrap();
            assert_eq!(command_error.code(), "profile.import.file-not-markdown");
        }
    }

    #[test]
    fn import_profiles_from_files_rejects_empty_list() {
        let (_tmp, paths, _import_dir) = setup_import_dir();
        let error = import_profiles_from_files(
            &paths,
            ImportProfileFilesInput {
                file_paths: Vec::new(),
                dynamic_template: false,
            },
        )
        .unwrap_err();
        let command_error = error.downcast_ref::<ProfileCommandError>().unwrap();
        assert_eq!(command_error.code(), "profile.import.no-files");
    }

    #[test]
    fn grill_profile_is_built_in_but_not_in_default_workflow() {
        // The grill profile must appear in the built-in profile list.
        let built_in = built_in_profiles(DesktopLanguage::ZhCn);
        let grill = built_in.iter().find(|p| p.id == "pf-builtin-grill");
        assert!(grill.is_some(), "grill profile should be built-in");
        let grill = grill.unwrap();
        assert!(grill.is_built_in);
        assert_eq!(grill.scope, ProfileScope::BuiltIn);
        assert!(
            !grill.content.is_empty(),
            "grill profile content must not be empty"
        );

        // The grill profile id must NOT be resolvable via the default workflow
        // profile-id map. The default workflow only references: interview, plan,
        // dev, review, test, accept, cleanup.
        let ids = ensure_default_user_profiles(&GoldBandPaths::new(
            Utf8PathBuf::from_path_buf(std::env::temp_dir().join("gb-grill-test")).unwrap(),
        ))
        .unwrap();
        // The map still contains the key (it lists all built-in ids), but the
        // default workflow never references "grill".
        assert_eq!(ids.get("grill"), Some("pf-builtin-grill"));
        // Verify the default workflow does not embed the grill profile id.
        let dsl = crate::app::default_workflow_dsl(&ids, DesktopLanguage::ZhCn);
        let serialized = serde_json::to_string(&dsl).unwrap();
        assert!(
            !serialized.contains("pf-builtin-grill"),
            "default workflow must not embed the grill profile"
        );

        // Clean up temp dir
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("gb-grill-test"));
    }

    // ===== multica 角色共享交换：转换真值表（上传组装 / 下载还原 / 冲突拷贝 / 降级）=====

    fn exchange_source_profile() -> ProfileEntry {
        ProfileEntry {
            id: "pf-1a2b3c".to_string(),
            name: "评审专家".to_string(),
            summary: "专注代码评审".to_string(),
            summary_source: "专注代码评审".to_string(),
            content: "你是一名评审专家……".to_string(),
            dynamic_template: false,
            scope: ProfileScope::User,
            is_built_in: false,
            forged: false,
            created_at: "2026-10-31 10:00:00".to_string(),
            updated_at: "2026-10-31 11:00:00".to_string(),
            path: String::new(),
        }
    }

    #[test]
    fn profile_to_multica_exchange_builds_publishable_document() {
        let exchange = profile_to_multica_exchange(&exchange_source_profile());
        // wire 顶层：name 恒为 slug（= profile.id）、description = summary、内置标记透传。
        assert_eq!(exchange.name, "pf-1a2b3c");
        assert_eq!(exchange.description, "专注代码评审");
        assert!(!exchange.is_builtin);
        // content 是完整 md：frontmatter name = slug（multica 硬校验规则 2）、description 必填、
        // title 携带 display name（往返键）、id/时间戳/dynamicTemplate 原样保留，正文收尾。
        let document = parse_frontmatter_document(&exchange.content).unwrap();
        assert_eq!(document.fields["name"], "pf-1a2b3c");
        assert_eq!(document.fields["description"], "专注代码评审");
        assert_eq!(document.fields["title"], "评审专家");
        assert_eq!(document.fields["id"], "pf-1a2b3c");
        assert_eq!(document.fields["createdAt"], "2026-10-31 10:00:00");
        assert_eq!(document.fields["updatedAt"], "2026-10-31 11:00:00");
        assert_eq!(document.fields["dynamicTemplate"], "false");
        assert_eq!(document.body, "你是一名评审专家……");
    }

    #[test]
    fn multica_exchange_round_trip_restores_display_fields() {
        let exchange = profile_to_multica_exchange(&exchange_source_profile());
        let (input, _) = multica_exchange_to_profile_input(&exchange, &BTreeSet::new()).unwrap();
        // display name 从 title 还原（不是 slug）、summary 取 wire description、
        // 正文剥离 frontmatter（落库后由本地键重新渲染）、dynamicTemplate 走 frontmatter。
        assert_eq!(input.name, "评审专家");
        assert_eq!(input.summary, "专注代码评审");
        assert_eq!(input.content, "你是一名评审专家……");
        assert!(!input.dynamic_template);
    }

    #[test]
    fn multica_exchange_round_trip_preserves_dynamic_template() {
        let mut profile = exchange_source_profile();
        profile.dynamic_template = true;
        let exchange = profile_to_multica_exchange(&profile);
        assert_eq!(
            parse_frontmatter_document(&exchange.content)
                .unwrap()
                .fields["dynamicTemplate"],
            "true"
        );
        let (input, _) = multica_exchange_to_profile_input(&exchange, &BTreeSet::new()).unwrap();
        assert!(input.dynamic_template);
    }

    #[test]
    fn multica_exchange_to_profile_input_falls_back_for_third_party_documents() {
        // 第三方上传物（无 title、frontmatter name = slug、wire description 缺省、fence 后带
        // 规范示例的空行）：display name 回退 frontmatter name（= slug），summary 回退
        // frontmatter description，框架换行被归一。
        let exchange = MulticaRoleExchange {
            name: "pf-third-party".to_string(),
            description: String::new(),
            content: "---\nname: pf-third-party\ndescription: 第三方角色\n---\n\nbody".to_string(),
            is_builtin: false,
        };
        let (input, _) = multica_exchange_to_profile_input(&exchange, &BTreeSet::new()).unwrap();
        assert_eq!(input.name, "pf-third-party");
        assert_eq!(input.summary, "第三方角色");
        assert_eq!(input.content, "body");
    }

    #[test]
    fn multica_exchange_to_profile_input_copies_on_name_conflict() {
        // 与既有角色重名 → 改名拷贝（-{n} 后缀，与文件夹导入同策略），绝不覆盖。
        let exchange = profile_to_multica_exchange(&exchange_source_profile());
        let used: BTreeSet<String> = ["评审专家".to_string()].into_iter().collect();
        let (input, outcome) = multica_exchange_to_profile_input(&exchange, &used).unwrap();
        assert_eq!(input.name, "评审专家-2");
        // #6 安装回报：落库形态必须可区分（multica 反馈 P3——服务端无法从 id/名称兜底
        // 判断「装了副本」还是「全新安装」）。
        assert_eq!(outcome, MulticaInstallOutcome::RenamedCopy);
        // 无重名 → 全新落库。
        let (fresh, outcome) =
            multica_exchange_to_profile_input(&exchange, &BTreeSet::new()).unwrap();
        assert_eq!(fresh.name, "评审专家");
        assert_eq!(outcome, MulticaInstallOutcome::Created);
    }

    #[test]
    fn multica_exchange_to_profile_input_downgrades_broken_dynamic_template() {
        // dynamicTemplate: true 但正文模板在 strict 渲染下不过 → 降级 false（与导入同策略）。
        let exchange = MulticaRoleExchange {
            name: "pf-broken-template".to_string(),
            description: "d".to_string(),
            content:
                "---\nname: pf-broken-template\ndynamicTemplate: true\n---\n\n{{ 未定义变量 }}"
                    .to_string(),
            is_builtin: false,
        };
        let (input, _) = multica_exchange_to_profile_input(&exchange, &BTreeSet::new()).unwrap();
        assert!(!input.dynamic_template);
    }

    #[test]
    fn multica_exchange_to_profile_input_rejects_invalid_document() {
        // frontmatter 块未闭合 → 转换失败（工单按 failed 上报）。
        let exchange = MulticaRoleExchange {
            name: "pf-bad".to_string(),
            description: "d".to_string(),
            content: "---\nname: pf-bad\nbody without closing fence".to_string(),
            is_builtin: false,
        };
        assert!(multica_exchange_to_profile_input(&exchange, &BTreeSet::new()).is_err());
    }
}
