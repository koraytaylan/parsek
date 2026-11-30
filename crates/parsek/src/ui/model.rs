//! The model card and the models dialog.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants},
    h_flex,
    link::Link,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use parsek_core::{Command, InstallState, MemoryFit, ModelView, RuntimeState};

use super::workspace::Workspace;
use super::{card, card_header, muted, send, tooltip_view};
use crate::format;
use crate::state::{AppState, ModelStatus};
use crate::strings;

impl Workspace {
    /// The model card: the selected model and its state, with the next action.
    pub(super) fn render_model_card(
        &self,
        first_run: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let state = self.state.read(cx);
        let status = state.model_status();
        let step = first_run.then(|| (1, state.model_step(), strings::STEP_MODEL));
        let choose_label = if state.selected_model().is_some() {
            strings::CHANGE_MODEL
        } else {
            strings::CHOOSE_MODEL
        };
        let choose = Button::new("choose-model")
            .small()
            .when(state.selected_model().is_none(), ButtonVariants::primary)
            .when(state.selected_model().is_some(), Button::outline)
            .label(choose_label)
            .on_click(cx.listener(|this, _, window, cx| this.open_models(window, cx)));

        let body = match state.selected_model() {
            None => v_flex()
                .gap_1()
                .child(div().font_weight(FontWeight::MEDIUM).child(strings::NO_MODEL))
                .child(muted(strings::NO_MODEL_HINT, cx)),
            Some(model) => v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .child(model.name.clone()),
                        )
                        .child(status_tag(&status)),
                )
                .child(muted(
                    strings::model_facts(&model.parameters, &model.quantization, model.size_bytes),
                    cx,
                ))
                .child(install_detail(model, "card", cx))
                .children(runtime_failure(model, &state.runtime, cx))
                .children(card_action(model, &status)),
        };
        card(cx)
            .child(card_header(strings::MODEL_TITLE, step, choose, cx))
            .child(body)
            .into_any_element()
    }
}

/// The chip summarising the selected model's state.
fn status_tag(status: &ModelStatus) -> impl IntoElement {
    let tag = match status {
        ModelStatus::NoneChosen | ModelStatus::NotInstalled => {
            Tag::secondary().child(strings::STATUS_NOT_INSTALLED)
        }
        ModelStatus::Downloading(percent) => {
            Tag::info().child(strings::status_downloading(*percent))
        }
        ModelStatus::Verifying => Tag::info().child(strings::STATUS_VERIFYING),
        ModelStatus::Loading => Tag::info().child(strings::STATUS_LOADING),
        ModelStatus::Ready => Tag::success().child(strings::STATUS_READY),
        ModelStatus::Failed(_) => Tag::danger().child(strings::STATUS_FAILED),
    };
    tag.small().flex_none()
}

/// The fix offered on the card when the selected model is not usable yet.
fn card_action(model: &ModelView, status: &ModelStatus) -> Option<AnyElement> {
    let id = model.id.clone();
    let label = match (&model.install, status) {
        (InstallState::NotInstalled { partial_bytes: 0 }, _) => strings::DOWNLOAD,
        (InstallState::NotInstalled { .. }, _) => strings::RESUME,
        (InstallState::Failed(_), _) => strings::RETRY_DOWNLOAD,
        _ => return None,
    };
    Some(
        h_flex()
            .pt_1()
            .child(
                Button::new("card-download")
                    .small()
                    .primary()
                    .icon(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Download))
                    .label(label)
                    .on_click(move |_, _, cx| send(Command::DownloadModel(id.clone()), cx)),
            )
            .into_any_element(),
    )
}

/// Why an installed model could not be loaded, if it could not.
fn runtime_failure(model: &ModelView, runtime: &RuntimeState, cx: &App) -> Option<AnyElement> {
    match runtime {
        RuntimeState::Failed(message) if model.install == InstallState::Installed => Some(
            div().text_xs().text_color(cx.theme().danger).child(message.clone()).into_any_element(),
        ),
        _ => None,
    }
}

