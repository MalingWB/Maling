# Gold Band 桌面客户端交互概览

## 0. 当前执行详情入口

2026-08-31 起，旧 workbench Round 详情页已废弃并删除。任务工作流中的 Round 操作统一进入会话模式 `conversation-run`；Round、node、attempt、ACP timeline 与右侧工作区由同一会话运行页承载。本文后续早期 Round 工作台记录仅作为历史设计演进，不再定义当前路由或页面实现。

## 1. 一句话定义
Gold Band 桌面客户端是面向本地项目的 AI workflow 编排与观测工具。

它不是：
- CLI / TUI 的图形皮肤
- 聊天应用
- 通用终端模拟器（桌面端保留受管的「连接与终端」隔离模块，只面向受控测试环境的本地 shell 与 SSH 接入，不构成通用终端仿真，见 [连接与终端](terminal-and-connections.md)）
- 单页运行态大仪表盘

它是：
- 原生桌面应用壳
- 一级功能模块导航
- 任务编排的递进式工作区
- runtime 状态、工作流、产物、日志的可视化浏览器

---

## 2. 核心信息架构
桌面端采用固定应用壳：

```text
┌──────────────────────────────────────────────────────────────┐
│ Gold Band 桌面窗口                                            │
├───────────────┬──────────────────────────────────────────────┤
│ 左侧一级功能区 │ 右侧当前功能区                                │
│               │                                              │
│ Logo          │ 任务编排 / Agent 管理 / 知识库 / 模型管理 / 设置 │
│ 一级菜单       │                                              │
│ Settings      │                                              │
└───────────────┴──────────────────────────────────────────────┘
```

左侧只负责全局一级功能切换；右侧承载当前功能的全部页面、导航和操作。

当前 MVP 只实现：
- 任务编排
- Agent 管理
- 设置中的主题切换
- 设置中的字体选择
- 设置中的语言选择
- 设置高级页中的更新地址覆盖、后台检查与手动检查更新
- 工作空间选择、切换与最近 workspace 记忆

以下一级功能仅占位：
- 知识库
- 模型管理

---

## 3. 任务编排的页面层级
任务编排不是单页，而是递进式页面栈：

```text
任务列表
  -> 任务工作流
    -> 会话运行页（定位到 Round / Attempt）
```

任务详情不再作为独立页面出现，它的 requirement 摘要、当前状态与运行入口合并到任务工作流页顶部。run 也不再作为独立详情页出现，而是任务工作流页中的分组行；Round 下钻进入 canonical 会话运行页，不再创建第二套 workbench 执行详情状态。

页面顶部显示面包屑导航：

```text
任务列表 > 任务01 > 工作流
会话 > task01 > run01 > round01 / attempt01
```

用户点击面包屑中的任意层级，可返回对应上级页面。

---

## 4. 页面文档
- [应用壳与一级导航](shell.md)
- [任务列表页](task-list.md)
- [任务详情页（已并入任务工作流页）](task-detail.md)
- [任务工作流页](task-workflow.md)
- [Round 详情页退役与迁移说明](round-detail.md)
- [Agent 管理页](agent-management.md)
- [上下文管理与角色批量导入](context-management.md)
- [设置页](settings.md)
- [连接与终端](terminal-and-connections.md)
- [WebView 兼容能力与分级降级](webview-compatibility.md)

---

## 5. 交互原则

### 5.1 一级功能与业务页面分离
- 左侧一级菜单只切换功能模块。
- 任务列表、任务工作流属于 workbench 任务编排页面；Round 执行详情进入会话运行页。
- 不应把 workflow DAG 直接放在应用首页。

### 5.2 桌面端使用直接操作
核心操作应通过：
- 按钮
- 菜单
- 右键菜单
- 面包屑
- 可点击节点
- 可点击 artifact / attachment
- 设置弹窗或设置页

不使用：
- slash command
- terminal 输入区
- chat input
- 自然语言命令解析

上述「不使用」适用于任务编排 / 会话等主路径。桌面端另有独立的受管「连接与终端」模块，提供本地 shell 与 SSH 终端用于受控测试环境排障，与主路径命令心智隔离，见 [连接与终端](terminal-and-connections.md)。

### 5.3 Canonical state 与观测信息分层
桌面端展示运行过程时必须区分：
- canonical state：task / run / round / node 的最终事实
- observability：events / logs / raw stream
- artifacts：runtime 规范化产物
- attachments：provider 或节点产生的附件

UI 不应根据日志直接推断 workflow 终局，终局状态以 canonical state 为准。

### 5.4 产物优先
任务编排不是看 Agent 说了什么，而是看：
- requirement 是否被满足
- workflow 执行到哪里
- 哪些节点产生了 artifacts / attachments
- validation 是否通过
- 失败时可从哪里恢复

### 5.5 工作台优先于数据看板
任务编排首页是任务工作台入口，不是运行态 KPI dashboard。

