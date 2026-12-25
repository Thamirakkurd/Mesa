"""Prototype: four pictures of a scene on one sheet, its numbers, and the 3D file."""
import bpy, math, os, time
import numpy as np
from mathutils import Vector


def box():
    dg = bpy.context.evaluated_depsgraph_get()
    pts = []
    for o in bpy.context.scene.objects:
        if o.type == "MESH" and not o.hide_render:
            e = o.evaluated_get(dg)
            pts += [e.matrix_world @ Vector(c) for c in e.bound_box]
    lo = Vector(min(p[i] for p in pts) for i in range(3))
    hi = Vector(max(p[i] for p in pts) for i in range(3))
    return lo, hi


def numbers():
    dg = bpy.context.evaluated_depsgraph_get()
    tris = 0
    mats = set()
    for o in bpy.context.scene.objects:
        if o.type == "MESH" and not o.hide_render:
            me = o.evaluated_get(dg).to_mesh()
            me.calc_loop_triangles()
            tris += len(me.loop_triangles)
            mats |= {s.material.name for s in o.material_slots if s.material}
    lo, hi = box()
    bones = sum(len(o.data.bones) for o in bpy.context.scene.objects if o.type == "ARMATURE")
    return dict(triangles=tris, materials=len(mats), bones=bones, moves=len(bpy.data.actions),
                metres=[round(v, 2) for v in hi - lo])


def sheet(path, engine="CYCLES", size=384, samples=16, denoise=False):
    s = bpy.context.scene
    lo, hi = box()
    mid, far = (lo + hi) / 2, (hi - lo).length
    w = s.world or bpy.data.worlds.new("w")
    s.world = w
    w.use_nodes = True
    w.node_tree.nodes["Background"].inputs[0].default_value = (0.75, 0.8, 0.9, 1)
    bpy.ops.object.light_add(type="SUN", rotation=(math.radians(50), 0, math.radians(30)))
    bpy.context.object.data.energy = 3
    cam = bpy.data.objects.new("c", bpy.data.cameras.new("c"))
    s.collection.objects.link(cam)
    s.camera = cam
    s.render.engine = engine
    if engine == "CYCLES":
        s.cycles.samples = samples
        s.cycles.use_denoising = denoise
    s.render.resolution_x = s.render.resolution_y = size
    parts = []
    for name, deg, up in (("front", 0, .1), ("back", 180, .1), ("side", 90, .1), ("three", 35, .45)):
        a = math.radians(deg)
        way = Vector((math.sin(a), -math.cos(a), up)).normalized()
        cam.location = mid + way * far * 1.6
        cam.rotation_euler = (-way).to_track_quat("-Z", "Y").to_euler()
        s.render.filepath = f"/tmp/{name}.png"
        t = time.time()
        bpy.ops.render.render(write_still=True)
        print("PICTURE", engine, name, round(time.time() - t, 1), flush=True)
        im = bpy.data.images.load(s.render.filepath)
        parts.append(np.array(im.pixels[:], dtype=np.float32).reshape(size, size, 4))
    all4 = np.concatenate([np.concatenate(parts[2:], 1), np.concatenate(parts[:2], 1)], 0)
    out = bpy.data.images.new("sheet", size * 2, size * 2)
    out.pixels = all4.ravel()
    out.filepath_raw = path
    out.file_format = "PNG"
    out.save()


def timed(what, f, *a, **k):
    t = time.time()
    try:
        r = f(*a, **k)
        print(what, "ok", round(time.time() - t, 1), "s", r if isinstance(r, dict) else "", flush=True)
    except Exception as e:
        print(what, "FAILED", round(time.time() - t, 1), "s", str(e)[:400], flush=True)
