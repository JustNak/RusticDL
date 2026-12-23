use gpui::{
    div, prelude::FluentBuilder, px, rgb, Context, Hsla, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled,
};
use gpui_component::{h_flex, tooltip::Tooltip, Icon, IconName, Sizable, StyledExt, Theme};

use super::super::layout::{
    QueueColumns, COL_ACTIONS_W, COL_DATE_W, COL_ETA_W, COL_SIZE_W, COL_SPEED_W, FILE_ICON_W,
    STATUS_BADGE,
};
use super::super::DownloadApp;
use super::chrome::soft_tooltip;
use crate::appearance::{accent_fill, preset_chrome};
use crate::download::FileTypeKind;
use crate::settings::{SortColumn, SortDirection};
use crate::theme_presets::file_type_color;

pub(crate) fn status_chip(text: String, color: Hsla) -> impl IntoElement {
    div().text_xs().font_medium().text_color(color).child(text)
}

pub(crate) fn sortable_header(
    label: &'static str,
    column: SortColumn,
    flex: bool,
    width: Option<gpui::Pixels>,
    center: bool,
    active_column: SortColumn,
    direction: SortDirection,
    theme: &gpui_component::Theme,
    cx: &mut Context<DownloadApp>,
) -> impl IntoElement {
    let active = active_column == column;
    let color = if active {
        theme.foreground
    } else {
        theme.muted_foreground
    };
    let tip: SharedString = if active {
        match direction {
            SortDirection::Asc => {
                format!("Sorted by {label} · ascending (click to reverse)").into()
            }
            SortDirection::Desc => {
                format!("Sorted by {label} · descending (click to reverse)").into()
            }
        }
    } else {
        format!("Sort by {label}").into()
    };

    h_flex()
        .id(SharedString::from(format!("sort-header-{label}")))
        .when(flex, |d| d.flex_1().min_w_0())
        .when_some(width, |d, w| d.w(w).flex_shrink_0())
        .gap_0p5()
        .items_center()
        .when(center, |d| d.justify_center())
        .cursor_pointer()
        .rounded(theme.radius)
        .hover(|s| s.bg(theme.secondary.opacity(0.45)))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.set_sort_column(column, cx);
        }))
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(color)
                .child(label),
        )
        .when(active, |el| {
            el.child(
                Icon::new(match direction {
                    SortDirection::Asc => IconName::ChevronUp,
                    SortDirection::Desc => IconName::ChevronDown,
                })
                .with_size(px(12.))
                .text_color(accent_fill(theme, preset_chrome(cx))),
            )
        })
}

pub(crate) fn metric_cell(
    width: f32,
    text: impl Into<SharedString>,
    color: Hsla,
    medium: bool,
) -> impl IntoElement {
    h_flex()
        .w(px(width))
        .flex_shrink_0()
        .justify_center()
        .items_center()
        .overflow_hidden()
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_xs()
                .when(medium, |d| d.font_medium())
                .text_color(color)
                .child(text.into()),
        )
}

/// `accent` is the color of the Downloading state: `accent_fill` for dots,
/// `accent_text` for text.
pub(crate) fn status_color(tone: i32, theme: &gpui_component::Theme, accent: Hsla) -> Hsla {
    match tone {
        1 => accent,
        2 => theme.success,
        3 => theme.warning,
        4 => theme.danger,
        _ => theme.muted_foreground,
    }
}

/// Icon colour for a file-type group: its own colour for the mode, or the
/// preset's `muted_foreground` for `Other`.
pub(crate) fn file_type_icon_color(kind: FileTypeKind, is_dark: bool, muted: Hsla) -> Hsla {
    file_type_color(kind, is_dark).map_or(muted, |hex| Hsla::from(rgb(hex)))
}

/// Download-list row icon hex for a typed group: brighter on dark rows,
/// deeper on light rows, independent of the sidebar `file_type_color` tokens.
pub(crate) fn tile_file_type_hex(kind: FileTypeKind, is_dark: bool) -> Option<u32> {
    let (dark, light) = match kind {
        FileTypeKind::Video => (0xFFA45C, 0x7A3200),
        FileTypeKind::Audio => (0xC5C4FF, 0x4338A8),
        FileTypeKind::Compressed => (0xD9A6F2, 0x5A2374),
        FileTypeKind::Images => (0x4FE3E4, 0x005659),
        FileTypeKind::Documents => (0xA6E6FF, 0x085A80),
        FileTypeKind::Programs => (0xFFC2E4, 0x8A2F62),
        FileTypeKind::Other => return None,
    };
    Some(if is_dark { dark } else { light })
}

