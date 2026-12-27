# ACP 流式管线延迟诊断埋点方案

## 背景与结论边界

现场会话出现 Agent 客户端已完整输出、Gold Band 仍逐字渲染约 19 分钟的现象。已有数据证明 timeline 存在显著写放大，但最终回答阶段没有发生 compaction，且约 4 Hz 的稳定到达形状也可能来自 adapter/app-server 投递或 session route 消费。因此本阶段只补齐跨边界证据，不把 compaction 预判为完整根因，也不修改流式节流和业务状态机。

## 数据边界

单个 session frame 的诊断生命周期为：

1. stdout reader 首次路由时记录 `received_at: Instant`。
2. early-session buffer、64 MiB / 16,384 帧 ingress 和 4 MiB / 256 帧 event pump 保留同一 receipt time 与 route sequence。
3. runtime dequeue 计算 queue wait，并分别聚合 Raw append/roll、normalize/process、Timeline upsert/compaction 和 live emit 时长。
4. prompt 终态读取并重置 ingress/pump high-water，形成一条终态 summary。

这些值都是进程内性能观测，不成为 canonical session/timeline 状态，不参与恢复、合并或 UI 渲染。

## 输出与开关

- 输出位置：当前 attempt 的 `acp.diagnostics.jsonl`。
- 生产常开：每 prompt 一条 `acp.pipeline-summary`；实际 Raw roll、Timeline compaction 及严重 queue wait 记录低频结构化事件。
- 详细模式：复用设置页“记录详细日志”对应的 `Debug/Trace` log level，每 5 秒增加一条 `acp.pipeline-window`；不新增设置、数据库字段或 UI。
- 限频：queue wait 达到 1 秒后才进入异常记录，同一 prompt 间隔至少 30 秒。
- 隐私：不记录正文、prompt、文件内容、工具输出和 provider payload。
- 容量：固定 8 个 latency bucket 和固定 update kind 数组；内存不随帧数增长，热路径不逐帧写 diagnostics。默认每 prompt 预计 2～10 KiB；详细 30 分钟预计约 200～400 KiB。

## 实现状态

- [x] receipt time 跨 early buffer、route 与 pump 传递。
- [x] ingress/pump prompt 级 high-water 采集与重置。
- [x] 固定容量 prompt summary、5 秒详细窗口及 queue wait 异常限频。
- [x] Raw append/真实 roll、Timeline upsert/真实 compaction、live emit 聚合。
- [x] 详细模式复用既有 verbose logging 开关。
- [x] 结构化数据写入既有 attempt diagnostics，保持 best effort。

## task-320 根因闭环与吞吐修复

task-320 的新埋点在第二轮 prompt 记录到 `queueWaitMs = 846708`、`promptElapsedMs = 1014945`：Gold Band 正在处理约 14 分钟前已经进入 session route 的 frame。Raw 保留窗口中 2,277 个 inbound frame 有 2,045 个属于 terminal output delta；同期 13 次 Timeline compaction 合计约 12.3 秒，Raw roll 合计 4ms，不能解释队列延迟。代码回溯确认 text/thought/plan 使用 75ms 合并，但非终态 tool update 被当作普通事件逐帧 Timeline upsert 和 live emit，持续 drain 又只在队列完全清空后观察 RPC response。

- [x] Raw 与 session route 继续以逐帧 record 保持 FIFO、不合并 payload、不重排；Raw 物理写入允许有界 group commit，保留完整协议审计。
- [x] runtime 对 text/thought/plan 和带稳定 `toolCallId` 的非终态工具投影使用按 identity 的 latest-wins batch。
- [x] Timeline 与 live batch 每 75ms、队列暂时清空、关键事件或 session 收尾时按 revision 顺序 flush。
- [x] 权限、错误、usage、工具终态与 session terminal 先 flush pending，再立即提交自身。
- [x] Prompt 活跃 drain 限定为每批最多 128 帧、约 4 MiB 或 25ms 预取；完成当前有界 Raw/canonical batch 后检查 response/cancel，有 backlog 时零等待继续。
- [x] 成功 response 直接按 route watermark 收敛，不再先执行无限 available drain；RPC error 仅有界读取。
- [x] 新增非终态工具合并/终态立即提交和 drain 公平性单元测试。

