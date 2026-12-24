#!/bin/bash
# On an Android 16 emulator: real apps live inside another app's page, and a walk through all their pages.
set -x; mkdir -p out; L=com.thamir.mesa.live
adb install -r live.apk; for a in apks/*.apk; do adb install -r -g "$a"; done
adb shell settings put global hide_error_dialogs 1; adb shell settings put global anr_show_background 0
adb shell settings put secure show_ime_with_hard_keyboard 1
adb shell settings put system screen_off_timeout 1800000
P=$(adb shell pm path $L | head -1 | cut -d: -f2 | tr -d '\r')
helper() { adb shell "CLASSPATH=$P app_process / com.thamir.mesa.driver.Lab $*"; }
shot() { adb exec-out screencap -p > out/$1.png; }
name() { adb shell cmd package resolve-activity --brief $1 | tail -1 | tr -d '\r'; }
one() { # package, name
  local c; c=$(name $1); adb shell am force-stop $L; adb shell pkill -f driver.Lab; sleep 1; adb logcat -c
  adb shell am start -W -n $L/com.thamir.mesa.LabActivity --es app "$c"; sleep 3
  (helper live $L.link > out/$2.helper.txt 2>&1 &); sleep 14; shot $2-1
  adb shell dumpsys display | grep -m2 "mesa-live"
  D=$(adb logcat -d -s LIVE | grep -o "display [0-9]*" | tail -1 | cut -d' ' -f2); echo "$2 on display $D"
  adb shell dumpsys activity activities | grep -E "Display #|topResumedActivity|ResumedActivity" | head -12
}
tap() { adb shell input tap $1 $2; sleep ${3:-3}; }
one org.localsend.localsend_app localsend
tap 875 1975; shot localsend-2; adb shell input swipe 540 1600 540 700 500; sleep 2; shot localsend-3
tap 180 180; shot localsend-4; tap 180 180; tap 540 1975; shot localsend-5
one com.junkfood.seal seal
tap 502 1795; shot seal-2; tap 500 860; shot seal-3; adb shell dumpsys input_method | grep -E "mCurTokenDisplayId|mInputShown|mCurFocusedWindowClient|mDisplayId" | head
adb shell input keyboard text hello; sleep 2; shot seal-4; adb shell input keyevent KEYCODE_BACK; sleep 1; tap 130 1110; tap 540 2240; adb shell input text "blue"; sleep 2; shot seal-5
one de.danoeh.antennapod antennapod
tap 850 1975; shot antennapod-2; tap 1000 1975; shot antennapod-3
for t in out/*.helper.txt; do echo "== $t"; cat $t; done
adb logcat -d | grep -E "LIVE|SecurityException|Launch on display" | tail -30
adb shell pkill -f driver.Lab; adb shell am force-stop $L
for p in org.localsend.localsend_app com.junkfood.seal de.danoeh.antennapod; do
  adb shell am force-stop $p; adb shell mkdir -p /data/local/tmp/w; adb shell rm -f "/data/local/tmp/w/*"
  timeout 260 adb shell "CLASSPATH=$P app_process / com.thamir.mesa.driver.Lab walk $(name $p) /data/local/tmp/w 150" 2>&1 | tail -50
  mkdir -p out/walk-$p; adb pull /data/local/tmp/w/. out/walk-$p > /dev/null; ls out/walk-$p | wc -l
done
exit 0
