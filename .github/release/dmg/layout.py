# dmgbuild settings for the macOS installer window, used by sign-macos-bundle.sh.
# background.png and background@2x.png (from render.sh) become one HiDPI
# .background.tiff. Finder measures window_rect from the bottom of the screen,
# and its height includes the title bar.
import os.path

app = defines["app"]
files = [app]
symlinks = {"Applications": "/Applications"}
background = defines["background"]
filesystem = "APFS"
format = "ULFO"
window_rect = ((200, 368), (660, 432))
default_view = "icon-view"
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
icon_size = 128
text_size = 13
icon_locations = {os.path.basename(app): (170, 178), "Applications": (490, 178)}
