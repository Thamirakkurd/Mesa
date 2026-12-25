extends CharacterBody3D
## The hero: the joystick moves him, and the button lets him jump. "Look" is only what is seen of
## him, so a model from Blender can take its place.

const SPEED := 6.0
const JUMP := 9.0
const GRAVITY := 22.0
const TURNS := 12.0

func _physics_process(delta: float) -> void:
	var stick := Input.get_vector("ui_left", "ui_right", "ui_up", "ui_down")
	velocity.x = stick.x * SPEED
	velocity.z = stick.y * SPEED
	if not is_on_floor():
		velocity.y -= GRAVITY * delta
	elif Input.is_action_pressed("ui_accept"):
		velocity.y = JUMP
		$Jump.play()
	if stick.length() > 0.1:
		# Forward is -Z.
		$Look.rotation.y = lerp_angle($Look.rotation.y, atan2(-stick.x, -stick.y), TURNS * delta)
	move_and_slide()
	if position.y < -10.0:
		position = Vector3.UP
		velocity = Vector3.ZERO
