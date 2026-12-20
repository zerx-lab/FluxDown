//! Only retain rank history for a task whose report actually depends on its queue position.
use super::facts::queue_counts;
use fluxdown_protocol::{
    QueuePositionDto, TaskRuntimeDto,
    daemon::{QueueDto, WsServerMsg},
    download_diagnostics::Finding,
    event::DaemonSnapshot,
};

#[derive(PartialEq, Eq)]
struct Policy {
    running: bool,
    scheduled: bool,
    concurrent: i32,
}

pub(super) fn queue<'a>(queues: &'a [QueueDto], id: &str) -> Option<&'a QueueDto> {
    if id.is_empty() {
        return None;
    }
    queues.iter().find(|q| q.queue_id == id)
}

fn policy(queue: Option<&QueueDto>) -> Option<Policy> {
    queue.map(|q| Policy {
        running: q.is_running,
        scheduled: q.schedule_enabled,
        concurrent: q.max_concurrent,
    })
}

// Omitted bindings use the scheduling queue. An explicit empty ID means global only.
pub(super) fn limiter_override<'a>(
    sample: Option<&'a TaskRuntimeDto>,
    owner: &str,
) -> Option<&'a str> {
    sample?
        .diagnostic_limiter_queue_id
        .as_deref()
        .filter(|id| *id != owner)
}

fn policies(
    queues: &[QueueDto],
    owner: &str,
    limiter: Option<&str>,
) -> (Option<Policy>, Option<i64>) {
    let scheduling = queue(queues, owner);
    let bound = match limiter {
        Some(id) => queue(queues, id),
        None => scheduling,
    };
    (policy(scheduling), bound.map(|q| q.speed_limit_kbps))
}

pub(super) struct Scope {
    owner: Option<String>,
    limiter: Option<String>,
    policies: (Option<Policy>, Option<i64>),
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
        let target = task.and_then(|id| daemon.task(id));
        let owner = target.map(|t| t.queue_id.clone());
        let limiter = target
            .filter(|t| t.status == 1)
            .and_then(|t| limiter_override(super::facts::sample(daemon, &t.task_id), &t.queue_id));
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
            policies: policies(
                &daemon.queues,
                owner.as_deref().unwrap_or_default(),
                limiter,
            ),
            limiter: limiter.map(str::to_owned),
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
            Some(id) => policies(queues, id, self.limiter.as_deref()) != self.policies,
            None => queue_counts(queues) != self.counts,
        }
    }

    pub(super) fn binding_changed(&self, daemon: &DaemonSnapshot, task: &str) -> bool {
        self.owner.as_deref().is_some_and(|owner| {
            limiter_override(super::facts::sample(daemon, task), owner) != self.limiter.as_deref()
        })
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

    fn initial(status: i32) -> AgentSnapshot {
        let mut snapshot = AgentSnapshot {
            daemon_connected: true,
            ..Default::default()
        };
        snapshot.daemon.tasks.push(serde_json::from_value(json!({"taskId":"t","url":"https://example.org/file","fileName":"file","saveDir":"/dir","createdAt":"1","status":status,"downloadedBytes":0,"totalBytes":-1,"queueId":"q"})).expect("task"));
        snapshot.daemon.queues = vec![queue("q"), queue("other")];
        snapshot
    }

    #[test]
    fn moved_download_tracks_the_bound_limit_and_destination_scheduling() {
        use super::super::{AgentEvent, AgentEventHub, DaemonEvent, snapshot};
        use fluxdown_protocol::TaskRuntimeDto;

        let state = initial(1);
        let mut queues = state.daemon.queues.clone();
        queues[1].speed_limit_kbps = 10;
        let hub = AgentEventHub::new(state);
        let runtime = |sample_sequence, binding: Option<&str>| {
            AgentEvent::Daemon(DaemonEvent::TaskRuntimeChanged(TaskRuntimeDto {
                task_id: "t".into(),
                sample_sequence,
                diagnostic_limiter_queue_id: binding.map(str::to_owned),
                ..Default::default()
            }))
        };
        let refresh = |queues: &[QueueDto]| {
            hub.publish(AgentEvent::Daemon(DaemonEvent::QueuesChanged(
                queues.to_vec(),
            )));
        };
        let planned = || {
            let (mut review, _) = snapshot(&hub, Some("t".into()), None);
            review.ticket = super::super::tests::review().ticket.take();
            review
        };
        refresh(&queues);
        hub.publish(runtime(1, Some("other")));
        let mut moved = planned();
        queues[0].speed_limit_kbps = 10;
        queues[1].max_concurrent = 3;
        refresh(&queues);
        hub.publish(runtime(2, Some("other")));
        hub.publish(runtime(1, Some("q")));
        assert!(!moved.scope.retired.is_cancelled());
        queues[1].speed_limit_kbps = 20;
        refresh(&queues);
        assert!(moved.scope.retired.is_cancelled());
        assert!(moved.start("ticket").is_err());

        let mut deleted = planned();
        refresh(&queues[..1]);
        assert!(deleted.start("ticket").is_err());
        queues[1].speed_limit_kbps = 10;
        refresh(&queues);
        let mut rebound = planned();
        hub.publish(runtime(3, None));
        assert!(rebound.start("ticket").is_err());
        let mut fallback = planned();
        hub.publish(runtime(4, Some("q")));
        assert!(!fallback.scope.retired.is_cancelled());
        hub.publish(runtime(5, Some("")));
        assert!(fallback.start("ticket").is_err());

        let mut global = planned();
        queues[0].speed_limit_kbps = 20;
        refresh(&queues);
        assert!(!global.scope.retired.is_cancelled());
        queues[0].max_concurrent = 2;
        refresh(&queues);
        assert!(global.start("ticket").is_err());

        let mut global = planned();
        let mut config = hub.inspect(|s| s.daemon.config.clone());
        config
            .values
            .insert("speed_limit_bytes".into(), "1024".into());
        hub.publish(AgentEvent::Daemon(DaemonEvent::ConfigChanged(config)));
        assert!(global.start("ticket").is_err());
    }

    #[test]
    fn only_relevant_policy_and_indirect_rank_changes_retire_a_confirmation() {
        let mut snapshot = initial(0);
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
