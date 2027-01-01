//! Reading the program's own zip packages (updates and repairs) without
//! trusting them.
//!
//! Only what Sonatina's packages use is understood: stored and deflated
//! files, UTF-8 names, ZIP64 sizes. Everything that could put a file
//! somewhere else or make it something else is refused before anything is
//! written: names with `..`, a root, a drive, a stream or a device name;
//! links (Unix symlink entries, Windows reparse points); the same name
//! twice (letter case ignored, as Windows does); encrypted entries; a local
//! header whose name differs from the directory's. A file is read back no
//! further than its declared size, and its CRC-32 is checked.

use crate::integrity::{fold, safe_relative, sha256_hex};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Why a zip cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZipError {
    Io(String),
    /// Not a zip, or cut short.
    NotZip,
    /// Encrypted, split, or packed with a method other than store and
    /// deflate.
    Unsupported(String),
    /// A name that would leave the folder or mean something else.
    UnsafePath(String),
    /// A link or reparse point.
    Link(String),
    /// The same name twice.
    Duplicate(String),
    /// Bigger than allowed.
    TooLarge(String),
    /// The data does not match its own directory (CRC, size, name).
    Corrupt(String),
}

impl std::fmt::Display for ZipError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ZipError::Io(e) => write!(f, "reading the zip: {e}"),
            ZipError::NotZip => write!(f, "not a zip file, or cut short"),
            ZipError::Unsupported(what) => write!(f, "unsupported zip feature: {what}"),
            ZipError::UnsafePath(name) => write!(f, "unsafe name in the zip: {name:?}"),
            ZipError::Link(name) => write!(f, "link in the zip: {name:?}"),
            ZipError::Duplicate(name) => write!(f, "name twice in the zip: {name:?}"),
            ZipError::TooLarge(name) => write!(f, "too large: {name:?}"),
            ZipError::Corrupt(name) => write!(f, "damaged entry in the zip: {name:?}"),
        }
    }
}

impl From<io::Error> for ZipError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::UnexpectedEof => ZipError::NotZip,
            _ => ZipError::Io(e.to_string()),
        }
    }
}

/// One entry of the central directory.
#[derive(Clone, Debug)]
pub struct Entry {
    /// With `/`, no trailing slash.
    pub name: String,
    pub dir: bool,
    pub size: u64,
    packed: u64,
    crc: u32,
    method: u16,
    offset: u64,
    raw_name: Vec<u8>,
}

/// An opened zip: its directory, checked.
pub struct Archive<R> {
    reader: R,
    pub entries: Vec<Entry>,
}

const MAX_ENTRIES: usize = 100_000;
const EOCD: u32 = 0x0605_4b50;
const EOCD64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("eight bytes"))
}

