#!/usr/bin/env bash
# shellcheck disable=SC2016 # single-quoted snippets are code for another shell, not expansions
# Checks the maintainer scripts (scripts/*.sh): every failure must end in a non-zero exit status.
#
#   scripts/test-scripts.sh            # shellcheck when installed, then the tests
#   scripts/test-scripts.sh --strict   # fail when shellcheck is not installed (CI)
#
# 1. shellcheck on every script (skipped with a note when it is not installed, unless --strict).
# 2. Syntax check with every bash at hand, macOS's /bin/bash 3.2 included.
# 3. The EXIT-trap guard of release-macos.sh, taken from the script itself, against the bash 3.2
#    behaviour that made `stage v0.1.4` stop with status 0: a fatal error (unbound variable under
#    `set -u`) raised where `set -e` is suspended (`cmd || ...`) exits 0 when an EXIT trap is set.
# 4. release.yml: the marked hand edits match what ci-local.sh requires, and the host job's
#    Cleanup step (taken from the workflow) still fills artifacts/ when the artifact re-download
#    missed files (the race that dropped dist-manifest.json from v0.1.9).
# 5. release-notes.py with every python3 at hand, macOS's /usr/bin/python3 (3.9) included: it
#    swaps dist's notes for the CHANGELOG.md section (`stage v0.1.10` stopped on 3.9's
#    `TypeError` for `str | None` before its draft).
# 6. On macOS: release-macos.sh (stage, verify, publish, discard) and ci-local.sh against a fake
#    `gh` (GitHub unreachable, commit not pushed, a CI run that will not stop, a normal run) and a
#    no-op `sleep`, run with /bin/bash: each failure exits non-zero and each success exits 0.
# Runs offline, writes only under a temporary directory, never touches GitHub.
set -euo pipefail

strict=0
for a in "$@"; do
  case "$a" in
    --strict) strict=1 ;;
    -h | --help) sed -n '3,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    *) echo "test-scripts: unknown argument $a (see --help)" >&2; exit 2 ;;
  esac
done

root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/agstew-test-scripts.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
failures=0
pass() { echo "test-scripts: ok   $*"; }
fail() { echo "test-scripts: FAIL $*" >&2; failures=$((failures + 1)); }

# Runs "$@" with output in $tmp/out; expects exit status class $1 (0 or nonzero) and, when given,
# the text $2 in the output.
expect() {
  local want=$1 text=$2 name=$3 rc=0
  shift 3
  "$@" > "$tmp/out" 2>&1 || rc=$?
  if { [ "$want" = 0 ] && [ "$rc" != 0 ]; } || { [ "$want" = nonzero ] && [ "$rc" = 0 ]; }; then
    fail "$name: exit status $rc, expected $want"; sed 's/^/    /' "$tmp/out" >&2; return 0
  fi
  if [ -n "$text" ] && ! grep -qF -- "$text" "$tmp/out"; then
    fail "$name: output lacks '$text'"; sed 's/^/    /' "$tmp/out" >&2; return 0
  fi
  pass "$name (exit $rc)"
}

