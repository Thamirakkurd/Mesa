"""Mesa's helpers for 3D models in Blender. All of Blender (bpy) can be used beside them.

`mesa-3d make SCRIPT.py` runs a script with these names ready. When it ends, `finish` saves the
3D file, takes a picture from four sides and counts what a phone has to draw.
"""

import glob
import math
import os
import sys
import time

import bmesh
import bpy
import numpy as np
from mathutils import Matrix, Vector

HOME = "/opt/mesa-3d"
# A phone draws dozens of things at once, and a hero may take more than a stone.
HEAVY = 30_000
# Pictures on a model look the same above this on the screen of a phone.
WIDEST = 1024
SIDE = 420

BODIES = {"male": "Superhero_Male_FullBody", "female": "Superhero_Female_FullBody"}


# ---- making ----


def paint(thing, color=(0.8, 0.8, 0.8), metal=0.0, rough=0.7, picture=None, bumps=None,
          glow=0.0, repeat=1.0):
    """Give the whole thing one surface. `color`: "#8a3b1e" or three numbers from 0 to 1.

    `picture` and `bumps` are files of a colour and a normal map. They lie on the thing as they
    are: use `unwrap` first when it was built from points.
    """
    made = bpy.data.materials.new(thing.name)
    made.use_nodes = True
    nodes, links = made.node_tree.nodes, made.node_tree.links
    skin = nodes["Principled BSDF"]
    skin.inputs["Base Color"].default_value = (*_color(color), 1)
    skin.inputs["Metallic"].default_value = metal
    skin.inputs["Roughness"].default_value = rough
    if glow:
        skin.inputs["Emission Color"].default_value = (*_color(color), 1)
        skin.inputs["Emission Strength"].default_value = glow
    if picture or bumps:
        place, size = nodes.new("ShaderNodeTexCoord"), nodes.new("ShaderNodeMapping")
        size.inputs["Scale"].default_value = (repeat, repeat, repeat)
        links.new(place.outputs["UV"], size.inputs["Vector"])
    if picture:
        links.new(_picture(nodes, links, size, picture).outputs["Color"], skin.inputs["Base Color"])
    if bumps:
        image = _picture(nodes, links, size, bumps)
        image.image.colorspace_settings.name = "Non-Color"
        normal = nodes.new("ShaderNodeNormalMap")
        links.new(image.outputs["Color"], normal.inputs["Color"])
        links.new(normal.outputs["Normal"], skin.inputs["Normal"])
    thing.data.materials.clear()
    thing.data.materials.append(made)
    return made


def _color(color):
    """As Blender counts it: the numbers of a web colour are not evenly bright."""
    if not isinstance(color, str):
        return tuple(color)[:3]
    parts = [int(color.lstrip("#")[at:at + 2], 16) / 255 for at in (0, 2, 4)]
    return tuple(c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4 for c in parts)


def _picture(nodes, links, size, path):
    image = nodes.new("ShaderNodeTexImage")
    image.image = bpy.data.images.load(os.path.abspath(path), check_existing=True)
    links.new(size.outputs["Vector"], image.inputs["Vector"])
    return image


def unwrap(thing):
    """Spread the surface flat, so that a picture can lie on it."""
    _only(thing)
    bpy.ops.object.mode_set(mode="EDIT")
    bpy.ops.mesh.select_all(action="SELECT")
    bpy.ops.uv.smart_project(angle_limit=math.radians(66), island_margin=0.02)
    bpy.ops.object.mode_set(mode="OBJECT")


def smooth(thing, angle=40):
    """Round surfaces look round, and edges sharper than `angle` stay edges."""
    _only(thing)
    bpy.ops.object.shade_smooth_by_angle(angle=math.radians(angle))


def join(*things, name=None):
    """Make one thing of several. A phone draws one faster than many."""
    _only(*things)
    for thing in things:
        bpy.context.view_layer.objects.active = thing
        for change in list(thing.modifiers):
            bpy.ops.object.modifier_apply(modifier=change.name)
    bpy.context.view_layer.objects.active = things[0]
    bpy.ops.object.join()
    if name:
        things[0].name = name
    return things[0]


