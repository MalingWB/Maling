# Provider Adapter 接口

## 1. 定位
provider adapter 是 provider-specific 差异的隔离层。

它内部应至少包含两层接口，但这两层首先是 **ownership boundary**，其次才是代码分层：

- **A()：runtime 拥有并直接依赖的稳定接口**
- **B()：provider implementation 拥有并实现的内部执行接口**

说明：
- A() 与 B() 可以物理上同处 provider 模块中
- 但 A() 的契约归 runtime 所有，B() 的契约归 provider implementation 所有
- Gold Band runtime 只应直接依赖 A()，不应直接依赖某个 provider 的 B()

它整体负责：
- 调起 provider，优先启动 ACP-compatible adapter
- Direct、Workflow、AI-DYNAMIC 与个人分析等正式执行入口必须消费同一个 Agent 执行配置解析结果；用户显式选择的本机 executable 只能解析为本机 ACP launch 命令，调用方不得透传 catalog/npm 原始配置，避免同一 workspace 的 ACP 连接在多轮之间发生启动签名漂移
- 接收 runtime 传来的外层调用请求
- 在 A() 内部选择热数据与冷数据
- 在 A() 内部把调用请求整理成 prompt bundle
- 把 prompt bundle 映射为 ACP 调用：根据 `supports_system_prompt` 决定是否通过 `_meta.systemPrompt.append` 注入稳定 system prompt；不支持时把稳定 system prompt 作为 Gold Band hidden 段内联到 user prompt 前
- 接收 ACP `session/update`、permission request、elicitation request 与 prompt response。未实现的入站 client method 若带 JSON-RPC `id`，回 `-32601 Method not found`；不把 Cursor `cursor/ask_question` 等厂商扩展接成提问 UI。
- 对 `session/update` 做 provider-aware 归一化：消息正文、思考、计划和 provider 诊断必须落入不同领域；诊断不得混入 assistant 正文或最终输出
- 保存 ACP 会话观测材料、adapter 返回的 session config 快照（`models` / `modes` / `configOptions`）、通过项目级 feature flag 控制的可选 `session/list` 轮询 best-effort 拉取的 session title 缓存与 raw frame
- 提供 worker reference 与外部 CLI handoff
- 暴露能力信息

### 准入拒绝与 Provider 隔离

AUTO 和包含 AI-DYNAMIC 的工作流在需要工作树时，必须在创建任务或启动 Run 前完成 Git 准入。非仓库路径应返回 `run.git-repository-required`，不得调用 Agent。AUTO 前台创建失败时还应确认没有留下任务。

覆盖这些入口的拒绝测试必须在调用前注入测试 Provider。即使 Git 准入回归，也只能到达可观测的测试替身。AUTO 夹具使用内存凭据，核对实际选中的适配器、结构化 Git 错误、零调用和零任务。验证不能依赖开发机未安装 Agent 或没有登录。

## 2. 最小接口

### `describeProvider()`
返回 provider 基本信息与能力摘要。

最少表达：
- `providerId`
- `displayName`
- `capabilities`

`capabilities` 当前包含以下静态 provider 能力（运行期声明，非 doctor 探测结果）：
- `supports_open_session` / `supports_continue_session`：是否支持新建 / 续接 ACP session；
- `supports_system_prompt`：是否接受 `session/new` 的 system prompt（claude-acp 支持，codex-acp 不支持）；
- `supports_raw_stream`：是否支持 raw frame / transcript；
- MCP transport 能力属于 MCP/Agent capability 领域，应以当前 ACP `initialize` 返回的 `agentCapabilities.mcpCapabilities` 为运行时事实源；provider adapter 不维护按 provider ID 硬编码的 transport 列表。Gold Band 在 `session/new|load` 前统一准备 MCP server：`stdio` 直接接受，HTTP/SSE 对明确声明为 `false` 的 transport 做过滤，Agent 未声明 `mcpCapabilities` 时保持原列表而不猜测。被过滤项以 `acp.mcp-transport-unsupported` 和结构化参数写入当前 attempt 的 `acp.diagnostics.jsonl`，实际请求只包含 accepted server，禁止静默丢弃。
- prompt attachment 与工作空间引用先由统一 projection policy 生成 `Image / Resource / File` 意图，再由当前连接的 `promptCapabilities.image / embeddedContext` 投影：支持时发送 ACP `image` / `resource`，其余全部作为路径条目，由 `runtime/user_files.md` 渲染为用户 prompt 文本开头的文件列表。`File` 是终态意图，即使 Agent 支持可选内联能力也不得重新读取或展开；Gold Band 不发送 `resource_link`。文本大小使用 UTF-8 字节边界，图片使用独立的编码字节与最长边边界，禁止按 Agent ID、扩展名个案或 UI 来源维护第二套阈值。
- 浏览器 `File`、剪贴板和拖放附件在进入 runtime 前先物化为不可变快照。物化接口不接收选择时缓存的文件大小；Base64 解码后的实际字节是快照大小的唯一事实源，空文件、单文件上限和总量上限均据此校验，返回的 `AttachmentFileVm.size` 也必须使用该值。源文件在选择与读取之间增长或缩小时，保存本次实际读取到的完整快照，不得因陈旧元数据拒绝。

