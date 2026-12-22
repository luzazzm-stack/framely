//! Hardware detection: DXGI adapters, nvidia-smi, AMD gfx map, RAM, disks.
//! No external tools are required (nvidia-smi is used only if the driver ships it).

use crate::util::{hidden_std_command, round1, GIB};
use serde::Serialize;
use std::sync::OnceLock;

pub const MIN_VRAM_GB: f64 = 6.0;
pub const MIN_NVIDIA_DRIVER: u32 = 570;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Gpu {
    /// Index in the app's GPU list (software adapters skipped).
    pub index: u32,
    pub name: String,
    /// "nvidia" | "amd" | "intel" | "other"
    pub vendor: String,
    pub vram_gb: f64,
    /// "cuda" | "rocm" | "xpu" | "unsupported" (| "cpu" with FRAMELY_FORCE_CPU=1)
    pub backend: String,
    /// Empty when unknown.
    pub driver: String,
    pub supported: bool,
    pub note: String,
    /// Index among adapters of the same vendor. Used for CUDA_VISIBLE_DEVICES etc.
    pub device_index: u32,
    /// AMD only: gfx architecture, e.g. "gfx1100".
    pub gfx: Option<String>,
    /// NVIDIA only, and only with more than one NVIDIA card: the card's UUID from nvidia-smi, used for
    /// CUDA_VISIBLE_DEVICES instead of `device_index` (Windows' order is not CUDA's order).
    pub cuda_uuid: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Disk {
    pub mount: String,
    pub free_gb: f64,
    pub total_gb: f64,
    /// True when Windows says the drive has no seek penalty (SSD / NVMe). Unknown counts as false.
    pub ssd: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct Hardware {
    pub gpus: Vec<Gpu>,
    pub ram_gb: f64,
    pub disks: Vec<Disk>,
    pub os: String,
}

/// Hidden dev flag: treat the PC as backend "cpu" so the engine can be tested without a GPU.
pub fn force_cpu() -> bool {
    matches!(std::env::var("FRAMELY_FORCE_CPU").as_deref(), Ok("1") | Ok("true") | Ok("TRUE"))
}

// ---------------------------------------------------------------- nvidia-smi

#[derive(Debug, Clone, PartialEq)]
pub struct NvSmiEntry {
    /// "GPU-xxxxxxxx-...", stable for the card.
    pub uuid: String,
    /// PCI device id and subsystem id, as DXGI reports them. 0 when unreadable.
    pub device_id: u32,
    pub subsys_id: u32,
    pub driver: String,
    pub name: String,
    pub mem_mb: u64,
}

const NVIDIA_SMI_QUERY: &str = "--query-gpu=uuid,pci.device_id,pci.sub_device_id,driver_version,name,memory.total";

/// Parse `nvidia-smi` with `NVIDIA_SMI_QUERY` and `--format=csv,noheader`.
/// Example line: `GPU-8f1c..., 0x268410DE, 0x40E21458, 572.16, NVIDIA GeForce RTX 4090, 24564 MiB`
pub fn parse_nvidia_smi(text: &str) -> Vec<NvSmiEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
        if parts.len() < 6 {
            continue;
        }
        // Names never contain commas, but be safe: name = everything between driver and memory.
        let uuid = parts[0].to_string();
        let hex = |s: &str| u32::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).unwrap_or(0);
        // nvidia-smi packs device id and vendor id (0x268410DE); the subsystem id stays whole.
        let device_id = hex(parts[1]) >> 16;
        let subsys_id = hex(parts[2]);
        let driver = parts[3].to_string();
        let mem_part = parts[parts.len() - 1];
        let name = parts[4..parts.len() - 1].join(", ");
        let digits: String = mem_part.chars().take_while(|c| c.is_ascii_digit()).collect();
        let Ok(mem_mb) = digits.parse::<u64>() else { continue };
        if !uuid.starts_with("GPU-") || name.is_empty() || !driver.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
            continue;
        }
        out.push(NvSmiEntry { uuid, device_id, subsys_id, driver, name, mem_mb });
    }
    out
}

