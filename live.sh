set +e
pip install -q pillow --break-system-packages >/dev/null 2>&1
mkdir -p out d; (cd site && nohup python3 -m http.server 5173 --bind 127.0.0.1 >../out/site.log 2>&1 &)
P=$(ls -d $ANDROID_HOME/platforms/android-* | sort -V | tail -1); B=$(ls -d $ANDROID_HOME/build-tools/* | sort -V | tail -1); echo $P $B > out/tools.txt
javac -source 17 -target 17 -cp $P/android.jar -d d Hold.java > out/javac.txt 2>&1 && $B/d8 --lib $P/android.jar --min-api 29 --output d/hold.jar $(find d -name '*.class') >> out/javac.txt 2>&1
adb push d/hold.jar /data/local/tmp/hold.jar
(while sleep 40; do bash hand.sh > /dev/null 2>&1; done) & HAND=$!
timeout -k 5 1200 python3 -u hold.py > out/log.txt 2>&1
timeout 60 adb logcat -d -v time > out/logcat.txt 2>/dev/null; true
kill $HAND; bash hand.sh; true
