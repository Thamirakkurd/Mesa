# Puts four moments of the game beside each other in one picture.
extends SceneTree

const HEIGHT := 960

func _init() -> void:
	var words := OS.get_cmdline_user_args()
	var names := Array(DirAccess.get_files_at(words[0])).filter(func(name): return name.ends_with(".png"))
	names.sort()
	if names.is_empty():
		push_error("The game has shown nothing")
		quit()
		return
	var sheet: Image
	for part in 4:
		# The first moments are often still empty.
		var name: String = names[(names.size() - 1) * (part + 1) / 4]
		var picture := Image.load_from_file(words[0].path_join(name))
		var width := HEIGHT * picture.get_width() / picture.get_height()
		picture.resize(width, HEIGHT)
		if not sheet:
			sheet = Image.create_empty(width * 4 + 24, HEIGHT, false, picture.get_format())
		sheet.blit_rect(picture, Rect2i(0, 0, width, HEIGHT), Vector2i(part * (width + 8), 0))
	sheet.save_png(words[1])
	print("The picture: ", words[1])
	quit()
