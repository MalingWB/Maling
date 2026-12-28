export type ColorSchemePreference = 'system' | 'light' | 'dark';
export type ResolvedColorScheme = Exclude<ColorSchemePreference, 'system'>;
export type VisualQuality = 'full' | 'performance';
export interface AppearancePreference {
  schemaVersion: 2;
  themeId: string;
  colorScheme: ColorSchemePreference;
  visualQualityByTheme: Record<string, VisualQuality>;
}
export type FontStackPreference = { source: 'theme' } | { source: 'custom'; families: string[] };
export type FontSizePreference = { source: 'theme' } | { source: 'custom'; px: number };
export type AvatarPreference = { source: 'theme' } | { source: 'user'; assetId: string };
export type AvatarShapePreference = { source: 'theme' } | { source: 'custom'; value: AvatarShape };
/**
 * Wallpaper source per color scheme. `theme` inherits the theme's default
 * slot assignment; an optional `assetId` pins one theme-declared wallpaper
 * across all slots (slot styling stays with the theme). `user` references an
 * imported asset; `none` explicitly renders no wallpaper at all.
 */
export type WallpaperImagePreference =
  | { source: 'theme'; assetId?: string }
  | { source: 'user'; assetId: string }
  | { source: 'none' };
/** `cover` fills and crops, `contain` letterboxes with the theme background. */
export type WallpaperFitPreference = 'cover' | 'contain';
/** Session-level turn navigation index entry for the conversation turn rail. */
export interface ConversationTurnIndexEntryVm {
  seq: number;
  timestamp: string;
  /** prompt | tool | compaction | permission */
  kind: 'prompt' | 'tool' | 'compaction' | 'permission';
  promptPreview: string | null;
}
export interface WallpaperSchemePersonalization {
  image: WallpaperImagePreference;
  opacityPercent: number;
  fit?: WallpaperFitPreference;
}
export type WorkflowGraphDirectionPreference = 'auto' | 'horizontal' | 'vertical';
export interface PersonalizationPreference {
  schemaVersion: 5;
  typography: {
    ui: { fontStack: FontStackPreference; fontSize: FontSizePreference };
    editor: { fontStack: FontStackPreference; fontSize: FontSizePreference };
  };
  wallpaper: {
    byColorScheme: Record<ResolvedColorScheme, WallpaperSchemePersonalization>;
  };
  avatars: {
    agent: { image: AvatarPreference; shape: AvatarShapePreference };
    user: { image: AvatarPreference; shape: AvatarShapePreference };
  };
  /** Interface zoom percent applied to the app webviews (50–250, default 100). */
  interfaceZoomPercent: number;
  /** Workflow graph layout direction preference; `auto` follows container aspect. */
  workflowGraphDirection: WorkflowGraphDirectionPreference;
}
export type DesktopLanguage = 'zh-cn' | 'zh-tw' | 'en' | 'ja-jp' | 'ko-kr' | 'pt-br' | 'es';
export type BrowserSearchEngine = 'baidu' | 'google' | 'bing';
export interface BrowserPreferences {
  schemaVersion: 1;
  searchEngine: BrowserSearchEngine;
  openLocalLinksInBrowser: boolean;
  openWebLinksInBrowser: boolean;
}
export type AvatarKind = 'agent' | 'user';
export type AvatarShape = 'circle' | 'square';
export type DesktopPlatform = 'macos' | 'windows' | 'linux' | 'unknown';
export type DesktopWindowFrameStyle = 'native-compositor' | 'app-outline';
export type UpdateCheckStatus = 'idle' | 'checking' | 'available' | 'downloading' | 'ready' | 'not-available' | 'error';

export interface PreferencesVm {
  appearance: AppearancePreference;
  personalization: PersonalizationPreference;
  language: DesktopLanguage;
  useLocalClaude: boolean;
  verboseLogging: boolean;
  browser: BrowserPreferences;
  avatars: AvatarPreferencesVm;
  wallpapers: WallpaperPreferencesVm;
}

export interface WallpaperImageVm {
  id: string;
  imageUrl: string;
  thumbnailUrl: string;
  createdAt: string;
  width: number;
  height: number;
}

export interface WallpaperPreferencesVm {
  recentWallpapers: WallpaperImageVm[];
}

export interface AvatarImageVm {
  id: string;
  dataUrl: string;
  createdAt: string;
}

export interface AvatarProfileVm {
  shape: AvatarShape;
  selectedAvatarId: string | null;
  recentAvatars: AvatarImageVm[];
}

export interface AvatarPreferencesVm {
  agent: AvatarProfileVm;
  user: AvatarProfileVm;
}

export interface SaveDesktopAvatarInput {
  kind: AvatarKind;
  shape: AvatarShape;
  mimeType: string;
  dataBase64: string;
}

export interface LocalClaudeStatusVm {
  found: boolean;
  path?: string | null;
}

export interface UpdaterSettingsVm {
  channel: string;
  builtInUrl: string;
  overrideUrl?: string | null;
  effectiveUrl: string;
  pollIntervalMinutes: number;
}

export interface MetricsSettingsVm {
  enabled: boolean;
  toggleLocked: boolean;
  metricsBaseUrl: string | null;
  heartbeatEndpoint: string | null;
  nodeMetricsEndpoint: string | null;
  apiKeySet: boolean;
}

/// multica 远程工作区引用（绑定列表 ≡ multica 成员资格列表，自动镜像增删，无本地手动入口）。
export interface MulticaWorkspaceRefVm {
  id: string;
  name: string;
  slug: string;
  /// 绑定的执行 provider（multica runtime 行键的一部分，如 "claude-acp"）。
  provider: string;
}

/// 已连接 multica 账号身份（`/api/me`）；仅 UI 展示用，非凭证。
export interface MulticaAccountRefVm {
  name: string | null;
  email: string | null;
}

export interface MulticaSettingsVm {
  bindingGeneration: number;
  /// 仅 getMulticaSettings 提供的只读授权快照；普通设置响应缺省时不代表已获授权。
  authInvalidated?: boolean;
  inaccessibleWorkspaceIds?: string[];
  enabled: boolean;
  toggleLocked: boolean;
  multicaBaseUrl: string | null;
  multicaAppUrl: string | null;
  patSet: boolean;
  daemonIdSet: boolean;
  workspaces: MulticaWorkspaceRefVm[];
  activeWorkspaceId: string | null;
  connected: boolean;
  connectedAccount: MulticaAccountRefVm | null;
  /// 是否存在运行期地址覆盖（desktop_multica_base_url 已设置）；false = 使用渠道编译期默认。
  addressOverrideSet: boolean;
}

export interface MulticaAutoProjectConfigVm {
  workspaceId: string;
  remoteProjectId: string;
  enabled: boolean;
  projectId: string;
  baseBranch: string;
  direct: ConversationDirectConfigVm;
}

export interface MulticaAutoExecuteSettingsVm {
  concurrency: number;
  projects: MulticaAutoProjectConfigVm[];
}

export type RemoteBoardFilter = 'all' | 'queued' | 'running' | 'finished';

export interface RemoteTaskBoardQuery {
  workspaceId: string;
  bindingGeneration: number;
  /// 首屏可省略；组页和组内续读必须沿用原注册实例。
  registrationId?: string;
  filter: RemoteBoardFilter;
  projectId: string | null;
  /// 缺省为全部，null 为未排期；计划 ID 保留原始十进制字符串，不转为 number。
  planId?: string | null;
  search: string;
  cursor: string | null;
  /// null 读取需求页，指定需求时只续读该组的任务。
  issueId: string | null;
}

export interface RemoteBoardTaskVm {
  remoteTaskId: string;
  taskTitle?: string;
  localRun?: ConversationRunLocatorVm & { taskUuid: string };
  localDeliveryRevision?: number;
  autoExecute: boolean | null;
  needsAttention?: boolean;
  isNodeTask?: boolean;
  nodeName: string;
  round: number;
  agentName: string;
  status: string;
}

export interface RemoteTaskGroupVm {
  projectId: string | null;
  autoExecutable: boolean;
  issueId: string;
  issueKey: string | null;
  issueTitle: string;
  issueStatus: string;
  /// 工作空间自定义状态在服务端的显示名；内置状态缺省，由前端按类别翻译。
  issueStatusName?: string;
  projectName: string | null;
  /// 缺省表示计划信息不可用，null 表示未排期。
  planName?: string | null;
  tasks: RemoteBoardTaskVm[];
  nextCursor: string | null;
}

export interface RemoteTaskBoardPageVm {
  execution?: Exclude<RemoteQueueExecution, 'node'>;
  autoNegotiated?: boolean;
  workspaceId: string;
  bindingGeneration: number;
  runtimeId: string;
  registrationId: string;
  groups: RemoteTaskGroupVm[];
  nextCursor: string | null;
}

export interface RemoteTaskOptionsQuery {
  workspaceId: string;
  bindingGeneration: number;
  /// 续页必须沿用原注册实例。
  registrationId?: string;
  /// null 读取远端项目，指定项目时读取该项目的发布计划。
  projectId: string | null;
  cursor: string | null;
}

export interface RemoteTaskOptionsPageVm {
  workspaceId: string;
  bindingGeneration: number;
  registrationId: string;
  projectId: string | null;
  items: { id: string; name: string }[];
  nextCursor: string | null;
}

/// 本机交付分类：待提交、需人工介入。
export type LocalPendingCategory = 'draft' | 'attention';

export interface LocalPendingQuery {
  workspaceId: string;
  bindingGeneration: number;
  category: LocalPendingCategory;
  cursor: string | null;
  /// 首屏可省略；续页（cursor 非 null）由调用方带回上一页的 registrationId
  registrationId?: string;
}

export type LocalPendingState = 'none' | 'sending' | 'accepted' | 'failed' | 'unknown';
export type LocalPendingStep = 'verify' | 'upload' | 'create_defect' | 'conclusion';

/// 提交未完成时记录的停因：code 是停因码，其余字段是它的参数。
export interface DeliveryStopDetail { code: string; [key: string]: unknown }

export type LocalPendingItemVm =
  | {
      kind: 'submission';
      remoteTaskId: string;
      updatedAt: number;
      revision: number;
      state: 'unknown' | 'failed' | 'none';
      /// 当前可提交与能否标记为已在 Multica 处理是两项独立权限。
      resubmittable: boolean;
      canAcknowledge: boolean;
      missingResult?: boolean;
      staleAfterChange: boolean;
      projectId?: string;
      taskId?: string;
      runId?: string;
      step?: LocalPendingStep;
      field?: string;
      ordinal?: number;
      detail?: DeliveryStopDetail;
    }
  | {
      kind: 'corrupt';
      remoteTaskId: string;
      updatedAt: number;
    };

export interface LocalPendingPageVm {
  workspaceId: string;
  bindingGeneration: number;
  runtimeId: string;
  registrationId: string;
  category: LocalPendingCategory;
  items: LocalPendingItemVm[];
  nextCursor: string | null;
}

export type LocalPendingConclusion = 'pass' | 'fail' | 'blocked';
export type LocalPendingDefectSeverity = 'blocker' | 'critical' | 'major' | 'minor' | 'trivial';
export type LocalPendingFoundStage = 'dev' | 'test' | 'regression' | 'production';

export interface LocalPendingAttachmentVm {
  /** The key of the field that references the file; the file's own name when no field does. */
  field: string;
  name: string;
  bytes: number;
  /** The manifest lists the file on its own: no field references it and it is shown by name only. */
  independent: boolean;
  /** The file was uploaded and has a stable download link. An accepted submission recycles the local copy, so this is all that remains. */
  markdownUrl?: string | null;
}

/** A local copy of a delivery file, addressed the way the delivery draft is. */
export interface LocalDeliveryFileRequest {
  locator: RemoteQueueLocator;
  revision: number;
  field: string;
}

export interface LocalDeliveryFileExportRequest extends LocalDeliveryFileRequest {
  destination: string;
}

export interface LocalPendingDefectVm {
  ordinal: number;
  title: string;
  severity: LocalPendingDefectSeverity;
  foundStage: LocalPendingFoundStage;
  /** Evidence supplied by the Agent. */
  description?: string;
}

export type LocalPendingBlockCategory = 'upstream' | 'issue' | 'other';

export interface RemoteQueueLocator {
  workspaceId: string;
  bindingGeneration: number;
  runtimeId: string;
  registrationId: string;
  remoteTaskId: string;
}

/** 领取节点要求的产出字段。 */
export interface RemoteOutputFieldVm {
  key: string;
  name?: string;
  kind: 'number' | 'text' | 'long' | 'enum' | 'date' | 'link' | 'file';
  required: boolean;
}

/** 本机能否执行这条任务；不是 ready 时其余取值说明原因。 */
export type RemoteQueueExecution = 'ready' | 'capability' | 'node' | 'gateway';

export type RemoteIssueLocator = Omit<RemoteQueueLocator, 'remoteTaskId'> & { issueId: string };
export interface RemoteFlowNodeVm {
  id: string;
  name: string;
  state: string;
  round: number;
  held: boolean;
  blockedCategory?: string | null;
  executor?: string | null;
  reason?: string | null;
  instructions?: string | null;
  requireOutput: boolean;
  outputFields: RemoteOutputFieldVm[];
}
export interface RemoteIssueProgressVm extends RemoteIssueLocator { nodes: RemoteFlowNodeVm[] }

export interface RemoteQueuePreviewVm extends RemoteQueueLocator {
  goal: string;
  materials: string[];
  outputFields: RemoteOutputFieldVm[];
  /** 交接说明：服务端下发的节点说明、上游产出和打回原因。 */
  handoff: string | null;
  /** 需求描述原文；预填进编辑区，启动时与领取到的任务正文核对。 */
  content: string;
  execution: RemoteQueueExecution;
}

export interface StartRemoteTaskRequest {
  locator: RemoteQueueLocator;
  /** 预览到的需求描述原文，领取后与任务正文核对。 */
  sourceContent: string;
  input: ConversationCreateInput;
}

export interface LocalRunDeliveryVm {
  locator: RemoteQueueLocator;
  delivery: RemoteDeliveryOutcomeVm | null;
  paused: boolean;
  canContinue: boolean;
  canAbandon: boolean;
  staleAfterChange: boolean;
}

export interface RemoteSubmissionOutcomeVm {
  state: LocalPendingState;
  step?: LocalPendingStep;
  field?: string;
  ordinal?: number;
  detail?: DeliveryStopDetail;
}

/// 执行结果里的交付投影，与核对和写命令返回的稿件同源。
export interface RemoteDeliveryOutcomeVm {
  revision: number;
  conclusion: LocalPendingConclusion | null;
  missingResult: boolean;
  /// 与草稿投影同口径：当前可以发起提交，为 false 时只能查看。
  resubmittable: boolean;
  submission: RemoteSubmissionOutcomeVm;
}

export interface DraftFieldVm {
  key: string;
  name?: string;
  kind: 'number' | 'text' | 'long' | 'enum' | 'date' | 'link' | 'file';
  current?: string | number;
}

/// 较早一次提交已在远端创建的东西。
export type DeliveryCreatedFact = { kind: 'upload'; field: string } | { kind: 'defect'; ordinal: number; title: string };

export interface LocalDeliveryDraftVm {
  remoteTaskId: string;
  staleAfterChange: boolean;
  revision: number;
  missingResult: boolean;
  conclusion: LocalPendingConclusion | null;
  fields: DraftFieldVm[];
  reason?: string;
  note?: string;
  blockCategory?: LocalPendingBlockCategory;
  blockIssueId?: string;
  attachments: LocalPendingAttachmentVm[];
  defects: LocalPendingDefectVm[];
  bugIds: string[];
  bugIdCount: number;
  submission: RemoteSubmissionOutcomeVm;
  created: DeliveryCreatedFact[];
  /// 当前可以发起提交。已受理、发送中、结果不明、已有远端写入或执行已结束时为 false，这份稿只能查看。
  resubmittable: boolean;
}

/// 查看、提交或标记已在 Multica 处理时必须指定当前版本。
export interface LocalDeliveryReviewRequest {
  locator: RemoteQueueLocator;
  revision: number;
}

/** 启动成功：本地运行已登记。执行、交付和失败上报在桌面端继续，结果回到看板的任务行。 */
export interface StartRemoteTaskVm {
  projectId: string;
  taskId: string;
  taskUuid: string | null;
  runId: string;
}

export interface RemoteTaskVm {
  id: string;
  /// issue 中立引用（原 issue_id，adapter 构造时翻译）；无 issue 关联时 null。
  issueRef: string | null;
  status: string;
  workspaceId: string;
  title: string;
  lastActivityAt: string | null;
  /// 本地会话链接：用于回看执行中的 run 或本地历史。
  localTaskId: string | null;
  runId: string | null;
  projectId: string | null;
  /// 直接任务的工作项类型，用于展示徽标。
  kind: string | null;
}

/// For live and history reads, syncComplete=false revokes workspace access to both.
/// Transport failures reject the request instead.
export interface RemoteExecutionSummaryVm {
  bindingGeneration: number;
  workspaceId: string;
  tasks: RemoteTaskVm[];
  syncComplete: boolean;
}