def lighter(thing, triangles):
    """Leave out what is hardly seen, until about so many triangles are left."""
    now = _triangles(thing)
    if now > triangles:
        # Where two colours meet, models from files have each point twice. Left like that, black
        # cracks would open there.
        join = thing.modifiers.new("join", "WELD")
        join.merge_threshold = 0.0001
        _only(thing)
        while thing.modifiers[0] != join:
            bpy.ops.object.modifier_move_up(modifier=join.name)
        bpy.ops.object.modifier_apply(modifier=join.name)
        now = _triangles(thing)
        change = thing.modifiers.new("lighter", "DECIMATE")
        change.ratio = triangles / now
        _only(thing)
        # Before the bones move it.
        while thing.modifiers[0] != change:
            bpy.ops.object.modifier_move_up(modifier=change.name)
        bpy.ops.object.modifier_apply(modifier=change.name)
    return _triangles(thing)


def _only(*things):
    if bpy.context.object and bpy.context.object.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")
    bpy.ops.object.select_all(action="DESELECT")
    for thing in things:
        thing.select_set(True)
    bpy.context.view_layer.objects.active = things[0]


# ---- people ----


def person(kind="male", height=None):
    """A ready human body with bones: "male" or "female". Returns its bones (the rig).

    `rig.children` holds the body, the eyes and the brows. `height` is in metres.
    """
    found = glob.glob(f"{HOME}/people/{BODIES[kind]}.gltf")
    if not found:
        sys.exit("The free bodies are not here yet: mesa-3d people")
    before = set(bpy.data.objects)
    bpy.ops.import_scene.gltf(filepath=found[0])
    new = [thing for thing in bpy.data.objects if thing not in before]
    rig = next(thing for thing in new if thing.type == "ARMATURE")
    # The importer leaves its own signs for bones behind.
    for thing in new:
        if thing.type == "MESH" and thing.parent is None and thing is not rig:
            bpy.data.objects.remove(thing)
    rig.name = kind
    if height:
        low, high = box([thing for thing in rig.children_recursive if thing.type == "MESH"])
        rig.scale *= height / (high.z - low.z)
        bpy.context.view_layer.update()
    return rig


HAIR = {"beard": "Hair_Beard", "buzzed": "Hair_Buzzed", "buzzed_female": "Hair_BuzzedFemale",
        "parted": "Hair_SimpleParted", "long": "Hair_Long", "buns": "Hair_Buns"}


def hair(rig, kind, color=None):
    """Hair or a beard that sits on the head and moves with it."""
    if kind not in HAIR:
        sys.exit(f"There is no hair {kind}, only {', '.join(HAIR)}")
    before = set(bpy.data.objects)
    bpy.ops.import_scene.gltf(filepath=f"{HOME}/hair/{HAIR[kind]}.gltf")
    new = [thing for thing in bpy.data.objects if thing not in before]
    # It comes with bones of its own, which are the same as those of the body.
    made = next(thing for thing in new if thing.type == "MESH" and thing.vertex_groups)
    made.parent = rig
    for change in made.modifiers:
        if change.type == "ARMATURE":
            change.object = rig
    for thing in new:
        if thing is not made:
            bpy.data.objects.remove(thing)
    if color:
        paint(made, color, rough=0.9)
    made.name = kind
    return made


def bones(rig):
    return [bone.name for bone in rig.data.bones]


def moves(rig, *names):
    """Teach the person ready movements, such as "Sprint_Loop", "Jump_Start" or "Roll".

    `mesa-3d moves` lists them all. In the 3D file each has the name that you gave here.
    """
    left = {name.lower(): name for name in names}
    for file in sorted(glob.glob(f"{HOME}/moves/*.glb")):
        if not left:
            break
        kept, had = set(bpy.data.objects), set(bpy.data.actions)
        bpy.ops.import_scene.gltf(filepath=file)
        for thing in [thing for thing in bpy.data.objects if thing not in kept]:
            bpy.data.objects.remove(thing)
        for action in [action for action in bpy.data.actions if action not in had]:
            name = left.pop(_move(action.name).lower(), None)
            if name:
                action.name = name
                _add_move(rig, action)
            else:
                bpy.data.actions.remove(action)
    if left:
        sys.exit(f"There is no movement {', '.join(left.values())}. See: mesa-3d moves")


