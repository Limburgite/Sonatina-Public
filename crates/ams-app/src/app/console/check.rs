//! The check of every way from the microphone to the headphones, on the audio
//! page: one key starts it, one stops it, a small table says what was found,
//! and one key takes the way that suits this computer best.
use super::audio::button;
use super::*;
use ams_engine::check::{Check, CheckState, Route, Skip, Way};
use ams_engine::{AudioConfig, Deck};

/// Below this nobody hears a trail; above `CLEAR` everybody does (dB against
/// the word).
const FAINT: f32 = -30.0;
const CLEAR: f32 = -20.0;
/// Seconds between the key and the first sound, to take the headphones off
/// and lay them beside the microphone. The monitoring is off by then.
const READY: f64 = 8.0;

#[derive(Default)]
pub(in crate::app) struct Checkup {
    state: CheckState,
    /// When it begins, while the singer gets ready.
    ready: Option<f64>,
    /// The monitoring was on before, and has been off since.
    monitored: bool,
    /// What was set when it began, to tell which row is in use.
    began: AudioConfig,
    devices: (String, String),
    /// Bring the section into view with the next frame.
    show: bool,
    /// The deck knows nothing of it: a pretended state for a self-check.
    posed: bool,
}

/// What a way is called in the table.
fn name(config: &AudioConfig) -> &'static str {
    match (config.driver, config.way) {
        (2, _) => tr("独占模式"),
        (_, 1) => tr("原始麦克风"),
        (_, 2) => tr("原始麦克风和耳返"),
        (_, 3) => tr("独占麦克风"),
        (_, 4) => tr("独占麦克风，原始耳返"),
        _ => tr("标准方式"),
    }
}

/// Clearly more than the devices themselves report: something on the way
/// holds the sound back.
fn held_back(r: &Route) -> bool {
    r.delay_ms > r.reported_ms + 15.0 && r.delay_ms > 1.5 * r.reported_ms
}

fn trailing(r: &Route) -> bool {
    r.trail_db() > FAINT
}

fn trail_word(r: &Route) -> (&'static str, Color32) {
    let db = r.trail_db();
    if db <= FAINT {
        (tr("未发现"), TEXT)
    } else if db <= CLEAR {
        (tr("轻微"), WARN)
    } else {
        (tr("明显"), WARN)
    }
}

/// Against the loudest way; a little less can be made up for with the
/// monitoring level, but not what cannot be heard at all.
fn level_word(check: &Check, r: &Route) -> (&'static str, Color32) {
    let loudest = check.ways.iter().filter_map(|w| w.route()).map(|r| r.level_db).fold(f32::MIN, f32::max);
    if !check.audible(r) {
        (tr("过小"), WARN)
    } else if loudest - r.level_db <= 6.0 {
        (tr("正常"), TEXT)
    } else {
        (tr("偏小"), TEXT)
    }
}

/// The result in one sentence, and the way to offer.
struct Verdict<'a> {
    text: String,
    ink: Color32,
    offer: Option<&'a Way>,
    /// The recommended way is in use now.
    taken: bool,
}
impl<'a> Verdict<'a> {
    fn of(text: impl Into<String>, ink: Color32) -> Self {
        Verdict { text: text.into(), ink, offer: None, taken: false }
    }
}

/// The way to recommend: the best one; where that was in use before the
/// check, that one again, if something else is set now.
fn pick(check: &Check, used: Option<usize>) -> Option<&Way> {
    check.best().or_else(|| check.today().filter(|w| used != Some(0) && w.route().is_some_and(|r| check.audible(r))))
}

fn verdict<'a>(check: &'a Check, used: Option<usize>) -> Verdict<'a> {
    let measured = check.ways.iter().filter(|w| w.route().is_some()).count();
    let ms = |v: f32| format!("{v:.0}");
    if measured == 0 {
        let silent = check.ways.iter().any(|w| matches!(w.result, Err(Skip::NotHeard | Skip::Unsteady)));
        let text = if silent { tr("没有收到测试声。请将耳机贴近麦克风，适当调高音量后重新检测。") } else { tr("没有可用的方式。请检查输入设备和输出设备。") };
        return Verdict::of(text, WARN);
    }
    if check.too_quiet() {
        return Verdict::of(tr("测试声过弱，无法比较。请将耳机贴近麦克风后重新检测。"), WARN);
    }
    let today = check.today().and_then(|w| w.route());
    let Some((best, r)) = pick(check, used).and_then(|w| Some((w, w.route()?))) else {
        return match today {
            // As good as it gets here, but not good.
            Some(r) if held_back(r) || trailing(r) => Verdict::of(tf!("没有更好的方式，当前延迟 {n} 毫秒。", n = ms(r.delay_ms)), TEXT),
            Some(r) => Verdict::of(tf!("当前方式最合适，延迟 {n} 毫秒。", n = ms(r.delay_ms)), ICE),
            None => Verdict::of(tr("没有找到更合适的方式。"), WARN),
        };
    };
    let way = name(&best.config);
    if used.is_some_and(|i| check.ways[i].config == best.config) {
        return Verdict { taken: true, ..Verdict::of(tf!("已采用「{way}」。请重新开启耳返试唱。", way = way), ICE) };
    }
    let text = match today {
        Some(now) if now.delay_ms - r.delay_ms >= 2.0 => tf!("推荐「{way}」：延迟从 {a} 毫秒降到 {b} 毫秒。", way = way, a = ms(now.delay_ms), b = ms(r.delay_ms)),
        Some(now) if now.trail_db() > r.trail_db() + 3.0 => tf!("推荐「{way}」：拖尾更少，延迟 {b} 毫秒。", way = way, b = ms(r.delay_ms)),
        _ => tf!("推荐「{way}」：延迟 {b} 毫秒。", way = way, b = ms(r.delay_ms)),
    };
    Verdict { offer: Some(best), ..Verdict::of(text, ICE) }
}