/// Porter-Duff source-over of `fg` onto opaque `bg`. The result is always
/// opaque so a status-dot border matches the painted row, including Default's
/// translucent `list_active` / `list_hover`.
pub(crate) fn composite_over(fg: Hsla, bg: Hsla) -> Hsla {
    let dst = Hsla { a: 1.0, ..bg };
    Hsla {
        a: 1.0,
        ..dst.blend(fg)
    }
}

/// Icon colour the download-list status tile paints for `kind`. Typed groups
/// use high-contrast row hues; `Other` uses a crisp foreground at 85% (dark)
/// or 82% (light) so it still reads on both normal and selected rows.
pub(crate) fn tile_icon_color(kind: FileTypeKind, theme: &Theme) -> Hsla {
    let other = theme
        .foreground
        .opacity(if theme.is_dark() { 0.85 } else { 0.82 });
    tile_file_type_hex(kind, theme.is_dark())
        .map(|hex| Hsla::from(rgb(hex)))
        .unwrap_or_else(|| file_type_icon_color(kind, theme.is_dark(), other))
}

pub(crate) fn file_type_status_tile(
    job_id: &str,
    filename: &str,
    status: &'static str,
    status_color: Hsla,
    cutout_bg: Hsla,
    hover_cutout_bg: Option<Hsla>,
    theme: &Theme,
) -> impl IntoElement {
    let kind = FileTypeKind::from_filename(filename);
    let tip: SharedString = format!("{status} · {}", kind.label()).into();
    let tip_color = theme.muted_foreground;
    let tile = px(FILE_ICON_W);
    let badge = px(STATUS_BADGE);
    let icon_color = tile_icon_color(kind, theme);
    let group_name: SharedString = format!("job-row-{job_id}").into();

    div()
        .id(SharedString::from(format!("file-type-{job_id}")))
        .relative()
        .flex_shrink_0()
        .w(tile)
        .h(tile)
        .flex()
        .items_center()
        .justify_center()
        .tooltip(move |window, cx| soft_tooltip(tip.clone(), tip_color, window, cx))
        .child(
            Icon::empty()
                .path(kind.icon_path())
                .with_size(px(20.))
                .text_color(icon_color),
        )
        .child(
            div()
                .absolute()
                .right(px(1.))
                .bottom(px(1.))
                .w(badge)
                .h(badge)
                .rounded_full()
                .bg(status_color)
                .border_1()
                .border_color(cutout_bg)
                .when_some(hover_cutout_bg, |el, hover| {
                    el.group_hover(group_name.clone(), move |s| s.border_color(hover))
                }),
        )
}

pub(crate) fn name_char_budget(main_w: f32, cols: QueueColumns) -> usize {
    let mut used = 32.0 + FILE_ICON_W + COL_SIZE_W + COL_ACTIONS_W + 12.0 * 5.0;
    if cols.date {
        used += COL_DATE_W + 12.0;
    }
    if cols.speed {
        used += COL_SPEED_W + 12.0;
    }
    if cols.eta {
        used += COL_ETA_W + 12.0;
    }
    let name_px = (main_w - used).max(96.0);
    ((name_px / 8.0) as usize).clamp(16, 200)
}

pub(crate) fn detail_name_char_budget(main_w: f32) -> usize {
    // Panel padding, state tile and gap, close button and gap.
    let used = 40.0 + 40.0 + 12.0 + 28.0 + 12.0;
    let name_px = (main_w - used).max(200.0);
    ((name_px / 8.0) as usize).clamp(40, 280)
}

/// (GPUI's text-overflow ellipsis is unreliable for this flex layout.)
pub(crate) fn ellipsize_name(name: &str, max_chars: usize) -> SharedString {
    let count = name.chars().count();
    if count <= max_chars {
        return SharedString::from(name.to_string());
    }
    let keep = max_chars.saturating_sub(3).max(1);
    let head: String = name.chars().take(keep).collect();
    SharedString::from(format!("{head}..."))
}

