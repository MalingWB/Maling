# Agent 管理页

> 待实施方案（范围更新：2026-10-20）：[首次启动引导](first-run-onboarding.md) 定义环境检测、既有 Agent 自动配置、默认 Agent／模型选择和内置工作流批量绑定。下文现状不代表该方案已实现；实施时同步收敛 Catalog command/args 归属的历史表述。

> 引导方案补充（2026-11-02）：首次引导从当前电脑的本机程序发现 Agent，即使本页为空也能发现；不以本页配置数量或旧诊断代替本轮可用性验证。本机发现后诊断成功的 Agent 自动保存为本页的已配置实例，无需用户额外添加，且不限于选为默认的 Agent。第三步选择器仅投影诊断成功且已保存的实例；本管理页仍保留已配置实例后续的异常状态。具体持久化与幂等契约见上述方案第 5.4 节。

> Catalog 扩展计划（2026-11-09，2026-11-12 两阶段落地）：[DeepSeek Harness / ZCode / Qoder ACP 接入技术方案](../../../开发计划/acp接入/DeepSeek-ZCode-Qoder-ACP接入技术方案.md) 分两阶段执行完毕。当前发布版为 14 项：DeepSeek Harness（local supplement / official / `0.2.1-rc.2`）、Qoder（official registry / official / `1.1.86`，本机优先 `qodercli`，排除 Windows aarch64）、ZCode（local supplement / community adapter / 桥接器 `0.84.1`）。未达到准入门槛的条目不得出现在新增列表。

## 1. 一句话定义
Agent 管理页负责维护当前桌面 workspace 可用的 Agent 配置，并提供诊断、编辑与删除能力。

---

## 2. 页面目标
当前桌面端需要把“节点声明用哪个 agent”和“这个 agent 实际怎么执行”分开：
- workflow 节点通过 `provider` 显式声明稳定的 Agent ID
- Agent 管理页负责维护这个 ID 对应的执行命令、参数、环境变量、Agent 目录和诊断状态

当前规则：
- Worker / Verify 节点必须显式声明 `provider`
- 当前不提供默认 Claude 兜底
- 当前同一 Agent ID 只能配置一份实例

---

## 3. 页面结构

```text
Page Header
- 标题
- 刷新
- 新增 Agent（下拉）

Agent Cards
- icon
- display name
- Agent ID
- command / args / env 摘要
- 诊断状态 / 最近检测时间（本地系统时区 `YYYY-MM-DD HH:MM:SS`）
- 诊断 / 修改 / 删除

布局要求：
- 页面级 Header 使用共享 `PageHeader` 的 `integrated` 管理页变体，与上下文管理、运行模式管理保持同一页面表面：标题左侧使用与侧栏一致的 `Bot` 语义图标，图标与标题组按视觉中心垂直对齐，并使用 `text-foreground` 随明暗主题自动反色；Header 采用 24px 水平内边距、32px 顶部内边距，并与主体保留约 28px 的纵向节奏；标题使用紧凑层级，不设置独立背景、模糊、投影或底部分割线；标题组保持至少 12rem 可读宽度，操作区在同一行放得下时与标题同行，放不下时整组换到下一行，不得把短标题截成 “Agent …”
- agent card 内容与卡片边缘保持稳定左右内边距，不允许内容贴边
- 列表列数按卡片列表容器实际宽度决定，不使用整窗 `md/xl` breakpoint：容器不足 `@2xl`（672px）时单列，达到该阈值后双列，达到 `@6xl`（1152px）后三列。右侧工作区、侧边栏和系统缩放变化后必须按容器重算，避免把卡片压成命令/参数逐字换行的窄列。卡片内部命令、参数、环境变量、最近检测固定为两列摘要；底部诊断、修改、删除允许整组换行
- 不减少命令、参数、环境变量、最近检测等关键信息项，但需通过更紧凑的标题区、信息区和操作区压缩卡片高度
- 编辑 Sheet 头部、表单区和底部操作区需要保持统一左右内边距
```

---

## 4. 新增 Agent
新增按钮使用带搜索框的 shadcn/ui `Command + Popover` 选择器，列表来自构建期打包且适用于当前 OS／CPU 的精选 ACP Agent Catalog。当前发布条目为：
- Claude：`claude-acp`
- CodeBuddy Code（CLI）：`codebuddy-code`。本机通过 `codebuddy --acp` 启动；WorkBuddy 桌面客户端不是该执行项或第二个同步目标。
- Codex：`codex-acp`
- Pi：`pi-acp`
- DeepSeek Harness：`deepseek-harness`
- ZCode：`zcode-acp`
- Qoder：`qoder`
- Kimi Code：`kimi`
- Cursor：`cursor`
- Gemini：`gemini`
- Goose：`goose`
- Qwen Code：`qwen-code`
- OpenCode：`opencode`
- Amp：`amp-acp`

两阶段扩展均已完成：第一阶段为 DeepSeek Harness 与 Qoder；第二阶段为 ZCode（社区桥接器，已完成真实后端验收）。
- 自定义 Agent：由用户输入稳定 Agent ID 和完整启动配置

