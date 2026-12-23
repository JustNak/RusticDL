use gpui::{
    canvas, div, prelude::FluentBuilder, px, Context, Corner, InteractiveElement, IntoElement,
    MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window,
};
#[cfg(not(target_os = "macos"))]
use gpui::{App, WindowControlArea};
#[cfg(not(target_os = "macos"))]
use gpui_component::tooltip::Tooltip;
#[cfg(target_os = "linux")]
use gpui_component::InteractiveElementExt;
#[cfg(target_os = "macos")]
use gpui_component::TitleBar;
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    ActiveTheme, Icon, IconName, Sizable,
};

use super::filter::FilterKind;
#[cfg(target_os = "linux")]
use super::layout::sidebar_on_right;
use super::popover_menu::{
    logo_menu_palette, logo_menu_row, logo_menu_separator, popover_menu_overlay,
    popover_menu_panel, LogoMenuPalette,
};
use super::DownloadApp;
use crate::appearance::connected_chrome;
use crate::download::{EngineCommand, JobState};
#[cfg(target_os = "linux")]
use crate::hyprland;

/// Height of the main window title bar on every platform.
pub(crate) const MAIN_TITLE_BAR_H: f32 = 48.0;

/// Height of `gpui-component` 0.5.1 `Button` at default `Size::Medium`.
///
/// Icon-only Medium buttons use `size_8()`; labeled Medium buttons use `h_8()`.
/// Both are 32px (`rems(2.0)` in gpui 0.2.2 style helpers). Window controls
/// match that height instead of stretching to [`MAIN_TITLE_BAR_H`].
pub(crate) const WINDOW_CONTROL_BTN_H: f32 = 32.0;

/// Max width of the queue search field. Caps growth on wide/fullscreen windows
/// so the field stays compact instead of stretching thin across the title bar.
pub(crate) const TITLE_BAR_SEARCH_MAX_W: f32 = 440.0;

#[cfg(target_os = "linux")]
fn hyprland_title_bar_drag_region() -> gpui::Stateful<gpui::Div> {
    div()
        .id("title-bar-drag")
        .h_full()
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.start_window_move();
        })
}

#[cfg(target_os = "windows")]
fn title_bar_drag_region() -> gpui::Stateful<gpui::Div> {
    div()
        .id("title-bar-drag")
        .h_full()
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.start_window_move();
        })
}

/// Caption button sized to `Button` `Size::Medium` (32px), not the 48px title bar.
///
/// Click wiring matches `gpui-component` 0.5.1 `TitleBar` `ControlIcon` exactly:
/// `WindowControlArea` is always set so Windows native hit-testing (Snap Layouts
/// on Maximize, `HTCLOSE` → `WM_CLOSE`) keeps working. Linux-only
/// `prevent_default` + `on_click` — Wayland/X11 do not dispatch those areas.
/// Windows must not attach `.on_click` / `.on_mouse_down`: `stop_propagation`
/// would swallow `HTMAXBUTTON` restore (`SW_NORMAL`) and `HTCLOSE` (close-to-tray).
#[cfg(not(target_os = "macos"))]
fn window_control_btn(
    id: &'static str,
    icon: IconName,
    area: WindowControlArea,
    tooltip: &'static str,
    is_close: bool,
    cx: &App,
    #[cfg(target_os = "linux")] on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let hover_bg = if is_close {
        theme.danger
    } else {
        theme.secondary_hover
    };
    let hover_fg = if is_close {
        theme.danger_foreground
    } else {
        theme.secondary_foreground
    };
    let active_bg = if is_close {
        theme.danger_active
    } else {
        theme.secondary_active
    };
    let el = div()
        .id(id)
        .flex()
        .w(px(WINDOW_CONTROL_BTN_H))
        .h(px(WINDOW_CONTROL_BTN_H))
        .flex_shrink_0()
        .justify_center()
        .items_center()
        .rounded(theme.radius)
        .text_color(theme.foreground)
        .window_control_area(area)
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .active(move |s| s.bg(active_bg).text_color(hover_fg));
    #[cfg(target_os = "linux")]
    let el = el
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx);
        });
    el.child(Icon::new(icon).small())
}

