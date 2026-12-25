# Loads every script and every scene, so that Godot tells what is wrong with them.
extends SceneTree

func _init() -> void:
	look_into("res://")
	quit()

func look_into(folder: String) -> void:
	for name in DirAccess.get_directories_at(folder):
		# What others have made is their business.
		if not name.begins_with(".") and name != "addons":
			look_into(folder.path_join(name))
	for name in DirAccess.get_files_at(folder):
		if name.get_extension() in ["gd", "tscn", "tres", "gdshader"]:
			ResourceLoader.load(folder.path_join(name))
