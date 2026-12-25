I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I fluidsynth fluid-soundfont-gm sox ffmpeg csound python3-pip
pip install --break-system-packages -q midiutil 2>&1 | tail -1
python3 - <<X
from midiutil import MIDIFile
m=MIDIFile(1); m.addTempo(0,0,110); m.addProgramChange(0,0,0,104)
for i,n in enumerate([62,63,66,67,69,67,66,63]*4): m.addNote(0,0,n,i/2,.5,100); m.addNote(0,9,36 if i%4==0 else 42,i/2,.2,90)
m.writeFile(open("a.mid","wb"))
X
T music fluidsynth -ni /usr/share/sounds/sf2/FluidR3_GM.sf2 a.mid -F a.wav -r 44100; T ogg ffmpeg -loglevel error -y -i a.wav out.ogg; ls -la out.ogg && echo "@@ music made"
