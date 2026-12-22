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
film dark 48 --es theme dark
film slow 42 --es theme light --es play moves
adb shell screencap -p /sdcard/a.png; adb pull /sdcard/a.png out/end.png
ls -la out
