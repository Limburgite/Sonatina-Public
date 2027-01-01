//! Never outside this computer: everything goes over 127.0.0.1, between
//! libraries that are gone afterwards.

use super::*;
use crate::lang::{self, Lang};
use ams_sing::{lyrics, session};
use egui::{Event, PointerButton, RawInput, Shape};
use std::net::{Ipv4Addr, SocketAddr};

const FULL: egui::Vec2 = vec2(1120.0, 720.0);

/// A song of one second, with its parts, its words and a recording.
fn song(library: &Path, name: &str) -> PathBuf {
    let root = library.join(format!("{name}.amsproj"));
    let work = tempfile::tempdir().unwrap();
    let tone = |hz: f32| -> Vec<f32> { (0..48_000).map(|i| 0.2 * (i as f32 / 48_000.0 * hz * std::f32::consts::TAU).sin()).collect() };
    let wav = |file: &str, hz: f32| {
        let path = work.path().join(file);
        ams_media::write_wav(&path, &ams_core::AudioBuffer { sample_rate: 48_000, channels: 1, samples: tone(hz) }, ams_media::BitDepth::I16, false).unwrap();
        path
    };
    let mut dir = ProjectDir::create(&root, name, 48_000).unwrap();
    session::prepare_pair(&mut dir, &wav("voice.wav", 440.0), &wav("music.wav", 220.0)).unwrap();
    dir.project.lyrics = Some(lyrics::parse_lrc("[00:00.10]夜航\n", "text").unwrap());
    session::store_take(&mut dir, &tone(441.0), 48_000, 0.0, 0.0).unwrap();
    dir.save().unwrap();
    root
}

fn local(name: &str, computer: bool, library: &Path) -> Options {
    Options { bind: Ipv4Addr::LOCALHOST, find_port: 0, targets: Some(Vec::new()), ..Options::new(name, computer, library) }
}

/// A text on the page: what it says, where, and the part of it that shows.
struct Seen {
    text: String,
    at: Rect,
    shown: Rect,
}

fn draw(ctx: &egui::Context, size: egui::Vec2, events: Vec<Event>, add: impl FnMut(&mut Ui)) -> Vec<egui::epaint::ClippedShape> {
    let mut add = add;
    let input = RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)), ..Default::default() };
    ctx.run(input, |ctx| {
        egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| add(ui));
    }).shapes
}

fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<Seen> {
    shapes.iter().filter_map(|s| match &s.shape {
        Shape::Text(t) => {
            let at = t.visual_bounding_rect();
            Some(Seen { text: t.galley.text().to_string(), at, shown: at.intersect(s.clip_rect) })
        }
        _ => None,
    }).filter(|t| t.shown.is_positive()).collect()
}

/// One device with its page, used as a person would: by what it shows.
struct Device {
    page: Sharing,
    ctx: egui::Context,
    library: PathBuf,
    items: Vec<LibraryItem>,
    news: Vec<News>,
    asked: Option<Do>,
}

impl Device {
    fn new(options: Options, first: &[&Path]) -> Self {
        let ctx = egui::Context::default();
        theme::setup(&ctx, Lang::ZhHans);
        let library = options.library.clone();
        let page = Sharing::open(options, &ctx, first.iter().map(|p| p.to_path_buf()).collect()).unwrap();
        Device { page, ctx, items: scan_library(&library), library, news: Vec::new(), asked: None }
    }

    fn frame(&mut self, events: Vec<Event>) -> Vec<Seen> {
        for news in self.page.look() {
            if matches!(news, News::Arrived { .. }) {
                self.items = scan_library(&self.library);
            }
            self.news.push(news);
        }
        let mut todo = None;
        let (page, items) = (&mut self.page, &self.items);
        let shapes = draw(&self.ctx, FULL, events, |ui| todo = page.page(ui, ui.max_rect(), items, true).or(todo.take()));
        if let Some(what) = todo {
            self.page.act(what.clone(), &self.items, &self.ctx);
            self.asked = Some(what);
        }
        texts(&shapes)
    }

    fn shows(&mut self, text: &str) -> bool {
        self.frame(vec![]).iter().any(|t| t.text == text)
    }

