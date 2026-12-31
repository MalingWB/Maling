//! multica 错误类型与 `CommandErrorVm` 映射（开发设计 2.2.8 / 第 5 章码表）。
//!
//! 后端只返回 `{ code, params }`，**不含任何对客文案**；前端按 `code` 查 i18n 文案。
//! 通用 HTTP 错误映射（client.rs `map_status`）：401→token-invalid、403→auth-failed、
//! 404→task-not-found、409→claim-conflict。`/report` 的 409 表示任务已不可上报。

use serde_json::{Value, json};

/// multica 模块统一错误。
///
/// 命令层经 `command_error`（commands.rs）downcast 后映射为
/// `CommandErrorVm { code: "multica.<reason>", params }`。
#[derive(Debug, thiserror::Error)]
pub enum MulticaError {
    #[error("multica not configured")]
    NotConfigured,
    #[error("multica auth failed: {0}")]
    AuthFailed(String),
    /// PAT 已失效（HTTP 401：过期/吊销）。与 403 的 [`MulticaError::AuthFailed`] 分流——401 是
    /// 凭据本身失效，重新登录即恢复（心跳循环置 `auth_invalidated`，看板转「登录已失效，
    /// 请重新连接」）；403 是权限不足，重登录无济于事，维持既有 auth-failed 语义。
    #[error("multica token invalid: {0}")]
    TokenInvalid(String),
    #[error("multica network failed: {0}")]
    NetworkFailed(String),
    #[error("multica register failed: {0}")]
    RegisterFailed(String),
    #[error("multica runtime busy")]
    RuntimeBusy,
    #[error("multica claim forbidden")]
    ClaimForbidden,
    #[error("multica claim unconfirmed")]
    ClaimUnconfirmed,
    #[error("multica invalid claim response")]
    ClaimInvalidResponse,
    #[error("multica claim conflict")]
    ClaimConflict,
    #[error("multica node delivery unavailable")]
    NodeDeliveryUnavailable,
    #[error("multica task not found")]
    TaskNotFound,
    #[error("multica task not reportable")]
    TaskNotReportable,
    #[error("multica invalid task report")]
    InvalidTaskReport,
    #[error("multica unsupported task report")]
    UnsupportedTaskReport,
    #[error("remote history busy")]
    HistoryBusy,
    #[error("multica runtime offline")]
    RuntimeOffline,
    /// 连接地址非法或两参数（base/app）不配套（一 Some 一 None）。
    #[error("multica invalid connection address")]
    InvalidAddress,
    /// 用户在浏览器登录等待期间主动取消（连接弹窗「取消连接」）。非失败：前端静默关闭弹窗。
    #[error("multica connect cancelled by user")]
    ConnectCancelled,
}

impl MulticaError {
    /// 错误码（kebab-case）。命名空间 = 层级归属（远程来源解耦设计 §4.3）：通用层结构错误用
    /// `remote.*`（NotConfigured = 来源未配置）；其余协议/连接域错误保留 `multica.` 前缀。
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotConfigured => "remote.source-not-configured",
            Self::AuthFailed(_) => "multica.auth-failed",
            Self::TokenInvalid(_) => "multica.token-invalid",
            Self::NetworkFailed(_) => "multica.network-failed",
            Self::RegisterFailed(_) => "multica.register-failed",
            Self::RuntimeBusy => "multica.runtime-busy",
            Self::ClaimForbidden => "multica.claim-forbidden",
            Self::ClaimUnconfirmed => "multica.claim-unconfirmed",
            Self::ClaimInvalidResponse => "multica.claim-invalid-response",
            Self::ClaimConflict => "multica.claim-conflict",
            Self::NodeDeliveryUnavailable => "multica.node-delivery-unavailable",
            Self::TaskNotFound => "multica.task-not-found",
            Self::TaskNotReportable => "multica.task-not-reportable",
            Self::InvalidTaskReport => "multica.invalid-task-report",
            Self::UnsupportedTaskReport => "multica.unsupported-task-report",
            Self::HistoryBusy => "remote.history-busy",
            Self::RuntimeOffline => "multica.runtime-offline",
            Self::InvalidAddress => "multica.invalid-address",
            Self::ConnectCancelled => "multica.connect-cancelled",
        }
    }

    /// `/report` 返回 401/403/404/409 时停止该任务后续上报，其余失败只影响当前批次。
    pub(crate) fn stops_reporting(&self) -> bool {
        matches!(
            self,
            Self::TokenInvalid(_)
                | Self::AuthFailed(_)
                | Self::TaskNotFound
                | Self::TaskNotReportable
        )
    }

    /// 错误参数（上下文，无对客文案）。
    pub fn params(&self) -> Value {
        match self {
            Self::AuthFailed(msg)
            | Self::TokenInvalid(msg)
            | Self::NetworkFailed(msg)
            | Self::RegisterFailed(msg) => {
                json!({ "message": msg })
            }
            _ => json!({}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::MulticaError;

    #[test]
    fn codes_use_multica_kebab_prefix() {
        assert_eq!(
            MulticaError::NotConfigured.code(),
            "remote.source-not-configured"
        );
        assert_eq!(
            MulticaError::AuthFailed("401".into()).code(),
            "multica.auth-failed"
        );
        assert_eq!(
            MulticaError::TokenInvalid("expired".into()).code(),
            "multica.token-invalid"
        );
        assert_eq!(
            MulticaError::NetworkFailed("timeout".into()).code(),
            "multica.network-failed"
        );
        assert_eq!(
            MulticaError::RegisterFailed("x".into()).code(),
            "multica.register-failed"
        );
        assert_eq!(MulticaError::ClaimConflict.code(), "multica.claim-conflict");
        assert_eq!(MulticaError::TaskNotFound.code(), "multica.task-not-found");
        assert_eq!(
            MulticaError::RuntimeOffline.code(),
            "multica.runtime-offline"
        );
        assert_eq!(
            MulticaError::InvalidAddress.code(),
            "multica.invalid-address"
        );
        assert_eq!(
            MulticaError::ConnectCancelled.code(),
            "multica.connect-cancelled"
        );
        assert_eq!(
            MulticaError::NodeDeliveryUnavailable.code(),
            "multica.node-delivery-unavailable"
        );
    }

    #[test]
    fn params_carry_message_context_without_user_copy() {
        assert_eq!(
            MulticaError::AuthFailed("jwt expired".into()).params(),
            serde_json::json!({ "message": "jwt expired" })
        );
        // 无上下文的变体返回空对象，绝不内嵌对客文案。
        assert_eq!(MulticaError::ClaimConflict.params(), serde_json::json!({}));
        assert_eq!(MulticaError::TaskNotFound.params(), serde_json::json!({}));
    }
}
