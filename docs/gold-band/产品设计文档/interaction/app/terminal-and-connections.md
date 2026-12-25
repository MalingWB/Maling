# 连接与终端（Connections & Terminal）

## 终端控制与认证交接（2026-12-22，优先于旧约定）

- 一个 sessionId 只允许一个窗口挂载终端、输入和改变 PTY 尺寸。其他窗口可聚焦控制窗口；原视图卸载或窗口销毁后释放控制权，不结束进程。快捷键复用当前对话的终端选择。
- 连接中或等待认证时暂停弹出和主动收回。系统关闭不阻止退出；再次打开时从后端恢复当前轮的提示顺序、说明及回显属性，答案不跨窗口传递。数量错误不消耗本轮应答通道。

## 右侧本地终端工作区归属（2026-12-16，优先于下文旧的全局会话约定）

- 本地终端按项目和工作位置隔离。同一项目的普通对话共享主仓库终端，独立 Worktree 使用规范化路径区分。创建时绑定归属，手动 `cd` 不改变归属。
- 新建终端使用当前 Worktree 或侧栏中项目 ID 精确匹配的目录，不回退启动仓库。运行位置加载中暂不创建；已释放、未解析、无项目时显式选目录；目录校验失败后再次新建时要求选目录。
- 切换只切换视图，保留 PTY 与有界历史，返回恢复选中的本地标签。空工作区不自动启动进程。工作区名称与新建按钮可查看目录。
- 全局终端可找回和关闭所有未独立开窗的本地会话。移除工作区保留 PTY；普通工作区可从跨工作区关闭菜单核对工作区、完整目录与会话标识，二次确认后才终止进程。工作区已移除时显示不可用，配额已满时仍可操作。
- SSH 零问题轮次由协议层直接答复，不要求窗口在线。连接创建、编辑和读取统一返回凭据存在标记与跳板机摘要；同窗口更新引用名称，同源窗口只广播变更通知，各自读取最新列表，不广播凭据。
- SSH 认证问题和草稿按会话隔离，切换项目不清空。终端、快速对话、运行对话和连接管理共享连接候选；保存后立即可附加，不自动建立连接。ACP 加载、失败或中断时仍展示运行级连接，沿用上层只读限制。
- 连接管理、终端快捷连接、会话输入区共用连接表单。端口必须为 1–65535 的整数，提交中禁用字段和重复保存；窗口高度不足时只滚动表单字段。会话输入区打开连接子菜单时才读取候选，保存后按连接 ID 更新共享摘要。终端标签与截断的工作位置使用共享 Tooltip 显示完整文字。

## 2026-12-16 · 跨平台剪贴板（替代下方历史实现）

- Windows Ctrl+V / Ctrl+Shift+V 同时取消浏览器默认事件和 xterm 按键转换，每次操作只调用一次 `term.paste`。有选区时 Ctrl+C 复制，无选区时保留中断。macOS ⌘C/⌘V 交给原生事件。
- 快捷键与右键共用活动终端绑定。桌面端只允许主应用和已注册的独立窗口按需经 arboard 读写文本，网页预览使用浏览器 API。挂载与打开菜单时不读取剪贴板，失败后可重试，错误不写入终端。切换或卸载时丢弃未完成的读取。

## 定位与范围

Gold Band 是 EXE 桌面产品，主路径保持任务编排 / 会话心智，不使用 command bar / slash command / 终端输入心智。在此基础上，本能力为**受管的「连接 / 终端」模块**：用户维护**用户级全局**的服务器连接配置（仅限**测试环境**），从应用内打开**本地工作目录终端**或**远程 SSH 终端**（可直连目标机，也可**经跳板网关转发**），用于登录测试服务器、查看日志与执行排障命令。

- 该模块是一个**独立、隔离**的受管能力，与源码管理、Agent / 上下文、任务编排互不覆盖；不把任意 shell 能力暴露给既有任务编排主路径。
- 它不是通用终端模拟器：不追求任意终端仿真、脚本化 / 自动化、多协议（Telnet / RDP / 串口等），只覆盖 SSH 远程接入与本地 shell 排障两种用途。
- 仅限测试环境服务器连接，**禁止生产直连**（范围约定，非技术阻断；见「环境与范围约束」）。
- 开发计划：`docs/gold-band/开发计划/终端与跳板/终端与跳板机开发计划.md`（含 WindTerm 网关 spike、分阶段实现与验收）。

### M1 范围

1. 连接配置 CRUD：用户级全局，稳定 ID、名称、host、port、username、认证方式、可选跳板引用、环境标签。
2. 本地终端：完整交互 shell，默认落在当前 workspace 根目录，可自由 `cd`；支持另开任意目录的本地会话。
3. 远程终端：目标机直连 + 经跳板网关转发（网关与目标机可分别使用不同凭据）。
4. 多会话标签页并发（上限 4–8 个）；会话**瞬态**，关标签即终止进程 / 断开连接。
5. 最近连接历史：纯元数据（连接 / 主机 / 账号 / 时间 / 环境），用于快速重连展示。
6. 认证：SSH 密钥 + 口令；口令 / 密钥口令可选择性存入系统钥匙串自动喂入；OTP / 键盘交互动态口令连接时由用户实时输入，不落盘。

### M1 暂不做

- Agent（ACP）远程执行 / 自动上服务器排障。
- SFTP / 文件浏览 / 下载。
- 受管 log-tail 面板、输出过滤 / 高亮等便利层。
- 连接配置团队共享 / 导入导出。
- 生产环境连接（能力范围外）。
- 会话持久化 / 断线自动恢复 shell 状态。
- 主机指纹人工确认 UI。
- 除「复用主机指纹不匹配」结构化错误外的增强信任管理（证书固定、CA 校验等）。
- 工作区 / 会话会话间复用同一终端等深层整合。

---

## 信息架构与入口

### 页面定位

「连接与终端」是一个**不绑定任何 workspace** 的用户级全局页面，与会话模式下的 Agent 管理、上下文管理、运行模式管理、定时任务同级。打开、管理与使用该模块**不要求先打开项目 / workspace**：

- 远程连接的管理与打开始终可用（无 workspace 时同样可用）。
- 本地终端在存在 workspace 时默认落在当前 workspace 根目录；无 workspace 时新建本地会话要求用户先选择目录。

### 一级入口

- 会话侧栏「更多 → 连接」打开全局连接管理，不需要先选工作空间。
- 认证恢复使用后端当前轮次的完整提示、顺序和回显标志；切回已连接会话时清除过期输入框。旧轮次的提交完成不得清除下一轮提示，旧工作根的关闭失败不得覆盖当前面板。
- 服务器配置和最近连接仍为用户级。工作空间终端只挂载本工作根的本地和 SSH 会话；手动连接使用打开时的工作根，Agent 使用 Run 所属项目及其 Worktree。切换工作根保留连接，分别恢复选中标签，不跨工作根抢焦点、弹口令或显示失败。全局终端保留跨空间资源回收能力，活动配额仍全局共享。
- 深度链接：`/chat/connections`（与 `personal-analytics`、`scheduled-tasks` 同一路径层级）。会话模式内从其它页面 push/replace 到该页遵循既有 `pushRoute` / `replaceRoute` 机制。
- 该页面不提供页内返回 / 面包屑；与同级页面之间通过侧栏导航切换。

### 导航与前端落点（实现指引）

- `ConversationPage` 增加 `| { kind: 'connections-terminal' }`（`web/src/types.ts`）。
- `renderConversationContent()` 增加对应分支渲染 `ConnectionsTerminalPage`（`web/src/App.tsx`）。
- `routeFromPath` / `pathFromRoute` 增加 `/chat/connections` ↔ `connections-terminal` 映射（`web/src/routes.ts`）。
- `ConversationSidebar` 固定导航区新增 SidebarButton（图标 + label），点击 `onSelect({ kind: 'connections-terminal' })`；导航高亮 key 开关增加该 kind（`web/src/components/conversation/ConversationSidebar.tsx`）。
- i18n：导航与页面文案新增命名空间 key，zh-CN 与 en 同步维护（既有侧栏 key 位于 `conversation.sidebar.*`）。

---

## 页面构成

### 连接列表

- 展示摘要列：名称、host、username、环境标签、最近连接时间；经跳板的连接需展示跳板标识（避免与直连混淆）。
- 空态：无连接时给出「新建连接」引导与「打开本地终端」入口，不展示解释性长文案。
- 行操作：打开远程终端、编辑、删除（删除需二次确认，并提示将同时删除对应已保存凭据）。
- 打开远程终端时若该连接经跳板，展示完整连接链路（本机 → 跳板 → 目标），并展示目标机环境标签。

### 新建 / 编辑连接

表单字段：

- 名称（展示用，重名校验提示；不参与身份）
- host、port（默认 22）
- username
- 认证方式：口令 / SSH 密钥；口令或密钥口令可勾选「保存到系统钥匙串」，未勾选则连接时要求输入一次（本次会话内记忆，不落盘）
- 密钥路径（认证方式为密钥时）
- 跳板（可选）：引用一个已存在的连接作为跳板网关
- 环境标签：test / stage / prod（**必填**；UI 对 stage/prod 做红标警示文案，prod 明确展示「不在支持范围」提示但不阻断演示性录入）

### 会话区

- 多标签页，每个标签承载一个终端（本地或远程）。
- 标签标题：本地会话显示目录名 / 会话序号；远程会话显示「连接名（host:port）」。
- 会话状态行（连接中 / 已连接 / 认证等待 / 已断开）与断开原因放在标签页头部紧凑区域，不占用终端文本流。
- 新建会话入口：本地终端（当前 workspace 根目录 / 选择目录）、从连接列表打开远程会话、最近连接快速重连。
- 会话上限 4–8：达到上限时禁用新建并提示；关闭标签释放 pty / SSH 连接，进程组与端口句柄必须随之清理。

### 最近连接

- 只保存元数据历史：连接 / 主机 / 账号 / 环境 / 最近连接时间，按时间倒序，供「快速重连」与列表排序。
- **写入时机（2026-11-30 PR-46 评审⑮）**：远程会话**成功建立**后立即记录（两个入口都接：连接页手动打开 `open_remote_terminal` 与 Agent 工具 `open_connection`，均在 open 成功后 best-effort 写入，失败不影响已建立的会话）；按 `connection_ref`（无则 host+username+env）去重置顶。
- **重连交互**：reconnectable 条目渲染为按钮，点击即对该连接开新会话；连接已删除的条目保持纯文本不可点击。
- 连接被删除后，其历史条目不再提供一键重连，展示时移除或标记为不可达；不反写、不自动删除历史，避免旁路写依赖。

---

## 数据模型

### ServerConnection（用户级实体）

- **稳定 ID**：后端生成（沿用仓库分布式 ID 约定，如 `conn-<uuid4-without-hyphens>`），连接名称只用于展示与重名校验，不参与身份生成。
- 字段：`id`、`name`、`host`、`port`、`username`、`authMethod: 'password' | 'publickey'`、`keyPath?`、`credentialRef?`（凭据引用，见下）、`jumpRef?`（跳板连接 ID，禁止自引用 / 环引用）、`env: 'test' | 'stage' | 'prod'`、`createdAt`、`updatedAt`。
- 持久化：用户级目录 `.gold-band/` 下独立 JSON 文件（与既有用户级配置同级），沿用原子写 + 文件锁 + schema 版本化迁移；**列表接口只返回摘要**，详情按需读取。
- 引用完整性：`jumpRef` 指向的连接被删除时，引用方进入「跳板缺失」状态并持久化剔除或显式提示修复，不允许静默保持指向已删除实体。

