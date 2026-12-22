//! Which Windows 11 edition a new VM gets, from which ISO, and a check that
//! the ISO holds it before anything is made (Setup, unattended, would stop
//! at an error in the VM's window).

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Microsoft's published KMS client setup key (GVLK) for Windows 11
/// Enterprise LTSC 2024. It selects the edition during Setup and does not
/// activate anything.
pub const ENTERPRISE_LTSC_2024_SETUP_KEY: &str = "M7XTQ-FN8P6-TTKYV-9D4CC-J462D";

/// Generic (non-activating) key for Windows 11 IoT Enterprise LTSC 2024. The
/// Enterprise LTSC media has no IoT image; this key, installed at first
/// logon, turns Enterprise LTSC into IoT Enterprise LTSC at the next start.
pub const IOT_ENTERPRISE_LTSC_2024_KEY: &str = "KBN8V-HFGQ4-MGXVD-347P6-PDQGT";

/// Microsoft's generic (non-activating) install key for Windows 10/11 Pro:
/// it picks Pro during Setup; Windows then runs unactivated until a key of
/// one's own goes in (Settings > System > Activation).
pub const PRO_SETUP_KEY: &str = "VK7JG-NPHTM-C97JM-9MPGT-3V66T";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edition {
    /// Windows 11 IoT Enterprise LTSC 2024, from the Enterprise LTSC ISO.
    Iot,
    /// Windows 11 Enterprise LTSC 2024.
    Enterprise,
    /// Windows 11 Pro, from Microsoft's Windows 11 ISO (or the business
    /// editions' ISO), which hold several editions.
    Pro,
}

impl Edition {
    pub const ALL: [Edition; 3] = [Edition::Iot, Edition::Enterprise, Edition::Pro];

    pub fn label(self) -> &'static str {
        match self {
            Edition::Iot => "IoT Enterprise LTSC",
            Edition::Enterprise => "Enterprise LTSC",
            Edition::Pro => "Pro",
        }
    }

    /// The installer it comes from, for messages.
    pub fn media(self) -> &'static str {
        match self {
            Edition::Iot | Edition::Enterprise => "Windows 11 Enterprise LTSC 2024 ISO",
            Edition::Pro => {
                "Windows 11 ISO (Microsoft's download, e.g. Win11_25H2_English_x64.iso)"
            }
        }
    }

    /// The key Setup gets: it picks the edition.
    pub fn setup_key(self) -> &'static str {
        match self {
            Edition::Iot | Edition::Enterprise => ENTERPRISE_LTSC_2024_SETUP_KEY,
            Edition::Pro => PRO_SETUP_KEY,
        }
    }

    /// The key the first logon installs, if the edition changes after Setup.
    pub fn first_logon_key(self) -> Option<&'static str> {
        match self {
            Edition::Iot => Some(IOT_ENTERPRISE_LTSC_2024_KEY),
            _ => None,
        }
    }

    /// The image Setup installs, as (metadata key, value) of `InstallFrom`.
    /// The LTSC ISO's first image is Enterprise LTSC; the Windows 11 ISO's
    /// order differs between releases, so Pro goes by its name.
    pub fn image(self) -> (&'static str, &'static str) {
        match self {
            Edition::Iot | Edition::Enterprise => ("/IMAGE/INDEX", "1"),
            Edition::Pro => ("/IMAGE/NAME", "Windows 11 Pro"),
        }
    }

    fn image_matches(self, index: u32, name: &str) -> bool {
        match self {
            Edition::Iot | Edition::Enterprise => {
                index == 1
                    && name.contains("Windows 11 Enterprise")
                    && name.contains("LTSC")
                    && !name.contains(" N ")
            }
            Edition::Pro => name == "Windows 11 Pro",
        }
    }

    /// Whether an ISO's file name (lower case) looks like this edition's
    /// installer, for finding it in ~/Downloads.
    pub fn iso_name_matches(self, n: &str) -> bool {
        if !n.ends_with(".iso") {
            return false;
        }
        match self {
            Edition::Iot | Edition::Enterprise => n.contains("windows_11") && n.contains("ltsc"),
            // Microsoft's download (Win11_25H2_English_x64.iso), or the
            // consumer or business editions' ISO from Visual Studio.
            Edition::Pro => {
                n.starts_with("win11_")
                    || (n.contains("windows_11")
                        && (n.contains("consumer_editions") || n.contains("business_editions")))
            }
        }
    }
}

/// Checks the ISO holds the edition's image. When the ISO's image list
/// cannot be read (a format this doesn't know), it says so and goes on:
/// Setup has the last word.
pub fn check_installer(iso: &Path, edition: Edition) -> Result<()> {
    let images = match install_images(iso) {
        Ok(images) => images,
        Err(e) => {
            crate::say!("Could not read the installer's list of editions ({e:#}); going on");
            return Ok(());
        }
    };
    if images.iter().any(|(i, n)| edition.image_matches(*i, n)) {
        return Ok(());
    }
    let list: Vec<String> = images.iter().map(|(i, n)| format!("{i}: {n}")).collect();
    bail!(
        "{} has no Windows 11 {} image (it has {}); for {} use the {}",
        iso.display(),
        edition.label(),
        if list.is_empty() {
            "none".into()
        } else {
            list.join(", ")
        },
        edition.label(),
        edition.media()
    )
}