impl<R: Read + Seek> Archive<R> {
    pub fn open(mut reader: R) -> Result<Archive<R>, ZipError> {
        let len = reader.seek(SeekFrom::End(0))?;
        if len < 22 {
            return Err(ZipError::NotZip);
        }
        // The end record is in the last 64 KiB + 22 bytes (its comment is
        // at most 65535 bytes).
        let tail = len.min(65_557);
        reader.seek(SeekFrom::Start(len - tail))?;
        let mut buf = vec![0u8; tail as usize];
        reader.read_exact(&mut buf)?;
        let at = (0..=buf.len() - 22).rev().find(|&i| u32_at(&buf, i) == EOCD).ok_or(ZipError::NotZip)?;
        let end = &buf[at..];
        if u16_at(end, 4) != 0 || u16_at(end, 6) != 0 {
            return Err(ZipError::Unsupported("split archive".into()));
        }
        let mut count = u16_at(end, 10) as u64;
        let mut cd_size = u32_at(end, 12) as u64;
        let mut cd_offset = u32_at(end, 16) as u64;
        if count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
            // ZIP64: the locator sits just before the end record.
            let locator = (len - tail) + at as u64;
            if locator < 20 {
                return Err(ZipError::NotZip);
            }
            let mut loc = [0u8; 20];
            reader.seek(SeekFrom::Start(locator - 20))?;
            reader.read_exact(&mut loc)?;
            if u32_at(&loc, 0) != LOCATOR64 {
                return Err(ZipError::NotZip);
            }
            let mut end64 = [0u8; 56];
            reader.seek(SeekFrom::Start(u64_at(&loc, 8)))?;
            reader.read_exact(&mut end64)?;
            if u32_at(&end64, 0) != EOCD64 {
                return Err(ZipError::NotZip);
            }
            count = u64_at(&end64, 32);
            cd_size = u64_at(&end64, 40);
            cd_offset = u64_at(&end64, 48);
        }
        if count as usize > MAX_ENTRIES || cd_size > len || cd_offset > len - cd_size.min(len) {
            return Err(ZipError::NotZip);
        }
        reader.seek(SeekFrom::Start(cd_offset))?;
        let mut cd = vec![0u8; cd_size as usize];
        reader.read_exact(&mut cd)?;
        let mut entries: Vec<Entry> = Vec::with_capacity(count as usize);
        let mut seen = std::collections::BTreeSet::new();
        let mut p = 0usize;
        for _ in 0..count {
            if p + 46 > cd.len() || u32_at(&cd, p) != CENTRAL {
                return Err(ZipError::NotZip);
            }
            let made_by = u16_at(&cd, p + 4);
            let flags = u16_at(&cd, p + 8);
            let method = u16_at(&cd, p + 10);
            let crc = u32_at(&cd, p + 16);
            let mut packed = u32_at(&cd, p + 20) as u64;
            let mut size = u32_at(&cd, p + 24) as u64;
            let (name_len, extra_len, comment_len) = (u16_at(&cd, p + 28) as usize, u16_at(&cd, p + 30) as usize, u16_at(&cd, p + 32) as usize);
            let external = u32_at(&cd, p + 38);
            let mut offset = u32_at(&cd, p + 42) as u64;
            let name_at = p + 46;
            let next = name_at + name_len + extra_len + comment_len;
            if next > cd.len() {
                return Err(ZipError::NotZip);
            }
            let raw_name = cd[name_at..name_at + name_len].to_vec();
            // Names are UTF-8 (flag 11, or plain ASCII); anything else could
            // be read differently by another tool.
            let name = String::from_utf8(raw_name.clone()).map_err(|_| ZipError::UnsafePath(String::from_utf8_lossy(&raw_name).into_owned()))?;
            let mut extra = &cd[name_at + name_len..name_at + name_len + extra_len];
            while extra.len() >= 4 {
                let (id, n) = (u16_at(extra, 0), u16_at(extra, 2) as usize);
                if extra.len() < 4 + n {
                    return Err(ZipError::NotZip);
                }
                if id == 0x0001 {
                    let mut field = &extra[4..4 + n];
                    let mut take = |value: &mut u64| -> Result<(), ZipError> {
                        if *value == 0xFFFF_FFFF {
                            if field.len() < 8 {
                                return Err(ZipError::NotZip);
                            }
                            *value = u64_at(field, 0);
                            field = &field[8..];
                        }
                        Ok(())
                    };
                    take(&mut size)?;
                    take(&mut packed)?;
                    take(&mut offset)?;
                }
                extra = &extra[4 + n..];
            }
            if flags & 0x1 != 0 || flags & 0x40 != 0 {
                return Err(ZipError::Unsupported(format!("encrypted entry {name:?}")));
            }
            let dir = name.ends_with(['/', '\\']);
            let trimmed = name.trim_end_matches(['/', '\\']);
            let host = made_by >> 8;
            let unix_link = host == 3 && (external >> 16) & 0o170000 == 0o120000;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            let reparse = matches!(host, 0 | 10 | 11) && external & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            if unix_link || reparse {
                return Err(ZipError::Link(name));
            }
            if safe_relative(trimmed).is_none() {
                return Err(ZipError::UnsafePath(name));
            }
            if !dir && method != 0 && method != 8 {
                return Err(ZipError::Unsupported(format!("packing method {method} for {name:?}")));
            }
            let normal = trimmed.replace('\\', "/");
            if !seen.insert(fold(&normal)) {
                return Err(ZipError::Duplicate(name));
            }
            entries.push(Entry { name: normal, dir, size, packed, crc, method, offset, raw_name });
            p = next;
        }
        Ok(Archive { reader, entries })
    }

    /// The entry called `name` (either slash, any letter case).
    pub fn find(&self, name: &str) -> Option<&Entry> {
        let wanted = fold(name);
        self.entries.iter().find(|e| fold(&e.name) == wanted)
    }

    /// Writes the entry's contents to `out`, refusing more than `limit`
    /// bytes, and checks its size and CRC-32. Returns its SHA-256.
    pub fn copy(&mut self, entry: &Entry, out: &mut impl Write, limit: u64) -> Result<String, ZipError> {
        if entry.dir {
            return Err(ZipError::Corrupt(entry.name.clone()));
        }
        if entry.size > limit {
            return Err(ZipError::TooLarge(entry.name.clone()));
        }
        self.reader.seek(SeekFrom::Start(entry.offset))?;
        let mut head = [0u8; 30];
        self.reader.read_exact(&mut head)?;
        if u32_at(&head, 0) != LOCAL {
            return Err(ZipError::Corrupt(entry.name.clone()));
        }
        let (name_len, extra_len) = (u16_at(&head, 26) as usize, u16_at(&head, 28) as u64);
        let mut local_name = vec![0u8; name_len];
        self.reader.read_exact(&mut local_name)?;
        if local_name != entry.raw_name {
            return Err(ZipError::Corrupt(entry.name.clone()));
        }
        self.reader.seek(SeekFrom::Current(extra_len as i64))?;
        let packed = (&mut self.reader).take(entry.packed);
        let mut source: Box<dyn Read + '_> = match entry.method {
            0 => Box::new(packed),
            _ => Box::new(flate2::read::DeflateDecoder::new(packed)),
        };
        let mut hasher = Sha256::new();
        let mut crc = flate2::Crc::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut written = 0u64;
        loop {
            let n = source.read(&mut buf).map_err(|_| ZipError::Corrupt(entry.name.clone()))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > entry.size {
                return Err(ZipError::Corrupt(entry.name.clone()));
            }
            hasher.update(&buf[..n]);
            crc.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| ZipError::Io(e.to_string()))?;
        }
        if written != entry.size || crc.sum() != entry.crc {
            return Err(ZipError::Corrupt(entry.name.clone()));
        }
        Ok(crate::integrity::hex(&hasher.finalize()))
    }

    /// A small entry, whole.
    pub fn read(&mut self, entry: &Entry, limit: u64) -> Result<Vec<u8>, ZipError> {
        let mut out = Vec::new();
        self.copy(entry, &mut out, limit)?;
        Ok(out)
    }
}

