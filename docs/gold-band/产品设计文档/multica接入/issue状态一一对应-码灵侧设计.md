# 码灵需求看板：Issue 镜像与执行契约

## 当前范围（2026-12-21）

本分支暂保留工作区 Issue 镜像与本地会话、历史链接。下文的旧任务查询、预填、重跑、领取、启动与收尾均已退出，不是备用执行路径。正式任务身份、授权和交付以[云端工作流与任务交付](云端工作流与任务交付.md)为准。

## 历史契约：工作区看板的 issue 镜像与执行（2026-12-14）

**真实内网未验证。** 客户端镜像所选工作区 `scope=maling` 返回的 issue；服务端如何按指派或 daemon 身份筛选，待内网确认。客户端不按用户名、本机 task 或历史过滤。客户端按 issue 类别决定卡片是否可见，再结合真实 task 判定可用动作；有 task 不代表卡一定显示或可以执行。

### 本机镜像

- `get_remote_issue_board` 唯一远端来源是 `GET /api/daemon/workspaces/{workspaceId}/board?scope=maling&limit=200`。工作区使用编码后的远端绑定 ID，不是本地 `project_id`。服务端返回 `issues=[]`、`total=0`、`next_cursor=null` 时即发布完整空板，不重试全量。
- 服务端按不可变唯一 ID 升序枚举。首请求不带 cursor，续页始终保留 `scope=maling&limit=200` 并追加上一页的 `next_cursor`。每页至多 200 条；**仅 `next_cursor=null` 为末页**，短页或已达到 `total` 不能结束遍历。重复 ID、游标不推进、缺必需字段、非末页为空都使整轮作废。
- **部署门槛：** 确认内网版本支持 `scope=maling`。`ba9397e0` 是原 `scope=mine` 的版本门槛，不能证明支持新值。响应没有证明范围的字段。上线前用同一工作区的两台测试机器比对 ID 集合，而非只检查 HTTP 成功。最新服务契约指定与心跳相同的 daemon token（`mdt_`）；当前码灵复用登录取得的 Bearer，与心跳同源，尚未验证服务端能用它识别本机。不得以改前缀、改用任务令牌 `mat_` 或客户端过滤作替代。
- 各页暂存，只有全轮成功且连接绑定、空间、选择代次均未变化才一次发布；只有完整成功的空板才能清空。失败从第一页重读，冷启动给出失败和重试，不显示半板。授权仍有效的超时或 5xx 可展示上次完整板并标陈旧；401 进入鉴权恢复。404 可能是撤权、资源不存在或路由未部署：隔离该空间旧板，不展示旧标题/指派，不允许依赖该空间授权的动作，不清其他空间、不判 PAT 全局失效，也不降级。解绑或退出清理对应板与操作权限。
- keyset 不等于单时刻快照。前页删除、移列不应跳过持续存在的卡；游标前新增、已读行更新/删除可在下一完整轮才可见。双方对账以变更停止后的完整轮为准。
- `issue_id` 在绑定及远端工作区内唯一标识卡；`issue_key/title` 展示与搜索。`status_category` 决定列：只展示 `todo / in_progress / done / blocked / cancelled` 五列。`backlog`、`in_review` 无条件隐藏，即使有关联 queued、运行中或历史 task，也不显示卡、不计入可见列计数、不改列或转入直接任务区。真实评审卡没有另一份投影；未知类别只留诊断。内置状态按 `status` 本地化，自定义状态用 `status_name`；保留 `issue_kind`（dev/test/空）。只有 `assignee_type=agent` 时隐藏指派文案；其他指派文案和徽标照旧，`assignee_type/name` 仍是远端事实，不从姓名或显示文案推断重跑资格。列内按 Multica `position`，不按枚举 ID、`updated_at` 或就绪程度。响应外层为 `{issues, total, next_cursor}`。客户端按 `position` 升序、同值以 issue ID 打破平局；分页 ID 升序不证明网页也以 ID 打破平局。须以脱敏响应核对字段类型和可空性，以含同位次的网页顺序核对排序。
- 进入页面、切空间、手动刷新、任务事件、恢复前台及前台每 10 秒触发；同域一轮在途，触发合并为至多一次补读。隐藏或未选空间不轮询；A→B→A、重登录的旧响应均不可覆盖新板。保留筛选、列内窗口和刷新前滚动位置；issue 卡不提供本地移出，不以本地 task 数或重跑血缘决定展示。

远程停止后，服务端回 todo 就保留在 todo；终态失败进入 blocked、人工取消进入 cancelled 时按列展示。完整轮确认 issue 缺席时才从镜像中移除；若仍在响应中但进入隐藏类别，只从可见板面移除，不因本机执行停止而删卡。

