//! Minimal clients for QEMU's QMP and the QEMU guest agent, both JSON lines
//! over a Unix socket.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub struct Qmp {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Qmp {
    pub fn connect(path: &Path) -> Result<Self> {
        let stream = UnixStream::connect(path)
            .with_context(|| format!("connecting to QMP at {}", path.display()))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let writer = stream.try_clone()?;
        let mut qmp = Self { reader: BufReader::new(stream), writer };
        let greeting = qmp.read_message()?;
        if greeting.get("QMP").is_none() {
            bail!("unexpected QMP greeting: {greeting}");
        }
        qmp.execute("qmp_capabilities", json!({}))?;
        Ok(qmp)
    }

    fn read_message(&mut self) -> Result<Value> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            bail!("QMP connection closed");
        }
        Ok(serde_json::from_str(&line)?)
    }

    /// Runs a command and returns its `return` value, skipping events.
    pub fn execute(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let msg = json!({ "execute": command, "arguments": arguments });
        writeln!(self.writer, "{msg}")?;
        loop {
            let reply = self.read_message()?;
            if reply.get("event").is_some() {
                continue;
            }
            if let Some(err) = reply.get("error") {
                bail!("QMP {command}: {}", err["desc"].as_str().unwrap_or("error"));
            }
            return Ok(reply.get("return").cloned().unwrap_or(Value::Null));
        }
    }

    /// Runs a command with `fd` passed alongside (SCM_RIGHTS), as `getfd`
    /// takes it.
    pub fn execute_with_fd(&mut self, command: &str, arguments: Value, fd: RawFd) -> Result<Value> {
        let msg = format!("{}\n", json!({ "execute": command, "arguments": arguments }));
        let mut iov = libc::iovec { iov_base: msg.as_ptr() as *mut _, iov_len: msg.len() };
        let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
        let mut cbuf = vec![0u8; space];
        let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1;
        hdr.msg_control = cbuf.as_mut_ptr() as *mut _;
        hdr.msg_controllen = space as _;
        unsafe {
            let c = libc::CMSG_FIRSTHDR(&hdr);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(c) as *mut RawFd, fd);
        }
        let n = unsafe { libc::sendmsg(self.writer.as_raw_fd(), &hdr, 0) };
        if n < 0 || n as usize != msg.len() {
            bail!("QMP {command}: sending: {}", std::io::Error::last_os_error());
        }
        loop {
            let reply = self.read_message()?;
            if reply.get("event").is_some() {
                continue;
            }
            if let Some(err) = reply.get("error") {
                bail!("QMP {command}: {}", err["desc"].as_str().unwrap_or("error"));
            }
            return Ok(reply.get("return").cloned().unwrap_or(Value::Null));
        }
    }

    pub fn send_key(&mut self, qcode: &str) -> Result<()> {
        self.execute(
            "send-key",
            json!({ "keys": [{ "type": "qcode", "data": qcode }] }),
        )?;
        Ok(())
    }
}

