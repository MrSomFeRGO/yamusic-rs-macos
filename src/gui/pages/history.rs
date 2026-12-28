//! Страница «История»: дни, группы и треки лежат одной моделью строк, а рисуются только
//! те, что попали на экран.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use slint::{ComponentHandle, ModelRc, VecModel};
use yamusic_core::api::Track;
use yamusic_core::api::history::{Day, Group, Kind};
use yamusic_core::data::net_store::Data;
use yamusic_core::player::{Cmd, ListKind, Source};

use crate::gui::covers::{Cover, CoverModel};
use crate::gui::{with_ctx, App, Ctx, HistRow, HistTab};
use crate::gui::player_ui::rgb;

#[derive(Clone, Copy)]
enum Row {
    Day,
    Group(usize, usize),
    Track(usize, usize, usize),
}

#[derive(Default)]
struct HistState {
    shown: Option<Arc<Data>>,
    rows: Vec<Row>,
    ys: Vec<f32>,
    ends: Vec<f32>,
    tabs: Vec<f32>,
    /// Прокрутка и высота окна прокрутки.
    view: (f32, f32),
}

thread_local! {
    static HS: RefCell<HistState> = RefCell::new(HistState { view: (0.0, 800.0), ..Default::default() });
}

/// Запас строк за краем экрана, в пикселях.
const MARGIN: f32 = 200.0;

fn days(data: &Data) -> &[Day] {
    match data {
        Data::History(d) => d,
        _ => &[],
    }
}

fn group_matches(g: &Group, source: &Source, uid: &str) -> bool {
    match (g.kind, source) {
        (Kind::Album, Source::List { kind: ListKind::Album, id, .. }) => g.target.strip_prefix("album:") == Some(id.as_str()),
        (Kind::Playlist, Source::List { kind: ListKind::Playlist, id, .. }) => g.target.strip_prefix("playlist:") == Some(id.as_str()),
        (Kind::Playlist, Source::List { kind: ListKind::Likes, .. }) => !uid.is_empty() && g.target == yamusic_core::api::target::playlist(uid, 3),
        (Kind::Artist, Source::List { kind: ListKind::Artist, id, .. }) => g.target.strip_prefix("artist:") == Some(id.as_str()),
        (Kind::Wave, Source::Wave) => g.target == yamusic_core::api::WAVE,
        (Kind::Wave, Source::Seed { station, .. }) => g.target == *station,
        (_, Source::List { kind: ListKind::Tracks, id, title }) if id == "history" => !matches!(g.kind, Kind::Album | Kind::Playlist) && g.title == *title,
        _ => false,
    }
}

fn find_current(days: &[Day], rows: &[Row], source: &Source, track_id: &str, uid: &str) -> Option<usize> {
    let mut fallback = None;
    for (i, row) in rows.iter().enumerate() {
        let Row::Track(d, g, t) = *row else { continue };
        let Some(group) = days.get(d).and_then(|day| day.groups.get(g)) else { continue };
        let Some(track) = group.tracks.get(t) else { continue };
        if track.id != track_id {
            continue;
        }
        if group_matches(group, source, uid) {
            return Some(i);
        }
        fallback.get_or_insert(i);
    }
    fallback
}

impl Ctx {
    pub(in crate::gui) fn enter_history(self: &Rc<Self>) {
        if let Some(net) = self.st.borrow().net.clone() {
            if net.peek("history").is_some() {
                net.refresh("history");
            }
        }
        self.refresh_history();
    }

    pub(in crate::gui) fn refresh_history(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let Some(net) = self.st.borrow().net.clone() else { return };
        match net.get("history") {
            None => app.set_hist_loading(HS.with(|h| h.borrow().shown.is_none())),
            Some(Err(e)) => {
                app.set_hist_loading(false);
                self.toast(format!("Не удалось загрузить историю: {e}"));
            }
            Some(Ok(data)) => {
                app.set_hist_loading(false);
                if HS.with(|h| h.borrow().shown.as_ref().is_some_and(|d| Arc::ptr_eq(d, &data))) {
                    return;
                }
                self.show_history(data);
            }
        }
    }