#[cfg(not(target_os = "macos"))]
fn window_controls(window: &Window, cx: &App, close_first: bool) -> impl IntoElement {
    let is_max = window.is_maximized();
    let minimize = window_control_btn(
        "minimize",
        IconName::WindowMinimize,
        WindowControlArea::Min,
        "Minimize",
        false,
        cx,
        #[cfg(target_os = "linux")]
        |window, _| {
            crate::resume_window::note_user_title_bar_command();
            window.minimize_window();
        },
    );
    let maximize = window_control_btn(
        if is_max { "restore" } else { "maximize" },
        if is_max {
            IconName::WindowRestore
        } else {
            IconName::WindowMaximize
        },
        WindowControlArea::Max,
        if is_max { "Restore" } else { "Maximize" },
        false,
        cx,
        #[cfg(target_os = "linux")]
        |window, _| {
            crate::resume_window::note_user_title_bar_command();
            window.zoom_window();
        },
    );
    let close = window_control_btn(
        "close",
        IconName::WindowClose,
        WindowControlArea::Close,
        "Close",
        true,
        cx,
        #[cfg(target_os = "linux")]
        |window, _| {
            window.remove_window();
        },
    );
    let cluster = h_flex()
        .id("window-controls")
        .flex_shrink_0()
        .items_center()
        .gap_1();
    if close_first {
        cluster.child(close).child(minimize).child(maximize)
    } else {
        cluster.child(minimize).child(maximize).child(close)
    }
}

#[cfg(target_os = "linux")]
fn linux_left_window_controls(window: &Window, cx: &App) -> impl IntoElement {
    window_controls(window, cx, true)
}

#[cfg(not(target_os = "macos"))]
fn right_window_controls(window: &Window, cx: &App) -> impl IntoElement {
    window_controls(window, cx, false)
}

impl DownloadApp {
    pub(crate) fn render_title_bar(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let show_queue_chrome = self.filter != FilterKind::Settings;
        let chrome = connected_chrome(cx);
        let view = cx.entity();
        let more_menu_open = self.more_menu_open;
        #[cfg(target_os = "linux")]
        let chrome_on_left = sidebar_on_right();

        // Main pane is on the left when the sidebar is on the right (macOS /
        // left-button Linux). TitleBar already insets 80px for traffic lights
        // on macOS; Windows / right-button Linux only need a 12px gutter.
        const TITLE_BAR_LEFT_PAD: f32 = 12.0;

        let content = h_flex()
            .id("title-bar-content")
            .w_full()
            .h_full()
            .items_center()
            .gap_2()
            .pr_1()
            .when(show_queue_chrome, |el| {
                el.child(
                    div()
                        .w(px(TITLE_BAR_SEARCH_MAX_W))
                        .max_w(px(TITLE_BAR_SEARCH_MAX_W))
                        .min_w_0()
                        .child(
                            Input::new(&self.search_input)
                                .w_full()
                                .bg(chrome.search_fill)
                                .border_color(chrome.search_border)
                                .prefix(
                                    Icon::new(IconName::Search)
                                        .with_size(px(14.))
                                        .text_color(theme.muted_foreground),
                                ),
                        ),
                )
            });

        #[cfg(target_os = "linux")]
        let on_hyprland = hyprland::is_hyprland();

        #[cfg(target_os = "linux")]
        let content = content
            .when(on_hyprland || chrome_on_left, |el| {
                el.child(if show_queue_chrome {
                    hyprland_title_bar_drag_region().flex_1().min_w(px(12.))
                } else {
                    hyprland_title_bar_drag_region().flex_1()
                })
            })
            .when(!on_hyprland && !chrome_on_left, |el| {
                el.child(if show_queue_chrome {
                    hyprland_title_bar_drag_region().flex_1().min_w(px(12.))
                } else {
                    hyprland_title_bar_drag_region().flex_1()
                })
            });

        #[cfg(target_os = "windows")]
        let content = content.child(if show_queue_chrome {
            title_bar_drag_region().flex_1().min_w(px(12.))
        } else {
            title_bar_drag_region().flex_1()
        });

        #[cfg(target_os = "macos")]
        let content = content.child(if show_queue_chrome {
            div().flex_1().min_w(px(12.))
        } else {
            div().flex_1()
        });

        let content = content.when(show_queue_chrome, |el| {
            el.child(
                div()
                    .relative()
                    .child(
                        canvas(
                            {
                                let view = view.clone();
                                move |bounds, _, cx| {
                                    view.update(cx, |app, _| {
                                        app.more_menu_trigger_bounds = Some(bounds);
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        Button::new("queue-overflow")
                            .ghost()
                            .icon(IconName::EllipsisVertical)
                            .when(!self.more_menu_open, |el| el.tooltip("More actions"))
                            .on_mouse_down(MouseButton::Left, {
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.more_menu_open = !more_menu_open;
                                    if this.more_menu_open {
                                        this.logo_menu_open = false;
                                    }
                                    cx.notify();
                                })
                            }),
                    )
                    .when(self.more_menu_open, |el| {
                        el.child(self.render_more_menu_overlay(cx))
                    }),
            )
            .child(
                Button::new("add-download")
                    .primary()
                    .icon(IconName::Plus)
                    .label("Add download")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_add_dialog(window, cx);
                    })),
            )
        });

        #[cfg(target_os = "linux")]
        if on_hyprland {
            return h_flex()
                .id("title-bar")
                .w_full()
                .h(px(MAIN_TITLE_BAR_H))
                .flex_shrink_0()
                .items_center()
                .pl(px(TITLE_BAR_LEFT_PAD))
                .when(chrome_on_left, |el| el.pr(px(TITLE_BAR_LEFT_PAD)))
                .border_b_0()
                .bg(chrome.shell)
                .child(content)
                .into_any_element();
        }

        #[cfg(target_os = "linux")]
        if chrome_on_left {
            return h_flex()
                .id("title-bar")
                .w_full()
                .h(px(MAIN_TITLE_BAR_H))
                .flex_shrink_0()
                .items_center()
                .pl(px(TITLE_BAR_LEFT_PAD))
                .pr(px(TITLE_BAR_LEFT_PAD))
                .border_b_0()
                .bg(chrome.shell)
                .on_double_click(|_, window, _| window.zoom_window())
                .child(linux_left_window_controls(window, cx))
                .child(content)
                .into_any_element();
        }

        #[cfg(not(target_os = "macos"))]
        {
            let bar = h_flex()
                .id("title-bar")
                .w_full()
                .h(px(MAIN_TITLE_BAR_H))
                .flex_shrink_0()
                .items_center()
                .pl(px(TITLE_BAR_LEFT_PAD))
                .pr(px(TITLE_BAR_LEFT_PAD))
                .border_b_0()
                .bg(chrome.shell);
            #[cfg(target_os = "linux")]
            let bar = bar.on_double_click(|_, window, _| window.zoom_window());
            bar.child(content)
                .child(right_window_controls(window, cx))
                .into_any_element()
        }

        #[cfg(target_os = "macos")]
        {
            let bar = TitleBar::new().h(px(MAIN_TITLE_BAR_H));
            let bar = bar
                .pr(px(TITLE_BAR_LEFT_PAD))
                .when(window.is_fullscreen(), |el| el.pl(px(TITLE_BAR_LEFT_PAD)));
            let bar = bar.border_b_0().bg(chrome.shell);
            bar.child(content).into_any_element()
        }
    }

