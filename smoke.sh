set +e
P=com.thamir.mesa
shot() { adb exec-out screencap -p > s.png; python3 - "$1" <<'P'
import subprocess,base64,sys
subprocess.run(["convert","s.png","-resize","360x","-quality","45","s.jpg"])
b=base64.b64encode(open("s.jpg","rb").read()).decode()
for i in range(0,len(b),3000): print(f"SHOT {sys.argv[1]} {b[i:i+3000]}")
P
}
which convert || sudo apt-get install -y -qq imagemagick >/dev/null
adb shell getprop ro.product.cpu.abilist
adb install -g apk/*.apk
adb logcat -c
adb shell am start -W -n $P/.MainActivity
sleep 45; shot start
adb shell pidof $P; adb shell dumpsys activity activities | grep -m3 -i "resumed"
adb shell uiautomator dump /sdcard/u.xml >/dev/null; adb shell cat /sdcard/u.xml | tr '>' '>\n' | grep -oE 'text="[^"]+"|content-desc="[^"]+"' | head -60
echo "=== log"; adb logcat -d -v brief | grep -iE "mesa|AndroidRuntime|FATAL|libc  " | grep -viE "ActivityManager|PackageManager|dex2oat|installd" | cut -c1-260 | head -150
