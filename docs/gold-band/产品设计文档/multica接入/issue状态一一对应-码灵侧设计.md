# issue 状态一一对应 —— 码灵侧设计方案

- 日期：2026-11-27
- 范围：Gold Band（码灵）远程任务看板与 Multica issue 状态的一一对应改造
- 状态：已实现（M5-db，2026-11-28；验证结论见开发设计 §12.99「验证结果」）
- 参考：
  - 决策与联调全过程归档：`.claude/design/multica_issue_refactor/2026-11-27-issue状态一一对应-全过程归档.md`
  - 现有接入方案：`docs/gold-band/产品设计文档/multica接入/Multica接入方案.md`
  - 现有开发设计：`docs/gold-band/开发计划/multica接入/Multica开发设计.md`

---

## 1. 背景与目标

### 1.1 现状

码灵当前看板以 **task** 为锚：列为 `queued / running / completed / failed` 四种执行状态，卡片是远程任务。issue 状态由码灵自己写：开工时写 `in_progress`，`/complete` 成功后盲目再发一次 `PUT /api/issues/{id}` 写 `done`。

### 1.2 问题根源（设计缺陷，不是实现瑕疵）

存在两套独立演进的状态域：

| 维度 | 状态域 | 枚举 |
|---|---|---|
| 执行状态 | `agent_task_queue.status` | queued / dispatched / running / waiting_local_directory / completed / failed / cancelled / deferred |
| 需求状态 | issue category | backlog / todo / in_progress / blocked / done / cancelled |

- task 对 issue 天然多对一：dev/test 拆分、rerun、评论跟进任务都会产生新 task，**以 task 为锚永远无法与 issue 状态一一对应**。
- 写入方多头：码灵盲写 done/in_progress，服务端不做聚合与回退，多任务 issue 会被过早置 done，失败/取消后又会永久停在 in_progress。

### 1.3 改造目标

**一张卡 = 一个 Multica issue，卡落在哪一列由 issue 的 category 决定；task 降为卡片上的执行徽标；issue 状态由 Multica 服务端唯一维护，码灵对 issue 状态零写入。**

---

## 2. 总体设计

### 2.1 三条原则

1. **锚点从 task 换成 issue**：列 = 6 类 issue category（`backlog / todo / in_progress / blocked / done / cancelled`，`cancelled` 双 L）。
2. **码灵对 issue 状态彻底只读**：不提供任何人工改状态入口（无右键、无拖卡、无状态菜单），不写 done、不写 in_progress、不提供取消入口。
3. **看板只有三条更新路径**：执行待办任务、重试任务、拉取 Multica 状态（10 秒 tick / 手动刷新 / 事件驱动均走同一读取命令）。

### 2.2 状态归属总表（事件 → 谁写 → 目标状态）

| 事件 | 写入方 | 目标状态 | 说明 |
|---|---|---|---|
| start 成功 | Multica 服务端 | `in_progress` | 仅交付类任务 |
| complete（无其他非终态交付任务） | Multica 服务端 | `done` | 事务提交后独立聚合 |
| complete（另有活跃交付任务） | Multica 服务端 | 不变 | 保持 in_progress |
| fail（可重试） | Multica 服务端 | 不变 | 即将有下一轮 |
| fail（终态） | Multica 服务端 | `blocked` | 暂时语义，后续再设计 |
| 用户取消任务 | Multica 服务端 | `todo` | 回退有守卫 |
| rerun 受理 | Multica 服务端 | 仅 `done` → `todo` | 已有能力 |
| 人工在 Multica 改状态 | Multica | 任意 | LWW，不联动取消 task |
| 码灵 | —— | 不写任何 issue 状态 | 包括失败/取消收尾 |

**交付判定**：`computeTaskKind == direct`（有 issue_id，且无 chat_session_id / autopilot_run_id / trigger_comment_id）。comment、chat、autopilot、quick_create 不驱动 issue 状态；`handoff_note` 属 assign 交付（direct），驱动 done；agent→agent 子任务完成唤醒父任务是 comment 触发，不驱动。

