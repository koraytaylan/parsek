//! A content-stream interpreter that records where text is drawn.
//!
//! Only the state that affects text placement is tracked: the current
//! transformation matrix, the text and line matrices, and the text state
//! parameters (font, size, character/word spacing, horizontal scaling,
//! leading, rise). Paths, colours and images are skipped without decoding.
//! Form `XObjects` are executed recursively (depth-limited, cycle-checked), and
//! the appearance streams of form-field and free-text annotations are run
//! after the page so that filled-in PDF forms yield their values.
//!
//! Text drawn in rendering mode 3 (invisible) is kept on purpose: it is the
//! OCR layer of scanned-and-recognised invoices, often the only text such a
//! document has.
//!
//! Each glyph becomes a [`Glyph`] in device space (page rotation applied,
//! y pointing down) whose text lives in one shared page buffer, so recording
//! a glyph does not allocate. Glyphs remember which text-showing operation
//! drew them (their *run*), so that layout can keep the stream order of a
//! run even where tight tracking makes glyphs overlap.
//!
//! # Budgets
//!
//! All work is metered in *work units*: one per operator, one per element
//! of a `TJ` array and one per byte of every shown string (so one per glyph
//! at least). The cancellation flag is polled every [`CANCEL_POLL_INTERVAL`]
//! units of that same counter — also inside a single huge `TJ` array or
//! string. Budgets apply per page and, more importantly, per document,
//! because a small file can reuse one heavy content stream or form on every
//! page:
//!
//! | Budget | Per page | Per document |
//! |---|---|---|
//! | work units | [`MAX_PAGE_WORK`] | [`MAX_DOCUMENT_WORK`] |
//! | recorded glyphs | [`MAX_PAGE_GLYPHS`] | [`MAX_DOCUMENT_GLYPHS`] |
//! | decoded content bytes | [`MAX_PAGE_DECODED`] | [`MAX_DOCUMENT_DECODED`] |
//! | form `XObject` invocations | — | [`MAX_DOCUMENT_FORMS`] |
//!
//! Measured on an Apple-silicon laptop (release build), the costliest work
//! unit is an element of a `TJ` array of numbers: about 30 million per
//! second, so the document budget stops a hostile file after roughly 1.3 s
//! (40 million cheap `q Q` operators take 0.4 s; 3.75 million recorded and
//! laid-out glyphs 0.3 s; decoding is bounded separately and runs at a few
//! hundred MB/s). A dense real document — the 15-page macOS licence
//! agreement — needs about 7 000 work units and 4 000 glyphs per page, so a
//! 200-page text-heavy document uses under 4 % of the work budget and about
//! 20 % of the glyph budget.
//!
//! Exhausting a budget is an error ([`Stop::Exhausted`]), not a silent
//! truncation: partially extracted ledger data is worse than none.
//! Decoded form `XObject`s are cached per page, so a form drawn many times is
//! decoded once.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use hayro_syntax::content::{Instruction, UntypedIter};
use hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier, Rect, Stream};
use hayro_syntax::page::{Page, Resources};

use crate::decode::{MAX_DECODED_STREAM, decode_stream};
use crate::filters::Failure;
use crate::font::Font;

/// Work units per page, including forms and annotations.
pub(crate) const MAX_PAGE_WORK: usize = 15_000_000;
/// Work units per document.
pub(crate) const MAX_DOCUMENT_WORK: usize = 40_000_000;
/// Glyphs recorded per page.
pub(crate) const MAX_PAGE_GLYPHS: usize = 500_000;
/// Glyphs recorded per document.
pub(crate) const MAX_DOCUMENT_GLYPHS: usize = 4_000_000;
/// Decoded content bytes per page.
pub(crate) const MAX_PAGE_DECODED: usize = 96 * 1024 * 1024;
/// Decoded content bytes per document.
pub(crate) const MAX_DOCUMENT_DECODED: usize = 256 * 1024 * 1024;
/// Form `XObject` invocations per document.
pub(crate) const MAX_DOCUMENT_FORMS: usize = 100_000;
/// Nesting depth of form `XObjects`.
const MAX_FORM_DEPTH: usize = 12;
/// Depth of the `q`/`Q` graphics-state stack.
const MAX_STATE_DEPTH: usize = 256;
/// Work units charged for resolving a resource name.
const LOOKUP_WORK: usize = 256;
/// Work units charged for loading a font.
const FONT_LOAD_WORK: usize = 1024;
/// Fonts kept in the per-document cache.
const MAX_CACHED_FONTS: usize = 4096;
/// Work units between two polls of the cancellation flag.
pub(crate) const CANCEL_POLL_INTERVAL: usize = 4096;