def _move(action):
    """The importer adds the name of the bones: `Jog_Fwd_Loop_Armature.001`."""
    return action.split(".")[0].removesuffix("_Armature")


def _add_move(rig, action):
    """On a track of its own. The 3D file gets one movement from each track."""
    rig.animation_data_create()
    rig.animation_data.action = None
    track = rig.animation_data.nla_tracks.new()
    track.name = action.name
    track.strips.new(action.name, int(action.frame_range[0]), action)
    track.mute = True
    action.use_fake_user = True


def pose(rig, move, at=0.5):
    """Show the person in the middle of a movement, for the pictures."""
    action = bpy.data.actions[move]
    rig.animation_data_create()
    rig.animation_data.action = action
    first, last = action.frame_range
    bpy.context.scene.frame_set(int(first + (last - first) * at))


def hold(rig, thing, bone="hand_r", place=(0, 0, 0), turn=(0, 0, 0)):
    """Fasten a thing to a bone: a hammer to "hand_r", a hat to "Head".

    `place` in metres and `turn` in degrees count from the bone. Its Y axis runs along it.
    """
    thing.parent = rig
    thing.parent_type = "BONE"
    thing.parent_bone = bone
    # Blender hangs things on the far end of a bone, and people think of the near one.
    back = Matrix.Translation((0, -rig.data.bones[bone].length, 0))
    turned = Matrix.Rotation(math.radians(turn[2]), 4, "Z") @ \
        Matrix.Rotation(math.radians(turn[1]), 4, "Y") @ Matrix.Rotation(math.radians(turn[0]), 4, "X")
    size = rig.matrix_world.to_scale().x
    thing.matrix_parent_inverse = back @ Matrix.Translation(Vector(place) / size) @ turned @ \
        Matrix.Scale(1 / size, 4)
    bpy.context.view_layer.update()


def clothe(rig, name, bones, out=0.012, loose=0.0, hide=True):
    """Clothes from the body's own skin: they bend with it, and need no fitting.

    `bones`: parts of the names of the bones they cover, such as ["thigh", "calf", "pelvis"].
    `out` is their distance from the skin in metres. `loose` lets them hang wider in the
    middle of each limb, as wide trousers do. `hide` leaves out the skin below them, which
    nobody sees and which would come through.
    """
    skin = rig.get("skin") and bpy.data.objects[rig["skin"]]
    if not skin:
        meshes = [thing for thing in rig.children_recursive if thing.type == "MESH"]
        skin = max(meshes, key=lambda thing: len(thing.data.vertices))
        rig["skin"] = skin.name
        # Clothes over clothes are made from the whole skin too.
        whole = skin.data.copy()
        whole.name, whole.use_fake_user = f"{rig.name} skin", True
    cloth = skin.copy()
    cloth.data = bpy.data.meshes[f"{rig.name} skin"].copy()
    cloth.name = name
    bpy.context.scene.collection.objects.link(cloth)
    wanted = {g.index for g in cloth.vertex_groups if any(b.lower() in g.name.lower() for b in bones)}
    covered = [sum(g.weight for g in v.groups if g.group in wanted) for v in cloth.data.vertices]
    lengths = {b.name: b for b in rig.data.bones}
    size = cloth.matrix_world.to_scale().x
    for v, part in zip(cloth.data.vertices, covered):
        width = out
        if loose and v.groups:
            most = max(v.groups, key=lambda g: g.weight)
            bone = lengths.get(cloth.vertex_groups[most.group].name)
            if bone and bone.length:
                along = (v.co - bone.head_local).dot(bone.vector) / bone.length ** 2
                width += loose * math.sin(math.pi * min(max(along, 0), 1))
        v.co += v.normal * (width / size)
    _drop(cloth, [part < 0.5 for part in covered])
    if hide:
        inside = [sum(g.weight for g in v.groups if g.group in wanted) > 0.5 for v in skin.data.vertices]
        # A narrow edge stays, or there would be a gap.
        edge = {v for e in skin.data.edges if inside[e.vertices[0]] != inside[e.vertices[1]]
                for v in e.vertices}
        _drop(skin, [part and at not in edge for at, part in enumerate(inside)])
    return cloth


