//! lyon-view: the window of a lyon-vgpu VM.
//!
//! Started by `lyon-ctl start` and `lyon-ctl view` with a socket to QEMU's
//! D-Bus display. It shows the guest's scanout at the screen's refresh rate,
//! windowed or borderless over a whole screen, hands the guest its keys by
//! position and an absolute pointer, and gives the guest the window's pixels
//! as its display mode. Closing the window leaves the VM running.
//!
//! The guest's lyon-agent shares the clipboard (text, images, HTML and RTF, both ways)
//! and says when a game hides the cursor: the mouse is then the game's, the
//! host pointer locked and its raw motion sent to the guest's relative mouse.

mod agent;
mod clipboard;
mod dbus;
mod files;
mod keymap;
mod vk;

use std::collections::BTreeSet;
use std::ffi::{CStr, CString, c_char};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use sdl3_sys::everything::*;

use agent::{Clip, FromAgent, GuestPointer};
use dbus::{FromQemu, Qemu, button};
use vk::{Drawn, Renderer, fit};

static WAKE_EVENT: AtomicU32 = AtomicU32::new(0);
/// QEMU's end of the display socket closed: the VM ended.
static QEMU_GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Wakes SDL's event loop: a message from QEMU is waiting.
fn wake() {
    let ty = WAKE_EVENT.load(Ordering::Relaxed);
    if ty == 0 {
        return;
    }
    let mut ev: SDL_Event = unsafe { std::mem::zeroed() };
    ev.r#type = ty;
    unsafe { SDL_PushEvent(&mut ev) };
}

struct Args {
    fd: i32,
    name: String,
    width: u32,
    height: u32,
    borderless: bool,
    clipboard: bool,
    /// The refresh rate the guest's display was given at the VM's start.
    guest_refresh_mhz: Option<u32>,
    /// Offer the guest the rate of the screen the window is on.
    follow_refresh: bool,
    /// Where to write the rate offered (lyon-ctl's record of the VM's).
    refresh_file: Option<PathBuf>,
    /// Print the screen's mode and exit (`lyon-ctl start` asks).
    probe: bool,
}

fn parse_args() -> Result<Args> {
    let mut a = Args { fd: -1, name: "VM".into(), width: 1920, height: 1080, borderless: false, clipboard: true, guest_refresh_mhz: None, follow_refresh: false, refresh_file: None, probe: false };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut val = || it.next().ok_or_else(|| anyhow!("{arg} needs a value"));
        match arg.as_str() {
            "--fd" => a.fd = val()?.parse()?,
            "--name" => a.name = val()?,
            "--size" => {
                let v = val()?;
                let (w, h) = v.split_once('x').ok_or_else(|| anyhow!("--size is WIDTHxHEIGHT"))?;
                a.width = w.parse()?;
                a.height = h.parse()?;
            }
            "--borderless" => a.borderless = true,
            "--no-clipboard" => a.clipboard = false,
            "--guest-refresh" => a.guest_refresh_mhz = Some(val()?.parse()?),
            "--follow-refresh" => a.follow_refresh = true,
            "--refresh-file" => a.refresh_file = Some(PathBuf::from(val()?)),
            "--probe" => a.probe = true,
            "-h" | "--help" => {
                println!(
                    "usage: lyon-view --fd N [--name NAME] [--size WxH] [--borderless] [--no-clipboard] [--guest-refresh MHZ] [--follow-refresh [--refresh-file PATH]]\n       \
                     lyon-view --probe\n\n\
                     Started by lyon-ctl, which passes the socket to QEMU's display as fd N.\n\
                     --probe prints the mode of the screen a window would open on."
                );
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}"),
        }
    }
    if a.fd < 0 && !a.probe {
        bail!("--fd is required: lyon-view is started by `lyon-ctl view`");
    }
    Ok(a)
}

/// `12 KiB of text and a 2 MiB image`, for the trace.
fn describe(c: &Clip) -> String {
    let mut parts = Vec::new();
    if let Some(t) = &c.text {
        parts.push(format!("{} bytes of text", t.len()));
    }
    if let Some(p) = &c.png {
        parts.push(format!("a {} byte PNG", p.len()));
    }
    if let Some(h) = &c.html {
        parts.push(format!("{} bytes of HTML", h.len()));
    }
    if let Some(f) = &c.files {
        parts.push(format!("{} files or folders ({} bytes)", f.names.len(), f.total));
    }
    if !c.host_paths.is_empty() {
        parts.push(format!("{} host files or folders", c.host_paths.len()));
    }
    if let Some(id) = c.image_id {
        parts.push(format!("an image on request ({id})"));
    }
    if let Some(r) = &c.rtf {
        parts.push(format!("{} bytes of RTF", r.len()));
    }
    parts.join(" and ")
}

/// A display mode's refresh rate in millihertz (0: unknown).
fn mode_refresh_mhz(m: &SDL_DisplayMode) -> u32 {
    if m.refresh_rate_numerator > 0 && m.refresh_rate_denominator > 0 {
        (m.refresh_rate_numerator as u64 * 1000 / m.refresh_rate_denominator as u64) as u32
    } else {
        (m.refresh_rate * 1000.0).round().max(0.0) as u32
    }
}

/// `--probe`: the current mode of the screen SDL puts new windows on.
fn probe() -> Result<()> {
    unsafe {
        if !SDL_Init(SDL_INIT_VIDEO) {
            bail!("SDL's video did not start: {}", sdl_error());
        }
        let display = SDL_GetPrimaryDisplay();
        let mode = SDL_GetCurrentDisplayMode(display);
        if mode.is_null() {
            bail!("no screen: {}", sdl_error());
        }
        let m = &*mode;
        println!(
            "refresh_mhz={} width={} height={} density={}",
            mode_refresh_mhz(m),
            m.w,
            m.h,
            m.pixel_density
        );
        SDL_Quit();
    }
    Ok(())
}

fn sdl_error() -> String {
    unsafe { CStr::from_ptr(SDL_GetError()) }.to_string_lossy().into_owned()
}

/// Ctrl+Alt+Super, either side of each.
fn chord_held(m: SDL_Keymod) -> bool {
    let m = m.0;
    m & SDL_KMOD_CTRL.0 != 0 && m & SDL_KMOD_ALT.0 != 0 && m & SDL_KMOD_GUI.0 != 0
}

/// The guest's lock LEDs (QEMU's `Keyboard.Modifiers`) and their keys.
mod lock {
    pub const NUM: u32 = 1 << 1;
    pub const CAPS: u32 = 1 << 2;
    /// (LED, qnum code of its key)
    pub const KEYS: [(u32, u32); 2] = [(CAPS, 0x3a), (NUM, 0x45)];
}

const RELEASE_HINT: &str = "Ctrl+Alt+Super releases the keyboard, +F toggles borderless";
const GAME_HINT: &str = "a game has the mouse; Ctrl+Alt+Super frees it";

