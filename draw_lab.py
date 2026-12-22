"""Can an on-phone model plan a drawing? It lists named shapes; Mesa would move the finger."""
import sys
sys.argv = sys.argv[:4] + sys.argv[4:]
src = open("run2.py").read(); exec(src[:src.index("import prompts, screens")])
SYSTEM = """You draw with a finger on a square page. x goes from 0 on the left to 100 on the right, y from 0 at the top to 100 at the bottom.
Write one shape per line, with what it is first:
name: circle x y radius
name: oval x y width height
name: line x y x y x y ... (through all these points)
Begin with the big shapes, then add what makes it easy to recognise. Shapes that belong together must touch."""
EXAMPLES = [("a house", "wall: line 25 45 25 90 75 90 75 45 25 45\nroof: line 18 45 50 15 82 45\ndoor: line 44 90 44 66 56 66 56 90\nleft window: line 31 54 31 63 39 63 39 54 31 54\nright window: line 61 54 61 63 69 63 69 54 61 54\nchimney: line 64 28 64 17 71 17 71 35"),
            ("a snowman", "bottom ball: circle 50 73 21\nmiddle ball: circle 50 41 12\nhead: circle 50 21 9\nleft eye: circle 47 19 1\nright eye: circle 53 19 1\nnose: line 50 21 58 23 50 24\nmouth: line 46 25 50 27 54 25\nleft arm: line 39 39 22 28\nright arm: line 61 39 78 28\nhat: line 40 13 60 13 56 13 56 4 44 4 44 13")]
GRAMMAR = r'''root ::= shape ( "\n" shape ){2,19}
shape ::= name ": " ( circle | oval | line )
name ::= [a-z] [a-z ]{1,24}
circle ::= "circle " n " " n " " n
oval ::= "oval " n " " n " " n " " n
line ::= "line " n " " n ( " " n " " n ){1,11}
n ::= "100" | [1-9] [0-9]? | "0"
'''
w = Worker()
base = [{"role": "system", "content": SYSTEM}]
for q, a in EXAMPLES: base += [{"role": "user", "content": f"Draw {q}."}, {"role": "assistant", "content": a}]
for thing in ["a cat", "a heart", "a fish", "a flower", "a car", "a tree", "a dog", "a smiling face", "a boat", "the letter K", "a star", "a sun behind mountains"]:
    text, t, error, took = w.ask(messages=base + [{"role": "user", "content": f"Draw {thing}."}], max_tokens=500, grammar=GRAMMAR)
    print("DRAWING " + json.dumps(dict(model=label, thing=thing, text=text, tokens=t.get("predicted_n"), error=str(error) if error else None)), flush=True)