#[cfg(test)]
mod tests {
    use super::{
        composite_over, detail_name_char_budget, ellipsize_name, file_type_icon_color,
        name_char_budget, tile_file_type_hex, tile_icon_color, QueueColumns,
    };
    use crate::appearance::{contrast_ratio, hsla_to_hex, mix_hex, stock_theme};
    use crate::download::FileTypeKind;
    use crate::theme_presets::file_type_color;
    use gpui::{rgb, Hsla};

    #[test]
    fn ellipsize_keeps_short_names() {
        assert_eq!(ellipsize_name("readme.txt", 16).as_ref(), "readme.txt");
    }

    #[test]
    fn ellipsize_truncates_long_release_names() {
        let name = "HELLMODE.S02E02.A.NEW.FRIEND.1080p.HIDI.WEB-DL.AAC2.0.H.264-VARYG.mkv.zip";
        let out = ellipsize_name(name, 20);
        assert_eq!(out.as_ref(), "HELLMODE.S02E02.A...");
        assert!(out.as_ref().ends_with("..."));
        assert!(out.chars().count() <= 20);
    }

    #[test]
    fn name_budget_stays_usable_when_metrics_are_open() {
        let cols = QueueColumns {
            date: true,
            speed: true,
            eta: true,
        };
        assert!(name_char_budget(900.0, cols) >= 16);
        assert!(name_char_budget(0.0, cols) >= 16);
    }

    #[test]
    fn detail_name_budget_fits_long_release_names() {
        let name = "HELL.MODE.S02E02.A.NEW.FRIEND.1080p.HIDI.WEB-DL.AAC2.0.H.264-VARYG.mkv.zip";
        assert!(detail_name_char_budget(1100.0) >= name.chars().count());
        assert!(detail_name_char_budget(0.0) >= 40);
    }

    #[test]
    fn file_type_kind_from_common_extensions() {
        assert_eq!(FileTypeKind::from_filename("clip.mp4").label(), "Video");
        assert_eq!(FileTypeKind::from_filename("song.mp3").label(), "Audio");
        assert_eq!(
            FileTypeKind::from_filename("pack.zip").label(),
            "Compressed"
        );
        assert_eq!(FileTypeKind::from_filename("notes").label(), "Other");
    }

    /// `(file name, kind, dark hex, light hex)` from design/file-type-colours/COLOURS.md.
    const ICON_HEX: [(&str, FileTypeKind, &str, &str); 6] = [
        ("clip.mkv", FileTypeKind::Video, "#E37C3A", "#873E03"),
        ("song.flac", FileTypeKind::Audio, "#ABAAFD", "#5C50B9"),
        ("pack.zip", FileTypeKind::Compressed, "#BB7FD8", "#71388B"),
        ("photo.jpg", FileTypeKind::Images, "#3ABDBE", "#006A6B"),
        ("report.pdf", FileTypeKind::Documents, "#91D9FE", "#0D77A0"),
        ("setup.exe", FileTypeKind::Programs, "#FFB4D9", "#A64D7E"),
    ];

    #[test]
    fn row_filenames_map_to_the_expected_kind() {
        for (name, kind, _, _) in ICON_HEX {
            assert_eq!(FileTypeKind::from_filename(name), kind, "{name}");
        }
        assert_eq!(
            FileTypeKind::from_filename("notes.dat"),
            FileTypeKind::Other
        );
    }

    #[test]
    fn icon_colour_is_the_exact_hex_per_kind_and_mode() {
        let muted: Hsla = rgb(0x737373).into();
        for (name, kind, dark, light) in ICON_HEX {
            let kind_of_name = FileTypeKind::from_filename(name);
            assert_eq!(kind_of_name, kind, "{name}");
            assert_eq!(
                hsla_to_hex(file_type_icon_color(kind_of_name, true, muted)).to_uppercase(),
                dark,
                "{kind:?} dark"
            );
            assert_eq!(
                hsla_to_hex(file_type_icon_color(kind_of_name, false, muted)).to_uppercase(),
                light,
                "{kind:?} light"
            );
        }
    }

