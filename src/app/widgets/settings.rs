use std::rc::Rc;

use gpui::{
    div, prelude::FluentBuilder, px, relative, rgb, AnyElement, App, Context, Corner, Div,
    ElementId, Entity, FocusHandle, Hsla, InteractiveElement, IntoElement, ParentElement,
    RenderOnce, SharedString, StatefulInteractiveElement, Styled, Window,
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
    title: Option<SharedString>,
    children: Vec<AnyElement>,
}

impl SettingsBay {
    pub(crate) fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: Some(title.into()),
            children: Vec::new(),
        }
    }

    /// A bay whose first child is its own header (for example a disclosure row).
    pub(crate) fn untitled() -> Self {
        Self {
            title: None,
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
        let bay_id: SharedString = match &self.title {
            Some(title) => format!("settings-bay-{title}"),
            None => "settings-bay-untitled".to_string(),
        }
        .into();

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
                    .when_some(self.title, |el, title| {
                        el.child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .text_color(theme.foreground)
                                .child(title),
                        )
                    })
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
    // Same hit target as the stock Switch (36×20 / 28×16).
    let (w, h, thumb) = if small {
        (28., 16., 10.)
    } else {
        (36., 20., 14.)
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
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let colors = segmented_colors(&theme, preset_chrome(cx), theme.is_dark());
        let selected_value = self.selected;
        let bar_id = self.bar_id;
        let on_select = self.on_select;
        let options = self.options;

        // One focus handle per segment, kept across renders. Radio-group
        // keyboard model: Tab reaches the selected segment only, arrow keys
        // (and Home/End) move the selection and the focus within the group.
        let handles: Vec<FocusHandle> = options
            .iter()
            .map(|opt| {
                window
                    .use_keyed_state(
                        SharedString::from(format!("{bar_id}-{}-focus", opt.id)),
                        cx,
                        |_, cx| cx.focus_handle(),
                    )
                    .read(cx)
                    .clone()
            })
            .collect();
        let values: Vec<V> = options.iter().map(|opt| opt.value).collect();

        let control = h_flex()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .border_1()
            .border_color(theme.border)
            .bg(colors.container)
            .children(options.into_iter().enumerate().map(|(index, opt)| {
                let on = opt.value == selected_value;
                let value = opt.value;
                let focused = handles[index].is_focused(window);
                let on_select_click = on_select.clone();
                let on_select_key = on_select.clone();
                let key_handles = handles.clone();
                let key_values = values.clone();
                let icon = match (&opt.icon_path, &opt.icon) {
                    (Some(path), _) => Some(Icon::empty().path(path.clone())),
                    (None, Some(name)) => Some(Icon::new(name.clone())),
                    (None, None) => None,
                };
                h_flex()
                    .id(SharedString::from(format!("{bar_id}-{}", opt.id)))
                    .track_focus(&handles[index].clone().tab_index(0).tab_stop(on))
                    .relative()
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
                    .when(focused, |el| {
                        el.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(5.))
                                .border_2()
                                .border_color(colors.accent),
                        )
                    })
                    .when_some(opt.tooltip.clone(), |el, tip| {
                        el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    })
                    // Enter / Space on the focused segment arrive here too
                    // (gpui turns them into a keyboard click).
                    .on_click(move |_, window, cx| on_select_click(value, window, cx))
                    .on_key_down(move |event, window, cx| {
                        if let Some(next) =
                            segment_after_key(index, key_values.len(), event.keystroke.key.as_str())
                        {
                            on_select_key(key_values[next], window, cx);
                            key_handles[next].focus(window);
                            cx.stop_propagation();
                        }
                    })
            }));

        row_shell(self.label, None, control, cx)
    }
}

/// Which segment an arrow/Home/End key moves to (wraps around), or `None`
/// for any other key.
pub(crate) fn segment_after_key(current: usize, len: usize, key: &str) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match key {
        "left" | "up" => Some((current + len - 1) % len),
        "right" | "down" => Some((current + 1) % len),
        "home" => Some(0),
        "end" => Some(len - 1),
        _ => None,
    }
}

/// Colors of the segmented control. A named preset uses its own tokens
/// (container = surface, fill = nav-selection, accent icon). Default and
/// Customize follow Default chrome: its surface, nav-selection (`#262626`
/// dark / `#EAEAEA` light), muted text and accent tokens, so the selected
/// segment stays visible whatever the stock or custom theme paints.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SegmentedColors {
    pub container: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub selected: Hsla,
    pub accent: Hsla,
}