struct Viewer {
    name: String,
    win: *mut SDL_Window,
    qemu: Qemu,
    renderer: Renderer,
    /// Guest keys held, as qnum codes.
    keys: BTreeSet<u32>,
    /// Guest buttons held.
    buttons: BTreeSet<u32>,
    /// The keyboard grab, held while the window has the keyboard unless the
    /// release chord let it go.
    grabbed: bool,
    /// Ctrl+Alt+Super is down: keys go to the viewer, not the guest.
    chord: bool,
    borderless: bool,
    occluded: bool,
    focused: bool,
    last_pos: Option<(u32, u32)>,
    /// The guest display's refresh rate: the VM's start's, or the last
    /// one offered when following the screen.
    guest_refresh_mhz: Option<u32>,
    /// Offer the guest the screen's rate (the VM's refresh is `auto`).
    follow_refresh: bool,
    /// The rate the guest's mode offers carry (following the screen).
    offer_refresh_mhz: Option<u32>,
    refresh_file: Option<PathBuf>,
    /// The screen whose rate was last compared with the guest's.
    refresh_checked_on: SDL_DisplayID,
    /// The last key, the guest's or the viewer's: lock states are compared
    /// only after the keyboard has been quiet.
    last_key_at: Instant,
    /// When to compare the host's Caps/Num Lock with the guest's LEDs next.
    lock_check_at: Option<Instant>,
    /// A difference seen at the last comparison, and when: acted on only if
    /// the next one sees it too, with no key in between.
    lock_mismatch: Option<(Instant, u32)>,
    cursor: *mut SDL_Cursor,
    cursor_image: Option<(i32, i32, i32, i32, Vec<u8>)>,
    cursor_shown: bool,
    /// The mode to offer the guest, once the window's pixels have settled.
    ui_info_at: Option<Instant>,
    offered: (u32, u32),
    /// Alternates the offer's millimetres: QEMU passes an offer on only
    /// when it differs from the last one.
    nudge: bool,
    last_offer: Instant,
    /// When the guest's GPU driver took the scanout over (a dmabuf of its
    /// own after the boot's screens): its resolution agent may not have
    /// heard the window's offer yet, which is made again until the guest's
    /// mode is the window's, for a minute at most.
    driver_since: Option<Instant>,
    driver_scanout: bool,
    shown_once: bool,
    /// The window keeps the configured pixels across scale changes until
    /// this passes (Wayland tells the scale only once the window shows).
    size_settles: Instant,
    want_pixels: (u32, u32),
    dump_dir: Option<std::path::PathBuf>,
    dumps: u32,
    pending_dump: bool,
    last_modifier: Option<u64>,
    told_implicit: bool,
    stats: (u64, u64, u64),
    stats_at: Instant,
    last_frame: Option<Instant>,
    gaps: Vec<f64>,
    /// Lines for lyon-agent, written by a thread of their own.
    agent_tx: Option<files::AgentOut>,
    /// Where files copied in the guest land (crate::files).
    files_dir: PathBuf,
    /// Moves on with each clipboard sent to the guest: a set of files still
    /// being sent stops.
    out_generation: Arc<AtomicU64>,
    /// The last id given to the host clipboard's image (Clip::image_id).
    image_id: u64,
    /// lyon-agent has spoken: it runs in the guest.
    agent_seen: bool,
    /// The agent's last word on the guest's cursor.
    guest_pointer: Option<GuestPointer>,
    /// The clipboard is shared (`--no-clipboard` turns it off).
    clipboard_on: bool,
    /// The last clipboard passed either way, so it is not passed back.
    last_clip: Option<u64>,
    /// The guest's clipboard, for the host's once the window has the
    /// keyboard (Wayland takes a selection only from the focused window).
    clip_pending: Option<Clip>,
    /// The game has the mouse: the pointer is locked and relative.
    relative: bool,
    /// A program pulled the guest's cursor (maybe a recentring game
    /// starting): motion goes as relative steps, the pointer stays free.
    nudged: bool,
    /// Whether `pulled` turns on those relative steps: off unless
    /// LYON_VIEW_PULLED_STEPS=1. With real mice on the desktop the cursor
    /// ran ahead under Windows' acceleration and snapped back; the log's
    /// "mouse:" lines are there to find why.
    pulled_steps: bool,
    /// When the window opened, for the log's "mouse:" lines.
    opened: Instant,
    /// The release chord took the mouse back from a game until the window is
    /// clicked or gains the keyboard again.
    pointer_released: bool,
    /// Relative motion not yet sent: whole pixels go, fractions stay.
    rel_acc: (f32, f32),
    trace: bool,
    trace_last: Option<String>,
    trace_repeats: u32,
}

impl Viewer {
    fn pixels(&self) -> (u32, u32) {
        let (mut w, mut h) = (0, 0);
        unsafe { SDL_GetWindowSizeInPixels(self.win, &mut w, &mut h) };
        (w.max(0) as u32, h.max(0) as u32)
    }

    fn set_title(&self) {
        let title = if self.relative {
            format!("{} — Lyon ({GAME_HINT})", self.name)
        } else if self.grabbed {
            format!("{} — Lyon ({RELEASE_HINT})", self.name)
        } else {
            format!("{} — Lyon", self.name)
        };
        let c = CString::new(title).unwrap();
        unsafe { SDL_SetWindowTitle(self.win, c.as_ptr()) };
    }

    fn grab(&mut self, on: bool) {
        if self.grabbed != on {
            unsafe { SDL_SetWindowKeyboardGrab(self.win, on) };
            self.grabbed = on;
            self.set_title();
        }
    }

    /// Lifts every key and button held in the guest.
    fn release_all(&mut self) {
        for k in std::mem::take(&mut self.keys) {
            self.qemu.key(k, false);
        }
        for b in std::mem::take(&mut self.buttons) {
            self.qemu.button(b, false);
        }
    }

    fn set_borderless(&mut self, on: bool) {
        self.borderless = on;
        unsafe {
            // NULL mode: the desktop's own, a borderless window over the
            // whole screen with no mode change.
            SDL_SetWindowFullscreenMode(self.win, std::ptr::null());
            SDL_SetWindowFullscreen(self.win, on);
        }
    }

    /// The guest is offered the window's pixels, at the screen's density.
    fn offer_mode(&mut self, again: bool) {
        let (w, h) = self.pixels();
        if w < 640 || h < 480 || ((w, h) == self.offered && !again) {
            return;
        }
        let density = unsafe { SDL_GetWindowDisplayScale(self.win) }.max(1.0) as f64;
        // 96 dpi at 100%, as Windows counts: so the guest picks the host's scale.
        let mm = |px: u32| ((px as f64 / (96.0 * density)) * 25.4).round().clamp(1.0, 65534.0) as u16;
        self.nudge = !self.nudge;
        self.qemu.set_ui_info(w, h, mm(w) + self.nudge as u16, mm(h), self.offer_refresh_mhz);
        self.offered = (w, h);
        self.last_offer = Instant::now();
        eprintln!("lyon-view: offered the guest {w}x{h}");
    }

    /// Offers the window's size again while the guest's freshly started
    /// driver has another.
    fn reoffer_if_needed(&mut self) {
        let Some(since) = self.driver_since else { return };
        if since.elapsed() > Duration::from_secs(60) {
            self.driver_since = None;
            return;
        }
        let Some(size) = self.renderer.frame_size() else { return };
        if size == self.pixels() {
            self.driver_since = None;
            return;
        }
        if self.last_offer.elapsed() >= Duration::from_secs(4) {
            self.offer_mode(true);
        }
    }

    /// The configured pixels at the window's density, while that settles.
    fn keep_pixels(&mut self) {
        if Instant::now() > self.size_settles || self.borderless {
            return;
        }
        if self.pixels() == self.want_pixels {
            return;
        }
        let density = unsafe { SDL_GetWindowPixelDensity(self.win) }.max(0.1);
        let (w, h) = self.want_pixels;
        unsafe {
            SDL_SetWindowSize(self.win, (w as f32 / density).round() as i32, (h as f32 / density).round() as i32)
        };
    }

