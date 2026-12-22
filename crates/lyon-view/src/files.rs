//! Files on the clipboard. Files copied on one side are sent whole over the
//! agent's channel when copied, and land in a staging folder on the other,
//! whose clipboard then lists them. The messages (guest/lyon-agent has the
//! same on its side):
//!
//!   clip … files=<base64 of "id\ttotal-bytes\nname\nname…">
//!       The clipboard holds a set of files; its entries follow.
//!   fdir id=<id> path=<base64>            a folder, path '/'-separated
//!   fput id=<id> path=<base64> size=<n>   a file; its bytes follow
//!   fdata id=<id> b=<base64>              the next bytes of the file
//!   fend id=<id> ok=<0|1>                 the set is complete (or not)
//!
//! A set is written to `<id>.part` and renamed to `<id>` when complete, so a
//! paste before then finds no file rather than half of one.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;

/// The most a set of files may hold.
pub const MAX_SET_BYTES: u64 = 4 << 30;
/// Raw bytes per `fdata` line.
const CHUNK: usize = 256 << 10;
/// A sender waits while this much is queued for the channel.
const QUEUE_LIMIT: usize = 8 << 20;

/// A set of files as the clipboard names it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FileSet {
    pub id: u64,
    pub total: u64,
    /// The copied items' names: the set's top-level files and folders.
    pub names: Vec<String>,
}

impl FileSet {
    pub fn encode(&self) -> String {
        let mut s = format!("{}\t{}", self.id, self.total);
        for n in &self.names {
            s.push('\n');
            s.push_str(n);
        }
        B64.encode(s.as_bytes())
    }

    pub fn decode(data: &[u8]) -> Option<FileSet> {
        let s = std::str::from_utf8(data).ok()?;
        let mut lines = s.split('\n');
        let (id, total) = lines.next()?.split_once('\t')?;
        let names: Vec<String> = lines.filter(|n| !n.is_empty()).map(str::to_string).collect();
        (!names.is_empty()).then_some(FileSet { id: id.parse().ok()?, total: total.parse().ok()?, names })
    }
}

/// A message about a set's entries.
#[derive(Debug, PartialEq)]
pub enum FileMsg {
    Dir { id: u64, path: String },
    Put { id: u64, path: String, size: u64 },
    Data { id: u64, bytes: Vec<u8> },
    End { id: u64, ok: bool },
}

pub fn parse(kind: &str, words: std::str::SplitAsciiWhitespace) -> Option<FileMsg> {
    let (mut id, mut path, mut size, mut bytes, mut ok) = (None, None, None, None, None);
    for (k, v) in words.filter_map(|w| w.split_once('=')) {
        match k {
            "id" => id = v.parse().ok(),
            "path" => path = B64.decode(v).ok().and_then(|b| String::from_utf8(b).ok()),
            "size" => size = v.parse().ok(),
            "b" => bytes = B64.decode(v).ok(),
            "ok" => ok = Some(v == "1"),
            _ => {}
        }
    }
    let id = id?;
    match kind {
        "fdir" => Some(FileMsg::Dir { id, path: path? }),
        "fput" => Some(FileMsg::Put { id, path: path?, size: size? }),
        "fdata" => Some(FileMsg::Data { id, bytes: bytes? }),
        "fend" => Some(FileMsg::End { id, ok: ok? }),
        _ => None,
    }
}

/// A received path's parts, if every one is a plain name: nothing that
/// climbs out of the set or names a root.
fn safe_parts(path: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = path.split('/').collect();
    let ok = parts.iter().all(|p| !p.is_empty() && *p != "." && *p != ".." && !p.contains('\0') && !p.contains('\\'));
    ok.then_some(parts)
}

/// The staging folder: received sets, the latest kept.
pub struct Receiver {
    dir: PathBuf,
    cur: Option<Incoming>,
}

struct Incoming {
    id: u64,
    part: PathBuf,
    file: Option<(File, u64)>,
    failed: bool,
}