- Agent 的 `configOptions` 是会随 adapter 升级变化的能力目录。前端使用纯函数对已保存 override 做交集规范化；`thought_level` 按档位 value 对齐当前目录 option id，且源和目标都必须是该 category；非该 category（含 `model_config`）按 option id 保留。校验函数不得修改 React/persisted 输入对象，也不得把 stale override 当成阻塞会话的错误。Direct/AUTO 在提交前使用规范化结果，并在能力目录刷新后同步清理当前配置。ACP `initialize` 对所有 Agent 声明同一份客户端能力，包括 `_meta.parameterizedModelPicker`；该声明只表示客户端能消费独立模型参数 select，不按 Agent ID 开关。展示契约固定为：思考强度只认 `category=thought_level`，Fast 等模型参数只认 `category=model_config`，二者都只属于目录当前模型。
- ACP `select` 接受平铺选项和按 `group` 组织的选项。诊断、工作流绑定、模型配置探测和会话切换均按顺序读取组内的 `value`，保留名称、说明和组名。菜单使用 Agent 提供的组名区分同名模型，选中和发送使用完整的选项值。正式会话、实时配置更新与已保存快照遵循同一规则。切换响应明确返回的 `currentValue` 决定实际选中模型。
- `isDefault`

### `doctor()`
检查 provider 当前是否可用。

最少回答：
- provider 是否已安装
- 可执行入口是否存在
- 当前环境是否满足最小运行条件
- 失败时给出明确原因

桌面端将健康结果写入 `~/.gold-band/desktop/agent-diagnostics.json`，各模型的 `thought_level` 和 `model_config` 观测写入 `~/.gold-band/desktop/agent-model-catalogs.json`，读取时按有效启动指纹投影到 `modelBoundCatalogs`。Doctor 成功时写入当前模型并剪枝模型列表中已消失的模型，失败保留同指纹下已有的模型观测。正式会话和「获取模型配置」只更新对应模型。新增、删除或实际启动身份改变使旧观测失效，改名、图标和 Skills 策略不会使在途诊断失效。

桌面发布第一个应用上下文前只为已配置的 Agent ID 预留启动代次，首次解析有效启动身份沿用该代次。磁盘观测须经指纹核实才可复用。引导预检不能单独授予执行权。删除或实际启动身份变化撤销旧代次，即使重新配置为原目标，旧代次也不能发布结果。

工作流实际选用 Agent 时，启动解析失败也要带回解析前的配置摘要、代次、激活状态及原始错误。桌面在提交保护内核对身份，拒绝迟到结果。确认本次启动目标已经不可用后，撤销旧观测。旧失败不能覆盖已生效的新配置，也不能通过再次搜索 PATH 改写原选择结果。

连接池仍按 Provider 和工作目录隔离。具备有效启动版本时，同一池内按指纹和代次判断复用。继承的 PATH 新增无关目录不影响同一目标。显式配置环境、实际解析到的命令或依赖后端改变仍会改变指纹。未携带版本的启动按命令、参数、环境及启动模式完整比较。

对能识别的 DeepSeek Harness npm 安装，准备启动时沿用现有安装解析器，固定选中的 Node 与包清单路径，两者都计入身份。优先使用安装目录相邻的 Node，再查有效 PATH。已准备的启动保留脚本、路径和参数的原始边界，执行时不再拆词或重新挑选 Node。外部启动脚本内部自行选择的依赖、同路径文件内容的变化仍超出路径指纹的证明范围。

