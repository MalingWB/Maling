# 生成、并行与 Skill：第二轮 PR 验收

基线 `feature_theme_shimon@70a37cfd`。测试数据均为临时任务/项目或合成库存。桌面页面的浏览器证据为实际组件和受控 IPC，不等于登录商业 Agent 或安装新版客户端。

| 现象 | 修复边界 | 验收入口 |
|---|---|---|
| 两支都只读时，主工作区新增文件仍放行 | 空合成同时校验 ref、HEAD、干净工作区和没有进行中的 Git 操作。非空结果已交付的重放不回退 HEAD 或丢弃后续用户修改。真正快进不得覆盖碰撞的 ignored 文件。 | `worker_bootstrap` 的 `static_parallel_group*`：脏文件/进行中 merge 暂停，零 report；移除冲突后继续，不重跑兄弟。 |
| 模板库已写入而草稿文件暂不可替换 | 有任务的首次发布先记录成员级创建凭据；原名重试只认原实例与角色。安装结果无法确认时拒绝覆盖，用户可显式新名另存；已成功的兄弟、标题同步失败与本成员未绑定分开处理。 | `forge_review_acceptance::first_publication`：Windows 真实共享句柄锁住草稿或库文件，解除后重开；外部更改、删除、同名替换与显式恢复。 |
| 旧预览改写同号新任务 | 固定打开时 UUID，服务端在作者锁内核对实例，整稿发布前重验；已确认试运行按创建回执绑定的独立实例启动，未提交的旧面板不抢新导航。 | `forge_review_acceptance` 的 recycled-task 和 trial-receipt 用例；`forge-preview-panel`、`forge-trial-workspace` 与 desktop IPC 编码测试。 |
| 结构化成功条件被转成无效表达式 | 可信源节点上的 `path/equals` 没有被改写时保留原 DSL 类型和值；修改了输出仍要校验。不能继承别的节点/另一个模板的验证权限。 | `forge_review_acceptance` 的 `topology::trusted_json*`：裸路径、下标、结构化比较值、另存和修改表达式。 |
| 仅有简化 schema 的源模板无法纯改名 | 不改变普通编辑器创建规则。可信来源的未改验收契约支持原样保存；新阶段、已更改的 schema-only 或未验证来源不能绕过 `forge/missing-success-condition`。 | 同上，断言序列化定义、身份和零额外条件，不只验证保存按钮成功。 |
| 旧 Git 到汇合才报错 | 仅对固定并行在派发前有界探测实际 Git 的 `merge-tree --write-tree`，不抬高普通工作流最低版本。 | 受控 Git 公共调度入口：相同版本字符串、不同能力；不支持时零派发，支持后可恢复。 |
| 普通 Skill 列表整读正文 | 普通库存和 ACP 目录共用有界头部读取，详情仍读正文；全局/项目分域。已显式同步的跨 Agent 叶链接可读，不列未同步同级项或跨 scope 项。 | `skill_inventory`、`inventory_header` 和上下文管理页。大正文只有末尾为非法 UTF-8 时仍可列出；用计数 reader 验证 I/O 不随正文大小上涨。 |

## 复审口径

审查对比 `70a37cfd`，不把“编译通过”等同于“无影响”。复审补充了同 scope 原生 Skill 跨 Agent 同步后仍可在接收方命令目录出现、非空快进遇 ignored 路径碰撞不覆盖用户文件、试运行创建与启动之间回收同号任务，以及同一失败策略被另一编辑覆盖时的字段级冲突。新模板收据另外核验磁盘旧提案、已完成的批次前缀、角色被删除和显式新名恢复。结构化条件与仅 schema 例外只用于真实约束；没有 schema 和条件的裸 JSON 不能搭便车。

审查也提示了超出本轮七项的**既有待查风险**：原位更新的跨文件故障恢复、角色改名写文件失败／回收时引用计数竞态、两个人工角色同名的绑定歧义、受阻试运行的继续入口，以及 Windows 外层节点 ID 大小写别名。这些没有计入本轮修复数量。本轮的任务作者锁是进程内的；不宣称任意多进程并发删改都受同一互斥锁保护。

## 验证记录（不叠加重复运行）

- Web 全量为同一台机器、单 worker、469 个文件。干净基线：3,914 通过、4 失败、8 跳过；最终工作树第一次全量：3,922 通过、5 失败、8 跳过；同参数再跑完整套件：**3,923 通过、4 失败、8 跳过**。最终 4 个失败的完整测试名称与基线完全相同：composer 自适应高度、滚动条主题、原生 title 和主题偏好。第一次额外失败是 ACP 中按 canonical path 打开三张同名图片（5,039 ms）；该文件独立重跑 64/64，第二次全量也通过。两次均未提高超时或删除断言；全仓 Web 不声称全绿。
- Windows 工作区 `cargo test --workspace --all-targets --frozen --no-run -j 1` 编译 59 个测试目标成功；不把编译数计作执行数。真实 Windows 公开 Forge 验收 71/71（含首次发布恢复 9 项、合法 JSON 往返 7 项），普通 Skill 5/5；Tauri 任务管理 IPC、仅失败汇合恢复、Git 准入能力测试均通过。另跑 Forge 应用库 42/42、Forge 定义/投影 77/77、ACP 命令 11/11、有界头部 2/2、非空重放 1/1。范围与跨平台全量有重叠，不相加。
- Linux 使用独立检出、离线依赖、断网 namespace 和临时 HOME。整套首轮 59 个顶层目标，3,735 通过、1 失败、23 忽略；唯一失败在 Tauri Mock 用固定 Windows URL 时，`create_task` 被框架以非本地请求拒绝。修正测试夹具的本地协议，未放宽生产命令权限或删减断言。同一 Tauri 模拟 IPC 公共入口在 Linux 和 Windows 分别重编复测均转绿。随后在修正后的冻结源码上重新执行整条 `cargo test --workspace --all-targets --frozen --no-fail-fast -j 1 -- --test-threads=1`：**59 个目标全部结束，3,736 通过、0 失败、23 忽略，退出码 0**。只统计 Cargo 顶层目标的最终汇总，不重复累计内部子进程。这里的 Linux 为本地 WSL Ubuntu 24.04；命令对齐 PR 工作流，不冒充 GitHub 托管 Ubuntu 22.04 或 macOS Runner 的结果。
- 生产前端 `npm run web:build`、Demo TypeScript、CI 的十组 Node 脚本契约（80/80）、`cargo fmt --all -- --check` 和 PR CI 的全工作区 Clippy 禁用方法检查均通过。构建警告不计作检查失败，也不称零警告。Windows 实际共享句柄、小型临时 Git 仓库和受控 Provider 与浏览器合成 IPC 分开标识。原始 Web JSON、编译日志、测试日志保存在忽略目录 `target/verify/pr7/`。

**不包含的承诺：** 这不是所有模板更新路径的跨文件通用事务，不按模板名恢复写权限；不将 ignored 目录全盘判为脏，也不保证 Git 对外部程序的写入具有排他锁。全仓测试、专项测试、跨平台 CI 和 EXE 手验分别记录。
