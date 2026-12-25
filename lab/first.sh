export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin HOME=/root LANG=C.UTF-8
bash /workspace/mesa/lab/toolchain.sh > /tmp/first.log 2>&1; grep MESA_ /tmp/first.log || tail -20 /tmp/first.log; ls --version | head -1; head -3 /etc/os-release
touch /workspace/mesa/lab/once; exec bash /workspace/mesa/lab/whole.sh "$@"
