//! «Для вас и Тренды», «Концерты», «Книги и подкасты» и чарт: блоки из скелета
//! складываются в одну модель, каждый блок заполняется, когда приходят его данные.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use yamusic_core::api::{Card, Playlist, Track};
use yamusic_core::api::landing::{block_entities, parse_block, BlockDef, LBlock as Block, LCard as Card2};
use yamusic_core::data::net_store::Data;
use yamusic_core::fmt::group_digits;
use yamusic_core::player::{Cmd, ListKind, Source};

use crate::platform::sys;

use crate::gui::{classic, playlist_cards, with_ctx, App, Icons, ChartRow, Ctx, LBlock, LCard, LTab, Page};
use crate::gui::covers::CoverModel;
use crate::gui::player_ui::rgb;
use super::super::covers::Cover;

#[derive(Default)]
struct LandingState {
    page: Option<Page>,
    skeleton: Option<Arc<Data>>,
    tab: HashMap<String, usize>,
    defs: Vec<BlockDef>,
    shown: Vec<Option<Arc<Data>>>,
    /// Карточки и треки, которые сейчас на экране, — по ним открываются клики.
    cards: Vec<Vec<Card2>>,
    tracks: Vec<Vec<Track>>,
    /// Выбранная вкладка внутри блока («топ / по жанру»), по id блока.
    sub: HashMap<String, usize>,
    model: Option<Rc<VecModel<LBlock>>>,
    chart_shown: Option<Arc<Data>>,
    chart_tracks: Vec<Track>,
    chart_playlist: Option<Playlist>,
}

/// Чарт, если сервер не прислал плейлист.
const CHART_ID: &str = "414787002:1076";

thread_local! {
    static LS: RefCell<LandingState> = RefCell::new(LandingState::default());
}

const FEED: &str = "/concerts/feed";
/// Жёлтое пятно под датой концерта (ConcertImage_dateBackground).
const DATE_BG: &str = "avatars.mds.yandex.net/get-music-misc/28052/img.69aab8c335547735b2df1c54/%%";

fn color(c: Option<[u8; 3]>) -> Color {
    c.map(rgb).unwrap_or(Color::from_argb_u8(0, 0, 0, 0))
}

/// Карточные блоки, которые рисуются одной лентой.
fn view_kind(kind: &str) -> &str {
    match kind {
        "RECOMMENDED_PLAYLISTS" | "NEW_PLAYLISTS" | "EDITORIAL_COMPILATION" | "NON_MUSIC_EDITORIAL_COMPILATION" | "PERSONAL_PLAYLISTS"
        | "EDITORIAL_ARTISTS" | "PERSONAL_ARTISTS" | "EDITORIAL_ALBUMS" | "NON_MUSIC_CATALOG" | "NON_MUSIC_CATEGORY" => "CARDS",
        "PODCASTS_CHART_ALBUMS" => "CHART_ALBUMS",
        // Лендинги жанров и подборок: у оригинала те же ленты карточек (модуль 84266 в 5772-…js).
        "META_TAG_PLAYLISTS" | "META_TAG_POPULAR_PLAYLISTS" | "META_TAG_NEW_ALBUMS" | "META_TAG_POPULAR_ARTISTS" => "CARDS",
        "EDITORIAL_WAVES" | "META_TAG_WAVE" => "WAVES",
        k => k,
    }
}

fn is_empty(b: &Block) -> bool {
    b.cards.is_empty() && b.tracks.is_empty() && b.banner.is_none() && b.tabs.iter().all(|t| t.2.is_empty())
}

/// Скрытые блоки для строки в настройках. Пусто — строка не показывается.
pub(in crate::gui) fn hidden_titles(cfg: &yamusic_core::config::Config) -> String {
    cfg.hidden_blocks.iter().map(|h| h.title.as_str()).collect::<Vec<_>>().join(", ")
}

/// Обложка карточки на открытом лендинге — для тоста подписки с карточки.
pub(in crate::gui) fn card_cover(target: &str) -> Option<String> {
    LS.with(|l| l.borrow().cards.iter().flatten().find(|c| c.target == target).and_then(|c| c.covers.first().cloned()))
}

/// Карточки блока `block`, которые сейчас на экране.
pub(in crate::gui) fn feed_cards(block: i32) -> Vec<Card2> {
    LS.with(|l| l.borrow().cards.get(block.max(0) as usize).cloned()).unwrap_or_default()
}

/// У afisha другие размеры картинок: только 100, 200 и 400.
fn afisha_size(px: u32) -> u32 {
    [100, 200, 400].into_iter().find(|&s| s >= px).unwrap_or(400)
}

/// Ключ чарта не зависит от последнего открытого списка.
fn chart_target(p: Option<&Playlist>) -> String {
    p.map_or_else(|| format!("playlist:{CHART_ID}"), |p| yamusic_core::api::target::playlist(&p.uid, &p.kind))
}

/// Карточка блока лендинга для сетки «Смотреть всё».
fn grid_card(c: Card2) -> Card {
    Card { title: c.title, subtitle: c.subtitle, year: c.sub2, likes: c.likes, covers: c.covers, round: c.round, explicit: c.explicit, target: c.target, kind: c.kind, lines: Default::default() }
}

impl Ctx {
    fn landing_key(def: &BlockDef) -> Option<String> {
        def.uri.as_ref().map(|u| format!("lblock:{}|{}", def.kind, u))
    }

    /// Выбранная вкладка помнится по странице, у лендингов по скелету — по id скелета.
    fn landing_tab_key(&self, page: Page) -> String {
        match page {
            Page::Landing => format!("landing:{}", self.st.borrow().browse.landing_key.clone().unwrap_or_default()),
            p => format!("{p:?}"),
        }
    }

    /// Блоки текущей вкладки: «шапка» скелета, полоса вкладок, блоки вкладки.
    fn landing_defs(&self, page: Page, sk: Option<&yamusic_core::api::landing::Skeleton>) -> Vec<BlockDef> {
        let def = |kind: &str, title: &str, uri: Option<&str>| BlockDef {
            id: kind.to_string(),
            kind: kind.to_string(),
            title: title.to_string(),
            desc: String::new(),
            uri: uri.map(String::from),
            more: false,
            more_target: None,
            text: String::new(),
            lines: 0,
        };
        if page == Page::Concerts {
            return vec![def("CONCERTS_BIG", "Топ для вас", Some(FEED)), def("CONCERTS_GRID", "Концерты для вас", Some(FEED))];
        }
        let Some(sk) = sk else { return Vec::new() };
        let key = self.landing_tab_key(page);
        let st = self.st.borrow();
        let shown = |d: &&BlockDef| !st.cfg.hidden_blocks.iter().any(|h| h.id == d.id);
        let mut out: Vec<BlockDef> = sk.head.iter().filter(shown).cloned().collect();
        if !sk.tabs.is_empty() {
            let sel = LS.with(|l| l.borrow().tab.get(&key).copied()).unwrap_or(sk.selected).min(sk.tabs.len() - 1);
            // Одна вкладка («Эпохи», «Зимнее») — полосы вкладок нет, как у оригинала.
            if sk.tabs.len() > 1 {
                out.push(def("TABS", "", None));
            }
            out.extend(sk.tabs[sel].blocks.iter().filter(shown).cloned());
        }
        out
    }

