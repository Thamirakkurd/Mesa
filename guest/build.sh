. /work/lib.sh
cd /work
gradle_of() { step "Gradle $1" "cd /opt; curl -fsSLo g.zip https://services.gradle.org/distributions/gradle-$1-bin.zip; unzip -q g.zip; rm g.zip; ln -sfn /opt/gradle-$1 /opt/gradle"; }
# One Java for everything: Kotlin is compiled in Gradle's own process.
F="--console=plain -Pkotlin.compiler.execution.strategy=in-process -Pandroid.aapt2FromMavenOverride=/usr/local/bin/aapt2-arm"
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
  S='$a private const val CHANGED = 1'
fi
step "first build (downloads too)" "gradle $F $T" || { rm -rf ~/.gradle/daemon; F="${F/aapt2-arm/aapt2-x86}"; step "first build with the translated aapt2" "gradle $F $T"; }
grep -E "actionable|BUILD" /tmp/out
find . -name "*.apk" -path "*debug*" | xargs ls -la
step "build again, nothing changed" "gradle $F $T"
sed -i "$S" $K; git diff --stat; step "one line of Kotlin changed" "gradle $F $T"
grep -E "actionable|BUILD|Executing" /tmp/out
sed -i "$S" $K; echo "// more" >> $K; step "another line changed" "gradle $F $T"
gradle --stop > /dev/null 2>&1; echo "// cold" >> $K; step "a line changed, Gradle was closed" "gradle $F $T"
gradle --stop > /dev/null 2>&1; echo "// slow" >> $K; step "the same with the translated aapt2" "gradle ${F/aapt2-arm/aapt2-x86} $T"
gradle --stop > /dev/null 2>&1; echo "// small" >> $K; step "the same with 1 GB for Java" "gradle $F $T -Dorg.gradle.jvmargs=-Xmx1g"
step "all code again, no downloads" "gradle $F clean $T --offline"
gradle --stop > /dev/null 2>&1; echo idle > /work/now; sleep 2
room /root/.gradle /opt/gradle-* /opt/android /usr/lib/jvm /work/app /root/.cargo /root/.rustup /opt/ndk /usr
echo "RESULT room   whole Ubuntu: $(du -xsm --exclude=/proc --exclude=/sys / 2>/dev/null | cut -f1) MB"
