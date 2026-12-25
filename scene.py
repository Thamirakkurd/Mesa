import bpy, time, math
t = time.time(); bpy.ops.wm.read_factory_settings(use_empty=True)
bpy.ops.mesh.primitive_monkey_add(); o = bpy.context.object; o.modifiers.new("s", "SUBSURF").render_levels = 2
bpy.ops.object.light_add(type="SUN", rotation=(.8, 0, .5)); bpy.context.object.data.energy = 3
bpy.ops.object.camera_add(location=(0, -6, 1), rotation=(math.radians(80), 0, 0)); s = bpy.context.scene; s.camera = bpy.context.object
s.render.engine = "CYCLES"; s.cycles.samples = 8; s.render.resolution_x = s.render.resolution_y = 420; s.render.filepath = "/root/out.png"
try: s.cycles.use_denoising = True; s.cycles.denoiser = "OPENIMAGEDENOISE"; bpy.ops.render.render(write_still=True); print("@@ picture with denoising", round(time.time() - t, 1), "s", bpy.app.version_string)
except Exception as e:
    print("@@ no denoising", str(e)[:200]); s.cycles.use_denoising = False; t = time.time(); bpy.ops.render.render(write_still=True); print("@@ picture", round(time.time() - t, 1), "s", bpy.app.version_string)
bpy.ops.export_scene.gltf(filepath="/root/out.glb"); print("@@ glb")
