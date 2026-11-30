//! The workbook card.

use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use parsek_core::{Command, TableView, TargetProblem, WorkbookState, WorkbookView};

use super::workspace::Workspace;
use super::{card, card_header, elided, kind_icon, muted, prompts, send, tooltip_view};
use crate::{format, strings};

/// How many column chips are shown before the rest is summarised.
const MAX_CHIPS: usize = 14;

impl Workspace {
    /// The workbook card: where rows go, and what the app understood of it.
    pub(super) fn render_workbook_card(
        &self,
        first_run: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let state = self.state.read(cx);
        let step = first_run.then(|| (2, state.workbook_step(), strings::STEP_WORKBOOK));
        let (trailing, body) = match &state.workbook {
            WorkbookState::None => (div().into_any_element(), empty_body(cx)),
            WorkbookState::Open(view) => (open_actions(view), open_body(view, cx)),
            WorkbookState::Unavailable { path, message } => {
                (div().into_any_element(), unavailable_body(path, message, cx))
            }
        };
        card(cx)
            .child(card_header(strings::WORKBOOK_TITLE, step, trailing, cx))
            .child(body)
            .into_any_element()
    }
}

fn empty_body(cx: &App) -> AnyElement {
    v_flex()
        .gap_1()
        .child(div().font_weight(FontWeight::MEDIUM).child(strings::NO_WORKBOOK))
        .child(muted(strings::NO_WORKBOOK_HINT, cx))
        .child(
            h_flex()
                .pt_1()
                .gap_2()
                .child(
                    Button::new("choose-workbook")
                        .small()
                        .primary()
                        .icon(Icon::new(gpui_kit::assets::IconName::FileSpreadsheet))
                        .label(strings::CHOOSE_WORKBOOK)
                        .on_click(|_, window, cx| prompts::choose_workbook(window, cx)),
                )
                .child(
                    Button::new("create-workbook")
                        .small()
                        .outline()
                        .icon(Icon::new(gpui_kit::assets::IconName::FilePlus))
                        .label(strings::CREATE_WORKBOOK)
                        .on_click(|_, window, cx| prompts::create_workbook(None, window, cx)),
                ),
        )
        .into_any_element()
}

/// Icon buttons for the open workbook plus a menu for replacing it.
fn open_actions(view: &WorkbookView) -> AnyElement {
    let open_path = view.path.clone();
    let reveal_path = view.path.clone();
    let near = view.path.clone();
    h_flex()
        .gap_1()
        .child(
            Button::new("open-workbook")
                .ghost()
                .small()
                .icon(IconName::ExternalLink)
                .tooltip(strings::OPEN_IN_APP_TOOLTIP)
                .on_click(move |_, _, cx| cx.open_with_system(&open_path)),
        )
        .child(
            Button::new("reveal-workbook")
                .ghost()
                .small()
                .icon(IconName::FolderOpen)
                .tooltip(strings::SHOW_IN_FOLDER)
                .on_click(move |_, _, cx| cx.reveal_path(&reveal_path)),
        )
        .child(
            Button::new("refresh-workbook")
                .ghost()
                .small()
                .icon(IconName::RefreshCw)
                .tooltip(strings::REFRESH)
                .on_click(|_, _, cx| send(Command::RefreshWorkbook, cx)),
        )
        .child(
            Button::new("workbook-menu")
                .ghost()
                .small()
                .icon(IconName::Ellipsis)
                .tooltip(strings::CHANGE_WORKBOOK)
                .dropdown_menu(move |menu, _, _| {
                    let near = near.clone();
                    menu.item(
                        PopupMenuItem::new(strings::CHOOSE_ANOTHER)
                            .on_click(|_, window, cx| prompts::choose_workbook(window, cx)),
                    )
                    .item(PopupMenuItem::new(strings::CREATE_WORKBOOK).on_click(
                        move |_, window, cx| {
                            prompts::create_workbook(Some(&near), window, cx);
                        },
                    ))
                    .separator()
                    .item(
                        PopupMenuItem::new(strings::CLOSE_WORKBOOK)
                            .on_click(|_, _, cx| send(Command::CloseWorkbook, cx)),
                    )
                }),
        )
        .into_any_element()
}

