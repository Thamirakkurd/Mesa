W=$HOME/w; R=$W/rootfs; mkdir -p $W/tmp
(setsid nohup python3 mock.py > /tmp/mock.out 2>&1 &); sleep 1
run() { echo; echo "######## $1"; shift; "$@" 2>&1 | tail -40; }
B="-b /dev -b /proc -b /sys"
for round in 1; do
[ $round = 1 ] && run "PRoot (what Mesa has)" env -i PROOT_LOADER=$W/bin/loader PROOT_TMP_DIR=$W/tmp $W/bin/proot --kill-on-exit --link2symlink -0 -r $R -w / $B /bin/bash /work/guest.sh
run "vroot (round $round)" env -i $W/bin/vroot --kill-on-exit --link2symlink -0 --strict-id0 -r $R -w / $B /bin/bash /work/guest.sh
run "burrow (round $round)" env -i $W/bin/burrow -r $R -w / $B -- /bin/bash /work/guest.sh
run "chroot-ng/xt (round $round)" env -i $W/bin/xt_loader -u --link2symlink -b /dev:/dev -b /proc:/proc -b /sys:/sys -w / $R /bin/bash /work/guest.sh
done
for d in dev proc sys; do sudo mount --bind /$d $R/$d; done
run "real chroot (the limit)" sudo env -i /usr/sbin/chroot $R /bin/bash /work/guest.sh