    fn maybe_dump(&mut self, changed: bool) {
        let Some(dir) = self.dump_dir.clone() else { return };
        let request = dir.join("request");
        let asked = request.exists();
        if !(asked || (changed && self.dumps < 20)) {
            return;
        }
        let _ = std::fs::remove_file(&request);
        self.dumps += 1;
        let path = dir.join(format!("frame-{:03}.ppm", self.dumps));
        let t = Instant::now();
        match self.renderer.dump(&path) {
            Ok(()) => eprintln!("lyon-view: dumped {} in {} ms", path.display(), t.elapsed().as_millis()),
            Err(e) => eprintln!("lyon-view: dump: {e:#}"),
        }
    }

    fn redraw(&mut self) -> bool {
        if self.occluded {
            return false;
        }
        let (w, h) = self.pixels();
        match self.renderer.draw(w, h) {
            Ok(Drawn::Shown) => {
                if !self.shown_once && self.renderer.frame_size().is_some() {
                    self.shown_once = true;
                    eprintln!("lyon-view: window shown");
                }
                true
            }
            Ok(Drawn::Skipped) => false,
            Err(e) => {
                eprintln!("lyon-view: draw: {e:#}");
                false
            }
        }
    }

    /// The guest pixel under a point of the window, held at the image's
    /// nearest edge.
    fn guest_point(&self, x: f32, y: f32) -> Option<(u32, u32)> {
        let (fw, fh) = self.renderer.frame_size()?;
        let (ww, wh) = self.pixels();
        let r = fit(fw, fh, ww, wh);
        if r.w <= 0 || r.h <= 0 {
            return None;
        }
        let density = unsafe { SDL_GetWindowPixelDensity(self.win) }.max(0.1);
        let (px, py) = (x * density, y * density);
        let gx = ((px - r.x as f32) * fw as f32 / r.w as f32).floor();
        let gy = ((py - r.y as f32) * fh as f32 / r.h as f32).floor();
        Some((gx.clamp(0.0, fw as f32 - 1.0) as u32, gy.clamp(0.0, fh as f32 - 1.0) as u32))
    }

    /// The point of the window, in SDL's points, over a guest pixel.
    fn window_point(&self, gx: i32, gy: i32) -> Option<(f32, f32)> {
        let (fw, fh) = self.renderer.frame_size()?;
        let (ww, wh) = self.pixels();
        let r = fit(fw, fh, ww, wh);
        if r.w <= 0 || r.h <= 0 {
            return None;
        }
        let density = unsafe { SDL_GetWindowPixelDensity(self.win) }.max(0.1);
        let gx = gx.clamp(0, fw as i32 - 1) as f32 + 0.5;
        let gy = gy.clamp(0, fh as i32 - 1) as f32 + 0.5;
        let px = r.x as f32 + gx * r.w as f32 / fw as f32;
        let py = r.y as f32 + gy * r.h as f32 / fh as f32;
        Some((px / density, py / density))
    }

    /// Whether a game should have the mouse: the guest's cursor hides, or a
    /// program keeps recentring it, while the window has the keyboard and
    /// the pointer, and the chord has not taken the mouse back.
    fn want_relative(&self) -> bool {
        self.focused
            && !self.pointer_released
            && !self.chord
            && self.guest_pointer.is_some_and(|p| p.hidden || p.recentre)
            && (self.relative || unsafe { SDL_GetMouseFocus() } == self.win)
    }

    /// Whether motion should go as relative steps with the pointer free: the
    /// agent says a program pulled the cursor, before it says recentre. A
    /// recentring game counts each tablet position whole from its centre,
    /// so the camera spun once as the lock came; relative steps it counts
    /// right from the first.
    fn want_nudged(&self) -> bool {
        self.pulled_steps
            && self.focused
            && !self.pointer_released
            && !self.chord
            && self.guest_pointer.is_some_and(|p| p.pulled)
            && unsafe { SDL_GetMouseFocus() } == self.win
    }

    fn update_relative(&mut self) {
        let want = self.want_relative();
        let nudge = !want && self.want_nudged();
        if nudge != self.nudged && !(self.relative && !want) {
            if nudge {
                self.rel_acc = (0.0, 0.0);
            } else if !want {
                // The program let the cursor go: the absolute pointer goes on
                // from where the host's pointer is.
                self.flush_relative();
                self.last_pos = None;
                let (mut x, mut y) = (0.0, 0.0);
                unsafe { SDL_GetMouseState(&mut x, &mut y) };
                self.pointer(x, y);
            }
            self.nudged = nudge;
            self.mouse_log(if nudge { "relative steps, pointer free (pulled)" } else { "absolute again" });
        }
        if want == self.relative {
            return;
        }
        if want {
            self.rel_acc = (0.0, 0.0);
            if !unsafe { SDL_SetWindowRelativeMouseMode(self.win, true) } {
                eprintln!("lyon-view: no relative pointer: {}", sdl_error());
                self.pointer_released = true;
                return;
            }
        } else {
            self.flush_relative();
            // The host's pointer comes back where the guest's cursor is, so
            // the absolute pointer goes on from there.
            if let Some(p) = self.guest_pointer
                && let Some((x, y)) = self.window_point(p.x, p.y)
            {
                unsafe { SDL_WarpMouseInWindow(self.win, x, y) };
            }
            unsafe { SDL_SetWindowRelativeMouseMode(self.win, false) };
            self.last_pos = None;
        }
        self.relative = want;
        self.mouse_log(if want { "relative, pointer locked" } else { "absolute again" });
        self.set_title();
    }

    /// Sends the whole pixels of relative motion gathered so far.
    fn flush_relative(&mut self) {
        let (dx, dy) = (self.rel_acc.0.trunc(), self.rel_acc.1.trunc());
        if dx != 0.0 || dy != 0.0 {
            self.rel_acc.0 -= dx;
            self.rel_acc.1 -= dy;
            self.qemu.move_by(dx as i32, dy as i32);
        }
    }

    fn agent_said(&mut self, msg: FromAgent) {
        if !self.agent_seen {
            self.agent_seen = true;
            eprintln!(
                "lyon-view: lyon-agent runs in the guest: games get the mouse{}",
                if self.clipboard_on { ", the clipboard is shared" } else { "" }
            );
            if self.focused {
                self.host_clipboard_changed();
            }
        }
        match msg {
            FromAgent::Pointer(p) => self.guest_pointer_said(p),
            FromAgent::Clip(c) => self.guest_clipboard_changed(c),
            // The reader thread writes files itself.
            FromAgent::File(_) => {}
            FromAgent::GetImage(id) => self.guest_wants_image(id),
        }
    }

