//! Страница «Радио» классического интерфейса: плитки волн и станции по группам.

use std::rc::Rc;

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use yamusic_core::api::{RadioStation, WAVE};
use yamusic_core::config::log;
use yamusic_core::player::{Cmd, Source};

use super::super::player_ui::rgb;
use super::super::{with_ctx, App, Ctx, Page, RadioGroup, RadioItem};

/// Типы станций и заголовки групп в порядке показа.
const GROUPS: [(&str, &str); 4] = [("genre", "Жанры"), ("mood", "Настроения"), ("activity", "Занятия"), ("epoch", "Эпохи")];

/// Цвет станции `user:onyourwave` в rotor/stations/dashboard.
const WAVE_COLOR: [u8; 3] = [0x2a, 0xa7, 0x5b];


impl Ctx {
    /// Открыть «Радио» или поджанры станции `genre`.
    pub(in crate::gui) fn enter_radio(self: &Rc<Self>, genre: Option<String>) {
        {
            let mut st = self.st.borrow_mut();
            st.classic.radio.genre = genre;
            st.classic.radio.requested = false;
            st.classic.radio.shown = false;
        }
        self.sync_radio(&self.player.state().source);
    }

    pub(in crate::gui) fn release_radio(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.classic.radio.shown = false;
            st.classic.radio.genre = None;
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_radio_tiles(ModelRc::default());
        app.set_radio_groups(ModelRc::default());
    }

    pub(in crate::gui) fn sync_radio(self: &Rc<Self>, source: &Source) {
        let ui = self.ui();
        let app = ui.global::<App>();
        if !app.get_classic() || app.get_page() != Page::Wave {
            return;
        }
        let started = self.st.borrow().started;
        let station = source.station().filter(|_| started).unwrap_or_default();
        if app.get_radio_current() != station {
            app.set_radio_current(station.into());
        }
        if self.st.borrow().classic.radio.stations.is_none() {
            self.load_radio();
        }
        let shown = std::mem::replace(&mut self.st.borrow_mut().classic.radio.shown, true);
        if !shown {
            self.show_radio();
        }
    }

    fn load_radio(&self) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        if std::mem::replace(&mut self.st.borrow_mut().classic.radio.requested, true) {
            return;
        }
        let generation = crate::gui::session();
        std::thread::spawn(move || {
            let tiles = net.api.radio_dashboard();
            let stations = net.api.radio_stations();
            let _ = slint::invoke_from_event_loop(move || {
                crate::gui::with_session(generation, |c| {
                    match tiles {
                        Ok(tiles) => c.st.borrow_mut().classic.radio.tiles = tiles,
                        Err(e) => log(format!("rotor/stations/dashboard: {e}")),
                    }
                    match stations {
                        Ok(stations) => {
                            let mut st = c.st.borrow_mut();
                            st.classic.radio.stations = Some(stations);
                            st.classic.radio.shown = false;
                        }
                        Err(e) => log(format!("rotor/stations/list: {e}")),
                    }
                })
            });
        });
    }

    fn show_radio(&self) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let (tiles, all, genre) = {
            let st = self.st.borrow();
            (st.classic.radio.tiles.clone(), st.classic.radio.stations.clone().unwrap_or_default(), st.classic.radio.genre.clone())
        };
        let items = tiles.iter().map(|s| RadioItem {
            id: s.id.as_str().into(),
            name: s.name.as_str().into(),
            color: rgb(s.color.unwrap_or(WAVE_COLOR)),
            ..Default::default()
        });
        let model = Rc::new(VecModel::from(items.collect::<Vec<_>>()));
        for (i, s) in tiles.iter().enumerate() {
            self.load_cover(&model, i, s.icon.as_deref(), 192.0, |r, img| r.image = img);
        }
        let tiles = model;
        app.set_radio_tiles(ModelRc::from(tiles));

        let genre = genre.and_then(|id| all.iter().find(|s| s.id == id));
        app.set_radio_genre(genre.map(|s| s.name.as_str()).unwrap_or_default().into());
        let groups: Vec<RadioGroup> = match genre {
            Some(g) => vec![self.radio_group("", std::iter::once(g).chain(children(&all, &g.id)).collect(), &[])],
            None => GROUPS
                .iter()
                .map(|(kind, name)| {
                    let stations = all.iter().filter(|s| s.kind() == *kind && s.parent.is_none()).collect();
                    self.radio_group(&crate::i18n::tr(name), stations, &all)
                })
                .filter(|g| g.stations.row_count() > 0)
                .collect(),
        };
        app.set_radio_groups(ModelRc::new(VecModel::from(groups)));
    }

    /// `all` — где искать поджанры; у пустого списка стрелок нет.
    fn radio_group(&self, name: &str, stations: Vec<&RadioStation>, all: &[RadioStation]) -> RadioGroup {
        let model = Rc::new(VecModel::from(
            stations
                .iter()
                .map(|s| RadioItem {
                    id: s.id.as_str().into(),
                    name: s.name.as_str().into(),
                    color: rgb(s.color.unwrap_or(WAVE_COLOR)),
                    more: children(all, &s.id).next().is_some(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ));
        for (i, s) in stations.iter().enumerate() {
            self.load_cover(&model, i, s.icon.as_deref(), 48.0, |r, img| r.image = img);
        }
        RadioGroup { name: name.into(), stations: ModelRc::from(model) }
    }

    fn play_station(self: &Rc<Self>, id: &str, name: &str) {
        self.st.borrow_mut().wave.tune_seeds.clear();
        let source = if id == WAVE {
            Source::Wave
        } else {
            Source::Seed { station: id.into(), header: "Моя волна".into(), title: name.into() }
        };
        self.player.send(Cmd::Wave(source));
        self.start();
    }
}

fn children<'a>(all: &'a [RadioStation], id: &'a str) -> impl Iterator<Item = &'a RadioStation> {
    all.iter().filter(move |s| s.parent.as_deref() == Some(id))
}

pub(in crate::gui) fn register(app: &App) {
    app.on_play_station(|id, name| with_ctx(|c| c.play_station(&id, &name)));
    app.on_open_subgenres(|id| with_ctx(|c| c.navigate(Page::Wave, Some(id.to_string()), true)));
}
