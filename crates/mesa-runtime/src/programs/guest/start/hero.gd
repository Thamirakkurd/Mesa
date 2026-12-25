extends CharacterBody3D
## The hero: the joystick moves him, and the button lets him jump. "Look" is only what is seen of
## him, so a model from Blender can take its place.

## Numbers with a range get sliders in the test app, to try them while the game runs.
@export_range(1, 15, 0.1) var speed := 6.0
@export_range(1, 20, 0.1) var jump := 9.0
@export_range(5, 60, 0.5) var gravity := 22.0

const TURNS := 12.0

func _physics_process(delta: float) -> void:
	var stick := Input.get_vector("ui_left", "ui_right", "ui_up", "ui_down")
	velocity.x = stick.x * speed
	velocity.z = stick.y * speed
	if not is_on_floor():
		velocity.y -= gravity * delta
	elif Input.is_action_pressed("ui_accept"):
		velocity.y = jump
		$Jump.play()
	if stick.length() > 0.1:
		# Forward is -Z.
		$Look.rotation.y = lerp_angle($Look.rotation.y, atan2(-stick.x, -stick.y), TURNS * delta)
	move_and_slide()
	if position.y < -10.0:
		position = Vector3.UP
		velocity = Vector3.ZERO
