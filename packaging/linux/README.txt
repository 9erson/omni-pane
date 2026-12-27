Omni Pane for Linux (x86_64)

Run it from this folder:

    ./omni-pane

Keep libpdfium.so beside omni-pane: PDFs do not open without it.

What it needs
-------------
- glibc @GLIBC@ or newer; `ldd --version` prints yours.
- A Vulkan driver, and X11 or XWayland.
- These packages, named as in Debian and Ubuntu:
      libasound2t64 libxkbcommon0 libxkbcommon-x11-0 libxcb1 libxcb-xkb1
      libvulkan1 mesa-vulkan-drivers (or your GPU's own Vulkan driver)
  On Debian 12 and older releases libasound2t64 is called libasound2.
- For Open and Save dialogs: xdg-desktop-portal and the backend for your
  desktop, such as xdg-desktop-portal-gtk.
- For links and Show in Folder: xdg-utils.
- For PDF stamps, watermarks and page numbers: fonts-liberation.

Add it to your applications
---------------------------
Unpack the archive where it should stay, then from this folder:

    mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/share/icons
    ln -sf "$PWD/omni-pane" ~/.local/bin/omni-pane
    cp -r icons/hicolor ~/.local/share/icons/
    cp omni-pane.desktop ~/.local/share/applications/

~/.local/bin must be on your PATH, which most desktops do at the next login.

Your settings, session and drafts are kept in $XDG_DATA_HOME/Omni Pane, or
~/.local/share/Omni Pane.

What it lacks compared with macOS is listed in
https://github.com/9erson/omni-pane/blob/main/docs/platforms.md
