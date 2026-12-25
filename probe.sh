exec 2>&1; set -x
uname -a; cat /etc/os-release | head -3; ls /dev/kvm /dev/binder* ; grep -i binder /boot/config-$(uname -r); lsmod | head -40
sudo apt-get update -qq; sudo apt-get install -y linux-modules-extra-$(uname -r) | tail -3; sudo modprobe binder_linux devices="binder,hwbinder,vndbinder"; echo "modprobe $?"; ls -la /dev/binder* /dev/*binder; find /lib/modules -name "*binder*"; sudo dmesg | tail -5
sudo mkdir -p /dev/binderfs; sudo mount -t binder binder /dev/binderfs; ls /dev/binderfs
for t in 16.0.0_64only-latest 16.0.0-latest 15.0.0_64only-latest 17.0.0_64only-latest 17.0.0-latest; do docker manifest inspect redroid/redroid:$t > /dev/null && echo "there: $t"; done