限制：
- 已配置过的 Agent ID 不可重复新增
- Catalog 模板提供稳定 ID、名称、版本、图标、推荐命令、参数、主 Agent 目录、兼容 Agent 目录、来源 provenance 和平台约束。Catalog 是候选模板，不把 resume/load/image/MCP 等运行能力写成实例事实；能力仍来自当前 Doctor 与正式 ACP 会话
- 内置 Agent 以稳定 Catalog ID 识别，`command/args` 不作为用户字段持久化，读取和运行时始终从当前客户端 Catalog 注入；升级客户端后既有内置实例也跟随新的启动配置和构建期版本 pin。display name、icon、env、目录、executable location 与既有能力观测继续保留，不被 Catalog 静默覆盖。自定义 Agent 的 `command/args` 继续由用户维护
- ZCode 的只读启动模板为 `npx -y --ignore-scripts zcode-acp-server@0.84.1`。已安装桥接器时优先运行本机 `zcode-acp-server`，启动参数为空。内网可预装桥接器或提前准备该固定版本的 npx 缓存。两种入口都使用员工电脑上已配置的 ZCode CLI。
- 新增时预填 Catalog 的推荐命令、参数和 display name；内置 Agent 的命令和参数保持只读，用户只能通过 `executablePath` 调整本机程序位置，不能借此拼接或替换参数。npx 类 Agent 使用 Catalog package，Cursor、Goose、OpenCode、Kimi 和 Amp 默认调用 PATH 中已安装的可执行文件。Pi 使用 Catalog 的 `npx -y pi-acp@<version>` 适配器，同时要求用户自行安装并配置可由 PATH 发现的 Pi coding agent
- Gold Band 不下载、解压、托管或安装 Agent 二进制；非 npx Agent 的安装和 PATH 配置由用户负责，保存后 doctor 负责验证当前配置是否可运行
- 自定义 Agent 复用同一编辑 Sheet；用户填写 Agent ID、icon、命令、参数、环境和 Skills 目录。Agent ID 是持久化与 workflow `provider` 引用使用的稳定唯一标识，创建后不可修改
- 编辑 Sheet 必须显式保存 `catalog / custom / existing` 来源状态，Agent ID 的可编辑性只由来源和创建/编辑生命周期决定，不得根据输入文本是否暂时匹配 Catalog ID 反推；因此自定义输入 `kimi` 后仍可继续填写为 `kimi-for-mine`
- Agent ID 输入必须兼容中文等 IME 组合输入：组合期间保留输入法管理的临时文本，不执行小写化或非法字符过滤；`compositionend` 后再统一规范化为小写字母、数字和连字符，避免回车选词时丢失连字符或光标附近内容
- system prompt 传递能力不在新建或编辑界面展示，也不接受 `ManagedAgentInput` 覆盖；Catalog 只提供默认能力元数据，内置 Agent 的实际能力仍以当前 Doctor／ACP `initialize` 观测为准，自定义 Agent 固定为不支持，编辑时保留实例已有的内部能力值
- 新增 Agent 下拉使用 cmdk 的 active 项仅支持键盘确认，不表达业务选中态；下拉刚展开时所有可选项都不显示状态，只有鼠标悬停在具体项上时才显示 hover 背景，避免把“自定义 Agent”误看成默认选中
- Catalog 条目必须携带结构化 `sourceKind: official-registry | local-supplement`、`integrationOrigin: official | community-adapter` 和完成真实验收的 `validatedVersion`。来源标签通过七语言 key 展示；不得只在英文 description 中标注社区风险
- 官方条目的 `validatedVersions` 映射必须逐项完整；本地补充条目只使用自身 provenance，policy 不得重复声明。`validatedVersion` 必须为非空、精确 SemVer，缺失、无效或与本地条目版本不一致时，在校验图标和发布前终止生成
- 官方 Cursor 的候选 `version` 是上游发布日期（`YYYY.MM.DD`，必须是真实日期），原样记录，包括月、日的前导零；它不参与 `cursor-agent acp` 启动命令。其他官方条目接受精确 SemVer 或允许补零的三段数字版本（如 `001.02.003`），保留 Registry 原值；配置 `versionPins` 时使用锁定的精确 npm 版本。本地补充版本须与验收版本一致。刷新候选版本不等于重新验收，不得改写 `validatedVersion`。
- 同一 worktree 先完成目录刷新，再编译和封包；构建期间不得并发刷新 Catalog。Cargo 用桌面端实际使用的 Rust 解析器校验该目录，不兼容时终止构建。异步打多个包应使用独立 worktree；发布门禁按原生平台 runner 验证。
- Catalog 对当前平台的限制使用 `{ os: windows | macos | linux, arch: x86_64 | aarch64 }`，由后端统一过滤并在创建接口再次校验。Web 不拼接 `win32-arm64` 等平台字符串；不支持时返回 `agent.unsupported-platform`。既有实例不因新限制被删除或隐藏
- 构建与发版脚本合并官方 Registry 与受控 local supplement，校验 14 项内置 Agent 的身份、平台、版本及图标。联网刷新与离线维护从 `web/public/agent-icons/<iconKey>.svg` 读取同一份经过版本管理的品牌资源。图标缺失或内容无效时终止发布，并记录 Agent ID 和本地路径。Registry 图标地址仅作为来源元数据。
- 内置 Agent 优先使用官方品牌包或产品官网发布的独立图标，保留原始轮廓、品牌配色和官方底色。单色标识按原色交付。官方明暗版本由同一 SVG 根据客户端当前 `color-scheme` 显示。官网图标更新通过仓库资源变更随新安装包交付。逐项来源见 [Agent 管理开发计划](../../../开发计划/新增流程/agent管理.md)。
- Catalog 的 `fetchedAt` 记录当前发布内容的来源时间。有效目录内容和来源信息一致时保留该时间与已有编译输入。Registry 的未收录条目变化可单独写入 snapshot，显式 `SOURCE_DATE_EPOCH` 继续用于可复现构建。`resources/agent-catalog.json` 与 `resources/acp-registry.snapshot.json` 统一按 LF 检出，避免 Windows 换行转换触发重新发布。
- snapshot、Catalog 和图标先在 staging 中完整生成并校验。全部字节一致且无淘汰项时，跳过备份、恢复日志和正式文件写入。存在变化时，恢复日志覆盖两个 JSON、全部在用图标及本次淘汰的受管图标，备份其中已有的文件。只原子替换内容变化的文件，删除本次淘汰的受管图标。替换或删除前复核原文件，提交前校验整组结果。
- 生成与手动恢复共用 proper-lockfile 跨进程锁。每秒续期，30 秒未续期的锁可回收。只有锁竞争（`ELOCKED`）会退避重试，每次取锁默认最多等待 35 秒，超时报 `AGENT_CATALOG_LOCK_TIMEOUT`。目录缺失、权限不足等错误立即返回原始原因。
- 联网生成先在锁内恢复上次发布并读取输入，释放锁后请求 Registry 和校验 npm 版本。重新取锁后再次恢复，再进行暂存和发布。离线生成只取锁一次。发布前复核 policy、local supplement、snapshot 和 Catalog 的内容摘要及存在状态，发生变化时报 `AGENT_CATALOG_INPUT_CHANGED` 并保留当前文件，防止迟到结果覆盖新输入。
- 恢复日志 v3 的 SHA-256 覆盖版本、发布阶段和完整记录，包括删除操作、目标路径、新旧文件摘要、临时文件及备份路径。确认新版、回滚或清理前先校验日志。摘要不符、缺失或版本不受支持时保留现场并停止恢复。此版本号只用于临时日志，Agent Catalog 仍为 v2。
- 提交前普通失败整批回滚。进程中断后，只有仍处于发布阶段且全部目标的存在状态和摘要均符合新版，才确认新版。否则恢复到逐字节一致的旧版，包括删除本次新建文件和找回缺失文件。恢复日志缺项、所需备份无效或发现文件内容与新旧两版均不符时，停止恢复并保留日志与备份供排查。离线维护使用已提交 snapshot、local supplement 与图标，不访问网络。
- Kimi Code 的主 Skills 根目录为 `.kimi-code`，兼容读取通用 `.agents`；Gold Band 在这些根目录下统一追加 `skills`
- Pi 的官方 Skills 根目录按作用域不同：全局为 `~/.pi/agent/skills`，项目为 `<project>/.pi/skills`，两端兼容读取 `.agents/skills`；Pi 模板因此默认开启主目录拆分，全局主目录为 `.pi/agent`、项目主目录为 `.pi`
- 第一阶段 DeepSeek 使用 `.dsh` 主目录并兼容 `.agents`；Qoder 使用 `.qoder` 主目录并兼容 `.agents`
- 第二阶段 ZCode 只有通过准入后才使用全局 `.zcode`、项目 `.agents` 的拆分主目录，并兼容读取用户 `.agents`；不得向项目 `.zcode/skills` 写入

