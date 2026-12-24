. /work/lib.sh
cd /work
gradle_of() { step "Gradle $1" "cd /opt; curl -fsSLo g.zip https://services.gradle.org/distributions/gradle-$1-bin.zip; unzip -q g.zip; rm g.zip; ln -sfn /opt/gradle-$1 /opt/gradle"; }
# One Java for everything: Kotlin is compiled in Gradle's own process.
F="--console=plain -Pkotlin.compiler.execution.strategy=in-process -Pandroid.aapt2FromMavenOverride=/opt/a-arm/aapt2"
if [ $APP = terrasync ]; then
  gradle_of 8.9; step "clone" "git clone -q --depth 1 https://github.com/Thamirakkurd/terrasync-rust app"
  step "Rust and its Android part" 'curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal -t aarch64-linux-android'
  step "NDK r31 for ARM" 'cd /opt; curl -fsSLo n.zip https://dl.google.com/android/repository/android-ndk-r31-beta1-linux-arm64.zip; unzip -q n.zip; rm n.zip; mv android-ndk-* ndk'
  B='export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$(ls /opt/ndk/toolchains/llvm/prebuilt/*/bin/aarch64-linux-android24-clang) CC_aarch64_linux_android=$(ls /opt/ndk/toolchains/llvm/prebuilt/*/bin/aarch64-linux-android24-clang) AR_aarch64_linux_android=$(ls /opt/ndk/toolchains/llvm/prebuilt/*/bin/llvm-ar); cd rust-core; cargo build --release --target aarch64-linux-android; mkdir -p ../app/src/main/jniLibs/arm64-v8a; cp target/aarch64-linux-android/release/*.so ../app/src/main/jniLibs/arm64-v8a/; ls -la ../app/src/main/jniLibs/arm64-v8a'
  cd app; step "Rust part of the app" "$B"
  T=":app:assembleDebug"; K=app/src/main/java/com/terrasync/app/AppStrings.kt; S='s/"Default Routing Mode"/"How do you travel?"/'
else
  gradle_of 9.5.0; step "clone" "git clone -q --depth 1 https://github.com/android/compose-samples s && mv s/Jetcaster app"
  cd app; T=":mobile:assembleDebug"; K=$(grep -rl "Text(" mobile/src/main/java | grep -i home | head -1); S='0,/Text(/s//Text(modifier = androidx.compose.ui.Modifier, /'
  S=''; LESS='-Dorg.gradle.jvmargs=-Xmx1536m -Pkotlin.daemon.jvmargs=-Xmx1536m'
fi
D="${F/in-process/daemon} $LESS"
step "first build (downloads too)" "gradle $D $T"
change() { [ -z "$S" ] || sed -i "$S" $K; echo "private val changed$1 = $1" >> $K; }
change 1; step "one line, Kotlin with a helper" "gradle $D $T"; tail -12 /tmp/out | grep -E "actionable"
change 2; step "one line again" "gradle $D $T"
echo "private val changed3 = 3" >> $K; step "one line, a third time" "gradle $D $T --profile"
gradle --stop > /dev/null 2>&1; pkill -f KotlinCompileDaemon; echo "private val changed4 = 4" >> $K; step "one line, all was closed" "gradle $D $T"
gradle --stop > /dev/null 2>&1; pkill -f KotlinCompileDaemon; echo "private val changed5 = 5" >> $K; step "closed, less memory (1 GB + 1 GB)" "gradle $D $T -Dorg.gradle.jvmargs=-Xmx1g -Pkotlin.daemon.jvmargs=-Xmx1g"
gradle --stop > /dev/null 2>&1; pkill -f KotlinCompileDaemon
step "test app with a name of its own" "gradle $D $T -I /work/test.gradle"
APK=$(find . -name "*debug*.apk" | grep -v androidTest | head -1); ls -la $APK
/opt/a-arm/aapt2 dump badging $APK | grep -E "^package|application-label:|launchable|native-code|sdkVersion" | cut -c1-200 | sed 's/^/RESULT app    /'
$ANDROID_HOME/build-tools/34.0.0/apksigner verify --print-certs $APK 2>&1 | head -3 | cut -c1-140 | sed 's/^/RESULT app    /'; python3 -c "print()" 2>/dev/null; unzip -tq $APK | sed 's/^/RESULT app    /'
if [ $APP = terrasync ]; then
  cd /opt/ndk/toolchains/llvm/prebuilt/*; mkdir -p /opt/small/bin /opt/small/sysroot/usr/lib /opt/small/lib/clang; V=$(ls lib/clang | head -1)
  cp -a bin/clang* bin/lld bin/ld* bin/llvm-ar bin/llvm-strip bin/aarch64-linux-android24-clang /opt/small/bin/ 2>/dev/null; cp -a lib/*.so* /opt/small/lib/ 2>/dev/null; mkdir -p /opt/small/lib/clang/$V; cp -a lib/clang/$V/include /opt/small/lib/clang/$V/; mkdir -p /opt/small/lib/clang/$V/lib; cp -a lib/clang/$V/lib/linux /opt/small/lib/clang/$V/lib/
  cp -a sysroot/usr/include /opt/small/sysroot/usr/; cp -a sysroot/usr/lib/aarch64-linux-android /opt/small/sysroot/usr/lib/; ls sysroot/usr/lib/aarch64-linux-android | grep -E "^[0-9]" | grep -vE "^(24|26|34|35)$" | sed 's|^|/opt/small/sysroot/usr/lib/aarch64-linux-android/|' | xargs rm -rf
  find /opt/small/lib/clang -name "*.a" -o -name "*.so" | grep -v aarch64 | xargs rm -f; ls -laS /opt/small/bin | head -8; du -sm /opt/small/* ; cd /work/app
  mv /opt/ndk /opt/ndk-big; mkdir -p /opt/ndk/toolchains/llvm/prebuilt; ln -s /opt/small /opt/ndk/toolchains/llvm/prebuilt/x
  step "Rust part with the small toolkit" "cd rust-core && cargo clean -q --target aarch64-linux-android; cd ..; $B"; room /opt/small /opt/ndk-big
fi
gradle --stop > /dev/null 2>&1; echo idle > /work/now; sleep 2
room /root/.gradle /opt/gradle-* /opt/android /usr/lib/jvm /work/app /root/.cargo /root/.rustup /usr
