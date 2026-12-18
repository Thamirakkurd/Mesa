#!/usr/bin/env python3
"""Inspect the packaged AndroidManifest.xml of the APK against the Mesa 16.1 rules.

Reads `aapt2 dump xmltree` output (the manifest as it ships, after merging), so a
rule that only holds in the source manifest cannot pass here. Rules:

- no QUERY_ALL_PACKAGES;
- the launcher query (MAIN + LAUNCHER) is under <queries>;
- the command activity is not exported, has no intent filter, has its own task
  affinity and is excluded from Recents;
- MainActivity is the only exported activity;
- the assistant services are protected by BIND_VOICE_INTERACTION.

Usage: check-apk-manifest.py APK [AAPT2]
"""
import re
import subprocess
import sys

COMMAND = "com.thamir.mesa.AssistantCommandActivity"
AFFINITY = "com.thamir.mesa.assistant"
VOICE_SERVICES = {
    "com.thamir.mesa.MesaVoiceInteractionService",
    "com.thamir.mesa.MesaVoiceInteractionSessionService",
}


class Node:
    def __init__(self, tag, depth):
        self.tag, self.depth, self.attrs, self.children = tag, depth, {}, []

    def find(self, tag):
        return [child for child in self.children if child.tag == tag]

    def walk(self):
        yield self
        for child in self.children:
            yield from child.walk()


def parse(text):
    root, stack = None, []
    for line in text.splitlines():
        element = re.match(r"^(\s*)E: ([\w:.-]+)", line)
        attribute = re.match(r"^(\s*)A: (?:\S*:)?([\w-]+)(?:\(0x[0-9a-f]+\))?=(.*)$", line)
        if element:
            node = Node(element.group(2), len(element.group(1)))
            while stack and stack[-1].depth >= node.depth:
                stack.pop()
            if stack:
                stack[-1].children.append(node)
            elif root is None:
                root = node
            stack.append(node)
        elif attribute and stack:
            value = attribute.group(3)
            raw = re.search(r'\(Raw: "(.*)"\)\s*$', value)
            if raw:
                value = raw.group(1)
            else:
                value = value.strip().strip('"')
            stack[-1].attrs[attribute.group(2)] = value
    return root


def truthy(value):
    return str(value).lower() in ("true", "0xffffffff", "-1", "1", "(type 0x12)0xffffffff")


def main():
    apk = sys.argv[1]
    aapt2 = sys.argv[2] if len(sys.argv) > 2 else "aapt2"
    dump = subprocess.run(
        [aapt2, "dump", "xmltree", "--file", "AndroidManifest.xml", apk],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    root = parse(dump)
    if root is None or root.tag != "manifest":
        print("ERROR: could not read the packaged manifest", file=sys.stderr)
        print(dump[:2000], file=sys.stderr)
        return 1
    errors = []
    permissions = [n.attrs.get("name", "") for n in root.find("uses-permission")]
    if any("QUERY_ALL_PACKAGES" in p for p in permissions):
        errors.append("QUERY_ALL_PACKAGES is requested")
    application = (root.find("application") or [None])[0]
    if application is None:
        errors.append("no <application>")
        application = Node("application", 0)

    launcher_query = False
    for queries in root.find("queries"):
        for intent in queries.find("intent"):
            actions = {n.attrs.get("name") for n in intent.find("action")}
            categories = {n.attrs.get("name") for n in intent.find("category")}
            if "android.intent.action.MAIN" in actions and "android.intent.category.LAUNCHER" in categories:
                launcher_query = True
    if not launcher_query:
        errors.append("no MAIN + LAUNCHER intent under <queries>")

    activities = {n.attrs.get("name"): n for n in application.find("activity")}
    command = activities.get(COMMAND)
    if command is None:
        errors.append(f"{COMMAND} is not in the manifest")
    else:
        if truthy(command.attrs.get("exported", "false")):
            errors.append("the command activity is exported")
        if command.find("intent-filter"):
            errors.append("the command activity has an intent filter")
        if command.attrs.get("taskAffinity") != AFFINITY:
            errors.append(f"the command activity affinity is {command.attrs.get('taskAffinity')!r}")
        if not truthy(command.attrs.get("excludeFromRecents", "false")):
            errors.append("the command activity is not excluded from Recents")
    exported = sorted(
        name for name, node in activities.items() if truthy(node.attrs.get("exported", "false"))
    )
    if exported != ["com.thamir.mesa.MainActivity"]:
        errors.append(f"exported activities are {exported}")

    services = {n.attrs.get("name"): n for n in application.find("service")}
    for name in VOICE_SERVICES:
        node = services.get(name)
        if node is None:
            errors.append(f"{name} is not in the manifest")
        elif node.attrs.get("permission") != "android.permission.BIND_VOICE_INTERACTION":
            errors.append(f"{name} is not protected by BIND_VOICE_INTERACTION")

    for line in errors:
        print(f"ERROR: {line}", file=sys.stderr)
    if errors:
        return 1
    print("packaged manifest check passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
