set +e
pip install -q pillow --break-system-packages >/dev/null 2>&1
mkdir -p out; nohup python3 serve.py >out/serve.err 2>&1 &
python3 -u wake.py 2>&1 | tee out/log.txt
cp serve.log out/ 2>/dev/null; true