同一工作区与 Agent 的连接仍被借用或有活跃回合时，借用新启动目标返回 `acp.prompt-session-busy`，保留原会话。待旧使用者释放后可由用户再次发起。保留连接的 Direct 会话可能需要先关闭。不自动重发或把新请求交给旧目标。显式关闭与传输故障按各自的生命周期处理。

保存启动配置或删除 Agent 时，通过连接创建门同时复核该 Provider 的创建、前台借用及活动 prompt。任何一项仍在进行都阻止变更。变更期间拒绝旧连接复用和新建，直到配置提交或回滚完成。Direct 保留读者单独计数，允许有界清理。进程 I/O 在池锁之外进行。

独占 Doctor 从协议初始化到进程组回收共用一次截止时间。协议成功后仍须确认回收、未取消且未超时才能发布健康结果。协议失败时保留原错误，清理失败不能覆盖它。

按会话或 attempt 关闭 Direct 时，写入、响应与排空共享两秒期限。消费者先失败时停止接收消息，保留原连接和路由代次供独立关闭。远端确认 `session/close` 后，立即撤销匹配绑定的远端关闭权限并停止该代路由入站。原读者持有回执水位和写租约，即使调用超时或传输到达 EOF，仍须按序排空已接收的消息，核实消费水位并完成 Timeline 落盘。排空期间拒绝复用和重复关闭，排空失败须报告错误。释放时只清理原读者和原路由。

Agent 缺少单会话关闭能力时，在连接池锁内复核 attempt 绑定、连接和路由代次、其他借用者与保留读者。只有独占连接可以摘池。原持有者在锁外按剩余预算终止进程组。退出未确认时返回错误，保留原实例供后续关闭复查，禁止继续删除会话或重新借用。传输关闭不足以证明进程组退出。共享连接和替代路由保持有效。

整 Provider 关闭先撤销普通读者，保留已进入关闭流程的 Direct 读者。Provider、工作区和桌面退出批量关闭时，先向池中目标进程组提交终止，再按同一截止时间确认整组退出、等待已确认会话排空并复查已摘池的独占实例。批量关闭不得重发已确认的 `session/close`。已无预算时仍提交终止并报告未确认的实例。Linux 观察失败时，只有能确认进程组身份才升级终止，保留原观察错误。

同一 Direct 会话再次发起 prompt 时，先在两秒内等待原保留消费者移交。阻塞应答仍未释放时返回 `acp.attempt-busy`，原读者、绑定和租约继续有效。该请求不排队、不自动重发，原消费者结束后由用户重新发起。

桌面向界面提供 `launchGeneration` 和 `observationRevision`。前者校验实际启动对象，后者来自配置和诊断共用的提交锁，标记一致快照的先后。健康和模型在同一行完整投影，注册表、单行通知与保存响应按身份和版本合并。系统时间回拨不改变先后，`checkedAt` 用于展示和判断复用期限。迟到的旧响应不能抹去新建、改名、删除或其他 Agent 的新结果。

Windows ZCode 启动解析将选中的后端绝对路径同时用于指纹和桥接器环境。显式相对路径按实际执行目录解析，引导和独立分析使用各自隔离目录。没有可指定的后端时保留桥接器原有的发现逻辑。

准备启动时未选中 CLI，排队期间新增了可选 CLI，也属于有效身份变化。诊断、模型发现和首次连接都在创建前拒绝该次旧请求并返回 `setup.configuration-conflict`。外部桥接器自行选中的桌面安装和相同路径下文件内容的变更不在路径指纹的证明范围内。

首屏可用后只补齐缺失或启动身份不符的健康记录。手动诊断、配置生效及实际使用按[按需诊断规则](../interaction/app/agent-management.md)调度，同一启动代次、目标、项目和工作位置的并发调用合并，同一 Agent 互斥，全局至多 4 个并发。空闲期间没有定时探测，单次请求失败即返回结果。命令目录按项目和工作位置独立观测，持久化的 ACP 原始命令不包含本地 Skills 投影。

实际选用 Agent 时，Doctor 沿用选用方的项目和原始工作目录，按规范化路径比较归属。项目撤销登记或启动代次变化后，旧请求不能再发布健康、模型或命令。发现程序更换或已无法解析，即使清理文件失败也要撤销过时的启动资格和内存观测。