### 凭据（OS 钥匙串，非配置文件实体）

- 口令 / 密钥口令存入系统钥匙串（Windows Credential Manager / macOS Keychain），服务名统一为 `gold-band-ssh`，账号为对应连接稳定 ID。
- 配置 JSON **永不写入凭据明文**；`credentialRef` 只表达「该连接有已保存凭据」。
- 删除连接时同步删除其钥匙串凭据。
- 认证所需私钥文件路径可写入配置（路径非秘密）；私钥 passphrase 走钥匙串，不写入配置。

### 最近连接历史（元数据实体）

- 字段：`connectionRef?`、`host`、`username`、`env`、`lastConnectedAt`；连接已删除时保留条目但不可重连。
- 持久化：独立小 JSON 文件，有界（如保留最近 50 条），仅追加 / 最近更新语义，不进入任何关键路径。

### 会话（运行时瞬态，不持久化）

- 会话只存在于运行期内存：`{ sessionId, kind: 'local' | 'remote', refs, pty/连接句柄, status }`；应用退出 / 标签关闭即销毁。
- 不维护会话恢复、快照或断线重连状态机。

---

## 安全与凭据

- 凭据默认不进配置文件；是否保存由用户显式选择，保存目标只能是系统钥匙串。
- host-key 校验策略（按已确认设计决策）：**首次连接静默接受并按主机记录指纹；复用同一主机再次连接时指纹不匹配 → 返回结构化错误 `terminal.host-key-mismatch`，前端展示错误与「忽略并继续 / 更新记录」操作**。不提供首连指纹确认 UI。
- OTP / 键盘交互动态口令：连接流程中需要时，后端发出「等待用户输入」事件，前端在会话状态区提示输入一次；输入仅存活于本次认证内存，不落盘、不进历史。
- 环境与范围约束：
  - 连接创建 / 编辑必填环境标签；列表与会话头对非 test 环境红标展示。
  - 生产连接**不在能力范围内**。产品按范围约定对待，不实现「黑名单 / 拦截器」式的技术阻断；测试环境的判定与治理属于运维侧账号与网络边界职责，客户端只做清晰、醒目的环境标识与文案约束，避免给用户「客户端能管住生产」的错误安全感。

---

## 会话生命周期与状态

- 状态：`connecting → authenticated → shell-ready / error`；`waiting-otp` 为认证中间态；断开为终态 `closed`。
- 终止：关标签、页面离开（该页会话随页面销毁）、应用退出任一途径都必须同步终止本地 pty 进程组 / 远程 SSH 连接与占用的转发通道。
- 异常：连接失败 / 中途断开用结构化错误展示原因（见错误码），断开后标签保留最近一屏输出但不可继续输入，用户可「重连」开新会话（不恢复原 shell 状态）。
- 本地会话与 workspace 的关系：本地会话默认 cwd = 当前 workspace 根目录；workspace 删除或不可达时已开本地会话继续运行至标签关闭，新开本地会话则要求重新选择目录。

---

## 认证形态（用户可见）

| 认证方式 | 凭据来源 | 自动喂入条件 |
| --- | --- | --- |
| SSH 密钥 | 私钥文件 + passphrase | passphrase 已存钥匙串时自动喂入；否则连接时输入一次 |
| 口令 | 口令 | 已存钥匙串时自动喂入；否则连接时输入一次 |
| OTP / 键盘交互 | 动态口令 | 一律连接时实时输入，不保存 |

---

## 技术方案摘要

- 后端内嵌 SSH 客户端（候选 `russh`）：口令 / 密钥 / 键盘交互 / host-key 校验 / `direct-tcpip` 嵌套跳板；不依赖系统 `ssh.exe`。
- 本地终端 host PTY：候选 `portable-pty`（Windows ConPTY / Unix forkpty），以受管子进程方式创建；Windows 下不得弹出独立控制台窗口（沿用 `src/process.rs` 隐藏控制台约束，交互终端是本模块受管子进程的显式形态，与既有非交互 `background_command` 分界清晰）。
- 前端渲染：`xterm.js` + fit 插件，终端容器组件化封装；不手写终端渲染 / 输入基础控件。
- 传输通道：会话字节流采用**二进制安全的分块推送 + 前端有序消费**抽象（xterm 层只消费合并后的字符串）。载体（阶段 B 已定）走既有 `app.emit` 事件（`gold-band://terminal-output` / `terminal-exited`），payload 为 `#[serde(tag="event")]` 的 `TerminalEvent`，输出 base64 分块、输入 base64 解码上行；背压来自 pty reader 阻塞（有界缓冲，不无界积压），不允许 `Vec<u8>` 走 JSON 数字数组之类的高开销路径。高流量用例基准（单会话 `tail -f` 大流量日志、4–8 会话并发）留待阶段 F 验收，届时如 event-emit 不达标再评估切换到 `tauri::ipc::Channel`。
- 跳板段采用**传输适配器抽象**：会话描述为「目标连接 + 可选跳板连接」，跳板段接口统一为 open → authenticated channel → 转发到目标；实现分支（标准 SSH 网关 direct-tcpip 嵌套 / 公司 CLI 适配器）由 WindTerm 网关 spike（见开发计划阶段 0）结论决定。
- 依赖版本与选型细节以 spike / 技术核验结论为准，遵循「先验证、再引入」。

---

## 错误与本地化

- 后端只返回结构化错误 `{ code, params }`（沿用 `CommandErrorVm` / `RuntimeErrorInfo` 契约），不返回任何对客文案。
- 前端 `displayAppError` 按 code 本地化展示，zh-CN / en 同步。
- 主要错误码见开发计划第 7 节草案：连接读写、凭据失效、认证失败、host-key 不匹配、连接超时 / 中断 / 网关不可达、跳板转发失败、OTP 等待、本地 shell 启动失败、会话数超限。
- 「等待用户输入 OTP」是连接中事件而非错误，需单独通道表达，不落入错误码文案。

---

## 性能与资源边界

- 连接配置为用户级低频实体（预计数十内）：列表只返回摘要，详情按需读取；不参与会话 / run / 任务关键路径。
- 终端字节流：分块 + 有界缓冲 + 背压；慢消费者丢帧保护采用「丢弃渲染帧、保留最新状态」，禁止无界积压；前端按动画帧 / 时间窗合并写 xterm，避免逐块重排。
- 会话并发上限 4–8，每个会话独立进程 / 连接；标签关闭即终止并释放句柄。
- 高流量日志分块窗口与合并策略需在实现阶段定义基线并用生产构建 / 时间线验证；此条遵循 `docs/gold-band/rules/frontend-performance.md`。

---

## 与其它模块的边界

- 源码管理：不把任意终端 / shell 命令能力暴露给源码管理入口；本模块独立提供受管连接与终端，两者不互操作。
- Agent / 上下文 / 运行模式 / 定时任务：不消费、不修改这些模块的数据；连接与终端数据不外泄给 ACP / 任务运行时。
- 个人数据分析：最近连接历史是本地元数据，不作为个人数据分析的数据源（MVP）。
- Workbench（旧 UI）：本模块属于会话模式页面；不向 Workbench 主模块导航暴露连接管理入口。

## 产品决策收敛（2026-09-03 确认，落地中）

> 本节记录后续对交互的再架构确认；与上文若有出入以下文为准。

- 终端会话为**全局共享**模型：任意入口（workspace dock 终端标签 / 独立连接页）显示同一会话集合，共用全局 4–8 上限，关任意处即释放 pty/SSH 与额度（对应原「多会话标签 + 会话上限」小节）。
- 本地终端落点（三级回退）：当前 active conversation workspace 根 → 全局 repo 根 → 目录选择（不再仅依赖全局 repo 根，解决「与项目不挂钩」）。**不可用工作位置不回退（2026-11-30 PR-46 评审⑥）**：工作位置为 `unavailable`（worktree 已释放或路径未解析）时不再回退全局 repo 根自动开 shell——应用内 shell 不静默作用于主仓库文件，改走目录选择由用户显式指定；用户取消则不开会话。正常 worktree 对话仍在自己目录打开。
- ~~终端头部常驻显示**完整工作路径**（monospace、可复制）~~ **已删除（2026-12-15）**：该信息条与上方会话标签、终端 shell prompt 内的路径三重重复，不再渲染；会话标签仍为 basename，完整路径以终端 prompt 自身为准。
- 终端主承载从「独立页」迁入 conversation workspace 视图的 **`RightWorkspaceDock` 新增 `terminal` 资源标签**：右侧图标栏终端图标 + 全局快捷键 Cmd/Ctrl+T 打开（2026-12-14 起顶栏「终端」按钮已删除，见 [应用壳](shell.md) 变更记录）；与 agent-transcript 等面板同级分栏（解决「层级深 / 项目↔终端切换不便」）。
- 独立「连接」页定位：连接管理为主，保留共享终端面板（与 dock 同一会话），全局活动终端概览为可选细化。
- 交互规则：主路径不在独立页 / 连接管理里堆终端心智；打开终端是项目视图内的一步操作。

## 动态口令 / 错误提示 / 独立窗口收敛（2026-09-03 确认）

- 动态 / 一次性口令（含跳板机策略轮换的密码）：新建连接时口令可留空不保存，连接时由 SSH 层键盘交互实时弹窗询问，不落盘（`AuthPrompt`/`provide_terminal_auth`，已修复前置校验误挡该路径的 bug）。
- 跳板机内部（SSH 认证已成功后）菜单/脚本再次要求密码：视为普通终端文本 I/O，直接在终端窗口输入，不做识别/接管引擎；表单内提供辅助说明引导这一习惯。
- 连接管理保存/删除失败的错误提示必须在触发它的弹窗内部展示、常驻直到用户手动关闭，不允许被弹窗遮挡或自动清除；错误文案统一走结构化错误码 `errors.<code>` 渲染，后端只返回 code + params。
- 拖出独立窗口（终端会话 / 连接管理页）：范围限定这两处，不泛化到其他 dock 面板；通过菜单动作（非真实拖拽手势）触发 Tauri 独立 `WebviewWindow`；终端拖出后主窗口对应标签消失，独立窗口关闭只收回会话，不结束进程或释放配额；连接管理页拖出是"搬走"（主窗口视图清空，避免双写竞态），关闭后自动归位。

## 独立窗口实现细节（2026-09-03）