**Multica 侧前置能力（已确认，服务端先上线）**：

- `StartTask` 成功后按交付判定写 `in_progress`（码灵停写）。
- `CompleteTask` 完成事务提交后，独立事务做 done 聚合与回退；聚合失败不使 `/complete` 失败；重复 `/complete` 保持 2xx。
- 活跃判定使用终态黑名单（`NOT IN completed/failed/cancelled`，含 `deferred`）。
- done 聚合与回退守卫只统计**非终态交付任务**：新增独立查询（如 `HasActiveDeliveryTaskForIssue`），共享 `HasActiveTaskForIssue` 只补终态黑名单，避免影响 autopilot 终态判定。
- batch-status 在原字段上追加 `issue_key / issue_title / issue_updated_at`，不改既有语义。

---

## 3. 数据模型（先定数据）

### 3.1 事实源

| 数据 | 权威来源 | 码灵角色 |
|---|---|---|
| task 执行状态 | 本地 active_runs + server pending + 本地终态历史 | 执行事实，不写 issue |
| issue category / key / title / updated_at | Multica `batch-status` | 只读镜像，按需读取 |
| issue 自定义状态名 | `issue_status_name` | 只读展示 |

**不新增持久字段、不新增 issue 状态缓存。** 删除 `RemoteCompletedTask.issue_status_category / issue_status_name`：issue 状态只在看板读取时从 Multica 取，本地存一份就会成为第二个事实源并再次漂移。

### 3.2 看板 DTO（Rust 生成，前端只渲染）

```rust
RemoteIssueBoardVm {
    source, workspaces, last_active_workspace_id, connected,
    boards_by_workspace: BTreeMap<String, RemoteWorkspaceBoardVm>,
}

RemoteWorkspaceBoardVm {
    sync_complete: bool,               // 本轮 pending + batch 是否全部成功
    issues: Vec<RemoteIssueVm>,        // 按 issue 聚合，updated_at 倒序
    direct_tasks: Vec<RemoteTaskVm>,   // 无 issue_ref 的任务
}

RemoteIssueVm {
    issue_id, issue_key?, title, status_category?,
    status_name?, updated_at?, kind?,
    tasks: Vec<RemoteTaskVm>,
    dpms_link_pending: bool,
}
```

### 3.3 task 行合并规则（沿用现有）

1. running > pending > terminal（按 `remote_task_id` 去重，同一任务只出现一次）。
2. 终态行仍经 `filter_rerun_retired_terminal` 血缘过滤（rerun 后源行退场）。
3. 终态行 status 仍为 `completed | failed`；远程取消/删除不产生本地终态行。

### 3.4 issue 聚合规则

- 同一 `(workspace_id, issue_id)` 只生成一张卡；`issue_ref` 仍是 task 与 issue 的关联。
- `title`：`issue_title` 优先 → 缺失回退卡内最新 task title → `issue_key` → `issue_id`。
- `kind`：优先取 active/queued task 的 kind。
- `tasks` 顺序固定：running → queued → 终态（`completed_at` 倒序）；前端据此取「主 task」。
- `dpms_link_pending`：卡内任一 task 为 true 即 true。
- 卡片排序：`issue_updated_at` 倒序；缺失回退卡内最新 `last_activity_at`。

### 3.5 batch 合并与省略语义

1. 只对**有 issue_ref 的 task id** 调 `POST /api/daemon/tasks/batch-status`，分批 ≤ 500（沿用 `BATCH_STATUS_MAX_IDS`）；direct 任务不发送。
2. 每行按 `task_id` 合并 `issue_key / issue_title / issue_status_category / issue_status_name / issue_updated_at`。
3. `sync_complete == true` 但某个 issue-bound task id 缺席 = 任务已删除/不存在 → **每次投影都过滤掉该行**，不渲染对应卡片。本地终态历史保留（会话可直达），但不参与看板。
4. `sync_complete == false`（旧服务端 404 / 网络失败 / 某 workspace pending 失败）：
   - 已有成功快照：按 workspace 保留上一轮整表，不降级、不淘汰、不跳列；顶部一行轻量「状态同步暂不可用」，下一 tick 重试。
   - 冷启动即失败：不出半成品看板，显示连接/服务端版本错误 + 重试入口。