fn open_body(view: &WorkbookView, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let path = view.path.display().to_string();
    let header = h_flex()
        .gap_2()
        .min_w_0()
        .child(Icon::new(gpui_kit::assets::IconName::FileSpreadsheet).text_color(theme.success))
        .child(div().flex_1().min_w_0().font_weight(FontWeight::MEDIUM).child(elided(
            "workbook-name",
            format::file_name(&view.path),
            path,
        )))
        .child(sheet_selector(view, cx));

    let detail = match &view.target {
        Ok(table) => table_summary(table, cx),
        Err(TargetProblem::EmptySheet) => problem(
            strings::EMPTY_SHEET,
            Button::new("write-headers")
                .small()
                .primary()
                .label(strings::WRITE_HEADERS)
                .on_click(|_, _, cx| send(Command::WriteDefaultHeaders, cx))
                .into_any_element(),
            cx,
        ),
        Err(TargetProblem::NoHeaderRow) => problem(strings::NO_HEADER_ROW, fix_buttons(), cx),
        Err(TargetProblem::Other(message)) => problem(message, fix_buttons(), cx),
    };
    v_flex().gap_2().child(header).child(detail).into_any_element()
}

/// A drop-down of the worksheets, or the sheet's name when there is only one.
fn sheet_selector(view: &WorkbookView, cx: &App) -> AnyElement {
    if view.sheets.len() < 2 {
        return muted(view.sheet.clone(), cx).flex_none().into_any_element();
    }
    let sheets = view.sheets.clone();
    let current = view.sheet.clone();
    Button::new("sheet")
        .small()
        .outline()
        .label(SharedString::from(view.sheet.clone()))
        .dropdown_caret(true)
        .tooltip(strings::SHEET)
        .dropdown_menu(move |menu, _, _| {
            sheets.iter().fold(menu, |menu, sheet| {
                let name = sheet.clone();
                menu.item(
                    PopupMenuItem::new(sheet.clone())
                        .checked(*sheet == current)
                        .on_click(move |_, _, cx| send(Command::SelectSheet(name.clone()), cx)),
                )
            })
        })
        .into_any_element()
}

/// "12 columns · 348 rows · next row 350" and the detected columns as chips.
fn table_summary(table: &TableView, cx: &App) -> AnyElement {
    let hidden = table.columns.len().saturating_sub(MAX_CHIPS);
    let chips = table.columns.iter().take(MAX_CHIPS).enumerate().map(|(index, column)| {
        let tooltip = SharedString::from(strings::column_tooltip(&column.letter, column.kind));
        div()
            .id(("column", index))
            .max_w(px(192.))
            .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
            .child(
                Tag::secondary().small().child(
                    h_flex()
                        .gap_1()
                        .min_w_0()
                        .child(kind_icon(column.kind).xsmall().flex_none())
                        .child(div().min_w_0().truncate().child(column.header.clone())),
                ),
            )
            .into_any_element()
    });
    let more = (hidden > 0).then(|| {
        let names: Vec<_> =
            table.columns.iter().skip(MAX_CHIPS).map(|column| column.header.as_str()).collect();
        let tooltip = SharedString::from(names.join(", "));
        div()
            .id("more-columns")
            .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
            .child(Tag::secondary().small().outline().child(format!("+{hidden}")))
    });
    v_flex()
        .gap_2()
        .child(muted(
            strings::table_summary(table.columns.len(), table.records, table.next_row),
            cx,
        ))
        .child(h_flex().flex_wrap().gap_1().children(chips).children(more))
        .into_any_element()
}

fn fix_buttons() -> AnyElement {
    h_flex()
        .gap_2()
        .child(
            Button::new("choose-another")
                .small()
                .outline()
                .label(strings::CHOOSE_ANOTHER)
                .on_click(|_, window, cx| prompts::choose_workbook(window, cx)),
        )
        .child(
            Button::new("retry-workbook")
                .small()
                .ghost()
                .icon(IconName::RefreshCw)
                .label(strings::RETRY)
                .on_click(|_, _, cx| send(Command::RefreshWorkbook, cx)),
        )
        .into_any_element()
}

fn problem(message: &str, fix: AnyElement, cx: &App) -> AnyElement {
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .items_start()
                .text_sm()
                .text_color(cx.theme().warning)
                .child(Icon::new(IconName::TriangleAlert).flex_none())
                .child(message.to_owned()),
        )
        .child(fix)
        .into_any_element()
}

fn unavailable_body(path: &std::path::Path, message: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .min_w_0()
                .child(Icon::new(IconName::CircleX).text_color(theme.danger))
                .child(div().flex_1().min_w_0().font_weight(FontWeight::MEDIUM).child(elided(
                    "workbook-name",
                    format::file_name(path),
                    path.display().to_string(),
                ))),
        )
        .child(div().text_sm().text_color(theme.danger).child(message.to_owned()))
        .child(fix_buttons())
        .into_any_element()
}
