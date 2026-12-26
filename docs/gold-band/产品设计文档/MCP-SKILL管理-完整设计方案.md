# Gold-Band MCP & SKILL 管理 — 完整设计方案（最终版）

> 基于 5 轮深度访谈 + 完整开发实现（对标 Zed）
> 更新：2026-09-16
> 涵盖：MCP 服务管理、MCP 健康检查、SKILL 管理、SKILL 传递、运行时集成
## 2026-07-01 实施补充
- SKILL 管理改为按实例目录（`directoryPath`）识别，同名原生 skill 允许并列展示。
- 普通 Skill 库存和宿主命令目录只解析有界的 `SKILL.md` 文件头（16 KiB），不为列表解码正文。全局页只查全局库存，项目页只查所选工作空间；详情、编辑、打包与发送保持各自所需的正文读取。已同步链接只对同作用域内可核验的来源有效，不据此遍历其他 Agent 的全部 Skill。
- 查询与同步以全局已配置 agent 为准；保存时按目标集合对账，允许“只保存不同步”以及取消既有软链同步。
- 软链副本不单独展示；同步遇到目标目录已有同名原生 skill，或同目录发生同名创建/重命名时，均直接阻止并提示冲突。
- 管理页卡片左下角展示来源 agent 图标；同步目标仅展示全局已配置 agent。
- 编辑已有 skill 时，抽屉中的保存位置提示必须按真实 `directoryPath` 展示；项目内原生 agent skill 显示为 `<project>/<agent-dir>/skills/...`，不再一律回退成 `<project>/.gold-band/...`。
- 原生 agent skill 的文件系统身份以真实目录名为准，而不是 frontmatter `name:`；同步、冲突检测、同步状态识别都基于 `directoryPath` 的最后一级目录处理。
- 管理页支持按“当前 agent 可用 skill”筛选；过滤选项仅来自全局已配置 agent。
- SKILL 卡片左下角图标改为“来源 agent + 已同步目标 agent”的并集展示；`.gold-band` 自建 skill 固定展示 Gold Band 图标。
- 编辑原生 agent skill 时，同步目标列表排除其自身 agent，不再允许出现“`.claude` skill 再同步到 `.claude`”这类自相矛盾操作。

## 2026-07-09 实施补充
- Gold Band 自管 SKILL 的权威存储目录为 `~/.gold-band/skills/<dir>/SKILL.md` 与 `<workspace>/.gold-band/skills/<dir>/SKILL.md`；原生 agent skill 继续按各 agent 实例目录扫描，但列表、编辑、删除、同步状态均以 `directoryPath` 标识单个实例。
- 多 Agent 同步模型以“已配置 agent 实例 + skill 目录名”为同步键。同步链接只在已配置 agent 的 `skills/<dir>` 下创建、移除和回放；未配置目录中的手工链接不属于 Gold Band 对账范围。
- 保存流程收敛为后端单一事务入口：先计算目标目录并完成同目录与同步目标冲突预检，再执行目录移动/写入，最后按目标集合 reconcile 软链。若写入或同步失败，后端恢复旧内容、旧目录和已记录的旧同步目标，避免 UI 报错但磁盘已半成功。
- Rename 是真实目录 rename：编辑已有 skill 且 `name` 变化时，后端将旧 `directoryPath` 移动到同父目录的新目录名，删除旧目录名下的已配置 agent 同步链接，再按新目录名建立新链接；frontmatter `name:` 只作为展示/运行时名称，不再代替目录身份。
- SKILL 与角色管理统一使用共享 YAML frontmatter 解析模块：`name:`、`summary:` 与 `description:` 可为单行值，也可使用 `>` folded block 或 `|` literal block；frontmatter 分隔符同时支持 LF 与 Windows CRLF 换行，`description: >` 不会再被误读成字面量 `>` 或因为 CRLF 被视为无描述。编辑已有 SKILL/角色时采用字段级 frontmatter 更新，只覆盖 `name`、`description`/`summary` 与正文，保留 `compatibility` 等未知字段和原 block scalar 风格。
- 前端冲突检查必须同时传入 `oldName`、`directoryPath` 与 `syncTargets`，由后端按最终目标目录名判断新目录冲突和多 Agent 同步冲突，避免编辑原生 skill 时仅按 frontmatter 名误判。
- SKILL 卡片底部将“来源实例”和“同步目标”分区展示：来源 icon 不可点击；同步目标 icon 列表与创建/编辑抽屉的 `syncTargets` 枚举一致，并复用工作流节点的 agent icon 视觉规格化逻辑，保证圆形、方形和留白不同的图标视觉重量一致。已同步目标用原色 icon + 左上角绿色状态点，未同步目标用灰色 icon；点击目标 icon 通过 `update_skill_sync_targets` 只更新软链对账，不重写 `SKILL.md` 正文，仅当前 icon 显示加载态，失败复用页面错误横幅并自动消失。
- SKILL 卡片采用紧凑稳定尺寸结构：卡片使用固定高度，顶部信息区与底部 agent/action 区均固定高度；描述最多两行省略，不能因为描述行数不同导致底部 agent 列表和操作按钮上下跳动，也不能被 grid 行高拉伸出大面积空白。
- SKILL 管理页的项目级 workspace 选择会记忆上一次有效选择。切回“项目 SKILL”或重新进入上下文管理页时，如果该 workspace 仍存在于当前 workspace 列表中，自动恢复并加载项目 SKILL；如果 workspace 已不存在，清除本地记忆并保持未选择状态。
- SKILL 创建/编辑抽屉拥有独立表单状态，正文 Markdown 输入、名称/描述编辑和同步目标勾选只重渲染抽屉自身；`ContextManagementPage` 列表页只负责打开目标、接收保存后的列表刷新，避免每个字符触发背后的 SKILL 卡片网格、筛选栏和 tooltip 树重新 render。
- SKILL 创建/编辑抽屉的同步目标区提供“全选 / 全不选”批量操作；批量选择只以当前可用同步 Agent 集合为边界，继续写入同一份抽屉局部 `syncTargets` 草稿，不建立旁路状态。
- SKILL 创建/编辑抽屉的范围选择复用项目 shadcn/ui Select，项目 workspace 与 Global 继续写入同一份 `form.source` 草稿；编辑态保持禁用，不使用浏览器原生 `<select>` 形成独立视觉和弹层行为。
- 前端选择控件统一遵守 `docs/gold-band/rules/ui-interaction.md` 的共享组件约束；全局 AST 契约测试同时阻止产品源码新增原生 `<select>` 或浏览器 `title` Tooltip，避免同类实现回退。
- 上下文管理按领域延迟加载：首次进入“角色管理”只读取 Profile，不读取 Agent registry、SKILL 或会话任务树；只有进入“SKILL 管理”或打开 SKILL 创建抽屉时才并行读取 Agent registry 与 workspace 元数据。workspace 选择器必须调用轻量 `get_conversation_workspaces`，禁止为了取得项目名称复用包含 task/run 历史的 `get_conversation_sidebar`。

## 2026-08-29 项目协作 SKILL 补充

