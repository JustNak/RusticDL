use std::rc::Rc;

use gpui::{
    div, prelude::FluentBuilder, px, relative, rgb, AnyElement, App, Context, Corner, Div,
    ElementId, Entity, Hsla, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement, Styled, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    switch::Switch,
    tooltip::Tooltip,
    v_flex, ActiveTheme, Disableable, Icon, IconName, Side, Sizable, StyledExt, Theme,
};

use super::super::DownloadApp;
use crate::appearance::preset_chrome;
use crate::download::FileTypeKind;
use crate::settings::ThemePreset;
use crate::theme_presets::{file_type_colors, preset_tokens, PresetTokens};

pub(crate) fn settings_bays() -> Div {
    v_flex().w_full().gap_4()
}

pub(crate) fn field_label(text: &'static str, cx: &App) -> impl IntoElement {
    let theme = cx.theme().clone();
    div()
        .text_xs()
        .font_semibold()
        .text_color(theme.foreground)
        .child(text)
}

pub(crate) fn field_hint(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    let theme = cx.theme().clone();
    div()
        .text_xs()
        .font_normal()
        .text_color(theme.muted_foreground.opacity(0.78))
        .child(text.into())
}

pub(crate) fn settings_field_label(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    let theme = cx.theme().clone();
    div()
        .text_sm()
        .font_semibold()
        .text_color(theme.foreground)
        .child(text.into())
}

pub(crate) fn settings_input_with_reset(
    id: impl Into<SharedString>,
    input: &Entity<InputState>,
    current: &str,
    default_value: &str,
    default_label: impl Into<SharedString>,
    app: Entity<DownloadApp>,
    disabled: bool,
) -> Input {
    let dirty = current.trim() != default_value.trim();
    let default_owned = default_value.to_string();
    let tip: SharedString = format!("Reset to default ({})", default_label.into()).into();
    let reset_id = id.into();
    let input_entity = input.clone();

    Input::new(input)
        .w_full()
        .disabled(disabled)
        .when(dirty && !disabled, |inp| {
            inp.suffix(
                Button::new(reset_id)
                    .ghost()
                    .compact()
                    .icon(Icon::empty().path("icons/rotate-cw.svg"))
                    .tooltip(tip)
                    .on_click({
                        let input_entity = input_entity.clone();
                        let default_owned = default_owned.clone();
                        let app = app.clone();
                        move |_, window, cx| {
                            input_entity.update(cx, |state, cx| {
                                state.set_value(default_owned.clone(), window, cx);
                            });
                            let _ = app.update(cx, |_, cx| cx.notify());
                        }
                    }),
            )
        })
}

pub(crate) fn settings_control_row(
    label: impl Into<SharedString>,
    hint: Option<SharedString>,
    control: impl IntoElement,
    cx: &mut App,
) -> impl IntoElement {
    row_shell(label.into(), hint, control, cx)
}

fn row_shell(
    label: SharedString,
    hint: Option<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_4()
        .items_center()
        .justify_between()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(settings_field_label(label, cx))
                .when_some(hint, |el, text| el.child(field_hint(text, cx))),
        )
        .child(div().flex_shrink_0().child(control))
}

fn bay_fill(theme: &Theme) -> Hsla {
    if theme.is_dark() {
        theme.secondary.opacity(0.38)
    } else {
        theme.group_box.opacity(0.92)
    }
}

#[derive(IntoElement)]
pub(crate) struct SettingsBay {
    title: SharedString,
    children: Vec<AnyElement>,
}

impl SettingsBay {
    pub(crate) fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            children: Vec::new(),
        }
    }

    pub(crate) fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub(crate) fn children<I>(mut self, children: I) -> Self
    where
        I: IntoIterator,
        I::Item: IntoElement,
    {
        self.children
            .extend(children.into_iter().map(|c| c.into_any_element()));
        self
    }
}

impl RenderOnce for SettingsBay {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let bay_id: SharedString = format!("settings-bay-{}", self.title).into();