/// multica 被动安装落地事件载荷（M5-cr）：前端按 `assetType`（'workflow' | 'role'）只重拉
/// 对应列表；`installedDisplayName` 是实际落库名（与 multica 网页 toast 同源）。
export interface RuntimeAssetInstalledEventVm {
  assetType: string;
  installedDisplayName: string;
}

/// multica 被动卸载落地事件载荷（M5-cw，与安装事件对称的本地反馈闭环）：前端按
/// `assetType` 只重拉对应列表；`uninstalledKey` 供日志/排查对账。
export interface RuntimeAssetUninstalledEventVm {
  assetType: string;
  uninstalledKey: string;
}

/// 「从远程同步」勾选列表项（list_remote_skills 返回）。
export interface RemoteSkillListItemVm {
  id: string;
  name: string;
  description: string;
  /// "new" | "exists"：exists = 本地全局库已有清洗后同名目录，同步将覆盖。
  localState: string;
  /// 远端最后更新时间（server 原样透传；老 server 无该列时为 null）。
  updatedAt: string | null;
}

/// 远程 skill 预览详情（get_remote_skill_detail 返回；content 已剥离 frontmatter）。
export interface RemoteSkillDetailVm {
  id: string;
  name: string;
  description: string;
  content: string;
}

/// 单个选中项的同步结果（pull_remote_skills 返回 / 逐项进度事件携带）。
export interface RemoteSkillPullItemResultVm {
  id: string;
  name: string;
  /// "created" | "overwritten" | "skipped" | "failed"。
  outcome: string;
  /// skipped/failed 时的结构化错误码（如 multica.skill.not-found；failed 也可能是落库错误原文）。
  reason: string | null;
}

/// 本次 pull IPC 的私有通道：先确认可取消的登记，再逐项报告真实结果。
export type RemoteSkillPullEventVm =
  | { kind: 'registered'; registration: number }
  | { kind: 'progress'; done: number; total: number; item: RemoteSkillPullItemResultVm };

export interface RemoteSkillPullReportVm {
  results: RemoteSkillPullItemResultVm[];
}

export interface UpdateInfoVm {
  version: string;
  currentVersion: string;
  notes?: string | null;
  pubDate?: string | null;
}

export interface UpdateStatusVm {
  /** Monotonic within the desktop process, including workspace changes. */
  revision: number;
  status: UpdateCheckStatus;
  checkedAt?: string | null;
  update?: UpdateInfoVm | null;
  error?: AppErrorVm | null;
  background: boolean;
}

export interface UpdateBadgeStateVm {
  settingsEntrySeenVersion?: string | null;
  settingsAdvancedSeenVersion?: string | null;
}

export interface UpdateDownloadProgressVm {
  downloaded: number;
  total: number | null;
}

export interface DesktopWindowChromeVm {
  frameStyle: DesktopWindowFrameStyle;
  nativeShadow: boolean;
}

export interface AppBootstrapVm {
  repoRoot: string;
  recentWorkspaces: string[];
  preferences: PreferencesVm;
  updaterSettings: UpdaterSettingsVm;
  metricsSettings: MetricsSettingsVm;
  updateStatus: UpdateStatusVm;
  updateBadges: UpdateBadgeStateVm;
  clientVersion: string;
  platform: DesktopPlatform;
  windowChrome: DesktopWindowChromeVm;
  appInfo: AppInfoVm;
  appConfig: AppConfigVm;
  remoteImageTrust: RemoteImageTrustVm;
  needsWorkspace: boolean;
}

/** Hosts the user trusts to serve remote Markdown images; normalized like `new URL(src).host`. */
export interface RemoteImageTrustVm {
  schemaVersion: 1;
  trustedHosts: string[];
}

export interface AppConfigVm {
  acpSessionTitleRefreshEnabled: boolean;
  acpChatEventPageSize: number;
  acpChatEventWindowPageCount: number;
  acpChatResourceCacheSessionCount: number;
  /** Hidden built-in browser pages are released after this long and reloaded on return. */
  browserHiddenReleaseSecs: number;
  conversationInlineContentMaxBytes: number;
  conversationInlineImageMaxBytes: number;
  conversationInlineImageMaxDimension: number;
  turnFiles: TurnFilesVm;
  workspaceLayout: WorkspaceLayoutVm;
  workspaceFiles: WorkspaceFilesVm;
}

export interface TurnFilesVm {
  cardPreviewLimit: number;
  attachmentCardPreviewLimit: number;
}

export interface WorkspaceFilesVm {
  autoSaveDelayMs: number;
  searchDebounceMs: number;
  searchResultLimit: number;
  textEditableMaxBytes: number;
  textHighlightMaxChars: number;
  textReadOnlyMaxBytes: number;
  imagePreviewMaxBytes: number;
  imagePreviewMaxPixels: number;
  contentCacheEntries: number;
  contentCacheMaxBytes: number;
  watchDebounceMs: number;
  externalAccessGrantTtlSeconds: number;
  markdownLivePreviewMaxChars: number;
  markdownEmbeddedImageLimit: number;
  markdownEmbeddedImageMaxConcurrent: number;
  tableMaxBytes: number;
  tablePageRows: number;
  documentMaxBytes: number;
}

export interface FileRevisionVm {
  byteLength: number;
  modifiedAtNs: string;
  contentHash: string;
}

/**
 * File root of a work location: the registered project root
 * (`workspacePath: null`) or a linked Git worktree of that project.
 */
export interface WorkspaceRootRef {
  projectId: string;
  workspacePath: string | null;
}

export interface WorkspaceFileLocatorVm {
  projectId: string;
  canonicalPath: string;
  relativePath: string | null;
  scope: 'workspace' | 'external';
}

export interface ExternalFileAccessGrantVm {
  token: string;
  permissions: Array<'read' | 'write'>;
  expiresAtMs: string;
}

export interface FileTargetLocationVm {
  line: number | null;
  column: number | null;
  endLine: number | null;
}

export interface ResolvedWorkspaceFileLinkVm {
  locator: WorkspaceFileLocatorVm;
  target: FileTargetLocationVm | null;
  externalAccessGrant: ExternalFileAccessGrantVm | null;
}

export interface WorkspaceDirectoryEntryVm {
  name: string;
  relativePath: string;
  canonicalPath: string;
  kind: 'directory' | 'file' | 'symlink' | 'other';
  hasChildren: boolean;
  byteLength: number | null;
  modifiedAtNs: string | null;
}

export type WorkspaceEntryKind = 'file' | 'directory';

export interface CreateWorkspaceEntryInput {
  projectId: string;
  workspacePath: string | null;
  parentRelativePath: string;
  name: string;
  kind: WorkspaceEntryKind;
}

export interface WorkspaceEntryDeletionVm {
  receiptId: string;
  entry: WorkspaceDirectoryEntryVm;
}

export interface WorkspaceFileSearchVm {
  requestId: string;
  entries: WorkspaceDirectoryEntryVm[];
  truncated: boolean;
}

interface WorkspaceFileSnapshotBaseVm {
  locator: WorkspaceFileLocatorVm;
  name: string;
  revision: FileRevisionVm;
  externalAccessGrant: ExternalFileAccessGrantVm | null;
}

export interface TextFileSnapshotVm extends WorkspaceFileSnapshotBaseVm {
  kind: 'text';
  content: string;
  encoding: string;
  language: string | null;
  lineEnding: 'lf' | 'crlf' | 'mixed';
  editable: boolean;
  limitationCode: string | null;
}

export interface WorkspaceFilePreviewGrantVm {
  token: string;
  expiresAtMs: string;
}

export interface ImageFileSnapshotVm extends WorkspaceFileSnapshotBaseVm {
  kind: 'image';
  mimeType: string;
  width: number;
  height: number;
  animated: boolean;
  previewGrant: WorkspaceFilePreviewGrantVm;
  sourceEditable: boolean;
}

export interface UnsupportedFileSnapshotVm extends WorkspaceFileSnapshotBaseVm {
  kind: 'unsupported';
  mimeType: string | null;
  limitationCode: string;
}

/** A typed cell of a CSV/TSV/XLSX grid (Rust `TableCellVm`). */
export type TableCellVm =
  | { kind: 'text'; value: string }
  | { kind: 'number'; value: number; raw: string }
  | { kind: 'bool'; value: boolean }
  | { kind: 'empty' }
  | { kind: 'error' };

export interface TableSheetSummaryVm {
  name: string;
  columns: string[];
  /** Known row count (XLSX dimensions); null while streaming CSV/TSV. */
  rowCount: number | null;
  truncated: boolean;
}

/** First page of a table plus the sheet list; later pages come from `read_table_page`. */
export interface TableSnapshotVm {
  sheets: TableSheetSummaryVm[];
  activeSheet: string;
  columns: string[];
  rows: TableCellVm[][];
  offset: number;
  totalRows: number | null;
  truncated: boolean;
}

export interface TablePageVm {
  sheet: string;
  columns: string[];
  rows: TableCellVm[][];
  offset: number;
  totalRows: number | null;
  truncated: boolean;
}

export interface ReadTablePageInput {
  projectId: string;
  workspacePath: string | null;
  canonicalPath: string;
  externalAccessToken: string | null;
  sheet?: string | null;
  offset?: number | null;
  limit?: number | null;
  /** Revision of the displayed snapshot; the backend rejects paging a file that changed on disk. */
  expectedRevision?: FileRevisionVm | null;
}

export interface TableFileSnapshotVm {
  kind: 'table';
  locator: WorkspaceFileLocatorVm;
  name: string;
  revision: FileRevisionVm;
  mimeType: string;
  table: TableSnapshotVm;
  externalAccessGrant: ExternalFileAccessGrantVm | null;
}

/** PDF/DOCX: the bytes are fetched through `previewGrant`, never inlined. */
export interface DocumentFileSnapshotVm {
  kind: 'document';
  locator: WorkspaceFileLocatorVm;
  name: string;
  revision: FileRevisionVm;
  format: 'pdf' | 'docx';
  mimeType: string;
  byteLength: number;
  previewGrant: WorkspaceFilePreviewGrantVm;
  externalAccessGrant: ExternalFileAccessGrantVm | null;
}

export type WorkspaceFileSnapshotVm =
  | TextFileSnapshotVm
  | ImageFileSnapshotVm
  | TableFileSnapshotVm
  | DocumentFileSnapshotVm
  | UnsupportedFileSnapshotVm;

export type MarkdownImageSource =
  | { kind: 'workspace' }
  | {
      kind: 'document';
      canonicalPath: string;
      externalAccessToken?: string | null;
      approvedExternalTargets?: string[];
    };

export interface ResolveMarkdownImageInput {
  projectId: string;
  workspacePath: string | null;
  source: MarkdownImageSource;
  /** Markdown URL syntax: query/fragment are excluded, percent encoding is decoded once. */
  rawSrc: string;
}

export type MarkdownImagePreviewVm =
  | {
      kind: 'ready';
      canonicalPath: string;
      previewGrant: WorkspaceFilePreviewGrantVm;
      mimeType: string;
      width: number;
      height: number;
      animated: boolean;
    }
  | {
      kind: 'approvalRequired';
      canonicalPath: string;
      reason: 'outside-document-directory';
    }
  | {
      kind: 'unsupported';
      limitationCode: string;
    };

export interface OpenFileWithSystemAppInput {
  projectId: string;
  workspacePath: string | null;
  canonicalPath: string;
  externalAccessToken: string | null;
}

/** One entry of the "打开方式" catalog with its availability on this machine (Rust `list_external_apps`). */
export interface ExternalAppEntryVm {
  id: string;
  label: string;
  /** Shipped brand mark (`web/src/assets/editors/<key>.svg`) used when the executable's own icon is unavailable; empty for custom commands. */
  iconKey: string;
  available: boolean;
  executable: string | null;
  launch: 'direct-path' | 'goto' | 'line-column' | 'jetbrains' | 'custom';
  builtin: boolean;
  hidden: boolean;
}

export interface CustomExternalAppVm {
  id: string;
  label: string;
  executable: string;
  /** Space-separated template with `{file}` `{line}` `{column}` `{folder}` `{project}`. */
  argumentTemplate: string;
}

export interface ExternalAppPreferencesVm {
  hidden: string[];
  order: string[];
  custom: CustomExternalAppVm[];
}

export interface OpenWithExternalAppInput {
  appId: string;
  projectId: string;
  workspacePath: string | null;
  canonicalPath: string;
  externalAccessToken: string | null;
  /** 1-based position to open at; omitted opens without a position. */
  line?: number | null;
  column?: number | null;
}

export interface WriteFileResourceInput {
  projectId: string;
  workspacePath: string | null;
  canonicalPath: string;
  externalAccessToken: string | null;
  content: string;
  encoding: string;
  lineEnding: string;
  expectedRevision: FileRevisionVm;
  operationId: string;
  force: boolean;
}

export interface WorkspaceFileChangedEventVm {
  projectId: string;
  /** Watched root; `null` for single-file external watches. */
  workspacePath: string | null;
  canonicalPath: string;
  kind: 'created' | 'modified' | 'removed' | 'renamed' | 'invalidated';
  revision: FileRevisionVm | null;
  operationId: string | null;
}

export interface WorkspaceLayoutVm {
  shellMinWidth: number;
  shellMinHeight: number;
  rightWorkspace: RightWorkspaceLayoutVm;
  conversation: WorkspaceLayoutProfileVm;
  contextCards: WorkspaceLayoutProfileVm;
  workflowCanvas: WorkspaceLayoutProfileVm;
  settings: WorkspaceLayoutProfileVm;
}

export interface FileWorkspaceLayoutVm {
  splitMinWidth: number;
  treeDefaultWidth: number;
  treeMinWidth: number;
  treeMaxWidth: number;
}

export interface RightWorkspaceLayoutVm {
  minWidth: number;
  defaultWidth: number;
  maxWidth: number;
  file: FileWorkspaceLayoutVm;
}

export interface WorkspaceLayoutProfileVm {
  centerMinWidth: number;
  centerAutoCollapseWidth: number;
  windowMinWidth: number;
}

export interface AppInfoVm {
  channel: string;
  feedbackEnabled: boolean;
  releaseNotesUrl: string;
  appName: string;
  appKey: string;
  configDirName: string;
  /** Remote server-connections + remote SSH are intranet-only; external/public
   *  channels disable them (the local terminal is available everywhere). */
  remoteConnectionsEnabled: boolean;
}

export interface AgentRegistryVm {
  /** Desktop snapshot order. Only a full snapshot establishes which IDs were absent. */
  observationRevision?: number;
  agents: ManagedAgentVm[];
  catalog: AgentCatalogEntryVm[];
}

export type AcpActivityImagesInput = TurnFileLocatorVm & {
  start: number; end: number; after?: string | null; generation?: number | null;
};
export interface AcpActivityImagesPage {
  images: AcpImageRef[];
  nextCursor: string | null;
  generation: number;
}

export interface ManagedAgentVm {
  observationRevision?: number;
  launchGeneration?: number;
  cacheRepairAvailable?: boolean;
  agentType: string;
  displayName: string;
  command: string;
  executablePath?: string | null;
  args: string[];
  env: AgentEnvEntryVm[];
  iconKey: string;
  primaryAgentDir: string;
  projectPrimaryAgentDir: string | null;
  compatibleAgentDirs: string[];
  supportsSystemPrompt: boolean;
  externalSessionSyncSupported: boolean;
  externalSessionSyncEnabled: boolean;
  diagnostic?: ManagedAgentDiagnosticVm | null;
  supportedModes?: AcpModeVm[] | null;
  supportedModels?: AcpModeVm[] | null;
  configOptions?: AcpSelectConfigOptionVm[] | null;
  /** Last observed thought_level / model_config catalogs keyed by model id. */
  modelBoundCatalogs?: Record<string, AcpSelectConfigOptionVm[]> | null;
  /** 是否支持 streamable HTTP MCP 传输（null=未诊断/未知） */
  mcpHttpSupported?: boolean | null;
  /** 是否支持 SSE MCP 传输（null=未诊断/未知） */
  mcpSseSupported?: boolean | null;
}

export interface AcpModeVm {
  id: string;
  name: string;
  groupId?: string | null;
  groupName?: string | null;
  description?: string | null;
}

export interface AcpSelectConfigValueVm {
  value: string;
  name: string;
  groupId?: string | null;
  groupName?: string | null;
  description?: string | null;
}

export interface AcpSelectConfigOptionVm {
  id: string;
  category?: string | null;
  name?: string | null;
  description?: string | null;
  currentValue?: string | null;
  options: AcpSelectConfigValueVm[];
}

export interface AcpCommandItemVm {
  name: string;
  description: string;
  inputHint?: string | null;
  skillSource?: string;
}

export interface AcpCommandCatalogVm {
  agentType: string;
  projectId: string;
  /** null means unobserved, [] is an explicit empty list from ACP. */
  acpCommands: AcpCommandItemVm[] | null;
  skillCommands: AcpCommandItemVm[];
  updatedAt: string | null;
}

export type AgentProbeReason = 'menu' | 'selection' | 'management' | 'retry';

export interface AgentProbeOutcome {
  status: 'updated' | 'unchanged' | 'missing' | 'skipped' | 'superseded' | 'cancelled' | 'failed';
  error?: AppErrorVm | null;
}

