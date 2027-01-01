//! The signed version file, `windows.signed.json`:
//!
//! ```json
//! {"payload": "<hex of the payload's exact bytes>",
//!  "signatures": [{"keyid": "sonatina-update-2027a", "alg": "ecdsa-p256-sha256", "sig": "<hex DER>"}]}
//! ```
//!
//! The payload is JSON and says what is being published:
//!
//! ```json
//! {"product": "sonatina", "platform": "windows", "arch": "x64", "channel": "stable",
//!  "version": "0.2.0", "build": "…", "released": "2027-01-10",
//!  "signed_at": "2027-01-10T09:00:00Z", "expires": "2027-07-09T09:00:00Z",
//!  "notes": {"zh": "…", "en": "…"}, "page": "https://limburgite.com/sonatina/",
//!  "package": {"url": "https://dl.limburgite.com/sonatina/0.2.0/….zip", "size": 1, "sha256": "…"},
//!  "components": "<SHA-256 of the package's components.json>"}
//! ```
//!
//! The signature (ECDSA P-256 over SHA-256, as `openssl dgst -sha256 -sign`
//! writes it) is checked over the payload's exact bytes with Windows' own
//! cryptography (CNG), before the payload is read at all; there is no JSON
//! canonical form to get wrong. Hex, not Base64: nothing in the program
//! decodes Base64.
//!
//! Refused: no signature, a signature by a key the program does not carry,
//! a wrong signature, another product, platform, architecture or channel,
//! an expired file, a file signed in the future (the computer's clock is
//! probably wrong), a file older than one already seen (an old file served
//! again), and a package from anywhere but the download address.

use super::Version;
use crate::lang::tr;

/// A public key the program trusts: an id and the 65-byte uncompressed
/// P-256 point (04 ‖ X ‖ Y).
#[derive(Clone, Debug)]
pub struct Key {
    pub id: String,
    pub public: [u8; 65],
}

/// What the version file must be for.
pub struct Expect<'a> {
    pub channel: &'a str,
    /// Packages must be under this address.
    pub downloads: &'a str,
}

/// A version file whose signature and fields were checked.
#[derive(Clone, Debug)]
pub struct Signed {
    pub version: Version,
    pub released: String,
    /// Seconds since 1970 (UTC).
    pub signed_at: u64,
    pub notes_zh: String,
    pub notes_en: String,
    pub page: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    /// SHA-256 of the package's components list.
    pub components: String,
    pub keyid: String,
}

/// Why a version file is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Unreadable,
    Unsigned,
    UnknownKey,
    BadSignature,
    /// Another product, platform or architecture.
    NotForThis,
    WrongChannel,
    Expired,
    /// Signed more than a day ahead of this computer's clock.
    FromTheFuture,
    /// Older than a version file this computer has already seen.
    Replayed,
    /// The package is not at the download address.
    Elsewhere,
}

impl Refusal {
    /// One sentence for the settings.
    pub fn text(self) -> String {
        match self {
            Refusal::Unreadable => tr("无法解读官网上的版本信息。").to_string(),
            Refusal::Unsigned => tr("官网上的版本信息没有签名。为确保安全，不安装更新。").to_string(),
            Refusal::UnknownKey => tr("官网上的版本信息并非由 Sonatina 的发布者签名。为确保安全，不安装更新。").to_string(),
            Refusal::BadSignature => tr("官网上的版本信息签名无效，可能被篡改。为确保安全，不安装更新。").to_string(),
            Refusal::NotForThis => tr("官网上的版本信息不是给这个版本的 Sonatina 的，不安装更新。").to_string(),
            Refusal::WrongChannel => tr("官网上的版本信息属于另一个发布渠道，不安装更新。").to_string(),
            Refusal::Expired => tr("官网上的版本信息已过期，无法确认是不是最新的。请检查电脑的日期，或稍后再试。").to_string(),
            Refusal::FromTheFuture => tr("电脑的日期可能不对，无法确认官网上的版本信息。").to_string(),
            Refusal::Replayed => tr("官网上的版本信息比上次检查时看到的旧，可能被替换过，不安装更新。").to_string(),
            Refusal::Elsewhere => tr("安装包不在 Sonatina 的下载地址上，为了安全，不安装更新。").to_string(),
        }
    }
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text: String = text.chars().filter(|c| !c.is_whitespace() && *c != ':').collect();
    if text.len() % 2 != 0 {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

/// A key from its id and its public point in hex (colons and spaces
/// allowed, as `openssl pkey -pubin -text` prints it).
pub fn key(id: &str, hex: &str) -> Option<Key> {
    let bytes = unhex(hex)?;
    let public: [u8; 65] = bytes.try_into().ok()?;
    (public[0] == 4).then(|| Key { id: id.to_string(), public })
}

/// "2027-01-10T09:00:00Z" as seconds since 1970.
pub fn parse_time(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z' {
        return None;
    }
    let num = |from: usize, to: usize| text.get(from..to)?.parse::<u64>().ok();
    let (y, m, d, h, mi, s) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    // Days since 1970-01-01 from a civil date (Howard Hinnant's algorithm).
    let (y, m) = (y as i64 - if m <= 2 { 1 } else { 0 }, m as i64);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days as u64 * 86_400 + h * 3600 + mi * 60 + s)
}

