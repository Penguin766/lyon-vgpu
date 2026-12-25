//! Creating, starting and stopping VMs.

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::assets;
use crate::edition::Edition;
use crate::config::{
    AudioSettings, DisplayKind, DisplaySettings, GpuSettings, InstallState, VmConfig,
    refresh_label,
};
use crate::paths::{Paths, check_vm_name};
use crate::report::child_output;
use crate::say;
use crate::qmp::{GuestAgent, Qmp};
use crate::unattend::{self, SetupOptions};

const OVMF_CODE: &str = "/usr/share/edk2/x64/OVMF_CODE.secboot.4m.fd";
const OVMF_VARS_BLANK: &str = "/usr/share/edk2/x64/OVMF_VARS.4m.fd";
const VARS_TEMPLATE: &str = "OVMF_VARS.secboot-ms.4m.fd";

/// A qcow2 smaller than this has never been written by Windows Setup.
const EMPTY_DISK_BYTES: u64 = 16 << 20;

pub struct CreateOptions {
    pub name: String,
    pub iso: PathBuf,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_gib: u64,
    pub resolution: String,
    pub refresh_mhz: u32,
    pub user: String,
    pub password: String,
    pub locale: String,
    pub keyboard: String,
    pub edition: Edition,
    pub gpu_driver: bool,
}

pub fn create(paths: &Paths, o: &CreateOptions) -> Result<()> {
    check_vm_name(&o.name)?;
    crate::config::parse_resolution(&o.resolution)?;
    let dir = paths.vm_dir(&o.name);
    if dir.exists() {
        bail!("{} already exists; pick another name", dir.display());
    }
    let iso = o
        .iso
        .canonicalize()
        .with_context(|| format!("installer {}", o.iso.display()))?;
    for tool in ["xorriso", "7z", "openssl", "curl", "swtpm"] {
        which(tool).with_context(|| format!("{tool} is needed; install it first"))?;
    }
    crate::edition::check_installer(&iso, o.edition)?;
    check_host_stack(paths)?;

    let drivers = assets::guest_drivers(paths)?;
    let vars = secure_boot_vars_template(paths)?;

    fs::create_dir_all(paths.vms())?;
    fs::create_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    // From here on the folder is ours and holds nothing else: clean it up
    // if creating fails half-way.
    let result = (|| -> Result<VmConfig> {
        fs::create_dir(dir.join("tpm"))?;
        fs::set_permissions(dir.join("tpm"), fs::Permissions::from_mode(0o700))?;
        fs::create_dir(dir.join("logs"))?;
        fs::copy(OVMF_CODE, dir.join("OVMF_CODE.fd"))?;
        fs::copy(&vars, dir.join("OVMF_VARS.fd"))?;

        let status = Command::new(paths.qemu_img())
            .args(["create", "-q", "-f", "qcow2", "-o", "cluster_size=64k"])
            .arg(dir.join("disk.qcow2"))
            .arg(format!("{}G", o.disk_gib))
            .stdout(child_output())
            .stderr(child_output())
            .status()?;
        if !status.success() {
            bail!("qemu-img could not create the disk");
        }

        let tz = unattend::windows_time_zone();
        let setup = unattend::build_setup_media(
            &dir,
            &drivers,
            &SetupOptions {
                computer_name: &o.name,
                user: &o.user,
                password: &o.password,
                locale: &o.locale,
                keyboard: &o.keyboard,
                time_zone: tz,
                edition: o.edition,
                install_gpu_driver: o.gpu_driver,
            },
        )?;

        let cfg = VmConfig {
            name: o.name.clone(),
            cpus: o.cpus,
            memory_mib: o.memory_mib,
            disk: "disk.qcow2".into(),
            install: InstallState::Pending,
            installer: Some(iso.clone()),
            setup_media: Some(setup),
            mac: random_mac()?,
            stop_timeout_secs: 120,
            display: DisplaySettings {
                kind: DisplayKind::Lyon,
                resolution: o.resolution.clone(),
                refresh_mhz: o.refresh_mhz,
                borderless: false,
                clipboard: true,
            },
            gpu: GpuSettings { neptune: true, venus: true, hostmem_mib: 8192, dxil: true },
            audio: AudioSettings { enabled: true, backend: "pipewire".into() },
            share: None,
            env: Default::default(),
        };
        cfg.save(&dir)?;
        Ok(cfg)
    })();

    match result {
        Ok(cfg) => {
            say!("Created VM {} in {}", cfg.name, dir.display());
            say!(
                "  {} vCPUs, {} GiB memory, {} GiB disk, {} at {}",
                cfg.cpus,
                cfg.memory_mib / 1024,
                o.disk_gib,
                cfg.display.resolution,
                refresh_label(cfg.display.refresh_mhz)
            );
            say!(
                "  Windows 11 {} for user {:?}{}",
                o.edition.label(),
                o.user,
                if o.password.is_empty() { " (no password)" } else { "" }
            );
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&dir);
            Err(e)
        }
    }
}

