# Updates

Task Center looks for a new release on GitHub when it starts and every 12 hours while it
runs. When there is one, a bar at the top offers **Update**: the new AppImage is downloaded
next to the running one, checked against the checksum GitHub publishes, and put in its place.
The running copy keeps working; **Restart now** starts the new one.

- **Check for updates** in the menu checks right away and tells you the result.
- **Check for updates automatically** in the menu turns the automatic check off.
- From a terminal: `./Task_Center-x86_64.AppImage --update` (and `--version`).

The AppImage must be in a folder you can write to. If it's somewhere like `/opt`, download the
new version yourself from the
[releases page](https://github.com/DiverOfDark/task-center/releases/latest).

The AppImage also carries the standard AppImage update information, so
[AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate) and
[Gear Lever](https://flathub.org/apps/it.mijorus.gearlever) can update it too, downloading only
what changed.

A copy built from source can't replace itself; it points you to the download page instead.