/// Why it takes longer than the devices say, or sounds on, in one sentence;
/// and what to do about it if no way here avoids it.
fn reasons(check: &Check) -> Vec<&'static str> {
    let Some(now) = check.today().and_then(|w| w.route()) else { return Vec::new() };
    let mut said = Vec::new();
    if held_back(now) {
        said.push(if now.disturbed() {
            tr("系统的降噪或音效已开启，会增加延迟，也可能造成拖尾。")
        } else {
            tr("实测延迟明显高于设备报告的数值，通常由系统的麦克风降噪或耳机音效引起。")
        });
    } else if trailing(now) {
        said.push(tr("拖尾通常由耳机音效、麦克风降噪或房间回声引起。"));
    }
    let left = check.best().and_then(|w| w.route()).unwrap_or(now);
    if held_back(left) || trailing(left) {
        said.push(tr("请在系统声音设置或电脑厂商的音频软件中关闭降噪和音效，然后重新检测。"));
    }
    said
}

impl Checkup {
    /// Under way, or about to be: nothing else gets at the devices.
    pub(in crate::app) fn running(&self) -> bool {
        self.ready.is_some() || matches!(self.state, CheckState::Running { .. })
    }

    /// The key was pressed and the monitoring turned off (`monitored`: it was
    /// on); now the headphones are laid beside the microphone.
    pub(super) fn prepare(&mut self, now: f64, monitored: bool) {
        (self.ready, self.state) = (Some(now + READY), CheckState::Idle);
        self.monitored |= monitored;
        self.show = true;
    }

    /// Time to begin; said once.
    pub(in crate::app) fn due(&mut self, now: f64) -> bool {
        self.ready.take_if(|at| now >= *at).is_some()
    }

    /// Not after all, if it has not begun yet.
    pub(super) fn call_off(&mut self) {
        self.ready = None;
    }

    pub(super) fn bring_up(&mut self) {
        self.show = true;
    }

    pub(super) fn began(&mut self, settings: &crate::env::Settings) {
        self.state = CheckState::Running { way: 1, of: 6 };
        self.began = settings.audio_config();
        self.devices = (settings.output_device.clone(), settings.input_device.clone());
        self.show = true;
    }

    /// With every frame, whether or not the console is open: this call is
    /// what brings the output and the microphone back.
    pub(in crate::app) fn poll(&mut self, deck: Option<&mut Deck>) {
        if self.posed {
            return;
        }
        if deck.is_none() {
            self.call_off();
        }
        if !matches!(self.state, CheckState::Running { .. }) {
            return;
        }
        self.state = match deck {
            Some(deck) => {
                let state = deck.poll_check();
                if !matches!(state, CheckState::Running { .. }) {
                    deck.close_check();
                }
                state
            }
            None => CheckState::Idle,
        };
        self.show |= !self.running();
    }

    /// The row that is in use with these settings.
    fn used(&self, check: &Check, now: &AudioConfig) -> Option<usize> {
        // The compatibility mode is none of the ways measured.
        let same = *now == self.began && now.driver != 4 && !check.ways.is_empty();
        check.ways.iter().position(|w| w.config == *now).or(same.then_some(0))
    }