/// Progress, verification or failure details of a model's installation.
fn install_detail(model: &ModelView, id_prefix: &'static str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    match &model.install {
        InstallState::Downloading { received_bytes, total_bytes, bytes_per_second } => {
            let percent = format::percent(*received_bytes, *total_bytes);
            v_flex()
                .gap_1()
                .pt_1()
                .child(
                    Progress::new(SharedString::from(format!("{id_prefix}-progress-{}", model.id)))
                        .value(f32::from(percent)),
                )
                .child(div().text_xs().text_color(theme.muted_foreground).child(
                    strings::download_progress(*received_bytes, *total_bytes, *bytes_per_second),
                ))
                .into_any_element()
        }
        InstallState::Verifying => h_flex()
            .gap_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(Spinner::new().xsmall())
            .child(strings::VERIFYING)
            .into_any_element(),
        InstallState::Failed(message) => {
            div().text_xs().text_color(theme.danger).child(message.clone()).into_any_element()
        }
        InstallState::NotInstalled { partial_bytes } if *partial_bytes > 0 => div()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(strings::partial_download(*partial_bytes))
            .into_any_element(),
        InstallState::NotInstalled { .. } | InstallState::Installed => div().into_any_element(),
    }
}

/// Content of the models dialog: every model with its actions, plus a field
/// for adding a custom model by URL.
pub(crate) struct ModelsPanel {
    state: Entity<AppState>,
    url: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl ModelsPanel {
    pub(super) fn new(
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let url =
            cx.new(|cx| InputState::new(window, cx).placeholder(strings::ADD_CUSTOM_PLACEHOLDER));
        let subscriptions = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.subscribe_in(&url, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_custom(window, cx);
                }
            }),
        ];
        Self { state, url, _subscriptions: subscriptions }
    }

    fn add_custom(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let url = self.url.read(cx).value().trim().to_owned();
        if url.is_empty() {
            return;
        }
        send(Command::AddCustomModel { url }, cx);
        self.url.update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn render_model(model: &ModelView, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let id = SharedString::from(model.id.as_str().to_owned());
        let mut badges = h_flex().gap_1().flex_none();
        if model.recommended {
            badges = badges.child(Tag::primary().small().outline().child(strings::RECOMMENDED));
        }
        if model.custom {
            badges = badges.child(Tag::secondary().small().child(strings::CUSTOM));
        }
        if let Some(label) = strings::memory_fit(model.fit) {
            let tag = match model.fit {
                MemoryFit::Comfortable => Tag::success(),
                MemoryFit::Tight => Tag::warning(),
                MemoryFit::TooLarge | MemoryFit::Unknown => Tag::danger(),
            };
            let tooltip = SharedString::from(strings::memory_fit_tooltip(model.fit));
            badges = badges.child(
                div()
                    .id(SharedString::from(format!("fit-{id}")))
                    .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
                    .child(tag.small().outline().child(label)),
            );
        }

        let homepage = model.homepage.clone();
        let facts = h_flex()
            .gap_1()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(strings::model_facts(&model.parameters, &model.quantization, model.size_bytes))
            .child("·")
            .child(
                div()
                    .id(SharedString::from(format!("license-{id}")))
                    .tooltip(|window, cx| tooltip_view(strings::LICENSE_TOOLTIP.into(), window, cx))
                    .child(
                        Link::new(SharedString::from(format!("license-link-{id}")))
                            .href(homepage)
                            .child(model.license.clone()),
                    ),
            );

        h_flex()
            .id(SharedString::from(format!("model-{id}")))
            .items_start()
            .gap_3()
            .p_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(if model.selected { theme.primary } else { theme.border })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(model.name.clone()),
                            )
                            .child(badges),
                    )
                    .child(muted(model.description.clone(), cx))
                    .child(facts)
                    .child(install_detail(model, "dialog", cx)),
            )
            .child(model_actions(model))
            .into_any_element()
    }
}

