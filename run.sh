adb root; sleep 3; adb wait-for-device
adb push probe wrapped /data/local/tmp/
adb shell 'mkdir -p /data/app/zz/lib; cp /data/local/tmp/probe /data/local/tmp/wrapped /data/app/zz/lib/; chmod 755 /data/app/zz/lib/*'
adb shell 'grep -n "^dir\." /linkerconfig/ld.config.txt'
echo "== from an app folder"; adb shell /data/app/zz/lib/probe 2>&1
echo "== wrapped"; adb shell /data/app/zz/lib/wrapped 2>&1
echo "== with /vendor/lib64 on the path"; adb shell 'LD_LIBRARY_PATH=/vendor/lib64 /data/app/zz/lib/probe' 2>&1 | tail -3
true