    /// The host's clipboard changed (or the window gained the keyboard and
    /// learnt it): the guest's takes it.
    fn host_clipboard_changed(&mut self) {
        if !self.clipboard_on || !self.agent_seen {
            return;
        }
        let Some(agent) = self.agent_tx.clone() else { return };
        let mut c = clipboard::read();
        // Files from our own staging folder are already the guest's.
        c.host_paths.retain(|p| !p.starts_with(&self.files_dir));
        if c.image_id.is_some() {
            self.image_id += 1;
            c.image_id = Some(self.image_id);
        }
        if c.is_empty() {
            return;
        }
        let f = c.fingerprint();
        if self.last_clip == Some(f) {
            return;
        }
        self.last_clip = Some(f);
        let generation = self.out_generation.fetch_add(1, Ordering::Relaxed) + 1;
        if self.trace {
            eprintln!("trace: clipboard to the guest: {}", describe(&c));
        }
        if c.host_paths.is_empty() {
            agent.send(c.to_line());
            return;
        }
        // Walking and reading the files may take a while: not here.
        let (trace, out_generation) = (self.trace, self.out_generation.clone());
        std::thread::spawn(move || {
            let paths = std::mem::take(&mut c.host_paths);
            let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let out = match files::walk(&paths, id) {
                Ok(out) if out.set.total <= files::MAX_SET_BYTES => Some(out),
                Ok(out) => {
                    eprintln!(
                        "lyon-view: the copied files ({:.1} GiB) are over the {} GiB the clipboard carries",
                        out.set.total as f64 / (1u64 << 30) as f64,
                        files::MAX_SET_BYTES >> 30
                    );
                    None
                }
                Err(e) => {
                    eprintln!("lyon-view: the copied files: {e}");
                    None
                }
            };
            if out_generation.load(Ordering::Relaxed) != generation {
                return;
            }
            c.files = out.as_ref().map(|o| o.set.clone());
            if c.is_empty() {
                return;
            }
            agent.send(c.to_line());
            if let Some(out) = out {
                let t = Instant::now();
                match files::send(&out, &agent, &out_generation, generation) {
                    Ok(()) if trace => eprintln!(
                        "trace: files to the guest: {} bytes in {:.2} s",
                        out.set.total,
                        t.elapsed().as_secs_f64()
                    ),
                    Ok(()) => {}
                    Err(e) => eprintln!("lyon-view: the copied files did not all go to the guest: {e}"),
                }
            }
        });
    }

    /// Windows pastes the host's image: read it now (SDL wants this thread),
    /// encode and send it on another. An image announced before the last
    /// look is still the clipboard's current one, so it is the one sent.
    fn guest_wants_image(&mut self, id: u64) {
        let Some(agent) = self.agent_tx.clone() else { return };
        let t = Instant::now();
        let png = if self.clipboard_on && id <= self.image_id { clipboard::read_png() } else { None };
        if self.trace {
            eprintln!(
                "trace: Windows pastes the host's image {id}: {} read in {:.1} ms",
                png.as_ref().map_or("nothing".to_string(), |p| format!("{} bytes", p.len())),
                t.elapsed().as_secs_f64() * 1e3
            );
        }
        std::thread::spawn(move || {
            let mut line = format!("img id={id}");
            if let Some(p) = png.filter(|p| p.len() <= agent::MAX_PAYLOAD) {
                use base64::Engine;
                line.push_str(" png=");
                line.push_str(&base64::engine::general_purpose::STANDARD.encode(p));
            }
            agent.send(line);
        });
    }

    fn guest_clipboard_changed(&mut self, c: Clip) {
        if !self.clipboard_on {
            return;
        }
        self.last_clip = Some(c.fingerprint());
        if self.trace {
            eprintln!("trace: clipboard from the guest: {}", describe(&c));
        }
        if self.focused {
            self.set_host_clipboard(c);
        } else {
            self.clip_pending = Some(c);
        }
    }

    fn set_host_clipboard(&mut self, c: Clip) {
        let uris: Vec<String> = c.files.as_ref().map_or_else(Vec::new, |f| {
            let set = files::Receiver::set_dir(&self.files_dir, f.id);
            f.names.iter().map(|n| files::uri(&set.join(n))).collect()
        });
        if let Err(e) = clipboard::write(&c, &uris) {
            eprintln!("lyon-view: the host's clipboard: {e}");
        }
    }

    fn guest_pointer_said(&mut self, p: GuestPointer) {
        if self.guest_pointer.is_none_or(|q| {
            q.hidden != p.hidden || q.clipped != p.clipped || q.recentre != p.recentre || q.pulled != p.pulled
        }) {
            // Always logged: what the mouse's mode follows. Few lines, at
            // changes only.
            let flags: Vec<&str> = [(p.hidden, "hidden"), (p.clipped, "clipped"), (p.recentre, "recentre"), (p.pulled, "pulled")]
                .into_iter()
                .filter_map(|(on, what)| on.then_some(what))
                .collect();
            self.mouse_log(&format!(
                "guest cursor {} at {},{}",
                if flags.is_empty() { "free".to_string() } else { flags.join(" ") },
                p.x,
                p.y
            ));
        }
        self.guest_pointer = Some(p);
    }

    fn mouse_log(&self, what: &str) {
        eprintln!("lyon-view: mouse: +{:.3} s {what}", self.opened.elapsed().as_secs_f64());
    }

    fn pointer(&mut self, x: f32, y: f32) {
        if let Some(p) = self.guest_point(x, y)
            && self.last_pos != Some(p)
        {
            self.qemu.move_to(p.0, p.1);
            self.last_pos = Some(p);
        }
    }

    /// The guest's cursor image as the host's cursor, at the image's scale.
    fn apply_cursor(&mut self) {
        let Some((w, h, hx, hy, data)) = self.cursor_image.as_ref() else { return };
        let (w, h, hx, hy) = (*w, *h, *hx, *hy);
        if w <= 0 || h <= 0 || data.len() < (w * h * 4) as usize {
            return;
        }
        let scale = match self.renderer.frame_size() {
            Some((fw, fh)) => {
                let (ww, wh) = self.pixels();
                fit(fw, fh, ww, wh).w as f32 / fw as f32
            }
            None => 1.0,
        };
        let density = unsafe { SDL_GetWindowPixelDensity(self.win) }.max(0.1);
        unsafe {
            let src = SDL_CreateSurfaceFrom(
                w,
                h,
                SDL_PIXELFORMAT_ARGB8888,
                data.as_ptr() as *mut _,
                w * 4,
            );
            if src.is_null() {
                return;
            }
            // The cursor's size in the window's points, and its pixels at the
            // screen's density as the surface's alternate image.
            let pw = ((w as f32 * scale).round() as i32).max(1);
            let ph = ((h as f32 * scale).round() as i32).max(1);
            let bw = ((pw as f32 / density).round() as i32).max(1);
            let bh = ((ph as f32 / density).round() as i32).max(1);
            let base = SDL_ScaleSurface(src, bw, bh, SDL_SCALEMODE_LINEAR);
            if !base.is_null() {
                if (pw, ph) != (bw, bh) {
                    let hi = if (pw, ph) == (w, h) { SDL_DuplicateSurface(src) } else { SDL_ScaleSurface(src, pw, ph, SDL_SCALEMODE_LINEAR) };
                    if !hi.is_null() {
                        SDL_AddSurfaceAlternateImage(base, hi);
                        SDL_DestroySurface(hi);
                    }
                }
                let f = scale / density;
                let cursor = SDL_CreateColorCursor(base, (hx as f32 * f) as i32, (hy as f32 * f) as i32);
                SDL_DestroySurface(base);
                if !cursor.is_null() {
                    SDL_SetCursor(cursor);
                    if !self.cursor.is_null() {
                        SDL_DestroyCursor(self.cursor);
                    }
                    self.cursor = cursor;
                }
            }
            SDL_DestroySurface(src);
        }
    }