- 新增后端命令：`open_detached_window(kind, session_id?)` / `close_detached_window(label)` / `list_detached_windows()`（`src-tauri/src/detached_window/terminal.rs`）。窗口标签形态 `detached-<kind>[-<sessionId>]`，`WebviewWindowBuilder` 运行时创建，加载 `index.html?window=<kind>[&session=<id>]`。`DetachedWindowRegistry` 跟踪已开窗口；`spawn_cleanup` 关闭所有 detached 窗口；`emit_to("main", gold-band://detached-window-closed)` 通知主窗口重新吸附。
- capability：新增 `src-tauri/capabilities/detached.json`，`"windows": ["detached-*"]`（glob 匹配），含 `core:default` + 窗口创建/关闭权限。主窗口的 `default.json` 仍限 `["main"]`，互不影响。
- 前端隔离入口：`web/src/main.tsx` 依据 `window.location.search`（`parse_detached_route`）分流：detached 则渲染 `<DetachedApp>`（Terminal 或 Connections 的独立 UI，不含完整 Shell/`WindowCloseCoordinator`）。会话/事件均复用全局后端状态与 `app.emit` 广播，无需额外同步。
- 当前交互：右侧「终端&远程连接」通过工作区面板窗口协议整体弹出，不再使用上述单会话入口。保留可见会话、新建及切换操作，传递工作位置和选中会话 ID，不迁移 PTY。会话列表尚未加载、创建中、连接编辑中或等待认证时暂停弹出。收回后继续记住用户最新选择，标题悬停或聚焦可查看工作路径。独立窗口只显示一行功能标题；收回或关闭窗口均不终止会话。本地用命令行图标，远程用插头图标，溢出菜单保持一致。连接管理页仍使用原独立窗口。

## 跨窗口会话历史持久化（2026-09-03）

- 问题：独立（pop-out）窗口在「收回到主窗口」时，会话历史丢失，如同新建。根因：`terminalHistory` 是各 webview 进程内的 JS 模块；主窗口仅在会话可见时由 `TerminalView` 追加，detached 窗口关闭（其进程销毁）时丢失 detach 期间产生的输出。跨窗口的历史无法靠单进程 JS 状态承载。
- 修复：把历史缓冲上移到**后端**（单一事实源，所有窗口共享）。`terminal_session_state_for` 构建 `TerminalHistoryStore`（`Arc<Mutex<HashMap<sessionId, Vec<u8>>>`，有界 512KB），事件 sink 对每个 `Output` 分块 decode 后追加；会话 exit/failed 时清理该 session 的缓冲。新增命令 `get_terminal_history(session_id)` 返回 base64。前端 `TerminalView` 挂载时异步拉取历史回放（移除模块级 `terminalHistory`）。
- 回归：Rust `commands::tests::terminal_history_*`（累积/回环/有界）；前端 `terminal_view_lifecycle`「挂载时回放后端历史」、`detached-route.test.ts`。

## 渠道能力门控 + 连接→对话设计（2026-09-03）

### 渠道能力：远程连接仅内网
- 终端（本地）所有渠道可用；远程连接 + 经跳板仅内网（wb 渠道 true，default/外网 false）。
- 落地：渠道级布尔 `remoteConnectionsEnabled`（`configs/channels/*.json` → `build.rs` 发 `GOLD_BAND_REMOTE_CONNECTIONS_ENABLED` → `channel.rs` → `AppInfoVm.remoteConnectionsEnabled` → `FeatureAvailabilityProvider`/`useFeatureAvailability`）。
- 门控面：后端 7 个远程命令 `ensure_remote_connections_enabled()` 守卫（`connection.channel-not-supported`）；前端 `TerminalPanel` 远程下拉+连接加载、侧栏「连接」入口、`ConnectionsTerminalPage`（外网显示 disableNotice）。

### 连接→对话（附连接给 agent，agent 自己连接操控）——设计定稿

仅在渠道允许附加连接时显示「+ → 附连接」。仅支持移除的已有会话保留已绑定连接标签和移除操作，不读取候选列表。首发同时引用角色或技能时，连接审计区段仍可查看，按 ↑ 调回的正文不包含该区段。

当前交互（2026-12-14）取代下文阶段记录中的顶部引用行和独立附连接按钮：统一从输入框「+ → 附连接」查看、附加或取消。打开该子菜单才读取候选。首轮前只修改草稿选择，已创建会话按连接 ID 绑定或解绑，显示的勾选状态以 run 快照为准。没有独立顶部栏。

「新建连接」只保存到连接列表；成功后回到候选，新项不自动选中。保存回执显示在输入框引用区，关闭菜单后仍可见；仅手动选中的连接显示为可移除的具名标签，移除标签不删除连接配置。管理页和对话内表单共享同一个保存动作，短窗口仅滚动字段区，保存与取消始终留在弹窗内。
- **核心**：只给 agent 一个**非密钥连接 spec**（标识 + 目标），由**应用暴露的工具（MCP）**驱动 agent 连接操控；密钥永不出应用，agent 不重造 SSH。
- **工具承载**：作为附加 MCP server 注入该 run（复用 `WorkerInvocation.mcp_servers` 槽）：`list_connections`/`open_connection`/`send_input`/`read_output`。
- **会话级默认上下文**：连接绑定为该对话的持久上下文，每轮经 `WorkerInvocation.extra_hidden_sections` 注入隐藏上下文；会话顶部显示常驻「连接参考」卡（Popover 悬浮看完整 spec），可移除（移除=从上下文剔除）。
- **新/已有对话**：新=创建时绑定；已有=立即绑定为该对话默认。
- **agent 打开的会话与应用共享**（同一 `TerminalSessionManager`，用户可审阅/接管）。
- **OTP/动态口令**：agent 驱动需口令时，应用向主窗口弹 `AuthPrompt`，agent 的 open 挂起+超时；超时未响应 → 结构化 `terminal.auth-required`。
- **已落地地基（2026-09-03 连接→对话 阶段 1–2）**：`ConnectionSpec`（非密钥子集 `{id,name,host,port,username,authMethod,env,jumpRef}`，绝不含 `key_path`/秘密）+ `describe()` 渲染；回归 `connection_spec_is_non_secret_and_describes_conn_target`。`ConversationPromptInput.context_connections` 与 `RunState.connection_specs`（`#[serde(default, skip_serializing_if=Vec::is_empty)]`）字段已就位，run 级持久绑定地基已加。
- **已推进（2026-09-09 连接→对话 阶段 3）**：注入点已接通——`build_worker_invocation` 读 `RunState.connection_specs` 经 `provider::connection_hidden_sections` 写入 `WorkerInvocation.extra_hidden_sections`（空 spec → 空节，无行为回归）；`prepare_acp_prompt_for_attempt` 在 `.clear()` 后从 `run.connection_specs` 重注入，跟随连保持连接上下文。回归：`node_executor::tests`（`worker_invocation_injects_bound_connection_sections` / `worker_invocation_emits_no_connection_sections_when_none_bound`）、`orchestrator` 跟随连重注入断言。注：`context_connections → run.connection_specs` 的绑定写入随 composer / MCP 工具（阶段 6/7）落地，当前注入从 run 读取、暂无写方，属占位分支。

#### 阶段4：连接 MCP 工具 server（设计定稿，2026-09-09）

- 应用内的 streamable-HTTP MCP server 复用 `WorkerInvocation.mcp_servers` 槽位向 ACP 注入 `gold-band-connections`。工具回调在桌面进程内访问 `ServerConnectionStore`、`TerminalSessionManager`、`SshSessionManager` 和 OTP 事件总线。
- **协议**：MCP JSON-RPC 2.0（`initialize` → `notifications/initialized` → `tools/list` → `tools/call`），复用 `mcp/mod.rs` 既有请求/响应结构（`build_initialize_request`/`build_tools_list_request`/`parse_tools_list_response` 等）与 `McpTransportConfig::Http` 传输面。客户端为 ACP 适配器（claude-code），须对齐其 streamable-HTTP 握手（`MCP-Protocol-Version` 头、`mcp-session-id`）。
- **工具 schema（4）**：
  - `list_connections` → 返回非密钥 `ConnectionSpec[]`（复用 `describe()`）。
  - `open_connection`：按 project/task/run、connectionId 和绑定快照校验，复用 Connected、Connecting、AwaitingAuth 的原会话。未命中才解析凭据，原子复查并登记新会话。手动终端、其他 Run、已结束会话不复用。
  - `send_input`：入参 `{ sessionId, input }`。校验会话归属、绑定和当前目标配置后才写入；目标配置与绑定快照不符时，打开和发送均返回 `connection.config-changed`。读取输出只校验归属及绑定，不在轮询时重复加载连接配置。
  - `read_output`：入参 `{ sessionId, fromOffset? }` → 返回自 `fromOffset` 起的有界输出块（复用 `TerminalHistoryStore` 视角，不无界）；未实现缓冲时返回最近 `Output` 分块。
