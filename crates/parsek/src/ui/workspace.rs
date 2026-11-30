//! The root view of the main window.

use std::time::Duration;

use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, Theme, ThemeMode as KitThemeMode, TitleBar,
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, Entity, ExternalPaths, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    Task, TitlebarOptions, UniformListScrollHandle, Window, WindowBounds, WindowOptions, div,
    prelude::FluentBuilder as _, px, size,
};
use parsek_core::{Command, Notice, NoticeLevel, ThemeMode};

use super::app_menu::{About, AddDocuments, OpenSettings};
use super::model::ModelsPanel;
use super::settings::SettingsPanel;
use crate::backend::Events;
use crate::state::AppState;
use crate::{identity, strings};

/// Minimum time between two applications of service events. Bursts (download
/// progress, many jobs advancing at once) are applied together at most this
/// often, which keeps rendering smooth without delaying single events noticeably.
const EVENT_COALESCE: Duration = Duration::from_millis(33);

/// The window's root view.
pub(crate) struct Workspace {
    pub(super) state: Entity<AppState>,
    focus_handle: FocusHandle,
    /// The theme preference last applied to the window.
    applied_theme: Option<ThemeMode>,
    /// Whether the drop overlay was visible in the last frame.
    drop_overlay: bool,
    pub(super) models_panel: Entity<ModelsPanel>,
    settings_panel: Entity<SettingsPanel>,
    pub(super) jobs_scroll: UniformListScrollHandle,
    _event_pump: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Opens the main window.
///
/// # Errors
///
/// Returns an error when the platform cannot create a window.
pub(crate) fn open(events: Events, cx: &mut App) -> gpui_kit::Result<()> {
    let bounds = Bounds::centered(None, size(px(1080.), px(760.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(760.), px(560.))),
        titlebar: Some(TitlebarOptions {
            title: Some(identity::NAME.into()),
            ..TitleBar::title_bar_options()
        }),
        app_id: Some(identity::IDENTIFIER.to_owned()),
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        window.set_window_title(identity::NAME);
        cx.new(|cx| Workspace::new(events, window, cx))
    })?;
    cx.activate(true);
    Ok(())
}

impl Workspace {
    fn new(events: Events, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let state = cx.new(|_| AppState::default());
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let subscriptions = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.observe_window_appearance(window, |this, window, cx| {
                if this.applied_theme == Some(ThemeMode::System) {
                    Theme::sync_system_appearance(Some(window), cx);
                }
            }),
        ];

        let models_panel = cx.new(|cx| ModelsPanel::new(state.clone(), window, cx));
        let settings_panel = cx.new(|cx| SettingsPanel::new(state.clone(), window, cx));

        // The initial snapshots are already queued: apply them before the first
        // frame so the window never flashes an empty state or the wrong theme.
        let initial = events.drain();
        let event_pump = cx.spawn_in(window, async move |this, cx| {
            while let Some(batch) = events.next_batch().await {
                let applied = this.update_in(cx, |this, window, cx| this.apply(batch, window, cx));
                if applied.is_err() {
                    break;
                }
                cx.background_executor().timer(EVENT_COALESCE).await;
            }
        });