---

## 5. 编辑能力
当前 MVP 编辑项：
- display name
- command
- args
- env（按 `KEY=VALUE` 随 Agent 配置保存到本机 settings，不是临时环境或系统密钥库；界面必须明确本机持久化语义。登录类凭据优先引导供应商登录流程，例如 Qoder 使用 `qoder login`；用户显式填入 token 时不得写入日志、诊断摘要或遥测）
- icon 支持内置 key、HTTPS/data URI 或应用内绝对资源路径。用户也可通过系统文件选择器导入不超过 1 MB 的 PNG、JPEG、WebP 或 SVG。图片以 data URI 随实例配置保存，移动原文件后仍可显示。新建自定义 Agent 和空值使用 Gold Band Logo，已保存的 `agent` 使用通用 Bot 图标。
- 内置 Agent 使用彩色标识，单色标识配彩色底座。明暗主题下，内置图标、导入图片和 Gold Band Logo 均保留原色。控件、状态点和透明度表达选中或禁用等状态。
- 图标字段的 key、URL 与 data URI 属于持久化实现，不在编辑 Sheet 中暴露文本输入；界面只提供当前图标预览、系统文件选择器和恢复默认 Logo 操作。既有实例中的 URL、data URI、内置 key 与旧 `agent` 值继续正常渲染
- “选择图片”和“恢复默认图标”是一次性命令而不是可选模式，统一使用透明 `ghost` 样式；只有当前 hover 或键盘 `focus-visible` 的命令显示交互反馈，不得让两个操作同时呈现为已选中
- 图标操作区包含多个交互控件，必须使用 `fieldset + legend` 分组，不得复用包裹单个输入框的整行 `<label>`；每个按钮的命中范围只限自身矩形，禁止整行转发到“选择图片”
- “恢复默认图标”的目标随编辑器来源一起初始化：Catalog 新建或既有 Catalog Agent 恢复为该 Catalog 项自己的 `iconKey`，自定义 Agent 恢复为 Gold Band Logo；不得将所有 Agent 统一重置为 Gold Band Logo
- 编辑器以单一生命周期状态统一管理 `open`、来源、Agent ID、表单、文本配置和初始快照；Catalog、自定义和既有实例入口一次性替换完整状态，关闭或保存成功只切换 `open=false`。Sheet 的退出动画期间保留当前 draft，下一次打开再整体初始化，避免内容闪变被误认为抽屉重新打开
- 公共 Sheet 的 overlay 默认跟随 Root 的 `modal` 语义：模态 Sheet 保留遮罩，非模态侧栏默认不渲染遮罩。Agent 编辑器以及其他桌面编辑/详情侧栏统一使用非模态语义；仅窄屏工作区等真正覆盖主界面的 Sheet 保留模态遮罩，避免关闭侧栏时全局页面由暗变亮
- 删除确认框以统一生命周期状态维护 `open + target`；确认、取消或失败只关闭弹窗，不在退出动画期间清空 target，确保 Agent 名称在动画完成前保持稳定
- 删除确认前统计当前用户模板以及已注册/current workspace 中受影响的 Task 和定时任务；引用来源统一覆盖普通 Worker 本机模型绑定、历史 Worker `provider`、AI-DYNAMIC 固定/引导/可选 Agent、Direct 定时快照和 AUTO 定时快照。同一实体包含多个相同 Agent 引用时只计一次
- 引用统计逐项隔离损坏的 Task authoring、定时定义和 Workflow 快照；确认框同时展示正常引用数量与“无法确认”的 Task / 定时任务数量，并明确警告删除后 unknown 项可能留下失效引用。unknown 不得伪装为 0，也不阻断用户在读完提示后显式删除
- 引用统计失败时禁用确认删除并提供重试；统计结果只用于二次确认，删除仍不级联清理引用，已有定义保留失效 Agent ID
- 主 Agent 目录（默认由全局与项目共用；可通过右侧分裂图标切换为全局主目录和项目主目录）
- 兼容 Agent 目录
- 跨端会话合并与外部会话同步属于暂未对客开放的高级运行能力，当前版本不在 Agent 卡片、新增 Agent 或修改 Agent 界面展示；底层配置、持久化与 runtime 行为继续保留，后续具备自动能力发现与清晰使用场景后再开放

