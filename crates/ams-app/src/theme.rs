//! The look: colours, fonts, the drifting backdrop and frosted cards.

use crate::lang::Lang;
use eframe::egui::epaint::Shadow;
use eframe::egui::{
    self, Color32, ColorImage, FontData, FontDefinitions, FontFamily, FontId, Painter, Pos2, Rect, Stroke, StrokeKind, TextureFilter, TextureHandle,
    TextureOptions, TextureWrapMode,
};
use std::sync::{atomic::{AtomicU8, Ordering}, Arc};

pub const ICE: Color32 = Color32::from_rgb(189, 230, 247);
pub const ICE_DEEP: Color32 = Color32::from_rgb(143, 211, 244);
pub const PEACH: Color32 = Color32::from_rgb(255, 184, 166);
pub const PEACH_DEEP: Color32 = Color32::from_rgb(255, 158, 138);
pub const TEXT: Color32 = Color32::from_rgb(234, 244, 251);
pub const DIM: Color32 = Color32::from_rgb(159, 182, 204);
pub const FAINT: Color32 = Color32::from_rgb(112, 134, 158);
pub const WARN: Color32 = Color32::from_rgb(255, 204, 128);
pub const BAD: Color32 = Color32::from_rgb(255, 128, 128);

/// White at `alpha` of 255, as plain coverage. (`Color32::from_white_alpha`
/// takes its alpha as linear light and comes out several times brighter.)
pub fn white(alpha: u8) -> Color32 {
    Color32::from_rgba_premultiplied(alpha, alpha, alpha, alpha)
}

pub fn alpha(colour: Color32, a: f32) -> Color32 {
    colour.gamma_multiply(a.clamp(0.0, 1.0))
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn sans(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn serif(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("serif".into()))
}

/// The face of sung lyrics ([`serif`]), drawn as the language of the open
/// song writes its characters ([`set_song`]).
pub fn lyric(size: f32) -> FontId {
    let song = SONG.load(Ordering::Relaxed) as usize;
    Lang::ALL.get(song).map_or_else(|| serif(size), |lang| FontId::new(size, FontFamily::Name(lyric_family(*lang).into())))
}

/// Any lyric or title in the sans face, by its own characters.
pub fn words_of(size: f32, text: &str) -> FontId {
    let hand = if text.is_ascii() { None } else { hand_of(text) };
    hand.map_or_else(|| sans(size), |lang| FontId::new(size, FontFamily::Name(format!("words-{}", lang.code()).into())))
}

/// A size in the family another font has.
pub trait At {
    fn at(self, family: &FontFamily) -> FontId;
}

impl At for FontId {
    fn at(self, family: &FontFamily) -> FontId {
        FontId::new(self.size, family.clone())
    }
}

fn lyric_family(lang: Lang) -> String {
    format!("lyric-{}", lang.code())
}

/// The languages that write the same characters in their own way: 直, 骨
/// and 今 look different in each.
const HANDS: [Lang; 4] = [Lang::ZhHans, Lang::ZhHant, Lang::Ja, Lang::Ko];

/// Which of [`HANDS`] a text is written in; `None` when its characters do
/// not tell (then the interface's fonts are as good).
pub fn hand_of(text: &str) -> Option<Lang> {
    match ams_infer::compose::guess_language(text)? {
        "ja" => Some(Lang::Ja),
        "ko" => Some(Lang::Ko),
        _ => match ams_sing::hanzi::is_traditional(text) {
            Some(true) => Some(Lang::ZhHant),
            Some(false) => Some(Lang::ZhHans),
            None => None,
        },
    }
}

/// The hand of the open song, as its place in [`Lang::ALL`]; none above.
static SONG: AtomicU8 = AtomicU8::new(u8::MAX);

/// Tell the lyric faces what the song that was opened is written in.
pub fn set_song(hand: Option<Lang>) {
    let place = hand.and_then(|lang| Lang::ALL.iter().position(|l| *l == lang));
    SONG.store(place.map_or(u8::MAX, |i| i as u8), Ordering::Relaxed);
}

pub fn logo(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("logo".into()))
}

