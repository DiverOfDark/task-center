//! Memory modules: what each one is, from its own SPD chip (readable by everyone
//! through the kernel's spd5118 and ee1004 drivers), and, once the user allows
//! it, the board's slot list and the speed the memory runs at, from the
//! firmware's SMBIOS table (`dmidecode`, root only). The slot list is saved so
//! the password is needed only once.

use std::fs;

/// One installed module, from its SPD.
#[derive(Clone, Debug, Default)]
pub struct Module {
    /// the I2C device, e.g. "13-0051": matches the module's temperature sensor
    pub dev: String,
    /// position on the memory bus, from 1 (SPD address 0x50 → 1); usually the slot order
    pub position: u32,
    /// "DDR5", "DDR4", "LPDDR5"…
    pub kind: String,
    /// "DIMM", "SO-DIMM", "RDIMM"…
    pub form: String,
    pub size: u64,
    pub maker: String,
    pub part: String,
    /// the standard (JEDEC) speed, in MT/s
    pub jedec_mts: Option<u32>,
    /// the fastest overclocking profile: ("XMP" or "EXPO", MT/s)
    pub profile: Option<(String, u32)>,
}

/// One memory slot as the firmware describes it (empty or not).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Slot {
    /// the board's name for it: "DIMM_A2", "DIMM 1", "ChannelA-DIMM0"
    pub locator: String,
    pub bank: String,
    /// bytes; None for an empty slot
    pub size: Option<u64>,
    pub kind: String,
    pub form: String,
    /// the module's rated speed and the speed it runs at, in MT/s
    pub speed: Option<u32>,
    pub configured: Option<u32>,
    pub maker: String,
    pub part: String,
}

/// The slot list read with dmidecode, saved with the part numbers of the modules
/// it describes: when the modules change, it's no longer trusted.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct SlotCache {
    pub parts: Vec<String>,
    pub slots: Vec<Slot>,
}

/// Every module with a readable SPD, by bus position.
pub fn read_modules() -> Vec<Module> {
    let mut out = vec![];
    let Ok(dir) = fs::read_dir("/sys/bus/i2c/devices") else { return out };
    for e in dir.filter_map(|e| e.ok()) {
        let dev = e.file_name().to_string_lossy().to_string();
        let driver = fs::read_link(e.path().join("driver"))
            .ok()
            .and_then(|l| l.file_name().map(|f| f.to_string_lossy().to_string()))
            .unwrap_or_default();
        if driver != "spd5118" && driver != "ee1004" {
            continue;
        }
        let Ok(bytes) = fs::read(e.path().join("eeprom")) else { continue };
        let addr = dev.split_once('-').and_then(|(_, a)| u32::from_str_radix(a, 16).ok()).unwrap_or(0x50);
        if let Some(mut m) = decode(&bytes) {
            m.position = addr.saturating_sub(0x50) + 1;
            m.dev = dev;
            out.push(m);
        }
    }
    out.sort_by_key(|m| (m.position, m.dev.clone()));
    out
}

/// MT/s from a clock period in picoseconds, snapped to the usual grades
/// (multiples of 100/3: 2666, 2933, 3200, 5600, 6000…).
fn mts(tck_ps: f64) -> Option<u32> {
    if !(150.0..=2500.0).contains(&tck_ps) {
        return None;
    }
    let raw = 2.0e6 / tck_ps;
    let snapped = (raw / (100.0 / 3.0)).round() * (100.0 / 3.0);
    Some(snapped.floor() as u32)
}

fn ascii(b: &[u8]) -> String {
    b.iter().map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { ' ' }).collect::<String>().trim().to_string()
}

/// Module makers by JEDEC JEP106 code: (continuation codes, code), parity bits removed.
fn maker(cont: u8, code: u8) -> String {
    let name = match (cont & 0x7f, code & 0x7f) {
        (0, 0x4e) => "Samsung",
        (0, 0x2d) => "SK hynix",
        (0, 0x2c) => "Micron (Crucial)",
        (1, 0x18) => "Kingston",
        (2, 0x1e) => "Corsair",
        (4, 0x4d) => "G.Skill",
        (4, 0x6f) => "TeamGroup",
        (4, 0x4b) => "ADATA",
        (5, 0x1b) => "Crucial",
        _ => return format!("JEDEC {:02X}{:02X}", cont, code),
    };
    name.to_string()
}

/// Decodes a DDR5 (JESD400-5) or DDR4 (JESD21-C) SPD.
pub fn decode(b: &[u8]) -> Option<Module> {
    match *b.get(2)? {
        0x12 | 0x13 | 0x15 => decode_ddr5(b),
        0x0c | 0x0e | 0x10 => decode_ddr4(b),
        _ => None,
    }
}