交互：
- 通过右侧 Sheet 编辑
- Catalog Agent 的 `command` 与 `args` 由当前 Catalog 管理，在编辑 Sheet 中保持原生只读语义，统一使用 `muted` 表面与弱化文字；可编辑的 `displayName`、`env` 和目录字段统一使用 `background` 表面（覆盖 Textarea 的主题深色变体），去除只读字段的编辑态 focus ring。字段不得改为 `disabled`，用户仍可聚焦、选择和复制实际启动配置。自定义 Agent 的对应字段保持普通可编辑样式
- `command` 在脏状态比较和持久化前统一移除前后空白；只增加或删除命令首尾空格不视为配置修改，前后端配置边界都必须执行同一规范化规则
- `args` 按空格或换行分隔参数，编辑态保留原始多行文本，保存时按空白拆分为真实进程参数，避免一行内多个参数被合成一个参数。持久化后的 `args` 即真实进程参数：Doctor、连接池和 Worker 启动都原样作为 argv 传递，不再按空白二次拆分，含空格的单个参数（带空格的脚本路径、`-c` 命令体等）保持为一个参数。
- `env` 按 `KEY=VALUE` 输入，编辑态保留原始多行文本，保存时再解析；字段说明使用七语言文案告知“保存到本机配置”，不得声称 token 不会被 Gold Band 保存
- 主 Agent 目录允许为空；为空表示相应作用域不参与 Skills 发现、写入和同步。默认未拆分时，全局和项目都使用同一个主目录；点击主目录标题右侧的分裂图标后，按钮呈选中态并显示“全局主目录 / 项目主目录”两个输入框。分裂状态由可选项目主目录字段是否存在表达，不额外持久化布尔状态
- 兼容 Agent 目录按行输入，保存时去除空项、重复项和在同一作用域与主目录相同的项；不能因为项目主目录与兼容目录相同就把该目录从全局读取策略删除。兼容目录在全局和项目作用域都参与 Agent 的 Skill 读取，但不作为 Gold Band 同步写入目标；各作用域最终策略再按规范化路径去重
- 上下文管理中的全局与项目 SKILL 列表必须按作用域扫描所有已配置 Agent 的完整读取目录：全局主目录加兼容目录、项目主目录加兼容目录；未拆分时两端主目录相同。多个 Agent 共享 `.agents` 等同一物理目录时只扫描一次，卡片来源仍显示实际目录名
- SKILL 创建、同步目标对账、冲突检测和同步状态只使用对应作用域的主 Agent 目录，不能因为兼容目录可读而向兼容目录创建文件或软链接
- SKILL 卡片以实体目录为主体，软链接不生成独立卡片；右上角目录标识展示实体实际所在的 Agent 目录，同名但实体目录不同的 SKILL 允许分别展示
- 卡片底部竖线左侧展示读取目录包含该实体目录的全部已配置 Agent；右侧展示不能直读该实体、可在自身主目录创建软链接的 Agent
- 若某个 Agent 已能通过主目录或兼容目录直读实体，但其主目录仍保留历史软链接，则该 Agent 同时出现在左右两侧：左侧表示直读关系，右侧绿色状态图标仅提供删除现有软链接的入口；删除成功后右侧图标消失，左侧图标保留，并且不再提供重新创建冗余软链接的入口
- Agent 新增、删除或目录配置变化后，左右图标集合根据当前配置和实际软链接状态动态重算，不自动清理用户文件系统中的历史软链接
- system prompt 是 Gold Band 内部维护的实例能力而不是 ACP 标准能力发现结果：已验证的 Claude 通过 ACP `session/new` / `session/load` 的 `_meta.systemPrompt.append` 传递稳定 system prompt；其他内置与自定义 Agent 默认关闭，并仅在新会话首个 user prompt 内嵌隐藏稳定上下文，恢复会话不重复注入
- “支持跨端会话合并”与“启用外部会话同步”分开保存；能力关闭时启用值必须在前后端同时归一化为 `false`
- 隐藏期间编辑其他 Agent 字段必须原样保留已有跨端能力与同步配置，不得因为界面不可见而静默关闭或改写；新建实例继续采用 Catalog 或自定义 Agent 的既有默认值
- 修改 Sheet 必须基于规范化后的持久化配置判断脏状态；未修改时“保存”按钮禁用，提交入口也不得调用更新接口或触发自动诊断。参数仅改变空格/换行、环境变量仅调整行顺序但规范化结果一致时，不视为配置修改
- 新增或实际启动身份变化时，保存前先撤销旧代次和三个观测域，保存成功后只补查当前配置一次。改名、图标和 Skills 策略不会中断连接或重查。保存不等待 Doctor。
- 自动诊断运行期间，卡片沿用“诊断中”加载状态并暂时禁用修改、删除和重复诊断；诊断完成后通过桌面事件刷新全局 Agent registry，并按健康或异常结果展示数秒横幅
- 新增、编辑或删除某个 agent 时，只允许影响该 agent 自身的诊断缓存；其他已诊断 agent 的状态与最近检测时间必须保留
- 管理页在同一个桌面进程内按 `observationRevision` 合并注册表、配置响应、健康和模型通知。只有注册表和目标配置操作能改变成员或启动字段。目标行还要校验 `launchGeneration`，同代较早观测不得覆盖较晚观测。展示时间 `checkedAt` 不用于判断先后。
- 模型发现请求及检查按钮的完成状态绑定 Agent、启动代次和模型。换代后即使模型 ID 相同，也不能复用上代请求或让旧成功隐藏新代入口。
- 同一项目和目录的命令菜单共享订阅。最后一个菜单关闭后撤销尚未发出的 Skills 扫描，保留 ACP 命令轻读。关闭期间的 Skills 失效留到下次打开时一次读取，已发出的结果仍核对作用域与代次。

### 接入说明与检查结果（2026-11-16）

- 新增和编辑 Agent 的 Sheet 在字段上方展示“接入条件”“检查步骤”和“最近结果”，不新增独立页面或第二套 Doctor。
- 接入条件由 Catalog 的 `localLaunch`、`installedCommand` 与 npx fallback 派生：展示首选 PATH 命令及参数、可选的本机 CLI 兜底、npx fallback、npx 是否仅接受已准备缓存，以及供应商认证要求。自定义 Agent 展示当前命令、参数和通用 PATH/认证条件。
- 检查步骤固定展示命令解析、ACP adapter 启动、initialize、session/new、能力读取和诊断进程清理；当前 Doctor 没有逐步进度事件时，不伪造每一步的实时状态。
- 最近结果复用 `ManagedAgentVm.diagnostic`：正常、需重新诊断、异常分别展示状态、检查时间和结构化原因。新增时提示保存后自动检查；编辑时若表单未变化可“立即检查”，若已修改则提示保存后按新配置检查，并禁用针对旧配置的立即检查。
- `provider.auth-required` 只表示真正的认证事实，展示七语言摘要并从结构化 `params.missingEnv` 列出需要配置的环境变量；有认证方法但没有缺失环境变量时提示完成供应商认证。Doctor 超时、用户取消、transport 中断和 adapter 退出保持原错误码，不得改写成认证失败；ACP `optional` 认证变量缺失不参与阻断判断。
- Agent 卡片、顶部通知和会话可用性仍只以 canonical 诊断快照为准；接入说明是 Catalog 投影和操作引导，不成为新的健康状态来源。

配置持久化：
- `settings.json` 使用 `settingsSchemaVersion` 标记结构版本；缺少版本号的旧配置视为版本 `0`
- 桌面端、CLI、MCP 和应用服务统一通过同一个设置加载入口读取配置；旧 Agent ID、`skillsDirOverride` 和缺失的目录字段只在版本升级时迁移，并通过原子写一次性写回当前版本
- settings schema v2 将已保存参数中的 `@zed-industries/codex-acp` 包规格一次性替换为 `@agentclientprotocol/codex-acp@latest`；其他自定义 Codex 命令和参数保持不变
- settings schema v3 为旧实例一次性补齐 icon、system prompt 传递方式和跨端会话合并能力；旧 Claude 继承已知的 `_meta.systemPrompt.append` 能力，其他旧 Agent 默认不支持。曾经启用外部会话同步的实例同步标记为具备该能力，以保留既有行为
- 当前版本配置在后续启动时只解析和检查版本，不重复迁移或写回；未来版本高于当前程序支持范围时必须明确报错
- 配置解析或迁移失败不得静默回退为默认设置，避免启动时内存配置与保存时磁盘配置不一致

