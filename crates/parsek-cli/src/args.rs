//! Command-line parsing (hand-rolled: the grammar is small and fixed).
//!
//! Options may come before or after positional arguments, take their value
//! as `--name value` or `--name=value`, and `--` ends option parsing. Paths
//! are kept as `OsString`s, so non-UTF-8 file names work.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use parsek_core::Granularity;

/// A parsed invocation.
#[derive(Debug, PartialEq)]
pub(crate) enum Invocation {
    /// `--version`.
    Version,
    /// `--help`, `help [command]`, or `<command> --help`.
    Help(Option<Topic>),
    /// `models list`.
    ModelsList { json: bool },
    /// `models download <id>`.
    ModelsDownload { id: String },
    /// `models remove <id>`.
    ModelsRemove { id: String },
    /// `models add <url>`.
    ModelsAdd { url: String },
    /// `models path`.
    ModelsPath,
    /// `text <file.pdf>`.
    Text { pdf: PathBuf },
    /// `inspect <workbook> [--sheet NAME]`.
    Inspect { workbook: PathBuf, sheet: Option<String>, json: bool },
    /// `extract …`.
    Extract(Extract),
    /// `init <workbook>`.
    Init { workbook: PathBuf },
}

/// Arguments of `extract`.
#[derive(Debug, PartialEq)]
pub(crate) struct Extract {
    pub(crate) pdfs: Vec<PathBuf>,
    pub(crate) workbook: PathBuf,
    pub(crate) sheet: Option<String>,
    pub(crate) model: ModelChoice,
    pub(crate) granularity: Granularity,
    /// Whose ledger the workbook is; see `Settings::owner`.
    pub(crate) owner: Option<String>,
    pub(crate) dry_run: bool,
    pub(crate) force: bool,
    pub(crate) json: bool,
}

/// Which model `extract` runs.
#[derive(Debug, PartialEq)]
pub(crate) enum ModelChoice {
    /// An installed model of the store, by identifier.
    Id(String),
    /// A GGUF file anywhere on disk.
    File(PathBuf),
}

/// A help topic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Topic {
    Models,
    Text,
    Inspect,
    Extract,
    Init,
}

impl Topic {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "models" => Self::Models,
            "text" => Self::Text,
            "inspect" => Self::Inspect,
            "extract" => Self::Extract,
            "init" => Self::Init,
            _ => return None,
        })
    }
}

/// A usage error; the message is shown with a pointer to `--help`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UsageError(pub(crate) String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn usage(message: impl Into<String>) -> UsageError {
    UsageError(message.into())
}

/// Options a command accepts: `(name, takes_value)`.
type Spec = &'static [(&'static str, bool)];

/// Splits arguments into positionals and options per `spec`.
struct Parsed {
    positionals: Vec<OsString>,
    options: Vec<(&'static str, Option<OsString>)>,
}

impl Parsed {
    fn new(args: Vec<OsString>, spec: Spec) -> Result<Self, UsageError> {
        let mut positionals = Vec::new();
        let mut options = Vec::new();
        let mut args = args.into_iter();
        let mut only_positionals = false;
        while let Some(arg) = args.next() {
            let text = arg.to_str();
            if only_positionals || !text.is_some_and(|t| t.starts_with('-') && t.len() > 1) {
                positionals.push(arg);
                continue;
            }
            let text = text.unwrap_or_default();
            if text == "--" {
                only_positionals = true;
                continue;
            }
            let (name, inline) = match text.split_once('=') {
                Some((name, value)) => (name, Some(OsString::from(value))),
                None => (text, None),
            };
            let Some(&(known, takes_value)) = spec.iter().find(|(n, _)| *n == name) else {
                return Err(usage(format!("unknown option '{name}'")));
            };
            let value = match (takes_value, inline) {
                (true, Some(value)) => Some(value),
                (true, None) => {
                    Some(args.next().ok_or_else(|| usage(format!("'{known}' needs a value")))?)
                }
                (false, Some(_)) => return Err(usage(format!("'{known}' takes no value"))),
                (false, None) => None,
            };
            if options.iter().any(|(n, _)| *n == known) {
                return Err(usage(format!("'{known}' is given more than once")));
            }
            options.push((known, value));
        }
        Ok(Self { positionals, options })
    }

    fn flag(&self, name: &str) -> bool {
        self.options.iter().any(|(n, _)| *n == name)
    }

    fn value(&self, name: &str) -> Option<&OsString> {
        self.options.iter().find(|(n, _)| *n == name).and_then(|(_, v)| v.as_ref())
    }

