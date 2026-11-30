#!/usr/bin/env bash
set -euo pipefail

jar=${1:?Provide the TLC JAR}
output=${2:?Provide a directory for the counterexample logs}
mkdir -p "$output"
cd "$(dirname "$0")"
for invariant in NoStaleApply ShownIsConfirmed FailedSwitchKeepsState IdleMeansSettled DialogBelongsToAttempt RestartKeepsShownConfirmed; do
    status=0
    java -XX:+UseParallelGC -jar "$jar" -workers 1 \
        -metadir "$output/states-$invariant" -config "Current-$invariant.cfg" CurrentSession.tla \
        > "$output/$invariant.log" 2>&1 || status=$?
    cat "$output/$invariant.log"
    test "$status" -ne 0
    grep -F "Invariant $invariant is violated." "$output/$invariant.log"
done