impl Receiver {
    /// Empties `dir`: a set from an earlier run is no longer on any clipboard.
    pub fn new(dir: PathBuf) -> Self {
        let _ = fs::remove_dir_all(&dir);
        Receiver { dir, cur: None }
    }

    #[cfg(test)]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where set `id` is once complete.
    pub fn set_dir(dir: &Path, id: u64) -> PathBuf {
        dir.join(id.to_string())
    }

    /// A new set: earlier ones go.
    pub fn start(&mut self, id: u64) {
        self.cur = None;
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for e in entries.flatten() {
                let _ = fs::remove_dir_all(e.path());
            }
        }
        let part = self.dir.join(format!("{id}.part"));
        let failed = fs::create_dir_all(&part).is_err();
        self.cur = Some(Incoming { id, part, file: None, failed });
    }

    /// The clipboard moved on: a set still arriving is dropped.
    pub fn cancel(&mut self) {
        if let Some(c) = self.cur.take() {
            let _ = fs::remove_dir_all(&c.part);
        }
    }

    /// Handles one message; `Some(ok)` when it ended the current set.
    pub fn handle(&mut self, msg: FileMsg) -> Option<bool> {
        let id = match &msg {
            FileMsg::Dir { id, .. } | FileMsg::Put { id, .. } | FileMsg::Data { id, .. } | FileMsg::End { id, .. } => *id,
        };
        let c = self.cur.as_mut().filter(|c| c.id == id)?;
        match msg {
            FileMsg::Dir { path, .. } => {
                if !c.failed {
                    c.failed = safe_parts(&path).is_none_or(|p| fs::create_dir_all(c.part.join(p.join("/"))).is_err());
                }
            }
            FileMsg::Put { path, size, .. } => {
                c.failed |= c.file.as_ref().is_some_and(|(_, left)| *left > 0);
                c.file = None;
                if !c.failed {
                    let opened = safe_parts(&path).and_then(|p| {
                        let target = c.part.join(p.join("/"));
                        fs::create_dir_all(target.parent()?).ok()?;
                        File::create(target).ok()
                    });
                    match opened {
                        Some(f) => c.file = (size > 0).then_some((f, size)),
                        None => c.failed = true,
                    }
                }
            }
            FileMsg::Data { bytes, .. } => {
                if !c.failed {
                    let wrote = match c.file.as_mut() {
                        Some((f, left)) if bytes.len() as u64 <= *left => match f.write_all(&bytes) {
                            Ok(()) => {
                                *left -= bytes.len() as u64;
                                Some(*left)
                            }
                            Err(_) => None,
                        },
                        _ => None,
                    };
                    match wrote {
                        Some(0) => c.file = None,
                        Some(_) => {}
                        None => c.failed = true,
                    }
                }
            }
            FileMsg::End { ok, .. } => {
                let c = self.cur.take()?;
                let done = ok && !c.failed && c.file.is_none() && fs::rename(&c.part, Self::set_dir(&self.dir, c.id)).is_ok();
                if !done {
                    let _ = fs::remove_dir_all(&c.part);
                }
                return Some(done);
            }
        }
        None
    }
}

/// One entry of a set to send.
#[derive(Debug, PartialEq)]
enum Entry {
    Dir(String),
    File(String, PathBuf, u64),
}

/// A set of host files, walked.
#[derive(Debug)]
pub struct Outgoing {
    pub set: FileSet,
    entries: Vec<Entry>,
}

