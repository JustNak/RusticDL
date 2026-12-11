"""Check the Finder layout stored in a mounted RusticDL DMG.

usage: python check_dsstore.py <mount point>

Reads <mount point>/.DS_Store with ds_store (from the dmgbuild venv) and
checks it against scripts/dmg/settings.py: window bounds, hidden chrome,
icon size, background alias and icon positions. Prints one line per check
and exits non-zero if any check fails.
"""

import os
import sys

from ds_store import DSStore
from mac_alias import Alias

APP = "RusticDL.app"
EXPECTED_WINDOW = "{{200, 120}, {660, 400}}"
EXPECTED_ICONS = {APP: (170, 180), "Applications": (490, 180)}
EXPECTED_ICON_SIZE = 128.0
EXPECTED_TEXT_SIZE = 13.0
EXPECTED_BACKGROUND = ".background.tiff"
HIDDEN_CHROME = ("ShowToolbar", "ShowSidebar", "ShowStatusBar", "ShowPathbar", "ShowTabView")


def main(mount: str) -> int:
    failures = 0

    def check(label: str, got, want) -> None:
        nonlocal failures
        ok = got == want
        failures += not ok
        print(f"DSSTORE_{'OK' if ok else 'FAIL'} {label} got={got!r} want={want!r}")

    with DSStore.open(os.path.join(mount, ".DS_Store"), "r") as store:
        bwsp = store["."]["bwsp"]
        icvp = store["."]["icvp"]
        check("window_bounds", bwsp.get("WindowBounds"), EXPECTED_WINDOW)
        for key in HIDDEN_CHROME:
            check(key, bwsp.get(key), False)
        check("icon_size", icvp.get("iconSize"), EXPECTED_ICON_SIZE)
        check("text_size", icvp.get("textSize"), EXPECTED_TEXT_SIZE)
        check("background_type", icvp.get("backgroundType"), 2)
        raw = icvp.get("backgroundImageAlias")
        target = Alias.from_bytes(raw).target.filename if raw else None
        check("background_alias_target", target, EXPECTED_BACKGROUND)
        for name, where in EXPECTED_ICONS.items():
            check(f"icon_location[{name}]", tuple(store[name]["Iloc"]), where)

    print(f"DSSTORE_RESULT failures={failures}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