def _drop(thing, which):
    work = bmesh.new()
    work.from_mesh(thing.data)
    work.verts.ensure_lookup_table()
    bmesh.ops.delete(work, geom=[v for v in work.verts if which[v.index]], context="VERTS")
    work.to_mesh(thing.data)
    work.free()


# ---- the result ----


def box(things=None):
    """The lowest and the highest corner of what is seen."""
    seen = bpy.context.evaluated_depsgraph_get()
    corners = []
    for thing in things or _shown():
        now = thing.evaluated_get(seen)
        corners += [now.matrix_world @ Vector(corner) for corner in now.bound_box]
    if not corners:
        sys.exit("There is nothing to see: the script made no model")
    return (Vector(min(c[i] for c in corners) for i in range(3)),
            Vector(max(c[i] for c in corners) for i in range(3)))


def _shown():
    return [t for t in bpy.context.scene.objects if t.type == "MESH" and not t.hide_render]


def _triangles(thing):
    mesh = thing.evaluated_get(bpy.context.evaluated_depsgraph_get()).to_mesh()
    mesh.calc_loop_triangles()
    return len(mesh.loop_triangles)


def numbers(file):
    """What a phone has to draw, and what is wrong for a game."""
    low, high = box()
    parts = {thing.name: _triangles(thing) for thing in _shown()}
    pictures = [i for i in bpy.data.images if i.users and i.size[0] and i.name != "Render Result"]
    all_of_it = sum(parts.values())
    told = {
        "triangles": all_of_it,
        "largest parts": [f"{part} {count}" for part, count in
                          sorted(parts.items(), key=lambda one: -one[1])[:6]],
        "surfaces": len({s.material.name for t in _shown() for s in t.material_slots if s.material}),
        "pictures": len(pictures),
        "bones": sum(len(t.data.bones) for t in bpy.context.scene.objects if t.type == "ARMATURE"),
        "movements": sorted({track.name for t in bpy.context.scene.objects if t.animation_data
                             for track in t.animation_data.nla_tracks}),
        "metres (wide, deep, high)": [round(v, 2) for v in high - low],
        "file": f"{os.path.getsize(file) / 1e6:.1f} MB",
    }
    if all_of_it > HEAVY:
        told["heavy"] = f"more than {HEAVY} triangles are much for one thing in a phone game: lighter()"
    return told


def save(file):
    """The 3D file (glTF), which Android's Filament, Godot, Unity and web pages can read."""
    for image in bpy.data.images:
        if max(image.size) > WIDEST:
            part = WIDEST / max(image.size)
            image.scale(int(image.size[0] * part), int(image.size[1] * part))
            image.pack()
    held = {rig: (rig.animation_data.action, rig.animation_data.action_slot)
            for rig in bpy.context.scene.objects if rig.animation_data}
    for rig in held:
        rig.animation_data.action = None
        for track in rig.animation_data.nla_tracks:
            track.mute = False
    settings = {"export_animation_mode": "NLA_TRACKS"} if any(
        rig.animation_data.nla_tracks for rig in held) else {}
    bpy.ops.export_scene.gltf(filepath=file, export_format="GLB", export_apply=not held, **settings)
    # The exporter leaves its last movement behind.
    for rig, (action, slot) in held.items():
        for track in rig.animation_data.nla_tracks:
            track.mute, track.is_solo = True, False
        rig.animation_data.action = action
        if slot:
            rig.animation_data.action_slot = slot
    bpy.context.scene.frame_set(bpy.context.scene.frame_current)


