extends CharacterBody3D

const SPEED := 4.0

func _ready() -> void:
	$Man.find_child("AnimationPlayer").play("Sprint")

func _physics_process(delta: float) -> void:
	var way := Input.get_vector("ui_left", "ui_right", "ui_up", "ui_down")
	velocity.x = way.x * SPEED
	velocity.z = -1.0
	if not is_on_floor():
		velocity.y -= 9.8 * delta
	move_and_slide()
	if Engine.get_physics_frames() == 100:
		print("on the floor: ", is_on_floor(), " at ", position)