    fn show_history(self: &Rc<Self>, data: Arc<Data>) {
        let today = chrono::Local::now().date_naive();
        let (mut items, mut rows, mut ys, mut ends, mut tabs, mut tab_titles) = (vec![], vec![], vec![], vec![], vec![], vec![]);
        let mut push = |r: HistRow, cover: Option<Cover<HistRow>>, row: Row, h: f32| {
            ys.push(r.y);
            ends.push(r.y + h);
            items.push((r, cover.into_iter().collect()));
            rows.push(row);
        };
        let mut y = 16.0;
        for (di, d) in days(&data).iter().enumerate() {
            if di > 0 {
                y += 32.0;
            }
            let (tab, title) = yamusic_core::api::history::day_titles(&d.date, today);
            tabs.push(y);
            tab_titles.push(HistTab { title: tab.into(), y });
            push(HistRow { kind: 0, y, title: title.into(), ..Default::default() }, None, Row::Day, 26.0);
            y += 42.0;
            for (gi, g) in d.groups.iter().enumerate() {
                if gi > 0 {
                    y += 24.0;
                }
                if g.kind != Kind::Other {
                    let label = match g.kind {
                        Kind::Album => "Альбом",
                        Kind::Playlist => "Плейлист",
                        Kind::Artist => "Исполнитель",
                        _ => "",
                    };
                    let h = if label.is_empty() { 58.0 } else { 88.0 };
                    let row = HistRow {
                        kind: 1,
                        y,
                        title: g.title.as_str().into(),
                        subtitle: g.subtitle.as_str().into(),
                        label: label.into(),
                        round: matches!(g.kind, Kind::Wave | Kind::Artist),
                        bg: g.bg.map(rgb).unwrap_or_default(),
                        arrow: g.kind != Kind::Wave,
                        ..Default::default()
                    };
                    let cover = self.cover(g.cover.as_deref(), 58.0, |r: &mut HistRow, img| r.cover = img);
                    push(row, cover, Row::Group(di, gi), h);
                    y += h + 12.0;
                }
                let album = g.kind == Kind::Album;
                for (ti, t) in g.tracks.iter().enumerate() {
                    let row = HistRow {
                        kind: if album { 3 } else { 2 },
                        y,
                        pos: t.position.map(|p| p.to_string()).unwrap_or_default().into(),
                        item: self.track_item(t),
                        ..Default::default()
                    };
                    let cover = (!album).then(|| self.cover(t.cover.as_deref(), 40.0, |r: &mut HistRow, img| r.item.cover = img)).flatten();
                    push(row, cover, Row::Track(di, gi, ti), 56.0);
                    y += 56.0;
                }
            }
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        HS.with(|h| {
            let mut h = h.borrow_mut();
            h.shown = Some(data);
            (h.rows, h.ys, h.ends, h.tabs) = (rows, ys, ends, tabs);
        });
        app.set_hist_rows(ModelRc::from(CoverModel::new(&self.images, items)));
        app.set_hist_tabs(ModelRc::from(Rc::new(VecModel::from(tab_titles))));
        app.set_hist_height(y + 40.0);
        self.hist_window();
        self.update_history_current();
    }

    pub(in crate::gui) fn update_history_current(&self) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let cur = if self.st.borrow().started {
            let s = self.player.state();
            let uid = self.st.borrow().uid.clone();
            s.track.as_ref().and_then(|t| {
                HS.with(|h| {
                    let h = h.borrow();
                    let data = h.shown.as_ref()?;
                    find_current(days(data), &h.rows, &s.source, &t.id, &uid)
                })
            })
        } else {
            None
        };
        app.set_hist_current(cur.map(|i| i as i32).unwrap_or(-1));
    }

    pub(in crate::gui) fn release_history(&self) {
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_hist_count(0);
        app.set_hist_current(-1);
        app.set_hist_rows(ModelRc::default());
        app.set_hist_tabs(ModelRc::default());
        HS.with(|h| {
            let view = h.borrow().view;
            *h.borrow_mut() = HistState { view: (0.0, view.1), ..Default::default() };
        });
    }

    /// Какие строки на экране и какой день выбран во вкладках.
    fn hist_window(&self) {
        let (first, count, tab) = HS.with(|h| {
            let h = h.borrow();
            let (top, height) = h.view;
            let first = h.ends.partition_point(|&e| e < top - MARGIN);
            let last = h.ys.partition_point(|&y| y < top + height + MARGIN);
            let tab = h.tabs.partition_point(|&y| y <= top + 40.0).saturating_sub(1);
            (first, last.saturating_sub(first), tab)
        });
        let ui = self.ui();
        let app = ui.global::<App>();
        if app.get_hist_first() != first as i32 || app.get_hist_count() != count as i32 {
            app.set_hist_first(first as i32);
            app.set_hist_count(count as i32);
        }
        app.set_hist_tab(tab as i32);
    }

    fn hist_row(&self, i: usize) -> Option<(Arc<Data>, Row)> {
        HS.with(|h| {
            let h = h.borrow();
            Some((h.shown.clone()?, *h.rows.get(i)?))
        })
    }

    pub(in crate::gui) fn history_track(&self, i: usize) -> Option<Track> {
        let (data, Row::Track(d, g, t)) = self.hist_row(i)? else { return None };
        days(&data).get(d)?.groups.get(g)?.tracks.get(t).cloned()
    }

