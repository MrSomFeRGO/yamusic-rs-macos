//! Классический интерфейс: размытые шапки, высоты рядов сетки, подписи списков.

pub(super) mod dialogs;
pub(super) mod radio;

use std::cell::OnceCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel};
use yamusic_core::api::landing::LCard;
use yamusic_core::api::{pic, Album, Artist, Card, Collection, Playlist, Track};
use yamusic_core::data::net_store::ListData;
use yamusic_core::fmt::tracks_word;
use yamusic_core::player::{Cmd, ListKind, Source};

use super::{covers, pages, with_ctx, App, CardItem, Ctx, MenuEntry, Page};

/// Сторона размытой картинки: растянутая на всю шапку она всё равно без деталей.
const BLUR_SIDE: u32 = 96;
/// Размытие 50 на шапке шириной около 1350 в пикселях уменьшенной картинки.
const BLUR_RADIUS: usize = 3;

const FONT_FAMILY: &str = if cfg!(target_os = "macos") { "Helvetica Neue" } else { "Segoe UI" };

thread_local! {
    static FONTS: [OnceCell<Option<skia_safe::Font>>; 2] = const { [OnceCell::new(), OnceCell::new()] };
}

pub(in crate::gui) fn text_width(text: &str, bold: bool) -> f32 {
    FONTS.with(|f| {
        let font = f[bold as usize].get_or_init(|| {
            let face = skia_safe::FontMgr::new().match_family_style(FONT_FAMILY, skia_safe::FontStyle::new(
                if bold { skia_safe::font_style::Weight::SEMI_BOLD } else { skia_safe::font_style::Weight::NORMAL },
                skia_safe::font_style::Width::NORMAL,
                skia_safe::font_style::Slant::Upright,
            ))?;
            Some(skia_safe::Font::from_typeface(face, 14.0))
        });
        match font {
            Some(font) => font.measure_str(text, None).0,
            None => text.chars().count() as f32 * 8.0,
        }
    })
}

/// Сколько строк, одна или две, займёт название карточки.
fn title_lines(title: &str, width: f32) -> usize {
    if text_width(title, true) <= width { 1 } else { 2 }
}

/// Сколько строк займёт текст с переносом по словам, не больше `most`.
fn wrapped_lines(text: &str, width: f32, most: usize) -> usize {
    let space = text_width(" ", false);
    let mut lines = 0;
    for part in text.lines() {
        let mut x = 0.0;
        lines += 1;
        for word in part.split_whitespace() {
            let w = text_width(word, false);
            if x > 0.0 && x + w > width {
                lines += 1;
                x = 0.0;
            }
            x += w + space;
        }
    }
    lines.clamp(1, most)
}

fn feed_card_height(c: &LCard, width: f32) -> f32 {
    let described: usize = c.extra.parse().unwrap_or(0);
    let mut h = 8.8 + 20.0 * title_lines(&c.title, width) as f32;
    if !c.subtitle.is_empty() {
        h += if described > 2 { 0.0 } else { 2.4 } + 18.8 * wrapped_lines(&c.subtitle, width, described.max(1)) as f32;
    }
    if !c.sub2.is_empty() {
        h += match described {
            0 => 18.4,
            3 => 27.2,
            _ => 21.6,
        };
    }
    h
}

/// Три прохода усреднения по строкам и столбцам — почти гауссово размытие.
fn blur(px: &mut Vec<[f32; 3]>, side: usize) {
    let mut out = px.clone();
    for _ in 0..3 {
        for step in [1, side] {
            for line in 0..side {
                let at = |i: usize| if step == 1 { line * side + i } else { i * side + line };
                for i in 0..side {
                    let mut sum = [0.0; 3];
                    for k in 0..=2 * BLUR_RADIUS {
                        let j = (i + k).saturating_sub(BLUR_RADIUS).min(side - 1);
                        for (s, v) in sum.iter_mut().zip(px[at(j)]) {
                            *s += v;
                        }
                    }
                    out[at(i)] = sum.map(|s| s / (2 * BLUR_RADIUS + 1) as f32);
                }
            }
            std::mem::swap(px, &mut out);
        }
    }
}

fn blurred(image: &Image) -> Image {
    let Some(src) = image.to_rgba8() else { return Image::default() };
    let (w, h) = (src.width(), src.height());
    if w == 0 || h == 0 {
        return Image::default();
    }
    let Some(full) = image::RgbaImage::from_raw(w, h, src.as_bytes().to_vec()) else { return Image::default() };
    let small = image::imageops::resize(&full, BLUR_SIDE, BLUR_SIDE, image::imageops::FilterType::Triangle);
    let mut px: Vec<[f32; 3]> = small.pixels().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect();
    blur(&mut px, BLUR_SIDE as usize);
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(BLUR_SIDE, BLUR_SIDE);
    for (o, p) in out.make_mut_slice().iter_mut().zip(px) {
        *o = Rgba8Pixel { r: p[0] as u8, g: p[1] as u8, b: p[2] as u8, a: 255 };
    }
    Image::from_rgba8(out)
}

