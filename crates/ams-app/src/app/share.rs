//! Nearby sharing (附近分享): songs to and from another Sonatina in the same
//! network, a computer or a phone. The transfer itself is in `ams-share`.
//!
//! A page over the window, opened from the library. Only while it is open
//! can this computer be found and spoken to; closing it ends everything. It
//! looks for devices, shows the six figures both people compare, and then
//! lets songs go both ways. Songs that arrive are in the library at once.
//! While a song is being recorded nothing is received: the page does not
//! open then, and closes.

use super::{child, App};
use crate::env::{scan_library, LibraryItem};
use crate::icons::{self, Icon};
use crate::lang::tr;
use crate::theme::{self, alpha, white, DIM, FAINT, ICE, PEACH, TEXT, WARN};
use crate::widgets::{self, Pill};
use ams_project::{AssetKind, ProjectDir};
use ams_share::{Label, Moving, News, Offer, Options, Peer, Phase, Share, Trouble, View, MOST_SONGS};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Key, Modifiers, Painter, Pos2, Rect, Response, RichText, Stroke, StrokeKind, Ui};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Two arrows, there and back: sharing with a device nearby.
pub(crate) static NEARBY: Icon = Icon::new("M4 8h15M15.5 4.5 19 8l-3.5 3.5M20 16H5M8.5 12.5 5 16l3.5 3.5");
static COMPUTER: Icon = Icon::new("M4 5h16v11H4zM12 16v4M8.5 20h7");
static PHONE: Icon = Icon::new("M8.5 3h7a1.5 1.5 0 0 1 1.5 1.5v15a1.5 1.5 0 0 1-1.5 1.5h-7A1.5 1.5 0 0 1 7 19.5v-15A1.5 1.5 0 0 1 8.5 3zM11 18.2h2");

/// Without a device for this long, the page says what may be in the way.
const PATIENCE: Duration = Duration::from_secs(8);
/// New figures stand this long before they can be confirmed: a click meant
/// for others must not count for them.
const READ_FIRST: Duration = Duration::from_millis(700);
/// A transfer tells of every piece; drawing it 30 times a second is enough.
const REDRAW: Duration = Duration::from_millis(33);
/// How long the program waits on its way out for a transfer to tidy up.
const LAST_WORDS: Duration = Duration::from_millis(1500);

const INK: Color32 = Color32::from_rgb(10, 24, 48);

/// What the page asks for.
#[derive(Clone, Debug, PartialEq)]
enum Do {
    Close,
    Connect(String),
    /// Reach the address that was typed in.
    Dial,
    Confirm,
    /// End the connection, or the attempt to make one.
    Part,
    Offer,
    Answer(bool),
    /// Stop what is being sent (true) or received.
    Stop(bool),
}

/// The page while it is open.
pub(crate) struct Sharing {
    /// `None`: a picture of the page for the self-checks, without a network.
    link: Option<Arc<Share>>,
    /// Gone once the last thread of the connection has tidied up.
    threads: Weak<()>,
    /// A frame was asked for and has not come yet.
    asked: Arc<AtomicBool>,
    view: View,
    /// Since when there has been no device to choose.
    alone: Instant,
    /// The figures on screen, and since when.
    figures: Option<(u32, Instant)>,
    /// The other device's address as typed in; `wrong`: it is none.
    address: String,
    wrong: bool,
    /// Songs that are ticked, by their folders.
    chosen: BTreeSet<PathBuf>,
    /// Those the page was opened with: at the top of the list.
    first: BTreeSet<PathBuf>,
    needle: String,
    /// Send the recordings too.
    takes: bool,
    /// Songs being read before they are offered: which, and how many could be.
    reading: Option<Receiver<(Vec<PathBuf>, usize)>>,
    offered: Vec<PathBuf>,
    /// Songs of the last offer that could not be read.
    unread: usize,
    /// A text field had the keyboard: its Escape is not the page's.
    typing: bool,
}

impl Sharing {
    fn empty(link: Option<Arc<Share>>, first: BTreeSet<PathBuf>) -> Self {
        Sharing {
            link, threads: Weak::new(), asked: Arc::default(), view: View::default(), alone: Instant::now(), figures: None,
            address: String::new(), wrong: false, chosen: first.clone(), first, needle: String::new(), takes: false,
            reading: None, offered: Vec::new(), unread: 0, typing: false,
        }
    }

    /// Be found from now on. `first`: songs ticked already.
    fn open(mut options: Options, ctx: &egui::Context, first: BTreeSet<PathBuf>) -> io::Result<Self> {
        let (asked, threads) = (Arc::new(AtomicBool::new(false)), Arc::new(()));
        let (again, watched, ctx) = (asked.clone(), Arc::downgrade(&threads), ctx.clone());
        options.changed = Some(Box::new(move || {
            let _held = &threads;
            if !again.swap(true, Relaxed) {
                ctx.request_repaint_after(REDRAW);
            }
        }));
        let share = Share::open(options)?;
        Ok(Sharing { asked, threads: watched, ..Self::empty(Some(Arc::new(share)), first) })
    }