        div()
            .id(bay_id)
            .w_full()
            .rounded(theme.radius_lg)
            .bg(bay_fill(&theme))
            .child(
                v_flex()
                    .w_full()
                    .px(px(16.))
                    .py(px(14.))
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child(self.title),
                    )
                    .children(self.children),
            )
    }
}

type ToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub(crate) struct SettingsToggleRow {
    id: ElementId,
    label: SharedString,
    hint: Option<SharedString>,
    checked: bool,
    disabled: bool,
    on_toggle: ToggleHandler,
}

impl SettingsToggleRow {
    pub(crate) fn new<F>(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        checked: bool,
        on_toggle: F,
    ) -> Self
    where
        F: Fn(bool, &mut Window, &mut App) + 'static,
    {
        Self {
            id: id.into(),
            label: label.into(),
            hint: None,
            checked,
            disabled: false,
            on_toggle: Rc::new(on_toggle),
        }
    }

    pub(crate) fn hint(mut self, text: impl Into<SharedString>) -> Self {
        self.hint = Some(text.into());
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for SettingsToggleRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let on_toggle = self.on_toggle.clone();
        let switch = preset_switch(
            self.id,
            self.checked,
            self.disabled,
            false,
            preset_chrome(cx),
            move |next, window, cx| on_toggle(next, window, cx),
        );
        row_shell(self.label, self.hint, switch, cx)
    }
}

/// A switch. Under a named preset it is drawn here (themes-v2 `.switch`):
/// the track is the preset accent when on, its mixed `bg`/`text` gray when
/// off, with the accent ink / `text` thumb. gpui-component's `Switch` always
/// paints `primary`, which is the button color. Default and Customize keep
/// that stock switch.
fn preset_switch(
    id: impl Into<ElementId>,
    checked: bool,
    disabled: bool,
    small: bool,
    chrome: Option<crate::appearance::PresetChrome>,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let Some(c) = chrome else {
        let mut switch = Switch::new(id)
            .checked(checked)
            .disabled(disabled)
            .on_click(move |next, window, cx| on_change(*next, window, cx));
        if small {
            switch = switch.small();
        }
        return switch.into_any_element();
    };
    let (w, h, thumb) = if small {
        (28., 16., 10.)
    } else {
        (34., 18., 12.)
    };
    let pad = (h - thumb) / 2.0;
    div()
        .id(id.into())
        .w(px(w))
        .h(px(h))
        .flex_shrink_0()
        .rounded_full()
        .p(px(pad))
        .bg(if checked { c.accent } else { c.switch_off })
        .when(disabled, |el| el.opacity(0.45))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .on_click(move |_, window, cx| on_change(!checked, window, cx))
        })
        .child(
            div()
                .size(px(thumb))
                .rounded_full()
                .when(checked, |el| el.ml(px(w - thumb - 2.0 * pad)))
                .bg(if checked { c.ink } else { c.switch_thumb }),
        )
        .into_any_element()
}

#[derive(Clone)]
pub(crate) struct ExclusiveOpt<V: Copy> {
    pub value: V,
    #[allow(dead_code)]
    pub id: SharedString,
    pub label: SharedString,
    pub icon: Option<IconName>,
    /// Icon from `assets/icons/` when `IconName` has no match.
    pub icon_path: Option<SharedString>,
    pub tooltip: Option<SharedString>,
}

impl<V: Copy> ExclusiveOpt<V> {
    pub(crate) fn new(
        value: V,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
    ) -> Self {
        Self {
            value,
            id: id.into(),
            label: label.into(),
            icon: None,
            icon_path: None,
            tooltip: None,
        }
    }

    pub(crate) fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub(crate) fn icon_path(mut self, path: impl Into<SharedString>) -> Self {
        self.icon_path = Some(path.into());
        self
    }

    pub(crate) fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }
}

type ExclusiveHandler<V> = Rc<dyn Fn(V, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub(crate) struct SettingsExclusiveRow<V: Copy + PartialEq + 'static> {
    bar_id: SharedString,
    label: SharedString,
    hint: Option<SharedString>,
    selected: V,
    options: Vec<ExclusiveOpt<V>>,
    disabled: bool,
    on_select: ExclusiveHandler<V>,
}

