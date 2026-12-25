# Plays the game with two thumbs, like somebody who tries it for the first time, and tells what
# came of it.
extends SceneTree

## A phone draws more than this slowly.
const MANY_DRAWS := 400
const MANY_TRIANGLES := 300_000
## Whoever is this far below the start has fallen out of the world.
const DEEP := 60.0

## How long to play, and the folder for the pictures.
var words := OS.get_cmdline_user_args()
var dice := RandomNumberGenerator.new()
var is_told := false
var heroes := {}
var used := {"joystick": 0, "touch buttons": 0, "buttons": 0, "taps": 0}
var pictures := 0
var most_draws := 0
var most_triangles := 0

func _initialize() -> void:
	# The same game is played each time, so that a mistake comes again.
	dice.seed = 7
	change_scene_to_file(ProjectSettings.get_setting("application/run/main_scene"))
	play(float(words[0]))

func _finalize() -> void:
	tell()

func play(seconds: float) -> void:
	await wait(1.0)
	var begins := now()
	while now() < begins + seconds:
		if now() >= begins + pictures * seconds / 4:
			picture()
		var sticks := seen("VirtualJoystick")
		var touches := seen("TouchScreenButton")
		var buttons := seen("BaseButton")
		if not sticks.is_empty():
			await run(sticks[0], touches)
		elif not touches.is_empty():
			await hold(1, middle(pick(touches)), 0.2)
			used["touch buttons"] += 1
		elif not buttons.is_empty():
			await click(middle(pick(buttons)))
			used["buttons"] += 1
		else:
			var screen := root.get_visible_rect().size
			await hold(0, Vector2(dice.randf(), dice.randf()) * screen, 0.15)
			used["taps"] += 1
		await wait(0.2)
	tell()
	quit()

func picture() -> void:
	pictures += 1
	root.get_texture().get_image().save_png("%s/%d.png" % [words[1], pictures])

## One thumb on the joystick, and the other one presses something now and then.
func run(stick: Control, touches: Array[Node]) -> void:
	var from := middle(stick)
	var to := from + Vector2.from_angle(dice.randf() * TAU) * stick.size.x * 0.4
	watch()
	touch(0, from, true)
	drag(0, to)
	used["joystick"] += 1
	await wait(0.5)
	if not touches.is_empty() and dice.randf() < 0.6:
		await hold(1, middle(pick(touches)), 0.15)
		used["touch buttons"] += 1
	await wait(0.5)
	touch(0, to, false)
	watch()

## Where everybody is who can walk.
func watch() -> void:
	for kind: String in ["CharacterBody3D", "CharacterBody2D", "RigidBody3D", "RigidBody2D", "VehicleBody3D"]:
		for body in root.find_children("*", kind, true, false):
			var at: Variant = body.global_position
			if not heroes.has(body.name):
				heroes[body.name] = {"start": at, "at": at, "way": 0.0}
			var about: Dictionary = heroes[body.name]
			about.way += (at - about.at).length()
			about.at = at

func tell() -> void:
	if is_told:
		return
	is_told = true
	var did := used.keys().filter(func(what: String) -> bool: return used[what] > 0)
	print("Used: ", ", ".join(did.map(func(what: String) -> String: return "%s %d times" % [what, used[what]])))
	var moved := 0.0
	for hero: String in heroes:
		var about: Dictionary = heroes[hero]
		moved = maxf(moved, about.way)
		if about.way > 0.01:
			print("%s went %.1f and is at %s" % [hero, about.way, about.at])
		if about.at is Vector3 and about.at.y < about.start.y - DEEP:
			push_warning("%s has fallen out of the world" % hero)
	if used["joystick"] > 0 and moved < 0.5:
		push_warning("The joystick moves nobody")
	print("The heaviest picture: %d things to draw, %d triangles" % [most_draws, most_triangles])
	if most_draws > MANY_DRAWS:
		push_warning("%d things to draw are too many for a phone. Join what stands still, use MultiMeshInstance3D" % most_draws)
	if most_triangles > MANY_TRIANGLES:
		push_warning("%d triangles are too many for a phone. Use lighter models" % most_triangles)

func _process(_delta: float) -> bool:
	most_draws = maxi(most_draws, RenderingServer.get_rendering_info(RenderingServer.RENDERING_INFO_TOTAL_DRAW_CALLS_IN_FRAME))
	most_triangles = maxi(most_triangles, RenderingServer.get_rendering_info(RenderingServer.RENDERING_INFO_TOTAL_PRIMITIVES_IN_FRAME))
	return false

func now() -> float:
	# With --fixed-fps 30 the game knows no other time.
	return Engine.get_process_frames() / 30.0

func wait(seconds: float) -> void:
	await create_timer(seconds).timeout

func seen(kind: String) -> Array[Node]:
	return root.find_children("*", kind, true, false).filter(
			func(node: Node) -> bool: return node.is_visible_in_tree() and not (node is BaseButton and node.disabled))

func pick(of: Array[Node]) -> Node:
	return of[dice.randi() % of.size()]

func middle(node: Node) -> Vector2:
	var inside := Vector2.ZERO
	if node is Control:
		inside = node.size / 2
	elif node is TouchScreenButton and node.texture_normal:
		inside = node.texture_normal.get_size() / 2
	return node.get_global_transform_with_canvas() * inside

func send(event: InputEvent, at: Vector2) -> void:
	event.position = root.get_final_transform() * at
	Input.parse_input_event(event)

func touch(finger: int, at: Vector2, is_down: bool) -> void:
	var event := InputEventScreenTouch.new()
	event.index = finger
	event.pressed = is_down
	send(event, at)

func drag(finger: int, at: Vector2) -> void:
	var event := InputEventScreenDrag.new()
	event.index = finger
	send(event, at)

func hold(finger: int, at: Vector2, seconds: float) -> void:
	touch(finger, at, true)
	await wait(seconds)
	touch(finger, at, false)

## Normal buttons hear the first finger as a mouse.
func click(at: Vector2) -> void:
	for is_down: bool in [true, false]:
		var event := InputEventMouseButton.new()
		event.button_index = MOUSE_BUTTON_LEFT
		event.pressed = is_down
		send(event, at)
		await wait(0.1)