修改生效的启动配置或删除 Agent 时，先隔离目标 Agent，再释放全局锁等待连接关闭。关闭期间其他 Agent 可读取配置和提交诊断。提交前重新检查配置、启动代次和持久版本。关闭失败或发现冲突时保留当前配置。

每个 Agent 的 Doctor 使用独立的 `~/.gold-band/doctor/acp/<agent-id>` 临时目录。成功时释放诊断会话和临时文件，失败时保留有界 Raw、Timeline 和诊断记录。`provider.pid` 仅用于排障，不能授权终止进程。诊断文件不参与业务会话状态判断，`supports_system_prompt` 等静态能力也不依赖探测。

### `runWorker()`
运行一次 AI worker attempt。

`runWorker()` 应被理解为 **A()：runtime-facing 稳定接口**。

其正式调用契约见 [Worker Invocation Contract](invocation.md)。

最小输入语义：
- `profile` / `profileContent`
- `requirementPath` 或 `requirementText`
- `workspaceDir`
- `attemptDir`
- `outputContract`（来自当前节点 `output` DSL）
- `runtimeContext`
- `predecessors[]`
- `taskInstruction`
- `sessionMode`（可选，缺省为 `new`）
- `userPromptRenderMode`（`RequirementTask` / `WorkflowResume` / `RuntimeRepair` / `UserMessage`，用于区分 workflow runtime 调用、内部修复和用户普通追问）
- `continueRefPath`
- `streamMode`

说明：
- `sessionMode` / `continueRefPath` 只影响 provider 如何启动本次 attempt
- `userPromptRenderMode` 决定 prompt 文本形态：workflow new/resume 才注入 hidden runtime context；runtime repair 和用户普通追问直接发送对应 prompt 原文
- 未显式提供 `sessionMode` 时，默认使用 `new`
- CLI 级 `continue` / `retry` 是 runtime 对 attempt 的控制动作，不等同于 provider 输入里的 `sessionMode`

最小输出语义：
- `status`
- `exitCode`
- `resultPayload`
- `runtimeError`
- `workerRefSeed`
- `sessionEvents`（ACP normalized UI projection，聚合 patch 落盘到 `acp.timeline.jsonl`）
- `rawSession`（ACP raw frame，落盘到 `acp.raw.jsonl`）

说明：
- `resultPayload` 不要求顶层携带 `version`
- 若当前节点声明了 `output`，则 `resultPayload.outputArtifact` 必须存在
- `outputArtifact.content` 固定为字符串，表示模型按 output structure 返回的原始内容
- provider 不负责把 `outputArtifact.content` parse 成语义对象
- `sessionEvents` 保持 ACP session event 语义，用于会话详情可视化，不再转换为 Gold Band 自研 `progress.events.jsonl`
- `rawSession` 只用于 raw viewer / 排障，不作为 UI 主协议
- 流式正文、思考和计划按每条事件实际携带的 provider identity 管理，不在 `initialize` 或 Agent Catalog 中推断整段会话是否支持身份。带稳定 `messageId` / provider history identity 的流按 `branchId + identity` 累计，工具、usage、无 ID warning 等其他 identity 的事件不得终止或覆盖它；新的稳定 identity 或下一条用户 prompt 才关闭旧稳定流。没有稳定 identity 的 ACP 文本只在同 kind 的连续事件段内使用本地 fallback identity，工具等非文本事件关闭该匿名段，后续匿名文本创建新 timeline item。不得按 Agent 类型特判，也不得根据文案、时间或位置伪造 message identity
- Agent 正文或思考 chunk 若为空字符串，或整段仅包含 Unicode `Format` 类不可见控制字符，则只参与当前流的增量累计，不单独写入 canonical timeline、prompt final output 或 live UI；原始 provider frame 仍完整保存在 `acp.raw.jsonl`。后续同一流出现可见文本时，必须保留累计正文中的原始字符并正常发布。UI 对历史旧 timeline 采用同一语义可见性规则隐藏空行和头像，不得按 Agent 类型或具体字符文案特判，也不得删除真实文本内部的格式字符、普通空格或换行
- provider diagnostic 必须写入 `acp.diagnostics.jsonl`，至少保存稳定 `code`、`level`、原始 message 和 provider/update 上下文；它不参与 assistant `final_text`、`final_outputs` 或聊天消息渲染
- 若当前节点未声明 `output`，则 `resultPayload` 可以为空或缺省；runtime 不因此报错

