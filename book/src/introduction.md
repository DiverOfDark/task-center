<div class="hero">
<img class="logo" src="img/icon.svg" alt="Task Center icon">
<h1>Task Center</h1>
<p class="lead">A task manager for the Linux desktop. One small native program written in Rust:
live graphs for every device, apps and containers you can stop, systemd services, and the health
of your drives.</p>
<div class="downloads">
<a class="btn primary" href="https://github.com/DiverOfDark/task-center/releases/latest/download/Task_Center-x86_64.AppImage">Linux<small>AppImage · x86_64</small></a>
<a class="btn" href="https://github.com/DiverOfDark/task-center/releases/latest/download/Task_Center-aarch64.AppImage">Linux ARM<small>AppImage · aarch64</small></a>
</div>
<p class="sub">Latest release from <a href="https://github.com/DiverOfDark/task-center/releases/latest">GitHub Releases</a>.
The AppImage updates itself. <a href="install.html">Install notes →</a></p>
</div>

![The CPU page: a graph for each of 32 logical processors, speed, temperature and caches](img/cpu.jpg)

## What it does

<div class="grid">
<div class="card"><img src="img/memory.jpg" alt="Memory page with zram and swap areas" loading="lazy"><div><h3>Memory, honestly</h3>
<p>What's in use, cached and committed, compressed memory (zram, zswap), every swap area, and the temperature of each memory module.</p></div></div>
<div class="card"><img src="img/disk.jpg" alt="Disk page with the drive health card" loading="lazy"><div><h3>Disks and their health</h3>
<p>Activity, speed, partitions, temperature, and SMART health: bad sectors, SSD wear and spare space, media errors.</p></div></div>
<div class="card"><img src="img/gpu.jpg" alt="NVIDIA GPU page" loading="lazy"><div><h3>Every graphics card</h3>
<p>NVIDIA through the driver's own library, AMD and Intel through the kernel: load, video engines, memory, clocks, power, temperatures.</p></div></div>
<div class="card"><img src="img/apps.jpg" alt="Apps tab with apps, Flatpaks and AppImages" loading="lazy"><div><h3>Apps, not just processes</h3>
<p>Desktop apps with their icons, Flatpaks, AppImages, Docker and Podman containers, and the full process tree, with CPU, memory, disk and GPU use.</p></div></div>
<div class="card"><img src="img/services.jpg" alt="Services tab" loading="lazy"><div><h3>systemd services</h3>
<p>System and user services with their state and resource use. Start, stop, restart, read the details and the recent log.</p></div></div>
</div>

## Stop anything, safely

Stopping an app sends it a polite request first; force stop asks you to confirm. Containers are
stopped through Docker or Podman, so restart policies stay right. When something belongs to
another user, Task Center asks for your password and shows the exact command it will run as
root. [More →](permissions.md)

## Light on your system

The window samples `/proc` and `/sys` directly, at the speed you choose (½ to 4 seconds), and can
pause. It doesn't wake a sleeping hard disk or a powered-down laptop graphics card to read them.
