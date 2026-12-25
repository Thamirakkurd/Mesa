extends CanvasLayer
## Mesa puts this into the test app of a game, never into the game itself. Each number that the
## scripts export with a range gets a slider over the running game: a moved slider changes the game
## at once, "Keep" lets Mesa write the numbers into the project, and "Undo" takes them back.
##
## All of it is drawn and touched by hand. Godot's own sliders hear one finger only, and the others
## are playing meanwhile.

## The app that these numbers belong to. The next one has them in its scripts already.
const BUILD := "@BUILD@"
const KEPT := "user://mesa_tune.json"
const MESA := "com.thamir.mesa.tune"

## Measures are in dp, like in Mesa.
const EDGE := 12.0
const TOP := 10.0
const ROW := 61.0
const PAD := 18.0
const BUTTON := 46.0
const FOOT := 72.0
const ROUND := 28.0
const GROWS := 0.2
## More rows than these are reached with a finger. The part of a row tells that there are more.
const SHOWN := 4
const PART := 0.45

## Glass: what lies below it, soft and tinted, with round corners.
const GLASS := """shader_type canvas_item;
uniform sampler2D below : hint_screen_texture, repeat_disable, filter_linear_mipmap;
uniform vec4 tint : source_color;
uniform vec2 size;
uniform float corner;
uniform float blur;
void fragment() {
	vec2 far = abs(UV * size - size * 0.5) - size * 0.5 + corner;
	float edge = length(max(far, 0.0)) + min(max(far.x, far.y), 0.0) - corner;
	vec3 seen = vec3(0.0);
	for (int i = 0; i < 12; i++) {
		float turn = float(i) * 2.4;
		vec2 away = vec2(cos(turn), sin(turn)) * sqrt((float(i) + 0.5) / 12.0) * blur;
		seen += textureLod(below, SCREEN_UV + away * SCREEN_PIXEL_SIZE, 3.0).rgb / 12.0;
	}
	COLOR = vec4(mix(seen, tint.rgb, tint.a), 1.0 - smoothstep(-1.0, 0.5, edge));
}"""

class Dial:
	var script_file: String
	var scripts: Array[String]
	var name: StringName
	var label: String
	var low: float
	var high: float
	var step: float
	var whole: bool
	## As it is in the project, and as it is in the game now.
	var first: float
	var now: float
	## The things in the game that have it, by number, since they come and go.
	var owners: Array[int]

	func words(value: float) -> String:
		return str(roundi(value)) if whole else String.num(value, maxi(step_decimals(step), 1))

	## As a script has it, with all that is behind the point.
	func exact(value: float) -> String:
		return str(roundi(value)) if whole else String.num(value, 6)

var colors := {
	glass = Color("f6e9f1d9"), on = Color("2a1a24"), soft = Color("5c4452"),
	accent = Color("8c356c"), on_accent = Color.WHITE, button = Color("ead2df"),
}
var dials: Array[Dial] = []
var known := {}
var kept := {}
var font := SystemFont.new()
var glass := ColorRect.new()
var page := Control.new()
var rows := Control.new()
var is_open := false
var grown := 0.0
var grows: Tween
var scrolled := 0.0
var said := ""
## The finger that is on the panel, and what it does there.
var finger := -1
var began := Vector2.ZERO
var holds: Dial
var is_scrolling := false
var is_sliding := false
var is_mouse_ours := false

func _ready() -> void:
	layer = 128
	process_mode = Node.PROCESS_MODE_ALWAYS
	font.font_names = ["Roboto"]
	font.font_weight = 500
	# Sharp letters, also when the game's own window is stretched.
	font.oversampling = 1.0
	var shader := Shader.new()
	shader.code = GLASS
	glass.material = ShaderMaterial.new()
	glass.material.shader = shader
	for part: Control in [glass, page, rows]:
		part.mouse_filter = Control.MOUSE_FILTER_IGNORE
		part.clip_contents = true
		add_child(part)
	page.draw.connect(_draw_page)
	rows.draw.connect(_draw_rows)
	hide()
	read_kept()
	get_tree().node_added.connect(_on_node_added)
	find_all(get_tree().root)
	go_last.call_deferred()

