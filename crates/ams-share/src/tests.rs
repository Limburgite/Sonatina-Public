use super::*;
use crate::parcel::tests::song;
use ams_project::{AssetKind, ProjectDir};

fn wait<T>(what: &str, mut until: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(got) = until() {
            return got;
        }
        assert!(Instant::now() < end, "waited in vain: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct Device {
    share: Share,
    library: tempfile::TempDir,
    news: Vec<News>,
}

/// Never outside this computer.
fn device(name: &str, find_port: u16, targets: Vec<SocketAddr>) -> Device {
    let library = tempfile::tempdir().unwrap();
    let options = Options { bind: Ipv4Addr::LOCALHOST, find_port, targets: Some(targets), ..Options::new(name, false, library.path()) };
    Device { share: Share::open(options).unwrap(), library, news: Vec::new() }
}

impl Device {
    fn look(&mut self) -> View {
        let view = self.share.view();
        self.news.extend(view.news.iter().cloned());
        view
    }
    fn address(&self) -> String {
        self.share.view().address.unwrap()
    }
    fn news(&mut self, wanted: impl Fn(&News) -> bool) -> News {
        wait("news", || {
            self.look();
            self.news.iter().position(&wanted).map(|i| self.news.remove(i))
        })
    }
    fn compare(&mut self) -> (u32, bool, String) {
        wait("the figures", || match self.look().phase {
            Phase::Compare { figures, asked, name, .. } => Some((figures, asked, name)),
            _ => None,
        })
    }
    fn together(&mut self) {
        wait("the connection", || matches!(self.look().phase, Phase::Together { .. }).then_some(()));
    }
}

fn joined() -> (Device, Device) {
    let (mut a, mut b) = (device("手机", 0, vec![]), device("Studio PC", 0, vec![]));
    assert!(a.share.connect_to(&b.address()));
    let (one, two) = (a.compare(), b.compare());
    assert_eq!(one.0, two.0);
    assert_eq!((one.1, two.1), (false, true));
    assert_eq!((one.2.as_str(), two.2.as_str()), ("Studio PC", "手机"));
    a.share.confirm();
    b.share.confirm();
    a.together();
    b.together();
    (a, b)
}

#[test]
fn songs_go_both_ways_over_one_connection() {
    let (mut a, mut b) = joined();
    let here: Vec<_> = ["一", "二", "三"].iter().map(|n| song(a.library.path(), n)).collect();
    let there = song(b.library.path(), "四");
    assert_eq!(a.share.offer(&here, false), 3);
    assert_eq!(b.share.offer(&[there], true), 1);
    let offer = wait("the offer", || b.look().offer);
    assert_eq!(offer.songs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["一", "二", "三"]);
    // All these songs have the same sound.
    assert_eq!(offer.known, [true, true, true]);
    assert!(a.look().sending.unwrap().waiting);
    let other = wait("the other offer", || a.look().offer);
    assert!(other.songs[0].sung && !offer.songs[0].sung);
    b.share.answer(true);
    a.share.answer(true);
    assert_eq!(a.news(|n| matches!(n, News::Sent { .. })), News::Sent { songs: 3, name: "Studio PC".into() });
    b.news(|n| matches!(n, News::Sent { .. }));
    for name in ["一", "二", "三"] {
        let News::Arrived { folder, .. } = b.news(|n| matches!(n, News::Arrived { name: n, .. } if n == name)) else { panic!() };
        let dir = ProjectDir::open(&folder).unwrap().0;
        assert!(ams_sing::session::find_parts(&dir).is_some());
        assert!(dir.project.assets.iter().all(|a| a.kind != AssetKind::Recording));
    }
    let News::Arrived { folder, .. } = a.news(|n| matches!(n, News::Arrived { .. })) else { panic!() };
    assert!(ProjectDir::open(&folder).unwrap().0.project.assets.iter().any(|a| a.kind == AssetKind::Recording));
    let (one, two) = (a.look(), b.look());
    assert!(one.sending.is_none() && one.receiving.is_none() && two.sending.is_none() && two.receiving.is_none() && two.offer.is_none());
    // The line stays: once more, and declined.
    assert_eq!(a.share.offer(&here[..1], false), 1);
    wait("the offer", || b.look().offer);
    b.share.answer(false);
    a.news(|n| matches!(n, News::Declined { .. }));
    // Gone is gone, and said to the other side.
    a.share.part();
    b.news(|n| matches!(n, News::Failed { trouble: Trouble::Ended, .. }));
    assert_eq!(b.look().phase, Phase::Free);
}

#[test]
fn nothing_passes_before_both_people_have_agreed() {
    let (mut a, mut b) = (device("a", 0, vec![]), device("b", 0, vec![]));
    let folder = song(a.library.path(), "S");
    assert!(a.share.connect_to(&b.address()));
    a.compare();
    b.compare();
    assert_eq!(a.share.offer(&[folder.clone()], false), 0);
    a.share.confirm();
    wait("their yes", || b.theirs().then_some(()));
    assert_eq!(a.share.offer(&[folder.clone()], false), 0);
    // A device that does not wait is hung up on.
    a.share.0.state().line.as_ref().unwrap().order(Order::Offer(1, vec![parcel::Parcel::of(&folder, false).unwrap()]));
    b.news(|n| matches!(n, News::Failed { .. }));
    let view = b.look();
    assert!(view.offer.is_none() && view.phase == Phase::Free);
    assert_eq!(std::fs::read_dir(b.library.path()).unwrap().count(), 0);
}

impl Device {
    fn theirs(&self) -> bool {
        self.share.0.state().line.as_ref().is_some_and(Line::confirmed_there)
    }
}

#[test]
fn a_transfer_can_be_stopped_from_either_side_and_leaves_nothing_half() {
    for by_sender in [true, false] {
        let (mut a, mut b) = joined();
        let songs: Vec<_> = (0..40).map(|i| song(a.library.path(), &format!("s{i}"))).collect();
        a.share.offer(&songs, true);
        wait("the offer", || b.look().offer);
        b.share.answer(true);
        b.news(|n| matches!(n, News::Arrived { .. }));
        if by_sender { a.share.stop(true) } else { b.share.stop(false) }
        if by_sender { b.news(|n| matches!(n, News::Stopped { .. })) } else { a.news(|n| matches!(n, News::Stopped { .. })) };
        // The line is still good for another song.
        assert_eq!(wait("room", || Some(a.share.offer(&songs[..1], false)).filter(|n| *n > 0)), 1);
        wait("the second offer", || b.look().offer);
        let before = b.news.len();
        b.share.answer(true);
        a.news(|n| matches!(n, News::Sent { .. }));
        assert!(before <= 40);
        for entry in std::fs::read_dir(b.library.path()).unwrap() {
            let path = entry.unwrap().path();
            assert!(ProjectDir::open(&path).is_ok(), "{}", path.display());
        }
    }
}

#[test]
fn devices_find_each_other_and_one_that_lets_nobody_in_comes_over() {
    // Another run of these tests may go on beside this one.
    let port = |n: u16| 48_000 + (std::process::id() % 4000) as u16 * 4 + n;
    let to = |n: u16| SocketAddr::from((Ipv4Addr::LOCALHOST, port(n)));
    let (mut a, mut b) = (device("a", port(1), vec![to(2)]), device("b", port(2), vec![to(1)]));
    let peer = wait("b", || a.look().peers.first().cloned());
    assert_eq!(peer.name, "b");
    // As if b's computer let nobody in.
    a.share.0.state().known[0].call.port = 9;
    a.share.0.state().known[0].seen = Instant::now() + Duration::from_secs(60);
    let of = a.share.0.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let still = stop.clone();
    let keep = std::thread::spawn(move || while !still.load(Relaxed) {
        if let Some(k) = of.state().known.first_mut() { k.call.port = 9; }
        std::thread::sleep(Duration::from_millis(1));
    });
    a.share.connect(&peer.id);
    let (one, two) = (a.compare(), b.compare());
    stop.store(true, Relaxed);
    keep.join().unwrap();
    assert_eq!(one.0, two.0);
    assert_eq!((one.1, two.1), (false, true));
    drop(b);
    a.news(|n| matches!(n, News::Failed { trouble: Trouble::Ended | Trouble::Lost, .. }));
    a.share.0.state().known.iter_mut().for_each(|k| k.seen = Instant::now() - GONE);
    wait("b to be forgotten", || a.look().peers.is_empty().then_some(()));
}

#[test]
fn both_pressing_at_once_gives_one_connection() {
    for _ in 0..5 {
        let (mut a, mut b) = (device("a", 0, vec![]), device("b", 0, vec![]));
        let (to_a, to_b) = (a.address(), b.address());
        std::thread::scope(|s| {
            s.spawn(|| a.share.connect_to(&to_b));
            s.spawn(|| b.share.connect_to(&to_a));
        });
        // Until both connections have met: that is over at once.
        std::thread::sleep(Duration::from_millis(300));
        let same = a.compare().0;
        assert_eq!(b.compare().0, same);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!((a.compare().0, b.compare().0), (same, same));
        assert!(a.news.is_empty() && b.news.is_empty(), "{:?} {:?}", a.news, b.news);
    }
}

#[test]
fn a_third_device_is_told_that_two_are_busy_and_wrong_addresses_are_refused() {
    let (a, mut b) = joined();
    let mut c = device("c", 0, vec![]);
    assert!(c.share.connect_to(&b.address()));
    c.news(|n| matches!(n, News::Failed { trouble: Trouble::Busy, .. }));
    assert!(matches!(b.look().phase, Phase::Together { .. }));
    for bad in ["", "hello", "192.168.1.5", "8.8.8.8:80", "[::1]:80", &c.address()] {
        assert!(!c.share.connect_to(bad), "{bad}");
    }
    // Typed with a Chinese keyboard.
    assert!(c.share.connect_to(&a.address().replace(':', "：").replace('.', "。")));
    c.news(|n| matches!(n, News::Failed { trouble: Trouble::Busy, .. }));
}

#[test]
fn strangers_who_say_nothing_or_nonsense_do_no_harm() {
    use std::io::{Read, Write};
    let mut b = device("b", 0, vec![]);
    let mut s = TcpStream::connect(b.address()).unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n                                     ").unwrap();
    let mut answer = Vec::new();
    let _ = s.read_to_end(&mut answer);
    assert!(answer.len() <= 57);
    let silent: Vec<_> = (0..8).map(|_| TcpStream::connect(b.address()).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(200));
    assert!(b.share.0.strangers.load(Relaxed) <= STRANGERS);
    drop(silent);
    wait("room", || (b.share.0.strangers.load(Relaxed) == 0).then_some(()));
    let mut a = device("a", 0, vec![]);
    assert!(a.share.connect_to(&b.address()));
    assert_eq!(a.compare().0, b.compare().0);
}

#[test]
fn leftovers_of_an_ended_app_go_and_nothing_else() {
    let library = tempfile::tempdir().unwrap();
    let make = |name: &str, hours: u64| {
        let dir = library.path().join(name);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("assets/a.flac"), b"x").unwrap();
        let then = std::time::SystemTime::now() - Duration::from_secs(hours * 3600);
        for path in [dir.join("assets"), dir.clone()] {
            // A folder's own time can only be set through a handle of its own kind; where that fails the test says so.
            let mut open = std::fs::OpenOptions::new();
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                open.write(true).custom_flags(0x0200_0000);
            }
            #[cfg(not(windows))]
            open.read(true);
            open.open(&path).unwrap().set_modified(then).unwrap();
        }
        dir
    };
    let (old, new, song) = (make(".receive-old", 5), make(".receive-new", 0), make("receive-song", 9));
    crate::parcel::sweep(library.path());
    assert!(!old.exists() && new.exists() && song.exists());
}
