exec(open("t.py").read().split("def contact(")[0])
time.sleep(25)
g=lambda: sh("cmd media_session volume --stream 3 --get").strip().splitlines()[-1:]
print("start",g(), sh("dumpsys audio | grep -A6 'STREAM_MUSIC:'"))
for v,port in (("new",9200),("fix",9300)):
    d=Driver(v,port)
    for k in (24,24,25,25,25,24): print("KEY",v,k,d.ask(f"KEY {k} 0")); time.sleep(.6); print("   =>",g())
    sh("cmd audio set-volume 3 15"); time.sleep(1); print("KEY at the top",d.ask("KEY 24 0"),g()); sh("cmd audio set-volume 3 5"); d.end()