/// OVMF variables with Secure Boot on: our own platform key, Microsoft's KEK
/// and db (2011 and 2023 CAs), made once with Red Hat's virt-firmware.
fn secure_boot_vars_template(paths: &Paths) -> Result<PathBuf> {
    let out = paths.firmware().join(VARS_TEMPLATE);
    if out.exists() {
        return Ok(out);
    }
    fs::create_dir_all(paths.firmware())?;
    let tool = paths.tools_bin().join("virt-fw-vars");
    if !tool.exists() {
        bail!(
            "{} is missing; run scripts/install-host.sh, which installs virt-firmware",
            tool.display()
        );
    }
    let status = Command::new(&tool)
        .args(["--input", OVMF_VARS_BLANK, "--output"])
        .arg(&out)
        .args(["--enroll-generate", "lyon-vgpu platform key"])
        .args(["--microsoft-kek", "all", "--microsoft-db", "all", "--secure-boot"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        let _ = fs::remove_file(&out);
        bail!("virt-fw-vars could not enroll the Secure Boot keys");
    }
    Ok(out)
}

fn random_mac() -> Result<String> {
    let mut b = [0u8; 3];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(format!("52:54:00:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2]))
}

/// The system's virtiofsd: distributions put it outside PATH.
pub fn virtiofsd_binary() -> Option<PathBuf> {
    which("virtiofsd").ok().or_else(|| {
        ["/usr/lib/virtiofsd", "/usr/libexec/virtiofsd", "/usr/lib/qemu/virtiofsd"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
    })
}

fn which(tool: &str) -> Result<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|d| d.join(tool))
        .find(|p| p.is_file())
        .with_context(|| format!("{tool} not found in PATH"))
}

pub fn check_host_stack(paths: &Paths) -> Result<()> {
    for p in [
        paths.qemu(),
        paths.qemu_img(),
        paths.host_lib().join("libvirglrenderer.so.1"),
        paths.host_lib().join("libdxvk_d3d11.so"),
        paths.host_lib().join("libvkd3d-proton-d3d12.so"),
    ] {
        if !p.exists() {
            bail!("{} is missing; run scripts/install-host.sh", p.display());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Running VMs

struct Runtime {
    dir: PathBuf,
}

impl Runtime {
    fn new(paths: &Paths, name: &str) -> Self {
        Self { dir: paths.vm_runtime(name) }
    }
    fn qmp(&self) -> PathBuf {
        self.dir.join("qmp.sock")
    }
    fn qga(&self) -> PathBuf {
        self.dir.join("qga.sock")
    }
    fn swtpm(&self) -> PathBuf {
        self.dir.join("swtpm.sock")
    }
    fn qemu_pid(&self) -> PathBuf {
        self.dir.join("qemu.pid")
    }
    fn swtpm_pid(&self) -> PathBuf {
        self.dir.join("swtpm.pid")
    }
    fn virtiofs(&self) -> PathBuf {
        self.dir.join("virtiofs.sock")
    }
    fn virtiofsd_pid(&self) -> PathBuf {
        self.dir.join("virtiofsd.pid")
    }
    /// The refresh rate the running VM's display was given, in mHz.
    fn refresh(&self) -> PathBuf {
        self.dir.join("refresh_mhz")
    }
    fn running_refresh(&self) -> Option<u32> {
        fs::read_to_string(self.refresh()).ok()?.trim().parse().ok()
    }
}

/// The refresh rate a start gives the guest's display, in mHz, and where it
/// comes from. With `auto`, the host screen's current mode, from
/// `lyon-view --probe` (the screen SDL opens windows on). viogpu3d reads the
/// rate from the EDID only when its driver starts; lyon-view then offers the
/// rate of the screen its window is on, which Windows takes at its next
/// start.
fn refresh_for(cfg: &VmConfig) -> (u32, String) {
    if cfg.display.refresh_mhz != 0 {
        return (cfg.display.refresh_mhz, "set".into());
    }
    if cfg.display.kind != DisplayKind::Lyon {
        return (60_000, "no lyon window to follow".into());
    }
    let probed = Command::new(viewer_binary())
        .arg("--probe")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .find_map(|w| w.strip_prefix("refresh_mhz=")?.parse::<u32>().ok())
        })
        .filter(|mhz| (24_000..=500_000).contains(mhz));
    match probed {
        Some(mhz) => (mhz, "the host screen's".into()),
        None => (60_000, "no host screen found".into()),
    }
}

/// The QEMU of this VM, if it runs: the pid file's process, and only if its
/// command line names this VM's folder (pids get reused).
pub fn running_pid(paths: &Paths, name: &str) -> Option<i32> {
    let rt = Runtime::new(paths, name);
    let pid: i32 = fs::read_to_string(rt.qemu_pid()).ok()?.trim().parse().ok()?;
    let cmdline = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let needle = paths.vm_dir(name);
    let needle = needle.to_string_lossy();
    String::from_utf8_lossy(&cmdline).contains(needle.as_ref()).then_some(pid)
}

fn disk_is_empty(paths: &Paths, dir: &Path, cfg: &VmConfig) -> Result<bool> {
    let out = Command::new(paths.qemu_img())
        .args(["info", "-U", "--output=json"])
        .arg(dir.join(&cfg.disk))
        .output()?;
    if !out.status.success() {
        bail!("qemu-img info failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let info: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    Ok(info["actual-size"].as_u64().unwrap_or(u64::MAX) < EMPTY_DISK_BYTES)
}

/// The environment and arguments QEMU runs with.
pub type Invocation = (Vec<(String, String)>, Vec<String>);

pub fn qemu_invocation(paths: &Paths, cfg: &VmConfig) -> Result<Invocation> {
    let dir = paths.vm_dir(&cfg.name);
    let rt = Runtime::new(paths, &cfg.name);
    let lib = paths.host_lib();
    let d = |p: &Path| p.to_string_lossy().into_owned();
    let (w, h) = cfg.resolution()?;

    let mut env = vec![
        ("NPT_D3D11_LIBRARY_PATH".into(), d(&lib.join("libdxvk_d3d11.so"))),
        ("NPT_DXGI_LIBRARY_PATH".into(), d(&lib.join("libdxvk_dxgi.so"))),
        ("NPT_D3D12_LIBRARY_PATH".into(), d(&lib.join("libvkd3d-proton-d3d12.so"))),
        // viogpu3d maps every blob cached, so Venus must not offer
        // write-combined system memory as mappable: in the guest it is
        // coherent in neither direction (patches/virglrenderer/0001).
        ("VKR_DEBUG".into(), "cached_maps".into()),
        // Every render-server process would open (and truncate) the same
        // log file, writing over the others: DXVK and vkd3d-proton log to
        // stderr only, which is qemu.log, opened for appending.
        ("DXVK_LOG_PATH".into(), "none".into()),
        // Shader caches in the VM's folder: vkd3d-proton's would otherwise
        // land in the working folder of whatever started QEMU, and DXVK's
        // in ~/.cache/dxvk, shared and kept after the VM is deleted.
        ("VKD3D_SHADER_CACHE_PATH".into(), d(&dir.join("cache"))),
        ("DXVK_SHADER_CACHE_PATH".into(), d(&dir.join("cache"))),
        ("DXVK_LOG_LEVEL".into(), "warn".into()),
        // The guest's GPU work at low global priority (host/vk-priority),
        // so lyon-view's few hundred microseconds a frame don't queue
        // behind a game's frames. Only the render servers create Vulkan
        // devices; lyon-view starts apart and keeps normal priority.
        ("VK_ADD_IMPLICIT_LAYER_PATH".into(), d(&paths.vk_layers())),
        // D3D12 shader model 6: the DXIL bit of the Neptune capset, set or
        // cleared on what the host works out (patches/virglrenderer/0003).
        // QEMU fills the capset once, at start.
        ("NPT_CAPSET_DXIL".into(), if cfg.gpu.dxil { "1" } else { "0" }.into()),
        // D3D12 GPU timestamps at the rate the guest believes: its runtime
        // takes the frequency from viogpu3d, which reports Windows'
        // performance counter, 10 MHz (QPC's fixed rate since Windows 10
        // 1607; there is no HPET to change it), while the host GPU counts
        // at its own (100 MHz on RDNA). vkd3d-proton converts them
        // (patches/vkd3d-proton/0002); DXVK reports its own frequency.
        ("VKD3D_TIMESTAMP_FREQUENCY".into(), "10000000".into()),
    ];
    for (k, v) in &cfg.env {
        env.retain(|(ek, _)| ek != k);
        env.push((k.clone(), v.clone()));
    }

    let mut a: Vec<String> = Vec::new();
    let mut arg = |s: &str| a.push(s.to_string());
    let mem = cfg.memory_mib;

    for s in [
        "-name".to_string(), format!("{},process=lyon-{}", cfg.name, cfg.name),
        "-nodefaults".into(), "-no-user-config".into(),
        "-machine".into(), "q35,accel=kvm,smm=on,hpet=off,memory-backend=ram".into(),
        // Blob resources reach the GPU through udmabuf, which needs memfd RAM.
        "-object".into(), format!("memory-backend-memfd,id=ram,size={mem}M,share=on"),
        "-m".into(), format!("{mem}M"),
        "-cpu".into(), concat!(
            "host,topoext=on,hv-relaxed,hv-vapic,hv-spinlocks=0x1fff,hv-vpindex,",
            "hv-runtime,hv-synic,hv-stimer,hv-stimer-direct,hv-time,hv-frequencies,",
            "hv-tlbflush,hv-ipi,hv-reset"
        ).into(),
        "-smp".into(), format!("{},sockets=1,cores={},threads=1", cfg.cpus, cfg.cpus),
        "-rtc".into(), "base=localtime,driftfix=slew".into(),
        "-global".into(), "kvm-pit.lost_tick_policy=discard".into(),
        // No S3/S4: a guest asleep or hibernated is a guest whose disk is not
        // consistent when the host goes away.
        "-global".into(), "ICH9-LPC.disable_s3=1".into(),
        "-global".into(), "ICH9-LPC.disable_s4=1".into(),
        "-global".into(), "driver=cfi.pflash01,property=secure,value=on".into(),
        "-drive".into(), format!("if=pflash,format=raw,unit=0,readonly=on,file={}", d(&dir.join("OVMF_CODE.fd"))),
        "-drive".into(), format!("if=pflash,format=raw,unit=1,file={}", d(&dir.join("OVMF_VARS.fd"))),
        "-chardev".into(), format!("socket,id=chrtpm,path={}", d(&rt.swtpm())),
        "-tpmdev".into(), "emulator,id=tpm0,chardev=chrtpm".into(),
        "-device".into(), "tpm-crb,tpmdev=tpm0".into(),
        // The disk: writeback, not O_DIRECT. On btrfs, O_DIRECT writes of
        // buffers the guest changes in flight fail their checksums later.
        "-blockdev".into(), format!(
            "driver=qcow2,node-name=disk0,discard=unmap,detect-zeroes=unmap,\
             file.driver=file,file.filename={},file.aio=io_uring,file.discard=unmap,\
             cache.direct=off,cache.no-flush=off",
            d(&dir.join(&cfg.disk))),
        "-device".into(), "virtio-blk-pci,drive=disk0,bootindex=0".into(),
        "-netdev".into(), "user,id=net0".into(),
        "-device".into(), format!("virtio-net-pci,netdev=net0,mac={}", cfg.mac),
        "-device".into(), "virtio-rng-pci".into(),
        "-device".into(), "qemu-xhci,id=xhci".into(),
        "-device".into(), "usb-tablet,bus=xhci.0".into(),
        // A relative mouse beside the tablet: lyon-view gives a game in the
        // guest the mouse's motion through it (patches/qemu/0017).
        "-device".into(), "usb-mouse,bus=xhci.0".into(),
        "-device".into(), "virtio-serial-pci".into(),
        "-chardev".into(), format!("socket,id=qga0,path={},server=on,wait=off", d(&rt.qga())),
        "-device".into(), "virtserialport,chardev=qga0,name=org.qemu.guest_agent.0".into(),
        "-device".into(), format!(
            "virtio-vga-gl,neptune={},venus={},blob=on,hostmem={}M,xres={w},yres={h},refresh_rate={}",
            onoff(cfg.gpu.neptune), onoff(cfg.gpu.venus), cfg.gpu.hostmem_mib, cfg.display.refresh_mhz),
        "-display".into(), match cfg.display.kind {
            // Closing the window must not pull the VM's plug: stop it with
            // `lyon-ctl stop`, which shuts Windows down.
            // p2p: no bus; lyon-ctl hands lyon-view a socket with QMP add_client.
            DisplayKind::Lyon => "dbus,p2p=on,gl=on".into(),
            DisplayKind::Gtk => "gtk,gl=on,window-close=off,zoom-to-fit=off".into(),
            DisplayKind::Sdl => "sdl,gl=on,window-close=off".into(),
            DisplayKind::None => "egl-headless".into(),
        },
        "-qmp".into(), format!("unix:{},server=on,wait=off", d(&rt.qmp())),
        "-pidfile".into(), d(&rt.qemu_pid()),
        "-monitor".into(), "none".into(),
        "-serial".into(), "none".into(),
    ] {
        arg(&s);
    }

    if cfg.display.kind == DisplayKind::Lyon {
        // The guest's lyon-agent (guest/lyon-agent) talks to lyon-view on
        // this port: the clipboard, and whether a game holds the pointer.
        // QEMU hands it to lyon-view over its D-Bus display
        // (/org/qemu/Display1/Chardev_lyonagent).
        for s in [
            "-chardev".to_string(), "dbus,id=lyonagent,name=org.lyonvgpu.agent".into(),
            "-device".into(), "virtserialport,chardev=lyonagent,name=org.lyonvgpu.agent.0".into(),
        ] {
            arg(&s);
        }
    }

    if cfg.audio.enabled {
        for s in [
            "-audiodev".to_string(), format!("{},id=snd0", cfg.audio.backend),
            "-device".into(), "ich9-intel-hda".into(),
            "-device".into(), "hda-output,audiodev=snd0".into(),
        ] {
            arg(&s);
        }
    }

    // The shared folder: virtiofsd, started beside QEMU (start_virtiofsd),
    // serves it on this socket; vhost-user needs RAM QEMU shares, which the
    // memfd backend is. Last of the PCI devices: QEMU numbers slots in
    // order, and one put before the others would move them, which Windows
    // takes as new hardware.
    if cfg.share.is_some() {
        for s in [
            "-chardev".to_string(), format!("socket,id=fs0,path={}", d(&rt.virtiofs())),
            "-device".into(), "vhost-user-fs-pci,chardev=fs0,tag=lyon,queue-size=1024".into(),
        ] {
            arg(&s);
        }
    }

    // Install media: the Windows ISO boots after the (still empty) disk.
    if let Some(iso) = &cfg.installer {
        for s in [
            "-drive".to_string(), format!("if=none,id=installer-drv,media=cdrom,readonly=on,file={}", d(iso)),
            "-device".into(), "ide-cd,id=installer,drive=installer-drv,bus=ide.0,bootindex=1".into(),
        ] {
            arg(&s);
        }
    }
    if let Some(setup) = &cfg.setup_media {
        for s in [
            "-drive".to_string(), format!("if=none,id=setup-drv,media=cdrom,readonly=on,file={}", d(&dir.join(setup))),
            "-device".into(), "ide-cd,id=setup,drive=setup-drv,bus=ide.1".into(),
        ] {
            arg(&s);
        }
    }
    Ok((env, a))
}

fn onoff(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

pub struct StartOptions {
    /// Stay until Windows setup has finished (when it has not yet).
    pub wait_for_install: bool,
}

pub fn start(paths: &Paths, name: &str, o: &StartOptions) -> Result<()> {
    let dir = paths.vm_dir(name);
    let mut cfg = VmConfig::load(&dir)?;
    if let Some(pid) = running_pid(paths, name) {
        if cfg.install != InstallState::Installed && o.wait_for_install {
            say!("{name} is already running (QEMU pid {pid}); waiting for Windows setup");
            let rt = Runtime::new(paths, name);
            let proc_dir = PathBuf::from(format!("/proc/{pid}"));
            return wait_for_install(paths, &mut cfg, &rt, &mut || {
                (!proc_dir.exists()).then(|| "it stopped".to_string())
            });
        }
        bail!("{name} is already running (QEMU pid {pid})");
    }
    check_host_stack(paths)?;
    if let Some(iso) = &cfg.installer
        && !iso.exists()
    {
        bail!("installer {} is gone; `lyon-ctl set {name} --installer PATH`", iso.display());
    }
    check_device("/dev/kvm")?;
    check_device("/dev/udmabuf")?;

    let empty_disk = cfg.install != InstallState::Installed && disk_is_empty(paths, &dir, &cfg)?;
    if !empty_disk && cfg.install == InstallState::Pending {
        cfg.install = InstallState::Installing;
        cfg.save(&dir)?;
    }

    let rt = Runtime::new(paths, name);
    fs::create_dir_all(&rt.dir)?;
    fs::set_permissions(&rt.dir, fs::Permissions::from_mode(0o700))?;
    for s in [rt.qmp(), rt.qga(), rt.swtpm(), rt.qemu_pid(), rt.swtpm_pid(), rt.virtiofs(), rt.virtiofsd_pid()] {
        let _ = fs::remove_file(s);
    }

    start_swtpm(&dir, &rt)?;
    let virtiofsd = match &cfg.share {
        Some(share) => Some(start_virtiofsd(&dir, &rt, share)?),
        None => None,
    };
    // virtiofsd serves one QEMU and leaves when it goes; one left waiting
    // for a QEMU that never came would stay.
    let stop_virtiofsd = || {
        if let Some(pid) = virtiofsd {
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    };

    let (refresh, why) = refresh_for(&cfg);
    say!("Display: {} Hz ({why})", refresh as f64 / 1000.0);
    let mut run_cfg = cfg.clone();
    run_cfg.display.refresh_mhz = refresh;
    let (env, args) = qemu_invocation(paths, &run_cfg)?;
    let _ = fs::remove_file(rt.refresh());
    let log_path = dir.join("logs/qemu.log");
    if log_path.exists() {
        let _ = fs::rename(&log_path, dir.join("logs/qemu.prev.log"));
    }
    let log = OpenOptions::new().create(true).append(true).mode(0o600).open(&log_path)?;
    fs::create_dir_all(dir.join("cache"))?;
    let mut cmd = Command::new(paths.qemu());
    // In the VM's folder, so nothing it or a library writes by a relative
    // path ends up wherever lyon-ctl was run.
    cmd.current_dir(&dir)
        .args(&args)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // Detach QEMU from whatever started lyon-ctl: a session of its own, and
    // a second fork so it is no descendant of ours. Closing the terminal,
    // Ctrl-C, or killing lyon-ctl's process tree must never kill the VM.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => Ok(()),
                _ => libc::_exit(0),
            }
        });
    }
    let mut launcher = cmd.spawn().inspect_err(|_| stop_virtiofsd()).context("starting QEMU")?;
    launcher.wait()?;

    let (mut qmp, pid) = wait_for_qmp(&rt, &log_path).inspect_err(|_| stop_virtiofsd())?;
    if let Some(share) = &cfg.share {
        say!(
            "Shared folder: {} as Z:{}",
            share.path.display(),
            if share.readonly { " (read-only)" } else { "" }
        );
    }
    fs::write(rt.refresh(), refresh.to_string())?;
    say!("Started {name} (QEMU pid {pid})");
    if cfg.display.kind == DisplayKind::Lyon
        && let Err(e) = open_viewer(paths, &cfg, &rt, &mut qmp, None)
    {
        say!("The window did not open: {e:#}");
        say!("{name} runs on; `lyon-ctl view {name}` tries again");
    }
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    let mut exited = || (!proc_dir.exists()).then(|| "it stopped".to_string());

    if empty_disk {
        say!("Booting the Windows installer…");
        press_through_boot_prompt(&mut qmp, &mut exited);
        if cfg.install == InstallState::Pending {
            cfg.install = InstallState::Installing;
            cfg.save(&dir)?;
        }
    }
    // QMP takes one client at a time: let go of it, so `stop` and others can.
    drop(qmp);

    if cfg.install != InstallState::Installed && o.wait_for_install {
        wait_for_install(paths, &mut cfg, &rt, &mut exited)?;
    }
    Ok(())
}

fn check_device(path: &str) -> Result<()> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map(drop)
        .with_context(|| format!("cannot open {path}; are you in the kvm group?"))
}

fn start_swtpm(dir: &Path, rt: &Runtime) -> Result<()> {
    let status = Command::new("swtpm")
        .args(["socket", "--tpm2", "--daemon", "--terminate"])
        .arg("--tpmstate")
        .arg(format!("dir={},mode=0600", dir.join("tpm").display()))
        .arg("--ctrl")
        .arg(format!("type=unixio,path={},mode=0600", rt.swtpm().display()))
        .arg("--pid")
        .arg(format!("file={}", rt.swtpm_pid().display()))
        .arg("--log")
        .arg(format!("file={},level=1", dir.join("logs/swtpm.log").display()))
        .stdout(child_output())
        .stderr(child_output())
        .status()
        .context("starting swtpm")?;
    if !status.success() {
        bail!("swtpm failed to start; see {}", dir.join("logs/swtpm.log").display());
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while !rt.swtpm().exists() {
        if Instant::now() > deadline {
            bail!("swtpm did not open its socket");
        }
        sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Starts the system's virtiofsd for `share`, as the user, detached like
/// QEMU, and waits for its socket. Returns its pid. It runs in a user
/// namespace of its own (`--sandbox namespace`, no root needed) and leaves
/// when QEMU closes the connection.
fn start_virtiofsd(dir: &Path, rt: &Runtime, share: &crate::config::ShareSettings) -> Result<i32> {
    let bin = virtiofsd_binary().context("virtiofsd is not installed (the share needs it)")?;
    if !share.path.is_dir() {
        bail!("the shared folder {} is gone; `lyon-ctl set NAME --share none` or another", share.path.display());
    }
    let log_path = dir.join("logs/virtiofsd.log");
    let log = OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&log_path)?;
    let mut cmd = Command::new(bin);
    cmd.arg("--socket-path")
        .arg(rt.virtiofs())
        .arg("--shared-dir")
        .arg(&share.path)
        .args(["--sandbox", "namespace", "--cache", "auto", "--inode-file-handles=never"])
        .args(["--log-level", "warn"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    if share.readonly {
        cmd.arg("--readonly");
    }
    let pid_file = rt.virtiofsd_pid();
    // Detached as QEMU is; the grandchild writes its own pid.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => fs::write(&pid_file, libc::getpid().to_string()),
                _ => libc::_exit(0),
            }
        });
    }
    cmd.spawn().context("starting virtiofsd")?.wait()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !rt.virtiofs().exists() {
        if Instant::now() > deadline {
            bail!("virtiofsd did not open its socket; see {}", log_path.display());
        }
        sleep(Duration::from_millis(20));
    }
    fs::read_to_string(rt.virtiofsd_pid())?
        .trim()
        .parse()
        .context("reading virtiofsd's pid")
}

/// The lyon-view binary: beside lyon-ctl's own, else on PATH.
pub fn viewer_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let p = dir.join("lyon-view");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("lyon-view")
}

/// Opens the VM's window: a socket pair, one end given to QEMU's D-Bus
/// display through QMP (`getfd`, `add_client`), the other to lyon-view,
/// which runs detached as QEMU does. One window per VM: lyon-view holds
/// `viewer.lock` in the VM's runtime folder while it is open.
fn open_viewer(
    paths: &Paths,
    cfg: &VmConfig,
    rt: &Runtime,
    qmp: &mut Qmp,
    borderless: Option<bool>,
) -> Result<()> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(rt.dir.join("viewer.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        say!("{}'s window is already open", cfg.name);
        return Ok(());
    }
    let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
    qmp.execute_with_fd("getfd", serde_json::json!({ "fdname": "lyon-view" }), theirs.as_raw_fd())?;
    qmp.execute(
        "add_client",
        serde_json::json!({ "protocol": "@dbus-display", "fdname": "lyon-view" }),
    )?;
    drop(theirs);

    let dir = paths.vm_dir(&cfg.name);
    let log_path = dir.join("logs/viewer.log");
    if log_path.exists() {
        let _ = fs::rename(&log_path, dir.join("logs/viewer.prev.log"));
    }
    let log = OpenOptions::new().create(true).append(true).mode(0o600).open(&log_path)?;
    let mut cmd = Command::new(viewer_binary());
    cmd.arg("--fd").arg("3")
        .arg("--name").arg(&cfg.name)
        .arg("--size").arg(&cfg.display.resolution);
    if let Some(mhz) = rt.running_refresh() {
        cmd.arg("--guest-refresh").arg(mhz.to_string());
        if cfg.display.refresh_mhz == 0 {
            // `auto`: offer Windows the rate of the screen the window is on,
            // and keep a note of it here.
            cmd.arg("--follow-refresh").arg("--refresh-file").arg(rt.refresh());
        }
    }
    if !cfg.display.clipboard {
        cmd.arg("--no-clipboard");
    }
    if borderless.unwrap_or(cfg.display.borderless) {
        cmd.arg("--borderless");
    }
    cmd.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    let (sock, lockfd) = (ours.as_raw_fd(), lock.as_raw_fd());
    unsafe {
        cmd.pre_exec(move || {
            // fd 3: the display socket; fd 4: the lock, held while the window
            // is open. Moved above 10 first, so neither lands on the other,
            // and dup2 clears close-on-exec.
            let s = libc::fcntl(sock, libc::F_DUPFD, 10);
            let l = libc::fcntl(lockfd, libc::F_DUPFD, 10);
            if s < 0 || l < 0 || libc::dup2(s, 3) < 0 || libc::dup2(l, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::close(s);
            libc::close(l);
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => Ok(()),
                _ => libc::_exit(0),
            }
        });
    }
    let mut launcher = cmd.spawn().context("starting lyon-view")?;
    launcher.wait()?;
    say!("Opened {}'s window (log: {})", cfg.name, log_path.display());
    Ok(())
}

/// `lyon-ctl view`: opens a running VM's window again.
pub fn view(paths: &Paths, name: &str, borderless: Option<bool>) -> Result<()> {
    let dir = paths.vm_dir(name);
    let cfg = VmConfig::load(&dir)?;
    if running_pid(paths, name).is_none() {
        bail!("{name} is not running; `lyon-ctl start {name}` starts it with its window");
    }
    if cfg.display.kind != DisplayKind::Lyon {
        bail!(
            "{name} runs with display {:?}, which has no lyon window; `lyon-ctl set {name} --display lyon` takes effect at its next start",
            cfg.display.kind
        );
    }
    let rt = Runtime::new(paths, name);
    // QMP takes one client at a time: `start` may hold it a little longer.
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut qmp = loop {
        match Qmp::connect(&rt.qmp()) {
            Ok(q) => break q,
            Err(e) if Instant::now() > deadline => return Err(e),
            Err(_) => sleep(Duration::from_millis(250)),
        }
    };
    open_viewer(paths, &cfg, &rt, &mut qmp, borderless)
}

/// Waits for QEMU's pid file and QMP socket. QEMU is not our child, so its
/// exit shows as the pid file's process going away.
fn wait_for_qmp(rt: &Runtime, log: &Path) -> Result<(Qmp, i32)> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut pid: Option<i32> = None;
    loop {
        if pid.is_none() {
            pid = fs::read_to_string(rt.qemu_pid()).ok().and_then(|s| s.trim().parse().ok());
        }
        if let Some(p) = pid {
            if !Path::new(&format!("/proc/{p}")).exists() {
                bail!("QEMU exited at start:\n{}", tail(log, 20));
            }
            if let Ok(q) = Qmp::connect(&rt.qmp()) {
                return Ok((q, p));
            }
        }
        if Instant::now() > deadline {
            bail!("QEMU did not start in 20 s:\n{}", tail(log, 20));
        }
        sleep(Duration::from_millis(100));
    }
}