/// Walks the copied paths: folders whole, symbolic links to folders
/// skipped (they could loop), names made unique at the top.
pub fn walk(paths: &[PathBuf], id: u64) -> io::Result<Outgoing> {
    fn add(entries: &mut Vec<Entry>, total: &mut u64, rel: String, path: &Path, top: bool) -> io::Result<()> {
        let link = fs::symlink_metadata(path)?;
        let meta = fs::metadata(path)?;
        if meta.is_dir() {
            if link.file_type().is_symlink() && !top {
                return Ok(());
            }
            entries.push(Entry::Dir(rel.clone()));
            let mut children: Vec<_> = fs::read_dir(path)?.collect::<Result<_, _>>()?;
            children.sort_by_key(|e| e.file_name());
            for e in children {
                let name = e.file_name().to_string_lossy().into_owned();
                add(entries, total, format!("{rel}/{name}"), &e.path(), false)?;
            }
        } else if meta.is_file() {
            *total += meta.len();
            entries.push(Entry::File(rel, path.to_path_buf(), meta.len()));
        }
        Ok(())
    }
    let (mut entries, mut total, mut names) = (Vec::new(), 0u64, Vec::<String>::new());
    for p in paths {
        let Some(base) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let mut name = base.clone();
        let mut n = 2;
        while names.contains(&name) {
            name = format!("{base} ({n})");
            n += 1;
        }
        add(&mut entries, &mut total, name.clone(), p, true)?;
        names.push(name);
    }
    if names.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "nothing to copy"));
    }
    Ok(Outgoing { set: FileSet { id, total, names }, entries })
}

/// The channel to the agent, with how much is queued on it.
#[derive(Clone)]
pub struct AgentOut {
    pub tx: mpsc::Sender<String>,
    pub queued: Arc<AtomicUsize>,
}

impl AgentOut {
    pub fn send(&self, line: String) -> bool {
        self.queued.fetch_add(line.len(), Ordering::Relaxed);
        self.tx.send(line).is_ok()
    }
}