def look(file, samples=20):
    """One picture with four sides: front, back, right side, and from the front above."""
    scene = bpy.context.scene
    low, high = box()
    middle, size = (low + high) / 2, max((high - low).length, 0.01)
    if not scene.world:
        scene.world = bpy.data.worlds.new("sky")
    if bpy.app.version < (5, 0):
        scene.world.use_nodes = True
    scene.world.node_tree.nodes["Background"].inputs[0].default_value = (0.62, 0.68, 0.78, 1)
    sun = bpy.data.objects.new("mesa sun", bpy.data.lights.new("mesa sun", "SUN"))
    sun.data.energy, sun.data.angle = 3.5, 0.2
    sun.rotation_euler = (math.radians(48), 0, math.radians(32))
    eye = bpy.data.objects.new("mesa eye", bpy.data.cameras.new("mesa eye"))
    eye.data.type, eye.data.ortho_scale = "ORTHO", size * 1.02
    eye.data.clip_end = size * 10
    for thing in (sun, eye):
        scene.collection.objects.link(thing)
    scene.camera = eye
    # The other engine needs the graphics chip. This one draws the same on every phone.
    scene.render.engine = "CYCLES"
    scene.cycles.device, scene.cycles.samples = "CPU", samples
    scene.cycles.use_denoising = False
    scene.cycles.max_bounces = 3
    scene.render.resolution_x = scene.render.resolution_y = SIDE
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    sides = []
    for turn, above in ((0, 0.08), (180, 0.08), (90, 0.08), (35, 0.6)):
        around = math.radians(turn)
        way = Vector((math.sin(around), -math.cos(around), above)).normalized()
        eye.location = middle + way * size * 3
        eye.rotation_euler = (-way).to_track_quat("-Z", "Y").to_euler()
        scene.render.filepath = f"/tmp/mesa-3d-{os.getpid()}.png"
        bpy.ops.render.render(write_still=True)
        side = bpy.data.images.load(scene.render.filepath)
        sides.append(np.array(side.pixels[:], dtype=np.float32).reshape(SIDE, SIDE, 4))
        bpy.data.images.remove(side)
        os.remove(scene.render.filepath)
    # Blender counts the rows from below.
    sheet = np.concatenate([np.concatenate(sides[2:], 1), np.concatenate(sides[:2], 1)], 0)
    image = bpy.data.images.new("mesa sheet", SIDE * 2, SIDE * 2)
    image.pixels = sheet.ravel()
    image.filepath_raw, image.file_format = file, "PNG"
    image.save()
    bpy.data.images.remove(image)
    for thing in (sun, eye):
        bpy.data.objects.remove(thing)


def finish(name, saves=True):
    """Save the model as `name.glb`, look at it, and tell what it takes."""
    began = time.time()
    os.makedirs(os.path.dirname(os.path.abspath(name)), exist_ok=True)
    if saves:
        save(name + ".glb")
    look(name + ".png")
    told = numbers(name + ".glb" if saves else FILE)
    for what, value in told.items():
        print(f"{what}: {', '.join(map(str, value)) if isinstance(value, list) else value}")
    if saves:
        print(f"{name}.glb - the model")
    print(f"{name}.png - above: front and back, below: right side and from above. Look at it.")
    print(f"{time.time() - began:.0f} seconds", flush=True)


# ---- what `mesa-3d` asks for ----

FILE = ""


def _open(file):
    end = file.rsplit(".", 1)[-1].lower()
    if end in ("glb", "gltf"):
        bpy.ops.import_scene.gltf(filepath=file)
    elif end == "fbx":
        bpy.ops.import_scene.fbx(filepath=file)
    elif end == "obj":
        bpy.ops.wm.obj_import(filepath=file)
    elif end == "stl":
        bpy.ops.wm.stl_import(filepath=file)
    elif end == "blend":
        bpy.ops.wm.open_mainfile(filepath=file)
    else:
        sys.exit(f"mesa-3d cannot open .{end} files")
    # Spheres that stand for bones are no part of the model.
    for thing in _shown():
        if thing.name.startswith("Icosphere") and not thing.parent:
            thing.hide_render = True


def main():
    global FILE
    what, file, name = sys.argv[sys.argv.index("--") + 1:]
    if what != "look" or not file.endswith(".blend"):
        bpy.ops.wm.read_factory_settings(use_empty=True)
    if what == "make":
        sys.path.insert(0, os.path.dirname(os.path.abspath(file)))
        with open(file, encoding="utf-8") as script:
            code = compile(script.read(), file, "exec")
        exec(code, {**globals(), "__name__": "__main__", "__file__": file})
        finish(name)
    elif what == "look":
        FILE = file
        _open(file)
        finish(name, saves=False)


if __name__ == "__main__":
    main()
