"""Lab only: print how sure Mesa was."""
p = "crates/mesa-runtime/src/assistant/speech.rs"; s = open(p).read()
a = "let (counts, sample) = gate.finish(spoken);"; assert s.count(a) == 1
s = s.replace(a, a + """
                if let (Some(s), speaker::Listen::Only(o)) = (&sample, tx.ears.get()) {
                    println!("GATE {counts} {} {:.2} {spoken} {text}", s.ms, o.likeness(&s.voice));
                } else {
                    println!("GATE {counts} none 0 {spoken} {text}");
                }"""); open(p, "w").write(s)
p = "crates/mesa-runtime/src/assistant/speech/speaker.rs"; s = open(p).read()
s = s.replace("    fn likeness(&self", "    pub fn likeness(&self", 1); open(p, "w").write(s)