/// The computer's clock, in seconds since 1970 (UTC).
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A DER `SEQUENCE { INTEGER r, INTEGER s }` as the 64 bytes r ‖ s that
/// CNG takes.
fn der_to_raw(der: &[u8]) -> Option<[u8; 64]> {
    fn integer(b: &[u8]) -> Option<(&[u8], &[u8])> {
        if b.len() < 2 || b[0] != 0x02 || b[1] as usize > 33 || b.len() < 2 + b[1] as usize || b[1] == 0 {
            return None;
        }
        let (value, rest) = b[2..].split_at(b[1] as usize);
        Some((value, rest))
    }
    if der.len() < 2 || der[0] != 0x30 || der[1] as usize != der.len() - 2 {
        return None;
    }
    let (r, rest) = integer(&der[2..])?;
    let (s, rest) = integer(rest)?;
    if !rest.is_empty() {
        return None;
    }
    let mut raw = [0u8; 64];
    for (value, at) in [(r, 0), (s, 32)] {
        let value = match value {
            [0, tail @ ..] => tail,
            v => v,
        };
        if value.len() > 32 {
            return None;
        }
        raw[at + 32 - value.len()..at + 32].copy_from_slice(value);
    }
    Some(raw)
}

#[cfg(windows)]
mod cng {
    use std::ffi::c_void;
    use std::ptr::null;

    #[link(name = "bcrypt", kind = "raw-dylib")]
    extern "system" {
        fn BCryptOpenAlgorithmProvider(handle: *mut isize, alg: *const u16, implementation: *const u16, flags: u32) -> i32;
        fn BCryptCloseAlgorithmProvider(handle: isize, flags: u32) -> i32;
        fn BCryptImportKeyPair(alg: isize, import_key: isize, blob_type: *const u16, key: *mut isize, input: *const u8, len: u32, flags: u32) -> i32;
        fn BCryptDestroyKey(key: isize) -> i32;
        fn BCryptVerifySignature(key: isize, padding: *const c_void, hash: *const u8, hash_len: u32, sig: *const u8, sig_len: u32, flags: u32) -> i32;
        #[cfg(test)]
        fn BCryptGenerateKeyPair(alg: isize, key: *mut isize, length: u32, flags: u32) -> i32;
        #[cfg(test)]
        fn BCryptFinalizeKeyPair(key: isize, flags: u32) -> i32;
        #[cfg(test)]
        fn BCryptExportKey(key: isize, export_key: isize, blob_type: *const u16, out: *mut u8, out_len: u32, result: *mut u32, flags: u32) -> i32;
        #[cfg(test)]
        fn BCryptSignHash(key: isize, padding: *const c_void, hash: *const u8, hash_len: u32, sig: *mut u8, sig_len: u32, result: *mut u32, flags: u32) -> i32;
    }

    const ECDSA_PUBLIC_P256_MAGIC: u32 = 0x3153_4345;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// The ECDSA P-256 provider, closed when dropped.
    struct Provider(isize);

    impl Provider {
        fn open() -> Option<Provider> {
            let mut handle = 0isize;
            let name = wide("ECDSA_P256");
            // SAFETY: NUL-terminated name, an output handle.
            (unsafe { BCryptOpenAlgorithmProvider(&mut handle, name.as_ptr(), null(), 0) } == 0).then_some(Provider(handle))
        }
    }

