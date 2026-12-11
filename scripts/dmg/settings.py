# dmgbuild settings for RusticDL-macos-arm64.dmg (direction C).
# dmgbuild -s scripts/dmg/settings.py -D app=<RusticDL.app> -D background=<background.png> RusticDL out.dmg
# `defines` is provided by dmgbuild when it runs this file.
import os

app = defines["app"]  # noqa: F821
name = os.path.basename(app)

files = [app]
symlinks = {"Applications": "/Applications"}
# No hide_extensions: dmgbuild would SetFile -a E the app, which writes a
# FinderInfo xattr that makes `codesign --verify --strict` fail. Finder hides
# the .app suffix on bundles anyway.
icon = os.path.join(app, "Contents", "Resources", "AppIcon.icns")
background = defines["background"]  # noqa: F821  (background@2x.png beside it)

format = "UDZO"
filesystem = "HFS+"

window_rect = ((200, 120), (660, 400))
default_view = "icon-view"
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
arrange_by = None
icon_size = 128
text_size = 13
icon_locations = {name: (170, 180), "Applications": (490, 180)}