pub(crate) fn segmented_colors(
    theme: &Theme,
    chrome: Option<crate::appearance::PresetChrome>,
    is_dark: bool,
) -> SegmentedColors {
    match chrome {
        Some(c) => SegmentedColors {
            container: theme.secondary,
            text: theme.foreground,
            muted: theme.muted_foreground,
            selected: c.nav_active,
            accent: c.accent,
        },
        None => {
            let d = preset_tokens(ThemePreset::Default, is_dark)
                .expect("Default has tokens in both variants");
            SegmentedColors {
                container: rgb(d.surface).into(),
                text: theme.foreground,
                muted: rgb(d.muted).into(),
                selected: rgb(d.navsel).into(),
                accent: rgb(d.accent).into(),
            }
        }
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
    type ThumbRow = (u32, f32, Option<(f32, u32)>, bool);
    let rows: [ThumbRow; 6] = [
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
    use crate::appearance::{hsla_to_hex, stock_theme, PresetChrome};

    fn hex(c: Hsla) -> String {
        hsla_to_hex(c).to_uppercase()
    }

    fn named() -> [ThemePreset; 8] {
        [
            ThemePreset::GraphiteAmber,
            ThemePreset::Harbor,
            ThemePreset::Paper,
            ThemePreset::Linen,
            ThemePreset::Moss,
            ThemePreset::Copper,
            ThemePreset::Cerise,
            ThemePreset::Indigo,
        ]
    }

    #[test]
    fn segmented_control_uses_exact_preset_tokens() {
        let theme = Theme::default();
        for preset in named() {
            for dark in [true, false] {
                let t = preset_tokens(preset, dark).unwrap();
                let c = segmented_colors(&theme, Some(PresetChrome::from_tokens(t)), dark);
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

    /// Default and Customize (no chrome) paint Default's exact tokens, not
    /// `theme.accent`, which equals `theme.secondary` in the stock theme and
    /// made the selected segment invisible.
    #[test]
    fn segmented_control_default_and_customize_use_default_chrome_tokens() {
        for (dark, container, selected, muted, accent) in [
            (true, "#161616", "#262626", "#A3A3A3", "#E5E5E5"),
            (false, "#FAFAFA", "#EAEAEA", "#525252", "#171717"),
        ] {
            let t = preset_tokens(ThemePreset::Default, dark).unwrap();
            assert_eq!(
                format!("#{:06X}", t.muted),
                muted,
                "table drifted dark={dark}"
            );
            // The painted base is the stock theme, where accent == secondary
            // (the cause of the invisible selected segment).
            let theme = stock_theme(dark);
            assert_eq!(theme.accent, theme.secondary, "dark={dark}");
            let c = segmented_colors(&theme, None, dark);
            assert_eq!(hex(c.container), container, "dark={dark}");
            assert_eq!(hex(c.selected), selected, "dark={dark}");
            assert_eq!(hex(c.muted), muted, "dark={dark}");
            assert_eq!(hex(c.accent), accent, "dark={dark}");
            assert_ne!(c.selected, theme.accent, "dark={dark}");
            assert_ne!(c.selected, theme.secondary, "dark={dark}");
        }
    }

    /// Visibility bar: the selected fill must differ from the container by at
    /// least 1.10:1 (luminance ratio). The approved mockup pairs run from 1.14
    /// (Linen light) to 1.43 (Copper dark); Default light is 1.15. The bar
    /// also requires the selected icon and text to reach 3:1 / 4.5:1.
    #[test]
    fn selected_segment_is_visible_in_all_18_variants() {
        let h = |c: Hsla| u32::from_str_radix(hex(c).trim_start_matches('#'), 16).unwrap();
        let mut rows: Vec<(String, SegmentedColors)> = Vec::new();
        for dark in [true, false] {
            // Stock foreground for the mode (Default's text token is the stock one).
            let mut stock = stock_theme(dark);
            stock.foreground = rgb(preset_tokens(ThemePreset::Default, dark).unwrap().text).into();
            rows.push((
                format!("Default/Customize dark={dark}"),
                segmented_colors(&stock, None, dark),
            ));
            for preset in named() {
                let t = preset_tokens(preset, dark).unwrap();
                // Container as painted: `theme.secondary` after apply_preset = surface.
                let mut themed = stock_theme(dark);
                themed.secondary = rgb(t.surface).into();
                themed.foreground = rgb(t.text).into();
                themed.muted_foreground = rgb(t.muted).into();
                rows.push((
                    format!("{preset:?} dark={dark}"),
                    segmented_colors(&themed, Some(PresetChrome::from_tokens(t)), dark),
                ));
            }
        }
        assert_eq!(rows.len(), 18);
        for (name, c) in rows {
            let ratio = crate::appearance::contrast_ratio(h(c.selected), h(c.container));
            assert!(
                ratio >= 1.10,
                "{name}: selected vs container {ratio:.3} < 1.10"
            );
            assert_ne!(c.selected, c.container, "{name}");
            let text = crate::appearance::contrast_ratio(h(c.text), h(c.selected));
            assert!(text >= 4.5, "{name}: text {text:.2}");
            let icon = crate::appearance::contrast_ratio(h(c.accent), h(c.selected));
            assert!(icon >= 3.0, "{name}: selected icon {icon:.2} < 3");
            let unselected = crate::appearance::contrast_ratio(h(c.muted), h(c.container));
            assert!(
                unselected >= 4.5,
                "{name}: unselected label {unselected:.2}"
            );
        }
    }

    #[test]
    fn arrow_keys_move_within_the_segment_group() {
        // Light(0) Dark(1) System(2)
        assert_eq!(segment_after_key(0, 3, "right"), Some(1));
        assert_eq!(segment_after_key(1, 3, "down"), Some(2));
        assert_eq!(segment_after_key(2, 3, "right"), Some(0), "wraps");
        assert_eq!(segment_after_key(0, 3, "left"), Some(2), "wraps");
        assert_eq!(segment_after_key(2, 3, "up"), Some(1));
        assert_eq!(segment_after_key(1, 3, "home"), Some(0));
        assert_eq!(segment_after_key(1, 3, "end"), Some(2));
        for other in ["enter", "space", "tab", "a", "escape"] {
            assert_eq!(segment_after_key(1, 3, other), None, "{other}");
        }
        assert_eq!(segment_after_key(0, 0, "right"), None);
    }
}
