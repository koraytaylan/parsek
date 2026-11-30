//! The review dialog: the extracted rows of one job, every cell editable.
//!
//! Editors are created lazily, when a row first scrolls into view, so a
//! document with thousands of line items costs no more than the visible ones.
//! They survive unrelated state updates: the grid is rebuilt only when the
//! job's rows change to something other than what the editors already hold
//! (for example after "Re-extract"), never because another job progressed.

use std::collections::HashMap;
use std::ops::Range;

use gpui_kit::component::alert::Alert;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::{ScrollableElement as _, Scrollbar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, UniformListScrollHandle, Window, div, prelude::FluentBuilder as _,
    px, uniform_list,
};
use parsek_core::{ColumnView, Command, JobId, JobStage};

use super::workspace::Workspace;
use super::{kind_icon, muted, send, tooltip_view};
use crate::state::AppState;
use crate::{format, strings};

const COLUMN_WIDTH: f32 = 168.;
const ROW_HEIGHT: f32 = 40.;
const MAX_VISIBLE_ROWS: usize = 8;
/// How many grid columns fit the dialog without scrolling sideways.
const GRID_COLUMNS_THAT_FIT: usize = 5;

impl Workspace {
    /// Opens the review dialog for a job awaiting approval.
    pub(super) fn open_review(
        &mut self,
        job: JobId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(view) = self.state.read(cx).job(job) else { return };
        let title = SharedString::from(strings::review_title(&format::file_name(&view.source)));
        let state = self.state.clone();
        let panel = cx.new(|cx| ReviewPanel::new(state, job, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title(title.clone()).w(px(1000.)).child(panel.clone())
        });
    }
}

/// The review grid of one job and its actions.
pub(crate) struct ReviewPanel {
    state: Entity<AppState>,
    job: JobId,
    columns: Vec<ColumnView>,
    /// The values the editors were created from.
    rows: Vec<Vec<String>>,
    /// One editor per cell, created when its row is first shown.
    editors: Vec<Vec<Option<Entity<InputState>>>>,
    scroll: UniformListScrollHandle,
    closing: bool,
    _subscription: Subscription,
}

impl ReviewPanel {
    fn new(
        state: Entity<AppState>,
        job: JobId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let subscription =
            cx.observe_in(&state, window, |this, _, window, cx| this.sync(window, cx));
        let (columns, rows) = state
            .read(cx)
            .job(job)
            .map(|view| (view.columns.clone(), view.rows.clone()))
            .unwrap_or_default();
        let mut panel = Self {
            state,
            job,
            columns: Vec::new(),
            rows: Vec::new(),
            editors: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            closing: false,
            _subscription: subscription,
        };
        panel.reset(columns, rows);
        panel
    }

    fn reset(&mut self, columns: Vec<ColumnView>, rows: Vec<Vec<String>>) {
        self.editors = rows.iter().map(|_| vec![None; columns.len()]).collect();
        self.columns = columns;
        self.rows = rows;
    }

