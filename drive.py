from phone import *
print(adb("root")); time.sleep(3); adb("wait-for-device")
print(adb("install", "-g", *__import__("glob").glob("apk/*.apk"), t=180)); adb("logcat", "-c")
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(30); shot("start"); show()
print(sh(f"ls -la /data/app/*/{P}*/lib/arm64 /data/data/{P} /data/data/{P}/files /data/data/{P}/databases; dumpsys webviewupdate | head -5"))
sh(f"settings put secure enabled_accessibility_services {P}/{P}.MesaAccessibilityService; settings put secure accessibility_enabled 1"); time.sleep(2)
for n in ui()[:80]: print(n["c"], n["b"], n["t"][:80])
log(r"MesaSpike|mesa_daemon|AndroidRuntime|FATAL")
