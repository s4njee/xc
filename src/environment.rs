use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
use std::ffi::CStr;
use std::path::Path;
// Only the macOS and Linux probes shell out; see `command_output`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecVersions {
    pub zstd: String,
    pub xz: String,
    pub gzip: String,
    pub seven_z: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    pub captured_unix_ms: u128,
    pub cpu_model: String,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub ram_bytes: u64,
    pub os_version: String,
    pub architecture: String,
    pub filesystem_type: String,
    pub power_source: Option<String>,
    pub xc_version: String,
    pub git_sha: String,
    pub build_profile: String,
    pub codec_versions: CodecVersions,
}

impl Environment {
    pub fn capture(scratch_dir: &Path) -> Self {
        let logical_cores = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        Self {
            captured_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            cpu_model: cpu_model(),
            physical_cores: physical_cores().unwrap_or(logical_cores),
            logical_cores,
            ram_bytes: ram_bytes().unwrap_or(0),
            os_version: os_version(),
            architecture: std::env::consts::ARCH.to_string(),
            filesystem_type: filesystem_type(scratch_dir),
            power_source: power_source(),
            xc_version: env!("CARGO_PKG_VERSION").to_string(),
            git_sha: env!("XC_GIT_SHA").to_string(),
            build_profile: env!("XC_BUILD_PROFILE").to_string(),
            codec_versions: CodecVersions {
                zstd: zstd::zstd_safe::version_string().to_string(),
                xz: xz_version(),
                gzip: "flate2 1.1.10 (miniz_oxide)".to_string(),
                seven_z: "sevenz-rust2 0.22.2 (lzma-rust2)".to_string(),
            },
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("environment contains only serializable values")
    }
}

/// Only the macOS and Linux probes shell out; elsewhere every field they feed
/// is reported as unknown, so the helper itself is not compiled.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(target_os = "macos")]
fn cpu_model() -> String {
    command_output("sysctl", &["-n", "machdep.cpu.brand_string"])
        .or_else(|| command_output("sysctl", &["-n", "hw.model"]))
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(target_os = "linux")]
fn cpu_model() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                matches!(key.trim(), "model name" | "Hardware").then(|| value.trim().to_string())
            })
        })
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn cpu_model() -> String {
    "unknown".to_string()
}

#[cfg(target_os = "macos")]
fn physical_cores() -> Option<usize> {
    command_output("sysctl", &["-n", "hw.physicalcpu"])?
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
fn physical_cores() -> Option<usize> {
    let contents = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    parse_linux_physical_cores(&contents)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn physical_cores() -> Option<usize> {
    None
}

#[cfg(target_os = "linux")]
fn parse_linux_physical_cores(contents: &str) -> Option<usize> {
    let mut cores = BTreeSet::new();
    for processor in contents.split("\n\n") {
        let mut physical = None;
        let mut core = None;
        for line in processor.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            match key.trim() {
                "physical id" => physical = Some(value.trim().to_string()),
                "core id" => core = Some(value.trim().to_string()),
                _ => {}
            }
        }
        if let (Some(physical), Some(core)) = (physical, core) {
            cores.insert((physical, core));
        }
    }
    (!cores.is_empty()).then_some(cores.len())
}

#[cfg(target_os = "macos")]
fn ram_bytes() -> Option<u64> {
    command_output("sysctl", &["-n", "hw.memsize"])?
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
fn ram_bytes() -> Option<u64> {
    let contents = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = contents
        .lines()
        .find(|line| line.starts_with("MemTotal:"))?;
    let kib = line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    kib.checked_mul(1024)
}

/// `GlobalMemoryStatusEx` reports the memory the OS is managing. That is a
/// little under the RAM physically installed (the firmware reserves some), and
/// it is the number every other tool on the platform shows, so it is the one
/// the receipt should carry.
#[cfg(windows)]
fn ram_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    // SAFETY: the struct is zeroed and its `dwLength` set to its own size,
    // which is what `GlobalMemoryStatusEx` requires before it will fill it in.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut status) == 0 {
            return None;
        }
        Some(status.ullTotalPhys)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn ram_bytes() -> Option<u64> {
    None
}

fn os_version() -> String {
    #[cfg(target_os = "macos")]
    {
        let version = command_output("sw_vers", &["-productVersion"])
            .unwrap_or_else(|| "unknown".to_string());
        let kernel = command_output("uname", &["-sr"]).unwrap_or_default();
        return format!("macOS {version} {kernel}").trim().to_string();
    }
    #[cfg(target_os = "linux")]
    {
        let distribution = std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|contents| {
                contents.lines().find_map(|line| {
                    line.strip_prefix("PRETTY_NAME=")
                        .map(|value| value.trim_matches('"').to_string())
                })
            })
            .unwrap_or_else(|| "Linux".to_string());
        let kernel = command_output("uname", &["-r"]).unwrap_or_default();
        return format!("{distribution} {kernel}").trim().to_string();
    }
    #[allow(unreachable_code)]
    std::env::consts::OS.to_string()
}