    /// The whole section. `busy`: something else needs the devices.
    pub(super) fn draw(&mut self, ui: &mut Ui, width: f32, settings: &mut crate::env::Settings, draft: &mut AudioConfig, deck: Option<&Deck>, busy: bool, did: &mut Did) {
        let p = ui.painter().clone();
        let reserve = |ui: &mut Ui, h: f32| ui.allocate_exact_size(vec2(width, h), Sense::hover()).0;
        let para = |ui: &mut Ui, text: &str, size: f32, ink: Color32| {
            let galley = widgets::wrap(&p, text, theme::sans(size), ink, width - 2.0);
            let rect = reserve(ui, galley.size().y + 6.0);
            p.galley(rect.min, galley, ink);
        };
        // Measured with other devices: no longer true.
        if !self.posed && !self.running() && self.devices != (settings.output_device.clone(), settings.input_device.clone()) {
            self.state = CheckState::Idle;
        }

        let running = self.running();
        self.monitored &= !settings.monitor;
        let row = reserve(ui, 33.0);
        let title = widgets::wrap(&p, tr("耳返检测"), theme::bold(15.0), TEXT, width * 0.5 - 10.0);
        p.galley(pos2(row.left(), row.center().y - title.size().y / 2.0), title, TEXT);
        let action = Rect::from_min_max(pos2(row.center().x, row.top()), row.max);
        let ready = deck.is_some() && !busy;
        let label = match self.state {
            _ if running => tr("停止检测"),
            CheckState::Idle => tr("开始检测"),
            _ => tr("重新检测"),
        };
        if button(ui, action, "way-check", label, running || ready, matches!(self.state, CheckState::Idle)) {
            if running {
                did.stop_check = true;
            } else {
                did.check = true;
            }
        }
        ui.add_space(7.0);

        match self.state.clone() {
            _ if self.ready.is_some() => {
                let left = (self.ready.unwrap_or_default() - ui.input(|i| i.time)).ceil().clamp(1.0, READY);
                para(ui, &tf!("耳返已关闭。请摘下耳机，将一侧贴近麦克风，{n} 秒后开始。", n = left), 13.0, ICE);
                para(ui, tr("检测期间无法播放和录音。"), 12.0, DIM);
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
            }
            CheckState::Running { way, of } => {
                para(ui, &tf!("正在检测第 {n} 种方式，共 {of} 种", n = way.min(of), of = of), 12.5, ICE);
                let bar = reserve(ui, 6.0);
                p.rect_filled(bar, 3.0, SLOT);
                let part = ((way as f32 - 0.5) / of.max(1) as f32).clamp(0.0, 1.0);
                p.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * part, bar.height())), 3.0, ICE);
                ui.add_space(8.0);
                para(ui, tr("请保持安静，耳机继续贴近麦克风。"), 12.0, DIM);
                para(ui, tr("检测期间无法播放和录音。"), 12.0, DIM);
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
            }
            CheckState::Done { check, report } => {
                self.table(ui, width, &check, &settings.audio_config());
                let said = verdict(&check, self.used(&check, &settings.audio_config()));
                ui.add_space(8.0);
                para(ui, &said.text, 13.0, said.ink);
                if let Some(best) = said.offer {
                    ui.add_space(3.0);
                    let key = reserve(ui, 33.0);
                    if button(ui, key, "way-take", tr("采用推荐方式"), !busy, true) {
                        settings.audio_driver = best.config.driver;
                        settings.buffer_frames = best.config.frames;
                        settings.asio_device = best.config.asio.clone();
                        settings.audio_way = best.config.way;
                        *draft = settings.audio_config();
                        did.audio = true;
                    }
                    ui.add_space(7.0);
                    let price = match (best.config.driver, best.config.way) {
                        (2, _) => tr("采用后，其他程序无法同时播放声音或使用麦克风。部分设备会忽略系统音量，首次播放时请先摘下耳机。"),
                        (_, 3 | 4) => tr("采用后，其他程序无法同时使用麦克风，录音会保留更多环境声。"),
                        (_, 1 | 2) => tr("采用后，录音会保留更多环境声。"),
                        _ => "",
                    };
                    if !price.is_empty() {
                        para(ui, price, 12.0, DIM);
                    }
                }
                if self.monitored && !said.taken {
                    para(ui, tr("耳返已关闭，戴上耳机后可重新开启。"), 12.0, DIM);
                }
                for text in reasons(&check) {
                    para(ui, text, 12.0, WARN);
                }
                if check.ways.iter().any(|w| w.route().is_some()) {
                    para(ui, tr("延迟是声音从麦克风到耳机的实际时间。超过约 30 毫秒时，通常能听出滞后。"), 12.0, DIM);
                }
                match report {
                    Some(file) => {
                        ui.add_space(3.0);
                        let line = reserve(ui, 28.0);
                        let key = Rect::from_min_max(pos2(line.center().x, line.top()), line.max);
                        let text = widgets::wrap(&p, tr("检测报告已保存。"), theme::sans(12.0), DIM, width * 0.5 - 10.0);
                        p.galley(pos2(line.left(), line.center().y - text.size().y / 2.0), text, DIM);
                        if button(ui, key, "way-report", tr("显示报告文件"), true, false) {
                            crate::works::reveal(&file);
                        }
                        ui.interact(line, ui.id().with("way-report-path"), Sense::hover()).on_hover_text(file.display().to_string());
                    }
                    None => para(ui, tr("检测报告未能保存。"), 12.0, WARN),
                }
            }
            state => {
                match state {
                    CheckState::Loud => para(ui, tr("麦克风声音过大，检测已停止。请调低音量并保持安静，然后重新检测。"), 12.5, WARN),
                    CheckState::Failed(e) => {
                        let galley = widgets::wrap(&p, tr("音频设备未能恢复，请重新打开歌曲。"), theme::sans(12.5), WARN, width - 2.0);
                        let rect = reserve(ui, galley.size().y + 6.0);
                        p.galley(rect.min, galley, WARN);
                        ui.interact(rect, ui.id().with("way-failed"), Sense::hover()).on_hover_text(e);
                    }
                    _ => para(ui, tr("耳返滞后或拖尾时，可检测哪种方式延迟最低、声音最干净。"), 12.5, TEXT),
                }
                para(ui, &tf!("开始后有 {n} 秒准备时间：摘下耳机，将一侧贴近麦克风并保持安静。检测约 30 秒，会播放几次轻声短音。耳返会关闭，不保存录音。", n = READY), 12.0, DIM);
                if self.monitored {
                    para(ui, tr("耳返已关闭，戴上耳机后可重新开启。"), 12.0, DIM);
                }
                if deck.is_none() {
                    para(ui, tr("打开歌曲后可检测。"), 12.0, WARN);
                } else if busy {
                    para(ui, tr("录音或处理任务结束后可检测。"), 12.0, WARN);
                }
            }
        }
        ui.add_space(6.0);
        // A pretended state waits for the song, which moves the section.
        if (deck.is_some() || !self.posed) && std::mem::take(&mut self.show) {
            ui.scroll_to_rect_animation(Rect::from_min_max(row.min - vec2(0.0, 4.0), pos2(row.right(), ui.min_rect().bottom())), Some(Align::Min), egui::style::ScrollAnimation::none());
        }
    }

    fn table(&self, ui: &mut Ui, width: f32, check: &Check, now: &AudioConfig) {
        const COL: f32 = 77.0;
        let p = ui.painter().clone();
        let names = width - 3.0 * COL - 12.0;
        let used = self.used(check, now);
        let best = pick(check, used).map(|w| w.config.clone());
        let centre = |i: usize, left: f32| left + 12.0 + names + COL * (i as f32 + 0.5);
        let put = |x: f32, y: f32, width: f32, text: &str, font: egui::FontId, ink: Color32| {
            let galley = widgets::wrap(&p, text, font, ink, width);
            // Centred, line by line.
            let mut at = y - galley.size().y / 2.0;
            for row in &galley.rows {
                let line = p.layout_no_wrap(row.text().trim_end().to_owned(), galley.job.sections[0].format.font_id.clone(), ink);
                p.galley(pos2(x - line.size().x / 2.0, at), line, ink);
                at += row.height();
            }
        };
        let head = ui.allocate_exact_size(vec2(width, 26.0), Sense::hover()).0;
        p.text(pos2(head.left() + 12.0, head.center().y), Align2::LEFT_CENTER, tr("方式"), theme::sans(11.5), DIM);
        for (i, title) in [tr("实测延迟"), tr("音量"), tr("拖尾")].into_iter().enumerate() {
            put(centre(i, head.left()), head.center().y, COL - 4.0, title, theme::sans(11.5), DIM);
        }
        for (n, way) in check.ways.iter().enumerate() {
            let (active, chosen) = (used == Some(n), best.as_ref() == Some(&way.config));
            let measured = way.route();
            let ink = if measured.is_some() { TEXT } else { DIM };
            let title = widgets::wrap(&p, name(&way.config), theme::bold(12.5), ink, names - 8.0);
            let tag = match (active, chosen) {
                (true, _) => tr("使用中"),
                (_, true) => tr("推荐"),
                _ => "",
            };
            let tall = title.size().y + if tag.is_empty() { 0.0 } else { 15.0 };
            let (rect, response) = ui.allocate_exact_size(vec2(width, (tall + 12.0).max(34.0)), Sense::hover());
            if chosen {
                p.rect_filled(rect, 9.0, alpha(ICE, 0.14));
            } else if n % 2 == 0 {
                p.rect_filled(rect, 9.0, white(8));
            }
            let top = rect.center().y - tall / 2.0;
            let below = top + title.size().y;
            p.galley(pos2(rect.left() + 12.0, top), title, ink);
            if !tag.is_empty() {
                p.text(pos2(rect.left() + 12.0, below), Align2::LEFT_TOP, tag, theme::sans(11.0), ICE);
            }
            let tip = match &way.result {
                Ok(r) => {
                    let cells = [(format!("{:.0} ms", r.delay_ms), if held_back(r) { WARN } else { Color32::WHITE }), { let (t, c) = level_word(check, r); (t.to_string(), c) }, { let (t, c) = trail_word(r); (t.to_string(), c) }];
                    for (i, (text, ink)) in cells.into_iter().enumerate() {
                        let font = if i == 0 { theme::bold(14.0) } else { theme::sans(12.0) };
                        put(centre(i, rect.left()), rect.center().y, COL - 4.0, &text, font, ink);
                    }
                    let trail = if trailing(r) { format!("{:.0} dB", r.trail_db()) } else { tr("未发现").into() };
                    format!("{}   {:.1} ms\n{}   {:.1} ms\n{}   {:.0} dB\n{}   {trail}", tr("实测延迟"), r.delay_ms, tr("设备报告"), r.reported_ms, tr("音量"), r.level_db, tr("拖尾"))
                }
                Err(skip) => {
                    let (text, why) = match skip {
                        Skip::Refused(why) => (tr("设备不支持"), why.as_str()),
                        Skip::NotHeard => (tr("未收到测试声"), ""),
                        Skip::Unsteady => (tr("结果不稳定"), ""),
                    };
                    put(centre(1, rect.left()), rect.center().y, 3.0 * COL - 8.0, text, theme::sans(12.0), DIM);
                    why.to_string()
                }
            };
            if !tip.is_empty() {
                response.on_hover_text(tip);
            }
        }
    }
}