/// Подпись числа треков и длительности: «100 треков  ·  4 ч. 33 мин.».
pub(in crate::gui) fn tracks_total(tracks: &[Track]) -> String {
    let count = tracks_word(tracks.len() as u64);
    let min = tracks.iter().map(|t| t.duration_ms).sum::<u64>() / 60_000;
    match (min / 60, min % 60) {
        (0, m) => format!("{count}  ·  {m} мин."),
        (h, m) => format!("{count}  ·  {h} ч. {m} мин."),
    }
}

/// Подпись шапки плейлиста: «100 треков  ·  4 ч. 33 мин.», у «Мне нравится» без времени.
pub(in crate::gui) fn list_total(l: &ListData) -> String {
    if l.kind == ListKind::Likes {
        return tracks_word(l.tracks.len() as u64);
    }
    tracks_total(&l.tracks)
}

impl Ctx {
    fn grid_titles(&self, kind: &str) -> Vec<String> {
        let st = self.st.borrow();
        match kind {
            "albums" => st.collection.albums.iter().map(|a| a.title.clone()).collect(),
            "playlists" => st.collection.playlists.iter().map(|p| p.title.clone()).collect(),
            key => st.browse.cards.get(key).map(|c| c.iter().map(|c| c.title.clone()).collect()).unwrap_or_default(),
        }
    }

    /// Верх каждого ряда сетки и низ последнего. Высоту задают название в одну-две строки и подписи.
    fn grid_rows(&self, kind: &str, cols: usize, card: f32, count: usize) -> Vec<f32> {
        let below = match kind {
            "albums" | "my-artists" => 46.0,
            "playlists" if self.st.borrow().collection.playlists.iter().any(|p| !p.description.is_empty()) => 46.0,
            _ => 28.0,
        };
        let titles = self.grid_titles(kind);
        let mut y = 0.0;
        let mut out = vec![0.0];
        for row in 0..count.div_ceil(cols.max(1)) {
            let lines = titles.iter().skip(row * cols).take(cols).map(|t| title_lines(t, card)).max().unwrap_or(1);
            y += card + 8.0 + 20.0 * lines as f32 + below + 20.0;
            out.push(y);
        }
        out
    }

    pub(in crate::gui) fn shuffle_header(self: &Rc<Self>) {
        if !self.ui().global::<App>().get_list_source() && !self.player.state().shuffle {
            self.player.send(Cmd::Shuffle(true));
        }
        self.play_header();
    }
}

impl Ctx {
    fn refresh_page(self: &Rc<Self>) {
        let page = self.ui().global::<App>().get_page();
        if page == Page::Artists {
            return self.refresh_my_artists();
        }
        let (net, key) = {
            let st = self.st.borrow();
            let key = match page {
                Page::List => st.list.key.clone(),
                Page::Artist => st.artist.key.clone(),
                Page::Collection => Some("collection".to_string()),
                _ => st.browse.landing_key.clone(),
            };
            (st.net.clone(), key)
        };
        if let (Some(net), Some(key)) = (net, key) {
            net.refresh(&key);
        }
    }

    fn dismiss_suggest(&self) {
        self.st.borrow_mut().search.timer = None;
        let ui = self.ui();
        ui.global::<App>().set_suggest_open(false);
    }

    fn search_typed(self: &Rc<Self>, text: String) {
        if text.trim().is_empty() {
            self.dismiss_suggest();
            if self.ui().global::<App>().get_page() == Page::Search {
                self.search_now(String::new());
            }
            return;
        }
        let t = Timer::default();
        t.start(TimerMode::SingleShot, Duration::from_millis(250), move || with_ctx(|c| c.load_suggest(text.clone())));
        self.st.borrow_mut().search.timer = Some(t);
    }

