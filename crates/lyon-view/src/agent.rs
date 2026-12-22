//! lyon-agent's messages (guest/lyon-agent): one per line, words separated
//! by spaces, unknown messages and words skipped.

use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;

use crate::files::{self, FileMsg, FileSet};

/// The most a clipboard item may hold, either way.
pub const MAX_PAYLOAD: usize = 32 << 20;

/// What the agent last said about Windows' cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuestPointer {
    /// The cursor does not show: a game took the mouse.
    pub hidden: bool,
    /// The cursor is confined to part of the desktop.
    pub clipped: bool,
    /// A program keeps putting the cursor back on one point: a game that
    /// turns the mouse into a camera by recentring a cursor it shows.
    pub recentre: bool,
    /// A program moved the cursor and it stays there: maybe such a game
    /// starting, before `recentre`. Motion then goes as relative steps.
    pub pulled: bool,
    /// Where the cursor is, in the guest's desktop pixels.
    pub x: i32,
    pub y: i32,
}

/// A clipboard's contents, as the two sides share them: UTF-8 text with LF
/// line ends, a PNG, HTML (UTF-8, a whole document or a fragment; the
/// agent converts to and from Windows' "HTML Format"), RTF and a set of
/// files (crate::files).
#[derive(Clone, Debug, Default, PartialEq, Hash)]
pub struct Clip {
    pub text: Option<String>,
    pub png: Option<Vec<u8>>,
    pub html: Option<String>,
    pub rtf: Option<Vec<u8>>,
    pub files: Option<FileSet>,
    /// The host's copied files, before they are walked into `files`; not
    /// sent as such.
    pub host_paths: Vec<PathBuf>,
    /// The host's clipboard holds an image, sent only when Windows asks for
    /// it (`getimg`): the agent offers it with delayed rendering. A new id
    /// at each look, so the guest's offer is renewed.
    pub image_id: Option<u64>,
}

impl Clip {
    pub fn is_empty(&self) -> bool {
        self.text.is_none()
            && self.png.is_none()
            && self.html.is_none()
            && self.rtf.is_none()
            && self.files.is_none()
            && self.host_paths.is_empty()
            && self.image_id.is_none()
    }

    /// A fingerprint, to tell a clipboard already passed on.
    pub fn fingerprint(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }

    /// `clip text=… png=… html=… rtf=…`, for the agent.
    pub fn to_line(&self) -> String {
        let mut line = String::from("clip");
        let items: [(&str, Option<&[u8]>); 4] = [
            ("text", self.text.as_deref().map(str::as_bytes)),
            ("png", self.png.as_deref()),
            ("html", self.html.as_deref().map(str::as_bytes)),
            ("rtf", self.rtf.as_deref()),
        ];
        for (key, data) in items {
            if let Some(data) = data {
                line.push(' ');
                line.push_str(key);
                line.push('=');
                line.push_str(&B64.encode(data));
            }
        }
        if let Some(f) = &self.files {
            line.push_str(" files=");
            line.push_str(&f.encode());
        }
        if let Some(id) = self.image_id {
            line.push_str(&format!(" img={id}"));
        }
        line
    }
}

#[derive(Debug, PartialEq)]
pub enum FromAgent {
    Pointer(GuestPointer),
    Clip(Clip),
    File(FileMsg),
    /// Windows pastes the image of the clipboard announced with this id.
    GetImage(u64),
}

