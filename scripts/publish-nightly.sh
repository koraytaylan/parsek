#!/usr/bin/env bash
# Publish a directory of build artifacts as the rolling `nightly` pre-release.
#
#   scripts/publish-nightly.sh <dist-dir>
#
# Environment (all required): GH_TOKEN (contents: write), GH_REPO (owner/name),
# BRANCH (the branch being snapshotted), SHA (the built commit), VERSION_LABEL,
# BUILD_DATE (UTC, YYYY-MM-DD), RUN_URL (link to the workflow run).
#
# Ordering is chosen so the release is never empty or half-published for long:
#   1. refuse to publish if BRANCH has already moved past SHA (a newer run owns
#      the release), so an older build can never overwrite a newer one;
#   2. upload the new assets first (names differ per build, same-named files
#      such as SHA256SUMS are replaced in place) - old assets stay downloadable;
#   3. move the `nightly` tag to SHA and rewrite the notes;
#   4. only then delete assets that are not part of this build.
# The caller serialises runs (concurrency group, no cancellation while
# publishing), so steps 2-4 never interleave with another publish.
set -euo pipefail

dist="${1:?usage: $0 <dist-dir>}"
: "${GH_REPO:?}" "${BRANCH:?}" "${SHA:?}" "${VERSION_LABEL:?}" "${BUILD_DATE:?}" "${RUN_URL:?}"
export GH_REPO
tag=nightly
[ -f "$dist/SHA256SUMS" ] || { echo "error: $dist/SHA256SUMS missing" >&2; exit 1; }

head_sha="$(gh api "repos/$GH_REPO/git/ref/heads/$BRANCH" --jq .object.sha)"
if [ "$head_sha" != "$SHA" ]; then
  echo "$BRANCH is at ${head_sha:0:7}, newer than ${SHA:0:7}: a newer run publishes the nightly. Nothing to do."
  exit 0
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/parsek-nightly.XXXXXX")"
trap 'rm -rf "$work"' EXIT

# --- release notes ----------------------------------------------------------
previous="$(gh api "repos/$GH_REPO/git/ref/tags/$tag" --jq .object.sha 2>/dev/null || true)"
changes="$work/changes.txt"
: >"$changes"
if [ -n "$previous" ] && [ "$previous" != "$SHA" ]; then
  gh api "repos/$GH_REPO/compare/$previous...$SHA" \
    --jq '.commits[] | "\(.sha[0:7]) \(.commit.message | split("\n")[0])"' >"$changes" 2>/dev/null || : >"$changes"
fi
if [ ! -s "$changes" ]; then
  gh api "repos/$GH_REPO/commits/$SHA" --jq '"\(.sha[0:7]) \(.commit.message | split("\n")[0])"' >"$changes"
fi
total="$(wc -l <"$changes" | tr -d ' ')"

{
  echo "> **Unstable snapshot.** Built automatically from the \`$BRANCH\` branch. It may be broken, change"
  echo "> without notice and is replaced by the next push. Use a tagged release for anything that matters."
  echo
  echo "- Commit: [\`${SHA:0:7}\`](https://github.com/$GH_REPO/commit/$SHA)"
  echo "- Built: $BUILD_DATE (UTC), version \`$VERSION_LABEL\`"
  echo "- Workflow run: $RUN_URL"
  echo
  echo "### Changes since the previous nightly ($total)"
  echo
  # In a code block so commit messages cannot ping users or inject markup;
  # a fence sequence inside a message is defanged.
  echo '```text'
  head -n 30 "$changes" | sed 's/```/'"'''"'/g'
  [ "$total" -le 30 ] || echo "... and $((total - 30)) more"
  echo '```'
  echo
  echo "### Checksums (SHA-256)"
  echo
  echo '```text'
  cat "$dist/SHA256SUMS"
  echo '```'
  echo
  echo "Verify provenance of a downloaded file with:"
  echo
  echo '```sh'
  echo "gh attestation verify <file> --repo $GH_REPO"
  echo '```'
} >"$work/notes.md"

title="Nightly $VERSION_LABEL (unstable snapshot)"

assets=()
while IFS= read -r file; do
  assets+=("$file")
done < <(find "$dist" -maxdepth 1 -type f | sort)

# --- publish -----------------------------------------------------------------
if ! gh release view "$tag" >/dev/null 2>&1; then
  echo "creating the $tag release"
  gh release create "$tag" "${assets[@]}" --target "$SHA" --prerelease --latest=false \
    --title "$title" --notes-file "$work/notes.md"
  exit 0
fi

echo "uploading ${#assets[@]} assets"
gh release upload "$tag" "${assets[@]}" --clobber

echo "moving tag $tag to ${SHA:0:7}"
if ! gh api -X PATCH "repos/$GH_REPO/git/refs/tags/$tag" -f sha="$SHA" -F force=true >/dev/null 2>&1; then
  # The release exists without its tag (it was deleted by hand).
  gh api -X POST "repos/$GH_REPO/git/refs" -f ref="refs/tags/$tag" -f sha="$SHA" >/dev/null
fi

gh release edit "$tag" --title "$title" --notes-file "$work/notes.md" --prerelease --latest=false

echo "pruning assets from earlier builds"
keep="$work/keep.txt"
for file in "${assets[@]}"; do basename "$file"; done | sort >"$keep"
gh release view "$tag" --json assets --jq '.assets[].name' | sort >"$work/present.txt"
comm -13 "$keep" "$work/present.txt" | while IFS= read -r stale; do
  [ -n "$stale" ] || continue
  echo "  deleting $stale"
  gh release delete-asset "$tag" "$stale" --yes
done
echo "nightly is now $VERSION_LABEL"
