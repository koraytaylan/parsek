Parsek - Linux build

Run in place:    ./bin/parsek            (GUI)      ./bin/parsek-cli --help   (CLI)
Install (user):  ./install.sh            installs into ~/.local (set PREFIX to change)
Uninstall:       ./install.sh --uninstall

Requirements
  * A glibc based x86_64 or aarch64 distribution (see the file name of this
    archive for the architecture). The minimum glibc version is documented in
    packaging/README.md of the source repository.
  * To open the GUI: a Wayland or X11 session with a working Vulkan driver, and
    the runtime libraries GPUI loads (fontconfig, xkbcommon, libvulkan, ...).
    On Debian/Ubuntu: sudo apt install libfontconfig1 libxkbcommon-x11-0 libvulkan1 mesa-vulkan-drivers

Licences: LICENSE-MIT, LICENSE-APACHE and THIRD-PARTY-LICENSES in this directory.
Project: https://github.com/koraytaylan/parsek
