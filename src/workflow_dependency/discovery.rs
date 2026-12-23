//! Request-local Forge dependency graph. Only the backend's selected installation supplies
//! locators. References never trigger inventory scans, model calls, tools or network I/O.
use super::{
    DependencyCandidate, DependencyError, DependencyKind as Kind, DependencyStatus as Status,
    resources,
};
use crate::{
    app::forge_service::{ForgeMaterialUnavailable, ForgePackageLimit},
    skill::{
        SKILL_BUNDLE_MAX_FILE_BYTES,
        claude_plugin::{
            ClaudePluginAsset, ClaudePluginAssetKind, InlineLookup, InstalledPlugin, PackageBudget,
            open_canonical_dir,
        },
        runtime::{open_relative, validate_component},
    },
    storage::GoldBandPaths,
};
use anyhow::{Result, ensure};
use camino::Utf8Path;
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Read,
    time::{Duration, Instant},
};

const MAX_CANDIDATES: usize = 128;
const MAX_METADATA: usize = 32 * 1024;
const MAX_EDGES: usize = 1024;
pub(crate) const MAX_REFERENCE_BYTES: usize = 1024;
pub(crate) const MAX_PATH_COMPONENTS: usize = 16;
const MAX_DEPTH: usize = 8;
const TIME_LIMIT: Duration = Duration::from_secs(15);
const UNKNOWN: &str = "unknown";
const PLUGIN_ROOTS: &[&str] = &[
    "${CLAUDE_PLUGIN_ROOT}/",
    "$CLAUDE_PLUGIN_ROOT/",
    "${CODEBUDDY_PLUGIN_ROOT}/",
    "$CODEBUDDY_PLUGIN_ROOT/",
];
const SKILL_ROOTS: &[&str] = &["${CLAUDE_SKILL_DIR}/", "$CLAUDE_SKILL_DIR/"];

fn rooted_reference<'a>(target: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes
        .iter()
        .find_map(|prefix| target.strip_prefix(prefix))
}

#[derive(Default)]
pub(crate) struct Discovery {
    candidates: Vec<DependencyCandidate>,
    files: Vec<(usize, String)>,
    edges: usize,
    started: Option<Instant>,
}

/// Denials apply to every selected source that resolves under the same installation.
#[derive(Default)]
pub(crate) struct Exclusions(BTreeMap<camino::Utf8PathBuf, BTreeSet<String>>);

impl Exclusions {
    pub(crate) fn register(
        &mut self,
        plugin: &InstalledPlugin,
        ids: &BTreeSet<&str>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let root = Utf8Path::new(&plugin.install_path);
        let canonical = root
            .canonicalize_utf8()
            .map_err(|_| ForgeMaterialUnavailable)?;
        let excluded = self.0.entry(canonical).or_default();
        for asset in plugin
            .assets
            .iter()
            .filter(|a| a.path.is_some() && ids.contains(a.asset_id.as_str()))
        {
            excluded.insert(definition_key(&location(root, asset)?));
        }
        Ok(())
    }

    pub(crate) fn blocks(&self, path: &Utf8Path) -> bool {
        self.0.iter().any(|(root, excluded)| {
            path.strip_prefix(root).is_ok_and(|suffix| {
                excluded.contains(&definition_key(
                    &suffix.as_str().replace(std::path::MAIN_SEPARATOR, "/"),
                ))
            })
        })
    }
}

impl Discovery {
    pub(crate) fn freeze(
        self,
        paths: &GoldBandPaths,
        task_id: &str,
    ) -> Result<Vec<DependencyCandidate>> {
        if !self.candidates.is_empty() {
            ensure!(
                serde_json::to_vec(&self.candidates)?.len() <= MAX_METADATA,
                DependencyError::Limit
            );
            resources::protect_feedback(paths, task_id)?;
        }
        if !self.files.is_empty() {
            resources::stage_all(
                paths,
                task_id,
                self.files
                    .iter()
                    .map(|(i, text)| (&self.candidates[*i], text.as_bytes())),
            )?;
        }
        Ok(self.candidates)
    }

