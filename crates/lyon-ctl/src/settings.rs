//! What a new VM is made with and what a change of settings does, from text
//! as typed: shared by the command line (`create`, `set`) and the
//! interactive interface's forms, so both check the same way.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::edition::Edition;
use crate::config::{DisplayKind, ShareSettings, VmConfig, parse_refresh_mhz, parse_resolution, parse_size_mib};
use crate::paths::{self, check_vm_name};
use crate::vm::CreateOptions;

/// A new VM, as typed. Blank `iso` and `user` take their defaults.
#[derive(Debug, Clone)]
pub struct NewVm {
    pub name: String,
    pub iso: String,
    pub cpus: String,
    pub memory: String,
    pub disk: String,
    pub resolution: String,
    pub refresh: String,
    pub user: String,
    pub password: String,
    pub locale: String,
    pub keyboard: String,
    pub edition: Edition,
    pub gpu_driver: bool,
}

impl Default for NewVm {
    fn default() -> Self {
        Self {
            name: String::new(),
            iso: String::new(),
            cpus: "8".into(),
            memory: "16G".into(),
            disk: "128G".into(),
            resolution: "1920x1080".into(),
            refresh: "auto".into(),
            user: String::new(),
            password: String::new(),
            locale: "en-US".into(),
            keyboard: "0409:00000409".into(),
            edition: Edition::Iot,
            gpu_driver: true,
        }
    }
}

impl NewVm {
    pub fn options(&self) -> Result<CreateOptions> {
        let name = self.name.trim().to_string();
        check_vm_name(&name)?;
        let iso = match self.iso.trim() {
            "" => find_installer(self.edition)?,
            p => PathBuf::from(expand_tilde(p)?),
        };
        let user = match self.user.trim() {
            "" => default_user(),
            u => u.to_string(),
        };
        check_windows_user(&user)?;
        let cpus: u32 = self.cpus.trim().parse().with_context(|| format!("CPUs {:?}: a number", self.cpus))?;
        let memory_mib = parse_size_mib(&self.memory)?;
        if memory_mib < 4096 {
            bail!("Windows 11 needs at least 4G of memory");
        }
        let disk_gib = parse_size_mib(&self.disk)? / 1024;
        if disk_gib < 64 {
            bail!("Windows 11 needs at least a 64G disk");
        }
        parse_resolution(&self.resolution)?;
        Ok(CreateOptions {
            name,
            iso,
            cpus: cpus.clamp(2, host_cpus()),
            memory_mib,
            disk_gib,
            resolution: self.resolution.trim().to_string(),
            refresh_mhz: parse_refresh_mhz(&self.refresh)?,
            user,
            password: self.password.clone(),
            locale: self.locale.trim().to_string(),
            keyboard: self.keyboard.trim().to_string(),
            edition: self.edition,
            gpu_driver: self.gpu_driver,
        })
    }
}

/// A change of settings: each field set is changed, as typed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Change {
    pub cpus: Option<String>,
    pub memory: Option<String>,
    pub resolution: Option<String>,
    pub refresh: Option<String>,
    pub display: Option<DisplayKind>,
    pub borderless: Option<bool>,
    pub clipboard: Option<bool>,
    pub audio: Option<bool>,
    pub hostmem: Option<String>,
    pub neptune: Option<bool>,
    pub venus: Option<bool>,
    pub dxil: Option<bool>,
    pub stop_timeout: Option<String>,
    /// A host folder for Windows' Z:, `PATH` or `PATH:ro`; `none` takes it away.
    pub share: Option<String>,
    /// KEY=VALUE; KEY= removes KEY.
    pub env: Vec<String>,
}

impl Change {
    /// Every field, as `cfg` has it: what the interface's edit form opens with.
    pub fn of(cfg: &VmConfig) -> Self {
        Self {
            cpus: Some(cfg.cpus.to_string()),
            memory: Some(size_label(cfg.memory_mib)),
            resolution: Some(cfg.display.resolution.clone()),
            refresh: Some(refresh_text(cfg.display.refresh_mhz)),
            display: Some(cfg.display.kind),
            borderless: Some(cfg.display.borderless),
            clipboard: Some(cfg.display.clipboard),
            audio: Some(cfg.audio.enabled),
            hostmem: Some(size_label(cfg.gpu.hostmem_mib)),
            neptune: Some(cfg.gpu.neptune),
            venus: Some(cfg.gpu.venus),
            dxil: Some(cfg.gpu.dxil),
            stop_timeout: Some(cfg.stop_timeout_secs.to_string()),
            share: Some(share_text(cfg.share.as_ref())),
            env: Vec::new(),
        }
    }

