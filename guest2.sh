H=/opt/mesa-android; export OUT=$H/work/app PROJECT=/workspace/app
if [ $1 = probe ]; then echo "RESULT inside: $(uname -a), $(id -u), $(ls /opt/mesa-android/own | tr "\n" " ")"; exit; fi
if [ $1 = look ]; then
  A=$(find $OUT/build -name '*.apk' | head -1); ls -la $A; $H/aapt2/aapt2 dump badging $A | grep "^package\|application:\|launchable\|native"
  $H/aapt2/aapt2 dump xmltree --file AndroidManifest.xml $A | grep -A3 "E: provider\|E: permission" | grep "name\|authorities"
  $H/aapt2/aapt2 dump resources $A | grep -A3 mesa_test; $H/aapt2/aapt2 dump strings $A | grep -i google_app_id; $H/aapt2/aapt2 dump resources $A | grep -A1 "google_app_id"
  java -jar $(ls -d $H/sdk/build-tools/*/lib/apksigner.jar | tail -1) verify -v $A | head -5
  unzip -l $A | grep "\.so$"; du -sm $H/* | sort -rn; du -sm /usr /root/.rustup /root/.cargo $OUT/*; dpkg-query -W -f="\${Installed-Size} \${Package}\n" | sort -rn | head -14; exit
fi
if [ $APP = like ]; then export MODULE=:app NAME="Like TV Test" GRADLE=9.9.1 JAVA=17 RUST=rust/like-core MIN_SDK=26 HEAP_MB=1024
else export MODULE=:app NAME="TerraSync Rust Test" GRADLE=8.9 JAVA=17 RUST=rust-core MIN_SDK=24 HEAP_MB=1024; fi
exec bash $H/own/build.sh
