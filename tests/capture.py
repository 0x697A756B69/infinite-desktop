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
import tempfile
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
            "floating": w["floating"], "workspace": {"id": int(w["workspace"][5:])},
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

    def move_focus(direction):
        actions.append({"kind": "focus_dir", "dir": DIRS[direction]})

    def focus_window(address):
        actions.append({"kind": "focus", "window": address})

    class subprocess:
        def run(args, timeout):  # move_window_tiled.py runs move_window.py
            sys.argv = args[1:]
            importlib.import_module("move_window").main()

    modules = ["resize_window", "move_window", "move_window_tiled", "navigate_windows",
               "floating_tile_toggle"]
    for module in map(importlib.import_module, modules):
        for fake in [hyprctl_json, resize_window_exact, dispatch, batch_async,
                     move_window_tiled, move_focus, focus_window, subprocess]:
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


def navigate_cases():
    # screen center is (1280, 720)
    a = win("a", 880, 420, 800, 600)  # centered
    t = win("t", 0, 0, 1280, 1440, False)

    def nav(name, dir, windows, active=a):
        return run("navigate_windows", name, dir, active, windows)
    return [
        nav("no_floating_focuses_direction", "left", [t]),
        nav("single_floating_does_nothing", "left", [a, t]),
        nav("nothing_near_center_pans_to_closest", "up",
            [win("b", 0, 0, 400, 300), win("c", 1900, 1000, 400, 300), t]),
        nav("closest_penalizes_protected", "up",
            [win("f", 1200, 900, 400, 300, app_id="Firefox"), win("b", 0, 0, 400, 300)]),
        nav("aligned_right_wins_over_closer_unaligned", "right",
            [a, win("b", 1500, 0, 300, 200), win("c", 2200, 600, 400, 300)]),
        nav("same_direction_fallback", "right",
            [a, win("b", 1500, 0, 300, 200), win("c", 2200, 1200, 400, 200)]),
        nav("wrap_to_opposite_side", "right",
            [a, win("b", 0, 500, 300, 200), win("c", 300, 1200, 400, 200)]),
        nav("protected_target_not_focused", "left",
            [a, win("f", 0, 500, 400, 300, app_id="brave-browser")]),
        nav("navigate_tie_keeps_first", "down",
            [a, win("b", 1000, 1100, 200, 200), win("c", 1400, 1100, 200, 200)]),
    ]


def toggle_cases():
    import floating_tile_toggle as t
    state = Path(tempfile.mkdtemp()) / "state.json"
    t.STATE_FILE, t.LOCK_FILE = str(state), str(state.with_suffix(".lock"))
    actions = []
    t.toggle_floating_lua = lambda id: {"kind": "toggle_floating", "window": id}
    t.move_window_exact_lua = lambda x, y, id: {"kind": "move_to", "window": id, "x": x, "y": y}
    t.resize_window_exact_lua = lambda w, h, id: None  # sizes are not restored (ECARTS 16)
    t.batch = lambda exprs, timeout: actions.extend(e for e in exprs if e)

    def saved(*windows):
        return {w["id"]: {"x": w["x"], "y": w["y"], "w": w["w"], "h": w["h"],
                          "class": w["app_id"], "title": w["title"]} for w in windows}

    def toggle(name, windows, before={}):
        state.write_text(json.dumps({k[5:]: v for k, v in before.items()}))
        actions.clear()
        case = run("floating_tile_toggle", name, None, None, windows)
        after = json.loads(state.read_text())
        return {**case, "expected": list(actions), "saved_before": before,
                "saved_after": {f"DP-3:{k}": v for k, v in after.items()}}

    a, b, c = win("a", 100, 100, 800, 600), win("b", 1500, 700, 600, 400), win("c", 0, 0, 300, 300)
    other = {**win("o", 200, 200, 400, 300), "workspace": "DP-3:2"}
    t1, t2 = win("t1", 0, 0, 1280, 1440, False), win("t2", 1280, 0, 1280, 1440, False)
    elsewhere = {"DP-3:2": saved(other)}

    def tiled(w):
        return {**w, "x": 0, "y": 0, "floating": False}
    return [
        toggle("tile_saves_floating", [a, t1, b, other], elsewhere),
        toggle("float_all_when_no_floating", [t1, t2, {**t1, "id": "o", "workspace": "DP-3:2"}]),
        toggle("nothing_to_do", [other]),
        toggle("restore_moves_to_saved", [tiled(a), t1, tiled(b), other],
               {"DP-3:1": saved(a, b), **elsewhere}),
        toggle("restore_fallback_when_already_floating", [a, {**b, "x": 7}],
               {"DP-3:1": saved(a, b)}),
        toggle("restore_ignores_closed_windows", [tiled(b)], {"DP-3:1": saved(a, b, c)}),
        toggle("restore_mixed_moves_only_tiled", [tiled(a), {**b, "x": 7}],
               {"DP-3:1": saved(a, b)}),
    ]


def edge_push(w, m, mouse_dx, mouse_dy):
    """Copied from monitor_window_drag in infinite_desktop_core.py."""
    MARGIN = 10
    touch_left = w["x"] <= m["x"] + MARGIN
    touch_right = w["x"] + w["w"] >= m["x"] + m["w"] - MARGIN
    touch_top = w["y"] <= m["y"] + MARGIN
    touch_bottom = w["y"] + w["h"] >= m["y"] + m["h"] - MARGIN
    pan_dx = 0
    pan_dy = 0
    if touch_right and mouse_dx > 0:
        pan_dx = -mouse_dx
    elif touch_left and mouse_dx < 0:
        pan_dx = -mouse_dx
    if touch_bottom and mouse_dy > 0:
        pan_dy = -mouse_dy
    elif touch_top and mouse_dy < 0:
        pan_dy = -mouse_dy
    return [int(pan_dx), int(pan_dy)]


def daemon_cases():
    def push(name, w, mouse):
        return {"name": name, "window": w, "screen": SCREEN, "mouse": mouse,
                "expected": edge_push(w, SCREEN, *mouse)}

    def pan(name, acc):  # main loop of infinite_desktop_core.py
        return {"name": name, "acc": acc, "expected": [int(round(a)) for a in acc]}
    return {
        "edge_push": [
            push("not_touching", win("a", 500, 300, 800, 600), [30, -20]),
            push("touching_right_moving_right", win("a", 1760, 300, 800, 600), [12, 5]),
            push("touching_right_moving_left", win("a", 1760, 300, 800, 600), [-12, 5]),
            push("corner_both_axes", win("a", 0, 0, 800, 600), [-7, -9]),
            push("within_margin_counts", win("a", 1750, 850, 800, 580), [4, 6]),
        ],
        "pan_step": [
            pan("pan_step_rounds_half_to_even", [0.5, 1.5]),
            pan("pan_step_rounds_half_to_even_negative", [-2.5, 2.6]),
        ],
    }


CASES.mkdir(exist_ok=True)
move, move_tiled = move_cases()
for name, cases in [("resize", resize_cases()), ("move", move), ("move_tiled", move_tiled),
                    ("navigate", navigate_cases()),
                    ("toggle", toggle_cases()), ("daemon", daemon_cases())]:
    (CASES / f"{name}.json").write_text(json.dumps(cases, indent=1) + "\n")