/// Made-up results for pictures and tests: nothing here was measured.
fn pretended(kind: &str) -> Check {
    use ams_engine::check::{Effect, EffectKind};
    let config = |way: usize| if way == 5 { AudioConfig { driver: 2, ..AudioConfig::default() } } else { AudioConfig { way: way as u8, ..AudioConfig::default() } };
    let route = |delay_ms: f32, level_db: f32, trail: f32, named: bool| Route {
        delay_ms,
        waiting_ms: 6.0,
        reported_ms: 31.0,
        level_db,
        channels: Vec::new(),
        tail: [(trail + 6.0, false), (trail, false), (trail - 14.0, false), (-70.0, true)],
        trail_ms: 40.0,
        repeats: Vec::new(),
        mic_effects: if named { vec![Effect { name: "noise suppression", kind: EffectKind::Noise, on: true }] } else { Vec::new() },
        out_effects: Vec::new(),
        frames: (480, 480),
        own_stream: true,
    };
    let refused = || Err(Skip::Refused("0x88890008".into()));
    let results: [Result<Route, Skip>; 6] = match kind {
        // The unprocessed ways are faster and clean.
        "better" => [Ok(route(92.4, -18.0, -14.0, true)), Ok(route(58.1, -21.0, -24.0, false)), Ok(route(38.6, -22.0, -46.0, false)), refused(), Err(Skip::Unsteady), Ok(route(27.2, -39.0, -48.0, false))],
        // What is in use is as good as it gets.
        "same" => [Ok(route(31.8, -18.0, -44.0, false)), Ok(route(31.2, -19.0, -45.0, false)), Ok(route(30.9, -19.0, -45.0, false)), refused(), refused(), Ok(route(29.5, -26.0, -47.0, false))],
        // Every way is held back and trails.
        "held" => [Ok(route(96.0, -18.0, -15.0, false)), Ok(route(95.2, -18.0, -15.0, false)), Ok(route(94.9, -19.0, -16.0, false)), refused(), refused(), refused()],
        // Nothing but a hint of the test sound: the cup lies too far away.
        "weak" => [Err(Skip::NotHeard), refused(), refused(), refused(), refused(), Ok(route(12.0, -52.0, -45.0, false))],
        _ => std::array::from_fn(|_| Err(Skip::NotHeard)),
    };
    Check { ways: results.into_iter().enumerate().map(|(way, result)| Way { config: config(way), result }).collect(), sample_rate: 48_000 }
}