- **断开权**：不注册或分派 `close_connection`。Agent 暂时不用或完成一轮排查时保留连接，不发送退出命令。用户在终端主动断开、远端断开或应用退出后才能重新建连；不延长服务端口令有效期，不保存或重放 OTP。Run 工具授权无固定 TTL，原有撤权边界不变。
- **握手/生命周期**：工具打开的会话进入全局 `SshSessionManager`/`TerminalSessionManager`，与用户 UI 共享同一会话上限（4–8）与事件 sink；应用侧「会话参考」卡实时反映。关标签/会话结束释放。
- **OTP/动态口令**：`open_connection` 驱动需口令时应用向主窗口弹 `AuthPrompt` 事件；`open_connection` 挂起 + 超时（`AUTH_PROMPT_TIMEOUT`，常量 120s）；超时未响应 → 结构化 `terminal.auth-required`。用户输入经 `provide_auth(session_id, answer)` 一次性回传，不落盘。**已落地（2026-09-09）**：`ssh_sessions.rs::keyboard_interactive` 的 `rx.await` 包上 `tokio::time::timeout(manager.auth_prompt_timeout, rx)`，超时返回新增的 `SshSessionCommandError::AuthRequired`（code `terminal.auth-required`），经既有 `fail_session` 路径清理会话（释放 slot + 移除 entry + 发 `Failed`/`Exited`）。超时值默认 `AUTH_PROMPT_TIMEOUT`（120s），`SshSessionManager::with_auth_prompt_timeout` 供测试注入短超时。回归 `ssh_sessions::tests::keyboard_interactive_prompt_times_out_as_auth_required`（内置 russh 服务器只提供 keyboard-interactive 且从不接受 → 客户端发出 `AuthPrompt` → 短超时触发 → 断言 `terminal.auth-required` 且会话已清理）。**失败码透出给 agent（已落地，2026-09-09）**：会话失败后 entry 被移除、history 被清空，agent 只见 `eof` 无法分辨失败原因。修复：`SshSessionManager` 新增有界 `recent_failures`（`VecDeque`，容量 64）保留已终止会话的失败码，`fail_session` 记录；`TerminalSessionManager::recent_failure_code`（含 `pub(crate) record_terminal_failure` 供测试注入）透出；`ConnectionOutputChunk` 新增可选 `errorCode` 字段（`skip_serializing_if=None`），`read_output` 在会话已终止时带上该码。回归 `connection_mcp::tests`（失败会话带 `terminal.auth-required` / 活跃会话无 `errorCode`）。**工具语义保持非阻塞**：`open_connection` 仍立即返回会话视图（`Connecting`/`AwaitingAuth`），由 agent 轮询 `read_output` 取终态与失败码——不引入长时阻塞的 tool call。
- **错误码**：复用 `connection.*`/`terminal.*` 语义（`terminal.session-limit`、`terminal.otp-required`、`terminal.ssh-auth-failed`、`terminal.host-key-mismatch`、`terminal.jump-not-supported`），MCP `tools/call` 返回 JSON-RPC error 且 `code` 映射到确定性错误码，不在后端拼对客文案。
- **注入点**：`build_worker_invocation`（`src/app/node_executor.rs`）与 `build_dynamic_worker_invocation`（`src/app/orchestrator.rs`）在 `mcp_servers` 计算处，按 `run.connection_specs` 非空追加该 server 配置；`prepare_acp_prompt_for_attempt` 跟随连同样注入。
- **验证边界（如实记录）**：工具 handler 与 JSON-RPC 循环可在进程内用既有 MCP 请求/响应结构写接口测试（无需 claude-code）；但 **streamable-HTTP 端到端与 claude-code 握手**依赖真实 ACP 适配器运行，留待阶段 F 客户端实操验收。实现前须在真实 agent 环境做一次 `tools/list`/`tools/call` 握手 spike，确认 claude-code 对 localhost `http` MCP 的初始化/会话/超时行为，再固化协议细节。
- **已落地骨架（2026-09-09）**：`src/app/connection_mcp.rs`——`ConnectionMcpRuntime`（5 操作 trait，`Send`）、`connection_tools_schema()`（5 工具 schema）、`handle_tools_call()`（`tools/call` 分发 + 结构化错误码）、`handle_jsonrpc()`（initialize/notifications/tools/list/tools/call 的 JSON-RPC 入口）、`connection_mcp_server_config(url)`（注入 `mcp_servers` 的 `{type:http,name,url}` 配置）、`AppConnectionMcpRuntime`（真实 runtime：`App.resolve_ssh_request` → `TerminalSessionManager.open_remote/write/close`，`read_output` 读后端历史，只允许打开 `run.connection_specs` 绑定的连接——会话级作用域，密钥由 `App` 经凭据解析、不出应用）。回归 `app::connection_mcp::tests`（14 项：协议 + runtime）。
- **已落地 HTTP 传输端点（2026-09-09）**：`src/app/connection_mcp_http.rs`——`parse_http_request`（最小 HTTP/1.1 请求解析：请求行 + headers + Content-Length body）、`respond()`（纯函数：路由 `/mcp` POST→JSON-RPC / DELETE→200 / 其他→404/405，`initialize` 成功下发 `mcp-session-id`，notification 202 Accepted 无 body）、`serve()`（`TcpListener` accept 循环，每连接独立线程）。回归 `app::connection_mcp_http::tests`（16 项，含**真实 loopback TCP + `reqwest::blocking`** 端到端集成测试）。
- **端点作用域**。桌面进程提供一个 HTTP 端点，端口由操作系统在启动时分配。URL 以 `projectId`、`taskId`、`runId` 和 Token 确定访问权限。端点先校验授权，再由 `ConnectionMcpRuntimeFactory::build_for_run` 读取该 Run 当前的 `connection_specs`，使绑定变更在工具调用时生效。
- **`mcp_servers` 注入**。普通 Worker 与动态 Worker 都通过 `App::connection_mcp_server_for_run` 构造配置。端点启动后即可注入，Run 当前的连接列表可为空。工具读取最新绑定，因此后续添加连接时，已建立的 ACP 会话即可使用。
- **桌面 bootstrap 接线**。`spawn_connection_mcp_endpoint` 绑定 `127.0.0.1:0`，并共享 `TerminalSessionState` 与 `TerminalHistoryStore`。`DesktopState::install_connection_mcp_endpoint` 把返回的 `ConnectionMcpEndpoint` 存入 `DesktopContext`。监听器、全局 App 以及 `app_for_workspace` 构造的 App 共用这个端点及其授权表。端点启动失败时记录警告，其他功能继续启动。
- **未接**：OTP 的 `provide_auth` 回传与超时兜底（随阶段5 会话共享/OTP 落地）、claude-code 真实握手验收（阶段 F）。
- **集成注意（重要，需真实 agent 验收）**：注入的 server 是 `type: "http"`，会经既有 `prepare_acp_mcp_servers`（`provider/mod.rs`）按 agent 的 `mcpCapabilities.http` 过滤。若 ACP 适配器未声明 http MCP 能力，该 server 会被 **skip**（经 `acp/client.rs::record_skipped_mcp_servers` 记为诊断，不是静默丢弃）——连接工具在该 agent 上不可用。因此阶段 F 的 claude-code 握手验收必须确认其支持 `mcpCapabilities.http`；若不支持，需评估退回 stdio 传输（方案 B，成本更高）或改用其他暴露面。

#### 阶段5/7 部分：绑定写入地基 + 连接参考卡（2026-09-09）

- **背景**：阶段2 只加了 `RunState.connection_specs` 字段，`ConversationPromptInput.context_connections → run.connection_specs` 的**绑定写入从未实现**（全仓 `context_connections` 无任何读取点），因此前端卡片/标签无从取数。
- **后端绑定地基（已落地）**：`impl App` 新增 `bind_run_connection`（解析连接 → 取非密钥 `spec()` → 按稳定 id 幂等写入 `run.connection_specs` → `with_file_lock` 内读改写 + 原子写，避免并发丢失更新）、`unbind_run_connection`（幂等移除，返回是否移除过）、`run_connection_specs`（读回）。回归 `server_connections::tests`：幂等绑定+可逆解绑、未知连接 `connection.not-found`、**绑定 spec 绝不含 key path/secret**。
- **VM 投影（已落地）**：`ConversationRunVm` 新增 `connections: Vec<ConnectionSpec>`（camelCase，恰好匹配前端既有但此前未使用的 `ConnectionRefVm`），在 `conversation_run_vm` 及两个 fallback 快照中填充。
- **命令面（已落地）**：`bind_conversation_connection` / `unbind_conversation_connection`（`commands_conversation.rs`，经 `workspace_entry_for_project` 解析工作区；经 `ensure_remote_connections_enabled()` 门控，与其余远程命令一致），已在 `main.rs` 注册。
- **前端（已落地）**：`ConversationConnectionRefs`（会话顶部「连接参考」卡的 chip 行；每个 chip 自带 popover/removing 状态，避免打开 chip 或移除连接时重渲染会话正文或其他 chip；Popover 展示完整非密钥 spec；可移除）；接入 `ConversationRunHeader`（`run.connections` 非空时渲染第二行）、`ConversationRunPage`、`App.tsx`（移除后 `unbindConversationConnection` + 重新 `getConversationRun` + `applyConversationRunSnapshot(..., 'connection-unbind')`）；i18n zh/en 同步；browser preview mock 同步新增 bind/unbind + 一条绑定示例。
- **验证状态（如实记录）**：`tsc -p web/tsconfig.build.json` 0 error；`vite build` 成功；新增组件契约测试 `web/tests/conversation-connection-refs.test.tsx`（5 项：空绑定不渲染、chip 展示 name/host:port、Popover 展示完整 spec 且不含 key path、按稳定 id 移除、移除失败保留 chip 并显示错误）全绿。**浏览器实测受预览模式限制未能完成**：browser preview 下会话运行页始终停在 App 级 `BrandLoadingState`（`isConversationRunNavigationLoading || !conversationRun`），会话运行页从未挂载（新建会话与 deep link 均如此），且侧栏点击不跳转；该限制与本次改动无关（改动只加在 `ConversationRunPage` 内部与其数据字段上），故**卡片的真机/浏览器视觉验收（正常/窄/宽、明暗主题）留待可用的桌面端实测环境**。
- **未接**：composer 侧的「附连接」入口（阶段6 的发送字段/标签，用户从 UI 主动绑定）；阶段5 的「agent 打开的会话在终端面板可审阅/接管」的显式呈现（后端已共享同一 manager，会话天然出现在终端面板）。

#### 阶段6 附连接入口 + 阶段5 agent 会话呈现（2026-09-09 晚，已落地）

- **附连接入口（阶段6，已落地）**：放于会话顶部「连接参考」行（**未放 composer 输入区**——`AcpConversationComposer` 挂在约 5900 行的 `ACPChatDialog` 内，穿参侵入面大且其中一个既有失败测试就在该组件轨道；放 header 是同一用户流程的最低风险等效实现）。行尾「+ 附连接」DropdownMenu 列出未绑定的可用连接（name + host:port），点击即 `bindConversationConnection` → 重新拉取 run → `applyConversationRunSnapshot(..., 'connection-bind')`；已绑定的连接自动从菜单过滤（绑定/解绑双向自动生效，无需额外刷新逻辑）。附加中 spinner + 禁用；失败内联报错。门控：`appInfo.remoteConnectionsEnabled` 为 false 时不传 handler、入口不出现；连接列表在 header 子树内加载（唯一消费边界，不进页面级 state）。`ConversationRunSnapshotSource` 新增 `'connection-bind'`。回归：`conversation-connection-refs.test.tsx` 扩到 8 项（Radix DropdownMenu 用 pointerdown/pointerup 事件驱动，参照 `conversation-workspace-control.test.tsx` 既有模式）。
- **设计取舍说明（阶段6「发送字段」）**：设计原案提到 composer 附连接标签+发送字段；因绑定已是 **run 级持久上下文**（`build_worker_invocation`/`prepare_acp_prompt_for_attempt` 每轮从 `run.connection_specs` 现读注入），逐消息发送字段冗余——绑一次、每轮生效，语义更简单且与「会话级默认上下文」设计一致，故发送字段不再需要。
- **agent 会话呈现（阶段5，已落地）**：agent 经 MCP `open_connection` 打开的会话与用户会话共享同一 `TerminalSessionManager` + 事件 sink，但终端面板此前只在挂载时加载一次会话列表——**agent 打开的会话永远不出现在面板**（事件引用未知 id 被 map 忽略）。修复（根因级）：面板事件订阅处，事件引用未知 session id 时触发一次去重的 `loadSessions()`（`unknownSessionRefreshInflightRef` 防高频 output 事件重复刷列表），agent 会话的 tab 随即出现，状态（连接中/等待验证/已连接）随事件更新。OTP 代输闭环复用既有 `authPrompt` 内联输入 + `provideTerminalAuth`（未知会话的 AuthPrompt 会激活该 tab）。回归：`web/tests/terminal-agent-session-visibility.test.tsx`（4 项：未知会话事件刷列表、并发去重、已知会话不刷、未知等待验证会话激活 OTP 输入）。

#### 事故修复：agent「卡在连接上」——工具未注入（2026-09-15，已落地）