    /// Take in what has happened since the last frame.
    fn look(&mut self) -> Vec<News> {
        // First, so that what happens after this asks for another frame.
        self.asked.store(false, Relaxed);
        if let Some(link) = &self.link {
            self.view = link.view();
        }
        let news = std::mem::take(&mut self.view.news);
        if !self.view.peers.is_empty() || self.view.phase != Phase::Free {
            self.alone = Instant::now();
        }
        match self.view.phase {
            Phase::Compare { figures, .. } if self.figures.is_none_or(|(shown, _)| shown != figures) => self.figures = Some((figures, Instant::now())),
            Phase::Compare { .. } => {}
            _ => self.figures = None,
        }
        match self.reading.as_ref().map(Receiver::try_recv) {
            Some(Ok((songs, count))) => {
                // None at all: the connection may have ended meanwhile.
                self.unread = if matches!(self.view.phase, Phase::Together { .. }) { songs.len() - count } else { 0 };
                (self.offered, self.reading) = (songs, None);
            }
            Some(Err(TryRecvError::Disconnected)) => self.reading = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        if news.iter().any(|n| matches!(n, News::Sent { .. })) {
            for song in std::mem::take(&mut self.offered) {
                self.chosen.remove(&song);
            }
        }
        news
    }

    /// Songs are on their way, here or there.
    pub(super) fn moving(&self) -> bool {
        [&self.view.sending, &self.view.receiving].into_iter().flatten().any(|m| !m.waiting)
    }

    fn act(&mut self, what: Do, library: &[LibraryItem], ctx: &egui::Context) {
        let Some(link) = &self.link else { return };
        match what {
            Do::Close => {}
            Do::Connect(device) => link.connect(&device),
            Do::Dial => self.wrong = !link.connect_to(&self.address),
            Do::Confirm => link.confirm(),
            Do::Part => link.part(),
            Do::Answer(yes) => link.answer(yes),
            Do::Stop(sending) => link.stop(sending),
            Do::Offer => {
                // Many songs take a moment to read: not on the page's time.
                let songs: Vec<PathBuf> = library.iter().filter(|i| self.chosen.contains(&i.root)).map(|i| i.root.clone()).collect();
                let (tx, rx) = channel();
                let (link, takes, ctx) = (link.clone(), self.takes, ctx.clone());
                let started = std::thread::Builder::new().name("share-read".into()).spawn(move || {
                    let count = link.offer(&songs, takes);
                    let _ = tx.send((songs, count));
                    ctx.request_repaint();
                });
                self.reading = started.is_ok().then_some(rx);
            }
        }
    }

    /// The program is closing: say goodbye, and give a song that is half
    /// here a moment to be cleared away.
    fn finish(self) {
        let threads = self.threads.clone();
        let connected = self.view.phase != Phase::Free;
        drop(self);
        let until = Instant::now() + LAST_WORDS;
        while connected && threads.strong_count() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The page. `quiet`: no question or menu is over it, so Escape is its.
    fn page(&mut self, ui: &mut Ui, full: Rect, library: &[LibraryItem], quiet: bool) -> Option<Do> {
        let typing = std::mem::take(&mut self.typing);
        let mut todo = header(ui, full).then_some(Do::Close);
        let body = body(full);
        let phase = self.view.phase.clone();
        let pressed = match &phase {
            Phase::Free => self.free_page(ui, body),
            Phase::Calling { name } => self.calling_page(ui, body, name),
            Phase::Compare { name, figures, confirmed, .. } => self.compare_page(ui, body, name, *figures, *confirmed),
            Phase::Together { name } => self.together_page(ui, body, name, library),
        };
        todo = todo.or(pressed);
        // Songs on their way are not stopped by a stray key.
        if quiet && !typing && !self.moving() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            let back = matches!(phase, Phase::Calling { .. } | Phase::Compare { .. });
            todo = todo.or(Some(if back { Do::Part } else { Do::Close }));
        }
        todo
    }

    /// Nobody chosen yet: the devices there are, and the way by address.
    fn free_page(&mut self, ui: &mut Ui, body: Rect) -> Option<Do> {
        let (main, side) = split(body, 340.0);
        let painter = ui.painter().clone();
        theme::glass(&painter, main, 26.0);
        theme::glass(&painter, side, 26.0);
        // The mark of looking moves, and the hint comes up by itself.
        crate::frame::after(ui.ctx(), REDRAW);
        let mut todo = None;
        let inner = main.shrink(28.0);
        let how = tr("请在另一台设备上打开 Sonatina 的“附近分享”。");
        if self.view.peers.is_empty() {
            const RADAR: f32 = 92.0;
            let nobody = self.alone.elapsed() >= PATIENCE;
            let width = inner.width().min(500.0);
            let mut texts = vec![
                centred(&painter, if nobody { tr("没有找到设备") } else { tr("正在查找附近的设备") }, theme::bold(20.0), TEXT, width),
                centred(&painter, how, theme::sans(14.5), DIM, width),
            ];
            if nobody {
                texts.push(centred(&painter, tr("请确认两台设备连接到同一个网络。访客网络通常不允许设备互相访问，可以改用手机热点。"), theme::sans(14.5), DIM, width));
            }
            let height = RADAR * 2.0 + 24.0 + texts.iter().map(|t| t.size().y + 12.0).sum::<f32>();
            let mut y = inner.center().y - height / 2.0;
            radar(ui, pos2(inner.center().x, y + RADAR), RADAR);
            y += RADAR * 2.0 + 24.0;
            for text in texts {
                let height = text.size().y;
                painter.galley(pos2(inner.center().x, y), text, TEXT);
                y += height + 12.0;
            }
        } else {
            let title = painter.text(inner.left_top(), Align2::LEFT_TOP, tr("附近的设备"), theme::bold(20.0), TEXT);
            let looking = painter.text(pos2(inner.right(), title.center().y), Align2::RIGHT_CENTER, tr("正在查找附近的设备"), theme::sans(12.5), DIM);
            let beat = (ui.input(|i| i.time) * 2.4).sin() as f32 * 0.3 + 0.7;
            painter.circle_filled(pos2(looking.left() - 13.0, looking.center().y), 3.5, alpha(ICE, beat));
            let foot = widgets::wrap(&painter, how, theme::sans(12.5), FAINT, inner.width());
            let foot_top = inner.bottom() - foot.size().y;
            painter.galley(pos2(inner.left(), foot_top), foot, FAINT);
            let mut list = child(ui, Rect::from_min_max(pos2(inner.left(), title.bottom() + 16.0), pos2(inner.right(), foot_top - 14.0)), "share-devices");
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut list, |ui| {
                for peer in &self.view.peers {
                    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width() - 10.0, 72.0), egui::Sense::hover());
                    let painter = ui.painter().clone();
                    painter.rect_filled(row.shrink2(vec2(0.0, 4.0)), 18.0, white(if ui.rect_contains_pointer(row) { 22 } else { 11 }));
                    let y = row.center().y;
                    disc(&painter, pos2(row.left() + 38.0, y), 21.0, device(peer.computer));
                    let label = tr("连接");
                    let width = widgets::pill_width(&painter, label, false, 36.0);
                    if widgets::pill(ui, ("share-connect", &peer.id), pos2(row.right() - 16.0 - width, y), 36.0, None, label, Pill::Solid, true).0.clicked() {
                        todo = Some(Do::Connect(peer.id.clone()));
                    }
                    let left = row.left() + 74.0;
                    outside_name(ui, ("share-peer", &peer.id), pos2(left, y - 10.0), row.right() - 32.0 - width - left, &peer.name, 16.0);
                    painter.text(pos2(left, y + 13.0), Align2::LEFT_CENTER, kind(peer.computer), theme::sans(12.5), DIM);
                }
            });
        }

        // This computer, and the other one by its address.
        let inner = side.shrink(28.0);
        let (left, width) = (inner.left(), inner.width());
        disc(&painter, pos2(left + 22.0, inner.top() + 22.0), 22.0, &COMPUTER);
        outside_name(ui, "share-own", pos2(left + 58.0, inner.top() + 12.0), width - 58.0, &self.view.name, 16.0);
        painter.text(pos2(left + 58.0, inner.top() + 35.0), Align2::LEFT_CENTER, kind(true), theme::sans(12.5), DIM);
        let mut y = inner.top() + 70.0;
        y += widgets::paragraph(&painter, pos2(left, y), width, tr("本机地址"), theme::sans(13.0), DIM) + 6.0;
        let (own, colour) = self.view.address.as_deref().map_or(("—", FAINT), |a| (a, TEXT));
        y = painter.text(pos2(left, y), Align2::LEFT_TOP, own, theme::bold(21.0), colour).bottom() + 20.0;
        divider(&painter, left, inner.right(), y);
        y += 20.0;
        y += widgets::paragraph(&painter, pos2(left, y), width, tr("对方地址"), theme::sans(13.0), DIM) + 8.0;
        let field = entry(ui, Rect::from_min_size(pos2(left, y), vec2(width, 40.0)), None, &mut self.address, "192.0.2.20:50000");
        self.typing |= field.has_focus();
        if field.changed() {
            self.wrong = false;
        }
        y += 40.0 + 14.0 + 18.0;
        let filled = !self.address.trim().is_empty();
        let pressed = widgets::pill(ui, "share-dial", pos2(left, y), 36.0, None, tr("连接"), Pill::Frost, filled).0.clicked();
        if filled && (pressed || field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
            todo = Some(Do::Dial);
        }
        if self.wrong {
            widgets::paragraph(&painter, pos2(left, y + 18.0 + 14.0), width, tr("地址无效，请输入对方设备上显示的地址。"), theme::sans(13.0), WARN);
        }
        todo
    }

    fn calling_page(&self, ui: &Ui, body: Rect, name: &str) -> Option<Do> {
        let painter = ui.painter();
        let title = centred(painter, &tf!("正在连接 {name}", name = name), theme::bold(20.0), TEXT, 460.0);
        let card = Rect::from_center_size(body.center(), vec2(560.0, 206.0 + title.size().y));
        theme::glass(painter, card, 28.0);
        let x = card.center().x;
        disc(painter, pos2(x, card.top() + 54.0), 26.0, self.icon_of(name));
        let mut y = card.top() + 98.0;
        let height = title.size().y;
        painter.galley(pos2(x, y), title, TEXT);
        y += height + 22.0;
        progress(ui, Rect::from_center_size(pos2(x, y), vec2(card.width() - 160.0, 6.0)), None);
        let width = widgets::pill_width(painter, tr("取消"), false, 36.0);
        widgets::pill(ui, "share-cancel", pos2(x - width / 2.0, y + 44.0), 36.0, None, tr("取消"), Pill::Frost, true).0.clicked().then_some(Do::Part)
    }

    /// The same six figures on both screens, or somebody is in between.
    fn compare_page(&self, ui: &Ui, body: Rect, name: &str, figures: u32, confirmed: bool) -> Option<Do> {
        const WIDTH: f32 = 600.0;
        let painter = ui.painter();
        let room = WIDTH - 80.0;
        let who = centred(painter, name, theme::words_of(15.0, name), DIM, room);
        let how = centred(painter, tr("请确认两台设备上显示的数字相同。"), theme::sans(14.5), TEXT, room);
        let height = 40.0 + 30.0 + 6.0 + who.size().y + 26.0 + 108.0 + 24.0 + how.size().y + 30.0 + 44.0 + 36.0;
        let card = Rect::from_center_size(body.center(), vec2(WIDTH, height));
        theme::glass(painter, card, 28.0);
        let x = card.center().x;
        let mut y = card.top() + 40.0;
        painter.text(pos2(x, y), Align2::CENTER_TOP, tr("核对数字"), theme::bold(22.0), TEXT);
        y += 36.0;
        let (above, below) = (who.size().y, how.size().y);
        painter.galley(pos2(x, y), who, TEXT);
        y += above + 26.0;
        // Two groups of three are read and compared more easily than six.
        for (group, at) in [(figures / 1000, x - 106.0), (figures % 1000, x + 106.0)] {
            let well = Rect::from_center_size(pos2(at, y + 54.0), vec2(196.0, 108.0));
            theme::well(painter, well, 20.0);
            painter.text(well.center(), Align2::CENTER_CENTER, format!("{group:03}"), theme::bold(64.0), if confirmed { ICE } else { Color32::WHITE });
        }
        y += 108.0 + 24.0;
        painter.galley(pos2(x, y), how, TEXT);
        y += below + 30.0 + 22.0;
        let (no, yes) = (tr("不一致"), tr("一致"));
        let wide = |text| widgets::pill_width(painter, text, false, 44.0);
        if confirmed {
            let (text, cancel) = (tr("正在等待对方确认"), tr("取消"));
            let left = card.left() + 40.0;
            let end = card.right() - 40.0 - wide(cancel);
            let galley = widgets::wrap(painter, text, theme::sans(14.0), DIM, end - 20.0 - left);
            let size = galley.size();
            painter.galley(pos2(left, y - 7.0 - size.y / 2.0), galley, DIM);
            progress(ui, Rect::from_min_size(pos2(left, y + size.y / 2.0 + 1.0), vec2(end - 20.0 - left, 5.0)), None);
            return widgets::pill(ui, "share-back", pos2(end, y), 44.0, None, cancel, Pill::Frost, true).0.clicked().then_some(Do::Part);
        }
        let left = x - (wide(no) + 14.0 + wide(yes)) / 2.0;
        let (refused, width) = widgets::pill(ui, "share-differ", pos2(left, y), 44.0, None, no, Pill::Frost, true);
        let read = self.link.is_none() || self.figures.is_some_and(|(shown, since)| shown == figures && since.elapsed() >= READ_FIRST);
        let agreed = widgets::pill(ui, "share-same", pos2(left + width + 14.0, y), 44.0, None, yes, Pill::Solid, true).0;
        if refused.clicked() {
            Some(Do::Part)
        } else {
            (agreed.clicked() && read).then_some(Do::Confirm)
        }
    }

    /// Connected: the songs to choose from, and what goes on with the other
    /// side.
    fn together_page(&mut self, ui: &mut Ui, body: Rect, name: &str, library: &[LibraryItem]) -> Option<Do> {
        let (main, side) = split(body, 380.0);
        theme::glass(ui.painter(), main, 26.0);
        theme::glass(ui.painter(), side, 26.0);
        let send = self.songs(ui, main.shrink(26.0), library);
        let other = self.other_side(ui, side.shrink(26.0), name);
        other.or(send.then_some(Do::Offer))
    }

    /// True when the ticked songs are to be offered. The keys are at the
    /// top: the app's notes come up over the bottom of the window.
    fn songs(&mut self, ui: &mut Ui, inner: Rect, library: &[LibraryItem]) -> bool {
        self.chosen.retain(|root| library.iter().any(|i| i.root == *root));
        let painter = ui.painter().clone();
        let label = tf!("发送 {n} 首歌曲", n = self.chosen.len());
        let width = widgets::pill_width(&painter, &label, true, 38.0);
        let free = self.view.sending.is_none() && self.reading.is_none() && !self.chosen.is_empty();
        let y = inner.top() + 19.0;
        let send = widgets::pill(ui, "share-send", pos2(inner.right() - width, y), 38.0, Some(&NEARBY), &label, Pill::Solid, free).0.clicked();
        let title = widgets::wrap(&painter, tr("选择歌曲"), theme::bold(20.0), TEXT, inner.width() - width - 16.0);
        painter.galley(pos2(inner.left(), y - title.size().y / 2.0), title, TEXT);

        let y = inner.top() + 38.0 + 14.0 + 19.0;
        let takes = tr("包含录音");
        let takes_width = widgets::text_width(&painter, takes, theme::sans(13.5));
        let switch = pos2(inner.right() - 21.0, y);
        let words = Rect::from_min_max(pos2(switch.x - 21.0 - 12.0 - takes_width, y - 15.0), pos2(switch.x - 27.0, y + 15.0));
        let by_words = widgets::click(ui, words, "share-takes-words", true).clicked();
        painter.text(words.left_center(), Align2::LEFT_CENTER, takes, theme::sans(13.5), if self.takes { TEXT } else { DIM });
        if widgets::toggle(ui, "share-takes", switch, self.takes, true, "").clicked() || by_words {
            self.takes = !self.takes;
        }
        let search = Rect::from_min_max(pos2(inner.left(), y - 18.0), pos2((words.left() - 20.0).min(inner.left() + 280.0), y + 18.0));
        self.typing |= entry(ui, search, Some(&icons::SEARCH), &mut self.needle, tr("搜索曲库")).has_focus();

        let rights = widgets::wrap(&painter, tr("请只分享你有权分享的音乐。"), theme::sans(12.5), FAINT, inner.width());
        let foot = inner.bottom() - rights.size().y;
        painter.galley(pos2(inner.left(), foot), rights, FAINT);
        let list = Rect::from_min_max(pos2(inner.left(), y + 18.0 + 12.0), pos2(inner.right(), foot - 12.0));
        let needle = self.needle.trim().to_lowercase();
        let mut shown: Vec<&LibraryItem> = library.iter().filter(|i| needle.is_empty() || i.name.to_lowercase().contains(&needle)).collect();
        shown.sort_by_key(|i| !self.first.contains(&i.root));
        if shown.is_empty() {
            let text = if library.is_empty() { tr("这里还没有歌曲。").to_string() } else { tf!("没有名字里带「{trim}」的歌。", trim = self.needle.trim()) };
            let galley = widgets::wrap(&painter, &text, theme::sans(15.0), DIM, list.width() - 40.0);
            painter.galley(list.center() - galley.size() / 2.0, galley, DIM);
            return send;
        }
        let mut list = child(ui, list, "share-songs");
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut list, |ui| {
            for item in shown {
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width() - 10.0, 50.0), egui::Sense::hover());
                let on = self.chosen.contains(&item.root);
                let can = on || self.chosen.len() < MOST_SONGS;
                let response = widgets::click(ui, row.shrink2(vec2(0.0, 2.5)), ("share-song", &item.key), can);
                let painter = ui.painter();
                painter.rect_filled(row.shrink2(vec2(0.0, 2.5)), 14.0, white(if response.hovered() && can { 24 } else if on { 18 } else { 9 }));
                let y = row.center().y;
                tick(painter, pos2(row.left() + 26.0, y), on, can);
                let (state, colour) = match (item.ready, item.has_take) {
                    (true, true) => (tr("有演唱录音"), PEACH),
                    (true, false) => (tr("可以演唱"), DIM),
                    (false, _) => (tr("尚未准备完成"), WARN),
                };
                let state = painter.text(pos2(row.right() - 16.0, y), Align2::RIGHT_CENTER, state, theme::sans(12.5), colour);
                let left = row.left() + 48.0;
                let font = theme::words_of(15.0, &item.name);
                let name = widgets::elide(painter, &item.name, font.clone(), state.left() - 16.0 - left);
                painter.text(pos2(left, y), Align2::LEFT_CENTER, &name, font, alpha(TEXT, if can { 1.0 } else { 0.45 }));
                let response = if !can {
                    response.on_hover_text(tf!("一次最多发送 {n} 首歌曲。", n = MOST_SONGS))
                } else if name != item.name {
                    response.on_hover_text(&item.name)
                } else {
                    response
                };
                if can && response.clicked() {
                    if !self.chosen.remove(&item.root) {
                        self.chosen.insert(item.root.clone());
                    }
                }
            }
        });
        send
    }

    /// The other device: what is on its way there and from there, and what
    /// it offers.
    fn other_side(&self, ui: &mut Ui, inner: Rect, name: &str) -> Option<Do> {
        let painter = ui.painter().clone();
        let mut todo = None;
        let left = inner.left() + 58.0;
        let who = widgets::wrap(&painter, &tf!("已连接 {name}", name = name), theme::bold(16.0), TEXT, inner.right() - left);
        let tall = who.size().y.max(44.0);
        disc(&painter, pos2(inner.left() + 22.0, inner.top() + 22.0), 22.0, self.icon_of(name));
        painter.galley(pos2(left, inner.top() + (tall - who.size().y) / 2.0), who, TEXT);
        let mut y = inner.top() + tall + 16.0;
        if widgets::pill(ui, "share-part", pos2(left, y + 16.0), 32.0, None, tr("断开连接"), Pill::Frost, true).0.clicked() {
            todo = Some(Do::Part);
        }
        y += 32.0 + 18.0;
        divider(&painter, inner.left(), inner.right(), y);
        y += 18.0;
        for (sending, moving) in [(true, &self.view.sending), (false, &self.view.receiving)] {
            if let Some(moving) = moving {
                let (bottom, stop) = on_its_way(ui, pos2(inner.left(), y), inner.width(), moving, sending);
                y = bottom + 22.0;
                if stop {
                    todo = Some(Do::Stop(sending));
                }
            }
        }
        if let Some(offer) = &self.view.offer {
            let yes = offer_ui(ui, Rect::from_min_max(pos2(inner.left(), y), inner.max), name, offer);
            todo = todo.or(yes.map(Do::Answer));
        }
        todo
    }

    /// Computer or phone, where the list of devices tells.
    fn icon_of(&self, name: &str) -> &'static Icon {
        self.view.peers.iter().find(|p| p.name == name).map_or(&NEARBY, |p| device(p.computer))
    }

    /// Self-checks (`--screen share`, `share-none`, `share-wrong`,
    /// `share-calling`, `share-compare`, `share-waiting`, `share-songs`,
    /// `share-offer`, `share-moving`): the page in this state, without a
    /// network.
    pub(super) fn for_screen(screen: &str, library: &[LibraryItem]) -> Option<Self> {
        let first = library.iter().take(2).map(|i| i.root.clone()).collect();
        let mut page = Self::empty(None, first);
        let peer = |id: &str, name: &str, computer| Peer { id: id.into(), name: name.into(), computer };
        let song = |name: &str, bytes, sung| Label { name: name.into(), bytes, separated: true, sung, mark: String::new() };
        page.view = View { name: "STUDIO".into(), address: Some("192.0.2.20:51873".into()), peers: vec![peer("1", "Atelier", true), peer("2", "Lena", false)], ..View::default() };
        let name = String::from("Lena");
        let moving = |song: usize, songs, name: &str, done, waiting| Some(Moving { song, songs, name: name.into(), done, bytes: 183_400_000, speed: None, waiting });
        page.view.phase = match screen {
            "share" => Phase::Free,
            "share-none" | "share-wrong" => {
                page.view.peers.clear();
                page.alone = Instant::now().checked_sub(PATIENCE)?;
                if screen == "share-wrong" {
                    (page.address, page.wrong) = ("192.0.2".into(), true);
                }
                Phase::Free
            }
            "share-calling" => Phase::Calling { name },
            "share-compare" | "share-waiting" => Phase::Compare { name, figures: 402_719, asked: false, confirmed: screen == "share-waiting" },
            "share-songs" => Phase::Together { name },
            "share-offer" => {
                let songs = vec![song("夜航小调", 41_200_000, false), song("Paper Lanterns", 38_700_000, true), song("Winterlicht", 47_900_000, true)];
                page.view.offer = Some(Offer { bytes: songs.iter().map(|s| s.bytes).sum(), songs, known: vec![true, false, true] });
                page.view.sending = moving(0, 2, "", 0, true);
                Phase::Together { name }
            }
            "share-moving" => {
                page.view.sending = moving(1, 2, "Paper Lanterns", 96_300_000, false);
                page.view.receiving = moving(0, 12, "夜航小调", 21_800_000, false);
                Phase::Together { name }
            }
            _ => return None,
        };
        Some(page)
    }
}