impl<V: Copy + PartialEq + 'static> SettingsExclusiveRow<V> {
    pub(crate) fn new<F>(
        bar_id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        selected: V,
        options: impl IntoIterator<Item = ExclusiveOpt<V>>,
        on_select: F,
    ) -> Self
    where
        F: Fn(V, &mut Window, &mut App) + 'static,
    {
        Self {
            bar_id: bar_id.into(),
            label: label.into(),
            hint: None,
            selected,
            options: options.into_iter().collect(),
            disabled: false,
            on_select: Rc::new(on_select),
        }
    }

    pub(crate) fn hint(mut self, text: impl Into<SharedString>) -> Self {
        self.hint = Some(text.into());
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl<V: Copy + PartialEq + 'static> RenderOnce for SettingsExclusiveRow<V> {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let selected_value = self.selected;
        let current = self.options.iter().find(|opt| opt.value == selected_value);
        let current_label = current
            .map(|opt| opt.label.clone())
            .unwrap_or_else(|| "Choose".into());
        let current_icon = current.and_then(|opt| opt.icon.clone());
        let disabled = self.disabled;
        let options = self.options;
        let on_select = self.on_select;

        let trigger = Button::new(self.bar_id)
            .outline()
            .small()
            .min_w(px(132.))
            .label(current_label)
            .dropdown_caret(true)
            .disabled(disabled)
            .when_some(current_icon, |btn, icon| btn.icon(icon));

        let control = if disabled {
            trigger.into_any_element()
        } else {
            trigger
                .dropdown_menu_with_anchor(Corner::TopRight, {
                    let options = options.clone();
                    let on_select = on_select.clone();
                    move |menu, _, _| {
                        let mut menu = menu.min_w(px(168.)).check_side(Side::Right);
                        for opt in options.iter().cloned() {
                            let value = opt.value;
                            let on_select = on_select.clone();
                            let mut item =
                                PopupMenuItem::new(opt.label).checked(value == selected_value);
                            if let Some(icon) = opt.icon {
                                item = item.icon(icon);
                            }
                            menu = menu.item(item.on_click(move |_, window, cx| {
                                on_select(value, window, cx);
                            }));
                        }
                        menu
                    }
                })
                .into_any_element()
        };

        row_shell(self.label, self.hint, control, cx)
    }
}

/// Segmented control row (themes-v2 `.seg`): 2 px padded pill, 26 px
/// segments, the selected one filled with the nav-selection color and its icon
/// in the accent. Used for Theme (Light / Dark / System).
#[derive(IntoElement)]
pub(crate) struct SettingsSegmentedRow<V: Copy + PartialEq + 'static> {
    bar_id: SharedString,
    label: SharedString,
    selected: V,
    options: Vec<ExclusiveOpt<V>>,
    on_select: ExclusiveHandler<V>,
}

impl<V: Copy + PartialEq + 'static> SettingsSegmentedRow<V> {
    pub(crate) fn new<F>(
        bar_id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        selected: V,
        options: impl IntoIterator<Item = ExclusiveOpt<V>>,
        on_select: F,
    ) -> Self
    where
        F: Fn(V, &mut Window, &mut App) + 'static,
    {
        Self {
            bar_id: bar_id.into(),
            label: label.into(),
            selected,
            options: options.into_iter().collect(),
            on_select: Rc::new(on_select),
        }
    }
}

impl<V: Copy + PartialEq + 'static> RenderOnce for SettingsSegmentedRow<V> {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let colors = segmented_colors(&theme, preset_chrome(cx));
        let selected_value = self.selected;
        let bar_id = self.bar_id;
        let on_select = self.on_select;

        let control = h_flex()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .children(self.options.into_iter().map(|opt| {
                let on = opt.value == selected_value;
                let value = opt.value;
                let on_select = on_select.clone();
                let icon = match (&opt.icon_path, &opt.icon) {
                    (Some(path), _) => Some(Icon::empty().path(path.clone())),
                    (None, Some(name)) => Some(Icon::new(name.clone())),
                    (None, None) => None,
                };
                h_flex()
                    .id(SharedString::from(format!("{bar_id}-{}", opt.id)))
                    .h(px(26.))
                    .px(px(12.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(5.))
                    .text_sm()
                    .font_medium()
                    .cursor_pointer()
                    .text_color(if on { colors.text } else { colors.muted })
                    .when(on, |el| el.bg(colors.selected))
                    .when(!on, |el| el.hover(|s| s.bg(colors.selected.opacity(0.5))))
                    .when_some(icon, |el, icon| {
                        el.child(icon.with_size(px(16.)).text_color(if on {
                            colors.accent
                        } else {
                            colors.muted
                        }))
                    })
                    .child(opt.label.clone())
                    .when_some(opt.tooltip.clone(), |el, tip| {
                        el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    })
                    .on_click(move |_, window, cx| on_select(value, window, cx))
            }));

        row_shell(self.label, None, control, cx)
    }
}

