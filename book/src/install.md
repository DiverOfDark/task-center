# Install

1. Download the AppImage for your processor from the
   [latest release](https://github.com/DiverOfDark/task-center/releases/latest):
   `Task_Center-x86_64.AppImage` (Intel and AMD) or `Task_Center-aarch64.AppImage` (ARM).
2. Make it executable and start it:

   ```sh
   chmod +x Task_Center-x86_64.AppImage
   ./Task_Center-x86_64.AppImage
   ```

   Or in a file manager: Properties → Permissions → *Allow executing as a program*, then
   double-click it.

On its first start Task Center adds itself to your application menu (an entry in
`~/.local/share/applications` and an icon in `~/.local/share/icons`). Keep the AppImage where
it is, or start it once more after moving it so the menu entry follows.

## Requirements

- Linux with glibc 2.35 or newer: Ubuntu 22.04, Debian 12, Fedora 36 and later, Arch, and
  their derivatives.
- OpenGL, and Wayland or X11. Task Center uses the libraries your system already has.
- Optional, for more information:
  - the NVIDIA driver (its library `libnvidia-ml`) for NVIDIA graphics cards;
  - the **UDisks2** service (installed on almost every desktop) for drive health, or
    `smartctl` from smartmontools;
  - `docker` or `podman` to name and stop containers.

AppImages need FUSE to start. If yours doesn't have it (some minimal systems and containers),
run `./Task_Center-x86_64.AppImage --appimage-extract-and-run`.

## Uninstall

Delete the AppImage, then the files it created:

```sh
rm ~/.local/share/applications/io.github.TaskCenter.desktop
rm ~/.local/share/icons/hicolor/*/apps/io.github.TaskCenter.*
rm -r ~/.config/task-center
```