/// Run a command and give up after `limit`. `Err` = it could not be started, `Ok(None)` = too slow.
fn output_within(mut cmd: std::process::Command, limit: std::time::Duration) -> std::io::Result<Option<String>> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn()?;
    let start = std::time::Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() > limit {
            let _ = child.kill();
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let out = child.wait_with_output()?;
    Ok(Some(String::from_utf8_lossy(&out.stdout).to_string()))
}

fn run_nvidia_smi() -> Vec<NvSmiEntry> {
    let mut cands: Vec<std::path::PathBuf> = vec![std::path::PathBuf::from("nvidia-smi")];
    if let Ok(root) = std::env::var("SystemRoot") {
        cands.push(std::path::Path::new(&root).join("System32").join("nvidia-smi.exe"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        cands.push(std::path::Path::new(&pf).join("NVIDIA Corporation").join("NVSMI").join("nvidia-smi.exe"));
    }
    for c in cands {
        let mut cmd = hidden_std_command(c);
        cmd.args([NVIDIA_SMI_QUERY, "--format=csv,noheader"]);
        // Never hang the UI on a broken driver: 8 s limit, and no second try after a hang.
        match output_within(cmd, std::time::Duration::from_secs(8)) {
            Ok(Some(text)) => {
                let found = parse_nvidia_smi(&text);
                if !found.is_empty() {
                    return found;
                }
            }
            Ok(None) => break,
            Err(_) => {}
        }
    }
    vec![]
}

// ---------------------------------------------------------------- which NVIDIA card is which

/// What DXGI knows about an NVIDIA adapter.
#[derive(Debug, Clone, PartialEq)]
pub struct NvAdapter {
    pub name: String,
    pub device_id: u32,
    pub subsys_id: u32,
}

/// The nvidia-smi entry of each adapter (same order as `adapters`), by PCI ids, else by name.
/// Never by position: nvidia-smi lists cards in bus order, Windows lists the display's card first.
/// Cards with equal ids and names are alike, so it does not matter which of them gets which entry.
pub fn match_nvidia(adapters: &[NvAdapter], nv: &[NvSmiEntry]) -> Vec<Option<usize>> {
    let mut used = vec![false; nv.len()];
    let mut out = vec![None; adapters.len()];
    let same_ids = |a: &NvAdapter, e: &NvSmiEntry| a.device_id != 0 && a.device_id == e.device_id && a.subsys_id == e.subsys_id;
    let same_name = |a: &NvAdapter, e: &NvSmiEntry| e.name == a.name || a.name.contains(&e.name) || e.name.contains(&a.name);
    let passes: [&dyn Fn(&NvAdapter, &NvSmiEntry) -> bool; 2] = [&same_ids, &same_name];
    for matches in passes {
        for (i, a) in adapters.iter().enumerate() {
            if out[i].is_none() {
                if let Some(k) = (0..nv.len()).find(|k| !used[*k] && matches(a, &nv[*k])) {
                    used[k] = true;
                    out[i] = Some(k);
                }
            }
        }
    }
    // One card and one entry: they can only be each other.
    if adapters.len() == 1 && nv.len() == 1 {
        out[0] = Some(0);
    }
    out
}

/// How CUDA is told which card to use.
#[derive(Debug, Clone, PartialEq)]
pub enum CudaPick {
    /// By position (`device_index`): one NVIDIA card, or all cards alike.
    Position,
    /// By UUID.
    Uuid(String),
    /// Several different cards and no way to tell this one apart: not used.
    Unknown,
}

pub fn cuda_picks(adapters: &[NvAdapter], nv: &[NvSmiEntry]) -> Vec<CudaPick> {
    let n = adapters.len();
    if n <= 1 && nv.len() <= 1 {
        return vec![CudaPick::Position; n];
    }
    let found = match_nvidia(adapters, nv);
    let alike = adapters.windows(2).all(|w| w[0] == w[1]);
    if alike && found.iter().any(|f| f.is_none()) {
        // Mixing UUIDs and positions could put two engines on one card.
        return vec![CudaPick::Position; n];
    }
    found
        .into_iter()
        .map(|f| match f {
            Some(k) => CudaPick::Uuid(nv[k].uuid.clone()),
            None => CudaPick::Unknown,
        })
        .collect()
}

// ---------------------------------------------------------------- AMD gfx map

/// Map an AMD GPU name to its gfx architecture. `None` = unsupported / experimental.
pub fn amd_gfx(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_uppercase().replace("(TM)", " ").replace("(R)", " ");
    let n = n.split_whitespace().collect::<Vec<_>>().join(" ");
    let has = |s: &str| n.contains(s);
    if has("RX 9070") || has("R9700") {
        Some("gfx1201")
    } else if has("RX 9060") {
        Some("gfx1200")
    } else if has("RX 7900") {
        Some("gfx1100")
    } else if has("RX 7800") || has("RX 7700") {
        Some("gfx1101")
    } else if has("RX 7600") {
        Some("gfx1102")
    } else {
        None
    }
}

/// Intel Arc discrete GPUs: "Arc(TM) A770", "Arc(TM) B580", "Arc Pro A60". Not "Arc(TM) Graphics" (iGPU).
pub fn is_intel_arc_discrete(name: &str) -> bool {
    let n = name.to_ascii_uppercase().replace("(TM)", " ").replace("(R)", " ");
    let toks: Vec<&str> = n.split_whitespace().collect();
    let Some(pos) = toks.iter().position(|t| *t == "ARC") else { return false };
    toks[pos + 1..].iter().any(|t| {
        let mut ch = t.chars();
        matches!(ch.next(), Some('A') | Some('B'))
            && t.len() >= 4
            && t[1..].chars().take(3).all(|c| c.is_ascii_digit())
    })
}

pub fn vendor_from_id(id: u32) -> &'static str {
    match id {
        0x10DE => "nvidia",
        0x1002 | 0x1022 => "amd",
        0x8086 => "intel",
        _ => "other",
    }
}

/// Decide backend / supported / note for one adapter.
pub fn classify(
    vendor: &str,
    name: &str,
    vram_gb: f64,
    driver: Option<&str>,
) -> (String, bool, String, Option<String>) {
    let small = vram_gb + 0.1 < MIN_VRAM_GB;
    let small_note = format!(
        "Not enough video memory ({:.1} GB). Framely needs {:.0} GB or more. Integrated graphics are not supported.",
        vram_gb, MIN_VRAM_GB
    );
    match vendor {
        "nvidia" => {
            if small {
                return ("unsupported".into(), false, small_note, None);
            }
            if let Some(d) = driver {
                let major: u32 = d.split('.').next().and_then(|x| x.parse().ok()).unwrap_or(0);
                if major != 0 && major < MIN_NVIDIA_DRIVER {
                    return (
                        "cuda".into(),
                        false,
                        format!("NVIDIA driver {d} is too old. Update to {MIN_NVIDIA_DRIVER} or newer."),
                        None,
                    );
                }
                ("cuda".into(), true, format!("CUDA, driver {d}"), None)
            } else {
                (
                    "cuda".into(),
                    true,
                    "CUDA. Driver version could not be read (nvidia-smi not found).".into(),
                    None,
                )
            }
        }
        "amd" => {
            if small {
                return ("unsupported".into(), false, small_note, None);
            }
            match amd_gfx(name) {
                Some(gfx) => ("rocm".into(), true, format!("ROCm ({gfx})"), Some(gfx.to_string())),
                None => (
                    "unsupported".into(),
                    false,
                    "This AMD GPU is not on the supported list (RX 7600 or newer, RX 9000 series).".into(),
                    None,
                ),
            }
        }
        "intel" => {
            if small {
                return ("unsupported".into(), false, small_note, None);
            }
            if is_intel_arc_discrete(name) {
                ("xpu".into(), true, "Intel Arc (XPU)".into(), None)
            } else {
                ("unsupported".into(), false, "Only Intel Arc A-series and B-series GPUs are supported.".into(), None)
            }
        }
        _ => ("unsupported".into(), false, "This GPU is not supported.".into(), None),
    }
}

/// Dev flag: every adapter becomes backend "cpu". With no adapter at all, add a virtual one.
pub fn apply_force_cpu(mut gpus: Vec<Gpu>) -> Vec<Gpu> {
    for g in gpus.iter_mut() {
        g.backend = "cpu".into();
        g.supported = true;
        g.note = "Dev mode (FRAMELY_FORCE_CPU=1): runs on CPU, for testing only.".into();
    }
    if gpus.is_empty() {
        gpus.push(Gpu {
            index: 0,
            name: "CPU (dev mode)".into(),
            vendor: "other".into(),
            vram_gb: 0.0,
            backend: "cpu".into(),
            driver: String::new(),
            supported: true,
            note: "Dev mode (FRAMELY_FORCE_CPU=1): runs on CPU, for testing only.".into(),
            device_index: 0,
            gfx: None,
            cuda_uuid: None,
        });
    }
    gpus
}

// ---------------------------------------------------------------- DXGI

struct RawAdapter {
    name: String,
    vendor_id: u32,
    device_id: u32,
    subsys_id: u32,
    vram_bytes: u64,
}

#[cfg(windows)]
fn enum_adapters() -> Vec<RawAdapter> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
    let mut out = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
        let mut i = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let Ok(desc) = adapter.GetDesc1() else { continue };
            let end = desc.Description.iter().position(|c| *c == 0).unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]).trim().to_string();
            if desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            if name.contains("Microsoft Basic Render Driver") || desc.VendorId == 0x1414 {
                continue;
            }
            out.push(RawAdapter {
                name,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                subsys_id: desc.SubSysId,
                vram_bytes: desc.DedicatedVideoMemory as u64,
            });
        }
    }
    out
}

