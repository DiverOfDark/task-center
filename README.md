# Task Center

A task manager for the Linux desktop, written in Rust (egui).

Website and documentation: https://diverofdark.github.io/task-center/ (source in `book/`, an
[mdBook](https://rust-lang.github.io/mdBook/)).

![Task Center: the CPU page with a graph for each logical processor](book/src/img/cpu.jpg)

- **Performance**: live graphs for the processor (overall or each logical
  processor), memory and swap, every disk, every network card, every graphics
  card (NVIDIA through the driver's own library, AMD/Intel through the kernel), fans and
  a laptop battery. Each disk shows its health from SMART (through UDisks,
  no password needed): bad sectors, wear and spare space of SSDs, media
  errors, power-on time. Without UDisks the disk page offers to read it
  with `smartctl` (smartmontools) as administrator. Temperatures include
  memory modules that have a sensor (DDR5, and DDR4 with a thermal sensor,
  through the kernel's `spd5118`/`jc42` drivers) and graphics memory where
  the driver reports it (AMD dedicated cards, NVIDIA data-centre cards).
- **Apps**: running apps (grouped by their desktop entries, with their icons
  and a few words about each), Flatpaks, AppImages, Docker and Podman
  containers, system and user systemd services, and all other processes as a
  tree, with CPU, memory, disk and GPU use. Stop, force stop,
  suspend/continue, send a signal or show details (right-click or the
  buttons). Ctrl+F searches.
- **Services**: system and user systemd services with their state, process,
  CPU and memory. Start, stop and restart them (the desktop asks for your
  password when needed) and see their details and recent log.

<p>
<img src="book/src/img/apps.jpg" width="49%" alt="Apps tab: desktop apps, Flatpaks, AppImages and containers">
<img src="book/src/img/disk.jpg" width="49%" alt="A disk with its SMART health">
</p>

## Install

Download `Task_Center-x86_64.AppImage` (or `-aarch64`) from the
[latest release](https://github.com/DiverOfDark/task-center/releases/latest),
make it executable and run it:

```sh
chmod +x Task_Center-x86_64.AppImage
./Task_Center-x86_64.AppImage
```

On first start it adds itself to your application menu. It needs glibc 2.35
or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later) and uses the
system's OpenGL, Wayland and X11 libraries.

## Updates

Task Center checks GitHub for a new release when it starts (turn this off in
the main menu) and offers to update. The AppImage replaces itself and the
new version runs after a restart. From a terminal:
`./Task_Center-x86_64.AppImage --update`. The AppImage also carries
update information for AppImageUpdate and Gear Lever.

## Stopping other users' processes and containers

- A **container** (Docker or Podman, including Toolbx and Distrobox) is
  stopped, killed, paused or resumed through its engine (`docker stop`,
  `podman pause`, …), so rootless containers whose processes run under
  sub-UIDs work, and restart policies stay right.
- A process that **belongs to another user** (or a root container) is
  handled with `sudo`: if you are an administrator (in the `wheel`, `sudo`
  or `admin` group) Task Center asks for your password and shows the exact
  command it will run. Without sudo rights it uses `pkexec`, which shows the
  desktop's own password dialog.

Other users' processes are always listed, but their disk use, program and
graphics use are readable only by root. **Read as administrator** on the Apps
page runs a small script as root (same password flow) that reads just those
from `/proc` while it's on.

Task Center itself never runs as root; only `kill`, `docker`, `podman` or that
script do.

## Build

```sh
cargo build --release
./target/release/task-center              # run
./target/release/task-center --self-test  # check the readers and actions without a window
packaging/build-appimage.sh               # dist/Task_Center-<arch>.AppImage
```

Releases are built by GitHub Actions: push a tag `vX.Y.Z` matching the
version in `Cargo.toml`.

## License

GPL-3.0-or-later
