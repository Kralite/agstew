#!/usr/bin/env bash
# Release with the macOS archives built on this Mac (`macos=local`), and verify any release.
#
#   scripts/release-macos.sh stage   <tag> [--ref <git-ref>]   # 1. build macOS, draft, start CI
#   scripts/release-macos.sh publish <tag>                     # 3. verify the draft, publish it
#   scripts/release-macos.sh verify  <tag>                     # the checks alone (draft or published)
#   scripts/release-macos.sh discard <tag>                     # delete an unpublished draft
#
# The default release path builds everything on GitHub (`gh workflow run release.yml --ref <tag>
# -f tag=<tag>`); this script is the opt-in alternative (see AGENTS.md, "Releases"):
# 1. `stage`: checks the tag (on GitHub, version = Cargo version, no release or draft yet, no
#    Release run going), runs scripts/ci-local.sh on it, builds the two macOS archives with dist
#    in a temporary worktree, checks them, creates the draft release (title from dist, notes
#    from CHANGELOG.md), uploads the archives as `staging-*` and starts the Release workflow with
#    `macos=local`. --ref builds and dispatches another ref than the tag (rehearsals: a tag that
#    does not exist yet, created when the release is published).
# 2. GitHub builds Linux, takes the staged archives, makes the installer, sha256.sum,
#    dist-manifest.json and source tarball for all four targets and uploads them to the draft.
# 3. `publish`: runs `verify` on the draft, removes the `staging-*` files, publishes (Latest
#    unless a pre-release) and checks the public download.
# `verify`: the asset list is the release layout (13 files); every .sha256 and sha256.sum match;
# the installer and dist-manifest.json carry every archive's checksum; archives hold exactly
# agstew, LICENSE, README.md, CHANGELOG.md; both macOS binaries run (x86_64 under Rosetta) and
# report the version; Linux binaries are ELF for their architecture with glibc <= 2.35; the
# installer installs into an isolated HOME; the previous release's binary upgrades itself with
# `agstew update` (both against a local server holding these exact files).
#
# Requires: macOS, gh (authenticated, write access), dist (the version in dist-workspace.toml),
# rustup targets aarch64-apple-darwin and x86_64-apple-darwin, python3, xz/tar, git.
set -euo pipefail
export LC_ALL=C # stable `sort` order for the file-list comparisons

die() { echo "release-macos: $*" >&2; exit 1; }
say() { echo "release-macos: $*"; }
usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; }

cmd=${1:-}; tag=${2:-}; ref=""
case "$cmd" in -h | --help | "") usage; exit 0 ;; esac
[ -n "$tag" ] || die "missing <tag> (see --help)"
shift 2
while [ $# -gt 0 ]; do
  case "$1" in
    --ref) ref=${2:?--ref needs a value}; shift 2 ;;
    *) die "unknown argument $1 (see --help)" ;;
  esac
done