## Raw group commit 第一轮优化

task-320 最后一个新版本 turn 的独立窗口包含 13,245 帧、69,752,109 bytes，其中 12,283 帧为工具更新；现场诊断显示 Raw append 累计 23.697 秒，说明 Timeline group commit 已消除主要写放大后，Raw 每帧同步 lock/open/flush/roll check 成为新的确定性吞吐瓶颈。根因属于既有“逐帧审计”设计正确，但物理提交实现不完整：审计 record 与文件 commit 被错误绑定为一一对应。

- [x] `append_raw_frames` 将连续 FIFO frame 编码为独立 JSONL record，但一批只执行一次文件锁、open、缓冲 flush 和 roll check；单帧入口复用批量入口。
- [x] 活跃 drain 使用 128 帧、约 4 MiB、25ms 三重边界，未新增后台线程、持久队列或并行写入。
- [x] event pump 出队不再推进 `last_consumed_sequence`；每帧完成 runtime canonical 处理后显式 ack，乱序 ack 返回结构化内部错误，避免批量预取越过 terminal watermark。
- [x] 新增 roll/FIFO 正确性测试、prefetch/ack watermark 回归和 ignored Release 大数据压测。

同一 13,245 帧 / 69,752,109 bytes / 19 个工具 identity / 2 MiB max / 1 MiB target 输入的 Windows Release A/B 为：

| 版本 | 物理文件操作 | 总耗时 | 观察批次 P99 | 最大观察批次 |
| --- | ---: | ---: | ---: | ---: |
| 逐帧基线 | 13,245 | 13.804s | 101.48ms（每 64 帧统计） | 109.90ms |
| 128 帧 group commit | 104 | 2.336s | 32.48ms | 36.10ms |

总耗时改善约 5.9 倍并通过 3 秒门槛。256 帧版本曾达到 1.765 秒，但第一轮最终选择 128 帧，因为它已经满足吞吐目标且将 response/cancel 检查前的最大 frame 工作量减半；这是吞吐与控制面公平性的有数据取舍，不为追求 benchmark 峰值扩大批次。

## Timeline group commit 与长尾优化

task-320 generation 19 的可审计基线为 2,340 帧、1,067 次 Timeline upsert：Timeline upsert 累计 214,025ms、单次最大 1,659ms、最大 queue wait 158,671ms；同期 Raw 累计 3,343ms、compaction 累计 1,444ms。根因不是磁盘吞吐不足，而是同步提交次数与单次提交工作放大：旧 75ms 判断保存慢写开始时间，慢写超过窗口后下一帧会立即再写；pending identity 又逐项加锁、打开、flush。

- [x] 75ms 改为从首个 pending update 开始的固定 deadline，flush 后清空，慢写耗时不再透支下一窗口。
- [x] `TimelineStore::upsert_batch` 对 distinct identity 执行一次锁、一次 append open、一次缓冲 flush、一次 index checkpoint 判断及最多一次 compaction。
- [x] client 按 branch group commit，branch store 使用 `Entry` 惰性创建，消除已存在 branch 仍提前 `open()` 的开销。
- [x] 同批已有 item 复用单个 reader；JSONL append 与 canonical rewrite 使用标准库缓冲写，消除逐 identity open 和逐字段/逐行底层写放大。
- [x] Timeline index 升级 V9，明确 locator 指向完整 canonical item；旧 index 首次归一化迁移，之后 compaction 只读最终 locator，不 replay 全 patch。
- [x] ratio compaction 增加 4,096 patch 最小门槛，且继续保留 8 MiB 独立上限；解决单 identity 每 5 patch、低基数日志频繁全量重写的设计缺陷。
- [x] 新增 batch identity/watermark 回归、固定 deadline 回归、小 patch volume 不压缩回归，以及可配置至百万条的 ignored Release 压测。
- [x] Timeline 吞吐修复后将正常 prompt 的 terminal route 收敛默认余量由 5 秒调整为 10 秒；取消流程继续复用既有统一 10 秒 deadline 的剩余时间，不叠加等待，也不以延长超时替代吞吐根因修复。