    pub(crate) fn standalone(
        &mut self,
        id: &str,
        name: &str,
        text: &str,
        root: Option<&Utf8Path>,
        declarations: Option<&str>,
        excluded: &Exclusions,
        budget: &PackageBudget,
    ) -> Result<()> {
        // The complete standalone file was charged before reading its body.
        let mut scope = Scope::new(id, name, root, budget);
        let mut pending = VecDeque::new();
        let origin = ReferenceOrigin {
            path: "SKILL.md",
            via: name,
            depth: 1,
            skill_dir: root.map(|_| ""),
        };
        self.scan(text, origin, &scope, &mut pending, root.is_none())?;
        if let Some(tools) = declarations {
            self.scan(tools, origin, &scope, &mut pending, true)?;
        }
        self.follow(&mut scope, pending, excluded)
    }

    fn check(&mut self) -> Result<()> {
        ensure!(
            self.started.get_or_insert_with(Instant::now).elapsed() < TIME_LIMIT,
            DependencyError::Limit
        );
        Ok(())
    }
}

fn asset_kind(asset: &ClaudePluginAsset) -> Kind {
    match asset.kind {
        ClaudePluginAssetKind::Command => Kind::Command,
        ClaudePluginAssetKind::Agent => Kind::Agent,
        ClaudePluginAssetKind::Skill => Kind::Skill,
    }
}

fn location(root: &Utf8Path, asset: &ClaudePluginAsset) -> Result<String> {
    let Some(path) = &asset.path else {
        return Ok(format!(":inline:{}", asset.asset_id));
    };
    let rel = Utf8Path::new(path)
        .strip_prefix(root)
        .map_err(|_| ForgeMaterialUnavailable)?;
    let rel = if asset.kind == ClaudePluginAssetKind::Skill {
        rel.join("SKILL.md")
    } else {
        rel.to_owned()
    };
    let rel = rel.as_str().replace(std::path::MAIN_SEPARATOR, "/");
    normalize("", &rel).ok_or_else(|| ForgeMaterialUnavailable.into())
}

// Declared aliases and exclusions must agree across case- and normalization-
// insensitive volumes. Never use this comparison key as a filesystem path.
fn definition_key(path: &str) -> String {
    if path.is_ascii() {
        return path.to_ascii_uppercase();
    }
    icu_normalizer::ComposingNormalizer::new_nfc()
        .normalize(&path.to_uppercase())
        .into_owned()
}

/// One portable locator per file, regardless of alias count. Selected source bytes are
/// reused if another root links to them. A missing or conflicting locator never falls back
/// to a frontmatter display name, another installation, or a guessed file extension.
struct Definition {
    path: String,
    kind: Kind,
    raw: Option<String>,
    inline_name: Option<String>,
    selected: bool,
    excluded: bool,
    ambiguous: bool,
}

struct Scope<'a> {
    id: &'a str,
    name: &'a str,
    base: Option<&'a Utf8Path>,
    root: Option<&'a Utf8Path>,
    dir: Option<cap_std::fs::Dir>,
    opened: BTreeSet<(u64, u64)>,
    inline: Option<InlineLookup>,
    budget: &'a PackageBudget,
    definitions: BTreeMap<String, Definition>,
    names: BTreeMap<(ClaudePluginAssetKind, String), Option<String>>,
}

impl<'a> Scope<'a> {
    fn new(
        id: &'a str,
        name: &'a str,
        root: Option<&'a Utf8Path>,
        budget: &'a PackageBudget,
    ) -> Self {
        Self {
            id,
            name,
            base: root,
            root,
            dir: None,
            opened: BTreeSet::new(),
            inline: None,
            budget,
            definitions: BTreeMap::new(),
            names: BTreeMap::new(),
        }
    }

    fn open(&mut self, path: &str) -> Option<std::fs::File> {
        if self.dir.is_none() {
            // A failed root check also belongs to this snapshot: never retry per edge.
            self.dir = Some(open_canonical_dir(self.root.take()?)?);
        }
        open_relative(self.dir.as_ref()?, Utf8Path::new(path)).ok()
    }