fn body(full: Rect) -> Rect {
    Rect::from_min_max(pos2(full.left() + 32.0, full.top() + 66.0), pos2(full.right() - 32.0, full.bottom() - 24.0))
}

/// The wide card and the one beside it.
fn split(body: Rect, side: f32) -> (Rect, Rect) {
    let edge = body.right() - side;
    (Rect::from_min_max(body.min, pos2(edge - 16.0, body.bottom())), Rect::from_min_max(pos2(edge, body.top()), body.max))
}

/// The title on the window's title row. True when the page is to close.
fn header(ui: &Ui, full: Rect) -> bool {
    let painter = ui.painter();
    let (left, right) = (full.left() + 32.0, full.right() - 32.0);
    let y = full.top() + crate::chrome::TITLE_CENTER;
    crate::chrome::title_area(ui, Rect::from_min_max(full.min, pos2(full.right(), full.top() + crate::chrome::TITLE_HEIGHT)));
    painter.text(pos2(left, y - 5.0), Align2::LEFT_CENTER, tr("附近分享"), theme::bold(20.0), TEXT);
    let reserved = crate::chrome::reserved_width();
    let end = if reserved > 0.0 { full.right() - reserved - 12.0 } else { right };
    let close = tr("关闭");
    let width = widgets::pill_width(painter, close, false, 38.0);
    let pressed = widgets::pill(ui, "share-close", pos2(end - width, y), 38.0, None, close, Pill::Frost, true).0.on_hover_text(tr("关闭（Esc）")).clicked();
    let about = Rect::from_min_max(pos2(left, y + 8.0), pos2(end - width - 24.0, y + 26.0));
    widgets::fit_paragraph(painter, about, tr("与同一局域网中的电脑或手机互传歌曲。"), 12.5, 10.5, DIM);
    pressed
}