### 开工、重新执行与直接任务

| 用户意图 | 准入与效果 |
| --- | --- |
| 执行已有 task | 独立批量读当前绑定/workspace/runtime 的 pending 与本机在飞摘要，按 issue ID 关联。`done` 不提供执行旧 task 的入口，即便它仍是 `queued`。其余已知类别维持原执行规则，卡片是否显示不参与 IPC 资格判定：须有当前 runtime 的原始 `queued` 且无在飞冲突，不以指派名或历史为门槛。dev 不加父任务约束；有父 dev 的 test 沿用就绪展示：`is_ready=true` 显示「已就绪」，false 或缺失不显示正向徽标。该值不禁执行、不改排序。点执行只读 requirement、预填；发送才对所选 `remoteTaskId` claim/start。预填和发送两处均须复核原绑定代次、远端 workspace、issue 类别及原 task 的身份和执行资格。若已转 `done`、原 task 被替换或换绑，应停止该次操作并要求重选；旧草稿不得按 issue ID 静默改用新 task。换本地执行项目不等于换绑。 |
| 已领取或运行 | `dispatched` 即已占用，即使本机 run 尚未登记也不可执行或重跑；release 后须重新观察到 queued。running 仅提供真实本地 locator 对应的会话操作。 |
| 重新执行 issue | 须有新鲜板面与执行摘要，且直接指派 Agent（`assignee_type=agent`）。`todo` 卡只按资格显示「执行」：优先准备已有的本机可领 task（零次 rerun）；确认没有可领 task 且符合派发条件，才由同一按钮提交一次 issue rerun。两种资格均不具备则不显示该按钮。`done/blocked/cancelled` 符合重跑资格时显示「重新执行」。一般派发条件是没有 queued/dispatched/running，无需旧 task 或会话。这四列不是底层准入全集；`backlog` 没有看板入口，但直接指派 Agent 的空闲 backlog issue 保留原有 rerun 准入。**只有 `done` 允许 queued-only 例外**：该 issue 的活动 task 全为未领取的 `queued` 时，可请求服务端替换未领取任务，而非执行旧 task。只要有 `dispatched` 或 `running` 就不允许替换或抢占。`in_progress` 不提供重跑。成员、squad、未指派、未知类型、只读、资格未知、陈旧或提交在途均不可重跑。 |
| 无 issue 的直接任务 | 独立区按自身读取结果预填、执行、回看和本地移出，不调 issue rerun。授权有效时，board 故障不遮直接任务；陈旧卡上已有 task 须重新核验真实归属及资格才能执行。pending 故障不清板，也不凭旧资格重跑。任何一侧都不能绕过鉴权或撤权。 |

草稿绑定原 task 和它的原始归属：指定 issue ID，或明确为 direct（无 issue）。即使 task ID 未变，只要归属从 I1 变为 I2、I1 变为 direct，或 direct 变为有关联的 issue，都须停止预填或发送，不能顺势切换执行路径。该保护只能核对本进程所见的同代身份；若服务端跨进程仍返回身份一致但已过时的结果，客户端不能凭此识别或阻止，最终由服务端裁定。

关联 issue 的执行动作复用 `POST /api/daemon/tasks/batch-status`：预填前、发送前各至多一次，`task_ids` 只传原 `remoteTaskId`。在原授权作用域下，须唯一匹配 `task_id`、`issue_id`，且 `task_status=queued`、`issue_status_category` 可识别且不是 `done`。`backlog` 和 `in_review` 仅隐藏看板入口，不是 IPC 的执行禁令。预填期间或发送前若仅转入这两类，原 task 仍符合执行资格就沿用原 task，不因卡片消失而拒绝草稿。缺行、字段不全、归属不符或请求失败都不能据此放行，也不改领同 issue 的另一条 task。部署前须用实际 daemon 凭证确认此端点对**尚未领取**的本机 queued task 也返回这些当前字段；HTTP 200 空数组不算支持。读板、周期刷新、历史回看以及无 issue 的直接任务不为此调用该端点。

`rerun_remote_issue` 在桌面命令层核验原绑定、当前远端 workspace 和 issue locator；同一 PAT 能访问两个空间，不代表旧卡仍是用户的选择。只发 `POST /api/daemon/issues/{issueId}/rerun` + daemon Bearer PAT，不附 workspace 路径、查询或请求头。按书面契约，服务端由 issue 反查 workspace 并验权（不可访问 404，非 Agent 400），按**当前指派 Agent**入队；`done/blocked/cancelled` 先回内置 `todo`。**202 只表示请求受理**，不能据此认定旧 task 已替换、新 task 已领取或会话已启动。若领取与重跑并发，服务端按处理时的真实状态裁定；客户端不先取消旧 task，不以本地检查承诺替换成功。看板及列位仍以 board 读取为准，不用响应体造卡或改列。

