//! 失败原因 → 本地化文案键。请求失败按 `ErrorReason`；任务自身的失败按云端错误码。

use fluxdown_protocol::{
    ApplicationErrorCode, ErrorReason, OfflinePhase, OfflineTaskDto, OfflineTaskErrorDto,
    RpcErrorData,
};

use super::text;
use crate::strings;

/// 一次请求失败对应的文案键；没有细分原因时回退通用失败。
pub(crate) fn reason_key(reason: ErrorReason) -> Option<&'static str> {
    Some(match reason {
        ErrorReason::SessionExpired => strings::ERROR_SESSION_EXPIRED,
        ErrorReason::CloudUnreachable => strings::ERROR_CLOUD_UNREACHABLE,
        ErrorReason::RateLimited => strings::ERROR_RATE_LIMITED,
        ErrorReason::OfflineDisabled => strings::ERROR_DISABLED,
        ErrorReason::OfflineQuotaExceeded => strings::ERROR_QUOTA_EXCEEDED,
        ErrorReason::OfflineSourceInvalid => strings::ERROR_SOURCE_INVALID,
        ErrorReason::OfflineSourceUnsupported => strings::ERROR_SOURCE_UNSUPPORTED,
        ErrorReason::OfflineDeliveryUnavailable => strings::ERROR_DELIVERY_UNAVAILABLE,
        ErrorReason::OfflineContentBlocked => strings::ERROR_CONTENT_BLOCKED,
        ErrorReason::OfflineNotReady => strings::ERROR_NOT_READY,
        ErrorReason::OfflineDeliveryMonthlyExceeded => strings::DELIVERY_EXHAUSTED,
        ErrorReason::OfflineDeliveryDailyExceeded => strings::ERROR_DELIVERY_DAILY_EXCEEDED,
        _ => return None,
    })
}

pub(crate) fn error_key(error: &RpcErrorData) -> &'static str {
    if let Some(key) = error.reason.and_then(reason_key) {
        return key;
    }
    match error.code {
        ApplicationErrorCode::NotFound => strings::ERROR_NOT_FOUND,
        ApplicationErrorCode::Unauthorized => strings::ERROR_SESSION_EXPIRED,
        _ => strings::ACTION_FAILED,
    }
}

/// 未登录或会话失效：页面改显示登录提示，而不是错误。
pub(crate) fn is_signed_out(error: &RpcErrorData) -> bool {
    error.reason == Some(ErrorReason::SessionExpired)
        || (error.reason.is_none() && error.code == ApplicationErrorCode::Unauthorized)
}

/// 当前套餐未开通：页面改显示「查看套餐」提示。
pub(crate) fn is_disabled(error: &RpcErrorData) -> bool {
    error.reason == Some(ErrorReason::OfflineDisabled)
}

/// 取回额度用完（本月额度或每日上限）：额度指示需要刷新。
pub(crate) fn is_delivery_exhausted(error: &RpcErrorData) -> bool {
    matches!(
        error.reason,
        Some(
            ErrorReason::OfflineDeliveryMonthlyExceeded | ErrorReason::OfflineDeliveryDailyExceeded
        )
    )
}

/// 批量新建时遇到这类失败就不再继续：后面的来源只会同样失败（或加重限流）。
pub(crate) fn stops_batch(error: &RpcErrorData) -> bool {
    is_signed_out(error)
        || is_disabled(error)
        || matches!(
            error.reason,
            Some(
                ErrorReason::RateLimited
                    | ErrorReason::CloudUnreachable
                    | ErrorReason::OfflineQuotaExceeded
            )
        )
}

/// 任务已不存在。
pub(crate) fn is_not_found(error: &RpcErrorData) -> bool {
    error.code == ApplicationErrorCode::NotFound && error.reason.is_none()
}

/// 任务失败行的展示内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TaskFailure {
    /// 已知错误码：本地化文案键。
    Known(&'static str),
    /// 未知错误码且云端给了说明：直接显示（已清掉控制字符）。
    Message(String),
    /// 未知错误码且没有说明：通用失败。
    Generic,
}

