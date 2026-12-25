set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get -o DPkg::Lock::Timeout=60 update
if apt-cache show coreutils-from-gnu > /dev/null 2>&1; then
  apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends --allow-remove-essential  coreutils-from-gnu coreutils-from-uutils-
fi
apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends git ca-certificates
echo MESA_GIT_OK
apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends  curl ripgrep nodejs npm ffmpeg || echo MESA_TOOLCHAIN_PARTIAL
rm -rf /var/lib/apt/lists/*
echo MESA_TOOLCHAIN_OK
