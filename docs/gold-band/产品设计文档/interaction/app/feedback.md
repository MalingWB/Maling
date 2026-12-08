# 用户反馈上报

## 1. 一句话定义

用户反馈上报是桌面端的渠道能力：用户主动提交问题描述，可选择截图、运行日志和一个关联会话，由后端在可信边界内解析、规范化并上传到码灵控制台。

当前 MVP 只实现主动反馈；崩溃自动收集不在本期范围。

---

## 2. 能力与入口

- 渠道配置通过 `feedbackEnabled` 显式声明能力：`wb=true`，默认渠道为 `false`。
- `AppInfoVm.feedbackEnabled` 是前端唯一入口判断，不根据渠道名称猜能力。
- 共享顶栏仅在能力启用时展示「帮助 → 用户反馈」。
- Tauri command 在后端再次校验能力；隐藏 UI 不是安全边界，未启用渠道直接返回 `feedback.disabled`。
- `feedbackEnabled` 是编译期渠道能力，不是用户偏好，不新增运行时开关或兼容入口。

---

## 3. Dialog 与交互

Dialog 复用 shadcn/ui `Dialog`、`Textarea`、`Switch`、`Button` 和现有附件组件。关联会话使用 `Popover + Command` 单选，工作空间筛选使用共享 `Select`。

| 字段 | 必填 | 约束 |
| --- | --- | --- |
| 问题描述 | 是 | 1–2000 字符 |
| 关联会话 | 否 | 展开后可选择当前会话或跨工作空间的近期会话，也可按标题或任务 ID 查找历史会话 |
| 截图 | 否 | 0–4 张；PNG/JPEG/WebP；单张输入及规范化输出均 ≤5 MiB |
| 上传日志 | 否 | 默认开启；只上传运行日志尾部 512 KiB |

截图交互支持隐藏的原生 HTML file input、拖放和剪贴板粘贴。反馈流程不调用返回本地路径的 Tauri 通用文件选择器；提交时只序列化浏览器 `File` 的 `{name,mime,size,dataBase64}`。无法取得 `File` 内容的 path-only 附件不得提交。

反馈入口记录当时正在查看的会话，关联字段默认为“不关联会话”。展开选择器后先显示当前会话，再显示全局最近活动的会话。每行提供标题、所属工作空间、任务 ID 和可用的活动时间。有多个工作空间时可缩小范围，标题允许输入中文短词。候选以稳定游标逐页读取，选择器只显示当前页，已选项在搜索或翻页后仍可预览及提交。

用户选中会话后才检查归档，并在原位显示未压缩大小和文件数。检查中、检查失败或归档超限时禁用附带会话的提交。用户可重试、重选，或解除关联后提交描述、截图与日志。

关联会话标题受 Dialog 卡片宽度约束。关闭态单行省略，展开态在内部滚动区安全换行，连续任务 ID 也可断行。工作空间筛选位于候选列表上方。会话 Popover 与工作空间 Select 共用反馈 Dialog 的浮层容器，筛选菜单展开时显示在候选面板之上。菜单跟随控件宽度并受视口约束，长工作空间名在菜单内换行。窄窗口内候选独立滚动，搜索、筛选和翻页按钮保留在视口内。

打开选择器后聚焦搜索框。点击工作空间选项或在该选项上按 Enter 应用筛选，保留搜索词并加载第一页候选。焦点在搜索框时，Enter 确认高亮会话。焦点在翻页或候选重试按钮时，Enter 只执行该按钮操作，并将焦点移回搜索框。已选会话及归档预览继续保留。

上传期间禁止重复提交和关闭。成功后展示简短成功状态并关闭；失败时保留 Dialog 和用户输入，前端按错误码展示本地化文案。

---

## 4. 数据与信任边界

### 4.1 输入模型

前端只传业务标识和内容，不传后端读取路径：

```text
FeedbackInput {
  description
  projectId? + taskId? + taskUuid?
  screenshots[] { name, mime, size, dataBase64 }
  includeLogs
}
```

`projectId` 与 `taskId` 必须同时存在或同时为空。有实例 UUID 时，预览及提交同时校验 `taskUuid`，防止本地任务 ID 重用后附上另一条会话。任务 UUID 用于本机校验，multipart 元数据仍使用项目 ID 和任务 ID。