- 项目级 GitHub 协作 SKILL 以 `<workspace>/.claude/skills` 为唯一内容真源；`<workspace>/.agents/skills` 只允许作为指向 `../.claude/skills` 的相对目录符号链接，为读取 `.agents` 约定的 Agent 提供兼容发现。链接投影不得复制正文、形成第二份可编辑实例或被管理页重复展示。
- 目录链接会投影 `.claude/skills` 下的全部项目 SKILL，而不是只投影 GitHub 协作 SKILL。新增 `git-issue` 与 `git-pr` 必须通过两个发现入口读取到同一 `SKILL.md` 内容；规范路径比较需要解析相对段和符号链接后再判断身份。
- `git-issue` 与 `git-pr` 只负责编排仓库取证、模板选择、用户审阅、GitHub 写入和回读验证。Issue/PR 正文结构的权威来源分别为 `.github/ISSUE_TEMPLATE/*` 与 `.github/PULL_REQUEST_TEMPLATE.md`，SKILL 不复制模板字段。
- GitHub 发布采用强制审阅门禁：Agent 必须先展示仓库、完整标题、完整正文及全部元数据，并等待用户在后续消息中明确批准；初始“提交”请求不能批准尚未展示的内容。批准绑定到已展示 revision，正文、元数据、diff 或提交集合变化后必须重新审阅。
- GitHub 模板和默认发布内容统一使用英文；Agent 可使用中文与用户沟通，并把中文需求整理为自然英文。用户明确要求中文发布时才改变单次产出的语言，不维护两套模板真源。
- `git-pr` 复用 `git-commit` 的本地 staging/commit 边界；批准前禁止 push 和 PR 写操作，批准后才允许发布经审阅的提交集合。两个协作 SKILL 都使用官方 `gh` CLI 和仓库实时规则，不硬编码 owner、repository、default branch、label 或 required check。
- 接口级契约测试固定 canonical SKILL 的 frontmatter、审阅门禁、四类英文 Issue Forms 和 PR 模板关键章节；PR checks 必须运行该契约测试。`.agents/skills` 的环境级链接由 workspace 管理者单独设置和验证，不属于协作 SKILL 内容提交的 CI 前置条件。

## 2026-08-30 Issue Forms schema 校验补充

- GitHub Issue Forms 与 config 的可选 `title`、`labels`、`contact_links` 等字段只有存在有效值时才允许写入；不得使用 `title: ""`、`labels: []` 或 `contact_links: []` 表示“不设置”，因为 GitHub 会把表单配置判为无效并静默回退到空白 Issue 编辑器。
- 协作模板契约测试必须使用 SchemaStore 的 GitHub Issue Forms 与 issue template config schema 校验解析后的 YAML 数据，不能只验证 YAML 语法、固定标题文本或文件存在性。测试直接依赖的 YAML parser 必须声明为项目 devDependency，不依赖间接依赖偶然提升到根目录。

## 2026-08-30 Issue Forms 提交者边界补充

- 公开 Issue Form 只收集目标提交者能够可靠提供的事实，不把维护者的设计回溯、根因分类、方案研究、性能目标、回归策略或验收定义设为普通用户的提交前置条件。GitHub Issue 标题已经承担摘要职责，四类表单均不得重复设置必填 `Summary` 字段。
- Bug 必填实际行为、预期行为、复现步骤和环境；Feature 必填用户问题、期望结果和主要用例；Performance 必填可观察的性能问题、复现 workload 和环境，测量与 Profiler 证据可选；Technical Proposal 面向贡献者，必填当前问题、提议方向和已考虑替代方案，其余设计、迁移、风险与验收信息均按已有证据选填。
- 设计意图、根因、瓶颈、正确性约束与验收标准由维护者在调查、Issue refinement 或 PR 阶段补充。`git-issue` 可以基于仓库证据主动调查，但不得因为报告者无法提供这些内部分析而阻止生成待审阅 Issue。
- 契约测试除 SchemaStore 语法校验外，还固定各模板的最小必填字段、禁止普通反馈模板重新引入维护者字段，并把提交检查项收敛为查重与敏感信息清理两项。

## 2026-12-24 ACP 创建和恢复会话时的 MCP 故障隔离

- 首次建会仍按启用配置和 Agent 实时能力传递。只有 WB 渠道内置代码图谱声明为可选，须同时匹配托管身份、稳定 ID 和完整传输配置。用户自定义服务、共享记忆、连接工具及调用方指定的必需依赖保持严格。
- 仅当 Agent 明确拒绝 `session/new`、`session/resume` 或允许安全重试的 `session/load` 且错误唯一指向可选服务时，同一连接移除该项重试一次。成功后静默继续，保留结构化诊断，不展示提示、不修改设置、不重发消息。若重试仍失败，保留最终错误。
- 对 `session/resume` 和 `session/load`，只有能确认目标会话尚未绑定且恢复期间没有收到该会话的通知时，才允许上述降级。即使通知正文已从缓冲区移除，也保留原失败并停止重试。其他会话的通知不影响判断。
- 归因只按错误报告的服务名匹配。同级服务名称（含中文、带空格等显示名）不影响降级；仅命中项名称需要改写、或存在忽略大小写同名碰撞时拒绝。
- 排除结果仅属于本次挂载。复用时沿用，重新挂载从完整集合开始。导入外部历史的 load、诊断、超时、断线、已建会后的工具异常均不触发此重试。详见[技术方案与验收](../开发计划/acp接入/ACP会话创建时的MCP故障隔离技术方案.md)。

## 2026-09-16 MCP 生命周期边界补充

- MCP 明确分为持久 definition、进程内最近诊断结果、每次 invocation 的 executable session snapshot 三层。配置列表与会话准备不执行探活，诊断结果不参与 enabled 配置过滤。
- stdio MCP 本身就是由 ACP Agent 按会话启动的标准 transport，不增加 `sessionScoped` 卡片类型。Gold Band 只把启用配置交给 Agent；应用不常驻同一服务的第二份连接。
- 内置 MCP 继续使用标准 managed 卡片：可开关、诊断、查看工具，不可编辑或删除。应用启动幂等 reconcile 编译期定义，保留 enabled，未变化时不写 settings，也不批量探活。
- 显式诊断使用短生命周期连接完成 `initialize → notifications/initialized → tools/list` 后清理；状态文案表达“最近一次配置检查”，不表达进程正在运行。
- `gold-band-memory` 的基础定义无 project/task 绑定，可直接探活；会话准备才追加类型化绑定。关闭该卡片时同时不传 MCP、不注入记忆 prompt。


## 2026-09-10 multica SKILL 双向同步补充

