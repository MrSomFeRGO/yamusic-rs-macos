//! Коллекция, закреплённые элементы и «Мои исполнители».

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use yamusic_core::api::{album_card, target, Card, Collection, Pin};
use yamusic_core::data::net_store::{Data, Net};
use yamusic_core::fmt::{listen_time, tracks_word};
use yamusic_core::player::{After, Cmd, ListKind, Source};

use crate::gui::{classic, with_ctx, App, CardItem, Ctx, Icons, Page, PinItem, TopArtistItem, VibeRoomItem};
use crate::platform::sys;
use crate::gui::covers::{Cover, CoverModel};

impl Ctx {
    pub(in crate::gui) fn set_pins(self: &Rc<Self>, pins: Vec<Pin>) {
        // Без изменений не пересобираем: обложки мигнули бы.
        if let Some(changes) = &mut self.st.borrow_mut().profile_changes {
            changes.pins = true;
        }
        if self.st.borrow().collection.pins == pins {
            return;
        }
        let items: Vec<PinItem> = pins
            .iter()
            .map(|p| PinItem { title: p.title.clone().into(), subtitle: p.subtitle.clone().into(), cover: Image::default(), round: p.round })
            .collect();
        let model = Rc::new(VecModel::from(items));
        self.ui().global::<App>().set_pins(ModelRc::from(model.clone()));
        let size = self.size_for(40.0);
        for (i, p) in pins.iter().enumerate() {
            if let Some(uri) = &p.cover {
                let m = model.clone();
                self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
                    if let Some(mut row) = m.row_data(i) {
                        row.cover = img.clone();
                        m.set_row_data(i, row);
                    }
                });
            }
        }
        self.st.borrow_mut().collection.pins = pins;
        self.update_playlist_cards();
    }

    fn open_pin(self: &Rc<Self>, i: usize) {
        let Some(pin) = self.st.borrow().collection.pins.get(i).cloned() else { return };
        let (kind, arg) = pin.target.split_once(':').unwrap_or(("", ""));
        match kind {
            "album" | "playlist" => self.navigate(Page::List, Some(pin.target.clone()), true),
            "station" => {
                self.player.send(Cmd::Wave(Source::Seed { station: arg.to_string(), header: pin.subtitle.clone(), title: pin.title.clone() }));
                self.start();
                self.navigate(Page::Wave, None, true);
            }
            "artist" => self.navigate(Page::Artist, Some(pin.target.clone()), true),
            _ => {}
        }
    }

    pub(in crate::gui) fn is_pinned(&self, target: &str) -> bool {
        self.st.borrow().collection.pins.iter().any(|p| p.target == target)
    }

    pub(in crate::gui) fn toggle_pin(self: &Rc<Self>, target: String) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let pin = !self.is_pinned(&target);
        let ui = self.ui();
        let app = ui.global::<App>();
        if self.current_artist().is_some_and(|(id, _)| target.strip_prefix("artist:") == Some(id.as_str())) {
            app.set_ar_pinned(pin);
        }
        if self.list_target().as_deref() == Some(target.as_str()) {
            app.set_pinned(pin);
        }
        let generation = crate::gui::session();
        std::thread::spawn(move || {
            if let Err(e) = net.api.pin(&target, pin) {
                net.say(format!("Не удалось закрепить: {e}"));
            }
            Self::reload_pins(&net, generation);
        });
    }

    /// При переходах по разделам, но не чаще раза в минуту.
    pub(in crate::gui) fn check_pins(&self) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let now = Instant::now();
        let due = self.st.borrow().collection.pins_checked.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(60));
        if !due {
            return;
        }
        self.st.borrow_mut().collection.pins_checked = Some(now);
        let generation = crate::gui::session();
        std::thread::spawn(move || Self::reload_pins(&net, generation));
    }

    pub(in crate::gui) fn reload_pins(net: &Net, generation: u64) {
        if let Ok(p) = net.api.pins() {
            let _ = slint::invoke_from_event_loop(move || crate::gui::with_session(generation, |c| c.set_pins(p)));
        }
    }

    /// «Исполнители»: топ месяца из коллекции и понравившиеся — отдельным запросом.
    pub(in crate::gui) fn create_playlist(self: &Rc<Self>, title: String) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let generation = crate::gui::session();
        std::thread::spawn(move || match net.api.create_playlist(&net.uid, &title) {
            Ok(pl) => {
                net.refresh("playlists");
                net.refresh("collection");
                let key = target::playlist(&pl.uid, &pl.kind);
                let _ = slint::invoke_from_event_loop(move || {
                    crate::gui::with_session(generation, |c| {
                        c.st.borrow_mut().list.rename_key = Some(key.clone());
                        c.navigate(Page::List, Some(key), true);
                    })
                });
            }
            Err(e) => net.say(format!("{}: {e}", crate::i18n::tr("Не удалось создать плейлист"))),
        });
    }

    pub(in crate::gui) fn refresh_my_artists(self: &Rc<Self>) {
        self.show_my_top();
        let Some(net) = self.st.borrow().net.clone() else { return };
        let uid = self.st.borrow().uid.clone();
        let generation = crate::gui::session();
        std::thread::spawn(move || match net.api.liked_artists(&uid) {
            Ok(list) => {
                let _ = slint::invoke_from_event_loop(move || {
                    crate::gui::with_session(generation, |c| {
                        if c.ui().global::<App>().get_page() != Page::Artists {
                            return;
                        }
                        let mut list = list;
                        c.classic_artists(&mut list);
                        let cards: Vec<Card> = list
                            .iter()
                            .map(|a| Card {
                                title: a.name.clone(),
                                subtitle: String::new(),
                                year: String::new(),
                                likes: None,
                                covers: a.cover.iter().cloned().collect(),
                                round: true,
                                explicit: false,
                                target: target::artist(&a.id),
                                kind: String::new(),
                                lines: classic::artist_lines(a),
                            })
                            .collect();
                        let model = c.card_model("my-artists", &cards, 178.0);
                        c.ui().global::<App>().set_my_artists(model);
                    })
                });
            }
            Err(e) => net.say(format!("Не удалось загрузить исполнителей: {e}")),
        });
    }

    pub(in crate::gui) fn show_my_top(self: &Rc<Self>) {
        let Some(data) = self.collection() else { return };
        if let Data::Collection(c) = &*data {
            self.set_top_artists(c);
        }
    }

    pub(in crate::gui) fn refresh_collection(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let Some(net) = self.st.borrow().net.clone() else { return };
        match net.get("collection") {
            None => app.set_coll_loading(true),
            Some(Err(e)) => {
                app.set_coll_loading(false);
                self.toast(format!("Не удалось загрузить коллекцию: {e}"));
            }
            Some(Ok(data)) => {
                app.set_coll_loading(false);
                if self.st.borrow().collection.shown.as_ref().is_some_and(|d| Arc::ptr_eq(d, &data)) {
                    return;
                }
                let previous = self.st.borrow_mut().collection.shown.replace(data.clone());
                if let Data::Collection(c) = &*data {
                    self.show_likes_preview(c);
                    if let Some(Data::Collection(old)) = previous.as_deref() {
                        if old.likes_cover == c.likes_cover && Arc::ptr_eq(&old.top_artists, &c.top_artists)
                            && Arc::ptr_eq(&old.playlist_tabs, &c.playlist_tabs) && Arc::ptr_eq(&old.album_tabs, &c.album_tabs) {
                            return;
                        }
                    }
                    self.show_collection(c);
                }
            }
        }
    }

    pub(in crate::gui) fn collection(&self) -> Option<Arc<Data>> {
        if let Some(d) = self.st.borrow().collection.shown.clone() {
            return Some(d);
        }
        let net = self.st.borrow().net.clone()?;
        net.get("collection")?.ok()
    }

    fn show_likes_preview(&self, c: &Collection) {
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_likes_subtitle(tracks_word(c.likes_count).into());
        let preview = Rc::new(VecModel::from(c.likes_preview.iter().map(|t| self.track_item(t)).collect::<Vec<_>>()));
        app.set_likes_preview(ModelRc::from(preview.clone()));
        for (i, t) in c.likes_preview.iter().enumerate() {
            self.load_cover(&preview, i, t.cover.as_deref(), 40.0, |r, img| r.cover = img);
        }
        let stash_tracks = c.stash.as_ref().map(|b| &b.tracks[..b.tracks.len().min(8)]).unwrap_or_default();
        let stash = Rc::new(VecModel::from(stash_tracks.iter().map(|t| self.track_item(t)).collect::<Vec<_>>()));
        app.set_stash_tracks(ModelRc::from(stash.clone()));
        for (i, t) in stash_tracks.iter().enumerate() {
            self.load_cover(&stash, i, t.cover.as_deref(), 40.0, |r, img| r.cover = img);
        }
        if app.get_vibe_invite_pic().size().width == 0 {
            let size = self.size_for(174.0);
            let w = self.ui.clone();
            let uri = "avatars.mds.yandex.net/get-music-misc/28052/img.6a58b7c30bdb737c087aeab4/%%";
            self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
                if let Some(ui) = w.upgrade() {
                    ui.global::<App>().set_vibe_invite_pic(img.clone());
                }
            });
        }
        let rooms = Rc::new(VecModel::from(
            c.vibe_rooms.iter().map(|r| VibeRoomItem { name: r.name.as_str().into(), ..Default::default() }).collect::<Vec<_>>(),
        ));
        app.set_vibe_rooms(ModelRc::from(rooms.clone()));
        for (i, r) in c.vibe_rooms.iter().enumerate() {
            self.load_cover(&rooms, i, r.avatars.first().cloned().flatten().as_deref(), 148.0, |r, img| r.first = img);
            self.load_cover(&rooms, i, r.avatars.get(1).cloned().flatten().as_deref(), 148.0, |r, img| r.second = img);
        }
        if let Some(uri) = c.stash.as_ref().and_then(|b| b.cover.as_deref()) {
            let size = self.size_for(58.0);
            let w = self.ui.clone();
            let generation = crate::gui::session();
            self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
                if let Some(ui) = w.upgrade().filter(|_| crate::gui::session() == generation) {
                    ui.global::<App>().set_stash_cover(img.clone());
                }
            });
        }
        self.update_likes_current();
    }

    pub(in crate::gui) fn update_likes_current(&self) {
        let s = self.player.state();
        let cur = (|| {
            let data = self.st.borrow().collection.shown.clone()?;
            let Data::Collection(c) = &*data else { return None };
            let id = &s.track.as_ref()?.id;
            Some((c.likes_preview.iter().position(|x| x.id == *id), c.stash.as_ref().and_then(|b| b.tracks.iter().position(|x| x.id == *id))))
        })();
        let room = (|| {
            let Source::Seed { station, .. } = &s.source else { return None };
            let data = self.st.borrow().collection.shown.clone()?;
            let Data::Collection(c) = &*data else { return None };
            c.vibe_rooms.iter().position(|r| r.station() == *station)
        })();
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_likes_current(cur.and_then(|(l, _)| l).map(|i| i as i32).unwrap_or(-1));
        app.set_stash_current(cur.and_then(|(_, s)| s).map(|i| i as i32).unwrap_or(-1));
        app.set_vibe_room_current(room.map(|i| i as i32).unwrap_or(-1));
    }

    fn show_collection(self: &Rc<Self>, c: &Collection) {
        let ui = self.ui();
        let app = ui.global::<App>();
        if let Some(uri) = &c.likes_cover {
            let size = self.size_for(58.0);
            let w = self.ui.clone();
            let generation = crate::gui::session();
            self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
                if let Some(ui) = w.upgrade().filter(|_| crate::gui::session() == generation) {
                    ui.global::<App>().set_likes_cover(img.clone());
                }
            });
        }

        self.set_top_artists(c);

        let names = |tabs: Vec<SharedString>| ModelRc::from(Rc::new(VecModel::from(tabs)));
        app.set_playlist_tabs(names(c.playlist_tabs.iter().map(|t| SharedString::from(t.0.as_str())).collect()));
        app.set_album_tabs(names(c.album_tabs.iter().map(|t| SharedString::from(t.0.as_str())).collect()));
        self.show_playlist_tab();
    }

    fn set_top_artists(self: &Rc<Self>, c: &yamusic_core::api::Collection) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let w = if app.get_classic() { 186.0 } else { app.get_card_w() };
        let was = self.st.borrow().collection.card_w[0];
        if w != was {
            self.st.borrow_mut().collection.card_w = [w, was];
        }
        let [css, was] = self.st.borrow().collection.card_w;
        let top = Rc::new(VecModel::from(
            c.top_artists
                .iter()
                .map(|a| TopArtistItem {
                    name: a.artist.name.clone().into(),
                    cover: a.artist.cover.as_deref().and_then(|uri| self.images.cached(&yamusic_core::api::pic(uri, self.size_for(css)), self.size_for(was))).unwrap_or_default(),
                    rank: a.position.to_string().into(),
                    trend: match (a.position, a.progress.as_str()) {
                        (1, _) => 0,
                        (_, "up") => 2,
                        (_, "down") => 3,
                        (_, "new") => 4,
                        _ => 1,
                    },
                    time: listen_time(a.seconds).into(),
                    target: target::artist(&a.artist.id).into(),
                })
                .collect::<Vec<_>>(),
        ));
        app.set_top_artists(ModelRc::from(top.clone()));
        for (i, a) in c.top_artists.iter().enumerate() {
            self.load_cover(&top, i, a.artist.cover.as_deref(), css, |r, img| r.cover = img);
        }
        self.show_album_tab();
    }

    /// Обложки под нынешнюю ширину карточек.
    fn refit_covers(self: &Rc<Self>) {
        let w = self.ui().global::<App>().get_card_w();
        if self.st.borrow().collection.card_w[0] != w {
            self.show_my_top();
            self.show_playlist_tab();
        }
    }

    fn show_playlist_tab(self: &Rc<Self>) {
        let Some(data) = self.collection() else { return };
        let Data::Collection(c) = &*data else { return };
        let tab = self.st.borrow().collection.pl_tab.min(c.playlist_tabs.len().saturating_sub(1));
        let pls = c.playlist_tabs.get(tab).map(|t| t.1.clone()).unwrap_or_default();
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_playlist_tab(tab as i32);
        let css = self.st.borrow().collection.card_w[0];
        let rows = pls
            .iter()
            .map(|p| {
                let item = CardItem {
                    title: p.title.clone().into(),
                    playlist_target: target::playlist(&p.uid, &p.kind).into(),
                    line2: if p.description.is_empty() { classic::tracks_or_none(p.track_count) } else { p.description.clone() }.into(),
                    line3: if p.description.is_empty() { String::new() } else { classic::tracks_or_none(p.track_count) }.into(),
                    ..Default::default()
                };
                (item, self.cover(p.covers.first().map(|s| s.as_str()), css, |r: &mut CardItem, img| r.cover = img).into_iter().collect())
            })
            .collect();
        let (mut pls, mut rows): (Vec<_>, Vec<_>) = (pls, rows);
        if app.get_classic() {
            let (likes, row) = self.classic_likes(c);
            pls.insert(0, likes);
            rows.insert(0, row);
        }
        app.set_playlists(self.collection_cards(rows));
        self.st.borrow_mut().collection.playlists = pls;
    }

    fn collection_cards(&self, rows: Vec<(CardItem, Vec<Cover<CardItem>>)>) -> ModelRc<CardItem> {
        let model = CoverModel::new(&self.images, rows);
        model.was.set(self.size_for(self.st.borrow().collection.card_w[1]));
        ModelRc::from(model)
    }

    pub(in crate::gui) fn show_album_tab(self: &Rc<Self>) {
        let Some(data) = self.collection() else { return };
        let Data::Collection(c) = &*data else { return };
        let tab = self.st.borrow().collection.album_tab.min(c.album_tabs.len().saturating_sub(1));
        let mut albums = c.album_tabs.get(tab).map(|t| t.1.clone()).unwrap_or_default();
        self.sort_albums(&mut albums);
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_album_tab(tab as i32);
        let css = self.st.borrow().collection.card_w[0];
        let rows = albums
            .iter()
            .map(|a| {
                let item = CardItem {
                    title: a.title.clone().into(),
                    subtitle: a.artists.clone().into(),
                    line2: a.artists.clone().into(),
                    line3: album_card(a).year.to_lowercase().into(),
                    ..Default::default()
                };
                (item, self.cover(a.cover.as_deref(), css, |r: &mut CardItem, img| r.cover = img).into_iter().collect())
            })
            .collect();
        app.set_albums(self.collection_cards(rows));
        self.st.borrow_mut().collection.albums = albums;
    }

    /// Тост подписки на подкаст, книгу или сказку, как BaseNotificationLike: «Подкаст {название}
    /// добавлен в Коллекцию»; название ведёт на страницу, «Коллекцию» — в коллекцию.
    pub(in crate::gui) fn subscribe_toast(self: &Rc<Self>, kind: &str, title: &str, id: &str, cover: Option<&str>, liked: bool) {
        let (pre, mid) = match (kind, liked) {
            ("audiobook", true) => ("Аудиокнига", "добавлена в"),
            ("audiobook", false) => ("Аудиокнига", "удалена из"),
            ("fairy-tale", true) => ("Сказка", "добавлена в"),
            ("fairy-tale", false) => ("Сказка", "удалена из"),
            (_, true) => ("Подкаст", "добавлен в"),
            (_, false) => ("Подкаст", "удален из"),
        };
        self.toast(pre);
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_toast_title(title.into());
        app.set_toast_mid(crate::i18n::tr(mid).into());
        app.set_toast_link(crate::i18n::tr(if liked { "Коллекцию" } else { "Коллекции" }).into());
        app.set_toast_target(target::album(id).into());
        app.set_toast_cover(Image::default());
        app.set_toast_has_cover(true);
        let size = self.size_for(40.0);
        if let Some(url) = cover.map(|c| yamusic_core::api::pic(c, size)) {
            let w = self.ui.clone();
            self.images.get(&url, size, move |img| {
                if let Some(ui) = w.upgrade() {
                    ui.global::<App>().set_toast_cover(img.clone());
                }
            });
        }
    }
}

