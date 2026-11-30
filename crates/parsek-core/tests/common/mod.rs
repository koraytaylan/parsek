//! Shared helpers for the integration tests: temporary directories, a tiny
//! PDF writer, a scripted model engine and an event recorder.

#![allow(
    dead_code,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::missing_panics_doc,
    reason = "test helpers; each test binary uses a subset"
)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use parsek_core::{
    Event, JobId, JobView, Notice, RuntimeState, Service, ServiceConfig, Settings, WorkbookState,
};
use parsek_extract::{GenerateRequest, Generated, Generator, GeneratorError};
use parsek_models::{ModelSpec, Phase, Progress, Store};

/// How long a test waits for an expected event before failing.
pub const TIMEOUT: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// A fresh directory under the system temporary directory, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("parsek-core-it-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes a one-page PDF showing `lines` in Helvetica, top to bottom.
pub fn write_pdf(path: &Path, lines: &[&str]) {
    let mut content = String::new();
    for (i, line) in lines.iter().enumerate() {
        let escaped = line.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        let y = 780 - 18 * i;
        writeln!(content, "BT /F1 11 Tf 50 {y} Td ({escaped}) Tj ET").unwrap();
    }
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R \
         >> >> /Contents 5 0 R >>"
            .to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_owned(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
    ];
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        writeln!(out, "{} 0 obj\n{body}\nendobj", i + 1).unwrap();
    }
    let xref = out.len();
    writeln!(out, "xref\n0 {}\n0000000000 65535 f ", objects.len() + 1).unwrap();
    for offset in offsets {
        writeln!(out, "{offset:010} 00000 n ").unwrap();
    }
    write!(
        out,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    )
    .unwrap();
    std::fs::write(path, out).unwrap();
}

/// The text of the standard test invoice; every value of [`INVOICE_JSON`] is printed in it.
pub const INVOICE_LINES: &[&str] = &[
    "Acme Supplies Ltd",
    "Invoice No: INV-2026-001",
    "Date: 2026-01-31",
    "Office chairs and desks",
    "Total: 1234.50 EUR",
];

/// The headers of the standard test workbook.
pub const HEADERS: &[&str] = &["Date", "Invoice No", "Vendor", "Total"];

/// A model answer for [`INVOICE_LINES`] under [`HEADERS`].
pub const INVOICE_JSON: &str = r#"{"rows":[{"Date":"2026-01-31","Invoice No":"INV-2026-001","Vendor":"Acme Supplies Ltd","Total":1234.5}]}"#;

// ---------------------------------------------------------------------------
// Scripted model
// ---------------------------------------------------------------------------