### ACP prompt 终态归约

ACP prompt 的协议结束与 Gold Band Provider 执行结果是两个不同领域：

- `stopReason` 只描述 `session/prompt` turn 为什么结束，不能单独证明 worker 成功。
- `session/update` 中的 fatal session 状态属于本轮 prompt 生命周期证据，必须进入 Provider 返回值，不能只落入 timeline 或 diagnostics。
- ACP turn snapshot 与 Provider 必须复用同一个集中归约函数，同时消费 `stopReason` 与结构化 terminal failure，不能让 Direct、普通 worker、AI-DYNAMIC bootstrap/worker/merge/acceptance 各自推断。归约失败不得先发布 `completed`；必须将 `latestTurnStatus=failed` 与本轮 `turnError` 原子写入后再通知 UI。
- 桌面命令的 turn 完成事件、通知和队列派发结果也必须消费同一归约；禁止把非取消的 prompt response 默认当作 Completed，以免失败后继续自动派发队列或发送成功通知。
- 只有归约为 `Success` 的 turn 可以写入 ACP `completed`、发出成功通知和由 turn 完成事件触发自动派发。达到 token 或请求上限、等待用户输入或权限时，ACP 使用现有 `failed` 与 `turnError.params.stopReason` 记录本轮未完成并保留停止原因。Workflow 保留 Provider 的 `Interrupted` 或等待结果并暂停，Direct 通过现有失败暂停机制保留待发送消息。已经进入重试的用户消息随本轮错误写入失败终态并保留重试次数。用户取消走原有停止流程。
- `session/prompt.result._meta["codebuddy.ai/errorMessage"]` 是 CodeBuddy 的显式错误扩展，允许 JSON 字符串或对象；非空但无法解析的文本仍保留为原始诊断。扩展按字段识别，不按 Agent ID 推断，也不扫描任意元数据或正文猜测失败。错误进入既有 terminal failure，保留完整 result（含上游 code、traceId）用于排障；额度错误复用 `provider.quota-insufficient` 归一化，终局错误只能由用户显式重试。
- 匹配的 `session/prompt` RPC 响应一到达就提取其显式错误。尾部事件排空失败时，保留已收到的结构化错误作为本轮主因，把排空故障另记为诊断，并隔离未排空的会话路由。没有明确错误响应时仍须满足原有排空契约。
- 已接受的用户停止优先于并发返回的 Provider 结果。ACP 在返回中携带已裁决的 `AcpTurnOutcome`，桌面事件、通知和队列直接使用该结果。原始 `stopReason` 可保留用于诊断。终态快照写入若因 Stop 接管回合身份而失效，原执行者不得发布成功或失败结果。

归约优先级固定为：

1. 本轮出现 terminal failure，例如 Codex `_meta.codex.threadStatus.type = systemError`，无论 prompt response 是否返回 `end_turn`，都映射为 `ProviderRunStatus::Failure + RuntimeErrorInfo`。
2. `cancelled`、`interrupted`、`max_turn_requests`、`max_tokens` 映射为 `Interrupted`。
3. 等待用户输入和权限请求映射为对应暂停状态。
4. 没有结构化 terminal failure 的 `refusal` 是明确业务拒绝，映射为 `Failure`，但不伪装成 provider runtime error；ACP turn 仍标为 `failed` 并提供通用结构化原因。带错误扩展的 `refusal` 优先按第 1 条保留真实服务错误。
5. 只有明确正常结束的 `end_turn` 且不存在 terminal failure 时才能映射为 `Success`。
6. 缺失或未知 `stopReason` 必须按 ACP 协议异常返回结构化 `RuntimeErrorInfo`，禁止默认成功。

Provider 只有在归约结果为 `Success` 或可接受中断结果时才提取 output artifact。Provider runtime error 必须先于 artifact/DSL 校验返回给 runtime；AI-DYNAMIC 不得把 provider 服务故障当成 proposal 格式错误进入 repair。

错误 UI 继续只消费 canonical lifecycle / `turnError`，不读取 Raw frame 补推断；新一轮成功后清除旧错误，保留成功追问不再显示过期错误的既有行为。