    #[test]
    fn icon_colour_ignores_the_preset_muted_colour_except_for_other() {
        // Default, Graphite Amber and Moss muted_foreground, dark and light.
        let mutes = [
            0x737373, 0xA9AEB4, 0x55595F, 0xAEBCA6, 0x4C5A45, 0xA3A3A3, 0x525252,
        ];
        for m in mutes {
            let muted: Hsla = rgb(m).into();
            for dark in [true, false] {
                for (_, kind, d, l) in ICON_HEX {
                    let got = hsla_to_hex(file_type_icon_color(kind, dark, muted)).to_uppercase();
                    assert_eq!(
                        got,
                        if dark { d } else { l },
                        "{kind:?} dark={dark} muted={m:06X}"
                    );
                }
                assert_eq!(
                    hsla_to_hex(file_type_icon_color(FileTypeKind::Other, dark, muted)),
                    hsla_to_hex(muted),
                    "Other dark={dark} keeps muted_foreground {m:06X}"
                );
            }
        }
    }
    fn hex(c: Hsla) -> String {
        hsla_to_hex(c).to_uppercase()
    }

    fn hex_u32(c: Hsla) -> u32 {
        u32::from_str_radix(hsla_to_hex(c).trim_start_matches('#'), 16).unwrap()
    }

    fn painted_on(fg: Hsla, bg: Hsla) -> u32 {
        mix_hex(hex_u32(bg), hex_u32(Hsla { a: 1.0, ..fg }), fg.a)
    }

    fn lf(src: &str) -> String {
        src.replace("\r\n", "\n")
    }

    fn production(src: &str) -> String {
        let src = lf(src);
        src.split("#[cfg(test)]")
            .next()
            .expect("source before #[cfg(test)]")
            .to_string()
    }

    fn between(src: &str, start: &str, end: &str) -> String {
        let from = src
            .find(start)
            .unwrap_or_else(|| panic!("missing start token: {start}"));
        let rest = &src[from..];
        let to = rest[start.len()..]
            .find(end)
            .map(|i| i + start.len())
            .unwrap_or_else(|| panic!("missing end token after {start}: {end}"));
        rest[..to].to_string()
    }

    /// `(file name, kind, dark hex, light hex)` the download-list tile paints.
    const TILE_HEX: [(&str, FileTypeKind, &str, &str); 6] = [
        ("clip.mkv", FileTypeKind::Video, "#FFA45C", "#7A3200"),
        ("song.flac", FileTypeKind::Audio, "#C5C4FF", "#4338A8"),
        ("pack.zip", FileTypeKind::Compressed, "#D9A6F2", "#5A2374"),
        ("photo.jpg", FileTypeKind::Images, "#4FE3E4", "#005659"),
        ("report.pdf", FileTypeKind::Documents, "#A6E6FF", "#085A80"),
        ("setup.exe", FileTypeKind::Programs, "#FFC2E4", "#8A2F62"),
    ];

    /// The tile's own colour choice, read from a real stock dark theme and a
    /// real stock light theme (`theme.is_dark()`).
    #[test]
    fn tile_icon_colour_follows_the_theme_mode_per_kind() {
        let dark = stock_theme(true);
        let light = stock_theme(false);
        assert!(dark.is_dark() && !light.is_dark());
        for (name, kind, want_dark, want_light) in TILE_HEX {
            assert_eq!(FileTypeKind::from_filename(name), kind, "{name}");
            assert_eq!(
                hex(tile_icon_color(kind, &dark)),
                want_dark,
                "{kind:?} on the dark theme"
            );
            assert_eq!(
                hex(tile_icon_color(kind, &light)),
                want_light,
                "{kind:?} on the light theme"
            );
            assert_eq!(
                tile_file_type_hex(kind, true)
                    .map(|h| format!("#{h:06X}"))
                    .as_deref(),
                Some(want_dark),
            );
            assert_eq!(
                tile_file_type_hex(kind, false)
                    .map(|h| format!("#{h:06X}"))
                    .as_deref(),
                Some(want_light),
            );
        }
    }

    #[test]
    fn tile_icon_colour_for_other_is_crisp_foreground_not_muted() {
        for is_dark in [true, false] {
            let theme = stock_theme(is_dark);
            let got = tile_icon_color(FileTypeKind::Other, &theme);
            let want_a = if is_dark { 0.85 } else { 0.82 };
            assert!(
                (got.a - want_a).abs() < 1e-4,
                "Other on the {} theme uses foreground opacity {want_a}, got {}",
                if is_dark { "dark" } else { "light" },
                got.a
            );
            assert_eq!(
                hex(Hsla { a: 1.0, ..got }),
                hex(theme.foreground),
                "Other on the {} theme is the theme foreground (not muted)",
                if is_dark { "dark" } else { "light" }
            );
            assert_ne!(
                hex(theme.muted_foreground),
                hex(theme.foreground),
                "muted and foreground must differ so the Other check can fail"
            );
        }
    }