    fn landing_hide(self: &Rc<Self>, b: usize) {
        let Some(def) = LS.with(|l| l.borrow().defs.get(b).cloned()) else { return };
        let ui = self.ui();
        let app = ui.global::<App>();
        let Some(row) = app.get_landing_blocks().row_data(b).filter(|r| r.can_hide) else { return };
        {
            let mut st = self.st.borrow_mut();
            if !st.cfg.hidden_blocks.iter().any(|h| h.id == def.id) {
                st.cfg.hidden_blocks.push(yamusic_core::config::HiddenBlock { id: def.id.clone(), title: row.title.to_string() });
            }
            st.cfg.save();
            app.set_hidden_blocks(hidden_titles(&st.cfg).into());
        }
        app.set_landing_hover(-1);
        self.refresh_landing();
        self.toast(format!("Блок «{}» скрыт. Вернуть его можно в настройках", row.title));
    }

    pub(in crate::gui) fn refresh_landing(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let page = app.get_page();
        let Some(net) = self.st.borrow().net.clone() else { return };
        let landing_key = self.st.borrow().browse.landing_key.clone().unwrap_or_default();
        let (title, skel) = match page {
            Page::Trends if app.get_classic() => ("Главное", Some("classic-main")),
            Page::Nonmusic if app.get_classic() => ("Подкасты и книги", Some("classic-books")),
            Page::Trends => ("Для вас и Тренды", Some("main")),
            Page::Nonmusic => ("Книги и подкасты", Some("non_music")),
            Page::Concerts => ("Концерты", None),
            // Заголовок лендинга по ссылке — title скелета, он ставится, когда скелет придёт.
            Page::Landing => ("", Some(landing_key.as_str())),
            _ => return,
        };
        if page != Page::Landing {
            app.set_landing_title(crate::i18n::tr(title).into());
        }
        // Кнопка «назад» у лендинга, открытого по ссылке (LandingPage оригинала: не корневой скелет и есть история).
        app.set_landing_back(page == Page::Landing);
        if page == Page::Concerts && app.get_concert_date_bg().size().width == 0 {
            let size = self.size_for(94.0);
            let w = self.ui.clone();
            self.images.get(&yamusic_core::api::pic(DATE_BG, size), size, move |img| {
                if let Some(ui) = w.upgrade() {
                    ui.global::<App>().set_concert_date_bg(img.clone());
                }
            });
        }
        app.set_landing_location(page == Page::Concerts);

        let sk_data = match skel {
            Some(id) => match net.get(&format!("skeleton:{id}")) {
                None => {
                    app.set_landing_loading(true);
                    return;
                }
                Some(Err(e)) => {
                    app.set_landing_loading(false);
                    self.toast(format!("Не удалось загрузить страницу: {e}"));
                    return;
                }
                Some(Ok(d)) => Some(d),
            },
            None => None,
        };
        app.set_landing_loading(false);
        let sk = sk_data.as_deref().and_then(|d| match d {
            Data::Skeleton(s) => Some(s),
            _ => None,
        });
        if let Some(sk) = sk.filter(|_| page == Page::Landing) {
            app.set_landing_title(sk.title.as_str().into());
        }

        // Новая страница, новый скелет или другая вкладка — модель собирается заново.
        let defs = self.landing_defs(page, sk);
        let same = LS.with(|l| {
            let l = l.borrow();
            l.page == Some(page)
                && l.model.is_some()
                && match (&l.skeleton, &sk_data) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
                && l.defs.iter().map(|d| &d.id).eq(defs.iter().map(|d| &d.id))
        });
        if !same {
            if let Some(sk) = sk.filter(|sk| sk.tabs.len() > 1) {
                let key = self.landing_tab_key(page);
                let sel = LS.with(|l| l.borrow().tab.get(&key).copied()).unwrap_or(sk.selected).min(sk.tabs.len().saturating_sub(1));
                let tabs: Vec<LTab> = sk.tabs.iter().map(|t| LTab { title: crate::i18n::tr(&t.title).into(), subtitle: t.subtitle.clone().into(), ..Default::default() }).collect();
                let tabs_model = Rc::new(VecModel::from(tabs));
                for (i, t) in sk.tabs.iter().enumerate() {
                    self.load_cover(&tabs_model, i, t.covers.first().map(|s| s.as_str()), 36.0, |r, img| r.cover = img);
                    self.load_cover(&tabs_model, i, t.covers.get(1).map(|s| s.as_str()), 36.0, |r, img| r.cover2 = img);
                }
                app.set_landing_tabs(ModelRc::from(tabs_model));
                app.set_landing_tab(sel as i32);
            } else {
                app.set_landing_tabs(ModelRc::default());
            }
            let rows: Vec<LBlock> = defs
                .iter()
                .map(|d| match d.kind.as_str() {
                    // Описание жанра приходит в самом скелете, без запроса.
                    "OVERVIEW" if !d.text.is_empty() => LBlock {
                        kind: "OVERVIEW".into(),
                        title: d.title.clone().into(),
                        desc: d.text.clone().into(),
                        lines: d.lines as i32,
                        ready: true,
                        ..Default::default()
                    },
                    "TABS" => LBlock { kind: "TABS".into(), ..Default::default() },
                    _ => LBlock { kind: if d.uri.is_some() { "LOADING".into() } else { SharedString::new() }, ..Default::default() },
                })
                .collect();
            let model = Rc::new(VecModel::from(rows));
            app.set_landing_blocks(ModelRc::from(model.clone()));
            LS.with(|l| {
                let mut l = l.borrow_mut();
                l.page = Some(page);
                l.skeleton = sk_data.clone();
                l.shown = vec![None; defs.len()];
                l.cards = vec![Vec::new(); defs.len()];
                l.tracks = vec![Vec::new(); defs.len()];
                l.defs = defs.clone();
                l.model = Some(model);
            });
            for (i, def) in defs.iter().enumerate() {
                if let Some(b) = sk.and_then(|sk| sk.inline.get(&def.id)) {
                    LS.with(|l| l.borrow_mut().shown[i] = Some(Arc::new(Data::Block(b.clone()))));
                    self.landing_set(i, def, Some(b));
                }
            }
        }

        // Первые блоки грузятся сразу, остальные — по мере того, как приходят верхние,
        // чтобы не открывать два десятка соединений за раз.
        let mut pending = 0;
        for (i, def) in defs.iter().enumerate() {
            let Some(key) = Self::landing_key(def) else { continue };
            if pending >= 6 && LS.with(|l| l.borrow().shown.get(i).is_some_and(|s| s.is_none())) {
                // уже ждём шесть блоков — остальные позже
                if net.peek(&key).is_none() {
                    continue;
                }
            }
            match net.get(&key) {
                None => pending += 1,
                Some(Err(_)) => self.landing_set(i, def, None),
                Some(Ok(data)) => {
                    let same = LS.with(|l| l.borrow().shown.get(i).and_then(|s| s.clone()).is_some_and(|s| Arc::ptr_eq(&s, &data)));
                    if !same {
                        LS.with(|l| l.borrow_mut().shown[i] = Some(data.clone()));
                        if let Data::Block(b) = &*data {
                            self.landing_set(i, def, Some(b));
                        }
                    }
                }
            }
        }
    }

