//! multica 远程任务接入（码灵作为 multica daemon 角色）。
//!
//! 登录、Runtime 注册、心跳、技能和工作空间绑定独立于任务交付。
//! 看板按当前注册读取远端任务，独立于本地执行记录；生命周期事件用于会话绑定、消息、用量及技术失败，
//! 不从本地成功或聊天内容推导远端业务结论。

pub(crate) mod attention;
pub mod board;
pub mod bridge;
pub mod client;
pub mod commands;
pub mod config;
pub mod error;
pub mod local_skills;
pub mod loop_;
mod markdown_source;
pub mod runtime_assets;
pub mod skill_pull;
pub mod state;
pub(crate) mod task;
pub mod transcript;
pub mod vm;

pub use client::MulticaClient;
pub use config::{
    MulticaSettingsVm, apply_multica_connection_address, clear_multica_session,
    clear_multica_state_indices, clear_multica_workspace_bindings, ensure_daemon_id, get_pat,
    multica_account_changed, multica_app_url, multica_base_url, multica_base_url_for_settings,
    multica_settings,
};
pub use error::MulticaError;
pub use loop_::start_multica_loop;
pub use skill_pull::MulticaSkillPullCancel;
pub use state::{MulticaConnectCancel, shared_state};
