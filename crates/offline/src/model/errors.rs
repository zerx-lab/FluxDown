//! 失败原因 → 本地化文案键。请求失败按 `ErrorReason`；任务自身的失败按云端错误码。

use fluxdown_protocol::{ApplicationErrorCode, ErrorReason, OfflineTaskErrorDto, RpcErrorData};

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
        ErrorReason::OfflineDeliveryUnavailable => strings::ERROR_DELIVERY_UNAVAILABLE,
        ErrorReason::OfflineContentBlocked => strings::ERROR_CONTENT_BLOCKED,
        ErrorReason::OfflineNotReady => strings::ERROR_NOT_READY,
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
        "fetch_failed" => Some(strings::TASK_ERROR_FETCH_FAILED),
        "source_invalid" => Some(strings::TASK_ERROR_SOURCE_INVALID),
        "stalled" => Some(strings::TASK_ERROR_STALLED),
        _ => None,
    };
    if let Some(key) = key {
        return TaskFailure::Known(key);
    }
    let message = text::sanitize(&error.message);
    if message.is_empty() {
        TaskFailure::Generic
    } else {
        TaskFailure::Message(message)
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
            ("fetch_failed", strings::TASK_ERROR_FETCH_FAILED),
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
}
