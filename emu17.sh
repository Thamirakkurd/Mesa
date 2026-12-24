# Android 17 needs newer tools than the runner has: the old ones write a wrong target into the
# AVD, and then the emulator draws with a renderer that this Android cannot use.
set -x
SDK=$ANDROID_HOME; OLD=$SDK/cmdline-tools/latest/bin; IMG="system-images;android-37.0;google_apis;x86_64"
yes | $OLD/sdkmanager --install "cmdline-tools;20.0" > /dev/null; NEW=$SDK/cmdline-tools/20.0/bin
yes | $NEW/sdkmanager --install platform-tools emulator "$IMG" "platforms;android-37.0" > /dev/null
export PATH=$SDK/platform-tools:$SDK/emulator:$PATH
echo no | $NEW/avdmanager create avd -f -n t -k "$IMG" -d pixel_6
A=$HOME/.android/avd; [ -f $A/t.ini ] || A=$HOME/.config/.android/avd; export ANDROID_AVD_HOME=$A
cat $A/t.ini; sed -i 's/^target=.*/target=android-37.0/' $A/t.ini $A/t.avd/config.ini
printf 'hw.ramSize=4096M\nhw.cpu.ncore=4\ndisk.dataPartition.size=8G\nhw.keyboard=yes\n' >> $A/t.avd/config.ini
emulator -version | head -2
nohup emulator -avd t -no-window -gpu swangle_indirect -noaudio -no-boot-anim -no-snapshot -camera-back none -netdelay none -netspeed full > emu.txt 2>&1 &
mkdir -p out; adb wait-for-device; adb root; sleep 3; adb wait-for-device
adb shell setprop debug.sf.luma_sampling 0
for i in $(seq 1 90); do [ "$(adb shell getprop sys.boot_completed | tr -d '\r')" = 1 ] && adb shell pm path android | grep -q package && break; sleep 4; done
sleep 20; tail -30 emu.txt; cp emu.txt out/; adb shell 'ps -A | grep -E "surfaceflinger|system_server"'
adb logcat -d | grep -c "hasReadColorBufferDma"
bash live.sh
