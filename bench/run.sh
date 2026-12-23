#!/bin/bash
# Compares saku with zypper in throwaway podman containers and prints a
# Markdown table. Usage: bench/run.sh [RUNS]
#
# Every measurement gets a fresh container. The two programs take turns, and
# swap who goes first, so that network changes affect both alike.
set -euo pipefail
cd "$(dirname "$0")/.."

runs=${1:-5}
# The image that `update` and `dup` start from.
snapshot=${SNAPSHOT:-20261216}
# Keep every run inside the same resource limits.
cpus=${CPUS:-4}
memory=${MEMORY:-4g}
raw=$(mktemp)
trap 'rm -f "$raw"' EXIT

for target in outdated current; do
    podman build -q --ignorefile bench/Containerfile.ignore -f bench/Containerfile \
        --build-arg SNAPSHOT="$snapshot" --target "$target" -t "saku-bench:$target" . >&2
done

# once IMAGE SETUP COMMAND: prints the run time in units of 10 µs
once() {
    podman run --rm --cpus "$cpus" --memory "$memory" --memory-swap "$memory" \
        "saku-bench:$1" bash -c '
        # Load both programs and the metadata into the page cache.
        zypper --no-refresh -n search -i bash >/dev/null 2>&1
        saku packages --installed >/dev/null 2>&1
        eval "$1" >/dev/null 2>&1 || { echo "setup failed: $1" >&2; exit 1; }
        start=$(date +%s%N)
        eval "$2" >/tmp/log 2>&1 || { echo "failed: $2" >&2; tail -5 /tmp/log >&2; exit 1; }
        echo $(( ($(date +%s%N) - start) / 10000 ))' _ "$2" "$3"
}

# bench NAME IMAGE SETUP ZYPPER_ARGS SAKU_ARGS
bench() {
    local name=$1 image=$2 setup=$3 zypper="zypper -n $4" saku="saku $5" i tool
    for ((i = 0; i < runs; i++)); do
        for tool in $( ((i % 2)) && echo saku zypper || echo zypper saku); do
            printf '%s\t%s\t%s\n' "$name" "$tool" "$(once "$image" "$setup" "${!tool}" || echo fail)" >>"$raw"
        done
    done
    echo "done: $name" >&2
}

# Without --no-refresh zypper may contact the repositories before any command.
z=--no-refresh
wipe='rm -rf /var/cache/zypp/raw/* /var/cache/zypp/solv/*'
many='git vim nodejs-default'

bench 'repos'                         current  :  "$z repos"                        'repos'
bench 'addrepo'                       current  :  "$z addrepo http://example.com/r r" 'addrepo http://example.com/r r'
bench 'rmrepo'                        current  'zypper -n addrepo http://example.com/r r' "$z removerepo r" 'rmrepo r'
bench 'locks'                         current  'zypper -n addlock vim' "$z locks"   'locks'
bench 'addlock'                       current  :  "$z addlock vim"                  'addlock vim'
bench 'removelock'                    current  'zypper -n addlock vim' "$z removelock vim" 'removelock vim'

bench 'clean'                         current  'zypper -n install --download-only git' "$z clean" 'clean'

bench 'search vim'                    current  :  "$z search -t package vim"        'search vim'
bench 'search -d editor'              current  :  "$z search -d -t package editor"  'search -d editor'
bench 'search -i bash'                current  :  "$z search -i bash"               'search -i bash'
bench 'info git'                      current  :  "$z info git"                     'info git'
bench 'info (2 packages)'             current  :  "$z info bash vim"                'info bash vim'
bench 'packages'                      current  :  "$z packages"                     'packages'
bench 'packages --installed'          current  :  "$z search -i -t package"         'packages --installed'
bench 'packages --updates'            outdated :  "$z list-updates -a"              'packages --updates'
bench 'list-updates -a'               outdated :  "$z lu -a"                        'lu -a'
bench 'patches'                       current  :  "$z patches"                      'patches'
bench 'list-patches --all'            current  :  "$z lp --all"                     'list-patches --all'
bench 'locales'                       current  :  "$z locales"                      'locales'
bench 'services'                      current  :  "$z services"                     'services'
bench 'licenses'                      current  :  "$z licenses"                     'licenses'

bench 'refresh (unchanged)'           current  :  'refresh'                         'refresh'
bench 'refresh --force'               current  :  'refresh --force'                 'refresh --force'
bench 'refresh (no cache)'            current  "$wipe" 'refresh'                    'refresh'

bench 'install --dry-run git'         current  :  "$z install --dry-run git"        "$z install --dry-run git"
bench 'update --dry-run'              outdated :  "$z update --dry-run"             "$z update --dry-run"
bench 'dup --dry-run'                 outdated :  "$z dup --dry-run"                "$z dup --dry-run"

bench 'install sl'                    current  :  "$z install sl"                   "$z install --yes sl"
bench 'install (3 packages)'          current  :  "$z install $many"                "$z install --yes $many"
bench 'install --download-only (3 packages)' current : "$z install --download-only $many" "$z install --yes --download-only $many"
bench 'install (3 packages, already downloaded)' current "zypper -n install --download-only $many" "$z install $many" "$z install --yes $many"
bench 'reinstall sl'                  current  'zypper -n install sl' "$z install --force sl" 'reinstall --yes sl'
bench 'remove git'                    current  'zypper -n install git' "$z remove git" 'remove --yes git'
bench 'update'                        outdated :  "$z update"                       "$z update --yes"
bench 'dup'                           outdated :  "$z dup"                          "$z dup --yes"

python3 -I - "$raw" <<'PY'
import statistics, sys

results = {}
for line in open(sys.argv[1]):
    name, tool, value = line.rstrip("\n").split("\t")
    results.setdefault(name, {"zypper": [], "saku": []})[tool].append(value)

def cell(values):
    times = [int(v) / 100 for v in values if v != "fail"]
    if not times:
        return None, "failed"
    show = lambda ms: f"{ms / 1000:.2f} s" if ms >= 1000 else f"{ms:.0f} ms"
    median = statistics.median(times)
    text = f"{show(median)} ({show(min(times))} – {show(max(times))})"
    failed = len(values) - len(times)
    return median, text + (f", {failed} failed" if failed else "")

print("| saku command | zypper | saku | speedup |\n| --- | --- | --- | --- |")
for name, tools in results.items():
    (z, ztext), (s, stext) = cell(tools["zypper"]), cell(tools["saku"])
    ratio = f"{z / s:.1f}x" if z and s else "-"
    print(f"| `{name}` | {ztext} | {stext} | {ratio} |")
PY
