//! The documents area: the drop zone and the job list.

use std::ops::Range;

use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, uniform_list,
};
use parsek_core::{Command, JobStage, JobView, ModelId};

use super::app_menu::AddDocuments;
use super::workspace::Workspace;
use super::{card, card_header, elided, prompts, send, tooltip_view};
use crate::state::{JobWait, ModelWait, StepProgress, WaitAction};
use crate::{format, strings};

/// Height of one job row, including the gap below it. Rows have a fixed
/// height so the list can be virtualised: only visible rows are laid out.
const ROW_HEIGHT: f32 = 68.;

impl Workspace {
    /// The documents card, filling the rest of the window.
    pub(super) fn render_documents(
        &self,
        first_run: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let state = self.state.read(cx);
        let job_count = state.jobs().len();
        let progress = if job_count > 0 { StepProgress::Done } else { StepProgress::Todo };
        let step = first_run.then_some((3, progress, strings::STEP_DOCUMENTS));
        let actions = h_flex()
            .gap_2()
            .when(state.has_finished_jobs(), |this| {
                this.child(
                    Button::new("clear-finished")
                        .small()
                        .ghost()
                        .label(strings::CLEAR_FINISHED)
                        .on_click(|_, _, cx| send(Command::ClearFinished, cx)),
                )
            })
            .when(job_count > 0, |this| {
                this.child(
                    Button::new("add-documents")
                        .small()
                        .outline()
                        .icon(IconName::Plus)
                        .label(strings::ADD_MORE)
                        .tooltip_with_action(strings::ADD_MORE, &AddDocuments, None)
                        .on_click(|_, window, cx| prompts::add_documents(window, cx)),
                )
            });
        let body = if job_count == 0 {
            drop_zone(cx).into_any_element()
        } else {
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    uniform_list("jobs", job_count, cx.processor(Self::render_job_rows))
                        .track_scroll(&self.jobs_scroll)
                        .size_full(),
                )
                .child(Scrollbar::vertical(&self.jobs_scroll).viewport_from_layout())
                .into_any_element()
        };
        card(cx)
            .flex_1()
            .min_h_0()
            .child(card_header(strings::DOCUMENTS_TITLE, step, actions, cx))
            .child(body)
            .into_any_element()
    }

    fn render_job_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Vec<AnyElement> {
        let state = self.state.read(cx);
        let lead = state.first_model_waiter();
        let jobs: Vec<(JobView, Option<JobWait>)> = state
            .jobs()
            .skip(range.start)
            .take(range.len())
            .map(|job| (job.clone(), state.job_wait(job, lead)))
            .collect();
        jobs.iter().map(|(job, wait)| Self::render_job(job, wait.as_ref(), cx)).collect()
    }

    fn render_job(job: &JobView, wait: Option<&JobWait>, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let key = job.id.0;
        let name = format::file_name(&job.source);
        let full_path = job.source.display().to_string();
        let duplicate = job.duplicate_of.as_ref().map(|summary| {
            let tooltip = SharedString::from(strings::duplicate_tooltip(summary.first_row));
            div()
                .id(("duplicate", key))
                .flex_none()
                .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
                .child(Tag::warning().small().outline().child(strings::DUPLICATE))
        });

        div()
            .h(px(ROW_HEIGHT))
            .pb_2()
            .child(
                h_flex()
                    .size_full()
                    .px_3()
                    .gap_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(
                        Icon::new(IconName::FileText)
                            .text_color(theme.muted_foreground)
                            .flex_none(),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(elided(("job-name", key), name, full_path)),
                                    )
                                    .children(duplicate),
                            )
                            .child(job_subline(job, wait, cx)),
                    )
                    .child(stage_indicator(job, wait, cx))
                    .child(Self::job_actions(job, wait, cx)),
            )
            .into_any_element()
    }

    /// The contextual actions for one job.
    fn job_actions(
        job: &JobView,
        wait: Option<&JobWait>,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let id = job.id;
        let key = id.0;
        let mut actions = h_flex().gap_1().flex_none();
        match &job.stage {
            JobStage::Queued => {
                match wait {
                    Some(JobWait::Model { wait, lead: true }) => {
                        actions = actions.children(Self::model_wait_action(wait, key, cx));
                    }
                    Some(JobWait::Workbook) => {
                        actions = actions.child(
                            Button::new(("fix-workbook", key))
                                .small()
                                .outline()
                                .label(strings::FIX_WORKBOOK)
                                .on_click(|_, window, cx| prompts::choose_workbook(window, cx)),
                        );
                    }
                    Some(JobWait::Model { lead: false, .. }) | None => {}
                }
                actions = actions.child(icon_action(
                    "cancel",
                    key,
                    strings::CANCEL,
                    Command::CancelJob(id),
                ));
            }
            JobStage::Reading | JobStage::Extracting { .. } | JobStage::Appending => {
                actions = actions.child(icon_action(
                    "cancel",
                    key,
                    strings::CANCEL,
                    Command::CancelJob(id),
                ));
            }
            JobStage::Review => {
                actions = actions
                    .child(
                        Button::new(("review", key))
                            .small()
                            .primary()
                            .label(strings::REVIEW)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_review(id, window, cx);
                            })),
                    )
                    .child(icon_action("dismiss", key, strings::DISMISS, Command::DismissJob(id)));
            }
            JobStage::Done(summary) => {
                let workbook = summary.workbook.clone();
                actions = actions
                    .child(
                        Button::new(("open-workbook", key))
                            .small()
                            .ghost()
                            .icon(IconName::ExternalLink)
                            .label(strings::OPEN_WORKBOOK)
                            .on_click(move |_, _, cx| cx.open_with_system(&workbook)),
                    )
                    .child(icon_action("dismiss", key, strings::DISMISS, Command::DismissJob(id)));
            }
            JobStage::Failed(_) | JobStage::Cancelled => {
                actions = actions
                    .child(
                        Button::new(("retry", key))
                            .small()
                            .outline()
                            .icon(IconName::RotateCw)
                            .label(strings::RETRY)
                            .on_click(move |_, _, cx| send(Command::RetryJob(id), cx)),
                    )
                    .child(icon_action("dismiss", key, strings::DISMISS, Command::DismissJob(id)));
            }
        }
        actions
    }
}