5. **不设「状态未同步」列或分区，也不显示未识别计数**——列必须严格等于 6 类，否则会被用户当成第 7 种状态。

### 3.6 闭集外 category：接口未对齐，按缺陷处理

成功同步时 `issue_status_category` 必须是 6 类之一。缺失或闭集外说明**接口契约没有对齐，是 bug 不是特性**，应修服务端或客户端对接。

- 该卡不渲染：不猜列、不落「直接任务」区、不显示任何提示或计数；
- 后端 `warn!` 记录 issue id / task id / 原始值，作为缺陷定位信号；
- 不新增列、分区或 UI 出口；联调与接口测试负责保证正常服务端不产生此情况。

---

## 4. 生命周期、边界与竞态

1. **远程取消/失败/删除**：`detect_cancelled_active_runs` / 404 → 只作废本地 run（teardown）→ emit 刷新。**不写本地终态历史、不做 DPMS 回写**：任务已终结或删除，事后补写没有意义；卡片随之从看板消失（符合两侧同步口径），本地会话保留可从会话列表直达。
2. **本地停止但进程存活**：远端 running 保持 running（`FailStaleTasks` 不杀在线且心跳新鲜的 running），该 issue 停留 `in_progress`，并会阻塞后续 done 聚合。产品已接受，无提示、无恢复入口；终结方式是「在 Multica 取消任务」或「继续会话完成」，改 issue 状态不会终止它。
3. **关进程/关机**：心跳停止 → sweeper 判失败 → 服务端回退 `blocked`；本地终态历史正常写入，卡片保留。
4. **rerun**：仍按 task id 调 server；202 后删除源终态行并刷新；服务端负责 `done → todo`，随后 `StartTask` 写 `in_progress`。
5. **刷新竞态**：读命令最多 1 in-flight + 1 pending；下发结果携带 generation（或页面侧 ref 自增），迟到响应不得覆盖新快照。
6. **删除旧入口**：不保留「取消 running 任务」入口、不保留 issue 状态写接口、不做 `canceled/cancelled` 双拼写兼容、不为旧数据加兼容层。

---

## 5. 接口变更

| 接口 | 处置 |
|---|---|
| `get_remote_tasks` + `RemoteConversationSidebarVm` | **替换**为 `get_remote_issue_board` + `RemoteIssueBoardVm`（唯一消费方是远程任务管理页） |
| `reconcile_remote_task_statuses` | **删除**（批状态与对账合并进看板读取） |
| `cancel_remote_task` | **删除**（命令、IPC 注册、前端 API、按钮、文案、测试） |
| `update_issue_status`（client） | **删除**（码灵不再写 issue 状态） |
| `MULTICA_ISSUE_DONE_STATUS` / `MULTICA_ISSUE_IN_PROGRESS_STATUS` | **删除** |
| `POST /api/daemon/tasks/batch-status` | 只使用；`TaskIssueStatus` 追加 `issue_key / issue_title / issue_updated_at`（`#[serde(default)]`） |
| Multica daemon 接口 | 不新增、不改现有语义 |

`get_remote_issue_board` 内部流程：

```
读本地 state（一次）
→ 取 active_runs / runtime id（一次锁）
→ 仅拉当前 workspace 的 pending；缺少 runtime 或读取失败不等于空队列
→ 去重该 workspace 的 issue-bound task ids
→ 按需 batch-status（≤500/批，无 ID 不请求）
→ 用已完整取得的输入构建当前工作区板面；读取不完整时标明未同步
```

---

## 6. 后端改动