/// The guest agent (qemu-ga in the guest, on a virtio-serial port).
pub struct GuestAgent {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl GuestAgent {
    pub fn connect(path: &Path, timeout: Duration) -> Result<Self> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(timeout))?;
        let writer = stream.try_clone()?;
        Ok(Self { reader: BufReader::new(stream), writer })
    }

    /// `guest-sync-delimited` flushes whatever an earlier client left in the
    /// channel, so the next reply is ours. Fails if no agent is listening.
    pub fn sync(&mut self) -> Result<()> {
        let id = std::process::id() as u64 ^ 0x6c796f6e;
        let msg = json!({ "execute": "guest-sync-delimited", "arguments": { "id": id } });
        // 0xFF tells the agent to drop any partial input before the command.
        self.writer.write_all(&[0xff])?;
        writeln!(self.writer, "{msg}")?;
        let mut buf = Vec::new();
        loop {
            buf.clear();
            if self.reader.read_until(b'\n', &mut buf)? == 0 {
                bail!("guest agent channel closed");
            }
            let text = String::from_utf8_lossy(&buf);
            let text = text.trim_start_matches('\u{fffd}').trim();
            if let Ok(v) = serde_json::from_str::<Value>(text)
                && v["return"].as_u64() == Some(id)
            {
                return Ok(());
            }
        }
    }

    pub fn execute(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let msg = json!({ "execute": command, "arguments": arguments });
        writeln!(self.writer, "{msg}")?;
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            bail!("guest agent channel closed");
        }
        let reply: Value = serde_json::from_str(line.trim())?;
        if let Some(err) = reply.get("error") {
            bail!("guest agent {command}: {}", err["desc"].as_str().unwrap_or("error"));
        }
        Ok(reply.get("return").cloned().unwrap_or(Value::Null))
    }

    /// Reads a whole guest file (small ones: logs).
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>> {
        let handle = self.execute("guest-file-open", json!({ "path": path, "mode": "rb" }))?;
        let mut out = Vec::new();
        let result = (|| -> Result<()> {
            loop {
                let chunk = self.execute(
                    "guest-file-read",
                    json!({ "handle": handle, "count": 48 * 1024 }),
                )?;
                if let Some(b64) = chunk["buf-b64"].as_str() {
                    out.extend(base64_decode(b64)?);
                }
                if chunk["eof"].as_bool().unwrap_or(true) {
                    return Ok(());
                }
            }
        })();
        let _ = self.execute("guest-file-close", json!({ "handle": handle }));
        result.map(|()| out)
    }

    /// Writes a whole guest file, replacing it.
    pub fn write_file(&mut self, path: &str, data: &[u8]) -> Result<()> {
        let handle = self.execute("guest-file-open", json!({ "path": path, "mode": "wb" }))?;
        let result = data.chunks(48 * 1024).try_for_each(|chunk| {
            self.execute("guest-file-write", json!({ "handle": handle, "buf-b64": base64_encode(chunk) }))
                .map(drop)
        });
        let closed = self.execute("guest-file-close", json!({ "handle": handle }));
        result.and(closed.map(drop)).with_context(|| format!("writing {path} in the guest"))
    }

    /// Runs a program in the guest (as the agent's account, SYSTEM) and
    /// waits for it: its exit code and its output, both streams.
    pub fn exec(&mut self, program: &str, args: &[&str], timeout: Duration) -> Result<(i64, String)> {
        let started = self.execute(
            "guest-exec",
            json!({ "path": program, "arg": args, "capture-output": true }),
        )?;
        let pid = started["pid"].as_i64().context("guest-exec gave no pid")?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let st = self.execute("guest-exec-status", json!({ "pid": pid }))?;
            if st["exited"].as_bool() == Some(true) {
                let mut out = Vec::new();
                for key in ["out-data", "err-data"] {
                    if let Some(b64) = st[key].as_str() {
                        out.extend(base64_decode(b64)?);
                    }
                }
                return Ok((st["exitcode"].as_i64().unwrap_or(-1), String::from_utf8_lossy(&out).into_owned()));
            }
            if std::time::Instant::now() > deadline {
                bail!("{program} still runs in the guest after {}s", timeout.as_secs());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

fn base64_encode(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(s: &str) -> Result<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let bytes: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let mut acc = 0u32;
        let mut n = 0;
        for &c in chunk {
            if c == b'=' {
                break;
            }
            acc = (acc << 6) | val(c).context("bad base64 from guest agent")?;
            n += 1;
        }
        acc <<= 6 * (4 - n);
        let b = acc.to_be_bytes();
        out.extend_from_slice(&b[1..n.max(1)]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64() {
        assert_eq!(super::base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(super::base64_decode("aGVsbG8h").unwrap(), b"hello!");
        assert_eq!(super::base64_decode("aGk=").unwrap(), b"hi");
        for s in [&b""[..], b"h", b"hi", b"hello", b"hello!", &[0xff, 0x00, 0x80, 0x7f]] {
            assert_eq!(super::base64_decode(&super::base64_encode(s)).unwrap(), s);
        }
        assert_eq!(super::base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(super::base64_decode("").unwrap(), b"");
    }
}