    fn render_more_menu_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        popover_menu_overlay(
            self.more_menu_trigger_bounds,
            Corner::BottomRight,
            self.render_more_menu_popover(cx),
        )
    }

    fn render_more_menu_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let is_dark = theme.is_dark();
        let palette = logo_menu_palette(&theme, self.settings.active_preset());
        let LogoMenuPalette {
            hover, separator, ..
        } = palette;
        let muted = theme.muted_foreground;
        let foreground = theme.foreground;
        let can_pause = self.jobs.iter().any(|j| {
            matches!(
                j.state,
                JobState::Queued | JobState::Starting | JobState::Downloading
            )
        });
        let can_resume = self.jobs.iter().any(|j| j.state == JobState::Paused);
        let can_retry = self
            .jobs
            .iter()
            .any(|j| matches!(j.state, JobState::Failed | JobState::Canceled));
        let can_clear = self.jobs.iter().any(|j| j.state.is_terminal());

        popover_menu_panel("queue-overflow-popover", px(196.), palette, is_dark)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.more_menu_open = false;
                cx.notify();
            }))
            .child(logo_menu_row(
                "more-menu-pause-all",
                Icon::new(IconName::Minus),
                muted,
                "Pause all".into(),
                foreground,
                false,
                hover,
                !can_pause,
                cx.listener(|this, _, _, cx| {
                    this.more_menu_open = false;
                    this.engine.send(EngineCommand::PauseAll);
                    cx.notify();
                }),
            ))
            .child(logo_menu_row(
                "more-menu-resume-all",
                Icon::new(IconName::Redo2),
                muted,
                "Resume all".into(),
                foreground,
                false,
                hover,
                !can_resume,
                cx.listener(|this, _, _, cx| {
                    this.more_menu_open = false;
                    this.engine.send(EngineCommand::ResumeAll);
                    cx.notify();
                }),
            ))
            .child(logo_menu_separator(separator))
            .child(logo_menu_row(
                "more-menu-retry-all",
                Icon::new(IconName::Redo),
                muted,
                "Retry all".into(),
                foreground,
                false,
                hover,
                !can_retry,
                cx.listener(|this, _, _, cx| {
                    this.more_menu_open = false;
                    this.engine.send(EngineCommand::RetryAll);
                    cx.notify();
                }),
            ))
            .child(logo_menu_separator(separator))
            .child(logo_menu_row(
                "more-menu-clear-all",
                Icon::new(IconName::Delete),
                muted,
                "Clear all".into(),
                foreground,
                false,
                hover,
                !can_clear,
                cx.listener(|this, _, window, cx| {
                    this.more_menu_open = false;
                    this.confirm_clear_all(window, cx);
                }),
            ))
    }
}