| 文件 | 改动 |
|---|---|
| `src-tauri/src/multica/bridge.rs` | 删除 `complete_with_issue_done` 内的 done PUT，函数改名 `complete_remote_task`；删除 `apply_reconciled_issue_status` 及测试；`finalize_terminal` 不变（本地正常完成/失败路径）；远程终态只走 teardown |
| `src-tauri/src/multica/commands.rs` | 删除 `mark_issue_in_progress` 及 4 个调用点；删除 `cancel_remote_task`、`reconcile_remote_task_statuses`；新增 `get_remote_issue_board`；删除断言旧常量的测试 |
| `src-tauri/src/multica/client.rs` | `TaskIssueStatus` 追加 3 字段；删除 `update_issue_status` 与两个状态常量及测试；`complete_task` / `fail_task` / `rerun` / `batch_task_statuses` 不动（completion_output 400 降级重发链路不变） |
| `src-tauri/src/multica/vm.rs` | `RemoteTaskVm` 删除 issue 状态字段；`RemoteConversationSidebarVm` 改为 `RemoteIssueBoardVm` |
| `src-tauri/src/multica/board.rs`（新增） | 纯函数 `build_issue_board(...)`：聚合、合并、省略过滤、缺失回退、闭集外丢弃 |
| `src-tauri/src/multica/loop_.rs` | 取消/404 检测只 teardown；不写终态历史、不触发 DPMS 回写 |
| `src/config/mod.rs` | `RemoteCompletedTask` 删除 issue 状态字段；status 仍为 `completed \| failed` |
| `src-tauri/src/main.rs` | 命令注册删 2 加 1 |

---

## 7. 前端改动

### 7.1 API 与类型

- 删除 `cancelRemoteTask`（api.ts / client.ts / desktop.ts / browser.ts 桩）与 `reconcileRemoteTaskStatuses`。
- `getRemoteTasks` → `getRemoteIssueBoard`；browser 桩返回空 board（`connected: false`）。
- 新增 `RemoteIssueBoardVm / RemoteWorkspaceBoardVm / RemoteIssueVm` 类型。

### 7.2 `RemoteTaskBoard`（重写为纯展示组件）

- 列 = 6 类 issue category，每列 tone + i18n 文案；**呈现层渲染 5 列（内网初测定版）**：`backlog`（待办池 = 未排期）对码灵没有执行决策意义，该列不渲染、backlog 卡不展示（issue 进入 `todo` 起可见）。数据闭集仍为 6 类（`bucketIssuesByCategory` 6 桶，服务端 category 语义不变）。
- 卡片 = issue：key + 标题（截断 + 溢出 tooltip）、kind、主 task 状态徽标、DPMS、就绪、rerun 血缘、任务数 `+N`、更新时间。
- 卡内布局防溢出：徽标行 `flex-wrap`（徽标集合无上界，窄列折行而非溢出）、issue key `max-w-[45%] truncate`；时间两段式（见下）。
- 卡内时间两段式（内网初测反馈）：日期段恒显；时钟段挂在卡片内容容器（`@container`）做 CSS 容器查询——容器 ≥264px 显示完整时间，更窄只显示日期（无 JS 测量、无重渲染）；悬停 Tooltip 给完整本地时间。
- 列内分批呈现（内网初测反馈）：每列首屏 10 张（`COLUMN_PAGE_SIZE`），列底「加载更多（剩 N）」再放一批；列头计数始终是总量。纯渲染窗口——数据仍一次全量返回（每 workspace 卡数有界），不引入后端分页；10 秒 刷新重渲染不折叠已展开的列，切换 workspace 由容器 `key` 重挂重置。
- 列头吸顶（内网二测反馈；三测修正穿模）：列头「标题 + 数量」行 `sticky top-0`，随页面滚动固定在滚动区顶部、主题背景遮罩滚过的卡片；滚过看板后列头随板面离场，直接任务区标题同款吸顶接棒。纯 CSS 合成器路径，无 JS 滚动监听。**顶部留白归 header 自带**（`pt-6 xl:pt-7`）：sticky 吸附在滚动区内容顶边、裁剪在 padding box 顶边，页面滚动容器不得带顶部 padding（`px/pb` only），否则其间泳道会让卡片从列头上方穿出（内网三测实测）；容器内非看板状态（loading / 冷启动错误 / 未连接 / 无工作空间 / 板缺失）各自 `pt-13 pb-8 xl:pt-14` 补回等量留白。
- 操作：执行（卡内 queued task，且 issue category = todo）/ 重新执行（无 active 且最新终态）/ 移出列表 / 卡片主体点击跳转会话（目标选择见下）。
- **不提供任何改 issue 状态的入口**（无右键、无拖卡、无状态菜单）。
- 同步失败 → 顶部一行「状态同步暂不可用」，板面保留上一轮；闭集外卡不渲染，不出提示、不计数。
- 直接任务区：5 列下方独立分区，仅非空时展示，沿用 task 卡片动作（执行 / 移出 / 回看；无 issue 时无 rerun）。
- 纯函数并单测：`bucketIssuesByCategory`、`pickPrimaryTask`、`canRerunIssueCard`、`pickLatestTerminalTask`、`canRemoveIssueCard`、`pickExecutableTask`、`pickLocalRunTarget`。