impl Workspace {
    /// The button that moves a model wait forward, when it needs the user.
    fn model_wait_action(wait: &ModelWait, key: u64, cx: &mut Context<'_, Self>) -> Option<Button> {
        let download = |label: &'static str, id: ModelId| {
            Button::new(("download-model", key))
                .small()
                .primary()
                .icon(Icon::new(gpui_kit::assets::IconName::Download))
                .label(label)
                .on_click(move |_, _, cx| send(Command::DownloadModel(id.clone()), cx))
        };
        let button = match wait.action()? {
            WaitAction::ChooseModel => Button::new(("fix-model", key))
                .small()
                .outline()
                .label(strings::FIX_MODEL)
                .on_click(cx.listener(|this, _, window, cx| this.open_models(window, cx))),
            WaitAction::Download(id) => download(strings::DOWNLOAD, id),
            WaitAction::Resume(id) => download(strings::RESUME, id),
            WaitAction::RetryDownload(id) => Button::new(("retry-download", key))
                .small()
                .outline()
                .icon(IconName::RotateCw)
                .label(strings::RETRY_DOWNLOAD)
                .on_click(move |_, _, cx| send(Command::DownloadModel(id.clone()), cx)),
        };
        Some(button)
    }
}

/// An icon-only button with a tooltip that sends one command.
fn icon_action(name: &'static str, key: u64, tooltip: &'static str, command: Command) -> Button {
    Button::new((name, key))
        .small()
        .ghost()
        .icon(IconName::Close)
        .tooltip(tooltip)
        .on_click(move |_, _, cx| send(command.clone(), cx))
}

/// The second line of a job row: what happened, or what it is waiting for.
fn job_subline(job: &JobView, wait: Option<&JobWait>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let line = div().text_xs().min_w_0().truncate();
    if let Some(wait) = wait {
        return wait_line(job.id.0, wait, cx);
    }
    match &job.stage {
        JobStage::Failed(message) => {
            let tooltip = SharedString::from(message.clone());
            line.id(("failure", job.id.0))
                .text_color(theme.danger)
                .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
                .child(message.clone())
                .into_any_element()
        }
        JobStage::Done(summary) => line
            .text_color(theme.success)
            .child(strings::appended(summary.rows, summary.first_row))
            .into_any_element(),
        JobStage::Queued => {
            line.text_color(theme.muted_foreground).child(strings::IN_LINE).into_any_element()
        }
        _ => {
            let mut facts = Vec::new();
            if let Some(pages) = job.pages {
                facts.push(strings::pages(pages));
            }
            if !job.warnings.is_empty() {
                facts.push(strings::warnings(job.warnings.len()));
            }
            line.text_color(theme.muted_foreground).child(facts.join(" · ")).into_any_element()
        }
    }
}