/// The first font file that can be read, and which face to use in it: a
/// path may end in `#n` to pick face `n` of a collection.
fn read_first(paths: &[&str]) -> Option<(&'static [u8], u32)> {
    paths.iter().find_map(|p| {
        let (path, index) = match p.rsplit_once('#') {
            Some((path, n)) => (path, n.parse().unwrap_or(0)),
            None => (*p, 0),
        };
        font_file(path).map(|bytes| (bytes, index))
    })
}

/// A font file's bytes, for as long as the program runs. Each file is
/// opened once, however often the fonts are set up again (a change of
/// interface language does that).
///
/// On Windows the file is mapped rather than read. The Chinese, Korean and
/// serif faces are 13–24 MB each, and egui holds font data twice (the
/// definitions, and a copy for drawing) unless it is given borrowed bytes:
/// read in, they came to about 150 MB of private memory. Mapped, they cost
/// nothing private, and only the pages of the glyphs in use are loaded.
fn font_file(path: &str) -> Option<&'static [u8]> {
    static OPENED: std::sync::Mutex<Vec<(String, &'static [u8])>> = std::sync::Mutex::new(Vec::new());
    let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, bytes)) = opened.iter().find(|(p, _)| p == path) {
        return Some(bytes);
    }
    let bytes = map_file(path)?;
    opened.push((path.to_owned(), bytes));
    Some(bytes)
}

#[cfg(all(windows, target_pointer_width = "64"))]
fn map_file(path: &str) -> Option<&'static [u8]> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn CreateFileMappingW(file: isize, attributes: *const u8, protect: u32, size_high: u32, size_low: u32, name: *const u16) -> isize;
        fn MapViewOfFile(mapping: isize, access: u32, offset_high: u32, offset_low: u32, bytes: usize) -> *const u8;
        fn CloseHandle(handle: isize) -> i32;
    }
    const PAGE_READONLY: u32 = 0x02;
    const FILE_MAP_READ: u32 = 0x04;
    let file = std::fs::File::open(path).ok()?;
    let len = usize::try_from(file.metadata().ok()?.len()).ok().filter(|&n| n > 0)?;
    // SAFETY: a read-only view of the whole file, never unmapped, so the
    // slice stays valid for the life of the process. The view holds the
    // mapping and the mapping holds the file, so both handles can close.
    // System fonts are not rewritten while in use.
    unsafe {
        let mapping = CreateFileMappingW(file.as_raw_handle() as isize, std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null());
        if mapping == 0 {
            return None;
        }
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        CloseHandle(mapping);
        if view.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(view, len))
    }
}

#[cfg(not(all(windows, target_pointer_width = "64")))]
fn map_file(path: &str) -> Option<&'static [u8]> {
    std::fs::read(path).ok().map(|bytes| &*Box::leak(bytes.into_boxed_slice()))
}

/// Fonts come from the system at run time (none are bundled): a Latin and a
/// Chinese sans, their bold cuts, a Chinese serif for lyrics and an italic
/// serif for the wordmark. Whatever is missing falls back to the next one.
pub fn setup(ctx: &egui::Context, lang: Lang) {
    set_fonts(ctx, lang);
    set_style(ctx);
}

/// Load the fonts for a language. Chinese, Japanese and Korean share many
/// characters but draw them differently, so the font of the language in
/// use comes first; the others follow so that a song title in another
/// script still shows.
pub fn set_fonts(ctx: &egui::Context, lang: Lang) {
    let mut fonts = fonts_for(lang);
    for hand in HANDS {
        add_hand(&mut fonts, lang, hand);
    }
    ctx.set_fonts(fonts);
}