export interface AcpUsageVm {
  used?: number | null;
  size?: number | null;
  costAmountUsd?: number | null;
  inputTokens?: number | null;
  outputTokens?: number | null;
  cachedReadTokens?: number | null;
  cachedWriteTokens?: number | null;
  totalTokens?: number | null;
  /** Token totals cover prompt responses only; background Agent work ran too. */
  tokenTotalsExcludeBackground?: boolean;
}

export interface AgentEnvEntryVm {
  key: string;
  value: string;
}

export interface ManagedAgentDiagnosticVm {
  status: string;
  available: boolean;
  error?: AppErrorVm | null;
  warnings?: AppErrorVm[];
  checkedAt: string;
}

export interface AgentCatalogEntryVm {
  agentType: string;
  label: string;
  iconKey: string;
  version: string;
  provenance: AgentCatalogProvenanceVm;
  description: string;
  repository?: string | null;
  website?: string | null;
  primaryAgentDir: string;
  projectPrimaryAgentDir: string | null;
  compatibleAgentDirs: string[];
  configured: boolean;
  supportsSystemPrompt: boolean;
  supportsExternalSessionSync: boolean;
  defaultDisplayName: string;
  defaultCommand: string;
  defaultArgs: string[];
  defaultEnv: AgentEnvEntryVm[];
  connectionRequirements: AgentConnectionRequirementsVm;
}

export interface AgentExecutableVm {
  command: string;
  args: string[];
}

export interface AgentConnectionRequirementsVm {
  pathCommand: string;
  pathArgs: string[];
  installedCli: string | null;
  npxFallback: AgentExecutableVm | null;
  npxRequiresPreparedPackage: boolean;
}

export type AgentCatalogSourceKind = 'official-registry' | 'local-supplement';
export type AgentIntegrationOrigin = 'official' | 'community-adapter';

export interface AgentCatalogProvenanceVm {
  sourceKind: AgentCatalogSourceKind;
  integrationOrigin: AgentIntegrationOrigin;
  validatedVersion: string;
}

export interface ManagedAgentInput {
  displayName: string;
  icon: string;
  command: string;
  executablePath?: string | null;
  args: string[];
  env: Record<string, string>;
  primaryAgentDir: string;
  projectPrimaryAgentDir: string | null;
  compatibleAgentDirs: string[];
  externalSessionSyncSupported: boolean;
  externalSessionSyncEnabled: boolean;
}

export type PersonalAnalyticsOperationStatus =
  | 'queued'
  | 'scanning'
  | 'analyzing'
  | 'validating-report'
  | 'cancelling'
  | 'completed'
  | 'failed'
  | 'cancelled';

export interface PersonalAnalyticsErrorVm {
  code: string;
  params: Record<string, unknown>;
}

export interface PersonalAnalyticsOperationVm {
  operationId: string;
  agentType: string;
  status: PersonalAnalyticsOperationStatus;
  revision: number;
  progress: {
    stage: PersonalAnalyticsOperationStatus;
    processedUnits: number;
    totalUnits: number;
  };
  sourceWatermark: string;
  reportId: string | null;
  error: PersonalAnalyticsErrorVm | null;
  createdAt: string;
  updatedAt: string;
  completedAt: string | null;
}

export type AgentInsightOperationStatus =
  | 'queued'
  | 'analyzing'
  | 'validating-report'
  | 'cancelling'
  | 'completed'
  | 'failed'
  | 'cancelled';

export interface AgentInsightOperationVm {
  operationId: string;
  generation: number;
  agentType: string;
  modelId: string | null;
  thoughtLevelOptionId: string | null;
  thoughtLevelValue: string | null;
  range: { start: string | null; end: string | null };
  schemaVersion: string;
  indexRevision: number;
  status: AgentInsightOperationStatus;
  revision: number;
  progress: {
    stage: AgentInsightOperationStatus;
    processedUnits: number;
    totalUnits: number;
  };
  sourceWatermark: string;
  reportId: string;
  error: PersonalAnalyticsErrorVm | null;
  createdAt: string;
  updatedAt: string;
  completedAt: string | null;
}

export interface PersonalAnalyticsRateMetricVm {
  metricId: string;
  numerator: number;
  denominator: number;
  unknownCount: number;
  rate: number | null;
  evidenceLocators: string[];
}

export interface PersonalAnalyticsTaskSummaryVm {
  taskLocator: string;
  projectId?: string | null;
  taskId?: string | null;
  latestRunId?: string | null;
  title: string;
  mode: string;
  status: string;
  outcome: string | null;
  agentNames: string[];
  totalTokens: number;
  activeDurationSeconds: number;
  activeDurationZeroFilled: boolean;
  terminalNode: string | null;
  lastActivityAt: string | null;
}

export interface PersonalAnalyticsNodeAggregateVm {
  nodeId: string;
  callCount: number;
  retryCount: number;
  totalActiveDurationSeconds: number;
  averageActiveDurationSeconds: number;
  activeDurationShare: number | null;
  activeDurationZeroFilledCount: number;
}

export interface PersonalAnalyticsReportVm {
  schemaVersion: string;
  reportId: string;
  generatedAt: string;
  sourceWatermark: string;
  indexRevision: number;
  range: { start: string | null; end: string | null };
  sourceCoverage: {
    discoveredFiles: number;
    eligibleFiles: number;
    parsedFiles: number;
    skippedFiles: number;
    corruptFiles: number;
    unknownVersionFiles: number;
    discoveredBytes: number;
    semanticEligibleItems: number;
    semanticSampledItems: number;
  };
  overview: {
    projectCount: number;
    taskCount: number;
    conversationCount: number;
    runCount: number;
    turnCount: number;
    attemptCount: number;
    earliestAt: string | null;
    latestAt: string | null;
  };
  recentTasks: PersonalAnalyticsTaskSummaryVm[];
  reliability: {
    directReplyCompletionRate: PersonalAnalyticsRateMetricVm;
    workflowRunTerminalSuccessRate: PersonalAnalyticsRateMetricVm;
    autoOuterRunTerminalSuccessRate: PersonalAnalyticsRateMetricVm;
    failedCount: number;
    cancelledCount: number;
    nonTerminalCount: number;
  };
  quality: {
    retryReentryRate: PersonalAnalyticsRateMetricVm;
    recoveredAfterRetryCount: number;
    terminalSignals: Array<{ name: string; count: number }>;
  };
  efficiency: {
    observedTerminalRunActiveSeconds: number;
    averageTerminalRunActiveSeconds: number | null;
    terminalRunSampleCount: number;
    activeDurationZeroFilledCount: number;
    pauseCount: number;
    resumeCount: number;
    manualContinueCount: number;
    topDurationTasks: PersonalAnalyticsTaskSummaryVm[];
    nodeAggregates: PersonalAnalyticsNodeAggregateVm[];
  };
  tokenUsage: {
    inputTokens: number;
    outputTokens: number;
    cacheReadTokens: number;
    cacheWriteTokens: number;
    totalTokens: number;
    observedPromptCount: number;
    topTokenTasks: PersonalAnalyticsTaskSummaryVm[];
  };
  contextAndTools: {
    toolCallCount: number;
    permissionRequestCount: number;
    elicitationRequestCount: number;
    topTools: Array<{ name: string; count: number }>;
    topAgents: Array<{ name: string; count: number }>;
    verifiedSkillCallCount: number;
    topSkills: Array<{ name: string; count: number }>;
    eventKinds: Array<{ name: string; count: number }>;
  };
  insights: Array<{
    section: 'quality' | 'efficiency' | 'token-usage' | 'context-and-skills';
    title: string;
    summary: string;
    recommendation: string;
    confidence: 'low' | 'medium' | 'high';
    sampleCount: number;
    evidenceLocators: string[];
  }>;
  warnings: Array<{ code: string; params: Record<string, unknown> }>;
}

export interface PersonalAnalyticsSnapshotVm {
  operation: PersonalAnalyticsOperationVm | null;
  insightOperation: AgentInsightOperationVm | null;
  latestReport: PersonalAnalyticsReportVm | null;
}

export interface SummaryCardVm {
  key: string;
  label: string;
  value: number;
  tone: string;
}

export interface TaskListVm {
  cards: SummaryCardVm[];
  tasks: TaskRowVm[];
}

export interface TaskRowVm {
  id: string;
  title: string;
  description?: string | null;
  requirement: string;
  requirementPreview: string;
  displayStatus: string;
  workflowExists: boolean;
  workflowValid: boolean;
  workflowError?: WorkflowErrorVm | null;
  latestRun?: RunSummaryVm | null;
  resumableRunId?: string | null;
  artifactCount: number;
  attachmentCount: number;
}

export interface AppErrorVm {
  code: string;
  params: Record<string, unknown>;
  raw?: unknown;
}

export interface GitCapabilityVm {
  status: 'ready' | 'not-installed' | 'version-unsupported' | 'version-unavailable' | 'repository-required' | 'head-required' | 'worktree-required' | 'repository-unavailable';
  installedVersion: string | null;
  minimumVersion: string;
  repoRoot: string | null;
  commonDir: string | null;
  head: string | null;
}

export type GitLockOwnerVm = 'user' | 'runtime';

export interface GitLockVm {
  locked: boolean;
  owner?: GitLockOwnerVm | null;
  operation?: string | null;
}

export interface GitUpstreamVm {
  name: string;
  ahead: number;
  behind: number;
}

export interface GitRemoteVm {
  name: string;
  fetchUrls: string[];
  pushUrls: string[];
}

export interface GitRepositorySnapshotVm {
  projectId: string;
  repoRoot: string;
  commonDir: string;
  workspacePath: string;
  headOid?: string | null;
  currentBranch?: string | null;
  detached: boolean;
  unborn: boolean;
  upstream?: GitUpstreamVm | null;
  remotes: GitRemoteVm[];
  /** Repository config identity; remotes are refetched only when it changes. */
  remotesRevision: string;
  lock: GitLockVm;
  revision: string;
  syncRevision: string;
}

export type GitFileChangeKindVm =
  | 'added'
  | 'modified'
  | 'deleted'
  | 'renamed'
  | 'copied'
  | 'type-changed'
  | 'unmerged'
  | 'untracked';

export interface GitFileChangeVm {
  path: string;
  oldPath?: string | null;
  kind: GitFileChangeKindVm;
  indexStatus?: string | null;
  worktreeStatus?: string | null;
  binary: boolean;
  submodule: boolean;
  addedLines?: number | null;
  deletedLines?: number | null;
}

export interface GitBranchStatusVm {
  oid?: string | null;
  head?: string | null;
  upstream?: string | null;
  ahead: number;
  behind: number;
}

export interface GitWorkspaceStatusVm {
  snapshotRevision: string;
  statisticsRevision?: string;
  branch: GitBranchStatusVm;
  conflicts: GitFileChangeVm[];
  staged: GitFileChangeVm[];
  unstaged: GitFileChangeVm[];
  untracked: GitFileChangeVm[];
  operationInProgress?: {
    kind: 'merge' | 'rebase' | 'cherry-pick' | 'revert';
    currentOid?: string | null;
    currentSubject?: string | null;
  } | null;
}

export type GitRefKindVm = 'local-branch' | 'remote-branch' | 'tag';

export interface GitRefVm {
  fullName: string;
  shortName: string;
  kind: GitRefKindVm;
  targetOid: string;
  peeledOid?: string | null;
  upstream?: string | null;
  ahead?: number | null;
  behind?: number | null;
  checkedOutWorktreePaths: string[];
}

export interface GitWorktreeVm {
  path: string;
  headOid: string;
  branch?: string | null;
  main: boolean;
  detached: boolean;
  locked: boolean;
  lockReason?: string | null;
  prunable: boolean;
  ownership: 'user' | 'runtime';
  runtimeStatus?: string | null;
}

export interface GitSignatureVm {
  name: string;
  email?: string | null;
  timestamp: string;
}

export interface GitStashEntryVm {
  refName: string;
  oid: string;
  baseOid: string;
  message: string;
  author: GitSignatureVm;
  createdAt: string;
}

export interface GitRefLabelVm {
  fullName: string;
  shortName: string;
  kind: GitRefKindVm;
}

export interface GitCommitVm {
  oid: string;
  parentOids: string[];
  subject: string;
  body: string;
  author: GitSignatureVm;
  committer: GitSignatureVm;
  refs: GitRefLabelVm[];
  sourceRef?: string | null;
  runtimeCheckpoint: boolean;
}

export interface GitHistoryQueryVm {
  cursor?: string | null;
  limit?: number | null;
  revision?: string | null;
  refName?: string | null;
}

export interface GitHistoryPageVm {
  commits: GitCommitVm[];
  nextCursor?: string | null;
  revision: string;
}

export interface GitCommitFileChangeVm {
  path: string;
  oldPath?: string | null;
  kind: GitFileChangeKindVm;
  binary: boolean;
  addedLines?: number | null;
  deletedLines?: number | null;
}

export interface GitCommitDetailVm {
  commit: GitCommitVm;
  files: GitCommitFileChangeVm[];
}

export interface GitCommitReviewQueryVm {
  selectedOids: string[];
  revision?: string | null;
}

export interface GitCommitReviewFileVm {
  path: string;
  oldPath?: string | null;
  kind: GitFileChangeKindVm;
  binary: boolean | null;
  beforeOid?: string | null;
  beforePath?: string | null;
  afterOid: string;
  addedLines?: number | null;
  deletedLines?: number | null;
}

export interface GitCommitReviewVm {
  selectedOids: string[];
  revision: string;
  files: GitCommitReviewFileVm[];
  totals: {
    commitCount: number;
    fileCount: number;
  };
}

export interface GitCommitReachabilityQueryVm {
  oid: string;
  targetRef: string;
}

export interface GitCommitReachabilityVm {
  oid: string;
  containingRefs: GitRefLabelVm[];
  targetRef: string;
  targetOid: string;
  targetPath: 'tip' | 'direct' | 'merged' | 'not-contained';
  firstMergeOid?: string | null;
  parentOids: string[];
}

export interface GitSourceControlOverviewVm {
  repository: GitRepositorySnapshotVm;
  status: GitWorkspaceStatusVm;
}

export interface GitSourceControlBootstrapVm {
  capability: GitCapabilityVm;
  overview?: GitSourceControlOverviewVm | null;
  /** `null` identifies the registered project root; paths identify linked worktrees. */
  workspaceScopePath: string | null;
}

export interface GitSourceControlSnapshotVm {
  catalogRevision: string;
  repository: GitRepositorySnapshotVm;
  status: GitWorkspaceStatusVm;
  refs: GitRefVm[];
  worktrees: GitWorktreeVm[];
  stashes: GitStashEntryVm[];
}

export interface GitBranchPickerItemVm {
  name: string;
  targetOid: string;
  checkedOutWorktreePaths: string[];
}

export interface GitBranchPickerSnapshotVm {
  workspacePath: string;
  currentBranch?: string | null;
  headOid?: string | null;
  revision: string;
  dirtyFileCount: number;
  operationInProgress?: {
    kind: 'merge' | 'rebase' | 'cherry-pick' | 'revert';
    currentOid?: string | null;
    currentSubject?: string | null;
  } | null;
  lock: GitLockVm;
  branches: GitBranchPickerItemVm[];
}

export type GitBranchChangeRequestVm = (
  | { kind: 'switch'; name: string }
  | { kind: 'create-and-switch'; name: string; startPoint: string }
) & { expectedRevision: string };

export interface CommitSourceMarkerSettingsVm {
  commitSourceMarkerEnabled: boolean;
}

export type GitCommitMessagePreviewVm = { message: string } & (
  | { commitSourceMarkerEnabled: true; stagedRevision: string }
  | { commitSourceMarkerEnabled: false; stagedRevision: null }
);

export type GitMutationVm =
  | { kind: 'discard-path'; path: string; contentRevision: string }
  | { kind: 'stage-paths'; paths: string[] }
  | { kind: 'stage-all' }
  | { kind: 'unstage-paths'; paths: string[] }
  | { kind: 'unstage-all' }
  | { kind: 'commit'; subject: string; body?: string | null; expectedMessage?: string | null; expectedStagedRevision?: string | null }
  | { kind: 'branch-create'; name: string; startPoint?: string | null; checkout: boolean }
  | { kind: 'branch-switch'; name: string }
  | { kind: 'branch-rename'; oldName?: string | null; newName: string }
  | { kind: 'branch-delete-safe'; name: string }
  | { kind: 'tag-create'; name: string; target?: string | null; style: 'annotated' | 'lightweight'; message?: string | null }
  | { kind: 'tag-delete-local'; name: string }
  | { kind: 'worktree-create'; path: string; sourceRef: string; newBranch?: string | null }
  | { kind: 'worktree-remove'; path: string };

export type GitMutationRequestVm = GitMutationVm & {
  expectedRevision?: string | null;
};

export type GitMutationResultVm =
  | {
    scope: 'workspace';
    status: GitWorkspaceStatusVm;
    repositoryRevision: string;
  }
  | { scope: 'repository' };

export type GitPullStrategyVm = 'fast-forward-only' | 'merge' | 'rebase';

export type GitPushIntentVm =
  | { kind: 'upstream-sync'; branch: string; remote: string | null }
  | { kind: 'publish-head'; branch: string; remote: string };

export interface GitPushTargetVm {
  branch: string;
  sourceOid: string;
  remote: string;
  remoteBranch: string;
  setUpstream: boolean;
}