impl Checkup {
    /// Self-checks (`--screen settings-check-…`, only with a screenshot):
    /// how the section looks in each state.
    pub(super) fn pose(&mut self, screen: &str, report: std::path::PathBuf) {
        let done = |kind| CheckState::Done { check: std::sync::Arc::new(pretended(kind)), report: Some(report.clone()) };
        self.state = match screen.strip_prefix("settings-check-") {
            Some("ready") => {
                self.ready = Some(f64::INFINITY);
                CheckState::Idle
            }
            Some("running") => CheckState::Running { way: 3, of: 6 },
            Some("better") => done("better"),
            Some("same") => done("same"),
            Some("held") => done("held"),
            Some("weak") => done("weak"),
            Some("none") => CheckState::Done { check: std::sync::Arc::new(pretended("none")), report: None },
            Some("loud") => CheckState::Loud,
            Some("failed") => CheckState::Failed("0x88890004".into()),
            _ => return,
        };
        (self.posed, self.show) = (true, true);
    }
}

#[cfg(test)]
mod tests {
    use super::audio::AudioTab;
    use super::*;
    use crate::env::Settings;
    use egui::{Event, Modifiers, PointerButton};

    /// The audio page of the console with a silent deck: no device at all.
    struct Page {
        ctx: egui::Context,
        tab: AudioTab,
        settings: Settings,
        deck: Deck,
        busy: bool,
        notice: Option<&'static str>,
        _language: std::sync::RwLockReadGuard<'static, ()>,
    }