- 与 multica 的 SKILL 同步分两条链路：**推送**（码灵 → multica）复用 daemon 心跳 ack 的 pending 待办，按待办完成「发现上报」与「导入内容上报」；**拉取**（multica → 码灵）由码灵以 PAT 调 `GET /api/skills` 系列接口主动落库。不新增独立同步通道与常驻轮询。
- **发现上报只覆盖码灵自有全局库** `~/.gold-band/skills`。原生 agent 目录（`~/.claude/skills` 等只读来源）与项目级 SKILL 都不上报——发现列表等价于用户在「SKILL 管理 → 全局」看到的 Gold Band 自建条目；agent 原生 SKILL 的归属与生命周期由对应 agent 自己维护，不冒充码灵内容。
- **拉取落库以目录名为本地身份**：远端展示名经最小清洗（连续空白折叠为 `-`、删除 Windows 非法字符与其余控制符、首尾 `-` 去除，清洗后为空回退 `skill-<id 前 8 位>`）得到目录名。空白折叠**优先于**控制符删除：制表符/换行等兼属两者的字符须按空白折叠成词间分隔符（`a\tb` → `a-b`），不得按控制符删除把两个词粘连（`ab`）——粘连会改变目录名，即改变本地身份。覆盖既有 SKILL 时目录保持不变、只重写 `SKILL.md`（frontmatter `name` 取远端展示名，本地未知字段保留）；任一端改名后视为新 SKILL，旧条目留存为孤儿。
- **覆盖写入以既有目录的绝对路径定位**（`directoryPath` 即身份）。远端展示名只影响 frontmatter 与卡片标题，不参与目录定位，也不触发目录改名。
- 拉取默认不建立 agent 同步软链：码灵会话通过 system prompt catalog 注入 SKILL，不依赖软链；外部 CLI agent 的可见性由用户在卡片上手动开启「同步到 <agent>」，与本地自建 SKILL 行为一致。

---

## WorkBuddy 来源和插件卡片（2026-11-26）

上下文管理的 Skill 和 Plugin 使用相同的响应式卡片网格、间距、主题和来源图标。一个包是一张卡片，标题区展示实际名称、版本和全局／项目范围；内容区展示已发现的功能类型和名称，项目过多可展开。来源用图标配名称，不单独显示 adapter ID。卡片的来源不是同步开关：导入前显示目标范围，Skill 导入后才在 Skill 库选择同步目标；角色副本不继承工具授权，command 不提供整包安装。

