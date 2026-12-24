apk = glob.glob("sz/*.apk")[0]; SZ = "com.hamondev.shevery" if "shevery" in os.environ.get("FORK", "") else "moe.shizuku.privileged.api"
print("shizuku", apk, adb("install", "-g", apk, t=180))
open("rish.dex", "wb").write(zipfile.ZipFile(apk).read("assets/rish_shizuku.dex")); adb("push", "rish.dex", "/data/local/tmp/rish.dex")
sh(f"mkdir -p {FILES}/shizuku; cp /data/local/tmp/rish.dex {FILES}/shizuku/rish_shizuku.dex; chmod 400 {FILES}/shizuku/rish_shizuku.dex; chown -R {own} {FILES}/shizuku; restorecon -R {FILES}/shizuku")
uid = own.split(":")[0]
sh("mkdir -p /data/user_de/0/com.android.shell; echo '" + json.dumps(dict(version=2, packages=[dict(uid=int(uid), flags=2, packages=[P])])) + "' > /data/user_de/0/com.android.shell/shizuku.json; chown 2000:2000 /data/user_de/0/com.android.shell/shizuku.json; chmod 600 /data/user_de/0/com.android.shell/shizuku.json; restorecon /data/user_de/0/com.android.shell/shizuku.json")
base = sh(f"pm path {SZ}").strip().replace("package:", "").rsplit("/", 1)[0]
adb("unroot"); time.sleep(4); adb("wait-for-device"); time.sleep(2)
print("start", sh(f"{base}/lib/x86_64/libshizuku.so --apk={base}/base.apk")[-900:])
time.sleep(5); print("server", sh("ps -A | grep -i shizuku"))
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(8)
for _ in range(4):
    if any("Allow" in n["t"] for n in ui()): tap("Allow all the time", wait=4)
    else: break
