use gpui_component::IconName;

use crate::download::FileTypeKind;
use crate::format::QueueFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    All,
    Active,
    Completed,
    Failed,
    Settings,
    FileType(FileTypeKind),
}

/// Whether a sidebar queue-filter row should be painted.
///
/// `Active` and `Failed` hide at count 0; every other variant stays visible.
pub(crate) fn show_sidebar_filter(filter: FilterKind, active: usize, failed: usize) -> bool {
    match filter {
        FilterKind::Active => active > 0,
        FilterKind::Failed => failed > 0,
        FilterKind::All
        | FilterKind::Completed
        | FilterKind::Settings
        | FilterKind::FileType(_) => true,
    }
}

/// Map a selected filter onto one the sidebar still shows.
///
/// `Active` / `Failed` fall back to `All` when their count is 0; other
/// variants are returned unchanged.
pub(crate) fn resolve_visible_filter(
    filter: FilterKind,
    active: usize,
    failed: usize,
) -> FilterKind {
    match filter {
        FilterKind::Active if active == 0 => FilterKind::All,
        FilterKind::Failed if failed == 0 => FilterKind::All,
        other => other,
    }
}

impl FilterKind {
    pub(crate) fn queue_filter(self) -> QueueFilter {
        match self {
            Self::All | Self::Settings => QueueFilter::All,
            Self::Active => QueueFilter::Active,
            Self::Completed => QueueFilter::Completed,
            Self::Failed => QueueFilter::Failed,
            Self::FileType(kind) => QueueFilter::FileType(kind),
        }
    }

    pub(crate) fn nav_icon(self) -> IconName {
        match self {
            Self::All | Self::FileType(_) => IconName::Inbox,
            Self::Active => IconName::ArrowDown,
            Self::Completed => IconName::CircleCheck,
            Self::Failed => IconName::CircleX,
            Self::Settings => IconName::Settings,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{resolve_visible_filter, show_sidebar_filter, FilterKind};
    use crate::download::FileTypeKind;

    #[test]
    fn show_sidebar_filter_hides_active_and_failed_at_zero() {
        assert!(!show_sidebar_filter(FilterKind::Active, 0, 0));
        assert!(!show_sidebar_filter(FilterKind::Active, 0, 9));
        assert!(!show_sidebar_filter(FilterKind::Failed, 0, 0));
        assert!(!show_sidebar_filter(FilterKind::Failed, 9, 0));
    }

    #[test]
    fn show_sidebar_filter_shows_active_and_failed_when_count_is_nonzero() {
        assert!(show_sidebar_filter(FilterKind::Active, 1, 0));
        assert!(show_sidebar_filter(FilterKind::Active, 3, 2));
        assert!(show_sidebar_filter(FilterKind::Failed, 0, 1));
        assert!(show_sidebar_filter(FilterKind::Failed, 2, 4));
    }

    #[test]
    fn show_sidebar_filter_keeps_all_completed_and_file_type_visible() {
        for (active, failed) in [(0, 0), (1, 0), (0, 1), (4, 5)] {
            assert!(show_sidebar_filter(FilterKind::All, active, failed));
            assert!(show_sidebar_filter(FilterKind::Completed, active, failed));
            assert!(show_sidebar_filter(
                FilterKind::FileType(FileTypeKind::Video),
                active,
                failed
            ));
            assert!(show_sidebar_filter(
                FilterKind::FileType(FileTypeKind::Other),
                active,
                failed
            ));
        }
    }

    #[test]
    fn resolve_visible_filter_falls_back_from_empty_active_to_all() {
        assert_eq!(
            resolve_visible_filter(FilterKind::Active, 0, 0),
            FilterKind::All
        );
        assert_eq!(
            resolve_visible_filter(FilterKind::Active, 0, 2),
            FilterKind::All
        );
    }

    #[test]
    fn resolve_visible_filter_keeps_active_when_count_is_nonzero() {
        assert_eq!(
            resolve_visible_filter(FilterKind::Active, 1, 0),
            FilterKind::Active
        );
        assert_eq!(
            resolve_visible_filter(FilterKind::Active, 4, 3),
            FilterKind::Active
        );
    }

    #[test]
    fn resolve_visible_filter_falls_back_from_empty_failed_to_all() {
        assert_eq!(
            resolve_visible_filter(FilterKind::Failed, 0, 0),
            FilterKind::All
        );
        assert_eq!(
            resolve_visible_filter(FilterKind::Failed, 2, 0),
            FilterKind::All
        );
    }

    #[test]
    fn resolve_visible_filter_keeps_failed_when_count_is_nonzero() {
        assert_eq!(
            resolve_visible_filter(FilterKind::Failed, 0, 1),
            FilterKind::Failed
        );
        assert_eq!(
            resolve_visible_filter(FilterKind::Failed, 3, 2),
            FilterKind::Failed
        );
    }

    #[test]
    fn resolve_visible_filter_leaves_other_kinds_unchanged_at_zero_counts() {
        assert_eq!(
            resolve_visible_filter(FilterKind::Completed, 0, 0),
            FilterKind::Completed
        );
        assert_eq!(
            resolve_visible_filter(FilterKind::All, 0, 0),
            FilterKind::All
        );
        assert_eq!(
            resolve_visible_filter(FilterKind::Settings, 0, 0),
            FilterKind::Settings
        );
        assert_eq!(
            resolve_visible_filter(FilterKind::FileType(FileTypeKind::Audio), 0, 0),
            FilterKind::FileType(FileTypeKind::Audio)
        );
    }
}
