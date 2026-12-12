//! 新建任务的逐条结果与汇总 toast。

use fluxdown_protocol::{OfflineCreateResultDto, OfflinePhase, RpcErrorData};

use super::errors;
use crate::strings;

/// 汇总语气（对应 toast 的外观）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Success,
    Info,
    Warning,
    Error,
}

/// 一次 `create` 的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CreateOutcome {
    /// 新建；`instant` = 命中云端缓存、一创建就已完成。
    Created { instant: bool },
    /// 同一来源已有未结束或未过期的任务，云端直接返回了它。
    Existing,
    /// 失败，附原因文案键。
    Failed(&'static str),
}

pub(crate) fn outcome_of(result: &OfflineCreateResultDto) -> CreateOutcome {
    if !result.created {
        return CreateOutcome::Existing;
    }
    CreateOutcome::Created {
        instant: result.task.cache_hit && result.task.phase == OfflinePhase::Done,
    }
}

pub(crate) fn failure_of(error: &RpcErrorData) -> CreateOutcome {
    CreateOutcome::Failed(errors::error_key(error))
}

/// 全部来源提交完后的汇总。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CreateSummary {
    /// 新建（不含秒传完成的）。
    pub(crate) created: usize,
    /// 秒传完成。
    pub(crate) instant: usize,
    pub(crate) existing: usize,
    pub(crate) failed: usize,
    pub(crate) delivery_uncertain: bool,
    /// 第一个失败的原因键。
    pub(crate) first_failure: Option<&'static str>,
}

impl CreateSummary {
    pub(crate) fn record(&mut self, outcome: CreateOutcome) {
        match outcome {
            CreateOutcome::Created { instant: true } => self.instant += 1,
            CreateOutcome::Created { instant: false } => self.created += 1,
            CreateOutcome::Existing => self.existing += 1,
            CreateOutcome::Failed(key) => {
                self.failed += 1;
                self.first_failure.get_or_insert(key);
            }
        }
    }

    /// 要展示的各段（文案键，数量），数量为 0 的不出现。
    pub(crate) fn parts(&self) -> Vec<(&'static str, usize)> {
        [
            (strings::SUMMARY_CREATED, self.created),
            (strings::SUMMARY_INSTANT, self.instant),
            (strings::SUMMARY_EXISTING, self.existing),
            (strings::SUMMARY_FAILED, self.failed),
        ]
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .collect()
    }

    pub(crate) fn tone(&self) -> Tone {
        let succeeded = self.created + self.instant;
        if self.delivery_uncertain {
            Tone::Warning
        } else if self.failed > 0 && succeeded == 0 && self.existing == 0 {
            Tone::Error
        } else if self.failed > 0 {
            Tone::Warning
        } else if succeeded == 0 {
            Tone::Info
        } else {
            Tone::Success
        }
    }

    /// No confirmed or ambiguous outcomes to report.
    pub(crate) fn is_empty(&self) -> bool {
        !self.delivery_uncertain && self.created + self.instant + self.existing + self.failed == 0
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{ApplicationErrorCode, ErrorReason, OfflineTaskDto};

    use super::*;

    fn created(created: bool, cache_hit: bool, phase: OfflinePhase) -> OfflineCreateResultDto {
        let task: OfflineTaskDto = serde_json::from_value(serde_json::json!({
            "id": "t",
            "name": "n",
            "source": {"kind": "magnet"},
            "phase": serde_json::to_value(phase).unwrap(),
            "cacheHit": cache_hit,
            "createdAt": "2026-11-28T00:00:00Z",
        }))
        .unwrap();
        OfflineCreateResultDto { task, created }
    }

    #[test]
    fn outcome_distinguishes_new_existing_and_instant() {
        assert_eq!(
            outcome_of(&created(true, false, OfflinePhase::Queued)),
            CreateOutcome::Created { instant: false }
        );
        assert_eq!(
            outcome_of(&created(true, true, OfflinePhase::Done)),
            CreateOutcome::Created { instant: true }
        );
        // 命中缓存但还没走到完成：仍按新建计。
        assert_eq!(
            outcome_of(&created(true, true, OfflinePhase::Finalizing)),
            CreateOutcome::Created { instant: false }
        );
        assert_eq!(
            outcome_of(&created(false, true, OfflinePhase::Done)),
            CreateOutcome::Existing
        );
    }

    #[test]
    fn summary_counts_and_keeps_only_the_first_failure() {
        let mut summary = CreateSummary::default();
        assert!(summary.is_empty());
        summary.record(CreateOutcome::Created { instant: false });
        summary.record(CreateOutcome::Created { instant: true });
        summary.record(CreateOutcome::Existing);
        summary.record(CreateOutcome::Failed(strings::ERROR_QUOTA_EXCEEDED));
        summary.record(CreateOutcome::Failed(strings::ERROR_RATE_LIMITED));
        assert_eq!(
            (
                summary.created,
                summary.instant,
                summary.existing,
                summary.failed
            ),
            (1, 1, 1, 2)
        );
        assert_eq!(summary.first_failure, Some(strings::ERROR_QUOTA_EXCEEDED));
        assert_eq!(summary.parts().len(), 4);
        assert!(!summary.is_empty());
    }

    #[test]
    fn zero_counts_are_left_out() {
        let mut summary = CreateSummary::default();
        summary.record(CreateOutcome::Existing);
        assert_eq!(summary.parts(), [(strings::SUMMARY_EXISTING, 1)]);
    }

    #[test]
    fn tone_follows_the_mix_of_results() {
        let tone = |outcomes: &[CreateOutcome]| {
            let mut summary = CreateSummary::default();
            for outcome in outcomes {
                summary.record(*outcome);
            }
            summary.tone()
        };
        let ok = CreateOutcome::Created { instant: false };
        let bad = CreateOutcome::Failed(strings::ACTION_FAILED);
        assert_eq!(tone(&[ok]), Tone::Success);
        assert_eq!(tone(&[CreateOutcome::Existing]), Tone::Info);
        assert_eq!(tone(&[ok, bad]), Tone::Warning);
        assert_eq!(tone(&[CreateOutcome::Existing, bad]), Tone::Warning);
        assert_eq!(tone(&[bad, bad]), Tone::Error);
    }

    #[test]
    fn failure_keys_come_from_the_error_reason() {
        let error = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
            .with_reason(ErrorReason::OfflineSourceInvalid);
        assert_eq!(
            failure_of(&error),
            CreateOutcome::Failed(strings::ERROR_SOURCE_INVALID)
        );
    }
}