/// SHA-256 of bytes, as lowercase hex.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    sha256_hex(bytes).expect("reading memory cannot fail")
}

/// Writing zips for tests (here and in the crates that use this module):
/// what a packaging tool would write, and what an attacker could.
#[doc(hidden)]
pub mod testing {
    use std::io::Write;

    /// An entry to write: name, data, deflate or store, and the "made by"
    /// and external attributes (for links).
    pub struct Item<'a> {
        pub name: &'a str,
        pub data: &'a [u8],
        pub deflate: bool,
        pub made_by: u16,
        pub external: u32,
    }

    impl<'a> Item<'a> {
        pub fn file(name: &'a str, data: &'a [u8]) -> Item<'a> {
            Item { name, data, deflate: true, made_by: 20, external: 0 }
        }

        /// A Unix symbolic link pointing at `target`.
        pub fn link(name: &'a str, target: &'a [u8]) -> Item<'a> {
            Item { name, data: target, deflate: false, made_by: (3 << 8) | 20, external: 0o120777 << 16 }
        }
    }

    pub fn zip(items: &[Item]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for item in items {
            let offset = out.len() as u32;
            let mut crc = flate2::Crc::new();
            crc.update(item.data);
            let packed = if item.deflate {
                let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(item.data).unwrap();
                e.finish().unwrap()
            } else {
                item.data.to_vec()
            };
            let method: u16 = if item.deflate { 8 } else { 0 };
            let name = item.name.as_bytes();
            let mut local = Vec::new();
            local.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            local.extend_from_slice(&20u16.to_le_bytes());
            local.extend_from_slice(&0x0800u16.to_le_bytes());
            local.extend_from_slice(&method.to_le_bytes());
            local.extend_from_slice(&[0; 4]);
            local.extend_from_slice(&crc.sum().to_le_bytes());
            local.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            local.extend_from_slice(&(item.data.len() as u32).to_le_bytes());
            local.extend_from_slice(&(name.len() as u16).to_le_bytes());
            local.extend_from_slice(&0u16.to_le_bytes());
            local.extend_from_slice(name);
            out.extend_from_slice(&local);
            out.extend_from_slice(&packed);
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&item.made_by.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0x0800u16.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&[0; 4]);
            central.extend_from_slice(&crc.sum().to_le_bytes());
            central.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            central.extend_from_slice(&(item.data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0; 8]);
            central.extend_from_slice(&item.external.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name);
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(items.len() as u16).to_le_bytes());
        out.extend_from_slice(&(items.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{zip, Item};
    use super::*;
    use std::io::Cursor;

    fn open(bytes: Vec<u8>) -> Result<Archive<Cursor<Vec<u8>>>, ZipError> {
        Archive::open(Cursor::new(bytes))
    }

    #[test]
    fn a_plain_package_reads_back_byte_for_byte() {
        let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let bytes = zip(&[Item::file("Sonatina/Sonatina.exe", b"MZ program"), Item::file("Sonatina/使用说明.txt", "说明".as_bytes()), Item::file("Sonatina/models/htdemucs/model.onnx", &big)]);
        let mut archive = open(bytes).unwrap();
        assert_eq!(archive.entries.len(), 3);
        let model = archive.find("sonatina\\MODELS\\htdemucs\\model.onnx").unwrap().clone();
        let mut out = Vec::new();
        let hash = archive.copy(&model, &mut out, u64::MAX).unwrap();
        assert_eq!(out, big);
        assert_eq!(hash, sha256_bytes(&big));
        let notes = archive.find("Sonatina/使用说明.txt").unwrap().clone();
        assert_eq!(archive.read(&notes, 100).unwrap(), "说明".as_bytes());
        assert!(matches!(archive.copy(&model, &mut Vec::new(), 1000), Err(ZipError::TooLarge(_))), "no more than the list allows");
    }

    #[test]
    fn entries_that_would_leave_the_folder_are_refused() {
        for name in ["../evil.exe", "Sonatina/../../evil.exe", r"..\evil.exe", r"Sonatina\..\..\evil.exe", "/abs/evil.exe", r"C:\evil.exe", "C:evil.exe", "Sonatina/x.txt:hidden", "Sonatina/NUL", "Sonatina/a./b"] {
            let result = open(zip(&[Item::file("Sonatina/Sonatina.exe", b"x"), Item::file(name, b"evil")]));
            assert!(matches!(result, Err(ZipError::UnsafePath(_))), "{name}: {:?}", result.err());
        }
    }

    #[test]
    fn links_duplicates_and_damage_are_refused() {
        assert!(matches!(open(zip(&[Item::link("Sonatina/windows", br"C:\Windows")])), Err(ZipError::Link(_))));
        let mut reparse = Item::file("Sonatina/junction", b"");
        reparse.made_by = 10 << 8;
        reparse.external = 0x400;
        assert!(matches!(open(zip(&[reparse])), Err(ZipError::Link(_))));
        assert!(matches!(open(zip(&[Item::file("Sonatina/a.dll", b"1"), Item::file("SONATINA/A.DLL", b"2")])), Err(ZipError::Duplicate(_))));
        // One byte of the packed data changed: the CRC tells.
        let mut bytes = zip(&[Item { name: "Sonatina/a.txt", data: b"hello world", deflate: false, made_by: 20, external: 0 }]);
        let at = bytes.windows(5).position(|w| w == b"hello").unwrap();
        bytes[at] = b'j';
        let mut archive = open(bytes).unwrap();
        let entry = archive.entries[0].clone();
        assert!(matches!(archive.copy(&entry, &mut Vec::new(), u64::MAX), Err(ZipError::Corrupt(_))));
        assert_eq!(open(b"not a zip at all, just text".to_vec()).err(), Some(ZipError::NotZip));
        let mut cut = zip(&[Item::file("Sonatina/a.txt", b"hello")]);
        cut.truncate(cut.len() - 5);
        assert!(open(cut).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_zip_made_by_windows_powershell_reads_whole() {
        // The tool the packaging script uses, with a Chinese file name.
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("src").join("Sonatina");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("Sonatina.exe"), b"exe").unwrap();
        std::fs::write(src.join("使用说明.txt"), "说明".as_bytes()).unwrap();
        std::fs::write(src.join("sub").join("data.bin"), vec![7u8; 100_000]).unwrap();
        let zip_path = temp.path().join("package.zip");
        let made = std::process::Command::new(crate::integrity::system_dir().join(r"WindowsPowerShell\v1.0\powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", "Compress-Archive -LiteralPath $env:SRC -DestinationPath $env:ZIP"])
            // Do not inherit the module search path of PowerShell 7
            // when launching the system Windows PowerShell 5.1.
            .env("PSModulePath", crate::integrity::system_dir().join(r"WindowsPowerShell\v1.0\Modules"))
            .env("SRC", &src)
            .env("ZIP", &zip_path)
            .status()
            .unwrap();
        assert!(made.success());
        let mut archive = Archive::open(std::fs::File::open(&zip_path).unwrap()).unwrap();
        let notes = archive.find("Sonatina/使用说明.txt").expect("the Chinese name survives").clone();
        assert_eq!(archive.read(&notes, 100).unwrap(), "说明".as_bytes());
        let data = archive.find("Sonatina/sub/data.bin").unwrap().clone();
        assert_eq!(archive.read(&data, u64::MAX).unwrap(), vec![7u8; 100_000]);
    }
}
