//! The user interface: one window over the service's state.
//!
//! [`workspace::Workspace`] is the root view. It owns the [`AppState`]
//! entity, applies service events to it and lays out the three concerns of
//! the window: the model, the workbook and the documents. Views that keep
//! their own editing state (the models list with its URL field, the review
//! grid, the settings) are entities shown in dialogs; everything else is
//! rendered straight from the state on each frame.
//!
//! [`AppState`]: crate::state::AppState

pub(crate) mod app_menu;
mod documents;
pub(crate) mod fatal;
mod model;
mod prompts;
mod review;
mod settings;
mod workbook;
pub(crate) mod workspace;

use gpui_kit::component::{ActiveTheme as _, Icon, IconName, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use parsek_core::ColumnKind;

use crate::backend::Backend;
use crate::state::StepProgress;

/// A surface grouping one concern of the window.
pub(crate) fn card(cx: &App) -> Div {
    v_flex()
        .h_full()
        .gap_3()
        .p_4()
        .min_w_0()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().group_box)
        .text_color(cx.theme().group_box_foreground)
}

/// A first-run step: its number, its progress, and the instruction shown as
/// the card title while nothing has been chosen for it.
pub(crate) type Step = (u8, StepProgress, &'static str);

/// The heading row of a card: during first run a step marker, and the step's
/// instruction until something is chosen, otherwise the plain title; then
/// trailing content (actions).
pub(crate) fn card_header(
    title: &'static str,
    step: Option<Step>,
    trailing: impl IntoElement,
    cx: &App,
) -> Div {
    let title = match step {
        Some((_, StepProgress::Todo, instruction)) => instruction,
        _ => title,
    };
    h_flex()
        .gap_2()
        .min_h(px(28.))
        .children(
            step.map(|(number, progress, _)| {
                step_marker(number, progress == StepProgress::Done, cx)
            }),
        )
        .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(title))
        .child(trailing)
}

/// A numbered circle that turns into a check mark once its step is done.
fn step_marker(number: u8, done: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let marker = h_flex().size(px(20.)).flex_none().justify_center().rounded_full().text_xs();
    if done {
        marker
            .bg(theme.success)
            .text_color(theme.success_foreground)
            .child(Icon::new(IconName::Check).size(px(12.)))
            .into_any_element()
    } else {
        marker
            .bg(theme.primary)
            .text_color(theme.primary_foreground)
            .font_weight(FontWeight::SEMIBOLD)
            .child(number.to_string())
            .into_any_element()
    }
}

/// Muted secondary text.
pub(crate) fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_sm().text_color(cx.theme().muted_foreground).child(text.into())
}

/// A single line of text that is cut off with an ellipsis in the middle when
/// it does not fit, revealing the full text in a tooltip.
pub(crate) fn elided(
    id: impl Into<gpui_kit::ElementId>,
    text: impl Into<SharedString>,
    tooltip: impl Into<SharedString>,
) -> impl IntoElement {
    let tooltip = tooltip.into();
    div()
        .id(id)
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_middle()
        .child(text.into())
        .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
}

/// Builds a standard tooltip view.
pub(crate) fn tooltip_view(
    text: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> gpui_kit::AnyView {
    gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
}

/// The glyph standing for a column kind.
pub(crate) fn kind_icon(kind: ColumnKind) -> Icon {
    use gpui_kit::assets::IconName as Lucide;
    match kind {
        ColumnKind::Text => Icon::new(Lucide::Type),
        ColumnKind::Number => Icon::new(Lucide::Hash),
        ColumnKind::Date => Icon::new(IconName::Calendar),
        ColumnKind::Boolean => Icon::new(Lucide::ToggleLeft),
        ColumnKind::Any => Icon::new(IconName::Asterisk),
        ColumnKind::Computed => Icon::new(Lucide::Sigma),
    }
}

/// Sends a command to the service.
pub(crate) fn send(command: parsek_core::Command, cx: &App) {
    Backend::dispatch(command, cx);
}
