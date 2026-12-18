#!/usr/bin/env python3
"""Check every Kotlin `external fun` in MesaNative.kt against its Rust export.

The symbol check proves a name exists. This one proves the shape: every external
function is `@JvmStatic` (the Rust side takes a `JClass`), and each parameter and
return type matches what the Rust `extern "system"` function declares. A
mismatch here is a crash on the phone, not a build error.
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
KOTLIN = ROOT / "android/app/src/main/java/com/thamir/mesa/MesaNative.kt"
RUST_DIR = ROOT / "crates/mesa-runtime/src"
PREFIX = "Java_com_thamir_mesa_MesaNative_"

# Kotlin type -> the Rust type the JNI export must declare.
PARAMS = {
    "String": "JString",
    "String?": "JString",
    "Boolean": "jboolean",
    "Long": "jlong",
    "Int": "jint",
    "ByteArray": "JByteArray",
    "MesaService": "JObject",
}
RETURNS = {
    "Boolean": "jboolean",
    "Long": "jlong",
    "Int": "jint",
    "String?": "jstring",
    "String": "jstring",
}


def strip_generics(text: str) -> str:
    return re.sub(r"<[^<>]*>", "", text).strip()


def split_top(text: str) -> list:
    parts, depth, cur = [], 0, ""
    for ch in text:
        if ch in "<(":
            depth += 1
        elif ch in ">)":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append(cur)
            cur = ""
        else:
            cur += ch
    if cur.strip():
        parts.append(cur)
    return [part.strip() for part in parts if part.strip()]


def kotlin_functions() -> dict:
    text = KOTLIN.read_text()
    found = {}
    pattern = re.compile(r"((?:@JvmStatic\s*)?)external fun (\w+)\(([^)]*)\)\s*(?::\s*([\w?]+))?", re.S)
    for match in pattern.finditer(text):
        static, name, args, ret = match.groups()
        params = []
        for arg in split_top(args):
            params.append(arg.split(":", 1)[1].strip())
        found[name] = (bool(static.strip()), params, ret)
    return found


def rust_functions() -> dict:
    found = {}
    pattern = re.compile(r'pub extern "system" fn ' + PREFIX + r"(\w+)\((.*?)\)\s*(?:->\s*(\w+))?\s*\{", re.S)
    for path in RUST_DIR.glob("*.rs"):
        for match in pattern.finditer(path.read_text()):
            name, args, ret = match.groups()
            params = [strip_generics(arg.split(":", 1)[1]) for arg in split_top(args)]
            found[name] = (params[2:], ret)  # drop `env` and `class`
    return found


def main() -> int:
    kotlin, rust = kotlin_functions(), rust_functions()
    if not kotlin:
        print("ERROR: no external functions found", file=sys.stderr)
        return 1
    errors = []
    for name, (static, params, ret) in sorted(kotlin.items()):
        if not static:
            errors.append(f"{name}: missing @JvmStatic (the Rust export takes a JClass)")
        if name not in rust:
            errors.append(f"{name}: no Rust export {PREFIX}{name}")
            continue
        want_params, want_ret = rust[name]
        got = [PARAMS.get(p, f"?{p}") for p in params]
        if got != want_params:
            errors.append(f"{name}: parameters {got} do not match Rust {want_params}")
        got_ret = RETURNS.get(ret) if ret else None
        if got_ret != want_ret:
            errors.append(f"{name}: returns {got_ret} but Rust returns {want_ret}")
    for name in sorted(set(rust) - set(kotlin)):
        errors.append(f"{name}: Rust exports it but MesaNative.kt does not declare it")
    for line in errors:
        print(f"ERROR: {line}", file=sys.stderr)
    if errors:
        return 1
    print(f"JNI signature check passed for {len(kotlin)} functions")
    return 0


if __name__ == "__main__":
    sys.exit(main())