fn device(computer: bool) -> &'static Icon {
    if computer { &COMPUTER } else { &PHONE }
}

fn kind(computer: bool) -> &'static str {
    if computer { tr("电脑") } else { tr("手机") }
}

fn disc(painter: &Painter, centre: Pos2, radius: f32, icon: &Icon) {
    painter.circle_filled(centre, radius, alpha(ICE, 0.14));
    painter.circle_stroke(centre, radius - 0.5, Stroke::new(1.0_f32, alpha(ICE, 0.4)));
    icon.stroke(painter, centre, radius * 1.02, ICE, 1.7);
}

fn divider(painter: &Painter, left: f32, right: f32, y: f32) {
    painter.line_segment([pos2(left, y), pos2(right, y)], Stroke::new(1.0_f32, white(20)));
}

/// Rings that go out from this computer.
fn radar(ui: &Ui, centre: Pos2, reach: f32) {
    let painter = ui.painter();
    let time = ui.input(|i| i.time);
    for ring in 0..3 {
        let t = (time * 0.32 + ring as f64 / 3.0).fract() as f32;
        painter.circle_stroke(centre, 30.0 + (reach - 30.0) * t, Stroke::new(1.4_f32, alpha(ICE, 0.45 * (1.0 - t))));
    }
    disc(painter, centre, 30.0, &NEARBY);
}