CodeBuddy Code（CLI）与 WorkBuddy 桌面共用引擎，不共用一个默认安装库。`.codebuddy` 中的独立 Skill 是 CLI 配置，WorkBuddy **在代码开发场景可读取**；不重复展示成第二份桌面安装。用户选定的本地 WorkBuddy 专家包或 Skill 显示为 **WorkBuddy · 手动来源**，不在缺少证据时标为官方内置、实际安装或可运行。每个作用域保留一个由原生目录选择器明确指定的来源，可替换或忘记；忘记只撤销关联、不删源文件。对具备独立根目录的 Skill，安全且有界的文本支撑文件随 Skill 导入；若依赖不受支持的二进制、脚本或符号链接，不做残缺的导入，也不运行代码。打开/选定项目后按当前作用域识别素材，不探测未声明的客户端私有目录。[官方资料和证据分层](Agent插件兼容性核查.md#workbuddy-与-codebuddy-code-的来源关系2026-11-26)。

**2026-11-27 定向发现及混合生成。** 用户进入 Plugin 页时，WorkBuddy 的 Windows 安装位置优先从对应登记定位，不按盘符扫描。桌面 v2 用户清单与安装目录随附的 `skills/<name>/SKILL.md` 是两种不同的来源：前者表示“桌面已登记”，后者表示“安装目录随附”，均不表示已启用；二者也不等于 CodeBuddy CLI 库。自动识别正常时不必手工选目录。额外来源的操作叫「从目录导入」，已有关联时叫「更换目录」；全局或项目由选择器、卡片徽标表达，不反复拼进按钮。这里的导入只把定义加入素材列表，不等于安装插件或将 Skill 复制到库。后者用条目上的「导入 Skill」。忘记来源只移除关联，不删除文件。角色管理和 SKILL 管理共用一份素材选择，以目录类型、作用域、稳定 ID 区分同名项。角色职责、Skill 步骤和插件内的具体功能可一起用于生成，也可只选角色；既不导入整个插件，也不修改角色库。单次最多选 32 项，后端在创建任务前重新取材，整份素材正文预算 16,000 字符（含标题与截断标记）。

## 2026-11-25：插件提供方与组件共享

宿主兼容性证据见 [14 个 Agent 的插件核查](Agent插件兼容性核查.md)。页签区分“已发现安装目录”和“ACP 会话已加载”，不根据宿主品牌推断后者。当前发现范围：Claude Code 的已安装插件及其素材；CodeBuddy Code 登记缓存、Codex 活动版本以及 Qwen Code、Gemini CLI 用户级扩展目录的独立 Skill。未接入的宿主不能显示成“不支持插件”。

- Claude 安装登记按实际作用域处理：用户/托管安装按全局处理，项目/本地安装必须匹配所选项目的规范化路径，不能因两个项目复用同一安装目录而串用；未知或归属缺失的登记不作为全局素材。列举、选择、导入和生成发送均遵循同一归属规则。
- 资产身份含提供方及安装位置，不用包名跨宿主去重。用户确认后可把一个 Skill 连同支撑文件复制到同作用域的 Skill 库，默认不勾选任何同步目标；之后使用既有 Skill 同步选择器。源包升级不会覆盖导入副本。
- 生成素材和导入素材共用后端库存身份。客户端仅提交所属目录类型、作用域和 `assetId`，不提交任意文件路径或内联正文作为可信内容。预览、导入和实际发送都按所属项目重新定位；安装已删除或资产不存在时停止，不改选同名资产。
- 子 Agent 可显式导入为用户角色，仅保留职责正文；不迁移工具授权、hooks 或 MCP 服务。command 是原宿主的素材，不提供跨 Agent 安装。产品不管理插件的安装和更新。

## 2026-11-24 SKILL 区 Plugin 页签与铸造素材补充（历史版本）

- SKILL 管理区在「全局 SKILL」「项目 SKILL」之外增加「Plugin」页签：列出已安装的 Claude Code plugin（`installed_plugins.json` 记录的安装、`synced/` 同步目录、skills 目录下带 `.claude-plugin/plugin.json` 的目录；plugins 根遵循官方 `CLAUDE_CODE_PLUGIN_CACHE_DIR`），以及其中可作为工作流铸造素材的 skill / command / agent。hooks 与 MCP server 不是流程素材，不列出。
- 扫描只读、不改 `~/.claude`，且只在页签激活时进行（同一时刻最多一个扫描，迟到响应按请求序号丢弃）；加载 / 空 / 失败三种状态可区分，刷新失败保留已展示的清单并提供就地重试。项目级 plugin 取自当前记忆的项目 `.claude/skills/`。
- 勾选的 plugin 素材与 skill 共用一份铸造素材清单（以种类、来源域、来源标注和所在位置为身份；清单内联 command 以正文为载体），与入口 B 相同的挂靠规则和 composer 预填。插件素材尚未进入可读载体的条目不提供勾选。

## 一、架构总览

### 模块结构

```
src/
├── mcp/mod.rs              ← MCP 管理器（对标 Zed ContextServerStore + ContextServer）
├── skill/mod.rs            ← SKILL 管理器（对标 Zed agent_skills + SkillIndex）
├── config/mod.rs           ← 共享数据模型（McpServerDiagnosticState, ToolInfo, SkillMeta 等）
├── storage/mod.rs          ← 路径管理（GoldBandPaths: global/project skills dirs）
├── app/mod.rs              ← 委托层（App → McpManager / SkillManager）
├── app/node_executor.rs    ← 运行时集成（WorkerInvocation 构建）
├── acp/client.rs           ← ACP mcpServers 传递（session/new + session/load）
├── provider/mod.rs         ← System/User Prompt 渲染
├── prompts/
│   ├── {en,zh-CN}/runtime/system.md              ← 稳定 runtime 规则
│   └── {en,zh-CN}/runtime/hidden_context.md      ← 每次 invocation 的 hidden runtime context
└── prompts.rs              ← include_str! 常量
```

### 对标关系

| Gold-Band | Zed | 对齐程度 |
|-----------|-----|----------|
| `McpManager` | `ContextServerStore` + `ContextServer` | ✅ 完整对标 |
| `McpServerDiagnosticState` | 手动连接检查结果 | Gold Band 使用短生命周期诊断，不复制 Zed 常驻状态机 |
| `SkillManager` | `agent_skills` + `SkillIndex` | ✅ 完整对标 |
| `apply_skill_overrides()` | `apply_skill_overrides()` | ✅ 同名函数 |
| `select_catalog_skills()` | `select_catalog_skills()` | ✅ 同名函数 |
| `mcpServers` ACP 字段 | `into_new_session_request().mcp_servers()` | ✅ |
| `skill_catalog_block.md` | `system_prompt.hbs` `<available_skills>` | ✅ 模板对齐 |
| ContextManagementPage | Agent Panel Settings | ✅ |
| SkillTool (工具调用) | `SkillTool` (AgentTool trait) | ❌ 架构约束（路径 A 嵌入替代） |
| 斜杠命令 SKILL | Slash Commands | ✅ 仅索引元数据并发送普通文本，不注入正文 |
| Worktree Trust | `TrustedWorktrees` | 🔜 后续 PR |

---

## 二、MCP 管理

### 2.1 核心决策

| # | 决策 | 结论 | 对标 Zed |
|---|------|------|----------|
| 1 | 传递方式 | ACP `mcpServers` 字段 + System Prompt `{{mcp_tools}}` 占位符 | ✅ `into_new_session_request()` |
| 2 | 编辑方式 | Local/Remote Tab + JSON 编辑器 | ✅ `ConfigureContextServerModal` |
| 3 | JSON 解析 | 后端 strip `///` 注释 + lenient JSON parse | ✅ `parse_input()` |
| 4 | Server ID | JSON 顶层 key 即 id | ✅ |
| 5 | 传输类型 | stdio + HTTP（含 OAuth 支持） | ✅ |
| 6 | 健康检查 | MCP initialize 握手（Stdio + HTTP 统一协议） | ✅ `server.start()` |
| 7 | 会话门控 | 只按 enabled 传递；最近诊断结果不参与过滤 | ACP Agent 对正式连接负责 |
| 8 | 诊断状态 | `Checking / Passed / Failed / AuthRequired`，表示最近检查 | 短生命周期诊断 |
| 9 | 状态存放 | 桌面进程内临时结果，不进入 `McpManager` 或 settings | 避免配置/运行态混合 |
| 10 | 保存策略 | 先保存 → 再验证（"先存后验"） | ✅ |
| 11 | enabled 开关 | 独立于健康状态，始终可手动切换 | ✅ |
| 12 | 工具发现 | `initialize` 成功后立即调用 `tools/list`，将工具清单写入健康结果与状态缓存 | ✅ |
| 13 | 工具订阅 | 订阅 `notifications/tools/list_changed` | 🔜 后续 PR |

### 2.2 数据模型

```rust
// ── MCP 服务器配置 ──
pub struct McpServerConfig {
    pub id: String,           // JSON 顶层 key
    pub name: String,         // = id
    pub enabled: bool,
    pub transport: McpTransportConfig,
}

pub enum McpTransportConfig {
    Stdio { command, args, env },
    Http { url, headers, oauth: Option<OAuthClientConfig> },
}

pub struct OAuthClientConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
}

// ── 最近一次显式配置诊断结果 ──
pub enum McpServerDiagnosticState {
    Checking,
    Passed { tools: Vec<ToolInfo> },
    Failed { message: String },
    AuthRequired { auth_url: Option<String> },    // 需要 OAuth
}

// ── 工具信息 ──
pub struct ToolInfo {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Option<serde_json::Value>,
}

// ── 健康检查结果 ──
pub struct McpServerHealthResult {
    pub status: String,        // "healthy" | "unhealthy" | "auth_required"
    pub message: Option<String>,
    pub auth_url: Option<String>,
    pub needs_client_secret: Option<bool>,
    pub tools: Vec<ToolInfo>,   // tools/list 结果（仅 healthy 时填充）
}
```

### 2.3 健康检查协议

**统一 MCP initialize 握手（Stdio + HTTP 共享）：**

```rust
fn build_initialize_request() -> Value    // 构建标准 MCP initialize JSON-RPC
fn parse_initialize_response(&str) -> Result<McpServerHealthResult>  // 解析响应
```

**Stdio 流程：**
```
spawn command → initialize → 读取匹配 id=1 的响应 → notifications/initialized → tools/list → 读取匹配 id=2 的响应 → terminate process tree
```

**HTTP 流程：**
```
POST initialize
  → application/json: 校验 JSON-RPC response id
  → text/event-stream: 增量解析 SSE event，忽略 notification/request/其他 id，等待 initialize response
  → 记录 Mcp-Session-Id 与服务端协商的 protocolVersion
  → notifications/initialized
  → tools/list（同样按 response id 关联）
  → DELETE + Mcp-Session-Id 释放短生命周期 session
```

Streamable HTTP 的状态由 `StreamableHttpClient` 统一管理：静态 headers 属于配置域，`session_id` 与协商后的 `protocol_version` 属于同一连接生命周期，不能由健康检查和工具发现分别拼接。服务端返回 session 级 `404` 时，客户端清除旧 session，重新执行完整 initialize → initialized → request 流程；不允许只重放失败的业务请求。

SSE 响应按标准 event framing 处理：多个 `data:` 字段使用换行拼接，comment/keepalive 不产生消息；服务端可以在目标 response 前发送 JSON-RPC request、notification 或其他 response，客户端只接受同时满足“无 method、包含 result/error、id 与当前 request 匹配”的消息。读取到目标 response 后立即结束本次 POST stream，不等待 HTTP body EOF。

HTTP endpoint 必须配置最终 URL。客户端不自动跟随 301/302，避免 `POST` 被 HTTP 客户端降级为 `GET`；重定向响应作为配置错误返回，并提示使用最终 MCP endpoint。

### 2.4 配置、诊断与会话快照

```rust
// 纯配置读取：不探活、不按诊断过滤
pub fn configured_acp_mcp_servers(&self) -> Result<Vec<Value>>;

// 显式短生命周期配置诊断
pub fn check_health(&self, id: &str) -> Result<McpServerHealthResult>;
```

`McpManager` 只持有 settings 路径。桌面状态保存最近诊断结果，页面列表把它作为附加投影；它不决定正式会话是否传递配置。内置 definition 通过 `reconcile_managed_config` 原位更新并保留用户 enabled，`Unchanged` 不写盘。

`gold-band-memory` 在 settings 中只有无绑定基础 args。每次 prompt 准备根据当前 project/task 生成 executable session snapshot；该 snapshot 与本轮记忆 prompt 同时启用或同时省略，不回写基础 definition。

### 2.5 运行时链路

```
1. UI 配置 MCP → settings.json
2. invocation builder 调用 configured_acp_mcp_servers() → 仅过滤 enabled
3. prompt 准备把需要绑定的内置定义解析为本次 executable session snapshot
4. provider 传递 &req.mcp_servers → ACP session/new/load/resume { mcpServers: [...] }
5. ACP Agent 启动 stdio 或连接远程 MCP（Gold Band 不常驻中转）
```

`settings.json` / UI VM 允许使用 Gold Band 内部结构保存 `id`、`transport`、`env` map 和 `headers` map；ACP 出站层必须按协议转换：

- stdio：`{ name, command, args, env: [{ name, value }] }`，不带 `type`。
- HTTP：`{ type: "http", name, url, headers: [{ name, value }] }`。
- SSE：`{ type: "sse", name, url, headers: [{ name, value }] }`。
- 内置（managed）MCP 的 ACP `name` 使用定义中的稳定 `id`，不使用可本地化的展示 `name`；代码图谱为 `maling-code-graph`，共享记忆为 `gold-band-memory`。界面保留中文展示名，重命名不改变协议标识。自定义 MCP 保持原有协议名称行为。
- 不向 ACP `mcpServers` 透传内部 `id`、`transport`、OAuth 配置或对象 map。

### 2.6 Tauri Commands

| Command | 输入 | 输出 |
|---------|------|------|
| `list_mcp_servers` | — | `Vec<McpServerVm>` |
| `add_mcp_server` | `jsonContent: String` | `Vec<McpServerVm>` |
| `update_mcp_server` | `id, jsonContent` | `Vec<McpServerVm>` |
| `delete_mcp_server` | `id` | `Vec<McpServerVm>` |
| `toggle_mcp_server` | `id, enabled` | `Vec<McpServerVm>` |
| `check_mcp_server_health` | `id` | `McpServerHealthResult` |

### 2.7 UI 特性

- 搜索：按名称/command/url 过滤
- 状态指示灯：🟢 healthy / 🟡 auth_required / 🔴 unhealthy / ⚪ unchecked
- 状态统计条：healthy/auth/error 数量
- enabled 开关：❌→✅ 自动触发健康检查，✅→❌ 清除状态
- 保存 Sheet：保持打开 → "正在连接…" → 成功关闭 / 失败显示具体错误（6 秒自动消失 + ✕ 手动关闭）
- 诊断按钮：每个服务器卡片的"MCP 服务诊断"按钮
- 进入 Tab 或点击刷新只读取列表与最近诊断，不批量检查；保存、重新启用和诊断按钮可显式触发单项检查
- MCP 卡片的 per-Agent transport 兼容性统一读取 App 级 `AgentRegistryVm`；该 Registry 在应用启动时从持久化的 `agent-diagnostics.json` 恢复，MCP 页面不得维护第二份局部 Registry，也不得因页面重新挂载把已有兼容性退回 loading。
- 检查期间保留已知的 `mcpCapabilities`。未知态按 Agent 显示检查进度，同一 Agent 的卡片和溢出列表共享等待状态，其他 Agent 仍可检查。请求结束即释放对应等待，IPC 失败展示错误并允许重试。事件和请求结果只向当前 Registry 合并对应 Agent，避免用旧整表覆盖并发更新。
- Agent 健康状态优先于 MCP transport capability。不健康 Agent 展示不可用状态与 doctor 失败原因，不触发 MCP 兼容性检查，也不能把“当前不可用”误判为“不支持某 transport”。健康但未声明 `mcpCapabilities` 的 Agent 才展示未知态并允许手动重新诊断。

### 2.8 Zed 对标达成度

| 能力 | 状态 |
|------|------|
| 统一 MCP initialize 握手（Stdio + HTTP） | ✅ |
| 最近诊断 `McpServerDiagnosticState` | ✅ |
| 桌面进程内最近诊断投影 | ✅ |
| `list()` 纯返回配置 | ✅ |
| `configured_acp_mcp_servers()` 纯配置转换 | ✅ |
| 单项显式诊断 | ✅ |
| 应用启动批量探活 | ❌，明确禁止 |
| SSE event 增量解析 + JSON-RPC id 关联 + 10s 超时保护 | ✅ |
| Streamable HTTP session 失效重建与 DELETE 释放 | ✅ |
| 正式连接生命周期 | ✅ 由 ACP Agent 按会话管理，Gold Band 不重复常驻 |
| `tools/list` 自动发现 | ✅ |
| `tools/list_changed` 订阅 | 🔜 |

---

## 三、SKILL 管理

### 3.1 核心决策

| # | 决策 | 结论 | 对标 Zed |
|---|------|------|----------|
| 1 | 存储模型 | `.gold-band/skills/` 文件系统（全局 + 项目级） | ✅ |
| 2 | Scope 选择 | 创建时 Dropdown 显式选择 Global / Project | ✅ |
| 3 | 默认 Scope | 有 workspace 时默认 Project，无时默认 Global | ✅ |
| 4 | 编辑限制 | 编辑时 Scope 锁定 | ✅ |
| 5 | 重名检测 | 实时，冲突时禁用保存 + 红色错误提示 | ✅ |
| 6 | 改名处理 | 编辑改名由后端移动真实目录并重建同步链接（`oldName + directoryPath`） | ✅ |
| 7 | 渲染 | View 模式 Markdown 渲染 | ✅ |
| 8 | 传递方式 | System Prompt `{{skill_catalog}}` → ACP `_meta.systemPrompt.append` | ✅ |
| 9 | Body 嵌入 | SKILL.md 正文直接注入 system prompt（路径 A） | ✅ 替代 SkillTool |
| 10 | 跨源优先级 | `apply_skill_overrides()`: Project(2) > Global(1) > BuiltIn(0) | ✅ |
| 11 | Token 预算 | `select_catalog_skills()`: 50KB catalog budget | ✅ |
| 12 | 项目隔离 | 仅加载当前 workspace 的项目 SKILL | ✅ |
| 13 | 信任门控 | 本地自动信任 + 外部来源弹窗 + settings.json | 🔜 |

### 3.2 数据模型

```rust
// ── SKILL 元数据 ──
pub struct SkillMeta {
    pub name: String,
    pub description: String,
    pub source: SkillSource,
    pub directory_path: String,
    pub disable_model_invocation: bool,
    pub load_warnings: Vec<String>,
}

pub enum SkillSource {
    BuiltIn,  // 内置（暂未实现）
    Global,   // ~/.gold-band/skills/
    Project,  // <workspace>/.gold-band/skills/
}

// ── 优先级（对标 Zed SkillSource::precedence） ──
fn precedence(source: SkillSource) -> u8 {
    match source {
        BuiltIn => 0,
        Global => 1,
        Project => 2,  // 最高优先级
    }
}
```

### 3.3 文件系统布局

```
~/.gold-band/skills/                 ← 全局 SKILL（所有项目可用）
  └── <name>/SKILL.md

<workspace>/.gold-band/skills/        ← 项目级 SKILL（仅当前 project）
  └── <name>/SKILL.md

<agent-root>/skills/                  ← 原生 agent SKILL 实例（按已配置 agent 扫描）
  └── <dir>/SKILL.md
```

目录名 `<name>/<dir>` 是文件系统身份与同步链接名；frontmatter `name:` 可以与目录名不同，运行时展示和 catalog 使用 frontmatter，冲突检测与同步使用目录名。

### 3.4 SKILL.md 格式

```markdown
---
name: my-skill
description: A helpful skill for doing X
---

具体技能指引内容...
```

- 前置元数据（`---` 分隔）: `name`, `description`, `disable-model-invocation`
- 正文: 自由 Markdown
- 文件大小限制: 100KB
- 描述长度限制: 1024 字节

### 3.5 运行时集成

```
1. SkillManager::catalog_skills_for_agent_workspace(path)
   → 全局 SKILL + 当前 workspace 项目 SKILL
   → apply_skill_overrides() 优先级去重
   → select_catalog_skills() 50KB 预算截断

2. SkillManager::render_skill_catalog_for_workspace(lang, path)
   → 读取每个 SKILL 的 body
   → MiniJinja 渲染 skill_catalog_block.md 模板
   → 注入 system prompt {{skill_catalog}}

3. System Prompt 中 SKILL 内容格式:
   <available_skills> — 目录摘要（name + description + location）
   <skill_instructions> — 完整 body（Agent 可直接使用）
```

### 3.6 System Prompt 模板

**对标 Zed `system_prompt.hbs:221-248`：**

```xml
{{#if has_skills}}
## Agent Skills

You have access to the following Skills — modular capabilities...

<available_skills>
{{#each skills}}
  <skill>
    <name>{{name}}</name>
    <description>{{description}}</description>
    <location>{{directory_path}}</location>
  </skill>
{{/each}}
</available_skills>

<skill_instructions>
{{#each skills}}
### {{name}}
{{body}}
{{/each}}
</skill_instructions>
{{/if}}
```

### 3.7 Tauri Commands

| Command | 输入 | 输出 |
|---------|------|------|
| `list_skills` | — | `SkillListVm { global, project }` |
| `list_project_skills` | `workspacePath` | `Vec<SkillMetaVm>` |
| `read_skill` | `name, source, workspacePath?` | `SkillContentVm` |
| `write_skill` | `name, source, content, workspacePath?, oldName?, directoryPath?, syncTargets?` | `SkillListVm` |
| `delete_skill` | `name, source, workspacePath?, directoryPath?` | `SkillListVm` |
| `update_skill_sync_targets` | `name, source, workspacePath?, directoryPath, syncTargets` | `SkillListVm` |
| `get_skill_sync_status` | `name, directoryPath, workspacePath?` | `Vec<SyncStatusEntryVm>` |
| `check_skill_name_conflict` | `name, source, workspacePath?, oldName?, directoryPath?, syncTargets?` | `Vec<String>` |

`write_skill` 不直接分散执行创建、覆盖、rename 和同步。Tauri command 只解析入参并委托 `SkillManager::write_instance`，由后端统一执行“预检 → 文件系统变更 → 同步链接 reconcile → 失败回滚”。
`update_skill_sync_targets` 只处理已有 SKILL 实例的同步链接 reconcile，用于卡片上的快速同步/取消同步，不应修改 `SKILL.md` 内容或触发 rename。

SKILL 写入、删除或同步链接 reconcile 成功后，Tauri 通过 `gold-band://agent-commands-updated` 发送 `skillsOnly: true`，只通知已配置相应读取来源的 Agent。全局来源跨 workspace 生效，项目来源还须匹配物理 `workspacePath`。策略变化仅通知该 Agent，包括删除最后一个来源。每个 `ManagedAgentConfig` 直接保存主 Agent 目录与兼容 Agent 目录，并由此生成 `AgentSkillDirectoryPolicy`：写列表只包含主 Agent 目录，是 SKILL 管理同步目标；读列表包含主目录和去重后的兼容目录，是 Agent 实际发现来源。所有路径解析统一在 Agent 目录后追加 `skills`，不允许调用方分散硬编码。Claude preset 默认主目录 `.claude`、无兼容目录；Codex/Cursor/Gemini/OpenCode 分别使用自己的主目录，并配置 `.agents` 为只读兼容目录。

用户打开命令菜单时，按作用域合并读取已确认的 ACP 原生命令和本地 SKILL。只从用户级与当前工作目录的 `skills/*/SKILL.md` 有界读取 `name / description` 和来源。ACP 原生命令按名称忽略大小写去重，以普通 `/` 命令文本发送。原生命令与本地 SKILL 同名时，`/` 菜单优先原生命令，`+` 菜单保留全部可选的本地 SKILL。单独的 SKILL 变化不会启动 Doctor 或改写 ACP 目录。已挂载的菜单合并刷新，未挂载的菜单等到使用时再读。读取失败保留同一作用域内最近一次成功的结果。

同一文件与指向它的授权链接共用一个候选。不同文件即使同名也分别展示来源，供用户选择。同一条消息每份文件只引入一次。标签只显示名称和图标，悬停查看路径。草稿与队列保留名称和来源，发送时按接收 Agent 的实际目录和链接授权重新核验，读取该文件的最新正文。文件缺失或同名来源不明时提示用户重新选择。

ACP 命令目录允许显示已同步到接收方的 Skill。接收方入口用于展示和排序，实际从同一作用域内已认可来源的定义文件读取元数据；入口和来源路径不必相同。只认可已允许的目录叶链接，不跟随命名空间或定义文件链接，也不因此把来源目录的其他 Skill 列给接收方。

### 3.8 UI 特性

- 全局 Tab：直接展示所有全局 SKILL + 搜索
- 项目 Tab：必须选择 workspace 才展示 + workspace 选择器下拉
- 创建/编辑：Sheet 表单，Scope 编辑时锁定
- 重名检测：实时计算，Save disabled + 红色错误
- View 模式：Markdown 渲染
- 卡片：View / Edit / Delete 操作按钮 + Tooltip

### 3.9 Zed 对标达成度

| 能力 | 状态 | 替代方案 |
|------|------|----------|
| 跨源优先级去重 | ✅ | `apply_skill_overrides()` |
| SKILL body 嵌入 | ✅ | 路径 A: system prompt 全量注入 |
| Zed 模板格式 | ✅ | `has_skills` + `<available_skills>` |
| disable_model_invocation | ✅ | |
| 50KB Token 预算 | ✅ | `select_catalog_skills()` |
| 项目隔离 | ✅ | `catalog_skills_for_agent_workspace()` |
| SkillTool (Agent 工具) | ❌ | 路径 A 内嵌替代 |
| 斜杠命令 | ✅ | ACP 原生命令 + Agent 读目录 SKILL 元数据；普通文本发送 |
| SKILL Mention | ❌ | ACP 架构不支持 |
| File Watch 自动刷新 | 🔜 | 手动刷新 |
| 信任门控 | 🔜 | C+1 方案 |

---

## 四、前端架构

### 4.1 ContextManagementPage

```
Page
├── PageHeader（标题）
├── Tab 条（角色管理 / MCP 管理 / SKILL 管理）
├── Profiles Tab → activeTab === 'profiles'
├── MCP Tab    → activeTab === 'mcp'
│   ├── 搜索栏 + 状态统计（healthy/auth/error 数量）
│   ├── MCP 卡片网格（ScrollArea）
│   │   └── 每卡片: 状态灯 + 名称 + transport + 操作按钮
│   └── 诊断按钮（Stethoscope → "MCP 服务诊断"）
├── SKILL Tab  → activeTab === 'skills'
│   ├── 全局/项目 Tabs + workspace 选择器
│   ├── 搜索栏
│   └── SKILL 卡片网格（ScrollArea）
├── McpSheet / SkillSheet
│   ├── 错误 banner（6 秒自动消失 + ✕ 手动关闭）
│   └── 保存（Close 时自动清 error）
└── 删除确认 Dialogs
```

加载生命周期固定为：Profiles Tab 挂载只执行 `get_profiles`；MCP Tab 首次激活执行 MCP 列表；SKILL Tab 首次激活执行 SKILL 列表，并按需取得 `get_agent_registry + get_conversation_workspaces`。不同 Tab 的数据结构分属不同领域，不允许页面挂载时统一预取。完整会话侧栏属于会话运行领域，即使 App 壳已经缓存，也不能成为上下文管理的 workspace 下拉数据接口。

角色批量导入统一使用可调整宽度的右侧 Sheet：设置与结果共享尺寸记忆，标题、状态提示与底部操作区固定，中间结果列表作为唯一可收缩滚动区。结果行使用 `minmax(0, 1fr)` 分配文本列，窄宽度下操作按钮自然换行；名称、Windows 路径与错误信息允许安全断行，任何单条记录都不能扩大抽屉或产生横向溢出。结果内编辑进入同一抽屉工作流的角色编辑层，保存、返回或关闭后恢复原批次结果；保存成功后使用接口返回实体，按 `importedId` 同步结果行名称，源路径与兜底诊断继续保留；任意时刻只挂载一个活动 Sheet。

上述入口都会访问文件系统或目录树，后端必须声明为 async Tauri command，并通过统一的 `spawn_blocking_command` 在 blocking pool 中完成读取和 VM 构建。该约束覆盖 `get_profiles`、`get_agent_registry`、`list_mcp_servers`、`list_skills`、`list_project_skills` 与 `get_conversation_workspaces`，确保任一 Tab 加载期间都不占用桌面 IPC 事件处理线程。

SKILL 卡片底部的 Agent 区域采用“最多两行、超量聚合”的自适应布局。容器先按实际可用宽度展示一行，数量增加时自然使用第二行；只有两行仍无法容纳时，才在末尾保留 `+N` 入口。`+N` 使用无页面遮罩的 Popover 展示被隐藏 Agent，并按“直接读取 / 同步设置”分组；同步 Agent 行复用卡片上的同步/取消同步接口，操作后 Popover 保持打开，支持连续调整。详情、编辑、删除操作区固定在右侧，不参与 Agent 换行。容量由 `ResizeObserver` 驱动，不绑定内置 Agent 数量或窗口断点。

SKILL 管理中的“当前已配置 Agent”必须以 `AgentRegistryVm.agents` 为配置真源，读取用户实际保存的显示名、图标、全局/项目主目录和兼容目录；`catalog` 只用于保持内置 Agent 的产品排序。Catalog 之外的自定义 Agent 追加到列表中，参与来源识别、Agent 筛选、创建时默认同步目标、编辑同步目标和卡片聚合展示。不得以 `catalog.configured` 代替实际运行配置，否则自定义 Agent 和用户修改后的内置 Agent 配置都会丢失。

MCP 卡片的 Agent 兼容性区域复用相同的两行容量策略：先换行、两行放不下再显示 `+N`，右侧 MCP 诊断、工具、编辑、删除入口固定。Popover 展示隐藏 Agent 的名称和兼容状态；未知状态仍可点击执行单 Agent 诊断，操作后浮层保持打开。MCP 与 SKILL 分别维护领域展示组件，但共享同一容量计算与 `ResizeObserver` Hook，避免两套溢出规则漂移。

Agent 来源识别必须服从 SKILL 作用域：全局 SKILL 使用 `primaryAgentDir` 匹配原生来源，项目 SKILL 使用 `projectPrimaryAgentDir ?? primaryAgentDir` 匹配原生来源，两种作用域都继续识别 `compatibleAgentDirs`。因此目录拆分 Agent（例如 Pi 的全局 `.pi/agent/skills` 与项目 `.pi/skills`）在卡片、筛选和同步目标计算中保持一致。

### 4.2 组件复用

| 组件 | 用途 |
|------|------|
| `Card` / `AppCard` / `ScrollArea` | 卡片容器 + 滚动 |
| `Sheet` / `AlertDialog` | 编辑面板 / 确认对话框 |
| `Tabs` / `Select` / `Input` / `Textarea` | 导航和表单 |
| `Tooltip` / `Badge` / `Popover` | 提示、标记与 SKILL/MCP 超量 Agent 快速操作 |
| `Markdown` | SKILL View 渲染 |
| `Loader2` / `Stethoscope` / `Check` | 状态图标 |

### 4.3 错误处理

- MCP 保存失败 → 显示具体原因（`message` 字段）+ 6 秒自动消失 + ✕ 按钮
- Sheet 关闭时自动清除错误状态（`dismissMcpSheet()`）
- API 调用异常被外层 `try/catch` 捕获并展示

### 4.4 类型定义

```typescript
interface McpServerVm {
  id, name, enabled, transport, command?, args?, env?, url?, headers?
  healthStatus?: 'healthy' | 'unhealthy' | 'auth_required' | 'checking' | 'unknown' | null
  healthMessage?: string | null
}

interface McpServerHealthResult {
  status: 'healthy' | 'unhealthy' | 'auth_required' | 'unknown'
  message?, authUrl?, needsClientSecret?
}

interface ToolInfo {
  name: string
  description?: string | null
  inputSchema?: Record<string, unknown> | null
}
```

---

## 五、存储布局

```
~/.gold-band/
├── settings.json          ← MCP 配置（context_servers 字段）
│                            + 信任列表（trusted_workspaces 字段）

~/.gold-band/skills/       ← 全局 SKILL
  └── <name>/SKILL.md

<workspace>/.gold-band/skills/ ← 项目级 SKILL（每 workspace 独立）
  └── <name>/SKILL.md
```

---

## 六、完整文件清单

### 6.1 Rust 后端

| 文件 | 变更类型 | 说明 |
|------|----------|------|
| `src/config/mod.rs` | 修改 | +`McpServerDiagnosticState` +`ToolInfo` +`McpServerHealthResult.tools` +`SkillMeta` +`SkillSource` +常量 |
| `src/mcp/mod.rs` | **新增** | `McpManager` + 协议握手 + managed reconcile + ACP 纯配置序列化 + 超时保护 |
| `src/skill/mod.rs` | **新增** | ~290→~350 行: `SkillManager` + CRUD + 优先级去重 + body 嵌入 + workspace 隔离 + 预算保护 |
| `src/storage/mod.rs` | 修改 | `GoldBandPaths` 新增 global/project SKILL 目录方法 |
| `src/lib.rs` | 修改 | 注册 `pub mod mcp` + `pub mod skill` |
| `src/app/mod.rs` | 修改 | 委托方法 + 删除死代码（~100 行重复类型/函数） |
| `src/app/node_executor.rs` | 修改 | `build_worker_invocation`: MCP/SKILL catalog + mcp_servers + workspace 隔离 |
| `src/acp/client.rs` | 修改 | `session_new_params` / `session_load_params` 接入 `mcpServers` |
| `src/provider/mod.rs` | 修改 | `WorkerInvocation` + `mcp_servers` 字段 + AcpProvider 传递修复 + 模板变量修正 |
| `src/prompts.rs` | 修改 | `SKILL_CATALOG_BLOCK_*` 常量 |
| `src/prompts/{en,zh-CN}/runtime/system.md` | 修改 | `{{skill_catalog}}` `{{mcp_tools}}` 占位符 |
| `src/prompts/{en,zh-CN}/runtime/skill_catalog_block.md` | **新增** | Zed 模板对齐: `has_skills` + `<available_skills>` + `<skill_instructions>` |
| `src-tauri/src/commands.rs` | 修改 | 11 个 MCP/SKILL commands + 2 个 ACP mcp_servers 传递点 |
| `src-tauri/src/view_models.rs` | 修改 | ViewModels + 转换函数 |
| `src-tauri/src/main.rs` | 修改 | 注册新 commands |
| `Cargo.toml` | 修改 | `reqwest` + `url` 依赖 |
| `tests/provider_prompt_bundle.rs` | 修改 | 补充缺失字段 |

### 6.2 前端

| 文件 | 变更类型 | 说明 |
|------|----------|------|
| `web/src/types.ts` | 修改 | MCP/SKILL 类型定义 + `ToolInfo` + `healthStatus` 类型修复 |
| `web/src/api.ts` + `desktop.ts` + `client.ts` + `browser.ts` | 修改 | API 层 |
| `web/src/pages/ContextManagementPage.tsx` | 修改 | 三个 Tab + MCP JSON 编辑器 + SKILL 表单 + 健康状态 + 错误处理优化 |
| `web/src/i18n.ts` | 修改 | 中英文文案 + `errors.app.unexpected` 增加 `{{message}}` + `diagnoseServer` key |

---

## 七、数据流总览

### 7.1 MCP 运行时数据流

```
settings.json
  → McpManager::enabled_servers()               [过滤 enabled]
    → configured_acp_mcp_servers()              [无探活、无诊断过滤]
      → invocation 绑定内置动态参数             [仅本次 snapshot]
        → WorkerInvocation.mcp_servers          [结构化配置]
          → AcpProvider                         [&req.mcp_servers]
            → client::run_prompt()              [ACP session/new/load/resume]
              → Agent 直连 MCP                 [Gold Band 不中转]
```

### 7.2 SKILL 运行时数据流

```
磁盘 (.gold-band/skills/<name>/SKILL.md)
  → scan_skills_dir()                           [扫描目录 + 解析前置元数据]
    → SkillManager::list()                      [global + project 分离]
      → catalog_skills_for_agent_workspace()    [按 workspace 过滤]
        → apply_skill_overrides()               [Project > Global 去重]
          → select_catalog_skills()             [50KB 预算截断]
            → render_skill_catalog_for_workspace()
              → read_body_for_meta()            [读取 SKILL.md 正文]
                → MiniJinja 渲染模板            [has_skills + body 嵌入]
                  → WorkerInvocation.skill_catalog
                    → system.md {{skill_catalog}}
                      → ACP _meta.systemPrompt.append
                        → Agent 收到完整 SKILL 指令
```

---

## 八、与 Zed 的完整差异矩阵

| 功能领域 | 能力 | Zed | Gold-Band | 差距 |
|----------|------|-----|-----------|------|
| **MCP — 配置** | JSON 编辑器 | ✅ | ✅ | — |
| | Stdio + HTTP 传输 | ✅ | ✅ | — |
| | OAuth 支持 | ✅ | ✅ (simplified) | 小幅 |
| **MCP — 健康** | initialize 握手 | ✅ | ✅ | — |
| | 统一协议 (HTTP 也发 initialize) | ✅ | ✅ | — |
| | 状态语义 | 常驻连接状态机 | 最近一次显式诊断 | 产品生命周期不同 |
| | 状态存放 | 应用级常驻状态 | DesktopState 临时诊断投影 | 不进入配置 manager |
| | 工具发现 (tools/list) | ✅ | ✅ | — |
| | 工具订阅 (list_changed) | ✅ | 🔜 | 待实施 |
| | 长期进程 | ✅ | 由 ACP Agent 按会话拥有 | 不在 Client 重复常驻 |
| **MCP — 传递** | ACP mcpServers | ✅ | ✅ | — |
| | System Prompt 工具列表 | ✅ (cached) | 仅能力对应的稳定规则 | 不依赖诊断缓存 |
| | 健康门控 | ✅ | 不采用；只按 enabled | 正式连接由 Agent 诊断 |
| **SKILL — 管理** | 文件系统存储 | ✅ | ✅ | — |
| | 全局 + 项目级 | ✅ | ✅ | — |
| | 前置元数据解析 | ✅ | ✅ | — |
| | SKILL.md 编辑 UI | ✅ | ✅ | — |
| **SKILL — 传递** | System Prompt 目录 | ✅ | ✅ (Zed 模板) | — |
| | Body 嵌入 | ✅ (lazy via SkillTool) | ✅ (eager 全量) | 不同路径 |
| | 优先级去重 | ✅ | ✅ | — |
| | Token 预算 | ✅ (50KB) | ✅ (50KB) | — |
| | 项目隔离 | ✅ (ProjectState) | ✅ (workspace filter) | — |
| **SKILL — 调用** | SkillTool (Agent 工具) | ✅ | ❌ | 路径 A 替代 |
| | 斜杠命令 | ✅ | ✅ | 只索引元数据并发送普通文本，不做正文注入 |
| | Mention 附件 | ✅ | ❌ | ACP 约束 |
| | Body 懒加载 | ✅ | ❌ | eager 替代 |
| **SKILL — 安全** | 项目信任门控 | ✅ | 🔜 | 待实施 |
| | XML envelope 转义 | ✅ | N/A (无 envelope) | — |

---

## 九、后续规划

### Phase 1 (本次已完成) ✅
- MCP 配置管理 (CRUD + JSON 编辑器 + 健康检查)
- MCP ACP 传递链路修复 (mcpServers 不再为空)
- SKILL 配置管理 (CRUD + 文件系统)
- SKILL System Prompt 注入 (Zed 模板格式 + body 嵌入)
- 优先级去重 + Token 预算 + 项目隔离
- 前端 UI (三个 Tab + 错误处理优化)
- 协议统一 (HTTP 发合法 MCP initialize + 多行响应)

### Phase 2 (后续 PR)
- [ ] `tools/list_changed` 订阅
- [ ] 信任门控 (C+1 方案: 本地自动信任 + 外部弹窗 + settings.json)

### Phase 3 (远期)
- [ ] BuiltIn SKILL 支持
- [ ] File watch 自动刷新
- [x] AI-DYNAMIC 节点 MCP 覆盖
- [x] 工作流铸造入口 B：skill 多选"生成工作流"（跨 agent 混合，项目挂靠对话框；详见 [dsl/forge.md](dsl/forge.md)）
- [x] 工作流铸造入口 C：「Plugin」页签勾选已安装 Claude Code plugin 的 skill / command / agent（详见 [dsl/forge.md](dsl/forge.md)）

---

> 基于 5 轮深度访谈 | 6 个规格文档 | 25 个文件代码变更
> 生成日期：2026-06-11 | 最终歧义度: < 5%