#[cfg(test)]
mod hyprland_title_bar_tests {
    const SOURCE: &str = include_str!("title_bar.rs");
    const PARENT_ID: &str = r#".id("title-bar")"#;
    const DRAG_ID: &str = r#".id("title-bar-drag")"#;
    const DRAG_TOKEN: &str = "WindowControlArea::Drag";
    const MOVE_TOKEN: &str = "start_window_move";

    fn normalized_source(raw: &str) -> String {
        raw.replace("\r\n", "\n")
    }

    fn hyprland_branch_source(source: &str) -> &str {
        let start = source
            .find("if on_hyprland")
            .expect("Hyprland title-bar branch");
        let end = start
            + source[start..]
                .find(".into_any_element();")
                .expect("Hyprland title-bar return");
        &source[start..end]
    }

    fn hyprland_drag_helper_scope(source: &str) -> &str {
        let helper_start = source
            .find("fn hyprland_title_bar_drag_region")
            .expect("hyprland title-bar drag helper");
        let helper_scope = &source[helper_start..];
        let helper_end = helper_scope
            .find("\n}\n")
            .expect("hyprland title-bar drag helper end");
        &helper_scope[..helper_end]
    }

    #[test]
    fn hyprland_parent_title_bar_has_no_drag_or_move() {
        let source = normalized_source(SOURCE);
        let branch = hyprland_branch_source(&source);
        let parent_start = branch
            .find(PARENT_ID)
            .expect("parent title-bar id in Hyprland branch");
        let parent_scope = &branch[parent_start..];
        let child_offset = parent_scope
            .find(".child(")
            .expect("title-bar child in Hyprland branch");
        let parent_scope = &parent_scope[..child_offset];

        assert!(
            !parent_scope.contains(DRAG_TOKEN),
            "parent title-bar must not use {DRAG_TOKEN}"
        );
        assert!(
            !parent_scope.contains(MOVE_TOKEN),
            "parent title-bar must not call {MOVE_TOKEN}"
        );
    }

    #[test]
    fn hyprland_title_bar_drag_owns_drag_and_move() {
        let source = normalized_source(SOURCE);
        let helper_scope = hyprland_drag_helper_scope(&source);

        assert!(
            helper_scope.contains(DRAG_ID),
            "title-bar-drag id must live on the drag helper"
        );
        assert!(
            helper_scope.contains(DRAG_TOKEN),
            "title-bar-drag must use {DRAG_TOKEN}"
        );
        assert!(
            helper_scope.contains(MOVE_TOKEN),
            "title-bar-drag must call {MOVE_TOKEN}"
        );

        assert!(
            source.contains("hyprland_title_bar_drag_region()"),
            "title bar must mount title-bar-drag via hyprland_title_bar_drag_region"
        );
    }

    #[test]
    fn hyprland_drag_helper_end_scan_handles_crlf_line_endings() {
        const CRLF_HELPER_END: &str = "\r\n}\r\n";
        const CRLF_FIXTURE: &str = concat!(
            "#[cfg(target_os = \"linux\")]\r\n",
            "fn hyprland_title_bar_drag_region() {\r\n",
            "    div()\r\n",
            "        .id(\"title-bar-drag\")\r\n",
            "        .window_control_area(WindowControlArea::Drag)\r\n",
            "        .on_mouse_down(MouseButton::Left, |_, window, _| {\r\n",
            "            window.start_window_move();\r\n",
            "        })\r\n",
            "}\r\n",
        );

        assert!(
            CRLF_FIXTURE.contains(CRLF_HELPER_END),
            "fixture must contain exact CRLF helper end token"
        );

        let source = normalized_source(CRLF_FIXTURE);
        let helper_scope = hyprland_drag_helper_scope(&source);
        assert!(helper_scope.contains(DRAG_ID));
        assert!(helper_scope.contains(DRAG_TOKEN));
        assert!(helper_scope.contains(MOVE_TOKEN));
    }

