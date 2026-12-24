#!/bin/bash
# Flutter for recipes. $1 is its folder. It makes test apps in its kind for development: the
# compiler for finished apps exists only for Intel computers, and the translator can't run it.
flutter=$1/bin/flutter
shift
[ "${1:-} ${2:-}" = "build apk" ] || exec "$flutter" "$@"
words=()
while [ $# -gt 0 ]; do
    case $1 in
        --target-platform | --split-debug-info | --extra-gen-snapshot-options) shift ;;
        --release | --profile | --obfuscate | --target-platform=* | --split-debug-info=* | --extra-gen-snapshot-options=*) ;;
        *) words+=("$1") ;;
    esac
    shift
done
"$flutter" "${words[@]}" --debug --target-platform android-arm64 || exit
# What comes next in a recipe looks for the finished app.
for app in build/app/outputs/flutter-apk/*-debug.apk; do
    cp "$app" "${app/%-debug.apk/-release.apk}"
done
