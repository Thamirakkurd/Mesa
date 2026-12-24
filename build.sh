set -e
get() { curl -fsSL -o /tmp/g.zip https://services.gradle.org/distributions/gradle-$1-bin.zip; unzip -q -o /tmp/g.zip -d /tmp; }
get 8.14.3; mkdir -p apks; A=$PWD/apks
/tmp/gradle-8.14.3/bin/gradle --console=plain -q -p mini :app:assembleProdDebug; cp $(find mini/app/build/outputs/apk -name '*.apk' | head -1) $A/mini.apk
t() { V=$1; P=$2; N=$3; O=$4; [ -f $A/$O.apk ] && return; [ -d /tmp/gradle-$V ] || get $V; /tmp/gradle-$V/bin/gradle --console=plain -q -p $P -I $PWD/guest/mesa.gradle --no-configuration-cache --project-cache-dir /tmp/$O/c -Dmesa.out=/tmp/$O -Dmesa.name="$N" :app:mesaApp; cp $(find /tmp/$O/build -name '*.apk' | head -1) $A/$O.apk; }
d() { [ -f $A/$3.apk ] && return; [ -d /tmp/gradle-$1 ] || get $1; /tmp/gradle-$1/bin/gradle --console=plain -q -p $2 :app:assembleDebug; cp $(find $2/app/build/outputs/apk -name '*.apk' | head -1) $A/$3.apk; }
[ -f $A/terra.apk ] || git clone -q --depth 1 https://github.com/Thamirakkurd/TerraSync-Rust terra
t 9.9.1 sample "Like TV Test" like-test; t 8.9 terra "TerraSync Test" terra-test; d 9.9.1 sample like; d 8.9 terra terra
# the same test app from another computer has another key
find ~ -name debug.keystore -delete 2>/dev/null || true
cp apks/like-other.apk /tmp/ 2>/dev/null || true; cmp -s apks/like-test.apk apks/like-other.apk && rm apks/like-other.apk
t 9.9.1 sample "Like TV Test" like-other; ls -la $A