    fn load(&mut self, path: &str) -> Result<Option<String>> {
        let Some(file) = self.open(path) else {
            return Ok(None);
        };
        let Ok((identity, len)) = file_identity_and_len(&file) else {
            return Ok(None);
        };
        // Exact references and declared aliases already reuse one read. Two remaining
        // spellings for the same opened file are a locator conflict, not a second resource.
        ensure!(self.opened.insert(identity), ForgeMaterialUnavailable);
        if len > SKILL_BUNDLE_MAX_FILE_BYTES {
            return Ok(None);
        }
        ensure!(self.budget.charge(len), ForgePackageLimit);
        if !self.budget.with_body {
            return Ok(Some(String::new()));
        }
        let mut raw = String::new();
        if file.take(len + 1).read_to_string(&mut raw).is_err()
            || raw.len() as u64 != len
            || raw.contains('\0')
        {
            return Ok(None);
        }
        Ok(Some(raw))
    }
}

/// Compare only handles opened through the pinned root. The filesystem identity is local
/// to this read, never part of the portable candidate ID or persisted metadata.
fn file_identity_and_len(file: &std::fs::File) -> std::io::Result<((u64, u64), u64)> {
    #[cfg(windows)]
    {
        let info = winapi_util::file::information(file)?;
        Ok((
            (info.volume_serial_number(), info.file_index()),
            info.file_size(),
        ))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let info = file.metadata()?;
        Ok(((info.dev(), info.ino()), info.len()))
    }
}

