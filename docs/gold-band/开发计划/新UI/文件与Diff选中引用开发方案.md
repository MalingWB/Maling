# 文件与 Diff 选中引用开发方案

日期：2026-09-28

产品设计见 [会话式运行时 · Composer 上下文功能区与引用](../../产品设计文档/interaction/app/conversational-runtime.md) 与 [定时任务管理](../../产品设计文档/interaction/app/scheduled-task-management.md)。

## 目标

- 右侧工作区打开的文件（工作空间、运行目录、会话附件/产物、草稿附件、本轮文件版本）选中文本后可引用到 composer。
- 文件 diff（Agent 本轮修改、Git 暂存/未暂存、提交、PR）支持选中引用与头部“引用完整 diff”；工作空间文件头部提供“引用到对话”。
- 引用在添加时冻结；定时任务可携带引用。

## 数据

- `UserPromptQuote { id, text, source }`，`source` 为 `kind` 标签联合：`agentMessage { messageKey }`、`file { label, startLine, endLine }`、`diff { path, origin, revision, scope }`。替换旧的 `sourceMessageKey`；读取时（Rust serde `from` 与前端 timeline 解析）把只有 `sourceMessageKey`、没有 `source` 的旧引用视为 Agent 消息引用，写入统一使用新结构。
- 预算：非整文件 diff 引用合计 12,000 字符（Unicode 标量）；整文件 diff 合计 64,000 字节；最多 64 条。前后端常量分别位于 `src/provider/quotes.rs` 与 `web/src/lib/composer-context.ts`。
- 错误码：`conversation.prompt-quote-{count-exceeded,invalid,metadata-too-long,limit-exceeded,diff-limit-exceeded}`，后端只返回 code + params；定时任务编辑新增 `scheduled.quote-not-stored`。

## 实现

- [x] 后端 `src/provider/quotes.rs`：类型、校验、按语言渲染 `runtime/user_quote.md`（7 种语言）；timeline 中整文件 diff 正文置空。
- [x] 新会话的引用、工作空间文件与角色作为任务输入写入 `authoring/task-prompt-input.json`；定时任务内容快照 `quotes` 参与指纹（不含 ID），编辑只允许按 ID 删除。
- [x] 引用 Diff 时基于 `@codemirror/merge` 的行对齐 chunk 生成 Git 风格 hunk，包含选区触及的变更。
- [x] Ctrl+C 与右键「复制选区」使用相同规则。选区触及新增、修改或删除时，输出含行号和 `+/-` 的 Git 片段，覆盖触及的完整变更块；仅选中上下文时，输出选中的字符与换行。右键「复制所选原文」始终精确复制可见字符，支持跨旧版和新版行、纯删除文件与部分单词。右键打开时固定两种内容，避免菜单焦点打断选区。
- [x] `editor-selection-quote.ts` 读取 DOM Selection（只读视图无焦点）；`EditorSelectionQuote` / `DiffSelectionQuote` 复用通用 `SelectionQuoteButton`，经 `ComposerReferenceTarget.addQuote` 送入当前 composer。
- [x] composer chip 按来源显示图标与标签，超预算提示给出大小、上限与剩余量；用户消息引用弹层展示来源；定时任务编辑面板展示可删除的引用标签。

## 验收

- Rust：`quotes` 模块测试（三类渲染、7 语言、独立预算、无效来源）、指纹、定时任务冻结与只删、timeline 置空。
- Web：`diff-quote`、`editor-selection-quote`（jsdom 下真实 merge view 的删除块选择）、`composer-context`、`composer-quote-i18n`、`user-message-quotes`、`conversation-composer-draft`、`workspace-file-reference-bridge`。
- 浏览器：文件多行/单行选中引用、文件头引用、diff 仅选删除行扩展为整块、整文件 diff 引用、重复引用提示、发送后引用弹层、定时任务创建携带引用与编辑删除。

## 评审

- 过度设计：复用既有 composer 草稿、bridge 与 prompt 模板体系，仅新增来源联合与一个 diff 格式化函数，没有新增持久化实体或状态机。
- 性能：选区读取只在 mouseup/shift-keyup 触发；diff 格式化 O(行数)，仅在用户点击时运行；整文件 diff 不写入 timeline 正文，避免事件文件膨胀。

## 任务输入随节点下发（2026-09-28）

