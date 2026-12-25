//! Окна классического интерфейса: текст песни, «Добавить в плейлист», название плейлиста.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use slint::{ComponentHandle, Image, ModelRc, SharedString};
use yamusic_core::api::{target, Playlist, Track};
use yamusic_core::data::net_store::Data;

use super::super::covers::{self, CoverModel};
use super::super::{with_ctx, App, AppWindow, Ctx, Dialogs, Page, PickItem};

#[derive(Default)]
struct Pick {
    tracks: Vec<Track>,
    title: String,
    playlists: Vec<Playlist>,
    /// `kind` плейлистов, где трек уже есть.
    has: Option<Vec<String>>,
    data: Option<Arc<Data>>,
    request: Arc<()>,
    filter: String,
}

thread_local! {
    static LYRICS: RefCell<Option<Track>> = const { RefCell::new(None) };
    static PICK: RefCell<Pick> = RefCell::default();
}

/// Строка «Мне нравится» в окне выбора.
const LIKES: &str = "likes";

impl Ctx {
    pub(in crate::gui) fn open_lyrics(self: &Rc<Self>, t: Track) {
        let ui = self.ui();
        let d = ui.global::<Dialogs>();
        let title = if t.version.is_empty() { t.title.clone() } else { format!("{} ({})", t.title, t.version) };
        d.set_lyrics_title(title.into());
        d.set_lyrics_artists(t.artists.clone().into());
        d.set_lyrics_text(SharedString::new());
        d.set_lyrics_writers(SharedString::new());
        d.set_lyrics_width(0.0);
        d.set_lyrics_cover(Image::default());
        let size = self.size_for(74.0);
        let url = t.cover_url(size);
        let id = t.id.clone();
        // Трек запоминается до запроса обложки: при попадании в кэш колбэк вызывается сразу.
        LYRICS.set(Some(t));
        if let Some(url) = url {
            let weak = self.ui.clone();
            self.images.get(&url, size, move |img| {
                let shown = LYRICS.with_borrow(|l| l.as_ref().is_some_and(|t| t.id == id));
                if let Some(ui) = weak.upgrade().filter(|_| shown) {
                    ui.global::<Dialogs>().set_lyrics_cover(img.clone());
                }
            });
        }
        d.set_lyrics_open(true);
        self.show_lyrics();
    }

    fn show_lyrics(&self) {
        let (net, id) = (self.st.borrow().net.clone(), LYRICS.with_borrow(|l| l.as_ref().map(|t| t.id.clone())));
        let (Some(net), Some(id)) = (net, id) else { return };
        let ui = self.ui();
        let d = ui.global::<Dialogs>();
        let data = net.get(&format!("lyrics:{id}"));
        d.set_lyrics_loading(data.is_none());
        let Some(Ok(data)) = data else { return };
        let Data::Lyrics(l) = &*data else { return };
        let text = if l.synced.is_empty() {
            l.text.join("\n")
        } else {
            l.synced.iter().map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n")
        };
        d.set_lyrics_width(text.lines().map(|line| super::text_width(line, false)).fold(0.0, f32::max));
        d.set_lyrics_text(text.trim().into());
        d.set_lyrics_writers(l.writers.clone().into());
    }

    /// Окно «Добавить в плейлист» для треков.
    pub(in crate::gui) fn open_picker(self: &Rc<Self>, tracks: Vec<Track>, title: String) {
        if let Some(net) = &self.st.borrow().net {
            net.forget_failed("playlists");
        }
        PICK.set(Pick { tracks, title, ..Pick::default() });
        let ui = self.ui();
        let d = ui.global::<Dialogs>();
        d.set_picker(ModelRc::default());
        d.set_picker_open(true);
        self.show_picker();
    }