为验证压力测试不是只测新接口，曾临时完整还原四个生产修复文件，仅保留相同事件生成与统计逻辑，并将提交切回 V8 逐 identity `upsert`；随后恢复完全相同的修复，用同样数据切回 `upsert_batch`。10,000 update / 256 identities 的 Release A/B 结果为：

| 版本 | 提交方式 | 总落盘耗时 | P99 单批 | 最大单批 |
| --- | --- | ---: | ---: | ---: |
| V8 基线 | 每批最多 256 次同步 `upsert` | 196.89s | 6.93s | 7.48s |
| V9 修复 | 每批一次 `upsert_batch` | 1.20s | 76.58ms | 83.75ms |

同数据下总耗时改善约 164 倍、最大批延迟改善约 89 倍。旧版仅 10,000 条就稳定产生分钟级处理时间和秒级单批阻塞，足以解释 task-318 中 queue wait 持续增长并超过 terminal route timeout；因此后续大规模结果可以作为修复有效性的证据，而不是仅证明新接口自身很快。

Release 最终压测在 Windows 本机执行两组各 1,000,000 条 update，每 256 frame 模拟一次 group commit，每组 3,907 次提交；单场景规模约为 task-320 的 427 倍：

| 场景 | 最终 items | compactions | 总落盘耗时 | P95 | P99 | 最大单批 | 最大压缩批次 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 同一 identity 持续修订 | 1 | 0 | 101.51s | 46.59ms | 85.37ms | 320.73ms | 0ms |
| 256 identities 交错修订 | 256 | 244 | 134.82s | 80.22ms | 103.01ms | 237.22ms | 237.22ms |

两组共 2,000,000 条输入、7,814 次真实提交全部通过 latest-wins 数量和 sequence 验证；本次实测最大落盘延迟为 320.73ms，加固定 75ms 窗口后的保守可见上界约 396ms。该数字是本机长压观测最大值，不是对所有硬件的理论硬上限；关键验收是延迟不随百万条历史增长为秒级或分钟级积压。

## 验收

- production 模式在 5 秒边界不产生 window，但 prompt 终态始终产生 summary。
- detailed 模式每 5 秒产生并重置一个聚合窗口，不使用真实 sleep。
- 10,000 帧输入后聚合器对象大小不变，bucket 总数正确。
- direct route 和 early-session route 都保留原始 receipt time。
- Raw 日志未重写时没有 roll stats，真实重写后提供 before/after bytes 与 duration。
- 13,245 帧 / 69,752,109 bytes Raw Release 压测在 3 秒内完成；roll 后逐帧 record 保持 FIFO、握手帧策略与尾帧完整。
- 编译检查和上述定向单元测试通过；若仓库其他既有测试夹具阻断 lib-test 编译，需将阻断项与本次测试结果分开记录。
- 2,000 个同一 `toolCallId` 的 terminal delta 突发后，pending Timeline/live 数量按 identity 有界，最终快照完整收敛，工具终态不延迟。
- session-update 持续堆积时，prompt response/cancel 在 25ms 预取加一个最多 128 帧/约 4 MiB 的有界 Raw/canonical batch 后重新观察，不再等待队列清空。
- 成功 response 的 route watermark 已消费后，watermark 之后的 backlog 不会被前置无限 drain 纳入终态关键路径。
- 已预取但尚未 canonical 处理的 frame 不得计入 consumed watermark；只处理首帧时水位不得越过同批第二帧。

