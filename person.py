"""A free, rigged person gets a hammer in the hand; pictures, numbers and a file with the moves."""
import sys; sys.path.insert(0, "/root")
import bpy, show, glob
bpy.ops.wm.read_factory_settings(use_empty=True)
bodies = [f for f in glob.glob("/root/body/**/*", recursive=True) if f.lower().endswith((".glb", ".gltf"))]
body = next((f for f in bodies if "superhero_male" in f.lower() and "godot" in f.lower()), None) or next((f for f in bodies if "male" in f.lower()), bodies[0])
print("BODY", body)
show.timed("IMPORT", bpy.ops.import_scene.gltf, filepath=body)
arm = next(o for o in bpy.data.objects if o.type == "ARMATURE")
mine = set(bpy.data.objects)
show.timed("MOVES", bpy.ops.import_scene.gltf, filepath="/root/moves.glb")
other = next(o for o in bpy.data.objects if o.type == "ARMATURE" and o not in mine)
names = {b.name for b in arm.data.bones}; theirs = {b.name for b in other.data.bones}
print("BONES", len(names), "SAME", len(names & theirs), sorted(names - theirs)[:20])
print("MOVES", [a.name for a in bpy.data.actions][:60])
for o in list(bpy.data.objects):
    if o not in mine: bpy.data.objects.remove(o)
hand = next(b for b in arm.data.bones if "hand" in b.name.lower() and b.name.lower().endswith(("_r", ".r", "right")))
def mat(n, c, metal):
    m = bpy.data.materials.new(n); m.use_nodes = True; b = m.node_tree.nodes["Principled BSDF"]
    b.inputs["Base Color"].default_value = (*c, 1); b.inputs["Metallic"].default_value = metal; return m
bpy.ops.mesh.primitive_cylinder_add(radius=.02, depth=.9, vertices=16); stick = bpy.context.object; stick.data.materials.append(mat("wood", (.35, .18, .07), 0))
bpy.ops.mesh.primitive_cube_add(size=1, location=(0, 0, .42)); head = bpy.context.object; head.scale = (.34, .16, .16); head.data.materials.append(mat("iron", (.4, .42, .45), 1))
bpy.ops.object.select_all(action="DESELECT"); head.select_set(True); stick.select_set(True); bpy.context.view_layer.objects.active = stick; bpy.ops.object.join(); stick.name = "hammer"
c = stick.constraints.new("CHILD_OF"); c.target = arm; c.subtarget = hand.name; c.inverse_matrix.identity()
for o in bpy.data.objects:
    if o.type == "MESH" and o.name.startswith("Icosphere"): o.hide_render = True
run = next((a for a in bpy.data.actions if "sprint" in a.name.lower() or "jog" in a.name.lower()), None)
if run: arm.animation_data_create(); arm.animation_data.action = run; bpy.context.scene.frame_set(int(sum(run.frame_range) / 2)); print("MOVE", run.name)
show.timed("NUMBERS", show.numbers)
show.timed("SHEET", show.sheet, "/root/person.png")
show.timed("EXPORT", bpy.ops.export_scene.gltf, filepath="/root/person-out.glb")
show.timed("DENOISE", show.sheet, "/root/denoised.png", samples=8, denoise=True)