- **现场还原**（CC 会话 e4973238 + jiyaojun run 的 `acp.raw.jsonl`）：隐藏上下文注入**正常工作**（agent 收到 `webank (sitywts...)` spec），但 `session/new` 的 `mcpServers` 为 `[]`——agent 全场只有 Bash 工具，即兴用 `wessh`/`expect`/裸 `ssh` 自行连接，卡在动态口令提示上被用户打断多次。agent 声明了 `mcpCapabilities:{http:true}`，skip 风险排除。
- **根因（接线 bug）**：端点端口只挂在 `DesktopState::app()`，而会话运行链路用的是 `app_for_workspace()` 创建的 workspace 裸 App——端口永远 `None`，注入条件永不满足。恰好形成「看得见连接（数据注入）、用不了工具（App 字段缺失）」的割裂。
- **修复**：端口移入 `DesktopContext`（每请求 clone 的共享上下文，消除与原 `Mutex<Option<u16>>` 的双份状态），`app_for_workspace` 与 `DesktopState::app()` 都应用；端点启动**成功也打日志**（`connection MCP endpoint listening`），补观测缺口。回归：`app_for_workspace` 携带/不携带端口两态测试。
- **agent 指令契约（配套）**：`connection_hidden_sections` 内容追加工具使用契约（英文）——用 `open_connection` 打开、凭据由应用解析绝不暴露、**禁止**自行 `ssh`/`expect`/`sshpass`（说明其会卡在无法回答的交互提示上）。无此契约时即使工具在场，agent 失败一次仍会退回 Bash SSH 老路（现场观察到的放大器）。回归：注入测试断言契约存在且内容不含密钥。
- **验收手册已知点更新**：重启旧实例可能丢绑定（旧二进制无字段重写 run.json，不加兼容层）；端点监听日志是注入前提；agent 违约用 Bash SSH 属如实记录项。
- **复验发现（2026-09-15 晚）**：用户重启后日志行仍不出现，追出**两个后续 bug**：① 端点启动块在 `init_tracing` **之前**执行——成功/失败日志在 tracing 初始化前全部被静默丢弃（代码实际在跑，观测盲区）；已把启动块移到 `init_tracing` 之后。② `DesktopState::set_connection_mcp_endpoint_port` 经 `context()` 写入——而 `context()` 返回**克隆**，写入被静默丢弃，端口从未持久（端点在听但任何 App 都拿不到端口）；改为锁内直接改守卫上下文。回归：`set_connection_mcp_endpoint_port_persists_into_new_apps`（setter 后 `state.app()` 必须带端口）。
- **二次复验（2026-09-15 深夜）——真正根因：注入时机与工具集固化**。复验日志证实端点已监听（port=50404）、绑定已落盘，但 agent 仍报 `No such tool available: open_connection`（CC 帧证据 ca56f8d7 会话：agent **确实尝试了** `open_connection`——契约注入生效了）。时间线还原：会话 20:15:59 创建（当时未绑定 → 未注入），20:16:29 用户附连接，20:18 继续对话**复用旧会话**——隐藏上下文逐轮注入会更新，但 **MCP 工具集在 ACP 会话创建时固化**，中途绑定永远无法生效。修复（设计层）：**连接工具 server 无条件注入**（端点在听即注入，删掉「已绑定连接」条件）——作用域本来就由 URL 的 runId 按请求现读（未绑定时 list 返回空、open 拒绝），会话中途绑定立即生效。附带健壮性：工具参数接受 snake_case 别名（现场 agent 发的是 `connection_id`）。回归：node_executor「未绑定也注入」、orchestrator「无需读 run 即注入」、connection_mcp snake_case 别名（34 项）。
- **用户验证注意**：修复要生效需要**新建会话**——已存在的旧会话工具集是创建时固化的，须新开会话（或 rerun）。
- **三次复验（2026-09-17）——端点 400：工厂缺工作区解析 + 预附绑定竞态**。CC 会话 6bdd6b50 证据：`session/new` **已包含** gold-band-connections（无条件注入全链路打通），但模拟 claude-code 握手对运行端点直接 **HTTP 400**「failed to load run」——run 数据按工作区数据目录分片（`~/<data>/projects/<workspace-project-id>/…`），而端点工厂持有全局 App（repo_root=Gold-Band），URL 缺工作区标识导致永远找不到 run。修复：URL 增加 `projectId`（注入点取 `app.paths.project_id`），工厂增加 `workspace_paths_resolver`（桌面经 `DesktopState` 的 workspace 表解析 project→repo_root；测试直传），`respond_scoped` 强制要求 `projectId`。另修预附绑定竞态：绑定原在前端 `createConversationRun` 返回后执行，但后端 create 即后台启动首轮——绑定晚于首轮 prompt 构建（现场：首轮无隐藏块，agent 无从知晓连接）。修复：`ConversationCreateInput` 增加 `connectionId`，后端在 run 落盘后、launch 前绑定（绑定失败仅 warn 不阻塞会话）。首页预附选择经 create input 传递。回归：`connection_mcp`(34) / `connection_mcp_http`(16) / `node_executor`(16) / `orchestrator`(113) / desktop `commands`(70) / `state`(21) 全绿；URL 断言改为前缀/后缀校验（projectId 源自临时目录随环境变化）。
- **四次复验（2026-09-17 上午）——最终根因：ACP SDK 校验静默丢弃缺 `headers` 的 http 条目**。CC 会话 6bdd6b50 复验：`session/new` 已注入我们的 server，端点 400 已修，但 agent 仍报 `No such tool available`。逐层二分（真实 adapter 0.76.0 本地驱动 + 插桩）：adapter 收到的 `params.mcpServers = []`——丢失发生在 ACP SDK 的 `zNewSessionRequest` zod 校验。用该 schema 逐 transport 测试定位：**http/sse/stdio 条目缺 `headers`/`env` 等可选字段时被静默丢弃，带 `headers: []` 则存活**（内置 server 一直带 `headers: []` 所以从未出过问题）。修复一行：`connection_mcp_server_config` 显式携带 `"headers": []`。**端到端验证**：真实 adapter 0.76.0 + 真实 claude CLI + 真实 env 驱动（本地 ACP client probe），`sawToolCall = true`——agent 调用 `mcp__gold-band-connections__open_connection` 并真实发起对内网堡垒机的 SSH 连接（probe 无 UI 代输 OTP，等待符合预期）。回归：`server_config_is_http_named_and_points_at_url` 断言 `headers: []` 存在。
- **五次复验（2026-09-17）——预附绑定仍在 launch 后，被后台首轮回写冲掉**。用户实测：首页预附 → 发第一条消息 → 进入会话页时绑定丢失（chip 消失），且首轮 prompt 依旧无隐藏块。机制：绑定原写在 `launch_prepared_run_background` **之后**，而后台首轮线程启动即读 run 状态（此时 specs 未写入）并在状态迁移时回写 run.json——读前写后，绑定被冲掉。修复（设计层，born-with-specs）：`AcceptedRun::set_connection_specs` 在 launch **之前**把 spec 写进 run 状态（run 出生即带绑定），删除 launch 后的竞态绑定。同时首页预附选择改经 `ConversationCreateInput.connectionId` 传给后端创建路径（不经前端二次绑定）。
- **附带发现（非本次引入）**：desktop 测试 `commands::tests::agent_binding_usage_*`（2 项）非密封——`scheduler_db_path = core_db_path` 落在**用户级** `~/.gold-band/core.db`，生产 App 已把该库 scheduler schema 迁到 v4，测试二进制仅支持 v1 → 打开即失败；git stash 隔离验证与本次改动无关。属测试基础设施密封性问题，另案处理。
- **OTP 干预式自动展开（2026-09-17，用户反馈「不应让我自己去开面板」）**：新增 `TerminalAuthAutoOpen`（挂 `WorkspaceShell` 的 `RightWorkspaceProvider` 内）——壳层订阅 authPrompt 干预事件，触发即 `openResource({kind:'terminal', attention:true})` 自动把终端面板展开到右侧工作区并高亮；口令输入框由面板挂载后的派生态呈现。只对 authPrompt 触发，普通输出不打断用户当前工作区状态。
- **工具结果可行动化 + 面板 OTP 派生态（2026-09-17，用户实测反馈修复）**：①`open_connection` 不再立即返回 Connecting——`settle_terminal_session` 有界等待（30s，短于口令超时）直到 Connected / AwaitingAuth / 失败；失败以结构化错误码作为工具错误返回（agent 可读）。②`open_connection` 结果按状态附英文 `note`：AwaitingAuth →「提醒用户在终端面板输动态口令，然后 read_output 轮询」；Connecting →「read_output 轮询」——agent 知道下一步该做什么。③终端面板 OTP 输入框改为**派生态**：authPrompt 事件 或 活跃会话状态为 AwaitingAuth 均显示输入框——面板晚于事件挂载（agent 驱动的会话）时用户照样能输口令。i18n `terminal.authPending` zh/en。回归：connection_mcp 35 项（不可达主机结构化失败传播、settle 未知会话立即错误）。
- **堡垒机流程优化（2026-09-21，CC 会话 e4d70a73 阻断点分析）**：齐治堡垒机真实走通后发现四个 agent 侧阻断点，全部在工具契约层修复——①`send_input` **自动补回车**（`with_exec_newline`：未以行尾结尾即追加；控制字符结尾如 Ctrl+C 保持原样）——现场事故：agent 发的命令缺行尾在堡垒机里永远不执行；②`read_output` 每帧带 `status`（connecting/awaiting-auth/connected）——agent 轮询不再盲猜「等口令」还是「网络慢」；③`send_input` 命中已死亡会话时错误信息带出此前的结构化失败码（如 auth-required → agent 自动重试 open_connection 拿新 OTP）；④隐藏契约追加堡垒机指引（命令自动回车执行、齐治可能自动连默认目标或呈现菜单——读菜单发数字）。回归：`with_exec_newline`、死会话失败码透出、settle 未知会话、契约指引覆盖（connection_mcp 38 项 + provider 契约测试）。范围外观察：同一会话后期 agent 调用其他 MCP（ark 图片类）连续 1210/1234 错误，属模型/服务侧问题，与连接链路无关。
- **保活 + OTP 弹窗 + 终端选区引用（2026-09-21，用户三项优化反馈）**：
  ①**双层保活**：russh `keepalive_interval` 30s（传输层，保 TCP/NAT）+ pty 层每 60s 注入 `space+backspace`（`spawn_pty_keepalive`，任务自终止，计入堡垒机用户活动空闲计时防止自动登出；间隔经 manager 字段可注入，生产 60s/测试 300ms）。回归：echo 服务器回显 keepalive 字节测试。**真机验证项：齐治是否将 space+backspace 计入空闲计时，不计则调整注入字节。** **按键保活按会话类型门控（2026-11-30 PR-46 评审⑭）**：pty 层按键保活仅对**经跳板的堡垒机会话**（`SshOpenRequest.jump` 为 Some）注入——堡垒机不把传输层 keepalive 计为用户活动、会踢空闲连接；直连主机会话不再注入真实按键（空格会被分页器当翻页、读输入程序收到杂字节），仅依赖传输层 30s keepalive。
  ②**OTP 专用弹窗**（`TerminalOtpDialog`，App 壳层 authPrompt 事件触发，与终端面板挂载状态完全解耦）：显示连接名 + 后端原始提示 + 口令输入（提交走 `provide_terminal_auth`）；取消 = 放弃本次输入，120s 超时后 agent 自动重试 open_connection 会再触发新弹窗（不加硬上限，节奏自然缓和）。终端面板自动展开保留（可观察输出），面板内输入框保留（手动流程复用同一提交通道）。
  ③**终端选区引用**（类 CC 引用代码）：xterm `onSelectionChange` 追踪选区，选中文本后终端上方浮出「引用到对话」按钮，点击经 `terminal-quote-bus`（模块级事件桥，主窗口）跨树注入当前会话 composer 的引用列表（sourceKey `terminal:<时间戳>`）。detached 独立窗口无 composer，不渲染按钮（范围外）。回归：bus + TerminalView 按钮测试。