/// Привязать колбэки коллекции и закрепов.
pub(super) fn bind(app: &App) {
    app.on_open_pin(|i| with_ctx(|c| c.open_pin(i as usize)));
    app.on_open_pin_menu(|i, x, y| {
        with_ctx(|c| {
            if let Some(pin) = c.st.borrow().collection.pins.get(i as usize) {
                let item = c.menu_entry(&format!("unpin:{}", pin.target), "Открепить", c.ui().global::<Icons>().get_m_unpin(), false);
                c.show_menu(vec![item], x, y, true);
            }
        })
    });
    let refit = Timer::default();
    app.on_card_resized(move || {
        // Окно ещё тянут или меню сворачивается: грузим, когда ширина установится.
        refit.start(TimerMode::SingleShot, Duration::from_millis(200), || with_ctx(|c| c.refit_covers()));
    });
    app.on_open_likes(|| with_ctx(|c| c.navigate(Page::List, Some("likes".into()), true)));
    app.on_open_playlist(|i| {
        with_ctx(|c| {
            let p = c.st.borrow().collection.playlists.get(i as usize).cloned();
            if let Some(p) = p {
                let likes = p.kind == "3" && p.uid == c.st.borrow().uid;
                c.navigate(Page::List, Some(if likes { "likes".into() } else { target::playlist(&p.uid, &p.kind) }), true);
            }
        })
    });
    app.on_open_album(|i| {
        with_ctx(|c| {
            let a = c.st.borrow().collection.albums.get(i as usize).cloned();
            if let Some(a) = a {
                c.navigate(Page::List, Some(target::album(&a.id)), true);
            }
        })
    });
    app.on_open_top_artist(|i| {
        with_ctx(|c| {
            let Some(data) = c.collection() else { return };
            let Data::Collection(col) = &*data else { return };
            let Some(a) = col.top_artists.get(i as usize) else { return };
            c.navigate(Page::Artist, Some(target::artist(&a.artist.id)), true);
        })
    });
    app.on_select_playlist_tab(|i| {
        with_ctx(|c| {
            c.st.borrow_mut().collection.pl_tab = i.max(0) as usize;
            c.show_playlist_tab();
        })
    });
    app.on_select_album_tab(|i| {
        with_ctx(|c| {
            c.st.borrow_mut().collection.album_tab = i.max(0) as usize;
            c.show_album_tab();
        })
    });
    app.on_create_playlist(|| with_ctx(|c| c.create_playlist(crate::i18n::tr("Новый плейлист"))));
    app.on_play_likes_preview(|i| {
        with_ctx(|c| {
            let Some(data) = c.collection() else { return };
            let Data::Collection(col) = &*data else { return };
            let Some(t) = col.likes_preview.get(i as usize).cloned() else { return };
            let full = c.st.borrow().net.as_ref().and_then(|n| n.get("likes")).and_then(|r| r.ok());
            let tracks = match full.as_deref() {
                Some(Data::List(l)) => l.tracks.clone(),
                _ => col.likes_preview.clone(),
            };
            let start = tracks.iter().position(|x| x.id == t.id).unwrap_or(0);
            c.player.send(Cmd::PlayList {
                source: Source::List { kind: ListKind::Likes, id: "likes".into(), title: "Мне нравится".into() },
                tracks,
                start,
                after: After::Wave(Source::Wave),
            });
            c.start();
        })
    });
    app.on_open_stash(|| {
        with_ctx(|c| {
            let Some(data) = c.collection() else { return };
            let Data::Collection(col) = &*data else { return };
            if let Some(t) = col.stash.as_ref().and_then(|b| b.target.clone()) {
                c.open_target(&t, &crate::i18n::tr("Тайник"));
            }
        })
    });
    app.on_play_stash(|i| {
        with_ctx(|c| {
            let Some(data) = c.collection() else { return };
            let Data::Collection(col) = &*data else { return };
            let Some(b) = col.stash.as_ref() else { return };
            let id = b.target.as_deref().unwrap_or_default().trim_start_matches("playlist:").to_string();
            c.play_tracks(b.tracks.clone(), i as usize, ListKind::Playlist, &id, &crate::i18n::tr("Тайник"));
        })
    });
    app.on_like_stash(|i| {
        with_ctx(|c| {
            let Some(data) = c.collection() else { return };
            let Data::Collection(col) = &*data else { return };
            if let Some(t) = col.stash.as_ref().and_then(|b| b.tracks.get(i as usize).cloned()) {
                c.like(t);
            }
        })
    });
    app.on_play_vibe_room(|i| {
        with_ctx(|c| {
            let Some(data) = c.collection() else { return };
            let Data::Collection(col) = &*data else { return };
            let Some(r) = col.vibe_rooms.get(i as usize) else { return };
            if c.ui().global::<App>().get_vibe_room_current() == i {
                c.playback_command(Cmd::PlayPause);
                return;
            }
            c.player.send(Cmd::Wave(Source::Seed { station: r.station(), header: "Моя волна на двоих".into(), title: r.name.clone() }));
            c.start();
        })
    });
    app.on_create_vibe_room(|| {
        with_ctx(|c| {
            let Some(net) = c.st.borrow().net.clone() else { return };
            let generation = crate::gui::session();
            std::thread::spawn(move || match net.api.create_vibe_room() {
                Ok(id) => {
                    let _ = slint::invoke_from_event_loop(move || crate::gui::with_session(generation, |c| {
                        sys::copy_text(&format!("https://music.yandex.ru/multivibe/{id}"));
                        c.toast("Ссылка на Мою волну на двоих скопирована");
                    }));
                }
                Err(e) => net.say(format!("Не удалось создать ссылку: {e}")),
            });
        })
    });
    app.on_open_vibe_room_menu(|i, x, y| {
        with_ctx(|c| {
            let Some(data) = c.collection() else { return };
            let Data::Collection(col) = &*data else { return };
            let Some(r) = col.vibe_rooms.get(i as usize) else { return };
            let item = c.menu_entry(&format!("vibe-room-exit:{}", r.id), "Покинуть Мою волну для двоих", c.ui().global::<Icons>().get_m_bucket(), false);
            c.show_menu(vec![item], x, y, true);
            // «Покинуть Мою волну для двоих» в 275 не влезает.
            c.ui().global::<App>().set_menu_width(320.0);
        })
    });
    app.on_like_preview(|i| {
        with_ctx(|c| {
            let Some(data) = c.collection() else { return };
            let Data::Collection(col) = &*data else { return };
            if let Some(t) = col.likes_preview.get(i as usize).cloned() {
                c.like(t);
            }
        })
    });
}