状态聚合能力应进入：
- 任务表格内的快捷筛选
- 状态筛选和关键字搜索
- 具体任务、run、round 的上下文信息

不在首页首屏展示页面级任务状态统计气泡或大数字 summary cards。

---

## 6. Tauri 2.x MVP 实现说明

开发者和 PR 使用 `npm run test:scripts` 运行脚本与主题 SDK 回归。在仓库根目录执行一次 `npm ci` 安装 Node 依赖。Agent Catalog 的增量构建测试还会调用 Cargo，PR 的 Web 检查任务会先配置稳定版 Rust。Claude capture 测试使用根包开发依赖 `split2`，实际运行诊断工具时再按其说明安装独立依赖。测试自动发现新增脚本，文件清单可通过 `npm run --silent test:scripts -- --list` 查看。PR 并行运行 Linux Rust 与 Web 检查，两者均成功时汇总检查 `verify` 通过。[全量回归提速实施方案](../../../开发计划/全量回归提速实施方案.md)

`npm run web:test` 和 `npm run web:test:coverage` 均覆盖两个 Vitest 项目。`web/tests/logic/` 下的纯逻辑测试使用 Node 环境；应用测试在原有环境中初始化翻译。可用 `npm run web:test -- --project=logic` 单独验证纯逻辑文件。

日常修改输入框高度交互，可执行 `npm run web:test -- web/tests/composer-resize.test.tsx` 验证真实手柄。修改 Rust 集成用例时，`cargo test -p gold-band --test ai_dynamic_node ai_dynamic_acceptance_continues` 只运行该目标下名称匹配的用例。完整 PR 工作流仍通过各自的全量入口验证两个模块。

修改可滚动 Tooltip 时，`npm run web:test -- web/tests/ui-tooltip-pointer-events-contract.test.ts` 会检查所有产品 JSX 文件。需要滚动的内容仍须显式开启指针事件，嵌套 Tooltip 分别验收。

桌面端 MVP 使用 Tauri 2.x + Vite + React + TypeScript 实现：
- Tauri 后端位于 `src-tauri/`，通过 path dependency 复用 Rust core 的 `App`、runtime、storage 与 config。
- 前端位于 `web/`，只负责桌面应用壳、页面栈、图形展示与直接操作。
- 前后端通过 Tauri commands 交换 view model，终局状态仍以 canonical state 为准。
- 桌面端 workspace 不依赖 Tauri 进程启动目录：启动时恢复用户记忆，或向上查找 `.gold-band/` 作为项目根；用户可通过原生目录选择器切换 workspace。
- 开发热加载启动命令为 `npm run dev`；需要固定当前源码快照、且不随前端或 Rust 文件修改热加载/重启时，使用默认渠道静态开发启动命令 `npm run dev:static`。该命令先将一次性 `web:build` 直接输出到本次进程独占的 `src-tauri/target/static-dev/<channel>/<snapshot>/frontend`，再让 Tauri `frontendDist` 只服务该不可变目录；退出后清理本次前端快照。后续其他进程改写 `web/dist` 不会触发当前客户端刷新，深层会话路由也不会在并行构建的清空窗口内落入临时 404。该模式同时关闭 Tauri source watcher，使用独立 Cargo target，并关闭 static dev 专用 Cargo dev profile 的 Rust debug symbols，避免与普通构建争用 Windows PDB 或触发容量限制；普通 `npm run dev` 的源码级调试能力不受影响。默认渠道构建命令为 `npm run build` / `npm run build:default`，wb 内网渠道本地临时构建命令为 `npm run build:wb`。本地渠道构建收集签名安装包和 `latest.json` 时，使用 Cargo 解析后的 target 目录（`cargo metadata` 的 `target_directory`，覆盖本机 `CARGO_TARGET_DIR` / `CARGO_BUILD_TARGET_DIR` 与用户或项目 `build.target-dir`），并回退仓库内 `target/` 与 `src-tauri/target/`；不得写死某台机器的绝对路径。渠道 Tauri overlay 把 `bundle.publisher` 固定为该渠道 `productName`，Windows 应用 exe 的 `ProductName` 与 `CompanyName`（厂商）使用同一产品名：`default` 为 `Gold Band`，`wb` 为 `MALING`；不得回退 identifier 第二段，也不另维护独立厂商字段。需要复现生产 WebView 问题时，在任一渠道构建命令后追加 `-- --devtools`；该参数保持 Cargo release profile，只启用项目 `support-devtools` feature，并在本次 Tauri overlay 中关闭 updater artifacts。诊断包可通过 macOS `Cmd+Option+I` 或 Windows/Linux `Ctrl+Shift+I` 打开 WebView DevTools；不得生成或覆盖渠道 `latest.json`、不得进入正式更新发布链路。普通本地构建和 GitHub 正式发布默认不携带该能力。
- wb 渠道因开启 metrics，`npm run build:wb` 在进入前端或 Tauri 构建前要求 `GOLD_BAND_METRICS_API_KEY`、有效的 `GOLD_BAND_WB_BASE_URL`、`GOLD_BAND_WB_MULTICA_URL` 和 `GOLD_BAND_WB_ONBOARDING_GUIDE_URL`；default 渠道不要求这些 WB 配置，`dev:wb` 不要求 metrics key，但必须配置 WB 服务基础地址、Multica 地址和引导文档链接。
- `web:build` 通过 TypeScript 原生增量检查复用本工作区的 `target/web-build.tsbuildinfo`。每次构建仍运行类型检查和 Vite 生产构建。内置主题 JSON 内容相同时保留原文件，减少 Cargo 对 Rust core 的无效重编。
- Windows 本地 `npm run build:wb`（含 `--critical`）仅对 `gold-band-desktop` 开启 Cargo release 增量编译。WB 版本号随构建时间变化，保留 Cargo 的 `target` 目录可复用未变化的桌面代码。首次建立缓存会增加编译时间和磁盘占用。Rust 核心库、其他渠道、非 Windows 平台、`--devtools` 诊断包和 GitHub 正式发布沿用原有编译配置。
- Windows 本地 `npm run build:wb` 的 NSIS 使用 ZLIB 压缩。版本、签名和更新清单由原渠道构建入口生成。GitHub 正式发布的压缩方式由基础 Tauri 打包配置决定。同一 EXE 的对照样本中，签名安装包生成由 67 秒降到 20 秒，体积由 36.7 MiB 增到 45.2 MiB。

