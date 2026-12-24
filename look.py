import time
from phone import *
M="com.thamir.mesa"
for a in ("mini","like","terra"): print(a, adb("install","-r","-t",f"apks/{a}.apk",t=120).strip()[-60:])
for a in ("like-test","terra-test","like-other"): adb("push",f"apks/{a}.apk",f"/data/local/tmp/{a}.apk"); print(a, sh(f"run-as {M} sh -c 'mkdir -p files && cat /data/local/tmp/{a}.apk > files/{a}.apk && ls -la files/{a}.apk'").strip())
sh("settings put system screen_off_timeout 1800000"); sh("input keyevent 82")
def says(): log("LABSAYS|LabActivity|AndroidRuntime: ",12)
def ask(apk): sh("logcat -c"); sh(f"am force-stop {M}"); sh(f"am start -W -n {M}/.LabActivity --es apk {apk}"); time.sleep(3)
print("== 1. not allowed yet"); ask("like-test.apk"); show(12); shot("settings"); says()
sh(f"appops set {M} REQUEST_INSTALL_PACKAGES allow")
print("== 2. first time: Android asks"); ask("like-test.apk"); show(12); shot("asks"); says()
print("== 3. no"); tap("Cancel",exact=True,wait=2); says()
print("== 4. yes"); ask("like-test.apk"); tap("Install",exact=True,wait=6); says(); shot("done")
print("== 5. again: without a question"); ask("like-test.apk"); time.sleep(3); show(6); says()
print("== 6. from another computer"); ask("like-other.apk"); time.sleep(2); show(8); tap("Update",exact=True,wait=3); says()
print("== 7. TerraSync"); ask("terra-test.apk"); tap("Install",exact=True,wait=8); says()
print("== 8. open"); sh("logcat -c"); sh(f"am force-stop {M}"); sh(f"am start -n {M}/.LabActivity --es open com.example.like.mesatest"); time.sleep(4); show(6); shot("open"); says()
print(sh("pm list packages | grep -i 'like\\|terra'"))
sh("input keyevent 3"); time.sleep(2); sh("input swipe 540 1900 540 500 200"); time.sleep(3); show(60); shot("all",700)