/// What the scripted generator answers for one request.
pub type Reply = Arc<dyn Fn(&GenerateRequest<'_>) -> Answer + Send + Sync>;

/// One scripted answer.
#[derive(Clone, Debug)]
pub enum Answer {
    /// Stream this text and finish.
    Text(String),
    /// Stream a little text, then wait until cancelled.
    Hang,
    /// Panic inside the generator.
    Panic,
}

/// Counters and switches shared between a test and its engine.
#[derive(Default)]
pub struct EngineProbe {
    /// Number of successful loads.
    pub loads: AtomicUsize,
    /// Number of generators dropped.
    pub drops: AtomicUsize,
    /// Set when a generator was dropped on a thread other than the inference worker.
    pub dropped_elsewhere: AtomicBool,
    /// While set, loading blocks (see [`EngineProbe::release`]).
    pub hold_loads: Mutex<bool>,
    pub released: Condvar,
    /// Loading fails with this message, when set.
    pub fail_load: Mutex<Option<String>>,
}

impl EngineProbe {
    pub fn hold(&self) {
        *self.hold_loads.lock().unwrap() = true;
    }

    pub fn release(&self) {
        *self.hold_loads.lock().unwrap() = false;
        self.released.notify_all();
    }
}

struct Scripted {
    reply: Reply,
    probe: Arc<EngineProbe>,
}

impl Drop for Scripted {
    fn drop(&mut self) {
        self.probe.drops.fetch_add(1, Ordering::SeqCst);
        if std::thread::current().name() != Some("parsek-inference") {
            self.probe.dropped_elsewhere.store(true, Ordering::SeqCst);
        }
    }
}

impl Generator for Scripted {
    fn context_tokens(&self) -> usize {
        8192
    }

    fn prompt_tokens(&mut self, system: &str, user: &str) -> Result<usize, GeneratorError> {
        Ok((system.len() + user.len()) / 4)
    }

    fn generate(
        &mut self,
        request: &GenerateRequest<'_>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<Generated, GeneratorError> {
        match (self.reply)(request) {
            Answer::Text(text) => {
                on_text(&text);
                Ok(Generated { text, truncated: false })
            }
            Answer::Hang => {
                on_text("{\"rows\":[");
                // A fake model polls its flag like the real one does between tokens.
                while !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(GeneratorError::Cancelled)
            }
            Answer::Panic => panic!("scripted generator panic"),
        }
    }
}

/// An engine closure for [`Service::start_with_engine`].
pub fn engine(
    reply: Reply,
    probe: Arc<EngineProbe>,
) -> impl Fn(&Path) -> Result<Box<dyn Generator + Send>, String> + Send + 'static {
    move |_path: &Path| {
        let mut held = probe.hold_loads.lock().unwrap();
        while *held {
            held = probe.released.wait(held).unwrap();
        }
        drop(held);
        if let Some(message) = probe.fail_load.lock().unwrap().clone() {
            return Err(message);
        }
        probe.loads.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Scripted { reply: Arc::clone(&reply), probe: Arc::clone(&probe) }))
    }
}