export interface GitPreparedPushVm {
  intent: GitPushIntentVm;
  target: GitPushTargetVm;
  expectedRevision: string;
}

export type GitOperationInputVm =
  | { kind: 'fetch'; remote?: string | null; prune: boolean }
  | { kind: 'pull'; remote?: string | null; branch?: string | null; strategy: GitPullStrategyVm }
  | { kind: 'push'; intent: GitPushIntentVm; target: GitPushTargetVm }
  | { kind: 'push-tag'; remote: string; tag: string }
  | { kind: 'stash-create'; message?: string | null; includeUntracked: boolean }
  | { kind: 'stash-apply'; stashRef: string; restoreIndex: boolean }
  | { kind: 'merge-continue' }
  | { kind: 'merge-abort' }
  | { kind: 'rebase-continue' }
  | { kind: 'rebase-skip' }
  | { kind: 'rebase-abort' };

export type GitOperationRequestVm = GitOperationInputVm & {
  expectedRevision?: string | null;
};

export type GitOperationStatusVm =
  | 'queued'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'cancelled'
  | 'conflicted';

export interface GitOperationErrorVm {
  code: string;
  params: Record<string, unknown>;
}

export interface GitOperationVm {
  operationId: string;
  kind: GitOperationInputVm['kind'];
  repositoryCommonDir: string;
  workspacePath?: string | null;
  status: GitOperationStatusVm;
  cancelable: boolean;
  startedAt?: string | null;
  completedAt?: string | null;
  error?: GitOperationErrorVm | null;
}

export interface GitStateChangedEventVm {
  projectId: string;
  repositoryCommonDir: string;
  workspacePath: string;
  reason: 'metadata';
}

export type GitHubCapabilityStatusVm = 'not-installed' | 'not-authenticated' | 'repository-unresolved' | 'ready';

export interface GitHubCapabilityVm {
  status: GitHubCapabilityStatusVm;
  version?: string | null;
  host?: string | null;
  account?: string | null;
  repository?: string | null;
  remote?: string | null;
  defaultBranch?: string | null;
}

export interface GitHubOperationVm {
  operationId: string;
  kind: 'login' | 'pr-create';
  host: string;
  status: 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled';
  cancelable: boolean;
  startedAt?: string | null;
  completedAt?: string | null;
  error?: { code: string; params: Record<string, unknown> } | null;
  resultUrl?: string | null;
}

export interface GitHubPullRequestPreflightInputVm {
  host: string;
  repository: string;
  head: string;
  base: string;
}

export interface GitHubPullRequestCreateInputVm extends GitHubPullRequestPreflightInputVm {
  title: string;
  body: string;
  draft: boolean;
}

export interface GitHubPullRequestPreflightVm {
  remote: string;
  head: string;
  base: string;
  aheadBy: number;
  headPublished: boolean;
  existingPullRequest?: GitHubPullRequestSummaryVm | null;
}

export interface GitHubActorVm { login: string; name?: string | null }
export interface GitHubLabelVm { name: string; color?: string | null }
export interface GitHubStatusCheckVm {
  kind?: string | null;
  name?: string | null;
  context?: string | null;
  state?: string | null;
  status?: string | null;
  conclusion?: string | null;
}

export interface GitHubPullRequestSummaryVm {
  number: number;
  title: string;
  state: string;
  draft: boolean;
  author?: GitHubActorVm | null;
  headRefName: string;
  baseRefName: string;
  updatedAt: string;
  url: string;
  reviewDecision?: string | null;
  labels: GitHubLabelVm[];
  statusChecks: GitHubStatusCheckVm[];
}

export interface GitHubPullRequestDetailVm extends GitHubPullRequestSummaryVm {
  baseRefOid: string;
  headRefOid: string;
  body: string;
  mergeable?: string | null;
  mergeStateStatus?: string | null;
  additions: number;
  deletions: number;
  changedFiles: number;
  files: Array<{ path: string; oldPath?: string | null; kind: GitFileChangeKindVm; additions: number; deletions: number }>;
  latestReviews: Array<{ author?: GitHubActorVm | null; state: string }>;
}

export interface GitHubIssueSummaryVm {
  number: number;
  title: string;
  state: string;
  author?: GitHubActorVm | null;
  assignees: GitHubActorVm[];
  labels: GitHubLabelVm[];
  updatedAt: string;
  url: string;
}

export interface GitHubIssueDetailVm extends GitHubIssueSummaryVm {
  body: string;
  milestone?: { title: string } | null;
}

export type GitHubListStateVm = 'open' | 'closed' | 'all';
export interface GitHubPullRequestQueryVm {
  state: GitHubListStateVm;
  author?: string | null;
  base?: string | null;
  head?: string | null;
  label?: string | null;
  search?: string | null;
}
export interface GitHubIssueQueryVm {
  state: GitHubListStateVm;
  author?: string | null;
  assignee?: string | null;
  label?: string | null;
  milestone?: string | null;
  search?: string | null;
}

export type GitComparisonSourceVm =
  | { kind: 'workspace'; workspacePath?: string | null; path: string; area: 'staged' | 'unstaged' }
  | { kind: 'commit'; workspacePath?: string | null; path: string; beforeOid?: string | null; beforePath?: string | null; afterOid: string }
  | { kind: 'github-pr'; workspacePath?: string | null; host: string; repository: string; prNumber: number; baseOid: string; headOid: string; path: string; beforePath?: string | null };

export interface GitFileComparisonVm {
  path: string;
  stats: { addedLines: number; deletedLines: number };
  before?: { content: string } | null;
  after?: { content: string } | null;
  limitationCode?: string | null;
}

export type WorkflowErrorVm = AppErrorVm;

export interface TaskDetailVm {
  task: TaskRowVm;
  requirement: string;
  runs: RunSummaryVm[];
}

export interface WorkflowVm {
  task: TaskRowVm;
  graph: GraphVm;
  runs: RunGroupVm[];
  control?: WorkflowControlVm | null;
  workflowJson?: string | null;
  modelBindings: WorkflowModelBindings;
}

export interface WorkflowDsl {
  version: string;
  id: string;
  entry: string;
  control: WorkflowControlDsl;
  nodes: WorkflowNodeDsl[];
  edges: WorkflowEdgeDsl[];
}

export interface WorkflowControlDsl {
  max_attempts?: number | null;
  max_rounds?: number | null;
}

export type WorkflowNodeDsl = WorkflowWorkerNodeDsl | WorkflowAiDynamicNodeDsl | WorkflowParallelGroupNodeDsl;

export interface WorkflowParallelGroupNodeDsl {
  type: 'parallel-group';
  id: string;
  branches: { id: string; stages: string[] }[];
  maxParallel: number;
}

export type DependencyKind = 'skill' | 'command' | 'agent' | 'document' | 'template' | 'script' | 'cli' | 'mcp' | 'hook';
export type DependencyUsage = 'optional' | 'required';
export type DependencyStatus = 'available' | 'external' | 'excluded' | 'unavailable' | 'ambiguous' | 'unsupported';
export type DependencyAction = 'internalize' | 'retain' | 'external' | 'omit';

export interface WorkflowDependency {
  id: string;
  kind: DependencyKind;
  name: string;
  purpose: string;
  usage: DependencyUsage;
  digest?: string | null;
}

export interface DependencyCandidate {
  id: string;
  kind: DependencyKind;
  name: string;
  source: string;
  status: DependencyStatus;
  digest?: string | null;
  via: string[];
}

export interface DependencyDecision {
  candidateId: string;
  action: DependencyAction;
  stageId?: string | null;
  purpose: string;
  usage: DependencyUsage;
}

export interface DependencyTarget {
  templateId: string;
  updatedAt: string;
  workerId: string;
  dependencyId: string;
}

/** The executable itself is selected by a native picker, never supplied via IPC. */
export type DependencyGrant =
  | { kind: 'cli' | 'script'; args: string[] }
  | { kind: 'mcp'; serverId: string; tool: string; arguments: Record<string, unknown> };

export interface WorkflowWorkerNodeDsl {
  dependencies?: WorkflowDependency[];
  type: 'worker';
  id: string;
  executionSlotId?: string | null;
  provider?: string | null;
  model?: string | null;
  profile?: string | null;
  goal?: string | null;
  output?: WorkflowOutputContractDsl | null;
  success_condition?: WorkflowJsonConditionDsl | null;
  permission_mode?: string | null;
  auto_accept?: boolean;
  config_options?: Record<string, string>;
  manual_check?: boolean | null;
}

export type WorkflowAiDynamicAgentStrategyDsl = WorkflowAiDynamicFixedAgentStrategyDsl | WorkflowAiDynamicDynamicAgentStrategyDsl;

export interface DynamicAgentRefDsl {
  provider: string;
  model?: string | null;
  permissionMode?: string | null;
  autoAccept?: boolean;
  configOptions?: Record<string, string>;
  modelBoundOverrides?: Record<string, Record<string, string>>;
}

export interface WorkflowAiDynamicFixedAgentStrategyDsl {
  mode: 'fixed';
  provider: string;
  model?: string;
  permissionMode?: string | null;
  autoAccept?: boolean;
}

export interface WorkflowAiDynamicDynamicAgentStrategyDsl {
  mode: 'dynamic';
  bootstrapProvider: string;
  bootstrapModel?: string | null;
  permissionMode?: string | null;
  autoAccept?: boolean;
  bootstrapConfigOptions?: Record<string, string>;
  bootstrapModelBoundOverrides?: Record<string, Record<string, string>>;
  acceptanceModel?: string | null;
  acceptanceConfigOptions?: Record<string, string>;
  acceptanceModelBoundOverrides?: Record<string, Record<string, string>>;
  routingPrompt: string;
  availableAgents: DynamicAgentRefDsl[];
}

export interface WorkflowAiDynamicNodeDsl {
  type: 'ai-dynamic';
  id: string;
  agentStrategy: WorkflowAiDynamicAgentStrategyDsl;
  configOptions?: Record<string, string>;
  modelBoundOverrides?: Record<string, Record<string, string>>;
  allowedProfiles?: string[];
  globalGoal?: string | null;
  control: DynamicControlDsl;
  allowedWorkflows: AllowedWorkflowRefDsl[];
}

export interface DynamicControlDsl {
  maxDynamicNodes: number;
  maxFanout: number;
  maxDepth: number;
  maxParallel: number;
  maxGroupDepth: number;
  maxWorkflowInvocations: number;
  allowNestedDynamic: boolean;
}

export interface AllowedWorkflowRefDsl {
  workflowId: string;
}

export interface WorkflowOutputContractDsl {
  kind: 'json' | string;
  artifact: string;
  schema?: unknown | null;
}

export type WorkflowJsonConditionDsl =
  | { expression: string; path?: never; equals?: never }
  | { path: string; equals: unknown; expression?: never };

export interface WorkflowEdgeDsl {
  from: string;
  to: string;
  on: 'success' | 'failure' | string;
  session?: 'new' | 'continue' | null;
  new_round_entry?: '$entry' | string | null;
}

export interface CreateTaskInput {
  title?: string | null;
  description?: string | null;
  requirementFileName?: string | null;
  requirementContent: string;
  workflow: WorkflowDsl;
  modelBindings?: WorkflowModelBindings;
  workflowTemplateId?: string | null;
}

export interface WorkflowTemplateStore {
  version: string;
  lastUsedTemplateId?: string | null;
  lastCreatedWorkflow?: WorkflowDsl | null;
  templates: WorkflowTemplate[];
}

export interface WorkflowTemplate {
  id: string;
  name: string;
  isBuiltIn: boolean;
  /// 模板来源(forged/imported/manual;缺省为旧数据)——列表来源颜色 tag 用。
  source?: 'forged' | 'imported' | 'manual' | null;
  optionalEntryStage?: {
    nodeId: string;
    labelKey: string;
    defaultEnabled: boolean;
  } | null;
  workflow: WorkflowDsl;
  modelBindings: WorkflowModelBindings;
  createdAt: string;
  updatedAt: string;
}

export interface AgentBindingUsageVm {
  workflowTemplateCount: number;
  taskCount: number;
  scheduledTaskCount: number;
  unknownTaskCount: number;
  unknownScheduledTaskCount: number;
}

export interface WorkflowModelBindings {
  definitionRevision: string;
  bindingRevision: number;
  bindings: WorkerModelBinding[];
}

export interface WorkerModelBinding {
  executionSlotId: string;
  agentId: string;
  modelId?: string | null;
  permissionModeId?: string | null;
  autoAccept?: boolean;
  configOptions?: Record<string, string>;
  modelBoundOverrides?: Record<string, Record<string, string>>;
}

export interface AutoTemplateStore {
  version: string;
  templates: AutoTemplate[];
}

export interface AutoTemplate {
  id: string;
  name: string;
  config: ConversationAutoConfigVm;
  createdAt: string;
  updatedAt: string;
}

export type ProfileScope = 'built-in' | 'user';

export interface ProfileVm {
  id: string;
  name: string;
  summary: string;
  summarySource?: string;
  content: string;
  dynamicTemplate: boolean;
  scope: ProfileScope;
  isBuiltIn: boolean;
  createdAt: string;
  updatedAt: string;
  path: string;
}

export interface ProfileListVm {
  profiles: ProfileVm[];
}

export interface ProfileInput {
  name: string;
  summary: string;
  content: string;
  dynamicTemplate: boolean;
}

export interface ImportProfilesInput {
  folderPath: string;
  dynamicTemplate: boolean;
}

export interface ImportProfileFilesInput {
  filePaths: string[];
  dynamicTemplate: boolean;
}

export type ImportRecordStatus =
  | 'imported'
  | 'imported-with-fallbacks'
  | 'failed';

export type ProfileFieldFallback =
  | 'name'
  | 'summary'
  | 'frontmatter-missing'
  | 'dynamic-template-downgraded';

export type ImportProfileErrorCode =
  | 'read-failed'
  | 'invalid-frontmatter'
  | 'empty-file'
  | 'missing-name'
  | 'create-failed';

export interface ImportProfileError {
  code: ImportProfileErrorCode;
}

export interface ImportedProfileRecord {
  sourcePath: string;
  status: ImportRecordStatus;
  name: string;
  fallbacks: ProfileFieldFallback[];
  importedId: string | null;
  error: ImportProfileError | null;
}

export interface ImportProfilesResult {
  totalScanned: number;
  imported: ImportedProfileRecord[];
  failed: ImportedProfileRecord[];
  truncated: boolean;
}

export interface SaveWorkflowInput {
  workflow: WorkflowDsl;
}

export interface WorkflowControlVm {
  maxAttempts?: number | null;
  maxRounds?: number | null;
}

export interface RunDetailVm {
  run: RunSummaryVm;
  rounds: RoundSummaryVm[];
  events?: string | null;
  progress?: unknown;
}

export interface RoundDetailVm {
  run: RunSummaryVm;
  round: RoundSummaryVm;
  graph: GraphVm;
  control?: WorkflowControlVm | null;
  controlFailure?: ControlFailureVm | null;
  requirement: string;
  selectedNodeDetail?: NodeDetailVm | null;
}

export interface ControlFailureVm {
  reasonKind: string;
  title: string;
  message: string;
  fromNodeId?: string | null;
  toNodeId?: string | null;
  target?: string | null;
  edgeOutcome?: string | null;
  proposedCount?: number | null;
  limit?: number | null;
  timestamp?: string | null;
  roundId?: string | null;
  nodeId?: string | null;
  attemptId?: string | null;
}

export interface RunGroupVm {
  run: RunSummaryVm;
  rounds: RoundSummaryVm[];
}

export interface RunSummaryVm {
  id: string;
  taskId: string;
  status: string;
  outcome?: string | null;
  startedAt: string;
  updatedAt: string;
  currentRound?: string | null;
  currentNode?: string | null;
  currentAttempt?: string | null;
  resumable: boolean;
  pauseReason?: string | null;
}

export interface RetryCurrentNodeRequest {
  projectId: string;
  taskId: string;
  runId: string;
  expectedRoundId: string;
  expectedNodeId: string;
  expectedAttemptId: string;
}

export interface RetryCurrentNodeLocatorVm {
  projectId: string;
  taskId: string;
  runId: string;
  roundId: string;
  nodeId: string;
  attemptId: string;
}

export interface RetryCurrentNodeAcceptedVm {
  operationId: string;
  locator: RetryCurrentNodeLocatorVm;
  run: RunSummaryVm;
}

export interface RoundSummaryVm {
  id: string;
  runId: string;
  index: number;
  status: string;
  outcome?: string | null;
  trigger: string;
  startedAt: string;
  currentNode?: string | null;
  artifactCount: number;
  attachmentCount: number;
}

export interface GraphVm {
  nodes: GraphNodeVm[];
  edges: GraphEdgeVm[];
  /** Structural containers enclosing nodes with a matching `dynamicGroupId`. */
  groups: GraphGroupVm[];
}

export interface GraphGroupVm {
  id: string;
  parentGroupId?: string | null;
}

export interface RuntimeDisplayVm {
  code: string;
  tone: 'success' | 'danger' | 'running' | 'warning' | 'neutral' | string;
  icon: 'check' | 'error' | 'pause' | 'dot' | string;
  terminal: boolean;
  resumable: boolean;
  reasonCode?: string | null;
  blockingError: boolean;
}

