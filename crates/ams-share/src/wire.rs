//! One connection between two devices: agreeing on keys, and sealed records.
//!
//! Both sides make a key pair for this connection only (X25519). Whoever
//! listens in learns nothing, but somebody between the two could speak to
//! each of them in the other's name. Against that both screens show six
//! figures made from everything exchanged, and the two people compare them.
//! The calling side first sends a commitment to its key and shows the key
//! only after it has the other's: nobody in the middle can try keys until
//! the figures match, so one attempt succeeds once in a million.
//!
//! Then every record is sealed with ChaCha20-Poly1305, one key for each
//! direction, the record's number as the nonce.

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{digest, hkdf};
use std::io::{self, Read, Write};

/// Also the version: another one does not talk to this one.
const MAGIC: &[u8; 9] = b"SONATINA1";
/// Longest record, sealed.
const RECORD: usize = 256 * 1024;
const TAG: usize = 16;

pub(crate) fn broken(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

pub(crate) fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut out = [0u8; N];
    SystemRandom::new().fill(&mut out).map_err(|_| broken("no random numbers"))?;
    Ok(out)
}

struct Key {
    key: LessSafeKey,
    /// Records sealed or opened with it.
    count: u64,
}

impl Key {
    fn next(&mut self) -> io::Result<Nonce> {
        let mut nonce = [0u8; NONCE_LEN];
        nonce[NONCE_LEN - 8..].copy_from_slice(&self.count.to_be_bytes());
        self.count = self.count.checked_add(1).ok_or_else(|| broken("too many records"))?;
        Ok(Nonce::assume_unique_for_key(nonce))
    }
}

pub(crate) struct Sealed<W> {
    to: W,
    key: Key,
    buffer: Vec<u8>,
}

impl<W: Write> Sealed<W> {
    /// One record: what kind it is, and its content.
    pub fn write(&mut self, kind: u8, content: &[u8]) -> io::Result<()> {
        let length = 1 + content.len() + TAG;
        if length > RECORD {
            return Err(broken("the record is too long"));
        }
        let head = (length as u32).to_be_bytes();
        self.buffer.clear();
        self.buffer.extend_from_slice(&head);
        self.buffer.push(kind);
        self.buffer.extend_from_slice(content);
        let nonce = self.key.next()?;
        let tag = self.key.key.seal_in_place_separate_tag(nonce, Aad::from(head), &mut self.buffer[4..]).map_err(|_| broken("cannot seal"))?;
        self.buffer.extend_from_slice(tag.as_ref());
        self.to.write_all(&self.buffer)
    }
}

pub(crate) struct Opened<R> {
    from: R,
    key: Key,
    buffer: Vec<u8>,
}

impl<R: Read> Opened<R> {
    pub fn read(&mut self) -> io::Result<(u8, &[u8])> {
        let mut head = [0u8; 4];
        self.from.read_exact(&mut head)?;
        let length = u32::from_be_bytes(head) as usize;
        if !(1 + TAG..=RECORD).contains(&length) {
            return Err(broken("a record of impossible length"));
        }
        self.buffer.resize(length, 0);
        self.from.read_exact(&mut self.buffer)?;
        let nonce = self.key.next()?;
        let plain = self.key.key.open_in_place(nonce, Aad::from(head), &mut self.buffer).map_err(|_| broken("a record that was changed on its way"))?;
        Ok((plain[0], &plain[1..]))
    }
}

struct Length(usize);
impl hkdf::KeyType for Length {
    fn len(&self) -> usize {
        self.0
    }
}

fn expand<const N: usize>(from: &hkdf::Prk, what: &[u8]) -> io::Result<[u8; N]> {
    let mut out = [0u8; N];
    from.expand(&[what], Length(N)).and_then(|okm| okm.fill(&mut out)).map_err(|_| broken("no key"))?;
    Ok(out)
}

fn hash(parts: &[&[u8]]) -> [u8; 32] {
    let mut all = digest::Context::new(&digest::SHA256);
    parts.iter().for_each(|p| all.update(p));
    all.finish().as_ref().try_into().unwrap()
}

const COMMIT: &[u8] = b"sonatina share, the key to come";

