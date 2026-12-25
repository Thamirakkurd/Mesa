extends Node3D
## The level: the camera follows the hero, and coins are counted.

const BEHIND := Vector3(0, 5, 8)
const FOLLOWS := 5.0

var coins := 0

func _ready() -> void:
	for coin: Area3D in $Coins.get_children():
		coin.taken.connect(_on_coin_taken)
	$Hud.show_coins(coins, $Coins.get_child_count())

func _process(delta: float) -> void:
	$Camera.position = $Camera.position.lerp($Hero.position + BEHIND, minf(FOLLOWS * delta, 1.0))

func _on_coin_taken() -> void:
	coins += 1
	$Hud.show_coins(coins, $Coins.get_child_count())