    /// Строка модели для блока `i`. `None` — блок не загрузился, он прячется.
    fn landing_set(self: &Rc<Self>, i: usize, def: &BlockDef, b: Option<&Block>) {
        let Some(model) = LS.with(|l| l.borrow().model.clone()) else { return };
        let empty = || LBlock { kind: SharedString::new(), ..Default::default() };
        let Some(b) = b.filter(|b| !is_empty(b)) else {
            model.set_row_data(i, empty());
            return;
        };
        let mut kind = view_kind(&def.kind).to_string();
        let mut cards: Vec<Card2> = b.cards.clone();
        let mut tabs = Vec::new();
        let mut tab = 0;
        if !b.tabs.is_empty() {
            tab = LS.with(|l| l.borrow().sub.get(&def.id).copied()).unwrap_or(0).min(b.tabs.len() - 1);
            cards = b.tabs[tab].2.clone();
            tabs = b.tabs.iter().map(|t| (t.0.clone(), t.1.clone())).collect();
        }
        if def.kind == "PERSONAL_PLAYLISTS" && def.id.starts_with("classic-") {
            kind = "PERSONAL".into();
        }
        match def.kind.as_str() {
            "CONCERTS_BIG" => cards.truncate(5),
            "CONCERTS_GRID" => cards = cards.into_iter().skip(5).collect(),
            _ => {}
        }
        if cards.is_empty() && b.tracks.is_empty() && b.banner.is_none() {
            model.set_row_data(i, empty());
            return;
        }
        if kind == "SPECIAL" && b.banner.is_none() {
            kind = String::new();
        }

        // Размер картинки по типу блока.
        let (css, css2): (f32, f32) = match def.kind.as_str() {
            "LIKES_AND_HISTORY" => (58.0, 48.0),
            "ALBUM_PROMO" => (80.0, 321.0),
            "SIMPLE_ALBUM_PROMO" => (64.0, 64.0),
            "NEW_RELEASES" | "EDITORIAL_NEW_RELEASES" if self.st.borrow().cfg.skin == "classic" => (191.0, 282.0),
            "NEW_RELEASES" | "EDITORIAL_NEW_RELEASES" => (64.0, 282.0),
            "SETS_BY_WAVES" | "WAVES" | "EDITORIAL_WAVES" | "META_TAG_WAVE" => (321.0, 0.0),
            "CONCERTS_BIG" => (333.0, 0.0),
            "CONCERTS_PERSONAL" | "CONCERTS_TOP" | "VIEWED_CONCERTS" | "CONCERTS_GRID" => (265.0, 0.0),
            "DONATIONS" => (156.0, 0.0),
            "MIXES_MUSIC" | "MIXES_GRID" => (115.0, 99.0),
            "EDITORIAL_PROMOTIONS" if self.st.borrow().cfg.skin == "classic" => (620.0, 0.0),
            "EDITORIAL_PROMOTIONS" => (356.0, 0.0),
            "CONTINUE_LISTEN" => (58.0, 0.0),
            "IN_STYLE" => (186.0, 0.0),
            _ => (191.0, 0.0),
        };
        let concert = def.kind.starts_with("CONCERTS") || def.kind == "VIEWED_CONCERTS";
        let second = match def.kind.as_str() {
            "NEW_RELEASES" | "EDITORIAL_NEW_RELEASES" => Some(0),
            "ALBUM_PROMO" | "LIKES_AND_HISTORY" | "MIXES_MUSIC" | "MIXES_GRID" => Some(1),
            _ => None,
        };
        let pics = |c: &Card2| -> Vec<Cover<LCard>> {
            let uri = |i: usize| c.covers.get(i).map(|s| s.as_str());
            // Новый релиз: [фото исполнителя, обложка альбома].
            let main = uri(matches!(def.kind.as_str(), "NEW_RELEASES" | "EDITORIAL_NEW_RELEASES") as usize);
            let mut main = self.cover(main, css, |r: &mut LCard, img| r.cover = img);
            if let (true, Some(m), Some(u)) = (concert, &mut main, c.covers.first()) {
                m.url = yamusic_core::api::pic(u, afisha_size(m.px));
            }
            let cover2 = second.and_then(|i| self.cover(uri(i), css2, |r: &mut LCard, img| r.cover2 = img));
            let cover3 = if def.kind == "LIKES_AND_HISTORY" { self.cover(uri(2), css2, |r: &mut LCard, img| r.cover3 = img) } else { None };
            [main, cover2, cover3].into_iter().flatten().collect()
        };
        let rows = cards
            .iter()
            .map(|c| {
                let (month, day, weekday) = c.date.clone().unwrap_or_default();
                let item = LCard {
                    title: c.title.clone().into(),
                    playlist_target: playlist_cards::card_target(&c.target, &c.kind),
                    subtitle: c.subtitle.clone().into(),
                    sub2: c.sub2.clone().into(),
                    extra: c.extra.clone().into(),
                    round: c.round,
                    explicit: c.explicit,
                    likes: c.likes.map(group_digits).unwrap_or_default().into(),
                    bg: color(c.bg),
                    bg2: color(c.bg2.or(c.bg)),
                    fg: color(c.fg.or(Some([255, 255, 255]))),
                    month: month.to_uppercase().into(),
                    day: day.into(),
                    weekday: weekday.to_uppercase().into(),
                    pos: if c.pos > 0 { c.pos.to_string().into() } else { SharedString::new() },
                    trend: c.trend,
                    ..Default::default()
                };
                (item, pics(c))
            })
            .collect();
        let cards_model = CoverModel::new(&self.images, rows);

        let tabs_model = Rc::new(VecModel::from(tabs.iter().map(|t| LTab { title: t.0.clone().into(), ..Default::default() }).collect::<Vec<_>>()));
        for (k, t) in tabs.iter().enumerate() {
            self.load_cover(&tabs_model, k, t.1.as_deref(), 32.0, |r, img| r.cover = img);
        }

        let tracks = b.tracks.clone();
        let chart = if def.kind == "CHART_TRACKS" {
            let rows = Rc::new(VecModel::from(
                tracks
                    .iter()
                    .zip(b.chart.iter())
                    .map(|(t, (pos, trend))| ChartRow { item: self.track_item(t), pos: pos.to_string().into(), trend: *trend })
                    .collect::<Vec<_>>(),
            ));
            for (k, t) in tracks.iter().enumerate() {
                let Some(uri) = t.cover.as_deref() else { continue };
                let size = self.size_for(40.0);
                let m = rows.clone();
                self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
                    if let Some(mut r) = m.row_data(k) {
                        r.item.cover = img.clone();
                        m.set_row_data(k, r);
                    }
                });
            }
            ModelRc::from(rows)
        } else {
            ModelRc::default()
        };
        let track_items = if def.kind == "CHART_TRACKS" { ModelRc::default() } else { self.track_model(&tracks) };

        let banner = b.banner.clone().unwrap_or_default();
        let title = match def.kind.as_str() {
            "SPECIAL" => banner.title.clone(),
            // У блока нет заголовка в скелете: оригинал берёт его из словаря.
            "CONTINUE_LISTEN" if def.title.is_empty() => "Продолжить слушать".to_string(),
            _ => def.title.clone(),
        };
        let desc = if def.kind == "SPECIAL" { banner.subtitle.clone() } else { def.desc.clone() };
        let more = def.more || b.target.is_some() || def.kind == "CHART_TRACKS";
        // На странице «Концерты» два блока и есть вся страница, их не прячем. Скрывать можно
        // блоки главной и «Книг и подкастов», не лендингов, открытых по ссылке.
        let page = self.ui().global::<App>().get_page();
        let can_hide = !def.id.is_empty() && !title.is_empty() && !matches!(def.kind.as_str(), "CONCERTS_BIG" | "CONCERTS_GRID") && page != Page::Landing;
        let row = LBlock {
            kind: kind.into(),
            // Без id в скелете — по месту блока, чтобы карусели не делили один ключ.
            id: if def.id.is_empty() { format!("#{i}").into() } else { def.id.clone().into() },
            title: crate::i18n::tr(&title).into(),
            desc: desc.into(),
            more,
            can_hide,
            tabs: ModelRc::from(tabs_model),
            tab: tab as i32,
            cards: ModelRc::from(cards_model),
            tracks: track_items,
            chart,
            ready: true,
            button: banner.button.clone().into(),
            button_bg: color(banner.button_bg.or(Some([255, 255, 0]))),
            button_fg: color(banner.button_fg.or(Some([0, 0, 0]))),
            ink: if self.st.borrow().dark { Color::from_rgb_u8(255, 255, 255) } else { color(banner.text.or(Some([0, 0, 0]))) },
            ad: banner.ad,
            ..Default::default()
        };
        model.set_row_data(i, row);
        LS.with(|l| {
            let mut l = l.borrow_mut();
            if let Some(c) = l.cards.get_mut(i) {
                *c = cards;
            }
            if let Some(t) = l.tracks.get_mut(i) {
                *t = tracks;
            }
        });
        // Обложка в заголовке блока и картинка баннера.
        let cover = if def.kind == "SPECIAL" { banner.image.clone() } else { b.cover.clone() };
        if let Some(uri) = cover {
            let css = if def.kind == "SPECIAL" { 211.0 } else { 58.0 };
            let size = self.size_for(css);
            let m = model.clone();
            self.images.get(&yamusic_core::api::pic(&uri, size), size, move |img| {
                if let Some(mut r) = m.row_data(i) {
                    r.cover = img.clone();
                    m.set_row_data(i, r);
                }
            });
        }
    }

    pub(in crate::gui) fn release_landing(&self) {
        LS.with(|l| {
            let mut l = l.borrow_mut();
            l.model = None;
            l.page = None;
            l.shown.clear();
            l.cards.clear();
            l.tracks.clear();
        });
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_landing_blocks(ModelRc::default());
        app.set_landing_tabs(ModelRc::default());
    }

    fn landing_select_tab(self: &Rc<Self>, k: usize) {
        let key = self.landing_tab_key(self.ui().global::<App>().get_page());
        LS.with(|l| {
            l.borrow_mut().tab.insert(key, k);
        });
        self.refresh_landing();
    }

    fn landing_subtab(self: &Rc<Self>, b: usize, k: usize) {
        let Some((def, data)) = LS.with(|l| {
            let l = l.borrow();
            Some((l.defs.get(b)?.clone(), l.shown.get(b)?.clone()?))
        }) else {
            return;
        };
        LS.with(|l| l.borrow_mut().sub.insert(def.id.clone(), k));
        if let Data::Block(blk) = &*data {
            self.landing_set(b, &def, Some(blk));
        }
    }

    fn landing_card(&self, b: usize, i: usize) -> Option<Card2> {
        LS.with(|l| l.borrow().cards.get(b)?.get(i).cloned())
    }

    pub(in crate::gui) fn open_landing_target(self: &Rc<Self>, target: &str, title: &str, play: bool) {
        let (kind, arg) = target.split_once(':').unwrap_or((target, ""));
        match kind {
            "likes" => self.navigate(Page::List, Some("likes".into()), true),
            "history" => self.navigate(Page::History, None, true),
            "station" => {
                let src = if arg == yamusic_core::api::WAVE { Source::Wave } else { Source::Seed { station: arg.to_string(), header: "Моя волна".into(), title: title.to_string() } };
                self.player.send(Cmd::Wave(src));
                self.start();
            }
            // Адрес из ответа сервера: открываем только https (см. client::browser_url).
            "url" => match yamusic_core::api::client::browser_url(arg) {
                Some(u) => sys::open_url(&u),
                None => yamusic_core::config::log(format!("ссылка не открыта: {arg}")),
            },
            "concert" => sys::open_url(&format!("https://music.yandex.ru/concert/{arg}")),
            "album" | "playlist" if play => self.play_target(target, title, None),
            "artist" if play => {
                let Some(net) = self.st.borrow().net.clone() else { return };
                net.play_artist(&self.player, arg, title, None);
                self.start();
            }
            _ => self.open_target(target, title),
        }
    }

    /// Альбом или плейлист целиком с трека `from`, без него — с первого.
    pub(in crate::gui) fn play_target(self: &Rc<Self>, target: &str, title: &str, from: Option<Track>) {
        let (net, request) = {
            let mut st = self.st.borrow_mut();
            let Some(net) = st.net.clone() else { return };
            st.browse.play_target_request = st.browse.play_target_request.wrapping_add(1);
            (net, st.browse.play_target_request)
        };
        let (target, title) = (target.to_string(), title.to_string());
        std::thread::spawn(move || {
            let res = match target.split(':').collect::<Vec<_>>().as_slice() {
                ["album", id] => net.api.album(id).map(|(_, t)| (t, ListKind::Album, id.to_string())),
                ["playlist", uid, kind] => net.api.playlist(uid, kind).map(|(_, t)| (t, ListKind::Playlist, format!("{uid}:{kind}"))),
                _ => return,
            };
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| {
                    if c.st.borrow().browse.play_target_request != request {
                        return;
                    }
                    match res {
                        Ok((tracks, kind, id)) => match from {
                            // Трека в списке уже нет: включаем его одного.
                            Some(t) => match tracks.iter().position(|x| x.id == t.id) {
                                Some(i) => c.play_tracks(tracks, i, kind, &id, &title),
                                None => c.play_tracks(vec![t], 0, kind, &id, &title),
                            },
                            None => c.play_tracks(tracks, 0, kind, &id, &title),
                        },
                        Err(e) => c.toast(format!("Не удалось включить: {e}")),
                    }
                })
            });
        });
    }

    /// Карточка трека (`<id>:<альбом>`): альбом с этого трека, без альбома — один трек.
    pub(in crate::gui) fn play_track_card(self: &Rc<Self>, arg: &str) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let (id, album) = arg.split_once(':').unwrap_or((arg, ""));
        let (id, album) = (id.to_string(), album.to_string());
        std::thread::spawn(move || {
            let res = net.api.tracks(std::slice::from_ref(&id));
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| match res.map(|t| t.into_iter().next()) {
                    Ok(Some(t)) if album.is_empty() => c.play_tracks(vec![t.clone()], 0, ListKind::Tracks, "track-card", &t.title),
                    Ok(Some(t)) => c.play_target(&yamusic_core::api::target::album(&album), &t.album_title.clone(), Some(t)),
                    Ok(None) => {}
                    Err(e) => c.toast(format!("Не удалось включить: {e}")),
                })
            });
        });
    }

    fn landing_open(self: &Rc<Self>, b: usize, i: usize, play: bool) {
        let kind = LS.with(|l| l.borrow().defs.get(b).map(|d| d.kind.clone())).unwrap_or_default();
        // Треки в колонках: клик — играть с этого трека.
        if matches!(kind.as_str(), "SMART_OPEN_PLAYLIST" | "OPEN_PLAYLIST" | "NON_MUSIC_OPEN_PLAYLIST" | "CHART_TRACKS") {
            let tracks = LS.with(|l| l.borrow().tracks.get(b).cloned()).unwrap_or_default();
            let title = LS.with(|l| l.borrow().defs.get(b).map(|d| d.title.clone())).unwrap_or_default();
            let id = LS.with(|l| {
                let l = l.borrow();
                l.shown.get(b).cloned().flatten().and_then(|d| match &*d {
                    Data::Block(x) => x.target.clone(),
                    _ => None,
                })
            });
            let id = id.unwrap_or_default();
            let id = id.trim_start_matches("playlist:").to_string();
            let id = if kind == "CHART_TRACKS" { CHART_ID.to_string() } else { id };
            return self.play_tracks(tracks, i, ListKind::Playlist, &id, &title);
        }
        if kind == "SPECIAL" {
            let url = LS.with(|l| {
                let l = l.borrow();
                l.shown.get(b).cloned().flatten().and_then(|d| match &*d {
                    Data::Block(x) => x.banner.as_ref().map(|bn| bn.url.clone()),
                    _ => None,
                })
            });
            if let Some(u) = url.filter(|u| !u.is_empty()) {
                match yamusic_core::api::client::browser_url(&u) {
                    Some(safe) => sys::open_url(&safe),
                    None => yamusic_core::config::log(format!("ссылка баннера не открыта: {u}")),
                }
            }
            return;
        }
        let Some(c) = self.landing_card(b, i) else { return };
        let play = play || matches!(kind.as_str(), "SETS_BY_WAVES" | "WAVES" | "EDITORIAL_WAVES" | "META_TAG_WAVE" | "NEUROMUSIC");
        self.open_landing_target(&c.target, &c.title, play);
    }

    fn landing_header(self: &Rc<Self>, b: usize) {
        let Some((def, data)) = LS.with(|l| {
            let l = l.borrow();
            Some((l.defs.get(b)?.clone(), l.shown.get(b)?.clone()?))
        }) else {
            return;
        };
        let Data::Block(blk) = &*data else { return };
        if def.kind == "CHART_TRACKS" {
            return self.navigate(Page::Chart, None, true);
        }
        // В блоке только начало чарта подкастов, весь он — на `/chart/podcasts`.
        if def.kind == "PODCASTS_CHART_ALBUMS" {
            self.st.borrow_mut().browse.grid_titles.insert("podcasts-chart".into(), def.title.clone());
            return self.navigate(Page::Grid, Some("podcasts-chart".into()), true);
        }
        if let Some(t) = &blk.target {
            return self.open_target(t, &def.title);
        }
        // «Смотреть всё» с лендинга жанров ведёт на лендинг жанра или подборку (`viewAllAction.weblink`).
        if let Some(t) = def.more_target.as_deref().filter(|t| ["landing:", "tag:", "nm-category:"].iter().any(|p| t.starts_with(p))) {
            return self.open_target(t, &def.title);
        }
        // Новые релизы — как у оригинала: «Смотреть всё» берёт их из `entities` блока (до 100, с обложками
        // альбомов). В самом блоке их всего восемь, и на обложке там фото исполнителя.
        if matches!(def.kind.as_str(), "NEW_RELEASES" | "EDITORIAL_NEW_RELEASES") {
            let key = format!("entities:{}", def.id);
            self.st.borrow_mut().browse.grid_titles.insert(key.clone(), def.title.clone());
            return self.navigate(Page::Grid, Some(key), true);
        }
        // «Смотреть всё»: карточки блока сеткой.
        let cards: Vec<Card> = LS.with(|l| l.borrow().cards.get(b).cloned()).unwrap_or_default().into_iter().map(grid_card).collect();
        let key = format!("landing-{}-{}", def.kind, def.id);
        self.st.borrow_mut().browse.cards.insert(key.clone(), cards);
        self.st.borrow_mut().browse.grid_titles.insert(key.clone(), def.title.clone());
        self.navigate(Page::Grid, Some(key), true);
    }

    pub(in crate::gui) fn landing_track(&self, block: &str, i: usize) -> Option<Track> {
        if block == "chart-page" {
            return LS.with(|l| l.borrow().chart_tracks.get(i).cloned());
        }
        let b: usize = block.strip_prefix('L')?.parse().ok()?;
        LS.with(|l| l.borrow().tracks.get(b)?.get(i).cloned())
    }

    fn landing_like(self: &Rc<Self>, b: usize, i: usize) {
        let Some(t) = self.landing_track(&format!("L{b}"), i) else { return };
        self.like(t);
    }

    // ---------- чарт ----------

    pub(in crate::gui) fn refresh_chart(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let Some(net) = self.st.borrow().net.clone() else { return };
        match net.get("lblock:CHART_TRACKS|/landing3/chart") {
            None => app.set_chart_loading(true),
            Some(Err(e)) => {
                app.set_chart_loading(false);
                self.toast(format!("Не удалось загрузить чарт: {e}"));
            }
            Some(Ok(data)) => {
                app.set_chart_loading(false);
                if LS.with(|l| l.borrow().chart_shown.as_ref().is_some_and(|d| Arc::ptr_eq(d, &data))) {
                    self.update_chart_current();
                    return;
                }
                let Data::Block(b) = &*data else { return };
                let rows = Rc::new(VecModel::from(
                    b.tracks
                        .iter()
                        .zip(b.chart.iter())
                        .map(|(t, (pos, trend))| ChartRow { item: self.track_item(t), pos: pos.to_string().into(), trend: *trend })
                        .collect::<Vec<_>>(),
                ));
                for (k, t) in b.tracks.iter().enumerate() {
                    let Some(uri) = t.cover.as_deref() else { continue };
                    let size = self.size_for(40.0);
                    let m = rows.clone();
                    self.images.get_cancellable(&yamusic_core::api::pic(uri, size), size, move |img| {
                        if let Some(mut r) = m.row_data(k) {
                            r.item.cover = img.clone();
                            m.set_row_data(k, r);
                        }
                    });
                }
                let p = b.playlist.as_ref();
                let title = p.filter(|p| !p.title.is_empty()).map(|p| p.title.clone()).unwrap_or_else(|| crate::i18n::tr("Чарт"));
                let owner = p.filter(|p| !p.owner.is_empty() && !p.generated).map(|p| p.owner.clone()).unwrap_or_else(|| "Яндекс Музыка".into());
                app.set_chart_title(title.into());
                app.set_chart_owner(owner.into());
                app.set_chart_total(classic::tracks_total(&b.tracks).into());
                app.set_chart_desc(p.map(|p| p.description.clone()).unwrap_or_default().into());
                let target = chart_target(p);
                app.set_chart_liked(self.st.borrow().collection.liked_playlists.contains(&target));
                app.set_chart_cover(Image::default());
                if let Some(uri) = p.and_then(|p| p.covers.first().map(String::as_str)).or_else(|| b.tracks.first().and_then(|t| t.cover.as_deref())) {
                    let size = self.size_for(216.0);
                    let w = self.ui.clone();
                    self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
                        if let Some(ui) = w.upgrade() {
                            ui.global::<App>().set_chart_cover(img.clone());
                        }
                    });
                }
                app.set_chart_rows(ModelRc::from(rows));
                LS.with(|l| {
                    let mut l = l.borrow_mut();
                    l.chart_shown = Some(data.clone());
                    l.chart_tracks = b.tracks.clone();
                    l.chart_playlist = b.playlist.clone();
                });
                self.update_chart_current();
            }
        }
    }

    /// `playlist:UID:KIND` открытого чарта; `None`, пока он не загружен.
    pub(in crate::gui) fn chart_target(&self) -> Option<String> {
        LS.with(|l| {
            let l = l.borrow();
            (l.chart_shown.is_some() || !l.chart_tracks.is_empty()).then(|| chart_target(l.chart_playlist.as_ref()))
        })
    }

    /// `UID:KIND` и название чарта.
    fn chart_id(&self) -> (String, String) {
        LS.with(|l| match &l.borrow().chart_playlist {
            Some(p) => (format!("{}:{}", p.uid, p.kind), if p.title.is_empty() { crate::i18n::tr("Чарт") } else { p.title.clone() }),
            None => (CHART_ID.into(), crate::i18n::tr("Чарт")),
        })
    }

    /// Строка играющего трека чарта и играет ли сам чарт.
    pub(in crate::gui) fn update_chart_current(&self) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let s = self.player.state();
        let (id, _) = self.chart_id();
        let same = matches!(&s.source, Source::List { kind: ListKind::Playlist, id: current, .. } if *current == id);
        app.set_chart_source(same);
        let cur = if same { s.track.as_ref().and_then(|t| LS.with(|l| l.borrow().chart_tracks.iter().position(|x| x.id == t.id))) } else { None };
        app.set_chart_current(cur.map_or(-1, |i| i as i32));
    }

    fn chart_shuffle(self: &Rc<Self>) {
        if self.ui().global::<App>().get_chart_source() {
            self.player.send(Cmd::PlayPause);
            return;
        }
        let tracks = LS.with(|l| l.borrow().chart_tracks.clone());
        if tracks.is_empty() {
            return;
        }
        if !self.player.state().shuffle {
            self.player.send(Cmd::Shuffle(true));
        }
        let (id, title) = self.chart_id();
        self.play_tracks(tracks, 0, ListKind::Playlist, &id, &title);
    }

    fn open_chart_menu(self: &Rc<Self>, x: f32, y: f32) {
        let ui = self.ui();
        let icons = ui.global::<Icons>();
        let has_tracks = LS.with(|l| !l.borrow().chart_tracks.is_empty());
        let mut items = Vec::new();
        if has_tracks {
            items.push(self.menu_entry("chart-shuffle", "Перемешать", icons.get_m_vibe(), false));
        }
        items.push(self.menu_entry("chart-vibe", "Моя волна по плейлисту", icons.get_m_vibe(), false));
        if has_tracks {
            items.push(self.menu_entry("chart-playlist", "Добавить в плейлист", icons.get_m_add_playlist(), true));
        }
        items.push(self.menu_entry("chart-share", "Поделиться", icons.get_m_share(), true));
        self.st.borrow_mut().menu.track = None;
        self.show_menu(items, x, y, true);
    }

    pub(in crate::gui) fn chart_menu_action(self: &Rc<Self>, rest: &str) {
        let (id, title) = self.chart_id();
        let Some((uid, kind)) = id.split_once(':') else { return };
        match rest {
            "shuffle" => self.chart_shuffle(),
            "vibe" => {
                self.player.send(Cmd::Wave(Source::Seed { station: format!("playlist:{uid}_{kind}"), header: "Моя волна по плейлисту".into(), title }));
                self.start();
            }
            "playlist" => {
                let tracks = LS.with(|l| l.borrow().chart_tracks.clone());
                self.open_picker(tracks, title);
            }
            "share-link" => {
                sys::copy_text(&format!("https://music.yandex.ru/users/{uid}/playlists/{kind}"));
                self.toast("Ссылка скопирована");
            }
            "share-html" => {
                sys::copy_text(&format!(
                    r#"<iframe frameborder="0" style="border:none;width:100%;height:450px;" width="100%" height="450" src="https://music.yandex.ru/iframe/playlist/{uid}/{kind}"></iframe>"#
                ));
                self.toast("HTML-код скопирован");
            }
            _ => {}
        }
    }

    pub(in crate::gui) fn release_chart(&self) {
        LS.with(|l| {
            let mut l = l.borrow_mut();
            l.chart_shown = None;
            l.chart_playlist = None;
        });
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_chart_rows(ModelRc::default());
        app.set_chart_cover(Image::default());
        app.set_chart_current(-1);
        app.set_chart_source(false);
    }

    /// «Смотреть всё»: всё содержимое блока, у коллекции — с вкладками.
    pub(in crate::gui) fn refresh_grid(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let Some(key) = self.st.borrow().browse.grid_key.clone() else { return };
        let title = self.st.borrow().browse.grid_titles.get(&key).cloned().unwrap_or_default();
        let label_overview = key.starts_with("label:");
        let label_releases = key.starts_with("label-releases:");
        let by_popularity = app.get_grid_label_popular();
        app.set_grid_title(title.into());
        app.set_grid_desc(SharedString::default());
        app.set_grid_tabs(ModelRc::default());
        app.set_grid_cards(ModelRc::default());
        app.set_grid_create(false);
        app.set_grid_label(label_overview);
        app.set_grid_label_sortable(label_releases);
        app.set_grid_label_releases(ModelRc::default());
        app.set_grid_label_artists(ModelRc::default());
        {
            let mut st = self.st.borrow_mut();
            st.browse.grid.clear();
            st.browse.grid_tab = 0;
        }
        let Some(net) = self.st.borrow().net.clone() else { return };
        let cached = self.st.borrow().browse.cards.get(key.split(':').next().unwrap_or("")).cloned().unwrap_or_default();
        std::thread::spawn(move || {
            let (block, arg) = key.split_once(':').unwrap_or((key.as_str(), ""));
            let one = |r: Result<Vec<Card>, String>| r.map(|c| vec![(String::new(), c)]);
            // Заголовок подборки — название тега из ответа, как у TagPage оригинала.
            let mut title = None;
            let mut desc = String::new();
            let res = match block {
                "post" => one(net.api.promotion(arg).map(|(t, d, c)| {
                    title = Some(t).filter(|t| !t.is_empty());
                    desc = d;
                    c
                })),
                "tag" => one(net.api.tag_playlists(arg).map(|(t, c)| {
                    title = Some(t).filter(|t| !t.is_empty());
                    c
                })),
                "nm-category" => one(net.api.nonmusic_category(arg).map(|(t, c)| {
                    title = Some(t).filter(|t| !t.is_empty());
                    c
                })),
                "shelf" => net.api.bookshelf(),
                "playlists" => net.api.collection_tabs("playlists-liked-and-playlists-created"),
                "albums" => net.api.collection_tabs("albums-liked-and-albums-presaved"),
                "label" => (|| {
                    Ok(vec![
                        (String::new(), net.api.label_albums(arg, 12, false)?),
                        (String::new(), net.api.label_artists(arg, 12)?),
                    ])
                })(),
                "label-releases" => one(net.api.label_albums(arg, 100, by_popularity)),
                "label-artists" => one(net.api.label_artists(arg, 100)),
                // Как у оригинала: «Студийные альбомы» ведут на discography-albums, а не на все альбомы.
                "ar-studio" => one(net.api.artist_albums(arg, "discography-albums")),
                "ar-albums" => one(net.api.artist_albums(arg, "direct-albums")),
                "ar-compilations" => one(net.api.artist_albums(arg, "also-albums")),
                "ar-similar" => one(net.api.similar_artists(arg)),
                "entities" => one(net.api.block_entities(arg)),
                "podcasts-chart" => one(net.api.get_raw("/chart/podcasts").map(|v| parse_block("PODCASTS_CHART_ALBUMS", &v).cards.into_iter().map(grid_card).collect())),
                "liked-nonmusic" => one(net.api.liked_nonmusic(&net.uid)),
                "disliked-artists" => one(net.api.disliked_artists(&net.uid).map(|list| list.iter().map(yamusic_core::api::artist_card).collect())),
                _ => {
                    let full = key
                        .strip_prefix("landing-")
                        .and_then(|k| k.split_once('-'))
                        .and_then(|(kind, id)| block_entities(&net.api, kind, id).ok())
                        .map(|b| b.cards.into_iter().map(grid_card).collect::<Vec<_>>())
                        .filter(|full| full.len() > cached.len());
                    Ok(vec![(String::new(), full.unwrap_or(cached))])
                }
            };
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| {
                    let ui = c.ui();
                    let app = ui.global::<App>();
                    if app.get_page() != Page::Grid || c.st.borrow().browse.grid_key.as_deref() != Some(key.as_str())
                        || (label_releases && app.get_grid_label_popular() != by_popularity) {
                        return;
                    }
                    match res {
                        Ok(tabs) if label_overview => {
                            let mut cards = tabs.into_iter().map(|(_, cards)| cards);
                            app.set_grid_label_releases(c.card_model("label-releases", &cards.next().unwrap_or_default(), 191.0));
                            app.set_grid_label_artists(c.card_model("label-artists", &cards.next().unwrap_or_default(), 191.0));
                        }
                        Ok(tabs) => {
                            if let Some(t) = title {
                                c.ui().global::<App>().set_grid_title(t.as_str().into());
                                c.st.borrow_mut().browse.grid_titles.insert(key.clone(), t);
                            }
                            app.set_grid_desc(desc.into());
                            c.st.borrow_mut().browse.grid = tabs;
                            c.show_grid_tab();
                        }
                        Err(e) => c.toast(format!("Не удалось загрузить: {e}")),
                    }
                })
            });
        });
    }

    fn show_grid_tab(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let (names, cards, tab, playlists) = {
            let st = self.st.borrow();
            let tab = st.browse.grid_tab.min(st.browse.grid.len().saturating_sub(1));
            // Счётчик — только у выбранной вкладки: «Альбомы • 54».
            let names: Vec<SharedString> = st
                .browse
                .grid
                .iter()
                .enumerate()
                .map(|(i, (t, items))| if i == tab { format!("{t} • {}", items.len()) } else { t.clone() }.into())
                .collect();
            let cards = st.browse.grid.get(tab).map(|t| t.1.clone()).unwrap_or_default();
            (names, cards, tab, st.browse.grid_key.as_deref() == Some("playlists"))
        };
        app.set_grid_tabs(ModelRc::from(Rc::new(VecModel::from(names))));
        app.set_grid_tab(tab as i32);
        app.set_grid_create(playlists && tab == 0);
        let model = self.card_model("grid", &cards, 204.0);
        app.set_grid_cards(model);
    }
}

