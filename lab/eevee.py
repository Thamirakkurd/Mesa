import bpy, gpu, time
s = bpy.context.scene; s.render.engine = "BLENDER_EEVEE"; s.render.resolution_x = s.render.resolution_y = 256
s.render.filepath = "/workspace/shop/eevee.png"; t = time.time(); bpy.ops.render.render(write_still=True)
print("EEVEE took", round(time.time() - t, 1), gpu.platform.renderer_get(), gpu.platform.backend_type_get())
