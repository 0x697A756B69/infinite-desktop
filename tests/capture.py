#!/usr/bin/env python3
"""Regenerate tests/cases/*.json by running the reference Python scripts
against a fake hyprctl and recording what they dispatch.

The daemon logic (edge push, pan rounding) is copied from
infinite_desktop_core.py instead, since that file starts its loop on import.
"""
import importlib
import json
import re
import sys
from pathlib import Path

SCRIPTS = Path.home() / "Projets/infinitie-desktop-python/repo/scripts"
CASES = Path(__file__).parent / "cases"
sys.path.insert(0, str(SCRIPTS))

SCREEN = {"x": 0, "y": 0, "w": 2560, "h": 1440}
WORKSPACE = "DP-3:1"
DIRS = {"l": "left", "r": "right", "u": "up", "d": "down"}


def win(id, x, y, w, h, floating=True, app_id="kitty", title=""):
    return {"id": id, "x": x, "y": y, "w": w, "h": h, "floating": floating,
            "workspace": WORKSPACE, "app_id": app_id, "title": title}


def client(w):
    return {"address": w["id"], "at": [w["x"], w["y"]], "size": [w["w"], w["h"]],
            "floating": w["floating"], "workspace": {"id": 1},
            "class": w["app_id"], "title": w["title"]}


def run(script, name, dir, active, windows=(), screen=SCREEN):
    actions = []

    def hyprctl_json(args, timeout=2):
        return {
            "clients": [client(w) for w in windows],
            "activewindow": client(active) if active else {},
            "activeworkspace": {"id": 1},
            "monitors": [{"x": screen["x"], "y": screen["y"], "width": screen["w"],
                          "height": screen["h"], "focused": True}],
        }[args[0]]

    def resize_window_exact(w, h, address, timeout=2):
        actions.append({"kind": "resize_by", "dw": w - active["w"], "dh": h - active["h"]})

    def dispatch(expr, timeout=2):
        window = re.search(r'address:(\w+)', expr).group(1)
        x, y = (int(re.search(rf'\b{k} = (-?\d+)', expr).group(1)) for k in "xy")
        w = next(w for w in windows if w["id"] == window)
        actions.append({"kind": "move_by", "window": window, "dx": x - w["x"], "dy": y - w["y"]})

    def batch_async(exprs):
        for e in exprs:
            dispatch(e)

    def move_window_tiled(direction):
        actions.append({"kind": "move_tiled", "dir": DIRS[direction]})

    class subprocess:
        def run(args, timeout):  # move_window_tiled.py runs move_window.py
            sys.argv = args[1:]
            importlib.import_module("move_window").main()

    for module in map(importlib.import_module, ["resize_window", "move_window", "move_window_tiled"]):
        for fake in [hyprctl_json, resize_window_exact, dispatch, batch_async,
                     move_window_tiled, subprocess]:
            if hasattr(module, fake.__name__):
                setattr(module, fake.__name__, fake)
    sys.argv = [script, dir]
    try:
        importlib.import_module(script).main()
    except SystemExit:
        pass
    return {"name": name, "dir": dir, "screen": screen, "active": active,
            "windows": list(windows), "expected": actions}


def resize_cases():
    a = win("a", 500, 300, 800, 600)
    return [
        run("resize_window", "resize_right", "right", a),
        run("resize_window", "resize_left", "left", a),
        run("resize_window", "resize_down", "down", a),
        run("resize_window", "resize_up", "up", a),
        run("resize_window", "resize_left_clamps_at_100", "left", win("a", 500, 300, 150, 600)),
        run("resize_window", "resize_tiled_does_nothing", "right", win("a", 0, 0, 800, 600, False)),
    ]


def move_cases():
    b, c = win("b", 1000, 500, 400, 300), win("c", 100, 900, 300, 300)
    t = win("t", 0, 0, 1280, 1440, False)

    def move(name, dir, a, script="move_window"):
        return run(script, name, dir, a, [a, b, c, t])
    return [
        move("move_free_right", "right", win("a", 500, 300, 800, 600)),
        move("move_hits_right_edge", "right", win("a", 1720, 300, 800, 600)),
        move("move_exactly_90_room", "right", win("a", 1670, 300, 800, 600)),
        move("move_already_at_edge", "right", win("a", 1760, 300, 800, 600)),
        move("move_offscreen_left", "left", win("a", -200, 300, 800, 600)),
        move("move_vertical_down", "down", win("a", 500, 800, 800, 600)),
        move("move_tiled_window_does_nothing", "right", win("a", 1280, 0, 1280, 1440, False)),
    ], [
        move("tiled_window_moves_in_layout", "left", win("a", 1280, 0, 1280, 1440, False),
             "move_window_tiled"),
        move("floating_window_delegates_to_move", "up", win("a", 500, 50, 800, 600),
             "move_window_tiled"),
    ]


CASES.mkdir(exist_ok=True)
move, move_tiled = move_cases()
for name, cases in [("resize", resize_cases()), ("move", move), ("move_tiled", move_tiled)]:
    (CASES / f"{name}.json").write_text(json.dumps(cases, indent=1) + "\n")