/// Complete the already batched selection. Apply path-level exclusions before decoding
/// Claude definitions, rendering material, or walking any references. Buddy's inventory
/// identity already includes the raw bytes; never reopen those to derive another snapshot.
pub(crate) fn prepare_plugin(
    plugin: &mut InstalledPlugin,
    excluded: Option<&BTreeSet<&str>>,
    selected: impl Fn(&str) -> bool,
    blocked: &Exclusions,
    budget: &PackageBudget,
    discovery: Option<&mut Discovery>,
) -> Result<()> {
    // Buddy revisions and selected inline commands are charged at collection.
    let prepaid = plugin.definition_only();
    let root = Utf8Path::new(&plugin.install_path);
    let canonical = if blocked.0.is_empty() {
        None
    } else {
        Some(
            root.canonicalize_utf8()
                .map_err(|_| ForgeMaterialUnavailable)?,
        )
    };
    let mut scope = Scope::new(&plugin.plugin_id, &plugin.name, Some(root), budget);
    // Canonical location is only a denial comparison. Never grant read authority
    // by replacing the configured path in the no-follow opener with its target.
    scope.base = Some(canonical.as_deref().unwrap_or(root));
    scope.inline = plugin
        .material_manifest
        .as_mut()
        .and_then(|m| m.inline.take());
    let mut keys = Vec::with_capacity(plugin.assets.len());
    let mut ids = BTreeSet::new();
    for asset in &mut plugin.assets {
        ensure!(ids.insert(asset.asset_id.clone()), ForgeMaterialUnavailable);
        let path = match location(root, asset) {
            Ok(path) => path,
            Err(_) if excluded.is_none() && !selected(&asset.asset_id) => {
                scope
                    .names
                    .insert((asset.kind, asset.reference_name.clone()), None);
                keys.push(None);
                continue;
            }
            Err(error) => return Err(error),
        };
        let key = definition_key(&path);
        let kind = asset_kind(asset);
        let def = scope
            .definitions
            .entry(key.clone())
            .or_insert_with(|| Definition {
                path: path.clone(),
                kind,
                raw: None,
                inline_name: asset.path.is_none().then(|| asset.reference_name.clone()),
                selected: false,
                excluded: false,
                ambiguous: false,
            });
        def.ambiguous |= def.path != path || def.kind != kind;
        def.excluded |= excluded.is_some_and(|blocked| blocked.contains(asset.asset_id.as_str()));
        def.selected |= excluded.is_some() || selected(&asset.asset_id);
        if asset.content.is_some() {
            def.raw = asset.content.take();
        }
        scope
            .names
            .entry((asset.kind, asset.reference_name.clone()))
            .and_modify(|current| {
                if current.as_ref() != Some(&key) {
                    *current = None;
                }
            })
            .or_insert_with(|| Some(key.clone()));
        keys.push(Some(key));
    }
    ensure!(
        excluded.is_none_or(|blocked| blocked.iter().all(|id| ids.contains(*id))),
        ForgeMaterialUnavailable
    );
    let mut pending = VecDeque::new();
    let mut discovery = discovery;
    if let Some(scan) = discovery.as_deref_mut() {
        scan.declarations(plugin, &mut pending)?;
    }
    let mut prepared: Vec<ClaudePluginAsset> = Vec::new();
    let mut hydrated = BTreeMap::new();
    for (mut asset, key) in std::mem::take(&mut plugin.assets).into_iter().zip(keys) {
        let Some(key) = key else { continue };
        let def = &scope.definitions[&key];
        if def.excluded {
            // Keep the IDs for the package selection's completeness check, never their content.
            if excluded.is_some_and(|blocked| blocked.contains(asset.asset_id.as_str())) {
                prepared.push(asset);
            }
            continue;
        }
        if excluded.is_none() && !selected(&asset.asset_id) {
            continue;
        }
        ensure!(!def.ambiguous, ForgeMaterialUnavailable);
        ensure!(
            asset.path.is_none()
                || canonical
                    .as_ref()
                    .is_none_or(|r| !blocked.blocks(&r.join(&def.path))),
            ForgeMaterialUnavailable
        );
        let path = def.path.clone();
        if def.inline_name.is_none() {
            if let Some(raw) = &def.raw {
                if !prepaid {
                    ensure!(budget.charge(raw.len() as u64), ForgePackageLimit);
                }
            } else {
                let raw = scope.load(&path)?.ok_or(ForgeMaterialUnavailable)?;
                scope.definitions.get_mut(&key).unwrap().raw = Some(raw);
            }
        }
        if budget.with_body {
            if let Some(&index) = hydrated.get(&key) {
                // Alias headings remain distinct; count their rendered bytes but never parse twice.
                let original: &ClaudePluginAsset = &prepared[index];
                asset.description.clone_from(&original.description);
                asset.content.clone_from(&original.content);
                prepared.push(asset);
                continue;
            }
            hydrated.insert(key.clone(), prepared.len());
            let raw = scope.definitions[&key]
                .raw
                .as_deref()
                .ok_or(ForgeMaterialUnavailable)?;
            if let Some(scan) = discovery.as_deref_mut() {
                let origin = ReferenceOrigin {
                    path: &path,
                    via: &asset.reference_name,
                    depth: 1,
                    skill_dir: (asset.kind == ClaudePluginAssetKind::Skill)
                        .then(|| parent_dir(&path)),
                };
                scan.scan(raw, origin, &scope, &mut pending, false)?;
            }
            if asset.path.is_some() {
                let (name, description, body) =
                    crate::skill::claude_plugin::markdown_fields(raw, &asset.name);
                let alias = asset.kind == ClaudePluginAssetKind::Command
                    && plugin.material_manifest.as_ref().is_some_and(|m| m.aliases);
                if !alias {
                    asset.name = name;
                }
                asset.description = description;
                asset.content = Some(body);
            } else {
                asset.content = Some(raw.to_owned());
            }
        }
        prepared.push(asset);
    }
    plugin.assets = prepared;
    if let Some(scan) = discovery {
        scan.follow(&mut scope, pending, blocked)?;
    }
    Ok(())
}

/// Normalise relative traversal lexically *before* touching the filesystem. Do not accept
/// device names, 8.3 aliases, ADS, hidden config, encoded separators or interpolation.
fn normalize(base: &str, value: &str) -> Option<String> {
    if value.is_empty()
        || value.len() > 1024
        || value.contains(['\\', '%', '$', '{', '}', '`', '#'])
    {
        return None;
    }
    let mut parts: Vec<_> = base.split('/').filter(|s| !s.is_empty()).collect();
    for part in value.split('/') {
        match part {
            "." => continue,
            ".." => {
                parts.pop()?;
            }
            _ => {
                if part.starts_with('.') || part.len() > 255 || parts.len() >= MAX_PATH_COMPONENTS {
                    return None;
                }
                validate_component(part).ok()?;
                parts.push(part);
            }
        }
    }
    let path = parts.join("/");
    (!path.is_empty() && path.len() <= 1024).then_some(path)
}

