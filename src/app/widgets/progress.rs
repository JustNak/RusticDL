use gpui::{div, px, relative, Hsla, IntoElement, ParentElement, Styled};
use gpui_component::{h_flex, progress::Progress};

use crate::settings::ProgressStyle;

/// Bar with a flat track color, used when a named preset sets the track to
/// its `border` token. gpui-component's `Progress` always tints its track
/// from the bar color, so this draws the same shape itself.
fn tracked_bar(value: f32, color: Hsla, track: Hsla, height: f32) -> gpui::AnyElement {
    let fill = div()
        .absolute()
        .top_0()
        .left_0()
        .h_full()
        .w(relative(value / 100.0))
        .bg(color)
        .rounded_full();
    let fill = if value >= 100.0 {
        fill
    } else {
        fill.rounded_r_none()
    };
    div()
        .w_full()
        .relative()
        .h(px(height))
        .rounded_full()
        .bg(track)
        .child(fill)
        .into_any_element()
}

/// `track` is `Some` only under a named preset (see `PresetChrome::track`);
/// `None` keeps today's look exactly.
pub(crate) fn styled_progress(
    value: f32,
    color: Hsla,
    style: ProgressStyle,
    track: Option<Hsla>,
) -> impl IntoElement {
    let value = value.clamp(0.0, 100.0);
    match (style, track) {
        (ProgressStyle::Solid, Some(track)) => tracked_bar(value, color, track, 6.),
        (ProgressStyle::Soft, Some(track)) => tracked_bar(value, color.opacity(0.85), track, 4.),
        (ProgressStyle::Glow, Some(track)) => tracked_bar(value, color, track, 9.),
        (ProgressStyle::Solid, None) => Progress::new()
            .value(value)
            .bg(color)
            .h(px(6.))
            .w_full()
            .rounded_full()
            .into_any_element(),
        (ProgressStyle::Soft, None) => Progress::new()
            .value(value)
            .bg(color.opacity(0.85))
            .h(px(4.))
            .w_full()
            .rounded_full()
            .into_any_element(),
        (ProgressStyle::Glow, None) => Progress::new()
            .value(value)
            .bg(color)
            .h(px(9.))
            .w_full()
            .rounded_full()
            .into_any_element(),
        (ProgressStyle::Segmented, track) => {
            const SEGMENTS: u32 = 12;
            let filled = ((value / 100.0) * SEGMENTS as f32).round() as u32;
            h_flex()
                .w_full()
                .gap_0p5()
                .h(px(8.))
                .items_center()
                .children((0..SEGMENTS).map(move |i| {
                    let on = i < filled;
                    div().flex_1().h_full().rounded(px(2.)).bg(if on {
                        color
                    } else {
                        track.unwrap_or_else(|| color.opacity(0.16))
                    })
                }))
                .into_any_element()
        }
    }
}