[ "$(uname -s)" = Darwin ] || die "run this on a Mac"
# shellcheck disable=SC1091 # rustup's env file (cargo, rustup, dist), when not on PATH yet
command -v cargo >/dev/null || { [ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"; } || true
root=$(git rev-parse --show-toplevel)
cd "$root"
repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)
MACS=(aarch64-apple-darwin x86_64-apple-darwin)
LINUXES=(aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu)
ARCHIVES=("${MACS[@]}" "${LINUXES[@]}")
work=$(mktemp -d "${TMPDIR:-/tmp}/agstew-release.XXXXXX")
server_pid=""
finished=0
# Runs on every exit. A subcommand sets finished=1 only after its last step, so any other exit is
# a failure: bash 3.2 (macOS's /bin/bash) can exit with status 0 after a fatal error (e.g. an
# unbound variable under `set -u`) raised where `set -e` is suspended (in a `cmd || ...` list)
# when an EXIT trap is set, which is how staging v0.1.4 stopped silently before its draft.
cleanup() {
  local rc=$?
  if [ -n "$server_pid" ]; then kill "$server_pid" 2>/dev/null || true; wait "$server_pid" 2>/dev/null || true; fi
  git -C "$root" worktree remove --force "$work/src" 2>/dev/null || true
  rm -rf "$work"
  if [ "$rc" = 0 ] && [ "$finished" != 1 ]; then
    echo "release-macos: $cmd $tag stopped before finishing (see the error above)" >&2
    rc=1
  fi
  exit "$rc"
}
trap cleanup EXIT

version_of_tag() { local v=${1##*/}; v=${v#agstew-cli-}; echo "${v#v}"; }
version=$(version_of_tag "$tag")

# "<id> <draft>" of the releases with this tag (drafts included).
releases_of() {
  ghapi --paginate "repos/$repo/releases?per_page=100" \
    --jq ".[] | select(.tag_name == \"$1\") | \"\(.id) \(.draft) \(.prerelease)\""
}

expected_assets() {
  for t in "${ARCHIVES[@]}"; do printf 'agstew-cli-%s.tar.xz\nagstew-cli-%s.tar.xz.sha256\n' "$t" "$t"; done
  printf '%s\n' agstew-cli-installer.sh dist-manifest.json sha256.sum source.tar.gz source.tar.gz.sha256
}
staging_assets() {
  for t in "${MACS[@]}"; do
    printf 'staging-agstew-cli-%s.tar.xz\nstaging-agstew-cli-%s.tar.xz.sha256\nstaging-%s-dist-manifest.json\n' "$t" "$t" "$t"
  done
}

sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }

# `gh api` with retries (GitHub's API or a proxy drops a connection now and then).
ghapi() {
  local i out
  for i in 1 2 3 4; do
    if out=$(gh api "$@"); then printf '%s' "$out"; [ -z "$out" ] || echo; return 0; fi
    sleep $((i * 2))
  done
  return 1
}
# Runs a command up to 4 times (for reads and other repeatable calls); its output is that of the
# attempt that succeeded, so use it only for commands that print nothing when they fail.
retry() {
  local i
  for i in 1 2 3 4; do
    "$@" && return 0
    [ "$i" = 4 ] || sleep $((i * 2))
  done
  return 1
}
# Downloads release asset $1 to $2.
fetch_asset() {
  local i
  for i in 1 2 3 4; do
    gh api -H 'Accept: application/octet-stream' "repos/$repo/releases/assets/$1" > "$2" && return 0
    sleep $((i * 2))
  done
  die "could not download asset $1"
}

# Runs a macOS binary of either architecture (x86_64 under Rosetta when installed).
run_mac() {
  local bin=$1; shift
  case "$(file -b "$bin")" in
    *x86_64*)
      if arch -x86_64 /usr/bin/true 2>/dev/null; then arch -x86_64 "$bin" "$@"; else echo "SKIP: Rosetta is not installed"; fi ;;
    *) "$bin" "$@" ;;
  esac
}

check_archive_layout() {
  local a=$1 t=$2 want got
  want=$(printf 'agstew-cli-%s/\nagstew-cli-%s/CHANGELOG.md\nagstew-cli-%s/LICENSE\nagstew-cli-%s/README.md\nagstew-cli-%s/agstew\n' "$t" "$t" "$t" "$t" "$t")
  got=$(tar -tJf "$a" | sort)
  [ "$got" = "$want" ] || die "$(basename "$a") holds:
$got
expected:
$want"
}