---

## 6. 诊断能力
每个 agent card 提供：
- 手动“环境诊断”按钮
- 只有 `diagnostic.available=true` 且诊断保存的指纹与当前有效启动指纹一致时，状态图标才显示“正常”。曾成功但缺少指纹或指纹不一致时显示“需重新诊断”，此时禁止用于可用 Agent、工作流和默认模型选择。有效启动指纹由 Agent ID、实际选中的规范化程序路径、参数、配置的环境项、是否指定程序路径和生效的本地 Claude 选择与约束共同决定。即使配置文本不变，PATH 选中另一程序也会使旧结果失效。仅修改显示名、图标、Skills 目录或外部会话同步开关时继续复用。配置冲突校验仍比较完整配置。
- Agent 管理页不承载 Node.js/npm/npx 的全局运行环境报告或重测；这些交互属于首次启动引导。Agent Doctor 因 npx/npm 失败时只在当前卡片展示结构化原因，用户可通过设置页“重新运行引导”进入全局环境检测。
- 最近检测时间（展示为本地系统时区 `YYYY-MM-DD HH:MM:SS`）
- 错误原因（如果有）
- 持久化自定义 Agent 缺少启动命令时不得阻断桌面启动或其他 Agent 加载；该实例保留在列表中并处于不可用状态，诊断展示 `agent.launch-command-missing`，用户补充命令并保存后重新诊断
- doctor 失败时在诊断状态旁显示问号帮助入口；该入口使用 shadcn/ui `Popover`，点击或键盘激活后展示 raw 原因与 ACP Registry 配置帮助，不使用自定义大面板。raw 原因优先取 ACP JSON-RPC `error.message`、已分类故障 stderr（`params.reason`，限 2000 字符）和启动失败 `osError`；没有这些原始原因时才回退到本地化错误句。配置帮助仅包含参考 ACP Registry 配置命令、参数、环境变量、网络和认证状态，其中 ACP Registry 为外链 `https://agentclientprotocol.com/get-started/registry`，使用产品链接样式，点击后通过统一 `openWebTarget` 在内置浏览器打开，不走系统浏览器，也不在卡片内展开具体下载步骤
- Agent 管理页复用当前工作空间的 draft 右侧工作区投影（与快速对话、创建定时任务相同），因此诊断帮助可以打开内置浏览器；未打开工作区时右栏保持收起
- 诊断运行中按钮展示圆形加载动效
- 诊断完成后根据结果显示数秒横幅：正常为成功横幅；异常横幅只展示固定主句「环境诊断未通过：{{reason}}」。`reason` 取 ACP `message`、故障 stderr 的首行短摘要；启动失败（`acp.adapter-start-failed`）使用带命令名的本地化句「无法启动 {{command}}：{{osError}}」，问号 Popover 仍展示原始 `osError`；多行 npm 日志只取首行，完整原文仍在异常旁问号 Popover 中。没有原始原因时横幅为「环境诊断未通过。」。横幅不得直接展示内部 `Display` 英文串，例如 `ACP adapter transport interrupted`
- 横幅在浅色模式下必须保证文案可读性，成功态文案与图标应复用主题语义成功色 token，不允许在页面里硬编码浅绿色并导致低对比度问题

