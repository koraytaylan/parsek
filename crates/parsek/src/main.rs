//! Parsek desktop application: drop PDF invoices, get spreadsheet rows.
//!
//! The application is a thin view over [`parsek_core::Service`]: it sends
//! [`parsek_core::Command`]s and renders the [`parsek_core::Event`]s it gets
//! back. It contains no document, model or workbook logic of its own.
//!
//! - [`backend`] owns the service and hops its events onto the UI thread.
//! - [`state`] is the latest snapshot of everything the service reported.
//! - [`ui`] renders that state with GPUI Kit.
//! - [`launch`] turns command-line arguments and the OS's open requests into paths.
//! - [`format`](mod@format) and [`strings`] keep presentation consistent and translatable.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod assets;
mod backend;
mod format;
mod identity;
mod launch;
mod state;
mod strings;
mod ui;

use gpui_kit::base::async_util::unbounded;
use parsek_core::Command;

use backend::Backend;

fn main() {
    // Files the operating system asks the running application to open (macOS:
    // dropped on the Dock icon, "Open With"). They can arrive before the
    // window exists, so they wait in a channel until the service runs.
    let (opened_sender, opened_receiver) = unbounded();
    let application = gpui_kit::application().with_assets(assets::AppAssets);
    application.on_open_urls(move |urls| {
        let paths: Vec<_> = urls.iter().filter_map(|url| launch::path_from_url(url)).collect();
        if !paths.is_empty() {
            let _ = opened_sender.try_send(paths);
        }
    });
    application.run(move |cx| {
        gpui_kit::init(cx);
        // Toasts appear bottom right, away from the cards' header actions.
        gpui_kit::component::Theme::update(cx, |theme| {
            theme.notification.placement = gpui_kit::Anchor::BottomRight;
        });
        ui::app_menu::init(cx);
        let opened = match Backend::start() {
            Ok((backend, events)) => {
                cx.set_global(backend);
                let cwd = std::env::current_dir().unwrap_or_default();
                let arguments = launch::paths_from_args(std::env::args_os().skip(1), &cwd);
                if !arguments.is_empty() {
                    Backend::dispatch(Command::AddPaths(arguments), cx);
                }
                cx.spawn(async move |cx| {
                    while let Ok(paths) = opened_receiver.recv().await {
                        cx.update(|cx| {
                            Backend::dispatch(Command::AddPaths(paths), cx);
                            cx.activate(true);
                        });
                    }
                })
                .detach();
                ui::workspace::open(events, cx)
            }
            Err(error) => {
                log::error!("start-up failed: {error}");
                ui::fatal::open(error.to_string(), cx)
            }
        };
        if let Err(error) = opened {
            // Without a window there is nothing left to show the user.
            log::error!("could not open a window: {error:#}");
            cx.quit();
        }
    });
}