fn decode_ddr5(b: &[u8]) -> Option<Module> {
    if b.len() < 640 {
        return None;
    }
    let kind = match b[2] {
        0x12 => "DDR5",
        0x13 => "LPDDR5",
        _ => "LPDDR5X",
    };
    let form = match b[3] & 0x0f {
        1 => "RDIMM",
        2 => "DIMM",
        3 => "SO-DIMM",
        4 => "LRDIMM",
        6 => "MRDIMM",
        7 => "CAMM2",
        _ => "module",
    };
    // capacity = sub-channels × (bus width / chip width) × dies × die density × ranks
    let density_gbit = match b[4] & 0x1f {
        1 => 4,
        2 => 8,
        3 => 12,
        4 => 16,
        5 => 24,
        6 => 32,
        7 => 48,
        8 => 64,
        _ => 0,
    } as u64;
    let dies = match (b[4] >> 5) & 0x7 {
        0 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        5 => 16,
        _ => 1,
    } as u64;
    let chip_width = 4u64 << ((b[6] >> 5) & 0x3);
    let ranks = (((b[234] >> 3) & 0x7) + 1) as u64;
    let bus_width = 8u64 << (b[235] & 0x7);
    let subchannels = (((b[235] >> 5) & 0x3) + 1) as u64;
    let size = subchannels * (bus_width / chip_width) * dies * density_gbit * ranks * (1 << 30) / 8;
    let tck = (b[20] as u32 | (b[21] as u32) << 8) as f64;
    // overclocking profiles in the end-user part: XMP 3.0 (Intel) and EXPO (AMD)
    let mut profiles = vec![];
    if b.len() >= 0x400 {
        if b[0x280] == 0x0c && b[0x281] == 0x4a {
            for p in 0..3 {
                let at = 0x2c5 + p * 0x40;
                if let Some(s) = mts((b[at] as u32 | (b[at + 1] as u32) << 8) as f64) {
                    profiles.push(("XMP".to_string(), s));
                }
            }
        }
        if &b[0x340..0x344] == b"EXPO" {
            for p in 0..2 {
                let at = 0x34e + p * 0x28;
                if let Some(s) = mts((b[at] as u32 | (b[at + 1] as u32) << 8) as f64) {
                    profiles.push(("EXPO".to_string(), s));
                }
            }
        }
    }
    let best = profiles.iter().map(|p| p.1).max();
    let profile = best.map(|s| {
        let names: Vec<String> = profiles.iter().filter(|p| p.1 == s).map(|p| p.0.clone()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        (names.join("/"), s)
    });
    Some(Module {
        kind: kind.into(),
        form: form.into(),
        size,
        maker: maker(b[512], b[513]),
        part: ascii(&b[521..551]),
        jedec_mts: mts(tck),
        profile,
        ..Default::default()
    })
}

fn decode_ddr4(b: &[u8]) -> Option<Module> {
    if b.len() < 384 {
        return None;
    }
    let form = match b[3] & 0x0f {
        1 => "RDIMM",
        2 => "DIMM",
        3 => "SO-DIMM",
        4 => "LRDIMM",
        _ => "module",
    };
    let density_mbit = 256u64 << (b[4] & 0x0f);
    let chip_width = 4u64 << (b[12] & 0x7);
    let ranks = (((b[12] >> 3) & 0x7) + 1) as u64;
    let bus_width = 8u64 << (b[13] & 0x7);
    // 3DS stacks: each logical rank holds several dies
    let dies = if b[6] & 0x3 == 0x2 { (((b[6] >> 4) & 0x7) + 1) as u64 } else { 1 };
    let size = density_mbit * (1 << 20) / 8 * (bus_width / chip_width) * ranks * dies;
    // tCKmin: medium timebase (125 ps) plus a signed fine correction (1 ps)
    let tck = b[18] as f64 * 125.0 + (b[125] as i8) as f64;
    // XMP 2.0: header 0x0C 0x4A at 384, profile 1 tCK at 396 (MTB) and fine 431
    let mut profile = None;
    if b.len() >= 512 && b[384] == 0x0c && b[385] == 0x4a {
        let t = b[396] as f64 * 125.0 + (b[431] as i8) as f64;
        profile = mts(t).map(|s| ("XMP".to_string(), s));
    }
    Some(Module {
        kind: "DDR4".into(),
        form: form.into(),
        size,
        maker: maker(b[320], b[321]),
        part: ascii(&b[329..349]),
        jedec_mts: mts(tck),
        profile,
        ..Default::default()
    })
}

/// `dmidecode -t 17` (Memory Device) output → slots in the firmware's order.
pub fn parse_dmidecode(text: &str) -> Vec<Slot> {
    let mut out = vec![];
    let mut cur: Option<Slot> = None;
    let num = |v: &str| v.split_whitespace().next().and_then(|n| n.parse::<u32>().ok());
    for line in text.lines() {
        if line.trim() == "Memory Device" {
            if let Some(s) = cur.take() {
                out.push(s);
            }
            cur = Some(Slot::default());
            continue;
        }
        let Some(s) = cur.as_mut() else { continue };
        let Some((k, v)) = line.trim().split_once(':') else { continue };
        let v = v.trim();
        let known = |v: &str| !matches!(v, "" | "Unknown" | "Not Specified" | "None" | "Other");
        match k {
            "Size" => {
                let mut it = v.split_whitespace();
                let n = it.next().and_then(|n| n.parse::<u64>().ok());
                // dmidecode says "32 GB" up to 3.4 and "32 GiB" since; both mean GiB
                let unit = match it.next() {
                    Some("TB" | "TiB") => 1u64 << 40,
                    Some("GB" | "GiB") => 1 << 30,
                    Some("MB" | "MiB") => 1 << 20,
                    Some("kB" | "KB" | "KiB") => 1 << 10,
                    _ => 0,
                };
                s.size = n.map(|n| n * unit).filter(|b| *b > 0);
            }
            "Locator" => s.locator = v.into(),
            "Bank Locator" if known(v) => s.bank = v.into(),
            "Type" if known(v) => s.kind = v.into(),
            "Form Factor" if known(v) => s.form = v.into(),
            "Speed" => s.speed = num(v),
            "Configured Memory Speed" | "Configured Clock Speed" => s.configured = num(v),
            "Manufacturer" if known(v) => s.maker = v.into(),
            "Part Number" if known(v) => s.part = v.trim().into(),
            _ => {}
        }
    }
    if let Some(s) = cur {
        out.push(s);
    }
    out
}

fn cache_path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    std::env::var("XDG_CONFIG_HOME").unwrap_or(format!("{home}/.config")) + "/task-center/memory-slots.json"
}

