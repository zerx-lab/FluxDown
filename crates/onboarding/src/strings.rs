//! 本 crate 用到的 i18n 键。文案在共享目录 `assets/i18n/{en,zh}.json`，代码里只引用键名；
//! 测试保证每个键在英文基线与简体中文里都存在且非空。

macro_rules! keys {
    ($($name:ident = $key:literal,)*) => {
        $(pub(crate) const $name: &str = $key;)*
        /// 全部键（测试用）。
        #[cfg(test)]
        pub(crate) const ALL: &[&str] = &[$($key,)*];
    };
}

keys! {
    // 开场
    HEADLINE_TOP = "onboardingHeadlineTop",
    HEADLINE_BOTTOM = "onboardingHeadlineBottom",
    START = "onboardingStart",

    // 面板按钮
    BACK = "back",
    CONTINUE = "onboardingContinue",
    SKIP_STEP = "onboardingSkipStep",
    SKIP_ALL = "onboardingSkipAll",
    ENTER_APP = "onboardingEnterApp",

    // 各步标题与说明
    THEME_TITLE = "onboardingThemeTitle",
    THEME_TEXT = "onboardingThemeText",
    ACCENT_TITLE = "onboardingAccentTitle",
    ACCENT_TEXT = "onboardingAccentText",
    BROWSER_TITLE = "onboardingBrowserTitle",
    BROWSER_TEXT = "onboardingBrowserText",
    LINKS_TITLE = "onboardingLinksTitle",
    LINKS_TEXT = "onboardingLinksText",
    FOLDER_TITLE = "onboardingFolderTitle",
    FOLDER_TEXT = "onboardingFolderText",
    PRIVACY_TITLE = "onboardingPrivacyTitle",
    PRIVACY_TEXT = "onboardingPrivacyText",
    DONE_TITLE = "onboardingDoneTitle",
    DONE_TEXT = "onboardingDoneText",

    // 小窗口示例
    NEW_DOWNLOAD = "newDownload",
    SAMPLE_ARCHIVE = "onboardingSampleArchive",
    SAMPLE_MANUAL = "onboardingSampleManual",
    SAMPLE_VIDEO = "onboardingSampleVideo",
    WEB_PAGE = "onboardingWebPage",
    WEB_DOWNLOAD = "onboardingWebDownload",
    WEB_KEPT = "onboardingWebKept",
    WAITING = "onboardingWaiting",

    // 选项
    ACCENT_CUSTOM = "colorCustom",
    INSTALL_EXTENSION = "onboardingInstallExtension",
    INSTALL_TO = "onboardingInstallTo",
    EXTENSION_INSTALLED = "onboardingExtensionInstalled",
    NOT_NOW = "onboardingNotNow",
    MAKE_DEFAULT = "onboardingMakeDefault",
    ALREADY_DEFAULT = "onboardingAlreadyDefault",
    KEEP_DEFAULT = "onboardingKeepDefault",
    FOLDER_DOWNLOADS = "onboardingFolderDownloads",
    FOLDER_DESKTOP = "onboardingFolderDesktop",
    FOLDER_OTHER = "onboardingFolderOther",
    ANALYTICS = "analyticsEnabled",
    ANALYTICS_TEXT = "onboardingAnalyticsText",
    CDN = "cdnCrowdEnabled",
    CDN_TEXT = "onboardingCdnText",
}

#[cfg(test)]
mod tests {
    use super::ALL;
    use fluxdown_ui_i18n::I18nCatalog;

    #[test]
    fn every_key_is_translated_in_both_baselines() {
        let catalog = I18nCatalog::load_embedded().expect("embedded catalog loads");
        for locale in ["en", "zh"] {
            let translator = catalog.translator(locale);
            for key in ALL {
                let text = translator.text(key);
                assert!(!text.trim().is_empty() && text != *key, "{locale}: {key}");
            }
        }
    }
}
