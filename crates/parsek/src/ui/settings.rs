//! Content of the settings dialog.
//!
//! The panel holds no copy of the settings: every control renders the latest
//! `Event::Settings` snapshot and every change is a command, so what the user
//! sees is always what the service persisted. The one exception is the
//! company name: a text field cannot be re-rendered from the snapshot on every
//! keystroke, and every committed change may re-extract documents in review,
//! so it is committed on Enter and when the field loses focus, and follows
//! the snapshot only while the user is not in the middle of editing it.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants},
    h_flex, v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, Focusable as _, FontWeight, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _,
};
use parsek_core::{Command, Granularity, MAX_OWNER_CHARS, ThemeMode};

use super::{muted, send};
use crate::state::AppState;
use crate::strings;

pub(crate) struct SettingsPanel {
    state: Entity<AppState>,
    /// The company name field.
    owner: Entity<InputState>,
    /// The field's text when it last matched the service: set when the
    /// snapshot is copied into the field and when the field is committed.
    /// Text that differs from it is an edit in progress.
    owner_settled: String,
    _subscriptions: Vec<Subscription>,
}

impl SettingsPanel {
    pub(super) fn new(
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let initial = state.read(cx).settings.owner.clone().unwrap_or_default();
        let owner = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(strings::OWNER_PLACEHOLDER)
                .validate(|text, _| text.chars().count() <= MAX_OWNER_CHARS)
                .default_value(initial.clone())
        });
        let subscriptions = vec![
            cx.observe_in(&state, window, |this, _, window, cx| {
                this.sync_owner(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&owner, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.commit_owner(cx);
                }
            }),
        ];
        Self { state, owner, owner_settled: initial, _subscriptions: subscriptions }
    }

    /// Sends the field's text to the service when it differs from the setting.
    fn commit_owner(&mut self, cx: &mut Context<'_, Self>) {
        let text = self.owner.read(cx).value().to_string();
        let current = self.state.read(cx).settings.owner.clone();
        if let Some(command) = owner_command(&text, current.as_deref()) {
            send(command, cx);
        }
        self.owner_settled = text;
    }

    /// Copies a changed setting into the field unless the user is editing it.
    fn sync_owner(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let incoming = self.state.read(cx).settings.owner.clone().unwrap_or_default();
        let field = self.owner.read(cx);
        let text = field.value();
        let focused = field.focus_handle(cx).is_focused(window);
        if should_sync_owner(&text, &self.owner_settled, &incoming, focused) {
            self.owner.update(cx, |field, cx| field.set_value(incoming.clone(), window, cx));
            self.owner_settled = incoming;
        }
    }
}

/// The command that stores `text` as the company name, or `None` when the
/// setting already holds it. Blank text clears the setting.
fn owner_command(text: &str, current: Option<&str>) -> Option<Command> {
    let trimmed = text.trim();
    let wanted = (!trimmed.is_empty()).then_some(trimmed);
    (wanted != current).then(|| Command::SetOwner(wanted.map(str::to_owned)))
}

/// Whether the field should take the service's value `incoming`: only when it
/// differs, and never over an edit in progress (focused text that differs
/// from what was last settled).
fn should_sync_owner(text: &str, settled: &str, incoming: &str, focused: bool) -> bool {
    text != incoming && (!focused || text == settled)
}

fn section_label(text: &'static str) -> impl IntoElement {
    div().text_sm().font_weight(FontWeight::MEDIUM).child(text)
}

impl Render for SettingsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let settings = &self.state.read(cx).settings;
        let auto_append = settings.auto_append;
        let granularity = settings.granularity;
        let theme_mode = settings.theme;

        let granularity_options =
            [Granularity::Auto, Granularity::PerDocument, Granularity::PerLineItem].map(|value| {
                let (title, description) = strings::granularity(value);
                v_flex()
                    .gap_0p5()
                    .child(
                        Radio::new(title)
                            .label(title)
                            .checked(granularity == value)
                            .on_click(move |_, _, cx| send(Command::SetGranularity(value), cx)),
                    )
                    .child(muted(description, cx).pl_6())
            });

        // Three buttons rather than a toggle group: the current choice is
        // filled, so it reads at a glance in both colour schemes.
        let theme_buttons = h_flex().gap_1().children(
            [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark].map(|value| {
                Button::new(strings::theme(value))
                    .small()
                    .label(strings::theme(value))
                    .when(theme_mode == value, ButtonVariants::primary)
                    .when(theme_mode != value, Button::outline)
                    .on_click(move |_, _, cx| send(Command::SetTheme(value), cx))
            }),
        );

        v_flex()
            .gap_5()
            .pb_2()
            .child(
                v_flex()
                    .gap_2()
                    .child(section_label(strings::OWNER))
                    .child(Input::new(&self.owner))
                    .child(muted(strings::OWNER_HINT, cx)),
            )
            .child(
                h_flex()
                    .gap_4()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(section_label(strings::AUTO_APPEND))
                            .child(muted(strings::AUTO_APPEND_HINT, cx)),
                    )
                    .child(
                        Switch::new("auto-append")
                            .flex_none()
                            .checked(auto_append)
                            .on_click(|value, _, cx| send(Command::SetAutoAppend(*value), cx)),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(section_label(strings::GRANULARITY))
                    .children(granularity_options),
            )
            .child(
                h_flex()
                    .gap_4()
                    .justify_between()
                    .child(section_label(strings::THEME))
                    .child(theme_buttons),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_commands_trim_clear_and_skip_no_ops() {
        let set = |name: &str| Some(Command::SetOwner(Some(name.to_owned())));
        let cases = [
            ("Acme GmbH", None, set("Acme GmbH")),
            ("  Acme GmbH ", None, set("Acme GmbH")),
            ("Acme GmbH", Some("Acme GmbH"), None),
            (" Acme GmbH ", Some("Acme GmbH"), None),
            ("Beta Ltd", Some("Acme GmbH"), set("Beta Ltd")),
            ("", Some("Acme GmbH"), Some(Command::SetOwner(None))),
            ("   ", Some("Acme GmbH"), Some(Command::SetOwner(None))),
            ("", None, None),
            ("  ", None, None),
        ];
        for (text, current, expected) in cases {
            assert_eq!(owner_command(text, current), expected, "{text:?} over {current:?}");
        }
    }

    #[test]
    fn owner_field_follows_the_service_except_over_an_edit() {
        // (field text, last settled, incoming, focused) -> take incoming?
        let cases = [
            ("Acme", "Acme", "Acme", false, false),
            ("Acme", "Acme", "Beta", false, true),
            ("Acme", "Acme", "Beta", true, true),
            // The user is typing: keep their text.
            ("Acm", "Acme", "Beta", true, false),
            // The service trimmed or cut what was just committed.
            (" Acme ", " Acme ", "Acme", true, true),
            // Unfocused text always reflects the setting.
            ("Acm", "Acme", "Acme", false, true),
            ("", "Acme", "", true, false),
        ];
        for (text, settled, incoming, focused, expected) in cases {
            assert_eq!(
                should_sync_owner(text, settled, incoming, focused),
                expected,
                "{text:?} settled {settled:?} incoming {incoming:?} focused {focused}"
            );
        }
    }
}