    fn load_suggest(&self, text: String) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let generation = crate::gui::session();
        std::thread::spawn(move || {
            let Ok((best, texts)) = net.api.search_suggest(text.trim()) else { return };
            let _ = slint::invoke_from_event_loop(move || crate::gui::with_session(generation, |c| c.show_suggest(&text, best, texts)));
        });
    }

    fn show_suggest(self: &Rc<Self>, text: &str, best: Option<Card>, texts: Vec<String>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        if app.get_search_text() != text || self.st.borrow().search.timer.is_none() {
            return;
        }
        let item = best.as_ref().map(|b| CardItem { title: b.title.clone().into(), subtitle: b.subtitle.clone().into(), round: b.round, ..Default::default() });
        app.set_suggest_best(item.unwrap_or_default());
        app.set_suggest_texts(ModelRc::from(Rc::new(VecModel::from(texts.into_iter().map(SharedString::from).collect::<Vec<_>>()))));
        app.set_suggest_open(true);
        if let Some(uri) = best.as_ref().and_then(|b| b.covers.first()) {
            let (size, weak, title) = (self.size_for(40.0), self.ui.clone(), app.get_suggest_best().title);
            self.images.get(&pic(uri, size), size, move |img| {
                let Some(ui) = weak.upgrade() else { return };
                let mut item = ui.global::<App>().get_suggest_best();
                if item.title == title {
                    item.cover = img.clone();
                    ui.global::<App>().set_suggest_best(item);
                }
            });
        }
        self.st.borrow_mut().browse.cards.insert("suggest".into(), best.into_iter().collect());
    }

    fn search_submit(self: &Rc<Self>, text: String) {
        self.dismiss_suggest();
        if text.trim().is_empty() {
            return;
        }
        if self.ui().global::<App>().get_page() != Page::Search {
            self.navigate(Page::Search, None, true);
        }
        self.search_now(text);
    }

    fn artist_wave(self: &Rc<Self>) {
        let Some((id, name)) = self.current_artist() else { return };
        self.player.send(Cmd::Wave(Source::Seed { station: format!("artist:{id}"), header: "Моя волна по исполнителю".into(), title: name }));
        self.start();
    }
}

pub(in crate::gui) fn register(app: &App) {
    app.on_feed_height(|block, card, _| card + pages::landing::feed_cards(block).iter().map(|c| feed_card_height(c, card)).fold(0.0, f32::max));
    app.on_refresh_page(|| with_ctx(|c| c.refresh_page()));
    app.on_search_typed(|text| with_ctx(|c| c.search_typed(text.to_string())));
    app.on_search_submit(|text| with_ctx(|c| c.search_submit(text.to_string())));
    app.on_search_dismiss(|| with_ctx(|c| c.dismiss_suggest()));
    app.on_open_best(|| {
        with_ctx(|c| {
            c.dismiss_suggest();
            c.open_card("suggest", 0);
        })
    });
    app.on_artist_wave(|| with_ctx(|c| c.artist_wave()));
    app.on_like_queue(|i| {
        with_ctx(|c| {
            if let Some(t) = c.row_track("queue", i.max(0) as usize) {
                c.like(t);
            }
        })
    });
    app.on_blurred(|image| blurred(&image));
    app.on_open_sort_menu(|kind, x, y| with_ctx(|c| c.open_sort_menu(&kind, x, y)));
    app.on_shuffle_header(|| with_ctx(|c| c.shuffle_header()));
    app.on_grid_rows(|kind, cols, card, count| {
        let mut rows = vec![0.0];
        with_ctx(|c| rows = c.grid_rows(&kind, cols.max(1) as usize, card, count.max(0) as usize));
        ModelRc::from(Rc::new(VecModel::from(rows)))
    });
}

/// Пункты меню трека 4.54 в его порядке; у остальных меню порядок прежний.
const TRACK_MENU: [&str; 13] =
    ["like", "download", "vibe", "playlist", "album", "podcast", "artist", "artists", "lyrics", "share", "dislike", "unlike", "remove"];
/// Пункты, которых в 4.54 нет или которые вынесены кнопками в шапку страницы.
const ABSENT: [&str; 10] =
    ["trailer", "info", "complain", "list-trailer", "list-pin", "list-like", "list-next", "list-last", "list-download", "artist-vibe"];

/// Откуда открыли меню трека.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::gui) enum Place {
    Row,
    Player,
}

/// Меню трека: у плеера лайк и дизлайк стоят кнопками рядом, удаление — последними пунктами.
pub(in crate::gui) fn track_menu(items: &mut Vec<MenuEntry>, t: &Track, place: Place, liked: bool, removable: bool) {
    if place == Place::Player {
        items.retain(|m| m.id != "dislike" && (liked || m.id != "like"));
    }
    let mut entry = |id: &str, text: &str, from: &str| {
        let Some(base) = items.iter().find(|m| m.id == from).cloned() else { return };
        items.push(MenuEntry { id: id.into(), text: crate::i18n::tr(text).into(), ..base });
    };
    if liked {
        entry("unlike", "Удалить из фонотеки", "like");
    }
    if removable {
        entry("remove", "Удалить из плейлиста", "share");
    }
    if t.is_episode() {
        entry("podcast", "Перейти к подкасту", "album");
    }
    items.retain(|m| !(liked && m.id == "like") && !(t.is_episode() && m.id == "album"));
    for m in items.iter_mut().filter(|m| m.id == "remove" || m.id == "playlist") {
        m.submenu = false;
    }
}