        let mut this = Self {
            state,
            focus_handle,
            applied_theme: None,
            drop_overlay: false,
            models_panel,
            settings_panel,
            jobs_scroll: UniformListScrollHandle::new(),
            _event_pump: event_pump,
            _subscriptions: subscriptions,
        };
        this.apply(initial, window, cx);
        this
    }

    /// Applies a batch of service events, then the effects that need the window.
    fn apply(
        &mut self,
        batch: Vec<parsek_core::Event>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if batch.is_empty() {
            return;
        }
        let notices = self.state.update(cx, |state, cx| {
            for event in batch {
                state.apply(event);
            }
            cx.notify();
            state.take_notices()
        });
        let theme = self.state.read(cx).settings.theme;
        if self.applied_theme != Some(theme) {
            self.applied_theme = Some(theme);
            apply_theme(theme, window, cx);
        }
        // Deferred: the first batch is applied while the window is still being
        // built, before the toast layer exists.
        if !notices.is_empty() {
            cx.defer_in(window, move |_, window, cx| {
                for notice in notices {
                    window.push_notification(notification(notice), cx);
                }
            });
        }
    }

    #[expect(clippy::unused_self, reason = "action handlers receive the view")]
    fn on_add_documents(
        &mut self,
        _: &AddDocuments,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        super::prompts::add_documents(window, cx);
    }

    fn on_open_settings(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.open_settings(window, cx);
    }

    #[expect(clippy::unused_self, reason = "action handlers receive the view")]
    fn on_about(&mut self, _: &About, window: &mut Window, cx: &mut Context<'_, Self>) {
        window.open_alert_dialog(cx, |alert, _, _| {
            alert
                .title(identity::NAME)
                .description(format!(
                    "{}\n\n{}\n{}",
                    strings::TAGLINE,
                    strings::about_text(identity::VERSION, identity::LICENSE),
                    identity::REPOSITORY
                ))
                .ok_text(strings::CLOSE)
        });
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let panel = self.settings_panel.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title(strings::SETTINGS_TITLE).w(px(480.)).child(panel.clone())
        });
    }

    pub(super) fn open_models(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let panel = self.models_panel.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title(strings::MODELS_TITLE).w(px(680.)).child(panel.clone())
        });
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.drop_overlay = false;
        let paths = paths.paths().to_vec();
        if !paths.is_empty() {
            super::send(Command::AddPaths(paths), cx);
        }
        cx.notify();
    }

    fn render_title_bar(cx: &mut Context<'_, Self>) -> impl IntoElement {
        TitleBar::new().child(
            h_flex()
                .w_full()
                .pr_2()
                .justify_between()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(identity::NAME))
                .child(
                    Button::new("settings")
                        .ghost()
                        .small()
                        .icon(IconName::Settings)
                        .tooltip(strings::SETTINGS_TOOLTIP)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_settings(window, cx)),
                        ),
                ),
        )
    }

    fn render_drop_overlay(cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        div().absolute().inset_0().p_3().child(
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .rounded(theme.radius_lg)
                .border_2()
                .border_dashed()
                .border_color(theme.drag_border)
                .bg(theme.drop_target)
                .child(
                    gpui_kit::component::Icon::new(gpui_kit::assets::IconName::FileUp)
                        .size(px(40.))
                        .text_color(theme.primary),
                )
                .child(
                    div().text_xl().font_weight(FontWeight::SEMIBOLD).child(strings::DROP_OVERLAY),
                )
                .child(
                    div()
                        .max_w(px(420.))
                        .text_center()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(strings::DROP_OVERLAY_HINT),
                ),
        )
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // External file drags are the only drags in this window.
        self.drop_overlay = cx.has_active_drag();
        let first_run = {
            let state = self.state.read(cx);
            !(state.model_step_done() && state.workbook_step_done())
        };
        let theme = cx.theme();
        v_flex()
            .id("workspace")
            .relative()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .track_focus(&self.focus_handle)
            .key_context("Workspace")
            .on_action(cx.listener(Self::on_add_documents))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_about))
            .on_mouse_move(cx.listener(|this, _, _, cx| {
                if cx.has_active_drag() != this.drop_overlay {
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(Self::on_drop_paths))
            .child(Self::render_title_bar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .pt_2()
                    .gap_4()
                    .child(
                        h_flex()
                            .items_stretch()
                            .gap_4()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(self.render_model_card(first_run, cx)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(self.render_workbook_card(first_run, cx)),
                            ),
                    )
                    .child(self.render_documents(first_run, cx)),
            )
            .when(self.drop_overlay, |this| this.child(Self::render_drop_overlay(cx)))
    }
}

/// Applies the colour-scheme preference to every window.
fn apply_theme(mode: ThemeMode, window: &mut Window, cx: &mut App) {
    match mode {
        ThemeMode::System => Theme::sync_system_appearance(Some(window), cx),
        ThemeMode::Light => Theme::change(KitThemeMode::Light, Some(window), cx),
        ThemeMode::Dark => Theme::change(KitThemeMode::Dark, Some(window), cx),
    }
}

/// A toast for a service notice. Errors stay until dismissed.
fn notification(notice: Notice) -> Notification {
    let kind = match notice.level {
        NoticeLevel::Info => NotificationType::Info,
        NoticeLevel::Success => NotificationType::Success,
        NoticeLevel::Warning => NotificationType::Warning,
        NoticeLevel::Error => NotificationType::Error,
    };
    Notification::new()
        .message(notice.message)
        .with_type(kind)
        .autohide(notice.level != NoticeLevel::Error)
}