- WB 渠道的本地开发与构建配置通过仓库根 `.env` 提供（`.env.example` 为字段模板，`.env` 已在 `.gitignore` 中忽略）。`dev-channel.mjs`、`dev-static-channel.mjs` 与 `build-channel.mjs` 三个入口统一用 `scripts/local-env.mjs` 加载它：已存在的环境变量优先，因此命令行显式导出和 CI Secret 不会被文件覆盖；`.env` 缺失时静默跳过，default 渠道无需任何配置即可启动。该机制存在的根因是 WB origin 与签名私钥只能来自 CI Secret 或团队口口相传，且 `check-wb-domain.mjs` 禁止真实 WB 域名进入仓库，导致本地新人无法自助启动。签名私钥必须区分两个 Tauri 变量：`TAURI_SIGNING_PRIVATE_KEY` 接收密钥内容本身，`TAURI_SIGNING_PRIVATE_KEY_PATH` 接收密钥文件路径；把路径写入前者会因 base64 解码失败而构建中断，且 `build-channel.mjs` 的 `${CHANNEL}_TAURI_SIGNING_PRIVATE_KEY` 兜底会把该值复制给前者，因此本地推荐只使用 `TAURI_SIGNING_PRIVATE_KEY_PATH`。
- 只有 Windows 开发环境时，可从 GitHub Actions 手动运行 `Build Intel macOS DevTools DMG`，由固定 `macos-15-intel` runner 执行 `npm run build -- --devtools`。工作流只上传保留 7 天的 Intel DMG Artifact，并校验 `.app` 的严格 codesign 完整性、主二进制包含 `x86_64` 且只生成一个 DMG；它不创建 tag、GitHub Release、`latest.json` 或 updater 资产。Apple Secrets 完整时复用正式 macOS 签名与公证配置，全部缺失时沿用 ad-hoc identity，部分缺失时直接失败，避免产出签名状态不明确的诊断包。
- Windows 应用图标使用单一多分辨率 `icon.ico` 同时服务开发窗口和生产 EXE；图层顺序固定为 `32 / 16 / 24 / 48 / 64 / 256`，且全部使用 32 位 RGBA。Tauri 在 Windows 下只解码 ICO 首层作为实时窗口图标，因此 32px 必须位于首层，避免 Windows 在常见任务栏 DPI 下把 16px 位图放大；其余图层继续供 EXE、资源管理器、开始菜单和安装包按目标尺寸选择。
- Tauri updater 按构建渠道内置更新配置：default 指向上游 GitHub Release `latest.json`，wb 指向 `configs/channels/wb.json` 中的内网更新地址；两个渠道内置不同 public key。2026-10-19 起，本 fork 的 GitHub 自动发布与手工重建均构建 `wb`（MALING），保留 Windows x64、Linux x64、macOS Intel、macOS Apple Silicon 四组 runner。WB 不再覆盖为仅 `nsis`，而是继承基础 Tauri 配置的 `bundle.targets: all`，由 Tauri 按宿主平台生成 Windows EXE/MSI、Linux AppImage/DEB/RPM、macOS DMG/App 及对应更新包。渠道身份与平台打包格式分离，不创建额外产品渠道。本地非 default 渠道使用时间戳/提交号版本，Windows 本地构建入口选择 NSIS 以满足 WiX 版本限制；该限制不进入正式发布配置，也不影响 Linux/macOS 原生打包。
- `Release Please` 由 `main` 或 `main_1.0.0` 的 push 触发，也可手动选择这两个分支之一补跑。`target-branch` 取 `github.ref_name`，仅在 push 的提交消息匹配当前分支的 Release Please PR 分支标识时跳过创建下一张 PR。两个分支共用仓库级 `vX.Y.Z` 标签，同一版本只合并一个目标分支的发布 PR。工作流创建 Draft Release 后确认标签指向发布提交，再构建、签名并上传产物，核对后由维护者手动发布。
- 手动运行 `Release` 重建时同样只允许选择这两个分支。预检从完整的 `refs/tags/<tag>` 解析提交，确认它是触发时所选分支的 `github.sha` 或其祖先。四个平台构建和更新清单生成都使用该标签解析出的提交，发布工具固定取自 `github.sha`。
- GitHub Actions 仅在执行前端生产构建的步骤设置 `NODE_OPTIONS=--max-old-space-size=4096`，将 Node.js 的 V8 老生代上限统一为 4 GiB。覆盖 `Release Please` 和 `Release` 的 Tauri 打包、Intel macOS DevTools DMG 打包及 PR 的 `npm run web:build`。Tauri 的 `beforeBuildCommand` 继承该设置，已安装的客户端不受影响。
- `0.x` 的 breaking change 继续提升 minor。正式包和 manifest 以 release tag 为唯一版本来源，不使用本地 WB 构建的时间戳后缀。两条 workflow 复用 `scripts/prepare-release-build.mjs`，从渠道配置生成 Tauri overlay 与 Release 名称，在安装前端依赖和打包前校验签名私钥与 metrics key。仓库 Actions Secrets 使用 `WB_TAURI_SIGNING_PRIVATE_KEY`、可选 `WB_TAURI_SIGNING_PRIVATE_KEY_PASSWORD`、`GOLD_BAND_METRICS_API_KEY` 和 `GOLD_BAND_WB_BASE_URL`；前两项映射到 Tauri 的标准环境变量，私钥必须与 WB 公钥配对。macOS 保留可选 Apple 证书/公证配置及应用签名验证。macOS arm64 使用 `macos-15`，x64 使用 `macos-15-intel`。
- GitHub 托管本次 release tag 的安装包、签名、校验和与多语言 manifest；manifest 内的 `platforms[*].url` 由渠道下载配置决定：配置了 `releaseBaseUrl` 时，自动发布、手工重建与本地渠道构建均使用该地址加 URL 编码后的文件名，不追加 GitHub tag 路径；未配置时沿用 GitHub 仓库/tag 下载地址。`generate-release-assets.mjs` 将渠道地址显式传给共享生成器，优先于环境中的 `RELEASE_BASE_URL`，七个 locale manifest 与 `latest.json` 使用同一规则。自定义地址模式在优先选择本次版本签名包时，保留文件名不含版本号的原生 macOS `.app.tar.gz` 更新包，不能因 Windows/Linux 包含版本号而漏掉 macOS 平台。正文产品名从渠道配置读取。WB Release 不上传硬编码指向上游 Gold Band 的 macOS 安装辅助脚本，用户使用本渠道 DMG。GitHub 附件发布不改写客户端内置更新地址：WB 仍通过 `updaterEndpoint` 查询内网，内网分发需另行部署清单引用的原文件名安装包和 `latest.json`；GitHub Release publish 后附件才对外可下载。PR checks 对完整合并树执行 `cargo fmt --all -- --check`，上游格式漂移必须先通过同一 formatter 收敛，不能因本次业务改动未触及对应 Rust 文件而绕过；跨平台文本契约按逻辑行断言，不绑定工作区的 LF/CRLF，依赖 Agent 可用性的运行夹具必须显式提供诊断事实。Runtime continue 的传输 prompt 保留隐藏控制段且对客投影只取 `display_text`；AI-DYNAMIC Merge 不拥有 completion contract，其 continue 隐藏段不得伪造 artifact 输出或 post-turn 归一化约束。
- PR 的 `verify-rust` 在测试阶段使用 Cargo 的 `--no-fail-fast`，单个测试目标失败后继续运行其余目标，最终任一目标失败仍阻止合并。编译错误仍可能阻止测试启动。依赖可用 Agent 的测试使用与实际启动配置匹配的诊断指纹。
- Windows release 包按 GUI 桌面应用启动，不附带 cmd 控制台窗口；仅 debug/dev 构建保留控制台输出以便开发调试；后台子进程通过统一 process helper 启动，ACP provider、Agent 诊断、Toast AUMID 注册等 npx/codex/reg/PowerShell 调用不弹控制台窗口。
- macOS release 不维护 signed/unsigned 两套产品逻辑。`tauri.conf.json` 默认使用 ad-hoc signing identity `-`；两种架构继续走同一 release job 和原文件名。CI 中 Apple 凭证全部缺失时只设置 `APPLE_SIGNING_IDENTITY=-`，部分缺失直接失败，完整时把全部凭证交给 Tauri bundler 签名、公证；构建后只做严格 codesign 完整性验证，不对未公证包执行必然失败的 Gatekeeper assess。
- 仓库保留面向上游 Gold Band/default 渠道的独立 macOS 安装脚本，供 Apple Developer Program 凭证尚未就绪时使用；本 fork 的 WB Release 不上传或使用该脚本，不在桌面产品内增加 unsigned 分支。脚本仅依赖 macOS 原生命令：latest tag 由 GitHub Release API 提供，DMG 与同名 `.sha256` sidecar 必须匹配，并在挂载后固定校验 `Gold Band.app`、bundle identifier 与 ad-hoc code signature；安装使用同文件系统暂存、旧版本备份和失败恢复，只有全部校验通过后才移除暂存 App 的 quarantine。历史无 checksum Release 不兼容。两条 WB release workflow 的汇总阶段为 DMG、macOS updater archive、Windows installer 和 Linux packages 流式生成 sidecar，内存占用不随资产大小增长；sidecar 与资产同源，只承担下载完整性和错配检查，不替代 Developer ID 与 Apple 公证。临时安装说明统一位于 `docs/guide/macos-install.md` 与 `docs/guide/macos-install.zh-CN.md`；英文和中文 README 只链接同语言指南，两份指南互设语言入口且共享相同命令块。上游 default 渠道用户通过其 GitHub Release 的 latest 资产地址把脚本下载到 macOS 用户临时目录，下载成功后直接执行，不需要 clone 仓库；脚本默认解析 latest 版本，下载失败不得继续执行旧文件或空脚本，普通执行仍保留终端 stdin 供覆盖确认使用。
- ACP、MCP stdio、Agent doctor 和登录 Shell PATH 探测统一由 `ManagedProcessGroup` 管理。Windows 使用 Job Object 并继承隐藏控制台标志，macOS/Linux 使用独立进程组和 TERM→宽限期→KILL；正常生命周期不再按单个 PID 清理，持久化 PID/PGID 适配器只用于崩溃后的下次启动恢复。