    fn handle_qemu(&mut self, msg: FromQemu) {
        if self.trace {
            let what = match &msg {
                FromQemu::ScanoutDmabuf { width, height, stride, fourcc, modifier, y0_top, .. } => format!(
                    "ScanoutDMABUF {width}x{height} stride {stride} {:?} mod {modifier:#x} y0_top {y0_top}",
                    fourcc.to_le_bytes().map(|b| b as char)
                ),
                FromQemu::UpdateDmabuf { .. } => "UpdateDMABUF".into(),
                FromQemu::Scanout { width, height, format, .. } => format!("Scanout {width}x{height} {format:#x}"),
                FromQemu::Update { x, y, width, height, .. } => format!("Update {x},{y} {width}x{height}"),
                FromQemu::Disable => "Disable".into(),
                FromQemu::MouseSet { on } => format!("MouseSet {on}"),
                FromQemu::CursorDefine { width, height, .. } => format!("CursorDefine {width}x{height}"),
            };
            if self.trace_last.as_deref() == Some(what.as_str()) {
                self.trace_repeats += 1;
            } else {
                if self.trace_repeats > 0 {
                    eprintln!("trace: … ×{}", self.trace_repeats);
                }
                eprintln!("trace: {what}");
                self.trace_last = Some(what);
                self.trace_repeats = 0;
            }
        }
        match msg {
            FromQemu::ScanoutDmabuf { fd, width, height, stride, fourcc, modifier, y0_top } => {
                if modifier == vk::DRM_MOD_INVALID {
                    // virglrenderer's GL-backed resources (a second of the
                    // guest's boot): no modifier, and their layout (DCC) is
                    // not one Vulkan can import. lyon's QEMU sends those as
                    // linear copies (patches/qemu/0018); from another QEMU
                    // the last frame stays.
                    if !self.told_implicit {
                        self.told_implicit = true;
                        eprintln!("lyon-view: a scanout without a modifier is not drawn; the last frame stays");
                    }
                    return;
                }
                let before = self.renderer.frame_size();
                let driver = true;
                if driver && !self.driver_scanout {
                    self.driver_since = Some(Instant::now());
                    eprintln!("lyon-view: the guest's GPU driver has the scanout");
                }
                self.driver_scanout = driver;
                if let Err(e) = self.renderer.scanout_dmabuf(fd, width, height, stride, fourcc, modifier, y0_top) {
                    eprintln!("lyon-view: {e:#}");
                }
                if self.last_modifier != Some(modifier) {
                    self.last_modifier = Some(modifier);
                    self.pending_dump = true;
                }
                if self.renderer.frame_size() != before {
                    eprintln!("lyon-view: guest scanout {width}x{height} (dmabuf, modifier {modifier:#x})");
                    self.apply_cursor();
                    self.pending_dump = true;
                }
            }
            FromQemu::UpdateDmabuf { done, at } => {
                let t = Instant::now();
                // how long the message waited for the main loop
                let lag = t.duration_since(at).as_secs_f64() * 1000.0;
                self.redraw();
                if self.trace {
                    if let Some(prev) = self.last_frame {
                        let gap = at.duration_since(prev).as_secs_f64() * 1000.0;
                        if gap < 100.0 {
                            self.gaps.push(gap);
                        }
                        // Each gap over 1.5 refresh periods (and under a
                        // second: longer is an idle desktop), with the
                        // host's clock, to lay against the guest's own
                        // frame times (tests/guest/frametest).
                        let period = 1e6 / self.guest_refresh_mhz.unwrap_or(60_000).max(1) as f64;
                        if gap > period * 1.5 && gap < 1000.0 {
                            let unix_ms = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
                                - at.elapsed().as_secs_f64() * 1000.0; // back to its arrival
                            eprintln!("trace: gap {gap:.2} ms ending at unix {unix_ms:.3} (main loop lag {lag:.2} ms)");
                        }
                    }
                    if lag > 2.0 {
                        eprintln!("trace: main loop lag {lag:.2} ms");
                    }
                    self.last_frame = Some(at);
                    let us = t.elapsed().as_micros() as u64;
                    self.stats.0 += 1;
                    self.stats.1 += us;
                    self.stats.2 = self.stats.2.max(us);
                    if self.stats_at.elapsed() >= Duration::from_secs(5) {
                        let (n, sum, max) = self.stats;
                        let secs = self.stats_at.elapsed().as_secs_f64();
                        let g = std::mem::take(&mut self.gaps);
                        let (mean, sd, lo, hi) = if g.is_empty() {
                            (0.0, 0.0, 0.0, 0.0)
                        } else {
                            let m = g.iter().sum::<f64>() / g.len() as f64;
                            let v = g.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / g.len() as f64;
                            (m, v.sqrt(), g.iter().cloned().fold(f64::MAX, f64::min), g.iter().cloned().fold(0.0, f64::max))
                        };
                        let tm = self.renderer.take_timing();
                        eprintln!(
                            "trace: {:.1} frames/s, draw {} µs mean, {} µs max (acquire {} µs, copy wait {} µs, buffer busy {}/{}); frame gaps {mean:.2} ms ± {sd:.2} ({lo:.2}–{hi:.2})",
                            n as f64 / secs,
                            sum / n.max(1),
                            max,
                            tm.acquire_us / n.max(1),
                            tm.copy_us / n.max(1),
                            tm.pending,
                            n
                        );
                        self.stats = (0, 0, 0);
                        self.stats_at = Instant::now();
                    }
                }
                let changed = std::mem::take(&mut self.pending_dump);
                self.maybe_dump(changed);
                let _ = done.send(());
            }
            FromQemu::Scanout { width, height, stride, format, data } => {
                let before = self.renderer.frame_size();
                if let Err(e) = self.renderer.scanout_memory(width, height, stride, format, &data) {
                    eprintln!("lyon-view: {e:#}");
                }
                if self.renderer.frame_size() != before {
                    eprintln!("lyon-view: guest scanout {width}x{height} (memory)");
                }
                self.driver_scanout = false;
                self.redraw();
                self.maybe_dump(true);
            }
            FromQemu::Update { x, y, width, height, stride, format, data } => {
                self.renderer.update_memory(x, y, width, height, stride, format, &data);
                self.redraw();
            }
            FromQemu::Disable => {
                self.driver_scanout = false;
                self.renderer.disable();
                self.redraw();
            }
            FromQemu::MouseSet { on } => {
                if on != self.cursor_shown {
                    self.cursor_shown = on;
                    unsafe {
                        if on { SDL_ShowCursor() } else { SDL_HideCursor() };
                    }
                }
            }
            FromQemu::CursorDefine { width, height, hot_x, hot_y, data } => {
                if self.cursor_image.is_none() {
                    eprintln!("lyon-view: the guest defines its cursor ({width}x{height})");
                }
                self.cursor_image = Some((width, height, hot_x, hot_y, data));
                self.apply_cursor();
            }
        }
    }

