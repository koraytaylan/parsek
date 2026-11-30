//! The window shown instead of the main window when the service cannot start.

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, FontWeight, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window, WindowBounds, WindowOptions, div, px, size,
};

use super::app_menu::Quit;
use crate::{identity, strings};

struct StartupFailure {
    message: SharedString,
}

/// Opens a small window explaining why Parsek could not start, with a Quit button.
///
/// # Errors
///
/// Returns an error when the platform cannot create a window.
pub(crate) fn open(message: String, cx: &mut App) -> gpui_kit::Result<()> {
    let bounds = Bounds::centered(None, size(px(520.), px(290.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        is_resizable: false,
        app_id: Some(identity::IDENTIFIER.to_owned()),
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        window.set_window_title(strings::STARTUP_FAILED_TITLE);
        cx.new(|_| StartupFailure { message: message.into() })
    })?;
    cx.activate(true);
    Ok(())
}

impl Render for StartupFailure {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(TitleBar::new().child(div().text_sm().child(identity::NAME)))
            .child(
                h_flex()
                    .flex_1()
                    .items_start()
                    .gap_4()
                    .p_6()
                    .child(
                        Icon::new(IconName::TriangleAlert).size(px(32.)).text_color(theme.danger),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(strings::STARTUP_FAILED_TITLE),
                            )
                            .child(div().text_sm().child(self.message.clone()))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(strings::STARTUP_FAILED_HINT),
                            ),
                    ),
            )
            .child(
                h_flex().justify_end().p_4().child(
                    Button::new("quit")
                        .primary()
                        .label(strings::QUIT)
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(Quit), cx)),
                ),
            )
    }
}
