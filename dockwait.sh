#!/bin/bash
R=$(cat /tmp/dock_run); for i in $(seq 1 ${1:-65}); do J=$(gh api "repos/Thamirakkurd/mesa/actions/runs/$R/jobs" --jq '.jobs[]|[.id,.status,(.conclusion//"-")]|@tsv'); echo "$J" | grep -q completed && break; sleep 8; done; echo "$J"
echo "$J" | grep -q completed || exit
gh api repos/Thamirakkurd/mesa/actions/jobs/$(echo "$J"|cut -f1)/logs | sed 's/^[^ ]* //; s/\x1b\[[0-9;]*m//g' > /tmp/dock.log; grep -E "^e: |error:|FAILED|Exception" /tmp/dock.log | head -20
rm -rf /tmp/dockout; git clone -q --depth 1 -b lab/dock-out https://github.com/Thamirakkurd/mesa /tmp/dockout && ls -la /tmp/dockout && cat /tmp/dockout/blur.txt && head -20 /tmp/dockout/dark.log
