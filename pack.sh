exec 2>&1; mkdir -p out z; sudo apt-get install -y -qq imagemagick > /dev/null
R=https://github.com/WaviestSun/atelier-packs/releases/download
for f in packs-2/Universal-Base-Characters-Standard.zip packs-2/Universal-Animation-Library-2-Standard.zip characters-1/Universal-Animation-Library-Standard.zip; do
 n=$(basename $f .zip); curl -fsSL -o z/$n.zip $R/$f; sha256sum z/$n.zip; unzip -q z/$n.zip -d z/$n; (cd z/$n; find . -type f -printf '%s %p\n' | grep -viE "unity|\.fbx|Unreal Engine/"); find z/$n -iname "*licen*" -print -exec head -12 {} \;
done > out/pack.txt
python3 - >> out/pack.txt <<'P'
import glob,json,struct
for f in sorted(glob.glob('z/**/*.gl*',recursive=True)):
    if '[Standard]' not in f and 'Standard' not in f: continue
    d=open(f,'rb').read()
    j=json.loads(d[20:20+struct.unpack('<I',d[12:16])[0]]) if f.endswith('.glb') else json.loads(d)
    print('GLTF',f,'IMAGES',[i.get('uri') or i.get('name') for i in j.get('images',[])],'NODES',len(j['nodes']),'SKIN',[len(s['joints']) for s in j.get('skins',[])],'ROOTS',[j['nodes'][n].get('name') for n in j['scenes'][0]['nodes']],'ANIM',[a['name'] for a in j.get('animations',[])])
P
identify $(find z -name "*.png" | grep -v Unity | sed 's/ /\\ /g') 2>/dev/null | head -3; find z -name "*.png" -path "*glTF*" -o -name "*.png" -path "*UE*" | while read f; do identify -format '%wx%h %f\n' "$f"; done >> out/pack.txt