    fn text(&self, name: &str) -> Result<Option<String>, UsageError> {
        self.value(name)
            .map(|v| {
                v.to_str()
                    .map(str::to_owned)
                    .ok_or_else(|| usage(format!("'{name}' must be valid UTF-8")))
            })
            .transpose()
    }

    /// Exactly `N` positionals named `names`.
    fn exactly<const N: usize>(&self, names: [&str; N]) -> Result<[OsString; N], UsageError> {
        match <[OsString; N]>::try_from(self.positionals.clone()) {
            Ok(values) => Ok(values),
            Err(given) if given.len() < N => {
                Err(usage(format!("missing argument <{}>", names[given.len()])))
            }
            Err(given) => {
                Err(usage(format!("unexpected argument '{}'", given[N].to_string_lossy())))
            }
        }
    }
}

fn utf8(value: OsString, what: &str) -> Result<String, UsageError> {
    value.into_string().map_err(|_| usage(format!("<{what}> must be valid UTF-8")))
}

const HELP: (&str, bool) = ("--help", false);
const JSON: (&str, bool) = ("--json", false);

/// Parses the arguments after the program name.
pub(crate) fn parse(args: Vec<OsString>) -> Result<Invocation, UsageError> {
    let mut args = args.into_iter();
    let Some(first) = args.next() else { return Ok(Invocation::Help(None)) };
    let rest: Vec<OsString> = args.collect();
    let command = first.to_str().ok_or_else(|| usage("unknown command"))?;
    match command {
        "--version" | "-V" => {
            no_more(&rest)?;
            Ok(Invocation::Version)
        }
        "--help" | "-h" => {
            no_more(&rest)?;
            Ok(Invocation::Help(None))
        }
        "help" => {
            let parsed = Parsed::new(rest, &[])?;
            match parsed.positionals.as_slice() {
                [] => Ok(Invocation::Help(None)),
                [topic] => topic
                    .to_str()
                    .and_then(Topic::parse)
                    .map(|t| Invocation::Help(Some(t)))
                    .ok_or_else(|| usage(format!("no help for '{}'", topic.to_string_lossy()))),
                [_, extra, ..] => {
                    Err(usage(format!("unexpected argument '{}'", extra.to_string_lossy())))
                }
            }
        }
        "models" => models(rest),
        "text" => {
            let parsed = Parsed::new(rest, &[HELP])?;
            if parsed.flag("--help") {
                return Ok(Invocation::Help(Some(Topic::Text)));
            }
            let [pdf] = parsed.exactly(["file.pdf"])?;
            Ok(Invocation::Text { pdf: pdf.into() })
        }
        "inspect" => {
            let parsed = Parsed::new(rest, &[HELP, JSON, ("--sheet", true)])?;
            if parsed.flag("--help") {
                return Ok(Invocation::Help(Some(Topic::Inspect)));
            }
            let [workbook] = parsed.exactly(["workbook.xlsx"])?;
            Ok(Invocation::Inspect {
                workbook: workbook.into(),
                sheet: parsed.text("--sheet")?,
                json: parsed.flag("--json"),
            })
        }
        "extract" => extract(rest),
        "init" => {
            let parsed = Parsed::new(rest, &[HELP])?;
            if parsed.flag("--help") {
                return Ok(Invocation::Help(Some(Topic::Init)));
            }
            let [workbook] = parsed.exactly(["new-workbook.xlsx"])?;
            Ok(Invocation::Init { workbook: workbook.into() })
        }
        other if other.starts_with('-') => Err(usage(format!("unknown option '{other}'"))),
        other => Err(usage(format!("unknown command '{other}'"))),
    }
}

fn no_more(rest: &[OsString]) -> Result<(), UsageError> {
    match rest.first() {
        Some(extra) => Err(usage(format!("unexpected argument '{}'", extra.to_string_lossy()))),
        None => Ok(()),
    }
}

fn models(rest: Vec<OsString>) -> Result<Invocation, UsageError> {
    let parsed = Parsed::new(rest, &[HELP, JSON])?;
    if parsed.flag("--help") {
        return Ok(Invocation::Help(Some(Topic::Models)));
    }
    let json = parsed.flag("--json");
    let mut positionals = parsed.positionals.into_iter();
    let action = positionals.next().map(|a| utf8(a, "action")).transpose()?;
    let rest: Vec<OsString> = positionals.collect();
    let one = |what: &str| -> Result<String, UsageError> {
        match rest.as_slice() {
            [value] => utf8(value.clone(), what),
            [] => Err(usage(format!("missing argument <{what}>"))),
            [_, extra, ..] => {
                Err(usage(format!("unexpected argument '{}'", extra.to_string_lossy())))
            }
        }
    };
    let invocation = match action.as_deref() {
        None | Some("list") => {
            no_more(&rest)?;
            return Ok(Invocation::ModelsList { json });
        }
        Some("download") => Invocation::ModelsDownload { id: one("id")? },
        Some("remove") => Invocation::ModelsRemove { id: one("id")? },
        Some("add") => Invocation::ModelsAdd { url: one("url")? },
        Some("path") => {
            no_more(&rest)?;
            Invocation::ModelsPath
        }
        Some(other) => return Err(usage(format!("unknown models action '{other}'"))),
    };
    if json {
        return Err(usage("'--json' is only supported by 'models list'"));
    }
    Ok(invocation)
}

fn extract(rest: Vec<OsString>) -> Result<Invocation, UsageError> {
    let parsed = Parsed::new(
        rest,
        &[
            HELP,
            JSON,
            ("--workbook", true),
            ("--sheet", true),
            ("--model", true),
            ("--model-file", true),
            ("--granularity", true),
            ("--owner", true),
            ("--dry-run", false),
            ("--force", false),
        ],
    )?;
    if parsed.flag("--help") {
        return Ok(Invocation::Help(Some(Topic::Extract)));
    }
    if parsed.positionals.is_empty() {
        return Err(usage("missing argument <file.pdf>"));
    }
    let workbook =
        parsed.value("--workbook").cloned().ok_or_else(|| usage("'--workbook' is required"))?;
    let model = match (parsed.text("--model")?, parsed.value("--model-file")) {
        (Some(id), None) => ModelChoice::Id(id),
        (None, Some(file)) => ModelChoice::File(file.into()),
        (None, None) => return Err(usage("one of '--model' or '--model-file' is required")),
        (Some(_), Some(_)) => {
            return Err(usage("'--model' and '--model-file' cannot be used together"));
        }
    };
    let granularity = match parsed.text("--granularity")?.as_deref() {
        None | Some("auto") => Granularity::Auto,
        Some("document") => Granularity::PerDocument,
        Some("line-items") => Granularity::PerLineItem,
        Some(other) => {
            return Err(usage(format!(
                "unknown granularity '{other}' (expected auto, document or line-items)"
            )));
        }
    };
    Ok(Invocation::Extract(Extract {
        pdfs: parsed.positionals.iter().map(PathBuf::from).collect(),
        workbook: workbook.into(),
        sheet: parsed.text("--sheet")?,
        model,
        granularity,
        owner: parsed.text("--owner")?.map(|o| o.trim().to_owned()).filter(|o| !o.is_empty()),
        dry_run: parsed.flag("--dry-run"),
        force: parsed.flag("--force"),
        json: parsed.flag("--json"),
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;

    fn run(line: &str) -> Result<Invocation, UsageError> {
        parse(line.split_whitespace().map(OsString::from).collect())
    }

    fn err(line: &str) -> String {
        run(line).unwrap_err().0
    }

    #[test]
    fn global_forms() {
        assert_eq!(run("").unwrap(), Invocation::Help(None));
        assert_eq!(run("--version").unwrap(), Invocation::Version);
        assert_eq!(run("-V").unwrap(), Invocation::Version);
        assert_eq!(run("--help").unwrap(), Invocation::Help(None));
        assert_eq!(run("help").unwrap(), Invocation::Help(None));
        assert_eq!(run("help extract").unwrap(), Invocation::Help(Some(Topic::Extract)));
        assert_eq!(run("inspect --help").unwrap(), Invocation::Help(Some(Topic::Inspect)));
        assert_eq!(err("help nope"), "no help for 'nope'");
        assert_eq!(err("--version x"), "unexpected argument 'x'");
        assert_eq!(err("frobnicate"), "unknown command 'frobnicate'");
        assert_eq!(err("--frob"), "unknown option '--frob'");
    }

    #[test]
    fn models_actions() {
        let table = [
            ("models", Invocation::ModelsList { json: false }),
            ("models list --json", Invocation::ModelsList { json: true }),
            ("models --json", Invocation::ModelsList { json: true }),
            ("models download qwen", Invocation::ModelsDownload { id: "qwen".into() }),
            ("models remove qwen", Invocation::ModelsRemove { id: "qwen".into() }),
            (
                "models add https://x/y.gguf",
                Invocation::ModelsAdd { url: "https://x/y.gguf".into() },
            ),
            ("models path", Invocation::ModelsPath),
        ];
        for (line, expected) in table {
            assert_eq!(run(line).unwrap(), expected, "{line}");
        }
        assert_eq!(err("models download"), "missing argument <id>");
        assert_eq!(err("models download a b"), "unexpected argument 'b'");
        assert_eq!(err("models fly"), "unknown models action 'fly'");
        assert_eq!(err("models path --json"), "'--json' is only supported by 'models list'");
    }

    #[test]
    fn single_file_commands() {
        assert_eq!(run("text a.pdf").unwrap(), Invocation::Text { pdf: "a.pdf".into() });
        assert_eq!(err("text"), "missing argument <file.pdf>");
        assert_eq!(err("text a b"), "unexpected argument 'b'");
        assert_eq!(
            run("inspect b.xlsx --sheet=Q1 --json").unwrap(),
            Invocation::Inspect { workbook: "b.xlsx".into(), sheet: Some("Q1".into()), json: true }
        );
        assert_eq!(
            run("inspect --sheet Q1 b.xlsx").unwrap(),
            Invocation::Inspect {
                workbook: "b.xlsx".into(),
                sheet: Some("Q1".into()),
                json: false
            }
        );
        assert_eq!(err("inspect b.xlsx --sheet"), "'--sheet' needs a value");
        assert_eq!(err("inspect b.xlsx --json=1"), "'--json' takes no value");
        assert_eq!(err("inspect b.xlsx --json --json"), "'--json' is given more than once");
        assert_eq!(run("init new.xlsx").unwrap(), Invocation::Init { workbook: "new.xlsx".into() });
        assert_eq!(run("text -- -odd.pdf").unwrap(), Invocation::Text { pdf: "-odd.pdf".into() });
    }

    #[test]
    fn extract_arguments() {
        let parsed = run("extract a.pdf b.pdf --workbook w.xlsx --model qwen --dry-run").unwrap();
        assert_eq!(
            parsed,
            Invocation::Extract(Extract {
                pdfs: vec!["a.pdf".into(), "b.pdf".into()],
                workbook: "w.xlsx".into(),
                sheet: None,
                model: ModelChoice::Id("qwen".into()),
                granularity: Granularity::Auto,
                owner: None,
                dry_run: true,
                force: false,
                json: false,
            })
        );
        let Invocation::Extract(e) =
            run("extract --model-file m.gguf --granularity line-items --force --json --sheet S \
             --workbook=w.xlsx a.pdf")
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(e.model, ModelChoice::File("m.gguf".into()));
        assert_eq!(e.granularity, Granularity::PerLineItem);
        assert!(e.force && e.json && !e.dry_run);
        assert_eq!(e.sheet.as_deref(), Some("S"));
        assert_eq!(e.owner, None);

        // Values with spaces arrive as one argument from the shell.
        let mut args: Vec<OsString> = "extract a.pdf --workbook w.xlsx --model m --owner"
            .split(' ')
            .map(OsString::from)
            .collect();
        args.push(" Anka Lojistik A.Ş. ".into());
        let Invocation::Extract(e) = parse(args).unwrap() else { panic!() };
        assert_eq!(e.owner.as_deref(), Some("Anka Lojistik A.Ş."));
        let Invocation::Extract(e) =
            run("extract a.pdf --workbook w.xlsx --model m --owner=Acme").unwrap()
        else {
            panic!()
        };
        assert_eq!(e.owner.as_deref(), Some("Acme"));
        let mut blank: Vec<OsString> = "extract a.pdf --workbook w.xlsx --model m --owner"
            .split(' ')
            .map(OsString::from)
            .collect();
        blank.push("  ".into());
        let Invocation::Extract(e) = parse(blank).unwrap() else { panic!() };
        assert_eq!(e.owner, None, "a blank owner is no owner");
        assert_eq!(err("extract a.pdf --workbook w --model m --owner"), "'--owner' needs a value");

        assert_eq!(err("extract --workbook w.xlsx --model m"), "missing argument <file.pdf>");
        assert_eq!(err("extract a.pdf --model m"), "'--workbook' is required");
        assert_eq!(
            err("extract a.pdf --workbook w.xlsx"),
            "one of '--model' or '--model-file' is required"
        );
        assert_eq!(
            err("extract a.pdf --workbook w --model m --model-file f"),
            "'--model' and '--model-file' cannot be used together"
        );
        assert_eq!(
            err("extract a.pdf --workbook w --model m --granularity rows"),
            "unknown granularity 'rows' (expected auto, document or line-items)"
        );
        assert_eq!(
            err("extract a.pdf --workbook w --model m --verbose"),
            "unknown option '--verbose'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_are_kept() {
        use std::os::unix::ffi::OsStringExt;
        let name = OsString::from_vec(b"caf\xe9.pdf".to_vec());
        let parsed = parse(vec!["text".into(), name.clone()]).unwrap();
        assert_eq!(parsed, Invocation::Text { pdf: PathBuf::from(name) });
    }
}