/// The families for lyrics written in `hand`, as an interface in that
/// language would draw them. A font file is opened and held once, whichever
/// families use it.
fn add_hand(fonts: &mut FontDefinitions, interface: Lang, hand: Lang) {
    let theirs = if hand == interface { None } else { Some(fonts_for(hand)) };
    for (from, to) in [(FontFamily::Name("serif".into()), lyric_family(hand)), (FontFamily::Proportional, format!("words-{}", hand.code()))] {
        let list = match &theirs {
            None => fonts.families[&from].clone(),
            Some(theirs) => theirs.families[&from].iter().map(|name| {
                let data = &theirs.font_data[name];
                let same = |d: &FontData| d.font.as_ptr() == data.font.as_ptr() && d.index == data.index;
                if let Some((held, _)) = fonts.font_data.iter().find(|(_, d)| same(d)) { return held.clone(); }
                let name = format!("{}-{name}", hand.code());
                fonts.font_data.insert(name.clone(), data.clone());
                name
            }).collect(),
        };
        fonts.families.insert(FontFamily::Name(to.into()), list);
    }
}

fn fonts_for(lang: Lang) -> FontDefinitions {
    const W: &str = "C:\\Windows\\Fonts\\";
    let mut fonts = FontDefinitions::default();
    let defaults = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let add = |fonts: &mut FontDefinitions, name: &str, paths: &[&str]| -> Option<String> {
        let paths: Vec<String> = paths.iter().map(|p| if p.contains('/') { p.to_string() } else { format!("{W}{p}") }).collect();
        let (bytes, index) = read_first(&paths.iter().map(String::as_str).collect::<Vec<_>>())?;
        let mut data = FontData::from_static(bytes);
        data.index = index;
        fonts.font_data.insert(name.to_owned(), Arc::new(data));
        Some(name.to_owned())
    };
    // Regular, bold and serif faces per script; bare names are Windows fonts.
    // Faces are picked whose line metrics match Segoe UI, which sets the
    // Latin letters and digits: Yu Gothic's first face sits on a different
    // baseline, its "UI" faces (#1, #2) on the same one.
    let (own, own_bold, own_serif): (&[&str], &[&str], &[&str]) = match lang {
        // mingliub.ttc, which every Windows has, holds rare characters only;
        // the serif itself (mingliu.ttc) comes with Taiwan's and Hong Kong's.
        Lang::ZhHant => (&["msjh.ttc", "/System/Library/Fonts/PingFang.ttc"], &["msjhbd.ttc"], &["mingliu.ttc#1", "NotoSerifTC-VF.ttf", "NotoSerifHK-VF.ttf"]),
        Lang::Ja => (&["YuGothM.ttc#1", "meiryo.ttc#2", "msgothic.ttc#2", "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc"], &["YuGothB.ttc#2", "meiryob.ttc#2"], &["yumin.ttf", "msmincho.ttc"]),
        Lang::Ko => (&["malgun.ttf", "/System/Library/Fonts/AppleSDGothicNeo.ttc"], &["malgunbd.ttf"], &["batang.ttc"]),
        _ => (&[], &[], &[]),
    };
    let latin = add(&mut fonts, "latin", &["segoeui.ttf", "/System/Library/Fonts/SFNS.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]);
    let own = add(&mut fonts, "own", own);
    let cjk = add(
        &mut fonts,
        "cjk",
        &[
            "msyh.ttc",
            "Deng.ttf",
            "simhei.ttf",
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/STHeiti Medium.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        ],
    );
    // Hangul is in none of the above on Windows.
    let hangul = if lang == Lang::Ko { None } else { add(&mut fonts, "hangul", &["malgun.ttf"]) };
    let latin_bold = add(&mut fonts, "latin-bold", &["seguisb.ttf", "segoeuib.ttf"]);
    let own_bold = add(&mut fonts, "own-bold", own_bold);
    let cjk_bold = add(&mut fonts, "cjk-bold", &["msyhbd.ttc", "Dengb.ttf", "/System/Library/Fonts/STHeiti Medium.ttc"]);
    let own_serif = add(&mut fonts, "own-serif", own_serif);
    let serif = add(
        &mut fonts,
        "serif-cjk",
        &["STZHONGS.TTF", "NotoSerifSC-VF.ttf", "simsun.ttc", "/System/Library/Fonts/Supplemental/Songti.ttc", "/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc"],
    );
    // Lyrics are set in the serif. Without one of the language's own, its
    // sans comes first: the serifs above draw the Simplified shapes.
    let own_serif = own_serif.or_else(|| own.clone());
    // Rare characters, among them some of written Cantonese.
    let rare = if lang == Lang::ZhHant { add(&mut fonts, "rare", &["mingliub.ttc"]) } else { None };
    let italic = add(&mut fonts, "logo", &["georgiai.ttf", "timesi.ttf", "/System/Library/Fonts/Supplemental/Georgia Italic.ttf"]);

    let chain = |first: &[&Option<String>]| -> Vec<String> {
        let mut list: Vec<String> = first.iter().filter_map(|f| (*f).clone()).collect();
        for name in [&latin, &own, &cjk, &hangul, &rare].into_iter().flatten() {
            if !list.contains(name) {
                list.push(name.clone());
            }
        }
        list.extend(defaults.iter().cloned());
        list
    };
    fonts.families.insert(FontFamily::Proportional, chain(&[]));
    fonts.families.insert(FontFamily::Name("bold".into()), chain(&[&latin_bold, &own_bold, &cjk_bold]));
    // Latin text in the serif family (numbers, names) stays in the sans face
    // so that it matches the rest.
    fonts.families.insert(FontFamily::Name("serif".into()), chain(&[&own_serif, &serif]));
    fonts.families.insert(FontFamily::Name("logo".into()), chain(&[&italic, &own_serif, &serif]));
    if let Some(cjk) = own.as_ref().or(cjk.as_ref()) {
        fonts.families.entry(FontFamily::Monospace).or_default().insert(1, cjk.clone());
    }
    fonts
}

/// Whatever the family, a Traditional interface draws Chinese with a font
/// made for Traditional: lyrics (the serif) used to come out in Simplified
/// shapes, as the font named for them has no ordinary characters at all.
#[cfg(all(test, windows))]
#[test]
fn traditional_text_is_drawn_with_a_traditional_font() {
    let all = fonts_for(Lang::ZhHant);
    if !all.font_data.contains_key("own") {
        println!("no Traditional font on this computer");
        return;
    }
    let draws = |name: &str, c: char| {
        let mut one = FontDefinitions::empty();
        one.font_data.insert(name.into(), all.font_data[name].clone());
        one.families.insert(FontFamily::Proportional, vec![name.into()]);
        one.families.insert(FontFamily::Monospace, vec![name.into()]);
        egui::epaint::text::Fonts::new(1.0, 1024, one).has_glyph(&FontId::proportional(20.0), c)
    };
    for (family, list) in &all.families {
        for c in "說話著裡為妳啟晚".chars() {
            let first = list.iter().find(|name| draws(name, c)).unwrap_or_else(|| panic!("{family:?} has no {c}"));
            assert!(first.starts_with("own"), "{family:?} draws {c} with {first}: {list:?}");
        }
    }
}

fn set_style(ctx: &egui::Context) {

    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = Color32::from_rgb(5, 11, 26);
    visuals.window_fill = Color32::from_rgba_unmultiplied(14, 22, 46, 246);
    visuals.window_stroke = Stroke::new(1.0_f32, white(28));
    visuals.window_corner_radius = 22.0.into();
    visuals.window_shadow = Shadow { offset: [0, 18], blur: 48, spread: 0, color: Color32::from_black_alpha(120) };
    visuals.popup_shadow = visuals.window_shadow;
    visuals.menu_corner_radius = 14.0.into();
    visuals.extreme_bg_color = Color32::from_rgba_unmultiplied(6, 10, 24, 150);
    visuals.selection.bg_fill = alpha(ICE_DEEP, 0.45);
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.hyperlink_color = ICE;
    visuals.slider_trailing_fill = true;
    visuals.handle_shape = egui::style::HandleShape::Circle;
    let radius: egui::CornerRadius = 12.0.into();
    for (w, fill, text) in [
        (&mut visuals.widgets.noninteractive, white(10), DIM),
        (&mut visuals.widgets.inactive, white(22), TEXT),
        (&mut visuals.widgets.hovered, white(40), Color32::WHITE),
        (&mut visuals.widgets.active, white(56), Color32::WHITE),
        (&mut visuals.widgets.open, white(40), Color32::WHITE),
    ] {
        w.corner_radius = radius;
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0_f32, white(14));
        w.fg_stroke = Stroke::new(1.2_f32, text);
        w.expansion = 0.0;
    }
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, white(22));
    ctx.set_visuals(visuals);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(10.0, 9.0);
        style.spacing.button_padding = egui::vec2(14.0, 7.0);
        style.spacing.slider_rail_height = 4.0;
        style.spacing.interact_size.y = 30.0;
        style.spacing.window_margin = egui::Margin::same(20);
        style.interaction.tooltip_delay = 0.35;
        for (text_style, font) in style.text_styles.iter_mut() {
            font.size = match text_style {
                egui::TextStyle::Heading => 22.0,
                egui::TextStyle::Small => 12.0,
                _ => 14.0,
            };
        }
    });
}

