#!/usr/bin/env bash
# Benchmarks `status` across 100, 500 and 1,000 local repos against whichever of mani, gita and gfold
# are installed. Needs hyperfine and a release build of regatta (`cargo build --release`).
# Usage: bench/bench.sh [sizes...]   e.g. bench/bench.sh 100 1000
# Writes regatta-bench-<size>.md tables to the current folder. JOBS and RUNS override the defaults.
set -euo pipefail

REGATTA="${REGATTA:-$(cd "$(dirname "$0")/.." && pwd)/target/release/regatta}"
SIZES=("${@:-100 500 1000}")
WORK="$(mktemp -d)"
# Same concurrency for every tool that has a knob (regatta's default: 2 × CPUs).
JOBS="${JOBS:-$(( $(getconf _NPROCESSORS_ONLN) * 2 ))}"
RUNS="${RUNS:-5}"
trap 'rm -rf "$WORK"' EXIT

command -v hyperfine >/dev/null || { echo "hyperfine is required: https://github.com/sharkdp/hyperfine" >&2; exit 1; }
[ -x "$REGATTA" ] || { echo "build first: cargo build --release" >&2; exit 1; }

make_repos() { # $1 = folder, $2 = count
  mkdir -p "$1"
  for i in $(seq 1 "$2"); do
    local repo="$1/repo-$i"
    git init -q -b main "$repo"
    for f in $(seq 1 20); do echo "line $f" > "$repo/file-$f.txt"; done
    git -C "$repo" add .
    git -C "$repo" -c user.name=bench -c user.email=bench@example.com commit -qm init
    # Every tenth repo has local changes.
    if (( i % 10 == 0 )); then echo change >> "$repo/file-1.txt"; fi
  done
}

for n in ${SIZES[@]}; do
  dir="$WORK/ws-$n"
  echo "== $n repos =="
  make_repos "$dir" "$n"
  (cd "$dir" && "$REGATTA" init >/dev/null)
  commands=("$REGATTA -C $dir -j $JOBS status")
  names=("regatta status")
  if command -v mani >/dev/null; then
    (cd "$dir" && mani init >/dev/null 2>&1 || true)
    commands+=("mani -c $dir/mani.yaml exec --all --parallel --forks $JOBS 'git status --porcelain --branch'")
    names+=("mani exec git status")
  fi
  if command -v gita >/dev/null; then
    export XDG_CONFIG_HOME="$WORK/gita-config-$n"
    gita add -r "$dir" >/dev/null 2>&1 || true
    commands+=("gita ll")
    names+=("gita ll")
  fi
  if command -v gfold >/dev/null; then
    commands+=("gfold $dir")
    names+=("gfold")
  fi
  args=()
  for i in "${!commands[@]}"; do args+=(--command-name "${names[$i]}" "${commands[$i]}"); done
  hyperfine --warmup 1 --runs "$RUNS" --export-markdown "regatta-bench-$n.md" "${args[@]}"
done
