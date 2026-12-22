#!/usr/bin/env bash
# Runs the measurements, interleaved, and writes results/<set>.tsv and a summary.
#   ./run.sh micro|bundle|youtube [rounds] [engine ...]
# Build first (see README.md). Close other programs; don't build at the same time.
# TRIAL_TARGETS: a folder holding t-<engine> target folders, if not <engine>/target.
set -euo pipefail
cd "$(dirname "$0")"
set_name=${1:-micro}; rounds=${2:-7}; shift $(( $# > 2 ? 2 : $# ))
engines=("$@"); [ ${#engines[@]} -gt 0 ] || engines=(boa quickjs v8 v8-jitless)
case $set_name in
    micro) cases=("work" "jobs 300" "host" "dom" "startup" "idle 8") ;;
    bundle) cases=("file .cache/bundle.js" "file .cache/bundle.js .cache/page.html") ;;
    youtube) cases=("page https://www.youtube.com/results?search_query=rust ytd-video-renderer|#video-title 20") ;;
    *) echo "unknown set $set_name" >&2; exit 2 ;;
esac
mkdir -p results
out=results/$set_name.tsv
: > "$out"; rm -f results/"$set_name"-*.stderr
for ((r = 1; r <= rounds; r++)); do
    for c in "${cases[@]}"; do
        # Rotate the order so no engine always runs first.
        for ((i = 0; i < ${#engines[@]}; i++)); do
            e=${engines[$(((i + r) % ${#engines[@]}))]}
            dir=${e%-jitless}
            exe=$dir/target/release/engine-bench.exe
            [ -z "${TRIAL_TARGETS:-}" ] || exe=$TRIAL_TARGETS/t-$dir/release/engine-bench.exe
            flags=; [ "$e" = "$dir" ] || flags=--jitless
            read -ra args <<< "$c"
            args=("${args[@]//|/ }")
            label=${args[0]}; [ "$label" != file ] || [ ${#args[@]} -lt 3 ] || label=file-in-page
            code=0
            lines=$(OXIDE_V8_FLAGS=$flags timeout 180 "$exe" "${args[@]}" 2>> "results/$set_name-$e.stderr") || code=$?
            printf '%s\n' "exit $code" "$lines" | tr -d '\r' |
                awk -v p="$r\t$label\t$e" 'NF { k = $1; sub(/^[^ ]+ ?/, ""); print p "\t" k "\t" $0 }' >> "$out"
        done
    done
done
# case, key, engine, median [min..max] n (or the distinct texts).
perl -F'\t' -lane '
    my $id = "$F[1]\t$F[3]\t$F[2]"; push @o, $id unless $v{$id}; push @{$v{$id}}, $F[4];
    END { for (sort @o) { my @x = @{$v{$_}};
        if (grep { !/^-?[\d.]+$/ } @x) { my %s; print "$_\t", join(" // ", grep { !$s{$_}++ } @x) }
        else { @x = sort { $a <=> $b } @x; print "$_\t$x[int(@x/2)] [$x[0]..$x[-1]] n=" . @x } } }
' "$out" | tee "results/$set_name.summary.txt"
