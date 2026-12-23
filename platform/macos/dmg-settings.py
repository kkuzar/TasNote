# dmgbuild settings. Use: dmgbuild -s dmg-settings.py -D app=<path to .app> TasNote <out.dmg>
import os

app = defines["app"]  # noqa: F821 (dmgbuild supplies `defines`)

format = "UDZO"
files = [app]
symlinks = {"Applications": "/Applications"}
window_rect = ((200, 120), (600, 380))
icon_size = 128
text_size = 13
icon_locations = {os.path.basename(app): (150, 180), "Applications": (450, 180)}