点「执行」或「重新执行」一次即进入会话准备页，不必等任务回到待办列再点。已有可领 task 时沿用其 ID；新派发时**只用本次 202 返回的真实新 task ID 关联本次准备**。派发回执与准备中的草稿均关联**提交时的本机 runtime**，不是回包时或发送时碰巧选中的 runtime。准备与发送分别复核原授权、绑定代次、远端 workspace、runtime、issue 和 task；同一绑定代次内换了 runtime，即使新 runtime 也列出同一 ID，仍不得就绪或 claim。响应里的 `queued` 不是领取凭证：只有提交后的本机 pending 精确命中该 ID 且复核可领才允许发送；用户发送时复核通过、claim 成功才 start。

- **已受理且有目标：** 若该 ID 尚未出现在本机 pending，准备页可见时在截止时间内只读复查原 runtime 的执行摘要，不靠全板刷新驱动。到期仍未命中，提示已受理但未确认本机可领；停止复查，不领取同 issue 的其他 task。
- **无法确认目标：** 收到 202 但空体、缺 ID、返回已知待替换旧 ID 或 issue 不符，是「已受理，但无法关联」；POST 超时且未收到可判定的响应，是「是否受理未知」。明确拒绝则提示拒绝。这些情况均不猜任务、不放行、不自动重派。
- **取消或切走：** 取消只退出本次准备，不撤销已提交派发，不领取或释放远端 task，也不清空或改写普通草稿、不切换工作区。换绑、撤权、取消或新草稿取代旧准备后，迟到的回执、pending 或预填结果都不能覆盖当前草稿、抢回焦点或打开旧会话。

此 POST **非幂等**。命令层在发送前按绑定/workspace/issue 占位，跨重挂、双击和键盘连发保护同一次请求；202、超时或响应不明都不自动重发。只有 POST 结束后发起的同域读取可作复核，迟到旧 GET 不解锁；复核失败可重读，区分已受理与结果未知。他端领取或执行不会使本机准备就绪。只有用户明确发起且仍符合资格的另一次派发才是新提交；不承诺跨客户端恰好一次。

### 本轮的开工回执、历史与刷新

- 用户发送并成功开工后，回执只依赖已启动会话的 project/task/run locator。会话详情另读；详情失败时保留定位，允许重试**读取**，不提示重发 requirement，也不再次 claim/start。
- 执行资格取当前 runtime 的 live/pending；本机终态历史独立加载，只服务回看。历史慢或损坏不阻塞已确认的 queued 开工；缺少当前执行事实时，不靠历史放行。卡片的 DPMS 待关联提示只取该 issue 当前非终态 task 的值，不继承旧终态标记；附件语义不变。
- `/start` 响应丢失，但同一 task 的 `/status` 返回 `completed`：它已开工并完成，返回原本地会话定位，不 release/fail。若两次响应均未知，沿用 §12.24 的 `fail(timeout)` 最佳努力补偿及本地 teardown，返回结构化“不确定”与已知本地定位，不承诺补偿成功。界面清理原远程草稿，只打开本地记录并提示不要重发；不回退为创建普通会话。补偿结束后再核验原绑定；已失去访问资格时不返回定位，只清理原草稿并提示不要重发，不向新绑定打开旧会话。
- 节点、回合和 run 终态的生命周期事件须以完整 `project/task/run` 唯一定位在飞执行，不能因两个项目的 task/run 同号而串写。DPMS 每次发送（含网络重试）前核对 run，已移除或替换不发；在途 HTTP 无法撤回，迟到响应不记到后继。仅 claim 或成功回传能确认 story ID；409 表示本次请求不能更新关联，单独记住被拒的请求体以免重发，不把候选数字当确认值。空闲前台 tick 只采样板面与 live，不反复扫描本地终态历史文件。
- 用户移出无 issue 的终态直接任务，只针对点选的那条本地历史：在 `state.json` 同次读改写中比对绑定及 workspace、远端 task ID 和本地 project/task/run。原行已消失或同一远端 ID 已换成另一条执行，不删替换行，页面仅隐藏原先所见的行。锁暂忙提示稍后重试，不误报换绑或离线。实际删除后，相关管理页只刷新一次历史，不重读板面或 live；其他订阅者仍可收到变更通知。
- 重跑的完成事件与提交方 `finally` 合用同一轮提交后复核，不重复翻整板。若请求作用域或绑定已失效，当前页返回后在发下一页之前终止；不是仅在旧轮全部读完后丢弃结果。

