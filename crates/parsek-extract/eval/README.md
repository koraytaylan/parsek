# Model evaluation

`evaluate.py` compares GGUF models on 14 made-up invoices, fee notes, receipts and a credit note
(English, German, French, Turkish; some with column headers in another language than the
document), 132 graded fields. It writes the PDFs and workbooks itself, runs `parsek-cli extract
--dry-run` and grades the rows. It needs only the Python 3 standard library.

```sh
cargo build --release --locked -p parsek-cli
python3 crates/parsek-extract/eval/evaluate.py path/to/model.gguf [more.gguf ...] --details
```

For each model it prints the fields that are right, the documents with no mistake, the documents
with a mistake and **no warning** (what a reviewer is most likely to miss) and the median time per
document. `--keep DIR` keeps the generated documents.

Grading: amounts and dates must be exact, the vendor must contain the expected name, descriptions
are not graded. Decoding is greedy, so a rerun on the same build and machine should repeat the
field counts; times vary.

This is a small synthetic set with clean text layers, not a benchmark: it shows regressions and
large differences between models, not accuracy on real invoices. When you add a case, keep every
party and amount invented.
