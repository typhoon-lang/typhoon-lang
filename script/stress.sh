#!/usr/bin/env bash
# The C stress tests, built to stall at random inside race windows.
#   script/stress.sh SEED [address|thread]
# The second argument also checks for memory errors or data races (not on Windows).
set -euo pipefail
seed=$1 sanitizer=${2:-}
dir=target/stress-${sanitizer:-plain}
export ASAN_OPTIONS=detect_leaks=0 TSAN_OPTIONS=halt_on_error=1

clang=(-DCMAKE_C_COMPILER=clang -DCMAKE_ASM_COMPILER=clang)
if [ "${OS:-}" = Windows_NT ]; then clang=(); fi # Visual Studio, as in Cargo
cmake -S crates/runtime -B "$dir" "${clang[@]}" -DCMAKE_BUILD_TYPE=RelWithDebInfo \
  -DBUILD_TESTS=ON -DTY_DEBUG_LOG=OFF -DTY_CHAOS=ON -DTY_SANITIZER="$sanitizer"
cmake --build "$dir" --config RelWithDebInfo --parallel \
  --target test_coro_stress test_net_stress test_sched_races test_memory_lifetime
if [ -d "$dir/RelWithDebInfo" ]; then dir=$dir/RelWithDebInfo; fi # Visual Studio

for i in 1 2 3 4 5; do "$dir/test_coro_stress" "$seed$i"; done
# A round leaves 1,400 local ports reserved for a while, and one of
# test_sched_races 2,000: 10,200 in all. macOS has 16,384 and frees them after
# 30 seconds, so wait for those of an earlier run.
if [ "$(uname)" = Darwin ]; then
  while [ "$(netstat -an -p tcp | grep -c TIME_WAIT)" -gt 5000 ]; do sleep 1; done
fi
for _ in 1 2 3; do "$dir/test_net_stress"; done
for _ in 1 2 3; do "$dir/test_sched_races"; "$dir/test_memory_lifetime"; done
