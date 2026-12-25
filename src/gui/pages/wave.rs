//! Страница «Моей волны»: настройки, колесо, живое пятно и силуэт исполнителя.

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{Color, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, VecModel};
use yamusic_core::api::wave::{is_activity, station_likable, station_sharable};
use yamusic_core::config::log;
use yamusic_core::player::{Cmd, Source};

use crate::platform::sys;

use crate::gui::{with_ctx, App, AppWindow, Ctx, Page, WaveOption, WaveSettingGroup, WheelEntry};
use crate::gui::player_ui::{hsl, rgb};

/// В группе настроек волны ничего не выбрано (у «Под занятие» нет варианта «Любое»).
const NOTHING: usize = usize::MAX;

const BLOB_URL: &str = "https://avatars.mds.yandex.net/get-music-misc/2419084/img.69c4e2a11982013a65e2121b/400x400";

/// Тост закрепа волны (`NotificationPin` оригинала): с экспериментом `WebNextVibeDescription`
/// — `notifications-info.entity-(un)pinned-in-menu` с описанием волны, без него —
/// `notifications-info.my-vibe-(un)pinned-in-menu`.
fn wave_pin_toast(pin: bool, described: bool, title: &str, about: &str) -> String {
    match (described, pin) {
        (true, true) => format!("{about} {title} теперь в боковом меню"),
        (true, false) => format!("{about} {title} больше не в боковом меню"),
        (false, true) => format!("Моя волна {title} закреплена в боковом меню"),
        (false, false) => format!("Моя волна {title} удалена из бокового меню"),
    }
}

/// Корзина палитры «Моей волны» для цвета трека — как getVibePaletteColors.
fn vibe_bucket(c: Option<[u8; 3]>) -> &'static (&'static str, u16, u16, [u8; 3], [[u8; 3]; 16]) {
    use yamusic_core::data::palette::{BUCKETS, LIGHTNESS};
    let by_name = |n: &str| BUCKETS.iter().find(|b| b.0 == n);
    let fallback = by_name("slate").expect("slate");
    let Some(c) = c else { return fallback };
    let (h, s, l) = hsl(c);
    let found = if s > 0.0 {
        let h = h as u16;
        BUCKETS.iter().find(|b| if b.1 > b.2 { h >= b.1 || h <= b.2 } else { h >= b.1 && h <= b.2 })
    } else {
        let l = l as u8;
        let last = LIGHTNESS.len() - 1;
        LIGHTNESS
            .iter()
            .enumerate()
            .find(|(i, b)| if *i == last { l >= b.1 && l <= b.2 } else { l >= b.1 && l < b.2 })
            .and_then(|(_, b)| by_name(b.0))
    };
    found.unwrap_or(fallback)
}

/// Растворить низ фото исполнителя. У оригинала это маска `VibeArtistCover_root`:
/// `linear-gradient(180deg, #000 80%, transparent)` по высоте блока. Масок у Slint нет,
/// поэтому прозрачность пишется в пиксели. `from` — где в долях высоты фото проходят 80%
/// блока (считает `ui/wave.slint`), к низу фото прозрачность доходит до нуля.
fn fade_cutout(mut buf: SharedPixelBuffer<Rgba8Pixel>, from: f32) -> SharedPixelBuffer<Rgba8Pixel> {
    let from = from.clamp(0.0, 0.999);
    let (w, h) = (buf.width() as usize, buf.height() as usize);
    let pixels = buf.make_mut_slice();
    for y in ((h as f32 * from) as usize).min(h)..h {
        let v = (y as f32 + 0.5) / h as f32;
        let k = ((1.0 - v) / (1.0 - from)).clamp(0.0, 1.0);
        for p in &mut pixels[y * w..(y + 1) * w] {
            p.a = (p.a as f32 * k).round() as u8;
        }
    }
    buf
}