    #[test]
    fn hyprland_title_bar_drag_region_calls_are_linux_cfg_gated() {
        const CALL: &str = "hyprland_title_bar_drag_region()";
        const LINUX_CFG: &str = r#"#[cfg(target_os = "linux")]"#;

        let source = normalized_source(SOURCE);
        let mut search_from = 0;
        let mut call_sites = 0;
        while let Some(rel) = source[search_from..].find(CALL) {
            let at = search_from + rel;
            let is_definition = at >= 3 && source.get(at - 3..at) == Some("fn ");
            if !is_definition {
                call_sites += 1;
                let prefix = &source[..at];
                let cfg_at = prefix
                    .rfind(LINUX_CFG)
                    .expect("linux cfg must gate hyprland_title_bar_drag_region call");
                let cfg_gap = &source[cfg_at..at];
                assert!(
                    !cfg_gap.contains(r#"#[cfg(not(target_os = "linux"))]"#),
                    "hyprland_title_bar_drag_region call must not be under not(linux) cfg"
                );
            }
            search_from = at + CALL.len();
        }

        assert!(
            call_sites >= 1,
            "expected at least one linux-gated hyprland_title_bar_drag_region call"
        );
    }

    #[test]
    fn left_controls_linux_title_bar_mounts_drag_region() {
        let source = normalized_source(SOURCE);
        assert!(
            source.contains("on_hyprland || chrome_on_left")
                || source.contains("chrome_on_left || on_hyprland"),
            "left-controls linux title bar must mount the drag region used by Hyprland"
        );
    }

    #[test]
    fn title_bar_caption_buttons_mark_user_intent() {
        let source = normalized_source(SOURCE);
        let minimize_at = source
            .find("IconName::WindowMinimize")
            .expect("title-bar minimize button");
        let minimize_call = minimize_at
            + source[minimize_at..]
                .find("minimize_window()")
                .expect("title-bar minimize does not mark user intent");
        assert!(
            source[minimize_at..minimize_call].contains("note_user_title_bar_command()"),
            "title-bar minimize does not mark user intent"
        );
        let maximize_at = source
            .find("IconName::WindowMaximize")
            .expect("title-bar maximize button");
        let zoom_call = maximize_at
            + source[maximize_at..]
                .find("zoom_window()")
                .expect("title-bar maximize does not mark user intent");
        assert!(
            source[maximize_at..zoom_call].contains("note_user_title_bar_command()"),
            "title-bar maximize does not mark user intent"
        );
    }
}

#[cfg(test)]
mod search_max_width_tests {
    const SOURCE: &str = include_str!("title_bar.rs");

    fn production_source(raw: &str) -> String {
        raw.replace("\r\n", "\n")
            .split("#[cfg(test)]")
            .next()
            .expect("source before #[cfg(test)]")
            .to_string()
    }

    fn search_container(source: &str) -> &str {
        let start = source
            .find("when(show_queue_chrome, |el| {")
            .expect("queue-chrome search branch");
        let region = &source[start..];
        let input = region
            .find("Input::new(&self.search_input)")
            .expect("search Input in title bar");
        &region[..input]
    }

    /// Built at runtime so this module never contains the exact helper-call
    /// token (that would trip the linux-cfg gate scan in
    /// `hyprland_title_bar_tests`).
    fn linux_flex_drag_spacer() -> String {
        format!(
            "{}().flex_1().min_w(px(12.))",
            "hyprland_title_bar_drag_region"
        )
    }

    /// Split so this module never contains the exact helper-call token.
    fn linux_drag_call() -> String {
        format!("{}()", "hyprland_title_bar_drag_region")
    }

    fn linux_hyprland_or_left_drag_arm() -> String {
        let call = linux_drag_call();
        format!(
            ".when(on_hyprland || chrome_on_left, |el| {{\n                el.child(if show_queue_chrome {{\n                    {call}.flex_1().min_w(px(12.))\n                }} else {{\n                    {call}.flex_1()\n                }})\n            }})"
        )
    }

    fn linux_default_drag_arm() -> String {
        let call = linux_drag_call();
        format!(
            ".when(!on_hyprland && !chrome_on_left, |el| {{\n                el.child(if show_queue_chrome {{\n                    {call}.flex_1().min_w(px(12.))\n                }} else {{\n                    {call}.flex_1()\n                }})\n            }})"
        )
    }

    fn linux_default_drag_arm_div_mutant() -> &'static str {
        concat!(
            ".when(!on_hyprland && !chrome_on_left, |el| {\n",
            "                el.child(if show_queue_chrome {\n",
            "                    div().flex_1().min_w(px(12.))\n",
            "                } else {\n",
            "                    div().flex_1()\n",
            "                })\n",
            "            })"
        )
    }

    fn assert_linux_drag_spacer_pins(source: &str) {
        let hyprland_or_left = linux_hyprland_or_left_drag_arm();
        let default_arm = linux_default_drag_arm();
        assert!(
            source.contains(&hyprland_or_left),
            "Linux on_hyprland || chrome_on_left spacer after search must be the drag region"
        );
        assert!(
            source.contains(&default_arm),
            "Linux !on_hyprland && !chrome_on_left spacer after search must be the drag region, not div().flex_1()"
        );
    }