/// Windows' install media asks "Press any key to boot from CD or DVD" for
/// a few seconds. Only called while the VM's disk is still empty, so these
/// key presses can never restart Setup over an installed Windows.
fn press_through_boot_prompt(qmp: &mut Qmp, exited: &mut dyn FnMut() -> Option<String>) {
    let until = Instant::now() + Duration::from_secs(25);
    while Instant::now() < until {
        if exited().is_some() {
            return;
        }
        let _ = qmp.send_key("ret");
        sleep(Duration::from_millis(500));
    }
}

/// `exited` says whether QEMU has gone, and how.
fn wait_for_install(
    paths: &Paths,
    cfg: &mut VmConfig,
    rt: &Runtime,
    exited: &mut dyn FnMut() -> Option<String>,
) -> Result<()> {
    let started = Instant::now();
    say!("Windows Setup is running in the VM's window. This usually takes 10 to 20 minutes;");
    say!("lyon-ctl waits for the first logon to finish (Ctrl-C leaves the VM running).");
    let mut last_report = Instant::now();
    loop {
        if let Some(how) = exited() {
            say!("QEMU exited ({how}) before setup finished; `lyon-ctl start {}` continues it.", cfg.name);
            return Ok(());
        }
        if guest_agent_ready(rt) {
            finish_install(paths, cfg, rt)?;
            return Ok(());
        }
        if last_report.elapsed() > Duration::from_secs(60) {
            say!("  … {} min", started.elapsed().as_secs() / 60);
            last_report = Instant::now();
        }
        sleep(Duration::from_secs(5));
    }
}