/// Режим наложения luminosity: оттенок фона, яркость картинки.
fn recolor(src: &SharedPixelBuffer<Rgba8Pixel>, c: [u8; 3]) -> Image {
    let lum = |r: f32, g: f32, b: f32| 0.3 * r + 0.59 * g + 0.11 * b;
    let (cr, cg, cb) = (c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
    let cl = lum(cr, cg, cb);
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(src.width(), src.height());
    for (o, p) in out.make_mut_slice().iter_mut().zip(src.as_slice()) {
        let l = lum(p.r as f32 / 255.0, p.g as f32 / 255.0, p.b as f32 / 255.0);
        let d = l - cl;
        let (mut r, mut g, mut b) = (cr + d, cg + d, cb + d);
        let ll = lum(r, g, b);
        let n = r.min(g).min(b);
        let x = r.max(g).max(b);
        if n < 0.0 {
            r = ll + (r - ll) * ll / (ll - n);
            g = ll + (g - ll) * ll / (ll - n);
            b = ll + (b - ll) * ll / (ll - n);
        }
        if x > 1.0 {
            r = ll + (r - ll) * (1.0 - ll) / (x - ll);
            g = ll + (g - ll) * (1.0 - ll) / (x - ll);
            b = ll + (b - ll) * (1.0 - ll) / (x - ll);
        }
        *o = Rgba8Pixel { r: (r * 255.0) as u8, g: (g * 255.0) as u8, b: (b * 255.0) as u8, a: p.a };
    }
    Image::from_rgba8(out)
}

impl Ctx {
    /// Растворить низ фото исполнителя под нынешнюю раскладку волны. Фото до 1000 px, а доля
    /// меняется на каждом шаге перетаскивания края окна, поэтому считаем в фоне и по одному:
    /// пока идёт расчёт, новые доли только запоминаются, а по готовности считается последняя.
    pub(in crate::gui) fn fade_cutout_soon(&self) {
        let (raw, from, gen) = {
            let mut st = self.st.borrow_mut();
            let (Some(raw), Some(from)) = (st.wave.cutout_raw.clone(), st.wave.cutout_from) else { return };
            if st.wave.cutout_busy {
                return;
            }
            st.wave.cutout_busy = true;
            (raw, from, st.wave.cutout_gen)
        };
        std::thread::spawn(move || {
            let faded = fade_cutout(raw, from);
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| {
                    let (same, stale) = {
                        let mut st = c.st.borrow_mut();
                        st.wave.cutout_busy = false;
                        let same = st.wave.cutout_gen == gen;
                        (same, !same || st.wave.cutout_from.is_some_and(|f| (f - from).abs() > 0.002))
                    };
                    if same {
                        c.ui().global::<App>().set_cutout(Image::from_rgba8(faded));
                    }
                    if stale {
                        c.fade_cutout_soon();
                    }
                })
            });
        });
    }

    /// Панель настроек «Моей волны»: варианты приходят с сервера, выбранные — из последней волны
    /// в любом клиенте.
    fn open_wave_settings(self: &Rc<Self>) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<App>().set_wave_settings_open(true);
        }
        let activity = self.player.state().source.station().filter(|s| s.starts_with("activity:")).map(String::from);
        let generation = crate::gui::session();
        std::thread::spawn(move || {
            let groups = net.api.wave_setting_groups();
            let mut current = net.api.wave_settings();
            current.extend(activity);
            let _ = slint::invoke_from_event_loop(move || {
                crate::gui::with_session(generation, |c| match groups {
                    Ok(groups) => c.set_wave_settings(groups, &current),
                    Err(e) => log(format!("rotor/wave/settings: {e}")),
                })
            });
        });
    }

    fn set_wave_settings(self: &Rc<Self>, groups: Vec<yamusic_core::api::WaveSettingGroup>, current: &[String]) {
        let tune: Vec<_> = groups
            .into_iter()
            .map(|g| {
                let activities = g.options.iter().any(|o| is_activity(&o.seed));
                let chosen = g
                    .options
                    .iter()
                    .position(|o| current.contains(&o.seed))
                    .or_else(|| g.options.iter().position(|o| o.any))
                    .unwrap_or(if activities { NOTHING } else { 0 });
                let images = vec![Image::default(); g.options.len()];
                (g, chosen, images)
            })
            .collect();
        let urls: Vec<(usize, usize, String)> = tune
            .iter()
            .enumerate()
            .flat_map(|(gi, (g, _, _))| g.options.iter().enumerate().filter_map(move |(oi, o)| Some((gi, oi, o.image.clone()?))))
            .collect();
        self.st.borrow_mut().wave.tune = tune;
        self.show_wave_settings();
        for (gi, oi, url) in urls {
            self.images.get(&url, 48, move |img| {
                with_ctx(|c| {
                    if let Some(slot) = c.st.borrow_mut().wave.tune.get_mut(gi).and_then(|e| e.2.get_mut(oi)) {
                        *slot = img.clone();
                    }
                    c.show_wave_settings();
                })
            });
        }
    }

    fn show_wave_settings(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let groups: Vec<WaveSettingGroup> = self
            .st
            .borrow()
            .wave
            .tune
            .iter()
            .map(|(g, chosen, images)| WaveSettingGroup {
                name: g.name.as_str().into(),
                options: ModelRc::new(VecModel::from(
                    g.options
                        .iter()
                        .zip(images)
                        .enumerate()
                        .map(|(i, (o, image))| WaveOption { name: o.name.as_str().into(), image: image.clone(), selected: i == *chosen })
                        .collect::<Vec<_>>(),
                )),
            })
            .collect();
        ui.global::<App>().set_wave_settings(ModelRc::new(VecModel::from(groups)));
    }

    fn set_wheel(self: &Rc<Self>, items: Vec<yamusic_core::api::WheelItem>) {
        let model = Rc::new(VecModel::from(
            items
                .iter()
                .map(|w| WheelEntry {
                    name: w.name.clone().into(),
                    description: w.description.clone().into(),
                    cover: Image::default(),
                    round: w.round,
                    control_accent: w.control_accent,
                })
                .collect::<Vec<_>>(),
        ));
        self.ui().global::<App>().set_wheel(ModelRc::from(model.clone()));
        for (i, w) in items.iter().enumerate() {
            self.load_cover(&model, i, w.cover.as_deref(), 80.0, |r, img| r.cover = img);
        }
        self.st.borrow_mut().wave.wheel = items;
    }

    /// Колесо зависит от играющей волны: сменилась волна — спросить его заново.
    pub(in crate::gui) fn sync_wheel(self: &Rc<Self>, source: &Source) {
        let seeds = match source {
            Source::Wave => std::iter::once(yamusic_core::api::WAVE.to_string()).chain(self.st.borrow().wave.tune_seeds.iter().cloned()).collect(),
            Source::Seed { station, .. } => vec![station.clone()],
            Source::List { .. } => Vec::new(),
        };
        let Some(net) = self.st.borrow().net.clone() else { return };
        if self.st.borrow().wave.wheel_seeds.as_ref() == Some(&seeds) {
            return;
        }
        self.st.borrow_mut().wave.wheel_seeds = Some(seeds.clone());
        let generation = crate::gui::session();
        std::thread::spawn(move || {
            let wheel = net.api.wheel(&seeds);
            let _ = slint::invoke_from_event_loop(move || {
                crate::gui::with_session(generation, |c| match wheel {
                    Ok(w) if c.st.borrow().wave.wheel_seeds.as_ref() == Some(&seeds) => c.set_wheel(w),
                    Ok(_) => {}
                    Err(e) => log(format!("wheel: {e}")),
                })
            });
        });
    }

    fn play_wheel(self: &Rc<Self>, i: usize) {
        let Some(w) = self.st.borrow().wave.wheel.get(i).cloned() else { return };
        self.st.borrow_mut().wave.tune_seeds.clear();
        let source = match w.station() {
            Some(station) => Source::Seed { station, header: "Моя волна".into(), title: w.name.clone() },
            None => Source::Wave,
        };
        self.player.send(Cmd::Wave(source));
        self.start();
    }

    /// Эксперимент `WebNextWaveLikesAndShares`: без него у оригинала челка — только сброс
    /// (`4362`: `checkExperiment(WebNextWaveLikesAndShares, "on") ? VibeContextButton : …`).
    fn wave_likes(&self) -> bool {
        self.st.borrow().experiments.contains("WebNextWaveLikesAndShares")
    }

    /// Меню челки волны (`VibeContextButton` оригинала) и кнопка настроек под плеером.
    pub(in crate::gui) fn sync_wave_menu(&self, source: &Source) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let station = match source {
            Source::Seed { station, .. } => Some(station.as_str()),
            _ => None,
        };
        let menu = self.wave_likes() && station.is_some_and(station_likable);
        app.set_wave_tunable(station.is_some_and(is_activity));
        app.set_wave_menu(menu);
        if !menu || app.get_page() != Page::Wave {
            app.set_wave_menu_open(false);
        }
        let Some(station) = station.filter(|_| menu) else { return };
        app.set_wave_share(station_sharable(station));
        // Раз в 250 мс, поэтому без строк: закреп волны — `station:<станция>`.
        let pinned = self.st.borrow().collection.pins.iter().any(|p| p.target.strip_prefix("station:") == Some(station));
        app.set_wave_pinned(pinned);
        let liked = self.st.borrow().wave.liked.contains(station);
        app.set_wave_liked(liked);
    }

    /// Пункт меню волны: закрепить, «Нравится», «Поделиться». Тексты тостов — из словаря
    /// оригинала (`notifications-info.my-vibe-*`, `shared-vibe.link-successfully-copied`).
    pub(in crate::gui) fn wave_menu_action(self: &Rc<Self>, action: &str) {
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_wave_menu_open(false);
        let key: &'static str = match action {
            "pin" => "pin",
            "like" => "like",
            "share" => "share",
            _ => return,
        };
        let s = self.player.state();
        let Source::Seed { station, header, title } = &s.source else { return };
        // Закреп бывает и в меню «…» под волной, без эксперимента с лайками.
        if key != "pin" && (!self.wave_likes() || !station_likable(station)) {
            return;
        }
        let Some(net) = self.st.borrow().net.clone() else { return };
        // У волны один сид — станция, её ключ в Коллекции — она сама.
        let liked = self.st.borrow().wave.liked.contains(station);
        // Без Плюса оригинал вместо лайка и ссылки открывает окно подписки, его здесь нет.
        if !s.has_plus && (key == "share" || key == "like" && !liked) {
            self.toast("У вас пока нет мультиподписки Плюс");
            return;
        }
        if !self.st.borrow_mut().wave.busy.insert(key) {
            return;
        }
        let seeds = vec![station.clone()];
        let name = if title.is_empty() { header.clone() } else { title.clone() };
        let header = header.clone();
        let generation = crate::gui::session();
        match key {
            "pin" => {
                let target = format!("station:{station}");
                let pin = !self.is_pinned(&target);
                // Закреп снимается — название и подпись берутся из него, пока он ещё в списке.
                let old = self.st.borrow().collection.pins.iter().find(|p| p.target == target).cloned();
                let described = self.st.borrow().experiments.contains("WebNextVibeDescription");
                std::thread::spawn(move || {
                    let r = net.api.pin(&target, pin);
                    let pins = r.as_ref().ok().and_then(|_| net.api.pins().ok());
                    let _ = slint::invoke_from_event_loop(move || {
                        crate::gui::with_session(generation, |c| {
                            c.st.borrow_mut().wave.busy.remove("pin");
                            if let Err(e) = r {
                                log(format!("закреп волны: {e}"));
                                c.toast("При выполнении действия произошла ошибка");
                                return;
                            }
                            let entry = if pin { pins.as_ref().and_then(|p| p.iter().find(|p| p.target == target).cloned()) } else { old };
                            if let Some(pins) = pins {
                                c.set_pins(pins);
                            }
                            let title = entry.as_ref().map_or(name, |p| p.title.clone());
                            let about = entry.map_or(header, |p| p.subtitle);
                            c.toast(wave_pin_toast(pin, described, &title, &about));
                        })
                    });
                });
            }
            "like" => {
                // Как у оригинала: отметка ставится сразу, при ошибке возвращается, после
                // успеха список волн в Коллекции перечитывается.
                let wave = yamusic_core::api::wave_key(&seeds);
                self.set_wave_liked(&wave, !liked);
                std::thread::spawn(move || {
                    let r = net.api.like_wave(&seeds, !liked);
                    let fresh = r.as_ref().ok().and_then(|_| net.api.liked_waves().ok());
                    let _ = slint::invoke_from_event_loop(move || {
                        crate::gui::with_session(generation, |c| {
                            c.st.borrow_mut().wave.busy.remove("like");
                            match r {
                                Ok(()) => {
                                    if let Some(keys) = fresh {
                                        c.st.borrow_mut().wave.liked = keys;
                                    }
                                    c.toast(if liked { "Моя волна удалена из Коллекции" } else { "Моя волна добавлена в Коллекцию" });
                                }
                                Err(e) => {
                                    log(format!("лайк волны: {e}"));
                                    c.set_wave_liked(&wave, liked);
                                    c.toast("При выполнении действия произошла ошибка");
                                }
                            }
                        })
                    });
                });
            }
            _ => {
                std::thread::spawn(move || {
                    let r = net.api.share_wave(&seeds);
                    let _ = slint::invoke_from_event_loop(move || {
                        crate::gui::with_session(generation, |c| {
                            c.st.borrow_mut().wave.busy.remove("share");
                            match r {
                                Ok(url) => {
                                    sys::copy_text(&url);
                                    c.toast("Ссылка на Мою волну скопирована");
                                }
                                Err(e) => {
                                    log(format!("ссылка на волну: {e}"));
                                    c.toast("При выполнении действия произошла ошибка");
                                }
                            }
                        })
                    });
                });
            }
        }
    }

    fn set_wave_liked(&self, wave: &str, liked: bool) {
        let mut st = self.st.borrow_mut();
        if let Some(changes) = &mut st.profile_changes {
            changes.waves.insert(wave.to_string());
        }
        if liked {
            st.wave.liked.insert(wave.to_string());
        } else {
            st.wave.liked.remove(wave);
        }
    }

    /// Пятно и фон волны: в паузе — исходная картинка и чёрный фон, во время игры — цвета трека.
    pub(in crate::gui) fn sync_vibe(self: &Rc<Self>, playing: bool, color: Option<[u8; 3]>) {
        if self.ui().global::<App>().get_classic() {
            return;
        }
        let key = (playing, if playing { color } else { None });
        let changed = self.st.borrow_mut().wave.vibe_key.replace(key) != Some(key);
        if !changed && self.st.borrow().wave.blob_src.is_some() {
            return;
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        let bucket = vibe_bucket(color);
        if changed {
            let stops: Vec<Color> = if playing {
                bucket.4.iter().map(|c| rgb(*c)).collect()
            } else {
                vec![Color::from_rgb_u8(0, 0, 0); 16]
            };
            app.set_vibe_edge(stops[11]);
            app.set_vibe_stops(ModelRc::from(Rc::new(VecModel::from(stops))));
        }
        let src = self.st.borrow().wave.blob_src.clone();
        let Some(src) = src else {
            if self.st.borrow().wave.blob_retry.is_some_and(|at| Instant::now() < at) || self.images.pending(BLOB_URL, 400) {
                return;
            }
            self.st.borrow_mut().wave.blob_retry = Some(Instant::now() + Duration::from_secs(60));
            self.images.get(BLOB_URL, 400, move |img| {
                with_ctx(|c| {
                    c.st.borrow_mut().wave.blob_src = img.to_rgba8();
                    c.st.borrow_mut().wave.vibe_key = None;
                    c.ui().global::<App>().set_blob(img.clone());
                    let s = c.player.state();
                    let playing = s.playing && c.st.borrow().started;
                    c.sync_vibe(playing, s.track.as_ref().and_then(|t| t.color));
                })
            });
            return;
        };
        if playing {
            app.set_blob(recolor(&src, bucket.4[2]));
        } else {
            app.set_blob(Image::from_rgba8(src));
        }
    }

    /// Живое пятно — шейдер оригинала в своём потоке (`src/vibe.rs`), включается настройкой
    /// «Движение волны». Здесь решается, считать ли его сейчас, и передаётся то же, что
    /// оригинал шлёт воркеру. В «Лёгком» режиме остаётся неподвижная картинка.
    pub(in crate::gui) fn sync_vibe_anim(self: &Rc<Self>, playing: bool, color: Option<[u8; 3]>) {
        use crate::vibe::{Msg, Palette};
        let ui = self.ui();
        let app = ui.global::<App>();
        let w = ui.window();
        let on = app.get_wave_motion() && !app.get_classic() && !self.lite.get() && !self.st.borrow().wave.vibe.failed;
        let mounted = on && app.get_page() == Page::Wave && !app.get_logged_out();
        // За полноэкранным плеером, в мини-плеере, в трее и в свёрнутом окне пятна не видно.
        // Под Wayland Slint может считать окно свёрнутым и после разворачивания из панели
        // (см. `sys::minimize`), поэтому на Linux смотрим только на видимость.
        #[cfg(any(windows, target_os = "macos"))]
        let shown = sys::is_shown(w) && !sys::is_minimized(w);
        #[cfg(not(any(windows, target_os = "macos")))]
        let shown = w.is_visible();
        let visible = sys::created(w) && shown && !self.st.borrow().wave.vibe.occluded && !app.get_fullscreen() && !app.get_mini();
        app.set_vibe_anim(on);
        if !mounted && self.st.borrow().wave.vibe.handle.is_none() {
            return;
        }
        let existing = self.st.borrow().wave.vibe.handle.clone();
        let handle = existing.unwrap_or_else(|| {
            let weak = self.ui.clone();
            let handle = crate::vibe::Vibe::spawn(move |event| {
                let _ = weak.upgrade_in_event_loop(move |ui| with_ctx(|c| c.on_vibe_event(&ui, event)));
            });
            let crop = self.st.borrow().wave.vibe.crop;
            if crop[2] > crop[0] {
                handle.send(Msg::Crop(crop));
            }
            self.st.borrow_mut().wave.vibe.handle = Some(handle.clone());
            handle
        });
        let mut st = self.st.borrow_mut();
        let v = &mut st.wave.vibe;
        // Цвета трека — пока он играет; на паузе пятно возвращается к цветам «Моей волны»
        // (`isTrackColors: isPlaying || shuffle`, чанк 4362).
        let palette = if playing { Palette::from_rgb(vibe_bucket(color).3) } else { Palette::DEFAULT };
        if v.palette != Some(palette) {
            v.palette = Some(palette);
            handle.send(Msg::Palette(palette));
        }
        if v.playing != Some(playing) {
            v.playing = Some(playing);
            handle.send(Msg::Playing(playing));
        }
        if v.visible != Some(visible) {
            v.visible = Some(visible);
            handle.send(Msg::Visible(visible));
        }
        if v.mounted != mounted {
            v.mounted = mounted;
            handle.send(Msg::Mount(mounted));
            if !mounted {
                app.set_vibe_frame(Image::default());
            }
        }
    }

    fn on_vibe_event(&self, ui: &AppWindow, event: crate::vibe::Event) {
        use crate::vibe::Event;
        let app = ui.global::<App>();
        let mut st = self.st.borrow_mut();
        let v = &mut st.wave.vibe;
        match event {
            // Кадр, пришедший после ухода со страницы, не нужен.
            Event::Frame(_) if !v.mounted => {}
            Event::Frame(frame) => {
                // Место кадра на холсте — долями его стороны.
                let side = crate::vibe::RES as f32;
                let [x, y, w, h] = frame.rect.map(|v| v as f32 / side);
                app.set_vibe_x(x);
                app.set_vibe_y(y);
                app.set_vibe_w(w);
                app.set_vibe_h(h);
                app.set_vibe_frame(Image::from_rgba8_premultiplied(frame.pixels));
            }
            Event::Fallback => {
                v.failed = true;
                v.mounted = false;
                app.set_vibe_anim(false);
                app.set_vibe_frame(Image::default());
                return;
            }
        }
        if let Some(h) = &v.handle {
            h.frame_shown();
        }
    }

    /// Лайк играющего трека: круги пятна вспыхивают.
    pub(in crate::gui) fn vibe_like(&self, id: &str, liked: bool) {
        let mut st = self.st.borrow_mut();
        let was = st.wave.vibe.like.replace((id.to_string(), liked));
        if liked && was.is_some_and(|(prev, prev_liked)| prev == id && !prev_liked) {
            if let Some(h) = &st.wave.vibe.handle {
                h.send(crate::vibe::Msg::Like);
            }
        }
    }
}

