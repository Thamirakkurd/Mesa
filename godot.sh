I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I libfontconfig1
V=$(curl -fsSL https://api.github.com/repos/godotengine/godot/releases/latest | grep -o '"tag_name": *"[^"]*' | cut -d'"' -f4); echo "@@ newest $V"
curl -fsSL -o g.zip https://github.com/godotengine/godot/releases/download/$V/Godot_v${V}_linux.arm64.zip; unzip -q g.zip; rm g.zip; mv Godot_v* godot; chmod +x godot; ls -la godot
mkdir -p game; cat > game/project.godot <<X
config_version=5
[application]
config/name="t"
X
cat > game/t.gd <<'X'
extends SceneTree
func _init():
	print("@@ runs ", Engine.get_version_info().string, " ", OS.get_processor_count(), " cores"); quit()
X
T version ./godot --headless --version; T script ./godot --headless --path game -s t.gd