## Whoever comes last hears of a touch first. The game does not see this node among its own.
func go_last() -> void:
	var root := get_tree().root
	root.remove_child(self)
	root.add_child(self, false, Node.INTERNAL_MODE_BACK)

# ---- the numbers of the game ----

func find_all(node: Node) -> void:
	_on_node_added(node)
	for child in node.get_children():
		find_all(child)

func _on_node_added(node: Node) -> void:
	var script: Script = node.get_script()
	if script == null or node == self:
		return
	if script not in known:
		known[script] = read_script(script)
	for name: StringName in known[script]:
		join(node, name, known[script][name])

## The numbers with a range, each with its range and the scripts from which it comes.
func read_script(script: Script) -> Dictionary:
	var found := {}
	for entry in script.get_script_property_list():
		if entry.hint != PROPERTY_HINT_RANGE or entry.type not in [TYPE_FLOAT, TYPE_INT]:
			continue
		var parts: PackedStringArray = entry.hint_string.split(",")
		# It is kept in other units than the ones it is shown in.
		if parts.size() < 2 or "radians_as_degrees" in parts:
			continue
		var is_whole: bool = entry.type == TYPE_INT
		var has_step := parts.size() > 2 and parts[2].is_valid_float() and parts[2].to_float() > 0
		var step := parts[2].to_float() if has_step else 1.0 if is_whole else 0.1
		var scripts: Array[String] = []
		var from := script
		while from != null and entry.name in from.get_script_property_list().map(func(one): return one.name):
			scripts.append(from.resource_path)
			from = from.get_base_script()
		found[StringName(entry.name)] = [parts[0].to_float(), parts[1].to_float(), step, is_whole, scripts]
	return found

func join(node: Node, name: StringName, about: Array) -> void:
	var file: String = about[4].back()
	var value: float = node.get(name)
	var dial: Dial = null
	for one in dials:
		if one.script_file == file and one.name == name:
			dial = one
	if dial == null:
		dial = Dial.new()
		dial.script_file = file
		dial.name = name
		dial.label = name.capitalize().to_lower()
		dial.label[0] = dial.label[0].to_upper()
		dial.low = minf(about[0], value)
		dial.high = maxf(about[1], value)
		dial.step = about[2]
		dial.whole = about[3]
		dial.first = value
		dial.now = value
		var before: Array = kept.get(file + ":" + name, [])
		if before.size() == 2 and is_equal_approx(before[0], value):
			dial.now = before[1]
		for one in dials:
			if one.label == dial.label:
				one.label += " · " + one.script_file.get_file().get_basename()
				dial.label += " · " + file.get_file().get_basename()
		dials.append(dial)
		appear()
	for script in about[4]:
		if script not in dial.scripts:
			dial.scripts.append(script)
	dial.owners.append(node.get_instance_id())
	# One that has a number of its own keeps it.
	if dial.now != dial.first and is_equal_approx(value, dial.first):
		node.set(name, as_number(dial, dial.now))

func as_number(dial: Dial, value: float) -> Variant:
	return roundi(value) if dial.whole else value

func change(dial: Dial, value: float) -> void:
	if is_equal_approx(value, dial.now):
		return
	var there: Array[int] = []
	for id in dial.owners:
		var node := instance_from_id(id) as Node
		if node == null:
			continue
		there.append(id)
		if is_equal_approx(node.get(dial.name), dial.now):
			node.set(dial.name, as_number(dial, value))
	dial.owners = there
	dial.now = value
	said = ""
	redraw()

func changed() -> Array[Dial]:
	return dials.filter(func(one: Dial) -> bool: return not is_equal_approx(one.now, before_keep(one)))

## What "Undo" goes back to: the project, or what was kept last.
func before_keep(dial: Dial) -> float:
	var last: Array = kept.get(dial.script_file + ":" + dial.name, [])
	return last[1] if last.size() == 2 else dial.first

