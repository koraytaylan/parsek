# Security policy

## Supported versions

Parsek has no stable release yet. Only the **latest nightly build** (the `nightly` pre-release,
built from the `develop` branch) receives security fixes. Once tagged releases exist, this table
will list the supported ones.

| Version              | Supported |
| -------------------- | --------- |
| Latest nightly build | Yes       |
| Anything older       | No        |

## Reporting a vulnerability

Please report vulnerabilities **privately** through GitHub's private vulnerability reporting:

1. Open <https://github.com/koraytaylan/parsek/security/advisories/new>.
2. Describe the issue, the affected version, and how to reproduce it. A minimal malicious input is
   very helpful; please **do not** include real invoices, bank details or other personal data.

Do not open a public issue or pull request for a vulnerability. You will get an acknowledgement
through the advisory thread, and we will keep you informed while we investigate, fix and disclose.
Reporters are credited in the advisory unless they prefer otherwise.

## Scope

Parsek processes untrusted files on the user's machine, so the following are in scope:

- **Malicious or malformed PDFs**: memory exhaustion, unbounded recursion or decompression,
  crashes, or any way a document can make Parsek do something other than extract its text.
- **Malicious or malformed workbooks (XLSX)**: zip bombs, path traversal inside the archive, XML
  entity or size attacks, corruption or data loss when appending rows, formula or hyperlink
  injection into the cells Parsek writes.
- **Malicious or malformed model files (GGUF) and the model download path**: bypassing the
  checksum verification, writing outside the model directory, or code execution through a crafted
  model or catalog entry.
- **Prompt injection through document text** that causes Parsek to write data into a place the user
  did not choose, or to leak data off the machine.
- The release pipeline: tampering with published artifacts, checksums or attestations.

Out of scope: vulnerabilities in third-party dependencies that are already tracked by the RustSec
advisory database and reported by our dependency audit (please report those upstream), issues that
need a machine the attacker already controls, and the wrong or incomplete output of a language
model on ordinary documents (that is a bug, not a vulnerability: use the issue tracker).

## What Parsek does with your data

Documents, extracted data and workbooks stay on the machine. The only network access is the
download of model files from the catalog the user picked from.