pub fn parse(line: &str) -> Option<FromAgent> {
    let mut words = line.split_ascii_whitespace();
    match words.next()? {
        "pointer" => {
            let mut p = GuestPointer { hidden: false, clipped: false, recentre: false, pulled: false, x: 0, y: 0 };
            let mut seen = 0;
            for (k, v) in words.filter_map(|w| w.split_once('=')) {
                match k {
                    "hidden" => p.hidden = v == "1",
                    "clipped" => p.clipped = v == "1",
                    // Not counted: agents before it sent none.
                    "recentre" => {
                        p.recentre = v == "1";
                        continue;
                    }
                    "pulled" => {
                        p.pulled = v == "1";
                        continue;
                    }
                    "x" => p.x = v.parse().ok()?,
                    "y" => p.y = v.parse().ok()?,
                    _ => continue,
                }
                seen += 1;
            }
            (seen >= 4).then_some(FromAgent::Pointer(p))
        }
        "clip" => {
            let mut c = Clip::default();
            for (k, v) in words.filter_map(|w| w.split_once('=')) {
                let Ok(data) = B64.decode(v) else { continue };
                if data.len() > MAX_PAYLOAD {
                    continue;
                }
                match k {
                    "text" => c.text = String::from_utf8(data).ok(),
                    "png" => c.png = Some(data),
                    "html" => c.html = String::from_utf8(data).ok(),
                    "rtf" => c.rtf = Some(data),
                    "files" => c.files = FileSet::decode(&data),
                    _ => {}
                }
            }
            (!c.is_empty()).then_some(FromAgent::Clip(c))
        }
        kind @ ("fdir" | "fput" | "fdata" | "fend") => files::parse(kind, words).map(FromAgent::File),
        "getimg" => words
            .filter_map(|w| w.strip_prefix("id="))
            .find_map(|v| v.parse().ok())
            .map(FromAgent::GetImage),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer() {
        assert_eq!(
            parse("pointer hidden=1 clipped=0 x=12 y=-34"),
            Some(FromAgent::Pointer(GuestPointer { hidden: true, clipped: false, recentre: false, pulled: false, x: 12, y: -34 }))
        );
        assert_eq!(
            parse("pointer hidden=0 clipped=1 x=1 y=2 later=7"),
            Some(FromAgent::Pointer(GuestPointer { hidden: false, clipped: true, recentre: false, pulled: false, x: 1, y: 2 }))
        );
        assert_eq!(
            parse("pointer hidden=0 clipped=0 recentre=1 x=640 y=360"),
            Some(FromAgent::Pointer(GuestPointer { hidden: false, clipped: false, recentre: true, pulled: false, x: 640, y: 360 }))
        );
        assert_eq!(
            parse("pointer hidden=0 clipped=0 recentre=0 pulled=1 x=960 y=521"),
            Some(FromAgent::Pointer(GuestPointer { hidden: false, clipped: false, recentre: false, pulled: true, x: 960, y: 521 }))
        );
        assert_eq!(parse("pointer hidden=1"), None);
        assert_eq!(parse("garbage"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn clip_both_ways() {
        let c = Clip {
            text: Some("héllo\nwörld".into()),
            png: Some(vec![0x89, b'P', b'N', b'G', 0, 255]),
            html: Some("<b>héllo</b>".into()),
            rtf: Some(b"{\\rtf1 hi}".to_vec()),
            files: Some(FileSet { id: 3, total: 9, names: vec!["a.txt".into(), "dir".into()] }),
            host_paths: Vec::new(),
            image_id: None,
        };
        assert_eq!(parse(&c.to_line()), Some(FromAgent::Clip(c.clone())));
        let t = Clip { text: Some("only text".into()), ..Default::default() };
        assert_eq!(parse(&t.to_line()), Some(FromAgent::Clip(t)));
        let h = Clip { html: Some("<i>only html</i>".into()), ..Default::default() };
        assert_eq!(parse(&h.to_line()), Some(FromAgent::Clip(h.clone())));
        assert_ne!(h.fingerprint(), Clip { text: h.html.clone(), ..Default::default() }.fingerprint());
        // What lyon-agent's C# writes: .NET's Convert.ToBase64String.
        assert_eq!(
            parse("clip text=aGk= future=AAAA"),
            Some(FromAgent::Clip(Clip { text: Some("hi".into()), ..Default::default() }))
        );
        assert_eq!(
            parse("fput id=3 path=YS50eHQ= size=9"),
            Some(FromAgent::File(FileMsg::Put { id: 3, path: "a.txt".into(), size: 9 }))
        );
        assert_eq!(parse("fend id=3 ok=1"), Some(FromAgent::File(FileMsg::End { id: 3, ok: true })));
        assert_eq!(parse("fput id=3 size=9"), None);
        assert_eq!(parse("getimg id=12"), Some(FromAgent::GetImage(12)));
        assert_eq!(parse("getimg"), None);
        let i = Clip { text: Some("t".into()), image_id: Some(5), ..Default::default() };
        assert!(i.to_line().ends_with(" img=5"));
        assert_eq!(parse("clip"), None);
        assert_eq!(parse("clip text=!!!"), None);
        assert_ne!(c.fingerprint(), Clip::default().fingerprint());
    }
}