/// A reply that always answers `text`.
pub fn always(text: &str) -> Reply {
    let text = text.to_owned();
    Arc::new(move |_| Answer::Text(text.clone()))
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// Records every event and lets tests wait for conditions without polling.
#[derive(Default)]
pub struct Recorder {
    events: Mutex<Vec<Event>>,
    changed: Condvar,
}

impl Recorder {
    pub fn push(&self, event: Event) {
        self.events.lock().unwrap().push(event);
        self.changed.notify_all();
    }

    pub fn all(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }

    /// Waits until `check` returns `Some` for the recorded events.
    pub fn wait<T>(&self, what: &str, check: impl Fn(&[Event]) -> Option<T>) -> T {
        self.wait_within(TIMEOUT, what, check)
    }

    /// [`Recorder::wait`] with an explicit time limit.
    pub fn wait_within<T>(
        &self,
        timeout: Duration,
        what: &str,
        check: impl Fn(&[Event]) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + timeout;
        let mut events = self.events.lock().unwrap();
        loop {
            if let Some(found) = check(&events) {
                return found;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}; events: {:#?}", *events);
            events = self.changed.wait_timeout(events, left).unwrap().0;
        }
    }

    /// Waits until the latest view of job `id` satisfies `check`.
    pub fn job_where(&self, id: JobId, what: &str, check: impl Fn(&JobView) -> bool) -> JobView {
        self.wait(what, |events| latest_job(events, id).filter(|j| check(j)))
    }

    /// Waits for the first job with this file name and returns its id.
    pub fn job_id(&self, file: &str) -> JobId {
        self.wait(&format!("a job for {file}"), |events| {
            events.iter().find_map(|e| match e {
                Event::Job(j) if j.source.file_name().is_some_and(|n| n == file) => Some(j.id),
                _ => None,
            })
        })
    }

    pub fn workbook_where(
        &self,
        what: &str,
        check: impl Fn(&WorkbookState) -> bool,
    ) -> WorkbookState {
        self.wait(what, |events| {
            events
                .iter()
                .rev()
                .find_map(|e| match e {
                    Event::Workbook(w) => Some(w.clone()),
                    _ => None,
                })
                .filter(|w| check(w))
        })
    }

    pub fn settings(&self) -> Settings {
        self.wait("settings", |events| {
            events.iter().rev().find_map(|e| match e {
                Event::Settings(s) => Some(s.clone()),
                _ => None,
            })
        })
    }

    pub fn notice_containing(&self, text: &str) -> Notice {
        self.wait(&format!("a notice containing {text:?}"), |events| {
            events.iter().find_map(|e| match e {
                Event::Notice(n) if n.message.contains(text) => Some(n.clone()),
                _ => None,
            })
        })
    }

    pub fn runtime_states(&self) -> Vec<RuntimeState> {
        self.all()
            .into_iter()
            .filter_map(|e| match e {
                Event::Runtime(r) => Some(r),
                _ => None,
            })
            .collect()
    }
}

pub fn latest_job(events: &[Event], id: JobId) -> Option<JobView> {
    events.iter().rev().find_map(|e| match e {
        Event::Job(j) if j.id == id => Some(j.clone()),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Identifier of the fake model [`install_fake_model`] registers.
pub const MODEL_ID: &str = "test-model";

/// Service directories inside `root`.
pub fn config(root: &Path) -> ServiceConfig {
    ServiceConfig {
        data_dir: root.join("data"),
        config_dir: root.join("config"),
        log_dir: root.join("logs"),
    }
}

/// Registers a custom model whose (tiny) file is already installed.
pub fn install_fake_model(config: &ServiceConfig) {
    install_model_file(config, MODEL_ID, b"GGUF\0\0\0\0", None);
}

/// Registers custom model `id` of `bytes`, or links `real` into the store.
pub fn install_model_file(config: &ServiceConfig, id: &str, bytes: &[u8], real: Option<&Path>) {
    let dir = config.data_dir.join("models");
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join(format!("{id}.gguf"));
    let size = if let Some(real) = real {
        if std::fs::hard_link(real, &target).is_err() {
            std::fs::copy(real, &target).unwrap();
        }
        std::fs::metadata(real).unwrap().len()
    } else {
        std::fs::write(&target, bytes).unwrap();
        bytes.len() as u64
    };
    let json = format!(
        r#"{{"models":[{{"id":"{id}","name":"Test Model","description":"A test model.","parameters":"1B","quantization":"Q8_0","size_bytes":{size},"sha256":null,"url":"https://example.com/{id}.gguf","license":"MIT","homepage":"https://example.com","context_tokens":0,"custom":true}}]}}"#
    );
    std::fs::write(dir.join("custom.json"), json).unwrap();
}

/// A running service with a scripted engine and a recorder.
pub struct Harness {
    // Dropped first: the service must stop before its directory is deleted.
    pub service: Option<Service>,
    pub dir: TempDir,
    pub config: ServiceConfig,
    pub events: Arc<Recorder>,
    pub probe: Arc<EngineProbe>,
}

impl Harness {
    /// A service over a fresh directory with the fake model installed (not selected).
    pub fn new(label: &str, reply: Reply) -> Self {
        let dir = TempDir::new(label);
        let config = config(dir.path());
        install_fake_model(&config);
        Self::start_in(dir, config, reply)
    }

    pub fn start_in(dir: TempDir, config: ServiceConfig, reply: Reply) -> Self {
        Self::start_with(dir, config, reply, Arc::new(DownloadScript::default()))
    }

    /// Like [`Harness::start_in`], with downloads scripted by `downloads`.
    pub fn start_with(
        dir: TempDir,
        config: ServiceConfig,
        reply: Reply,
        downloads: Arc<DownloadScript>,
    ) -> Self {
        let events = Arc::new(Recorder::default());
        let probe = Arc::new(EngineProbe::default());
        let sink_events = Arc::clone(&events);
        let service = Service::start_with_hooks(
            config.clone(),
            move |event| sink_events.push(event),
            engine(reply, Arc::clone(&probe)),
            move |store: &Store,
                  spec: &ModelSpec,
                  cancel: &AtomicBool,
                  progress: &mut dyn FnMut(Progress)| {
                downloads.run(store, spec, cancel, progress)
            },
            Duration::from_secs(600),
        )
        .unwrap();
        Self { service: Some(service), dir, config, events, probe }
    }

    pub fn send(&self, command: parsek_core::Command) {
        self.service.as_ref().unwrap().send(command);
    }

    /// Returns once every command sent before has been handled: commands are
    /// processed in order, and the theme flip below is observable.
    pub fn barrier(&self) {
        use parsek_core::ThemeMode;
        let next = match self.events.settings().theme {
            ThemeMode::Dark => ThemeMode::Light,
            _ => ThemeMode::Dark,
        };
        self.send(parsek_core::Command::SetTheme(next));
        self.events.wait("the barrier", |events| {
            let latest = events.iter().rev().find_map(|e| match e {
                Event::Settings(s) => Some(s.theme),
                _ => None,
            });
            (latest == Some(next)).then_some(())
        });
    }

    /// Stops the service and returns the directory for a restart.
    pub fn stop(mut self) -> (TempDir, ServiceConfig) {
        self.service.take();
        let Self { dir, config, .. } = self;
        (dir, config)
    }

    /// A workbook with [`HEADERS`] in the test directory.
    pub fn workbook(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        parsek_xlsx::Workbook::create(&path, "Invoices", HEADERS).unwrap();
        path
    }

    /// The standard invoice PDF in the test directory.
    pub fn invoice(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        write_pdf(&path, INVOICE_LINES);
        path
    }

    /// Selects the fake model and opens `workbook`, waiting until it is usable.
    pub fn ready(&self, workbook: &Path) {
        self.send(parsek_core::Command::SelectModel(parsek_core::ModelId::new(MODEL_ID)));
        self.send(parsek_core::Command::OpenWorkbook(workbook.to_path_buf()));
        self.events.workbook_where(
            "the workbook to open",
            |w| matches!(w, WorkbookState::Open(v) if v.path == workbook && v.target.is_ok()),
        );
    }
}

// ---------------------------------------------------------------------------
// A workbook with an empty sheet
// ---------------------------------------------------------------------------

/// Writes a minimal XLSX package whose only sheet, `Sheet1`, has no cells —
/// something `Workbook::create` cannot produce. Entries are stored
/// uncompressed, so no compression library is needed.
pub fn write_empty_sheet_workbook(path: &Path) {
    const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const PKG: &str = "http://schemas.openxmlformats.org/package/2006";
    let entries: [(&str, String); 6] = [
        (
            "[Content_Types].xml",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="{PKG}/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#
            ),
        ),
        (
            "_rels/.rels",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{PKG}/relationships"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
            ),
        ),
        (
            "xl/workbook.xml",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="{MAIN}" xmlns:r="{REL}"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#
            ),
        ),
        (
            "xl/_rels/workbook.xml.rels",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{PKG}/relationships"><Relationship Id="rId1" Type="{REL}/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="{REL}/styles" Target="styles.xml"/></Relationships>"#
            ),
        ),
        (
            "xl/worksheets/sheet1.xml",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="{MAIN}"><sheetData/></worksheet>"#
            ),
        ),
        (
            "xl/styles.xml",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><styleSheet xmlns="{MAIN}"><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#
            ),
        ),
    ];
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, body) in &entries {
        let (name, body) = (name.as_bytes(), body.as_bytes());
        let crc = crc32(body);
        let offset = u32::try_from(out.len()).unwrap();
        let size = u32::try_from(body.len()).unwrap();
        let name_len = u16::try_from(name.len()).unwrap();
        // Local file header: version 20, no flags, stored, no timestamp.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]);
        for v in [crc, size, size] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(body);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]);
        for v in [crc, size, size] {
            central.extend_from_slice(&v.to_le_bytes());
        }
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }
    let central_offset = u32::try_from(out.len()).unwrap();
    let central_size = u32::try_from(central.len()).unwrap();
    out.extend_from_slice(&central);
    let count = u16::try_from(entries.len()).unwrap();
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    std::fs::write(path, out).unwrap();
}