    fn hist_play(self: &Rc<Self>, i: usize) {
        if self.ui().global::<App>().get_hist_current() == i as i32 {
            self.player.send(Cmd::PlayPause);
            return;
        }
        let Some((data, Row::Track(d, g, t))) = self.hist_row(i) else { return };
        let g = &days(&data)[d].groups[g];
        // В группе только прослушанные треки, а играть, как в оригинале, весь альбом или плейлист.
        match g.kind {
            Kind::Album | Kind::Playlist => self.play_target(&g.target, &g.title, Some(g.tracks[t].clone())),
            _ => self.play_tracks(g.tracks.clone(), t, ListKind::Tracks, "history", &g.title),
        }
    }

    fn hist_like(self: &Rc<Self>, i: usize) {
        let Some(t) = self.history_track(i) else { return };
        self.like(t);
    }

    fn hist_open(self: &Rc<Self>, i: usize) {
        let Some((data, Row::Group(d, g))) = self.hist_row(i) else { return };
        let g = &days(&data)[d].groups[g];
        if g.kind == Kind::Wave {
            let src = if g.target == yamusic_core::api::WAVE {
                Source::Wave
            } else {
                Source::Seed { station: g.target.clone(), header: g.subtitle.clone(), title: g.title.clone() }
            };
            self.player.send(Cmd::Wave(src));
            self.start();
        } else {
            self.open_target(&g.target, &g.title);
        }
    }
}

pub(super) fn register(app: &App) {
    app.on_hist_scrolled(|top, height| {
        with_ctx(|c| {
            HS.with(|h| h.borrow_mut().view = (top, height));
            c.hist_window();
        })
    });
    app.on_hist_play(|i| with_ctx(|c| c.hist_play(i.max(0) as usize)));
    app.on_hist_like(|i| with_ctx(|c| c.hist_like(i.max(0) as usize)));
    app.on_hist_open(|i| with_ctx(|c| c.hist_open(i.max(0) as usize)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> Track {
        yamusic_core::api::parse_track(&serde_json::json!({ "id": id, "title": id })).unwrap()
    }

    fn group(kind: Kind, target: &str, title: &str, ids: &[&str]) -> Group {
        Group { kind, target: target.into(), title: title.into(), subtitle: String::new(), cover: None, bg: None, tracks: ids.iter().map(|id| track(id)).collect() }
    }

    #[test]
    fn current_prefers_matching_source_and_falls_back_to_first() {
        let days = vec![Day {
            date: "2026-04-01".into(),
            groups: vec![
                group(Kind::Wave, yamusic_core::api::WAVE, "Моя волна", &["t1", "t2"]),
                group(Kind::Album, "album:42", "Альбом", &["t1"]),
                group(Kind::Playlist, "playlist:7:3", "Мне нравится", &["t1"]),
                group(Kind::Playlist, "playlist:7:10", "Мой плейлист", &["t1"]),
                group(Kind::Artist, "artist:99", "Артист", &["t1"]),
                group(Kind::Other, "", "", &["t1"]),
            ],
        }];
        let rows = vec![
            Row::Day,
            Row::Group(0, 0), Row::Track(0, 0, 0), Row::Track(0, 0, 1),
            Row::Group(0, 1), Row::Track(0, 1, 0),
            Row::Group(0, 2), Row::Track(0, 2, 0),
            Row::Group(0, 3), Row::Track(0, 3, 0),
            Row::Group(0, 4), Row::Track(0, 4, 0),
            Row::Track(0, 5, 0),
        ];
        assert_eq!(find_current(&days, &rows, &Source::Wave, "t1", "7"), Some(2));
        assert_eq!(find_current(&days, &rows, &Source::List { kind: ListKind::Album, id: "42".into(), title: String::new() }, "t1", "7"), Some(5));
        assert_eq!(find_current(&days, &rows, &Source::List { kind: ListKind::Likes, id: "likes".into(), title: String::new() }, "t1", "7"), Some(7));
        assert_eq!(find_current(&days, &rows, &Source::List { kind: ListKind::Playlist, id: "7:10".into(), title: String::new() }, "t1", "7"), Some(9));
        assert_eq!(find_current(&days, &rows, &Source::List { kind: ListKind::Artist, id: "99".into(), title: String::new() }, "t1", "7"), Some(11));
        assert_eq!(find_current(&days, &rows, &Source::List { kind: ListKind::Tracks, id: "history".into(), title: String::new() }, "t1", "7"), Some(12));
        assert_eq!(find_current(&days, &rows, &Source::List { kind: ListKind::Album, id: "999".into(), title: String::new() }, "t1", "7"), Some(2));
        assert_eq!(find_current(&days, &rows, &Source::Wave, "missing", "7"), None);
    }
}