#[cfg(not(windows))]
fn enum_adapters() -> Vec<RawAdapter> {
    vec![]
}

fn build_gpus() -> Vec<Gpu> {
    let raw = enum_adapters();
    let nv = run_nvidia_smi();
    let nv_adapters: Vec<NvAdapter> = raw
        .iter()
        .filter(|a| vendor_from_id(a.vendor_id) == "nvidia")
        .map(|a| NvAdapter { name: a.name.clone(), device_id: a.device_id, subsys_id: a.subsys_id })
        .collect();
    let found = match_nvidia(&nv_adapters, &nv);
    let picks = cuda_picks(&nv_adapters, &nv);
    let mut per_vendor: std::collections::HashMap<&'static str, u32> = Default::default();
    let mut gpus = Vec::new();
    for (i, a) in raw.iter().enumerate() {
        let vendor = vendor_from_id(a.vendor_id);
        let mut vram_gb = round1(a.vram_bytes as f64 / GIB);
        let mut driver: Option<String> = None;
        let mut name = a.name.clone();
        let dev = per_vendor.entry(vendor).or_insert(0);
        let device_index = *dev;
        *dev += 1;
        let mut pick = CudaPick::Position;
        if vendor == "nvidia" {
            let n = device_index as usize;
            pick = picks[n].clone();
            if let Some(k) = found[n] {
                driver = Some(nv[k].driver.clone());
                // memory.total is the real card size; DXGI can under-report.
                vram_gb = round1(nv[k].mem_mb as f64 / 1024.0).max(vram_gb);
                name = nv[k].name.clone();
            }
        }
        let (backend, mut supported, mut note, gfx) = classify(vendor, &name, vram_gb, driver.as_deref());
        if pick == CudaPick::Unknown && supported {
            supported = false;
            note = "Framely could not tell your NVIDIA cards apart (nvidia-smi did not list this one). Update the NVIDIA driver, then restart Framely.".into();
        }
        let cuda_uuid = match pick {
            CudaPick::Uuid(u) => Some(u),
            _ => None,
        };
        gpus.push(Gpu {
            index: i as u32,
            name,
            vendor: vendor.into(),
            vram_gb,
            backend,
            driver: driver.unwrap_or_default(),
            supported,
            note,
            device_index,
            gfx,
            cuda_uuid,
        });
    }
    // Indexes must be dense even though software adapters were skipped.
    for (k, g) in gpus.iter_mut().enumerate() {
        g.index = k as u32;
    }
    if force_cpu() {
        gpus = apply_force_cpu(gpus);
    }
    gpus
}

