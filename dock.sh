#!/bin/bash
# dock.sh "message": film the floating assistant of the design branch on an emulator
M=/home/claude/mesa/android; cd /home/claude/lab/dock
rm -rf android; mkdir -p android/app/src/main/java/com/thamir/mesa android/app/src/main/res
cp $M/build.gradle.kts $M/gradle.properties $M/settings.gradle.kts android/; cp $M/app/build.gradle.kts android/app/
sed -i 's/abiFilters += "arm64-v8a"/abiFilters += "x86_64"/' android/app/build.gradle.kts
for f in MesaLook Spring DockViews DockPill DockPanel DockWindow AssistantDockOverlay; do cp $M/app/src/main/java/com/thamir/mesa/$f.kt android/app/src/main/java/com/thamir/mesa/; done
sed -i "s#(time - last) / 1000f#(time - last) / LabPace.by#" android/app/src/main/java/com/thamir/mesa/DockWindow.kt
mkdir -p android/app/src/main/java/com/thamir/mesa/driver; cp $M/app/src/main/java/com/thamir/mesa/driver/ScreenState.java android/app/src/main/java/com/thamir/mesa/driver/
cp extra/*.kt android/app/src/main/java/com/thamir/mesa/
cp -r $M/app/src/main/res/{drawable,font,mipmap-anydpi-v26,values,values-v31} android/app/src/main/res/
cat > android/app/src/main/AndroidManifest.xml <<'X'
<manifest xmlns:android="http://schemas.android.com/apk/res/android">
    <uses-permission android:name="android.permission.SYSTEM_ALERT_WINDOW" />
    <application android:label="Dock lab" android:icon="@mipmap/ic_launcher" android:theme="@style/Theme.Mesa">
        <activity android:name=".LabActivity" android:exported="true" android:launchMode="singleTask" android:configChanges="orientation|screenSize|uiMode">
            <intent-filter><action android:name="android.intent.action.MAIN" /><category android:name="android.intent.category.LAUNCHER" /></intent-filter>
        </activity>
    </application>
</manifest>
X
git add -A; git commit -qm "${1:-Dock lab}" --allow-empty; S=$(git rev-parse HEAD); git push -qf origin HEAD:refs/heads/lab/dock 2>&1 | grep -v remote
for i in $(seq 1 20); do R=$(gh api "repos/Thamirakkurd/mesa/actions/runs?head_sha=$S" --jq '.workflow_runs[0].id' 2>/dev/null); [ -n "$R" ] && [ "$R" != null ] && break; sleep 3; done; echo "dock run $R"; echo $R > /tmp/dock_run