/// Colors of the segmented control: the preset's own tokens under a named
/// preset (muted text, nav-selection fill, accent icon); under Default and
/// Customize the stock theme, with the Default muted token for unselected
/// text so it keeps 4.5:1 on the surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SegmentedColors {
    pub text: Hsla,
    pub muted: Hsla,
    pub selected: Hsla,
    pub accent: Hsla,
}

pub(crate) fn segmented_colors(
    theme: &Theme,
    chrome: Option<crate::appearance::PresetChrome>,
) -> SegmentedColors {
    match chrome {
        Some(c) => SegmentedColors {
            text: theme.foreground,
            muted: theme.muted_foreground,
            selected: c.nav_active,
            accent: c.accent,
        },
        None => SegmentedColors {
            text: theme.foreground,
            muted: rgb(
                preset_tokens(ThemePreset::Default, theme.is_dark()).map_or(0xA3A3A3, |t| t.muted)
            )
            .into(),
            selected: theme.accent,
            accent: theme.primary,
        },
    }
}

#[derive(IntoElement)]
pub(crate) struct TypeFolderStrip {
    kind: FileTypeKind,
    folder_input: Entity<InputState>,
    current_folder: String,
    enabled: bool,
    organize_master: bool,
    app: Entity<DownloadApp>,
    on_enabled: ToggleHandler,
}

impl TypeFolderStrip {
    pub(crate) fn new<F>(
        kind: FileTypeKind,
        folder_input: &Entity<InputState>,
        current_folder: &str,
        enabled: bool,
        organize_master: bool,
        app: Entity<DownloadApp>,
        on_enabled: F,
    ) -> Self
    where
        F: Fn(bool, &mut Window, &mut App) + 'static,
    {
        Self {
            kind,
            folder_input: folder_input.clone(),
            current_folder: current_folder.to_string(),
            enabled,
            organize_master,
            app,
            on_enabled: Rc::new(on_enabled),
        }
    }
}

impl RenderOnce for TypeFolderStrip {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let kind = self.kind;
        let label = kind.label();
        let default_name = kind.default_folder_name();
        let locked = !self.organize_master;
        let on_enabled = self.on_enabled.clone();
        let switch_id: SharedString = format!("category-enabled-{label}").into();

        h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .opacity(if locked { 0.55 } else { 1.0 })
            .child(
                div()
                    .size(px(28.))
                    .flex_shrink_0()
                    .rounded(theme.radius)
                    .bg(theme
                        .secondary
                        .opacity(if theme.is_dark() { 0.7 } else { 0.9 }))
                    .border_1()
                    .border_color(theme.border.opacity(0.5))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::empty()
                            .path(kind.icon_path())
                            .with_size(px(14.))
                            .text_color(theme.muted_foreground),
                    ),
            )
            .child(
                div()
                    .w(px(96.))
                    .flex_shrink_0()
                    .text_sm()
                    .text_color(theme.foreground)
                    .child(label),
            )
            .child(
                settings_input_with_reset(
                    format!("category-folder-reset-{label}"),
                    &self.folder_input,
                    &self.current_folder,
                    default_name,
                    default_name,
                    self.app,
                    locked,
                )
                .flex_1(),
            )
            .child(preset_switch(
                switch_id,
                self.enabled,
                locked,
                true,
                preset_chrome(cx),
                move |next, window, cx| on_enabled(next, window, cx),
            ))
    }
}

