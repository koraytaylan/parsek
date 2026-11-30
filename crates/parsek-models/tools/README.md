# Catalog tooling

`refresh_catalog.py` regenerates `src/catalog.json` from the Hugging Face API
(commit, size, SHA-256, licence and trained context length are read from the
host, never typed in): run `python3 tools/refresh_catalog.py`, review the diff,
then verify it against the live service with
`cargo test -p parsek-models --test network -- --ignored`. To add or replace a
model, edit the `MODELS` table at the top of the script. It needs only the
Python 3 standard library and sends no identifying headers.
