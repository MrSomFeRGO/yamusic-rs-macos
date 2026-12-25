//! Страница исполнителя.

use std::rc::Rc;
use std::sync::Arc;

use slint::{Color, ComponentHandle};
use yamusic_core::api::target;
use yamusic_core::data::net_store::Data;
use yamusic_core::fmt::{plural_word as plural, tracks_word};
use yamusic_core::player::{Cmd, ListKind, Source};

use crate::gui::{with_ctx, App, Ctx, Page};

/// Картинка блока «Знакомое вам» на странице исполнителя — адрес из FamiliarYou оригинала.
const FAMILIAR_COVER: &str = "avatars.mds.yandex.net/get-music-misc/2419084/img.65faec7dd0866004f49a38bc/%%";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reaction {
    Like,
    Dislike,
}

impl Ctx {
    pub(in crate::gui) fn refresh_artist(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let (net, key) = {
            let st = self.st.borrow();
            (st.net.clone(), st.artist.key.clone())
        };
        let (Some(net), Some(key)) = (net, key) else { return };
        match net.get(&key) {
            None => app.set_ar_loading(true),
            Some(Err(e)) => {
                app.set_ar_loading(false);
                self.toast(format!("Не удалось загрузить исполнителя: {e}"));
            }
            Some(Ok(data)) => {
                app.set_ar_loading(false);
                if self.st.borrow().artist.shown.as_ref().is_some_and(|d| Arc::ptr_eq(d, &data)) {
                    return;
                }
                self.st.borrow_mut().artist.shown = Some(data.clone());
                let Data::Artist(a) = &*data else { return };
                app.set_ar_name(a.name.clone().into());
                app.set_ar_listeners(a.listeners.map(yamusic_core::fmt::listeners_word).unwrap_or_default().into());
                app.set_ar_tint(a.color.map(|c| Color::from_argb_u8(178, c[0], c[1], c[2])).unwrap_or(Color::from_argb_u8(0, 0, 0, 0)));
                app.set_ar_liked(self.st.borrow().artist.liked.contains(&a.id));
                self.load_disliked_artists();
                app.set_ar_pinned(self.st.borrow().collection.pins.iter().any(|p| p.target == key));
                app.set_ar_popular(self.track_model(&a.popular));
                let fam = if a.familiar_tracks > 0 {
                    let mut s = tracks_word(a.familiar_tracks);
                    if a.familiar_albums > 0 {
                        s.push_str(&format!(" • {} {}", a.familiar_albums, plural(a.familiar_albums, "альбом", "альбома", "альбомов")));
                    }
                    s
                } else {
                    String::new()
                };
                if !fam.is_empty() && app.get_ar_familiar_cover().size().width == 0 {
                    let size = self.size_for(58.0);
                    let weak = self.ui.clone();
                    self.images.get(&yamusic_core::api::pic(FAMILIAR_COVER, size), size, move |img| {
                        if let Some(ui) = weak.upgrade() {
                            ui.global::<App>().set_ar_familiar_cover(img.clone());
                        }
                    });
                }
                app.set_ar_familiar(fam.into());
                app.set_ar_release(self.card_model("ar-release", a.release.as_slice(), 204.0));
                app.set_ar_studio(self.card_model("ar-studio", &a.studio, 191.0));
                app.set_ar_albums(self.card_model("ar-albums", &a.albums, 191.0));
                app.set_ar_playlists(self.card_model("ar-playlists", &a.playlists, 191.0));
                app.set_ar_compilations(self.card_model("ar-compilations", &a.compilations, 191.0));
                app.set_ar_similar(self.card_model("ar-similar", &a.similar, 191.0));
                if let Some(uri) = &a.cover {
                    let size = self.size_for(204.0);
                    let w = self.ui.clone();
                    let k = key.clone();
                    self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
                        with_ctx(|c| {
                            if c.st.borrow().artist.key.as_deref() == Some(k.as_str()) {
                                if let Some(ui) = w.upgrade() {
                                    ui.global::<App>().set_ar_cover(img.clone());
                                }
                            }
                        })
                    });
                }
                self.st.borrow_mut().artist.tracks = a.popular.clone();
                self.update_artist_current();
            }
        }
    }

    pub(in crate::gui) fn current_artist(&self) -> Option<(String, String)> {
        let data = self.st.borrow().artist.shown.clone()?;
        let Data::Artist(a) = &*data else { return None };
        Some((a.id.clone(), a.name.clone()))
    }

    pub(in crate::gui) fn update_artist_current(&self) {
        let s = self.player.state();
        let cur = s.track.as_ref().and_then(|t| self.st.borrow().artist.tracks.iter().position(|x| x.id == t.id));
        self.ui().global::<App>().set_ar_current(cur.map(|i| i as i32).unwrap_or(-1));
        self.update_source(&s.source);
    }

    pub(in crate::gui) fn play_artist(self: &Rc<Self>, id: &str, name: &str, start: Option<String>) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let request = self.new_play_request();
        net.load_artist_queue(id, name, start, move |cmd| {
            let _ = slint::invoke_from_event_loop(move || with_ctx(|c| {
                if c.play_request.get() == request {
                    c.player.send(cmd);
                    c.start();
                }
            }));
        });
    }

    fn load_disliked_artists(self: &Rc<Self>) {
        if self.st.borrow().artist.disliked.is_some() {
            return;
        }
        let Some(net) = self.st.borrow().net.clone() else { return };
        let uid = self.st.borrow().uid.clone();
        let generation = crate::gui::session();
        std::thread::spawn(move || {
            let Ok(list) = net.api.disliked_artists(&uid) else { return };
            let mut ids: std::collections::HashSet<_> = list.into_iter().map(|a| a.id).collect();
            let _ = slint::invoke_from_event_loop(move || crate::gui::with_session(generation, |c| {
                let mut st = c.st.borrow_mut();
                for (id, disliked) in st.artist.dislike_changes.drain() {
                    if disliked {
                        ids.insert(id);
                    } else {
                        ids.remove(&id);
                    }
                }
                st.artist.disliked.get_or_insert(ids);
            }));
        });
    }

    pub(in crate::gui) fn artist_disliked(&self, id: &str) -> bool {
        let st = self.st.borrow();
        st.artist.disliked.as_ref().map_or_else(|| st.artist.dislike_changes.get(id) == Some(&true), |set| set.contains(id))
    }

    fn artist_choice(&self, id: &str) -> Option<Reaction> {
        if self.artist_disliked(id) {
            Some(Reaction::Dislike)
        } else {
            self.st.borrow().artist.liked.contains(id).then_some(Reaction::Like)
        }
    }

    pub(in crate::gui) fn artist_reaction(&self, id: String, name: String, dislike: bool) {
        if self.st.borrow().net.is_none() { return; }
        let saved = self.artist_choice(&id);
        let kind = if dislike { Reaction::Dislike } else { Reaction::Like };
        let wanted = (saved != Some(kind)).then_some(kind);
        self.set_artist_reaction(&id, wanted);
        // Пока запрос в пути, в интерфейсе хранится последний выбор.
        if self.st.borrow_mut().artist.pending.insert(id.clone()) {
            self.save_artist_reaction(id, name, saved, wanted);
        }
    }

    fn save_artist_reaction(&self, id: String, name: String, saved: Option<Reaction>, sent: Option<Reaction>) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let generation = crate::gui::session();
        let dislike = sent.or(saved) == Some(Reaction::Dislike);
        let remove = sent.is_none();
        std::thread::spawn(move || {
            let result = if dislike {
                net.api.dislike_artist(&net.uid, &id, remove)
            } else {
                net.api.like_entity(&net.uid, "artists", &id, remove)
            };
            let _ = slint::invoke_from_event_loop(move || crate::gui::with_session(generation, |c| {
                let wanted = c.artist_choice(&id);
                let confirmed = if result.is_ok() { sent } else { saved };
                if wanted != sent && wanted != confirmed {
                    return c.save_artist_reaction(id, name, confirmed, wanted);
                }
                c.st.borrow_mut().artist.pending.remove(&id);
                match result {
                    Err(e) => {
                        c.set_artist_reaction(&id, saved);
                        net.say(format!("Не удалось сохранить: {e}"));
                    }
                    Ok(()) if dislike && remove => net.say(format!("{name} убран из «Не нравится»")),
                    Ok(()) if dislike => net.say(format!("{name}: не нравится")),
                    Ok(()) if remove => net.say(format!("{name} удалён из коллекции")),
                    Ok(()) => net.say(format!("{name} в коллекции")),
                }
            }));
        });
    }

    fn set_artist_reaction(&self, id: &str, choice: Option<Reaction>) {
        let liked = choice == Some(Reaction::Like);
        let disliked = choice == Some(Reaction::Dislike);
        let mut st = self.st.borrow_mut();
        if liked {
            st.artist.liked.insert(id.to_string());
        } else {
            st.artist.liked.remove(id);
        }
        if let Some(set) = &mut st.artist.disliked {
            if disliked {
                set.insert(id.to_string());
            } else {
                set.remove(id);
            }
        } else {
            st.artist.dislike_changes.insert(id.to_string(), disliked);
        }
        drop(st);
        if self.current_artist().is_some_and(|(current, _)| current == id) {
            self.ui().global::<App>().set_ar_liked(liked);
        }
    }
}