- **事故全链复盘（连接→对话 事故时间线）**：①工具未注入（端口接线 bug）→ ②注入条件含绑定状态（会话中途绑定失效）→ ③日志在 tracing 前丢弃（观测盲区）→ ④setter 写克隆丢失端口 → ⑤端点 400（工厂缺工作区解析）→ ⑥预附绑定竞态（create 即启动首轮）→ ⑦`headers` 缺失被 ACP SDK 校验丢弃（最终根因）。①②④⑥为 Gold Band 代码缺陷，③⑤为可观测性/契约缺陷，⑦为对 ACP SDK 行为的契约学习——全部已修复并有回归测试。
- **首页预附连接（2026-09-15 深夜补充）**：greeting 首页 composer 工具栏新增「附连接」选择（`ConversationHomeAttach`，内网渠道且有连接时渲染；选中态显示连接名、再点取消；连接列表组件自加载）。选择是 composer 草稿态（App 持单字符串 state），`createConversationRun` 成功后立即 `bindConversationConnection` 并刷新 run 快照——预附让 agent 的**第一个**会话就带有工具与隐藏上下文（配合无条件注入，彻底消除「先开会话后绑定」的时序问题）。绑定失败不阻塞会话创建（错误横幅提示，可继续对话后在运行页重附）。
- **日志路径注意（wb 渠道）**：dev:wb 实例的环境变量把 app_key/config_dir 指到 **`~/.maling/`**（`GOLD_BAND_APP_KEY=maling`、`GOLD_BAND_CONFIG_DIR_NAME=.maling`）——wb 渠道的运行日志在 `~/.maling/logs/runtime.log`，不是 `~/.gold-band/`。排查注入前提时看对文件。

#### 阶段 D：经跳板网关会话（2026-09-09 晚，已落地——标准 SSH 网关路径）

- **实现**：`SshOpenRequest.jump` 从 `Option<String>`（跳板连接 id）改为 `Option<Box<SshOpenRequest>>`（**完全解析的嵌套网关请求**，含凭据材料）——连接身份解析留在命令层，SSH 层不再需要连接实体。`App::resolve_ssh_request` 递归解析存储的 `jumpRef`（visited 集合防并发编辑下的环；**多级链（跳板的跳板）显式拒绝** `connection.invalid-input`，避免静默跳过外层跳板）。`connect_and_serve` 标准嵌套：连网关认证 → `channel_open_direct_tcpip(目标, 22)` → `Channel::into_stream()` → `russh::client::connect_stream` 嵌套第二 SSH 会话 → 目标认证 → pty/shell。`SshSessionEntry.gateway_handle` 持有网关连接至会话生命周期（drop 即断转发通道）。移除阶段 C 的 `terminal.jump-not-supported` 拒绝路径（连带前端死映射/死文案删除，破坏式更新），新增 `terminal.jump-forward-failed`（网关认证成功但 direct-tcpip 转发/嵌套握手失败）与 `terminal.auth-required` 的前端文案（zh/en）。
- **跳板认证**：网关与目标分别走各自的 auth 材料（口令/密钥/键盘交互 OTP 均可用）；任一跳需要动态口令都会经同一 `AuthPrompt` 事件弹给用户。
- **测试（进程内端到端，无需真实网关账号）**：`spawn_jump_gateway` 起一个进程内 SSH 网关（接受口令认证 + 把每个 direct-tcpip 请求桥接到指定 TCP 目标，双向 pump），目标机复用既有 EchoServer：`opens_remote_session_through_a_jump_gateway`（嵌套登录 → 目标 shell 输出穿透网关到达 sink → 输入回显 → 关闭清理）、`jump_forward_to_an_unreachable_target_fails_structured`（网关活着但目标不可达 → 结构化 `terminal.jump-forward-failed`）、`resolve_ssh_request_rejects_a_multi_level_jump_chain`（多级链拒绝）。
- **真机待验（阶段 F）**：WindTerm 二次开发网关是否为标准 SSH 协议（spike 结论待补）；内部真实网关账号下 direct-tcpip 是否放行。若网关非标，按既定风险对冲改接公司 CLI 适配器（传输适配器抽象位置在 `connect_and_serve` 的嵌套分支）。
#### OTP 输入路由与工具失联自愈（2026-10-08，现场事故修复）

- **事故一（口令无输入框）**：口令等待是后端 120s 的持续状态（`AwaitingAuth`），但 App 壳层弹窗只由瞬时 `authPrompt` 事件触发——webview 重载、事件订阅异步就绪前、或错过事件后整条链路无兜底，用户停在会话页时终端面板的派生态也帮不上（面板未挂载/非激活 tab），会话只能干等 120s 超时。
- **事故二（工具幻觉 + MCP 断链）**：CC 会话内建 `/model`（composer 斜杠菜单转发进会话的 local 命令）切换模型后，agent 侧工具集重建，ACP `session/new` 注入的 `gold-band-connections` 工具从可用列表消失；Gold Band 复用指纹（providerId+cwd+mcpServers）感知不到 agent 侧失联，后续每轮继续复用该会话 → 失联永久化 → 模型在工具列表里找不到目标工具，改抓 context7 幻觉调用（8 次连续）。

**OTP 输入路由（按发起方分流，状态派生兜底）**：
- **来源标记**：连接 MCP 工具路径打开会话时经 `SshOpenRequest::with_origin` 打上 `ConnectionRunLocator{projectId,taskId,runId}`；`TerminalSessionView.origin` 与 `AuthPrompt` 事件均带出。手动（终端面板/连接页）打开为 `None`。
- **会话内输入卡片（主路径，用户预期）**：发起对话在屏幕上时，口令输入框由该对话的 `ACPChatDialog` 在 composer 上方渲染（`ConversationOtpCard`，AskUserQuestion 式、非阻塞），提交走既有 `provide_terminal_auth`，**口令不经过模型**。工具契约与 `open_connection` 的 note 已同步改为「输入框已由应用给出，不要向用户索要口令」。
- **壳层弹窗（兜底）**：手动连接、或发起对话不在屏幕上时，保留 `TerminalOtpDialog`。
- **状态派生恢复（修事故一）**：口令请求不再只活在组件态——模块级 `terminal-otp-bus` store 承接，App 壳层是 terminal 事件唯一订阅者并写入 store；挂载（webview 重载）与切入对话 run 时用 `listTerminalSessions()` 的 AwaitingAuth 视图 reconcile 恢复；事件只是加速器。用户主动关闭的会话不再弹出，新的 `authPrompt` 重新给出；会话终结（failed/exited/离开 AwaitingAuth）自动消失。
- **可观测性**：`keyboard_interactive` 口令等待/应答/超时打结构化日志（`gold_band::app::terminal`，含 origin）——此前该路径零日志，「没弹框」不可审计。

**工具保真与失联自愈（修事故二）**：
- **防触发**：composer 提交 `/model`（`isSessionMutatingLocalSlashCommand`）不再转发原始 prompt——带值时按会话配置的可用模型解析并走 `setAcpSessionModel`（`session/set_config_option`，同一会话内安全，不重建工具集），未匹配给出结构化提示；无值提示用法。
- **失联检测**：连接工具契约（`src/prompts/{zh-CN,en}/connections/tool-usage.md`，从 provider/mod.rs 硬编码迁入并双语维护）要求 agent 在工具不在可用列表时**禁止改调其他工具/编造调用**，输出稳定标记 `[gold-band:connection-tools-missing]` 结束回合。
- **自动重注册**：`run_prompt` 回合末扫描可见文本命中标记（`plan_connection_tools_reload`：仅正常完成且无终态失败）→ 结构化诊断（`connection_tools_missing`）→ `AcpSessionRuntimeRegistry::detach_for_reload` 使 attached session 失效 → 下一轮走 resume/new 并带完整 mcpServers，工具自动回来。误报代价仅为一次会话重建，可接受。
- **可观测性**：`session/resume`/`session/load` 补 perf 日志（含 `mcp_server_count`）——此前只有 `session/new` 有，resume 路径的注入完全不可审计。
- **回归**：Rust——`connection_tools_reload_requires_completed_turn_with_marker`（判定契约）、`connection_tool_usage_instructions_cover_bastion_and_execution_semantics`（双语契约含标记）、ssh origin 事件断言、connection_mcp factory origin 断言；Web——`terminal-otp-bus.test`（错过事件 reconcile 恢复 / 关闭后不弹 / 新事件重出 / 终结消失）、`conversation-otp-card.test`（卡片 DOM 验收：可见/提交/失败保留/取消）、`slash-command-local-model.test`（/model 识别与解析）。
- **真机待验**：wb 渠道 + webank 连接走一遍会话驱动连接（agent `open_connection` → 会话内卡片输 OTP → connected → 驱动堡垒机看日志）；在会话中 `/model <id>` 确认不再转发且模型实际切换。

#### 工具失联恢复闭环补全（2026-10-12，现场事故 d596d1c9 复盘）

- **事故**：用户发错指令（`wessh aide-core`）后在会话中执行 `/model sonnet`（CC 内建 local 命令），随后纠正指令时 agent 工具列表里 `gold-band-connections` 已消失（误触 context7 两次被拒），agent 按契约输出失联标记停止——**恢复闭环断在最后一步**：runtime 已检测标记并 detach（日志 `connection tools missing detected; detaching`），但"重发请求"留给了用户，且用户未重发，连接操作终止。
- **根因一（拦截穿透）**：`/model` 拦截此前依赖动态 agent 命令目录（`parseCommittedSlashCommand` 需在 catalog 中命中 `model`），目录未加载/未收录时 `/model sonnet` 原样转发。修复：`parseModelSlashInput` 固定模式 `/^\/model(?:\s|$)/i` 直接匹配原始输入（CC 内建命令是固定知识，不依赖运行时目录），参数路由到产品模型切换，未匹配给结构化提示。
- **根因二（恢复死路）**：恢复态未呈现、重试无入口。修复：`deriveConnectionToolsRecovery` 从时间线纯派生——最新一条消息是含 `[gold-band:connection-tools-missing]` 的 agent 消息（其后无新用户轮次）时，composer 上方显示恢复横幅 + **「重试上一条消息」**按钮（重发最近一条用户消息，走既有 submitPrompt）；用户重发后横幅自动消失。后端无需改动（标记本就在可见消息流中）。
- **验证**：Web——`slash-command-local-model.test`（固定模式：带参/裸命令/前置空白/大小写/lookalike 不误伤）、`connection-tools-recovery.test`（标记检测、非消息项不干扰、重发后清除、历史陈旧标记不触发、无用户消息时重试文本为空）。
- **恢复死循环根因补全（2026-10-12 下午，事故 cb3ff6e1）**：重试按钮触发了、runtime 检测/detach 也生效了，但工具仍未回来——根因在适配器：`getOrCreateSession` 对 resume 有**活会话快速路径**，会话定义指纹（含 mcpServers）一致时直接复用现有 Query 进程、不重建；`/model` 在进程内销毁工具集后，参数不变的任何重发都命中快速路径，工具永远回不来（日志实证：重试轮 `outcome=reused`、无重建、再次失联标记；`mcp_server_count=1` 只是发送侧计数）。修复：失联标记改为**递增重注册 epoch**（attempt 目录 `connection-tools-reload.json`，原子写），下一轮 setup_session 把 `?reload=<epoch>` 追加进连接 MCP URL——适配器侧指纹必然变化 → teardown 活会话并带 resume 重建 → 工具重新注册且对话历史保留；epoch 稳定期内参数不变，不产生多余重建。同时修正上一轮的 detach 时机缺陷：`release_managed_session` 会在回合末把会话原样插回注册表，回合内的 detach 被回插抵消（现场日志证实重试轮复用了同一活会话），故检测点不再 detach、只 bump epoch，由下一轮的指纹失配走正常 reload 路径。回归：epoch 往返/递增、URL 参数插入/替换/保序、仅改连接 server、指纹随 reload 参数变化（acp::client 135 项）。
- **回合结算边界**：只有当前回合成功提交 ACP 终态、且正常完成并输出失联标记时，才递增重注册 epoch。若已接受的停止先占有终态，迟到回合不得触发重注册；失败保留原结构化错误，不触发重注册。
- **待真机验证（更新）**：重试后 runtime 日志应出现 `ACP session restore completed ... mcp_server_count≥1`，且 agent 工具恢复（可直接 `read_output` 原 sessionId 继续）；注意 `/model` 拦截依赖前端 bundle 生效，若 dev webview 未热更新请重启 dev 实例后再验证。

