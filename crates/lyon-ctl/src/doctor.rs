//! What `lyon-ctl doctor` checks of the host and the install, as a list:
//! printed by the command, shown by the interactive interface.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::edition::Edition;
use crate::paths::{self, Paths};
use crate::{settings, vm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Ok,
    Fail,
    Note,
}

impl Mark {
    pub fn label(self) -> &'static str {
        match self {
            Mark::Ok => "ok",
            Mark::Fail => "FAIL",
            Mark::Note => "note",
        }
    }
}

pub struct Check {
    pub mark: Mark,
    pub what: String,
    pub detail: String,
}

pub fn checks(paths: &Paths) -> Vec<Check> {
    let mut out = Vec::new();
    let mut check = |what: &str, res: Result<String>| {
        let (mark, detail) = match res {
            Ok(d) => (Mark::Ok, d),
            Err(e) => (Mark::Fail, format!("{e:#}")),
        };
        out.push(Check { mark, what: what.into(), detail });
    };
    check("data folder", Ok(paths.data.display().to_string()));
    check(
        "host stack",
        vm::check_host_stack(paths).map(|()| "QEMU, virglrenderer, DXVK, vkd3d-proton".into()),
    );
    check("window (lyon-view)", {
        let v = vm::viewer_binary();
        let found = if v.is_absolute() {
            Some(v)
        } else {
            std::env::var_os("PATH").and_then(|path| {
                std::env::split_paths(&path).map(|d| d.join(&v)).find(|p| p.exists())
            })
        };
        found
            .map(|p| p.display().to_string())
            .context("not installed: cargo install --path crates/lyon-view")
    });
    check("kernel", {
        let rel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        let rel = rel.trim().to_string();
        let mut it = rel.split(['.', '-']).filter_map(|p| p.parse::<u32>().ok());
        let (maj, min) = (it.next().unwrap_or(0), it.next().unwrap_or(0));
        if (maj, min) >= (7, 2) {
            Ok(rel)
        } else {
            Err(anyhow::anyhow!(
                "{rel}: Linux 7.2 or later is needed (earlier kernels map the wrong guest pages for AMD GPUs)"
            ))
        }
    });
    for dev in ["/dev/kvm", "/dev/udmabuf"] {
        check(
            dev,
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(dev)
                .map(|_| "can open".into())
                .with_context(|| "cannot open; add yourself to its group (usually kvm)"),
        );
    }
    check(
        "OVMF Secure Boot firmware",
        fs::metadata("/usr/share/edk2/x64/OVMF_CODE.secboot.4m.fd")
            .map(|_| "edk2-ovmf".into())
            .context("install edk2-ovmf"),
    );
    for tool in ["swtpm", "xorriso", "7z", "openssl", "curl"] {
        let found = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|d| d.join(tool))
            .find(|p| p.is_file());
        check(tool, found.map(|p| p.display().to_string()).context("not installed"));
    }
    check(
        "virt-firmware",
        fs::metadata(paths.tools_bin().join("virt-fw-vars"))
            .map(|_| "virt-fw-vars".into())
            .context("run scripts/install-host.sh"),
    );
    let note = |what: &str, detail: String| Check { mark: Mark::Note, what: what.into(), detail };
    let layer = paths.vk_layers().join("VK_LAYER_LYON_low_priority.json");
    out.push(if layer.exists() {
        Check {
            mark: Mark::Ok,
            what: "guest GPU priority".into(),
            detail: "low, below the window's".into(),
        }
    } else {
        note(
            "guest GPU priority",
            format!(
                "{} is missing; run scripts/install-host.sh (without it a busy guest GPU slows the window)",
                layer.display()
            ),
        )
    });
    // A host stack from before patches/virglrenderer/0003 ignores
    // NPT_CAPSET_DXIL, and VMs with SM 6 on start without it.
    let virgl = paths.host_lib().join("libvirglrenderer.so.1");
    if let Ok(bytes) = fs::read(&virgl) {
        out.push(if bytes.windows(15).any(|w| w == b"NPT_CAPSET_DXIL") {
            Check {
                mark: Mark::Ok,
                what: "D3D12 shader model 6".into(),
                detail: "the renderer takes the per-VM setting (`set --dxil`)".into(),
            }
        } else {
            note(
                "D3D12 shader model 6",
                "the installed renderer predates the setting; run scripts/install-host.sh \
                 (until then VMs start with shader model 5.1)"
                    .into(),
            )
        });
    }
    out.push(if crate::assets::vk_pacing_files(paths).is_some() {
        Check {
            mark: Mark::Ok,
            what: "Vulkan vsync in Windows".into(),
            detail: "FIFO pacing layer built (goes in at setup or `lyon-ctl guest-tools`)".into(),
        }
    } else {
        note(
            "Vulkan vsync in Windows",
            format!(
                "{} is missing; run scripts/install-host.sh (without it Vulkan programs ignore vsync)",
                paths.guest_vk_pacing().display()
            ),
        )
    });
    out.push(match vm::virtiofsd_binary() {
        Some(p) => Check { mark: Mark::Ok, what: "virtiofsd".into(), detail: p.display().to_string() },
        None => note("virtiofsd", "not installed: shared folders (`set --share`) need it (package virtiofsd)".into()),
    });
    // Guest RAM is a memfd: it gets 2 MiB pages (patches/qemu/0020) only
    // where the kernel gives them to shared memory.
    let thp = fs::read_to_string("/sys/kernel/mm/transparent_hugepage/shmem_enabled")
        .unwrap_or_default();
    let mode = thp.split(['[', ']']).nth(1).unwrap_or("").to_string();
    out.push(if matches!(mode.as_str(), "always" | "within_size" | "advise" | "force") {
        Check {
            mark: Mark::Ok,
            what: "huge pages for guest RAM".into(),
            detail: format!("shared memory THP: {mode}"),
        }
    } else {
        note(
            "huge pages for guest RAM",
            format!(
                "shared memory THP is {}; guest RAM stays on 4 KiB pages (as root: \
                 echo advise > /sys/kernel/mm/transparent_hugepage/shmem_enabled)",
                if mode.is_empty() { "unavailable" } else { &mode }
            ),
        )
    });
    // The LTSC ISO (the default editions) and Microsoft's Windows 11 ISO (Pro).
    let ltsc = settings::find_installer(Edition::Iot);
    let pro = settings::find_installer(Edition::Pro);
    for (what, found) in [("Windows installer (LTSC)", &ltsc), ("Windows installer (Pro)", &pro)] {
        if let Ok(p) = found {
            out.push(Check { mark: Mark::Ok, what: what.into(), detail: p.display().to_string() });
        }
    }
    if let (Err(e), Err(_)) = (&ltsc, &pro) {
        out.push(note("Windows installer", format!("{e:#}")));
    }
    if paths::home().is_ok_and(|h| Path::new(&h.join(".local/share/reims-ctl")).exists()) {
        out.push(note("reims-vgpu", "installed too; lyon-ctl uses none of its files".into()));
    }
    out
}
