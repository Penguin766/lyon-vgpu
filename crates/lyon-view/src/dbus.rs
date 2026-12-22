//! QEMU's D-Bus display (`-display dbus,p2p=on`), peer to peer.
//!
//! `lyon-ctl` hands the viewer one end of a socket pair whose other end it
//! gave QEMU with QMP `add_client`. On it the viewer is a D-Bus client of
//! QEMU's `org.qemu.Display1` objects: the console, its keyboard and mouse.
//! For the picture the viewer registers a listener: a second socket pair,
//! one end passed with `Console.RegisterListener`, on which QEMU calls the
//! viewer's `org.qemu.Display1.Listener` object for every scanout, update
//! and cursor change. Those calls reach the window's thread as `FromQemu`
//! messages over a channel, each followed by a wake-up of SDL's event loop.

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;

use anyhow::{Context, Result};
use futures_channel::oneshot;
use zbus::blocking::Connection;
use zbus::message::Flags;
use zbus::zvariant::{Fd, OwnedValue};
use zbus::{Message, interface};

const CONSOLE: &str = "/org/qemu/Display1/Console_0";
const LISTENER: &str = "/org/qemu/Display1/Listener";
const IF_CONSOLE: &str = "org.qemu.Display1.Console";
const IF_UIINFO: &str = "org.qemu.Display1.UIInfo";
const IF_KEYBOARD: &str = "org.qemu.Display1.Keyboard";
const IF_MOUSE: &str = "org.qemu.Display1.Mouse";
const IF_CHARDEV: &str = "org.qemu.Display1.Chardev";
/// lyon-ctl's `-chardev dbus,id=lyonagent`: the guest's lyon-agent.
const AGENT_CHARDEV: &str = "/org/qemu/Display1/Chardev_lyonagent";

/// QEMU's mouse buttons (`InputButton`).
pub mod button {
    pub const LEFT: u32 = 0;
    pub const MIDDLE: u32 = 1;
    pub const RIGHT: u32 = 2;
    pub const WHEEL_UP: u32 = 3;
    pub const WHEEL_DOWN: u32 = 4;
    pub const SIDE: u32 = 5;
    pub const EXTRA: u32 = 6;
    pub const WHEEL_LEFT: u32 = 7;
    pub const WHEEL_RIGHT: u32 = 8;
}

/// What QEMU tells the window.
pub enum FromQemu {
    /// The scanout is now this dmabuf (a guest surface on the host GPU).
    ScanoutDmabuf {
        fd: OwnedFd,
        width: u32,
        height: u32,
        stride: u32,
        fourcc: u32,
        modifier: u64,
        y0_top: bool,
    },
    /// The dmabuf scanout changed. QEMU holds the guest's next frame until
    /// `done` is sent: the window sends it once it has copied the frame.
    /// `at`: when the D-Bus thread got it (LYON_VIEW_TRACE's gaps are
    /// measured from it, apart from the main loop's lag).
    UpdateDmabuf { done: oneshot::Sender<()>, at: std::time::Instant },
    /// A scanout in memory (the firmware's and the boot's screens).
    Scanout {
        width: u32,
        height: u32,
        stride: u32,
        format: u32,
        data: Vec<u8>,
    },
    /// A part of the memory scanout changed.
    Update {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        stride: u32,
        format: u32,
        data: Vec<u8>,
    },
    /// No scanout: the guest turned its display off.
    Disable,
    /// The guest's cursor: shown or hidden.
    MouseSet { on: bool },
    /// The guest's cursor image: ARGB8888 pixels.
    CursorDefine {
        width: i32,
        height: i32,
        hot_x: i32,
        hot_y: i32,
        data: Vec<u8>,
    },
}

struct Listener {
    tx: mpsc::Sender<FromQemu>,
    wake: fn(),
}

impl Listener {
    fn send(&self, msg: FromQemu) {
        if self.tx.send(msg).is_ok() {
            (self.wake)();
        }
    }
}

#[interface(name = "org.qemu.Display1.Listener")]
impl Listener {
    async fn scanout(&self, width: u32, height: u32, stride: u32, pixman_format: u32, data: Vec<u8>) {
        self.send(FromQemu::Scanout { width, height, stride, format: pixman_format, data });
    }

    #[allow(clippy::too_many_arguments)]
    async fn update(
        &self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        stride: u32,
        pixman_format: u32,
        data: Vec<u8>,
    ) {
        self.send(FromQemu::Update { x, y, width, height, stride, format: pixman_format, data });
    }

    #[zbus(name = "ScanoutDMABUF")]
    #[allow(clippy::too_many_arguments)]
    async fn scanout_dmabuf(
        &self,
        dmabuf: zbus::zvariant::OwnedFd,
        width: u32,
        height: u32,
        stride: u32,
        fourcc: u32,
        modifier: u64,
        y0_top: bool,
    ) {
        self.send(FromQemu::ScanoutDmabuf {
            fd: dmabuf.into(),
            width,
            height,
            stride,
            fourcc,
            modifier,
            y0_top,
        });
    }

    #[zbus(name = "UpdateDMABUF")]
    async fn update_dmabuf(&self, _x: i32, _y: i32, _width: i32, _height: i32) {
        let (done, wait) = oneshot::channel();
        self.send(FromQemu::UpdateDmabuf { done, at: std::time::Instant::now() });
        // The reply is what lets QEMU go on with the guest's next frame.
        let _ = wait.await;
    }

    async fn disable(&self) {
        self.send(FromQemu::Disable);
    }

    async fn mouse_set(&self, _x: i32, _y: i32, on: i32) {
        self.send(FromQemu::MouseSet { on: on != 0 });
    }

