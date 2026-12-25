exec 2>&1; mkdir -p out
sudo modprobe binder_linux devices="binder,hwbinder,vndbinder"
for m in ip_tables ip6_tables iptable_filter ip6table_filter iptable_nat ip6table_nat iptable_mangle ip6table_mangle iptable_raw ip6table_raw ipt_REJECT ip6t_REJECT xt_quota xt_bpf xt_mark xt_connmark xt_CONNMARK xt_NFLOG xt_TCPMSS xt_policy tun; do sudo modprobe $m || echo "no $m"; done
export ANDROID_SERIAL=localhost:5555
sudo apt-get update -qq; sudo apt-get install -y -qq adb > /dev/null; pip install -q pillow --break-system-packages 2>/dev/null
docker run -d --name phone --privileged -v $HOME/adata:/data -p 5555:5555 redroid/redroid:16.0.0_64only-latest androidboot.redroid_width=1080 androidboot.redroid_height=2400 androidboot.redroid_dpi=420 androidboot.redroid_gpu_mode=guest androidboot.redroid_net_ndns=1 androidboot.redroid_net_dns1=8.8.8.8
for i in $(seq 1 60); do adb connect localhost:5555 > /dev/null; [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && break; sleep 4; done
echo "boot after $((i*4)) s"; docker ps -a | head -3; adb root; sleep 3; adb connect localhost:5555
docker exec phone logcat -d 2>&1 | grep -iE 'iptables error' -A14 | tail -20; docker exec phone logcat -d -b crash | tail -40
[ "$(adb shell getprop sys.boot_completed | tr -d "\r")" = 1 ] || { docker logs phone 2>&1 | tail -30; docker exec phone logcat -d 2>&1 | tail -80; sudo dmesg | tail -30; exit 1; }
adb shell 'getprop ro.build.version.release; getprop ro.product.cpu.abilist; uname -a; getenforce; pm list packages | grep -i webview; dumpsys webviewupdate | head -12; ping -c1 -W3 8.8.8.8 | tail -2; getprop | grep dns'
timeout 3300 python3 -u look.py 2>&1 | tee out/log.txt
adb logcat -d -v time | grep -vE "chatty|Bluetooth|wifi" | tail -4000 > out/logcat.txt; true