fn guest_agent_ready(rt: &Runtime) -> bool {
    GuestAgent::connect(&rt.qga(), Duration::from_secs(3))
        .and_then(|mut ga| ga.sync())
        .is_ok()
}

/// The guest agent answers: the first-logon script has run to its last step.
/// Save its log, take the install media out, and mark the VM installed.
fn finish_install(paths: &Paths, cfg: &mut VmConfig, rt: &Runtime) -> Result<()> {
    let dir = paths.vm_dir(&cfg.name);
    say!("Setup finished; collecting the first-logon log…");
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut saved = false;
    while Instant::now() < deadline && !saved {
        if let Ok(mut ga) = GuestAgent::connect(&rt.qga(), Duration::from_secs(5))
            && ga.sync().is_ok()
            && ga.read_file(r"C:\lyon\firstlogon.done").is_ok()
            && let Ok(log) = ga.read_file(r"C:\lyon\firstlogon.log")
        {
            fs::write(dir.join("logs/firstlogon.log"), &log)?;
            saved = true;
        } else {
            sleep(Duration::from_secs(2));
        }
    }
    if !saved {
        say!("  (could not read C:\\lyon\\firstlogon.log; it stays in the guest)");
    }

    if let Ok(mut qmp) = Qmp::connect(&rt.qmp()) {
        for id in ["installer", "setup"] {
            let _ = qmp.execute("eject", json!({ "id": id, "force": true }));
        }
    }
    cfg.installer = None;
    if let Some(setup) = cfg.setup_media.take() {
        let _ = fs::remove_file(dir.join(setup));
    }
    cfg.install = InstallState::Installed;
    cfg.save(&dir)?;
    say!("{} is installed. Windows restarts once now to finish (GPU driver, edition).", cfg.name);
    if saved {
        say!("First-logon log: {}", dir.join("logs/firstlogon.log").display());
    }
    Ok(())
}