**rerun 门控**：无 queued/running task 且 category ∈ `{backlog, todo, done, blocked, cancelled}` 才给入口（backlog 卡不渲染但门控集合含 backlog，保持与数据闭集一致）；`in_progress` 不给（他端执行，或本地已停但远端仍 running）。

**执行门控（内网二测定版）**：`EXECUTABLE_ISSUE_CATEGORIES = {todo}`——执行按钮额外要求 issue category = todo。码灵执行会把 issue 写回 `in_progress`（服务端在 start 时流转），若 issue 已被 multica 手工/他端挪离 todo，本地执行会覆盖远端流转，因此该卡不给执行入口；卡内存在 running task 时同样不给（防重复执行）。与 rerun 门控对称：闭集常量导出 + 纯函数 `pickExecutableTask` 真值表单测固化。

**跳转目标（内网二测定版）**：卡片主体点击的会话跳转目标由 `pickLocalRunTarget` 决定——优先卡内带本地链接（project/local task/run 三元组齐全）的 running run（进行中看现场），否则最新带本地链接的终态 run（回看）。修复了码灵启动的任务进入进行中后点击无跳转、终态才可跳的缺口；远端执行（无本地链接）的卡不提供跳转。

**移出语义**：卡内全终态时，一次提交点击时的 workspace ID、issue ID 和卡上所有 remote task ID。后端在一次 `with_state` 中只删除同时匹配三者的本地终态历史；有变化才广播一次，重复移出不广播。不删本地会话，也不影响未列在卡上的记录。提交期间若同一 issue 出现新任务，成功回包不得按 issue ID 隐藏新卡；若当前卡同时含有已提交和新增的任务，重读权威看板，以返回结果重算卡片。含 queued/running task 的卡只在当前视图隐藏，刷新恢复，不删其中的终态历史。direct task 沿用原单任务行为。

### 7.3 `RemoteTaskManagementPage`

- 数据流：页面可见时每 10 秒读取当前工作区的看板；手动刷新与任务更新事件沿用同一刷新入口。相同目标的在途刷新合并；切换后的读取不等待旧目标，迟到结果不得覆盖当前工作区。
- 成功快照整表替换；`sync_complete=false` 按 workspace 保留上一轮成功快照并提示；冷启动失败显示错误 + 重试。
- 删除 `handleCancel`、cancel 按钮、`reconcileRemoteTaskStatuses` 调用。
- **顶部工具条（内网初测定版，原底部 footer 上移）**：板面上方一行，受 `source === 'multica' && connected` 门控——左侧工作空间 Popover picker（内嵌添加/移除）+ kind 过滤 + 搜索，右侧账号标识 + 平台跳转（`multicaAppUrl` 未配置不渲染）+ 手动刷新。底部不再有 footer。
- 过滤：kind 过滤按 `card.kind`；搜索匹配 issue title/key + 卡内 task title。
- 切换工作区即读取新目标，不预取其他工作区的板面；`<RemoteTaskBoard key={workspace}>` 重挂以重置列内分批呈现状态。

### 7.4 文案（7 种语言）