/// Part numbers of the installed modules, the key the saved slot list is checked against.
pub fn fingerprint(modules: &[Module]) -> Vec<String> {
    let mut v: Vec<String> = modules.iter().map(|m| m.part.clone()).collect();
    v.sort();
    v
}

/// The saved slot list, if it still describes the installed modules.
pub fn load_slots(modules: &[Module]) -> Option<Vec<Slot>> {
    let c: SlotCache = serde_json::from_str(&fs::read_to_string(cache_path()).ok()?).ok()?;
    // with no readable SPD there's nothing to check against: trust it
    (modules.is_empty() || c.parts == fingerprint(modules)).then_some(c.slots)
}

pub fn save_slots(modules: &[Module], slots: &[Slot]) {
    let c = SlotCache { parts: fingerprint(modules), slots: slots.to_vec() };
    let path = cache_path();
    if let Some(dir) = std::path::Path::new(&path).parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, serde_json::to_string_pretty(&c).unwrap_or_default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds() {
        assert_eq!(mts(357.0), Some(5600));
        assert_eq!(mts(333.0), Some(6000));
        assert_eq!(mts(750.0), Some(2666));
        assert_eq!(mts(682.0), Some(2933));
        assert_eq!(mts(625.0), Some(3200));
        assert_eq!(mts(0.0), None);
    }

    #[test]
    fn dmidecode() {
        let t = "Handle 0x0010, DMI type 17, 92 bytes\nMemory Device\n\tSize: No Module Installed\n\tLocator: DIMM_A1\n\tBank Locator: BANK 0\n\tType: Unknown\n\tSpeed: Unknown\n\
                 \nHandle 0x0011, DMI type 17, 92 bytes\nMemory Device\n\tSize: 32 GiB\n\tForm Factor: DIMM\n\tLocator: DIMM_A2\n\tBank Locator: BANK 1\n\tType: DDR5\n\
                 \tSpeed: 5600 MT/s\n\tManufacturer: Micron Technology\n\tPart Number: CP32G60C40U5B.M8B1  \n\tConfigured Memory Speed: 6000 MT/s\n";
        let s = parse_dmidecode(t);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].size, None);
        assert_eq!(s[0].locator, "DIMM_A1");
        assert_eq!(s[1].size, Some(32 << 30));
        assert_eq!(s[1].configured, Some(6000));
        assert_eq!(s[1].part, "CP32G60C40U5B.M8B1");
        assert_eq!(s[1].kind, "DDR5");
    }
}