### 替换边界

新版不双读、不回退 task-rerun，不按血缘排空旧行，也不因 issue 删除、移列、重跑而删除会话或执行历史。保留原有 claim/start/complete/fail、附件、取消时本地 teardown、续跑索引、历史上限及上报权限清理；不写 issue 状态。DPMS 迟到回调仍独立跟踪。旧 EXE 仍走旧端点、可能漏卡；按书面答复旧 task-rerun 也应对上述三类终态先回 todo，响应体及实际开工仍须独立联调。

### 重跑后哪个结果算本次交付（建议 Multica 确认，未部署验证）

一次 issue 可先后对应 T1、T2。T2 入队取代 T1 后，T1 会话仍可查看和追问，但其输出不应成为 T2 的交付。即使两次均为 `done`、结果都为空或正文相同，执行代次也不同（ABA）。重新入队并不表示已有新产物；建议新结果未到时标为待交付，若保留上一轮结果应注明来源，下游不能把它当作本轮输入。

- **现有写通道：** 成功的 `POST /api/daemon/tasks/{tid}/complete` 可携带 `completion_output`；阶段快照和终态后追问使用俗称“PATCH”的字段补写，线上方法为 `PUT /api/issues/{id}`，只传 `completion_output`，不带 `status` 或 producing task。保留本机历史是为了回看，不是远端写权限。只查本地最新历史、先 GET 再 PUT、同机顺序发送，都无法拦住另一客户端在检查和写入之间重跑。
- **本轮码灵实施边界：** 迟到补写按事件中完整的本地 `project_id/task_id/run_id` 找唯一匹配历史；仅匹配项为 `completed`、关联的 issue ID 非空且提取到交付块才发送。缺任一来源、未命中或多条命中均不写。属于原来同一个 run 的追问可正常补交；不按本机哪个 run 最新来猜远端当前代次。准确知道“谁产生了结果”不等于知道“现在还能写”。
- **推荐契约：** 新旧重跑入口及其他创建后继的入口在同一 issue 下切换权威当前执行。优先复用服务端唯一且不复用的 task ID；若同一 ID 可再执行，则由服务端区分执行代次。对 `/complete` 所携带的结果、阶段快照、迟到修订均在写入事务内核验鉴权、workspace/issue 归属和 producing task 是否仍为当前代。过期写不改变当前交付或 issue 状态；旧 task 自身如何收尾应与发布 issue 结果区分。同代合法补交仍可用；冲突不可重试成无条件 PUT。
- **混版底线：** 未携带生产者身份的旧补写，服务端不能既接受任意覆盖又保证不踩新结果。保留能可靠归属到唯一一代的正常旧包交付及带 task 身份的正常完成；发生过换代或归属不明时，仅对有歧义的交付字段拒写或留作人工核对，不阻断普通任务和本地会话。即使当前值为空也不自动接纳旧写。若旧服务端仍允许无条件覆盖，码灵只能拦截已知过时写；混版不得宣称安全。严格保护须先升级写端契约或隔离试点范围，不能用清本机历史替代。

**用户可见结果（目标）：** 当前执行正常交付；旧会话内容保留，本地未发送或服务端明确拒绝的补交提示“已保留在本地，未更新当前交付”，可查看当前任务并在正确会话补交；若请求已发出但响应丢失，只能提示“发布结果未知”，应核对而不盲目补发。不把过期当任务失败，也不以 HTTP 已受理、会话有文本或 task 已完成代替交付字段验收。

---

## 历史记录：2026-11 M5-db 状态一一对应

以下保留当时的设计、实施与验证记录。下文的“现状”“已实现”、列集合、按 task 发现、重跑和验收均指当时版本，不是 12 月现行路径的验证证据。

- 日期：2026-11-27
- 范围：Gold Band（码灵）远程任务看板与 Multica issue 状态的一一对应改造
- 状态：已实现（M5-db，2026-11-28；验证结论见开发设计 §12.99「验证结果」）
- 参考：
  - 决策与联调全过程归档：`.claude/design/multica_issue_refactor/2026-11-27-issue状态一一对应-全过程归档.md`
  - 现有接入方案：`docs/gold-band/产品设计文档/multica接入/Multica接入方案.md`
  - 现有开发设计：`docs/gold-band/开发计划/multica接入/Multica开发设计.md`

---

## 1. 背景与目标（2026-11 历史方案）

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