后台能力：
- 首屏先读已存摘要，引导完成后核对已配置 Agent。只补查缺失和启动指纹不匹配的健康记录。匹配的成功或失败记录即使过期也不在启动时重查。
- 用户主动打开管理页、实际选用时检查目标。成功结果复用 60 分钟，失败自动冷却 5 分钟，手动可立即重查。过期、切换项目、恢复路由或空闲均不安排探测。
- 请求以 Agent、进程内启动代次和目标合并。目标为健康、指定模型、项目与实际 cwd 的命令。只有同一个工作位置的健康诊断可同时提供命令观测。
- 同一 Agent 互斥，最多同时运行 4 个适配器。未运行的手动请求优先，同键等待者共享一次执行。协议和等待者各自上限 180 秒。等待者全部离开后撤销需求，实际退出后释放名额。
- 请求单次执行，返回更新、未变化、未观测、跳过、被取代、取消或结构化错误。只有数据更新事件触发相关范围重读。检查进度随本次异步请求结束。
- 手动诊断和自动诊断都必须在诊断结束、初始化失败、超时或客户端关闭时关闭 ACP adapter 进程树
- 诊断对当前已配置的 ACP adapter 通用执行，不再限定 Claude；首次运行 npx 或本地二进制 adapter 可能需要安装依赖，耗时可达到 1 分钟以上
- ACP adapter、doctor 共用 Rust 进程环境解析层，不得在调用点按 Kimi、Cursor、包管理器或固定安装目录增加特判。Windows 的稳定优先级为“Agent 显式配置 PATH → 当前桌面进程 PATH → 用户注册表 PATH → 系统注册表 PATH → 平台通用目录”，每次创建 ACP 进程前通过注册表 API 动态读取 `HKCU\Environment\Path` 与 `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment\Path`，展开 `%VAR%` 后按大小写不敏感去重，因此用户在应用启动后安装并正式写入用户/系统 PATH 的 Agent 无需重启 Gold Band。macOS / Linux 的稳定优先级为“Agent 显式配置 PATH → 用户登录 Shell PATH → 当前桌面进程 PATH → 平台通用目录”，首次解析当前 Unix 账户的默认 Shell，以 `-ilc` 登录交互模式读取环境并在 2 秒总超时内回收异常 Shell；成功或失败结果均按应用进程生命周期缓存。Shell profile 输出通过边界标记解析，只采纳其中的 `PATH`，并禁用 Oh My Zsh 自动更新与 tmux 自动启动；解析失败时继续使用当前进程 PATH。Unix 按大小写敏感语义去重，平台通用目录仅补全 `~/.nvm/versions/node/*/bin`、`~/.local/bin`、`~/.cargo/bin`、`~/.volta/bin`、`/opt/homebrew/bin`、`/usr/local/bin` 等非 Agent 专属位置。登录 Shell/注册表读取和 PATH 合并只发生在 doctor / ACP 进程创建边界，不进入消息处理热路径
- Windows 裸命令在每个 PATH 目录中只按 `.exe`、`.com`、`.cmd`、`.bat` 顺序选择可由后台进程稳定启动的候选，不自动选择 `.ps1`，也不把 npm 同目录生成的无扩展名 Unix shell shim 当作 Win32 应用；用户显式填写带扩展名命令时只按原名查找。必须使用 PowerShell 脚本的自定义 Agent 应显式配置 `pwsh` / `powershell` 与 `-NoProfile -File <script.ps1>` 参数
- 若 adapter 启动失败，诊断原因必须保留底层 OS 错误文本，例如 `No such file or directory (os error 2)`，不能只显示泛化的“failed to start ACP adapter”
- 诊断失败对客展示结构化错误码，不把内部 `Display` 直接作为原因。常见码为 `acp.adapter-exited`、`acp.adapter-start-failed`、`acp.doctor-timeout`、`acp.session-request-failed`。诊断 snapshot 为 `error { code, params, raw }`；ACP JSON-RPC 失败时保留 `raw`（如 `{ message: "Authentication required" }`）。Agent 管理横幅、工作流 / 会话 / 运行模式选择器都展示同一条 compact 原因：优先 raw 首行（ACP `message` / 有界 stderr 首行 / `osError`，上限 120 字），没有 raw 时才回退本地化主句。问号 Popover 展示完整 raw。选择器不得展开完整 stderr，也不得把 `acp.session-request-failed` 显示成没有具体原因的「请重试」。故障 stderr 不写入默认 INFO，也不为 npx 增加特判
- doctor 与正式 ACP 连接共用 adapter stderr 字节流诊断：Windows 本地代码页或任意非法 UTF-8 输出不得中止 stderr 消费，详细日志必须保留 lossy 可读文本与有界原始字节前缀，并携带具体 Agent id、adapter command 和可获得的进程退出状态。常规日志不得直接展开 stderr 正文。对客诊断结果不依赖“记录详细日志”开关即可拿到已分类的有界故障 stderr；详细日志仍按原规则保留完整诊断字节。稳定噪声（`npm warn Unknown user config`、adapter `[session/query]`）即使详细日志也不逐行写入，只在连接关闭时保留有界摘要；`npm error` / `ENOSPC` 等故障行仍进入详细日志。doctor standalone 连接的关闭因果链与退出状态默认不写 `INFO`。
- 诊断受理、执行、合并、耗时和失败原因码记录在 DEBUG。日志禁止输出凭证、启动参数、环境或会话正文。
- 当前目录固定参考 Claude、CodeBuddy Code、Codex、Pi、DeepSeek Harness、ZCode、Qoder、Kimi Code、Cursor、Gemini、Goose、Qwen Code、OpenCode、Amp 十四类精选 Agent，同时允许任意合法自定义 ACP Agent；CodeBuddy Code CLI 保留 `codebuddy-code` 的稳定 ID、启动配置与图标，WorkBuddy 仅作为有归属证据的素材来源显示；Qoder 在 Windows aarch64 不进入新增入口；ZCode 来源标识为社区适配，全局目录 `.zcode`、项目目录 `.agents`
- Agent Doctor 不使用业务会话的可选 MCP 排除结果。业务会话在创建或恢复时排除故障服务并成功继续，不改变该服务的启用配置，也不能作为环境诊断成功的依据。
- 单个 Agent 每轮诊断从取得执行资格起共享 3 分钟截止时间，覆盖 adapter 启动后的初始化、会话创建、命令发现和诊断会话清理；单次失败后结束本次请求。超时以 `acp.doctor-timeout` 和当前阶段记录原因，回收进程树并保留有界失败日志；进程回收复用既有平台机制，Unix 的 2 秒终止宽限不计入协议等待预算。正常业务会话的请求期限不随 Doctor 改变
- 所有诊断入口和命令目录刷新按稳定 Agent ID 互斥，不再持有跨 Agent 的全局运行锁；同一 Agent 在全局与 workspace 命令目录刷新之间仍不能重叠，因为它们共享该 Agent 的 doctor 目录。全应用最多同时运行 4 个诊断 adapter，批量诊断最多使用 4 个 worker；等待同一 Agent 的请求不提前占用 adapter 名额，运行集合随 guard 释放删除，不持久化
- 菜单补查可以合并到相同启动版本和工作位置的健康检查。最后一个健康消费者撤销后，仍有菜单等待时按命令目录的观测状态决定是否执行，原健康信息保持不变。此后新发起的健康检查独立受理。
- Direct 创建和预验按 Agent 选择器的生效指纹读取当前能力。旧失败不能阻止新配置的选择，旧模型和权限不能用于附加校验。计划和启动仍须分别核验可执行绑定。
- 健康、模型和命令以同一有效启动指纹归属，可靠写入后分别发布。命令只保存 ACP 原始观测，未收到通知为 null，合法空列表为 []。Skills 在查询时投影，单独变化只通知受影响的消费者。
- 诊断结果除健康状态外，还要缓存 agent 返回的 `modes` / `configOptions` 能力摘要，供工作流编辑器直接复用。Doctor 与正式会话共用同一份 ACP `initialize` 客户端能力声明，因此依赖 `parameterizedModelPicker` 才能展开思考强度或 `model_config` 的 Agent，诊断目录与运行期目录必须看到同一套 `configOptions`。作者态当前表的 `thought_level` / `model_config` 不得当作其他**已观测**模型的已验证目录。作者态按 `modelBoundCatalogs[modelId]` 投影所选模型最后一次观测（Doctor 成功或正式会话活目录均可写入）；正式会话还会把诊断 `configOptions` 的当前模型与绑定行改成该活目录，不改 `checked_at`、不剪枝模型列表。尚未观测的模型先复用当前这份配置发起，返回后再按该模型缓存。工作流绑定注入不得因作者态当前 `configOptions` 缺少这些绑定项而拦住发起；工作流编辑器保存校验与 Inspector 菜单共用所选模型投影目录，不得用 Doctor 当前表把 Grok 的 effort / Fast 报成不属于当前 Agent。不支持的项由 `session/new` 回滚。同一 ACP session 的 runtime continue 只传 snapshot 显式覆盖；新节点按已观测 `modelBoundCatalogs[modelId]` 静默 retain。会话页 composer 读本会话 `modelBoundCatalogs` 与活目录。
- 首次验证有效启动身份时，已准入的同目标回合仍可继续。若另一目标尝试借用仍在使用的连接，新请求报告忙。待原回合结束并释放连接后可再次操作。删除后旧配置不能再启动进程。仅引导检查中的候选不具备正式会话执行权。
- 健康、模型和原始命令快照分别存放于用户数据根目录的 `desktop/agent-diagnostics.json`、`desktop/agent-model-catalogs.json` 与 `desktop/agent-command-catalogs.json`。重启后仅复用与当前有效启动指纹一致的快照。正式会话回填还要核对来源项目和连接代次，项目 Skills 仅参与本次查询投影。