pub(crate) fn task_failure(error: &OfflineTaskErrorDto) -> TaskFailure {
    let key = match error.code.as_str() {
        "content_blocked" => Some(strings::TASK_ERROR_CONTENT_BLOCKED),
        "offline_quota_exceeded" => Some(strings::TASK_ERROR_QUOTA),
        "account_disabled" => Some(strings::TASK_ERROR_ACCOUNT_DISABLED),
        "source_invalid" => Some(strings::TASK_ERROR_SOURCE_INVALID),
        "stalled" => Some(strings::TASK_ERROR_STALLED),
        "source_unreachable" => Some(strings::TASK_ERROR_SOURCE_UNREACHABLE),
        "source_unsupported" => Some(strings::TASK_ERROR_SOURCE_UNSUPPORTED),
        "source_needs_context" => Some(strings::TASK_ERROR_SOURCE_NEEDS_CONTEXT),
        _ => None,
    };
    if let Some(key) = key {
        return TaskFailure::Known(key);
    }
    // 云端已把原因提炼成给用户看的说明：未知码与 `fetch_failed` 优先显示它；
    // 没有说明时 `fetch_failed` 退回固定文案，其余退回通用失败。
    let message = text::sanitize(&error.message);
    if !message.is_empty() {
        TaskFailure::Message(message)
    } else if error.code == "fetch_failed" {
        TaskFailure::Known(strings::TASK_ERROR_FETCH_FAILED)
    } else {
        TaskFailure::Generic
    }
}

/// 失败后重试期间的行内说明形态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetryStage {
    /// 排队等待下一次尝试（退避期）。
    Waiting,
    /// 新一次尝试已开始但还没有进展（云端在真实进度出现后才清空上次原因）。
    Retrying,
}

/// 任务正处于失败后的重试：非终态、仍在排队 / 探测 / 下载，且云端保留着上次失败原因。
pub(crate) fn retry_stage(task: &OfflineTaskDto) -> Option<RetryStage> {
    task.error.as_ref()?;
    match task.phase {
        OfflinePhase::Queued => Some(RetryStage::Waiting),
        OfflinePhase::Probing | OfflinePhase::Fetching => Some(RetryStage::Retrying),
        _ => None,
    }
}

/// 第几次：云端 `attempts` 是已开始的取源次数（含进行中的这次）；旧云端不发时按 1 计。
pub(crate) fn retry_attempt(task: &OfflineTaskDto) -> u32 {
    task.attempts.max(1)
}