    /// Only the fields that differ from `was`'s: what the edit form saves, onto
    /// the settings as they are then, so it undoes nothing changed meanwhile.
    pub fn since(&self, was: &Change) -> Change {
        fn keep<T: PartialEq + Clone>(now: &Option<T>, was: &Option<T>) -> Option<T> {
            if now == was { None } else { now.clone() }
        }
        Change {
            cpus: keep(&self.cpus, &was.cpus),
            memory: keep(&self.memory, &was.memory),
            resolution: keep(&self.resolution, &was.resolution),
            refresh: keep(&self.refresh, &was.refresh),
            display: keep(&self.display, &was.display),
            borderless: keep(&self.borderless, &was.borderless),
            clipboard: keep(&self.clipboard, &was.clipboard),
            audio: keep(&self.audio, &was.audio),
            hostmem: keep(&self.hostmem, &was.hostmem),
            neptune: keep(&self.neptune, &was.neptune),
            venus: keep(&self.venus, &was.venus),
            dxil: keep(&self.dxil, &was.dxil),
            stop_timeout: keep(&self.stop_timeout, &was.stop_timeout),
            share: keep(&self.share, &was.share),
            env: self.env.iter().filter(|e| !was.env.contains(e)).cloned().collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Change::default()
    }

    /// Checks every field first: `cfg` changes only if all are good.
    pub fn apply(&self, cfg: &mut VmConfig) -> Result<()> {
        let mut new = cfg.clone();
        if let Some(c) = &self.cpus {
            let c: u32 = c.trim().parse().with_context(|| format!("CPUs {c:?}: a number"))?;
            new.cpus = c.clamp(2, host_cpus());
        }
        if let Some(m) = &self.memory {
            new.memory_mib = parse_size_mib(m)?;
            if new.memory_mib < 4096 {
                bail!("Windows 11 needs at least 4G of memory");
            }
        }
        if let Some(r) = &self.resolution {
            parse_resolution(r)?;
            new.display.resolution = r.trim().to_string();
        }
        if let Some(r) = &self.refresh {
            new.display.refresh_mhz = parse_refresh_mhz(r)?;
        }
        if let Some(d) = self.display {
            new.display.kind = d;
        }
        if let Some(b) = self.borderless {
            new.display.borderless = b;
        }
        if let Some(c) = self.clipboard {
            new.display.clipboard = c;
        }
        if let Some(a) = self.audio {
            new.audio.enabled = a;
        }
        if let Some(h) = &self.hostmem {
            new.gpu.hostmem_mib = parse_size_mib(h)?;
        }
        if let Some(n) = self.neptune {
            new.gpu.neptune = n;
        }
        if let Some(v) = self.venus {
            new.gpu.venus = v;
        }
        if let Some(x) = self.dxil {
            new.gpu.dxil = x;
        }
        if let Some(t) = &self.stop_timeout {
            new.stop_timeout_secs =
                t.trim().parse().with_context(|| format!("stop timeout {t:?}: seconds"))?;
        }
        if let Some(s) = &self.share {
            new.share = parse_share(s)?;
        }
        for kv in &self.env {
            let (k, v) = kv.split_once('=').context("--env takes KEY=VALUE")?;
            if v.is_empty() {
                new.env.remove(k);
            } else {
                new.env.insert(k.to_string(), v.to_string());
            }
        }
        *cfg = new;
        Ok(())
    }
}

/// What `--share` takes for a share: "none", "PATH" or "PATH:ro".
pub fn share_text(s: Option<&ShareSettings>) -> String {
    match s {
        None => "none".into(),
        Some(s) => format!("{}{}", s.path.display(), if s.readonly { ":ro" } else { "" }),
    }
}

/// "none" or blank -> no share; "PATH", "PATH:rw" or "PATH:ro" (`~/` for the
/// home folder) -> that folder, which must exist. Never a folder holding, or
/// inside, lyon's or reims-vgpu's data: Windows would reach its own disk
/// image, or a macOS VM's.
pub fn parse_share(s: &str) -> Result<Option<ShareSettings>> {
    let s = s.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let (path, readonly) = match s.rsplit_once(':') {
        Some((p, "ro")) => (p, true),
        Some((p, "rw")) => (p, false),
        _ => (s, false),
    };
    let home = paths::home()?;
    let path = match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if path == "~" => home.clone(),
        None => PathBuf::from(path),
    };
    if !path.is_absolute() {
        bail!("share {}: give the folder's full path", path.display());
    }
    let path = fs::canonicalize(&path)
        .with_context(|| format!("share {}: no such folder", path.display()))?;
    if !path.is_dir() {
        bail!("share {}: not a folder", path.display());
    }
    let data = paths::Paths::new()?.data;
    for keep in [data, home.join(".local/share/reims-ctl")] {
        let keep = fs::canonicalize(&keep).unwrap_or(keep);
        if overlaps(&path, &keep) {
            bail!(
                "share {}: it would give Windows {} (VM disks); share a folder apart from it",
                path.display(),
                keep.display()
            );
        }
    }
    Ok(Some(ShareSettings { path, readonly }))
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// "16G" for whole GiB, else "1536M".
pub fn size_label(mib: u64) -> String {
    if mib.is_multiple_of(1024) { format!("{}G", mib / 1024) } else { format!("{mib}M") }
}

/// What `--refresh` takes for a rate: "auto" or Hz.
pub fn refresh_text(mhz: u32) -> String {
    match mhz {
        0 => "auto".into(),
        m if m % 1000 == 0 => (m / 1000).to_string(),
        m => format!("{}", m as f64 / 1000.0),
    }
}

pub fn host_cpus() -> u32 {
    std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(4)
}

pub fn default_user() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".into())
}