/// What a queued row says about the prerequisite it waits for. The text is
/// cut off at the end when it does not fit; the full text is in a tooltip.
fn wait_line(key: u64, wait: &JobWait, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (text, color, spinner) = match wait {
        JobWait::Workbook => (strings::WAITING_FOR_WORKBOOK.to_owned(), theme.warning, false),
        JobWait::Model { wait, lead } => {
            let color = match wait {
                _ if !lead => theme.muted_foreground,
                ModelWait::DownloadFailed { .. } | ModelWait::LoadFailed(_) => theme.danger,
                ModelWait::NoneChosen | ModelWait::DownloadStopped { .. } => theme.warning,
                ModelWait::Downloading { .. }
                | ModelWait::Verifying
                | ModelWait::Loading
                | ModelWait::Starting => theme.muted_foreground,
            };
            let spinner = *lead
                && matches!(wait, ModelWait::Verifying | ModelWait::Loading | ModelWait::Starting);
            (strings::model_wait(wait, *lead), color, spinner)
        }
    };
    let tooltip = SharedString::from(text.clone());
    h_flex()
        .id(("wait", key))
        .gap_1p5()
        .min_w_0()
        .text_xs()
        .text_color(color)
        .when(spinner, |this| this.child(div().flex_none().child(Spinner::new().xsmall())))
        .child(div().min_w_0().truncate().child(text))
        .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
        .into_any_element()
}

/// A short label above a thin progress bar, right-aligned in the row.
fn labelled_progress(id: (&'static str, u64), label: String, percent: u8, cx: &App) -> AnyElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(label))
        .child(Progress::new(id).value(f32::from(percent)))
        .into_any_element()
}

/// The stage badge, with a spinner while work is in progress and a progress
/// bar while extracting (or, on the lead waiting row, while the model downloads).
fn stage_indicator(job: &JobView, wait: Option<&JobWait>, cx: &App) -> AnyElement {
    let label = strings::stage(&job.stage);
    let container = h_flex().flex_none().w(px(150.)).justify_end();
    if let Some(JobWait::Model {
        wait: ModelWait::Downloading { received_bytes, total_bytes, .. },
        lead: true,
    }) = wait
    {
        let percent = format::percent(*received_bytes, *total_bytes);
        return container
            .child(labelled_progress(
                ("download-progress", job.id.0),
                strings::status_downloading(percent),
                percent,
                cx,
            ))
            .into_any_element();
    }
    match &job.stage {
        JobStage::Extracting { progress } => container
            .child(labelled_progress(
                ("extract-progress", job.id.0),
                label,
                format::fraction_percent(*progress),
                cx,
            ))
            .into_any_element(),
        JobStage::Reading | JobStage::Appending => container
            .child(
                Tag::info()
                    .small()
                    .child(h_flex().gap_1().child(Spinner::new().xsmall()).child(label)),
            )
            .into_any_element(),
        JobStage::Queued => {
            container.child(Tag::secondary().small().child(label)).into_any_element()
        }
        JobStage::Review => container.child(Tag::warning().small().child(label)).into_any_element(),
        JobStage::Done(_) => {
            container.child(Tag::success().small().child(label)).into_any_element()
        }
        JobStage::Failed(_) => {
            container.child(Tag::danger().small().child(label)).into_any_element()
        }
        JobStage::Cancelled => {
            container.child(Tag::secondary().small().outline().child(label)).into_any_element()
        }
    }
}

/// The large invitation shown while there are no documents.
fn drop_zone(cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .flex_1()
        .min_h(px(180.))
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .rounded(theme.radius_lg)
        .border_2()
        .border_dashed()
        .border_color(theme.border)
        .child(
            Icon::new(gpui_kit::assets::IconName::FileUp)
                .size(px(36.))
                .text_color(theme.muted_foreground),
        )
        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(strings::DROP_TITLE))
        .child(
            div()
                .max_w(px(440.))
                .text_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(strings::DROP_HINT),
        )
        .child(
            div().pt_2().child(
                Button::new("browse")
                    .primary()
                    .icon(IconName::FolderOpen)
                    .label(strings::BROWSE)
                    .tooltip_with_action(strings::BROWSE, &AddDocuments, None)
                    .on_click(|_, window, cx| prompts::add_documents(window, cx)),
            ),
        )
}