- 新增 6 个 issue category 列文案（含 `blocked` / `cancelled` 双 L）、「直接任务」「状态同步暂不可用」。
- 删除 `cancelTask` 及取消相关 tooltip。
- `issueStatus` 旧 2 项改为 6 列文案真源，避免与列头分叉。
- 新增 `remote.taskManagement.column.loadMore`（「加载更多（剩 {{count}}）」，7 语言对齐）。

---

## 8. 历史功能保障（不改实现，必须回归）

| 功能 | 本次风险 | 验收点 |
|---|---|---|
| completion_output 提取/门控 | 停写 done 不影响提取；complete 事务变化可能影响 400 | 正常块、无块扣留、workflow designated 剥离、超长 400 降级重发 |
| completion_output 写序与迟到补写 | 迟到补写只写 output，不能被新逻辑污染 | 首 run 无块 done 后追问补写仍成功且不拉回状态 |
| DPMS 故事回写 | 本地完成/失败路径不动；远程终态路径不做回写 | 本地完成、失败仍回写；远程取消/删除不产生回写 |
| rerun | 服务端 done→todo；本地血缘退场、源终态行删除 | 202 幂等、源行退场、他端 rerun 排空、卡片不出现重复执行条目 |
| 远程取消检测 | 取消入口移除后仍需作废本地 run | 不重复 fail、不误杀、卡片随任务消失、会话保留 |
| pending 合并/优先级 | 改为 issue 卡分组后排序与去重 | running > pending > terminal 仍成立；同 issue 多 task 选代表行 |
| 终态历史 50 上限/持久化 | issue 卡存活边界 | 淘汰最旧行后卡消失；同步缺席即隐藏 |
| 附件下载 | 不动 | claim/detail 附件仍可下 |
| 续跑字段（parent_task_id / prior_session_id / parent_output） | 不动 | 断点续跑、父输出注入仍工作 |
| 直接任务（非 issue） | 保留独立区 | 执行/移出/回看行为不变 |
| 旧服务端降级 | 新字段/端点缺失 | 不崩、不白屏、不丢任务 |

---

## 9. 测试与验收

### 9.1 Rust（接口层）

`board.rs` 纯函数：

1. 同 issue 多 task 聚合成一张卡；task 顺序 running → queued → 终态倒序。
2. 无 issue_ref → `direct_tasks`。
3. `sync_complete=true` 时缺席 task 过滤；全部缺席则卡片消失。
4. `sync_complete=false` 时不构建新板（沿用上一轮），任务保留、不淘汰。
5. `issue_key / title / updated_at` 缺失回退（title → task title → key → id）。
6. 跨 workspace 同 issue_id 不串卡。
7. 卡片按 updated_at 倒序（缺失回退 last_activity_at）。
8. 闭集外 / 缺失 category 的卡不进入 `issues`，无任何 UI 出口。

其它：

- `TaskIssueStatus` 解析新增 3 字段（缺字段不阻断）。
- 远程取消/删除检测只做 teardown：不写终态历史、不触发 DPMS 回写。
- 既有完成链路回归：yaml 400 降级重发、rerun 血缘过滤、terminal cap、DPMS 快照解析测试保持通过。

### 9.2 前端

- 页面快照策略：成功整表替换并淘汰缺席；失败按 workspace 保留上一轮（不降级/不淘汰/不跳列）；冷启动失败不显示半成品。
- 分桶：6 category 各入列；闭集外不渲染且无提示出口；空输入。
- rerun 门控真值表（blocked / cancelled / in_progress / 有 active task）。
- 移出：全终态卡一次删除，卡外、其他 issue 或其他 workspace 的记录不变；重复操作不广播；含 active 的卡仅隐藏。
- 卡片主 task / 可用动作映射。
- 页面：取消入口不存在、10 秒 刷新单飞、搜索/类型过滤作用于卡片。
- i18n parity（7 语言键齐平）。

### 9.3 集成/手工验收