/// A glyph placed on the page, in device space (y down, page rotation
/// applied, origin at the top-left corner of the crop box).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Glyph {
    /// Origin on the baseline.
    pub(crate) x: f32,
    pub(crate) y: f32,
    /// Advance width along the baseline, as declared by the font.
    pub(crate) advance: f32,
    /// Estimated drawn width along the baseline: the advance when the font
    /// declares a usable width, otherwise a typical advance per character
    /// (two or three for a ligature).
    pub(crate) extent: f32,
    /// Em size.
    pub(crate) size: f32,
    /// Baseline direction in radians (0 = left to right, upright).
    pub(crate) angle: f32,
    /// Byte range of the glyph's text in [`PageGlyphs::text`]; empty for
    /// whitespace glyphs.
    pub(crate) start: u32,
    pub(crate) end: u32,
    /// The text-showing operation that drew the glyph, numbered in stream
    /// order across the page.
    pub(crate) run: u32,
}

/// Everything drawn on one page.
#[derive(Debug, Default)]
pub(crate) struct PageGlyphs {
    pub(crate) glyphs: Vec<Glyph>,
    pub(crate) text: String,
}

/// Why interpretation stopped.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// The cancellation flag was set.
    Cancelled,
    /// A page or document budget was exhausted; names the budget.
    Exhausted(&'static str),
}

/// State shared by all pages of a document: the font cache and the
/// document-wide budgets.
#[derive(Default)]
pub(crate) struct DocumentState {
    fonts: HashMap<ObjectIdentifier, Rc<Font>>,
    work: usize,
    glyphs: usize,
    decoded: usize,
    forms: usize,
}

/// An affine transformation `[a b c d e f]` in PDF's row-vector convention.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Matrix([f64; 6]);

#[expect(clippy::many_single_char_names, reason = "the coefficient names of ISO 32000-2, 8.3.3")]
impl Matrix {
    const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    /// `self` followed by `next`.
    fn then(self, next: Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [na, nb, nc, nd, ne, nf] = next.0;
        Self([
            a * na + b * nc,
            a * nb + b * nd,
            c * na + d * nc,
            c * nb + d * nd,
            e * na + f * nc + ne,
            e * nb + f * nd + nf,
        ])
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }

    /// Pre-multiplies a translation by `(tx, ty)`.
    fn translate(&mut self, tx: f64, ty: f64) {
        let [a, b, c, d, ..] = self.0;
        self.0[4] += tx * a + ty * c;
        self.0[5] += tx * b + ty * d;
    }

    fn is_finite(&self) -> bool {
        self.0.iter().all(|v| v.is_finite())
    }

    /// Reads a `/Matrix` entry (identity when absent or malformed).
    fn from_dict(dict: &Dict<'_>) -> Self {
        let Some(array) = dict.get::<Array<'_>>("Matrix") else { return Self::IDENTITY };
        let mut values = [0.0; 6];
        let mut count = 0;
        for object in array.iter::<Object<'_>>() {
            if let (Object::Number(n), Some(slot)) = (object, values.get_mut(count)) {
                *slot = n.as_f64();
                count += 1;
            }
        }
        let matrix = Self(values);
        if count == 6 && matrix.is_finite() { matrix } else { Self::IDENTITY }
    }
}

/// Graphics and text state saved by `q` and restored by `Q`.
#[derive(Clone)]
struct State {
    ctm: Matrix,
    font: Option<Rc<Font>>,
    font_size: f64,
    char_spacing: f64,
    word_spacing: f64,
    horizontal_scale: f64,
    leading: f64,
    rise: f64,
}

impl State {
    fn new(ctm: Matrix) -> Self {
        Self {
            ctm,
            font: None,
            font_size: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            horizontal_scale: 1.0,
            leading: 0.0,
            rise: 0.0,
        }
    }
}

/// A form `XObject` ready to run: looked up, checked and decoded once per
/// page, however often it is drawn.
struct PreparedForm<'a> {
    id: ObjectIdentifier,
    matrix: Matrix,
    resources: Option<Resources<'a>>,
    content: Rc<[u8]>,
}

/// Where a resource name is looked up: the page (`None`) or the form whose
/// `/Resources` apply.
type Scope = Option<ObjectIdentifier>;