    impl Drop for Provider {
        fn drop(&mut self) {
            // SAFETY: a handle opened above.
            unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
        }
    }

    struct KeyHandle(isize);

    impl Drop for KeyHandle {
        fn drop(&mut self) {
            // SAFETY: a key handle made by CNG.
            unsafe { BCryptDestroyKey(self.0) };
        }
    }

    /// Whether `sig` (r ‖ s) is a valid signature of the SHA-256 `hash` by
    /// the public key `point` (04 ‖ X ‖ Y).
    pub fn verify(point: &[u8; 65], hash: &[u8; 32], sig: &[u8; 64]) -> bool {
        let Some(provider) = Provider::open() else { return false };
        let mut blob = Vec::with_capacity(72);
        blob.extend_from_slice(&ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
        blob.extend_from_slice(&32u32.to_le_bytes());
        blob.extend_from_slice(&point[1..]);
        let kind = wide("ECCPUBLICBLOB");
        let mut key = 0isize;
        // SAFETY: the blob and the type name live for the call.
        if unsafe { BCryptImportKeyPair(provider.0, 0, kind.as_ptr(), &mut key, blob.as_ptr(), blob.len() as u32, 0) } != 0 {
            return false;
        }
        let key = KeyHandle(key);
        // SAFETY: the hash and signature buffers have the lengths given.
        unsafe { BCryptVerifySignature(key.0, null(), hash.as_ptr(), 32, sig.as_ptr(), 64, 0) == 0 }
    }

    /// A TEST-ONLY signer: a key pair made in memory for one test run and
    /// never stored.
    #[cfg(test)]
    pub struct TestSigner {
        _provider: Provider,
        key: KeyHandle,
        pub public: [u8; 65],
    }

    #[cfg(test)]
    impl TestSigner {
        pub fn new() -> TestSigner {
            let provider = Provider::open().unwrap();
            let mut key = 0isize;
            // SAFETY: CNG fills the handle; the export buffer has the length
            // given.
            unsafe {
                assert_eq!(BCryptGenerateKeyPair(provider.0, &mut key, 256, 0), 0);
                assert_eq!(BCryptFinalizeKeyPair(key, 0), 0);
                let kind = wide("ECCPUBLICBLOB");
                let mut blob = [0u8; 72];
                let mut len = 0u32;
                assert_eq!(BCryptExportKey(key, 0, kind.as_ptr(), blob.as_mut_ptr(), 72, &mut len, 0), 0);
                let mut public = [4u8; 65];
                public[1..].copy_from_slice(&blob[8..72]);
                TestSigner { _provider: provider, key: KeyHandle(key), public }
            }
        }

        pub fn sign(&self, hash: &[u8; 32]) -> [u8; 64] {
            let mut sig = [0u8; 64];
            let mut len = 0u32;
            // SAFETY: buffers of the lengths given.
            assert_eq!(unsafe { BCryptSignHash(self.key.0, null(), hash.as_ptr(), 32, sig.as_mut_ptr(), 64, &mut len, 0) }, 0);
            sig
        }
    }
}

fn signature_holds(key: &Key, payload: &[u8], der: &[u8]) -> bool {
    let Some(raw) = der_to_raw(der) else { return false };
    let hash = ams_core::integrity::sha256(payload);
    #[cfg(windows)]
    {
        cng::verify(&key.public, &hash, &raw)
    }
    #[cfg(not(windows))]
    {
        // No system verifier here: nothing is trusted.
        let _ = (key, hash, raw);
        false
    }
}

/// Checks a signed version file: signature first, then what it says. `now`
/// is the computer's clock and `seen` the newest signing time this computer
/// has accepted before, if any.
pub fn check(json: &str, keys: &[Key], expect: &Expect, now: u64, seen: Option<u64>) -> Result<Signed, Refusal> {
    let envelope: serde_json::Value = serde_json::from_str(json).map_err(|_| Refusal::Unreadable)?;
    let payload = envelope["payload"].as_str().and_then(unhex).ok_or(Refusal::Unreadable)?;
    let signatures = envelope["signatures"].as_array().cloned().unwrap_or_default();
    if signatures.is_empty() {
        return Err(Refusal::Unsigned);
    }
    let mut by_known_key = false;
    let mut keyid = None;
    for sig in &signatures {
        let Some(key) = keys.iter().find(|k| Some(k.id.as_str()) == sig["keyid"].as_str()) else { continue };
        by_known_key = true;
        if sig["alg"].as_str() != Some("ecdsa-p256-sha256") {
            continue;
        }
        if sig["sig"].as_str().and_then(unhex).is_some_and(|der| signature_holds(key, &payload, &der)) {
            keyid = Some(key.id.clone());
            break;
        }
    }
    let keyid = match (keyid, by_known_key) {
        (Some(id), _) => id,
        (None, true) => return Err(Refusal::BadSignature),
        (None, false) => return Err(Refusal::UnknownKey),
    };

    // From here on the payload is the publisher's.
    let doc: serde_json::Value = serde_json::from_slice(&payload).map_err(|_| Refusal::Unreadable)?;
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().trim().to_string();
    if doc["product"].as_str() != Some("sonatina") || doc["platform"].as_str() != Some("windows") || doc["arch"].as_str() != Some("x64") {
        return Err(Refusal::NotForThis);
    }
    if doc["channel"].as_str() != Some(expect.channel) {
        return Err(Refusal::WrongChannel);
    }
    let version = doc["version"].as_str().and_then(Version::parse).ok_or(Refusal::Unreadable)?;
    let signed_at = doc["signed_at"].as_str().and_then(parse_time).ok_or(Refusal::Unreadable)?;
    let expires = doc["expires"].as_str().and_then(parse_time).ok_or(Refusal::Unreadable)?;
    if signed_at > now + 86_400 {
        return Err(Refusal::FromTheFuture);
    }
    if expires <= now {
        return Err(Refusal::Expired);
    }
    if seen.is_some_and(|seen| signed_at < seen) {
        return Err(Refusal::Replayed);
    }
    let package = &doc["package"];
    let url = package["url"].as_str().unwrap_or_default().to_string();
    if !url.starts_with(expect.downloads) || !url.to_ascii_lowercase().ends_with(".zip") || url[expect.downloads.len()..].contains("..") {
        return Err(Refusal::Elsewhere);
    }
    let sha = |v: &serde_json::Value| v.as_str().map(str::to_ascii_lowercase).filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    let sha256 = sha(&package["sha256"]).ok_or(Refusal::Unreadable)?;
    let components = sha(&doc["components"]).ok_or(Refusal::Unreadable)?;
    let size = package["size"].as_u64().filter(|s| *s > 0).ok_or(Refusal::Unreadable)?;
    Ok(Signed {
        version,
        released: text(&doc["released"]).chars().take(10).collect(),
        signed_at,
        notes_zh: text(&doc["notes"]["zh"]),
        notes_en: text(&doc["notes"]["en"]),
        page: text(&doc["page"]),
        url,
        size,
        sha256,
        components,
        keyid,
    })
}

/// The newest signing time accepted on this computer, per channel: an
/// older version file is refused afterwards. Kept in the user's local app
/// data (`AMS_USAGE_DIR` moves it in developer builds). A file that cannot be read counts as none:
/// this must never stop an update on its own.
pub struct Seen {
    file: Option<std::path::PathBuf>,
}

impl Seen {
    pub fn open() -> Seen {
        #[cfg(debug_assertions)]
        if let Some(dir) = std::env::var_os("AMS_USAGE_DIR") {
            return Seen { file: Some(std::path::PathBuf::from(dir).join("update-state.json")) };
        }
        Seen { file: std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Sonatina").join("update-state.json")) }
    }

    #[cfg(test)]
    pub fn at(file: std::path::PathBuf) -> Seen {
        Seen { file: Some(file) }
    }

    fn read(&self) -> serde_json::Value {
        self.file.as_ref().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(serde_json::json!({}))
    }

    pub fn get(&self, channel: &str) -> Option<u64> {
        self.read()[channel]["signed_at"].as_u64()
    }

    /// Remembers `signed_at` if it is newer than what is kept.
    pub fn remember(&self, channel: &str, signed_at: u64) {
        let Some(file) = &self.file else { return };
        if self.get(channel).is_some_and(|kept| kept >= signed_at) {
            return;
        }
        let mut doc = self.read();
        if !doc.is_object() {
            doc = serde_json::json!({});
        }
        doc[channel] = serde_json::json!({ "signed_at": signed_at });
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = file.with_extension("json.tmp");
        if std::fs::write(&tmp, doc.to_string()).is_ok() {
            let _ = ams_core::integrity::replace_file(&tmp, file);
        }
    }
}

/// The version recorded in a Sonatina.exe (its VS_FIXEDFILEINFO), as
/// major, minor, patch: the program that will run must be the version the
/// signed file names.
pub fn exe_version(bytes: &[u8]) -> Option<[u64; 3]> {
    const SIGNATURE: [u8; 8] = [0xBD, 0x04, 0xEF, 0xFE, 0x00, 0x00, 0x01, 0x00];
    let at = bytes.windows(8).position(|w| w == SIGNATURE)?;
    let fixed = bytes.get(at..at + 16)?;
    let ms = u32::from_le_bytes(fixed[8..12].try_into().ok()?);
    let ls = u32::from_le_bytes(fixed[12..16].try_into().ok()?);
    Some([(ms >> 16) as u64, (ms & 0xFFFF) as u64, (ls >> 16) as u64])
}

#[cfg(all(test, windows))]
pub(crate) mod tests {
    use super::*;

