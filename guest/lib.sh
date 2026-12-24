export HOME=/root PATH=/root/.cargo/bin:/opt/gradle/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LANG=C.UTF-8 TMPDIR=/tmp DEBIAN_FRONTEND=noninteractive
export ANDROID_HOME=/opt/android JAVA_HOME=/usr/lib/jvm/java-21-openjdk-arm64
step() { # name, script
    echo "$1" > /work/now; local t0=$(date +%s%N); timeout -k 9 ${LIMIT:-1800} bash -c "set -eo pipefail; $2" > /tmp/out 2>&1; local rc=$?
    printf 'RESULT %-8s %-44s %7.1f s\n' "$([ $rc = 0 ] && echo ok || echo "FAIL$rc")" "$1" "$(( ($(date +%s%N)-t0)/100000000 ))e-1"
    if [ $rc != 0 ]; then grep -nE "error|Error|FAILED|What went wrong|Caused by|Exception" /tmp/out | head -40; echo ...; tail -45 /tmp/out; fi; return $rc; }
room() { for d in "$@"; do [ -e $d ] && echo "RESULT room   $(du -sm $d | tr '\t' ' ' | sed 's/ / MB /')"; done; }