fn tick(painter: &Painter, centre: Pos2, on: bool, can: bool) {
    let mark = Rect::from_center_size(centre, vec2(20.0, 20.0));
    if on {
        painter.rect_filled(mark, 6.0, ICE);
        icons::CHECK.stroke(painter, centre, 16.0, INK, 2.2);
    } else {
        painter.rect_stroke(mark, 6.0, Stroke::new(1.4_f32, white(if can { 90 } else { 34 })), StrokeKind::Inside);
    }
}

/// Text on as many rows as it needs, every one centred on where it is drawn.
fn centred(painter: &Painter, text: &str, font: FontId, colour: Color32, width: f32) -> Arc<egui::Galley> {
    let rows: Vec<String> = widgets::wrap(painter, text, font.clone(), colour, width).rows.iter().map(|r| r.glyphs.iter().map(|g| g.chr).collect::<String>().trim_end().to_string()).collect();
    let mut job = egui::text::LayoutJob::simple(rows.join("\n"), font, colour, f32::INFINITY);
    job.halign = egui::Align::Center;
    painter.layout_job(job)
}

/// A name from outside, cut short only as a last resort and whole on hover.
fn outside_name(ui: &Ui, id: impl std::hash::Hash, left_centre: Pos2, room: f32, name: &str, size: f32) {
    let painter = ui.painter();
    let font = theme::words_of(size, name);
    let shown = widgets::elide(painter, name, font.clone(), room);
    let at = painter.text(left_centre, Align2::LEFT_CENTER, &shown, font, TEXT);
    if shown != name {
        ui.interact(at, ui.id().with(id), egui::Sense::hover()).on_hover_text(name);
    }
}