/// 重试说明的文案键；只有「等待重试」有倒计时变体。
pub(crate) fn retry_key(stage: RetryStage, with_countdown: bool) -> &'static str {
    match (stage, with_countdown) {
        (RetryStage::Waiting, true) => strings::RETRY_WAITING_IN,
        (RetryStage::Waiting, false) => strings::RETRY_WAITING,
        (RetryStage::Retrying, _) => strings::RETRYING,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(code: ApplicationErrorCode, reason: Option<ErrorReason>) -> RpcErrorData {
        let data = RpcErrorData::new(code, false);
        match reason {
            Some(reason) => data.with_reason(reason),
            None => data,
        }
    }

    #[test]
    fn batches_stop_on_account_or_capacity_failures_only() {
        let reason = |reason| error(ApplicationErrorCode::Unavailable, Some(reason));
        assert!(stops_batch(&reason(ErrorReason::SessionExpired)));
        assert!(stops_batch(&reason(ErrorReason::OfflineDisabled)));
        assert!(stops_batch(&reason(ErrorReason::RateLimited)));
        assert!(stops_batch(&reason(ErrorReason::CloudUnreachable)));
        assert!(stops_batch(&reason(ErrorReason::OfflineQuotaExceeded)));
        // 单个来源自身的问题不影响其余来源。
        assert!(!stops_batch(&reason(ErrorReason::OfflineSourceInvalid)));
        assert!(!stops_batch(&reason(ErrorReason::OfflineContentBlocked)));
        assert!(!stops_batch(&error(ApplicationErrorCode::Internal, None)));
    }

    #[test]
    fn reasons_win_over_codes() {
        let data = error(
            ApplicationErrorCode::Unavailable,
            Some(ErrorReason::CloudUnreachable),
        );
        assert_eq!(error_key(&data), strings::ERROR_CLOUD_UNREACHABLE);
        let data = error(
            ApplicationErrorCode::InvalidArgument,
            Some(ErrorReason::OfflineSourceInvalid),
        );
        assert_eq!(error_key(&data), strings::ERROR_SOURCE_INVALID);
    }

    #[test]
    fn codes_without_a_reason_fall_back() {
        assert_eq!(
            error_key(&error(ApplicationErrorCode::NotFound, None)),
            strings::ERROR_NOT_FOUND
        );
        assert_eq!(
            error_key(&error(ApplicationErrorCode::Internal, None)),
            strings::ACTION_FAILED
        );
        // 不认识的细分原因同样回退到按码的文案。
        assert_eq!(
            error_key(&error(
                ApplicationErrorCode::Internal,
                Some(ErrorReason::Unknown)
            )),
            strings::ACTION_FAILED
        );
    }

    #[test]
    fn signed_out_and_disabled_and_not_found_are_distinguished() {
        assert!(is_signed_out(&error(
            ApplicationErrorCode::Unauthorized,
            Some(ErrorReason::SessionExpired)
        )));
        assert!(is_signed_out(&error(
            ApplicationErrorCode::Unauthorized,
            None
        )));
        assert!(!is_signed_out(&error(
            ApplicationErrorCode::Unavailable,
            Some(ErrorReason::CloudUnreachable)
        )));
        assert!(is_disabled(&error(
            ApplicationErrorCode::Unauthorized,
            Some(ErrorReason::OfflineDisabled)
        )));
        assert!(is_not_found(&error(ApplicationErrorCode::NotFound, None)));
        assert!(!is_not_found(&error(
            ApplicationErrorCode::NotFound,
            Some(ErrorReason::OfflineNotReady)
        )));
    }

    fn task_error(code: &str, message: &str) -> OfflineTaskErrorDto {
        OfflineTaskErrorDto {
            code: code.to_owned(),
            message: message.to_owned(),
        }
    }

    #[test]
    fn known_task_codes_map_to_keys_and_ignore_the_message() {
        for (code, key) in [
            ("content_blocked", strings::TASK_ERROR_CONTENT_BLOCKED),
            ("offline_quota_exceeded", strings::TASK_ERROR_QUOTA),
            ("account_disabled", strings::TASK_ERROR_ACCOUNT_DISABLED),
            ("source_invalid", strings::TASK_ERROR_SOURCE_INVALID),
            ("stalled", strings::TASK_ERROR_STALLED),
        ] {
            assert_eq!(
                task_failure(&task_error(code, "云端说明")),
                TaskFailure::Known(key)
            );
        }
    }

    #[test]
    fn unknown_task_codes_show_the_sanitised_message_or_the_generic_text() {
        assert_eq!(
            task_failure(&task_error("node_exploded", "节点\n超时\u{202E}")),
            TaskFailure::Message("节点 超时".to_owned())
        );
        assert_eq!(
            task_failure(&task_error("node_exploded", "  \n ")),
            TaskFailure::Generic
        );
        assert_eq!(task_failure(&task_error("", "")), TaskFailure::Generic);
    }

    fn task_with(
        phase: OfflinePhase,
        error: Option<(&str, &str)>,
        attempts: u32,
    ) -> OfflineTaskDto {
        serde_json::from_value(serde_json::json!({
            "id": "t",
            "name": "n",
            "source": {"kind": "http"},
            "phase": serde_json::to_value(phase).unwrap(),
            "attempts": attempts,
            "error": error.map(|(code, message)| serde_json::json!({"code": code, "message": message})),
            "createdAt": "2026-12-05T00:00:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn new_cloud_codes_have_dedicated_text_and_ignore_the_message() {
        for (code, key) in [
            ("source_unreachable", strings::TASK_ERROR_SOURCE_UNREACHABLE),
            ("source_unsupported", strings::TASK_ERROR_SOURCE_UNSUPPORTED),
            (
                "source_needs_context",
                strings::TASK_ERROR_SOURCE_NEEDS_CONTEXT,
            ),
        ] {
            assert_eq!(
                task_failure(&task_error(
                    code,
                    "云端节点无法连接下载源（TLS 握手被重置）"
                )),
                TaskFailure::Known(key),
                "{code}"
            );
        }
    }

    #[test]
    fn fetch_failed_prefers_the_cloud_message_over_the_fixed_text() {
        assert_eq!(
            task_failure(&task_error("fetch_failed", "来源返回 HTTP 404\n")),
            TaskFailure::Message("来源返回 HTTP 404".to_owned())
        );
        assert_eq!(
            task_failure(&task_error("fetch_failed", "  ")),
            TaskFailure::Known(strings::TASK_ERROR_FETCH_FAILED)
        );
        assert_eq!(
            task_failure(&task_error("fetch_failed", "")),
            TaskFailure::Known(strings::TASK_ERROR_FETCH_FAILED)
        );
    }

    #[test]
    fn retry_stage_follows_phase_and_the_presence_of_an_error() {
        let error = Some(("fetch_failed", "x"));
        let stage = |phase, error| retry_stage(&task_with(phase, error, 2));
        assert_eq!(
            stage(OfflinePhase::Queued, error),
            Some(RetryStage::Waiting)
        );
        assert_eq!(
            stage(OfflinePhase::Fetching, error),
            Some(RetryStage::Retrying)
        );
        assert_eq!(
            stage(OfflinePhase::Probing, error),
            Some(RetryStage::Retrying)
        );
        // 没有上次原因（首次排队 / 重试已推进后云端清空）：不是重试。
        assert_eq!(stage(OfflinePhase::Queued, None), None);
        assert_eq!(stage(OfflinePhase::Fetching, None), None);
        // 终态与上传 / 归档阶段不显示重试说明（终态失败走失败文案）。
        for phase in [
            OfflinePhase::Uploading,
            OfflinePhase::Finalizing,
            OfflinePhase::Done,
            OfflinePhase::Failed,
            OfflinePhase::Canceled,
        ] {
            assert_eq!(stage(phase, error), None, "{phase:?}");
        }
    }

    #[test]
    fn retry_attempt_is_at_least_one_and_keys_depend_on_the_countdown() {
        let attempts = |n| retry_attempt(&task_with(OfflinePhase::Queued, None, n));
        assert_eq!((attempts(0), attempts(1), attempts(4)), (1, 1, 4));
        assert_eq!(
            retry_key(RetryStage::Waiting, false),
            strings::RETRY_WAITING
        );
        assert_eq!(
            retry_key(RetryStage::Waiting, true),
            strings::RETRY_WAITING_IN
        );
        // 正在重试没有倒计时。
        assert_eq!(retry_key(RetryStage::Retrying, true), strings::RETRYING);
        assert_eq!(retry_key(RetryStage::Retrying, false), strings::RETRYING);
    }

    #[test]
    fn unsupported_sources_have_their_own_request_message() {
        assert_eq!(
            reason_key(ErrorReason::OfflineSourceUnsupported),
            Some(strings::ERROR_SOURCE_UNSUPPORTED)
        );
        // 单个来源自身的问题，不中止整批。
        assert!(!stops_batch(&error(
            ApplicationErrorCode::InvalidArgument,
            Some(ErrorReason::OfflineSourceUnsupported)
        )));
    }
}
