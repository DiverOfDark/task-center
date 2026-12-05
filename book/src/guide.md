# Guide

Task Center has three tabs: **Performance**, **Apps** and **Services**. It remembers the tab,
the selected device, sorting and the window size between runs.

The menu (⋮, top right) sets how often everything updates (½, 1, 2 or 4 seconds), pauses
updates, checks for a new version and shows the keyboard shortcuts.

## Performance

![The memory page](img/memory.jpg)

The list on the left has a small live graph for every device: processor, memory, each disk,
each network card, each graphics card, the fans and a laptop battery. Disks and network cards
that are plugged in or removed appear and disappear on their own. Hide the list with the
button at the top left.

- **CPU**: one graph for all processors (*Overall*) or one per logical processor, with speed,
  temperature, uptime, caches, governor and frequency driver.
- **Memory**: use over time and its composition, committed and cached memory, zram and zswap
  (how much they hold and save), every swap area in the order it's used, and the memory modules:
  size, type, maker and part number, standard and XMP/EXPO speed, and temperature, read from
  each module's own chip. **Show slots and current speed** adds the board's slot names, the
  empty slots and the speed the memory actually runs at (in MT/s). That comes from the firmware
  (`dmidecode`), needs your password once, and is remembered until the modules change.
- **Disks**: active time, read and write speed, partitions with free space, temperature and
  [drive health](health.md).
- **Network**: receive and send rates, totals, link speed and addresses.
- **Fans**: speed in RPM and the power the board gives each fan (its PWM duty cycle, 0–100%),
  both over the last minute, and whether the board controls it automatically or it's set by
  hand.
- **Graphics cards**: overall load, video encoder and decoder, memory use, clocks, power draw,
  fan, and temperatures (including graphics memory where the driver reports it).

## Apps

![The Apps tab](img/apps.jpg)

Running programs are grouped the way you think of them:

- **Apps**: desktop apps, named and with the icon from their application menu entry;
- **Flatpak apps** and **AppImages**; an AppImage without a menu entry is named after the one
  it carries inside;
- **Containers**: Docker and Podman containers (Toolbx and Distrobox too), with their names;
- **User services** and **System services**: what systemd runs, one row per service with its
  processes below. A service started with `systemd-run` shows the command it runs;
- **Processes**: everything else, as a tree.

After each name a few dim words tell what it is: an app's kind from its menu entry ("File
Manager"), a container's engine, image and how long it has been up, a service's description.
Point at them for more, such as the `systemctl status` command for a service. The search box
looks in them too.

A program that moves itself out of the app that started it (Chromium and Electron programs put
themselves into a systemd scope of their own) stays with that app.

Every row shows CPU, memory, disk and graphics card use; with two or more graphics cards each
gets its own columns. Click a column to sort. Rows stay still while the pointer is over the
list, so they don't jump away from your click.

Select a row and use the buttons, or right-click it:

| Action | What it does |
|---|---|
| **Stop** | Asks the app to quit (SIGTERM); a container gets `docker stop` / `podman stop`, a service is stopped by systemd. |
| **Force stop** | Ends it at once (SIGKILL), after you confirm; a container gets `kill`. |
| **Suspend / Continue** | Freezes it and lets it go on (SIGSTOP / SIGCONT); containers are paused. |
| **Send signal** | SIGINT, SIGHUP, SIGUSR1 or SIGUSR2. |
| **Details** | Process ID, parent, user, state, threads, running time, program, command line and control group. |

While an action runs, its row shows a spinner and a bar at the bottom says what's happening.
For things that belong to another user, see
[Stopping other users' processes](permissions.md).

## Services

![The Services tab](img/services.jpg)

System and user systemd services, filtered by *All*, *Running*, *Failed* or *Stopped*, with
their process ID, CPU and memory. **Start**, **Stop** and **Restart** work directly; for
system services your desktop asks for your password when it's needed. **Details** shows the
unit file, its state, when it started and its last 60 log lines. Reading system logs needs
membership in the `wheel` or `systemd-journal` group.

## Keyboard shortcuts

| Keys | Action |
|---|---|
| Ctrl+F | Search apps or services (by name or process ID) |
| Ctrl+1 / 2 / 3 | Switch tab |
| Delete | Stop the selected app or process |
| Shift+Delete | Force stop it |
| Ctrl+I | Details |
| Ctrl+Q | Quit |