- 交付任务 start → `in_progress`、complete → `done` 由服务端完成（抓包确认码灵无 issue 写入）。
- comment 任务完成不置 done、不造成永久 in_progress。
- 多任务 issue：A 完成后仍有 B → 卡不置 done；B 完成 → done。
- 远程网页取消 running 任务 → 本地 teardown、卡片随任务消失、无终态历史、无 DPMS 更新、会话保留。
- 远程删除 issue/task → 卡片消失；本地会话保留。
- 关闭进程 → sweeper → `blocked`；重开应用卡片仍在。
- 本地停止但进程存活 → 卡片停留 in_progress（记录为已知行为）。
- 旧服务端：保留上一轮快照并提示同步暂不可用；冷启动显示连接/版本错误。

---

## 10. 发布顺序与风险

1. **Multica 服务端先上线**（聚合、回退、终态黑名单、交付过滤、batch 字段）。
2. **码灵新版随后发**（停写、去取消入口、看板 issue 化）。
3. 过渡窗口：老码灵仍会对任何 issue 绑定任务盲写 done，多任务场景聚合会被破坏——已接受，靠灰度快速缩短。
4. 回滚：旧版码灵会恢复写 done 与取消入口，与服务端聚合冲突；灰度窗口内不与旧版混跑。

---

## 11. 文档同步

实现落地时同步维护：

- `docs/gold-band/产品设计文档/multica接入/Multica接入方案.md`：看板锚点、状态归属、取消入口移除、batch 字段与省略语义、同步失败保留快照、闭集外状态按缺陷处理且不展示。
- `docs/gold-band/开发计划/multica接入/Multica开发设计.md`：接口替换、后端/前端步骤、测试与上线顺序。
- 本设计文档：决策变化时更新 §12。

---

## 12. 已确认的决策记录

| # | 决策 | 结论 |
|---|---|---|
| 1 | 码灵是否支持人工改 issue 状态 | 不支持：无右键/拖卡/菜单，看板只由执行、重试、拉取三条路径更新 |
| 2 | 远程取消/删除后的本地收尾 | 卡片从看板消失、本地会话保留；不写终态历史、不做 DPMS 回写 |
| 3 | 闭集外 / 缺失 category | 按接口未对齐的 bug 处理；该类卡不展示，后端 `warn!` 留痕，不出提示/计数 |
| 4 | 同步整体失败 | 保留上一轮成功快照 + 轻量提示；冷启动失败显示连接/版本错误；无「状态未同步」列 |
| 5 | 本地停止但进程存活 | 远端保持 running，产品接受，不提示；终结方式为在 Multica 取消或继续会话完成 |
| 6 | 码灵拉取范围 | 不变：仅拉到分配给码灵智能体的任务；不新增 issue 列表接口 |

---

## 13. 自评审

### 13.1 过度设计评审

- issue 卡是**读侧投影**，不新增 aggregate、持久字段或跨层 identity；canonical 仍是 task 执行事实 + Multica issue 状态。
- 不新增接口：直接替换唯一消费方的读命令，同时删除对账、取消两条旧命令，净减少命令数。
- 不复刻 issue 状态缓存：本地多一份状态必然与 Multica 漂移，违背一一对应目标。
- 无「未知状态」兜底体系：只保留一行异常提示给「整轮同步失败」，异常 category 直接不展示，不做第 7 列/分区/计数。

### 13.2 性能影响评审

- 数据规模：pending 为 agent 队列（小）+ active（小）+ 终态历史（每 workspace 有界）+ issue 聚合（≤ task 数）。
- 调用：每次读板仅对所选且已注册的工作区取一次 pending；状态查询按该工作区去重后的任务 ID 分批（≤500/批，无 ID 不请求）。其他工作区不产生看板 HTTP。
- 刷新：10 秒 + 事件 + 手动，单飞 + 合并，页面不可见不刷新。
- 渲染：卡片数 = issue 数（≤ task 数），分桶 O(n log n)；不引入全量历史、N+1 或详情预取。
- 成本边界：10 秒周期提高可见页读取频率，但单次只查选中工作区；总网络负载仍取决于活跃客户端数与该工作区任务量，本地浏览器验收不代表内网压测。