/// Agree on keys over `stream`. Gives the two sealed directions and the
/// figures to compare.
pub(crate) fn agree<R: Read, W: Write>(mut from: R, mut to: W, calling: bool) -> io::Result<(Opened<R>, Sealed<W>, u32)> {
    let ours = EphemeralPrivateKey::generate(&X25519, &SystemRandom::new()).map_err(|_| broken("no key"))?;
    let public: [u8; 32] = ours.compute_public_key().map_err(|_| broken("no key"))?.as_ref().try_into().map_err(|_| broken("no key"))?;
    let nonce: [u8; 16] = random()?;
    let mut magic = [0u8; 9];
    let (commit, caller, called);
    if calling {
        commit = hash(&[COMMIT, &public, &nonce]);
        to.write_all(&[&MAGIC[..], &commit].concat())?;
        let mut theirs = [0u8; 48];
        from.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "another version"));
        }
        from.read_exact(&mut theirs)?;
        to.write_all(&[&public[..], &nonce].concat())?;
        (caller, called) = ([&public[..], &nonce].concat(), theirs.to_vec());
    } else {
        let mut committed = [0u8; 32];
        from.read_exact(&mut magic)?;
        // Say which version this is, whatever the other is.
        to.write_all(&[&MAGIC[..], &public, &nonce].concat())?;
        if &magic != MAGIC {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "another version"));
        }
        from.read_exact(&mut committed)?;
        let mut theirs = [0u8; 48];
        from.read_exact(&mut theirs)?;
        if hash(&[COMMIT, &theirs]) != committed {
            return Err(broken("not the key that was announced"));
        }
        commit = committed;
        (caller, called) = (theirs.to_vec(), [&public[..], &nonce].concat());
    }
    let all = hash(&[MAGIC, &commit, &called, &caller]);
    let theirs = UnparsedPublicKey::new(&X25519, if calling { &called[..32] } else { &caller[..32] });
    let secret = agree_ephemeral(ours, &theirs, |secret| hkdf::Salt::new(hkdf::HKDF_SHA256, &all).extract(secret)).map_err(|_| broken("no common key"))?;
    let key = |what: &[u8]| -> io::Result<Key> {
        let bytes: [u8; 32] = expand(&secret, what)?;
        Ok(Key { key: LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &bytes).map_err(|_| broken("no key"))?), count: 0 })
    };
    let (out, back): (&[u8], &[u8]) = if calling { (b"caller to called", b"called to caller") } else { (b"called to caller", b"caller to called") };
    let figures = (u64::from_be_bytes(expand(&secret, b"figures to compare")?) % 1_000_000) as u32;
    Ok((Opened { from, key: key(back)?, buffer: Vec::new() }, Sealed { to, key: key(out)?, buffer: Vec::new() }, figures))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (a, listener.accept().unwrap().0)
    }

    /// Keeps a copy of all it writes.
    struct Copied(TcpStream, Arc<Mutex<Vec<u8>>>);
    impl Write for Copied {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            let n = self.0.write(b)?;
            self.1.lock().unwrap().extend_from_slice(&b[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    #[test]
    fn both_sides_show_the_same_figures_and_read_each_other() {
        let (a, b) = pair();
        let other = std::thread::spawn(move || {
            let (mut from, mut to, figures) = agree(b.try_clone().unwrap(), b, false).unwrap();
            assert_eq!(from.read().unwrap(), (7, &b"hello"[..]));
            to.write(8, &[5; 100_000]).unwrap();
            figures
        });
        let sent = Arc::new(Mutex::new(Vec::new()));
        let (mut from, mut to, figures) = agree(a.try_clone().unwrap(), Copied(a, sent.clone()), true).unwrap();
        to.write(7, b"hello").unwrap();
        assert_eq!(from.read().unwrap(), (8, &[5u8; 100_000][..]));
        assert_eq!(other.join().unwrap(), figures);
        assert!(figures < 1_000_000);
        assert!(!sent.lock().unwrap().windows(5).any(|w| w == b"hello"));
    }

    #[test]
    fn somebody_in_the_middle_gives_different_figures() {
        let ((a, m1), (m2, b)) = (pair(), pair());
        let one = std::thread::spawn(move || agree(a.try_clone().unwrap(), a, true).unwrap().2);
        let two = std::thread::spawn(move || agree(b.try_clone().unwrap(), b, false).unwrap().2);
        let left = std::thread::spawn(move || agree(m1.try_clone().unwrap(), m1, false).unwrap().2);
        let right = agree(m2.try_clone().unwrap(), m2, true).unwrap().2;
        let (one, two) = (one.join().unwrap(), two.join().unwrap());
        assert_eq!((one, two), (left.join().unwrap(), right));
        assert_ne!(one, two);
    }

    #[test]
    fn a_key_other_than_the_announced_one_is_refused() {
        let (mut a, b) = pair();
        let other = std::thread::spawn(move || agree(b.try_clone().unwrap(), b, false).err().unwrap().kind());
        a.write_all(&[&MAGIC[..], &[1; 32], &[9; 48]].concat()).unwrap();
        assert_eq!(other.join().unwrap(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_changed_repeated_or_endless_record_is_refused() {
        let key = |n| Key { key: LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &[3; 32]).unwrap()), count: n };
        let mut to = Sealed { to: Vec::new(), key: key(0), buffer: Vec::new() };
        to.write(1, b"abc").unwrap();
        let good = to.to.clone();
        assert_eq!(Opened { from: &good[..], key: key(0), buffer: Vec::new() }.read().unwrap(), (1, &b"abc"[..]));
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 1;
            assert!(Opened { from: &bad[..], key: key(0), buffer: Vec::new() }.read().is_err(), "byte {i}");
        }
        let twice = [good.clone(), good].concat();
        let mut from = Opened { from: &twice[..], key: key(0), buffer: Vec::new() };
        from.read().unwrap();
        assert!(from.read().is_err());
        assert!(Opened { from: &[0xff; 64][..], key: key(0), buffer: Vec::new() }.read().is_err());
        assert!(to.write(1, &vec![0; RECORD]).is_err());
    }
}