### Codex ACP 实现约束

- 内置 `codex-acp` preset 使用维护中的 `@agentclientprotocol/codex-acp`，不再使用会丢失 Codex event/item 身份的 `@zed-industries/codex-acp`
- `@agentclientprotocol/codex-acp` 的正常 agent text delta 必须携带 `messageId=itemId`；同一 ID 的 delta 累计，不同 ID 的 delta 分离
- 该 adapter 的正常正文通常携带 `messageId`，部分 warning 或兼容文本可能以无 ID `agent_message_chunk` 到达。所有 Agent 文本都进入 canonical timeline：无 ID 文本作为独立匿名连续段展示，不并入、截断或覆盖同时存在的稳定正文。warning 是否代表 prompt failure 只依据结构化 terminal failure，不按 adapter ID、英文前缀、具体文案或时间间隔过滤
- Codex `_meta.codex.error` 中 `willRetry=true` 仅记录为本轮候选错误信号；若后续恢复正常则不判失败。出现 `willRetry=false` 或 `_meta.codex.threadStatus.type=systemError` 时提升为本轮 terminal failure；后者应携带最近一次错误详情，供统一错误归一化识别 high demand、连接断开等可恢复异常
- 自定义 ACP adapter 或旧 adapter 不得套用“无 `messageId` 即 warning”的 Codex 专属规则，避免误隐藏正常回答

### Cursor ACP 已知缺陷：`session/cancel` 回滚已接受的 user prompt

这是 Cursor ACP adapter 的上游缺陷，不是 Gold Band cancel / continue 设计错误。ACP 的 `session/cancel` 只应停止当前前台生成和工具，不得把已经接受的 user prompt 从后续模型上下文里撤回。Cursor IDE 本机 Stop 也保留用户消息。Gold Band timeline 同样保留已持久化的 `goldBandPrompt`。

2026-09-20 在 Cursor ACP 上观察到相反行为：`session/prompt` 已被消费（当轮思考和工具调用已经使用该 user prompt），随后 `session/cancel` 返回 `stopReason=cancelled` 后，同一 attached session 的后续 `session/prompt` 不再携带被取消那一轮的 user prompt。表现像整轮 rewind，而不只是截断 assistant / tool。半截 `tool_call` 缺少 `tool_result` 时，正确收尾是保留 user message、把未完成工具标为 cancelled 并补 cancelled 结果；整轮撤回 user prompt 会让 client 可见历史与模型下一轮实际上下文分叉。

现场证据：工作流 `task-083` 的 `dev/attempt-002` `acp.raw.jsonl`。`session/load` 恢复 session `9e98b7f4-20a2-4ad2-90de-ab229fb4e65e` 后发出 `WorkflowResume` hidden runtime context（`attempt-002`、`review/attempt-001` failure、「测试不通过」）；当轮思考已按该上下文行动。cancel 之后的普通 `UserMessage` 追问回到 `attempt-001` 的旧 hidden context（前序链只有 `plan → current dev`，看不到 review failure）。Gold Band 气泡仍展示被取消的 continue 消息。

Gold Band 契约保持不变：

- 本地 timeline / synthetic `goldBandPrompt` 仍是 client 侧用户消息的权威事实，不因 Cursor 模型上下文 rewind 删除。
- 停止后的普通追问仍走 `UserMessage`，不重注 hidden runtime context。
- 不得把该缺陷当成“resume 不该注入新运行上下文”或“hidden context 对 Cursor 无效”。第一轮被取消前的思考已经证明注入有效。
- 后续若补偿，只允许在下一次 runtime-controlled continue（`WorkflowResume` / hidden `RuntimeResume`）重新注入最新 hidden context；不要假设被取消的那条 `session/prompt` 还留在 Cursor 会话历史里。未做该补偿前，这是已知 Cursor ACP 限制。

### `openSession(ref)`
根据 `worker-ref` 打开某个 provider 的原始会话。

说明：
- 这是 provider handoff 能力，不是 Gold Band runtime 内部的 `continue` 控制动作
- 调用它意味着 Gold Band 把交互控制权交还给 provider

### `buildContinueCommand(ref)`
用于构建 provider-specific 的继续/打开命令模板。