    /// DER from r ‖ s, as OpenSSL writes it.
    fn raw_to_der(raw: &[u8; 64]) -> Vec<u8> {
        let int = |v: &[u8]| {
            let v: Vec<u8> = v.iter().copied().skip_while(|b| *b == 0).collect();
            let mut out = vec![0x02];
            let pad = v.first().is_some_and(|b| b & 0x80 != 0);
            out.push((v.len() + pad as usize) as u8);
            if pad {
                out.push(0);
            }
            out.extend(v);
            out
        };
        let body = [int(&raw[..32]), int(&raw[32..])].concat();
        [vec![0x30, body.len() as u8], body].concat()
    }

    pub(crate) fn hex(bytes: &[u8]) -> String {
        ams_core::integrity::hex(bytes)
    }

    /// A TEST-ONLY key made for this run, and a way to sign with it.
    pub(crate) struct Signer {
        inner: cng::TestSigner,
        pub id: String,
    }

    impl Signer {
        pub(crate) fn new(id: &str) -> Signer {
            Signer { inner: cng::TestSigner::new(), id: id.to_string() }
        }

        pub(crate) fn key(&self) -> Key {
            Key { id: self.id.clone(), public: self.inner.public }
        }

        pub(crate) fn envelope(&self, payload: &str) -> String {
            let hash = ams_core::integrity::sha256(payload.as_bytes());
            let der = raw_to_der(&self.inner.sign(&hash));
            serde_json::json!({"payload": hex(payload.as_bytes()), "signatures": [{"keyid": self.id, "alg": "ecdsa-p256-sha256", "sig": hex(&der)}]}).to_string()
        }
    }