export interface GraphNodeVm {
  id: string;
  roundId?: string | null;
  nodeId?: string | null;
  sequence?: number | null;
  label: string;
  nodeType: string;
  status?: string | null;
  outcome?: string | null;
  runtimeDisplay: RuntimeDisplayVm;
  attemptId?: string | null;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
  attemptCount?: number;
  attempts?: GraphAttemptVm[];
  artifactCount: number;
  attachmentCount: number;
  current: boolean;
  retryable: boolean;
  iconKey?: string | null;
  sessionMode?: string | null;
  continueFromNodeId?: string | null;
  dynamicSummary?: DynamicSummaryVm | null;
  dynamicGroupId?: string | null;
  /// 节点的补充说明（紧凑卡片第二行）；缺省显示 `节点 id · 类型`。
  detail?: string | null;
}

export interface GraphAttemptVm {
  attemptId: string;
  sequence?: number | null;
  status: string;
  outcome?: string | null;
  runtimeDisplay: RuntimeDisplayVm;
  sessionMode?: string | null;
  acpSessionId?: string | null;
  current: boolean;
  retryable: boolean;
}

export interface GraphEdgeVm {
  /** Authored source ID; a group exit is drawn from its visual join instead. */
  definitionSource?: string;
  from: string;
  to: string;
  label: string;
  traversalCount?: number;
  lastOutcome?: string | null;
  blockedReason?: ControlFailureVm | null;
}

export interface DynamicSummaryVm {
  status: string;
  outcome?: string | null;
  internalNodeCount: number;
  groupCount: number;
  proposalCount: number;
  currentNodeIds: string[];
}

export interface DynamicGroupVm {
  id: string;
  status: string;
  depth: number;
  parentGroupId?: string | null;
  rootNodeIds: string[];
  terminalNodeIds: string[];
  mergeNodeId?: string | null;
  acceptanceNodeId?: string | null;
}

export interface DynamicProposalValidationErrorVm {
  code: string;
  message: string;
  params: Record<string, unknown>;
}

export interface DynamicProposalVm {
  id: string;
  sourceNodeId: string;
  validationStatus: string;
  validationErrors: DynamicProposalValidationErrorVm[];
  artifactPath: string;
  createdAt: string;
}

export interface DynamicDetailVm {
  summary: DynamicSummaryVm;
  graph: GraphVm;
  groups: DynamicGroupVm[];
  proposals: DynamicProposalVm[];
}

export interface NodeDetailVm {
  id: string;
  nodeId: string;
  sequence?: number | null;
  label: string;
  nodeType: string;
  provider?: string | null;
  providerDisplayName?: string | null;
  status: string;
  outcome?: string | null;
  attemptId: string;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
  current: boolean;
  startedAt: string;
  finishedAt?: string | null;
  artifactCount: number;
  attachmentCount: number;
  artifacts: AssetItemVm[];
  attachments: AssetItemVm[];
  hasProgressEvents: boolean;
  hasRawStream: boolean;
  hasWorkerRef: boolean;
  manualCheckEnabled: boolean;
  manualCheckPending: boolean;
  sessionMode?: string | null;
  continueFromNodeId?: string | null;
  acpSession?: AcpSessionVm | null;
  acpConversations?: AcpConversationVm[];
  selectedConversationKey?: string | null;
  dynamic?: DynamicDetailVm | null;
  dynamicGroupId?: string | null;
}

export interface AcpConversationVm {
  key: string;
  label: string;
  sessionId?: string | null;
  sessionMode: string;
  activeAttemptId: string;
  attempts: AcpAttemptSessionVm[];
}

export interface AcpAttemptSessionVm {
  nodeId: string;
  attemptId: string;
  sequence?: number | null;
  status: string;
  outcome?: string | null;
  current: boolean;
  sessionMode?: string | null;
  acpSessionId?: string | null;
  acpSession?: AcpSessionVm | null;
}

export interface AcpAttemptWorkspaceLocator {
  projectId: string;
  taskId: string;
  taskUuid?: string | null;
  runId: string;
  roundId: string;
  nodeId: string;
  attemptId: string;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
  branchId: string;
}

export interface AcpReentryInput extends AcpAttemptWorkspaceLocator {
  expected?: { turnId: string; operationId: string; revision: number };
  refreshLifecycle?: boolean;
}

export interface AcpReentryVm {
  notReady?: boolean;
  changed: boolean;
  historyOnly: boolean;
  maintenancePending: boolean;
  warning?: string | null;
  rawChanged: boolean;
  rawMaintenancePending: boolean;
  rawWarning?: string | null;
  lifecycle?: ConversationAttemptLifecycleVm | null;
}

export type AcpLogKind = 'timeline' | 'raw';
export type AcpLogInspectionInput = AcpAttemptWorkspaceLocator & { kind: AcpLogKind; requestId: string };
export type AcpLogRepairInput = AcpAttemptWorkspaceLocator & { kind: AcpLogKind; token: string };

export interface AcpLogInspectionVm {
  kind: AcpLogKind;
  retainedRecords: number;
  damageOffset: number;
  damageBytes: number;
  lastTrustedAt?: string | null;
  latestSeq?: number | null;
  canRepair: boolean;
  historyOnly: boolean;
  token?: string | null;
}

export interface AcpLogRepairVm {
  state: 'repaired' | 'alreadyCompleted' | 'unpublished' | 'noPending';
  historyOnly: boolean;
  generation?: number | null;
}

export interface AcpSessionVm {
  activeRole?: UserPromptRole | null;
  branchId: string;
  parentBranchId?: string | null;
  readOnly: boolean;
  historyOnly?: boolean;
  maintenancePending?: boolean;
  branchExecution?: AcpAgentExecutionVm | null;
  sessionId?: string | null;
  title?: string | null;
  roundId?: string | null;
  nodeId?: string | null;
  attemptId?: string | null;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
  provider: string;
  adapterId?: string | null;
  adapterDisplayName?: string | null;
  adapterIconKey?: string | null;
  workLocation: SessionWorkLocationVm;
  cwd?: string | null;
  providerCwd?: string | null;
  status: string;
  sessionStartedAt?: string | null;
  sessionUpdatedAt?: string | null;
  sessionElapsedSeconds?: number | null;
  timing?: AcpSessionTimingVm | null;
  restored: boolean;
  stopReason?: string | null;
  turnError?: RuntimeErrorInfoVm | null;
  systemPromptAppend?: string | null;
  config?: AcpSessionConfigVm | null;
  events: AcpUiEventVm[];
  eventPage: AcpEventPageVm;
  timelineProjection: AcpTimelineProjectionVm | null;
  pendingInteractions: AcpPromptInteractionVm[];
  availableCommands?: unknown[] | null;
  usage?: AcpUsageVm | null;
  diagnostics: AcpDiagnosticsVm;
}

export interface ActiveSessionStopVm {
  operationId: string;
  status: 'accepted' | string;
  kind: 'stop-accepted' | string;
  run?: RunSummaryVm | null;
  session?: AcpSessionVm | null;
  lifecycle?: ConversationAttemptLifecycleVm | null;
}

export interface AcpSessionQueryInput {
  traceId?: string;
  branchId?: string;
  beforeSeq?: number;
  afterSeq?: number;
  afterRevision?: number;
  beforeCursor?: string;
  afterCursor?: string;
  eventLimit?: number;
  pageSize?: number;
}

export interface AcpEventPageVm {
  diagnostic?: { code: 'acp.timeline-record-corrupt'; offset: number; count: number };
  generation?: number;
  coveredRevision?: number;
  newestRevision?: number | null;
  loadedCount: number;
  total: number;
  oldestSeq?: number | null;
  newestSeq?: number | null;
  hasOlder: boolean;
  hasNewer: boolean;
  oldestCursor?: string | null;
  newestCursor?: string | null;
}

export interface AcpSessionConfigVm {
  catalogObservedAt?: string | null;
  modelOverrideId?: string | null;
  permissionModeOverrideId?: string | null;
  autoAccept?: boolean;
  configOptionOverrides?: Record<string, string>;
  modelBoundOverrides?: Record<string, Record<string, string>>;
  currentModelId?: string | null;
  currentModelName?: string | null;
  currentModeId?: string | null;
  currentModeName?: string | null;
  models?: unknown | null;
  modes?: unknown | null;
  configOptions?: unknown | null;
  modelBoundCatalogs?: Record<string, unknown[]> | null;
}

export interface AcpUiEventVm {
  id: string;
  seq: number;
  timestamp: string;
  kind: string;
  sessionId?: string | null;
  content?: string | null;
  title?: string | null;
  toolCallId?: string | null;
  status?: string | null;
  startedSeq?: number | null;
  endedSeq?: number | null;
  startedAt?: string | null;
  endedAt?: string | null;
  timing?: AcpTimingPatchVm | null;
  raw?: unknown;
}

export interface AcpTimingPatchVm {
  sessionElapsedSeconds: number;
  revision?: number | null;
  observedAt?: string | null;
  activeTurnStartedAt?: string | null;
  activeTurnLastActivityAt?: string | null;
  permissionWaitStartedAt?: string | null;
  userWaitStartedAt?: string | null;
  waitReason?: string | null;
  paused: boolean;
  reason?: string | null;
}

export interface AcpSessionTimingVm {
  sessionElapsedSeconds: number;
  revision?: number | null;
  observedAt?: string | null;
  activeTurnStartedAt?: string | null;
  activeTurnLastActivityAt?: string | null;
  permissionWaitStartedAt?: string | null;
  userWaitStartedAt?: string | null;
  waitReason?: string | null;
  paused: boolean;
}

export interface AcpPromptInteractionIdentityVm {
  interactionId: string;
  sessionId?: string | null;
  turnId?: string | null;
  promptEventId?: string | null;
}

export interface AcpPermissionRequestVm extends AcpPromptInteractionIdentityVm {
  kind: 'permission';
  title: string;
  toolCallId?: string | null;
  options: AcpPermissionOptionVm[];
  raw: unknown;
}

export interface AcpPermissionOptionVm {
  optionId: string;
  name: string;
  kind: string;
}

export interface TurnFileLocatorVm {
  projectId: string;
  taskId: string;
  runId: string;
  roundId: string;
  nodeId: string;
  attemptId: string;
  branchId: string;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
}

export type FileChangeKindVm = 'added' | 'modified' | 'deleted' | 'renamed';

export interface FileVersionRefVm {
  id: string;
  storageKind: 'capturedBlob';
  contentHash: string;
  byteLength: number;
  encoding?: string | null;
  lineEnding?: string | null;
}

export interface TurnFileChangeVm {
  id: string;
  changeKind: FileChangeKindVm;
  logicalPath: string;
  previousLogicalPath?: string | null;
  mimeType?: string | null;
  text: boolean;
  addedLines?: number | null;
  deletedLines?: number | null;
  beforeVersion?: FileVersionRefVm | null;
  afterVersion?: FileVersionRefVm | null;
  limitationCode?: string | null;
}

export interface TurnAttachmentVm {
  id: string;
  relativePath: string;
  name: string;
  byteLength: number;
}

export interface TurnFileChangeSummaryVm {
  fileCount: number;
  addedFiles: number;
  modifiedFiles: number;
  deletedFiles: number;
  addedLines: number;
  deletedLines: number;
}

export interface TurnFileChangeSetVm {
  schemaVersion?: number;
  id: string;
  turnId: string;
  promptEventId: string;
  branchId: string;
  status: 'capturing' | 'finalized' | 'partial';
  startedAt: string;
  finishedAt?: string | null;
  summary: TurnFileChangeSummaryVm;
  changes: TurnFileChangeVm[];
  attachments: TurnAttachmentVm[];
  limitationCodes: string[];
  /** Directory relative tool paths were resolved against; display only. */
  workspaceRoot?: string | null;
}

export interface CapturedTextSnapshotVm {
  version: FileVersionRefVm;
  content: string;
}

export interface FileComparisonVm {
  changeSetId: string;
  changeId: string;
  path: string;
  stats: { addedLines?: number | null; deletedLines?: number | null };
  before?: CapturedTextSnapshotVm | null;
  after?: CapturedTextSnapshotVm | null;
  limitationCode?: string | null;
}

export interface AcpElicitationRequestVm extends AcpPromptInteractionIdentityVm {
  kind: 'elicitation';
  message: string;
  toolCallId?: string | null;
  requestedSchema: Record<string, unknown>;
  raw: unknown;
}

export type AcpPromptInteractionVm =
  | AcpPermissionRequestVm
  | AcpElicitationRequestVm;

// Navigation payload emitted after clicking "View details" in a system toast.
// It carries the complete attempt locator and a deduplication key.
export interface InterventionAttemptNavigateEventVm {
  projectId: string;
  taskId: string;
  taskUuid?: string | null;
  runId: string;
  roundId: string;
  nodeId: string;
  attemptId: string;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
  dedupKey: string;
}

export interface ScheduledViewActionPayload {
  kind: 'completion' | 'failed' | 'attentionRequired' | 'missed';
  projectId: string;
  scheduledTaskId: string;
  occurrenceId?: string | null;
  taskId?: string | null;
  runId?: string | null;
  roundId?: string | null;
  attemptId?: string | null;
  dedupKey: string;
}

export type InterventionNavigateEventVm =
  | (InterventionAttemptNavigateEventVm & { targetType: 'conversation' })
  | (ScheduledViewActionPayload & { targetType: 'scheduled' });

export interface ScheduledNotificationEventVm {
  eventId: string;
  kind: 'completion' | 'failed' | 'attentionRequired' | 'missed';
  projectId: string;
  scheduledTaskId: string;
  occurrenceId?: string | null;
  errorCode?: string | null;
  errorParams?: Record<string, unknown> | null;
  links: {
    taskId?: string | null;
    runId?: string | null;
    roundId?: string | null;
    attemptId?: string | null;
  };
  missedCount?: number | null;
}

export interface ScheduledNativeNotificationInputVm extends ScheduledNotificationEventVm {
  title: string;
  body: string;
}

export interface ScheduledRuntimeSettingsVm {
  keepAwakeEnabled: boolean;
  keepAwakeEffective: boolean;
  completionNotificationsEnabled: boolean;
  enabledJobCount: number;
  occurrenceRetentionDays: number;
  powerErrorCode?: string | null;
}

export interface ScheduledRuntimeSettingsInputVm {
  keepAwakeEnabled: boolean;
  completionNotificationsEnabled: boolean;
  occurrenceRetentionDays: number;
}

export type ImChannelKind = 'weCom' | 'feishu';
export type ImConnectionState = 'disabled' | 'connecting' | 'reconnecting' | 'connected' | 'authenticationRequired' | 'error';

export interface ImNotificationPreferencesVm {
  permission: boolean;
  elicitation: boolean;
  manualCheck: boolean;
  workflowResume: boolean;
  runSuccess: boolean;
  runFailure: boolean;
  acpTurnFinished: boolean;
}

export interface ImBindingSummaryVm {
  destinationId: string;
  conversationId: string;
  authorizedActorId: string;
  /** Platform name of the bound account; null shows a neutral label. */
  displayName: string | null;
}

export interface ImObservedBindingVm {
  destinationId: string;
  conversationId: string;
  actorId: string;
  isPrivate: boolean;
  displayName: string | null;
}

export type ImMessageUpdateMode = 'none' | 'callbackOnly' | 'anytime';

export type ImCustomAnswerSupportVm =
  | { kind: 'unsupported' }
  | { kind: 'supported'; maxChars: number };

export interface ImInteractionCapabilitiesVm {
  permissionMaxOptions: number;
  maxQuestions: number;
  singleChoiceMaxOptions: { singleQuestion: number; multiQuestion: number };
  multiChoice: { maxOptions: number; withinMultiQuestion: boolean } | null;
  freeText: { maxChars: number; multiline: boolean } | null;
  customAnswer: ImCustomAnswerSupportVm;
  decline: boolean;
}

export interface ImChannelCapabilitiesVm {
  proactiveDelivery: boolean;
  cardActions: boolean;
  privateChat: boolean;
  messageUpdate: ImMessageUpdateMode;
  interaction: ImInteractionCapabilitiesVm;
}

export interface ImConnectionIdentityVm {
  botId: string;
  displayName: string;
}

export interface ImChannelSnapshotVm {
  kind: ImChannelKind;
  enabled: boolean;
  generation: number;
  state: ImConnectionState;
  capabilities: ImChannelCapabilitiesVm;
  identity: ImConnectionIdentityVm | null;
  binding: ImObservedBindingVm | null;
  lastConnectedAtMs: number | null;
  lastErrorCode: string | null;
}

export interface ImChannelSettingsVm {
  kind: ImChannelKind;
  enabled: boolean;
  publicIdentity: string;
  credentialConfigured: boolean;
  binding: ImBindingSummaryVm | null;
  notifications: ImNotificationPreferencesVm;
  connection: ImChannelSnapshotVm | null;
}

export interface ImSettingsVm {
  channels: ImChannelSettingsVm[];
}

export interface DeleteImChannelResultVm {
  settings: ImSettingsVm;
  operationId: string;
  cleanupStatus: 'complete' | 'pending';
}

export interface SetImChannelEnabledInputVm {
    kind: ImChannelKind;
    enabled: boolean;
}

export interface SaveImNotificationPreferencesInputVm {
    kind: ImChannelKind;
    notifications: ImNotificationPreferencesVm;
}