    fn until(&mut self, text: &str) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.shows(text) {
            assert!(Instant::now() < end, "waited in vain for {text}; there is {:?}", self.frame(vec![]).iter().map(|t| t.text.clone()).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn told(&mut self, wanted: impl Fn(&News) -> bool) -> News {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            self.frame(vec![]);
            if let Some(i) = self.news.iter().position(&wanted) {
                return self.news.remove(i);
            }
            assert!(Instant::now() < end, "waited in vain for news; there is {:?}", self.news);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn click(&mut self, text: &str) {
        self.until(text);
        let pos = self.frame(vec![]).iter().find(|t| t.text == text).unwrap().shown.center();
        self.click_at(pos);
    }

    fn click_at(&mut self, pos: Pos2) {
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for event in [Event::PointerMoved(pos), button(true), button(false), Event::PointerGone] {
            self.frame(vec![event]);
        }
    }

    fn key(&mut self, key: Key) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }]);
        }
    }

    fn figures(&mut self) -> String {
        self.until("核对数字");
        let groups: Vec<String> = self.frame(vec![]).into_iter().filter(|t| t.text.len() == 3 && t.text.bytes().all(|b| b.is_ascii_digit())).map(|t| t.text).collect();
        assert_eq!(groups.len(), 2, "two groups of three");
        groups.concat()
    }

    fn agree(&mut self) {
        self.figures();
        std::thread::sleep(READ_FIRST + Duration::from_millis(30));
        self.click("一致");
        assert_eq!(self.asked.take(), Some(Do::Confirm));
    }
}

/// Two devices that have compared their figures.
fn joined(a: Options, first: &[&Path], b: Options) -> (Device, Device) {
    let (mut a, mut b) = (Device::new(a, first), Device::new(b, &[]));
    a.page.address = b.page.link.as_ref().unwrap().view().address.unwrap();
    a.frame(vec![]);
    let shown = a.frame(vec![]);
    let dial = shown.iter().filter(|t| t.text == "连接").last().unwrap().shown.center();
    a.click_at(dial);
    a.agree();
    a.until("正在等待对方确认");
    b.agree();
    let (at_a, at_b) = (format!("已连接 {}", b.page.view.name), format!("已连接 {}", a.page.view.name));
    a.until(&at_a);
    b.until(&at_b);
    (a, b)
}

