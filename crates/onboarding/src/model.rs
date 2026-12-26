//! 引导的步骤与选择（不含界面）。
//!
//! 主题、主题色与隐私开关点了就生效；会打开浏览器、弹系统确认框或改保存位置的选择先记下，离开该步
//! （继续 / 跳过引导）时才交给宿主执行，来回改主意不会触发多次。

use std::path::{Path, PathBuf};

use fluxdown_protocol::browser_extension::BrowserKind;

use crate::BrowserTarget;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Step {
    Theme,
    Accent,
    Browser,
    Links,
    Folder,
    Privacy,
    Done,
}

impl Step {
    /// 本机做得到的步骤。
    pub(crate) fn available(browsers: bool, links: bool) -> Vec<Self> {
        [
            Self::Theme,
            Self::Accent,
            Self::Browser,
            Self::Links,
            Self::Folder,
            Self::Privacy,
            Self::Done,
        ]
        .into_iter()
        .filter(|step| match step {
            Self::Browser => browsers,
            Self::Links => links,
            _ => true,
        })
        .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BrowserChoice {
    Install(BrowserKind),
    NotNow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Folder {
    Downloads(PathBuf),
    Desktop(PathBuf),
    Other(PathBuf),
}

impl Folder {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Downloads(path) | Self::Desktop(path) | Self::Other(path) => path,
        }
    }
}

/// 离开一步时交给宿主执行的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    InstallExtension(BrowserKind),
    SetOpensLinks(bool),
    SetSaveDir(PathBuf),
}

#[derive(Debug, Default)]
pub(crate) struct Choices {
    pub browser: Option<BrowserChoice>,
    pub links: Option<bool>,
    pub folder: Option<Folder>,
    /// 扩展已经装好或已由引导发起安装的浏览器。
    handled_browsers: Vec<BrowserKind>,
    /// 磁力与种子已默认用 FluxDown 打开；`linked_here` 表示是引导改的（选「保持现状」时要改回去）。
    linked: bool,
    linked_here: bool,
    saved: Option<PathBuf>,
}

impl Choices {
    /// 以本机现状作为初始选择：已经装好扩展、已是默认程序、设过保存位置的，直接视为选过。
    pub(crate) fn new(
        browsers: &[BrowserTarget],
        opens_links: bool,
        folder: Option<Folder>,
    ) -> Self {
        let handled_browsers: Vec<BrowserKind> = browsers
            .iter()
            .filter(|browser| browser.installed)
            .map(|browser| browser.kind)
            .collect();
        Self {
            browser: handled_browsers
                .first()
                .copied()
                .map(BrowserChoice::Install),
            links: opens_links.then_some(true),
            saved: folder.as_ref().map(|folder| folder.path().to_path_buf()),
            folder,
            handled_browsers,
            linked: opens_links,
            linked_here: false,
        }
    }

    /// 该步是否已有答案；没有时主按钮显示「跳过这步」。
    pub(crate) fn answered(&self, step: Step) -> bool {
        match step {
            Step::Browser => self.browser.is_some(),
            Step::Links => self.links.is_some(),
            Step::Folder => self.folder.is_some(),
            Step::Theme | Step::Accent | Step::Privacy | Step::Done => true,
        }
    }