MVP 范围：
- 实现任务列表、任务工作流、Round 详情、Agent 管理和设置页；任务详情并入任务工作流页，run 详情并入工作流页 run 分组。
- Agent 管理负责维护已配置 agent type、执行命令、环境变量与诊断状态。
- Worker / Verify 节点必须显式声明 `provider`，当前语义为 managed agent type；运行时不提供默认 Claude 兜底。
- 知识库、模型管理保持一级导航占位。
- 任务编排主路径不提供 command bar、slash command、terminal input 或 chat input；受管「连接与终端」作为独立模块承载测试环境终端排障（见 [连接与终端](terminal-and-connections.md)）。

---

## 7. 2026-05-02 原型对齐记录

本轮前端实现按 `interaction/app/原型` 对齐桌面客户端：
- 应用壳保持左侧一级功能导航，右侧承载所有任务编排页面栈。
- 任务列表恢复原型中的“表格 + Task Preview”行为，单击预览、双击或按钮直接进入任务工作流。
- 工作流页恢复顶部模块条、task 指标条、原始 workflow 图与 execution history 两段式布局。
- Round 详情页恢复实际工作图、全局信息流和详情查看工作台。
- 设置页恢复 segmented theme 与语言选择，并保持用户级本地偏好语义。
- 浏览器调试环境下启用仅前端可见的 mock view model fallback，便于用 Vite/浏览器检查原型布局；Tauri 环境仍通过 commands 读取真实 canonical state。
- 默认桌面偏好改为 dark，避免 `system` 在浅色系统上破坏暗色原型的一致性；用户仍可在设置页显式选择 Light/System。