func read_kept() -> void:
	var text := FileAccess.get_file_as_string(KEPT) if FileAccess.file_exists(KEPT) else ""
	var saved: Variant = JSON.parse_string(text) if text != "" else null
	if saved is Dictionary and saved.get("build") == BUILD:
		kept = saved.numbers

func keep() -> void:
	var numbers := changed()
	if numbers.is_empty():
		return
	var words := numbers.map(func(one: Dial) -> Dictionary: return {
		scripts = one.scripts, name = one.name,
		from = one.exact(before_keep(one)), to = one.exact(one.now),
	})
	if ask_mesa("keep", JSON.stringify(words)) == "":
		said = "Not kept"
	else:
		for one in numbers:
			kept[one.script_file + ":" + one.name] = [one.first, one.now]
		var file := FileAccess.open(KEPT, FileAccess.WRITE)
		if file:
			file.store_string(JSON.stringify({build = BUILD, numbers = kept}))
		said = "Kept"
	redraw()
	await get_tree().create_timer(2.0, true, false, true).timeout
	said = ""
	redraw()

## Mesa's answer, or nothing when it is not there or says no.
func ask_mesa(what: String, words: String) -> String:
	var runtime := Engine.get_singleton("AndroidRuntime") if Engine.has_singleton("AndroidRuntime") else null
	if runtime == null:
		return ""
	var uri: Object = JavaClassWrapper.wrap("android.net.Uri").parse("content://" + MESA)
	var answer: Object = runtime.getApplicationContext().getContentResolver().call(uri, what, words, null)
	if JavaClassWrapper.get_exception() != null or answer == null:
		return ""
	var text: Variant = answer.getString("text")
	return text if text is String else ""

# ---- the panel ----

func redraw() -> void:
	page.queue_redraw()
	rows.queue_redraw()

func appear() -> void:
	if visible:
		redraw()
		return
	var text := ask_mesa("look", "")
	var look: Variant = JSON.parse_string(text) if text != "" else null
	if look is Dictionary:
		for name: String in colors:
			colors[name] = Color(look.get(name, colors[name].to_html()))
	show()

func dp() -> float:
	return maxf(DisplayServer.screen_get_dpi() / 160.0, 1.0)

## The whole screen without its cameras and bars, in dp.
func room() -> Rect2:
	var window := Rect2(Vector2.ZERO, DisplayServer.window_get_size())
	var safe := Rect2(DisplayServer.get_display_safe_area())
	safe.position -= Vector2(DisplayServer.window_get_position())
	var free := window.intersection(safe) if safe.has_area() else window
	if not free.has_area():
		free = window
	return Rect2(free.position / dp(), free.size / dp()).grow(-EDGE)

func rows_height() -> float:
	var most := SHOWN + PART if dials.size() > SHOWN else float(SHOWN)
	return minf(minf(dials.size(), most) * ROW, room().size.y - TOP - FOOT)

## How far the rows can go up.
func hidden_height() -> float:
	return dials.size() * ROW - rows_height()

## Where the panel is, on its way between the small button (0) and all of it (1).
func place(way := grown) -> Rect2:
	var all := room()
	var small := Rect2(all.end.x - BUTTON, all.position.y, BUTTON, BUTTON)
	var wide := minf(all.size.x, 420.0)
	var large := Rect2(all.end.x - wide, all.position.y, wide, TOP + rows_height() + FOOT)
	return Rect2(small.position.lerp(large.position, way), small.size.lerp(large.size, way))

func open(yes: bool) -> void:
	is_open = yes
	if grows:
		grows.kill()
	grows = create_tween().set_ease(Tween.EASE_OUT).set_trans(Tween.TRANS_CUBIC)
	grows.set_ignore_time_scale(true)
	grows.tween_property(self, "grown", 1.0 if yes else 0.0, GROWS)