#[test]
fn two_devices_find_each_other_compare_and_exchange_songs() {
    let _language = lang::IN_USE.read().unwrap_or_else(|e| e.into_inner());
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let one = song(here.path(), "一");
    song(here.path(), "二");
    song(here.path(), "三");
    // Another run of these tests may go on beside this one.
    let port = |n: u16| 30_000 + (std::process::id() % 4000) as u16 * 2 + n;
    let to = |n: u16| Some(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port(n)))]);
    let mut a = Device::new(Options { find_port: port(0), targets: to(1), ..local("书房", true, here.path()) }, &[&one]);
    assert!(a.shows("正在查找附近的设备") && a.shows("本机地址") && !a.shows("附近的设备"));
    let mut b = Device::new(Options { find_port: port(1), targets: to(0), ..local("阿蓝的手机", false, there.path()) }, &[]);

    a.until("阿蓝的手机");
    assert!(a.shows("附近的设备") && a.shows("手机"));
    a.click("连接");
    assert_eq!(a.figures(), b.figures());
    // A click meant for something that was there before does not agree.
    b.click("一致");
    assert_eq!(b.asked, None);
    a.agree();
    a.until("正在等待对方确认");
    assert!(!a.shows("一致"));
    b.agree();
    a.until("已连接 阿蓝的手机");
    b.until("已连接 书房");

    // The song the page was opened with is ticked and stands first.
    let first = a.frame(vec![]).into_iter().filter(|t| ["一", "二", "三"].contains(&t.text.as_str())).min_by(|x, y| x.at.top().total_cmp(&y.at.top())).unwrap();
    assert_eq!(first.text, "一");
    assert!(a.shows("发送 1 首歌曲") && !a.page.takes);
    a.click("二");
    a.click("三");
    a.click("三");
    a.click("发送 2 首歌曲");
    a.until("正在等待对方接收");
    b.until("书房 想要发送 2 首歌曲");
    assert!(!b.shows("曲库中已有") && !b.page.view.offer.as_ref().unwrap().songs[0].sung);
    b.click("接收");
    assert_eq!(a.told(|n| matches!(n, News::Sent { .. })), News::Sent { songs: 2, name: "阿蓝的手机".into() });
    for _ in 0..2 {
        let News::Arrived { folder, .. } = b.told(|n| matches!(n, News::Arrived { .. })) else { panic!() };
        assert!(ProjectDir::open(&folder).unwrap().0.project.assets.iter().all(|a| a.kind != AssetKind::Recording));
    }
    assert!(a.page.chosen.is_empty(), "what was sent is no longer ticked");
    assert!(b.shows("一") && b.shows("二"), "there at once");

    // With the recording, and marked as there already; not taken this time.
    a.click("包含录音");
    a.click("一");
    a.click("发送 1 首歌曲");
    b.until("曲库中已有");
    assert!(b.page.view.offer.as_ref().unwrap().songs[0].sung);
    b.click("拒绝");
    a.told(|n| matches!(n, News::Declined { .. }));
    assert_eq!(a.page.chosen.len(), 1, "still ticked");

    // And the other way round, over the same connection.
    b.click("二");
    b.click("发送 1 首歌曲");
    a.click("接收");
    a.told(|n| matches!(n, News::Arrived { .. }));

    // Escape in the search field leaves the field, then the page.
    let field = a.frame(vec![]).into_iter().find(|t| t.text == "搜索曲库").unwrap().at.center();
    a.click_at(field);
    a.frame(vec![Event::Text("三".into())]);
    assert!(a.shows("三") && !a.shows("二"));
    a.asked = None;
    a.key(Key::Escape);
    assert_eq!(a.asked, None);
    a.key(Key::Escape);
    assert_eq!(a.asked, Some(Do::Close));
    let threads = a.page.threads.clone();
    drop(a);
    b.told(|n| matches!(n, News::Failed { trouble: Trouble::Ended, .. }));
    b.until("本机地址");
    let end = Instant::now() + Duration::from_secs(10);
    while threads.strong_count() > 0 {
        assert!(Instant::now() < end, "the closed page still has threads");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_wrong_address_is_said_until_it_is_changed() {
    let _language = lang::IN_USE.read().unwrap_or_else(|e| e.into_inner());
    let library = tempfile::tempdir().unwrap();
    let mut a = Device::new(local("a", true, library.path()), &[]);
    const WRONG: &str = "地址无效，请输入对方设备上显示的地址。";
    let field = a.frame(vec![]).into_iter().find(|t| t.text.starts_with("192.0.2.20")).unwrap().at.center();
    a.click_at(field);
    a.frame(vec![Event::Text("192.0.2".into())]);
    assert!(!a.shows(WRONG));
    a.key(Key::Enter);
    assert!(a.shows(WRONG));
    a.click_at(field);
    a.frame(vec![Event::Text("5".into())]);
    assert!(!a.shows(WRONG));
    // After a while without anybody it says what may be in the way.
    assert!(!a.shows("没有找到设备"));
    a.page.alone = Instant::now().checked_sub(PATIENCE).unwrap();
    assert!(a.shows("没有找到设备") && a.shows("请在另一台设备上打开 Sonatina 的“附近分享”。"));
}

#[test]
fn different_figures_end_it_on_both_sides() {
    let _language = lang::IN_USE.read().unwrap_or_else(|e| e.into_inner());
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut a, mut b) = (Device::new(local("a", true, here.path()), &[]), Device::new(local("b", true, there.path()), &[]));
    let address = b.page.link.as_ref().unwrap().view().address.unwrap();
    assert!(a.page.link.as_ref().unwrap().connect_to(&address));
    a.figures();
    b.figures();
    b.click("不一致");
    b.until("本机地址");
    a.told(|n| matches!(n, News::Failed { trouble: Trouble::Ended, .. }));
    a.until("本机地址");
}