/// A frosted card: soft shadow, a faint white veil and a hairline edge. The
/// backdrop behind it is already blurred, so no blur pass is needed.
pub fn glass(painter: &Painter, rect: Rect, radius: f32) {
    glass_tint(painter, rect, radius, white(20));
}

pub fn glass_tint(painter: &Painter, rect: Rect, radius: f32, fill: Color32) {
    painter.add(Shadow { offset: [0, 14], blur: 40, spread: 0, color: Color32::from_black_alpha(70) }.as_shape(rect, radius));
    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, white(34)), StrokeKind::Inside);
}

/// A solid panel whose colour runs from `top` to `bottom`. The same rounded
/// shape is drawn in thin horizontal bands, each cut to its band, so the
/// rounded edge stays as smooth as that of a plain rectangle.
pub fn slab(painter: &Painter, rect: Rect, radius: f32, top: Color32, bottom: Color32) {
    let bands = ((rect.height() / 5.0).ceil() as usize).clamp(2, 40);
    let clip = painter.clip_rect();
    let mix = |a: u8, b: u8, t: f32| lerp(a as f32, b as f32, t).round() as u8;
    for i in 0..bands {
        let y0 = if i == 0 { rect.top() - 2.0 } else { lerp(rect.top(), rect.bottom(), i as f32 / bands as f32) };
        let y1 = if i + 1 == bands { rect.bottom() + 2.0 } else { lerp(rect.top(), rect.bottom(), (i + 1) as f32 / bands as f32) };
        let band = Rect::from_min_max(egui::pos2(rect.left() - 2.0, y0), egui::pos2(rect.right() + 2.0, y1));
        let t = (i as f32 + 0.5) / bands as f32;
        let colour = Color32::from_rgb(mix(top.r(), bottom.r(), t), mix(top.g(), bottom.g(), t), mix(top.b(), bottom.b(), t));
        painter.with_clip_rect(band.intersect(clip)).rect_filled(rect, radius, colour);
    }
}