# 1. shellcheck
if command -v shellcheck >/dev/null; then
  if shellcheck -s bash "$root"/scripts/*.sh; then pass "shellcheck"; else fail "shellcheck"; fi
elif [ "$strict" = 1 ]; then
  fail "shellcheck is not installed (--strict)"
else
  echo "test-scripts: note: shellcheck not installed, skipped (brew install shellcheck)"
fi

# 2. syntax, with every bash available
shells=("$(command -v bash)")
if [ -x /bin/bash ] && [ "$(/bin/bash -c 'echo "$BASH_VERSION"')" != "$("${shells[0]}" -c 'echo "$BASH_VERSION"')" ]; then
  shells+=(/bin/bash)
fi
for sh in "${shells[@]}"; do
  for f in "$root"/scripts/*.sh; do
    if "$sh" -n "$f"; then :; else fail "$sh -n $(basename "$f")"; fi
  done
  pass "syntax ($("$sh" -c 'echo "bash $BASH_VERSION"'))"
done

# 3. release-macos.sh's EXIT-trap guard, extracted from the script.
sed -n '/^finished=0$/,/^trap cleanup EXIT$/p' "$root/scripts/release-macos.sh" > "$tmp/guard.sh"
grep -q '^trap cleanup EXIT$' "$tmp/guard.sh" || fail "release-macos.sh: guard block (finished=0 ... trap cleanup EXIT) not found"
# The fault: an unbound variable inside a `|| ...` list, in a function. (stage v0.1.4 tripped on an
# empty array, which only bash < 4.4 counts as unbound; a variable never set is unbound in all.)
fault='f() { for i in 1 2; do true "$never_set" || true; done; }; f'
for sh in "${shells[@]}"; do
  v=$("$sh" -c 'echo "${BASH_VERSINFO[0]}"')
  # Without the guard: report whether this bash has the problem at all (bash 3.2 does).
  printf 'set -euo pipefail\ntrap "true" EXIT\n%s\nfinished=1\n' "$fault" > "$tmp/bare.sh"
  rc=0; "$sh" "$tmp/bare.sh" >/dev/null 2>&1 || rc=$?
  echo "test-scripts: note: bash $v without the guard exits $rc after the fault"
  for case in fault ok; do
    {
      echo 'set -euo pipefail'
      echo "root=$tmp; work=$tmp/work-$case; mkdir -p \"\$work\"; cmd=stage; tag=v0.0.0; server_pid=''"
      cat "$tmp/guard.sh"
      [ "$case" = fault ] && echo "$fault"
      echo 'finished=1'
    } > "$tmp/guarded-$case.sh"
  done
  # Where bash itself exits 0 (3.2), the guard must step in and say so; elsewhere bash's own
  # non-zero status is kept.
  if [ "$rc" = 0 ]; then want_text="stopped before finishing"; else want_text=""; fi
  expect nonzero "$want_text" "release-macos guard, bash $v: a fatal error in a || list exits non-zero" \
    "$sh" "$tmp/guarded-fault.sh"
  expect 0 "" "release-macos guard, bash $v: a finished run exits 0" "$sh" "$tmp/guarded-ok.sh"
done

# 4. release.yml: its hand edits are all there and numbered 1/N..N/N, N being what ci-local.sh
#    requires; the host job's Cleanup step, taken from the workflow, run as GitHub runs it
#    (`bash -e`) on a download that missed artifacts uploaded just before it (v0.1.9 lost
#    dist-manifest.json that way) must still put every asset in artifacts/.
wf="$root/.github/workflows/release.yml"
want=$(sed -n "s/.*grep -c 'agstew hand edit' .*release.yml)\" = \([0-9]*\) .*/\1/p" "$root/scripts/ci-local.sh")
marks=$(grep -o 'agstew hand edit [0-9]*/[0-9]*' "$wf" | awk '{print $4}' | tr '\n' ' ')
seq_marks=$(i=1; while [ "$i" -le "${want:-0}" ]; do printf '%s/%s ' "$i" "$want"; i=$((i + 1)); done)
if [ -n "$want" ] && [ "$marks" = "$seq_marks" ]; then
  pass "release.yml: $want hand edits numbered 1/$want..$want/$want, as ci-local.sh requires"
else
  fail "release.yml hand edits '$marks', ci-local.sh requires ${want:-?} numbered 1/N..N/N"
fi
awk '/^      - name: Cleanup$/ { c = 1; next }
     c && /^        run: \|$/ { r = 1; next }
     r && /^          / { print substr($0, 11); next }
     r { exit }' "$wf" > "$tmp/cleanup.sh"
grep -q 'dist-manifest.json' "$tmp/cleanup.sh" || fail "release.yml: host job's Cleanup step not found"
host="$tmp/host"
mkdir -p "$host/target/distrib" "$host/artifacts"
echo '{"global":1}' > "$host/dist-manifest.json"
for f in agstew-cli-x.tar.xz agstew-cli-x.tar.xz.sha256 sha256.sum plan-dist-manifest.json x-dist-manifest.json; do
  echo "$f" > "$host/target/distrib/$f"
done
# The re-download got the plan manifest and the archive, not its checksum nor the host's manifest.
cp "$host/target/distrib/plan-dist-manifest.json" "$host/target/distrib/agstew-cli-x.tar.xz" "$host/artifacts/"
expect 0 "agstew-cli-x.tar.xz.sha256 missing from the artifact download" \
  "release.yml Cleanup: runs under bash -e" sh -c 'cd "$1" && bash -e "$2"' _ "$host" "$tmp/cleanup.sh"
got=$(cd "$host/artifacts" && for f in *; do printf '%s ' "$f"; done)
if [ "$got" = "agstew-cli-x.tar.xz agstew-cli-x.tar.xz.sha256 dist-manifest.json sha256.sum " ] &&
  [ "$(cat "$host/artifacts/dist-manifest.json")" = '{"global":1}' ]; then
  pass "release.yml Cleanup: the host's dist-manifest.json and every missed asset end up in artifacts/"
else
  fail "release.yml Cleanup: artifacts/ holds '$got'"
fi

# 5. release-notes.py, with every python3 at hand.
notes="$tmp/notes"
mkdir -p "$notes"
printf '# Changelog\n\n## 9.9.9\n\n- new notes\n\n## 9.9.8\n\n- old\n' > "$notes/CHANGELOG.md"
printf '{"releases":[{"app_version":"9.9.9"}],"announcement_changelog":"- dist notes","announcement_github_body":"## Release Notes\\n\\n- dist notes\\n\\n## Install"}\n' > "$notes/m.json"
pys=""
for py in "$(command -v python3 || true)" /usr/bin/python3; do
  [ -x "$py" ] || continue
  case " $pys " in *" $py "*) continue ;; esac
  pys="$pys $py"
  expect 0 "- new notes" "release-notes.py, $("$py" --version 2>&1): CHANGELOG.md section replaces dist's notes" \
    sh -c 'cd "$1" && exec "$2" -I "$3" m.json' _ "$notes" "$py" "$root/scripts/release-notes.py"