    /// The guest's refresh rate is its EDID's, which viogpu3d reads only
    /// when its driver starts. Following the screen, a screen of another
    /// rate (another screen, or its mode changed) is offered to the guest
    /// at once, and QEMU keeps it across guest resets: Windows takes it at
    /// its next start. (Restarting only Windows' display device would do,
    /// but UTM's D3D driver, neptune_umd.dll, faults when its device goes:
    /// Explorer, DWM and every program drawing through it crash.) Not
    /// following, say so, once per screen.
    fn check_refresh(&mut self) {
        let Some(guest) = self.guest_refresh_mhz else { return };
        let display = unsafe { SDL_GetDisplayForWindow(self.win) };
        if display.0 == 0 || display == self.refresh_checked_on {
            return;
        }
        self.refresh_checked_on = display;
        let mode = unsafe { SDL_GetCurrentDisplayMode(display) };
        if mode.is_null() {
            return;
        }
        let mut screen = mode_refresh_mhz(unsafe { &*mode });
        // For trying the path on a host whose screen can't change: the rate
        // to follow in place of the screen's.
        if let Some(r) = std::env::var("LYON_VIEW_FOLLOW_MHZ").ok().and_then(|s| s.parse().ok()) {
            screen = r;
        }
        if screen != 0 && screen.abs_diff(guest) > 500 && self.follow_refresh {
            self.guest_refresh_mhz = Some(screen);
            self.offer_refresh_mhz = Some(screen);
            self.offer_mode(true);
            if let Some(f) = &self.refresh_file
                && let Err(e) = std::fs::write(f, format!("{screen}\n"))
            {
                eprintln!("lyon-view: {}: {e}", f.display());
            }
            eprintln!(
                "lyon-view: this screen runs at {:.3} Hz: offered {}'s display that rate, \
                 which Windows takes when it next starts (Restart in Windows' Start menu)",
                screen as f64 / 1000.0,
                self.name
            );
        } else if screen != 0 && screen.abs_diff(guest) > 500 {
            eprintln!(
                "lyon-view: this screen runs at {:.3} Hz, {}'s display at {:.3} Hz (a set rate): \
                 `lyon-ctl set {} --refresh auto` to follow the screen",
                screen as f64 / 1000.0,
                self.name,
                guest as f64 / 1000.0,
                self.name
            );
        } else if self.trace {
            eprintln!("trace: screen {:.3} Hz, guest {:.3} Hz", screen as f64 / 1000.0, guest as f64 / 1000.0);
        }
    }

    /// The host's Caps Lock and Num Lock, as the guest's LED bits.
    fn host_locks() -> u32 {
        let m = unsafe { SDL_GetModState() }.0;
        let mut l = 0;
        if m & SDL_KMOD_CAPS.0 != 0 {
            l |= lock::CAPS;
        }
        if m & SDL_KMOD_NUM.0 != 0 {
            l |= lock::NUM;
        }
        l
    }

    /// Brings the guest's Caps Lock and Num Lock to the host's (the
    /// keyboard's LEDs are what the user sees): they part when a lock key is
    /// pressed while another window has the keyboard, and when Windows sets
    /// its own at boot or logon. A difference is acted on when two
    /// comparisons 300 ms apart both see it and no key came between, so a
    /// lock key pressed in the window, which the guest's LEDs follow a few
    /// milliseconds later, is never pressed again.
    fn check_locks(&mut self) {
        let now = Instant::now();
        self.lock_check_at = self.focused.then(|| now + Duration::from_secs(1));
        if !self.focused || self.chord || !self.keys.is_empty() {
            self.lock_mismatch = None;
            return;
        }
        let guest = match self.qemu.keyboard_leds() {
            Ok(l) => l,
            Err(_) => return,
        };
        let diff = (Self::host_locks() ^ guest) & (lock::CAPS | lock::NUM);
        if diff == 0 {
            self.lock_mismatch = None;
            return;
        }
        match self.lock_mismatch {
            Some((seen, d)) if d == diff && self.last_key_at < seen => {
                for (led, qnum) in lock::KEYS {
                    if diff & led != 0 {
                        self.qemu.key(qnum, true);
                        self.qemu.key(qnum, false);
                    }
                }
                if self.trace {
                    eprintln!("trace: guest locks {guest:#x} set to the host's {:#x}", Self::host_locks());
                }
                self.lock_mismatch = None;
                self.last_key_at = now;
            }
            _ => {
                if self.trace {
                    eprintln!("trace: locks differ: host {:#x}, guest {guest:#x}", Self::host_locks());
                }
                self.lock_mismatch = Some((now, diff));
                self.lock_check_at = Some(now + Duration::from_millis(300));
            }
        }
    }

    fn key(&mut self, ev: &SDL_KeyboardEvent) {
        self.last_key_at = Instant::now();
        let mods = unsafe { SDL_GetModState() };
        if ev.down && chord_held(mods) {
            if !self.chord {
                self.chord = true;
                self.release_all();
                self.grab(false);
                if self.relative {
                    self.pointer_released = true;
                }
                self.update_relative();
            } else if ev.scancode == SDL_SCANCODE_F && !ev.repeat {
                let on = !self.borderless;
                self.set_borderless(on);
            }
            return;
        }
        if self.chord {
            if !chord_held(mods) && !ev.down {
                // The chord's keys come up: nothing of them reaches the guest.
                let any = mods.0 & (SDL_KMOD_CTRL.0 | SDL_KMOD_ALT.0 | SDL_KMOD_GUI.0);
                if any == 0 {
                    self.chord = false;
                }
            }
            return;
        }
        let code = ev.scancode.0;
        let qnum = if (0..256).contains(&code) { keymap::USB_TO_QNUM[code as usize] as u32 } else { 0 };
        if qnum == 0 {
            return;
        }
        if ev.repeat {
            // The guest's keyboard is QEMU's PS/2 one. A real one repeats a
            // held key itself (typematic), sending its press again; QEMU's
            // doesn't, so the host's repeats go on as presses of a key still
            // down, as QEMU's own windows send them (its keyboard state takes
            // those as autorepeat). Windows sees a real keyboard's repeats.
            if ev.down && self.keys.contains(&qnum) {
                self.qemu.key(qnum, true);
            }
            return;
        }
        if ev.down {
            if self.keys.insert(qnum) {
                self.qemu.key(qnum, true);
            }
        } else if self.keys.remove(&qnum) {
            self.qemu.key(qnum, false);
        }
    }

    fn mouse_button(&mut self, ev: &SDL_MouseButtonEvent) {
        let b = match ev.button as i32 {
            SDL_BUTTON_LEFT => button::LEFT,
            SDL_BUTTON_MIDDLE => button::MIDDLE,
            SDL_BUTTON_RIGHT => button::RIGHT,
            SDL_BUTTON_X1 => button::SIDE,
            SDL_BUTTON_X2 => button::EXTRA,
            _ => return,
        };
        if self.relative {
            self.flush_relative();
        } else {
            if ev.down && self.pointer_released {
                // A click in the window hands a game the mouse again.
                self.pointer_released = false;
            }
            self.pointer(ev.x, ev.y);
        }
        if ev.down {
            if self.buttons.insert(b) {
                self.qemu.button(b, true);
            }
        } else if self.buttons.remove(&b) {
            self.qemu.button(b, false);
        }
    }

    fn wheel(&mut self, ev: &SDL_MouseWheelEvent) {
        let flip = if ev.direction == SDL_MOUSEWHEEL_FLIPPED { -1 } else { 1 };
        let (x, y) = (ev.integer_x * flip, ev.integer_y * flip);
        if self.relative {
            self.flush_relative();
        } else {
            self.pointer(ev.mouse_x, ev.mouse_y);
        }
        let notch = |q: &Qemu, b: u32, n: i32| {
            for _ in 0..n.unsigned_abs().min(20) {
                q.button(b, true);
                q.button(b, false);
            }
        };
        if y > 0 {
            notch(&self.qemu, button::WHEEL_UP, y);
        } else if y < 0 {
            notch(&self.qemu, button::WHEEL_DOWN, y);
        }
        if x > 0 {
            notch(&self.qemu, button::WHEEL_RIGHT, x);
        } else if x < 0 {
            notch(&self.qemu, button::WHEEL_LEFT, x);
        }
    }
}

