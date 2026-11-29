# Stopping other users' processes

Most of what runs on your desktop is yours, and Task Center stops it directly. Some things
aren't: system daemons, other users' programs, and containers whose processes run as root or
under the sub-user IDs of rootless Podman. For those Task Center takes these steps, in order:

1. **Containers go through their engine.** A container row is stopped with `docker stop`,
   force stopped with `docker kill`, suspended with `docker pause` (and the same with `podman`).
   The engine knows the container and its restart policy, and rootless containers work without
   any password.
2. **Your own processes get the signal directly.**
3. **Everything else runs as administrator.**
   - If you're an administrator (a member of `wheel`, `sudo` or `admin`), Task Center asks for
     your password and shows the exact command it will run, for example
     `kill -15 -- 1234` or `docker stop 76767663…`. It checks the password first, so a mistyped
     password is reported as such. After one correct password, `sudo` remembers it for a few
     minutes, as it does in a terminal.
   - Without sudo rights it uses `pkexec`, which shows your desktop's own password dialog.

Task Center itself never runs as root: only `kill`, `docker`, `podman` or `smartctl` do. An
AppImage couldn't even be started by root, since its files are mounted for your user only.

Before a signal is sent, Task Center checks that each process is still the one you selected
(by its start time), so a process ID the system has handed to a new program in the meantime
is left alone.