    fn assert_linux_default_drag_arm_div_mutant_fails(source: &str) {
        let default_arm = linux_default_drag_arm();
        let mutant = source.replace(&default_arm, linux_default_drag_arm_div_mutant());
        assert_ne!(
            mutant, source,
            "div() mutant must rewrite the default Linux drag arm"
        );
        assert!(
            mutant.contains(&linux_hyprland_or_left_drag_arm()),
            "hyprland/left arm must still match so a one-arm pin would pass this mutant"
        );
        let panicked = std::panic::catch_unwind(|| {
            assert_linux_drag_spacer_pins(&mutant);
        });
        assert!(
            panicked.is_err(),
            "reverting !on_hyprland && !chrome_on_left to div().flex_1().min_w(px(12.)) must fail the pin"
        );
    }

    fn windows_queue_chrome_drag_spacer() -> &'static str {
        concat!(
            "#[cfg(target_os = \"windows\")]\n",
            "        let content = content.child(if show_queue_chrome {\n",
            "            title_bar_drag_region().flex_1().min_w(px(12.))"
        )
    }

    fn macos_title_bar_spacer() -> &'static str {
        concat!(
            "#[cfg(target_os = \"macos\")]\n",
            "        let content = content.child(if show_queue_chrome {\n",
            "            div().flex_1().min_w(px(12.))"
        )
    }

    #[test]
    fn title_bar_search_max_w_is_in_comfortable_range() {
        assert!(
            (420.0..=460.0).contains(&super::TITLE_BAR_SEARCH_MAX_W),
            "TITLE_BAR_SEARCH_MAX_W must stay in 420.0..=460.0, got {}",
            super::TITLE_BAR_SEARCH_MAX_W
        );
    }

    #[test]
    fn title_bar_search_container_caps_width_and_can_shrink() {
        let source = production_source(SOURCE);
        let container = search_container(&source);
        assert!(
            container.contains(".max_w(px(TITLE_BAR_SEARCH_MAX_W))"),
            "search container must apply max_w(px(TITLE_BAR_SEARCH_MAX_W))"
        );
        assert!(
            container.contains(".min_w_0()"),
            "search container must apply min_w_0() so it shrinks on narrow windows"
        );
        assert!(
            !container.contains(".flex_1()"),
            "search container must not use uncapped flex_1() (Taffy 50/50 split)"
        );
        assert!(
            source.contains("pub(crate) const TITLE_BAR_SEARCH_MAX_W: f32 = 440.0;"),
            "TITLE_BAR_SEARCH_MAX_W must be defined as 440.0"
        );
    }

    #[test]
    fn title_bar_search_spacer_flexes_on_linux_and_non_linux() {
        let source = production_source(SOURCE);
        let linux_spacer = linux_flex_drag_spacer();
        let windows_spacer = windows_queue_chrome_drag_spacer();
        let macos_spacer = macos_title_bar_spacer();
        assert_linux_drag_spacer_pins(&source);
        assert_linux_default_drag_arm_div_mutant_fails(&source);
        assert!(
            source.contains(windows_spacer),
            "Windows title-bar spacer after search must be title_bar_drag_region().flex_1().min_w(px(12.))"
        );
        assert!(
            source.contains(macos_spacer),
            "macOS TitleBar spacer after search must be div().flex_1().min_w(px(12.))"
        );
        let linux_drag = source.find(&linux_spacer);
        let windows_drag = source.find(windows_spacer);
        let macos_titlebar = source.find(macos_spacer);
        assert!(
            linux_drag.is_some()
                && windows_drag.is_some()
                && macos_titlebar.is_some()
                && linux_drag < windows_drag
                && windows_drag < macos_titlebar,
            "Linux drag spacer, then Windows drag spacer, then macOS TitleBar spacer"
        );
    }

    #[test]
    fn title_bar_search_max_width_pins_pass_on_crlf_source() {
        let crlf = production_source(SOURCE).replace('\n', "\r\n");
        let source = production_source(&crlf);
        let container = search_container(&source);
        assert!(container.contains(".max_w(px(TITLE_BAR_SEARCH_MAX_W))"));
        assert!(container.contains(".min_w_0()"));
        assert!(!container.contains(".flex_1()"));
        assert_linux_drag_spacer_pins(&source);
        assert_linux_default_drag_arm_div_mutant_fails(&source);
        assert!(source.contains(&linux_flex_drag_spacer()));
        assert!(source.contains(windows_queue_chrome_drag_spacer()));
        assert!(source.contains(macos_title_bar_spacer()));
    }
}

