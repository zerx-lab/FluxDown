//! 离线下载入口由当前 agent 会话和云端发布策略共同决定。

use std::time::Duration;

use fluxdown_protocol::{OfflineVisibilityDto, method};
use gpui::{App, Entity, Task};

use crate::{activity::set_offline_supported, app::Desktop, session::AgentSession};

const REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

pub(crate) fn bind(session: &Entity<AgentSession>, cx: &mut App) {
    let mut poll: Option<(u64, Task<()>)> = None;
    cx.observe(session, move |session, cx| {
        let generation = active_generation(session.read(cx));
        if generation == poll.as_ref().map(|(generation, _)| *generation) {
            return;
        }
        // 丢弃旧轮询和在途结果，重连时也等新会话的首次确认再开放。
        poll = None;
        set_offline_supported(cx, false);
        if let Some(generation) = generation {
            let client = Desktop::global(cx).client.clone();
            poll = Some((
                generation,
                cx.spawn(async move |cx| {
                    loop {
                        let result = client
                            .call::<_, OfflineVisibilityDto>(
                                method::AGENT_OFFLINE_VISIBILITY,
                                Some(serde_json::json!({})),
                            )
                            .await;
                        let visible = match result {
                            Ok(visibility) => visibility_for_build(
                                visibility,
                                option_env!("FLUXDOWN_APP_VERSION"),
                            ),
                            Err(error) => {
                                log::debug!("offline visibility request failed: {:?}", error.code);
                                false
                            }
                        };
                        let current = cx.update(|cx| {
                            if active_generation(session.read(cx)) != Some(generation) {
                                return false;
                            }
                            set_offline_supported(cx, visible);
                            true
                        });
                        if !current {
                            break;
                        }
                        cx.background_executor().timer(REFRESH_INTERVAL).await;
                    }
                }),
            ));
        }
    })
    .detach();
}

fn active_generation(session: &AgentSession) -> Option<u64> {
    session
        .connected_generation()
        .filter(|_| session.supports(method::CAPABILITY_AGENT_OFFLINE))
}

fn visibility_for_build(visibility: OfflineVisibilityDto, version: Option<&str>) -> bool {
    // CI 发行包（含预览版）注入版本；本地优化构建也使用开发开关。
    if version.is_some_and(|version| !version.trim().is_empty()) {
        visibility.release
    } else {
        visibility.development
    }
}

#[cfg(test)]
mod tests {
    use super::{OfflineVisibilityDto, visibility_for_build};

    #[test]
    fn release_and_preview_share_a_gate_independent_of_local_builds() {
        for release in [false, true] {
            for development in [false, true] {
                let policy = OfflineVisibilityDto {
                    release,
                    development,
                };
                for version in [Some("1.0.0"), Some("1.0.0-rc.1")] {
                    assert_eq!(visibility_for_build(policy, version), release);
                }
                for version in [None, Some("")] {
                    assert_eq!(visibility_for_build(policy, version), development);
                }
            }
        }
    }
}