/// CRC-32 (IEEE), bitwise: fixtures are tiny.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

// ---------------------------------------------------------------------------
// Scripted downloads
// ---------------------------------------------------------------------------

/// How the next scripted downloads end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DownloadPlan {
    /// Report progress in a few steps, then install the file.
    #[default]
    Succeed,
    /// Report one step of progress, then fail with this message.
    Fail(String),
    /// Report one step of progress, then wait until cancelled.
    Hang,
}

/// A download stand-in: never touches the network.
#[derive(Default)]
pub struct DownloadScript {
    pub plan: Mutex<DownloadPlan>,
    /// Identifiers of every download started, in order.
    pub started: Mutex<Vec<String>>,
    /// Notified whenever `started` grows.
    start_signal: Condvar,
}

impl DownloadScript {
    pub fn set(&self, plan: DownloadPlan) {
        *self.plan.lock().unwrap() = plan;
    }

    pub fn started(&self) -> Vec<String> {
        self.started.lock().unwrap().clone()
    }

    /// [`Self::started`] once it has at least `count` entries. The service
    /// reports a download as running before its thread has called the script,
    /// so an event alone does not guarantee an entry. Gives up after
    /// [`TIMEOUT`], so that a download which never starts fails the test
    /// instead of hanging it.
    pub fn wait_started(&self, count: usize) -> Vec<String> {
        let started = self.started.lock().unwrap();
        let (started, _) = self
            .start_signal
            .wait_timeout_while(started, TIMEOUT, |started| started.len() < count)
            .unwrap();
        started.clone()
    }