/// A recessed dark well (text boxes, tracks).
pub fn well(painter: &Painter, rect: Rect, radius: f32) {
    painter.rect_filled(rect, radius, Color32::from_rgba_unmultiplied(6, 10, 24, 105));
    painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, white(12)), StrokeKind::Inside);
}

struct Blob {
    x: f32,
    y: f32,
    sigma: f32,
    rgb: [f32; 3],
    strength: f32,
}

/// The atmosphere behind everything: a dark gradient with slowly drifting
/// blue, ice and peach glows and one that follows the pointer. Rendered at a
/// very low resolution and scaled up, which is what makes it soft.
#[derive(Default)]
pub struct Backdrop {
    glow: Option<TextureHandle>,
    grain: Option<TextureHandle>,
    pointer: Option<(f32, f32)>,
    /// Seconds of drift so far. Its own clock, so that after standing still
    /// (motion off, window behind another) it carries on from where it was
    /// instead of jumping.
    clock: f64,
    /// When the last frame was painted (egui's clock).
    last: Option<f64>,
    /// The pointer glow has not caught up with the pointer yet.
    settling: bool,
    /// What the glow texture was last made from; unchanged, it is kept.
    made: Option<[f32; 5]>,
}

impl Backdrop {
    /// Whether the pointer glow is still on its way to the pointer, and so
    /// wants frames at a smooth pace for a moment.
    pub fn settling(&self) -> bool {
        self.settling
    }

