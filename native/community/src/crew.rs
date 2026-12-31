//! 一个下载用过的对端：连着的不再撮合，没有连上或离开的过一段时间再试。

use std::cmp::Reverse;
use std::collections::HashMap;
use std::time::Duration;

use fluxlink_proto::ticket::PeerId;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::Instant;

use crate::remote::Departure;

#[cfg(test)]
mod tests;

/// 没有连上的对端多久后再试，逐次加倍。比第一次重新撮合的间隔长：那一次先找别的对端（FLH-LIMIT-08）。
const REST_MIN: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
const REST_MAX: Duration = Duration::from_secs(300);
/// 会话稳定过这么久，断开就不算对端的问题。
const STEADY: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
/// 送来过数据的对端离开后，隔多久重新撮合。
const RECONNECT: Duration = Duration::from_secs(5);
/// 控制面单次接受的排除数。
const MAX_EXCLUDED: usize = 256;

#[derive(Default)]
struct Member {
    /// 连续多少次没有稳定地用上。
    failures: u32,
    /// 不早于此刻再撮合；`None` = 正连着。
    rests_until: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Crew {
    members: HashMap<PeerId, Member>,
    sessions: FuturesUnordered<JoinHandle<Departure>>,
    /// 有对端离开，到此刻重新撮合。
    seek_at: Option<Instant>,
}

/// 连续 `failures` 次之后歇多久。
fn rest(failures: u32) -> Duration {
    let doubled = 1_u32 << failures.saturating_sub(1).min(8);
    REST_MIN.saturating_mul(doubled).min(REST_MAX)
}

impl Crew {
    /// 控制面给出了它的票据。先按没有连上记，连上之后由 [`Self::joined`] 改正。
    pub(crate) fn offered(&mut self, peer: PeerId, at: Instant) {
        let member = self.members.entry(peer).or_default();
        member.failures = member.failures.saturating_add(1);
        member.rests_until = Some(at + rest(member.failures));
    }

    pub(crate) fn joined(&mut self, peer: PeerId, session: JoinHandle<Departure>) {
        self.members.entry(peer).or_default().rests_until = None;
        self.sessions.push(session);
    }

    /// 此刻不要撮合的对端。
    pub(crate) fn excluded(&mut self, now: Instant) -> Vec<PeerId> {
        while let Some(Some(ended)) = self.sessions.next().now_or_never() {
            self.settle(ended);
        }
        self.seek_at = self.seek_at.filter(|at| *at > now);
        // 很久没有再遇到的，之前的失败不再算数。
        self.members.retain(|_, member| {
            member
                .rests_until
                .is_none_or(|until| until + REST_MAX > now)
        });
        let mut resting: Vec<_> = self
            .members
            .iter()
            .map(|(peer, member)| (member.rests_until, *peer))
            .filter(|(until, _)| until.is_none_or(|until| until > now))
            .collect();
        // 超出时先留正连着的，再留还要歇得最久的。
        resting.sort_by_key(|(until, _)| (until.is_some(), Reverse(*until)));
        resting.truncate(MAX_EXCLUDED);
        resting.into_iter().map(|(_, peer)| peer).collect()
    }

    /// 送来过数据的对端离开之后，到了重新撮合的时候返回。可取消。
    pub(crate) async fn vacancy(&mut self) {
        loop {
            let seek_at = self.seek_at;
            let due = async {
                match seek_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = due => {
                    self.seek_at = None;
                    return;
                }
                Some(ended) = self.sessions.next() => self.settle(ended),
            }
        }
    }

    fn settle(&mut self, ended: Result<Departure, JoinError>) {
        match ended {
            Ok(departure) => self.departed(departure),
            Err(error) => tracing::warn!(%error, "a peer session task failed"),
        }
    }

    fn departed(&mut self, ended: Departure) {
        let member = self.members.entry(ended.peer).or_default();
        let pause = if ended.delivered && ended.lasted >= STEADY {
            member.failures = 0;
            RECONNECT
        } else {
            rest(member.failures)
        };
        member.rests_until = Some(ended.at + pause);
        if ended.delivered {
            self.seek_at = Some(ended.at + RECONNECT);
        }
    }
}
