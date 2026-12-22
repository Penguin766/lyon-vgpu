//! lyon-ctl: create and run GPU-accelerated Windows VMs on lyon-vgpu.

mod assets;
mod config;
mod doctor;
mod edition;
mod form;
mod paths;
mod qmp;
mod report;
mod settings;
mod tui;
mod unattend;
mod vm;

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand, ValueEnum};

use config::{DisplayKind, VmConfig};
use paths::Paths;

#[derive(Parser)]
#[command(
    name = "lyon-ctl",
    version,
    about = "GPU-accelerated Windows VMs on lyon-vgpu",
    after_help = "Without a command, lyon-ctl opens an interactive interface over all VMs."
)]
struct Cli {
    /// Without one, an interactive interface over all VMs
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Edition {
    /// Windows 11 IoT Enterprise LTSC 2024
    Iot,
    /// Windows 11 Enterprise LTSC 2024
    Enterprise,
    /// Windows 11 Pro, from Microsoft's Windows 11 ISO
    Pro,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a VM and its unattended Windows 11 install
    Create {
        name: String,
        /// The installer: the Windows 11 Enterprise LTSC ISO (iot, enterprise)
        /// or Windows 11 ISO (pro); default: the edition's one in ~/Downloads
        #[arg(long)]
        iso: Option<PathBuf>,
        #[arg(long, default_value_t = 8)]
        cpus: u32,
        #[arg(long, default_value = "16G")]
        memory: String,
        #[arg(long, default_value = "128G")]
        disk: String,
        #[arg(long, default_value = "1920x1080")]
        resolution: String,
        /// Refresh rate of the guest's display: auto (the host screen's, at
        /// each start) or Hz
        #[arg(long, default_value = "auto")]
        refresh: String,
        /// The Windows account's name; default: your user name
        #[arg(long)]
        user: Option<String>,
        /// The Windows account's password; default: none
        #[arg(long, default_value = "")]
        password: String,
        #[arg(long, default_value = "en-US")]
        locale: String,
        /// Windows input locale, e.g. 0409:00000409 (US), 0407:00000407 (German)
        #[arg(long, default_value = "0409:00000409")]
        keyboard: String,
        #[arg(long, value_enum, default_value_t = Edition::Iot)]
        edition: Edition,
        /// Leave the viogpu3d GPU driver out (Microsoft Basic Display only)
        #[arg(long)]
        no_gpu_driver: bool,
        /// Start it right away and wait for Windows to install
        #[arg(long)]
        start: bool,
    },
    /// Start a VM (and, while Windows installs, wait for setup to finish)
    Start {
        name: String,
        /// Return once QEMU runs, without waiting for Windows setup
        #[arg(long)]
        no_wait: bool,
    },
    /// Shut a VM down (ACPI power button), waiting for Windows
    Stop {
        name: String,
        /// Power off at once, like pulling the plug
        #[arg(long)]
        force: bool,
        /// Seconds to wait for Windows to shut down
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// List VMs
    List,
    /// Show a VM's state, and the guest's version when it runs
    Status { name: String },
    /// Change a VM's settings (they apply at its next start)
    Set {
        name: String,
        #[arg(long)]
        cpus: Option<u32>,
        #[arg(long)]
        memory: Option<String>,
        #[arg(long)]
        resolution: Option<String>,
        /// In Hz
        #[arg(long)]
        /// Refresh rate of the guest's display: auto (the host screen's, at
        /// each start) or Hz
        refresh: Option<String>,
        #[arg(long, value_enum)]
        display: Option<DisplayArg>,
        /// lyon-view's window fills its screen with no border
        #[arg(long)]
        borderless: Option<bool>,
        /// Share the clipboard between the host and Windows (text, images)
        #[arg(long)]
        clipboard: Option<bool>,
        #[arg(long)]
        audio: Option<bool>,
        /// Host memory for GPU blob resources, e.g. 8G
        #[arg(long)]
        hostmem: Option<String>,
        #[arg(long)]
        neptune: Option<bool>,
        #[arg(long)]
        venus: Option<bool>,
        /// D3D12 shader model 6: the guest's driver takes DXIL shaders
        #[arg(long)]
        dxil: Option<bool>,
        /// Seconds `stop` waits for Windows
        #[arg(long)]
        stop_timeout: Option<u64>,
        /// A host folder Windows sees as drive Z: (PATH, or PATH:ro for
        /// read-only); none takes it away
        #[arg(long)]
        share: Option<String>,
        /// QEMU environment, KEY=VALUE (KEY= removes it); repeatable
        #[arg(long)]
        env: Vec<String>,
    },
    /// Open a running VM's window again
    View {
        name: String,
        /// Fill the screen with no border, this time
        #[arg(long, conflicts_with = "windowed")]
        borderless: bool,
        /// A window with a border, this time
        #[arg(long)]
        windowed: bool,
    },
    /// Take the install media out
    Eject { name: String },
    /// Install or update lyon-agent (the clipboard, and the mouse for games),
    /// the Vulkan FIFO pacing layer and the Edge WebGPU shortcut in a
    /// running guest
    GuestTools { name: String },
    /// Print a shell script that starts the VM as `start` does
    Command { name: String },
    /// Check the host and the install
    Doctor,
}

#[derive(Clone, Copy, ValueEnum)]
enum DisplayArg {
    Lyon,
    Gtk,
    Sdl,
    None,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("lyon-ctl: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let paths = Paths::new()?;
    let Some(command) = cli.command else {
        return tui::run(paths);
    };
    match command {
        Cmd::Create {
            name,
            iso,
            cpus,
            memory,
            disk,
            resolution,
            refresh,
            user,
            password,
            locale,
            keyboard,
            edition,
            no_gpu_driver,
            start,
        } => {
            let new = settings::NewVm {
                name: name.clone(),
                iso: iso.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                cpus: cpus.to_string(),
                memory,
                disk,
                resolution,
                refresh,
                user: user.unwrap_or_default(),
                password,
                locale,
                keyboard,
                edition: match edition {
                    Edition::Iot => edition::Edition::Iot,
                    Edition::Enterprise => edition::Edition::Enterprise,
                    Edition::Pro => edition::Edition::Pro,
                },
                gpu_driver: !no_gpu_driver,
            };
            vm::create(&paths, &new.options()?)?;
            if start {
                vm::start(&paths, &name, &vm::StartOptions { wait_for_install: true })?;
            } else {
                println!("Start it with: lyon-ctl start {name}");
            }
            Ok(())
        }
        Cmd::Start { name, no_wait } => {
            vm::start(&paths, &name, &vm::StartOptions { wait_for_install: !no_wait })
        }
        Cmd::Stop { name, force, timeout } => vm::stop(&paths, &name, force, timeout),
        Cmd::List => vm::list(&paths),
        Cmd::Status { name } => vm::status(&paths, &name),
        Cmd::Set {
            name,
            cpus,
            memory,
            resolution,
            refresh,
            display,
            borderless,
            clipboard,
            audio,
            hostmem,
            neptune,
            venus,
            dxil,
            stop_timeout,
            share,
            env,
        } => {
            let dir = paths.vm_dir(&name);
            let mut cfg = VmConfig::load(&dir)?;
            let had_share = cfg.share.is_some();
            settings::Change {
                cpus: cpus.map(|c| c.to_string()),
                memory,
                resolution,
                refresh,
                display: display.map(|d| match d {
                    DisplayArg::Lyon => DisplayKind::Lyon,
                    DisplayArg::Gtk => DisplayKind::Gtk,
                    DisplayArg::Sdl => DisplayKind::Sdl,
                    DisplayArg::None => DisplayKind::None,
                }),
                borderless,
                clipboard,
                audio,
                hostmem,
                neptune,
                venus,
                dxil,
                stop_timeout: stop_timeout.map(|t| t.to_string()),
                share,
                env,
            }
            .apply(&mut cfg)?;
            cfg.save(&dir)?;
            let running = vm::running_pid(&paths, &name).is_some();
            println!(
                "Saved {name}'s settings{}",
                if running { "; they apply at its next start" } else { "" }
            );
            if !had_share && cfg.share.is_some() {
                println!(
                    "Windows mounts the share as Z: once set up for it: after the next start, \
                     `lyon-ctl guest-tools {name}`"
                );
            }
            Ok(())
        }
        Cmd::View { name, borderless, windowed } => vm::view(
            &paths,
            &name,
            if borderless { Some(true) } else if windowed { Some(false) } else { None },
        ),
        Cmd::Eject { name } => vm::eject(&paths, &name),
        Cmd::GuestTools { name } => vm::guest_tools(&paths, &name),
        Cmd::Command { name } => {
            print!("{}", vm::command_script(&paths, &name)?);
            Ok(())
        }
        Cmd::Doctor => doctor(&paths),
    }
}

fn doctor(paths: &Paths) -> Result<()> {
    println!("lyon-ctl doctor");
    let checks = doctor::checks(paths);
    for c in &checks {
        println!("  {:<5} {}: {}", c.mark.label(), c.what, c.detail);
    }
    if checks.iter().any(|c| c.mark == doctor::Mark::Fail) {
        bail!("some checks failed")
    }
    println!("All checks passed.");
    Ok(())
}