---

## 8. 2026-05-03 Tailwind/shadcn 重构记录

本轮桌面端前端从自定义全局 CSS 一次性迁移到 Tailwind CSS v4 + `shadcn@latest`：
- 基础控件优先采用 shadcn/ui 生成组件，包括 Button、Badge、Card、Table、Tabs、Select、Alert、Tooltip、Dropdown Menu、Scroll Area、Skeleton 等。
- Gold Band 暖金深色视觉语义沉淀为 Tailwind/shadcn token，保留 Light / Dark / System 主题偏好。
- 一级功能侧边栏 + 右侧递进式任务编排页面栈保持不变，未引入 command bar、terminal input 或 chat input。
- API/view model/runtime 操作合约保持不变，重构只替换视觉实现和组件组合方式。
- 状态色从全局 `.tone-*` class 改为显式语义映射，避免 Tailwind 动态 class 漏编译。
- 任务列表页继续使用 shadcn/ui 表格和按钮，但改为固定比例列宽、局部刷新进度反馈，并移除含义不清的更多菜单入口。

---

## 9. 2026-05-06 任务编排首页视觉修正记录

本轮基于桌面端截图反馈收敛任务编排首页视觉层级：
- 保持左侧一级功能导航 + 右侧递进式任务编排页面栈不变，未引入 command bar、terminal input 或 chat input。
- 首页 summary cards 从整卡状态色改为中性卡片表面 + 小面积状态强调，降低暖金色块和描边密度。
- 任务列表主区域缩小间距，表格继续使用 shadcn/ui Table、固定列宽和内部横向滚动，避免页面级横向溢出。
- Task Preview 改为固定 header + 内部 ScrollArea 的安全布局；执行统计在窄栏内单列展示，长 run id、中文/英文标签和按钮文案必须在卡片内换行或截断。
- 顶部 ModuleBar 与 action group 增加换行和最小宽度保护，避免按钮组在窄宽度下撑破内容区。