    /// `now` is egui's clock; the drift advances with it only while
    /// `drifting`. `dim` (0..=1) darkens it for the full-screen stage.
    pub fn paint(&mut self, ctx: &egui::Context, painter: &Painter, rect: Rect, now: f64, drifting: bool, pointer: Option<Pos2>, dim: f32) {
        const W: usize = 80;
        const H: usize = 52;
        let step = self.last.map_or(0.0, |last| (now - last).clamp(0.0, 0.25));
        self.last = Some(now);
        if drifting {
            self.clock += step;
        }
        let t = self.clock as f32;
        // Ease the pointer glow towards the pointer so it trails softly: by
        // time, not by frame, so it moves the same however often frames come.
        self.settling = false;
        if let Some(p) = pointer.filter(|p| rect.contains(*p)) {
            let target = ((p.x - rect.left()) / rect.width(), (p.y - rect.top()) / rect.height());
            let (x, y) = self.pointer.unwrap_or(target);
            let k = 1.0 - (-(step as f32) / 0.5).exp();
            let next = (lerp(x, target.0, k), lerp(y, target.1, k));
            self.settling = (next.0 - target.0).abs() + (next.1 - target.1).abs() > 0.002;
            self.pointer = Some(next);
        }
        let (px, py) = self.pointer.unwrap_or((0.6, 0.4));
        let aspect = rect.width() / rect.height().max(1.0);
        let made = [t, px, py, aspect, dim];
        if self.made == Some(made) {
            if let Some(glow) = &self.glow {
                painter.image(glow.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                self.paint_grain(ctx, painter, rect);
                return;
            }
        }
        self.made = Some(made);
        let blobs = [
            Blob { x: 0.10 + 0.04 * (t * 0.11).sin(), y: 0.06 + 0.05 * (t * 0.09).cos(), sigma: 0.34, rgb: [46.0, 111.0, 208.0], strength: 0.62 },
            Blob { x: 0.94 + 0.04 * (t * 0.08).cos(), y: 0.98 + 0.05 * (t * 0.10).sin(), sigma: 0.36, rgb: [255.0, 158.0, 138.0], strength: 0.30 },
            Blob { x: 0.56 + 0.06 * (t * 0.07).sin(), y: 0.42 + 0.05 * (t * 0.06).cos(), sigma: 0.30, rgb: [143.0, 211.0, 244.0], strength: 0.13 },
            Blob { x: px, y: py, sigma: 0.16, rgb: [189.0, 230.0, 247.0], strength: 0.11 },
        ];
        let level = 1.0 - 0.5 * dim;
        let mut pixels = Vec::with_capacity(W * H);
        for row in 0..H {
            let v = (row as f32 + 0.5) / H as f32;
            for col in 0..W {
                let u = (col as f32 + 0.5) / W as f32;
                let mut rgb = [lerp(4.0, 9.0, v), lerp(9.0, 20.0, v), lerp(24.0, 44.0, v)];
                for b in &blobs {
                    let (dx, dy) = ((u - b.x) * aspect * 0.62, v - b.y);
                    let g = (-(dx * dx + dy * dy) / (2.0 * b.sigma * b.sigma)).exp() * b.strength;
                    for c in 0..3 {
                        rgb[c] += b.rgb[c] * g;
                    }
                }
                pixels.push(Color32::from_rgb((rgb[0] * level).min(255.0) as u8, (rgb[1] * level).min(255.0) as u8, (rgb[2] * level).min(255.0) as u8));
            }
        }
        let mut image = ColorImage::new([W, H], Color32::BLACK);
        image.pixels = pixels;
        match &mut self.glow {
            Some(texture) => texture.set(image, TextureOptions::LINEAR),
            None => self.glow = Some(ctx.load_texture("backdrop", image, TextureOptions::LINEAR)),
        }
        let unit = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        painter.image(self.glow.as_ref().unwrap().id(), rect, unit, Color32::WHITE);
        self.paint_grain(ctx, painter, rect);
    }

    /// Fine additive grain hides banding in the dark gradient.
    fn paint_grain(&mut self, ctx: &egui::Context, painter: &Painter, rect: Rect) {
        let grain = self.grain.get_or_insert_with(|| {
            const N: usize = 128;
            let mut seed = 0x2545_F491u32;
            let mut image = ColorImage::new([N, N], Color32::BLACK);
            for p in image.pixels.iter_mut() {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let n = ((seed >> 24) % 9) as u8;
                *p = Color32::from_rgba_premultiplied(n, n, n, 0);
            }
            let options = TextureOptions { magnification: TextureFilter::Nearest, minification: TextureFilter::Nearest, wrap_mode: TextureWrapMode::Repeat, mipmap_mode: None };
            ctx.load_texture("grain", image, options)
        });
        let tiles = Rect::from_min_max(Pos2::ZERO, Pos2::new(rect.width() / 128.0, rect.height() / 128.0));
        painter.image(grain.id(), rect, tiles, Color32::WHITE);
    }
}

#[cfg(test)]
mod song_fonts {
    use super::*;