done
[ -n "$pys" ] || fail "release-notes.py: no python3 found"

if [ "$(uname -s)" != Darwin ]; then
  echo "test-scripts: note: the release-macos.sh / ci-local.sh runs need macOS; skipped"
else
  # 5. Fake tools: `gh` answers per $GH_STUB, `sleep` returns at once, `git fetch` fails (offline).
  bin="$tmp/bin"
  mkdir -p "$bin"
  real_git=$(command -v git)
  cat > "$bin/gh" <<'GH'
#!/bin/sh
# Fake gh. GH_STUB: down (GitHub unreachable), unpushed (commit 404), stuck (the CI run never
# stops), ok (everything works). `gh repo view` always answers.
echo "gh $*" >> "$GH_LOG"
case "$1 $2" in
  "repo view") echo owner/repo; exit 0 ;;
esac
[ "$GH_STUB" = down ] && { echo "Get \"https://api.github.com/\": EOF" >&2; exit 1; }
case "$*" in
  *"/commits/"*)
    [ "$GH_STUB" = unpushed ] && { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
    exit 0 ;;
  "api -X POST"*) exit 0 ;;
  "pr list"*) echo 7 ;;
  "label list"*) echo macos-local ;;
  "pr edit"*) exit 0 ;;
  "run list"*) echo "99 in_progress null" ;;
  "run cancel"*) [ "$GH_STUB" = stuck ] && exit 1; touch "$GH_LOG.cancelled" ;;
  "run view"*) if [ -f "$GH_LOG.cancelled" ]; then echo completed; else echo in_progress; fi ;;
  "run rerun"*) exit 0 ;;
  *) echo "fake gh: unexpected: gh $*" >&2; exit 1 ;;
esac
GH
  printf '#!/bin/sh\nexit 0\n' > "$bin/sleep"
  printf '#!/bin/sh\nexit 0\n' > "$bin/cargo"
  printf '#!/bin/sh\n[ "$1" = fetch ] && exit 1\nexec "%s" "$@"\n' "$real_git" > "$bin/git"
  chmod +x "$bin"/*
  export GH_LOG="$tmp/gh.log"
  stubbed() { rm -f "$GH_LOG" "$GH_LOG.cancelled"; GH_STUB=$1; shift; env GH_STUB="$GH_STUB" PATH="$bin:$PATH" "$@"; }

  # release-macos.sh: every subcommand, GitHub unreachable -> non-zero.
  for sub in stage verify publish discard; do
    expect nonzero "release-macos:" "release-macos.sh $sub, GitHub unreachable: non-zero" \
      stubbed down /bin/bash "$root/scripts/release-macos.sh" "$sub" v0.0.0-test.1
  done

  # ci-local.sh: in a scratch repository whose commit already passed (no cargo run).
  repo="$tmp/repo"
  mkdir -p "$repo/.github/workflows"
  printf '# agstew hand edit\n%.0s' 1 2 3 4 > "$repo/.github/workflows/release.yml"
  (cd "$repo" && "$real_git" init -q && "$real_git" add -A &&
    "$real_git" -c user.name=t -c user.email=t@example.invalid commit -q -m t)
  sha=$(cd "$repo" && "$real_git" rev-parse HEAD)
  mkdir -p "$repo/.git/agstew-ci-local"
  echo "test stamp" > "$repo/.git/agstew-ci-local/$sha"
  ci() { (cd "$repo" && stubbed "$1" /bin/bash "$root/scripts/ci-local.sh"); }
  expect nonzero "could not" "ci-local.sh, GitHub unreachable: non-zero" ci down
  expect 0 "not on GitHub yet" "ci-local.sh, commit not pushed: exit 0" ci unpushed
  expect nonzero "finish by hand" "ci-local.sh, the CI (macOS) run will not stop: non-zero" ci stuck
  expect 0 "re-ran CI (macOS) run 99" "ci-local.sh, normal run: cancels, re-runs, exit 0" ci ok
  expect 0 "already passed" "ci-local.sh --no-post, commit already passed: exit 0" \
    sh -c 'cd "$1" && shift && exec "$@"' _ "$repo" env PATH="$bin:$PATH" GH_STUB=down /bin/bash "$root/scripts/ci-local.sh" --no-post
fi

if [ "$failures" != 0 ]; then
  echo "test-scripts: $failures failed" >&2
  exit 1
fi
echo "test-scripts: all passed"