#[test]
fn a_transfer_stops_by_its_key_and_the_program_can_close_during_one() {
    let _language = lang::IN_USE.read().unwrap_or_else(|e| e.into_inner());
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let songs: Vec<PathBuf> = (0..40).map(|i| song(here.path(), &format!("s{i:02}"))).collect();
    let first: Vec<&Path> = songs.iter().map(PathBuf::as_path).collect();
    let (mut a, mut b) = joined(local("a", true, here.path()), &first, local("b", true, there.path()));
    let whole = |library: &Path| {
        for entry in std::fs::read_dir(library).unwrap() {
            let path = entry.unwrap().path();
            assert!(ProjectDir::open(&path).is_ok(), "{}", path.display());
        }
    };
    a.click("发送 40 首歌曲");
    b.click("接收");
    b.told(|n| matches!(n, News::Arrived { .. }));
    b.until("正在接收");
    assert!(b.page.moving());
    // A stray key does not break it off, its own key does.
    b.asked = None;
    b.key(Key::Escape);
    if b.page.moving() {
        assert_eq!(b.asked, None);
    }
    b.click("停止");
    a.told(|n| matches!(n, News::Stopped { .. }));
    assert!(b.page.view.receiving.is_none() && a.page.chosen.len() == 40);
    // Again, and this time the program is closed over it.
    a.until("发送 40 首歌曲");
    a.click("发送 40 首歌曲");
    b.click("接收");
    let end = Instant::now() + Duration::from_secs(20);
    while !b.page.moving() {
        assert!(Instant::now() < end);
        b.frame(vec![]);
    }
    let start = Instant::now();
    let threads = b.page.threads.clone();
    b.page.finish();
    assert!(start.elapsed() < LAST_WORDS + Duration::from_millis(500), "{:?}", start.elapsed());
    assert_eq!(threads.strong_count(), 0, "tidied up after {:?}", start.elapsed());
    whole(there.path());
    a.told(|n| matches!(n, News::Failed { trouble: Trouble::Ended | Trouble::Lost, .. }));
}

#[test]
fn no_more_than_one_offer_holds_can_be_ticked() {
    let _language = lang::IN_USE.read().unwrap_or_else(|e| e.into_inner());
    let item = |i: usize| LibraryItem { root: format!("{i:03}").into(), key: format!("{i:03}"), name: format!("song {i:03}"), ready: true, has_take: false, modified_ms: 0 };
    let items: Vec<LibraryItem> = (0..MOST_SONGS + 5).map(item).collect();
    let ctx = egui::Context::default();
    theme::setup(&ctx, Lang::ZhHans);
    let mut page = Sharing::for_screen("share-songs", &items).unwrap();
    page.chosen = items[5..].iter().map(|i| i.root.clone()).collect();
    let mut frame = |events| texts(&draw(&ctx, FULL, events, |ui| { page.page(ui, ui.max_rect(), &items, true); }));
    let mut click = |text: &str| {
        for _ in 0..3 { frame(vec![]); }
        let pos = frame(vec![]).iter().find(|t| t.text == text).unwrap().shown.center();
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for event in [Event::PointerMoved(pos), button(true), button(false)] { frame(vec![event]); }
        frame(vec![]).iter().any(|t| t.text == format!("发送 {MOST_SONGS} 首歌曲"))
    };
    assert!(click("song 000"), "a hundred and first is not ticked");
    assert!(!click("song 005"), "one of the hundred can be taken out");
    assert!(click("song 000"), "and another put in its place");
}