    /// Follows the job: closes when it leaves review, rebuilds the editors
    /// only when its rows changed to something the user did not type.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let job = self.state.read(cx).job(self.job).cloned();
        match job {
            Some(job) if job.stage == JobStage::Review => {
                if job.columns != self.columns {
                    self.reset(job.columns, job.rows);
                } else if job.rows != self.rows {
                    if job.rows == self.current_rows(cx) {
                        self.rows = job.rows;
                    } else {
                        self.reset(job.columns, job.rows);
                    }
                }
                cx.notify();
            }
            _ => {
                if !self.closing {
                    self.closing = true;
                    window.close_dialog(cx);
                }
            }
        }
    }

    /// The rows as currently edited.
    fn current_rows(&self, cx: &gpui_kit::App) -> Vec<Vec<String>> {
        self.rows
            .iter()
            .zip(&self.editors)
            .map(|(row, editors)| {
                row.iter()
                    .zip(editors)
                    .map(|(value, editor)| match editor {
                        Some(editor) => editor.read(cx).value().to_string(),
                        None => value.clone(),
                    })
                    .collect()
            })
            .collect()
    }

    fn approve(&mut self, cx: &mut Context<'_, Self>) {
        let rows = self.current_rows(cx);
        send(Command::ApproveJob { id: self.job, rows }, cx);
    }

    /// The cell issues of the job, by (row, column).
    fn issues(&self, cx: &App) -> HashMap<(usize, usize), String> {
        self.state
            .read(cx)
            .job(self.job)
            .map(|job| {
                job.issues
                    .iter()
                    .map(|issue| ((issue.row, issue.column), issue.message.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The editor of one cell inside `container`, outlined and explained in a
    /// tooltip when the service rejected the cell.
    fn cell(
        &mut self,
        (row, column): (usize, usize),
        container: Div,
        issues: &HashMap<(usize, usize), String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let input = Input::new(&self.editor(row, column, window, cx)).small();
        match issues.get(&(row, column)) {
            Some(message) => {
                let tooltip = SharedString::from(message.clone());
                let theme = cx.theme();
                container
                    .id(("cell", row * self.columns.len() + column))
                    .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
                    .child(
                        div()
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.danger)
                            .child(input),
                    )
                    .into_any_element()
            }
            None => container.child(input).into_any_element(),
        }
    }

    /// Visible rows of the grid used for documents with several rows.
    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Vec<AnyElement> {
        let issues = self.issues(cx);
        let columns = self.columns.len();
        let end = range.end.min(self.rows.len());
        let mut rows = Vec::with_capacity(end.saturating_sub(range.start));
        for row in range.start..end {
            let mut cells = Vec::with_capacity(columns);
            for column in 0..columns {
                let container = div().w(px(COLUMN_WIDTH)).flex_none().px_1();
                cells.push(self.cell((row, column), container, &issues, window, cx));
            }
            rows.push(h_flex().h(px(ROW_HEIGHT)).items_center().children(cells).into_any_element());
        }
        rows
    }

    /// A document that produced one row is shown as a form, one field per
    /// column: it reads better than a one-line grid and never needs
    /// horizontal scrolling, however many columns the sheet has.
    fn render_form(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let issues = self.issues(cx);
        let muted_color = cx.theme().muted_foreground;
        let mut fields = Vec::with_capacity(self.columns.len());
        for column in 0..self.columns.len() {
            let (header, kind) = match self.columns.get(column) {
                Some(view) => (view.header.clone(), view.kind),
                None => continue,
            };
            let label = h_flex()
                .w(px(180.))
                .flex_none()
                .gap_2()
                .text_sm()
                .text_color(muted_color)
                .child(kind_icon(kind).xsmall().flex_none())
                .child(div().min_w_0().truncate().child(header));
            let value = self.cell((0, column), div().flex_1().min_w_0(), &issues, window, cx);
            fields.push(h_flex().gap_3().child(label).child(value).into_any_element());
        }
        div()
            .id("review-form")
            .max_h(px(420.))
            .overflow_y_scrollbar()
            .child(v_flex().gap_2().pr_3().children(fields))
            .into_any_element()
    }

    /// The editor of one cell, created on first use.
    fn editor(
        &mut self,
        row: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Entity<InputState> {
        if let Some(Some(editor)) = self.editors.get(row).and_then(|row| row.get(column)) {
            return editor.clone();
        }
        let value = self.rows.get(row).and_then(|row| row.get(column)).cloned().unwrap_or_default();
        let editor = cx.new(|cx| InputState::new(window, cx).default_value(value));
        if let Some(slot) = self.editors.get_mut(row).and_then(|row| row.get_mut(column)) {
            *slot = Some(editor.clone());
        }
        editor
    }

    fn render_header(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex().h(px(28.)).border_b_1().border_color(theme.border).children(
            self.columns.iter().map(|column| {
                h_flex()
                    .w(px(COLUMN_WIDTH))
                    .flex_none()
                    .px_2()
                    .gap_1()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .child(kind_icon(column.kind).xsmall().flex_none())
                    .child(div().min_w_0().truncate().child(column.header.clone()))
            }),
        )
    }
}

impl Render for ReviewPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let next_row = state.table().map(|table| table.next_row);
        let Some(job) = state.job(self.job) else { return div().into_any_element() };
        let warnings = job.warnings.clone();
        let duplicate = job.duplicate_of.as_ref().map(|summary| summary.first_row);
        let has_issues = !job.issues.is_empty();
        let row_count = self.rows.len();
        let id = self.job;

        // The grid is wider than the dialog from about six columns on; say so,
        // because macOS hides scroll bars until the user scrolls.
        let mut summary = strings::review_summary(row_count, next_row);
        if row_count > 1 && self.columns.len() > GRID_COLUMNS_THAT_FIT {
            summary.push(' ');
            summary.push_str(&strings::scroll_for_columns(self.columns.len()));
        }
        let grid = if row_count == 0 || self.columns.is_empty() {
            muted(strings::NOTHING_EXTRACTED, cx).into_any_element()
        } else if row_count == 1 {
            self.render_form(window, cx)
        } else {
            let visible = row_count.min(MAX_VISIBLE_ROWS);
            #[expect(clippy::cast_precision_loss, reason = "at most MAX_VISIBLE_ROWS rows")]
            let list_height = visible as f32 * ROW_HEIGHT;
            #[expect(clippy::cast_precision_loss, reason = "a column count")]
            let width = self.columns.len() as f32 * COLUMN_WIDTH;
            div()
                .id("review-grid")
                .w_full()
                .overflow_x_scrollbar()
                .child(
                    v_flex().w(px(width)).child(self.render_header(cx)).child(
                        div()
                            .relative()
                            .h(px(list_height))
                            .child(
                                uniform_list(
                                    "review-rows",
                                    row_count,
                                    cx.processor(Self::render_rows),
                                )
                                .track_scroll(&self.scroll)
                                .size_full(),
                            )
                            .when(row_count > MAX_VISIBLE_ROWS, |this| {
                                this.child(Scrollbar::vertical(&self.scroll).viewport_from_layout())
                            }),
                    ),
                )
                .into_any_element()
        };

        v_flex()
            .gap_3()
            .child(muted(summary, cx))
            .children(
                duplicate.map(|row| Alert::warning("duplicate", strings::duplicate_banner(row))),
            )
            .when(!warnings.is_empty(), |this| {
                this.child(
                    Alert::warning("warnings", warnings.join("\n")).title(strings::WARNINGS_TITLE),
                )
            })
            .when(has_issues, |this| this.child(Alert::error("issues", strings::FIX_CELLS)))
            .child(grid)
            .child(
                h_flex()
                    .pt_2()
                    .gap_2()
                    .child(
                        Button::new("discard")
                            .ghost()
                            .label(strings::DISCARD)
                            .on_click(move |_, _, cx| send(Command::DismissJob(id), cx)),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("reextract")
                            .outline()
                            .label(strings::REEXTRACT)
                            .on_click(move |_, _, cx| send(Command::RetryJob(id), cx)),
                    )
                    .child(
                        Button::new("append")
                            .primary()
                            .label(strings::APPEND)
                            .disabled(row_count == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.approve(cx))),
                    ),
            )
            .into_any_element()
    }
}