fn label(value: &str) -> &str {
    let value = value.trim();
    if !value.is_empty()
        && value.len() <= 256
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || " ._-+:".contains(c))
    {
        value
    } else {
        UNKNOWN
    }
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

#[derive(Clone, Copy)]
struct ReferenceOrigin<'a> {
    path: &'a str,
    via: &'a str,
    depth: usize,
    /// Installation-relative directory of the Skill that supplied this text, never an environment lookup.
    skill_dir: Option<&'a str>,
}

struct Edge {
    kind: Option<Kind>,
    target: String,
    base: String,
    skill_dir: Option<String>,
    via: String,
    depth: usize,
}

fn typed(token: &str) -> Option<(Kind, &str)> {
    if token.starts_with("mcp__") {
        return Some((Kind::Mcp, token));
    }
    let (kind, name) = token.split_once(':')?;
    let kind = match kind {
        "command" => Kind::Command,
        "skill" => Kind::Skill,
        "agent" => Kind::Agent,
        "cli" => Kind::Cli,
        "mcp" => Kind::Mcp,
        "hook" => Kind::Hook,
        "document" => Kind::Document,
        "template" => Kind::Template,
        "script" => Kind::Script,
        _ => return None,
    };
    (!name.is_empty()).then_some((kind, name))
}

fn file_kind(path: &str) -> Option<Kind> {
    let path_ref = Utf8Path::new(path);
    // Installation and host configuration are declarations, never ordinary attachments.
    if matches!(
        path_ref.file_name()?.to_ascii_lowercase().as_str(),
        "hooks.json"
            | "mcp.json"
            | "plugin.json"
            | "settings.json"
            | "credentials.json"
            | "auth.json"
    ) {
        return None;
    }
    let extension = path_ref.extension()?.to_ascii_lowercase();
    match extension.as_str() {
        "py" | "js" | "cjs" | "mjs" | "ts" | "sh" | "ps1" | "rb" | "bash" | "cmd" | "bat" => {
            Some(Kind::Script)
        }
        "tmpl" | "tpl" | "hbs" | "j2" | "jinja" | "jinja2" | "mustache" => Some(Kind::Template),
        "md" | "markdown" | "txt" | "csv" | "json" | "yaml" | "yml" => Some(
            if path.split('/').any(|s| s.eq_ignore_ascii_case("templates")) {
                Kind::Template
            } else {
                Kind::Document
            },
        ),
        _ => None,
    }
}

/// Only known host locators disappear from review. The separate `file_kind`
/// read restrictions still apply to identically named files at other locations.
fn host_configuration(path: &str) -> bool {
    const HOST_FILES: &[&str] = &[
        "mcp.json",
        ".mcp.json",
        "hooks.json",
        "plugin.json",
        "hooks/hooks.json",
        ".claude/settings.json",
        ".claude/settings.local.json",
        ".claude-plugin/plugin.json",
        ".codebuddy-plugin/plugin.json",
        ".workbuddy-plugin/plugin.json",
    ];
    HOST_FILES
        .iter()
        .any(|file| path.eq_ignore_ascii_case(file))
}

/// Normalize-rejected spellings (hidden or manifest dot-directories, escaped
/// roots) cannot be declared definitions; classify the raw shape so host
/// wiring is dropped from candidates before it can surface as a todo item.
fn raw_host_configuration(value: &str) -> bool {
    let mut rest = rooted_reference(value, PLUGIN_ROOTS)
        .or_else(|| rooted_reference(value, SKILL_ROOTS))
        .unwrap_or(value);
    while let Some(stripped) = rest.strip_prefix("./").or_else(|| rest.strip_prefix("../")) {
        rest = stripped;
    }
    host_configuration(rest)
}

impl Discovery {
    fn queue(
        &mut self,
        pending: &mut VecDeque<Edge>,
        kind: Option<Kind>,
        target: &str,
        origin: ReferenceOrigin<'_>,
    ) -> Result<()> {
        self.edges += 1;
        ensure!(
            self.edges <= MAX_EDGES && target.len() <= MAX_REFERENCE_BYTES,
            DependencyError::Limit
        );
        pending.push_back(Edge {
            kind,
            target: target.to_owned(),
            base: parent_dir(origin.path).to_owned(),
            skill_dir: origin.skill_dir.map(str::to_owned),
            via: label(origin.via).to_owned(),
            depth: origin.depth,
        });
        Ok(())
    }

