"""Breaks one strip behaviour at a time and checks that a test fails.
Usage: breaks.py SHARD SHARDS"""
import re, subprocess, sys

P = "app/src/strip/window.rs"
orig = open(P, encoding="utf8", newline="").read().replace("\r\n", "\n")
PLACE = "            self.place = p;\n            self.refresh();"
FOUND = "            self.buttons = Some(buttons);\n            self.refresh();"
OBSERVE_END = "                });\n            }\n        }\n        self.refresh();\n    }"
M = [
    ("tick does not refresh", OBSERVE_END, OBSERVE_END.replace("        self.refresh();\n", "")),
    ("other widgets are not taken over", "            self.neighbours = neighbours;", ""),
    ("other widgets do not count for the room", "self.neighbours.iter().map(|n| n.rect).collect();", "Vec::new();"),
    ("hooks do not follow the widgets", "explorer != 0 && pids != self.hooked_pids", "self.hooked_pids.is_empty()"),
    ("new position is not stored", PLACE, "            let _ = p;\n            self.refresh();"),
    ("new position does not refresh", PLACE, "            self.place = p;"),
    ("first of several positions wins", "=> place = Some(p),", "=> place = place.or(Some(p)),"),
    ("a model drops the position", "if let Some(p) = place.filter(|&p| p != self.place) {", "if let Some(p) = place.filter(|&p| p != self.place && latest.is_none()) {"),
    ("a position drops the model", "        if let Some(m) = latest {", "        if let Some(m) = latest.filter(|_| place.is_none()) {"),
    ("found buttons are not stored", FOUND, "            self.refresh();"),
    ("found buttons do not refresh", FOUND, "            self.buttons = Some(buttons);"),
    ("found Start button is not taken over", "                info.set_buttons(&buttons);", "                let _ = info;"),
    ("a failed search forgets the buttons", "        // A failed search keeps the last good edge.", "        self.buttons = None;"),
    ("buttons of another taskbar count", "if Some(result.query.taskbar) != current {", "if current.is_none() {"),
    ("strip is not told the taskbar turned", "        self.info = info;\n        log", "        self.info = self.info.or(info);\n        log"),
    ("no new search after a turn", "search == Search::Always || row_changed", "search == Search::Always"),
    ("a search on every tick", "search == Search::Always || row_changed", "search == Search::Always || row_changed || true"),
    ("search asks for the old direction", "vertical: i.vertical,\n                    taskbar_rect", "vertical: false,\n                    taskbar_rect"),
    ("buttons from before the turn count", "            if b.vertical == info.vertical {", "            {"),
    ("hover survives another edge", "            if placement::changed_edge(a, b) {", "            if placement::changed_edge(a, b) && false {"),
]
shard, shards = int(sys.argv[1]), int(sys.argv[2])
bad = 0
for name, a, b in M:
    assert orig.count(a) == 1, (name, orig.count(a))
for name, a, b in M[shard::shards]:
    open(P, "w", encoding="utf8", newline="").write(orig.replace(a, b))
    r = subprocess.run("cargo test -p perchbar strip::window", shell=True, capture_output=True, text=True, encoding="utf8", errors="replace")
    out = r.stdout + r.stderr
    failed = sorted(set(re.findall(r"^test strip::window::tests::(\S+) \.\.\. FAILED", out, re.M)))
    ok = bool(failed)
    bad += not ok
    print("CAUGHT" if ok else "MISSED", "|", name, "|", ", ".join(failed), flush=True)
    if not ok:
        print(out[-2500:], flush=True)
open(P, "w", encoding="utf8", newline="").write(orig)
sys.exit(bool(bad))