static GPU_CACHE: OnceLock<Vec<Gpu>> = OnceLock::new();

pub fn gpus() -> Vec<Gpu> {
    GPU_CACHE.get_or_init(build_gpus).clone()
}

// ---------------------------------------------------------------- RAM, disks, OS

#[cfg(windows)]
pub fn ram_gb() -> f64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    unsafe {
        let mut m = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if GlobalMemoryStatusEx(&mut m).is_ok() {
            return round1(m.ullTotalPhys as f64 / GIB);
        }
    }
    0.0
}

#[cfg(not(windows))]
pub fn ram_gb() -> f64 {
    0.0
}

#[cfg(windows)]
pub fn disks() -> Vec<Disk> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
    const DRIVE_FIXED: u32 = 3;
    let mut out = Vec::new();
    unsafe {
        let mask = GetLogicalDrives();
        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
            if GetDriveTypeW(PCWSTR(wide.as_ptr())) != DRIVE_FIXED {
                continue;
            }
            // Only real local NTFS/ReFS volumes. Cloud-sync drives (Google Drive
            // shows as a "fixed" FAT32 drive) and FAT/exFAT disks are skipped:
            // models must never land in a synced folder, and FAT32 cannot hold
            // files over 4 GB anyway.
            let mut fs_name = [0u16; 32];
            if windows::Win32::Storage::FileSystem::GetVolumeInformationW(
                PCWSTR(wide.as_ptr()), None, None, None, None, Some(&mut fs_name),
            ).is_err() {
                continue;
            }
            let fs = String::from_utf16_lossy(&fs_name).trim_end_matches('\0').to_uppercase();
            if fs != "NTFS" && fs != "REFS" {
                continue;
            }
            let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
            if GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok() {
                out.push(Disk {
                    mount: root,
                    free_gb: round1(avail as f64 / GIB),
                    total_gb: round1(total as f64 / GIB),
                    ssd: drive_is_ssd(letter),
                });
            }
        }
    }
    out
}