    fn declarations(
        &mut self,
        plugin: &InstalledPlugin,
        pending: &mut VecDeque<Edge>,
    ) -> Result<()> {
        // Never parse server launchers, environment maps or hook commands as resources.
        // A configuration file or dynamic declaration provides no verified server identity.
        let manifest = plugin.material_manifest.as_ref();
        let origin = ReferenceOrigin {
            path: "",
            via: "manifest",
            depth: 1,
            skill_dir: None,
        };
        if plugin.has_hooks {
            self.queue(pending, Some(Kind::Hook), "hooks", origin)?;
        }
        if let Some(manifest) = manifest {
            for (names, kind) in [
                (&manifest.mcp_servers, Kind::Mcp),
                (&manifest.cli, Kind::Cli),
            ] {
                ensure!(
                    names.len() <= crate::skill::SKILL_BUNDLE_MAX_FILES,
                    DependencyError::Limit
                );
                for name in names {
                    self.queue(pending, Some(kind), name, origin)?;
                }
            }
        }
        if plugin.has_mcp_servers && manifest.is_none_or(|m| m.mcp_servers.is_empty()) {
            self.queue(pending, Some(Kind::Mcp), "", origin)?;
        }
        Ok(())
    }

    fn scan(
        &mut self,
        text: &str,
        origin: ReferenceOrigin<'_>,
        scope: &Scope<'_>,
        pending: &mut VecDeque<Edge>,
        external_only: bool,
    ) -> Result<()> {
        self.check()?;
        // Fast negative path for large definitions without any reference syntax.
        if !text.contains(['/', ':', '[', '`', '_']) {
            return Ok(());
        }
        let mut link = false;
        let mut example = false;
        for event in Parser::new(text) {
            match event {
                Event::Start(Tag::CodeBlock(kind)) => {
                    example = !matches!(kind, CodeBlockKind::Fenced(info) if matches!(info.split_whitespace().next(), Some("sh" | "bash" | "shell" | "zsh" | "powershell" | "ps1" | "cmd" | "bat")));
                }
                Event::End(TagEnd::CodeBlock) => example = false,
                Event::Start(Tag::Link { dest_url, .. }) => {
                    link = true;
                    let dest = dest_url.as_ref();
                    if let Some((kind, target)) = typed(dest) {
                        if !external_only || matches!(kind, Kind::Cli | Kind::Mcp | Kind::Hook) {
                            self.queue(pending, Some(kind), target, origin)?;
                        }
                    } else if !external_only
                        && !dest.starts_with(['#', '?'])
                        && !dest.starts_with("https://")
                        && !dest.starts_with("http://")
                        && !dest.starts_with("mailto:")
                    {
                        self.queue(pending, None, dest, origin)?;
                    }
                }
                Event::End(pulldown_cmark::TagEnd::Link) => link = false,
                Event::Text(content) | Event::Code(content) if !link && !example => {
                    for token in
                        content.split(|c: char| c.is_whitespace() || ",;，；。()[]\"'".contains(c))
                    {
                        let token = token.trim_end_matches(['.', '!', '?']);
                        if let Some((kind, target)) = typed(token) {
                            if !external_only || matches!(kind, Kind::Cli | Kind::Mcp | Kind::Hook)
                            {
                                self.queue(pending, Some(kind), target, origin)?;
                            }
                        } else if !external_only {
                            if let Some(name) = token
                                .strip_prefix('/')
                                .filter(|s| !s.is_empty() && !s.contains('/'))
                            {
                                // A bare slash can name host UI rather than a package dependency.
                                // Explicit command:name and qualified aliases still report missing targets.
                                if name.contains(':')
                                    || scope.names.contains_key(&(
                                        ClaudePluginAssetKind::Command,
                                        name.to_owned(),
                                    ))
                                {
                                    self.queue(pending, Some(Kind::Command), name, origin)?;
                                }
                            } else if token.starts_with("./")
                                || token.starts_with("../")
                                || rooted_reference(token, PLUGIN_ROOTS).is_some()
                                || rooted_reference(token, SKILL_ROOTS).is_some()
                                || (token.contains('/')
                                    && !token.contains(['=', '~', '<', '>'])
                                    && file_kind(token).is_some()
                                    && normalize("", token).is_some())
                            {
                                self.queue(pending, None, token, origin)?;
                            }
                        }
                    }
                }
                _ => (),
            }
        }
        Ok(())
    }