/// The images (index, name) in an ISO's sources/install.wim or
/// install.esd: the WIM header points at an XML description at the end of
/// the file. 7z streams the file out of the ISO; only the header and the
/// XML are kept (a few seconds for 5 GB).
pub fn install_images(iso: &Path) -> Result<Vec<(u32, String)>> {
    for file in ["sources/install.wim", "sources/install.esd"] {
        if let Some(xml) = wim_xml(iso, file)? {
            return Ok(parse_images(&xml));
        }
    }
    bail!("no sources/install.wim or install.esd in it")
}

fn wim_xml(iso: &Path, file: &str) -> Result<Option<String>> {
    let mut child = Command::new("7z")
        .arg("x")
        .arg("-so")
        .arg(iso)
        .arg(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("running 7z (install 7zip)")?;
    let out = child.stdout.as_mut().unwrap();
    let result = (|| -> Result<Option<String>> {
        let mut header = [0u8; 208];
        let mut got = 0;
        while got < header.len() {
            let n = out.read(&mut header[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        if got == 0 {
            return Ok(None); // not in this ISO
        }
        if got < header.len() || &header[..8] != b"MSWIM\0\0\0" {
            bail!("{file} is not a WIM file");
        }
        let u64_at = |o: usize| u64::from_le_bytes(header[o..o + 8].try_into().unwrap());
        // The XML resource's header: 7-byte size and a flags byte, offset,
        // original size.
        let size_flags = u64_at(0x48);
        let (size, flags, offset) = (
            size_flags & 0x00ff_ffff_ffff_ffff,
            (size_flags >> 56) as u8,
            u64_at(0x50),
        );
        if flags & 0x04 != 0 {
            bail!("{file}'s edition list is compressed");
        }
        if size > 16 << 20 || offset < 208 {
            bail!("{file}'s header is not one this knows");
        }
        io_skip(out, offset - 208)?;
        let mut xml = vec![0u8; size as usize];
        out.read_exact(&mut xml)
            .with_context(|| format!("reading {file}'s edition list"))?;
        let units: Vec<u16> = xml
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Ok(Some(String::from_utf16_lossy(&units)))
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn io_skip(r: &mut impl Read, mut n: u64) -> Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    while n > 0 {
        let want = n.min(buf.len() as u64) as usize;
        let got = r.read(&mut buf[..want])?;
        if got == 0 {
            bail!("the file ended early");
        }
        n -= got as u64;
    }
    Ok(())
}

fn parse_images(xml: &str) -> Vec<(u32, String)> {
    let mut images = Vec::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<IMAGE INDEX=\"") {
        rest = &rest[at + 14..];
        let Some(q) = rest.find('"') else { break };
        let index = rest[..q].parse().unwrap_or(0);
        let block = &rest[..rest.find("</IMAGE>").unwrap_or(rest.len())];
        if let (Some(a), Some(b)) = (block.find("<NAME>"), block.find("</NAME>"))
            && a < b
        {
            let name = block[a + 6..b]
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&amp;", "&");
            images.push((index, name));
        }
    }
    images
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_image_names() {
        // As in a WIM's XML: an image's WINDOWS block has no NAME of its own.
        let xml = "\u{feff}<WIM><TOTALBYTES>1</TOTALBYTES>\
            <IMAGE INDEX=\"1\"><DIRCOUNT>3</DIRCOUNT><WINDOWS><ARCH>9</ARCH></WINDOWS><NAME>Windows 11 Home</NAME></IMAGE>\
            <IMAGE INDEX=\"6\"><NAME>Windows 11 Pro</NAME><DESCRIPTION>Windows 11 Pro</DESCRIPTION></IMAGE>\
            <IMAGE INDEX=\"7\"><NAME>Windows 11 Pro N</NAME></IMAGE>\
            <IMAGE INDEX=\"8\"><NAME>A &amp; B</NAME></IMAGE></WIM>";
        let images = parse_images(xml);
        assert_eq!(images.len(), 4);
        assert_eq!(images[1], (6, "Windows 11 Pro".to_string()));
        assert_eq!(images[3].1, "A & B");
        assert!(
            images
                .iter()
                .any(|(i, n)| Edition::Pro.image_matches(*i, n))
        );
        assert!(
            !images
                .iter()
                .any(|(i, n)| Edition::Iot.image_matches(*i, n))
        );
        let ltsc = [
            (1, "Windows 11 Enterprise LTSC 2024".to_string()),
            (2, "Windows 11 Enterprise N LTSC 2024".into()),
        ];
        assert!(Edition::Enterprise.image_matches(ltsc[0].0, &ltsc[0].1));
        assert!(!Edition::Enterprise.image_matches(ltsc[1].0, &ltsc[1].1));
        assert!(!Edition::Pro.image_matches(ltsc[0].0, &ltsc[0].1));
    }

    #[test]
    fn finds_installers_by_name() {
        assert!(
            Edition::Iot
                .iso_name_matches("en-us_windows_11_enterprise_ltsc_2024_x64_dvd_965cfb00.iso")
        );
        assert!(
            !Edition::Pro
                .iso_name_matches("en-us_windows_11_enterprise_ltsc_2024_x64_dvd_965cfb00.iso")
        );
        assert!(Edition::Pro.iso_name_matches("win11_25h2_english_x64.iso"));
        assert!(
            Edition::Pro.iso_name_matches(
                "en-us_windows_11_consumer_editions_version_25h2_x64_dvd_1a2b.iso"
            )
        );
        assert!(
            Edition::Pro.iso_name_matches(
                "en-us_windows_11_business_editions_version_25h2_x64_dvd_1a2b.iso"
            )
        );
        assert!(!Edition::Iot.iso_name_matches("win11_25h2_english_x64.iso"));
        assert!(!Edition::Pro.iso_name_matches("win11_25h2_english_x64.iso.part"));
    }
}
