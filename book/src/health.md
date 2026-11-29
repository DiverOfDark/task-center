# Drive health and temperatures

![A disk page with its health card](img/disk.jpg)

## Drive health

Each disk in the Performance list shows **Healthy**, **Warning** or **Failing**, and its page
has a card with the reasons and the main values from SMART, the drive's own self-monitoring.

| Drive | Warning | Failing |
|---|---|---|
| SATA / ATA | bad sectors (reallocated, pending or uncorrectable), a failed self-test | the drive predicts it will fail, or a SMART value is below its safe limit |
| NVMe | 90% or more of the rated life used, media errors, too hot, a failed self-test | spare space used up, reliability degraded, the drive switched to read-only |

The card also shows the power-on time, how often the drive was powered on, unsafe shutdowns
(NVMe) and cable errors (SATA), when the drive reports them.

### Where the data comes from

Task Center asks the **UDisks2** service, which almost every desktop runs. UDisks reads SMART
as root and shares it, so no password is needed, and it uses data it already has, so a hard
disk that sleeps isn't woken up. UDisks refreshes SMART every few minutes; Task Center asks
it once a minute.

Without UDisks the card says so and offers **Read with smartctl**: it runs
`smartctl --json -a /dev/<disk>` as administrator (see
[Stopping other users' processes](permissions.md)) and shows the same card. That needs
`smartmontools` installed. USB drives and virtual disks often have no SMART data at all.

## Temperatures

- **Processor**: from the processor's sensor (`k10temp` on AMD, `coretemp` on Intel).
- **Disks**: NVMe drives report it through the kernel. SATA drives do with the `drivetemp`
  kernel module (`sudo modprobe drivetemp`); without it Task Center takes the temperature
  from SMART, which updates more slowly.
- **Memory modules**: DDR5 modules have a sensor, read by the kernel's `spd5118` driver. DDR4
  modules only have one on some models (mostly server and ECC memory), read by `jc42`. The
  Memory page shows each module and the sidebar shows the hottest.
- **Graphics cards**: the chip temperature for every card. AMD dedicated cards also report
  their memory and the hottest spot (junction). NVIDIA reports memory temperature only on
  data-centre cards; GeForce drivers don't.
