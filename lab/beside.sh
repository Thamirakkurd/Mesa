#!/bin/bash
# On an Android 16 emulator: the real app and the test app beside each other, and the test app at work.
set -x
mkdir -p out; T=com.thamir.mesa.mesatest; R=com.thamir.mesa
shot() { adb exec-out screencap -p > out/$1.png; }
adb wait-for-device; adb shell getprop ro.product.cpu.abilist
adb install -r real/*.apk; adb install -r test/*.apk; echo "installed: $?"
adb shell pm list packages | grep thamir
adb shell pm grant $T android.permission.POST_NOTIFICATIONS
adb logcat -c
adb shell am start -W -n $T/com.thamir.mesa.MainActivity; sleep 45; shot test1
adb shell pidof $T; adb shell ps -A | grep -i mesa
adb shell dumpsys activity activities | grep -m3 -i "resumed"
adb logcat -d | grep -iE "FATAL|AndroidRuntime|mesa" | grep -vE "chromium|cr_" | tail -60 > out/log.txt; cat out/log.txt | cut -c1-220
adb shell am start -W -n $R/com.thamir.mesa.MainActivity; sleep 25; shot real1
adb shell pidof $T $R
adb shell input keyevent KEYCODE_HOME; sleep 3; adb shell input swipe 540 1900 540 500 300; sleep 4; shot drawer
adb shell dumpsys package $T | grep -E "versionName|authority|Provider\{|permission com" | head -20