fn entry(ui: &mut Ui, field: Rect, icon: Option<&Icon>, text: &mut String, hint: &str) -> Response {
    let painter = ui.painter().clone();
    theme::well(&painter, field, field.height() / 2.0);
    let mut left = field.left() + 16.0;
    if let Some(icon) = icon {
        icon.stroke(&painter, pos2(field.left() + 19.0, field.center().y), 16.0, DIM, 1.5);
        left += 20.0;
    }
    let edit = egui::TextEdit::singleline(text).hint_text(RichText::new(hint).color(FAINT)).frame(false).font(theme::sans(13.5)).vertical_align(egui::Align::Center);
    ui.put(Rect::from_min_max(pos2(left, field.top() + 5.0), pos2(field.right() - 12.0, field.bottom() - 5.0)), edit)
}

/// How much is done; without a measure a mark that moves, not a made-up
/// share.
fn progress(ui: &Ui, track: Rect, share: Option<f32>) {
    let painter = ui.painter();
    painter.rect_filled(track, track.height() / 2.0, white(24));
    let (from, to) = match share {
        Some(share) => (0.0, track.width() * share.clamp(0.0, 1.0)),
        None => {
            crate::frame::animate(ui.ctx());
            let at = (track.width() - 70.0) * (ui.input(|i| i.time) * 0.6).fract() as f32;
            (at, at + 70.0)
        }
    };
    let done = Rect::from_min_max(pos2(track.left() + from, track.top()), pos2(track.left() + to, track.bottom()));
    painter.rect_filled(done, track.height() / 2.0, if share.is_some() { ICE } else { alpha(ICE, 0.7) });
}