#### 终端与跳板分支代码审查修复 T01–T15（2026-11-23，已落地）

代码审查问题清单（8 个 P1 + 7 个 P2）全部修复，逐项落地与回归：

- **T01 编译修复**：`tests/new_round_retry_context.rs` 的 `RunState` 初始化器补 `connection_specs: Vec::new()`（字段在阶段5 加入后该测试从未同步）。
- **T02 URL Token 授权（P1）**。回环监听限制了网络范围，端点仍须在读取 Run 数据前校验 Token 与 `projectId + taskId + runId` 的对应关系。最初每次构建 invocation 都签发 Token，使续聊的 MCP URL 变化并触发 ACP 会话重载。首次追问可在重载时被取消。授权生命周期的修订见本节末尾。
- **T03 会话归属校验（P1）**：工具会话只能被**发起它的 run** 操作——`AppConnectionMcpRuntime.ensure_session_owned` 校验会话视图 `origin` 与请求 locator 一致；跨 run 访问、接管用户手动会话（origin=None）、未知会话 id 一律 `terminal.session-not-owned`（同一错误不泄漏 id 存在性）。**死会话归属保留**：close/fail 移除 entry 后 run 仍需读终态输出与失败码，新增 `SshSessionManager::ended_origins`（有界 `VecDeque`，三条移除路径 close/fail/on_shell_exit 挂 `record_ended_origin`）+ `ended_session_origin_matches` 回退校验。回归：`tool_sessions_reject_sessions_opened_by_another_run` / `..._reject_user_manual_terminals` / `..._allow_the_owning_run_to_read_and_close` / eof 读路径（顺带覆盖 ended-origin 保留）。
- **终端结束与错误**：Shell 退出后释放目标与跳板机的 SSH 句柄，保留可审阅的最终输出。`read_output` 的状态与 EOF 取自同一份会话状态。工具错误在 `error.data.code` 保留终端领域码；不可访问与未知会话统一返回 `terminal.session-not-owned`，已结束会话写入失败优先返回已记录的结束原因。
- **T04 绑定快照一致性（P1）**：每次请求读取 Run 绑定。复用、读取和写入均校验项目、任务与 Run 编号、任务与 Run 实例 UUID 及授权代次。撤权立即使该代登记失效，不关闭用户终端。打开和发送比对目标及一级跳板机的非敏感快照；旧绑定仅有跳板机 ID 时也须重新绑定（`connection.config-changed`）。目标删除返回 `connection.not-found`。拨号使用同一版本的目标与跳板机，凭据只在建连时解析。每个端点只保留一份连接索引，按文件身份、修改时间和长度失效，不依赖 TTL。
- **T05 公共渠道隔离（P1）**。`main.rs` 启动端点和 `DesktopState::install_connection_mcp_endpoint` 发布端点时均校验 `connection_mcp_enabled_for_channel()`。连接管理命令使用 `ensure_remote_connections_enabled`。
- **T06 HTTP 资源上限（P1）**：`connection_mcp_http.rs` 新增 header 行 16KiB、header 数 64、body 1MiB、并发 16、读超时 10s 五项上限；`read_bounded_line` 有界行读取（超限 413/400）；`serve()` 加 `live_handlers` 计数 + `HandlerGuard`（Drop 递减）超并发立即 503。**macOS/BSD accepted socket 继承 listener 的 O_NONBLOCK**（并发测试现场抓到：handlers 全部 EAGAIN 立即退出）——accept 后 `stream.set_nonblocking(false)` 修复。回归：oversized body/header/header-count/concurrency-cap/normal request 5 项 + socket 级 `socket_server_sheds_load_beyond_the_concurrency_cap`。
- **T07 async command（P1）**：`open_detached_window` 改 async（`spawn_blocking_command` 分离），避免 Windows 上窗口构建阻塞主线程死锁。
- **T08 wire format 修正（P2）**：`TerminalSessionView` 加 `#[serde(rename_all = "PascalCase")]`——状态枚举序列化为 `Connecting/AwaitingAuth/Connected/Closed`，与前端 `types.ts` 契约拼写一致（此前全小写，前端状态匹配静默失败）。回归：`session_status_serializes_with_the_frontend_contract_spellings`（钉死真实 serde 输出）。
- **T09 名额释放一致性（P2）**：随 T03 死会话路径统一（close/fail/on_shell_exit 三路径均释放 slot + 记录归属），测试覆盖 eof 读路径。
- **T10 独立窗口 bootstrap（P2）**：`DetachedApp` 增加 `useDetachedBootstrap`——独立加载 i18n 语言 + 包裹 `FeatureAvailabilityProvider`，pop-out 窗口不再缺上下文。
- **Destroyed 生命周期**：原生关闭与收回均在 `WindowEvent::Destroyed` 时从共享注册表移除标签，成功移除后通知主窗口刷新。窗口不持有终端进程的关闭权限；终止走显式会话命令。
- **T13 有界历史 + 绝对游标（P2，输出超 512KiB 后游标失效）**：新建 `src/app/terminal_history.rs`——`BoundedTerminalHistory{base, buffer}`（`MAX_TERMINAL_HISTORY_BYTES=512KiB`，前裁剪 + base 前移，`slice_from` 绝对游标切片）；下沉到 gold-band crate 供 desktop 与 MCP 两侧共享。桌面命令 `get_terminal_history` 返回 `TerminalHistorySnapshot{base64, base, end, trimmed}`（新增可选 `from` 游标参数）；MCP `read_output` 的 `fromOffset` 语义改为**绝对流游标**（缓冲下标会漂移，绝对游标跨会话全生命周期稳定），`ConnectionOutputChunk` 新增 `nextOffset`（接续点）与 `trimmed`（请求游标早于保留窗口 → 有缺口）。回归：terminal_history 4 项（append/cursor/trim/slice）+ `runtime_read_output_tracks_the_absolute_cursor_across_trimming`（链式轮询不重读不跳读、超窗空帧）。
- **T14 前端游标交接（P2）**：`TerminalEvent::Output` 增加 `endOffset`（绝对游标，reader 线程本地计数——单生产者天然精确；本地 pty 与 SSH channel 双路径同改）；前端 `getTerminalHistory` 签名更新为 Snapshot；`TerminalView` 重写交接逻辑——快照与实时流共用绝对游标，快照在途时 live 分块缓冲、落地后按游标去重刷入（`writtenTo` 判重，快照已覆盖的分块丢弃），`trimmed` 快照回放保留窗口并在 scrollback 标注 `[older output trimmed]`。修复历史回放与实时流的重复/缺口竞态。回归：`terminal-view-lifecycle.test.tsx` 扩到 4 项（新增 T14 游标交接：快照覆盖分块只渲染一次、`writtenTo` 之下去重、新分块照写）。
- **T15 resize 顺序（P2）**：`terminal_sessions.rs::resize` 先 SSH `window-change` 再本地 pty，顺序与语义一致。
- **测试渠道门控说明**：`connection_mcp_enabled_for_channel` 在 `cfg!(test)` 下强制开启——测试构建走默认（公共）渠道编译期配置，硬 gate 会让端点/端口相关桌面测试全部不可达；gate 本身的渠道行为由编译期配置项控制，生产路径不受影响。
- **全量回归（2026-11-23）**：`cargo check --all-targets` 0 error、`cargo fmt` 干净；gold-band lib 2129 测试失败集合与基线 diff 一致（33 项存量：profiles/with_state/turn_files/orchestrator-rerun/storage/npx_cache 等，无一新增；唯一瞬时差异 `npx_cache::running_npx_adapter_*` 单独重跑通过，确认 flaky）；src-tauri 1105 全绿；connection_mcp 52 项 + ssh_sessions 10 项 + terminal_sessions 6 项 + terminal_history 4 项全绿；前端 tsc（src 范围）0 error、终端链路 8 个测试文件 38 项全绿。

#### T02 授权生命周期修订（2026-11-26）

- `ConnectionMcpEndpoint` 在内存中按 `projectId + taskId + runId` 保存授权。首次注入签发随机 Token，同一端点的后续回合和并发调用复用该 Token。正常续聊使用相同的 MCP URL，ACP 可继续使用已挂接的会话。
- `initialize` 签发的 `Mcp-Session-Id` 归属于该 Run 授权。工具请求必须同时携带匹配的 Token 和会话 ID。MCP `DELETE` 注销指定会话，下一次初始化可以用同一 Token 建立新会话。任务成功删除后撤销删除时捕获的授权，任务编号复用前清理旧授权。桌面端点重建时重新签发。
- 行内端点就绪后，尚未绑定连接的 Run 也会注册连接工具，以支持会话中途绑定。持有效 Run Token 的客户端在初始化前发起 `server/discover`，端点返回 HTTP 400，客户端可继续发送 `initialize`。工具请求和 `DELETE` 缺少必需的会话头时同样返回 400。Token 无效、与 Run 不匹配或提交的会话 ID 未获授权时返回 403。
- ACP 发给 Adapter 的 URL 使用完整 Token。Gold Band 写入 `acp.raw.jsonl` 时移除连接 MCP URL 的 Token 参数。
- 签发复用现有 Run 标识和随机 UUID。查询使用短时内存锁，回合构建不增加磁盘或网络 I/O。授权表随 Run 和未注销的 MCP 会话增长，任务删除或端点退出时清理。
- 接口验收覆盖同 Run 并发复用、跨 Run 与端点隔离、会话注销、任务编号复用及真实 TCP 工具调用。使用 WorkBuddy 2.185.0 和本地 MCP 端点对同一 Run 实测三轮，三轮完成，ACP 只发送一次 `session/new`，共收到五次通过授权的 MCP 请求。

## 终端剪贴板与鼠标交互修复（2026-11-24，已落地）

### 根因（xterm 5.5.0 源码逐行核对）

1. **Ctrl+C/Ctrl+V 失效**：xterm 只把 copy 挂在 DOM `copy` 事件（平台快捷键如 ⌘C 触发）、paste 挂在 DOM `paste` 事件；Ctrl+C/Ctrl+V 在 `_keyDown` 中被 `evaluateKeyboardEvent` 转成 ETX(0x03)/SYN(0x16) 直接发 pty（Ctrl+C 触发 SIGINT），既不产生 copy 事件也不会触发 paste 事件。
2. **右键无响应**：xterm 的 `rightClickHandler` 只把隐藏 textarea 移到鼠标下、依赖 webview 原生右键菜单出现；桌面应用统一禁用原生 context menu（Shell/Workspace 壳层 `preventDefault`），机制悬空。
3. **拖拽中滚轮选区消失**：主 buffer 下滚轮只滚视口不延伸选区端点；滚动后下一个 mousemove 用**新 ydisp** 重算 `selectionEnd` → 端点跳变，选区视觉塌缩。alt-buffer / mouse-reporting 模式更糟：滚轮被转成方向键输入（`triggerDataEvent`）→ `onUserInput` → `clearSelection()` 直接清空选区。
4. **拖到视口边缘不自动滚动**：xterm 原生有 `_dragScroll`（每 50ms tick、`_dragScrollAmount` 由 mousemove 出界计算），但依赖连续 mousemove 与 canvas 测量，在本应用 WKWebView 宿主中不可靠。