    #[test]
    fn tile_icon_colours_beat_sidebar_file_type_color_contrast() {
        let dark = stock_theme(true);
        let light = stock_theme(false);
        let dark_sel = 0x262626;
        let light_row = 0xFFFFFF;
        for kind in FileTypeKind::ALL {
            if kind == FileTypeKind::Other {
                continue;
            }
            let old_dark = file_type_color(kind, true).unwrap();
            let old_light = file_type_color(kind, false).unwrap();
            let new_dark = tile_file_type_hex(kind, true).unwrap();
            let new_light = tile_file_type_hex(kind, false).unwrap();
            assert!(
                contrast_ratio(new_dark, dark_sel) > contrast_ratio(old_dark, dark_sel),
                "{kind:?} dark tile {new_dark:#06X} must beat sidebar {old_dark:#06X} on #262626 ({} vs {})",
                contrast_ratio(new_dark, dark_sel),
                contrast_ratio(old_dark, dark_sel)
            );
            assert!(
                contrast_ratio(new_light, light_row) >= contrast_ratio(old_light, light_row)
                    || contrast_ratio(new_light, 0xEAEAEA) > contrast_ratio(old_light, 0xEAEAEA),
                "{kind:?} light tile must be higher-contrast than sidebar tokens"
            );
            assert_ne!(
                hex(tile_icon_color(kind, &dark)),
                hex(file_type_icon_color(kind, true, dark.muted_foreground)),
                "{kind:?} row colour must not reuse the sidebar token on dark"
            );
            assert_ne!(
                hex(tile_icon_color(kind, &light)),
                hex(file_type_icon_color(kind, false, light.muted_foreground)),
                "{kind:?} row colour must not reuse the sidebar token on light"
            );
        }
    }

    #[test]
    fn tile_icon_colours_meet_strong_contrast_on_default_rows() {
        let dark = stock_theme(true);
        let light = stock_theme(false);
        let dark_row = 0x161616;
        let dark_sel = 0x262626;
        for kind in FileTypeKind::ALL {
            let color = tile_icon_color(kind, &dark);
            for (bg_name, bg) in [
                ("#161616", dark_row),
                ("#262626", dark_sel),
                ("theme.list", painted_on(dark.list, dark.background)),
                ("theme.list_active", painted_on(dark.list_active, dark.list)),
                ("theme.list_hover", painted_on(dark.list_hover, dark.list)),
            ] {
                let painted = painted_on(color, Hsla::from(rgb(bg)));
                let ratio = contrast_ratio(painted, bg);
                assert!(
                    ratio >= 5.5,
                    "{kind:?} dark on {bg_name} #{bg:06X} = {ratio:.2} < 5.5 (painted #{painted:06X})"
                );
            }

            let color = tile_icon_color(kind, &light);
            let light_active = painted_on(light.list_active, light.list);
            for (bg_name, bg) in [
                ("#ffffff", 0xFFFFFF),
                ("theme.list", painted_on(light.list, light.background)),
                ("theme.list_active", light_active),
                ("theme.list_hover", painted_on(light.list_hover, light.list)),
            ] {
                let painted = painted_on(color, Hsla::from(rgb(bg)));
                let ratio = contrast_ratio(painted, bg);
                assert!(
                    ratio >= 5.0,
                    "{kind:?} light on {bg_name} #{bg:06X} = {ratio:.2} < 5.0 (painted #{painted:06X})"
                );
            }
        }
    }