说明：
- 该能力既可用于 `open-session` 的 provider handoff，也可供 runtime 在内部恢复 provider 会话时使用
- 但具体使用它并不改变 `run continue` 仍属于 Gold Band runtime 控制动作这一事实

### B()：内部执行接口（实现类提供）
这是每个 provider implementation 真正需要实现的内部执行点。

其输入应是 prompt bundle，而不是路径型输入；其职责是：
- 接收 A() 组装好的 prompt bundle
- 消费已经分好层的 `systemPrompt` / `userPrompt`
- 在需要时配合模型按需访问 runtime 已暴露的冷数据文件索引
- 映射到 provider-specific 的 system/user prompt 或命令参数
- 发起真实调用
- 返回原始结果给 A() 做统一收尾

## 3. 最小能力分级

### DeepSeek Harness 的模型配置

内置 DeepSeek Harness 在当前安装的 DSH 中启动一个 ACP 进程。DSH 负责解析 home、环境、凭据、模型选项和请求路由。桌面端、`dsh web` 分别把模型代理商写入 DSH home 下的 `profiles/desktop/cordis.patch.yml`、`profiles/web/cordis.patch.yml`。ACP 自身使用 `profiles/acp/cordis.patch.yml`，并遵循 DSH 的全局覆盖顺序。默认 home 是 `~/.dsh`，用户通过 DSH 设置的 `DSH_HOME` 同样生效。

启动时只读取两个额外 profile 的 `llm-pi-ai` 模型代理商声明。ACP 已生效的同 ID 定义优先。桌面和 Web 的同 ID 定义一致时合并，定义不一致时隔离该 ID 并在 Agent 诊断中提示。其他代理商继续可用。不同代理商下的同名模型保留各自的 ACP 选项值。缺失文件视为空，无法读取的文件仅影响该来源。其他 profile 的界面、插件和可执行表达式留在原应用中。

模型插件激活后，通过加载器上下文识别正在运行的实例，从生效配置读取代理商，并使用当前 DSH 的原生校验接口检查新增定义。更新沿用加载条目的原始配置，只替换其中的代理商映射。

模型列表与切换结果来自当前会话。对 DSH 的修改在新连接时重读，在 Agent 管理中重新诊断可刷新列表。接入层只在进程内组合配置，沿用现有 ACP 诊断快照，不引入模型配置副本、目录选择器或网络模型发现请求。

ACP 分组选项的组 ID 与名称分别保留在实时会话和 Agent 诊断投影中。不同组使用相同显示名时，选择器会同时显示组 ID，并让可见选中项与读屏名称使用同一组标识。保存和发送仍使用 Agent 宣告的选项值。

发送前应用会话模型时，若 Agent 明确确认了另一个模型，本次发送以模型不可用结束，用户消息保留供重试。该请求对应的会话选择恢复为 Agent 确认的模型，并恢复该模型记住的配置。RPC 期间保存的新选择保持有效。

### ZCode 在 Windows 上启动后端

内置 ZCode ACP 桥接器在首次设置模型或发送消息时创建 CLI 后端。Agent 诊断可以先完成桥接器握手和选项读取。验证 CLI 可用性时，需对新会话实际设置模型并完成一轮消息。

启动桥接器时，优先采用 Agent 配置或进程继承的 `ZCODE_BIN`，未指定时在子进程的 PATH 中查找 `zcode`。选中 Windows npm 启动脚本时，Maling 校验同一安装的 `zcode-community-cli` 包名与 `bin.zcode`，将实际 JS 入口通过子进程的 `ZCODE_BIN` 传给桥接器。原生可执行文件和显式自定义入口沿用所选路径。仅安装 ZCode 桌面版且 PATH 中没有 CLI 时，由桥接器发现桌面安装位置。

### Claude ACP 会话选项策略

Claude 私有会话选项经 `_meta.claudeCode.options` 下发。是否下发只看 adapter 在 `initialize` 协商的 `agentCapabilities._meta.claudeCode` 对象，不按 provider ID、显示名或启动命令推断；`claude-acp` 与用户自建的 `my-claude` 等实例共用同一 claude-agent-acp 时一致生效，未声明该扩展的 adapter 不注入任何字段。

