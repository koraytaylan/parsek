# Model evaluation

`evaluate.py` compares GGUF models on 27 made-up documents: invoices, fee notes, receipts and a
credit note. It writes the PDFs and workbooks itself, runs `parsek-cli extract --dry-run` and
grades the rows. It needs only the Python 3 standard library.

The documents are in three sets:

- `first`: 14 documents in English, German, French and Turkish, some with column headers in another
  language than the document. 132 graded fields.
- `new`: 7 ordinary documents in Spanish, Italian, Dutch, German, English and Turkish, in layouts
  the first set does not have. 60 graded fields.
- `hard`: 6 documents that break a bookkeeping rule on purpose, for example an amount to pay that is
  not net plus tax, a date that cannot be read without guessing, or a credit note printed without a
  minus sign. 52 graded fields. The `hard` set is expected to produce mistakes. It exists to show
  what happens when a document breaks the rules the stepwise answer relies on, not to rank models.

```sh
cargo build --release --locked -p parsek-cli
python3 crates/parsek-extract/eval/evaluate.py path/to/model.gguf [more.gguf ...] --details
python3 crates/parsek-extract/eval/evaluate.py path/to/model.gguf --sets first,new --classic
```

Options:

- `--sets first,new,hard` chooses the sets to run and print. The default is all three, in that
  order. An unknown set name is an error.
- `--classic` runs the tool with `PARSEK_STEPWISE=0`: the model writes every answer in full, as
  before stepwise answers. Without the option the variable is left as the caller has it.
- `--details` lists every mistake under the line of its set.
- `--keep DIR` keeps the generated documents.

For each model and set it prints one line: the fields that are right, the documents with no
mistake, the documents with a mistake and **no warning** (what a reviewer is most likely to miss)
and the median time per document. The tool is started once per workbook (`en`, `de`, `tr`, `lines`)
with the selected documents of that workbook, and a set does not start it again.

Grading: amounts and dates must be exact, the vendor must contain the expected name, descriptions
are not graded. Decoding is greedy, so a rerun on the same build and machine should repeat the
field counts; times vary.

This is a small synthetic set with clean text layers, not a benchmark: it shows regressions and
large differences between models, not accuracy on real invoices. When you add a case, keep every
party and amount invented, and put it in the set it belongs to. A character that is not in
`GLYPHS` and is at or above U+0100 stops the script; add its glyph name to `GLYPHS` first.