    #[test]
    fn lyrics_are_drawn_as_their_language_writes_them() {
        for (text, hand) in [
            ("今日の海に骨まで沁みる風", Some(Lang::Ja)), ("오늘의 바다에 바람이 분다", Some(Lang::Ko)),
            ("今天的海风吹进骨头里", Some(Lang::ZhHans)), ("今天的海風吹進骨頭裡", Some(Lang::ZhHant)),
            ("The wind of the sea today", None), ("Der Wind über dem Meer", None),
        ] {
            assert_eq!(hand_of(text), hand, "{text}");
        }
        // Under any interface a song's words get the fonts, in the order,
        // that an interface in the song's language would give them.
        let files = |fonts: &FontDefinitions, family: &str, plain: bool| -> Vec<(usize, u32)> {
            let family = if plain { FontFamily::Proportional } else { FontFamily::Name(family.into()) };
            fonts.families[&family].iter().map(|name| (fonts.font_data[name].font.as_ptr() as usize, fonts.font_data[name].index)).collect()
        };
        for interface in Lang::ALL {
            let mut fonts = fonts_for(interface);
            let held = fonts.font_data.len();
            for hand in HANDS { add_hand(&mut fonts, interface, hand); }
            for hand in HANDS {
                let own = fonts_for(hand);
                assert_eq!(files(&fonts, &lyric_family(hand), false), files(&own, "serif", false), "{interface:?} {hand:?}");
                assert_eq!(files(&fonts, &format!("words-{}", hand.code()), false), files(&own, "", true), "{interface:?} {hand:?}");
            }
            // The same file is not kept twice.
            let mut all: Vec<_> = fonts.font_data.values().map(|d| (d.font.as_ptr() as usize, d.index)).collect();
            let entries = all.len();
            all.sort();
            all.dedup();
            assert!(entries - all.len() <= held, "{entries} fonts, {} different", all.len());
        }
    }
}