---

## 7. 与 workflow 的关系
Agent 管理页不是 workflow 编辑器，但它决定 workflow 里声明的 agent type 是否可执行。

当前约束：
- workflow 节点中的 `provider` 字段表示稳定的 managed Agent ID
- workflow 画布、Agent 选择器、会话标题和侧栏统一从当前 `AgentRegistryVm.agents` 实例读取 display name 与 icon，不允许维护按 provider ID 推导图标的内置白名单；因此 Catalog Agent、自定义 Agent、用户上传图标和默认通用图标共享同一展示语义。Select / 列表式 Agent 选择器的触发器与选项都必须渲染该 icon，不能只展示 display name，也不得用通用 Bot 图标替代实例 icon。图标按 SVG viewBox 显示，避免裁切原始轮廓和底色。现有 Codex 资源的透明留白补偿集中在 `agentIconClass`，仅用于允许补偿的图标槽。
- 创建任务与工作流编辑器的节点 Agent 下拉展示全部已配置 Agent；最近一次 doctor 成功的 Agent 可选择，未运行 doctor、doctor 失败或诊断缓存缺失的 Agent 保留展示但禁用，并展示与 Agent 管理横幅相同的 compact 诊断原因，不展开完整 stderr。是否来自内置 Catalog 不参与可用性判断
- 已有节点引用的 Agent 诊断失败后必须保留原选择，不得把节点表现为“未关联 Agent”；该工作流不能保存或启动，后端命令入口继续拦截，用户可到 Agent 管理页手动重试诊断
- 若节点引用的 agent type 未在 Agent 管理页中配置或未通过 doctor，则 workflow 校验失败
- workflow 节点权限模式必须来自该 agent 最近一次 doctor 缓存的 `supportedModes`；切换 agent 时不继承旧 agent 的权限模式
- 权限模式与 Profile 是正交配置：权限模式通过 ACP `session/set_mode` 或 mode 类 `session/set_config_option` 控制工具授权，Profile 提示词继续约束节点职责和允许产物。把规划节点实时切换为完全授权只表示 Agent 可以执行该权限模式允许的工具，不会解除 `pf-builtin-plan` 的“只规划、不修改代码”职责；需要实施时应切换/新增开发 Profile 节点
- Auto Accept 是 Gold Band client 层布尔，与原生权限模式正交：出现在所有权限下拉底部，不进入 Agent `supportedModes`，不按 Agent ID 隐藏，也不改写 adapter `cli-config` 或 `--force`
- 节点详情页应展示当前节点绑定的 agent type，便于确认执行来源

---

## 8. 一句话总结
> Agent 管理页解决的是“这个 Agent ID 在当前 workspace 里怎么跑、从哪些 Agent 目录发现 Skill、是否健康”；节点执行仍然由 workflow 显式声明 `provider` 决定。


## npx 安装缓存修复

- npm/npx Agent 诊断失败且当前诊断原始原因包含 npm ENOENT 与明确的 `_npx/<安装目录>/package.json` 缺失路径时，异常状态旁提供“修复缓存”。这是候选入口，实际可操作性由后端预览核实；不解析共享 npm 日志、不处理任意内部文件缺失。
- 点击后立即显示检查中状态，使用同一启动环境、工作目录及 npm 安装查询实际缓存根目录。支持常用 cache/userconfig/globalconfig 参数；无法确认配置或路径时拒绝修复。
- 预览只提交 Agent ID。后端解析实际启动程序，核对诊断属于当前失败的启动配置，确认缓存路径后再次校验有效代次。预览凭据绑定 Agent、启动指纹与代次、诊断、工作目录和已验证目录集合，配置 A → B → A 后旧预览失效。确认时提交 ID 与凭据，重新核实后执行。支持多个明确目录，去重后最多 16 个。保留其余 _npx 安装和 _cacache。
- 确认弹窗说明共享影响、重新下载可能性，并允许展开查看目标目录。按钮为“清理并重新检测”；取消不修改磁盘。
- 只删除实际缓存 _npx 下的直接安装子目录。拒绝越界、父级跳转、安装目录软链接/junction，以及已恢复的 package.json。目录删除使用标准库且不跟随内部链接。
- 用户确认后直接尝试清理校验通过的目录，不要求退出 Agent，不主动关闭连接、杀进程或强制解锁。确认弹窗提示“正在使用这些缓存的 Agent 可能中断，建议先停止相关任务。”修复持有当前 Agent 的诊断互斥，等待已开始的诊断结束并暂缓后续诊断，结束后自动释放；修复操作本身禁止并发重复执行。占用或权限错误逐项返回，允许部分清理失败。
- 清理结果逐项返回；全部成功后重新诊断当前 Agent，明确区分清理失败、清理成功但诊断失败、诊断通过。操作期间禁用重复及当前卡片冲突操作。正常列表只做有界错误文本解析，无 npm 查询或缓存扫描；查询限时 10 秒，目录操作放后台线程。
- 实现复用 npm、现有进程组、shadcn/ui AlertDialog 与诊断接口。仅保留修复操作互斥及现有当前 Agent 诊断互斥，无持久缓存或任务队列。删除 I/O 与目标目录规模相关，不做全缓存扫描或预计算体积。

### 按模型主动获取配置（2026-10-08）

- 作者态模型选择器（工作流 Worker / AI-DYNAMIC、AUTO 设置和主页 composer）以及会话内追问的模型选择器在所选 Agent＋模型尚未观测时，在模型下拉菜单底部（分隔线后）显示「尚未获取此模型的配置」提示和可选的「获取模型配置」菜单项；入口不占用工具栏行内空间。选择该项不关闭菜单，获取成功后菜单保持打开并原位展示新出现的配置分组；获取状态与失败原因归属 Agent＋模型，关闭再打开菜单后保留。不点击仍可编辑、保存和发起；菜单继续复用最近目录，但不得把另一模型的目录当作删除配置或拒绝模型绑定项的依据。
- 点击仅对所选模型执行 ACP 初始化、空会话和模型切换，读取真实返回的配置；不调用 `session/prompt`，不接入任务 MCP，不创建任务或 Run。成功写入 Agent 级模型配置目录 `modelBoundCatalogs`（与 Doctor 健康快照分开持久化，Doctor 探测失败不清除），其他节点和入口复用；缺少配置或返回错误模型不得标为已获取。已观测的空配置表也是有效结果。
- 获取期间显示加载状态并禁止重复点击，其他编辑保持可用；失败保留原选择并允许重试。获取只更新能力选项，不自动修改或保存用户偏好、模型绑定或工作流。正常会话仍可补充能力目录。
- 前端同 Agent＋模型请求合并；后端复用 Doctor 每 Agent 互斥及全局最多 4 个探测进程的限制。进程 I/O 位于 blocking worker，提交前校验 Agent 配置未变；期间已有正式会话观测到目标模型时优先保留该结果。结果按请求 Agent＋模型归属，切换选择后的迟到结果不覆盖当前选择。成功和失败都清理临时会话及进程，失败诊断沿用有界保留。
- 工作流字段显示、校验、编辑和保存共用配置投影。只有目标模型已有观测时，作者态保存才执行等价思考强度字段映射及失效字段清理，并同步当前 `configOptions` 和该模型的 `modelBoundOverrides`；显式编辑按菜单中的选项生效。已列出但非法的值仍进入校验。未观测时保留原值，由真实会话配置处理。
- 运行前不使用另一模型目录裁剪未观测模型的设置。运行时回滚只改变本次 session snapshot，不反向改写模板偏好；同会话继续执行沿用 snapshot，防止冻结作者态配置重新带回。