    fn follow(
        &mut self,
        scope: &mut Scope<'_>,
        mut pending: VecDeque<Edge>,
        blocked: &Exclusions,
    ) -> Result<()> {
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        while let Some(edge) = pending.pop_front() {
            self.check()?;
            // Host configuration is an environment declaration: no candidate, no read.
            let Some(Target {
                key,
                kind,
                name,
                mut status,
                mut path,
            }) = scope.resolve(&edge)
            else {
                continue;
            };
            if !blocked.0.is_empty()
                && let (Some(base), Some(rel)) = (scope.base, &path)
                && blocked.blocks(&base.join(rel))
            {
                status = Status::Excluded;
                path = None;
            }
            if let Some(&index) = seen.get(&key) {
                let via = &mut self.candidates[index].via;
                if !via.contains(&edge.via) {
                    via.push(edge.via);
                }
                continue;
            }
            let index = self.candidates.len();
            ensure!(
                edge.depth <= MAX_DEPTH && index < MAX_CANDIDATES,
                DependencyError::Limit
            );
            let id = blake3::hash(&serde_json::to_vec(&(scope.id, &key, kind))?)
                .to_hex()
                .to_string();
            let mut digest = None;
            if let Some(path) = path {
                let def = scope.definitions.get_mut(&key);
                let selected = def.as_ref().is_some_and(|def| def.selected);
                let raw = match def {
                    Some(d) if d.raw.is_some() => d.raw.take(),
                    Some(Definition {
                        inline_name: Some(command),
                        ..
                    }) => {
                        let text = scope
                            .inline
                            .as_mut()
                            .and_then(|source| source.content(command))
                            .ok_or(ForgeMaterialUnavailable)?;
                        ensure!(
                            scope.budget.charge_file(text.len() as u64),
                            ForgePackageLimit
                        );
                        Some(text.to_owned())
                    }
                    _ => scope.load(&path)?,
                };
                if let Some(raw) =
                    raw.filter(|text| !text.trim().is_empty() && !text.contains('\0'))
                {
                    if !selected && kind != Kind::Script {
                        let skill_dir = if kind == Kind::Skill {
                            Some(parent_dir(&path))
                        } else {
                            edge.skill_dir
                                .as_deref()
                                .filter(|dir| Utf8Path::new(&path).starts_with(dir))
                        };
                        self.scan(
                            &raw,
                            ReferenceOrigin {
                                path: &path,
                                via: &name,
                                depth: edge.depth + 1,
                                skill_dir,
                            },
                            scope,
                            &mut pending,
                            false,
                        )?;
                    }
                    digest = Some(blake3::hash(raw.as_bytes()).to_hex().to_string());
                    self.files.push((index, raw));
                    status = Status::Available;
                }
            }
            seen.insert(key, index);
            self.candidates.push(DependencyCandidate {
                id,
                kind,
                name,
                source: label(scope.name).to_owned(),
                status,
                digest,
                via: vec![edge.via],
            });
        }
        Ok(())
    }
}

struct Target {
    key: String,
    kind: Kind,
    name: String,
    status: Status,
    /// Only a vetted local locator is eligible for a read.
    path: Option<String>,
}