    pub(crate) const DOWNLOADS: &str = "https://dl.limburgite.com/sonatina/";
    pub(crate) const NOW: u64 = 1_797_000_000; // 2026-12-11 14:40 UTC

    pub(crate) fn payload(channel: &str, version: &str, signed_at: &str, expires: &str, url: &str) -> String {
        format!(
            r#"{{"product":"sonatina","platform":"windows","arch":"x64","channel":"{channel}","version":"{version}","build":"t1","released":"2026-12-10",
"signed_at":"{signed_at}","expires":"{expires}","notes":{{"zh":"中文","en":"English"}},"page":"https://limburgite.com/sonatina/",
"package":{{"url":"{url}","size":1234,"sha256":"{sha}"}},"components":"{comp}"}}"#,
            sha = "ab".repeat(32),
            comp = "cd".repeat(32)
        )
    }

    fn good(version: &str) -> String {
        payload("test", version, "2026-12-10T00:00:00Z", "2027-06-01T00:00:00Z", &format!("{DOWNLOADS}{version}/Sonatina-{version}-windows-x64.zip"))
    }

    const EXPECT: Expect = Expect { channel: "test", downloads: DOWNLOADS };

    #[test]
    fn a_correctly_signed_file_is_accepted() {
        let signer = Signer::new("test-only-a");
        let signed = check(&signer.envelope(&good("0.2.0")), &[signer.key()], &EXPECT, NOW, None).unwrap();
        assert_eq!(signed.version, Version::parse("0.2.0").unwrap());
        assert_eq!((signed.size, signed.sha256.as_str(), signed.keyid.as_str()), (1234, "ab".repeat(32).as_str(), "test-only-a"));
        assert_eq!(signed.components, "cd".repeat(32));
        assert_eq!(signed.signed_at, parse_time("2026-12-10T00:00:00Z").unwrap());
    }

