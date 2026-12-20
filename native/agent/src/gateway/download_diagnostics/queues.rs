//! Only retain rank history for a task whose report actually depends on its queue position.
use super::facts::queue_counts;
use fluxdown_protocol::{
    QueuePositionDto,
    daemon::{QueueDto, WsServerMsg},
    download_diagnostics::Finding,
    event::DaemonSnapshot,
};

#[derive(PartialEq, Eq)]
struct Policy {
    running: bool,
    scheduled: bool,
    concurrent: i32,
    limit: i64,
}

fn policy(queues: &[QueueDto], id: &str) -> Option<Policy> {
    queues
        .iter()
        .find(|q| !id.is_empty() && q.queue_id == id)
        .map(|q| Policy {
            running: q.is_running,
            scheduled: q.schedule_enabled,
            concurrent: q.max_concurrent,
            limit: q.speed_limit_kbps,
        })
}

pub(super) struct Scope {
    owner: Option<String>,
    policy: Option<Policy>,
    counts: [u64; 3],
    rank: Rank,
}

enum Rank {
    Untracked,
    Absent,
    At(usize),
}

impl Scope {
    pub(super) fn capture(
        daemon: &DaemonSnapshot,
        task: Option<&str>,
        findings: &[Finding],
    ) -> Self {
        let owner = task
            .and_then(|id| daemon.task(id))
            .map(|t| t.queue_id.clone());
        let rank = findings
            .iter()
            .find_map(|finding| match finding.code.as_str() {
                "queuePosition" => finding.value.and_then(|position| {
                    usize::try_from(position).ok()?.checked_sub(1).map(Rank::At)
                }),
                "queued" if daemon.queue_total.is_none() => Some(Rank::Absent),
                _ => None,
            });
        Self {
            policy: owner.as_deref().and_then(|id| policy(&daemon.queues, id)),
            counts: if task.is_none() {
                queue_counts(&daemon.queues)
            } else {
                [0; 3]
            },
            owner,
            rank: rank.unwrap_or(Rank::Untracked),
        }
    }

    pub(super) fn policy_changed(&self, queues: &[QueueDto]) -> bool {
        match &self.owner {
            Some(id) => policy(queues, id) != self.policy,
            None => queue_counts(queues) != self.counts,
        }
    }

    pub(super) fn position_changed(
        &self,
        task: &str,
        message: &WsServerMsg,
        positions: &[QueuePositionDto],
    ) -> bool {
        if let WsServerMsg::TaskQueueChanged { task_id, queue_id } = message {
            return task_id == task && self.owner.as_ref() != Some(queue_id);
        }
        // The hub has already applied this exact delta. The old 1-based position
        // is still valid iff the same task occupies its slot in the projection.
        match self.rank {
            Rank::Untracked => false,
            Rank::At(index) => positions
                .get(index)
                .is_none_or(|entry| entry.task_id != task),
            Rank::Absent => match message {
                WsServerMsg::QueueOrderChanged { added, .. } => {
                    added.iter().any(|entry| entry.task_id == task)
                }
                WsServerMsg::QueuePositionsChanged { .. } => {
                    positions.iter().any(|entry| entry.task_id == task)
                }
                _ => false,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{QueueDto, QueuePositionDto, Scope, WsServerMsg};
    use fluxdown_protocol::event::AgentSnapshot;
    use serde_json::json;

    fn queue(id: &str) -> QueueDto {
        serde_json::from_value(json!({"queueId":id,"name":id,"speedLimitKbps":0,"maxConcurrent":1,"defaultSaveDir":"","position":0,"defaultSegments":0,"defaultUserAgent":""})).expect("queue")
    }

    #[test]
    fn only_relevant_policy_and_indirect_rank_changes_retire_a_confirmation() {
        let mut snapshot = AgentSnapshot {
            daemon_connected: true,
            ..Default::default()
        };
        snapshot.daemon.tasks.push(serde_json::from_value(json!({"taskId":"t","url":"https://example.org/file","fileName":"file","saveDir":"/dir","createdAt":"1","status":0,"downloadedBytes":0,"totalBytes":-1,"queueId":"q"})).expect("task"));
        snapshot.daemon.queues = vec![queue("q"), queue("other")];
        snapshot.daemon.queue_positions = ["before", "t", "after"]
            .into_iter()
            .zip(1..)
            .map(|(id, position)| QueuePositionDto {
                task_id: id.into(),
                position,
                order: i64::from(position),
            })
            .collect();
        let findings = super::super::facts::findings(&snapshot, Some("t"));
        let task = Scope::capture(&snapshot.daemon, Some("t"), &findings);
        let env = Scope::capture(&snapshot.daemon, None, &[]);
        let queues = &mut snapshot.daemon.queues;
        queues[0].name = "renamed".into();
        assert!(!task.policy_changed(queues));
        assert!(!env.policy_changed(queues));
        queues[1].speed_limit_kbps = 10;
        assert!(!task.policy_changed(queues));
        assert!(env.policy_changed(queues));
        queues[0].max_concurrent = 2;
        assert!(task.policy_changed(queues));
        let remove = |id: &str| WsServerMsg::QueueOrderChanged {
            removed: vec![id.into()],
            added: vec![],
        };
        let positions = &mut snapshot.daemon.queue_positions;
        positions.pop();
        assert!(!task.position_changed("t", &remove("after"), positions));
        fluxdown_protocol::apply_queue_order(positions, &["before".into()], &[]);
        assert!(task.position_changed("t", &remove("before"), positions));
    }
}