fn filesystem_type(path: &Path) -> String {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        #[cfg(target_os = "macos")]
        let mut command = {
            let mut command = Command::new("stat");
            command.args(["-f", "%T"]);
            command
        };
        #[cfg(target_os = "linux")]
        let mut command = {
            let mut command = Command::new("stat");
            command.args(["-f", "-c", "%T"]);
            command
        };
        command
            .arg(path)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "unknown".to_string())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        // No portable `stat -f`. Windows has `GetVolumeInformation`, which
        // would answer NTFS/ReFS/FAT32; until a benchmark needs to tell those
        // apart the receipt says so rather than shelling out to something that
        // is not there.
        let _ = path;
        "unknown".to_string()
    }
}

#[cfg(target_os = "macos")]
fn power_source() -> Option<String> {
    let output = command_output("pmset", &["-g", "batt"])?;
    if output.contains("AC Power") {
        Some("ac".to_string())
    } else if output.contains("Battery Power") {
        Some("battery".to_string())
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn power_source() -> Option<String> {
    let supplies = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let mut battery_on_external_power = false;
    for supply in supplies.flatten() {
        let path = supply.path();
        let kind = std::fs::read_to_string(path.join("type")).unwrap_or_default();
        if kind.trim() == "Mains"
            && std::fs::read_to_string(path.join("online")).is_ok_and(|value| value.trim() == "1")
        {
            return Some("ac".to_string());
        }
        if kind.trim() == "Battery" {
            let status = std::fs::read_to_string(path.join("status")).unwrap_or_default();
            if status.trim().eq_ignore_ascii_case("discharging") {
                return Some("battery".to_string());
            }
            if matches!(
                status.trim().to_ascii_lowercase().as_str(),
                "charging" | "full" | "not charging"
            ) {
                battery_on_external_power = true;
            }
        }
    }
    battery_on_external_power.then(|| "ac".to_string())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn power_source() -> Option<String> {
    None
}

fn xz_version() -> String {
    // SAFETY: liblzma documents this as a process-lifetime, NUL-terminated
    // static string. A null pointer is still handled defensively.
    let pointer = unsafe { liblzma_sys::lzma_version_string() };
    if pointer.is_null() {
        return "unknown".to_string();
    }
    // SAFETY: guarded above and guaranteed NUL-terminated by liblzma.
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_environment_is_complete_and_json_round_trips() {
        let scratch = tempfile::tempdir().unwrap();
        let environment = Environment::capture(scratch.path());
        assert!(!environment.cpu_model.is_empty());
        assert!(environment.physical_cores > 0);
        assert!(environment.logical_cores > 0);
        assert!(!environment.os_version.is_empty());
        assert!(!environment.filesystem_type.is_empty());
        assert!(!environment.codec_versions.zstd.is_empty());
        assert!(!environment.codec_versions.xz.is_empty());

        let decoded: Environment = serde_json::from_str(&environment.to_json()).unwrap();
        assert_eq!(decoded, environment);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_physical_core_parser_counts_socket_and_core_pairs() {
        let fixture = "physical id : 0\ncore id : 0\n\nphysical id : 0\ncore id : 0\n\nphysical id : 0\ncore id : 1\n\nphysical id : 1\ncore id : 0\n";
        assert_eq!(parse_linux_physical_cores(fixture), Some(3));
    }
}