## 会话索引定位修复（反馈 87）

- 现场主 Timeline 有 1,941 条可解析记录。1,475 个最新记录位置中有一个向后偏移 3,328 字节，文件长度与 checkpoint 的尾部指纹仍然匹配。诊断中连续四次在 Agent 发出提问时报告相同错误。
- 批量追加与交互状态更新从同一写入接口取得修整文件尾部后的实际起点。按位置读取时核对 item ID 与 revision，位置失效时只从对应 JSONL 重建派生索引。读取和压缩共用该校验，同一批次在追加前完成校验。
- 接口回归覆盖中断追加、缺少换行、交互状态写入、位置指向其他记录或旧 revision、压缩前恢复、读缓存和常驻写入者。实样回放使用临时副本，核对所有位置、历史字节和水位，再验证新提问与应答。
- 同一反馈副本在修复前读取用户提问返回 `acp.timeline-index-locator-corrupt`。修复后读出全部 33 条用户提问，逐条核对 1,475 个位置，历史字节、generation 5 与 revision 182055 均保持一致。重新打开命中 checkpoint，只读取 5 条运行态记录。副本上追加提问、接受应答并清除待处理状态均通过。
- 验收通过 111 项 Timeline、提问、权限和存储单测，另通过 4 项客户端回归、1 项反馈副本回放和 6 项集成测试。集成测试覆盖末次 prompt 的原始帧，以及同一身份和 256 个身份各 10,000 次更新的批量提交。
- 健康会话沿用按位置读取和有界尾部重放。修复才顺序读取该 Timeline 的历史一次，逐条解析并复用现有索引投影。正常批量追加只在可能发布 checkpoint 时检查派生文件是否变化，沿用 V13 格式与现有文件锁。

### 索引恢复复审（2026-12-01）

- 六个接口用例在修复前复现了日志被重写、revision 200 降为 2、索引删除后读取失败、末行误报损坏、补写后漏读，以及已换行的坏记录被跳过。
- 索引缺失、无法解码、尾部超过 256 条和 locator 失效都从原始记录恢复。沿用可获得的 generation。有明确版本迁移或历史替换依据时，继续使旧游标失效。未完成的末行保留到下一次追加，强制 checkpoint 和读缓存均以最后完整记录为边界。
- 时间位置被后续 revision 改写的历史条目复用现有合并规则，只在其 locator 上保存必要的时间信息和来源位置。原始行承担 revision 校验，正常日志继续按一个位置读回正文。缓存的大小估算计入这些额外字段。
- 回放覆盖原始坏位置、坏位置加未完成末行，以及仅 revision 错误加未完成末行三种现场副本。三次均恢复 33 条提问，逐一核对 1,475 个 locator，保留 generation 5、revision 182055 和原始日志字节。每次重新打开只读取 5 条运行态记录，均可继续追加提问并应答。
- 最终构建通过 782 项 ACP 与存储单测，9 项按默认配置跳过。另通过 5 项分页和持久化集成测试，覆盖现场最后一次 prompt 的 6 条更新，以及单个身份和 256 个身份各 10,000 次更新。

### 历史分页与修订一致性复审（2026-12-01）

