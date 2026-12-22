//! Guest drivers lyon-ctl puts on a VM's setup media: Red Hat's virtio-win
//! drivers and UTM's viogpu3d. The shared folder's (virtio-win's viofs and
//! WinFsp) go in with guest-tools, for a VM that has one. Both are downloaded once into `installers/`,
//! checked against pinned hashes, and every kernel driver's catalog must be
//! signed by Microsoft, because the guest runs without test signing.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::paths::Paths;
use crate::say;

struct Download {
    url: &'static str,
    file: &'static str,
    sha256: &'static str,
}

const VIRTIO_WIN: Download = Download {
    url: "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/archive-virtio/virtio-win-0.1.302-1/virtio-win-0.1.302.iso",
    file: "virtio-win-0.1.302.iso",
    sha256: "303f7ae40dad495d6ae474fdc571df58958a4dbc5c37a522d80f9a203867949d",
};

const VIOGPU3D: Download = Download {
    url: "https://github.com/utmapp/viogpu-wddm/releases/download/v0.6/viogpu3d-x64-signed.zip",
    file: "viogpu3d-0.6-x64-signed.zip",
    sha256: "0e7aa5d17daeba5a8c2d0859c2651e8146fefe358680ca4686a747ae8afdb717",
};

/// WinFsp, the file system layer virtio-win's `virtiofs.exe` mounts the
/// shared folder through (its kernel driver is Microsoft-signed). Hash as
/// GitHub publishes it for the release.
const WINFSP: Download = Download {
    url: "https://github.com/winfsp/winfsp/releases/download/v2.2/winfsp-2.2.26323.msi",
    file: "winfsp-2.2.26323.msi",
    sha256: "36ce01f9eedbbe6842b7fb4bedc79d7d4f71983e8aceb6877b46a07b331c7e19",
};

/// The shared folder's driver and service come from the release before: from
/// 0.1.302's zero-copy reads on, the driver locks a read's buffer from
/// whatever process its completion DPC runs in, and large reads fail with
/// STATUS_IN_PAGE_ERROR (half of 1 GiB reads here; fixed upstream by
/// kvm-guest-drivers-windows 53579773, 2026-10-26, in no release yet).
/// 0.1.302's driver takes no request from 0.1.285's service (the control
/// codes changed), so both come from 0.1.285. All three files carry
/// Microsoft's signature (checked in Windows with Get-AuthenticodeSignature).
const VIRTIO_WIN_FS: Download = Download {
    url: "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/archive-virtio/virtio-win-0.1.285-1/virtio-win-0.1.285.iso",
    file: "virtio-win-0.1.285.iso",
    sha256: "e14cf2b94492c3e925f0070ba7fdfedeb2048c91eea9c5a5afb30232a3976331",
};

/// virtio-win drivers Windows Setup loads from `$WinPEDriver$`: the disk
/// (virtio-blk), the network, the serial port the guest agent talks on,
/// and the entropy source.
pub const WINPE_DRIVERS: &[&str] = &["viostor", "NetKVM", "vioserial", "viorng"];

const MICROSOFT_SIGNER: &str = "CN=Microsoft Windows Hardware Compatibility Publisher";

pub struct GuestDrivers {
    /// `<name>` -> folder holding its .inf/.sys/.cat for Windows 11 x64.
    pub winpe: Vec<(String, PathBuf)>,
    pub guest_agent_msi: PathBuf,
    /// The viogpu3d package folder (viogpu3d.inf and friends).
    pub viogpu3d: PathBuf,
    /// The FIFO pacing layer's folder, if install-host.sh built it.
    pub vk_pacing: Option<PathBuf>,
}

/// What Windows needs for the shared folder.
pub struct VirtiofsFiles {
    /// viofs.inf/.sys/.cat (the driver) and virtiofs.exe (its service).
    pub viofs: PathBuf,
    pub winfsp_msi: PathBuf,
}

pub const VIOFS_FILES: &[&str] = &["viofs.inf", "viofs.sys", "viofs.cat", "virtiofs.exe"];

/// The shared folder's guest files: downloaded, unpacked and checked as
/// `guest_drivers` does. Fetched only for a VM with a share: the ISO they
/// come from is 790 MB.
pub fn virtiofs_files(paths: &Paths) -> Result<VirtiofsFiles> {
    let dir = paths.installers();
    fs::create_dir_all(&dir)?;
    let iso = fetch(&dir, &VIRTIO_WIN_FS)?;
    let viofs = dir.join("virtio-win-0.1.285/viofs/w11/amd64");
    if VIOFS_FILES.iter().any(|f| !viofs.join(f).exists()) {
        say!("Unpacking the virtio-win shared folder driver…");
        let status = Command::new("7z")
            .arg("x")
            .arg("-y")
            .arg(format!("-o{}", dir.join("virtio-win-0.1.285").display()))
            .arg(&iso)
            .args(VIOFS_FILES.iter().map(|f| format!("viofs/w11/amd64/{f}")))
            .stdout(std::process::Stdio::null())
            .stderr(crate::report::child_output())
            .status()
            .context("running 7z (install 7zip)")?;
        if !status.success() {
            bail!("7z could not unpack {}", iso.display());
        }
    }
    check_microsoft_signed(&viofs)?;
    Ok(VirtiofsFiles { viofs, winfsp_msi: fetch(&dir, &WINFSP)? })
}

