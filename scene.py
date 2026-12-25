"""A small test: a hammer made of boxes and a cylinder, a picture of it, and the 3D file."""
import bpy, math, time, sys
t = time.time(); bpy.ops.wm.read_factory_settings(use_empty=True)
def paint(o, c, metal):
    m = bpy.data.materials.new(o.name); m.use_nodes = True; b = m.node_tree.nodes["Principled BSDF"]
    b.inputs["Base Color"].default_value = (*c, 1); b.inputs["Metallic"].default_value = metal; b.inputs["Roughness"].default_value = 0.45; o.data.materials.append(m)
bpy.ops.mesh.primitive_cylinder_add(radius=0.12, depth=2.4); h = bpy.context.object; h.name = "handle"; paint(h, (0.35, 0.18, 0.07), 0)
bpy.ops.mesh.primitive_cube_add(size=1, location=(0, 0, 1.2)); k = bpy.context.object; k.name = "head"; k.scale = (1.3, 0.55, 0.55); b = k.modifiers.new("b", "BEVEL"); b.width = 0.08; b.segments = 3; paint(k, (0.4, 0.42, 0.45), 1)
bpy.ops.mesh.primitive_plane_add(size=12, location=(0, 0, -1.2)); paint(bpy.context.object, (0.5, 0.42, 0.33), 0)
bpy.ops.object.light_add(type="AREA", location=(3, -3, 4)); bpy.context.object.data.energy = 600; bpy.context.object.data.size = 3
w = bpy.data.worlds.new("w"); bpy.context.scene.world = w; w.use_nodes = True; w.node_tree.nodes["Background"].inputs[0].default_value = (0.5, 0.6, 0.8, 1)
bpy.ops.object.camera_add(location=(3.6, -4.2, 2.4), rotation=(math.radians(68), 0, math.radians(41))); s = bpy.context.scene; s.camera = bpy.context.object
s.render.engine = "CYCLES"; s.cycles.samples = 32; s.cycles.use_denoising = False; s.render.resolution_x = 540; s.render.resolution_y = 540; s.render.filepath = "/root/out.png"
print("BUILT", round(time.time() - t, 1), bpy.app.version_string, flush=True); t = time.time()
bpy.ops.export_scene.gltf(filepath="/root/out.glb"); print("GLB", round(time.time() - t, 1), flush=True); t = time.time()
bpy.ops.render.render(write_still=True); print("RENDERED", round(time.time() - t, 1), flush=True)