- [x] 根因：引用、工作空间文件与角色被建模为“首条消息的展示输入”（`prompt_display`），只有入口节点首个 prompt 携带；后继节点、新 round、AI-DYNAMIC 叶子节点看不到，手动重试非入口节点却会拿到，行为不一致。
- [x] 方案：新增 `TaskPromptInput { quotes, role, workspaceFiles }`，与 requirement、`authoring/inputs` 同属任务输入，替换原先三个 `initial-prompt-*.json`。`build_worker_invocation` 与 `build_dynamic_worker_invocation` 在新会话时与任务附件一起加载到 `WorkerInvocation.task_prompt_input`；`render_prompt_bundle` 在 `RequirementTask` 渲染时用它包装 requirement、解析工作空间文件并写入 prompt 事件元数据，其余模式仍使用本轮用户消息的 `prompt_display`。Continue 会话与 artifact finalize 不重复发送。
- [x] 角色只在 Direct 生效：新建校验对非 Direct 返回 `role.direct-only`，非 Direct 运行的追问返回 `conversation.prompt-role-direct-only`（7 种语言文案）；首页 composer 在 Workflow / AUTO 下 `@` 不列角色，运行页 `ACPChatDialog` 通过 `roleSelectionEnabled` 仅在 Direct 加载角色。AUTO 与 Workflow 同样处理。
- [x] 新建会话改为完整校验 prompt 输入（引用、角色长度等），不再静默丢弃不完整角色。
- [x] 验收：`tests/provider_prompt_bundle.rs` 新增三项（每个新 requirement 渲染携带引用与工作空间文件、角色包装、Continue 不重发）；`node_executor` New/Continue 构建断言；`dynamic_leaf_new_session_carries_the_task_quotes`；`a_role_is_accepted_only_for_direct_conversations`。浏览器验证首页 AUTO / 工作流模式输入 `@` 无角色菜单、Direct 正常列出角色；运行页 composer 因 mock 无法进入工作流运行页未做浏览器验证。
- 过度设计：复用任务附件的加载时机与 `WorkerInvocation` 管道，只新增一个结构与一个字段，合并三个文件为一个，未新增状态或生命周期。
- 性能：每个新会话多读一个小 JSON（与读取 inputs 目录同量级），workspace roots 仅在确有工作空间文件时加载；Continue 与 finalize 无额外开销。开发阶段不迁移旧的 `initial-prompt-*.json`，此前创建且尚未结束的任务后续节点不再带这些输入。

## `@` 分类菜单：文件与角色（2026-09-28）

- [x] 新建和追问输入框任意位置输入 `@` 均可引用文件，无需前置空格。开头的 Direct 菜单仍可选角色，其余位置与 Workflow / AUTO 只提供文件。回车进入分类，按目录层级浏览，Backspace / ← 返回上一级；输入关键词可直接搜索。选中文件加入工作空间文件引用，文件夹不可引用。
- [x] `matchComposerMenuQueryAt` 返回触发符到光标的区间。`/` 只匹配开头，`@` 匹配光标前最近的有效查询。`replaceComposerMenuQuery` 仅替换该区间，保留前后正文。控制器在可见文本与草稿之间换算命令前缀和 Skill 的偏移，选中文件后将光标放回原 `@` 处。分类导航与关闭状态按触发位置区分。
- [x] `@` 菜单按项目、规范化工作目录、会话草稿、Agent 目录及触发位置隔离。移动到另一个 `@` 或切换作用域时立即失效旧目录与候选；同一查询细化时旧结果只读，刷新中回车不选旧项、不发送。沿用现有工作空间标识和请求代次，最多保留一批结果；跨挂载的关闭记录限制为最近 16 个上下文。
- [x] 新建和追问均返回 `AddWorkspaceFileRefResult`。已添加或重复时只清除当前查询，程序恢复光标不会自动打开相邻菜单；超限或不可用时保留查询供重试。切换项目后已添加的引用仍按原项目解析。控制器和 ACP 追问回归测试覆盖以上边界。
- [x] `slash-command.test.ts` 与 `composer-mention-menu.test.tsx` 覆盖句中无空格搜索、换行后浏览、多个 `@` 间切换、保留命令与 Skill、恢复光标及原有开头触发行为。复用原有搜索、目录与引用接口，不增加依赖或持久化字段。
- [x] 七种语言的输入提示区分任意位置引用文件和开头选择角色、技能。浏览器验证 Direct 与 AUTO 的句中搜索、句尾目录选择、换行和长文插入，覆盖正常宽度、窄窗口和重新拉宽。`acp-runtime-continue-submit.test.tsx` 挂载追问对话框，验证回车选文件不会发送，下一次回车按原正文和结构化文件引用提交。
- [x] `@` 分类行名称前加图标（文件 `FileText`、角色 `Brain`），映射放在 `SlashCommandMenu` 的 `MENTION_CATEGORY_ICONS`；角色、命令、文件行不变。`composer-mention-menu.test.tsx`「@ mention menu rows」验收。
- [x] 实现：`slash-command.ts` 新增 `MentionView` 与纯函数 `buildMentionGroups` / `mentionFilesRequest` / `parentMentionView`，分组支持 `status`（loading / empty / error）原位展示；`useMentionWorkspaceFiles` 复用 `listWorkspaceDirectory` 与 `searchWorkspaceFiles`，搜索 150ms 防抖、最多 20 条，以 generation 丢弃迟到响应；`useSlashCommandController` 增加可选 `mention` 配置承载导航与键盘处理；两个 composer 把原 bridge 内的文件引用逻辑提取为共用 `addWorkspaceFile`，右侧文件树与 `@` 选择走同一路径。菜单为分类与目录行加箭头，文件行显示所在目录；7 种语言新增菜单文案。
- [x] 验收：`web/tests/composer-mention-menu.test.tsx`（分类、目录浏览与状态、跨分类检索、请求映射、键盘进入/返回/选中、加载中回车不发送、防抖与迟到响应丢弃）。浏览器验证首页 Direct 分类、目录浏览、选中文件变为引用标签、跨分类检索与无结果状态、Workflow 只有文件分类、Backspace 返回；运行页 composer 共用同一控制器，mock 无法进入运行页，未单独浏览器验证。
- 过度设计：无新后端接口与持久化，导航状态只存在于菜单打开期间；复用现有菜单组件与文件引用链路。
- 性能：目录只在进入时读一层；搜索防抖、限条数、只保留最新结果；菜单关闭后不发请求；输入时只重算菜单分组，不影响历史消息渲染。
