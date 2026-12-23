set +e
pip install -q pillow --break-system-packages >/dev/null 2>&1
mkdir -p out; python3 -u share.py 2>&1 | tee out/log.txt