impl Scope<'_> {
    /// `None` drops a host-configuration reference before it can become a
    /// candidate or trigger a read.
    fn resolve(&self, edge: &Edge) -> Option<Target> {
        let raw = edge.target.as_str();
        let unresolved = |kind: Kind, status: Status| {
            Some(Target {
                key: format!(":{kind:?}:{raw}"),
                kind,
                name: if status == Status::Unsupported && kind != Kind::Hook {
                    UNKNOWN.to_owned()
                } else {
                    label(raw).to_owned()
                },
                status,
                path: None,
            })
        };
        let (key, path) = match edge.kind {
            Some(kind @ (Kind::Cli | Kind::Mcp | Kind::Hook)) => {
                let valid = !raw.is_empty()
                    && raw.len() <= 256
                    && raw
                        .chars()
                        .all(|c| c.is_alphanumeric() || "._-".contains(c));
                let status = if valid && kind != Kind::Hook {
                    Status::External
                } else {
                    Status::Unsupported
                };
                return unresolved(kind, status);
            }
            Some(kind @ (Kind::Command | Kind::Agent | Kind::Skill)) => {
                let name = match raw.split_once(':') {
                    Some((plugin, name)) if plugin == self.name => name,
                    Some(_) => return unresolved(kind, Status::Unavailable),
                    None => raw,
                };
                if normalize("", name).as_deref() != Some(name) {
                    return unresolved(kind, Status::Unsupported);
                }
                let asset_kind = match kind {
                    Kind::Skill => ClaudePluginAssetKind::Skill,
                    Kind::Agent => ClaudePluginAssetKind::Agent,
                    _ => ClaudePluginAssetKind::Command,
                };
                match self.names.get(&(asset_kind, name.to_owned())) {
                    Some(Some(key)) => (key.clone(), self.definitions[key].path.clone()),
                    Some(None) => return unresolved(kind, Status::Ambiguous),
                    None => return unresolved(kind, Status::Unavailable),
                }
            }
            _ => {
                let value = raw.split('#').next().unwrap_or_default();
                let relative = if let Some(suffix) = rooted_reference(value, SKILL_ROOTS) {
                    // Normalize inside the owning Skill first. `..` must not escape into a sibling.
                    edge.skill_dir
                        .as_deref()
                        .and_then(|dir| normalize("", suffix).and_then(|rel| normalize(dir, &rel)))
                } else if let Some(suffix) = rooted_reference(value, PLUGIN_ROOTS) {
                    normalize("", suffix)
                } else {
                    normalize(&edge.base, value)
                };
                if relative.is_none() && raw_host_configuration(value) {
                    return None;
                }
                let Some(path) = relative else {
                    return unresolved(
                        edge.kind
                            .or_else(|| file_kind(value))
                            .unwrap_or(Kind::Document),
                        Status::Unsupported,
                    );
                };
                (definition_key(&path), path)
            }
        };
        if self.definitions.get(&key).is_none() && host_configuration(&path) {
            return None;
        }
        let def = self.definitions.get(&key);
        let inferred = file_kind(&path);
        let kind = def
            .map(|def| def.kind)
            .or(inferred)
            .or(edge.kind)
            .unwrap_or(Kind::Document);
        let name = if path.starts_with(":inline:") {
            raw.rsplit(':').next().unwrap_or(raw)
        } else if kind == Kind::Skill {
            Utf8Path::new(&path)
                .parent()
                .and_then(Utf8Path::file_name)
                .unwrap_or("SKILL.md")
        } else {
            Utf8Path::new(&path).file_name().unwrap_or(UNKNOWN)
        };
        let mut target = Target {
            // Folding protects declared definitions and their exclusions. For ordinary
            // attachments it cannot establish identity: even Unicode expansions collide.
            key: if def.is_some() { key } else { path.clone() },
            kind,
            name: label(name).to_owned(),
            status: Status::Unavailable,
            path: None,
        };
        if def.is_some_and(|d| d.excluded) {
            target.status = Status::Excluded;
        } else if def.is_some_and(|d| d.ambiguous || d.path != path) {
            // An invalid edge cannot inherit an exact reference's digest, nor
            // suppress that reference when the invalid spelling appears first.
            target.key = format!(":ambiguous:{path}");
            target.status = Status::Ambiguous;
        } else if def.is_none() && inferred.is_none()
            || edge.kind.is_some_and(|claimed| claimed != kind)
        {
            target.key = format!(":unsupported:{path}");
            target.status = Status::Unsupported;
        } else {
            target.path = Some(path);
        }
        Some(target)
    }
}