fn megabytes(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb < 10.0 { format!("{mb:.1}") } else { format!("{mb:.0}") }
}

/// Songs on their way in one direction. Gives where it ends, and whether it
/// is to stop.
fn on_its_way(ui: &Ui, at: Pos2, width: f32, moving: &Moving, sending: bool) -> (f32, bool) {
    let painter = ui.painter();
    let title = match (sending, moving.waiting) {
        (true, true) => tr("正在等待对方接收"),
        (true, false) => tr("正在发送"),
        (false, _) => tr("正在接收"),
    };
    let stop = tr("停止");
    let stop_width = widgets::pill_width(painter, stop, false, 30.0);
    let title = widgets::wrap(painter, title, theme::bold(15.0), TEXT, width - stop_width - 14.0);
    let tall = title.size().y.max(30.0);
    painter.galley(pos2(at.x, at.y + (tall - title.size().y) / 2.0), title, TEXT);
    let pressed = widgets::pill(ui, ("share-stop", sending), pos2(at.x + width - stop_width, at.y + tall / 2.0), 30.0, None, stop, Pill::Frost, true).0.clicked();
    let mut y = at.y + tall + 14.0;
    if !moving.waiting {
        outside_name(ui, ("share-moving", sending), pos2(at.x, y + 6.0), width, &moving.name, 14.0);
        y += 26.0;
    }
    let share = (!moving.waiting && moving.bytes > 0).then(|| moving.done as f32 / moving.bytes as f32);
    progress(ui, Rect::from_min_size(pos2(at.x, y), vec2(width, 6.0)), share);
    y += 6.0 + 10.0;
    if !moving.waiting {
        let detail = format!("{} · {} / {} MB", tf!("第 {i} 首，共 {n} 首", i = moving.song + 1, n = moving.songs), megabytes(moving.done), megabytes(moving.bytes));
        y += widgets::paragraph(painter, pos2(at.x, y), width, &detail, theme::sans(12.5), DIM);
    }
    (y, pressed)
}

/// Songs the other side would like to send: to take them or not.
fn offer_ui(ui: &mut Ui, inner: Rect, name: &str, offer: &Offer) -> Option<bool> {
    let painter = ui.painter().clone();
    let mut y = inner.top();
    y += widgets::paragraph(&painter, pos2(inner.left(), y), inner.width(), &tf!("{name} 想要发送 {n} 首歌曲", name = name, n = offer.songs.len()), theme::bold(15.0), TEXT) + 4.0;
    y += widgets::paragraph(&painter, pos2(inner.left(), y), inner.width(), &format!("{} MB", megabytes(offer.bytes)), theme::sans(12.5), DIM) + 12.0;
    let (take, width) = widgets::pill(ui, "share-take", pos2(inner.left(), y + 18.0), 36.0, None, tr("接收"), Pill::Solid, true);
    let (leave, _) = widgets::pill(ui, "share-leave", pos2(inner.left() + width + 10.0, y + 18.0), 36.0, None, tr("拒绝"), Pill::Frost, true);
    y += 36.0 + 14.0;
    let mut list = child(ui, Rect::from_min_max(pos2(inner.left(), y), inner.max), "share-offer");
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut list, |ui| {
        for (i, song) in offer.songs.iter().enumerate() {
            let width = ui.available_width() - 10.0;
            let known = offer.known.get(i) == Some(&true);
            let mut about = format!("{} MB", megabytes(song.bytes));
            if song.sung {
                about = format!("{about} · {}", tr("有演唱录音"));
            }
            let about = widgets::wrap(ui.painter(), &about, theme::sans(12.0), DIM, width - 24.0);
            let known = known.then(|| widgets::wrap(ui.painter(), tr("曲库中已有"), theme::sans(12.0), PEACH, width - 24.0));
            let height = 34.0 + about.size().y + known.as_ref().map_or(0.0, |k| k.size().y + 2.0) + 10.0;
            let (row, _) = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
            let painter = ui.painter().clone();
            painter.rect_filled(row.shrink2(vec2(0.0, 2.5)), 12.0, white(11));
            let left = row.left() + 12.0;
            outside_name(ui, ("share-offered", i), pos2(left, row.top() + 20.0), width - 24.0, &song.name, 14.0);
            let mut y = row.top() + 32.0;
            for line in [Some(about), known].into_iter().flatten() {
                let tall = line.size().y;
                painter.galley(pos2(left, y), line, DIM);
                y += tall + 2.0;
            }
        }
    });
    if take.clicked() {
        Some(true)
    } else {
        leave.clicked().then_some(false)
    }
}