/// Interprets the content of one page.
struct Interpreter<'f, 'a> {
    document: &'f mut DocumentState,
    fallback_font: Rc<Font>,
    cancel: &'f AtomicBool,
    /// Work units spent on this page.
    work: usize,
    next_poll: usize,
    decoded: usize,
    /// Forms being executed (for cycle detection).
    forms: Vec<ObjectIdentifier>,
    /// Prepared forms of this page by object (`None`: not a usable form).
    forms_by_id: HashMap<ObjectIdentifier, Option<Rc<PreparedForm<'a>>>>,
    /// Resolved `Do` names. Looking a resource up makes the parser re-read
    /// its dictionary, which a hostile file can make expensive.
    forms_by_name: HashMap<(Scope, Vec<u8>), Option<Rc<PreparedForm<'a>>>>,
    /// Resolved `Tf` names.
    fonts_by_name: HashMap<(Scope, Vec<u8>), Rc<Font>>,
    /// Number of the current text-showing operation.
    run: u32,
    page_width: f64,
    page_height: f64,
    out: PageGlyphs,
}

/// Records the glyphs drawn by `page`'s content stream and by the appearance
/// streams of its visible form-field and free-text annotations.
///
/// Damage is tolerated: undecodable streams and unknown operators are
/// skipped.
///
/// # Errors
///
/// [`Stop::Cancelled`] when `cancel` is set, [`Stop::Exhausted`] when a
/// page or document budget runs out.
pub(crate) fn page_glyphs(
    page: &Page<'_>,
    document: &mut DocumentState,
    cancel: &AtomicBool,
) -> Result<PageGlyphs, Stop> {
    let (width, height) = page.render_dimensions();
    let base = Matrix(page.initial_transform(true).as_coeffs());
    let mut interpreter = Interpreter {
        document,
        fallback_font: Rc::new(Font::fallback()),
        cancel,
        work: 0,
        next_poll: 0,
        decoded: 0,
        forms: Vec::new(),
        forms_by_id: HashMap::new(),
        forms_by_name: HashMap::new(),
        fonts_by_name: HashMap::new(),
        run: 0,
        page_width: f64::from(width),
        page_height: f64::from(height),
        out: PageGlyphs::default(),
    };
    interpreter.spend(0)?;
    let content = interpreter.page_content(page.raw())?;
    interpreter.run(&content, page.resources(), None, State::new(base))?;
    interpreter.run_annotations(page, base)?;
    Ok(interpreter.out)
}