func _process(_delta: float) -> void:
	if not visible:
		return
	# One step is one point of the screen, however large the game says that its window is.
	var to_screen := get_viewport().get_final_transform()
	if transform != to_screen.affine_inverse():
		transform = to_screen.affine_inverse()
	var at := place()
	var here := Rect2(at.position * dp(), at.size * dp())
	if here == Rect2(page.position, page.size):
		return
	for part: Control in [glass, page]:
		part.position = here.position
		part.size = here.size
	rows.position = here.position + Vector2(0, TOP) * dp()
	rows.size = Vector2(here.size.x, minf(rows_height() * dp(), here.size.y - TOP * dp()))
	# Glass costs a little, so the small button goes without.
	glass.visible = grown > 0
	glass.material.set_shader_parameter("tint", colors.glass)
	glass.material.set_shader_parameter("size", here.size)
	glass.material.set_shader_parameter("corner", lerpf(BUTTON / 2, ROUND, grown) * dp())
	glass.material.set_shader_parameter("blur", 34.0 * dp())
	redraw()

func box(on: Control, rect: Rect2, color: Color) -> void:
	var style := StyleBoxFlat.new()
	style.bg_color = color
	style.set_corner_radius_all(int(minf(rect.size.x, rect.size.y) / 2 * dp()))
	style.corner_detail = 12
	on.draw_style_box(style, Rect2(rect.position * dp(), rect.size * dp()))

func write(on: Control, text: String, at: Vector2, color: Color, wide: float, to := HORIZONTAL_ALIGNMENT_LEFT) -> void:
	on.draw_string(font, at * dp(), text, to, wide * dp(), roundi(16 * dp()), color)

func line(points: PackedVector2Array, color: Color) -> void:
	for i in points.size():
		points[i] *= dp()
	page.draw_polyline(points, color, 2 * dp(), true)

func faded(color: Color, much: float) -> Color:
	return Color(color, color.a * much)

func _draw_page() -> void:
	var size := page.size / dp()
	var clear := 1.0 - minf(grown * 3, 1.0)
	if clear > 0:
		# The small button: three sliders.
		box(page, Rect2(Vector2.ZERO, size), faded(colors.glass, clear))
		for i in 3:
			var y := 16.0 + i * 7
			var x: float = [26.0, 18.0, 29.0][i]
			line([Vector2(14, y), Vector2(32, y)], faded(colors.on, clear))
			page.draw_circle(Vector2(x, y) * dp(), 3 * dp(), faded(colors.on, clear), true, -1, true)
	var seen := clampf(grown * 2 - 1, 0, 1)
	if seen == 0:
		return
	# All of it stands where it will be, and the panel grows over it from the right.
	var large := place(1.0).size
	page.draw_set_transform(Vector2(size.x - large.x, 0) * dp())
	var three := buttons(large)
	var can := 0.45 if changed().is_empty() else 1.0
	box(page, three.keep, faded(colors.accent, seen * (can if said == "" else 1.0)))
	middle(said if said != "" else "Keep", three.keep, faded(colors.on_accent, seen))
	box(page, three.undo, faded(colors.button, seen))
	middle("Undo", three.undo, faded(colors.on, seen * can))
	box(page, three.close, faded(colors.button, seen))
	var c: Vector2 = three.close.get_center()
	line([c + Vector2(-6, 3), c + Vector2(0, -3), c + Vector2(6, 3)], faded(colors.on, seen))

func _draw_rows() -> void:
	var seen := clampf(grown * 2 - 1, 0, 1)
	if seen == 0:
		return
	var large := place(1.0).size
	rows.draw_set_transform(Vector2(rows.size.x - large.x * dp(), 0))
	var wide := large.x - PAD * 2
	for i in dials.size():
		var y := i * ROW - scrolled
		var dial := dials[i]
		var x := wide * inverse_lerp(dial.low, dial.high, dial.now) if dial.high > dial.low else 0.0
		write(rows, dial.label, Vector2(PAD, y + 26), faded(colors.on, seen), wide * 0.75)
		write(rows, dial.words(dial.now), Vector2(PAD, y + 26), faded(colors.soft, seen), wide, HORIZONTAL_ALIGNMENT_RIGHT)
		box(rows, Rect2(PAD, y + 44, wide, 6), faded(Color(colors.accent, 0.24), seen))
		box(rows, Rect2(PAD, y + 44, x, 6), faded(colors.accent, seen))
		box(rows, Rect2(PAD + clampf(x - 3, 0, wide - 6), y + 34, 6, 26), faded(colors.accent, seen))

