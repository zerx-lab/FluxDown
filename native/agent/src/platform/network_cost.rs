//! 当前网络是否按流量计费（Windows「按流量计费的连接」、Linux NetworkManager 的 metered）。
//! Linux 经 GTK 自带的 GIO 查询，只在桌面构建可用。
//!
//! 只有系统明确报告计费才返回 `true`：未知、查询失败与没有实现的平台一律按不计费处理，
//! 否则自动更新会在这些机器上无声停掉。

/// 同步阻塞，异步调用方需放入 `spawn_blocking`。
pub(crate) fn is_network_metered() -> bool {
    imp::is_network_metered()
}

/// 同 [`is_network_metered`]，但在没有实现的平台上返回 `None`。
pub(crate) fn known_network_metered() -> Option<bool> {
    cfg!(any(windows, all(target_os = "linux", feature = "desktop"))).then(is_network_metered)
}

#[cfg(windows)]
mod imp {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};

    pub(super) fn is_network_metered() -> bool {
        match query() {
            Ok(metered) => metered,
            // 离线时没有联网配置，WinRT 以空结果报错。
            Err(error) => {
                tracing::debug!(%error, "cannot read network connection cost");
                false
            }
        }
    }

    fn query() -> windows::core::Result<bool> {
        let cost = NetworkInformation::GetInternetConnectionProfile()?.GetConnectionCost()?;
        Ok(is_metered(
            cost.NetworkCostType()?,
            cost.Roaming()?,
            cost.OverDataLimit()?,
        ))
    }

    fn is_metered(cost: NetworkCostType, roaming: bool, over_data_limit: bool) -> bool {
        matches!(cost, NetworkCostType::Fixed | NetworkCostType::Variable)
            || roaming
            || over_data_limit
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_reported_cost_counts_as_metered() {
            for (cost, expected) in [
                (NetworkCostType::Unknown, false),
                (NetworkCostType::Unrestricted, false),
                (NetworkCostType::Fixed, true),
                (NetworkCostType::Variable, true),
            ] {
                assert_eq!(is_metered(cost, false, false), expected, "{cost:?}");
            }
            assert!(is_metered(NetworkCostType::Unrestricted, true, false));
            assert!(is_metered(NetworkCostType::Unrestricted, false, true));
        }

        /// `spawn_blocking` 线程没有初始化过 COM：真实查询也必须可用。离线机器没有联网配置，不判失败。
        #[test]
        fn system_query_works_on_a_plain_thread() {
            let outcome = std::thread::spawn(query).join().unwrap();
            println!("system connection cost: metered = {outcome:?}");
            if let Err(error) = outcome {
                assert!(
                    NetworkInformation::GetInternetConnectionProfile().is_err(),
                    "{error}"
                );
            }
        }
    }
}

#[cfg(all(target_os = "linux", feature = "desktop"))]
mod imp {
    use std::sync::mpsc;
    use std::time::Duration;

    use gtk::gio::prelude::NetworkMonitorExt;
    use gtk::{gio, glib};

    /// 主线程响应上限：GTK 事件循环卡住（或已退出）时不无限阻塞调用方。
    const MAIN_THREAD_TIMEOUT: Duration = Duration::from_secs(2);

    /// `GNetworkMonitor` 靠默认 `MainContext` 收取系统网络变化，固定在 GTK 主线程创建与读取。
    pub(super) fn is_network_metered() -> bool {
        if !gtk::is_initialized() {
            return false;
        }
        let (reply, answer) = mpsc::channel();
        glib::MainContext::default().invoke(move || {
            // 事件循环没跑起来时 `invoke` 会在调用方线程直接执行：按不计费处理。
            let metered = gtk::is_initialized_main_thread()
                && gio::NetworkMonitor::default().is_network_metered();
            if reply.send(metered).is_err() {
                tracing::trace!("metered network caller dropped its response receiver");
            }
        });
        match answer.recv_timeout(MAIN_THREAD_TIMEOUT) {
            Ok(metered) => metered,
            Err(error) => {
                tracing::debug!(%error, "GTK main thread did not report the network cost");
                false
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn without_a_gtk_session_the_network_is_unmetered() {
            assert!(!super::is_network_metered());
        }
    }
}

#[cfg(not(any(windows, all(target_os = "linux", feature = "desktop"))))]
mod imp {
    pub(super) fn is_network_metered() -> bool {
        false
    }
}
