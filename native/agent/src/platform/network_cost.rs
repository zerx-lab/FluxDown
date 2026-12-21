//! 当前网络是否按流量计费（Windows「按流量计费的连接」）。
//!
//! 只有系统明确报告计费才返回 `true`：未知、查询失败与没有实现的平台一律按不计费处理，
//! 否则自动更新会在这些机器上无声停掉。

/// 同步阻塞，异步调用方需放入 `spawn_blocking`。
pub(crate) fn is_network_metered() -> bool {
    imp::is_network_metered()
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

#[cfg(not(windows))]
mod imp {
    pub(super) fn is_network_metered() -> bool {
        false
    }
}