    impl Page {
        fn new(screen: &str) -> Self {
            ams_engine::silent_output_only();
            let ctx = egui::Context::default();
            let _language = lang::IN_USE.read().unwrap_or_else(|e| e.into_inner());
            theme::setup(&ctx, lang::current());
            let samples = std::sync::Arc::new(vec![0.0f32; 96_000]);
            let deck = Deck::open(vec![ams_engine::DeckTrack { name: "backing".into(), samples, gain: 1.0 }], 48_000).unwrap();
            let mut tab = AudioTab::new(true);
            tab.pose(screen, std::path::PathBuf::from("report.txt"));
            let mut page = Page { ctx, tab, settings: Settings::default(), deck, busy: false, notice: None, _language };
            for _ in 0..3 { page.frame(vec![]); }
            page
        }

        /// One frame: what it asked for and every text with its middle.
        fn frame(&mut self, events: Vec<Event>) -> (Did, Vec<(String, Pos2)>) {
            let mut did = Did::default();
            // Tall, so that nothing has to be scrolled to.
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(472.0, 1100.0));
            let input = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
            let Page { ctx, tab, settings, deck, busy, notice, .. } = self;
            let out = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| tab.draw(ui, screen, settings, Some(deck), *notice, *busy, &mut did));
            });
            let texts = out.shapes.into_iter().filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().replace('\n', ""), t.pos + t.galley.size() * 0.5)),
                _ => None,
            });
            (did, texts.collect())
        }

        fn shows(&mut self, text: &str) -> bool {
            self.frame(vec![]).1.iter().any(|t| t.0.contains(text))
        }

        fn click(&mut self, pos: Pos2) -> Did {
            self.frame(vec![Event::PointerMoved(pos)]);
            let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]).0
        }

        fn press(&mut self, text: &str) -> Did {
            let at = self.frame(vec![]).1.into_iter().find(|t| t.0 == text).unwrap_or_else(|| panic!("no {text}")).1;
            self.click(at)
        }
    }

    #[test]
    fn nothing_starts_by_itself_and_one_key_starts_and_stops() {
        let mut page = Page::new("");
        let (did, texts) = page.frame(vec![]);
        assert!(!did.check && !did.stop_check && !did.audio);
        assert!(texts.iter().any(|t| t.0.contains("8 秒准备时间：摘下耳机")), "what to do, and that there is time for it after the key");
        assert!(page.press("开始检测").check);
        // While something else needs the devices the key does nothing.
        page.busy = true;
        assert!(page.shows("录音或处理任务结束后可检测。"));
        assert!(!page.press("开始检测").check);

        let mut page = Page::new("settings-check-running");
        assert!(page.shows("正在检测第 3 种方式，共 6 种"));
        assert!(!page.shows("开始检测"));
        let did = page.press("停止检测");
        assert!(did.stop_check && !did.check);
    }

    #[test]
    fn one_key_takes_the_best_way_whole() {
        let mut page = Page::new("settings-check-better");
        for text in ["92 ms", "39 ms", "推荐「原始麦克风和耳返」：延迟从 92 毫秒降到 39 毫秒。", "设备不支持", "结果不稳定", "过小", "明显", "使用中"] {
            assert!(page.shows(text), "{text}");
        }
        assert_eq!(page.settings.audio_config(), AudioConfig::default(), "looking at it changes nothing");
        assert!(page.press("采用推荐方式").audio);
        assert_eq!(page.settings.audio_config(), AudioConfig { way: 2, ..AudioConfig::default() });
        // Taken: said so, and not offered again.
        assert!(page.shows("已采用「原始麦克风和耳返」。请重新开启耳返试唱。"));
        assert!(!page.shows("采用推荐方式"));
        // The devices refused after all and the settings went back: offered
        // again. What was measured outlives the closing of the console.
        page.settings.audio_way = 0;
        page.tab.reset();
        assert!(page.shows("采用推荐方式"));
    }

    #[test]
    fn every_other_end_says_what_to_do_and_offers_nothing() {
        for (screen, text) in [
            ("settings-check-same", "当前方式最合适，延迟 32 毫秒。"),
            ("settings-check-held", "没有更好的方式，当前延迟 96 毫秒。"),
            ("settings-check-held", "请在系统声音设置或电脑厂商的音频软件中关闭降噪和音效"),
            ("settings-check-held", "实测延迟明显高于设备报告的数值"),
            ("settings-check-none", "没有收到测试声。请将耳机贴近麦克风"),
            ("settings-check-weak", "测试声过弱，无法比较。请将耳机贴近麦克风后重新检测。"),
            ("settings-check-weak", "过小"),
            ("settings-check-none", "检测报告未能保存。"),
            ("settings-check-loud", "麦克风声音过大，检测已停止。"),
            ("settings-check-failed", "音频设备未能恢复，请重新打开歌曲。"),
        ] {
            let mut page = Page::new(screen);
            assert!(page.shows(text), "{screen}: {text}");
            assert!(!page.shows("采用推荐方式"), "{screen}");
            assert!(page.shows("重新检测"), "{screen}");
        }
        // No reason is made up where the numbers agree.
        assert!(reasons(&pretended("same")).is_empty());
        assert!(reasons(&pretended("none")).is_empty());
        // Nor is the way in use before offered again if nobody would hear it.
        let mut weak = pretended("weak");
        weak.ways[0].result = weak.ways[5].result.clone();
        assert!(pick(&weak, None).is_none() && verdict(&weak, None).offer.is_none());
    }

    #[test]
    fn there_is_time_to_lay_the_headphones_down_and_the_monitoring_is_off_by_then() {
        let mut page = Page::new("");
        page.tab.check.prepare(0.0, true);
        assert!(page.tab.check.running(), "nothing else gets at the devices");
        assert!(page.shows("耳返已关闭。请摘下耳机，将一侧贴近麦克风，8 秒后开始。"));
        let did = page.press("停止检测");
        assert!(did.stop_check && !did.check);
        // It begins once, when the time is up, and asking before is no harm.
        let check = &mut page.tab.check;
        check.poll(Some(&mut page.deck));
        assert!(check.running() && !check.due(READY - 0.1) && check.due(READY) && !check.due(READY + 1.0));
        // Called off, or the song closed: never.
        check.prepare(0.0, false);
        check.call_off();
        assert!(!check.running() && !check.due(100.0));
        check.prepare(0.0, false);
        check.poll(None);
        assert!(!check.running() && !check.due(100.0));
        // Afterwards it says that the monitoring is still off, until it is on again.
        assert!(page.shows("耳返已关闭，戴上耳机后可重新开启。"));
        page.settings.monitor = true;
        assert!(!page.shows("耳返已关闭，戴上耳机后可重新开启。"));
    }

    #[test]
    fn the_unprocessed_microphone_has_one_switch() {
        let mut page = Page::new("");
        let y = page.frame(vec![]).1.into_iter().find(|t| t.0 == "使用原始麦克风信号").expect("the switch").1.y + 9.0;
        let switch = pos2(472.0 - 16.0 - 9.0 - 23.0, y);
        assert!(page.click(switch).audio);
        assert_eq!(page.settings.audio_way, 1);
        // It is not an unapplied choice, and other choices do not undo it.
        assert!(!page.press("应用音频设置").audio);
        assert!(page.click(switch).audio);
        assert_eq!(page.settings.audio_way, 0);
        // Exclusive mode reads the microphone its own way.
        page.settings.audio_driver = 2;
        page.tab.reset();
        assert!(page.shows("仅适用于自动和共享模式。"));
        assert!(!page.click(switch).audio);
        assert_eq!(page.settings.audio_way, 0);
    }

    #[test]
    fn a_quiet_microphone_is_said_on_the_audio_page() {
        let mut page = Page::new("");
        assert!(!page.shows("麦克风声音过小"));
        page.notice = Some("麦克风声音过小");
        assert!(page.shows("麦克风声音过小"));
    }

    #[test]
    fn a_result_from_other_devices_is_not_shown() {
        let mut check = Checkup::default();
        check.began(&Settings::default());
        assert!(check.running());
        // The song went away while it ran.
        check.poll(None);
        assert!(!check.running());
        let best = AudioConfig { way: 2, ..AudioConfig::default() };
        let found = pretended("better");
        assert_eq!(check.used(&found, &AudioConfig::default()), Some(0));
        assert_eq!(check.used(&found, &best), Some(2));
        assert_eq!(check.used(&found, &AudioConfig { driver: 4, ..AudioConfig::default() }), None);
        // From the compatibility mode the automatic one is worth taking even
        // where no other way is better; so it is after a change by hand.
        let same = pretended("same");
        assert!(pick(&same, Some(0)).is_none());
        for set in [AudioConfig { driver: 4, ..AudioConfig::default() }, AudioConfig { way: 1, ..AudioConfig::default() }] {
            check.began = set.clone();
            let used = check.used(&same, &set);
            assert_ne!(used, Some(0));
            assert_eq!(verdict(&same, used).offer.map(|w| &w.config), Some(&AudioConfig::default()));
        }
        let mut page = Page::new("settings-check-better");
        page.tab.check.posed = false;
        assert!(page.shows("采用推荐方式"));
        page.settings.input_device = "another".into();
        assert!(!page.shows("采用推荐方式") && page.shows("开始检测"));
    }

    /// From the stage: the menu of the headphone key leads to the check,
    /// nothing starts on the way, and while it runs the devices are left
    /// alone. A deck that plays into nothing refuses the check, which is said.
    #[test]
    #[ignore = "requires an isolated AMS_LIBRARY (an empty folder)"]
    fn a_walk_from_the_headphone_key_to_the_check() {
        use crate::app::{Act, Launch};
        let library = std::path::PathBuf::from(std::env::var_os("AMS_LIBRARY").expect("AMS_LIBRARY"));
        assert!(std::fs::read_dir(&library).unwrap().next().is_none(), "an empty folder, not a library in use");
        ams_engine::silent_output_only();
        let ctx = egui::Context::default();
        let root = tempfile::tempdir().unwrap();
        let mut app = App::new(Launch { lang: Some("zh-Hans".into()), screen: Some("stage-monitor".into()), ..Default::default() });
        theme::setup(&ctx, lang::current());
        app.song = Some(crate::song::sung_song(root.path()).0);
        let frame = |app: &mut App, events: Vec<Event>| -> Vec<(String, Pos2)> {
            let full = Rect::from_min_size(Pos2::ZERO, vec2(1120.0, 750.0));
            let mut acts = Vec::new();
            let out = ctx.run(egui::RawInput { events, screen_rect: Some(full), ..Default::default() }, |ctx| {
                egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| app.stage_view(ui, full, &mut acts));
                app.monitor_menu(ctx);
                app.settings_window(ctx);
            });
            out.shapes.into_iter().filter_map(|s| if let egui::Shape::Text(t) = s.shape { Some((t.galley.text().replace('\n', ""), t.pos + t.galley.size() * 0.5)) } else { None }).collect()
        };
        let press = |app: &mut App, text: &str| {
            for _ in 0..3 { frame(app, vec![]); }
            let pos = frame(app, vec![]).into_iter().find(|t| t.0 == text).unwrap_or_else(|| panic!("no {text}")).1;
            let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            frame(app, vec![Event::PointerMoved(pos)]);
            frame(app, vec![button(true)]);
            frame(app, vec![button(false)]);
        };
        press(&mut app, "检测耳返");
        assert!(app.show_settings && app.audio_tab.active && !app.audio_tab.check.running());
        assert!(app.message.is_none());
        press(&mut app, "开始检测");
        assert!(!app.audio_tab.check.running());
        assert!(app.message.take().is_some_and(|m| m.0 && m.1.starts_with("无法开始检测：")));
        // The monitoring, at four times the level, goes off before the
        // headphones are laid down, and moving a level does not bring it back.
        (app.settings.monitor, app.settings.monitor_gain) = (true, 4.0);
        app.song.as_mut().unwrap().deck.play();
        app.quiet_for_check(0.0);
        assert!(app.audio_tab.check.running() && !app.settings.monitor && !app.song.as_ref().unwrap().deck.is_playing());
        app.settings.monitor_gain = 3.0;
        app.song.as_ref().unwrap().apply_gains(&app.settings);
        assert!(!app.settings.monitor && !Settings::load(&library).monitor, "nor the next start of the program");
        // Closing the console while there is still time calls it off.
        app.stop_measuring();
        assert!(!app.audio_tab.check.running());
        // While it runs, nothing else gets at the devices.
        app.audio_tab.check.began(&app.settings);
        for act in [Act::Record, Act::TogglePlay, Act::Mic, Act::Monitor, Act::Range, Act::Practice(crate::sing::Do::Toggle)] {
            app.apply(act, &ctx);
            assert_eq!(app.message.take().map(|m| m.1).as_deref(), Some("检测期间无法播放和录音。"));
        }
        let deck = &app.song.as_ref().unwrap().deck;
        assert!(!deck.is_playing() && !deck.is_recording() && deck.input_device().is_none());
        // Closing the console stops it, and asking the deck settles it.
        frame(&mut app, vec![Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert!(!app.show_settings);
        app.audio_tab.check.poll(app.song.as_mut().map(|s| &mut s.deck));
        assert!(!app.audio_tab.check.running());
        app.apply(Act::TogglePlay, &ctx);
        assert!(app.song.as_ref().unwrap().deck.is_playing());

        // The notice over the pitch display.
        app.launch.screenshot = Some("unused.png".into());
        for (screen, text) in [("stage-mic-faint", "麦克风声音过小。"), ("stage-mic-nothing", "未检测到音频输入。")] {
            app.launch.screen = Some(screen.into());
            assert!(frame(&mut app, vec![]).iter().any(|t| t.0.starts_with(text)), "{screen}");
        }
        app.launch.screen = None;
        assert!(!frame(&mut app, vec![]).iter().any(|t| t.0.contains("音频输入")));
    }

    #[test]
    fn the_keys_fit_in_every_language() {
        let ctx = egui::Context::default();
        for lang in Lang::ALL {
            theme::setup(&ctx, lang);
            let _ = ctx.run(egui::RawInput::default(), |_| {});
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                let p = ctx.debug_painter();
                let half = (472.0 - 32.0 - 9.0) / 2.0 - 15.0;
                for (text, room) in [("开始检测", half), ("停止检测", half), ("重新检测", half), ("显示报告文件", half), ("采用推荐方式", 2.0 * half)] {
                    let text = lang.text(text);
                    assert_eq!(widgets::fit_title(&p, text, 13.0, 11.0, room).0, text, "{lang:?}");
                }
                // One word of the table's narrow columns never breaks apart.
                for text in ["实测延迟", "音量", "拖尾", "未发现", "轻微", "明显", "正常", "偏小", "过小"] {
                    for word in lang.text(text).split(' ') {
                        let wide = widgets::text_width(&p, word, theme::sans(12.0));
                        assert!(wide <= 73.0, "{lang:?} {word}: {wide}");
                    }
                }
            });
        }
    }
}