/// Windows account names: up to 20 characters, none of `"/\[]:;|=,+*?<>@`.
pub fn check_windows_user(user: &str) -> Result<()> {
    let bad = |c: char| "\"/\\[]:;|=,+*?<>@".contains(c) || c.is_control();
    if user.is_empty() || user.len() > 20 || user.chars().any(bad) || user.trim() != user {
        bail!("{user:?} cannot be a Windows account name; pick another user name");
    }
    Ok(())
}

/// The edition's installer in ~/Downloads, if there is exactly one.
pub fn find_installer(edition: Edition) -> Result<PathBuf> {
    let dl = paths::home()?.join("Downloads");
    let mut found: Vec<PathBuf> = fs::read_dir(&dl)
        .with_context(|| format!("reading {}", dl.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            edition.iso_name_matches(&n)
        })
        .collect();
    found.sort();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => bail!("no {} in {}; name the installer's path", edition.media(), dl.display()),
        _ => bail!("several ISOs in {} could be the {}; name the installer's path", dl.display(), edition.media()),
    }
}

fn expand_tilde(p: &str) -> Result<String> {
    Ok(match p.strip_prefix("~/") {
        Some(rest) => paths::home()?.join(rest).to_string_lossy().into_owned(),
        None => p.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AudioSettings, DisplaySettings, GpuSettings, InstallState};

    fn cfg() -> VmConfig {
        VmConfig {
            name: "t".into(),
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
        }
    }

    #[test]
    fn a_change_of_every_field_as_it_is_changes_nothing() {
        let c = cfg();
        let mut d = c.clone();
        Change::of(&c).apply(&mut d).unwrap();
        assert_eq!(toml::to_string(&c).unwrap(), toml::to_string(&d).unwrap());
    }

    #[test]
    fn a_bad_field_leaves_the_settings_as_they_were() {
        let mut c = cfg();
        let change = Change {
            cpus: Some("6".into()),
            resolution: Some("wide".into()),
            ..Default::default()
        };
        assert!(change.apply(&mut c).is_err());
        assert_eq!(c.cpus, 4);
        let change = Change { memory: Some("12G".into()), refresh: Some("60".into()), ..Default::default() };
        change.apply(&mut c).unwrap();
        assert_eq!((c.memory_mib, c.display.refresh_mhz), (12288, 60000));
    }

    #[test]
    fn since_keeps_what_differs() {
        let was = Change::of(&cfg());
        assert!(was.since(&was).is_empty());
        let mut now = was.clone();
        now.cpus = Some("6".into());
        now.venus = Some(false);
        let d = now.since(&was);
        assert_eq!(d, Change { cpus: Some("6".into()), venus: Some(false), ..Default::default() });
    }

    #[test]
    fn shares() {
        let dir = std::env::temp_dir().join(format!("lyon-share-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let s = parse_share(&format!("{}:ro", dir.display())).unwrap().unwrap();
        assert!(s.readonly && s.path == fs::canonicalize(&dir).unwrap());
        assert_eq!(parse_share(&share_text(Some(&s))).unwrap(), Some(s));
        assert!(!parse_share(&dir.display().to_string()).unwrap().unwrap().readonly);
        assert_eq!(parse_share("none").unwrap(), None);
        assert!(parse_share("/no/such/folder").is_err());
        assert!(parse_share("relative/path").is_err());
        assert!(parse_share("/").is_err(), "holds lyon's data");
        assert!(parse_share("~").is_err(), "holds lyon's data");
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn labels() {
        assert_eq!(size_label(16384), "16G");
        assert_eq!(size_label(1536), "1536M");
        assert_eq!(refresh_text(0), "auto");
        assert_eq!(refresh_text(120000), "120");
        assert_eq!(refresh_text(59940), "59.94");
    }
}
