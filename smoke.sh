set +e
pip install -q pillow --break-system-packages >/dev/null 2>&1
python3 -u ${SCRIPT:-pages.py}
