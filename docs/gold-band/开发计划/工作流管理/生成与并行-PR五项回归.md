# 生成与并行：五项 PR 回归（2026-11-30）

基线：`feature_theme_shimon` 的 `71e7266c`。验收面向公共 App、真实调度器和预览交互；生产机器、实际商业 Agent 和用户现有模板不参与测试。

后续针对 `70a37cfd` 的七项意见、首次发布恢复边界及完整回归结果，另见[第二轮 PR 验收](生成并行与Skill-第二轮PR验收.md)。

| PR 问题 | 修复前观察 | 验收契约与可重跑入口 |
|---|---|---|
| P1 旧草稿覆盖角色 | 角色库已改正文、摘要和动态标志，原会话只改目标再发布时仍写回旧值；批次后项冲突时前项可能已改。 | `forge_review_acceptance` 的 `roles::versions`：只改节点不写角色；双边编辑分歧时整批无写入；相同结果幂等；两会话竞争；安全恢复旧档、另存副本与只读引用。版本冲突单独提示角色，另存仅针对所报的工作流。 |
| P1 新阶段继承旧执行设置 | 同轮或分轮删除 `dev-1` 后匿名新增阶段，被再次命名 `dev-1`；旧槽和模型仍有效。 | `forge_review_acceptance` 的 `stage_identity`：通过增量、全量、重开和原位保存核对新 ID、新槽以及模型、权限、自动接受设置；保留节点不变；显式冒用已删除的绑定节点不授予其执行身份。 |
| P1 只读组检查旧提交却放行新代码 | 两支都针对 A 完成，原分支提交 B，第一次实际调度错误进入 `report`（Completed 而非 Paused）。 | `worker_bootstrap` 的 `static_parallel_group_read_only`：未变化时汇合一次；同分支前移则保留 B 及子工作树、零汇总；恢复原基线后只汇总一次。非空交付重放另见 Git 单元测试。 |
| P1 分支入口没有计划产物 | 使用只在父计划产物出现的值，分支 Provider 实收 `predecessors=[]`。修复中另复现显式失败自环重试只收到本支失败、没收到父计划。 | `worker_bootstrap` 的 `forge_parallel_parent_inputs`：只采用选中的父 attempt 的 canonical 产物和附件；首组无虚构前序；分支入口重试和恢复不变更来源，兄弟隔离；汇总读取实际分支清单结果。 |
| P2 重新确认试运行丢失输入 | 手填样例提交后收到新范围，表单卸载、再次打开为空。既有“预置样例 + 版本过期”和“手填样例 + 成功”两例不能覆盖该组合。 | `web/tests/forge-preview-panel.test.tsx` 等：保留手填原文，确认才以新 revision 再提交；切换目标、取消、迟到回执和重复提交不串输入或重复启动。实际浏览器另检窄窗、重新确认与指定模板另存。 |

## 验收结果

- 公共 Rust 接口与调度的最终组合共 **111 项通过、0 失败**：`forge_review_acceptance` 52 项、结算幂等 10 项、Provider 提示词 38 项、并行 DSL 1 项、新轮上下文 2 项，以及 `worker_bootstrap` 中分叉输入 3 项、只读汇合 2 项、完整交付 2 项、汇合后重启 1 项。父组作为新轮入口自环重试会重新提供同一个稳定前缀与上一轮反馈；实际上一轮损坏时在调用 Provider 前停止，不取更早的轮次替代。父附件引用跨 run 可定位，预览与附件列举有界，没有把整份产物嵌入每支提示词。
- 补跑同一 `worker_bootstrap` 目标其余用例：33 项通过，1 项仅限 release 的性能矩阵按原设置忽略。与前述 111 项不重叠，公共／集成合计 **144 通过、0 失败、1 忽略**；七语言协议措辞定稿后再跑编写验收 52/52，不重复计数。
- 不重复计数的 Rust 单元范围 **142 项通过**：`forge::` 77、`app::forge_service::tests` 42、`app::node_executor::tests` 22、非空 Git 交付重放 1。最初的并发试验中，失败方只收到通用配置冲突；最终检查与写入共用锁，返回可定位的角色版本冲突。草稿本身矛盾仍是可修正的草稿错误，角色外部改名碰撞或回填后超过 96 KiB 都不会留下部分更新。
- Rust 桌面包 `cargo check --locked --offline -j 1 -p gold-band-desktop` 通过，覆盖最终七语言生成协议与 Tauri 接线，不等于生成或安装 EXE。最终生产前端构建（主题、TypeScript、Vite）成功，六个相关前端测试文件 **79 项通过**，不是全仓前端测试。隔离浏览器实渲覆盖手填样例过期重新确认、360px 窄屏、角色冲突定向另存。完整 App 接线另验证创建回执晚于切项目时仍按原项目启动一次、不会抢回导航；这不是在真实账户中执行试运行。
- 日志在本机 `target/verify/pr-five-final-*`、`pr-five-release-unit-*`。七语言生成协议同步说明：匿名新增可由系统补 ID；同轮必须引用的新 stage 用全新唯一 ID，不占用已删除或其他工作流的身份。

运行方式：仓库根目录，Rust 使用 `cargo test --locked --offline -j 1 -p gold-band --test <目标> <过滤名> -- --test-threads=1`，Windows 的 TEMP/TMP 使用正常长路径；UI 使用 `npm run web:test -- --maxWorkers=1 web/tests/forge-preview-panel.test.tsx`。受控 Provider 承载的是实际运行时 prompt，不等同于调用商业模型。磁盘强制中断的跨文件事务和 Windows 安装包验收均不在这五项结论之内。