为缓解 [#114](https://github.com/diodeme/Gold-Band/issues/114) 的后台续做与客户端 prompt 归属冲突，`session/new/load/resume/fork` 请求：

- 在 `_meta.claudeCode.options.disallowedTools` 追加 `Monitor`，幂等保留其他工具限制；在 options env 和内联 settings env 中强制 `CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=1`。adapter 以 `{...process.env, ...options.env}` 构造 SDK 环境，进程启动环境不再单独注入，防止 Claude 读取项目 settings 后覆盖。
- 未指定 `thinking` 时注入 `{"type": "adaptive", "display": "summarized"}`。新模型默认 `display=omitted`，只流出无文本的签名 thinking 块，timeline 在长时间思考期间无任何可见进度；显式 summarized 后 adapter 会转成 `agent_thought_chunk`。调用方已给出 `thinking` 时原样保留。
- 策略只合并本次请求参数，不改写已保存实例、默认模板或用户文件。
- 不新增 UI 提示或可编辑设置。已运行的会话及后台任务不追溯中断；新进程及新建/恢复的 SDK 会话应用策略。
- 该策略不是沙箱，不阻止 shell 命令手动脱离进程，也不修复 SDK 不完整流误报成功的根因。必须以隔离会话验证后台工具不可用及前台执行可用。

2026-09-07 已使用实际 Gold Band 连接入口与已安装 ACP 0.75.1 / SDK 0.3.257 / CLI 2.1.257 验证：Bash/Agent schema 移除后台参数，Monitor 不在工具列表，强行后台调用被拒绝；12 秒同步命令和同步子 agent 正常返回。模拟模型只连接本地 fixture。测试入口为 `tests/acp_claude_execution_policy.rs` 与 `scripts/diagnostics/verify-claude-background-policy.mjs`；不完整流的上游原因仍未解决。

### Level 1：基础执行能力
- `describeProvider`
- `doctor`
- `runWorker`
- 最终结果返回
- 基础 `worker-ref`

### Level 2：会话可继续能力
- `openSession`
- `buildContinueCommand`
- `supports_continue_session`
- `supports_system_prompt`
- 可继续或可打开的原始会话引用

运行时规则：
- 若 workflow edge 显式请求 `session = continue`，但 provider 不支持 continue，则应在 DSL / runtime 校验阶段直接报错
- 若 provider 不支持 `openSession`，CLI `open-session` 应明确报错，而不是静默降级为其他动作

### Level 3：ACP 会话可视化能力
- ACP session events
- ACP raw frame / raw transcript
- tool call / plan / thought / permission / terminal 等原始 agent 过程展示
- 更丰富的 provider capability 暴露
- 外部 CLI handoff

## 4. 与其他文档的关系
- [CLI 规范](../interaction/cli/cli.md)
- [Progress 规范](../interaction/progress.md)
- [Worker Invocation Contract](invocation.md)
- [Prompt Bundle 规范](prompt-bundle.md)
- [Worker Ref 规范](worker-ref.md)
- [Claude Code Provider 实现](implementations/claude-code.md)

## 5. 一句话总结

> provider adapter 的最小职责，是让 Gold Band 能描述 provider、诊断 provider、运行 worker、拿到最终结果、获取 worker reference，并在需要时继续或打开原始会话；其中 A() 归 runtime 所有，B() 归 provider implementation 所有。

## ACP 挂载边界（2026-12-24）

新建、无历史恢复及可安全抑制重放的加载共用可选 MCP 策略。严格续接固定原会话和恢复方法，成功后只发送一次业务请求。认证、断线、取消、必需工具和 Doctor 检查不走可选降级。同步外部历史的加载失败保留原错误，避免重复导入。见[挂载与历史同步](../../开发计划/acp接入/ACP会话长连接与历史同步技术方案.md)。

`session/new`、`session/resume` 和 `session/load` 的首次请求及重试都要求响应中恰有一个 `result` 或 `error` 字段。两者都缺失或同时出现时，本次挂载失败，不据此重试或发送业务消息。恢复可以显式返回 `result: {}`，新建仍需返回有效的 `sessionId`。

恢复时，若目标会话已有路由或已收到该会话的通知，`session/resume` 和 `session/load` 失败后都保留原错误。帧被丢弃、淘汰或过期不改变这一判断。成功 resume 后，在发送新消息前处理已接收的通知，恢复期间的消息、工具调用及已识别的旧流续片不得进入本回合 Timeline。