# ---------------------------------------------------------------------------------------------
stage() {
  local commit dist_want
  ref=${ref:-$tag}
  say "staging $tag (version $version) from $ref"
  # GitHub is the reference (gh api); the commit must also be here to build it.
  git fetch -q origin "refs/tags/$ref:refs/tags/$ref" 2>/dev/null || git fetch -q origin "$ref" 2>/dev/null ||
    say "note: git fetch failed; using the local copy of $ref (checked against GitHub below)"
  commit=$(ghapi "repos/$repo/commits/$ref" --jq .sha) || die "$ref is not on GitHub (push it first) or GitHub is unreachable"
  git cat-file -e "$commit^{commit}" 2>/dev/null || die "$commit ($ref) is not in this clone: git fetch origin"
  if [ "$ref" = "$tag" ]; then
    local kind on_main
    kind=$(ghapi "repos/$repo/git/ref/tags/$tag" --jq .object.type) || die "could not read the tag $tag on GitHub"
    [ "$kind" = tag ] || die "$tag is not an annotated tag"
    on_main=$(ghapi "repos/$repo/compare/main...$commit" --jq .status) || die "could not compare $tag with main on GitHub"
    case "$on_main" in
      behind | identical) ;;
      *) die "$tag ($commit) is not on main" ;;
    esac
  fi
  local cargo_version
  cargo_version=$(git show "$commit:Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)
  [ "$cargo_version" = "$version" ] || die "$tag is version $version but $ref has Cargo version $cargo_version"

  # One tag, one path.
  local existing running
  existing=$(releases_of "$tag") || die "could not list the releases (GitHub unreachable?)"
  [ -z "$existing" ] || die "$tag already has a release or draft: $existing"
  running=$(retry gh run list --repo "$repo" --workflow release.yml --event workflow_dispatch --json status --jq '[.[] | select(.status != "completed")] | length') ||
    die "could not list the release runs (GitHub unreachable?)"
  [ "$running" = 0 ] || die "a release run is queued or running: wait for it (gh run list --workflow release.yml --event workflow_dispatch)"

  # Tools.
  dist_want=$(sed -n 's/^cargo-dist-version = "\(.*\)"/\1/p' dist-workspace.toml)
  [ "$(dist --version 2>/dev/null | cut -d' ' -f2)" = "$dist_want" ] ||
    die "need dist $dist_want: curl --proto '=https' --tlsv1.2 -LsSf https://github.com/axodotdev/cargo-dist/releases/download/v$dist_want/cargo-dist-installer.sh | sh"
  for t in "${MACS[@]}"; do
    rustup target list --installed | grep -qx "$t" || die "missing Rust target: rustup target add $t"
  done

  # Build in a clean worktree of the commit; the macOS checks first.
  git worktree add -q --detach "$work/src" "$commit"
  (cd "$work/src" && "$root/scripts/ci-local.sh" --no-post) || die "macOS checks failed on $commit"
  mkdir -p "$work/out"
  for t in "${MACS[@]}"; do
    say "dist build $t"
    (cd "$work/src" && dist build --tag="$tag" --artifacts=local --target="$t" --output-format=json \
      > "$work/out/$t-dist-manifest.json" 2> "$work/$t.log") || { tail -30 "$work/$t.log" >&2; die "dist build $t failed"; }
    cp "$work/src/target/distrib/agstew-cli-$t.tar.xz" "$work/src/target/distrib/agstew-cli-$t.tar.xz.sha256" "$work/out/"
  done

  # Check what is about to be staged.
  for t in "${MACS[@]}"; do
    local a="$work/out/agstew-cli-$t.tar.xz" got
    [ "$(cut -d' ' -f1 "$a.sha256")" = "$(sha256 "$a")" ] || die "$a: .sha256 mismatch"
    check_archive_layout "$a" "$t"
    mkdir -p "$work/x/$t" && tar -xJf "$a" -C "$work/x/$t"
    got=$(run_mac "$work/x/$t/agstew-cli-$t/agstew" -V)
    say "$t: $got"
    case "$got" in "agstew $version" | SKIP*) ;; *) die "$t binary reports '$got'" ;; esac
  done

  # The draft: dist's title and body, notes from CHANGELOG.md.
  (cd "$work/src" && dist plan --tag="$tag" --output-format=json > "$work/plan.json" 2>/dev/null) || die "dist plan failed"
  (cd "$work/src" && python3 scripts/release-notes.py "$work/plan.json") > "$work/notes.md" || die "no release notes for $version"
  local title is_pre pre=()
  title=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["announcement_title"])' "$work/plan.json")
  # dist's title is the changelog heading's text as written: `## 0.1.4 - 2026-12-10` titles the
  # release "0.1.4 - 2026-12-10". Releases are titled with the bare version (AGENTS.md).
  [ "$title" = "$version" ] ||
    die "the release title would be '$title': the CHANGELOG.md / CHANGELOG_zh.md heading must be exactly '## $version' (dist uses its text as the title)"
  is_pre=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["announcement_is_prerelease"])' "$work/plan.json")
  if [ "$is_pre" = True ]; then pre=(--prerelease); fi
  # Writes are retried, but never twice: a dropped response may hide a request that succeeded.
  local i
  local rel
  for i in 1 2 3 4; do
    rel=$(releases_of "$tag") || die "could not list the releases (GitHub unreachable?); check for a draft $tag before retrying"
    [ -z "$rel" ] || break
    if ! gh release create "$tag" --repo "$repo" --draft ${pre[@]+"${pre[@]}"} --target "$commit" --title "$title" \
      --notes-file "$work/notes.md" >/dev/null; then sleep $((i * 2)); fi
  done
  rel=$(releases_of "$tag") || die "could not list the releases (GitHub unreachable?); check for a draft $tag"
  [ "$(printf '%s\n' "$rel" | grep -c .)" = 1 ] || die "could not create the draft for $tag (found: ${rel:-none})"
  say "created draft $tag ($title${pre[*]:+, pre-release})"
  mkdir -p "$work/staging"
  for t in "${MACS[@]}"; do
    for f in "agstew-cli-$t.tar.xz" "agstew-cli-$t.tar.xz.sha256" "$t-dist-manifest.json"; do
      cp "$work/out/$f" "$work/staging/staging-$f"
    done
  done
  for i in 1 2 3 4 5; do
    gh release upload "$tag" --repo "$repo" --clobber "$work/staging"/* >/dev/null && break
    [ "$i" = 5 ] && die "upload failed; clean up with: scripts/release-macos.sh discard $tag"
    sleep $((i * 2))
  done
  say "uploaded $(find "$work/staging" -type f | wc -l | tr -d ' ') staged files"

  local before id=""
  before=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  for i in 1 2 3 4; do
    gh workflow run release.yml --repo "$repo" --ref "$ref" -f tag="$tag" -f macos=local || true
    for _ in $(seq 1 10); do
      id=$(gh run list --repo "$repo" --workflow release.yml --event workflow_dispatch --json databaseId,createdAt \
        --jq "[.[] | select(.createdAt >= \"$before\")][0].databaseId // empty" 2>/dev/null || true)
      [ -n "$id" ] && break 2
      sleep 3
    done
  done
  [ -n "$id" ] || die "could not start the Release workflow; retry: gh workflow run release.yml --ref $ref -f tag=$tag -f macos=local"
  say "started the Release workflow (macos=local): https://github.com/$repo/actions/runs/${id:-?}"
  say "when it is green: scripts/release-macos.sh publish $tag   (on failure: scripts/release-macos.sh discard $tag)"
}

# ---------------------------------------------------------------------------------------------
verify() {
  local line id draft prerelease
  line=$(releases_of "$tag") || die "could not list the releases (GitHub unreachable?)"
  [ "$(printf '%s\n' "$line" | grep -c .)" = 1 ] || die "expected one release for $tag, found: ${line:-none}"
  read -r id draft prerelease <<< "$line"
  say "verifying $tag (release $id, draft=$draft, prerelease=$prerelease)"

  local names want
  names=$(ghapi "repos/$repo/releases/$id/assets?per_page=100" --jq '.[].name') || die "could not list the assets of $tag"
  names=$(printf '%s\n' "$names" | grep -v '^staging-' | sort || true)
  want=$(expected_assets | sort)
  [ "$names" = "$want" ] || die "assets differ from the release layout:
$(diff <(echo "$want") <(echo "$names") || true)"
  mkdir -p "$work/dl"
  local assets asset name
  assets=$(ghapi "repos/$repo/releases/$id/assets?per_page=100" --jq '.[] | "\(.id) \(.name)"') ||
    die "could not list the assets of $tag"
  while read -r asset name; do
    fetch_asset "$asset" "$work/dl/$name"
  done <<< "$assets"
  cd "$work/dl"
  say "downloaded $(expected_assets | wc -l | tr -d ' ') assets"

  # Checksums: per-file, sha256.sum, installer, dist-manifest.json, staged copies.
  local f h
  for f in agstew-cli-*.tar.xz source.tar.gz; do
    [ "$(cut -d' ' -f1 "$f.sha256")" = "$(sha256 "$f")" ] || die "$f: .sha256 mismatch"
  done
  [ "$(grep -c . sha256.sum)" = 5 ] || die "sha256.sum should list 5 files"
  while read -r h f; do
    [ -n "$h" ] || continue
    [ "$(sha256 "${f#\*}")" = "$h" ] || die "sha256.sum: ${f#\*} does not match"
  done < sha256.sum
  for t in "${ARCHIVES[@]}"; do
    h=$(sha256 "agstew-cli-$t.tar.xz")
    grep -q "$h" agstew-cli-installer.sh || die "the installer lacks the checksum of agstew-cli-$t.tar.xz"
    python3 - "$h" "agstew-cli-$t.tar.xz" <<'PY' || die "dist-manifest.json lacks the checksum of agstew-cli-$t.tar.xz"
import json, sys
m = json.load(open("dist-manifest.json"))
assert m["artifacts"][sys.argv[2]]["checksums"]["sha256"] == sys.argv[1]
PY
    check_archive_layout "agstew-cli-$t.tar.xz" "$t"
  done
  for t in "${MACS[@]}"; do
    if [ -f "staging-agstew-cli-$t.tar.xz" ]; then
      cmp -s "staging-agstew-cli-$t.tar.xz" "agstew-cli-$t.tar.xz" || die "agstew-cli-$t.tar.xz differs from the staged archive"
    fi
  done
  say "checksums: per-file, sha256.sum, installer and dist-manifest.json all match; archive layouts ok"

  # Binaries.
  local bin got max
  for t in "${ARCHIVES[@]}"; do
    mkdir -p "x/$t" && tar -xJf "agstew-cli-$t.tar.xz" -C "x/$t"
    bin="x/$t/agstew-cli-$t/agstew"
    case "$t" in
      *apple-darwin)
        got=$(run_mac "$bin" -V)
        case "$got" in "agstew $version") ;; SKIP*) say "$t: $got" ;; *) die "$t binary reports '$got'" ;; esac
        say "$t: $(file -b "$bin" | cut -d, -f1 | cut -c1-40): $got" ;;
      *)
        file -b "$bin" | grep -q "ELF 64-bit.*$([ "${t%%-*}" = x86_64 ] && echo x86-64 || echo aarch64)" ||
          die "$t: not an ELF for its architecture: $(file -b "$bin")"
        max=$(strings "$bin" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -t. -k1,1n -k2,2n | tail -1)
        python3 -c 'import sys; v=tuple(map(int,sys.argv[1].split("."))); sys.exit(v > (2,35))' "$max" ||
          die "$t needs glibc $max (> 2.35, Ubuntu 22.04)"
        say "$t: ELF ok, needs glibc <= $max" ;;
    esac
  done

  # Installer and `agstew update`, against a local server holding these files.
  local srv port host_t prev
  srv="$work/srv"
  mkdir -p "$srv/v$version" "$srv/api"
  cp agstew-cli-*.tar.xz agstew-cli-*.sha256 "$srv/v$version/"
  cp agstew-cli-*.tar.xz "$srv/"
  printf '{"tag_name":"v%s"}\n' "$version" > "$srv/api/latest"
  port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
  (cd "$srv" && exec python3 -m http.server "$port" --bind 127.0.0.1 >/dev/null 2>&1) &
  server_pid=$!
  for _ in $(seq 1 50); do curl -fs "http://127.0.0.1:$port/api/latest" >/dev/null && break; sleep 0.1; done

  isolated() { local home=$1; shift; env -i HOME="$home" PATH=/usr/bin:/bin:/usr/sbin:/sbin SHELL=/bin/sh TERM=dumb \
    AGSTEW_NO_AUTO_SETUP=1 AGSTEW_SOCKET="$home/agstew.sock" "$@"; }
  mkdir -p "$work/h1"
  isolated "$work/h1" AGSTEW_CLI_DOWNLOAD_URL="http://127.0.0.1:$port" AGSTEW_CLI_NO_MODIFY_PATH=1 \
    sh agstew-cli-installer.sh > "$work/install.log" 2>&1 || { cat "$work/install.log" >&2; die "the installer failed"; }
  got=$(isolated "$work/h1" "$work/h1/.local/bin/agstew" -V)
  [ "$got" = "agstew $version" ] || die "installed binary reports '$got'"
  say "installer: installed $got into an isolated HOME"

  host_t="$(uname -m | sed 's/arm64/aarch64/')-apple-darwin"
  prev=$(ghapi --paginate "repos/$repo/releases?per_page=100" \
    --jq "[.[] | select(.draft == false and .prerelease == false and .tag_name != \"$tag\")][0].tag_name") ||
    die "could not find the previous release"
  [ -n "$prev" ] && [ "$prev" != null ] || die "no previous release to upgrade from"
  mkdir -p "$work/old/bin" "$work/h2" "$work/oldx"
  retry gh release download "$prev" --repo "$repo" --pattern "agstew-cli-$host_t.tar.xz" --dir "$work/oldx" --clobber >/dev/null ||
    die "could not download $prev's agstew-cli-$host_t.tar.xz"
  tar -xJf "$work/oldx/agstew-cli-$host_t.tar.xz" -C "$work/oldx"
  cp "$work/oldx/agstew-cli-$host_t/agstew" "$work/old/bin/agstew"
  local upd=(AGSTEW_UPDATE_API="http://127.0.0.1:$port/api/latest" AGSTEW_UPDATE_DOWNLOAD="http://127.0.0.1:$port")
  say "update: $(isolated "$work/h2" "${upd[@]}" "$work/old/bin/agstew" update --check 2>&1 | tail -1)"
  isolated "$work/h2" "${upd[@]}" "$work/old/bin/agstew" update --no-reload > "$work/update.log" 2>&1 ||
    { cat "$work/update.log" >&2; die "agstew update from $prev failed"; }
  got=$(isolated "$work/h2" "$work/old/bin/agstew" -V)
  [ "$got" = "agstew $version" ] || die "after update the binary reports '$got'"
  say "update: $prev binary upgraded itself to $got"
  kill "$server_pid" 2>/dev/null || true
  wait "$server_pid" 2>/dev/null || true
  server_pid=""
  cd "$root"
  say "verify $tag: all checks passed"
}

# ---------------------------------------------------------------------------------------------
publish() {
  local line id draft prerelease
  line=$(releases_of "$tag") || die "could not list the releases (GitHub unreachable?)"
  read -r id draft prerelease <<< "$line"
  [ "${draft:-}" = true ] || die "$tag has no draft to publish (${line:-none})"
  verify
  local staged
  staged=$(ghapi "repos/$repo/releases/$id/assets?per_page=100" --jq '.[] | select(.name | startswith("staging-")) | .id') ||
    die "could not list the assets of $tag"
  for a in $staged; do
    if ! ghapi -X DELETE "repos/$repo/releases/assets/$a" --silent >/dev/null; then
      # The delete may have succeeded with the response lost: only fail if the asset is still there.
      if gh api "repos/$repo/releases/assets/$a" --silent >/dev/null 2>&1; then die "could not delete staging asset $a"; fi
    fi
  done
  say "removed $(echo "$staged" | grep -c . || true) staging files"
  local flags=(--draft=false) i
  [ "$prerelease" = true ] || flags+=(--latest)
  for i in 1 2 3 4; do
    gh release edit "$tag" --repo "$repo" "${flags[@]}" >/dev/null && break
    [ "$i" = 4 ] && die "could not publish $tag (still a draft; run publish again)"
    sleep $((i * 2))
  done
  say "published https://github.com/$repo/releases/tag/$tag"
  local n public
  n=$(retry gh release view "$tag" --repo "$repo" --json assets --jq '.assets | length') ||
    die "published, but could not read $tag back: check it with scripts/release-macos.sh verify $tag"
  [ "$n" = "$(expected_assets | wc -l | tr -d ' ')" ] || die "published release has $n assets"
  public=$(curl -fsSL --retry 4 "https://github.com/$repo/releases/download/$tag/sha256.sum" | shasum -a 256 | cut -d' ' -f1) ||
    die "published, but the public download of sha256.sum failed: check it with scripts/release-macos.sh verify $tag"
  say "public download of sha256.sum: $public"
}

discard() {
  local line id draft
  line=$(releases_of "$tag") || die "could not list the releases (GitHub unreachable?)"
  read -r id draft _ <<< "$line"
  [ "${draft:-}" = true ] || die "$tag is not an unpublished draft (${line:-none}); refusing to delete it"
  gh api -X DELETE "repos/$repo/releases/$id" --silent || die "could not delete draft $tag (release $id); check it and run discard again"
  say "deleted draft $tag (release $id); no tag was touched"
}

case "$cmd" in
  stage) stage ;;
  verify) verify ;;
  publish) publish ;;
  discard) discard ;;
  *) die "unknown command $cmd (see --help)" ;;
esac
finished=1
