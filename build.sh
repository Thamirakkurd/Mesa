set -e
get() { curl -fsSL -o /tmp/g.zip https://services.gradle.org/distributions/gradle-$1-bin.zip; unzip -q -o /tmp/g.zip -d /tmp; }
get 8.14.3; mkdir -p apks; A=$PWD/apks
/tmp/gradle-8.14.3/bin/gradle --console=plain -q -p mini :app:assembleProdDebug; cp $(find mini/app/build/outputs/apk -name '*.apk' | head -1) $A/mini.apk
[ -f apks/like-other.apk ] && { ls -la apks; exit; }
get 9.9.1; get 8.9
git clone -q --depth 1 https://github.com/Thamirakkurd/TerraSync-Rust terra
t() { V=$1; P=$2; N=$3; O=$4; /tmp/gradle-$V/bin/gradle --console=plain -q -p $P -I $PWD/guest/mesa.gradle --no-configuration-cache --project-cache-dir /tmp/$O/c -Dmesa.out=/tmp/$O -Dmesa.name="$N" :app:mesaApp; cp $(find /tmp/$O/build -name '*.apk' | head -1) $A/$O.apk; }
t 9.9.1 sample "Like TV Test" like-test; t 8.9 terra "TerraSync Test" terra-test
/tmp/gradle-9.9.1/bin/gradle --console=plain -q -p sample :app:assembleDebug; cp sample/app/build/outputs/apk/debug/app-debug.apk $A/like.apk
/tmp/gradle-8.9/bin/gradle --console=plain -q -p terra :app:assembleDebug; cp terra/app/build/outputs/apk/debug/*.apk $A/terra.apk
# the same test app from another computer has another key
find ~ -name debug.keystore 2>/dev/null; find ~ -name debug.keystore -delete 2>/dev/null || true; rm -rf /tmp/like-test; t 9.9.1 sample "Like TV Test" like-test; mv $A/like-test.apk $A/like-other.apk; ls -la $A
