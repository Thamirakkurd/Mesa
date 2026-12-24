set +e
pip install -q pillow --break-system-packages >/dev/null 2>&1
mkdir -p out; (cd site && nohup python3 -m http.server 5173 --bind 127.0.0.1 >../out/site.log 2>&1 &)
timeout 1500 python3 -u live.py 2>&1 | tee out/log.txt
adb logcat -d -v time > out/logcat.txt 2>/dev/null; true