    #[test]
    fn file_type_status_tile_paints_a_bare_icon_without_a_container_box() {
        let src = production(include_str!("queue.rs"));
        let body = between(
            &src,
            "pub(crate) fn file_type_status_tile(",
            "pub(crate) fn name_char_budget(",
        );
        assert!(
            body.contains(".id(SharedString::from(format!(\"file-type-{job_id}\")))"),
            "tile must keep the file-type-{{job_id}} element id"
        );
        assert!(
            body.contains(".with_size(px(20.))"),
            "bare file-type SVG must be px(20.) so it fills the freed tile"
        );
        assert!(
            !body.contains(".with_size(px(14.))") && !body.contains(".with_size(px(16.))"),
            "tile must not keep the old boxed 14px/16px icon size"
        );
        assert!(
            !body.contains(".bg(fill)"),
            "outer file-type wrapper must not paint .bg(fill)"
        );
        assert!(
            body.contains(".border_1()") && body.contains(".border_color(cutout_bg)"),
            "status-dot keeps a cutout ring; the outer wrapper check below forbids a container border"
        );
        assert!(
            !body.contains(".rounded(theme.radius)"),
            "outer file-type wrapper must not round a container box"
        );
        assert!(
            !body.contains("let fill") && !body.contains("let ring"),
            "unused fill/ring container locals must be gone"
        );
        assert!(
            body.contains("cutout_bg") && body.contains(".border_color(cutout_bg)"),
            "status-dot cutout ring must use the composited row fill"
        );
        assert!(
            body.contains(".group_hover(") && body.contains("s.border_color(hover)"),
            "status-dot must update its cutout on row group hover"
        );
        let outer = between(
            &body,
            ".id(SharedString::from(format!(\"file-type-{job_id}\")))",
            ".child(",
        );
        assert!(
            !outer.contains(".bg(")
                && !outer.contains(".border_1()")
                && !outer.contains(".rounded("),
            "tokens on the outer file-type-{{job_id}} wrapper must not paint a box: {outer}"
        );
    }

    #[test]
    fn composite_over_flattens_translucent_list_active_onto_list() {
        for is_dark in [true, false] {
            let theme = stock_theme(is_dark);
            assert!(
                theme.list_active.a < 1.0,
                "Default {} list_active must be translucent so this check can fail",
                if is_dark { "dark" } else { "light" }
            );
            let got = composite_over(theme.list_active, theme.list);
            assert!(
                (got.a - 1.0).abs() < 1e-4,
                "cutout on the {} theme must be opaque, got a={}",
                if is_dark { "dark" } else { "light" },
                got.a
            );
            let expect = mix_hex(
                hex_u32(theme.list),
                hex_u32(Hsla {
                    a: 1.0,
                    ..theme.list_active
                }),
                theme.list_active.a,
            );
            assert_eq!(
                hex_u32(got),
                expect,
                "Default {} list_active over list must be source-over (got {} want #{expect:06X})",
                if is_dark { "dark" } else { "light" },
                hex(got)
            );
            assert_ne!(
                hex(Hsla {
                    a: 1.0,
                    ..theme.list_active
                }),
                hex(got),
                "compositing must not be a plain alpha strip"
            );
        }
    }

    #[test]
    fn job_row_wires_group_hover_cutout_into_the_file_type_status_tile() {
        let src = production(include_str!("../job_row.rs"));
        let render = between(
            &src,
            "pub(crate) fn render_job_row(",
            "pub(crate) fn can_open_file(",
        );
        assert!(
            render.contains(".group(SharedString::from(format!(\"job-row-{}\", id)))"),
            "row must be a GPUI group so the status-dot can group_hover: {render}"
        );
        let call = between(&src, "file_type_status_tile(", "))");
        assert!(
            call.contains("cutout_bg") && call.contains("hover_cutout_bg"),
            "render_job_row must pass composited cutout and hover cutout: {call}"
        );
        assert!(
            render.contains("let card_fill = connected_chrome(cx).card_fill;")
                && render.contains("composite_over(row_bg, card_fill)")
                && render.contains("composite_over(theme.list_hover, card_fill)")
                && !render.contains("composite_over(row_bg, theme.list)")
                && !render.contains("composite_over(theme.list_hover, theme.list)"),
            "cutouts must composite translucent fills over the queue card card_fill, not theme.list"
        );
    }

    #[test]
    fn production_helpers_normalize_crlf_queue_and_job_row_sources() {
        let queue = production(&lf(include_str!("queue.rs")).replace('\n', "\r\n"));
        let row = production(&lf(include_str!("../job_row.rs")).replace('\n', "\r\n"));
        assert!(
            !queue.contains('\r'),
            "production() must normalize CRLF sources to LF"
        );
        assert!(
            !row.contains('\r'),
            "production() must normalize CRLF sources to LF"
        );
        assert!(queue.contains("fn file_type_status_tile("));
        assert!(row.contains("fn render_job_row("));
    }
}