pub fn stop(paths: &Paths, name: &str, force: bool, timeout: Option<u64>) -> Result<()> {
    let cfg = VmConfig::load(&paths.vm_dir(name))?;
    let Some(pid) = running_pid(paths, name) else {
        say!("{name} is not running");
        return Ok(());
    };
    let rt = Runtime::new(paths, name);
    let mut qmp = Qmp::connect(&rt.qmp())?;
    if force {
        say!("Powering {name} off (like pulling the plug)…");
        let _ = qmp.execute("quit", json!({}));
    } else {
        say!("Asking Windows to shut down…");
        qmp.execute("system_powerdown", json!({}))?;
    }
    let secs = if force { 15 } else { timeout.unwrap_or(cfg.stop_timeout_secs) };
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Path::new(&format!("/proc/{pid}")).exists() {
        if Instant::now() > deadline {
            bail!(
                "{name} is still running after {secs} s. Windows may be installing updates or \
                 showing a dialog; look at its window, or `lyon-ctl stop {name} --force` to cut power"
            );
        }
        sleep(Duration::from_millis(250));
    }
    say!("{name} stopped");
    Ok(())
}

/// lyon's programs for the guest, as they go into it.
pub const GUEST_TOOLS: &[(&str, &str)] = &[
    ("lyon-agent.cs", include_str!("../../../guest/lyon-agent/lyon-agent.cs")),
    ("install.ps1", include_str!("../../../guest/lyon-agent/install.ps1")),
    ("edge-webgpu.ps1", include_str!("../../../guest/edge-webgpu/install.ps1")),
    ("vk-drivers.ps1", include_str!("../../../guest/vk-drivers/install.ps1")),
];