#[cfg(not(windows))]
pub fn disks() -> Vec<Disk> {
    vec![]
}

/// Free bytes (for this user) on the drive that holds `path`, which need not exist yet.
#[cfg(windows)]
pub fn free_bytes(path: &std::path::Path) -> Option<u64> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let dir = path.ancestors().find(|p| p.is_dir())?;
    let mut wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(dir.as_os_str()).collect();
    // A network share path needs the trailing backslash.
    if wide.last() != Some(&(b'\\' as u16)) {
        wide.push(b'\\' as u16);
    }
    wide.push(0);
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None).ok()? };
    Some(free)
}

#[cfg(not(windows))]
pub fn free_bytes(_path: &std::path::Path) -> Option<u64> {
    None
}

/// Ask Windows whether `X:` has a seek penalty (IOCTL_STORAGE_QUERY_PROPERTY,
/// StorageDeviceSeekPenaltyProperty). No seek penalty = SSD / NVMe.
/// Any failure (no rights, spanned volume, odd driver) = unknown = false.
#[cfg(windows)]
pub fn drive_is_ssd(letter: char) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR,
        IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    let path: Vec<u16> = format!("\\\\.\\{}:", letter.to_ascii_uppercase())
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        // Access 0: enough for a property query, no admin rights needed.
        let Ok(h) = CreateFileW(
            PCWSTR(path.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) else {
            return false;
        };
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceSeekPenaltyProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut desc = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const std::ffi::c_void),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(&mut desc as *mut _ as *mut std::ffi::c_void),
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            Some(&mut returned),
            None,
        )
        .is_ok();
        let _ = CloseHandle(h);
        ok && returned as usize >= std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() && !desc.IncursSeekPenalty
    }
}

