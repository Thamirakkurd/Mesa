set +e
TEST=$(cat test 2>/dev/null)
pip install -q pillow --break-system-packages >/dev/null 2>&1
mkdir -p out; nohup python3 serve17.py > out/serve.err 2>&1 &
 (cd site && nohup python3 -m http.server 5173 --bind 127.0.0.1 >../out/site.log 2>&1 &)
(while sleep 45; do bash hand.sh > /dev/null 2>&1; done) & HAND=$!
timeout -k 5 1500 python3 -u ${TEST:-live}.py > out/log.txt 2>&1; pkill -f "adb shell"
timeout 60 adb logcat -d -v time > out/logcat.txt 2>/dev/null; true
kill $HAND; bash hand.sh; true