/// Sends a set's entries after its `clip` line. Stops (and says the set
/// failed) once `generation` moves past `mine`: the clipboard moved on.
pub fn send(out: &Outgoing, agent: &AgentOut, generation: &AtomicU64, mine: u64) -> io::Result<()> {
    let id = out.set.id;
    let current = || generation.load(Ordering::Relaxed) == mine;
    let result = (|| -> io::Result<()> {
        for e in &out.entries {
            match e {
                Entry::Dir(rel) => {
                    agent.send(format!("fdir id={id} path={}", B64.encode(rel.as_bytes())));
                }
                Entry::File(rel, path, size) => {
                    let mut f = File::open(path)?;
                    agent.send(format!("fput id={id} path={} size={size}", B64.encode(rel.as_bytes())));
                    let mut left = *size;
                    let mut buf = vec![0u8; CHUNK];
                    while left > 0 {
                        if !current() {
                            return Err(io::Error::other("the clipboard moved on"));
                        }
                        while agent.queued.load(Ordering::Relaxed) > QUEUE_LIMIT {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        let n = (left.min(CHUNK as u64)) as usize;
                        f.read_exact(&mut buf[..n])?;
                        left -= n as u64;
                        agent.send(format!("fdata id={id} b={}", B64.encode(&buf[..n])));
                    }
                }
            }
        }
        Ok(())
    })();
    agent.send(format!("fend id={id} ok={}", if result.is_ok() { 1 } else { 0 }));
    result
}

/// `file://` URIs as text/uri-list and GNOME want them.
pub fn uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// The local paths of a text/uri-list (or GNOME's list, whose first line is
/// `copy` or `cut`).
pub fn paths_from_uris(list: &str) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut out = Vec::new();
    for line in list.lines().map(str::trim) {
        let rest = match line.strip_prefix("file://") {
            Some(r) => r.strip_prefix("localhost").unwrap_or(r),
            None => continue,
        };
        if !rest.starts_with('/') {
            continue;
        }
        let b = rest.as_bytes();
        let mut bytes = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%'
                && i + 2 < b.len()
                && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
            {
                bytes.push(v);
                i += 3;
            } else {
                bytes.push(b[i]);
                i += 1;
            }
        }
        out.push(PathBuf::from(std::ffi::OsString::from_vec(bytes)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lyon-files-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn set_header() {
        let s = FileSet { id: 7, total: 123, names: vec!["a b.txt".into(), "dïr".into()] };
        assert_eq!(FileSet::decode(&B64.decode(s.encode()).unwrap()), Some(s));
        assert_eq!(FileSet::decode(b"7\t1"), None);
        assert_eq!(FileSet::decode(b"x\t1\nname"), None);
    }

    #[test]
    fn uris_both_ways() {
        let p = PathBuf::from("/home/u/My Files/ünï #1%.txt");
        let u = uri(&p);
        assert_eq!(u, "file:///home/u/My%20Files/%C3%BCn%C3%AF%20%231%25.txt");
        assert_eq!(paths_from_uris(&format!("{u}\r\nhttp://x/y\r\nfile://localhost/tmp/a\r\n")), vec![p, PathBuf::from("/tmp/a")]);
        assert_eq!(paths_from_uris("copy\nfile:///a/b\nfile:///c"), vec![PathBuf::from("/a/b"), PathBuf::from("/c")]);
    }

    #[test]
    fn unsafe_paths() {
        assert!(safe_parts("a/b c/d.txt").is_some());
        for bad in ["", "/etc/passwd", "a//b", "../x", "a/../../x", "a/./b", "a\\b", "a\0b"] {
            assert!(safe_parts(bad).is_none(), "{bad:?}");
        }
    }

    /// A walked set sent as lines, parsed back and received, equals the
    /// original; a set cut short leaves nothing.
    #[test]
    fn round_trip() {
        let src = tmp("src");
        fs::create_dir_all(src.join("folder/empty")).unwrap();
        fs::create_dir_all(src.join("folder/sub")).unwrap();
        let big: Vec<u8> = (0..(CHUNK * 2 + 77)).map(|i| (i * 31 % 251) as u8).collect();
        fs::write(src.join("folder/sub/big.bin"), &big).unwrap();
        fs::write(src.join("folder/zero"), b"").unwrap();
        fs::write(src.join("note ü.txt"), "hi").unwrap();
        let other = tmp("other");
        fs::write(other.join("note ü.txt"), "second").unwrap();
        let out = walk(&[src.join("folder"), src.join("note ü.txt"), other.join("note ü.txt")], 42).unwrap();
        assert_eq!(out.set.names, ["folder", "note ü.txt", "note ü.txt (2)"]);
        assert_eq!(out.set.total, big.len() as u64 + 2 + 6);

        let (tx, rx) = mpsc::channel();
        let agent = AgentOut { tx, queued: Arc::new(AtomicUsize::new(0)) };
        let generation = AtomicU64::new(1);
        send(&out, &agent, &generation, 1).unwrap();
        drop(agent);
        let dst = tmp("dst");
        let mut r = Receiver::new(dst.join("staging"));
        r.start(42);
        let mut ended = None;
        for line in rx {
            let mut w = line.split_ascii_whitespace();
            let kind = w.next().unwrap();
            if let Some(e) = r.handle(parse(kind, w).unwrap()) {
                ended = Some(e);
            }
        }
        assert_eq!(ended, Some(true));
        let set = Receiver::set_dir(r.dir(), 42);
        assert_eq!(fs::read(set.join("folder/sub/big.bin")).unwrap(), big);
        assert_eq!(fs::read(set.join("folder/zero")).unwrap(), b"");
        assert!(set.join("folder/empty").is_dir());
        assert_eq!(fs::read_to_string(set.join("note ü.txt")).unwrap(), "hi");
        assert_eq!(fs::read_to_string(set.join("note ü.txt (2)")).unwrap(), "second");
        assert!(!r.dir().join("42.part").exists());

        // Cut short: a file with bytes missing, then the end.
        r.start(43);
        r.handle(FileMsg::Put { id: 43, path: "x".into(), size: 10 });
        r.handle(FileMsg::Data { id: 43, bytes: vec![1; 4] });
        assert_eq!(r.handle(FileMsg::End { id: 43, ok: true }), Some(false));
        assert!(!Receiver::set_dir(r.dir(), 43).exists() && !r.dir().join("43.part").exists());
        // An escaping path fails the set; another set's lines are ignored.
        r.start(44);
        assert_eq!(r.handle(FileMsg::Put { id: 99, path: "x".into(), size: 0 }), None);
        r.handle(FileMsg::Put { id: 44, path: "../evil".into(), size: 0 });
        assert_eq!(r.handle(FileMsg::End { id: 44, ok: true }), Some(false));
        assert!(!r.dir().join("evil").exists() && !dst.join("evil").exists());
        for d in [src, other, dst] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// `cargo test export_lines -- --ignored` with LYON_FILES_EXPORT=DIR:
    /// the sender's lines for a sample set (DIR/lines.txt) and what it holds
    /// (DIR/manifest.txt: `d PATH` or `f PATH SIZE FNV1A64`), for the
    /// agent's receiver to be checked against (tests/guest/cliptest).
    #[test]
    #[ignore]
    fn export_lines() {
        let out_dir = PathBuf::from(std::env::var_os("LYON_FILES_EXPORT").expect("LYON_FILES_EXPORT=DIR"));
        let src = tmp("export");
        fs::create_dir_all(src.join("dïr/empty")).unwrap();
        fs::create_dir_all(src.join("dïr/sub")).unwrap();
        let big: Vec<u8> = (0..600_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        fs::write(src.join("dïr/sub/big.bin"), &big).unwrap();
        fs::write(src.join("dïr/zero"), b"").unwrap();
        fs::write(src.join("dïr/a:b?.txt"), "colon").unwrap();
        fs::write(src.join("CON.txt"), "device").unwrap();
        let out = walk(&[src.join("dïr"), src.join("CON.txt")], 777).unwrap();
        let (tx, rx) = mpsc::channel();
        let agent = AgentOut { tx, queued: Arc::new(AtomicUsize::new(0)) };
        agent.send(crate::agent::Clip { text: Some("hi".into()), files: Some(out.set.clone()), ..Default::default() }.to_line());
        send(&out, &agent, &AtomicU64::new(1), 1).unwrap();
        drop(agent);
        let lines: Vec<String> = rx.iter().collect();
        fs::create_dir_all(&out_dir).unwrap();
        fs::write(out_dir.join("lines.txt"), lines.join("\n") + "\n").unwrap();
        let fnv = |b: &[u8]| b.iter().fold(0xcbf29ce484222325u64, |h, &x| (h ^ x as u64).wrapping_mul(0x100000001b3));
        let mut manifest = String::new();
        for e in &out.entries {
            match e {
                Entry::Dir(rel) => manifest.push_str(&format!("d {rel}\n")),
                Entry::File(rel, path, size) => {
                    manifest.push_str(&format!("f {rel}\t{size}\t{:016x}\n", fnv(&fs::read(path).unwrap())))
                }
            }
        }
        fs::write(out_dir.join("manifest.txt"), manifest).unwrap();
        let _ = fs::remove_dir_all(src);
    }

    #[test]
    fn cancelled_send() {
        let src = tmp("cancel");
        fs::write(src.join("f"), vec![0u8; CHUNK * 3]).unwrap();
        let out = walk(&[src.join("f")], 1).unwrap();
        let (tx, rx) = mpsc::channel();
        let agent = AgentOut { tx, queued: Arc::new(AtomicUsize::new(0)) };
        let generation = AtomicU64::new(2);
        assert!(send(&out, &agent, &generation, 1).is_err());
        drop(agent);
        let lines: Vec<String> = rx.iter().collect();
        assert_eq!(lines.last().unwrap(), "fend id=1 ok=0");
        let _ = fs::remove_dir_all(src);
    }
}