/// The shared folder's guest installer (guest/virtiofs), beside the files
/// `assets::virtiofs_files` gives.
pub const VIRTIOFS_INSTALL: &str = include_str!("../../../guest/virtiofs/install.ps1");

/// Installs or updates lyon's programs in a running guest, through the
/// guest agent.
pub fn guest_tools(paths: &Paths, name: &str) -> Result<()> {
    let dir = paths.vm_dir(name);
    let cfg = VmConfig::load(&dir)?;
    if running_pid(paths, name).is_none() {
        bail!("{name} is not running (lyon-ctl start {name})");
    }
    let rt = Runtime::new(paths, name);
    let mut ga = GuestAgent::connect(&rt.qga(), Duration::from_secs(30))?;
    ga.sync().context("the guest agent does not answer (is Windows up, and set up?)")?;
    let folder = r"C:\lyon\tools";
    let (code, out) = ga.exec("cmd.exe", &["/c", "mkdir", folder], Duration::from_secs(20))?;
    if code != 0 && !out.contains("already exists") {
        bail!("making {folder} in the guest: {}", out.trim());
    }
    for (file, text) in GUEST_TOOLS {
        // CRLF: read by Windows PowerShell and csc.
        ga.write_file(&format!(r"{folder}\{file}"), text.replace('\n', "\r\n").as_bytes())?;
    }
    let (code, out) = ga.exec(
        "powershell.exe",
        &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &format!(r"{folder}\install.ps1")],
        Duration::from_secs(120),
    )?;
    say!("{out}");
    if code != 0 {
        bail!("installing lyon-agent in {name} failed (exit {code})");
    }
    let (code, out) = ga.exec(
        "powershell.exe",
        &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &format!(r"{folder}\edge-webgpu.ps1")],
        Duration::from_secs(60),
    )?;
    say!("{}", out.trim_end());
    if code != 0 {
        bail!("adding the Edge WebGPU shortcut in {name} failed (exit {code})");
    }
    let (code, out) = ga.exec(
        "powershell.exe",
        &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &format!(r"{folder}\vk-drivers.ps1")],
        Duration::from_secs(60),
    )?;
    say!("{}", out.trim_end());
    if code != 0 {
        bail!("hiding Dozen from Vulkan in {name} failed (exit {code})");
    }
    match crate::assets::vk_pacing_files(paths) {
        Some(files) => {
            let sub = format!(r"{folder}\vk-pacing");
            ga.exec("cmd.exe", &["/c", "mkdir", &sub], Duration::from_secs(20))?;
            for (file, path) in files {
                let mut bytes = std::fs::read(&path)?;
                if file.ends_with(".ps1") {
                    bytes = String::from_utf8_lossy(&bytes).replace('\n', "\r\n").into_bytes();
                }
                ga.write_file(&format!(r"{sub}\{file}"), &bytes)?;
            }
            let (code, out) = ga.exec(
                "powershell.exe",
                &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &format!(r"{sub}\install.ps1")],
                Duration::from_secs(60),
            )?;
            say!("{}", out.trim_end());
            if code != 0 {
                bail!("installing the Vulkan FIFO pacing layer in {name} failed (exit {code})");
            }
        }
        None => say!(
            "(the Vulkan FIFO pacing layer is not built: scripts/install-host.sh builds it into {})",
            paths.guest_vk_pacing().display()
        ),
    }
    // The shared folder, for a VM with one: WinFsp, the viofs driver, and
    // the service that mounts Z: (once the VM has started with the device).
    if cfg.share.is_some() {
        install_virtiofs(paths, &mut ga, folder, name)?;
    } else {
        say!("(no shared folder: `lyon-ctl set {name} --share PATH`, start it, then guest-tools again)");
    }
    if cfg.display.kind != DisplayKind::Lyon {
        say!("(lyon-agent talks to lyon-view: it does nothing with display {:?})", cfg.display.kind);
    }
    let has_port = Qmp::connect(&rt.qmp())
        .and_then(|mut q| q.execute("query-chardev", json!({})))
        .is_ok_and(|v| v.as_array().is_some_and(|a| a.iter().any(|c| c["label"] == "lyonagent")));
    if !has_port {
        say!("{name} was started without lyon-agent's port: `lyon-ctl stop {name}`, then start, to connect it");
    }
    Ok(())
}