/// Downloads and unpacks what is missing, verifies all of it, and returns
/// where each piece is.
pub fn guest_drivers(paths: &Paths) -> Result<GuestDrivers> {
    let dir = paths.installers();
    fs::create_dir_all(&dir)?;

    let iso = fetch(&dir, &VIRTIO_WIN)?;
    let vw = dir.join("virtio-win-0.1.302");
    let mut wanted: Vec<String> = WINPE_DRIVERS.iter().map(|d| format!("{d}/w11/amd64")).collect();
    wanted.push("guest-agent/qemu-ga-x86_64.msi".into());
    if wanted.iter().any(|w| !vw.join(w).exists()) {
        say!("Unpacking virtio-win drivers…");
        let status = Command::new("7z")
            .arg("x")
            .arg("-y")
            .arg(format!("-o{}", vw.display()))
            .arg(&iso)
            .args(&wanted)
            .stdout(std::process::Stdio::null())
            .stderr(crate::report::child_output())
            .status()
            .context("running 7z (install 7zip)")?;
        if !status.success() {
            bail!("7z could not unpack {}", iso.display());
        }
    }

    let zip = fetch(&dir, &VIOGPU3D)?;
    let gpu_root = dir.join("viogpu3d-0.6-x64");
    let viogpu3d = gpu_root.join("drivers/viogpu3d");
    if !viogpu3d.join("viogpu3d.inf").exists() {
        say!("Unpacking viogpu3d…");
        let status = Command::new("7z")
            .arg("x")
            .arg("-y")
            .arg(format!("-o{}", gpu_root.display()))
            .arg(&zip)
            .stdout(std::process::Stdio::null())
            .stderr(crate::report::child_output())
            .status()
            .context("running 7z")?;
        if !status.success() {
            bail!("7z could not unpack {}", zip.display());
        }
    }

    let mut winpe = Vec::new();
    for d in WINPE_DRIVERS {
        let folder = vw.join(d).join("w11/amd64");
        check_microsoft_signed(&folder)?;
        winpe.push((d.to_string(), folder));
    }
    check_microsoft_signed(&viogpu3d)?;

    Ok(GuestDrivers {
        winpe,
        guest_agent_msi: vw.join("guest-agent/qemu-ga-x86_64.msi"),
        viogpu3d,
        vk_pacing: vk_pacing_files(paths).map(|_| paths.guest_vk_pacing()),
    })
}

/// The FIFO pacing layer's files, (name, path) each, when all are there.
pub fn vk_pacing_files(paths: &Paths) -> Option<Vec<(&'static str, PathBuf)>> {
    let dir = paths.guest_vk_pacing();
    let files: Vec<_> = VK_PACING_FILES.iter().map(|f| (*f, dir.join(f))).collect();
    files.iter().all(|(_, p)| p.is_file()).then_some(files)
}

pub const VK_PACING_FILES: &[&str] =
    &["lyon_vk_pacing.dll", "VK_LAYER_LYON_fifo_pacing.json", "install.ps1"];

fn fetch(dir: &Path, d: &Download) -> Result<PathBuf> {
    let path = dir.join(d.file);
    if path.exists() {
        if sha256_file(&path)? == d.sha256 {
            return Ok(path);
        }
        bail!(
            "{} does not match its pinned hash; delete it to download it again",
            path.display()
        );
    }
    say!("Downloading {}…", d.url);
    let part = dir.join(format!("{}.part", d.file));
    let progress = if crate::report::quiet() { "-sS" } else { "--progress-bar" };
    let status = Command::new("curl")
        .args(["-fL", progress, "--retry", "3", "-C", "-", "-o"])
        .arg(&part)
        .arg(d.url)
        .stdout(crate::report::child_output())
        .stderr(crate::report::child_output())
        .status()
        .context("running curl")?;
    if !status.success() {
        bail!("downloading {} failed", d.url);
    }
    let got = sha256_file(&part)?;
    if got != d.sha256 {
        let _ = fs::remove_file(&part);
        bail!("{}: hash {got} is not the pinned {}", d.url, d.sha256);
    }
    fs::rename(&part, &path)?;
    Ok(path)
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Every `.cat` in `folder` must carry Microsoft's hardware signature, so the
/// guest loads the drivers with Secure Boot on and test signing off.
fn check_microsoft_signed(folder: &Path) -> Result<()> {
    let mut cats = 0;
    for entry in fs::read_dir(folder).with_context(|| format!("reading {}", folder.display()))? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref()
            != Some("cat")
        {
            continue;
        }
        cats += 1;
        let out = Command::new("openssl")
            .args(["pkcs7", "-inform", "DER", "-print_certs", "-noout", "-in"])
            .arg(&path)
            .output()
            .context("running openssl")?;
        let text = String::from_utf8_lossy(&out.stdout);
        if !text.lines().any(|l| l.starts_with("subject") && l.contains(MICROSOFT_SIGNER)) {
            bail!(
                "{} is not signed by Microsoft; Windows would only load it in test mode",
                path.display()
            );
        }
    }
    if cats == 0 {
        bail!("{}: no driver catalog (.cat) found", folder.display());
    }
    Ok(())
}

pub fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}
