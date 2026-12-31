//! Multica 执行记录（transcript）实时上报。
//!
//! 目标：执行 multica 远程任务时，把模型文本、工具调用/结果、运行期错误、**用户输入
//! （初始需求原话 + 中途插话）**按批上报到 `POST /api/daemon/tasks/{taskId}/report`，
//! 同一接口分批上报累计用量和收尾时的 Git 仓库信息。
//!
//! 组成：
//! - [`model`]: 线上 DTO、消息类型与全部硬上限
//! - [`projector`]: `AcpUiEvent` → 消息 的纯投影（文本快照差量、工具 use/result 配对、
//!   用户消息回声过滤与初始输入去重）
//! - [`tool_input`]: 工具输入归一化（multica 三种约定形状 + Codex `apply_patch` 解析）
//! - [`reporter`]: 500ms 批 flush、seq 分配、终态排空、用量累计
//!
//! 设计约束（见《云端工作流与任务交付》附"执行记录实时上报的设计约束"）：
//! - 只上报已领取或归属可证的追问，普通本地事件只查有界内存索引。
//! - 观测点在 live emitter 的 IPC 压缩之前，因此工具输入/输出取得到完整 `raw`。
//! - 失败即丢、不重试；seq 作用域 = 服务端 task_id，claim 的新 task 从 1 开始。
//! - 没有可信 Runtime 绑定的历史水位只参与本地索引维护，不能用于启动发送；
//!   不为普通本地事件扫描文件或缓存未确定的归属。
//! - 终态排空消息与用量；技术失败可上报错误，本地成功不提交业务结论。
//! - 初始输入在 reporter 构造期占住 outbox 最前部（→ seq=1）；中途插话走同一观测点、
//!   同一批队列，与 agent 事件混批、同频率 flush——没有独立的用户输入通道。

pub(crate) mod git_report;
pub(crate) mod model;
mod projector;
mod registry;
mod reporter;
mod tool_input;

pub(crate) use model::DRAIN_TIMEOUT;

#[cfg(test)]
pub(crate) const REPORT_OK: &str =
    r#"{"status":"ok","supported_reports":["messages","usage","git_repositories"]}"#;
pub use registry::TranscriptRegistry;
#[cfg(test)]
pub(crate) use reporter::launch_pending_start;
pub(crate) use reporter::{
    StartupTranscripts, accumulate_usage, finish_run, native_prompt_started, observe, origin,
    report_error, safe_component,
};