fn install_virtiofs(paths: &Paths, ga: &mut GuestAgent, folder: &str, name: &str) -> Result<()> {
    let vfs = crate::assets::virtiofs_files(paths)?;
    let sub = format!(r"{folder}\virtiofs");
    ga.exec("cmd.exe", &["/c", "mkdir", &sub], Duration::from_secs(20))?;
    for f in crate::assets::VIOFS_FILES {
        ga.write_file(&format!(r"{sub}\{f}"), &std::fs::read(vfs.viofs.join(f))?)?;
    }
    let msi = vfs.winfsp_msi.file_name().unwrap().to_string_lossy().into_owned();
    ga.write_file(&format!(r"{sub}\{msi}"), &std::fs::read(&vfs.winfsp_msi)?)?;
    ga.write_file(&format!(r"{sub}\install.ps1"), VIRTIOFS_INSTALL.replace('\n', "\r\n").as_bytes())?;
    let (code, out) = ga.exec(
        "powershell.exe",
        &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &format!(r"{sub}\install.ps1")],
        Duration::from_secs(180),
    )?;
    say!("{}", out.trim_end());
    if code != 0 {
        bail!("setting up the shared folder in {name} failed (exit {code})");
    }
    Ok(())
}

pub fn eject(paths: &Paths, name: &str) -> Result<()> {
    let dir = paths.vm_dir(name);
    let mut cfg = VmConfig::load(&dir)?;
    if cfg.installer.is_none() && cfg.setup_media.is_none() {
        say!("{name} has no install media");
        return Ok(());
    }
    if running_pid(paths, name).is_some() {
        let mut qmp = Qmp::connect(&Runtime::new(paths, name).qmp())?;
        for id in ["installer", "setup"] {
            let _ = qmp.execute("eject", json!({ "id": id, "force": true }));
        }
    }
    cfg.installer = None;
    cfg.setup_media = None;
    cfg.save(&dir)?;
    say!("Took the install media out of {name}");
    Ok(())
}