pub(in crate::gui) fn menu(mut items: Vec<MenuEntry>) -> Vec<MenuEntry> {
    items.retain(|m| !ABSENT.contains(&m.id.as_str()));
    if items.iter().any(|m| m.id == "playlist") {
        items.retain(|m| !["next", "last", "queue"].contains(&m.id.as_str()));
        items.sort_by_key(|m| TRACK_MENU.iter().position(|id| m.id == id).unwrap_or(TRACK_MENU.len()));
    }
    for m in &mut items {
        let text = match m.id.as_str() {
            "vibe" => "Поток по треку",
            "list-vibe" if m.text == crate::i18n::tr("Моя волна по альбому") => "Поток по альбому",
            "list-vibe" | "chart-vibe" => "Поток по плейлисту",
            "list-rename" => "Переименовать",
            "list-delete" => "Удалить",
            "list-playlist" | "chart-playlist" => {
                m.submenu = false;
                continue;
            }
            _ => continue,
        };
        m.text = crate::i18n::tr(text).into();
    }
    items
}

pub(in crate::gui) fn artist_lines(a: &Artist) -> [String; 2] {
    [if a.tracks > 0 { tracks_word(a.tracks) } else { String::new() }, yamusic_core::api::genre_names(&a.genres)]
}

pub(in crate::gui) fn playlist_lines(p: &Playlist) -> [String; 2] {
    [p.description.clone(), if p.track_count > 0 { tracks_word(p.track_count) } else { String::new() }]
}

pub(in crate::gui) fn m_ss(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

pub(in crate::gui) fn tracks_or_none(n: u64) -> String {
    if n > 0 { tracks_word(n) } else { "Нет треков".into() }
}

impl Ctx {
    /// «Мне нравится» первой карточкой плейлистов.
    pub(in crate::gui) fn classic_likes(&self, c: &Collection) -> (Playlist, (CardItem, Vec<covers::Cover<CardItem>>)) {
        let uid = self.st.borrow().uid.clone();
        let item = CardItem {
            title: crate::i18n::tr("Мне нравится").into(),
            line2: tracks_word(c.likes_count).into(),
            ..Default::default()
        };
        let cover = self.cover(c.likes_cover.as_deref(), 186.0, |r: &mut CardItem, img| r.cover = img);
        let likes = Playlist { uid, kind: "3".into(), title: item.title.to_string(), track_count: c.likes_count, ..Default::default() };
        (likes, (item, cover.into_iter().collect()))
    }
}

impl Ctx {
    fn open_sort_menu(&self, kind: &str, x: f32, y: f32) {
        let sort = self.st.borrow().classic.sort.get(kind).cloned().unwrap_or_default();
        let entry = |id: &str, text: &str| {
            let mut m = self.menu_entry(&format!("classic-sort:{kind}:{id}"), text, Image::default(), false);
            m.checked = sort == id;
            m
        };
        let mut items = vec![entry("", "По дате добавления"), entry("title", "По названию")];
        if kind == "albums" {
            items.push(entry("artist", "По исполнителю"));
        }
        self.show_menu(items, x, y, true);
    }

    /// Пункт «сортировка» вида `albums:title`.
    pub(in crate::gui) fn classic_sort(self: &Rc<Self>, arg: &str) {
        let Some((kind, sort)) = arg.split_once(':') else { return };
        self.st.borrow_mut().classic.sort.insert(kind.to_string(), sort.to_string());
        if kind == "albums" { self.show_album_tab() } else { self.refresh_my_artists() }
    }

    pub(in crate::gui) fn sort_albums(&self, albums: &mut [Album]) {
        match self.st.borrow().classic.sort.get("albums").map(String::as_str) {
            Some("title") => albums.sort_by_key(|a| a.title.to_lowercase()),
            Some("artist") => albums.sort_by_key(|a| a.artists.to_lowercase()),
            _ => {}
        }
    }

    /// Любимые исполнители: сердце в шапке исполнителя и их порядок.
    pub(in crate::gui) fn classic_artists(&self, list: &mut [Artist]) {
        self.st.borrow_mut().artist.liked.extend(list.iter().map(|a| a.id.clone()));
        if self.st.borrow().classic.sort.get("artists").is_some_and(|s| s == "title") {
            list.sort_by_key(|a| a.name.to_lowercase());
        }
    }
}