- 修复前，四个独立接口用例分别得到整页损坏错误、被供应商回放覆盖的正文、完整历史 1 项但分页计数 3 项，以及被识别为 revision 201 的无效待处理权限。
- V14 从原日志重建已有 checkpoint。相同起点的修订也执行正文合并。旧回合在建立分页块时按完整历史的规则归组，页大小、前后翻页和 revision 查询均以可见块为准。回合匹配使用提问摘要和有序位置。提问修订若改变旧回合的可见性，更新 generation，让已有游标能够发现旧消息的显示或隐藏。
- 历史查询返回通过验证的行和损坏诊断，并保留连续水位。运行态恢复、写入和压缩继续拒绝已确认损坏的日志。声明 patch 却缺少有效修订号的行不能重开权限，也不能抬高源序号。
- 含旧版供应商提问的索引保存一个布尔标记。匹配条件变化时复用现有 checkpoint 重算可见回合，核对磁盘索引后发布；普通文本流沿用原有提交间隔。格式升级、首次重建和重复读取分别沿用各自的 generation 规则。
- 验收涵盖已建与缺失 checkpoint、损坏位置两侧的消息、冷读与热缓存、压缩后正文、旧回合重新分类、桌面分页响应与页面提示。持续增长的历史沿用原有索引、文件锁和有界读取缓存。
- 旧游标用例在修复前复现了旧回合重新可见而 generation 仍为 1。修复后，该用例验证了再次隐藏、超过 256 行的尾部重放，以及常驻写入者提前保存索引时保留读端修复的位置。最终代码通过 71 项 Timeline 常规测试，并在反馈副本上再次完成索引和后续应答验证。
- 四个复现用例在原实现上分别失败两次，修复后全部通过。ACP 与存储层 788 个常规测试通过，其中包含 22 个定位与恢复测试。另有 6 个桌面会话查询测试、2 个跨页边界测试及 1 个压缩阈值测试通过。10,000 条修订的重建用例确认第二次查询命中 checkpoint。Chrome 中，在 360 px、1,250 px 两种宽度下均可同时看到正常正文、损坏数 1 和字节偏移 4321。健康样例仍显示正文，两个宽度下均无诊断元素。四次检查均无横向溢出。
- 前端生产构建通过。会话重入与语言资源两组用例合计 147/148 通过，包含损坏提示、七种语言、四个短窗口滚动场景和生命周期通知。剩余失败为后台唤醒回复的流式标记，该用例在修复前的 `9c4fff65` 上也复现。默认 50 ms 截止时，延迟动画帧可让新旧代码都读到中间滚动位置。两项返回最新的用例已改为在时限内等待相同的位置断言，输入顺序与预期位置保持一致。
- 反馈 87 的原始 1,941 行均可解析，旧索引有一个位置不匹配。副本迁移至 V14 时 generation 从 5 升至 6，保留 revision 182055 和原始日志字节；1,475 个位置和 33 条本地提问均核对成功。再次打开命中 checkpoint，运行态只读 5 条记录。副本上追加提问和完成应答也通过。

### 损坏行后的操作状态隔离（2026-12-01）