func middle(text: String, rect: Rect2, color: Color) -> void:
	write(page, text, Vector2(rect.position.x, rect.get_center().y + 5.5), color, rect.size.x, HORIZONTAL_ALIGNMENT_CENTER)

## The three buttons below the sliders, seen from the panel's own corner.
func buttons(size: Vector2) -> Dictionary:
	var y := size.y - BUTTON - 14
	var close := Rect2(size.x - 16 - BUTTON, y, BUTTON, BUTTON)
	var undo := Rect2(close.position.x - 8 - 80, y, 80, BUTTON)
	return {keep = Rect2(16, y, undo.position.x - 8 - 16, BUTTON), undo = undo, close = close}

# ---- fingers ----

func _input(event: InputEvent) -> void:
	if not visible:
		return
	var ours := false
	if event is InputEventScreenTouch:
		ours = press(event) if event.pressed else let_go(event)
	elif event is InputEventScreenDrag and event.index == finger:
		drag(at_dp(event.position))
		ours = true
	elif event is InputEventMouseButton and event.pressed:
		# Godot tells of the first finger once more, as a mouse.
		is_mouse_ours = place().has_point(at_dp(event.position))
		ours = is_mouse_ours
	elif event is InputEventMouse:
		ours = is_mouse_ours
	if ours:
		get_viewport().set_input_as_handled()

func at_dp(where: Vector2) -> Vector2:
	return get_viewport().get_final_transform() * where / dp()

func press(event: InputEventScreenTouch) -> bool:
	var at := at_dp(event.position)
	if not place().has_point(at):
		return false
	if finger != -1:
		return true
	finger = event.index
	began = at
	holds = null
	is_scrolling = false
	# With more sliders than there is room for, the finger shows first what it wants.
	is_sliding = hidden_height() <= 0
	var inside := at - place().position
	var row := floori((inside.y - TOP + scrolled) / ROW)
	if is_open and inside.y < TOP + rows_height() and row >= 0 and row < dials.size():
		holds = dials[row]
		drag(at)
	return true

func drag(at: Vector2) -> void:
	if holds == null:
		return
	var way := (at - began).abs()
	if not is_sliding and not is_scrolling and maxf(way.x, way.y) > 8:
		is_scrolling = way.y > way.x
		is_sliding = not is_scrolling
	if is_scrolling:
		scrolled = clampf(scrolled + began.y - at.y, 0, hidden_height())
		began = at
		redraw()
	elif is_sliding:
		slide(at)

func slide(at: Vector2) -> void:
	var wide: float = place().size.x - PAD * 2
	var part: float = (at.x - place().position.x - PAD) / wide
	var value: float = holds.low + snappedf(part * (holds.high - holds.low), holds.step)
	change(holds, clampf(value, holds.low, holds.high))

func let_go(event: InputEventScreenTouch) -> bool:
	if event.index != finger:
		return false
	finger = -1
	var at := at_dp(event.position)
	if holds != null:
		# A tap on a slider moves it, too.
		if not is_scrolling and not event.canceled:
			slide(at)
		return true
	if event.canceled or not place().has_point(at):
		return true
	if not is_open:
		open(true)
		return true
	var three := buttons(place().size)
	var inside := at - place().position
	if three.close.has_point(inside):
		open(false)
	elif three.undo.has_point(inside):
		for one in changed():
			change(one, before_keep(one))
	elif three.keep.has_point(inside):
		keep()
	return true