impl<'a> Interpreter<'_, 'a> {
    /// Decodes and concatenates the page's content streams.
    fn page_content(&mut self, page: &Dict<'_>) -> Result<Vec<u8>, Stop> {
        let mut content = Vec::new();
        if let Some(stream) = page.get::<Stream<'_>>("Contents") {
            if let Some(data) = self.decode(&stream)? {
                content = data;
            }
        } else if let Some(streams) = page.get::<Array<'_>>("Contents") {
            for object in streams.iter::<Object<'_>>() {
                self.spend(1)?;
                let Some(stream) = object.into_stream() else { continue };
                if let Some(data) = self.decode(&stream)? {
                    content.extend_from_slice(&data);
                    // Operators must not merge across stream boundaries.
                    content.push(b'\n');
                }
            }
        }
        Ok(content)
    }

    /// Decodes a stream, charging it to the decoded-bytes budgets. `None`
    /// for streams that cannot be decoded (they are skipped).
    fn decode(&mut self, stream: &Stream<'_>) -> Result<Option<Vec<u8>>, Stop> {
        let page_left = MAX_PAGE_DECODED.saturating_sub(self.decoded);
        let document_left = MAX_DOCUMENT_DECODED.saturating_sub(self.document.decoded);
        let limit = page_left.min(document_left).min(MAX_DECODED_STREAM);
        match decode_stream(stream, limit) {
            Ok(data) => {
                self.decoded += data.len();
                self.document.decoded += data.len();
                Ok(Some(data))
            }
            Err(Failure::TooLarge) if limit < MAX_DECODED_STREAM => {
                Err(Stop::Exhausted("decoded content"))
            }
            Err(Failure::TooLarge) => Err(Stop::Exhausted("decoded size of one stream")),
            Err(Failure::Unsupported) => Ok(None),
        }
    }

    /// Charges `units` of work and polls the cancellation flag.
    fn spend(&mut self, units: usize) -> Result<(), Stop> {
        self.work = self.work.saturating_add(units);
        self.document.work = self.document.work.saturating_add(units);
        if self.work > MAX_PAGE_WORK {
            return Err(Stop::Exhausted("work per page"));
        }
        if self.document.work > MAX_DOCUMENT_WORK {
            return Err(Stop::Exhausted("work per document"));
        }
        if self.work >= self.next_poll {
            self.next_poll = self.work.saturating_add(CANCEL_POLL_INTERVAL);
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Stop::Cancelled);
            }
        }
        Ok(())
    }

    /// Executes a content stream.
    #[expect(
        clippy::too_many_lines,
        reason = "one flat dispatch over the content-stream operators"
    )]
    fn run(
        &mut self,
        content: &[u8],
        resources: &Resources<'a>,
        scope: Scope,
        initial: State,
    ) -> Result<(), Stop> {
        let mut state = initial;
        let mut saved: Vec<State> = Vec::new();
        // `q` beyond the stack limit is counted so that `Q` stays balanced.
        let mut overflow = 0usize;
        let mut text_matrix = Matrix::IDENTITY;
        let mut line_matrix = Matrix::IDENTITY;
        let mut ops = UntypedIter::new(content);
        while let Some(op) = ops.next() {
            self.spend(1)?;
            match &**op.operator {
                b"q" => {
                    if saved.len() < MAX_STATE_DEPTH {
                        saved.push(state.clone());
                    } else {
                        overflow += 1;
                    }
                }
                b"Q" => {
                    if overflow > 0 {
                        overflow -= 1;
                    } else if let Some(previous) = saved.pop() {
                        state = previous;
                    }
                }
                b"cm" => {
                    if let Some(m) = numbers::<6>(&op) {
                        let next = Matrix(m).then(state.ctm);
                        if next.is_finite() {
                            state.ctm = next;
                        }
                    }
                }
                b"BT" => {
                    text_matrix = Matrix::IDENTITY;
                    line_matrix = Matrix::IDENTITY;
                }
                b"Tc" => set_number(&op, &mut state.char_spacing),
                b"Tw" => set_number(&op, &mut state.word_spacing),
                b"TL" => set_number(&op, &mut state.leading),
                b"Ts" => set_number(&op, &mut state.rise),
                b"Tz" => {
                    if let Some([scale]) = numbers::<1>(&op) {
                        state.horizontal_scale = scale / 100.0;
                    }
                }
                b"Tf" => {
                    if let (Some(Object::Name(name)), Some([size])) =
                        (op.operands().next(), numbers::<1>(&op))
                    {
                        let key = (scope, name.to_vec());
                        if let Some(font) = self.fonts_by_name.get(&key) {
                            state.font = Some(Rc::clone(font));
                        } else {
                            let font = self.font(resources, name)?;
                            self.fonts_by_name.insert(key, Rc::clone(&font));
                            state.font = Some(font);
                        }
                        state.font_size = size;
                    }
                }
                b"Td" | b"TD" => {
                    if let Some([tx, ty]) = numbers::<2>(&op) {
                        if &**op.operator == b"TD" {
                            state.leading = -ty;
                        }
                        line_matrix.translate(tx, ty);
                        text_matrix = line_matrix;
                    }
                }
                b"Tm" => {
                    if let Some(m) = numbers::<6>(&op) {
                        let m = Matrix(m);
                        if m.is_finite() {
                            text_matrix = m;
                            line_matrix = m;
                        }
                    }
                }
                b"T*" => {
                    line_matrix.translate(0.0, -state.leading);
                    text_matrix = line_matrix;
                }
                b"Tj" | b"'" | b"\"" => {
                    if &**op.operator != b"Tj" {
                        if &**op.operator == b"\"" {
                            let mut operands = op.operands();
                            if let (Some(Object::Number(aw)), Some(Object::Number(ac))) =
                                (operands.next(), operands.next())
                            {
                                state.word_spacing = aw.as_f64();
                                state.char_spacing = ac.as_f64();
                            }
                        }
                        line_matrix.translate(0.0, -state.leading);
                        text_matrix = line_matrix;
                    }
                    if let Some(Object::String(string)) = op.operands().last() {
                        self.run = self.run.saturating_add(1);
                        self.show(&state, &mut text_matrix, string.as_bytes())?;
                    }
                }
                b"TJ" => {
                    if let Some(Object::Array(items)) = op.operands().last() {
                        self.run = self.run.saturating_add(1);
                        for item in items.iter::<Object<'_>>() {
                            self.spend(1)?;
                            match item {
                                Object::String(string) => {
                                    self.show(&state, &mut text_matrix, string.as_bytes())?;
                                }
                                Object::Number(adjust) => {
                                    let tx = -adjust.as_f64() / 1000.0
                                        * state.font_size
                                        * state.horizontal_scale;
                                    if tx.is_finite() {
                                        text_matrix.translate(tx, 0.0);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                b"Do" => {
                    if let Some(Object::Name(name)) = op.operands().last() {
                        let key = (scope, name.to_vec());
                        let form = if let Some(form) = self.forms_by_name.get(&key) {
                            form.clone()
                        } else {
                            self.spend(LOOKUP_WORK)?;
                            let form = match resources.get_x_object(name) {
                                Some(stream) => self.prepare_form(&stream)?,
                                None => None,
                            };
                            self.forms_by_name.insert(key, form.clone());
                            form
                        };
                        if let Some(form) = form {
                            self.run_form(&form, resources, scope, &state, None)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Checks and decodes a form `XObject` once per page; `None` for images
    /// and undecodable streams.
    fn prepare_form(&mut self, stream: &Stream<'a>) -> Result<Option<Rc<PreparedForm<'a>>>, Stop> {
        let id = stream.obj_id();
        if let Some(form) = self.forms_by_id.get(&id) {
            return Ok(form.clone());
        }
        let dict = stream.dict();
        let form = if dict.get::<Name<'_>>("Subtype").as_deref() == Some(b"Form") {
            self.decode(stream)?.map(|content| {
                Rc::new(PreparedForm {
                    id,
                    matrix: Matrix::from_dict(dict),
                    resources: dict.get::<Dict<'a>>("Resources").map(Resources::new),
                    content: content.into(),
                })
            })
        } else {
            None
        };
        self.forms_by_id.insert(id, form.clone());
        Ok(form)
    }

    /// Executes a form `XObject`; `placement` replaces the current CTM (used
    /// for annotation appearances).
    fn run_form(
        &mut self,
        form: &PreparedForm<'a>,
        parent_resources: &Resources<'a>,
        parent_scope: Scope,
        state: &State,
        placement: Option<Matrix>,
    ) -> Result<(), Stop> {
        if self.forms.len() >= MAX_FORM_DEPTH || self.forms.contains(&form.id) {
            return Ok(());
        }
        self.document.forms += 1;
        if self.document.forms > MAX_DOCUMENT_FORMS {
            return Err(Stop::Exhausted("form invocations"));
        }
        let mut inner = state.clone();
        inner.ctm = form.matrix.then(placement.unwrap_or(state.ctm));
        let (resources, scope) = match &form.resources {
            Some(own) => (own, Some(form.id)),
            None => (parent_resources, parent_scope),
        };
        self.forms.push(form.id);
        let result = self.run(&form.content, resources, scope, inner);
        self.forms.pop();
        result
    }

    /// Runs the normal appearance streams of visible `Widget` and `FreeText`
    /// annotations, mapped onto their rectangles (ISO 32000-2, 12.5.5).
    fn run_annotations(&mut self, page: &Page<'a>, base: Matrix) -> Result<(), Stop> {
        const HIDDEN: i64 = 1 << 1;
        const NO_VIEW: i64 = 1 << 5;
        let Some(annotations) = page.raw().get::<Array<'_>>("Annots") else { return Ok(()) };
        for annotation in annotations.iter::<Object<'_>>() {
            self.spend(1)?;
            let Some(annotation) = annotation.into_dict() else { continue };
            let subtype = annotation.get::<Name<'_>>("Subtype");
            if !matches!(subtype.as_deref(), Some(b"Widget" | b"FreeText"))
                || annotation.get::<i64>("F").is_some_and(|flags| flags & (HIDDEN | NO_VIEW) != 0)
            {
                continue;
            }
            let Some(appearance) = annotation_appearance(&annotation) else { continue };
            let (Some(rect), Some(bbox)) =
                (annotation.get::<Rect>("Rect"), appearance.dict().get::<Rect>("BBox"))
            else {
                continue;
            };
            let Some(fit) = fit_box(bbox, Matrix::from_dict(appearance.dict()), rect) else {
                continue;
            };
            if let Some(form) = self.prepare_form(&appearance)? {
                let placement = Some(fit.then(base));
                self.run_form(&form, page.resources(), None, &State::new(base), placement)?;
            }
        }
        Ok(())
    }

    /// Resolves a font resource, loading and caching it on first use.
    fn font(&mut self, resources: &Resources<'_>, name: &Name<'_>) -> Result<Rc<Font>, Stop> {
        self.spend(LOOKUP_WORK)?;
        let Some(dict) = resources.get_font(name) else {
            return Ok(Rc::clone(&self.fallback_font));
        };
        let id = dict.obj_id();
        if let Some(font) = id.and_then(|id| self.document.fonts.get(&id)) {
            return Ok(Rc::clone(font));
        }
        // Loading a font reads a few hundred array items at most.
        self.spend(FONT_LOAD_WORK)?;
        let font = Rc::new(Font::load(&dict, &mut |stream| self.decode(stream))?);
        if let Some(id) = id
            && self.document.fonts.len() < MAX_CACHED_FONTS
        {
            self.document.fonts.insert(id, Rc::clone(&font));
        }
        Ok(font)
    }

    /// Shows a string: records one glyph per character code and advances
    /// the text matrix (ISO 32000-2, 9.4.4).
    fn show(&mut self, state: &State, text_matrix: &mut Matrix, bytes: &[u8]) -> Result<(), Stop> {
        self.spend(bytes.len())?;
        let font = Rc::clone(state.font.as_ref().unwrap_or(&self.fallback_font));
        let font_size = state.font_size;
        let scale = state.horizontal_scale;
        let mut rest = bytes;
        while !rest.is_empty() {
            let (code, len) = font.next_code(rest);
            rest = rest.get(len.max(1)..).unwrap_or_default();
            let (width, known) = font.width(code);
            let width = f64::from(width);
            let render = text_matrix.then(state.ctm);
            self.record(&font, code, render, state, (width, known))?;
            let mut advance = width * font_size + state.char_spacing;
            if Font::is_word_space(code, len) {
                advance += state.word_spacing;
            }
            let tx = advance * scale;
            if tx.is_finite() {
                text_matrix.translate(tx, 0.0);
            }
        }
        Ok(())
    }

    /// Records the glyph for `code` drawn with text rendering matrix
    /// `render` (text matrix × CTM, before font size and rise).
    #[expect(
        clippy::many_single_char_names,
        reason = "the coefficient names of ISO 32000-2, 8.3.3"
    )]
    fn record(
        &mut self,
        font: &Font,
        code: u32,
        render: Matrix,
        state: &State,
        (width, known): (f64, bool),
    ) -> Result<(), Stop> {
        let [a, b, c, d, ..] = render.0;
        let (x, y) = render.apply(0.0, state.rise);
        let size = state.font_size.abs() * c.hypot(d) * f64::from(font.size_scale());
        let scale = state.font_size.abs() * state.horizontal_scale.abs() * a.hypot(b);
        let advance = width.abs() * scale;
        let margin = size * 2.0;
        let on_page = (-margin..=self.page_width + margin).contains(&x)
            && (-margin..=self.page_height + margin).contains(&y);
        if !(on_page && size > 0.01 && size.is_finite() && advance.is_finite()) {
            return Ok(());
        }
        let start = self.out.text.len();
        font.push_text(code, &mut self.out.text);
        let added = self.out.text.get(start..).unwrap_or_default();
        if added.is_empty() {
            return Ok(());
        }
        let extent = if known {
            advance
        } else {
            // The font gives no usable width (none listed, or zero), but the
            // glyph is still drawn about one typical advance per character
            // wide — two or three for a ligature.
            #[expect(clippy::cast_precision_loss, reason = "a glyph has a handful of chars")]
            let chars = added.chars().count() as f64;
            advance.max(f64::from(font.typical_width()) * chars * scale)
        };
        if self.out.glyphs.len() >= MAX_PAGE_GLYPHS {
            return Err(Stop::Exhausted("glyphs per page"));
        }
        self.document.glyphs += 1;
        if self.document.glyphs > MAX_DOCUMENT_GLYPHS {
            return Err(Stop::Exhausted("glyphs per document"));
        }
        let (start, end) = if added.bytes().all(|byte| byte == b' ') {
            self.out.text.truncate(start);
            (start, start)
        } else {
            (start, self.out.text.len())
        };
        let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end)) else {
            return Err(Stop::Exhausted("text per page"));
        };
        #[expect(clippy::cast_possible_truncation, reason = "page coordinates fit f32")]
        self.out.glyphs.push(Glyph {
            x: x as f32,
            y: y as f32,
            advance: advance as f32,
            extent: extent as f32,
            size: size as f32,
            angle: b.atan2(a) as f32,
            start,
            end,
            run: self.run,
        });
        Ok(())
    }
}

/// The normal appearance stream of an annotation (`/AP /N`, selecting the
/// `/AS` state when there are several).
fn annotation_appearance<'a>(annotation: &Dict<'a>) -> Option<Stream<'a>> {
    let appearances = annotation.get::<Dict<'a>>("AP")?;
    match appearances.get::<Object<'a>>("N")? {
        Object::Stream(stream) => Some(stream),
        Object::Dict(states) => {
            states.get::<Stream<'a>>(annotation.get::<Name<'_>>("AS")?.as_ref())
        }
        _ => None,
    }
}

/// The matrix that maps the form's bounding box (transformed by its matrix)
/// onto the annotation rectangle.
fn fit_box(bbox: Rect, matrix: Matrix, rect: Rect) -> Option<Matrix> {
    let corners = [(bbox.x0, bbox.y0), (bbox.x1, bbox.y0), (bbox.x0, bbox.y1), (bbox.x1, bbox.y1)]
        .map(|(x, y)| matrix.apply(x, y));
    let (min_x, max_x) =
        corners.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p.0), hi.max(p.0)));
    let (min_y, max_y) =
        corners.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p.1), hi.max(p.1)));
    let (width, height) = (max_x - min_x, max_y - min_y);
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    let sx = (rect.x1 - rect.x0).abs() / width;
    let sy = (rect.y1 - rect.y0).abs() / height;
    let fit = Matrix([
        sx,
        0.0,
        0.0,
        sy,
        rect.x0.min(rect.x1) - min_x * sx,
        rect.y0.min(rect.y1) - min_y * sy,
    ]);
    fit.is_finite().then_some(fit)
}