`list_feedback_session_candidates` 仅在关联选择器展开后调用，默认 20 条，最多 50 条。返回项目、任务标识、标题、工作空间名、活动时间及可用的任务 UUID。排序按活动时间、任务序号、项目 ID、任务 ID 倒序，数据库按已注册工作空间过滤后再分页。目录发现完成后，索引就绪状态取决于本次查询范围内的工作空间。准备未完成时保留已返回的候选和当前会话，重试按钮重新读取候选和就绪状态。

### 4.2 会话解析

- 后端从全局 `StateConfig.conversationWorkspaces` 解析 `projectId`，再构造 workspace-scoped `App`。
- `taskId` 必须是单一安全路径组件；校验不依赖宿主操作系统的路径语义，始终显式拒绝绝对路径、`.`、`..`、斜杠和反斜杠穿越。
- 任务目录及每个文件均 canonicalize，并验证仍位于 canonical `tasks_dir/taskId` 下。
- 目录遍历使用 `walkdir` 且 `follow_links(false)`；符号链接不进入归档。
- 未知项目、未知任务、已被移除的任务统一返回 `feedback.session-not-found`。

### 4.3 截图规范化

- base64 解码前后都执行大小校验，并核对声明 `size`。
- 只允许实际格式与 MIME 一致的 PNG/JPEG/WebP。
- 解码器设置最大宽高和内存分配限制，拒绝超大尺寸与解压炸弹。
- 所有截图重新编码为 PNG，剥离原始元数据；multipart 固定使用 `image/png` 和序号文件名。

### 4.4 归档与请求资源策略

| 资源 | 上限 |
| --- | ---: |
| 描述 | 2000 字符 |
| 截图数量 | 4 |
| 单张截图输入/规范化输出 | 5 MiB |
| 会话归档未压缩总量 | 100 MiB |
| 会话归档压缩后总量 | 20 MiB |
| 会话归档文件数 | 5000 |
| 日志尾部 | 512 KiB |
| 单次请求有效载荷 | 30 MiB |

预览与提交共用同一个 `ArchivePlan` 规则。ZIP 在 blocking worker 中流式写入 `NamedTempFile`，HTTP multipart 通过 `ReaderStream` 读取临时文件，不把完整归档堆入内存；提交时重新检查文件元数据、压缩后大小和总请求大小。

---

## 5. Multipart 契约

固定顺序为：

1. `metadata`：JSON 文本，始终存在。
2. `description`：UTF-8 文本，始终存在。
3. `log`：可选，`text/plain`。
4. `session_archive`：可选，`application/zip`。
5. `screenshot_0..n`：可选，规范化后的 `image/png`。

metadata 使用 `sessionProjectId` / `sessionTaskId`，不上传用户本地 workspace 绝对路径；同时包含用户标识、客户端版本、上报时间、附件标志和计数。

endpoint 与认证复用 metrics 通道：`{metrics_base_url}/api/client-report/feedback` 和 `X-Maling-Report-Key`。HTTP 客户端设置连接超时与请求总超时。诊断写入 `metrics.log`，返回给前端的错误参数不包含 reqwest 原始错误或对客文案。

---

## 6. 错误协议

后端沿用 `CommandErrorVm { code, params }`，前端按 `code` 本地化：

| code | 场景 |
| --- | --- |
| `feedback.disabled` | 当前渠道未启用反馈能力 |
| `feedback.endpoint-unconfigured` | 上报地址未配置 |
| `feedback.validation-failed` | 描述、会话组合或基础输入无效 |
| `feedback.session-not-found` | 项目或任务无法在后端可信状态中解析 |
| `feedback.attachment-invalid` | base64、MIME、图片格式或解码无效 |
| `feedback.payload-too-large` | 截图、归档或整次请求超过资源策略 |
| `feedback.network-failed` | 连接、DNS 或超时失败 |
| `feedback.server-error` | 服务端非成功响应或客户端内部构造失败 |

服务端非成功状态可返回数字 `status` 参数；网络错误的原始字符串只写诊断日志，不进入 command 响应。

---

## 7. 非本期

- panic hook 与下次启动崩溃上报。
- 自动截屏。
- reportId / 工单追踪入口。
- 自动敏感信息过滤；当前通过明确知情提示让用户决定是否提交日志和会话归档。