    /// 离开 `step` 时要执行的事；同一选择只给出一次。
    pub(crate) fn take_action(&mut self, step: Step) -> Option<Action> {
        match step {
            Step::Browser => match self.browser? {
                BrowserChoice::Install(kind) if !self.handled_browsers.contains(&kind) => {
                    self.handled_browsers.push(kind);
                    Some(Action::InstallExtension(kind))
                }
                BrowserChoice::Install(_) | BrowserChoice::NotNow => None,
            },
            Step::Links => {
                let enable = self.links?;
                if enable == self.linked || (!enable && !self.linked_here) {
                    return None;
                }
                self.linked = enable;
                self.linked_here = enable;
                Some(Action::SetOpensLinks(enable))
            }
            Step::Folder => {
                let path = self.folder.as_ref()?.path();
                if self.saved.as_deref() == Some(path) {
                    return None;
                }
                self.saved = Some(path.to_path_buf());
                Some(Action::SetSaveDir(path.to_path_buf()))
            }
            Step::Theme | Step::Accent | Step::Privacy | Step::Done => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(kind: BrowserKind, installed: bool) -> BrowserTarget {
        BrowserTarget { kind, installed }
    }

    #[test]
    fn steps_the_machine_cannot_do_are_left_out() {
        assert_eq!(Step::available(true, true).len(), 7);
        let steps = Step::available(false, false);
        assert_eq!(steps.len(), 5);
        assert!(!steps.contains(&Step::Browser) && !steps.contains(&Step::Links));
        assert_eq!(steps.last(), Some(&Step::Done));
    }

    #[test]
    fn a_step_without_an_answer_does_nothing() {
        let mut choices = Choices::new(&[target(BrowserKind::Chrome, false)], false, None);
        for step in [Step::Browser, Step::Links, Step::Folder] {
            assert!(!choices.answered(step));
            assert_eq!(choices.take_action(step), None);
        }
    }

    #[test]
    fn going_back_and_continuing_does_not_install_twice() {
        let mut choices = Choices::new(&[target(BrowserKind::Chrome, false)], false, None);
        choices.browser = Some(BrowserChoice::Install(BrowserKind::Chrome));
        assert_eq!(
            choices.take_action(Step::Browser),
            Some(Action::InstallExtension(BrowserKind::Chrome))
        );
        assert_eq!(choices.take_action(Step::Browser), None);
        choices.browser = Some(BrowserChoice::Install(BrowserKind::Edge));
        assert_eq!(
            choices.take_action(Step::Browser),
            Some(Action::InstallExtension(BrowserKind::Edge))
        );
        choices.browser = Some(BrowserChoice::NotNow);
        assert_eq!(choices.take_action(Step::Browser), None);
    }

    #[test]
    fn an_installed_extension_is_preselected_and_left_alone() {
        let mut choices = Choices::new(
            &[
                target(BrowserKind::Chrome, false),
                target(BrowserKind::Edge, true),
            ],
            false,
            None,
        );
        assert_eq!(
            choices.browser,
            Some(BrowserChoice::Install(BrowserKind::Edge))
        );
        assert_eq!(choices.take_action(Step::Browser), None);
    }

    #[test]
    fn keeping_the_status_quo_only_undoes_what_the_guide_changed() {
        let mut fresh = Choices::new(&[], false, None);
        fresh.links = Some(false);
        assert_eq!(fresh.take_action(Step::Links), None);
        fresh.links = Some(true);
        assert_eq!(
            fresh.take_action(Step::Links),
            Some(Action::SetOpensLinks(true))
        );
        assert_eq!(fresh.take_action(Step::Links), None);
        fresh.links = Some(false);
        assert_eq!(
            fresh.take_action(Step::Links),
            Some(Action::SetOpensLinks(false))
        );
        assert_eq!(fresh.take_action(Step::Links), None);

        let mut already = Choices::new(&[], true, None);
        assert!(already.answered(Step::Links));
        assert_eq!(already.take_action(Step::Links), None);
        already.links = Some(false);
        assert_eq!(already.take_action(Step::Links), None);
    }

    #[test]
    fn an_existing_save_folder_is_preselected_and_left_alone() {
        let current = Folder::Other(PathBuf::from("/media/下载"));
        let mut choices = Choices::new(&[], false, Some(current));
        assert!(choices.answered(Step::Folder));
        assert_eq!(choices.take_action(Step::Folder), None);
        let desktop = PathBuf::from("/home/me/Desktop");
        choices.folder = Some(Folder::Desktop(desktop.clone()));
        assert_eq!(
            choices.take_action(Step::Folder),
            Some(Action::SetSaveDir(desktop))
        );
    }

    #[test]
    fn the_save_folder_is_written_once_per_change() {
        let mut choices = Choices::new(&[], false, None);
        let path = PathBuf::from("D:\\下载 2024\\  深层");
        choices.folder = Some(Folder::Other(path.clone()));
        assert_eq!(
            choices.take_action(Step::Folder),
            Some(Action::SetSaveDir(path))
        );
        assert_eq!(choices.take_action(Step::Folder), None);
        choices.folder = Some(Folder::Desktop(PathBuf::from("/home/me/Desktop")));
        assert!(choices.take_action(Step::Folder).is_some());
    }
}