/// The buttons for one model in the dialog, depending on its state.
///
/// Choosing a model that is not on disk starts its download (the service
/// does that on [`Command::SelectModel`]), so such a model offers one
/// "Download and use" action instead of separate download and use steps.
fn model_actions(model: &ModelView) -> impl IntoElement {
    let id = model.id.clone();
    let element_id = |what: &str| SharedString::from(format!("{what}-{}", model.id));
    let mut actions = h_flex().gap_2().flex_none();
    match (&model.install, model.selected) {
        (InstallState::NotInstalled { .. } | InstallState::Failed(_), false) => {
            let id = id.clone();
            actions = actions.child(
                Button::new(element_id("download-and-use"))
                    .small()
                    .when(model.recommended, ButtonVariants::primary)
                    .when(!model.recommended, Button::outline)
                    .icon(Icon::new(gpui_kit::assets::IconName::Download))
                    .label(strings::DOWNLOAD_AND_USE)
                    .on_click(move |_, _, cx| send(Command::SelectModel(id.clone()), cx)),
            );
        }
        (InstallState::NotInstalled { partial_bytes }, true) => {
            let label = if *partial_bytes > 0 { strings::RESUME } else { strings::DOWNLOAD };
            let id = id.clone();
            actions = actions.child(
                Button::new(element_id("download"))
                    .small()
                    .primary()
                    .icon(Icon::new(gpui_kit::assets::IconName::Download))
                    .label(label)
                    .on_click(move |_, _, cx| send(Command::DownloadModel(id.clone()), cx)),
            );
        }
        (InstallState::Failed(_), true) => {
            let id = id.clone();
            actions = actions.child(
                Button::new(element_id("retry"))
                    .small()
                    .outline()
                    .icon(IconName::RotateCw)
                    .label(strings::RETRY)
                    .on_click(move |_, _, cx| send(Command::DownloadModel(id.clone()), cx)),
            );
        }
        (InstallState::Downloading { .. }, _) => {
            let id = id.clone();
            actions = actions.child(
                Button::new(element_id("cancel"))
                    .small()
                    .outline()
                    .label(strings::CANCEL)
                    .on_click(move |_, _, cx| send(Command::CancelDownload(id.clone()), cx)),
            );
        }
        (InstallState::Verifying | InstallState::Installed, _) => {}
    }
    if model.selected {
        actions = actions.child(
            Button::new(element_id("in-use"))
                .small()
                .ghost()
                .icon(IconName::Check)
                .label(strings::IN_USE)
                .disabled(true),
        );
    } else if !matches!(model.install, InstallState::NotInstalled { .. } | InstallState::Failed(_))
    {
        let id = id.clone();
        actions = actions.child(
            Button::new(element_id("use"))
                .small()
                .when(model.install == InstallState::Installed, ButtonVariants::primary)
                .when(model.install != InstallState::Installed, Button::outline)
                .label(strings::USE)
                .on_click(move |_, _, cx| send(Command::SelectModel(id.clone()), cx)),
        );
    }
    if model.install == InstallState::Installed || model.custom {
        let name = model.name.clone();
        let size = model.size_bytes;
        actions = actions.child(
            Button::new(element_id("remove"))
                .small()
                .ghost()
                .icon(Icon::new(gpui_kit::assets::IconName::Trash))
                .tooltip(strings::REMOVE_MODEL_TOOLTIP)
                .on_click(move |_, window, cx| confirm_remove(id.clone(), &name, size, window, cx)),
        );
    }
    actions
}

/// Asks before deleting a model's files.
fn confirm_remove(
    id: parsek_core::ModelId,
    name: &str,
    size: u64,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(strings::remove_model_title(name));
    let body = SharedString::from(strings::remove_model_body(size));
    window.open_alert_dialog(cx, move |alert, _, _| {
        let id = id.clone();
        alert
            .title(title.clone())
            .description(body.clone())
            .show_cancel(true)
            .ok_text(strings::REMOVE)
            .ok_variant(ButtonVariant::Danger)
            .on_ok(move |_, _, cx| {
                send(Command::RemoveModel(id.clone()), cx);
                true
            })
    });
}

impl Render for ModelsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let models = &self.state.read(cx).models;
        let list = if models.is_empty() {
            v_flex().child(muted(strings::NO_MODELS, cx))
        } else {
            v_flex().gap_2().children(models.iter().map(|model| Self::render_model(model, cx)))
        };
        v_flex()
            .gap_4()
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(
                        Icon::new(gpui_kit::assets::IconName::ShieldCheck).flex_none().mt(px(2.)),
                    )
                    .child(strings::PRIVACY_NOTE),
            )
            .child(div().id("models-list").max_h(px(420.)).overflow_y_scrollbar().child(list))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(strings::ADD_CUSTOM_TITLE),
                    )
                    .child(
                        h_flex().gap_2().child(div().flex_1().child(Input::new(&self.url))).child(
                            Button::new("add-custom")
                                .outline()
                                .icon(IconName::Plus)
                                .label(strings::ADD)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.add_custom(window, cx)),
                                ),
                        ),
                    ),
            )
    }
}