/// Every state in every language at the smallest size of the window: all
/// texts whole, in their card, and none over another.
#[test]
fn the_page_fits_in_every_language() {
    let _alone = lang::alone();
    let before = lang::current();
    let item = |i: usize| LibraryItem { root: format!("{i}").into(), key: i.to_string(), name: format!("歌 {i}"), ready: i % 3 > 0, has_take: i % 3 == 1, modified_ms: 0 };
    let items: Vec<LibraryItem> = (0..12).map(item).collect();
    let full = Rect::from_min_size(Pos2::ZERO, FULL);
    let long = "Annemarie Sommerfeld’s Smartphone Edition";
    for lang in Lang::ALL {
        lang::set(lang);
        let ctx = egui::Context::default();
        theme::setup(&ctx, lang);
        for screen in ["share", "share-none", "share-wrong", "share-calling", "share-compare", "share-waiting", "share-songs", "share-offer", "share-moving"] {
            for long_names in [false, true] {
                let mut page = Sharing::for_screen(screen, &items).unwrap();
                if long_names {
                    page.view.name = long.into();
                    for peer in &mut page.view.peers { peer.name = long.into(); }
                    match &mut page.view.phase {
                        Phase::Free => {}
                        Phase::Calling { name } | Phase::Compare { name, .. } | Phase::Together { name } => *name = long.into(),
                    }
                }
                let what = format!("{lang:?} {screen}{}", if long_names { " (long names)" } else { "" });
                let mut shapes = Vec::new();
                for _ in 0..2 {
                    shapes = draw(&ctx, FULL, vec![], |ui| { page.page(ui, full, &items, true); });
                }
                let body = body(full);
                let mut cards = vec![Rect::from_min_max(full.min, pos2(full.right() - 32.0, body.top()))];
                match page.view.phase {
                    Phase::Free => { let (a, b) = split(body, 340.0); cards.extend([a.shrink(20.0), b.shrink(20.0)]); }
                    Phase::Together { .. } => { let (a, b) = split(body, 380.0); cards.extend([a.shrink(20.0), b.shrink(20.0)]); }
                    Phase::Calling { .. } => cards.push(Rect::from_center_size(body.center(), vec2(520.0, body.height()))),
                    Phase::Compare { .. } => cards.push(Rect::from_center_size(body.center(), vec2(560.0, body.height()))),
                }
                let seen = texts(&shapes);
                assert!(seen.len() > 4, "{what}");
                for t in &seen {
                    let outside = t.text.contains(&long[..8]) || t.text.contains("歌");
                    assert!(!t.text.contains('…') || outside, "{what}: cut short: {}", t.text);
                    assert!(cards.iter().any(|c| c.contains_rect(t.shown.shrink(0.5))), "{what}: {:?} leaves its card: {:?}", t.text, t.shown);
                }
                for (i, a) in seen.iter().enumerate() {
                    for b in &seen[i + 1..] {
                        let over = a.shown.shrink(1.0).intersect(b.shown.shrink(1.0));
                        assert!(!over.is_positive(), "{what}: {:?} over {:?}: {over:?}", a.text, b.text);
                    }
                }
                // Keys: whole in their card, with only their own words on them.
                for shape in &shapes {
                    let Shape::Rect(r) = &shape.shape else { continue };
                    let key = r.rect;
                    let round = (r.corner_radius.nw as f32 - key.height() / 2.0).abs() < 1.0;
                    if !round || !(28.0..=46.0).contains(&key.height()) || key.width() < 50.0 {
                        continue;
                    }
                    assert!(cards.iter().any(|c| c.contains_rect(key)), "{what}: a key leaves its card: {key:?}");
                    for t in seen.iter().filter(|t| !key.contains_rect(t.shown)) {
                        assert!(!key.intersect(t.shown.shrink(1.0)).is_positive(), "{what}: {:?} under a key", t.text);
                    }
                }
            }
        }
    }
    lang::set(before);
}

#[test]
fn all_news_is_said_and_only_trouble_as_an_error() {
    let _language = lang::IN_USE.read().unwrap_or_else(|e| e.into_inner());
    let name = String::from("b");
    let say = |news| said(&news);
    assert_eq!(say(News::Arrived { folder: "x".into(), name: "夜航".into() }), (false, "已收到《夜航》".into()));
    assert_eq!(say(News::Sent { songs: 3, name: name.clone() }), (false, "已发送 3 首歌曲".into()));
    assert_eq!(say(News::Declined { name: name.clone() }), (false, "对方没有接收。".into()));
    assert_eq!(say(News::Stopped { name: name.clone() }), (false, "传输已停止。".into()));
    for (trouble, error, text) in [
        (Trouble::Unreachable, true, "无法连接到对方设备。"),
        (Trouble::Lost, true, "连接已中断。"),
        (Trouble::Ended, false, "对方已结束连接。"),
        (Trouble::Busy, true, "对方正在与其他设备连接。"),
        (Trouble::Version, true, "两台设备上的 Sonatina 版本不兼容，请更新后再试。"),
        (Trouble::NoSpace, true, "存储空间不足。"),
        (Trouble::Damaged, true, "歌曲没有完整传输，请重新发送。"),
    ] {
        assert_eq!(say(News::Failed { trouble, name: name.clone() }), (error, text.into()));
    }
}