fn run() -> Result<()> {
    let args = parse_args()?;
    if args.probe {
        return probe();
    }
    let stream = unsafe { UnixStream::from(OwnedFd::from_raw_fd(args.fd)) };

    unsafe {
        SDL_SetHint(SDL_HINT_APP_ID, c"lyon-view".as_ptr());
        SDL_SetHint(SDL_HINT_APP_NAME, c"Lyon".as_ptr());
        // Ctrl+Alt+Super is the viewer's; nothing else of the keyboard is.
        SDL_SetHint(SDL_HINT_ALLOW_ALT_TAB_WHILE_GRABBED, c"0".as_ptr());
        SDL_SetHint(SDL_HINT_MOUSE_FOCUS_CLICKTHROUGH, c"1".as_ptr());
        SDL_SetHint(SDL_HINT_VIDEO_MINIMIZE_ON_FOCUS_LOSS, c"0".as_ptr());
        if !SDL_Init(SDL_INIT_VIDEO) {
            bail!("SDL's video did not start: {}", sdl_error());
        }
        WAKE_EVENT.store(SDL_RegisterEvents(1), Ordering::Relaxed);
    }

    let (qemu, rx) = Qemu::connect(stream, wake)?;
    // lyon-agent: a thread reads its lines, another writes ours.
    let (from_agent, agent_rx) = mpsc::channel::<FromAgent>();
    let files_dir = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("lyon-ctl/clipboard")
        .join(args.name.replace('/', "_"));
    let agent_tx = match qemu.agent_channel().and_then(|port| Ok((port.try_clone()?, port))) {
        Ok((mut out, port)) => {
            let mut receiver = files::Receiver::new(files_dir.clone());
            let trace = std::env::var_os("LYON_VIEW_TRACE").is_some();
            std::thread::spawn(move || {
                use std::io::BufRead;
                let mut started = Instant::now();
                for line in std::io::BufReader::new(port).lines() {
                    let Ok(line) = line else { break };
                    let msg = match agent::parse(&line) {
                        // Files copied in the guest are written here, not
                        // on the main thread.
                        Some(FromAgent::File(f)) => {
                            match receiver.handle(f) {
                                Some(true) if trace => {
                                    eprintln!("trace: files from the guest in {:.2} s", started.elapsed().as_secs_f64())
                                }
                                Some(false) => eprintln!("lyon-view: the files copied in the guest did not all arrive"),
                                _ => {}
                            }
                            continue;
                        }
                        Some(FromAgent::Clip(c)) => {
                            match &c.files {
                                Some(f) => {
                                    started = Instant::now();
                                    receiver.start(f.id)
                                }
                                None => receiver.cancel(),
                            }
                            FromAgent::Clip(c)
                        }
                        Some(m) => m,
                        None => continue,
                    };
                    if from_agent.send(msg).is_err() {
                        break;
                    }
                    wake();
                }
            });
            let (tx, rx) = mpsc::channel::<String>();
            let queued = Arc::new(AtomicUsize::new(0));
            let q = queued.clone();
            std::thread::spawn(move || {
                use std::io::Write;
                for mut line in rx {
                    let n = line.len();
                    line.push('\n');
                    let ok = out.write_all(line.as_bytes()).is_ok();
                    q.fetch_sub(n, Ordering::Relaxed);
                    if !ok {
                        break;
                    }
                }
            });
            Some(files::AgentOut { tx, queued })
        }
        Err(e) => {
            eprintln!("lyon-view: {e:#}: no shared clipboard, and games get the absolute pointer");
            None
        }
    };
    // QEMU's end closing (the VM ended) ends the viewer.
    let hup = unsafe { libc::dup(args.fd) };
    std::thread::spawn(move || {
        let mut p = libc::pollfd { fd: hup, events: libc::POLLRDHUP, revents: 0 };
        loop {
            let r = unsafe { libc::poll(&mut p, 1, -1) };
            if r > 0 && p.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0 {
                break;
            }
        }
        QEMU_GONE.store(true, Ordering::SeqCst);
        let mut ev: SDL_Event = unsafe { std::mem::zeroed() };
        ev.r#type = SDL_EVENT_QUIT.0;
        unsafe { SDL_PushEvent(&mut ev) };
    });

    let display = unsafe { SDL_GetPrimaryDisplay() };
    // The screen's pixels to a point: the desktop mode's density (on Wayland
    // the content scale reads 1 before a window is on the screen).
    let scale = unsafe {
        let mode = SDL_GetDesktopDisplayMode(display);
        let density = if mode.is_null() { 1.0 } else { (*mode).pixel_density };
        density.max(SDL_GetDisplayContentScale(display)).max(1.0)
    };
    let mut usable = SDL_Rect { x: 0, y: 0, w: 0, h: 0 };
    unsafe { SDL_GetDisplayUsableBounds(display, &mut usable) };
    // The window opens at the configured mode's pixels, shrunk to fit the
    // screen less room for the title bar and a panel.
    let mut pw = args.width as f32 / scale;
    let mut ph = args.height as f32 / scale;
    if usable.w > 0 && usable.h > 48 {
        let s = (usable.w as f32 / pw).min((usable.h - 48) as f32 / ph).min(1.0);
        pw *= s;
        ph *= s;
    }
    let title = CString::new(format!("{} — Lyon", args.name))?;
    let win = unsafe {
        SDL_CreateWindow(
            title.as_ptr(),
            pw.round() as i32,
            ph.round() as i32,
            SDL_WINDOW_VULKAN | SDL_WINDOW_RESIZABLE | SDL_WINDOW_HIGH_PIXEL_DENSITY | SDL_WINDOW_HIDDEN,
        )
    };
    if win.is_null() {
        bail!("SDL could not make a window: {}", sdl_error());
    }

    let mut n = 0u32;
    let exts = unsafe { SDL_Vulkan_GetInstanceExtensions(&mut n) };
    if exts.is_null() {
        bail!("SDL names no Vulkan instance extensions: {}", sdl_error());
    }
    let exts: Vec<*const c_char> = unsafe { std::slice::from_raw_parts(exts, n as usize) }.to_vec();
    let renderer = Renderer::new(&exts, |instance| {
        let mut surface = ash::vk::SurfaceKHR::null();
        if unsafe { SDL_Vulkan_CreateSurface(win, instance.handle(), std::ptr::null(), &mut surface) } {
            Ok(surface)
        } else {
            Err(anyhow!("SDL could not make the window's Vulkan surface: {}", sdl_error()))
        }
    })?;

    let mut v = Viewer {
        name: args.name.clone(),
        win,
        qemu,
        renderer,
        keys: BTreeSet::new(),
        buttons: BTreeSet::new(),
        grabbed: false,
        chord: false,
        borderless: false,
        occluded: false,
        focused: false,
        last_pos: None,
        guest_refresh_mhz: args.guest_refresh_mhz,
        follow_refresh: args.follow_refresh,
        offer_refresh_mhz: if args.follow_refresh { args.guest_refresh_mhz } else { None },
        refresh_file: args.refresh_file.clone(),
        refresh_checked_on: SDL_DisplayID(0),
        last_key_at: Instant::now(),
        lock_check_at: None,
        lock_mismatch: None,
        cursor: std::ptr::null_mut(),
        cursor_image: None,
        cursor_shown: true,
        ui_info_at: None,
        offered: (0, 0),
        nudge: false,
        last_offer: Instant::now(),
        driver_since: None,
        driver_scanout: false,
        shown_once: false,
        size_settles: Instant::now() + Duration::from_secs(3),
        want_pixels: (args.width, args.height),
        dump_dir: std::env::var_os("LYON_VIEW_DUMP_DIR").map(Into::into),
        dumps: 0,
        pending_dump: false,
        last_modifier: None,
        told_implicit: false,
        stats: (0, 0, 0),
        stats_at: Instant::now(),
        last_frame: None,
        gaps: Vec::new(),
        agent_tx,
        files_dir,
        out_generation: Arc::new(AtomicU64::new(0)),
        image_id: 0,
        agent_seen: false,
        guest_pointer: None,
        clipboard_on: args.clipboard,
        last_clip: None,
        clip_pending: None,
        relative: false,
        pointer_released: false,
        rel_acc: (0.0, 0.0),
        nudged: false,
        pulled_steps: std::env::var("LYON_VIEW_PULLED_STEPS").is_ok_and(|v| v == "1"),
        opened: Instant::now(),
        trace: std::env::var_os("LYON_VIEW_TRACE").is_some(),
        trace_last: None,
        trace_repeats: 0,
    };
    match v.qemu.console_size() {
        Ok((w, h)) => eprintln!("lyon-view: guest console {w}x{h}"),
        Err(e) => eprintln!("lyon-view: guest console size: {e:#}"),
    }
    if args.borderless {
        v.set_borderless(true);
    }
    unsafe { SDL_ShowWindow(win) };
    v.ui_info_at = Some(Instant::now() + Duration::from_millis(300));

    let wake_ty = WAKE_EVENT.load(Ordering::Relaxed);
    let mut ev: SDL_Event = unsafe { std::mem::zeroed() };
    'outer: loop {
        let timeout = [v.ui_info_at, v.lock_check_at]
            .into_iter()
            .flatten()
            .map(|t| t.saturating_duration_since(Instant::now()).as_millis().min(500) as i32)
            .min()
            .unwrap_or(500);
        let got = unsafe { SDL_WaitEventTimeout(&mut ev, timeout.max(1)) };
        let mut next = got;
        while next {
            let ty = unsafe { ev.r#type };
            match SDL_EventType(ty) {
                SDL_EVENT_QUIT | SDL_EVENT_WINDOW_CLOSE_REQUESTED => break 'outer,
                SDL_EVENT_KEY_DOWN | SDL_EVENT_KEY_UP => {
                    if v.focused {
                        let k = unsafe { ev.key };
                        v.key(&k);
                    }
                }
                SDL_EVENT_MOUSE_MOTION => {
                    let m = unsafe { ev.motion };
                    if v.relative || v.nudged {
                        v.rel_acc.0 += m.xrel;
                        v.rel_acc.1 += m.yrel;
                    } else {
                        v.pointer(m.x, m.y);
                    }
                }
                SDL_EVENT_MOUSE_BUTTON_DOWN | SDL_EVENT_MOUSE_BUTTON_UP => {
                    let b = unsafe { ev.button };
                    v.mouse_button(&b);
                }
                SDL_EVENT_MOUSE_WHEEL => {
                    let w = unsafe { ev.wheel };
                    v.wheel(&w);
                }
                SDL_EVENT_WINDOW_FOCUS_GAINED => {
                    v.focused = true;
                    v.chord = false;
                    v.pointer_released = false;
                    v.grab(true);
                    // Wayland tells the lock state just after the focus.
                    v.lock_mismatch = None;
                    v.lock_check_at = Some(Instant::now() + Duration::from_millis(100));
                    if let Some(c) = v.clip_pending.take() {
                        v.set_host_clipboard(c);
                    }
                }
                SDL_EVENT_WINDOW_FOCUS_LOST => {
                    v.focused = false;
                    v.release_all();
                    v.grab(false);
                }
                SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED | SDL_EVENT_WINDOW_DISPLAY_SCALE_CHANGED => {
                    if v.trace {
                        let (w, h) = v.pixels();
                        let d = unsafe { SDL_GetWindowPixelDensity(v.win) };
                        eprintln!("trace: window {w}x{h} pixels, density {d}");
                    }
                    v.keep_pixels();
                    v.renderer.resized();
                    v.redraw();
                    v.apply_cursor();
                    v.ui_info_at = Some(Instant::now() + Duration::from_millis(250));
                }
                SDL_EVENT_WINDOW_ENTER_FULLSCREEN => v.borderless = true,
                SDL_EVENT_WINDOW_LEAVE_FULLSCREEN => v.borderless = false,
                SDL_EVENT_WINDOW_OCCLUDED | SDL_EVENT_WINDOW_HIDDEN | SDL_EVENT_WINDOW_MINIMIZED => {
                    v.occluded = true;
                }
                SDL_EVENT_WINDOW_EXPOSED | SDL_EVENT_WINDOW_SHOWN | SDL_EVENT_WINDOW_RESTORED => {
                    v.check_refresh();
                    v.occluded = false;
                    v.redraw();
                }
                SDL_EVENT_WINDOW_MOUSE_LEAVE => v.last_pos = None,
                SDL_EVENT_WINDOW_DISPLAY_CHANGED => v.check_refresh(),
                SDL_EVENT_DISPLAY_CURRENT_MODE_CHANGED => {
                    // The same screen, at another rate perhaps.
                    v.refresh_checked_on = SDL_DisplayID(0);
                    v.check_refresh();
                }
                SDL_EVENT_CLIPBOARD_UPDATE => {
                    if !unsafe { ev.clipboard }.owner {
                        v.host_clipboard_changed();
                    }
                }
                _ if ty == wake_ty => {}
                _ => {}
            }
            next = unsafe { SDL_PollEvent(&mut ev) };
        }
        v.flush_relative();
        while let Ok(msg) = agent_rx.try_recv() {
            v.agent_said(msg);
        }
        v.update_relative();
        loop {
            match rx.try_recv() {
                Ok(msg) => v.handle_qemu(msg),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'outer,
            }
        }
        if v.ui_info_at.is_some_and(|t| Instant::now() >= t) {
            v.ui_info_at = None;
            v.offer_mode(false);
        }
        v.reoffer_if_needed();
        if v.lock_check_at.is_some_and(|t| Instant::now() >= t) {
            v.check_locks();
        }
        if v.dump_dir.is_some() {
            v.maybe_dump(false);
        }
    }

    v.release_all();
    v.pointer_released = true;
    v.update_relative();
    v.grab(false);
    if QEMU_GONE.load(Ordering::SeqCst) {
        eprintln!("lyon-view: {} ended; its window closes", args.name);
    } else {
        eprintln!(
            "lyon-view: window closed; {} keeps running (`lyon-ctl view {}` opens it again)",
            args.name, args.name
        );
    }
    drop(v);
    unsafe {
        SDL_DestroyWindow(win);
        SDL_Quit();
    }
    Ok(())
}

fn main() {
    if let Err(e) = run().context("lyon-view") {
        eprintln!("{e:#}");
        std::process::exit(1);
    }
}