/// Привязать колбэки страницы исполнителя.
pub(super) fn bind(app: &App) {
    app.on_artist_play(|| {
        with_ctx(|c| {
            let Some((id, name)) = c.current_artist() else { return };
            if c.ui().global::<App>().get_ar_source() {
                return c.playback_command(Cmd::PlayPause);
            }
            c.play_artist(&id, &name, None);
        })
    });
    app.on_artist_play_track(|i| {
        with_ctx(|c| {
            let Some((id, name)) = c.current_artist() else { return };
            let Ok(i) = usize::try_from(i) else { return };
            let Some(track_id) = c.st.borrow().artist.tracks.get(i).map(|track| track.id.clone()) else { return };
            let state = c.player.state();
            if matches!(&state.source, Source::List { kind: ListKind::Artist, id: current, .. } if current == &id)
                && state.track.as_ref().is_some_and(|track| track.id == track_id) {
                return c.playback_command(Cmd::PlayPause);
            }
            c.play_artist(&id, &name, Some(track_id));
        })
    });
    app.on_artist_like_track(|i| {
        with_ctx(|c| {
            let Some(t) = c.st.borrow().artist.tracks.get(i.max(0) as usize).cloned() else { return };
            c.like(t);
        })
    });
    app.on_artist_like(|| {
        with_ctx(|c| {
            let Some((id, name)) = c.current_artist() else { return };
            c.artist_reaction(id, name, false);
        })
    });
    app.on_artist_pin(|| {
        with_ctx(|c| {
            if let Some((id, _)) = c.current_artist() {
                c.toggle_pin(target::artist(&id));
            }
        })
    });
    app.on_artist_familiar(|| {
        with_ctx(|c| {
            if let Some((id, _)) = c.current_artist() {
                c.navigate(Page::List, Some(format!("familiar:{id}")), true);
            }
        })
    });
    app.on_artist_trailer(|| {
        with_ctx(|c| {
            if let Some((id, _)) = c.current_artist() {
                c.play_trailer(format!("artists/{id}"));
            }
        })
    });
}