    fn run(
        &self,
        store: &Store,
        spec: &ModelSpec,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<(), parsek_models::Error> {
        // Read the plan first: once the start is visible, a test may change it.
        let plan = self.plan.lock().unwrap().clone();
        self.started.lock().unwrap().push(spec.id.clone());
        self.start_signal.notify_all();
        let total = spec.size_bytes;
        let step = |received| Progress {
            received_bytes: received,
            total_bytes: total,
            phase: Phase::Downloading,
        };
        progress(step(total / 2));
        match plan {
            DownloadPlan::Succeed => {
                progress(step(total));
                progress(Progress {
                    received_bytes: total,
                    total_bytes: total,
                    phase: Phase::Verifying,
                });
                let bytes = vec![0u8; usize::try_from(total).unwrap()];
                std::fs::write(store.path(spec), bytes).unwrap();
                Ok(())
            }
            DownloadPlan::Fail(message) => Err(parsek_models::Error::InvalidUrl(message)),
            DownloadPlan::Hang => {
                while !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(parsek_models::Error::Cancelled)
            }
        }
    }
}

/// Identifier of the not-installed model [`register_remote_model`] adds.
pub const REMOTE_ID: &str = "remote-model";

/// Registers [`MODEL_ID`] (installed) and [`REMOTE_ID`] (not installed).
pub fn register_remote_model(config: &ServiceConfig) {
    install_fake_model(config);
    let dir = config.data_dir.join("models");
    let entry = |id: &str, name: &str, size: u64| {
        format!(
            r#"{{"id":"{id}","name":"{name}","description":"A test model.","parameters":"1B","quantization":"Q8_0","size_bytes":{size},"sha256":null,"url":"https://example.com/{id}.gguf","license":"MIT","homepage":"https://example.com","context_tokens":0,"custom":true}}"#
        )
    };
    let json = format!(
        r#"{{"models":[{},{}]}}"#,
        entry(MODEL_ID, "Test Model", 8),
        entry(REMOTE_ID, "Remote Model", 3 * 1024 * 1024)
    );
    std::fs::write(dir.join("custom.json"), json).unwrap();
}
