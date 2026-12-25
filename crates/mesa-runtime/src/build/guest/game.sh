#!/bin/bash
# Makes a test app out of a game made with Godot. Godot lives in the other Linux, and
# `mesa-game app` does the work there. Mesa sets PROJECT, the folder of the game, and NAME, what
# the test app is called.
cd "$PROJECT" || { echo "@@ fail The project is not there"; exit 1; }
echo "@@ step Tools"
echo "@@ tool Godot"
mesa-game app --for-mesa "$NAME" 2>&1
echo "@@ fail Godot could not do it. Look for it under Programs."