/// The program around the page: opened from the library with a song, what
/// arrives is in the library and out of the singer's range, and recording
/// and receiving never go on together.
#[test]
#[ignore = "requires an isolated AMS_LIBRARY (an empty folder)"]
fn a_walk_from_the_library_through_the_page() {
    use crate::app::Launch;
    use eframe::App as _;
    let library = PathBuf::from(std::env::var_os("AMS_LIBRARY").expect("AMS_LIBRARY"));
    assert!(std::fs::read_dir(&library).unwrap().next().is_none(), "an empty folder, not a library in use");
    ams_engine::silent_output_only();
    let own = song(&library, "自己的歌");
    let ctx = egui::Context::default();
    let mut app = App::new(Launch { lang: Some("zh-Hans".into()), screen: Some("library".into()), ..Default::default() });
    theme::setup(&ctx, lang::current());
    let mut native = eframe::Frame::_new_kittest();
    let mut frame = |app: &mut App, events: Vec<Event>| -> Vec<Seen> {
        let input = RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, FULL)), ..Default::default() };
        texts(&ctx.run(input, |ctx| app.update(ctx, &mut native)).shapes)
    };
    let mut press = |app: &mut App, pos: Pos2| {
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for event in [Event::PointerMoved(pos), button(true), button(false), Event::PointerGone] { frame(app, vec![event]); }
        for _ in 0..3 { frame(app, vec![]); }
        frame(app, vec![])
    };
    let place = |seen: &[Seen], text: &str| seen.iter().find(|t| t.text == text).unwrap_or_else(|| panic!("no {text}")).shown.center();

    // The key at the end of the song's row opens the page with that song.
    let seen = press(&mut app, pos2(2.0, 700.0));
    let open = place(&seen, "打开");
    let row_end = FULL.x - 24.0 - 26.0 - 10.0;
    press(&mut app, pos2(row_end - 14.0 - 17.0 - 72.0, open.y));
    assert_eq!(app.sharing.as_ref().map(|s| s.chosen.iter().cloned().collect::<Vec<_>>()), Some(vec![own.clone()]));
    let seen = press(&mut app, pos2(2.0, 700.0));
    let close = place(&seen, "关闭");
    let seen = press(&mut app, close);
    assert!(app.sharing.is_none());
    // The key above the list: nothing is chosen, for no song is open.
    let seen = press(&mut app, place(&seen, "附近分享"));
    assert!(app.sharing.as_ref().is_some_and(|s| s.chosen.is_empty()));
    place(&seen, "本机地址");

    // A song from elsewhere, with somebody's recording.
    let elsewhere = tempfile::tempdir().unwrap();
    let sent = song(elsewhere.path(), "别处的歌");
    let mut other = Device::new(local("别处", true, elsewhere.path()), &[&sent]);
    let address = app.sharing.as_ref().unwrap().link.as_ref().unwrap().view().address.unwrap();
    assert!(address.starts_with("127.0.0.1:"));
    assert!(other.page.link.as_ref().unwrap().connect_to(&address));
    other.agree();
    press(&mut app, pos2(2.0, 700.0));
    std::thread::sleep(READ_FIRST + Duration::from_millis(50));
    let seen = press(&mut app, pos2(2.0, 700.0));
    press(&mut app, place(&seen, "一致"));
    other.page.takes = true;
    other.click("发送 1 首歌曲");
    std::thread::sleep(Duration::from_millis(300));
    let seen = press(&mut app, pos2(2.0, 700.0));
    press(&mut app, place(&seen, "接收"));
    other.told(|n| matches!(n, News::Sent { .. }));
    std::thread::sleep(Duration::from_millis(300));
    press(&mut app, pos2(2.0, 700.0));
    assert_eq!(app.message, Some((false, "已收到《别处的歌》".into())));
    let item = app.library.iter().find(|i| i.name == "别处的歌").expect("in the library at once");
    assert!(item.ready && item.has_take);
    let dir = ProjectDir::peek(&item.root).unwrap();
    let takes: Vec<_> = dir.project.assets.iter().filter(|a| a.kind == AssetKind::Recording).collect();
    assert!(!takes.is_empty() && takes.iter().all(|a| app.sung.imported.contains(&a.id)));

    // Files are not imported under the page.
    app.message = None;
    let dropped = RawInput { dropped_files: vec![egui::DroppedFile { path: Some("x.mp3".into()), ..Default::default() }], ..Default::default() };
    let _ = ctx.run(dropped, |ctx| app.dropped_files(ctx));
    assert_eq!(app.message.take(), Some((true, "请先关闭“附近分享”，再导入文件。".into())));
    assert!(app.job.is_none());

    // A recording ends sharing, and it cannot be opened during one.
    let root = tempfile::tempdir().unwrap();
    let (own, _) = crate::song::sung_song(root.path());
    app.song = Some(own);
    app.sharing_tick();
    assert!(app.sharing.is_some());
    app.song.as_ref().unwrap().deck.pretend_take(0.0);
    assert!(app.song.as_ref().unwrap().is_recording());
    app.sharing_tick();
    assert!(app.sharing.is_none());
    other.told(|n| matches!(n, News::Failed { trouble: Trouble::Ended, .. }));
    app.open_sharing(None, &ctx);
    assert!(app.sharing.is_none());
    assert_eq!(app.message.take(), Some((true, "请先停止录音。".into())));
    app.song = None;
}