    async fn cursor_define(&self, width: i32, height: i32, hot_x: i32, hot_y: i32, data: Vec<u8>) {
        self.send(FromQemu::CursorDefine { width, height, hot_x, hot_y, data });
    }

    #[zbus(property)]
    async fn interfaces(&self) -> Vec<String> {
        // lyon's QEMU patch: the boot's 2D screens as memory, not textures
        // (patches/qemu/0016).
        vec!["org.lyonvgpu.Display1.Listener.MemorySurfaces".into()]
    }
}

/// The viewer's side of QEMU's display.
pub struct Qemu {
    conn: Connection,
    _listener: Connection,
}

impl Qemu {
    /// Connects over `stream` and registers the listener, whose calls come
    /// out of `rx` (each followed by `wake()`).
    pub fn connect(stream: UnixStream, wake: fn()) -> Result<(Qemu, mpsc::Receiver<FromQemu>)> {
        let conn = zbus::blocking::connection::Builder::async_io_unix_stream(stream)
            .p2p()
            .build()
            .context("connecting to QEMU's D-Bus display")?;
        let (ours, theirs) = UnixStream::pair()?;
        conn.call_method(
            None::<&str>,
            CONSOLE,
            Some(IF_CONSOLE),
            "RegisterListener",
            &(Fd::from(theirs.as_fd()),),
        )
        .context("registering the display listener")?;
        drop(theirs);
        // QEMU answers RegisterListener first, then waits on its end of the
        // pair as the D-Bus server of the listener connection.
        let (tx, rx) = mpsc::channel();
        let listener = zbus::blocking::connection::Builder::async_io_unix_stream(ours)
            .p2p()
            .serve_at(LISTENER, Listener { tx, wake })?
            .build()
            .context("serving the display listener")?;
        Ok((Qemu { conn, _listener: listener }, rx))
    }

    fn property(&self, iface: &str, name: &str) -> Result<OwnedValue> {
        let reply = self.conn.call_method(
            None::<&str>,
            CONSOLE,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(iface, name),
        )?;
        Ok(reply.body().deserialize::<OwnedValue>()?)
    }

    /// The guest keyboard's lock LEDs: Scroll 1, Num 2, Caps 4.
    pub fn keyboard_leds(&self) -> Result<u32> {
        Ok(self.property(IF_KEYBOARD, "Modifiers")?.try_into()?)
    }

    /// The console's current size, in guest pixels.
    pub fn console_size(&self) -> Result<(u32, u32)> {
        let w: u32 = self.property(IF_CONSOLE, "Width")?.try_into()?;
        let h: u32 = self.property(IF_CONSOLE, "Height")?.try_into()?;
        Ok((w, h))
    }

    /// A call whose answer nobody waits for: input, in order on the
    /// connection, without a round trip per event.
    fn send<B>(&self, iface: &str, method: &str, body: &B)
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let msg = Message::method_call(CONSOLE, method)
            .and_then(|b| b.interface(iface))
            .and_then(|b| b.with_flags(Flags::NoReplyExpected))
            .and_then(|b| b.build(body));
        match msg {
            Ok(msg) => {
                if let Err(e) = self.conn.send(&msg) {
                    eprintln!("lyon-view: {iface}.{method}: {e}");
                }
            }
            Err(e) => eprintln!("lyon-view: {iface}.{method}: {e}"),
        }
    }

    /// Offers the guest a mode of `width` × `height` pixels on a screen of
    /// that many millimetres and, if `refresh_mhz` is given, that refresh
    /// rate. `UIInfo.Apply` changes only what it is given; the older
    /// `Console.SetUIInfo` would set the rate to none each time, which
    /// virtio-gpu takes as the rate the VM was started with.
    pub fn set_ui_info(&self, width: u32, height: u32, width_mm: u16, height_mm: u16, refresh_mhz: Option<u32>) {
        use zbus::zvariant::Value;
        let mut info: std::collections::HashMap<&str, Value> = [
            ("width_mm", Value::from(width_mm)),
            ("height_mm", Value::from(height_mm)),
            ("xoff", Value::from(0i32)),
            ("yoff", Value::from(0i32)),
            ("width", Value::from(width)),
            ("height", Value::from(height)),
        ]
        .into_iter()
        .collect();
        if let Some(r) = refresh_mhz {
            info.insert("refresh_rate", Value::from(r));
        }
        self.send(IF_UIINFO, "Apply", &(info,));
    }

    pub fn key(&self, qnum: u32, down: bool) {
        self.send(IF_KEYBOARD, if down { "Press" } else { "Release" }, &(qnum,));
    }

    pub fn button(&self, button: u32, down: bool) {
        self.send(IF_MOUSE, if down { "Press" } else { "Release" }, &(button,));
    }

    pub fn move_to(&self, x: u32, y: u32) {
        self.send(IF_MOUSE, "SetAbsPosition", &(x, y));
    }

    /// Motion for the guest's relative mouse (lyon-ctl's `usb-mouse`).
    pub fn move_by(&self, dx: i32, dy: i32) {
        self.send(IF_MOUSE, "RelMotion", &(dx, dy));
    }

    /// The stream of the guest's lyon-agent port, `org.lyonvgpu.agent.0`,
    /// both ways. Fails on a VM started without the port.
    pub fn agent_channel(&self) -> Result<UnixStream> {
        let (ours, theirs) = UnixStream::pair()?;
        self.conn
            .call_method(None::<&str>, AGENT_CHARDEV, Some(IF_CHARDEV), "Register", &(Fd::from(theirs.as_fd()),))
            .context("opening lyon-agent's port")?;
        Ok(ours)
    }
}
