//! Only retain rank history for a task whose report actually depends on its queue position.
use super::facts::queue_counts;
use fluxdown_protocol::{
    QueuePositionDto, apply_queue_order,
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
    positions: Option<Vec<QueuePositionDto>>,
    rank: Option<i32>,
}

fn rank(positions: &[QueuePositionDto], task: &str) -> Option<i32> {
    positions
        .iter()
        .find(|entry| entry.task_id == task && entry.position > 0)
        .map(|entry| entry.position)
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
        let track = task.is_some()
            && daemon.queue_total.is_none()
            && findings
                .iter()
                .any(|f| matches!(f.code.as_str(), "queuePosition" | "queued"));
        Self {
            policy: owner.as_deref().and_then(|id| policy(&daemon.queues, id)),
            counts: if task.is_none() {
                queue_counts(&daemon.queues)
            } else {
                [0; 3]
            },
            owner,
            positions: track.then(|| daemon.queue_positions.clone()),
            rank: task
                .filter(|_| track)
                .and_then(|id| rank(&daemon.queue_positions, id)),
        }
    }

    pub(super) fn policy_changed(&self, queues: &[QueueDto]) -> bool {
        match &self.owner {
            Some(id) => policy(queues, id) != self.policy,
            None => queue_counts(queues) != self.counts,
        }
    }

    pub(super) fn position_changed(&mut self, task: &str, message: &WsServerMsg) -> bool {
        if let WsServerMsg::TaskQueueChanged { task_id, queue_id } = message {
            return task_id == task && self.owner.as_ref() != Some(queue_id);
        }
        let Some(positions) = &mut self.positions else {
            return false;
        };
        match message {
            WsServerMsg::QueuePositionsChanged { positions: next } => positions.clone_from(next),
            WsServerMsg::QueueOrderChanged { removed, added } => {
                apply_queue_order(positions, removed, added)
            }
            _ => return false,
        }
        rank(positions, task) != self.rank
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
        let mut task = Scope::capture(&snapshot.daemon, Some("t"), &findings);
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
        assert!(!task.position_changed("t", &remove("after")));
        assert!(task.position_changed("t", &remove("before")));
    }
}
