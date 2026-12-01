#!/usr/bin/env python3
"""Regenerate src/catalog.json from the Hugging Face API.

Only the curated table below is hand-written (which repo/file, how to present
it). Everything that can go stale or be mistyped -- the repository's current
commit, the file size, the LFS SHA-256, the licence and the trained context
length -- is read from the API, and the URL is pinned to that commit so a
later push to the repository can never change what the app downloads.

Usage: python3 tools/refresh_catalog.py   (standard library only, no
identifying headers are sent; run it from anywhere)

Review the diff before committing: a bumped commit means the file may have
changed, so re-run the ignored network test afterwards:
    cargo test -p parsek-models -- --ignored
"""

import datetime
import json
import pathlib
import urllib.request

API = "https://huggingface.co/api/models"

# (id, name, repo, file, parameters, quantization, description)
MODELS = [
    (
        "qwen3.5-4b-q4_k_m",
        "Qwen3.5 4B",
        "ggml-org/Qwen3.5-4B-GGUF",
        "Qwen3.5-4B-Q4_K_M.gguf",
        "4B",
        "Q4_K_M",
        "Small and fast, trained on 201 languages and dialects; "
        "the default choice for 8 GB machines.",
    ),
    (
        "granite-4.2-3b-q4_k_m",
        "IBM Granite 4.2 3B",
        "ibm-granite/granite-4.2-3b-GGUF",
        "granite-4.2-3b-Q4_K_M.gguf",
        "3B",
        "Q4_K_M",
        "IBM's compact 3B instruct model, with structured output in its training mix and "
        "12 officially supported languages; best with simple invoices and English column headers (in a small synthetic check it left some columns empty when the headers were in another language).",
    ),
    (
        "qwen3.5-2b-q4_k_m",
        "Qwen3.5 2B",
        "unsloth/Qwen3.5-2B-GGUF",
        "Qwen3.5-2B-Q4_K_M.gguf",
        "2B",
        "Q4_K_M",
        "Compact sibling of the 4B model: less than half the download and about twice as fast, "
        "with more mistakes; a good choice when memory or time is short.",
    ),
    (
        "qwen3.5-0.8b-q4_k_m",
        "Qwen3.5 0.8B",
        "unsloth/Qwen3.5-0.8B-GGUF",
        "Qwen3.5-0.8B-Q4_K_M.gguf",
        "0.8B",
        "Q4_K_M",
        "The smallest and fastest option; review every row (in a small synthetic check most "
        "documents had at least one wrong value, not always with a warning).",
    ),
    (
        "qwen3.5-9b-q4_k_m",
        "Qwen3.5 9B",
        "unsloth/Qwen3.5-9B-GGUF",
        "Qwen3.5-9B-Q4_K_M.gguf",
        "9B",
        "Q4_K_M",
        "Larger sibling of the 4B model: slower, but more headroom for messy layouts and "
        "less common languages; suits 16 GB machines.",
    ),
    (
        "granite-4.2-8b-q4_k_m",
        "IBM Granite 4.2 8B",
        "ibm-granite/granite-4.2-8b-GGUF",
        "granite-4.2-8b-Q4_K_M.gguf",
        "8B",
        "Q4_K_M",
        "IBM's mid-size instruct model, with structured output in its training mix and "
        "12 officially supported languages; suits 16 GB machines.",
    ),
    (
        "gemma-4-12b-it-qat-q4_0",
        "Gemma 4 12B (QAT)",
        "google/gemma-4-12B-it-qat-q4_0-gguf",
        "gemma-4-12b-it-qat-q4_0.gguf",
        "12B",
        "Q4_0",
        "Google's quantization-aware-trained 4-bit build, pre-trained on 140+ languages and "
        "built for document understanding; suits 16 GB machines.",
    ),
    (
        "qwen3.8-27b-q4_k_m",
        "Qwen3.8 27B",
        "ggml-org/Qwen3.8-27B-GGUF",
        "Qwen3.8-27B-Q4_K_M.gguf",
        "27B",
        "Q4_K_M",
        "The largest dense model in the catalogue, for long or unusual documents; "
        "needs a 32 GB machine and is the slowest option.",
    ),
    (
        "gemma-4-26b-a4b-it-qat-q4_0",
        "Gemma 4 26B A4B (QAT)",
        "google/gemma-4-26B-A4B-it-qat-q4_0-gguf",
        "gemma-4-26B_q4_0-it.gguf",
        "26B (4B active)",
        "Q4_0",
        "Mixture-of-experts: only about 4B parameters are active per token, so it runs much "
        "faster than a dense model of its size, but all weights must fit in memory (32 GB machines).",
    ),
]


def get(url):
    with urllib.request.urlopen(url, timeout=60) as response:
        return json.load(response)


def entry(row):
    model_id, name, repo, filename, params, quant, description = row
    info = get(f"{API}/{repo}")
    commit = info["sha"]
    gguf = info.get("gguf") or {}
    if not gguf.get("chat_template"):
        raise SystemExit(f"{repo}: no chat template in the GGUF metadata")
    license_id = (info.get("cardData") or {}).get("license")
    if not license_id:
        raise SystemExit(f"{repo}: no licence in the model card")
    tree = get(f"{API}/{repo}/tree/{commit}?recursive=true")
    files = [item for item in tree if item.get("path") == filename]
    if len(files) != 1 or "lfs" not in files[0]:
        raise SystemExit(f"{repo}: {filename} is not an LFS file at {commit}")
    lfs = files[0]["lfs"]
    return {
        "id": model_id,
        "name": name,
        "description": description,
        "parameters": params,
        "quantization": quant,
        "size_bytes": files[0]["size"],
        "sha256": lfs["oid"],
        "url": f"https://huggingface.co/{repo}/resolve/{commit}/{filename}",
        "license": license_id,
        "homepage": f"https://huggingface.co/{repo}",
        "context_tokens": gguf["context_length"],
    }


def main():
    catalog = {
        "retrieved": datetime.date.today().isoformat(),
        "models": [entry(row) for row in MODELS],
    }
    target = pathlib.Path(__file__).resolve().parent.parent / "src" / "catalog.json"
    target.write_text(json.dumps(catalog, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {target}")


if __name__ == "__main__":
    main()