/// The last `N` operands of `op` if they are all numbers.
fn numbers<const N: usize>(op: &Instruction<'_, '_>) -> Option<[f64; N]> {
    let mut values = [0.0; N];
    let mut count = 0usize;
    for operand in op.operands() {
        let Object::Number(number) = operand else {
            count = 0;
            continue;
        };
        if count < N {
            values[count] = number.as_f64();
            count += 1;
        } else {
            values.rotate_left(1);
            values[N - 1] = number.as_f64();
        }
    }
    (count == N && values.iter().all(|v| v.is_finite())).then_some(values)
}

/// Sets a text-state parameter from a one-number operator.
fn set_number(op: &Instruction<'_, '_>, target: &mut f64) {
    if let Some([value]) = numbers::<1>(op) {
        *target = value;
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "tests"
)]
mod tests {
    use super::*;

    /// A one-page document whose content stream is `content` (the parser
    /// rebuilds the missing cross-reference table).
    fn document(content: &[u8]) -> Vec<u8> {
        let mut pdf = format!(
            "%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
             2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
             3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R \
             /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >> endobj\n\
             4 0 obj << /Length {} >> stream\n",
            content.len()
        )
        .into_bytes();
        pdf.extend_from_slice(content);
        pdf.extend_from_slice(b"\nendstream endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n");
        pdf
    }