### 修复（三个独立模块，全部走 xterm 官方 attach API 或集中式内部桥）

- **`xterm-keyboard-clipboard.ts`**：`attachCustomKeyEventHandler` 拦截——Ctrl+C 有选区 → `navigator.clipboard.writeText(getSelection())` 并取消按键（不发 ETX）；无选区 → 放行（保留 SIGINT 终端惯例）；Ctrl+Shift+C → 强制复制；Ctrl+V / Ctrl+Shift+V → `navigator.clipboard.readText()` → `term.paste()`（自带换行归一化 + bracketed paste），读被拒时写终端内联提示（与 `[input failed]` 同惯例）；⌘C/⌘V 不拦截（原生事件路径已工作）；其余按键零侵入。
- **`xterm-drag-scroll.ts`**：拖拽期间（screen 元素内主键按下 → document mouseup）`attachCustomWheelEventHandler` 接管滚轮——`preventDefault` + `term.scrollLines(±rows)`（按 deltaMode 换算，像素模式 ~40px/行、上限 8 行）+ 通过 `_core._selectionService._model` 桥写 `selectionEnd`（滚动方向延伸到新视口边缘行：下滚到行尾、上滚到行首）+ `refresh()` 重绘；返回 false 阻止 xterm 二次滚动/方向键转换。**边缘自动滚动兜底**：50ms interval 检测最后鼠标位置，出 screen 上/下界时按出界深度 1..8 行/tick 自动滚动并延伸选区；检测 xterm 原生 `_dragScrollAmount` 非 0 时让位（避免双重滚动）。内部桥集中在一个类型化访问器，xterm 升级形状不匹配时静默降级（滚动仍工作，仅不延伸选区）。
- **`TerminalContextMenu.tsx`**：shadcn ContextMenu 包裹终端 host——复制（有选区）/ 粘贴（`readText` → `term.paste`，被拒时禁用并显示「无法读取剪贴板」）/ 全选 / 引用到对话（复用现有选区引用语义）。挂载时探测剪贴板可用性，jsdom / 旧 webview 无 clipboard API 时防御性降级。
- **`TerminalView.tsx`**：接线三模块（clipboardKeys + dragScroll + 右键菜单壳），teardown 顺序 disposer 全清。
- **i18n**：`terminal.contextMenu.{copy,paste,pasteDenied,selectAll}` 七语言同步（zh-CN 语义源，zh-TW 按台湾用语校对）。

### 交互定义（确认版）

| 操作 | 行为 |
|---|---|
| Ctrl+C（有选区） | 复制；无选区 = SIGINT（终端惯例保留） |
| Ctrl+V / ⌘V / 右键菜单粘贴 | 粘贴（bracketed paste 由 xterm 处理） |
| 右键 | 应用内菜单：复制 / 粘贴 / 全选 / 引用到对话 |
| 拖拽中滚轮 | 内容滚动，选区端点同步延伸（浏览器语义） |
| 拖到视口上/下边缘 | 自动滚动并持续延伸选区（1..8 行/tick 随出界深度） |

### 回归

- **`terminal-interaction.test.tsx`（新建，9 项）**：Ctrl+C 有选区复制且取消按键（不触发 SIGINT）/ 无选区放行 ETX；Ctrl+V 走 `term.paste`；剪贴板被拒写内联提示；⌘C/⌘V 放行；非拖拽滚轮放行（xterm 默认）；拖拽中滚轮 → scrollLines + selectionEnd 延伸到新视口边缘 + refresh；拖出下边缘自动滚动（速度>0）且 mouseup 后停止；挂载即注册两个 handler。
- 既有 mock 面扩展：`terminal-view-lifecycle` / `terminal-input-wiring` / `terminal-agent-session-visibility` 三个测试的 Terminal mock 补新 API（attachCustomKeyEventHandler 等），原有断言不变。
- 终端链路 8 个测试文件 38 项全绿（2026-11-24）；tsc（src 范围）0 error。

### 事故修复：终端界面空白——右键菜单树翻转卸载 xterm 宿主（2026-11-24，已落地）

上一节落地后现场回归：新建本地终端 / 连接后 xterm 界面不加载。

- **根因**：`TerminalContextMenuSurface` 首次渲染返回 Fragment（直接渲染 host div），`setTimeout(0)` 后 `setTerm` 翻转状态，同一位置的元素类型从 Fragment 变为 ContextMenu 组件——React 对不同元素类型**卸载整个子树重建**，xterm 已 `open()` 进的 host div（内含 screen/viewport/canvas 全部 DOM）被销毁，新空 div 顶上 → 界面空白；drag-scroll 监听与 ResizeObserver 也全部挂在死节点上。
- **证据固化**：`terminal-interaction.test.tsx` 新增树身份测试——挂载后 flush 翻转 tick，断言 `[data-terminal-host]` 是**同一 DOM 节点**；修复前失败输出直接显示新节点带 `data-slot="context-menu-trigger"`（Radix Trigger 重建），复现与根因完全一致。
- **修复（树身份契约）**：删除 `TerminalContextMenuSurface` 状态翻转层；`TerminalContextMenu` 改收 `termRef`，菜单树从**首次渲染**就恒定——`ContextMenu > Trigger(asChild) > host div`，Radix Trigger 经 Slot 把 contextmenu 处理器合并到既有 host 节点上（零新增 DOM、零重挂载）；菜单动作点击时经 ref 惰性取 term，term 未就绪时菜单项禁用。Radix Trigger 仅接管 contextmenu 与 touch 长按，鼠标左键链路（xterm 选区、drag-scroll）原样穿透。
- **回归**：树身份测试转绿；终端链路 9 个测试文件 46 项全绿；tsc（src）0 error。

## 终端列宽溢出 + cwd 信息条删除（2026-12-15，已落地）

用户截图反馈两个问题：① 终端首行 prompt 在右缘被硬切断（分支名 `3d22f74d967` 截断、`333e4)` 折到下一行行首）；② tab 栏下方的完整 cwd 信息条与上方会话标签、终端 shell prompt 中的路径三重重复。

### 根因（FitAddon 源码核对）

`TerminalView.tsx` 的 host div（`data-terminal-host`）带 `px-3 py-2`（左右各 12px）。FitAddon `proposeDimensions()` 用 **host 的 computed width（border-box，含 padding）** 减去 `.xterm` 元素自身 padding 计算列数——host 自身的 24px 水平 padding 不在扣除范围内，列数多算约 3 列，pty 行末 2-3 个字符渲染到可视区右缘之外。首次渲染即以错误列数打开，后续 fit 沿用同一错误容器宽度，问题持续存在。

### 修复

- **padding 迁移**：`px-3 py-2` 从 host div 移到外层 wrapper（`relative h-full w-full px-3 py-2`）。FitAddon 测量容器（host parent 链）不再含 padding，列数精确等于可视宽度；视觉留白不变。host div 上加注释固化「FIT MEASUREMENT CONTRACT：host 禁止 padding」。
- **cwd 信息条删除**：`TerminalPanel.tsx` 删除本地会话激活时的 cwd 信息条（tab 栏与终端之间）；完整路径以终端 shell prompt 为准，会话标签仍为 basename。「终端头部常驻完整工作路径」的旧产品决策同步作废（见上文划线记录）。

### 回归

- 终端链路 15 个测试文件 83 项全绿（含 terminal-interaction 的树身份契约、tab-switch 几何守卫用例，均不依赖 host 类名与 cwd 条 DOM）；`tsc -p web/tsconfig.build.json` 0 error。
- 既有测试无 `[data-terminal-host]` 类名断言，padding 迁移零测试改动。

## 右侧工作区六项交互优化（2026-12-15 第二批，已落地）

用户一次提出六项优化，全部完成并回归。

### 1. 终端会话 Tab 溢出收纳（下拉菜单）

多会话时 tab 条出现横向滚动条，选择不便。改为浏览器式收纳：tab 条 `overflow-x-auto` → `overflow-hidden`，`ResizeObserver`（`useLayoutEffect` 首测）按固定预算估可容纳的 tab 数（144px/tab + 4px 间隔，发生溢出时预留 52px 菜单按钮，异步首批会话到达后开始测量）；超预算的会话折叠进 `MoreHorizontal` 触发的 `DropdownMenu`（`data-testid="terminal-tab-overflow"`，含数量徽标）。菜单项提供激活 / 弹出新窗口 / 关闭三种操作，当前会话带 sr-only `terminal.activeSession` 标记；**激活会话永远可见**——在预算内时排前部 + 溢出区，超预算时钉在最后一个 inline 槽位。i18n 新增 `terminal.moreSessions` / `terminal.quickCreateConnection` / `terminal.activeSession`（7 语言同步）。

### 2. 图标栏选中态一体化

右侧图标 rail（`RightWorkspaceDock`）选中态从 `bg-sidebar-accent`（浅底描边感）改为 `bg-primary text-primary-foreground shadow-sm` 圆角方形底（`rounded-lg` → `rounded-xl`）包裹图标，固定入口与动态图标统一，选中状态更饱满融合。

### 3. 会话标题栏 badge 圆角协调

会话 header 右侧「原始帧」等小按钮继承 `rounded-md`，与左侧内容卡片大圆角不协调。header 按钮统一 `rounded-full` 药丸形。

### 4. 消息区滚动条

复审后替代原全高轨道：输入层仍为固定 sibling，滚动区父层按 footer 与角标实高让位。消息区 thumb 为前景色 8%（悬停 15%），旧 WebView 分浅深色使用显式透明色。

### 5. 「浏览当前会话的运行文件」图标更换

rail `conversation-directory` 入口 `FolderOpen` → `FileText`（折角文档 + 文字行造型，与用户参考图一致）。

### 6. 无连接时快捷新建连接

终端 Plug 下拉空态（原「暂无连接」disabled 项）下新增快捷新建项（`Plus` + `terminal.quickCreateConnection`），非空态列表末尾同样追加。点击弹出 `ConnectionFormDialog`（从 `ConnectionsTerminalPage` 内联组件原样抽取到 `web/src/components/connections/ConnectionFormDialog.tsx`，`connectionActionErrorMessage` 一并导出复用；页面删除内联定义并清理失效 import）。保存成功刷新连接列表，**不自动开会话**（用户可能还需检查配置）；错误在弹窗内持久展示。不离开当前会话即可完成新建。

### 回归

- `tsc -p web/tsconfig.build.json` 0 error；`web:build` 成功。
- 终端 6 文件 50 项 + 7 文件 37 项、scrollbar/stick-to-bottom/right-workspace 42 项、ACP 会话 199 项中 198 项通过，1 项历史分页用例在对照中也曾失败。

### PR #57 复审（2026-12-15）

快捷创建直接使用创建接口返回的连接更新菜单，不再二次读取。首次列表迟到时按 ID 合并，不覆盖新建项。溢出区切换后保留原会话编号，暂无活动项时不向可见列表插入空值。
