//! Where lyon-ctl keeps things. Everything lives under its own folders, apart
//! from reims-vgpu's (`~/.local/share/reims-ctl`, `$XDG_RUNTIME_DIR/reims-ctl`).

use std::env;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone)]
pub struct Paths {
    /// `~/.local/share/lyon-ctl`, or `$LYON_DATA`.
    pub data: PathBuf,
    /// `$XDG_RUNTIME_DIR/lyon-ctl`: sockets and pid files of running VMs.
    pub runtime: PathBuf,
}

impl Paths {
    pub fn new() -> Result<Self> {
        let data = match env::var_os("LYON_DATA") {
            Some(d) => PathBuf::from(d),
            None => {
                let base = match env::var_os("XDG_DATA_HOME") {
                    Some(d) if !d.is_empty() => PathBuf::from(d),
                    _ => home()?.join(".local/share"),
                };
                base.join("lyon-ctl")
            }
        };
        let runtime = match env::var_os("XDG_RUNTIME_DIR") {
            Some(d) if !d.is_empty() => PathBuf::from(d).join("lyon-ctl"),
            _ => PathBuf::from(format!("/tmp/lyon-ctl-{}", unsafe { libc::getuid() })),
        };
        Ok(Self { data, runtime })
    }

    pub fn vms(&self) -> PathBuf {
        self.data.join("vms")
    }

    pub fn vm_dir(&self, name: &str) -> PathBuf {
        self.vms().join(name)
    }

    pub fn vm_runtime(&self, name: &str) -> PathBuf {
        self.runtime.join(name)
    }

    pub fn installers(&self) -> PathBuf {
        self.data.join("installers")
    }

    pub fn firmware(&self) -> PathBuf {
        self.data.join("firmware")
    }

    pub fn qemu(&self) -> PathBuf {
        self.data.join("qemu/bin/qemu-system-x86_64")
    }

    pub fn qemu_img(&self) -> PathBuf {
        self.data.join("qemu/bin/qemu-img")
    }

    pub fn host_lib(&self) -> PathBuf {
        self.data.join("host/lib")
    }

    /// The guest's FIFO pacing layer (guest/vk-pacing), as install-host.sh
    /// leaves it: the DLL, its manifest and its install.ps1.
    pub fn guest_vk_pacing(&self) -> PathBuf {
        self.data.join("host/share/guest/vk-pacing")
    }

    /// Implicit Vulkan layers for QEMU's render servers (host/vk-priority).
    pub fn vk_layers(&self) -> PathBuf {
        self.data.join("host/share/vulkan/implicit_layer.d")
    }

    pub fn tools_bin(&self) -> PathBuf {
        self.data.join("tools/pyenv/bin")
    }
}

pub fn home() -> Result<PathBuf> {
    env::var_os("HOME").map(PathBuf::from).context("HOME is not set")
}

/// A VM name becomes a folder name, a QEMU `-name` and the guest's computer
/// name, so keep it to what all three accept.
pub fn check_vm_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 15
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !name.starts_with('-')
        && !name.chars().all(|c| c.is_ascii_digit());
    if !ok {
        bail!(
            "VM name {name:?}: use 1 to 15 letters, digits and dashes, not all digits \
             (it is also the guest's computer name)"
        );
    }
    Ok(())
}