/// The VMs' names, sorted: each folder with a vm.toml.
pub fn names(paths: &Paths) -> Vec<String> {
    let mut names: Vec<String> = match fs::read_dir(paths.vms()) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter(|e| VmConfig::path(&e.path()).exists())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

pub fn install_label(s: InstallState) -> &'static str {
    match s {
        InstallState::Pending => "not set up",
        InstallState::Installing => "installing",
        InstallState::Installed => "installed",
    }
}

/// The refresh rate a running VM's display was given at its start, in mHz.
pub fn running_refresh(paths: &Paths, name: &str) -> Option<u32> {
    Runtime::new(paths, name).running_refresh()
}

/// The running guest's Windows, as its guest agent names it.
pub fn guest_os(paths: &Paths, name: &str, timeout: Duration) -> Result<String> {
    let mut ga = GuestAgent::connect(&Runtime::new(paths, name).qga(), timeout)?;
    ga.sync()?;
    let info = ga.execute("guest-get-osinfo", json!({}))?;
    Ok(os_name(&info))
}

/// The guest agent's pretty-name comes from Windows' ProductName, which
/// Windows 11 left at "Windows 10": its version-id says 11, and the build,
/// kernel-release, is 22000 or later.
fn os_name(info: &serde_json::Value) -> String {
    let mut name = info["pretty-name"].as_str().unwrap_or("Windows").to_string();
    if info["version-id"].as_str() == Some("11") {
        name = name.replacen("Windows 10", "Windows 11", 1);
    }
    match info["kernel-release"].as_str() {
        Some(build) => format!("{name} (build {build})"),
        None => name,
    }
}

/// The QEMU lyon-ctl runs, as its `--version` names it.
pub fn qemu_version(paths: &Paths) -> Option<String> {
    let out = Command::new(paths.qemu()).arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let v = text.lines().next()?.strip_prefix("QEMU emulator version ")?;
    Some(format!("QEMU {}", v.split_whitespace().next()?))
}

pub fn list(paths: &Paths) -> Result<()> {
    let names = names(paths);
    if names.is_empty() {
        say!("No VMs yet: `lyon-ctl create NAME`");
        return Ok(());
    }
    say!("{:<16} {:<9} {:<11} {:>5} {:>8}  DISPLAY", "NAME", "STATE", "WINDOWS", "CPUS", "MEMORY");
    for n in names {
        let cfg = VmConfig::load(&paths.vm_dir(&n))?;
        let state = if running_pid(paths, &n).is_some() { "running" } else { "stopped" };
        let install = install_label(cfg.install);
        say!(
            "{:<16} {:<9} {:<11} {:>5} {:>6}G  {} @ {}",
            n,
            state,
            install,
            cfg.cpus,
            cfg.memory_mib / 1024,
            cfg.display.resolution,
            refresh_label(cfg.display.refresh_mhz)
        );
    }
    Ok(())
}

pub fn status(paths: &Paths, name: &str) -> Result<()> {
    let dir = paths.vm_dir(name);
    let mut cfg = VmConfig::load(&dir)?;
    let rt = Runtime::new(paths, name);
    match running_pid(paths, name) {
        None => say!("{name}: stopped"),
        Some(pid) => {
            say!("{name}: running (QEMU pid {pid})");
            if let Some(mhz) = rt.running_refresh() {
                say!(
                    "  display: {} Hz{}",
                    mhz as f64 / 1000.0,
                    if cfg.display.refresh_mhz == 0 { " (the host screen's at start)" } else { "" }
                );
            }
            if let Ok(os) = guest_os(paths, name, Duration::from_secs(3)) {
                say!("  guest: {os}");
                if cfg.install != InstallState::Installed {
                    finish_install(paths, &mut cfg, &rt)?;
                }
            } else {
                say!("  guest agent: not answering (Windows starting, or not set up yet)");
            }
        }
    }
    say!("  install: {:?}", cfg.install);
    say!("  folder: {}", dir.display());
    Ok(())
}

/// A shell script that starts the VM as `start` does.
pub fn command_script(paths: &Paths, name: &str) -> Result<String> {
    let mut cfg = VmConfig::load(&paths.vm_dir(name))?;
    cfg.display.refresh_mhz = refresh_for(&cfg).0;
    let (env, args) = qemu_invocation(paths, &cfg)?;
    let rt = Runtime::new(paths, name);
    let q = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
    let mut out = String::from("#!/bin/sh\n# Starts the VM as `lyon-ctl start` does (without the install helper).\nset -e\n");
    out += &format!("mkdir -p {}\n", q(&rt.dir.to_string_lossy()));
    out += &format!(
        "swtpm socket --tpm2 --daemon --terminate --tpmstate dir={},mode=0600 --ctrl type=unixio,path={},mode=0600 --pid file={}\n",
        q(&paths.vm_dir(name).join("tpm").to_string_lossy()),
        q(&rt.swtpm().to_string_lossy()),
        q(&rt.swtpm_pid().to_string_lossy())
    );
    if let Some(share) = &cfg.share {
        let bin = virtiofsd_binary().unwrap_or_else(|| "virtiofsd".into());
        out += &format!(
            "{} --socket-path {} --shared-dir {} --sandbox namespace --cache auto --inode-file-handles=never{} &\n",
            q(&bin.to_string_lossy()),
            q(&rt.virtiofs().to_string_lossy()),
            q(&share.path.to_string_lossy()),
            if share.readonly { " --readonly" } else { "" }
        );
        out += &format!("while [ ! -S {} ]; do sleep 0.05; done\n", q(&rt.virtiofs().to_string_lossy()));
    }
    out += "exec env \\\n";
    for (k, v) in env {
        out += &format!("  {k}={} \\\n", q(&v));
    }
    out += &format!("  {} \\\n", q(&paths.qemu().to_string_lossy()));
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a.starts_with('-') && i + 1 < args.len() && !args[i + 1].starts_with('-') {
            out += &format!("  {} {}", a, q(&args[i + 1]));
            i += 2;
        } else {
            out += &format!("  {a}");
            i += 1;
        }
        out += if i < args.len() { " \\\n" } else { "\n" };
    }
    Ok(out)
}

fn tail(path: &Path, lines: usize) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_is_named_so() {
        let info = json!({
            "kernel-release": "26100", "version-id": "11", "kernel-version": "10.0",
            "pretty-name": "Windows 10 IoT Enterprise LTSC 2024"
        });
        assert_eq!(os_name(&info), "Windows 11 IoT Enterprise LTSC 2024 (build 26100)");
        assert_eq!(os_name(&json!({"pretty-name": "Windows 10 Pro", "version-id": "10"})), "Windows 10 Pro");
    }
}
