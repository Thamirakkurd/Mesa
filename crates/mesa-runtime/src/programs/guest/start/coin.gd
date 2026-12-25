extends Area3D
## A coin that turns, and is gone when somebody touches it.

signal taken

const TURNS := 2.5

func _ready() -> void:
	body_entered.connect(_on_body_entered)

func _process(delta: float) -> void:
	rotate_y(TURNS * delta)

func _on_body_entered(_body: Node3D) -> void:
	# Its sound goes on for a moment after it is gone.
	set_deferred("monitoring", false)
	hide()
	$Sound.play()
	taken.emit()
