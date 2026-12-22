//! The host's clipboard, through SDL (Wayland's or X11's selection).

use std::ffi::{CStr, CString, c_char, c_void};

use sdl3_sys::everything::*;

use crate::agent::{Clip, MAX_PAYLOAD};
use crate::files;

/// The names text goes by (SDL_SetClipboardText's own list).
const TEXT_MIMES: &[&CStr] = &[c"text/plain;charset=utf-8", c"text/plain", c"UTF8_STRING", c"TEXT", c"STRING"];
const PNG: &CStr = c"image/png";
const HTML: &CStr = c"text/html";
/// RTF's names: LibreOffice offers text/rtf and text/richtext, GTK and Qt
/// apps text/rtf or application/rtf.
const RTF_MIMES: &[&CStr] = &[c"text/rtf", c"application/rtf", c"text/richtext"];
/// Copied files: text/uri-list (KDE and most apps), and GNOME's own list,
/// `copy` and a URI per line.
const URI_LIST: &CStr = c"text/uri-list";
const GNOME_FILES: &CStr = c"x-special/gnome-copied-files";

/// One MIME type's data from the host's clipboard, if it holds that type and
/// the data is not too large.
unsafe fn data(mime: &CStr) -> Option<Vec<u8>> {
    unsafe {
        if !SDL_HasClipboardData(mime.as_ptr()) {
            return None;
        }
        let mut size = 0usize;
        let p = SDL_GetClipboardData(mime.as_ptr(), &mut size);
        if p.is_null() {
            return None;
        }
        let out = (size > 0 && size <= MAX_PAYLOAD).then(|| std::slice::from_raw_parts(p.cast::<u8>(), size).to_vec());
        SDL_free(p);
        out
    }
}

/// text/html as a string. Browsers write UTF-8; some apps write UTF-16 with
/// a byte-order mark. A trailing NUL some writers add is dropped.
fn decode_html(b: &[u8]) -> Option<String> {
    let utf16 = |bytes: &[u8], be: bool| -> String {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| if be { u16::from_be_bytes(c) } else { u16::from_le_bytes(c) })
            .collect();
        String::from_utf16_lossy(&units)
    };
    let s = match b {
        [0xff, 0xfe, rest @ ..] => utf16(rest, false),
        [0xfe, 0xff, rest @ ..] => utf16(rest, true),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(b).into_owned(),
    };
    let s = s.trim_end_matches('\0');
    (!s.trim().is_empty()).then(|| s.to_string())
}

/// What the host's clipboard holds that the guest can take.
pub fn read() -> Clip {
    let mut c = Clip::default();
    unsafe {
        if SDL_HasClipboardText() {
            let p = SDL_GetClipboardText();
            if !p.is_null() {
                let t = CStr::from_ptr(p).to_string_lossy().into_owned();
                SDL_free(p.cast());
                if !t.is_empty() && t.len() <= MAX_PAYLOAD {
                    c.text = Some(t.replace("\r\n", "\n"));
                }
            }
        }
        // The image only on request (read_png): reading it makes the app
        // that holds it encode and send it, on this thread.
        if SDL_HasClipboardData(PNG.as_ptr()) {
            c.image_id = Some(0);
        }
        c.html = data(HTML).as_deref().and_then(decode_html);
        c.rtf = RTF_MIMES.iter().find_map(|m| data(m));
        if let Some(list) = data(URI_LIST).or_else(|| data(GNOME_FILES)) {
            c.host_paths = files::paths_from_uris(&String::from_utf8_lossy(&list));
        }
    }
    c
}

/// The host clipboard's image, now.
pub fn read_png() -> Option<Vec<u8>> {
    unsafe { data(PNG) }
}

/// The clipboard SDL offers for us until it is replaced.
struct Offered {
    items: Vec<(CString, Vec<u8>)>,
}

unsafe extern "C" fn provide(userdata: *mut c_void, mime: *const c_char, size: *mut usize) -> *const c_void {
    let offered = unsafe { &*(userdata as *const Offered) };
    let mime = unsafe { CStr::from_ptr(mime) };
    for (m, data) in &offered.items {
        if m.as_c_str() == mime {
            unsafe { *size = data.len() };
            return data.as_ptr().cast();
        }
    }
    unsafe { *size = 0 };
    std::ptr::null()
}

unsafe extern "C" fn cleanup(userdata: *mut c_void) {
    drop(unsafe { Box::from_raw(userdata as *mut Offered) });
}

/// Puts `c` on the host's clipboard; its files as `uris`.
pub fn write(c: &Clip, uris: &[String]) -> Result<(), String> {
    let mut items = Vec::new();
    if !uris.is_empty() {
        let mut list = uris.join("\r\n");
        list.push_str("\r\n");
        items.push((URI_LIST.to_owned(), list.into_bytes()));
        items.push((GNOME_FILES.to_owned(), format!("copy\n{}", uris.join("\n")).into_bytes()));
    }
    if let Some(t) = &c.text {
        for m in TEXT_MIMES {
            items.push(((*m).to_owned(), t.as_bytes().to_vec()));
        }
    }
    if let Some(p) = &c.png {
        items.push((PNG.to_owned(), p.clone()));
    }
    if let Some(h) = &c.html {
        items.push((HTML.to_owned(), h.as_bytes().to_vec()));
    }
    if let Some(r) = &c.rtf {
        for m in RTF_MIMES {
            items.push(((*m).to_owned(), r.clone()));
        }
    }
    if items.is_empty() {
        return Ok(());
    }
    let offered = Box::new(Offered { items });
    let mimes: Vec<*const c_char> = offered.items.iter().map(|(m, _)| m.as_ptr()).collect();
    let n = mimes.len();
    let userdata = Box::into_raw(offered);
    let ok = unsafe { SDL_SetClipboardData(Some(provide), Some(cleanup), userdata.cast(), mimes.as_ptr(), n) };
    if ok {
        Ok(())
    } else {
        // With valid arguments SDL holds `userdata` even when this fails, and
        // hands it to cleanup when it lets it go.
        Err(unsafe { CStr::from_ptr(SDL_GetError()) }.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::decode_html;

    #[test]
    fn html_encodings() {
        assert_eq!(decode_html("<b>héllo</b>".as_bytes()).as_deref(), Some("<b>héllo</b>"));
        assert_eq!(decode_html(b"\xef\xbb\xbf<i>x</i>\0").as_deref(), Some("<i>x</i>"));
        let le: Vec<u8> = [0xff, 0xfe].into_iter().chain("<p>é</p>".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode_html(&le).as_deref(), Some("<p>é</p>"));
        let be: Vec<u8> = [0xfe, 0xff].into_iter().chain("<p>é</p>".encode_utf16().flat_map(u16::to_be_bytes)).collect();
        assert_eq!(decode_html(&be).as_deref(), Some("<p>é</p>"));
        assert_eq!(decode_html(b"  \0"), None);
    }
}
