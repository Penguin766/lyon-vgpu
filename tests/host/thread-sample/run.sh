#!/usr/bin/env bash
# Sample where one thread of a running host process spends its user time:
# its instruction pointer and the code addresses on its stack, every PERIOD
# microseconds of the thread's CPU time (default 50), for SECONDS.
#
#   run.sh PID THREAD SECONDS [FILTER [KEY...]]
#
# THREAD is a thread id, or a thread name prefix (npt-ring for Neptune's ring
# threads), which picks the matching thread that has used the most CPU so far.
# FILTER and KEYs are passed to tsym.py: FILTER picks the samples with that
# function on the stack, KEYs split them by their innermost caller. Example,
# with a D3D12 program running in the guest:
#
#   pid=$(grep 'created Neptune context.*Game.exe' qemu.log | tail -1 | sed 's/.*server\[\([0-9]*\)\].*/\1/')
#   run.sh $pid npt-ring 8 CreateCommandList vkAllocateCommandBuffers d3d12_command_list_Reset
#
# Needs perf_event_paranoid <= 2 and a process of one's own; the target keeps
# running (no ptrace). Set PERIOD to change the sampling interval, KEEP=DIR to
# keep the raw samples and the copy of the process's maps.
set -euo pipefail
[[ $# -ge 3 ]] || { sed -n '2,20p' "$0"; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
pid=$1 thread=$2 secs=$3; shift 3
work=${KEEP:-$(mktemp -d)}
[[ -n ${KEEP:-} ]] && mkdir -p "$work" || trap 'rm -rf "$work"' EXIT

if [[ $thread =~ ^[0-9]+$ ]]; then
  tid=$thread
else
  tid= best=-1
  for t in /proc/"$pid"/task/*; do
    [[ $(cat "$t/comm" 2>/dev/null) == "$thread"* ]] || continue
    cpu=$(awk '{print $14 + $15}' "$t/stat")
    if (( cpu > best )); then best=$cpu tid=${t##*/}; fi
  done
  [[ -n $tid ]] || { echo "no thread of $pid named $thread*" >&2; exit 1; }
fi
echo "sampling thread $tid ($(cat /proc/"$pid"/task/"$tid"/comm)) of $pid for $secs s" >&2

gcc -O2 -Wall -o "$work/tsample" "$here/tsample.c"
cp /proc/"$pid"/maps "$work/maps.txt"
"$work/tsample" "$pid" "$tid" "$secs" $(( ${PERIOD:-50} * 1000 )) "$work/samples.txt"
python3 -I "$here/tsym.py" "$work/maps.txt" "$work/samples.txt" "$@"
