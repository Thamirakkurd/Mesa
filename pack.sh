exec 2>&1; set -e; mkdir -p out z p/people p/hair p/moves; sudo apt-get install -y -qq imagemagick > /dev/null
R=https://github.com/WaviestSun/atelier-packs/releases/download
get() { curl -fsSL -o z/$2.zip $R/$1/$2.zip; echo "$3  z/$2.zip" | sha256sum -c; unzip -q z/$2.zip -d z/$2; }
get packs-2 Universal-Base-Characters-Standard fdbf1804c90dfc1ea03e992bff7da2dfd1a79318e13270a660180f9308455f40
get packs-2 Universal-Animation-Library-2-Standard 4008ea208a604773a2b2177d965f0f5d3195498b5bf838c3f5785d68e95f2a68
get characters-1 Universal-Animation-Library-Standard cc73fc4e495b82958207316596317a3f40b9fa38065bde1027937452da537724
B="z/Universal-Base-Characters-Standard/Universal Base Characters[Standard]"
python3 - "$B" <<'P'
import glob, json, os, shutil, subprocess, sys
base = sys.argv[1]
def take(source, to, width):
    d = json.load(open(source)); here = os.path.dirname(source)
    for part in d['buffers']: shutil.copy(f"{here}/{part['uri']}", to)
    for image in d.get('images', []):
        name = image['uri'].replace('_png.png', '.png'); image['uri'] = name
        if not os.path.exists(f"{to}/{name}"):
            subprocess.run(['convert', f"{here}/{name}", '-resize', f"{width}x{width}>", '-strip', '-define', 'png:compression-level=9', f"{to}/{name}"], check=True)
    json.dump(d, open(f"{to}/{os.path.basename(source)}", 'w'), separators=(',', ':'))
for kind in ('Male', 'Female'): take(f"{base}/Base Characters/Godot - UE/Superhero_{kind}_FullBody.gltf", 'p/people', 1024)
for file in glob.glob(glob.escape(f"{base}/Hairstyles/Rigged to Head Bone/glTF (Godot -Unreal)") + '/Hair_*.gltf'): take(file, 'p/hair', 512)
P
cp z/*/*/Unreal-Godot/UAL[12]_Standard.glb p/moves/; cp "$B/License_Standard.txt" p/LICENSE.txt
python3 - <<'P'
import glob, json, struct
names = set()
for f in glob.glob('p/moves/*.glb'):
    d = open(f, 'rb').read(); names |= {a['name'] for a in json.loads(d[20:20 + struct.unpack('<I', d[12:16])[0]])['animations']}
open('p/moves/list', 'w').write('\n'.join(sorted(names)) + '\n')
P
find p -type f -printf '%s %p\n' | sort -k2 > out/pack.txt
tar --sort=name --mtime=2026-12-25 --owner=0 --group=0 -C p -cf - LICENSE.txt people hair moves | xz -9e > out/people.tar.xz; ls -la out; sha256sum out/people.tar.xz | tee -a out/pack.txt
