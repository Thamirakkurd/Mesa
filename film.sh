set +e
mkdir -p out
adb install -r -g android/app/build/outputs/apk/prod/debug/*.apk
adb shell appops set com.thamir.mesa SYSTEM_ALERT_WINDOW allow
adb shell getprop ro.surface_flinger.supports_background_blur > out/blur.txt
adb shell wm size 1080x2340
adb shell settings put global hide_error_dialogs 1
adb shell settings put secure anr_show_background 0
adb shell pm disable-user --user 0 com.google.android.apps.nexuslauncher; adb shell am force-stop com.google.android.apps.nexuslauncher; sleep 20
film() { # name seconds extras...
  n=$1; t=$2; shift 2
  adb shell am force-stop com.thamir.mesa; adb logcat -c
  adb shell am start -W -n com.thamir.mesa/.LabActivity "$@" >/dev/null; sleep 3
  adb shell input keyevent 4 2>/dev/null; adb shell am start -W -n com.thamir.mesa/.LabActivity "$@" >/dev/null; sleep 1
  adb shell screenrecord --size 540x1170 --bit-rate 6000000 --time-limit $t /sdcard/$n.mp4 &
  sleep 1; adb shell am start -n com.thamir.mesa/.LabActivity --ez go true "$@" >/dev/null
  wait; adb pull /sdcard/$n.mp4 out/ >/dev/null
  adb logcat -d -s DOCK AndroidRuntime AssistantDock MesaLook > out/$n.log
  adb shell dumpsys gfxinfo com.thamir.mesa > out/$n.gfx
}
[ -f only_touch ] || film dark 54 --es theme dark
[ -f only_touch ] || film slow 42 --es theme light --es play moves
adb shell settings put secure show_ime_with_hard_keyboard 1
cat > type.sh <<'T'
sleep 9
w() { log -t DOCK "TOUCH $1"; }
w open; input tap 960 2060; sleep 4; screencap -p /sdcard/t0.png
w field; input tap 400 2051; sleep 5; dumpsys window | grep -E "mCurrentFocus|mInputMethodTarget|imeInputTarget" | head -4 | log -t DOCK
w text; input text "open%syoutube"; sleep 2; screencap -p /sdcard/t1.png
w enter; input keyevent 66; sleep 5; screencap -p /sdcard/t2.png; dumpsys window | grep -E "mCurrentFocus" | head -2 | log -t DOCK
w openagain; input tap 960 2060; sleep 4
w fieldagain; input tap 400 2051; sleep 4; input text "hello"; sleep 1
w back; input keyevent 4; sleep 4; screencap -p /sdcard/t3.png; dumpsys window | grep -E "mCurrentFocus" | head -2 | log -t DOCK
w fieldthird; input tap 400 2051; sleep 4; screencap -p /sdcard/t4.png
w beside; input tap 500 300; sleep 4; screencap -p /sdcard/t5.png; dumpsys window | grep -E "mCurrentFocus" | head -2 | log -t DOCK
T
adb push type.sh /data/local/tmp/type.sh; (sleep 6; adb shell sh /data/local/tmp/type.sh) &
film type 64 --es theme light --es play touch
cat > touch.sh <<'T'
sleep 5
w() { log -t DOCK "TOUCH $1"; }
w tap; input tap 960 2000; w early; input tap 87 2235; sleep 6
w tapagain; input tap 960 2060; sleep 5
w outside; input tap 500 600; sleep 5
w flick; input swipe 960 2000 950 1700 120; sleep 5
w pulldown; input swipe 540 1900 540 2300 200; sleep 5
w drag; input swipe 960 2000 200 900 700; sleep 5
w tapthere; input tap 120 900; sleep 5
w small; input tap 110 2235; sleep 5
w hold; input swipe 120 900 120 900 1200; sleep 3
T
adb push touch.sh /data/local/tmp/touch.sh; (sleep 6; adb shell sh /data/local/tmp/touch.sh) &
film touch 62 --es theme dark --es play touch
for i in 0 1 2 3 4 5; do adb pull /sdcard/t$i.png out/ >/dev/null; done
adb shell screencap -p /sdcard/a.png; adb pull /sdcard/a.png out/end.png
ls -la out