/// One card in the Appearance preset picker: a thumbnail of the main window
/// drawn in the preset's own tokens, its name and its accent/state dots.
/// `ThemePreset::Custom` draws the Customize card instead.
pub(crate) fn preset_card(
    preset: ThemePreset,
    selected: bool,
    is_dark: bool,
    cx: &mut Context<DownloadApp>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let (ring, ink) = match preset_chrome(cx) {
        Some(chrome) => (chrome.accent, chrome.ink),
        None => (theme.primary, theme.primary_foreground),
    };
    let tokens = preset_tokens(preset, is_dark);

    let name_row = h_flex()
        .gap_2()
        .px(px(3.))
        .items_center()
        .text_sm()
        .font_medium()
        .text_color(theme.foreground)
        .child(preset.label())
        .when_some(tokens, |row, t| {
            row.child(
                h_flex().ml_auto().gap_1().children(
                    [t.accent, t.ok, t.warn, t.err]
                        .map(|c| div().size(px(8.)).rounded_full().bg(rgb(c))),
                ),
            )
        });

    let preview = match tokens {
        Some(t) => preset_thumbnail(t, is_dark).into_any_element(),
        None => h_flex()
            .h(px(118.))
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_dashed()
            .border_color(theme.border)
            .child(
                Icon::empty()
                    .path("icons/paintbrush.svg")
                    .with_size(px(26.))
                    .text_color(theme.muted_foreground),
            )
            .into_any_element(),
    };

    v_flex()
        .id(SharedString::from(format!("preset-{}", preset.label())))
        .relative()
        .gap_2()
        .pt(px(7.))
        .px(px(7.))
        .pb(px(9.))
        .rounded(px(9.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary)
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.set_theme_preset(preset, window, cx);
        }))
        .child(preview)
        .child(name_row)
        .when(selected, |card| {
            card.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(9.))
                    .border_2()
                    .border_color(ring),
            )
            .child(
                h_flex()
                    .absolute()
                    .top(px(13.))
                    .right(px(13.))
                    .size(px(18.))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .bg(ring)
                    .child(
                        Icon::empty()
                            .path("icons/check.svg")
                            .with_size(px(11.))
                            .text_color(ink),
                    ),
            )
        })
}

