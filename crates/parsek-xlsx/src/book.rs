//! The workbook part: sheet list, date system and the parts it relates to.

use std::io::BufRead;

use quick_xml::events::Event;

use crate::error::Error;
use crate::package::{
    HINT_MISSING_WORKBOOK, MAX_PART_BYTES, Package, hint_for_main_content_type, rel_type,
};
use crate::xml::{Ns, XmlReader, attr, is_true, prefixed_attr};

/// A worksheet as listed in the workbook.
#[derive(Clone, Debug)]
pub(crate) struct SheetEntry {
    pub(crate) name: String,
    pub(crate) visible: bool,
    /// Part name of the worksheet XML.
    pub(crate) part: String,
    /// Index among all `<sheet>` elements (the `localSheetId` of names).
    pub(crate) position: u32,
}

/// What the crate needs to know about a workbook package.
#[derive(Clone, Debug)]
pub(crate) struct BookInfo {
    /// The workbook part (normally `xl/workbook.xml`).
    pub(crate) part: String,
    /// Worksheets in workbook order (chartsheets, dialog and macro sheets
    /// are left out).
    pub(crate) sheets: Vec<SheetEntry>,
    pub(crate) date1904: bool,
    /// Whether the workbook uses the strict OOXML namespaces.
    pub(crate) strict: bool,
    pub(crate) styles_part: Option<String>,
    pub(crate) shared_strings_part: Option<String>,
    pub(crate) calc_chain_part: Option<String>,
}

impl BookInfo {
    pub(crate) fn read(package: &mut Package) -> Result<BookInfo, Error> {
        let root = package.relationships("")?;
        let Some(main) = root.iter().find(|r| r.kind == rel_type::OFFICE_DOCUMENT && !r.external)
        else {
            return Err(Error::NotXlsx { hint: HINT_MISSING_WORKBOOK });
        };
        let part = main.target.clone();
        if let Some(hint) = package.content_types.of(&part).and_then(hint_for_main_content_type) {
            return Err(Error::NotXlsx { hint });
        }
        if !package.contains(&part) {
            return Err(Error::NotXlsx { hint: HINT_MISSING_WORKBOOK });
        }
        let rels = package.relationships(&part)?;
        let parsed = package.read_part(&part, MAX_PART_BYTES, parse_workbook)?;
        let mut sheets = Vec::with_capacity(parsed.sheets.len());
        for ((name, visible, rel_id), position) in parsed.sheets.into_iter().zip(0u32..) {
            let Some(rel) = rels.iter().find(|r| r.id == rel_id && !r.external) else {
                return Err(Error::malformed(format!("sheet \"{name}\" has no part")));
            };
            if rel.kind != rel_type::WORKSHEET {
                continue;
            }
            sheets.push(SheetEntry { name, visible, part: rel.target.clone(), position });
        }
        let find = |kind: &str| {
            rels.iter().find(|r| r.kind == kind && !r.external).map(|r| r.target.clone())
        };
        Ok(BookInfo {
            part,
            sheets,
            date1904: parsed.date1904,
            strict: parsed.strict,
            styles_part: find(rel_type::STYLES).filter(|p| package.contains(p)),
            shared_strings_part: find(rel_type::SHARED_STRINGS).filter(|p| package.contains(p)),
            calc_chain_part: find(rel_type::CALC_CHAIN).filter(|p| package.contains(p)),
        })
    }

    pub(crate) fn sheet(&self, name: &str) -> Result<&SheetEntry, Error> {
        self.sheets
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| Error::SheetNotFound(name.to_owned()))
    }
}

struct ParsedWorkbook {
    sheets: Vec<(String, bool, String)>,
    date1904: bool,
    strict: bool,
}

fn parse_workbook(source: &mut dyn BufRead) -> Result<ParsedWorkbook, Error> {
    let mut parsed = ParsedWorkbook { sheets: Vec::new(), date1904: false, strict: false };
    let mut reader = XmlReader::new(source);
    loop {
        match reader.next()? {
            (ns, _, Event::Start(e) | Event::Empty(e)) if ns.is_sheet() => {
                if ns == Ns::Strict {
                    parsed.strict = true;
                }
                match e.local_name().as_ref() {
                    "workbookPr" => parsed.date1904 = is_true(attr(&e, "date1904")?.as_deref()),
                    "sheet" => {
                        let name = attr(&e, "name")?
                            .ok_or_else(|| Error::malformed("a sheet has no name"))?;
                        let state = attr(&e, "state")?;
                        let visible = !matches!(state.as_deref(), Some("hidden" | "veryHidden"));
                        let rel_id = prefixed_attr(&e, "id")?
                            .ok_or_else(|| Error::malformed("a sheet has no relationship"))?;
                        parsed.sheets.push((name, visible, rel_id));
                    }
                    _ => {}
                }
            }
            (_, _, Event::Eof) => return Ok(parsed),
            _ => {}
        }
    }
}
