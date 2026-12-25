exec 2>&1
sudo modprobe binder_linux devices="binder,hwbinder,vndbinder"
for m in ip_tables ip6_tables iptable_filter ip6table_filter iptable_nat ip6table_nat iptable_mangle ip6table_mangle iptable_raw ip6table_raw ipt_REJECT ip6t_REJECT xt_quota xt_bpf xt_mark xt_connmark xt_CONNMARK xt_NFLOG xt_TCPMSS xt_policy tun; do sudo modprobe $m || echo "no $m"; done
export ANDROID_SERIAL=localhost:5555
sudo apt-get update -qq; sudo apt-get install -y -qq adb > /dev/null; 
for v in 15.0.0_64only-latest 14.0.0_64only-latest 13.0.0_64only-latest; do
  docker rm -f phone > /dev/null 2>&1; adb disconnect > /dev/null 2>&1; sudo rm -rf $HOME/adata
  docker run -d --name phone --privileged -v $HOME/adata:/data -p 5555:5555 redroid/redroid:$v androidboot.redroid_width=1080 androidboot.redroid_height=2400 androidboot.redroid_dpi=420 androidboot.redroid_gpu_mode=guest androidboot.redroid_net_ndns=1 androidboot.redroid_net_dns1=8.8.8.8 2>&1 | tail -1
  ok=; for i in $(seq 1 40); do adb connect localhost:5555 > /dev/null 2>&1; [ "$(timeout 8 adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && { ok=1; break; }; sleep 3; done
  echo "$v booted: ${ok:-no}"; [ -n "$ok" ] && break
  docker exec phone logcat -d -b crash 2>&1 | grep -E "Cmdline|Abort" | sort | uniq -c | tail -4
done
[ -n "$ok" ] || exit 1
timeout 20 adb root; sleep 4; adb connect localhost:5555; sleep 2
adb shell 'getprop ro.build.version.release; getprop ro.product.cpu.abilist; uname -a; getenforce; pm list packages | grep -i webview; dumpsys webviewupdate | head -12; ping -c1 -W3 8.8.8.8 | tail -2; getprop | grep dns'
for i in $(seq 1 150); do gh run download "$(cat lab/run_id)" -R "$GITHUB_REPOSITORY" -n mesa-arm64 -D mesaapk && break; sleep 10; done; ls -la mesaapk
G=$PWD/data/ubuntu/root/.cache/mesa-game/shop/app.apk; ls -la $G && timeout 600 python3 -u lab/tune.py $G "$(cat out/app_id)"
true
