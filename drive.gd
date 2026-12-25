extends Node
var n := 0
func shot(name):
	await RenderingServer.frame_post_draw
	get_viewport().get_texture().get_image().save_png("/tmp/tune_%s.png" % name)
func touch(p, down, i := 0):
	var e := InputEventScreenTouch.new(); e.index = i; e.position = p; e.pressed = down; Input.parse_input_event(e)
func move(p, i := 0):
	var e := InputEventScreenDrag.new(); e.index = i; e.position = p; Input.parse_input_event(e)
func tap(p): touch(p, true); await wait(0.05); touch(p, false)
func wait(s): await get_tree().create_timer(s, true, false, true).timeout
func _ready():
	await wait(1.0)
	var tune = get_tree().root.get_child(-1, true); print("last ", tune, " seen as last by the game ", get_tree().root.get_child(-1))
	var d = tune.dp(); print("dp ", d, " room ", tune.room(), " sliders ", tune.dials.map(func(s): return [s.label, s.low, s.high, s.step, s.now, s.scripts]))
	await shot("1")
	var c = func(p): return p * d
	await tap(c.call(tune.place().get_center())); await wait(0.1); await shot("2"); await wait(0.6); await shot("3")
	var hero = get_tree().current_scene.get_node("Hero"); var pl = tune.place()
	var w = Vector2(get_window().size); print("pad ", get_tree().current_scene.get_node("Hud").get_children().map(func(n): return [n.name, n.get("position"), n.get("size")]))
	touch(w * Vector2(0.29, 0.845), true, 1); await wait(0.1)
	for k in 6: move(w * Vector2(0.29 + 0.02 * k, 0.845), 1); await wait(0.05)
	for k in 6: await wait(0.3); print("runs ", hero.velocity, hero.position, Input.get_vector("ui_left", "ui_right", "ui_up", "ui_down"))
	var y = pl.position.y + 10 + 47
	touch(c.call(Vector2(pl.position.x + 200, y)), true, 0); for x in range(200, 330, 10): move(c.call(Vector2(pl.position.x + x, y)), 0); await wait(0.02)
	await wait(0.2); print("speed ", hero.speed, " velocity ", hero.velocity, hero.position); touch(c.call(Vector2(pl.position.x + 330, y)), false, 0); await wait(0.1); await shot("4")
	touch(w * Vector2(0.39, 0.845), false, 1)
	await tap(c.call(tune.buttons(pl.size).keep.get_center() + pl.position)); await wait(0.2); await shot("5"); print("said ", tune.said)
	await wait(2.2); await tap(c.call(tune.buttons(pl.size).undo.get_center() + pl.position)); await wait(0.2); print("undone ", hero.speed); await shot("6")
	await tap(c.call(tune.buttons(pl.size).close.get_center() + pl.position)); await wait(0.5); print("open ", tune.is_open); await shot("7")
	get_tree().quit()