#[cfg(test)]
mod window_control_size_tests {
    const SOURCE: &str = include_str!("title_bar.rs");

    fn production_source(raw: &str) -> String {
        raw.replace("\r\n", "\n")
            .split("#[cfg(test)]")
            .next()
            .expect("source before #[cfg(test)]")
            .to_string()
    }

    fn window_control_btn_scope(source: &str) -> &str {
        let start = source
            .find("fn window_control_btn")
            .expect("window_control_btn helper");
        let scope = &source[start..];
        let end = scope.find("\n}\n").expect("window_control_btn helper end");
        &scope[..end]
    }

    const HOVER_BG: &str = concat!(
        "let hover_bg = if is_close {\n",
        "        theme.danger\n",
        "    } else {\n",
        "        theme.secondary_hover\n",
        "    };"
    );
    const HOVER_FG: &str = concat!(
        "let hover_fg = if is_close {\n",
        "        theme.danger_foreground\n",
        "    } else {\n",
        "        theme.secondary_foreground\n",
        "    };"
    );
    const HOVER_STYLE: &str = ".hover(move |s| s.bg(hover_bg).text_color(hover_fg))";
    const HOVER_BG_SWAPPED: &str = concat!(
        "let hover_bg = if is_close {\n",
        "        theme.danger_foreground\n",
        "    } else {\n",
        "        theme.secondary_hover\n",
        "    };"
    );
    const HOVER_FG_SWAPPED: &str = concat!(
        "let hover_fg = if is_close {\n",
        "        theme.danger\n",
        "    } else {\n",
        "        theme.secondary_foreground\n",
        "    };"
    );

    fn assert_close_hover_pins(btn: &str) {
        assert!(
            btn.contains(HOVER_BG),
            "close hover_bg must bind theme.danger (not danger_foreground)"
        );
        assert!(
            btn.contains(HOVER_FG),
            "close hover_fg must bind theme.danger_foreground"
        );
        assert!(
            btn.contains(HOVER_STYLE),
            "hover style must apply hover_bg then hover_fg"
        );
    }

    fn assert_close_hover_pin_rejects_swapped_danger(btn: &str) {
        let swapped = btn
            .replace(HOVER_BG, HOVER_BG_SWAPPED)
            .replace(HOVER_FG, HOVER_FG_SWAPPED);
        assert_ne!(
            swapped, btn,
            "swap mutant must rewrite hover_bg and hover_fg"
        );
        assert!(
            swapped.contains("if is_close {\n        theme.danger\n    }"),
            "weak theme.danger pin would still match swapped hover_fg"
        );
        let panicked = std::panic::catch_unwind(|| {
            assert_close_hover_pins(&swapped);
        });
        assert!(
            panicked.is_err(),
            "swapping theme.danger and theme.danger_foreground between hover_bg and hover_fg must fail the pin"
        );
    }

    #[test]
    fn window_control_btn_h_matches_medium_toolbar_button_and_is_shorter_than_title_bar() {
        assert_eq!(
            super::WINDOW_CONTROL_BTN_H,
            32.0,
            "WINDOW_CONTROL_BTN_H must match gpui-component 0.5.1 Size::Medium (h_8/size_8 = 32px)"
        );
        assert_eq!(super::MAIN_TITLE_BAR_H, 48.0);
        #[allow(clippy::assertions_on_constants)]
        {
            assert!(
                super::WINDOW_CONTROL_BTN_H < super::MAIN_TITLE_BAR_H,
                "window controls must not stretch to the full title-bar height"
            );
        }
        let source = production_source(SOURCE);
        assert!(
            source.contains("pub(crate) const WINDOW_CONTROL_BTN_H: f32 = 32.0;"),
            "WINDOW_CONTROL_BTN_H must be defined as 32.0"
        );
    }