---

## 10. 2026-05-06 Task Preview Sheet 交互记录

本轮将任务列表预览从固定右栏改为 shadcn/ui Sheet 右侧抽屉：
- 首页主区域回到高密度任务列表，Task Preview 不再占用固定右栏宽度。
- 单击任务行打开右侧 Task Preview Sheet；抽屉已打开时单击另一任务行直接切换内容。
- Task Preview Sheet 使用非模态交互，不用遮罩阻塞列表；单击非任务区域、Escape 或关闭按钮收回。
- 抽屉内部继续保持固定 header + 内部滚动正文，执行统计、长 run id 和操作按钮必须在抽屉内安全换行或截断。

---

## 11. 2026-05-06 Round 详情抽屉化记录

本轮将 Round 详情页右侧常驻 Detail Viewer 改为 shadcn/ui Sheet 详情抽屉：
- 实际工作图和全局信息流默认占满主工作区宽度，详情不再长期挤压画布。
- 单击节点仍负责选择和更新下方上下文；双击节点、右键查看节点详情/会话、点击信息流条目会打开详情抽屉。
- 详情抽屉使用非模态、无遮罩交互；未固定时作为覆盖式 Sheet，固定后切换为右侧占位面板，让工作图和信息流自动收窄以便持续对照图和 JSON。
- 详情内容复用现有 DetailViewer 内容区和 CodeBlock，不自研基础抽屉控件。

---

## 12. 2026-05-06 浏览器调试 Deep Link 记录

本轮为桌面端 Web 调试模式补充轻量 deep link，不引入 React Router：
- `/tasks` 直达任务列表。
- `/tasks/:taskId/workflow` 直达指定任务工作流页。
- `/tasks/:taskId/runs/:runId/rounds/:roundId` 直达指定 Round 详情页。
- `/settings` 直达设置页。
- App 内部导航会同步 `history.pushState`，浏览器前进/后退通过 `popstate` 恢复页面状态。
- deep link 主要服务 Vite 浏览器调试和 agent-browser 验证；Tauri command、view model 与 canonical state 契约不变。

---

## 13. 2026-05-07 运行节点可读化记录

本轮修正任务工作流页和 Round 详情页中当前节点只显示内部 id 的问题：
- 当前状态、Run 分组行、Round 明细行和 Round header 均展示“节点类型 + 节点说明 + 原始 node id”。
- `run-tests` 等内部 id 继续保留用于定位 canonical state，但不再单独作为用户理解当前阶段的主文案。
- Round 详情实际工作图优先从 run 的 workflow snapshot 读取节点说明，避免真实执行图退化为纯 id 列表。

---

## 14. 2026-05-07 工作流蓝图默认折叠记录

本轮将任务工作流页的工作流改为默认折叠：
- 首屏优先展示 task 摘要、关键指标和运行记录，蓝图不再默认占据大块高度。
- 折叠态保留“工作流”标题与展开按钮，用户需要检查 authoring workflow 时再展开。
- 展开后仍显示 control 规则条与只读节点-边画布，不改变 Tauri command、view model 或 canonical state 契约。

---

## 15. 品牌 Logo 资源

当前桌面端品牌标识统一使用用户提供的 `gold-band-logo-final-v6-transparent.svg` 透明矢量 Logo：
- 左侧应用壳品牌区使用 `web/public/logo.svg`，保持 Gold Band 产品名和 AI Orchestrator 副标题不变；顶栏品牌框按正方形 Logo 使用 `24px × 24px` 尺寸，图片在可收缩内容区内保持 `contain`，品牌图形与标题共用标题栏垂直中心线。
- 浏览器调试 favicon 与 Web 侧品牌图共用同一 SVG，减少多份前端 Logo 资源漂移。
- README 头标也直接引用 `web/public/logo.svg`，避免展示独立旧图标。
- `src-tauri/icons/logo-source.svg` 是同一组矢量路径的 2048 正方形投影，Tauri 平台图标由它生成；平台 PNG 与 Windows `.ico` 的透明边缘必须保持预乘颜色正确，不得含低 Alpha 的白色 matte 污染，深色任务栏上不得出现白色晕边。macOS `.icns` 和其他平台资源继续使用同一品牌来源。

---

## 16. 2026-05-07 任务列表工作台化记录

