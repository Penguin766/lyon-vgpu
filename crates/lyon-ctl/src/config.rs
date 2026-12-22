//! A VM's settings, `vm.toml` in its folder.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// How far the VM's Windows install has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallState {
    /// Created, never started: the disk is empty and the next start boots
    /// the installer, pressing a key at its "boot from CD" prompt.
    Pending,
    /// Setup has started. The disk now boots first, and lyon-ctl no longer
    /// presses keys at boot.
    Installing,
    /// The first-logon script has finished (the guest agent answered).
    Installed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisplayKind {
    /// lyon-view: QEMU's D-Bus display (`-display dbus,p2p=on,gl=on`) in
    /// lyon's own window, at the screen's refresh rate, windowed or borderless.
    Lyon,
    /// QEMU's GTK window with GL.
    Gtk,
    /// QEMU's SDL window with GL.
    Sdl,
    /// No window: `-display egl-headless`.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmConfig {
    pub name: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk: String,
    pub install: InstallState,
    /// Windows install ISO; removed once Windows is installed.
    #[serde(default)]
    pub installer: Option<PathBuf>,
    /// The setup ISO lyon-ctl made (answer file and drivers), in the VM's folder.
    #[serde(default)]
    pub setup_media: Option<String>,
    pub mac: String,
    pub stop_timeout_secs: u64,
    pub display: DisplaySettings,
    pub gpu: GpuSettings,
    pub audio: AudioSettings,
    /// A host folder Windows sees as drive Z: (virtiofs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<ShareSettings>,
    /// Extra environment for QEMU and the renderer (`set --env K=V`).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplaySettings {
    pub kind: DisplayKind,
    pub resolution: String,
    /// Refresh rate the guest's EDID advertises, in mHz (120000 = 120 Hz);
    /// 0: the host screen's, taken at each start.
    pub refresh_mhz: u32,
    /// lyon-view's window fills its screen with no border.
    #[serde(default)]
    pub borderless: bool,
    /// The host's and Windows' clipboards are one (lyon-agent in the guest).
    #[serde(default = "yes")]
    pub clipboard: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuSettings {
    /// Neptune: D3D11/D3D12 remoting (capset 7).
    pub neptune: bool,
    /// Venus: Vulkan remoting.
    pub venus: bool,
    /// Host memory window for blob resources, in MiB.
    pub hostmem_mib: u64,
    /// D3D12 shader model 6 (DXIL): the guest's driver offers SM 6.x and
    /// sends DXIL shaders, which vkd3d-proton's dxil-spirv translates
    /// (NPT_CAPSET_DXIL, patches/virglrenderer/0003). Off without D3D12
    /// apps lose nothing but SM 6 features; on for new VMs. Missing in a
    /// vm.toml from before it: off, as those VMs ran.
    #[serde(default)]
    pub dxil: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioSettings {
    pub enabled: bool,
    /// QEMU audiodev driver: pipewire, pa, alsa, ...
    pub backend: String,
}

/// A host folder shared with Windows: the system's virtiofsd serves it, as
/// the user, to QEMU's vhost-user-fs device; in Windows, Red Hat's viofs
/// driver and its service (on WinFsp) mount it as Z:.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShareSettings {
    pub path: PathBuf,
    /// Windows can read the folder but not change it.
    #[serde(default)]
    pub readonly: bool,
}

impl VmConfig {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("vm.toml")
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let path = Self::path(dir);
        let text = fs::read_to_string(&path)
            .with_context(|| format!("no VM at {} (reading vm.toml)", dir.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// Write through a temporary file and rename, so a crash never leaves a
    /// half-written vm.toml.
    pub fn save(&self, dir: &Path) -> Result<()> {
        let path = Self::path(dir);
        let tmp = dir.join(".vm.toml.tmp");
        fs::write(&tmp, toml::to_string_pretty(self)?)?;
        fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
    }

    pub fn resolution(&self) -> Result<(u32, u32)> {
        parse_resolution(&self.display.resolution)
    }
}

pub fn parse_resolution(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s
        .split_once(['x', 'X'])
        .with_context(|| format!("resolution {s:?}: expected WIDTHxHEIGHT"))?;
    let (w, h): (u32, u32) = (w.trim().parse()?, h.trim().parse()?);
    if !(640..=7680).contains(&w) || !(480..=4320).contains(&h) {
        bail!("resolution {s}: out of range (640x480 to 7680x4320)");
    }
    Ok((w, h))
}

/// "16G", "16384M", "16384" (MiB) -> MiB.
pub fn parse_size_mib(s: &str) -> Result<u64> {
    let s = s.trim();
    let (num, mul) = match s.chars().last() {
        Some('G' | 'g') => (&s[..s.len() - 1], 1024),
        Some('M' | 'm') => (&s[..s.len() - 1], 1),
        Some('T' | 't') => (&s[..s.len() - 1], 1024 * 1024),
        _ => (s, 1),
    };
    let n: u64 = num
        .parse()
        .with_context(|| format!("size {s:?}: expected a number with G or M"))?;
    Ok(n * mul)
}

/// A refresh setting for people: "120 Hz", or "the host screen's" for auto.
pub fn refresh_label(mhz: u32) -> String {
    if mhz == 0 { "the host screen's".into() } else { format!("{} Hz", mhz as f64 / 1000.0) }
}

/// "auto" -> 0 (the host screen's); "120" (Hz), "119.88" (Hz) or "120000"
/// (mHz) -> mHz.
pub fn parse_refresh_mhz(s: &str) -> Result<u32> {
    if s.trim().eq_ignore_ascii_case("auto") {
        return Ok(0);
    }
    let hz: f64 = s
        .trim()
        .trim_end_matches("Hz")
        .parse()
        .with_context(|| format!("refresh rate {s:?}: expected auto, or Hz, e.g. 120"))?;
    let mhz = if hz >= 1000.0 { hz } else { hz * 1000.0 };
    if !(24_000.0..=500_000.0).contains(&mhz) {
        bail!("refresh rate {s}: out of range (24 to 500 Hz)");
    }
    Ok(mhz.round() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size_mib("16G").unwrap(), 16384);
        assert_eq!(parse_size_mib("512M").unwrap(), 512);
        assert_eq!(parse_size_mib("2048").unwrap(), 2048);
        assert!(parse_size_mib("lots").is_err());
    }

    #[test]
    fn refresh() {
        assert_eq!(parse_refresh_mhz("120").unwrap(), 120_000);
        assert_eq!(parse_refresh_mhz("59.94").unwrap(), 59_940);
        assert_eq!(parse_refresh_mhz("144000").unwrap(), 144_000);
        assert!(parse_refresh_mhz("5").is_err());
        assert_eq!(parse_refresh_mhz("auto").unwrap(), 0);
        assert_eq!(refresh_label(0), "the host screen's");
        assert_eq!(refresh_label(119_880), "119.88 Hz");
    }

    #[test]
    fn dxil_off_for_settings_from_before_it() {
        let cfg = VmConfig {
            name: "old".into(),
            cpus: 4,
            memory_mib: 8192,
            disk: "disk.qcow2".into(),
            install: InstallState::Installed,
            installer: None,
            setup_media: None,
            mac: "52:54:00:00:00:01".into(),
            stop_timeout_secs: 120,
            display: DisplaySettings {
                kind: DisplayKind::Lyon,
                resolution: "1920x1080".into(),
                refresh_mhz: 0,
                borderless: false,
                clipboard: true,
            },
            gpu: GpuSettings { neptune: true, venus: true, hostmem_mib: 8192, dxil: true },
            audio: AudioSettings { enabled: true, backend: "pipewire".into() },
            share: None,
            env: Default::default(),
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("dxil = true"));
        let old: String = text.lines().filter(|l| !l.starts_with("dxil")).map(|l| format!("{l}\n")).collect();
        assert!(!toml::from_str::<VmConfig>(&old).unwrap().gpu.dxil);
    }

    #[test]
    fn resolution() {
        assert_eq!(parse_resolution("2560x1440").unwrap(), (2560, 1440));
        assert!(parse_resolution("10x10").is_err());
        assert!(parse_resolution("wide").is_err());
    }
}