- 复现样例在 revision 100 保存已处理权限，随后插入完整坏行，再追加同一权限的 pending 修订、elicitation、命令、Agent 启动和普通消息。修复前，分页接口返回了坏行之后的待授权请求、elicitation、命令和 Agent 启动状态，聊天页也显示了可点击的授权按钮。
- 以第一条损坏行的物理偏移确定可信前缀。历史分页继续读取两侧正文，权限点查、可用命令及 Agent 生命周期各自从连续记录计算。普通节点与动态节点共用会话只读契约，界面只从可信投影恢复操作。
- 同一 ID 跨损坏行更新时，分页可展示后一次正文，权限点查保留前缀的正文和 revision。旧供应商回合是否占用待处理权限，也以损坏前的去重结果为准。
- 健康日志继续复用原 checkpoint。受损恢复只为被后续修订覆盖的前缀条目保留原定位。若前缀含供应商待处理请求，在内存中筛出可匹配的提问；存在旧版提问时按原有顺序归组，保留被隐藏的回合标识。操作状态和诊断均沿用现有持久化格式。
- 旧 schema 迁移在首次改写前顺序校验已有分支日志，避免已修改根日志后才在子分支发现损坏。该校验按记录流式进行，当前 schema 仍直接返回。旧运行态游标从日志重建时也要求记录连续，损坏后的事件不会写入 snapshot。
- 补充跨进程维护互斥回归，覆盖已有 Store 与新打开的分支、批量追加、检查点、压缩、交互结算、旧 schema 迁移和 Raw 末帧。普通读取在对应 attempt 维护期间验证历史可见、日志和索引摘要不变，其他 attempt 保持可写。整文件替换和 Raw 追加的独立失败基线及复测记录见[日志恢复技术方案](../异常处理机制/ACP日志尾部损坏与中断回合恢复技术方案.md)。
- 修复前，普通、动态节点的桌面接口连续两次在受损样例上返回了可写状态。修复后 7 项桌面会话接口测试全部通过，覆盖正常日志、发现坏行、截断修复后恢复可写，以及旧 schema 保留原文件和版本。Chrome 复查中，同一聊天组件在受损样例同时显示前后正文与字节偏移 351，隐藏授权、输入框及未受信 Agent 链接。健康对照仍显示授权、输入框与 Agent 链接。
- 前端把恢复写权限限定为发现损坏之后发起、且仍对应当前诊断的完整会话读取。DOM 回归覆盖截断后 generation 回退、迟到的 prompt 提交响应、损坏期间积存的 live 事件，以及不同 attempt 下同名 Agent 的链接。
- 后续重入验收见[日志恢复技术方案](../异常处理机制/ACP日志尾部损坏与中断回合恢复技术方案.md)。首屏并行进行回合核对，当前回合已变化时忽略迟到结果。其他进程完成发布后，即使本次核对未写入，也需重读完整页面后再解除维护限制。仅可浏览的会话在重读后继续禁用发送和审批。
- 引擎的[执行权与队列回归](../../../../tests/acp_attempt_ownership.rs)同时覆盖准入、Stop 先到、重复领取、跨进程退出和投递结果不明。读取会话生命周期不会改写旧 Run 或动态图。测试单独核对队列原件、回合身份及恢复后的写入能力，历史正文无需加入普通快照查询。
- 显式维护的前端回归覆盖普通和动态节点、根会话与子分支、重复检查及确认、主动取消、凭据过期、发布待收尾和切换项目。Raw 的内嵌与右侧入口共享分页逻辑，首批读取失败时仍允许检查。检查及修复分别计数，验证常规打开没有检查调用，Raw 成功只刷新 Raw，Timeline 成功只触发一次完整会话读取。重试收尾不自动再提交修复。
- 前端生产构建、6 个损坏专项场景、14 个 Agent 面板用例及 7 项语言加载检查通过。5 组相关前端回归共 303/304 通过。唯一失败项是后台唤醒后流式标记的收尾，在修复前提交 `7af19401` 上独立复现。
- 时间线、分支及存储的直接回归共 160 项通过、3 项标记忽略。冷启动重建和从 checkpoint 重放均覆盖跨坏行的同 ID 修订、旧回合去重与 Agent 状态。运行态控制模块另有 15 项通过。
- 扩大至 806 项 ACP 与存储回归后，两轮均为 796 项通过、1 项失败、9 项忽略。两轮失败分别出现在迟到系统错误的收尾和 doctor 子进程启动，两者独立复跑均通过。797 个常规用例均至少通过一次。另一次拆组复跑中，两项 doctor 截止时间断言失败，两个晚到帧用例持续等待；该组中止时为 191 项通过、2 项失败、5 项忽略、606 项未完成。
- 在提交 `7b8e5429` 上用同一测试二进制按 `acp:: storage:: --test-threads=1` 串行复验，806 项在单轮内完成：797 项通过、9 项忽略、0 项失败，耗时 155.38 秒。
- 后续单独修正后台唤醒回复的引用边界后，原 5 组前端回归 307/307 通过（原时序用例拆为 4 项）。另有 5 组相邻回归 26/26 通过。复现顺序与浏览器验收见[后台回复迟到时的引用](../acp接入/Direct会话后台消息与常驻保活.md#后台回复迟到时的引用)。
- 在反馈 87 日志副本上核对了 33 个本地提问和 1,475 个 locator，重新打开只需读取 5 个 locator。另一个 10,000 条修订样例在重建后复读时尾部重放为 0。

本次修正涉及 21 个文件。

| 范围 | 仓库内文件 |
| --- | --- |
| ACP 核心与回归 | `src/acp/timeline.rs`、`src/acp/timeline/journal.rs`、`src/acp/timeline/tests/locator_recovery.rs`、`src/acp/branches.rs`、`src/acp/events.rs`、`src/acp/control.rs` |
| 桌面会话接口与回归 | `src-tauri/src/view_models.rs` |
| 聊天页与实时事件 | `web/src/components/acp/ACPChatDialog.tsx`、`web/src/lib/conversation-event-router.ts` |
| 前端回归 | `web/tests/acp-chat-events.test.ts`、`web/tests/acp-read-only-agent-panel.test.tsx`、`web/tests/acp-session-reentry-reconciliation.test.tsx` |
| 只读提示 | `web/src/locales/` 下的 `zh-CN.json`、`zh-TW.json`、`en.json`、`es.json`、`ja-JP.json`、`ko-KR.json`、`pt-BR.json` |
| 设计与修正记录 | `docs/gold-band/产品设计文档/provider/acp-timeline-live-event.md`、`docs/gold-band/开发计划/数据采集/ACP流式管线延迟诊断埋点方案.md` |

### 应答提交、压缩校验与只读窗口复审（2026-12-02）

- 权限和 elicitation 的最小复现都返回了损坏错误，但运行时可读取的响应文件已经存在。应答提交现在在日志校验与请求复核之后，和原有首个应答生效的约束共用锁顺序。响应文件提交后，会话刷新失败仍保留受理结果。运行时确认终态落盘、回包成功后清理信号。新待处理请求即使同秒复用相同 ID，也会隔离上一轮的残留应答。
- 保留与 EOF 匹配的 V14 checkpoint，在最后 4 KiB 之前等长损坏一条已被替代的修订。修复前压缩仍覆盖原日志，且仍可补全的末行也会被覆盖。回归核对了坏行位置、日志及 checkpoint 字节、末行补全后的压缩，以及先完成追加再拒绝压缩时的追加结果和水位。
- 运行中的只读根会话复用前台和后台停止入口，发送与应答继续关闭。完整查询确认修复时，撤销损坏窗口的分页所有权。React 初始和作用域重置在事件链里发布当前快照，避免延后执行的状态更新回写权威引用。内置浏览器通过真实事件订阅触发完整读取，确认同 generation 下旧页仍挂起时可发起新分页，释放旧页后健康正文与新页仍可见。停止接口只接收一次调用，等待期间按钮禁用。360 px 和 1,250 px 下长消息均无横向溢出。
- 应答、Timeline、分支、ACP runtime 与 intervention 相关 Rust 回归 436 项通过、9 项忽略。前端分页及会话恢复专项 39 项通过，停止、继续及视觉契约专项 80 项通过。
- 本次复用现有信号、日志锁、checkpoint 和前端分页所有权。常规追加沿用原有路径，压缩候选增加一次原日志顺序校验。额外缓冲随最大单条记录增长。
- Windows Release 对照使用 10,000 条已归并记录（6,045,576 字节）和 10,000 条追加修订（7,900,000 字节），各跑 7 次。压缩中位 425→649 ms，单次最大 607→851 ms，同日志锁等待中位 424→648 ms。普通追加中位 3.74→4.98 ms，最大 4.56→7.24 ms。结果用于记录 long-history 压缩成本，普通追加回归另以是否进入压缩路径验收。

## 性能与过度设计评审

- 每帧新增成本为一个 `Instant`、固定数组计数和少量饱和整数运算，时间 O(1)、空间 O(1)。没有全量扫描、N+1 I/O、无界 map/queue、额外线程、缓存或锁层级。
- receipt time 复用已有 frame ownership；queue high-water 复用已有 route/pump mutex，仅在 prompt 起止读取并重置。5 秒 diagnostics I/O 只在用户开启详细日志时发生。
- 未引入 histogram/t-digest、遥测数据库、独立采样状态机或新 UI 开关；当前抽象与定位单条 ACP 管线的实际规模和风险匹配。
- 吞吐修复新增的 pending map 上限等于当前窗口内活跃 stream/tool identity 数，替代按 Raw frame 增长的同步写入/IPC 次数；每批排序规模为活跃 identity 数，不扫描历史 Timeline。没有新增线程、持久字段、队列或依赖。
- Timeline group commit 的普通路径为 O(batch identities)，当前 compaction 按最终条目定位正文，不再为每批 identity N 次打开文件，也不再按历史 patch 数全量 replay。V9 仍是当时 group commit A/B 的历史版本标识；写缓冲和 batch 暂存受当前窗口 distinct identity/编码量约束，持久文件受 4,096 patch ratio 门槛与 8 MiB 上限约束。
- 未新增异步持久化线程、后台 compaction 队列、数据库或第二套 canonical state；继续复用现有 JSONL/index/atomic write。相较引入并发状态机，本方案直接消除 I/O 与算法放大，复杂度与现有数据规模、崩溃一致性风险匹配，不属于过度设计。
- Raw 编码暂存受 128 帧和约 4 MiB 边界约束，时间复杂度仍为 O(frames + bytes)，文件锁/open/flush/roll 次数降为 O(batches)。显式 route ack 复用现有 sequence/watermark，不新增持久字段或 aggregate；它修复批量预取暴露的生命周期语义缺口，不是第二套状态机。

### 补充回归 · 零尾与中断

独立重放对照使用同一条目和相同正文。第二条的物理事件序号为 21，修订为 901。修正前重启只返回显示位置 4。执行水位改为从合法物理事件累计，显示位置保留 4。索引丢失和压缩必须能从保留的记录恢复序号。8 MiB 仅是压缩触发条件。另一项对照覆盖子分支未决工具以及日志替换后出现的新快照、用量和分支，要求保留保护并拒绝错误收尾。

维护收尾复用目标 attempt 的独占锁和执行计划准入。普通读取不触发收尾，写入被已确认的操作阻止时，仅在最后一个写入者释放后请求一次核验。分别覆盖 Timeline 与 Raw 的交接、任务换代、活动回合、来源封存、继承及当前后继。只重新核验已经确认的操作，失败不后台重试，也不执行原写入。

压缩应正常完成并保留本地正文。只有压缩本身会移除最高序号证据时才在第一条普通记录外层带上 `compactedSeq`，测试会删除派生索引并重新打开。Raw 仅在达到滚动条件时核验完整候选，保留平常追加按批验证尾帧的开销。交错注入合法、损坏、合法三条帧后，旧实现把整个文件换成了空文件。回归要求拒绝这次滚动并保留逐字节相同的原件。

保留损坏行只读和可补全末行的旧断言。新增的[维护回归](../../../../src/acp/timeline/tests/maintenance.rs)覆盖旧 checkpoint 外的合法修订、纯零、混合尾、旧修订、原件备份、发布中断以及 Raw 追加和滚动保护。显式检查独立记录检查耗时、独占时长、首屏与峰值工作集，不输出正文、绝对路径、原始协议或工具参数。按[现场规模与增长样本](../异常处理机制/ACP日志尾部损坏与中断回合恢复技术方案.md#6-实施与实测)区分历史浏览和可继续执行的验收。该专项不归因于特定的退出方式。

[独立回归](../../../../src/acp/timeline/tests/maintenance/repair/independent.rs)共 11 项通过。删除派生索引、单独丢失主记录或分支收据、回灌同分支及跨分支旧主记录时，继续限制和历史代次均须保留。对照数据见[生产构建的分项测量](../异常处理机制/ACP日志尾部损坏与中断回合恢复技术方案.md#生产构建的分项测量)，其中批量、检查点和额外同步分别计时。
