mesa-game new FOLDER [NAME]      a small game that already runs, to begin with
mesa-game check [SECONDS]        loads every script and scene, runs the first seconds of the game,
                                 and tells all mistakes. Ends with 1 when there are any
mesa-game play [SECONDS]         plays the game itself with two thumbs, saves play.png, and tells who moved,
                                 who fell out of the world, and what is too heavy for a phone
mesa-game look [SECONDS] [SCENE] saves look.png: four moments of the running game side by side
mesa-game app [FILE.apk]         makes an Android app of the game, to keep or to send to others
mesa-game help

They need no window. Begin with `mesa-game new`: a hero who runs and jumps, a joystick and a button for
two thumbs, coins with sounds, a font for Kurdish and Latin, light that is good for a phone. Then make
it the user's own game. Before you say that a game is done, let `mesa-game play` try it, and look at
play.png, too. Work in small steps: write, `mesa-game check`, `mesa-game look`, and ALWAYS look
at the picture before you go on. `godot` itself says "exit 0" even when all has gone wrong.

FILES. A game is a folder of text files, and you write all of them yourself. The smallest one is
project.godot, a scene (.tscn) and a script (.gd). This is a good project.godot for a phone:

config_version=5
[application]
config/name="Akre"
run/main_scene="res://main.tscn"
[display]
window/size/viewport_width=720
window/size/viewport_height=1280
window/handheld/orientation=1
window/stretch/mode="canvas_items"
window/stretch/aspect="expand"
[rendering]
renderer/rendering_method="mobile"
textures/vram_compression/import_etc2_astc=true

(orientation 1 stands upright, 0 lies on its side. For that, turn width and height around.)

SCENES. Leave out `uid` and `unique_id`, Godot does not need them. First come the files that are used,
then resources that are made here, then the nodes. The first node has no parent:

[gd_scene format=3]
[ext_resource type="Script" path="res://main.gd" id="1"]
[ext_resource type="PackedScene" path="res://models/man.glb" id="2"]
[sub_resource type="BoxShape3D" id="floor"]
size = Vector3(20, 1, 20)
[node name="Main" type="Node3D"]
script = ExtResource("1")
[node name="Floor" type="StaticBody3D" parent="."]
[node name="Shape" type="CollisionShape3D" parent="Floor"]
position = Vector3(0, -0.5, 0)
shape = SubResource("floor")
[node name="Man" parent="." instance=ExtResource("2")]

A shape only stops things and is not seen. What is seen is a MeshInstance3D with a mesh, such as a
sub_resource of type "PlaneMesh" (size = Vector2(20, 20)), or a model.
Keep scenes small, one for each thing, and put them together with `instance`. A 3D scene stays dark
without a DirectionalLight3D (shadow_enabled = true) and a WorldEnvironment with an Environment.

MODELS FROM BLENDER. Save them right into the game: `mesa-3d make man.py models/man`, and use
models/man.glb like a scene, as above.
- Movements are in its AnimationPlayer: `$Man.find_child("AnimationPlayer").play("Sprint")`. Godot takes
  "_Loop" off their names and repeats these by itself: "Sprint_Loop" is "Sprint" in the game.
- People from mesa-3d look to +Z, but in Godot forward is -Z. Turn them by 180 degrees around Y inside
  of the thing that moves.
- An object whose name ends with "-col" in Blender gets a wall of its exact shape, and one with
  "-convcol" a simpler and faster one.
- A phone likes few triangles: about 15,000 for the hero, 5,000 for others, 500 for small things.

TOUCH. A `Button` hears one finger only, so it is for menus. What is pressed while the other thumb is
on the joystick is a TouchScreenButton with an action, such as &"ui_accept". `VirtualJoystick` is a ready joystick: give it action_left,
action_right, action_up and action_down (such as &"ui_left"), and read it in _physics_process with
`Input.get_vector("ui_left", "ui_right", "ui_up", "ui_down")`. Swipes are InputEventScreenDrag in
`_input`. Make everything that is touched at least 130 wide and high in a 720 wide game, and keep it
80 away from the edges.

KURDISH AND ARABIC. The letters join and go from right to left by themselves. The font has to know
them: `font.tres` of the new game does, and gui/theme/custom_font makes it the font of everything.

SLIDERS. In the test app each number with a range gets a slider over the running game, behind the
small button at the top right. The user moves it, sees at once how it plays, and "Keep" writes the
number into your script, or into the scene when that sets it. So give a range to every number that
decides how the game feels, and give it a clear name:

@export_range(1, 15, 0.1) var speed := 6.0

That is the least, the most, and one step. It works for float and int, in scripts of nodes. Read the
number again each time that you use it, and do not copy it in _ready. After the user has kept some,
the files have changed: read them before you write them.

THE APP. The user plays the game on this phone with Draft UI: it builds a test app and installs it.
Say so when the game runs without mistakes. `mesa-game app` makes the .apk itself. Its icon is
config/icon="res://icon.png" below [application], a square picture of 512 or more. A project may have
its own export_presets.cfg with platform="Android", for permissions such as
permissions/internet=true or version/name="1.2". Do not set up Google's tools, nothing needs them.

FAST ON A PHONE. Use the "mobile" renderer, one light with a shadow, and MultiMeshInstance3D for many
equal things. Take things that are used again and again from a list instead of making new ones.
When the game is on the phone and you have the phone tools, open it and measure it while it is played:
run_actions with "smoothness" set to its package, and actions that move the hero (a long swipe on the
joystick, taps on the jump button). It tells how many pictures a second the phone really shows. If it
is not smooth, make it lighter and measure again.