    #[test]
    fn forged_unsigned_and_foreign_files_are_refused() {
        let signer = Signer::new("test-only-a");
        let keys = [signer.key()];
        let envelope = signer.envelope(&good("0.2.0"));
        // The payload changed after signing: 0.2.0 → 9.9.9.
        let mut doc: serde_json::Value = serde_json::from_str(&envelope).unwrap();
        doc["payload"] = hex(good("9.9.9").as_bytes()).into();
        assert_eq!(check(&doc.to_string(), &keys, &EXPECT, NOW, None).unwrap_err(), Refusal::BadSignature);
        // The signature changed.
        let mut doc: serde_json::Value = serde_json::from_str(&envelope).unwrap();
        let sig = doc["signatures"][0]["sig"].as_str().unwrap().to_string();
        let flipped = format!("{}{}", &sig[..20], if &sig[20..21] == "0" { "1" } else { "0" }) + &sig[21..];
        doc["signatures"][0]["sig"] = flipped.into();
        assert_eq!(check(&doc.to_string(), &keys, &EXPECT, NOW, None).unwrap_err(), Refusal::BadSignature);
        // No signatures at all, and the old unsigned format.
        let unsigned = serde_json::json!({"payload": hex(good("0.2.0").as_bytes()), "signatures": []}).to_string();
        assert_eq!(check(&unsigned, &keys, &EXPECT, NOW, None).unwrap_err(), Refusal::Unsigned);
        assert_eq!(check(r#"{"schema":1,"product":"sonatina","version":"9.9.9"}"#, &keys, &EXPECT, NOW, None).unwrap_err(), Refusal::Unreadable);
        // Signed by a key the program does not carry (its id even claims to
        // be ours): refused either way.
        let stranger = Signer::new("someone-else");
        assert_eq!(check(&stranger.envelope(&good("0.2.0")), &keys, &EXPECT, NOW, None).unwrap_err(), Refusal::UnknownKey);
        let impostor = Signer::new("test-only-a");
        assert_eq!(check(&impostor.envelope(&good("0.2.0")), &keys, &EXPECT, NOW, None).unwrap_err(), Refusal::BadSignature);
        assert_eq!(check("<html>", &keys, &EXPECT, NOW, None).unwrap_err(), Refusal::Unreadable);
    }

    #[test]
    fn wrong_channel_product_time_and_place_are_refused() {
        let signer = Signer::new("k");
        let keys = [signer.key()];
        let refuse = |payload: String| check(&signer.envelope(&payload), &keys, &EXPECT, NOW, None).unwrap_err();
        let url = format!("{DOWNLOADS}0.2.0/Sonatina-0.2.0-windows-x64.zip");
        assert_eq!(refuse(payload("stable", "0.2.0", "2026-12-10T00:00:00Z", "2027-06-01T00:00:00Z", &url)), Refusal::WrongChannel);
        assert_eq!(refuse(good("0.2.0").replace(r#""arch":"x64""#, r#""arch":"arm64""#)), Refusal::NotForThis);
        assert_eq!(refuse(good("0.2.0").replace(r#""product":"sonatina""#, r#""product":"larimar""#)), Refusal::NotForThis);
        assert_eq!(refuse(payload("test", "0.2.0", "2026-06-01T00:00:00Z", "2026-12-01T00:00:00Z", &url)), Refusal::Expired);
        assert_eq!(refuse(payload("test", "0.2.0", "2027-01-01T00:00:00Z", "2027-06-01T00:00:00Z", &url)), Refusal::FromTheFuture);
        assert_eq!(refuse(payload("test", "0.2.0", "2026-12-10T00:00:00Z", "2027-06-01T00:00:00Z", "https://example.com/Sonatina.zip")), Refusal::Elsewhere);
        assert_eq!(refuse(payload("test", "0.2.0", "2026-12-10T00:00:00Z", "2027-06-01T00:00:00Z", &format!("{DOWNLOADS}../evil/x.zip"))), Refusal::Elsewhere);
        assert_eq!(refuse(payload("test", "0.2.0", "2026-12-10T00:00:00Z", "2027-06-01T00:00:00Z", &format!("{DOWNLOADS}0.2.0/Sonatina.exe"))), Refusal::Elsewhere);
        assert_eq!(refuse(good("0.2.0").replace(&"cd".repeat(32), "none")), Refusal::Unreadable, "no components hash, no install");
    }

    #[test]
    fn an_older_file_served_again_is_refused_once_a_newer_one_was_seen() {
        let temp = tempfile::tempdir().unwrap();
        let seen = Seen::at(temp.path().join("update-state.json"));
        let signer = Signer::new("k");
        let keys = [signer.key()];
        let url = format!("{DOWNLOADS}0.2.0/Sonatina-0.2.0-windows-x64.zip");
        let newer = signer.envelope(&payload("test", "0.2.0", "2026-12-11T00:00:00Z", "2027-06-01T00:00:00Z", &url));
        let older = signer.envelope(&payload("test", "0.1.9", "2026-11-01T00:00:00Z", "2027-05-01T00:00:00Z", &url));
        let first = check(&newer, &keys, &EXPECT, NOW, seen.get("test")).unwrap();
        seen.remember("test", first.signed_at);
        assert_eq!(check(&older, &keys, &EXPECT, NOW, seen.get("test")).unwrap_err(), Refusal::Replayed);
        assert!(check(&newer, &keys, &EXPECT, NOW, seen.get("test")).is_ok(), "the same file again is fine");
        // Another channel keeps its own record; an unreadable record is no record.
        assert!(seen.get("stable").is_none());
        std::fs::write(temp.path().join("update-state.json"), b"\xff\xfe garbage").unwrap();
        assert!(check(&older, &keys, &EXPECT, NOW, seen.get("test")).is_ok());
    }

    #[test]
    fn a_signature_made_by_openssl_is_read() {
        // Public OpenSSL signature fixture for interoperability testing.
        let public = "0471d28b4506efd12827caec04f1c69c14dc7c9ed4bb982cb92fabe5da6dedd4c51183ccf9be4b6a63c650caa38cb8101d48a827d21642df52d2a51104fdd45e69";
        let sig = "3046022100cd5ed4301557ad3c10c3371a2f28fd7a0941b671e9de6d6c666f3aae125c883e022100c53ddb502e90509b776a61e0e5acc9acee80640c46ecbe5ecb9ce5d7bdf904fd";
        let payload = r#"{"product":"sonatina","platform":"windows","arch":"x64","channel":"test","version":"0.1.4","signed_at":"2026-12-13T12:00:00Z","expires":"2027-06-13T00:00:00Z","package":{"url":"https://dl.limburgite.com/sonatina/0.1.4/Sonatina-0.1.4-windows-x64.zip","size":228208188,"sha256":"abababababababababababababababababababababababababababababababab"}}"#;
        let openssl = key("test-only-openssl", public).unwrap();
        let der = unhex(sig).unwrap();
        assert!(signature_holds(&openssl, payload.as_bytes(), &der));
        assert!(!signature_holds(&openssl, payload.replace("0.1.4", "9.9.9").as_bytes(), &der), "a changed payload fails");
        assert!(key("x", &public.replace("0471", "0571")).is_none(), "only uncompressed points");
        assert!(key("x", "04:71").is_none());
        // DER details: leading zeros, nothing after the two numbers.
        let raw = der_to_raw(&der).unwrap();
        assert_eq!(raw[0], 0xcd);
        assert!(der_to_raw(&der[..der.len() - 1]).is_none());
        let mut long = der.clone();
        long.push(0);
        assert!(der_to_raw(&long).is_none());
    }

    #[test]
    fn times_are_read_strictly() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(parse_time("2026-12-13T12:30:15Z"), Some(1_797_165_015));
        for bad in ["2026-12-13", "2026-12-13T12:30:15", "2026-13-01T00:00:00Z", "2026-12-13 12:30:15Z", "２026-12-13T12:30:15Z"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_version_of_a_program_is_read_from_its_version_resource() {
        let mut exe = vec![0u8; 100];
        exe.extend_from_slice(&[0xBD, 0x04, 0xEF, 0xFE, 0x00, 0x00, 0x01, 0x00]);
        exe.extend_from_slice(&((2u32 << 16) | 13).to_le_bytes());
        exe.extend_from_slice(&(4u32 << 16).to_le_bytes());
        assert_eq!(exe_version(&exe), Some([2, 13, 4]));
        assert_eq!(exe_version(b"MZ nothing"), None);
    }
}