/// Маски «билета» у карточек концертов и жёлтое пятно под датой — из установленного приложения.
pub(in crate::gui) fn load_concert_assets(app: &App) {
    let mut asar = yamusic_core::data::assets::Source::open();
    let dir = "app/_next/static/media";
    let path_of = |svg: &str| -> Option<String> {
        let i = svg.find(" d=\"")? + 4;
        let j = svg[i..].find('"')? + i;
        Some(svg[i..j].to_string())
    };
    if let Some(a) = yamusic_core::data::assets::Asar::open() {
        let names = a.list(dir);
        drop(a);
        for name in names {
            let small = name.starts_with("mask.") && name.ends_with(".svg");
            let top = name.starts_with("top-concerts-mask.") && name.ends_with(".svg");
            if !small && !top {
                continue;
            }
            let Some(bytes) = asar.read(&format!("{dir}/{name}")) else { continue };
            let svg = String::from_utf8_lossy(&bytes);
            if top {
                if let Some(p) = path_of(&svg) {
                    app.set_concert_mask_top(p.into());
                }
            } else if svg.contains("width=\"164\"") {
                if let Some(p) = path_of(&svg) {
                    app.set_concert_mask(p.into());
                }
            }
        }
    }
}

pub(super) fn register(app: &App) {
    app.on_landing_select_tab(|k| with_ctx(|c| c.landing_select_tab(k.max(0) as usize)));
    app.on_landing_subtab(|b, k| with_ctx(|c| c.landing_subtab(b.max(0) as usize, k.max(0) as usize)));
    app.on_landing_open(|b, i| with_ctx(|c| c.landing_open(b.max(0) as usize, i.max(0) as usize, false)));
    app.on_landing_play(|b, i| with_ctx(|c| c.landing_open(b.max(0) as usize, i.max(0) as usize, true)));
    app.on_landing_like(|b, i| with_ctx(|c| c.landing_like(b.max(0) as usize, i.max(0) as usize)));
    app.on_landing_header(|b| with_ctx(|c| c.landing_header(b.max(0) as usize)));
    app.on_landing_more(|b| with_ctx(|c| c.landing_header(b.max(0) as usize)));
    app.on_landing_hide(|b| with_ctx(|c| c.landing_hide(b.max(0) as usize)));
    app.on_chart_play(|i| {
        with_ctx(|c| {
            let tracks = LS.with(|l| l.borrow().chart_tracks.clone());
            let (id, title) = c.chart_id();
            c.play_tracks(tracks, i.max(0) as usize, ListKind::Playlist, &id, &title);
        })
    });
    app.on_chart_shuffle(|| with_ctx(|c| c.chart_shuffle()));
    app.on_chart_like_list(|| {
        with_ctx(|c| {
            let Some(target) = c.chart_target() else { return };
            let (_, title) = c.chart_id();
            c.toggle_playlist_like(&target, &title);
        })
    });
    app.on_chart_download(|| {
        with_ctx(|c| {
            let tracks = LS.with(|l| l.borrow().chart_tracks.clone());
            let (_, title) = c.chart_id();
            let Some(key) = c.chart_target() else { return };
            c.download_list(key, title, tracks);
        })
    });
    app.on_open_chart_menu(|x, y| with_ctx(|c| c.open_chart_menu(x, y)));
    app.on_chart_like(|i| {
        with_ctx(|c| {
            let Some(t) = LS.with(|l| l.borrow().chart_tracks.get(i.max(0) as usize).cloned()) else { return };
            c.like(t);
        })
    });
    app.on_open_grid(|block, title| {
        with_ctx(|c| {
            if matches!(block.as_str(), "label-releases" | "label-artists") {
                let key = {
                    let st = c.st.borrow();
                    let Some(id) = st.browse.grid_key.as_deref().and_then(|key| key.strip_prefix("label:")) else { return };
                    format!("{block}:{id}")
                };
                let label = c.ui().global::<App>().get_grid_title();
                c.st.borrow_mut().browse.grid_titles.insert(key.clone(), format!("{title} {label}"));
                c.navigate(Page::Grid, Some(key), true);
                return;
            }
            // Полки исполнителя запоминают его id: страница должна открываться и из истории.
            let key = match c.current_artist() {
                Some((id, _)) if block.starts_with("ar-") => format!("{block}:{id}"),
                _ => block.to_string(),
            };
            c.st.borrow_mut().browse.grid_titles.insert(key.clone(), title.to_string());
            c.navigate(Page::Grid, Some(key), true);
        })
    });
    app.on_share_label(|| {
        with_ctx(|c| {
            let url = {
                let st = c.st.borrow();
                let Some(id) = st.browse.grid_key.as_deref().and_then(|key| key.strip_prefix("label:")) else { return };
                format!("https://music.yandex.ru/label/{id}")
            };
            sys::copy_text(&url);
            c.toast("Ссылка скопирована");
        });
    });
    app.on_open_label_sort(|x, y| {
        with_ctx(|c| {
            let ui = c.ui();
            let app = ui.global::<App>();
            let by_popularity = app.get_grid_label_popular();
            let mut popular = c.menu_entry("label-sort-popular", "По популярности", Image::default(), false);
            popular.checked = by_popularity;
            let mut date = c.menu_entry("label-sort-date", "По дате выхода", Image::default(), false);
            date.checked = !by_popularity;
            c.show_menu(vec![popular, date], x, y, true);
        });
    });
    app.on_select_grid_tab(|i| {
        with_ctx(|c| {
            c.st.borrow_mut().browse.grid_tab = i.max(0) as usize;
            c.show_grid_tab();
        })
    });
}

#[cfg(test)]
#[test]
fn chart_has_its_own_download_key_even_without_playlist_metadata() {
    assert_eq!(chart_target(None), format!("playlist:{CHART_ID}"));
    let chart = Playlist { uid: "12".into(), kind: "34".into(), ..Default::default() };
    assert_eq!(chart_target(Some(&chart)), "playlist:12:34");
}
