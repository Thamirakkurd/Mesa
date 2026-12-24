#!/bin/bash
# Google's sdkmanager for recipes. Google's C++ tools, which it only has for Intel computers, come
# from Mesa instead.
set -uo pipefail
JAVA=17
source "$(dirname "$(readlink -f "$0")")/tools.sh"
rest=()
wanted=0
for one in "$@"; do
    case $one in
        ndk\;*) ndk_tool "${one#ndk;}" ;;
        cmake\;*) cmake_tool "${one#cmake;}" ;;
        # An emulator is a computer in a computer.
        emulator | system-images\;*) ;;
        -*) rest+=("$one") ;;
        *) rest+=("$one") wanted=1 ;;
    esac
done
[ $# -gt 0 ] && [ $wanted = 0 ] && [[ "$*" == *\;* ]] && exit
exec "$SDK/cmdline-tools/latest/bin/sdkmanager-google" "${rest[@]}"