/// Main-window thumbnail for a preset card: sidebar with the active item and
/// type rows, toolbar, and six download rows (two downloading, paused,
/// queued, done, failed).
fn preset_thumbnail(t: &PresetTokens, is_dark: bool) -> impl IntoElement {
    let c = |hex: u32| -> Hsla { rgb(hex).into() };
    let bar = |w: f32, h: f32, color: Hsla| div().w(relative(w)).h(px(h)).rounded(px(2.)).bg(color);

    let active_item = if t.bold {
        bar(0.74, 7., c(t.navsel)).my(px(-1.))
    } else {
        bar(0.74, 4., c(t.text).opacity(0.9))
    }
    .relative()
    .child(
        div()
            .absolute()
            .left(px(-7.))
            .top(px(-2.))
            .bottom(px(-2.))
            .w(px(2.))
            .bg(c(t.accent)),
    );
    let type_widths = [0.58, 0.50, 0.64, 0.54, 0.60];
    let sidebar = v_flex()
        .h_full()
        .w(relative(0.27))
        .flex_shrink_0()
        .gap(px(7.))
        .pt(px(22.))
        .px(px(7.))
        .bg(c(t.side))
        .border_r_1()
        .border_color(c(t.border))
        .child(active_item)
        .children(
            file_type_colors(is_dark)
                .into_iter()
                .zip(type_widths)
                .map(|(color, w)| bar(w, 3., c(color).opacity(0.85)).ml(px(7.))),
        );

    let toolbar = h_flex()
        .h(px(20.))
        .flex_shrink_0()
        .gap(px(6.))
        .px(px(9.))
        .mb(px(1.))
        .items_center()
        .border_b_1()
        .border_color(c(t.border))
        .child(
            div()
                .flex_1()
                .h(px(7.))
                .rounded(px(3.))
                .border_1()
                .border_color(c(t.border))
                .bg(c(t.surface)),
        )
        .child(div().w(px(34.)).h(px(8.)).rounded(px(3.)).bg(c(t.btnbg)));

    // (state dot, name width, progress: (fill width, fill color), selected)
    let rows: [(u32, f32, Option<(f32, u32)>, bool); 6] = [
        (t.accent, 0.80, Some((0.62, t.progress)), false),
        (t.accent, 0.66, Some((0.18, t.progress)), t.bold),
        (t.warn, 0.72, Some((0.34, t.warn)), false),
        (t.muted, 0.60, None, false),
        (t.ok, 0.68, None, false),
        (t.err, 0.56, None, false),
    ];
    let list = v_flex().flex_1().gap(px(7.)).children(rows.into_iter().map(
        |(dot, name_w, progress, row_selected)| {
            h_flex()
                .px(px(9.))
                .gap(px(6.))
                .items_start()
                .child(
                    div()
                        .mt(px(1.))
                        .size(px(5.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(c(dot)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .gap(px(3.))
                        .child(bar(name_w, 4., c(t.text).opacity(0.8)))
                        .when_some(progress, |col, (fill_w, fill)| {
                            col.child(
                                div()
                                    .w_full()
                                    .h(px(3.))
                                    .rounded(px(2.))
                                    .overflow_hidden()
                                    .bg(c(t.border))
                                    .child(div().h_full().w(relative(fill_w)).bg(c(fill))),
                            )
                        }),
                )
                .when(row_selected, |row| {
                    row.mx(px(5.))
                        .px(px(4.))
                        .py(px(2.))
                        .my(px(-2.))
                        .rounded(px(3.))
                        .bg(c(t.rowsel))
                })
        },
    ));

    h_flex()
        .h(px(124.))
        .w_full()
        .rounded(px(5.))
        .overflow_hidden()
        .border_1()
        .border_color(c(t.border))
        .bg(c(t.bg))
        .child(sidebar)
        .child(
            v_flex()
                .flex_1()
                .h_full()
                .min_w_0()
                .pb(px(8.))
                .gap(px(7.))
                .child(toolbar)
                .child(list),
        )
}

pub(crate) fn accent_hsl_slider_row(
    label: &'static str,
    value: String,
    slider: impl IntoElement,
    theme: &Theme,
) -> impl IntoElement {
    v_flex()
        .gap_1()
        .w_full()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(label),
                )
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(theme.muted_foreground.opacity(0.85))
                        .child(value),
                ),
        )
        .child(slider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::{hsla_to_hex, PresetChrome};

    fn hex(c: Hsla) -> String {
        hsla_to_hex(c).to_uppercase()
    }

    fn named() -> [ThemePreset; 6] {
        [
            ThemePreset::GraphiteAmber,
            ThemePreset::Harbor,
            ThemePreset::Paper,
            ThemePreset::Linen,
            ThemePreset::Moss,
            ThemePreset::Copper,
        ]
    }

    #[test]
    fn segmented_control_uses_exact_preset_tokens() {
        let theme = Theme::default();
        for preset in named() {
            for dark in [true, false] {
                let t = preset_tokens(preset, dark).unwrap();
                let c = segmented_colors(&theme, Some(PresetChrome::from_tokens(t)));
                assert_eq!(
                    hex(c.selected),
                    format!("#{:06X}", t.navsel),
                    "{preset:?} {dark}"
                );
                assert_eq!(
                    hex(c.accent),
                    format!("#{:06X}", t.accent),
                    "{preset:?} {dark}"
                );
                assert_eq!(c.muted, theme.muted_foreground);
            }
        }
    }

    #[test]
    fn segmented_control_default_and_customize_use_stock_theme() {
        let theme = Theme::default();
        let c = segmented_colors(&theme, None);
        let dark = theme.is_dark();
        let t = preset_tokens(ThemePreset::Default, dark).unwrap();
        assert_eq!(hex(c.muted), format!("#{:06X}", t.muted));
        assert_eq!(c.selected, theme.accent);
        assert_eq!(c.accent, theme.primary);
        assert_eq!(c.text, theme.foreground);
    }
}
