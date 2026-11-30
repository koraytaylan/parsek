//! The application's asset source: GPUI Kit's default component icons plus the
//! few extra Lucide icons Parsek uses (column kinds, files, downloads).

use std::borrow::Cow;

use gpui_kit::assets::{Assets as ComponentAssets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

icon_assets!(
    ExtraIcons,
    [
        Download,
        FilePlus,
        FileSpreadsheet,
        FileUp,
        Hash,
        ShieldCheck,
        Sigma,
        ToggleLeft,
        Trash,
        Type
    ]
);

/// Serves the extra icons first (the component source errors on unknown
/// paths, which would prevent a fallback) and everything else from GPUI Kit.
pub(crate) struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        ComponentAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = ComponentAssets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