#[cfg(not(windows))]
pub fn drive_is_ssd(_letter: char) -> bool {
    false
}

/// Drive letter of a Windows path ("D:\\x" -> 'D'). `None` for UNC or relative paths.
pub fn drive_letter(path: &std::path::Path) -> Option<char> {
    let s = path.to_string_lossy();
    let s = s.trim_start_matches("\\\\?\\");
    let mut it = s.chars();
    let (a, b) = (it.next()?, it.next()?);
    (a.is_ascii_alphabetic() && b == ':').then(|| a.to_ascii_uppercase())
}

/// Is this folder on a drive known to be an SSD? Unknown drive = false.
pub fn path_on_ssd(disks: &[Disk], path: &std::path::Path) -> bool {
    let Some(l) = drive_letter(path) else { return false };
    disks
        .iter()
        .find(|d| d.mount.chars().next().map(|c| c.to_ascii_uppercase()) == Some(l))
        .map(|d| d.ssd)
        .unwrap_or(false)
}

pub fn os_string() -> String {
    static OS: OnceLock<String> = OnceLock::new();
    OS.get_or_init(os_string_uncached).clone()
}

fn os_string_uncached() -> String {
    // `cmd /c ver` -> "Microsoft Windows [Version 10.0.26200.1234]"
    let mut cmd = hidden_std_command("cmd");
    cmd.args(["/C", "ver"]);
    if let Ok(out) = cmd.output() {
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        if let Some(v) = s.split("Version").nth(1) {
            let v = v.trim().trim_end_matches(']').trim().to_string();
            let build: u32 = v.split('.').nth(2).and_then(|b| b.parse().ok()).unwrap_or(0);
            let name = if build >= 22000 { "Windows 11" } else { "Windows 10" };
            return format!("{name} (build {v})");
        }
    }
    "Windows".into()
}

