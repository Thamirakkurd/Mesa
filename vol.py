exec(open("t.py").read().split("def contact(")[0])
time.sleep(25)
g=lambda: sh("cmd media_session volume --stream 3 --get").strip().splitlines()[-1:]
print("start",g(), sh("dumpsys audio | grep -A6 'STREAM_MUSIC:'"))
for c in ("cmd media_session volume --show --stream 3 --adj raise","cmd media_session volume --show --stream 3 --adj raise","cmd media_session volume --stream 3 --adj raise","cmd media_session volume --stream 3 --set 9","input keyevent 24","input keyevent 24","input keyevent 25","cmd audio adj-mute 3 0","cmd audio set-volume 3 7","cmd audio help"):
    r=sh(c+" 2>&1"); time.sleep(1.5); print("CMD",c,"->",r.strip()[:700].replace("\n"," / "),"=>",g())
for v,port in (("new",9200),):
    d=Driver(v,port)
    for k in (24,24,25): print("KEY",k,d.ask(f"KEY {k} 0")); time.sleep(2); print("   =>",g())
print(sh("logcat -d | grep -iE 'volume|AudioService' | tail -25"))