export interface ImGenerationInputVm {
    kind: ImChannelKind;
    expectedGeneration: number;
}

export type FeishuScanMode = 'selectOrCreate' | 'reauthorizeCurrent';

export interface ImScanAuthorizationVm {
  sessionId: string;
  qrUrl: string;
  expiresAtMs: number;
}

export interface NotificationAttentionInput {
  backgroundMessageTitle?: string;
  multicaAutoTitle?: string;
  projectId?: string | null;
  taskId?: string | null;
  runId?: string | null;
  roundId?: string | null;
  nodeId?: string | null;
  attemptId?: string | null;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
}


export interface AcpDiagnosticsVm {
  rawFrameCount: number;
  eventCount: number;
  errorCount: number;
  lastError?: string | null;
  lastErrorTimestamp?: string | null;
}

export type AcpRawFrameOrder = "asc" | "desc";

export interface AcpRawFrameQueryInput {
  page?: number;
  pageSize?: number;
  search?: string;
  kind?: string;
  direction?: string;
  order?: AcpRawFrameOrder;
}

export interface AcpRawFrameVm {
  id: string;
  lineNumber: number;
  timestamp?: string | null;
  direction?: string | null;
  kind: string;
  content: string;
  contentTruncated: boolean;
}

export interface AcpRawFramePageVm {
  items: AcpRawFrameVm[];
  page: number;
  pageSize: number;
  total: number;
  hasPrevious: boolean;
  hasNext: boolean;
  order: AcpRawFrameOrder;
  search?: string | null;
  kind?: string | null;
  direction?: string | null;
}

export interface AssetItemVm {
  kind: 'artifact' | 'attachment' | string;
  name: string;
  title: string;
  tone: string;
  preview: string;
  roundId: string;
  nodeId: string;
  attemptId: string;
}

export interface AttachmentMetaVm {
  name: string;
  path: string;
  type: string;
  size: number;
}

export interface LogEntryVm {
  id: string;
  timestamp: string;
  entryType: string;
  level?: string | null;
  nodeId?: string | null;
  attemptId?: string | null;
  stage?: string | null;
  summary: string;
  source: string;
  raw: unknown;
}

export interface LogPageVm {
  items: LogEntryVm[];
  page: number;
  pageSize: number;
  total: number;
  hasPrevious: boolean;
  hasNext: boolean;
  tier: string;
  hotLimit: number;
  archiveRetentionDays: number;
}

export interface LogScopeInput {
  taskId: string;
  runId: string;
  roundId?: string | null;
  nodeId?: string | null;
  attemptId?: string | null;
}

export interface LogQueryInput {
  scope: LogScopeInput;
  source?: 'system' | 'run-events' | 'progress-events' | 'raw-stream' | string;
  page?: number;
  pageSize?: number;
  hotLimit?: number;
}

export interface StreamItemVm {
  id: string;
  title: string;
  kind: string;
  tone: string;
  content: string;
  nodeId?: string | null;
  attemptId?: string | null;
  name?: string | null;
}

export interface ContentVm {
  title: string;
  kind: string;
  content: string;
  metadata: unknown;
}

export type PrimaryModule = 'task-orchestration' | 'agent-management' | 'knowledge-base' | 'settings';

export type TaskPage =
  | { kind: 'task-list' }
  | { kind: 'workflow'; taskId: string };

type RoundSelectionContext = { contextNodeId?: string };

export type RoundSelection = RoundSelectionContext & (
  | { kind: 'round' }
  | { kind: 'requirement' }
  | { kind: 'node'; nodeId: string; attemptId?: string; outerNodeId?: string; outerAttemptId?: string }
  | { kind: 'artifact'; nodeId: string; attemptId: string; name: string }
  | { kind: 'attachment'; nodeId: string; attemptId: string; name: string }
  | { kind: 'worker-ref'; nodeId: string; attemptId: string }
  | { kind: 'event'; id: string; nodeId?: string; attemptId?: string }
  | { kind: 'log'; id: string; nodeId?: string; attemptId?: string }
);

// Conversation UI types

export type DesktopUiMode = 'conversation' | 'workbench';

export type RunModeManagementTab = 'auto' | 'workflow';

export type ContextManagementTab = 'profiles' | 'mcp' | 'skills';

export type ConversationPage =
  | { kind: 'browser' }
  | { kind: 'conversation-home' }
  | { kind: 'personal-analytics' }
  | { kind: 'scheduled-task-create' }
  | {
      kind: 'conversation-run';
      projectId: string;
      taskId: string;
      taskUuid?: string | null;
      runId: string;
      roundId?: string;
      nodeId?: string;
      attemptId?: string;
      outerNodeId?: string;
      outerAttemptId?: string;
    }
  | { kind: 'forge-history' }
  | { kind: 'run-mode-management'; initialTab?: RunModeManagementTab; templateId?: string; projectId?: string; taskId?: string; taskUuid?: string; runId?: string }
  | { kind: 'remote-tasks' }
  | { kind: 'agents' }
  | { kind: 'contexts'; tab?: ContextManagementTab }
  | { kind: 'scheduled-tasks' }
  | { kind: 'scheduled-task-detail'; projectId: string; scheduledTaskId: string; taskId?: string; runId?: string; occurrenceId?: string }
  | { kind: 'connections-terminal' }
  | { kind: 'settings' };

// Connections & Terminal (managed user-level module)

export type ConnectionAuthMethod = 'password' | 'publicKey';
export type ConnectionEnvironment = 'test' | 'stage' | 'prod';

/** Flat list summary: the connection entity plus the display / integrity signals
 *  the list needs. Secrets are never present. */
export interface ServerConnectionVm {
  id: string;
  name: string;
  host: string;
  port: number;
  username: string;
  authMethod: ConnectionAuthMethod;
  keyPath?: string | null;
  jumpRef?: string | null;
  env: ConnectionEnvironment;
  createdAt: string;
  updatedAt: string;
  credentialRef: boolean;
  jumpLabel?: string | null;
  jumpMissing: boolean;
}

/** Write model for create / update. `secret` carries the credential to persist to
 *  the OS store (when present); `clearSecret` removes a previously saved one. */
export interface ServerConnectionInput {
  name: string;
  host: string;
  port: number;
  username: string;
  authMethod: ConnectionAuthMethod;
  keyPath?: string | null;
  jumpRef?: string | null;
  env: ConnectionEnvironment;
  secret?: string | null;
  clearSecret?: boolean;
}

export interface RecentConnectionVm {
  connectionRef?: string | null;
  host: string;
  username: string;
  env: ConnectionEnvironment;
  lastConnectedAt: string;
  reconnectable: boolean;
}

// Terminal sessions (transient, in-memory; local in Phase B + remote in Phase C)

export type TerminalSessionKind = 'local' | 'remote';

/** What a pop-out detached window hosts. */
export type DetachedWindowKind = 'terminal' | 'connections';

export interface DetachedWindowVm {
  label: string;
}
export type TerminalSessionStatus = 'Connecting' | 'AwaitingAuth' | 'Connected' | 'Closed';

/** 发起终端会话的对话 run 定位（连接 MCP 工具路径；手动打开时缺省）。 */
export interface ConnectionRunLocatorVm {
  projectId: string;
  taskId: string;
  runId: string;
}

/** Read model of a live terminal session for the tab bar. */
export interface TerminalSessionVm {
  sessionId: string;
  scopeKey?: string | null;
  kind: TerminalSessionKind;
  cwd?: string | null;
  /** Free-form tab title override (remote sessions: `连接名 (host:port)`). */
  label?: string | null;
  status: TerminalSessionStatus;
  pendingAuth?: { message: string; prompts: TerminalAuthPromptVm[] };
  /** 发起该会话的对话 run；口令输入据此路由回会话内输入框。 */
  origin?: ConnectionRunLocatorVm | null;
}

/** 修复11前端：SSH keyboard-interactive 单条提示（RFC 4256）。
 *  `echo=false` 的提示内容敏感，前端用密码样式输入框。 */
export interface TerminalAuthPromptVm {
  text: string;
  echo: boolean;
}

/** Event payload pushed over the pty output / exit / auth channels. */
export type TerminalEventVm =
  | {
      event: 'output';
      sessionId: string;
      base64: string;
      /** T14: absolute stream cursor through this chunk (bytes ever produced). */
      endOffset: number;
    }
  | { event: 'exited'; sessionId: string; exitCode: number; status: TerminalSessionStatus }
  /** 修复11前端：多提示认证负载（RFC 4256 keyboard-interactive）。`instructions`
   *  可为空字符串；`prompts` 按序对应提交的 answers；为 0 时前端立即发空数组。 */
  | {
      event: 'authPrompt';
      scopeKey?: string | null;
      sessionId: string;
      /** 连接名（标题展示），旧负载没有；缺失时回退会话标签。 */
      name?: string | null;
      instructions: string;
      prompts: TerminalAuthPromptVm[];
      origin?: ConnectionRunLocatorVm | null;
    }
  | { event: 'failed'; sessionId: string; scopeKey?: string | null; code: string; params: Record<string, unknown> };

/**
 * T14: a terminal-history snapshot with its ABSOLUTE stream cursors.
 * `base64` spans `base..end` in the session's total output stream. The view
 * joins its live event stream on `end`: live chunks are appended after the
 * snapshot with no gap or duplication, and `trimmed` marks output the backend
 * no longer retains (the snapshot is not contiguous with what the view may
 * already have seen).
 */
export interface TerminalHistorySnapshotVm {
  base64: string;
  base: number;
  end: number;
  trimmed: boolean;
}

