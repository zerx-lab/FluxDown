//! 当前是否由电池供电。

/// `None` = 判断不了。同步阻塞，异步调用方需放入 `spawn_blocking`。
pub(crate) fn on_battery() -> Option<bool> {
    imp::on_battery()
}

#[cfg(target_os = "macos")]
mod imp {
    pub(super) fn on_battery() -> Option<bool> {
        let output = std::process::Command::new("/usr/bin/pmset")
            .args(["-g", "ps"])
            .output()
            .inspect_err(|error| tracing::debug!(%error, "cannot read the power source"))
            .ok()?;
        parse(&String::from_utf8_lossy(&output.stdout))
    }

    /// 首行形如 `Now drawing from 'AC Power'`；UPS 供电时是 `'UPS Power'`。
    fn parse(text: &str) -> Option<bool> {
        let source = text.lines().next()?.split('\'').nth(1)?;
        Some(source != "AC Power")
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_first_line_names_the_source() {
            let parse = super::parse;
            assert_eq!(parse("Now drawing from 'AC Power'\n -Inter"), Some(false));
            assert_eq!(parse("Now drawing from 'Battery Power'\n"), Some(true));
            assert_eq!(parse("Now drawing from 'UPS Power'\n"), Some(true));
            assert_eq!(parse("No adapter"), None);
            assert_eq!(parse(""), None);
        }

        #[test]
        fn this_machine_answers() {
            assert!(super::on_battery().is_some());
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::path::Path;

    pub(super) fn on_battery() -> Option<bool> {
        read(Path::new("/sys/class/power_supply"))
    }

    /// 有电池在放电，且没有接通的外接电源。鼠标等外设的电池不算。
    fn read(dir: &Path) -> Option<bool> {
        let entries = std::fs::read_dir(dir).ok()?;
        let mut discharging = false;
        for entry in entries.flatten() {
            let field = |name: &str| {
                let text = std::fs::read_to_string(entry.path().join(name)).unwrap_or_default();
                text.trim().to_owned()
            };
            if field("scope") == "Device" {
                continue;
            }
            if field("type") != "Battery" {
                if field("online") == "1" {
                    return Some(false);
                }
            } else if field("status") == "Discharging" {
                discharging = true;
            }
        }
        Some(discharging)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn external_power_and_peripherals_are_told_apart() {
            let dir = std::env::temp_dir().join(format!("fluxdown_ps_{}", uuid::Uuid::new_v4()));
            let put = |name: &str, fields: &[(&str, &str)]| {
                std::fs::create_dir_all(dir.join(name)).unwrap();
                for (field, value) in fields {
                    std::fs::write(dir.join(name).join(field), format!("{value}\n")).unwrap();
                }
            };
            assert_eq!(super::read(&dir), None);
            let mouse = [
                ("type", "Battery"),
                ("scope", "Device"),
                ("status", "Discharging"),
            ];
            put("mouse", &mouse);
            assert_eq!(super::read(&dir), Some(false));
            put("BAT0", &[("type", "Battery"), ("status", "Discharging")]);
            put("AC", &[("type", "Mains"), ("online", "0")]);
            assert_eq!(super::read(&dir), Some(true));
            put("AC", &[("online", "1")]);
            assert_eq!(super::read(&dir), Some(false));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows::System::Power::{PowerManager, PowerSupplyStatus};

    pub(super) fn on_battery() -> Option<bool> {
        PowerManager::PowerSupplyStatus()
            .inspect_err(|error| tracing::debug!(%error, "cannot read the power source"))
            .ok()
            .map(|status| status == PowerSupplyStatus::NotPresent)
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod imp {
    pub(super) fn on_battery() -> Option<bool> {
        None
    }
}