    fn glyphs(content: &[u8], cancel: bool) -> Result<PageGlyphs, Stop> {
        glyphs_with(content, cancel, &mut DocumentState::default())
    }

    fn glyphs_with(
        content: &[u8],
        cancel: bool,
        state: &mut DocumentState,
    ) -> Result<PageGlyphs, Stop> {
        let pdf = hayro_syntax::Pdf::new(document(content)).unwrap();
        page_glyphs(&pdf.pages()[0], state, &AtomicBool::new(cancel))
    }

    #[test]
    fn records_glyph_geometry() {
        let page = glyphs(b"BT /F1 10 Tf 100 700 Td (Hi you) Tj ET", false).unwrap();
        assert_eq!(page.text, "Hiyou");
        let [h, i, space, y, ..] = page.glyphs[..] else { panic!("{:?}", page.glyphs) };
        assert_eq!((h.x, h.y, h.size), (100.0, 100.0, 10.0));
        assert!((h.advance - 7.22).abs() < 1e-3 && (i.x - 107.22).abs() < 1e-3);
        assert_eq!(space.start, space.end);
        assert!((y.x - (100.0 + 7.22 + 2.22 + 2.78)).abs() < 1e-3);
        assert_eq!(h.angle, 0.0);
    }

    #[test]
    fn honours_cancellation_and_records_runs() {
        let content = b"BT /F1 10 Tf 50 700 Td (x) Tj [(y) -50 (z)] TJ ET\n".repeat(2000);
        assert_eq!(glyphs(&content, true).unwrap_err(), Stop::Cancelled);
        let page = glyphs(&content, false).unwrap();
        assert_eq!(page.glyphs.len(), 6000);
        // `Tj` and the whole `TJ` array are one run each.
        let runs: Vec<u32> = page.glyphs.iter().take(3).map(|g| g.run).collect();
        assert_eq!(runs, [1, 2, 2]);
    }

