extends CanvasLayer
## What stands on top of the game. TouchScreenButton is used for all that is pressed while the
## other thumb is on the joystick: a normal Button hears one finger only.

func show_coins(coins: int, of: int) -> void:
	$Coins.text = "%d / %d" % [coins, of]