    #[test]
    fn window_control_buttons_use_medium_height_radius_and_window_control_areas() {
        let source = production_source(SOURCE);
        let btn = window_control_btn_scope(&source);
        assert!(
            btn.contains(".h(px(WINDOW_CONTROL_BTN_H))"),
            "window control buttons must use px(WINDOW_CONTROL_BTN_H)"
        );
        assert!(
            btn.contains(".w(px(WINDOW_CONTROL_BTN_H))"),
            "window control buttons must use a square Size::Medium hitbox"
        );
        assert!(
            !btn.contains(".h_full()"),
            "window control buttons must not stretch with h_full()"
        );
        assert!(
            btn.contains(".rounded(theme.radius)"),
            "window control hover must use theme.radius like toolbar buttons"
        );
        assert_close_hover_pins(btn);
        assert_close_hover_pin_rejects_swapped_danger(btn);
        const LINUX_CLICK: &str = concat!(
            "#[cfg(target_os = \"linux\")]\n",
            "    let el = el\n",
            "        .on_mouse_down(MouseButton::Left, |_, window, cx| {\n",
            "            window.prevent_default();\n",
            "            cx.stop_propagation();\n",
            "        })\n",
            "        .on_click(move |_, window, cx| {\n",
            "            cx.stop_propagation();\n",
            "            on_click(window, cx);\n",
            "        });"
        );
        assert!(
            btn.contains(LINUX_CLICK),
            "window_control_btn must gate on_mouse_down and on_click behind #[cfg(target_os = \"linux\")] so Windows native WindowControlArea::Min/Max/Close is never shadowed by stop_propagation"
        );
        assert_eq!(
            btn.matches(".on_click").count(),
            1,
            "window_control_btn must have exactly one .on_click, inside the linux cfg"
        );
        assert_eq!(
            btn.matches(".on_mouse_down").count(),
            1,
            "window_control_btn must have exactly one .on_mouse_down, inside the linux cfg"
        );
        assert!(
            !btn.contains("cfg!(target_os = \"linux\")"),
            "window_control_btn must use #[cfg(target_os = \"linux\")] so Windows never compiles stop_propagation click handlers"
        );
        assert!(
            source.contains("WindowControlArea::Min"),
            "minimize must keep WindowControlArea::Min"
        );
        assert!(
            source.contains("WindowControlArea::Max"),
            "maximize/restore must keep WindowControlArea::Max"
        );
        assert!(
            source.contains("WindowControlArea::Close"),
            "close must keep WindowControlArea::Close"
        );
        assert!(
            source.contains(r#""Minimize""#),
            "minimize tooltip must be Minimize"
        );
        assert!(
            source.contains(r#""Maximize""#),
            "maximize tooltip must be Maximize"
        );
        assert!(
            source.contains(r#""Restore""#),
            "restore tooltip must be Restore"
        );
        assert!(source.contains(r#""Close""#), "close tooltip must be Close");
        assert!(
            source.contains("note_user_title_bar_command()"),
            "caption clicks must keep note_user_title_bar_command()"
        );
        assert!(
            source.contains(".gap_1()"),
            "window control cluster must use gap_1"
        );
        assert!(
            source.contains("TitleBar::new()"),
            "macOS must keep TitleBar::new() for native traffic lights"
        );
        assert!(
            source.contains(
                "#[cfg(target_os = \"linux\")]\n            let bar = bar.on_double_click(|_, window, _| window.zoom_window());"
            ),
            "title-bar double-click zoom must be linux-only; Windows WindowControlArea::Drag handles native HTCAPTION restore"
        );
    }

    #[test]
    fn window_control_size_pins_pass_on_crlf_source() {
        let crlf = production_source(SOURCE).replace('\n', "\r\n");
        let source = production_source(&crlf);
        let btn = window_control_btn_scope(&source);
        assert!(btn.contains(".h(px(WINDOW_CONTROL_BTN_H))"));
        assert!(btn.contains(".w(px(WINDOW_CONTROL_BTN_H))"));
        assert!(!btn.contains(".h_full()"));
        assert!(btn.contains(".rounded(theme.radius)"));
        assert_close_hover_pins(btn);
        assert_close_hover_pin_rejects_swapped_danger(btn);
        const LINUX_CLICK: &str = concat!(
            "#[cfg(target_os = \"linux\")]\n",
            "    let el = el\n",
            "        .on_mouse_down(MouseButton::Left, |_, window, cx| {\n",
            "            window.prevent_default();\n",
            "            cx.stop_propagation();\n",
            "        })\n",
            "        .on_click(move |_, window, cx| {\n",
            "            cx.stop_propagation();\n",
            "            on_click(window, cx);\n",
            "        });"
        );
        assert!(btn.contains(LINUX_CLICK));
        assert_eq!(btn.matches(".on_click").count(), 1);
        assert_eq!(btn.matches(".on_mouse_down").count(), 1);
        assert!(!btn.contains("cfg!(target_os = \"linux\")"));
        assert!(source.contains("WindowControlArea::Min"));
        assert!(source.contains("WindowControlArea::Max"));
        assert!(source.contains("WindowControlArea::Close"));
        assert!(source.contains("note_user_title_bar_command()"));
        assert!(source.contains(r#""Minimize""#));
        assert!(source.contains(r#""Maximize""#));
        assert!(source.contains(r#""Restore""#));
        assert!(source.contains(r#""Close""#));
    }
}