pub fn detect() -> Hardware {
    Hardware {
        gpus: gpus(),
        ram_gb: ram_gb(),
        disks: disks(),
        os: os_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn smi(uuid: &str, device_id: u32, subsys_id: u32, name: &str) -> NvSmiEntry {
        NvSmiEntry { uuid: uuid.into(), device_id, subsys_id, driver: "572.16".into(), name: name.into(), mem_mb: 8192 }
    }

    fn adapter(name: &str, device_id: u32, subsys_id: u32) -> NvAdapter {
        NvAdapter { name: name.into(), device_id, subsys_id }
    }

    #[test]
    fn nvidia_smi_one_line() {
        let v = parse_nvidia_smi("GPU-1a2b-3c, 0x268410DE, 0x40E21458, 572.16, NVIDIA GeForce RTX 4090, 24564 MiB\n");
        assert_eq!(
            v,
            vec![NvSmiEntry {
                uuid: "GPU-1a2b-3c".into(),
                device_id: 0x2684,
                subsys_id: 0x40E2_1458,
                driver: "572.16".into(),
                name: "NVIDIA GeForce RTX 4090".into(),
                mem_mb: 24564
            }]
        );
    }

    #[test]
    fn nvidia_smi_two_gpus_and_noise() {
        let text = "\r\nGPU-a, 0x250310DE, 0x0, 566.36, NVIDIA GeForce RTX 3060, 12288 MiB\r\nGPU-b, [N/A], [N/A], 566.36, NVIDIA GeForce GTX 1050 Ti, 4096 MiB\r\nNVIDIA-SMI has failed because it couldn't communicate\r\n";
        let v = parse_nvidia_smi(text);
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].name, "NVIDIA GeForce GTX 1050 Ti");
        assert_eq!((v[1].mem_mb, v[1].device_id), (4096, 0));
        assert!(parse_nvidia_smi("").is_empty());
        assert!(parse_nvidia_smi("not, a, number, at, all, here").is_empty());
    }

    #[test]
    fn two_different_cards_are_named_by_uuid_whatever_the_order() {
        // nvidia-smi (bus order): the 8 GB card first. DXGI: the 24 GB card with the monitor first.
        let nv = vec![smi("GPU-small", 0x2882, 1, "NVIDIA GeForce RTX 4060"), smi("GPU-big", 0x2684, 2, "NVIDIA GeForce RTX 4090")];
        let dxgi = vec![adapter("NVIDIA GeForce RTX 4090", 0x2684, 2), adapter("NVIDIA GeForce RTX 4060", 0x2882, 1)];
        assert_eq!(match_nvidia(&dxgi, &nv), vec![Some(1), Some(0)]);
        assert_eq!(cuda_picks(&dxgi, &nv), vec![CudaPick::Uuid("GPU-big".into()), CudaPick::Uuid("GPU-small".into())]);
        // Without PCI ids the names still tell them apart.
        let no_ids = vec![adapter("NVIDIA GeForce RTX 4090", 0, 0), adapter("NVIDIA GeForce RTX 4060", 0, 0)];
        assert_eq!(match_nvidia(&no_ids, &nv), vec![Some(1), Some(0)]);
    }

    #[test]
    fn a_single_card_stays_selected_by_position() {
        let one = vec![adapter("NVIDIA GeForce RTX 4070", 0x2786, 3)];
        assert_eq!(cuda_picks(&one, &[smi("GPU-a", 0x2786, 3, "NVIDIA GeForce RTX 4070")]), vec![CudaPick::Position]);
        assert_eq!(cuda_picks(&one, &[]), vec![CudaPick::Position]);
        assert!(cuda_picks(&[], &[]).is_empty());
    }

    #[test]
    fn cards_that_cannot_be_told_apart_are_never_guessed() {
        let twins = vec![adapter("NVIDIA GeForce RTX 3090", 0x2204, 4), adapter("NVIDIA GeForce RTX 3090", 0x2204, 4)];
        let nv = vec![smi("GPU-1", 0x2204, 4, "NVIDIA GeForce RTX 3090"), smi("GPU-2", 0x2204, 4, "NVIDIA GeForce RTX 3090")];
        assert_eq!(cuda_picks(&twins, &nv), vec![CudaPick::Uuid("GPU-1".into()), CudaPick::Uuid("GPU-2".into())]);
        // nvidia-smi silent: alike cards may go by position, different ones may not.
        assert_eq!(cuda_picks(&twins, &[]), vec![CudaPick::Position, CudaPick::Position]);
        let mixed = vec![adapter("NVIDIA GeForce RTX 4090", 0x2684, 2), adapter("NVIDIA GeForce RTX 4060", 0x2882, 1)];
        assert_eq!(cuda_picks(&mixed, &[]), vec![CudaPick::Unknown, CudaPick::Unknown]);
    }

    #[cfg(windows)]
    #[test]
    fn a_hung_tool_is_given_up_on() {
        let mut cmd = hidden_std_command("ping");
        cmd.args(["-n", "30", "127.0.0.1"]);
        let start = std::time::Instant::now();
        assert_eq!(output_within(cmd, std::time::Duration::from_millis(400)).unwrap(), None);
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
        assert!(output_within(hidden_std_command("no-such-tool-framely"), std::time::Duration::from_secs(1)).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn free_space_of_a_folder_that_does_not_exist_yet() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_bytes(&dir.path().join("Framely").join("models")).is_some_and(|b| b > 0));
    }

    #[test]
    fn amd_gfx_map() {
        assert_eq!(amd_gfx("AMD Radeon RX 9070 XT"), Some("gfx1201"));
        assert_eq!(amd_gfx("AMD Radeon(TM) RX 9060 XT"), Some("gfx1200"));
        assert_eq!(amd_gfx("AMD Radeon RX 7900 XTX"), Some("gfx1100"));
        assert_eq!(amd_gfx("AMD Radeon RX 7800 XT"), Some("gfx1101"));
        assert_eq!(amd_gfx("AMD Radeon RX 7700 XT"), Some("gfx1101"));
        assert_eq!(amd_gfx("AMD Radeon RX 7600 XT"), Some("gfx1102"));
        assert_eq!(amd_gfx("AMD Radeon RX 6800 XT"), None);
        assert_eq!(amd_gfx("AMD Radeon(TM) Vega 8 Graphics"), None);
        assert_eq!(amd_gfx("AMD Radeon(TM) Graphics"), None);
    }

    #[test]
    fn intel_arc_detection() {
        assert!(is_intel_arc_discrete("Intel(R) Arc(TM) A770 Graphics"));
        assert!(is_intel_arc_discrete("Intel(R) Arc(TM) B580 Graphics"));
        assert!(!is_intel_arc_discrete("Intel(R) Arc(TM) Graphics"));
        assert!(!is_intel_arc_discrete("Intel(R) UHD Graphics 620"));
    }

    #[test]
    fn classify_rules() {
        // This laptop: AMD Vega 8 iGPU, ~0.5 GB.
        let (b, ok, _, _) = classify("amd", "AMD Radeon(TM) Vega 8 Graphics", 0.5, None);
        assert_eq!((b.as_str(), ok), ("unsupported", false));
        // NVIDIA small VRAM
        let (b, ok, _, _) = classify("nvidia", "GeForce GTX 1650", 4.0, Some("572.16"));
        assert_eq!((b.as_str(), ok), ("unsupported", false));
        // NVIDIA ok
        let (b, ok, _, _) = classify("nvidia", "GeForce RTX 4070", 12.0, Some("572.16"));
        assert_eq!((b.as_str(), ok), ("cuda", true));
        // NVIDIA old driver
        let (b, ok, note, _) = classify("nvidia", "GeForce RTX 4070", 12.0, Some("531.79"));
        assert_eq!((b.as_str(), ok), ("cuda", false));
        assert!(note.contains("570"));
        // 6 GB card reporting 5.98 GB through DXGI is still fine.
        let (_, ok, _, _) = classify("nvidia", "GeForce RTX 3060 Laptop", 5.98, Some("572.16"));
        assert!(ok);
        // AMD supported
        let (b, ok, _, gfx) = classify("amd", "AMD Radeon RX 7900 XTX", 24.0, None);
        assert_eq!((b.as_str(), ok, gfx.as_deref()), ("rocm", true, Some("gfx1100")));
        // Intel Arc
        let (b, ok, _, _) = classify("intel", "Intel(R) Arc(TM) A770 Graphics", 16.0, None);
        assert_eq!((b.as_str(), ok), ("xpu", true));
    }

    #[test]
    fn models_folder_ssd_lookup() {
        let disks = vec![
            Disk { mount: "C:\\".into(), free_gb: 20.0, total_gb: 200.0, ssd: true },
            Disk { mount: "E:\\".into(), free_gb: 900.0, total_gb: 2000.0, ssd: false },
        ];
        let p = std::path::Path::new;
        assert!(path_on_ssd(&disks, p("C:\\Framely\\models")));
        assert!(path_on_ssd(&disks, p("c:/Framely/models")));
        assert!(!path_on_ssd(&disks, p("E:\\Framely\\models")));
        // not a listed drive, UNC path, relative path: unknown = false
        assert!(!path_on_ssd(&disks, p("Z:\\models")));
        assert!(!path_on_ssd(&disks, p("\\\\server\\share\\models")));
        assert!(!path_on_ssd(&disks, p("models")));
    }

    #[cfg(windows)]
    #[test]
    fn ssd_query_does_not_crash() {
        // The answer depends on the PC; a missing drive must be false.
        eprintln!("drive C: ssd = {}, disks = {:?}", drive_is_ssd('C'), disks());
        assert!(!drive_is_ssd('Q') || std::path::Path::new("Q:\\").exists());
    }

    #[test]
    fn force_cpu_makes_cpu_backend() {
        let g = apply_force_cpu(vec![]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].backend, "cpu");
        assert!(g[0].supported);
    }
}
