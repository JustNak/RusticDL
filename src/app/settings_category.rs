use gpui::SharedString;
use gpui_component::IconName;

use crate::branding::APP_NAME;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SettingsCategory {
    #[default]
    General,
    DownloadEngine,
    System,
    Browser,
    Appearance,
    About,
}

impl SettingsCategory {
    pub(crate) const ALL: [Self; 6] = [
        Self::General,
        Self::DownloadEngine,
        Self::System,
        Self::Browser,
        Self::Appearance,
        Self::About,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::DownloadEngine => "Download Engine",
            Self::System => "System",
            Self::Browser => "Browser",
            Self::Appearance => "Appearance",
            Self::About => "About",
        }
    }

    pub(crate) fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Folder,
            Self::DownloadEngine => IconName::ArrowDown,
            Self::System => IconName::Settings,
            Self::Browser => IconName::ExternalLink,
            Self::Appearance => IconName::Palette,
            Self::About => IconName::Info,
        }
    }

    pub(crate) fn panel_title(self) -> SharedString {
        match self {
            Self::Browser => "Browser capture".into(),
            Self::About => format!("About {APP_NAME}").into(),
            other => other.label().into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::IconNamed;

    #[test]
    fn about_is_the_last_settings_category() {
        assert_eq!(SettingsCategory::ALL.last(), Some(&SettingsCategory::About));
        assert_eq!(SettingsCategory::About.label(), "About");
        assert_eq!(
            SettingsCategory::About.panel_title().as_ref(),
            "About RusticDL"
        );
        assert_eq!(
            SettingsCategory::About.icon().path().as_ref(),
            "icons/info.svg"
        );
    }

    #[test]
    fn existing_panel_titles_are_unchanged() {
        assert_eq!(
            SettingsCategory::Browser.panel_title().as_ref(),
            "Browser capture"
        );
        assert_eq!(SettingsCategory::General.panel_title().as_ref(), "General");
        assert_eq!(
            SettingsCategory::DownloadEngine.panel_title().as_ref(),
            "Download Engine"
        );
    }
}