## 首次启动发现与本机路径

引导只启动已准备的本地适配器，使用与普通运行相同的 executable_adapter；内置 command/args 仍由 Catalog 管理，可选 executablePath 仅覆盖程序绝对路径，后端校验文件存在。向导文件选择器修复路径后重新诊断，保持稳定 Agent ID 与其他配置。

全部诊断成功项先合并保存到 SettingsConfig.agents，再保存带配置指纹的健康快照，最后发布 registry 事件；写入失败不进入向导选择器。取消不撤销已登记项。配置变更／删除会抑制本轮旧结果并使选择失效；后续诊断失败保留正式实例及结构化异常状态，不删除配置。设置可重新运行引导或直接进入默认工作流应用预览。

引导预览与应用默认设置时各自重新核对所选 Agent 的有效启动身份。若预览后可执行文件被移除或已切换到另一启动目标，应用返回 `setup.agent-unavailable`，保留原设置及模板绑定。

引导候选初筛和指定模型检查共用[按需调度](../../../开发计划/acp接入/Agent按需诊断与命令目录刷新技术方案.md#32-请求合并和容量)和全局并发上限。合并范围限定在本轮引导内，保留隔离运行目录及引导取消语义。用户手动检查优先于尚在排队的自动初筛。

## 命令目录首读与诊断事件

桌面创建时只登记命令目录文件位置与已配置的 Agent ID。首次后台核对、按作用域查询、会话发布或配置失效中最早到达的一项负责加载目录。其他调用共享本次加载，目录仍按当前指纹、项目和实际工作位置筛选。配置写入和诊断核对在进入提交锁前完成首读，命令文件大小不影响窗口创建。首次读盘仍有整文件解析成本。

修改已有 Agent 的有效启动身份或删除 Agent 时，先核对配置和启动代次，记录 `settings.json` 的版本，并暂停该 Agent 的连接新建与复用。等待旧连接关闭时释放全局提交锁和设置文件锁。其他 Agent 可继续读取注册表、提交诊断和保存设置。关闭失败时结束本次保存，保留当前配置并恢复连接准入。

关闭成功后，在提交锁外根据最新的健康、模型与命令目录快照生成候选文件。提交时重新核对各域快照，保留其他 Agent 同时发布的结果。若配置、启动代次或设置文件版本已变，返回 `setup.configuration-conflict`，保留已生效的配置和观测。核对通过后才撤销旧代次、清理受影响的观测并保存配置。提交或回滚完成后恢复连接准入。

每个探测请求独立返回终态。持久健康摘要首次核验生效、原观测失效、已保存的健康或模型变化会更新对应 Agent。Doctor 的不可用结果成功写入后同样需要通知。指定模型获取失败或写入失败且无任何数据发布时，调用方收到错误，其他消费者保持当前内容。部分成功时只展示已发布的事实。验收与测量边界见[按需诊断技术方案](../../../开发计划/acp接入/Agent按需诊断与命令目录刷新技术方案.md#catalog-first-use)。

- 手动和自动需求合并后，只要仍有手动请求在等待，合并任务按手动优先级执行。手动请求撤销或被真实会话的命令结果取代后，剩余自动任务恢复原排队顺序与缓存策略。页面先撤销、后台稍后才收到的同一请求，也要返回已取消。

## 管理页和工作区切换

Agent 注册表属于整个应用会话。切换工作区只重置任务、工作流等工作区数据。工作台和会话页共用首次加载的注册表，进入 Agent 管理和保持空闲都不启动额外的整表轮询。首次读取失败时可以点刷新重新读取。

手动刷新期间仍可接收诊断、模型和配置更新。如果注册表在请求发出后已有更新，保留新状态并结束刷新，避免用旧结果覆盖。未发生更新时采用本次完整结果。

## 工作流选用与诊断等待

- 当工作流实际选中的 Agent 已无法解析时，桌面撤销匹配代次的健康、模型及命令观测，显示不可用。只读查询不发起诊断。已确认的启动失败无需占用 Doctor 名额，等待队列已满时也要处理。写盘失败时撤销本进程的执行资格，报告观测写入错误。
- 切换配置后到达的旧失败不会清除新配置的观测。同一代次内按启动解析的先后核对。卸载前开始的检查即使晚到也不能推翻后来发现的卸载，重新安装后新检查确认的健康也不会被更早的失败清掉。
- 同代解析到不同程序时，早于最近健康确认的结果失效。同一程序仍可复用当前连接。直接追问和忙时入队都将这一次实际解析的结果交给桌面诊断。程序已变更时，旧请求不能改用新代次继续执行。
- 动态选中的 Worker 和冻结子工作流实际派发时，ACP 启动与桌面诊断共用本次程序解析。首次健康确认前发生卸载也会撤销旧代次。即使旧请求稍后才返回成功，也不得启动进程或重新发布健康。
- 项目命令的诊断、Skills 查找和变更事件使用所选目录的绝对路径，保留网络共享路径的根和目录原始写法。目录比较与持久化使用规范化键，同一项目下的等价路径共享一个目录。
- 自动补查命令在入队和获得执行名额前都要核对五分钟冷却。合并的手动请求仍在时可立即执行。手动请求取消或被真实会话命令取代时，在启动 Provider 之前按剩余目标分别核对，未过冷却期的自动请求返回跳过。重复跳过不延长冷却，不中止已经开始执行的检查。
- 获取模型配置时，尚无健康观测、目标模型配置缺失或结果无法提供该模型的配置，统一返回 `acp.model-config-unavailable`。其他启动、传输和存储错误仍按原有分类反馈。