export interface ScheduledTaskVm {
  id: string;
  projectId: string;
  workspaceName: string;
  title: string;
  enabled: boolean;
  mode: 'direct' | 'workflow' | 'auto' | string;
  sessionPolicy: 'new' | 'continuous' | string;
  schedule: ScheduledScheduleSpec;
  nextAt?: string | null;
  status: 'enabled' | 'paused' | 'completed' | 'failed' | string;
  lastTriggerAt?: string | null;
  lastTriggerStatus?: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface ScheduledOccurrenceVm {
  id: string;
  scheduledTaskId: string;
  scheduledAt: string;
  triggerKind: 'scheduled' | 'manual' | string;
  status: 'pending' | 'running' | 'retrying' | 'succeeded' | 'failed' | 'skipped' | 'missed' | 'attention_required' | string;
  attempt: number;
  errorCode?: string | null;
  errorParams?: Record<string, unknown> | null;
  taskId?: string | null;
  runId?: string | null;
  roundId?: string | null;
  attemptId?: string | null;
  startedAt?: string | null;
  finishedAt?: string | null;
}

export interface ScheduledOccurrenceLinksVm {
  taskId?: string | null;
  runId?: string | null;
  roundId?: string | null;
  attemptId?: string | null;
  nodeId?: string | null;
}

export interface ScheduledTriggerPayloadVm {
  projectId: string;
  scheduledTaskId: string;
  occurrenceId: string;
  triggerKind: 'scheduled' | 'manual';
  scheduledAt?: string | null;
  acceptedAt: string;
  instructionSummary: string;
  contentFingerprint: string;
  links: ScheduledOccurrenceLinksVm;
}

export interface ScheduledExecutionHistoryVm {
  projectId: string;
  scheduledTaskId: string;
  taskId: string;
  runId: string;
  firstAcceptedAt: string;
  lastAcceptedAt: string;
  occurrenceCount: number;
  latestOccurrenceId: string;
  latestSummary: string;
  latestContentFingerprint: string;
  availability: 'available' | 'unavailable';
  run?: ConversationRunSummaryVm | null;
  error?: { code: string; params: Record<string, unknown> } | null;
}

export interface ScheduledExecutionHistoryPageVm {
  items: ScheduledExecutionHistoryVm[];
  nextCursor?: string | null;
}

export interface ScheduledExecutionHistoryDeleteInputVm {
  projectId: string;
  scheduledTaskId: string;
  taskId: string;
  runId: string;
  throughOccurrenceId: string;
}

export interface ScheduledExecutionHistoryDeleteResultVm extends ScheduledExecutionHistoryDeleteInputVm {
  status: 'completed' | 'failed';
  code?: string | null;
  params: Record<string, unknown>;
}

export interface ScheduledTaskDiagnosticsVm {
  scheduledTaskId: string;
  projectId: string;
  nextAt?: string | null;
  lastStatus?: string | null;
  lastError?: string | null;
  runCount: number;
  retryCount: number;
  occurrences: ScheduledOccurrenceVm[];
}

export interface RunScheduledTaskResultVm {
  occurrence: ScheduledOccurrenceVm;
  taskId?: string | null;
  runId?: string | null;
  roundId?: string | null;
  attemptId?: string | null;
}

export type ScheduledEveryUnit = 'minutes' | 'hours';
export type ScheduledAtDisambiguation = 'earlier' | 'later';
export type ScheduledOverlapPolicy = 'skip_when_running' | 'retry_when_busy';
export type ScheduledSessionPolicy = 'new' | 'continuous';
export type ScheduledRepeatPreset =
  | 'Hourly'
  | 'Daily'
  | 'Weekdays'
  | { Weekly: { weekdays: string[] } };
export type ScheduledScheduleSpec =
  | { kind: 'At'; at: string; timezone: string }
  | { kind: 'Every'; every: { value: number; unit: ScheduledEveryUnit }; anchorAt: string; timezone: string }
  | { kind: 'Repeat'; preset: ScheduledRepeatPreset; hour: number; minute: number; timezone: string }
  | { kind: 'Cron'; expression: string; timezone: string };

export type ScheduledScheduleInput =
  | {
      kind: 'At';
      localDate: string;
      localTime: string;
      timezone: string;
      disambiguation: ScheduledAtDisambiguation;
    }
  | { kind: 'Every'; every: { value: number; unit: ScheduledEveryUnit }; anchorAt: string; timezone: string }
  | { kind: 'Repeat'; preset: ScheduledRepeatPreset; hour: number; minute: number; timezone: string }
  | { kind: 'Cron'; expression: string; timezone: string };

export interface CreateScheduledTaskInput extends ConversationCreateInput {
  schedule: ScheduledScheduleInput;
  overlapPolicy: ScheduledOverlapPolicy;
  sessionPolicy?: ScheduledSessionPolicy;
}

export interface ScheduledTaskEditVm {
  scheduledTaskId: string;
  projectId: string;
  content: string;
  attachmentNames: string[];
  quotes: UserPromptQuote[];
  runMode: 'direct' | 'workflow' | 'auto' | string;
  workflowTemplateId?: string | null;
  includeOptionalEntry?: boolean | null;
  directConfig?: ConversationDirectConfigVm | null;
  autoConfig?: ConversationAutoConfigVm | null;
  schedule: ScheduledScheduleSpec;
  overlapPolicy: ScheduledOverlapPolicy;
  sessionPolicy: ScheduledSessionPolicy;
  directAgentType?: string | null;
  expectedUpdatedAt: string;
}

export interface UpdateScheduledTaskInput {
  scheduledTaskId: string;
  projectId: string;
  expectedUpdatedAt: string;
  content: string;
  runMode: string;
  workflowTemplateId?: string | null;
  includeOptionalEntry?: boolean | null;
  directConfig?: ConversationDirectConfigVm | null;
  autoConfig?: ConversationAutoConfigVm | null;
  attachmentPaths?: string[] | null;
  /** Omitted keeps the stored quotes; a list keeps only the stored quotes with these ids. */
  quotes?: UserPromptQuote[];
  schedule: ScheduledScheduleInput;
  overlapPolicy: ScheduledOverlapPolicy;
  sessionPolicy: ScheduledSessionPolicy;
}

export interface ConversationWorkspaceVm {
  projectId: string;
  workspacePath: string;
  name: string;
}

export type ConversationLoadStatus = 'not-loaded' | 'loading' | 'ready' | 'error';

export interface ConversationPageLoadVm {
  status: ConversationLoadStatus;
  nextCursor?: string | null;
}

export interface ConversationListItemErrorVm {
  code: string;
  params: Record<string, unknown>;
}

export interface ConversationSidebarBootstrapVm {
  workspaces: ConversationWorkspaceVm[];
  pinRefs: PinRef[];
  lastActiveWorkspaceId?: string | null;
  preferences: Record<string, unknown>;
}

export interface ConversationTaskRowVm {
  /** Client-only, scoped to the loaded task instance. Equal phases can span an entire turn. */
  activityRevision?: number;
  projectId: string;
  taskId: string;
  taskUuid?: string | null;
  origin?: 'forge' | 'forge-trial' | null;
  title: string;
  autoTitle: boolean;
  runMode: 'direct' | 'auto' | 'workflow';
  workflowTemplateId?: string | null;
  agentIdentity?: ConversationAgentIdentityVm | null;
  lastActivityAt?: string | null;
  activity?: ConversationTaskActivityVm | null;
  unreadTerminalResult?: ConversationTerminalResultVm | null;
  /** Direct conversation with an agent identity and a terminal result to mark unread again. */
  canMarkUnread?: boolean;
  latestRun?: ConversationRunSummaryVm | null;
  runs: ConversationRunSummaryVm[];
  runHistoryStatus: ConversationLoadStatus;
  runsNextCursor?: string | null;
  pinned: boolean;
  resident?: boolean;
  pinnedOrder?: number | null;
  scheduledTaskId?: string | null;
}

export interface AcpActivityDetailQueryInput {
  branchId: string;
  sessionId: string;
  activityStartSeq: number;
  activityEndSeq: number;
  earlierCursor?: string | null;
  limit?: number;
}

export interface AcpActivityDetailVm {
  items: AcpUiEventVm[];
  hasMoreEarlier: boolean;
  earlierCursor?: string | null;
}

export interface AcpToolDetailQueryInput {
  branchId: string;
  sessionId: string;
  eventId: string;
  toolCallId?: string | null;
}

export interface AcpToolDetailVm {
  event?: AcpUiEventVm | null;
}

export interface AcpCompactionSummaryQueryInput {
  branchId: string;
  eventId: string;
}

export interface AcpCompactionSummaryVm {
  markdown: string | null;
}

export interface AcpTimelineProjectionVm {
  agents: AcpAgentExecutionVm[];
  todoEntries: Array<{ content?: string; status?: string; priority?: string }>;
}

export interface AcpAgentExecutionVm {
  agentExecutionId: string;
  parentAgentExecutionId?: string | null;
  attemptId?: string | null;
  executionStatus: string;
  /** Latest canonical native Agent state event sequence, not the last content sequence. */
  providerStateSeq?: number | null;
  eventCount: number;
  toolCallCount: number;
  readFileCount: number;
  writtenFileCount: number;
  hasAttention: boolean;
  title?: string | null;
  description?: string | null;
  todoEntries: Array<{ content?: string; status?: string; priority?: string }>;
}

export interface ConversationTaskActivityVm {
  phase: string;
  stopping: boolean;
  /** Present for phase `background`; judged by isDirectBackgroundActive. */
  backgroundControl?: DirectBackgroundControl | null;
}

export interface ConversationTerminalResultVm {
  eventId: string;
  runId: string;
  kind: 'completed' | 'stopped' | 'failed' | 'new-message';
  occurredAt: string;
}

export interface ConversationTerminalResultAcknowledgementVm {
  acknowledged: boolean;
  unreadTerminalResult?: ConversationTerminalResultVm | null;
}

export interface ConversationRunSummaryVm {
  runId: string;
  status: string;
  outcome?: string | null;
  startedAt: string;
  updatedAt: string;
  currentRound?: string | null;
  currentNode?: string | null;
  resumable: boolean;
}

export interface ConversationSidebarVm {
  // A single search target outside the regular paging window; its row stays in tasksByWorkspace.
  locatedTask?: Pick<ConversationTaskRowVm, 'projectId' | 'taskId' | 'taskUuid'> | null;
  loadStatus: ConversationLoadStatus;
  workspaces: ConversationWorkspaceVm[];
  pinRefs: PinRef[];
  pinnedTasks: ConversationTaskRowVm[];
  pinnedTaskPage: ConversationPageLoadVm;
  // Cross-workspace recent conversations; shown for any workspace count.
  recentTasks: ConversationRecentTaskRowVm[];
  recentTaskPage: ConversationPageLoadVm;
  tasksByWorkspace: Record<string, ConversationTaskRowVm[]>;
  workspaceTaskPages: Record<string, ConversationPageLoadVm>;
  lastActiveWorkspaceId?: string | null;
  preferences?: Record<string, unknown> | null;
}

export interface ConversationTaskPageVm {
  projectId: string;
  tasks: ConversationTaskRowVm[];
  nextCursor?: string | null;
  errors: ConversationListItemErrorVm[];
}

export interface ConversationPinnedTaskPageVm {
  tasks: ConversationTaskRowVm[];
  nextCursor?: string | null;
  errors: ConversationListItemErrorVm[];
}

/** Cross-workspace recent row: the shared task row plus the owning workspace name. */
export interface ConversationRecentTaskRowVm extends ConversationTaskRowVm {
  workspaceName: string;
}

export interface GenerationHistoryQuery {
  projectId?: string;
  origin?: NonNullable<ConversationTaskRowVm['origin']>;
  query?: string;
  cursor?: string;
  limit?: number;
}

export interface ConversationRecentTaskPageVm {
  tasks: ConversationRecentTaskRowVm[];
  nextCursor?: string | null;
  errors: ConversationListItemErrorVm[];
}

export interface ConversationRunSummaryPageVm {
  projectId: string;
  taskId: string;
  taskUuid?: string | null;
  runs: ConversationRunSummaryVm[];
  nextCursor?: string | null;
  errors: ConversationListItemErrorVm[];
}

export interface PinRef {
  projectId: string;
  taskId: string;
}

export interface ConversationRuntimeFacetVm {
  status: string;
  outcome?: string | null;
  pauseReason?: string | null;
  resumable: boolean;
  current: boolean;
  active: boolean;
  continuable: boolean;
  phase: string;
  revision?: number | null;
}

export interface ConversationControlFacetVm {
  mode: 'runtime-controlled' | 'non-runtime-controlled';
  transitionCause?: 'runtime-interrupted' | 'manual-follow-up' | 'workflow-continued' | 'runtime-terminal';
}

export interface ConversationAcpFacetVm {
  revision?: number;
  turnId?: string | null;
  promptEventId?: string | null;
  sessionAvailability: 'established' | 'restorable' | 'unavailable' | 'closing';
  liveTurnActivity: 'idle' | 'starting' | 'accepted' | 'running' | 'cancel-requested';
  latestTurnStatus: 'none' | 'completed' | 'cancelled' | 'failed';
  stopping: boolean;
  stopReason?: string | null;
  turnError?: RuntimeErrorInfoVm | null;
  operationId?: string | null;
}

export interface DirectBackgroundControl {
  sessionId: string;
  connectionGeneration: number;
  activeTools: number;
  expiresAtMs: number;
}

export interface ConversationComposerVm {
  backgroundControl?: DirectBackgroundControl | null;
  mode: 'normal' | 'runtime-active' | 'stopping' | 'invalid-workflow' | 'runtime-error' | 'interaction-blocked' | 'submitting' | string;
  submitTarget: 'acp-prompt' | 'queue-prompt' | 'permission-response' | 'none' | string;
  processingKind: 'sending' | 'launching' | 'processing' | 'thinking' | 'tool' | 'compacting' | 'responding' | 'stopping' | 'launching-next-node' | string;
  statusKey?: string | null;
  canStop: boolean;
  lockInput: boolean;
  supersededBy?: ConversationSessionTargetVm | null;
}

export interface ConversationSessionTargetVm {
  roundId: string;
  nodeId: string;
  attemptId: string;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
  pathLabel: string;
}

export interface AppExitRequestVm {
  requestId: string;
}

export type AppExitDecision = 'proceed' | 'cancel';
export type MainWindowCloseOutcome = 'window-closed' | 'app-exiting';

export interface ResolveAppExitInput {
  requestId: string;
  decision: AppExitDecision;
}

export interface UpdateAppExitPreparationInput {
  requestId: string;
  closeId: string;
  phase: 'saving' | 'awaiting-decision';
}

export type ConversationQueuedPromptState = 'queued' | 'editing' | 'dispatching';

export interface ConversationQueuedPromptVm {
  id: string;
  /** Durable lifecycle state; every state stays visible in the projection. */
  state: ConversationQueuedPromptState;
  contentPreview: string;
  attachmentCount: number;
  quoteCount: number;
  workspaceFileCount: number;
  roleName?: string | null;
  createdAt: string;
}

export type DiffQuoteOrigin = 'workingTreeStaged' | 'workingTreeUnstaged' | 'commit' | 'pullRequest' | 'agentTurn';

export type UserPromptQuoteSource =
  | { kind: 'agentMessage'; messageKey: string }
  /** `label` is a workspace-relative path, run-directory path, or attachment name. */
  | { kind: 'file'; label: string; startLine: number; endLine: number }
  | { kind: 'diff'; path: string; origin: DiffQuoteOrigin; revision?: string | null; scope: 'selection' | 'file' };

export interface UserPromptQuote {
  id: string;
  /** Empty in timeline history for whole-file diffs; the Agent received the full text. */
  text: string;
  source: UserPromptQuoteSource;
}

export interface UserPromptRole {
  profileId: string;
  name: string;
  content: string;
}

/** Non-secret, agent-visible spec for a server connection attached to a
 *  conversation. Matches the backend `ConnectionSpec` (never carries a private
 *  key path or any credential). */
export interface ConnectionRefVm {
  id: string;
  name: string;
  host: string;
  port: number;
  username: string;
  authMethod: ConnectionAuthMethod;
  env: ConnectionEnvironment;
  jumpRef?: string | null;
}

export interface ConversationPromptInput {
  displayText: string;
  quotes: UserPromptQuote[];
  role?: UserPromptRole | null;
  workspaceFiles?: PromptWorkspaceFileRef[];
}

export type PromptWorkspaceFileRef =
  | { kind: 'workspace'; projectId: string; relativePath: string }
  | { kind: 'artifact'; locator: TurnFileLocatorVm & { taskUuid?: string | null }; name: string }
  | { kind: 'turn-file'; locator: TurnFileLocatorVm & { taskUuid?: string | null }; changeSetId: string; changeId: string }
  | { kind: 'turn-attachment'; locator: TurnFileLocatorVm & { taskUuid?: string | null }; changeSetId: string; attachmentId: string }
  | { kind: 'git-file'; projectId: string; workspacePath: string | null; relativePath: string };

export interface RightWorkspaceFileTargetVm {
  source: PromptWorkspaceFileRef;
  projectId: string;
  name: string;
  absolutePath: string | null;
  relativePath: string | null;
  relativeBase: 'attempt' | 'workspace' | 'attachment' | null;
  workspacePath: string | null;
  byteLength: number | null;
  mimeType: string;
  availability: { kind: 'available' } | { kind: 'unavailable'; code: string; params: Record<string, unknown> };
}

export interface ConversationPromptQueueVm {
  revision: number;
  items: ConversationQueuedPromptVm[];
  maxItems: number;
  dispatchMode: 'auto' | 'manual';
  autoDispatchSuspended: boolean;
  suspensionReason?: 'stopped' | 'failed' | null;
  /** The durable queue file could not be read; the panel must surface it. */
  storageError: boolean;
}

export interface RuntimeResumeOfferVm {
  locator: { projectId: string; taskId: string; runId: string; roundId: string; nodeId: string; attemptId: string; outerNodeId?: string | null; outerAttemptId?: string | null };
  sourceIdentity: { taskUuid: string; runUuid: string };
  kind: 'continueCurrentAttempt' | 'recoverCompletedAttempt';
  boundary: { kind: 'runExecution' | 'dynamicLeaf'; revision: number };
}
export interface RuntimeResumeInspectionVm {
  offer: RuntimeResumeOfferVm;
  readiness: { kind: 'ready' } | { kind: 'busy'; reason: 'starting' | 'promptActive' };
  pauseReason?: string | null;
}

export interface ConversationAttemptLifecycleVm {
  runtimeResume?: RuntimeResumeInspectionVm | null;
  executionError?: AcpExecutionErrorVm | null;
  runtime: ConversationRuntimeFacetVm;
  control: ConversationControlFacetVm;
  acp: ConversationAcpFacetVm;
  displayStatus: string;
  runtimeDisplay: RuntimeDisplayVm;
  continueKind?: 'continue-current-attempt' | 'recover-completed-attempt' | null;
  composer: ConversationComposerVm;
  promptQueue?: ConversationPromptQueueVm | null;
}

export interface AcpExecutionErrorVm {
  owner: { turnId: string; operationId: string; revision: number };
  error: RuntimeErrorInfoVm;
}

export interface ConversationSessionLeafVm {
  roundId: string;
  nodeId: string;
  attemptId: string;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
  pathLabel: string;
  status: string;
  outcome?: string | null;
  runtimeDisplay: RuntimeDisplayVm;
  lifecycle?: ConversationAttemptLifecycleVm | null;
  current: boolean;
  inherited?: boolean;
  manualCheckPending: boolean;
  startedAt?: string | null;
  finishedAt?: string | null;
  sessionId?: string | null;
  sessionEstablished?: boolean;
  workLocation: SessionWorkLocationVm;
  artifactCount: number;
  attachmentCount: number;
}

export interface ConversationSessionTreeVm {
  rounds: ConversationRoundNodeVm[];
  selectedSessionKey?: string | null;
}

export interface ConversationRoundNodeVm {
  roundId: string;
  index: number;
  label: string;
  status: string;
  runtimeDisplay: RuntimeDisplayVm;
  nodes: ConversationTreeNodeVm[];
}

export interface ConversationTreeNodeVm {
  nodeId: string;
  label: string;
  nodeType: string;
  status: string;
  runtimeDisplay: RuntimeDisplayVm;
  attempts: ConversationSessionLeafVm[];
  outerNodes?: ConversationTreeNodeVm[];
}

export type ExecutionPlanSaveTarget = 'current' | 'next' | 'current-and-next';

export interface ExecutionPlanTargetResultVm {
  target: ExecutionPlanSaveTarget;
  committed: boolean;
  planRevision?: number | null;
  authoringRevision?: number | null;
  error?: { code: string; context?: Record<string, unknown> } | null;
}

export interface ExecutionPlanViewVm {
  projectId: string;
  taskId: string;
  taskUuid: string;
  runId: string;
  runMode: 'workflow' | 'auto' | string;
  runStatus: string;
  runOutcome?: string | null;
  planRevision: number;
  authoringRevision: number;
  executionRevision: number;
  currentEditable: boolean;
  diverged: boolean;
  currentRound?: string | null;
  currentNode?: string | null;
  currentAttempt?: string | null;
  currentWorkflow?: WorkflowDsl | null;
  currentModelBindings?: WorkflowModelBindings | null;
  currentAutoConfig?: ConversationAutoConfigVm | null;
  nextWorkflow?: WorkflowDsl | null;
  nextModelBindings?: WorkflowModelBindings | null;
  nextAutoConfig?: ConversationAutoConfigVm | null;
}

export interface ExecutionPlanSaveCommandVm {
  projectId: string;
  taskId: string;
  taskUuid: string;
  runId: string;
  operationId?: string | null;
  target: ExecutionPlanSaveTarget;
  expectedPlanRevision: number;
  expectedAuthoringRevision: number;
  expectedRunStatus: string;
  expectedCurrentRound?: string | null;
  expectedCurrentNode?: string | null;
  expectedCurrentAttempt?: string | null;
  workflow?: { workflow: WorkflowDsl; modelBindings: WorkflowModelBindings } | null;
  autoConfig?: ConversationAutoConfigVm | null;
}

export interface ExecutionPlanPreflightVm {
  planRevision: number;
  authoringRevision: number;
  executionRevision: number;
  runStatus: string;
  runOutcome?: string | null;
  currentRound?: string | null;
  currentNode?: string | null;
  currentAttempt?: string | null;
  currentEditable: boolean;
  diverged: boolean;
  blocking: Array<{ code: string; context?: Record<string, unknown> }>;
  affectedNodeIds: string[];
  resumeIdentityRisks: Array<{ code: string; context?: Record<string, unknown> }>;
}

export interface ExecutionPlanSaveResultVm {
  operationId?: string | null;
  complete: boolean;
  planRevision: number;
  authoringRevision: number;
  executionRevision: number;
  diverged: boolean;
  targets: ExecutionPlanTargetResultVm[];
}

export interface ConversationRunVm {
  /// The remote workflow owns run and node retries.
  remoteManaged?: boolean;
  projectId: string;
  taskId: string;
  taskUuid?: string | null;
  runId: string;
  runMode: 'direct' | 'auto' | 'workflow';
  /// 任务来源（'forge' | 'forge-trial' | ''）——Forge 会话隐藏铸造入口（G3）。
  origin?: string;
  workflowTemplateId?: string | null;
  directConfig?: ConversationDirectConfigVm | null;
  agentIdentity?: ConversationAgentIdentityVm | null;
  lastActivityAt?: string | null;
  runStatus: string;
  runOutcome?: string | null;
  sessionTree: ConversationSessionTreeVm;
  activeSessions: ConversationActiveSessionVm[];
  inputAttachments: AssetItemVm[];
  workflowStatus: string;
  workflowValid: boolean;
  workflowError?: WorkflowErrorVm | null;
  workflowJson?: string | null;
  workflowGraph: GraphVm;
  resumable: boolean;
  pauseReason?: string | null;
  runtimeErrorMessage?: string | null;
  runtimeError?: RuntimeErrorInfoVm | null;
  scheduledTaskId?: string | null;
  worktree?: ConversationRunWorktreeVm | null;
  sealed?: boolean;
  rerunSuccessorRunId?: string | null;
  rerunOrigin?: {
    sourceRunId: string;
    sourceRunUuid?: string | null;
    sourceRoundId: string;
    sourceRoundIndex: number;
    sourceNodeId: string;
    sourceAttemptId: string;
    operationId: string;
    inheritedTraceSequence: number;
    sourceAuthoringRevision: number;
  } | null;
  /** Non-secret connections bound to this conversation run. Drives the
   *  "connection reference" card; the agent's hidden context and connection MCP
   *  tool scope read the same specs. Never carries a key path or credential. */
  connections?: ConnectionRefVm[];
}

export interface ScheduledTaskConfig {
  schedule: ScheduledScheduleInput;
  overlapPolicy: ScheduledOverlapPolicy;
  sessionPolicy: ScheduledSessionPolicy;
}

export interface RuntimeErrorInfoVm {
  code: {
    domain: string;
    code: string;
  };
  domain: string;
  recovery: string;
  retryPolicy?: unknown | null;
  params?: Record<string, unknown> | null;
  diagnostic: string;
  raw?: unknown | null;
}

export type ConversationRunLocatorVm = Pick<ConversationRunVm, 'projectId' | 'taskId' | 'taskUuid' | 'runId'>;

export interface ConversationCreateResultVm {
  task: ConversationTaskRowVm;
  run: ConversationRunVm;
}

/// 工作流铸造入口 A 的源会话摘要（composer 预填用）。
export interface ForgeSourceDigestVm {
  title: string;
  markdown: string;
}

/// Backend-owned material locator. Labels, paths and document bodies are not write inputs.
export type ForgeSourceItemVm =
  | { catalog: 'profile'; source: 'built-in' | 'global'; assetId: string }
  | { catalog: 'skill' | 'plugin'; source: 'built-in' | 'global' | 'project'; assetId: string }
  | { catalog: 'pluginPackage'; source: 'global' | 'project'; pluginId: string; excludedAssetIds: string[] };

/// 素材的结构化摘要（composer 预填；文案由前端按界面语言拼装）。
export interface ForgeSourceSummaryVm {
  name: string;
  source: 'built-in' | 'global' | 'project';
  kind: 'role' | 'skill' | 'command' | 'agent' | 'pluginPackage';
  /** Included assets after exclusions, only for package summaries. */
  assetCount?: number;
  origin?: string | null;
  description: string;
}

/// 阶段失败后的去向。`new-round` 回到流程起点，`{ 'new-round': stage }` 从指定阶段
/// 开始下一轮；`goto` 跳回指定阶段，`continueSession` 表示沿用它上一次的会话。
export type ForgeOnFailureVm =
  | 'retry'
  | 'manual-check'
  | 'end'
  | 'new-round'
  | { 'new-round': string }
  | { goto: string; continueSession?: boolean };

export interface ForgeQuestionVm {
  question: string;
  /// 待澄清项的推荐答案：用户可以直接采用，不必自己组织语言。
  recommendation?: string | null;
}

/// Forge Spec（后端 serde camelCase 投影;role 的 custom 变体为对象）。
export interface ForgeStageVm {
  dependencies?: WorkflowDependency[];
  /// stage 的稳定身份：修改既有 stage 时按它对齐，也是编译后的节点 id。
  id?: string;
  role: string | { custom: { profileName: string } };
  goal: string | Record<'input' | 'output' | 'boundary' | 'acceptance', string> | { original: string | null };
  /// custom 角色的完整职责正文(与 goal 分离;对话反哺的可编辑面)。
  roleDefinition?: string | null;
  /// 已铸造角色的 profile id(系统回填;重编译按 id 原地更新)。
  profileId?: string | null;
  artifact?: string | null;
  outputKind: 'json' | 'markdown' | 'none';
  schemaHint?: unknown;
  successCondition?: string | null;
  onFailure: ForgeOnFailureVm;
  manualCheck: boolean;
}

export interface ForgeParallelGroupVm {
  id: string;
  branches: Array<{ id: string; stages: string[] }>;
  maxParallel: number;
  onFailure: ForgeOnFailureVm;
}

export interface ForgeWorkflowVm {
  parallelGroups?: ForgeParallelGroupVm[];
  id?: string;
  name: string;
  stages: ForgeStageVm[];
}

/** 一条已决定的未决项。 */
export interface ForgeAnswerVm {
  question: string;
  answer: string;
}

export interface ForgeSpecVm {
  /** Preview-only, derived from this revision; absent on definition-only receipts. */
  diagnostics?: ForgeErrorVm[];
  draftRepairPrompt?: string;
  dependencyCandidates?: DependencyCandidate[];
  dependencyPlan?: DependencyDecision[];
  revision?: number;
  /** Only present during the interview. Approval belongs to one backend-validated prompt, not this view. */
  consensus?: string;
  specVersion: string;
  name?: string | null;
  intent: string;
  /// 后端 skip_serializing_if 空时不序列化,前端按可选契约兜底。
  sourceSkills?: string[];
  workflows?: ForgeWorkflowVm[];
  /// 后端统一序列化为对象；字符串形态只在旧存档里出现。
  openQuestions?: Array<string | ForgeQuestionVm>;
  /// 用户已决定的问题（采用推荐或自定义回答），按问题最新一条；已决定的不会出现在 openQuestions。
  answeredQuestions?: ForgeAnswerVm[];
  /** Archive projection for the current draft revision, never a writable approval. */
  answerReviewRequired?: boolean;
  /// ForgePreview 顶层字段（serde flatten 后与 Spec 同层）：逐成员发布投影，
  /// 以草稿工作流稳定 ID 为键。旧版后端/浏览器桩不返回时按未发布兜底展示由
  /// 调用方决定，这里只声明契约。
  publications?: Record<string, ForgeMemberPublicationVm>;
}

/** 逐成员的发布状态：后端 ForgePreview 投影（camelCase，state 为 kebab-case）。 */
export interface ForgeMemberPublicationVm {
  state: 'published' | 'modified' | 'pending' | 'unverified' | 'unpublished';
  trial?: ForgeTrialInfo;
  /** published 成员已提交的模板 id；其余状态不带。 */
  templateId?: string;
}

/// Spec 校验错误的结构化投影：前端按 `code` 本地化，`context` 是错误的字段明细。
export interface ForgeErrorVm {
  code: string;
  context: Record<string, unknown>;
}

/// `forge_compile` 的结果：落库成功，或 Spec 可修正（未落库任何模板）。
export interface ForgeTrialInfo {
  templateId: string;
  revision: string;
  group: { branches: number; cap: number } | null;
}

export type ForgeCompileOutcomeVm =
  | {
    status: 'saved';
    trial: ForgeTrialInfo | null;
    spec?: ForgeSpecVm | null;
    /// 与 Spec.workflows 下标对齐的模板 id。
    templateIds: string[];
    createdCount: number;
    updatedCount: number;
    templates: WorkflowTemplateStore | null;
  }
  | {
    status: 'repairable';
    errors: ForgeErrorVm[];
    /// 交回铸造对话的修正提示词：首行是用户可见的进行态提示，其余在隐藏区段内。
    repairPrompt: string;
  };

export interface PluginImportBlockerVm {
  code: 'unsupported-directory' | 'unsupported-file' | 'hidden-entry' | 'special-entry'
    | 'depth-limit' | 'file-size-limit' | 'bundle-size-limit' | 'file-count-limit' | 'inspection-incomplete';
  /** Displayable path relative to the Skill root; omitted when it cannot be disclosed. */
  path?: string;
  /** Bytes for size limits; levels or files for depth and count limits. */
  limit?: number;
}

/// 已安装的 plugin 及其可铸造素材（入口 C）。
export interface InstalledPluginAssetVm {
  importable: boolean;
  importBlocker?: PluginImportBlockerVm;
  kind: 'skill' | 'command' | 'agent';
  name: string;
  description: string;
  assetId: string;
}

export interface InstalledPluginVm {
  providerId: string;
  provenance: 'host-inventory' | 'manual-directory' | 'desktop-bundled' | 'desktop-registry';
  canForget?: boolean;
  unavailable?: boolean;
  name: string;
  displayName: string;
  description: string;
  version: string;
  pluginId: string;
  /// 只有项目 `.claude/skills/` 下的 plugin 属于项目，其余均为用户级。
  source: 'global' | 'project';
  assets: InstalledPluginAssetVm[];
}

export interface ForgeSessionCreatedVm {
  taskUuid: string;
  projectId: string;
  taskId: string;
  title?: string | null;
}

export interface ConversationQueuedPromptDraftVm {
  content: string;
  quotes: UserPromptQuote[];
  attachmentPaths: string[];
  role?: UserPromptRole | null;
  workspaceFiles?: PromptWorkspaceFileRef[];
}

/** One saved composer draft; drafts belong to the conversation task and are never auto-sent. */
export interface ConversationComposerDraftVm {
  id: string;
  contentPreview: string;
  attachmentCount: number;
  quoteCount: number;
  workspaceFileCount: number;
  roleName?: string | null;
  createdAt: string;
}

/** Newest first; `revision` advances on every mutation for last-writer-wins convergence. */
export interface ConversationComposerDraftBoxVm {
  revision: number;
  maxItems: number;
  items: ConversationComposerDraftVm[];
}

export interface ConversationComposerDraftReadVm {
  draft: ConversationQueuedPromptDraftVm;
  drafts: ConversationComposerDraftBoxVm;
}

export interface PromptQueueSettingsVm {
  confirmInterrupt: boolean;
}

export interface ConversationRunWorktreeVm {
  path: string;
  branch: string;
  forkCommit: string;
}

export interface ConversationActiveSessionVm {
  roundId: string;
  nodeId: string;
  attemptId: string;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
  pathLabel: string;
  status: string;
  runtimeDisplay: RuntimeDisplayVm;
  lifecycle?: ConversationAttemptLifecycleVm | null;
  manualCheckPending: boolean;
  sessionId?: string | null;
  sessionEstablished?: boolean;
  startedAt?: string | null;
}

export interface ConversationRunModeVm {
  mode: 'direct' | 'auto' | 'workflow';
  workflowTemplateId?: string | null;
  optionalEntryPreferences?: Record<string, boolean>;
  directConfig?: ConversationDirectConfigVm | null;
  directPreferences?: Record<string, ConversationDirectConfigVm>;
  readonly directDraftDefault?: ConversationDirectConfigVm | null;
  autoConfig?: ConversationAutoConfigVm | null;
}

export interface ConversationDirectConfigVm {
  agentType: string;
  modelId?: string | null;
  permissionMode?: string | null;
  autoAccept?: boolean;
  configOptions?: Record<string, string>;
  modelBoundOverrides?: Record<string, Record<string, string>>;
}

export interface ConversationAgentIdentityVm {
  agentType: string;
  displayName: string;
  iconKey: string;
}

export interface ConversationAutoConfigVm {
  agentStrategy?: 'fixed' | 'dynamic';
  agentType: string;
  bootstrapAgentType?: string | null;
  bootstrapModelId?: string | null;
  bootstrapConfigOptions?: Record<string, string>;
  bootstrapModelBoundOverrides?: Record<string, Record<string, string>>;
  acceptanceModelId?: string | null;
  acceptanceConfigOptions?: Record<string, string>;
  acceptanceModelBoundOverrides?: Record<string, Record<string, string>>;
  modelId?: string | null;
  permissionMode?: string | null;
  autoAccept?: boolean;
  configOptions?: Record<string, string>;
  modelBoundOverrides?: Record<string, Record<string, string>>;
  availableAgents?: DynamicAgentRefDsl[];
  routingPrompt?: string | null;
  allowedWorkflows?: AllowedWorkflowRefDsl[];
  allowedProfiles?: string[];
  globalGoal?: string | null;
  control?: DynamicControlDsl | null;
  activeTemplateId?: string | null;
  activeTemplateName?: string | null;
}

export interface ForgeSourceSessionVm {
  taskUuid?: string | null;
  runId: string;
  roundId: string;
  nodeId: string;
  attemptId: string;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
  branchId: string;
  selected?: { eventId: string; eventSeq: number };
}

export interface ConversationCreateInput {
  projectId: string;
  content: string;
  runMode: 'direct' | 'auto' | 'workflow';
  workflowTemplateId?: string | null;
  includeOptionalEntry?: boolean | null;
  directConfig?: ConversationDirectConfigVm | null;
  autoConfig?: ConversationAutoConfigVm | null;
  attachmentPaths?: string[];
  workLocation?: ConversationWorkLocation;
  selectedBranch?: string | null;
  role?: UserPromptRole | null;
  workspaceFiles?: PromptWorkspaceFileRef[];
  quotes?: UserPromptQuote[];
  /** Pre-attached connection (home composer): bound onto the run BEFORE its
   *  first turn launches, so the agent's first session carries the connection
   *  in its hidden context from turn 1. */
  connectionId?: string | null;
  /// 工作流铸造（入口 A）：源会话 task id。后端固定 workflow-forge 角色、
  /// 注入源会话隐藏材料并标记 origin=Forge。
  forgeSourceTaskId?: string;
  /// 入口 A 的可见分支及可选的助手回复定位。
  forgeSourceSession?: ForgeSourceSessionVm;
  /// 工作流铸造（入口 B/C）：素材清单（与入口 A 互斥）。
  forgeSourceItems?: ForgeSourceItemVm[];
  /// 对话式修改（方案 §5.9）：既有模板 id,反投影为 Spec 初始基线。
  forgeSourceTemplateId?: string;
}

export type ConversationWorkLocation = 'main' | 'worktree';

/**
 * Where a session works. `unavailable` (released or unresolvable worktree)
 * is distinct from `main`: consumers must not fall back to the project root.
 */
export type SessionWorkLocationVm =
  | { kind: 'main' }
  | { kind: 'worktree'; path: string; branch?: string | null }
  | { kind: 'unavailable'; reason: 'released' | 'unresolved'; path?: string | null };

export interface ConversationValidationResultVm {
  valid: boolean;
  missingItems: ConversationMissingItemVm[];
}

export interface ConversationMissingItemVm {
  code: string;
  label: string;
  recoveryPath: string;
  params: Record<string, unknown>;
}

export interface WorkflowRepairTarget {
  projectId?: string;
  dependencyId?: string;
  workflowTemplateId: string;
  nodeId: string;
}

export interface ConversationSearchResultVm {
  origin?: ConversationTaskRowVm['origin'];
  projectId: string;
  taskUuid?: string | null;
  workspacePath: string;
  workspaceName: string;
  taskId: string;
  title: string;
  description?: string | null;
  requirementPreview: string;
  matchPreview: string;
  latestRun?: ConversationRunSummaryVm | null;
  runMode: 'direct' | 'auto' | 'workflow';
  agentIdentity?: ConversationAgentIdentityVm | null;
  lastActivityAt?: string | null;
}

export interface AcpModelVm {
  id: string;
  name: string;
}

// MCP and skill types

export interface McpServerHealthResult {
  status: 'healthy' | 'unhealthy' | 'auth_required' | 'unknown';
  message?: string | null;
  authUrl?: string | null;
  needsClientSecret?: boolean | null;
}

export interface McpServerVm {
  id: string;
  name: string;
  enabled: boolean;
  transport: 'stdio' | 'http' | 'sse';
  command?: string | null;
  args?: string[] | null;
  env?: AgentEnvEntryVm[] | null;
  url?: string | null;
  headers?: AgentEnvEntryVm[] | null;
  managed: boolean;
  helpMessage?: string | null;
  /** 最近一次显式配置诊断结果；不代表正式会话进程正在运行。 */
  healthStatus?: 'healthy' | 'unhealthy' | 'auth_required' | 'checking' | 'unknown' | null;
  healthMessage?: string | null;
}

export interface ToolInfo {
  name: string;
  description?: string | null;
  inputSchema?: Record<string, unknown> | null;
}

export interface SkillMetaVm {
  /** Directory-format compatibility, not an installation or a sync target. */
  workBuddyCodeModeReadable?: boolean;
  assetId: string;
  name: string;
  description: string;
  source: 'built-in' | 'global' | 'project';
  directoryPath: string;
  agentSource: string;
  loadWarnings: string[];
  syncedAgentTypes: string[];
}

export interface SyncStatusEntryVm {
  agentType: string;
  isSynced: boolean;
}

export interface SkillListVm {
  global: SkillMetaVm[];
  project: SkillMetaVm[];
}

export interface SkillContentVm {
  meta: SkillMetaVm;
  descriptionSource?: string;
  body: string;
}

// -- Feedback --
export interface FeedbackScreenshotInput { name: string; mime: string; size: number; dataBase64: string; }
export interface FeedbackInput { description: string; projectId?: string | null; taskId?: string | null; taskUuid?: string | null; screenshots: FeedbackScreenshotInput[]; includeLogs: boolean; }
export interface FeedbackResult { success: boolean; }
export interface FeedbackSessionCandidate {
  projectId: string;
  taskId: string;
  taskUuid?: string | null;
  title: string;
  workspaceName: string;
  lastActivityAt?: string | null;
}
export interface FeedbackSessionQuery {
  query?: string;
  projectId?: string;
  cursor?: string;
  limit?: number;
}
export interface FeedbackSessionPage {
  items: FeedbackSessionCandidate[];
  workspaces: { projectId: string; name: string }[];
  nextCursor: string | null;
  indexStatus: 'ready' | 'partial';
  errors: { code: string; params: Record<string, unknown> }[];
}
export interface FeedbackArchivePreview {
  taskUuid?: string | null;
  uncompressedBytes: number;
  fileCount: number;
  withinLimits: boolean;
  maxUncompressedBytes: number;
  maxFileCount: number;
}

export interface AppExitPreparationWarningVm {
  code: string;
  params: Record<string, unknown>;
}

export interface AppExitPreparationVm {
  warnings: AppExitPreparationWarningVm[];
}
export interface AcpImageRef {
  eventId: string;
  pointer: string;
  contentHash: string;
  mimeType: string;
}

export interface AcpImageContentVm {
  dataUrl: string;
  mimeType: string;
  width: number;
  height: number;
}