本轮将任务编排首页从状态 summary cards 收敛为表格工作台：
- 移除页面级任务状态统计气泡，避免首页变成数据看板。
- `全部任务 / 运行中 / 已完成` 从 ModuleBar 移入任务表格工具条。
- 可恢复、失败、配置异常作为状态筛选出现，关键字搜索支持 ID、标题、需求和最新 Run。
- Workflow 和 Round 页面保留必要上下文摘要，但不把首页设计成 KPI dashboard。

---

## 17. 2026-05-07 UI 框架层级收敛记录

本轮将桌面端 UI 从多卡片、多色块拼贴收敛为更克制的工作台层级：
- 页面主体优先采用一个主工作面，内部用 section、低对比分隔线和留白组织内容。
- 卡片只用于真正独立的对象；设置项、字体选项、主题摘要和指标项不默认做成完整卡片。
- 所有主题共享同一套布局层级，主题 token 只负责换色，不改变页面结构。
- AppCard 与 Metric 默认弱化边框和阴影，减少浅黑色方块堆叠。

---

## 18. 2026-05-07 设置页主题选择器记录

本轮将设置页主题选择从 segmented Light / Dark / System 升级为 `Sync with OS` 开关 + 条件化主题摘要 + 抽屉式主题选择：
- `Sync with OS` 开启时保存 `desktopTheme = system`，并随操作系统浅色/深色变化自动解析到用户最近选择的对应模式主题。
- Light 分组提供瓷白和科技灰；瓷白作为浅色默认，科技灰提供更接近成熟桌面 AI 工具的冷中性灰工作区。
- Dark 分组提供石墨香槟 Gold Band 深色和新增终端黑主题。
- 主题和字体 token 继续沿用 Tailwind CSS v4 + shadcn/ui 的 semantic CSS variables；字体模型收敛为一个内置默认字体 `app-default`（MiSans）加一个本机字体下拉列表，不引入 command bar、terminal input 或聊天入口。

---

## 19. 2026-05-08 工作流入口抽屉化记录

本轮将任务工作流页的页面内“工作流”折叠条升级为顶部指标区的“工作流”生命周期卡片：
- 主页面只保留工作流状态与动作入口，状态包括未创建、有效、无效/校验失败等。
- 有效状态提供查看 / 修改，未创建状态提供新建工作流，无效或校验失败状态提供修复 / 修改。
- 点击动作打开右侧非模态工作流抽屉，抽屉内展示 workflow control 规则条与只读 workflow 图。
- 运行记录直接跟随 Header 下方展示，不再被工作流蓝图折叠条打断。

---

## 20. 2026-06-04 抽屉统一调宽记录

本轮为桌面端所有左右侧 Sheet 抽屉统一补齐拖拽调宽与本地宽度记忆：
- `SheetContent` 成为统一抽屉基座，右侧/左侧抽屉默认支持边缘拖拽调宽，不再要求每个页面单独实现。
- 各抽屉通过稳定的 `resizeStorageKey` 记忆最近一次宽度；同类抽屉下次打开时恢复用户上次使用的宽度。
- 首次打开时拖拽手柄不应抢占正文焦点；默认仅在边缘悬停时弱提示，拖拽过程中才高亮。
- 小窗口下宽度会继续受视口约束，避免抽屉被记忆宽度挤出屏幕。

---

## 9. 2026-05-04 工作流图视图记录

本轮桌面端工作流展示从卡片列表升级为真实节点-边图：
- 任务工作流页的原始 workflow 图使用只读画布，展示 authoring workflow 的节点、边、分支标签与 UML 风格节点卡片。
- Round 详情页的实际工作图使用可交互画布，支持缩放、平移、节点选中、双击详情和右键节点菜单。
- 图布局（2026-10-04 起）使用 ELK layered 自动排布，规则见 `task-workflow.md`；节点渲染使用 React/Tailwind/shadcn 组合，状态色仍来自 canonical state 的 status/outcome。
- 当前实现只改变图形表达方式，不改变 Tauri command、view model 或 runtime state 契约。

---

## 10. 2026-05-03 三页 IA 收敛记录

本轮桌面端任务编排主导航收敛为三页：
- 任务列表：展示 requirement 摘要、当前状态和 Task Preview，双击或按钮进入任务工作流。
- 任务工作流：承载 task context、工作流，以及按 run -> round 展开的执行历史；run 只作为分组行，不再打开独立详情页。
- Round 详情：保持左上实际工作图、左下全局信息流、右侧 Detail Viewer；日志、会话、artifact、attachment 都在右侧查看。

任务详情页面合并到任务工作流页顶部上下文，run 详情页面合并到工作流页的 run 分组与 Round 详情上下文。

---

## 11. 2026-06-18 系统通知干预弹窗