/// What the app says of it; true: something went wrong.
fn said(news: &News) -> (bool, String) {
    match news {
        News::Arrived { name, .. } => (false, tf!("已收到《{name}》", name = name)),
        News::Sent { songs, .. } => (false, tf!("已发送 {n} 首歌曲", n = songs)),
        News::Declined { .. } => (false, tr("对方没有接收。").into()),
        News::Stopped { .. } => (false, tr("传输已停止。").into()),
        News::Failed { trouble: Trouble::Ended, .. } => (false, tr("对方已结束连接。").into()),
        News::Failed { trouble, .. } => (true, match trouble {
            Trouble::Unreachable => tr("无法连接到对方设备。"),
            Trouble::Lost | Trouble::Ended => tr("连接已中断。"),
            Trouble::Busy => tr("对方正在与其他设备连接。"),
            Trouble::Version => tr("两台设备上的 Sonatina 版本不兼容，请更新后再试。"),
            Trouble::NoSpace => tr("存储空间不足。"),
            Trouble::Damaged => tr("歌曲没有完整传输，请重新发送。"),
        }.into()),
    }
}

/// What the others see this computer as.
fn computer_name() -> String {
    ["COMPUTERNAME", "HOSTNAME"].iter().find_map(|v| std::env::var(v).ok()).unwrap_or_default()
}

impl App {
    /// Open the page with `song`, or else the open song, ready to be sent.
    /// Only now, and never at the start of the program, can Windows ask
    /// whether to let others in; the connection works either way.
    pub(super) fn open_sharing(&mut self, song: Option<PathBuf>, ctx: &egui::Context) {
        if self.sharing.is_some() {
            return;
        }
        if self.records_now() {
            self.error(tr("请先停止录音。"));
            return;
        }
        let mut options = Options::new(&computer_name(), true, &self.env.library);
        // Tests never speak to anybody outside this computer.
        if cfg!(test) {
            (options.bind, options.find_port, options.targets) = (std::net::Ipv4Addr::LOCALHOST, 0, Some(Vec::new()));
        }
        let first = song.or_else(|| self.song.as_ref().map(|s| s.dir.root.clone())).into_iter().collect();
        match Sharing::open(options, ctx, first) {
            Ok(sharing) => self.sharing = Some(sharing),
            Err(e) => self.error(tf!("附近分享无法启动：{e}", e = e)),
        }
    }

    fn records_now(&self) -> bool {
        self.song.as_ref().is_some_and(|s| s.is_recording() || s.punch_recording())
    }

    /// Every frame: what has happened, and no receiving while recording.
    pub(super) fn sharing_tick(&mut self) {
        let Some(sharing) = self.sharing.as_mut() else { return };
        let news = sharing.look();
        let unread = std::mem::take(&mut sharing.unread);
        self.sharing_news(news);
        if unread > 0 {
            self.error(tf!("有 {n} 首歌曲无法读取，未发送。", n = unread));
        }
        if self.records_now() {
            self.close_sharing();
        }
    }

    fn sharing_news(&mut self, all: Vec<News>) {
        let mut arrived = false;
        for news in all {
            if let News::Arrived { folder, .. } = &news {
                self.sung_elsewhere(folder);
                arrived = true;
            }
            let (error, text) = said(&news);
            // What went wrong stays to be read while other songs go on.
            let covers = matches!(news, News::Arrived { .. } | News::Sent { .. });
            if !(covers && self.message.as_ref().is_some_and(|m| m.0)) {
                self.message = Some((error, text));
            }
        }
        if arrived {
            self.library = scan_library(&self.env.library);
        }
    }

    /// A recording that came with a song says nothing about the range of
    /// the singer here, unless it was made here.
    fn sung_elsewhere(&mut self, folder: &Path) {
        let Ok(dir) = ProjectDir::peek(folder) else { return };
        let new: Vec<_> = dir.project.assets.iter().filter(|a| a.kind == AssetKind::Recording && !self.sung.knows(&a.id)).collect();
        for take in &new {
            self.sung.mark_imported(&take.id);
        }
        if !new.is_empty() {
            self.sung.save(&self.env.library);
        }
    }

    pub(super) fn sharing_view(&mut self, ui: &mut Ui, full: Rect) {
        let ctx = ui.ctx().clone();
        let quiet = !ctx.memory(|m| m.any_popup_open()) && self.ask.is_none() && !self.show_settings && !self.closing.prompt;
        let Some(sharing) = self.sharing.as_mut() else { return };
        match sharing.page(ui, full, &self.library, quiet) {
            Some(Do::Close) => self.close_sharing(),
            Some(what) => sharing.act(what, &self.library, &ctx),
            None => {}
        }
    }

    /// Nobody finds this computer any longer, and what was on its way stops.
    pub(super) fn close_sharing(&mut self) {
        let Some(mut sharing) = self.sharing.take() else { return };
        let news = sharing.look();
        self.sharing_news(news);
        if sharing.moving() {
            self.info(tr("传输已停止。"));
        }
    }

    /// The same as the program closes.
    pub(super) fn finish_sharing(&mut self) {
        let Some(mut sharing) = self.sharing.take() else { return };
        let news = sharing.look();
        self.sharing_news(news);
        sharing.finish();
    }
}

#[cfg(test)]
#[path = "share_tests.rs"]
mod tests;
