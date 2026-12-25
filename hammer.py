bpy.ops.mesh.primitive_cylinder_add(radius=0.02, depth=0.8, vertices=12)
stick = bpy.context.object
paint(stick, "#5a3a1c")
bpy.ops.mesh.primitive_cube_add(size=1, location=(0, 0, 0.38))
head = bpy.context.object
head.scale = (0.3, 0.14, 0.14)
head.modifiers.new("edges", "BEVEL").width = 0.01
paint(head, "#6d7278", metal=1, rough=0.35)
join(stick, head, name="hammer")