编排器在人工确认 / 权限请求 / 执行错误 / 进程中断四类暂停场景下，通过 OS 系统通知单一表面主动提醒用户：Windows 保留现有 Toast、按钮、AUMID 与图标实现，macOS/Linux 使用 `notify-rust` 的 typed `NotificationResponse`。Windows Toast 首次发送时会幂等注册 AUMID 与开始菜单快捷方式；该注册属于后台非交互流程，所有 `reg` / PowerShell helper 必须通过统一 process helper 隐藏控制台窗口。

交互约束：
- 系统通知展示时长由 `configs/app-config.toml` 的 `notificationAutoDismissTargetSecs` 统一管理，当前产品目标为 20 秒。Windows 原生 Toast 只提供 Short（约 7 秒）和 Long（约 25 秒）两档，因此按最近档位解析为非持久的 Long，实际约 25 秒后自动收起；Windows 仍可能按用户的辅助功能通知时长设置调整实际展示时间。未点击的通知保留在通知中心，避免用户错过关键提醒。
- 通知无解决闭环。点击「忽略」或「查看详情」时由后端清 dedup key，允许同节点再次弹出；横幅自然超时不代表业务问题已处理，不清理 dedup key。
- Windows 通知正文点击、Windows「查看详情」、macOS/Linux 默认点击与 `view` action 统一生成 `ViewActionPayload`。后端先将 payload 放入待导航队列，再恢复或重建 `main` 窗口并发送“导航可用”信号；前端先注册监听，再通过 `take_pending_intervention_navigations()` 原子排空。该数据/信号分层保证窗口销毁后重建时不会因事件早于监听器而丢失或重复导航。
- 「查看详情」按当前 uiMode deep link 到对应节点：工作台模式定位到 Round 详情并选中节点；会话模式定位到会话 run 并在 sessionTree 内匹配节点 session。
- 弹窗只承载「提醒 + 跳转」，不承载决策本身——权限/人工确认的 Allow/Reject 仍走主干卡片与命令，与弹窗点掉是两个独立动作。

> 2026-06-19 更新：移除程序内部右上角弹窗，仅保留 OS 系统级 Toast。

数据契约与实现记录见 `docs/gold-band/开发计划/新增流程/系统通知干预弹窗.md`。

---

## 13. 2026-08-16 悬浮提示组件统一

- 桌面端产品提示统一消费项目 shadcn/Radix Tooltip 与全局 Provider，浏览器原生 `title` 不再承担视觉提示；`aria-label` 继续独立提供图标按钮的无障碍名称。详细交互约束以 `docs/gold-band/rules/ui-interaction.md` 为唯一真源。
- 统一范围覆盖窗口标题栏、工作流节点快捷操作与画布控制、会话/ACP 消息及 composer、轮次文件变更、附件、文件与源码管理、运行模式和定时任务页面，以及 Markdown 代码复制与图片下载控制。
- React Flow 与 Streamdown 等依赖会间接创建原生 `title` 的控制项必须通过官方扩展接口组合现有 Tooltip，保留原有缩放、复制、图片加载/下载、键盘 focus 和流式渲染能力，不修改依赖源码或在运行时扫描、删除 DOM 属性。
- React Flow 画布控制继续使用统一的 Lucide 线性图标；组合 `ControlButton` 时必须在工作流画布样式边界显式恢复 `fill: none / stroke: currentColor`，不得让依赖针对自带填充图标的通用 SVG 样式吞掉放大、缩小图标中的 `+ / −` 语义。
- Tooltip 只投影已有标签或路径，不新增业务状态；内容过长时允许换行或安全断词，提示层不得改变原控件布局与点击目标。

---

## 12. 一句话总结

> 桌面端的基础模型是“左侧一级功能导航 + 右侧递进式任务编排页面栈”，任务从列表进入工作流，再进入 Round 详情查看节点、日志、会话、artifact 与 attachment。


### WB 服务地址构建注入

WB 渠道以 `GOLD_BAND_WB_BASE_URL` 为服务地址、`GOLD_BAND_WB_MULTICA_URL` 为 Multica 地址的构建期事实源，配置模板分别使用 `${GOLD_BAND_WB_BASE_URL}` 与 `${GOLD_BAND_WB_MULTICA_URL}` 引用。本地开发和构建须同时设置这两个变量，正式发布由同名 GitHub Actions Secret 注入；缺失或不是不含路径、凭据、查询和片段的 HTTP(S) origin 时构建失败。更新、发布资源、指标、MCP、帮助信息和官网书签从基础地址派生；Multica 使用独立注入的地址，不再从基础地址派生端口。地址会进入客户端和发布产物，注入不提供运行时保密性。

WB 引导的 Git 和运行环境步骤共用独立的 `GOLD_BAND_WB_ONBOARDING_GUIDE_URL`。本地开发和构建在仓库根目录 `.env` 中用双引号包裹完整 HTTP(S) 链接，避免锚点被解析成注释。两条发布工作流使用同名 GitHub Actions Secret。允许路径、查询和锚点，缺失、格式错误或含账号密码会阻止 WB 构建。文档地址会写入客户端，请勿放入访问令牌。默认渠道无需以上三个地址。