    #[test]
    fn document_budgets_are_enforced() {
        let content = b"BT /F1 10 Tf 50 700 Td (Total 12.00) Tj ET";
        let mut state = DocumentState { work: MAX_DOCUMENT_WORK - 10, ..DocumentState::default() };
        assert_eq!(
            glyphs_with(content, false, &mut state).unwrap_err(),
            Stop::Exhausted("work per document")
        );
        let mut state =
            DocumentState { glyphs: MAX_DOCUMENT_GLYPHS - 3, ..DocumentState::default() };
        assert_eq!(
            glyphs_with(content, false, &mut state).unwrap_err(),
            Stop::Exhausted("glyphs per document")
        );
        // Budgets accumulate across pages.
        let mut state = DocumentState::default();
        glyphs_with(content, false, &mut state).unwrap();
        glyphs_with(content, false, &mut state).unwrap();
        assert_eq!(state.glyphs, 2 * 11);
        // A huge string is charged before it is shown.
        let mut huge = b"BT /F1 10 Tf 50 700 Td (".to_vec();
        huge.extend(std::iter::repeat_n(b'a', MAX_PAGE_WORK));
        huge.extend_from_slice(b") Tj ET");
        assert_eq!(glyphs(&huge, false).unwrap_err(), Stop::Exhausted("work per page"));
    }