    fn show_picker(&self) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let Some(Ok(data)) = net.get("playlists") else { return };
        let Data::Playlists(all) = &*data else { return };
        let uid = self.st.borrow().uid.clone();
        let own: Vec<Playlist> = all.iter().filter(|p| p.uid == uid && p.kind != "3").cloned().collect();
        // Список мог ещё не загрузиться к моменту открытия окна.
        let check = PICK.with_borrow_mut(|p| {
            if p.data.as_ref().is_some_and(|old| Arc::ptr_eq(old, &data)) {
                return None;
            }
            p.data = Some(data);
            p.request = Arc::new(());
            p.has = None;
            let [track] = p.tracks.as_slice() else { return None };
            Some((track.id.clone(), p.request.clone()))
        });
        if let Some((id, request)) = check.filter(|_| !own.is_empty()) {
            let generation = crate::gui::session();
            let kinds: Vec<_> = own.iter().map(|p| p.kind.clone()).collect();
            std::thread::spawn(move || {
                let result = net.api.playlists_with_track(&uid, &kinds, &id);
                let _ = slint::invoke_from_event_loop(move || crate::gui::with_session(generation, |c| {
                    if !c.ui().global::<Dialogs>().get_picker_open() || !PICK.with_borrow(|p| Arc::ptr_eq(&p.request, &request)) {
                        return;
                    }
                    match result {
                        Ok(has) => {
                            PICK.with_borrow_mut(|p| p.has = Some(has));
                            c.show_picker();
                        }
                        Err(e) => net.say(format!("Не удалось проверить плейлисты: {e}")),
                    }
                }));
            });
        }
        let (has, filter) = PICK.with_borrow(|p| (p.has.clone().unwrap_or_default(), p.filter.to_lowercase()));
        let mut rows = Vec::new();
        if let Some(Data::Collection(c)) = self.collection().as_deref() {
            let (_, (item, covers)) = self.classic_likes(c);
            let row = PickItem { id: LIKES.into(), title: item.title, line2: item.line2, ..Default::default() };
            let covers = covers.into_iter().map(|c| covers::Cover { url: c.url, px: c.px, set: |r: &mut PickItem, img| r.cover = img }).collect();
            rows.push((row, covers));
        }
        for p in &own {
            let row = PickItem {
                id: p.kind.clone().into(),
                title: p.title.clone().into(),
                line2: super::tracks_or_none(p.track_count).into(),
                liked: has.contains(&p.kind),
                ..Default::default()
            };
            let cover = self.cover(p.covers.first().map(String::as_str), 40.0, |r: &mut PickItem, img| r.cover = img);
            rows.push((row, cover.into_iter().collect()));
        }
        rows.retain(|(r, _)| r.title.to_lowercase().contains(&filter));
        PICK.with_borrow_mut(|p| p.playlists = own);
        self.ui().global::<Dialogs>().set_picker(ModelRc::from(CoverModel::new(&self.images, rows)));
    }

    fn pick(self: &Rc<Self>, id: &str) {
        self.ui().global::<Dialogs>().set_picker_open(false);
        let Some(net) = self.st.borrow().net.clone() else { return };
        let picked = PICK.take();
        if id == LIKES {
            for t in picked.tracks.into_iter().filter(|t| !self.player.is_liked(&t.id)) {
                self.like(t);
            }
        } else if picked.has.iter().flatten().any(|kind| kind == id) {
            self.toast("Трек уже есть в этом плейлисте");
        } else if let Some(pl) = picked.playlists.iter().find(|p| p.kind == id) {
            if let (None, [track]) = (&picked.has, picked.tracks.as_slice()) {
                Self::check_and_add_track(net, pl.clone(), track.clone(), picked.title);
            } else {
                net.add_to_playlist(pl, picked.tracks, picked.title);
            }
        }
    }

    /// Новый плейлист с треками из окна. Название, которое уже есть, выбирает тот плейлист.
    fn pick_new(self: &Rc<Self>, title: &str) {
        let title = title.trim().to_string();
        if title.is_empty() {
            return;
        }
        if PICK.with_borrow(|p| p.data.is_none()) {
            self.toast("Список плейлистов ещё не загружен. Попробуйте ещё раз.");
            if let Some(net) = &self.st.borrow().net {
                net.forget_failed("playlists");
            }
            self.show_picker();
            return;
        }
        let same = PICK.with_borrow(|p| p.playlists.iter().find(|p| p.title == title).map(|p| p.kind.clone()));
        if let Some(kind) = same {
            return self.pick(&kind);
        }
        self.ui().global::<Dialogs>().set_picker_open(false);
        let Some(net) = self.st.borrow().net.clone() else { return };
        let picked = PICK.take();
        std::thread::spawn(move || match net.api.create_playlist(&net.uid, &title) {
            Ok(pl) => {
                net.refresh("collection");
                net.add_to_playlist(&pl, picked.tracks, picked.title);
            }
            Err(e) => net.say(format!("Не удалось создать плейлист: {e}")),
        });
    }

    /// Окно с вопросом про открытый плейлист: rename, describe или delete.
    pub(in crate::gui) fn open_prompt(&self, kind: &str) {
        let ui = self.ui();
        let (app, d) = (ui.global::<App>(), ui.global::<Dialogs>());
        let Some((uid, playlist, _)) = self.own_playlist() else { return };
        self.st.borrow_mut().list.prompt_playlist = Some((uid, playlist));
        let title = app.get_list_title();
        let (text, value) = match kind {
            "rename" => (crate::i18n::tr("Измените название плейлиста {0}"), title.clone()),
            "describe" => (title.to_string(), app.get_list_desc_raw()),
            _ => (crate::i18n::tr("Точно удалить плейлист {0}?"), SharedString::new()),
        };
        d.set_prompt_text(text.replace("{0}", &title).into());
        d.set_prompt_value(value);
        d.set_prompt(kind.into());
    }

    pub(in crate::gui) fn dismiss_dialogs(&self) {
        let ui = self.ui();
        let d = ui.global::<Dialogs>();
        self.st.borrow_mut().list.prompt_playlist = None;
        d.set_prompt(SharedString::new());
        d.set_prompt_value(SharedString::new());
        d.set_picker_open(false);
        d.set_picker(ModelRc::default());
        d.set_lyrics_open(false);
        PICK.set(Pick::default());
        LYRICS.set(None);
    }

    fn accept_prompt(self: &Rc<Self>, text: &str) {
        let ui = self.ui();
        let d = ui.global::<Dialogs>();
        let kind = d.get_prompt();
        d.set_prompt(SharedString::new());
        d.set_prompt_value(SharedString::new());
        let target = self.st.borrow_mut().list.prompt_playlist.take();
        if kind != "create" && (target.is_none() || target != self.own_playlist().map(|(uid, kind, _)| (uid, kind))) {
            return;
        }
        match kind.as_str() {
            "create" if !text.trim().is_empty() => self.create_playlist(text.trim().to_string()),
            "rename" => self.list_save("name", text.to_string()),
            "describe" => self.list_save("description", text.to_string()),
            "delete" => self.list_delete(),
            _ => {}
        }
    }

    /// Пришли данные: открытые окна перечитывают своё.
    pub(in crate::gui) fn refresh_dialogs(&self) {
        let ui = self.ui();
        let d = ui.global::<Dialogs>();
        if d.get_lyrics_open() {
            self.show_lyrics();
        }
        if d.get_picker_open() {
            self.show_picker();
        }
    }

    /// Esc закрывает верхнее окно.
    pub(in crate::gui) fn close_dialog(&self) -> bool {
        let ui = self.ui();
        let d = ui.global::<Dialogs>();
        if !d.get_prompt().is_empty() {
            self.st.borrow_mut().list.prompt_playlist = None;
            d.set_prompt(SharedString::new());
            d.set_prompt_value(SharedString::new());
        } else if d.get_picker_open() {
            d.set_picker_open(false);
        } else if d.get_lyrics_open() {
            d.set_lyrics_open(false);
        } else {
            return false;
        }
        true
    }
}

pub(in crate::gui) fn register(ui: &AppWindow) {
    let d = ui.global::<Dialogs>();
    d.on_lyrics_artist(|| {
        with_ctx(|c| {
            let artist = LYRICS.with_borrow(|l| l.as_ref().and_then(|t| t.artist_list.first().map(|a| a.id.clone())));
            if let Some(id) = artist {
                c.ui().global::<App>().set_fullscreen(false);
                c.navigate(Page::Artist, Some(target::artist(&id)), true);
            }
        })
    });
    d.on_picker_filter(|text| {
        PICK.with_borrow_mut(|p| p.filter = text.trim().to_string());
        with_ctx(|c| c.show_picker());
    });
    d.on_picker_pick(|id| with_ctx(|c| c.pick(&id)));
    d.on_picker_create(|title| with_ctx(|c| c.pick_new(&title)));
    d.on_prompt_accept(|text| with_ctx(|c| c.accept_prompt(&text)));
}