/// Привязать колбэки страницы волны.
pub(super) fn bind(app: &App) {
    app.on_play_wheel(|i| with_ctx(|c| c.play_wheel(i as usize)));
    app.on_cutout_fade(|from| {
        with_ctx(|c| {
            let old = c.st.borrow().wave.cutout_from;
            // Сдвиг меньше пикселя на фото не виден — не пересчитываем.
            if old.is_none_or(|f| (f - from).abs() > 0.002) {
                c.st.borrow_mut().wave.cutout_from = Some(from);
                c.fade_cutout_soon();
            }
        })
    });
    app.on_open_wave_settings(|| with_ctx(|c| c.open_wave_settings()));
    // Страница волны появилась: живое пятно запускается сразу, не дожидаясь тика плеера.
    app.on_vibe_mount(|| {
        Timer::single_shot(Duration::ZERO, || with_ctx(|c| c.sync_player()));
    });
    app.on_vibe_crop(|x0, y0, x1, y1| {
        with_ctx(|c| {
            let side = crate::vibe::RES as f32;
            let lo = |v: f32| (v * side - 2.0).clamp(0.0, side) as usize;
            let hi = |v: f32| (v * side + 2.0).clamp(0.0, side).ceil() as usize;
            let crop = [lo(x0), lo(y0), hi(x1), hi(y1)];
            let mut st = c.st.borrow_mut();
            st.wave.vibe.crop = crop;
            if let Some(h) = &st.wave.vibe.handle {
                h.send(crate::vibe::Msg::Crop(crop));
            }
        })
    });
    app.on_tune_wave(|group, option| {
        with_ctx(|c| {
            let (settings, activity) = {
                let mut st = c.st.borrow_mut();
                let Some(entry) = st.wave.tune.get_mut(group.max(0) as usize) else { return };
                let option = (option.max(0) as usize).min(entry.0.options.len().saturating_sub(1));
                let picked = entry.0.options[option].clone();
                // Занятие — отдельная волна: повторное нажатие возвращает к настроенной «Моей волне».
                let activity = if is_activity(&picked.seed) {
                    entry.1 = if entry.1 == option { NOTHING } else { option };
                    (entry.1 == option).then_some(picked)
                } else {
                    entry.1 = option;
                    for (g, chosen, _) in st.wave.tune.iter_mut() {
                        if g.options.iter().any(|o| is_activity(&o.seed)) {
                            *chosen = NOTHING;
                        }
                    }
                    None
                };
                let settings: Vec<String> = st
                    .wave
                    .tune
                    .iter()
                    .filter_map(|(g, chosen, _)| g.options.get(*chosen))
                    .filter(|o| !o.any && !is_activity(&o.seed))
                    .map(|o| o.seed.clone())
                    .collect();
                (settings, activity)
            };
            c.show_wave_settings();
            c.st.borrow_mut().playback.trailer = None;
            match activity {
                Some(a) => c.player.send(Cmd::Wave(Source::Seed { station: a.seed, header: "Моя волна".into(), title: a.name })),
                None => {
                    c.st.borrow_mut().wave.tune_seeds = settings.clone();
                    c.player.send(Cmd::TuneWave(settings));
                }
            }
            c.start();
        })
    });
    app.on_wave_menu_action(|action| with_ctx(|c| c.wave_menu_action(&action)));
    app.on_reset_wave(|| {
        with_ctx(|c| {
            c.st.borrow_mut().playback.trailer = None;
            c.st.borrow_mut().wave.tune_seeds.clear();
            c.player.send(Cmd::Wave(Source::Wave));
            c.start();
        })
    });
}

#[cfg(test)]
#[test]
fn wave_pin_toast_matches_original() {
    assert_eq!(wave_pin_toast(true, false, "Рок", "Моя волна по жанру"), "Моя волна Рок закреплена в боковом меню");
    assert_eq!(wave_pin_toast(false, true, "Рок", "Моя волна по жанру"), "Моя волна по жанру Рок больше не в боковом меню");
}

#[cfg(test)]
#[test]
fn cutout_bottom_fades_to_transparent() {
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(1, 10);
    buf.make_mut_slice().fill(Rgba8Pixel { r: 9, g: 9, b: 9, a: 255 });
    let out = fade_cutout(buf, 0.5);
    let a: Vec<u8> = out.as_slice().iter().map(|p| p.a).collect();
    // Выше начала растворения фото как было, дальше прозрачность к низу падает до нуля.
    assert_eq!(a[..5], [255; 5]);
    assert!(a[5..].windows(2).all(|w| w[0] > w[1]), "{a:?}");
    assert!(a[9] < 30, "{a:?}");
}