    #[test]
    fn form_invocations_are_budgeted() {
        let pdf = b"%PDF-1.4
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R
  /Resources << /XObject << /X 5 0 R >> >> >> endobj
4 0 obj << /Length 23 >> stream
/X Do /X Do /X Do /X Do
endstream endobj
5 0 obj << /Type /XObject /Subtype /Form /BBox [0 0 1 1] /Length 1 >> stream
q
endstream endobj
trailer << /Root 1 0 R >>
%%EOF";
        let pdf = hayro_syntax::Pdf::new(pdf.to_vec()).unwrap();
        let mut state = DocumentState { forms: MAX_DOCUMENT_FORMS - 3, ..DocumentState::default() };
        let result = page_glyphs(&pdf.pages()[0], &mut state, &AtomicBool::new(false));
        assert_eq!(result.unwrap_err(), Stop::Exhausted("form invocations"));
    }

    #[test]
    fn survives_hostile_state_changes() {
        // Unbalanced and excessive q/Q, degenerate matrices, huge numbers,
        // unknown fonts and operators.
        let mut content = b"q ".repeat(1000);
        content.extend_from_slice(
            b"Q Q Q 0 0 0 0 0 0 cm 1e300 0 0 1e300 0 0 cm BT /Missing 1e30 Tf (a) Tj ET ",
        );
        content.extend_from_slice(&b"Q ".repeat(2000));
        content.extend_from_slice(b"BT /F1 12 Tf 10 10 Td 1 2 3 Tj (ok) Tj ET BX unknown-op EX");
        let page = glyphs(&content, false).unwrap();
        assert_eq!(page.text, "ok");
    }

    #[test]
    fn matrices_compose_in_pdf_order() {
        let scale = Matrix([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]);
        let shift = Matrix([1.0, 0.0, 0.0, 1.0, 10.0, 5.0]);
        assert_eq!(scale.then(shift).apply(1.0, 1.0), (12.0, 7.0));
        assert_eq!(shift.then(scale).apply(1.0, 1.0), (22.0, 12.0));
        let mut m = scale;
        m.translate(3.0, 0.0);
        assert_eq!(m.apply(0.0, 0.0), (6.0, 0.0));
    }

    #[test]
    fn fits_appearance_boxes() {
        let fit = fit_box(
            Rect::new(0.0, 0.0, 100.0, 20.0),
            Matrix::IDENTITY,
            Rect::new(50.0, 700.0, 250.0, 720.0),
        )
        .unwrap();
        assert_eq!(fit.apply(0.0, 0.0), (50.0, 700.0));
        assert_eq!(fit.apply(100.0, 20.0), (250.0, 720.0));
        assert!(fit_box(Rect::new(0.0, 0.0, 0.0, 10.0), Matrix::IDENTITY, Rect::ZERO).is_none());
    }

    #[test]
    fn reads_trailing_numeric_operands() {
        let mut ops = UntypedIter::new(b"/Name 1 2 3 4 5 6 7 cm 9 Tc (x) Tc");
        let op = ops.next().unwrap();
        assert_eq!(numbers::<6>(&op), Some([2.0, 3.0, 4.0, 5.0, 6.0, 7.0]));
        let op = ops.next().unwrap();
        assert_eq!(numbers::<1>(&op), Some([9.0]));
        let op = ops.next().unwrap();
        assert_eq!(numbers::<1>(&op), None);
    }
}
