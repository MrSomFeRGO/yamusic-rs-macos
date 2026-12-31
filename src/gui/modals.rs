//! Вход, меню аккаунта, настройки и скачивание треков.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use state::ListDownload;
use yamusic_core::api::{Api, Track};
use yamusic_core::config::{log, Config};
use yamusic_core::data::net_store::{Data, Net};
use yamusic_core::data::save::{list_dir, save_track, saved_already, Naming};
use yamusic_core::fmt::tracks_word;
use yamusic_core::player::{Cmd, Loudness, Status};

use crate::platform::sys;

use super::{keys, session, state, with_ctx, with_session, SESSION, App, Ctx, Page, T, Theme};
use super::shell::{apply_mode, check_updates_now, clear_update, notifier};

const DONATE_URL: &str = "https://pay.cloudtips.ru/p/befb620d";

/// Чат поддержки, как `createSupportChatUrl` оригинала.
pub(super) const SUPPORT_CHAT: &str =
    "https://yandex.ru/chat?context=%7B%22entrypoint%22%3A%22web_desktop%22%7D#/user/ee219503-b69b-9484-405b-6877a510e13c";

pub(super) fn music_dir(cfg: &Config) -> std::path::PathBuf {
    if !cfg.download_dir.is_empty() {
        return cfg.download_dir.clone().into();
    }
    sys::music_dir().join("Яндекс Музыка")
}

#[derive(Clone, Copy)]
enum Refresh {
    Idle,
    Pending,
    RetryAt(Instant),
    /// Продление опередило ответ на первоначальный Login.
    Updated,
    /// Новый Login уже отправлен. Второй отказ завершает сессию.
    Retried,
    /// Плеер ещё может показывать старый 401 до обработки UpdateToken.
    Applying(Instant),
    Rejected,
}

impl Refresh {
    fn failed(error: &str) -> Self {
        // auth::refresh отличает транспорт и нечитаемый ответ от отказа OAuth.
        if error.starts_with("сеть:") || error.starts_with("ответ OAuth:") {
            Self::RetryAt(Instant::now() + Duration::from_secs(30))
        } else {
            Self::Rejected
        }
    }
}

thread_local! {
    static REFRESH: Cell<Refresh> = const { Cell::new(Refresh::Idle) };
}

/// Пока идёт продление, таймер ещё раз проверит отказ. Новый токен пробуем один раз.
fn retry_after_refresh(token: Option<&str>, send: impl FnOnce(Cmd)) -> bool {
    match REFRESH.get() {
        Refresh::Pending | Refresh::RetryAt(_) => true,
        Refresh::Updated => {
            REFRESH.set(Refresh::Retried);
            let Some(token) = token else { return false };
            send(Cmd::Login(token.to_owned()));
            true
        }
        Refresh::Idle | Refresh::Retried | Refresh::Rejected | Refresh::Applying(_) => false,
    }
}

#[derive(Debug, PartialEq)]
enum AuthAction {
    Wait,
    Check,
    Refresh,
    Logout,
}

/// Плеер повторяет статус при каждом опросе, а Net сообщает о 401 только один раз.
fn auth_action(st: &mut state::State, status: &Status, net_failed: bool, send: impl Fn(Cmd)) -> AuthAction {
    let player_failed = matches!(status, Status::Failed(e) if yamusic_core::api::is_auth_error(e));
    match REFRESH.get() {
        Refresh::Applying(at) if player_failed && !net_failed && at.elapsed() < Duration::from_secs(30) => return AuthAction::Wait,
        Refresh::Applying(_) => REFRESH.set(Refresh::Idle),
        Refresh::Updated if *status == Status::Ready => {
            // Старый вход успел пройти. Обновляем API, не сбрасывая очередь.
            REFRESH.set(Refresh::Idle);
            if let Some(token) = &st.cfg.token {
                send(Cmd::UpdateToken(token.clone()));
            }
        }
        Refresh::Retried if *status == Status::Ready => REFRESH.set(Refresh::Idle),
        Refresh::RetryAt(at) if Instant::now() >= at => REFRESH.set(Refresh::Idle),
        _ => {}
    }
    if player_failed || net_failed || st.auth_expired {
        if retry_after_refresh(st.cfg.token.as_deref(), send) {
            // После повторного Login ждём его собственный результат, прежний 401 уже обработан.
            st.auth_expired = !matches!(REFRESH.get(), Refresh::Retried);
            return AuthAction::Wait;
        }
        if matches!(REFRESH.get(), Refresh::Rejected | Refresh::Retried) || st.cfg.refresh_token.is_none() {
            return AuthAction::Logout;
        }
        st.auth_expired = true;
        return AuthAction::Refresh;
    }
    if *status == Status::Ready && st.last_refresh_check.is_none_or(|at| at.elapsed() >= Duration::from_secs(6 * 3600)) {
        return AuthAction::Check;
    }
    AuthAction::Wait
}

impl Ctx {
    // ---------- вход ----------

    /// Показать экран входа и запросить код устройства; дальше поток ждёт подтверждения.
    pub(super) fn login_start(self: &Rc<Self>) {
        REFRESH.set(Refresh::Idle);
        let generation = SESSION.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_logged_out(true);
        app.set_login_code(SharedString::new());
        app.set_login_error(SharedString::new());
        let weak = self.ui.clone();
        std::thread::spawn(move || {
            let alive = move || session() == generation;
            let set = move |code: String, err: String| {
                let w = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade().filter(|_| alive()) {
                        let app = ui.global::<App>();
                        let chars: Vec<SharedString> = code.chars().map(|c| SharedString::from(c.to_string())).collect();
                        app.set_login_code_chars(ModelRc::from(Rc::new(VecModel::from(chars))));
                        app.set_login_code(code.into());
                        app.set_login_error(err.into());
                    }
                });
            };
            let dc = match yamusic_core::api::auth::device_code(env!("APP_NAME"), crate::platform::sys::hostname().as_deref()) {
                Ok(dc) => dc,
                Err(e) => return set(String::new(), format!("Не удалось получить код: {e}")),
            };
            set(dc.user_code.clone(), String::new());
            let deadline = Instant::now() + Duration::from_secs(dc.expires_in);
            while alive() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_secs(dc.interval));
                if !alive() {
                    return;
                }
                match yamusic_core::api::auth::poll(&dc.device_code) {
                    yamusic_core::api::auth::Poll::Pending => continue,
                    yamusic_core::api::auth::Poll::Failed(e) => return set(String::new(), format!("Вход не удался: {e}")),
                    yamusic_core::api::auth::Poll::Done(t) => {
                        let _ = slint::invoke_from_event_loop(move || with_session(generation, |c| c.login_done(t)));
                        return;
                    }
                }
            }
            if alive() {
                set(String::new(), "Код устарел".into());
            }
        });
    }

    fn login_done(self: &Rc<Self>, t: yamusic_core::api::auth::Token) {
        {
            let mut st = self.st.borrow_mut();
            st.auth_expired = false;
            st.last_refresh_check = Some(Instant::now());
            st.cfg.token = Some(t.access.clone());
            if t.refresh.is_some() {
                st.cfg.refresh_token = t.refresh;
            } else {
                st.cfg.forget_refresh();
            }
            st.cfg.token_expires = t.expires_in.map(|s| yamusic_core::config::now_secs() + s);
            st.cfg.save();
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_logged_out(false);
        app.set_login_code(SharedString::new());
        self.player.send(Cmd::Login(t.access));
    }

    /// Токен живёт около года: за месяц до конца продлеваем его в фоне.
    pub(super) fn refresh_token_if_needed(self: &Rc<Self>) {
        let mut st = self.st.borrow_mut();
        st.last_refresh_check = Some(Instant::now());
        if st.cfg.token_expires.is_some_and(|expires| expires <= yamusic_core::config::now_secs() + 30 * 86400) {
            drop(st);
            self.start_token_refresh();
        }
    }

    pub(super) fn sync_auth(self: &Rc<Self>, status: &Status) {
        let mut st = self.st.borrow_mut();
        let net_failed = st.net.as_ref().is_some_and(Net::take_auth_failed);
        let action = auth_action(&mut st, status, net_failed, |cmd| self.player.send(cmd));
        drop(st);
        match action {
            AuthAction::Wait => {}
            AuthAction::Check => self.refresh_token_if_needed(),
            AuthAction::Refresh => self.start_token_refresh(),
            AuthAction::Logout => self.clear_session(false),
        }
    }

    fn start_token_refresh(self: &Rc<Self>) {
        if matches!(REFRESH.get(), Refresh::Pending) {
            return;
        }
        let mut st = self.st.borrow_mut();
        let Some(refresh) = st.cfg.refresh_token.clone() else { return };
        st.last_refresh_check = Some(Instant::now());
        let generation = session();
        REFRESH.set(Refresh::Pending);
        std::thread::spawn(move || {
            let res = yamusic_core::api::auth::refresh(&refresh);
            let _ = slint::invoke_from_event_loop(move || with_session(generation, |c| {
                c.finish_token_refresh(&refresh, res);
            }));
        });
    }

    fn finish_token_refresh(self: &Rc<Self>, refresh: &str, res: Result<yamusic_core::api::auth::Token, String>) {
        let mut st = self.st.borrow_mut();
        if st.cfg.refresh_token.as_deref() != Some(refresh) || st.cfg.token.is_none() {
            return;
        }
        let t = match res {
            Ok(t) => t,
            Err(e) => {
                log(format!("продление токена: {e}"));
                REFRESH.set(Refresh::failed(&e));
                if st.auth_expired && matches!(REFRESH.get(), Refresh::Rejected) {
                    drop(st);
                    self.clear_session(false);
                }
                return;
            }
        };
        st.auth_expired = false;
        st.cfg.token = Some(t.access.clone());
        if t.refresh.is_some() {
            st.cfg.refresh_token = t.refresh;
        }
        st.cfg.token_expires = t.expires_in.map(|s| yamusic_core::config::now_secs() + s);
        st.cfg.save();
        st.playback.error = None;
        if st.net.is_none() {
            REFRESH.set(Refresh::Updated);
            drop(st);
            self.sync_auth(&self.player.state().status);
        } else {
            st.net = Some(Net::new(Api::new(&t.access), st.uid.clone(), notifier()));
            drop(st);
            REFRESH.set(Refresh::Applying(Instant::now()));
            self.player.send(Cmd::UpdateToken(t.access));
            self.refresh();
        }
    }

    fn logout(self: &Rc<Self>) {
        self.clear_session(true);
    }

    fn clear_session(self: &Rc<Self>, revoke: bool) {
        self.new_play_request();
        self.player.send(Cmd::Logout);
        {
            let mut st = self.st.borrow_mut();
            if revoke {
                if let Some(token) = st.cfg.token.clone() {
                    std::thread::spawn(move || match yamusic_core::api::auth::revoke(&token) {
                        Ok(()) => log("выход: токен отозван"),
                        Err(e) => log(format!("выход: токен не отозван: {e}")),
                    });
                }
            }
            st.cfg.forget_token();
            st.cfg.forget_refresh();
            st.cfg.token_expires = None;
            st.cfg.save();
            st.reset_session();
        }
        self.tracks.set_vec(Vec::new());
        *self.list_covers.borrow_mut() = Default::default();
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_login(SharedString::new());
        app.set_avatar(Image::default());
        app.set_cover(Image::default());
        app.set_cover_big(Image::default());
        app.set_queue(ModelRc::default());
        app.set_suggest_open(false);
        app.set_suggest_texts(ModelRc::default());
        app.set_suggest_best(Default::default());
        app.set_pins(ModelRc::default());
        app.set_menu_items(ModelRc::default());
        app.set_submenu_open(-1);
        app.set_menu_playlists(ModelRc::default());
        app.set_menu_playlist_has(ModelRc::default());
        app.set_playlists(ModelRc::default());
        app.set_albums(ModelRc::default());
        app.set_top_artists(ModelRc::default());
        app.set_my_artists(ModelRc::default());
        app.set_stash_tracks(ModelRc::default());
        app.set_stash_cover(Image::default());
        app.set_likes_cover(Image::default());
        app.set_likes_preview(ModelRc::default());
        app.set_playlist_tabs(ModelRc::default());
        app.set_album_tabs(ModelRc::default());
        app.set_vibe_rooms(ModelRc::default());
        app.set_wheel(ModelRc::default());
        app.set_wave_settings(ModelRc::default());
        app.set_search_text(SharedString::new());
        app.set_toast(SharedString::new());
        app.set_plus(false);
        app.set_less_ai(false);
        yamusic_core::api::LESS_AI.store(false, Ordering::Relaxed);
        self.dismiss_dialogs();
        self.reset_lyrics();
        app.set_fullscreen(false);
        app.set_cutout(Image::default());
        app.set_has_cutout(false);
        app.set_has_track(false);
        app.set_playing(false);
        app.set_wave_context(false);
        app.set_source_title(SharedString::new());
        app.set_queue_title(SharedString::new());
        app.set_queue_header(SharedString::new());
        app.set_title(SharedString::new());
        app.set_artists(SharedString::new());
        self.navigate(Page::Wave, None, false);
        self.login_start();
    }

    // ---------- аккаунт и настройки ----------

    fn account_action(self: &Rc<Self>, id: &str) {
        let ui = self.ui();
        let app = ui.global::<App>();
        if let Some(l) = id.strip_prefix("lang:") {
            yamusic_core::api::set_lang(l);
            crate::i18n::set_lang(l);
            app.set_lang(l.into());
            ui.global::<T>().set_lang(l.into());
            keys::show(&app);
            let mut st = self.st.borrow_mut();
            st.cfg.lang = l.to_string();
            st.cfg.save();
            return;
        }
        if let Some(mode) = id.strip_prefix("theme:") {
            let dark = match mode {
                "dark" => true,
                "light" => false,
                _ => !sys::system_light_theme(),
            };
            app.set_theme_mode(mode.into());
            {
                let mut st = self.st.borrow_mut();
                st.dark = dark;
                st.cfg.theme = mode.to_string();
                st.cfg.save();
            }
            ui.global::<Theme>().set_dark(self.page_dark(app.get_page()));
            super::shell::sync_titlebar(&ui);
            return;
        }
        if id == "explicit" {
            let allow = !app.get_allow_explicit();
            app.set_allow_explicit(allow);
            self.player.send(Cmd::AllowExplicit(allow));
            let mut st = self.st.borrow_mut();
            st.cfg.allow_explicit = allow;
            st.cfg.save();
            return;
        }
        app.set_account_open(false);
        match id {
            "account" => sys::open_url("https://id.yandex.ru"),
            "settings" => self.navigate(Page::Settings, None, true),
            "support" => sys::open_url(SUPPORT_CHAT),
            _ => {}
        }
    }

    fn setting(self: &Rc<Self>, id: &str) {
        let ui = self.ui();
        let app = ui.global::<App>();
        match id {
            "clear" => {
                self.images.clear();
                sys::release_memory();
                self.toast("Память очищена");
            }
            "mode:smooth" | "mode:lite" => {
                let lite = id == "mode:lite";
                apply_mode(&ui, lite);
                self.lite.set(lite);
                self.images.set_lite(lite);
                if lite {
                    sys::release_memory();
                }
                let mut st = self.st.borrow_mut();
                st.cfg.mode = if lite { "lite" } else { "smooth" }.to_string();
                st.cfg.save();
            }
            "skin:modern" | "skin:classic" => {
                let classic = id == "skin:classic";
                app.set_classic(classic);
                app.set_quality(super::player_ui::quality_value(classic, self.st.borrow().cfg.quality) as i32);
                yamusic_core::api::CLASSIC.store(classic, Ordering::Relaxed);
                super::shell::rescale(&ui, true);
                let mut st = self.st.borrow_mut();
                if let Some(net) = &st.net {
                    net.refresh("collection");
                }
                st.cfg.skin = if classic { "classic" } else { "modern" }.to_string();
                st.cfg.save();
            }
            "system-frame" => {
                let on = !app.get_system_frame();
                app.set_system_frame(on);
                super::shell::sync_decorations(&ui);
                let mut st = self.st.borrow_mut();
                st.cfg.system_frame = on;
                st.cfg.save();
            }
            "less-ai" => {
                if let Some(changes) = &mut self.st.borrow_mut().profile_changes {
                    changes.less_ai = true;
                }
                let on = !app.get_less_ai();
                app.set_less_ai(on);
                yamusic_core::api::LESS_AI.store(on, std::sync::atomic::Ordering::Relaxed);
                let Some(net) = self.st.borrow().net.clone() else { return };
                std::thread::spawn(move || {
                    if let Err(e) = net.api.set_account_setting("aiContentReductionEnabled", if on { "true" } else { "false" }) {
                        net.say(format!("Не удалось сохранить настройку: {e}"));
                    }
                });
            }
            "download-dir" => {
                let cur = music_dir(&self.st.borrow().cfg).display().to_string();
                let Some(dir) = sys::pick_folder(ui.window(), &crate::i18n::tr("Папка для скачивания"), &cur) else { return };
                app.set_download_dir(dir.clone().into());
                let mut st = self.st.borrow_mut();
                st.list.saved = None;
                st.cfg.download_dir = dir;
                st.cfg.save();
            }
            "log-volume" => {
                let on = !app.get_log_volume();
                app.set_log_volume(on);
                self.player.send(Cmd::Loudness(if on { Loudness::Decibels } else { Loudness::Square }));
                let mut st = self.st.borrow_mut();
                st.cfg.log_volume = on;
                st.cfg.save();
            }
            "crossfade" => {
                let on = !app.get_crossfade();
                app.set_crossfade(on);
                let mut st = self.st.borrow_mut();
                st.cfg.crossfade_secs = if on { st.cfg.crossfade_len() } else { 0 };
                self.player.send(Cmd::Crossfade(st.cfg.crossfade()));
                st.cfg.save();
            }
            "wave-motion" => {
                let on = !app.get_wave_motion();
                app.set_wave_motion(on);
                let mut st = self.st.borrow_mut();
                st.cfg.wave_motion = on;
                st.cfg.save();
            }
            "nav-trends" | "nav-concerts" | "nav-nonmusic" => {
                let mut st = self.st.borrow_mut();
                let cfg = &mut st.cfg;
                match id {
                    "nav-trends" => {
                        cfg.hide_nav_trends = !cfg.hide_nav_trends;
                        app.set_hide_nav_trends(cfg.hide_nav_trends);
                    }
                    "nav-concerts" => {
                        cfg.hide_nav_concerts = !cfg.hide_nav_concerts;
                        app.set_hide_nav_concerts(cfg.hide_nav_concerts);
                    }
                    _ => {
                        cfg.hide_nav_nonmusic = !cfg.hide_nav_nonmusic;
                        app.set_hide_nav_nonmusic(cfg.hide_nav_nonmusic);
                    }
                }
                cfg.save();
            }
            "download-flac" => {
                let on = !app.get_download_flac();
                app.set_download_flac(on);
                let mut st = self.st.borrow_mut();
                st.cfg.download_flac = on;
                st.cfg.save();
            }
            "hidden-blocks" => {
                {
                    let mut st = self.st.borrow_mut();
                    st.cfg.hidden_blocks.clear();
                    st.cfg.save();
                }
                app.set_hidden_blocks(SharedString::new());
                self.toast("Скрытые блоки снова на главной");
            }
            "update-check" => check_updates_now(&ui),
            "releases" => {
                #[cfg(target_os = "macos")]
                sys::open_url(&super::shell::latest_release_url());
                #[cfg(not(target_os = "macos"))]
                sys::open_url(concat!(env!("CARGO_PKG_REPOSITORY"), "/releases"));
            }
            "donate" => sys::open_url(DONATE_URL),
            "donate-hide" => {
                app.set_donate_shown(false);
                let mut st = self.st.borrow_mut();
                st.cfg.donate_hidden = env!("CARGO_PKG_VERSION").into();
                st.cfg.save();
            }
            "discord" => {
                let on = !app.get_discord_on();
                app.set_discord_on(on);
                self.platform.set_discord_enabled(on);
                let mut st = self.st.borrow_mut();
                st.cfg.discord_enabled = on;
                st.cfg.save();
            }
            "autostart" => {
                let on = !app.get_autostart();
                if sys::set_autostart(on) {
                    app.set_autostart(on);
                } else {
                    self.toast("Не удалось изменить автозапуск");
                }
            }
            "update-notify-only" => {
                let on = !app.get_update_notify_only();
                app.set_update_notify_only(on);
                let mut st = self.st.borrow_mut();
                st.cfg.update_notify_only = on;
                st.cfg.save();
            }
            "check-updates" => {
                let on = !app.get_check_updates();
                app.set_check_updates(on);
                yamusic_core::update::ENABLED.store(on, Ordering::Relaxed);
                if !on {
                    app.set_update_version(SharedString::new());
                    clear_update();
                    if app.get_changelog_show_update() {
                        app.invoke_close_changelog();
                    }
                }
                let mut st = self.st.borrow_mut();
                st.cfg.check_updates = on;
                st.cfg.save();
            }
            "logout" => self.logout(),
            _ => {
                let Some(secs) = id.strip_prefix("crossfade:").and_then(|n| n.parse::<u32>().ok()) else { return };
                let mut st = self.st.borrow_mut();
                st.cfg.crossfade_len = secs;
                let secs = st.cfg.crossfade_len();
                app.set_crossfade_secs(secs as i32);
                if st.cfg.crossfade_secs > 0 {
                    st.cfg.crossfade_secs = secs;
                    self.player.send(Cmd::Crossfade(st.cfg.crossfade()));
                }
                st.cfg.save();
            }
        }
    }

    // ---------- скачивание треков ----------

    /// Скачать один трек в папку загрузок.
    pub(super) fn download_track(self: &Rc<Self>, t: Track) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let api = net.api.clone();
        let dir = music_dir(&self.st.borrow().cfg);
        let flac = self.st.borrow().cfg.download_flac;
        let tid = t.id.clone();
        if self.st.borrow().list.singles.contains_key(&tid) {
            return;
        }
        let generation = session();
        let stop = Arc::new(AtomicBool::new(false));
        self.st.borrow_mut().list.singles.insert(tid.clone(), stop.clone());
        self.set_track_dl_state(&tid, 2);
        self.toast(format!("Скачиваем «{}»", t.title));
        self.warn_no_plus();
        std::thread::spawn(move || {
            let vendor = concat!("yamusic-rs ", env!("CARGO_PKG_VERSION"));
            let result = save_track(&api, &dir, &t, Naming::Plain, flac, vendor, &stop);
            let saved = result.is_ok() || saved_already(&dir, &t, Naming::Plain);
            let _ = slint::invoke_from_event_loop(move || with_session(generation, |c| {
                c.st.borrow_mut().list.singles.remove(&tid);
                if music_dir(&c.st.borrow().cfg) == dir {
                    c.set_track_dl_state(&tid, i32::from(saved));
                }
                match result {
                    Ok(p) => c.toast_saved(&p),
                    Err(e) => net.say(format!("Не удалось скачать: {e}")),
                }
            }));
        });
    }

    /// Скачать треки в папку с названием списка.
    pub(super) fn download_list(self: &Rc<Self>, key: String, title: String, tracks: Vec<Track>) {
        let (folder, naming) = list_dir(None, &title);
        self.download_tracks(key, folder, naming, tracks);
    }

    fn download_tracks(self: &Rc<Self>, list_key: String, folder: std::path::PathBuf, naming: Naming, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        let Some(net) = self.st.borrow().net.clone() else { return };
        if let Some(stop) = self.st.borrow().list.download.as_ref().and_then(|d| d.stop_for(&net.uid, Some(&list_key))) {
            stop.store(true, Ordering::Relaxed);
            return;
        }
        if self.st.borrow().list.download.is_some() {
            self.toast("Скачивание уже идёт");
            return;
        }
        let generation = session();
        let stop = Arc::new(AtomicBool::new(false));
        let total = tracks.len();
        self.st.borrow_mut().list.download = Some(ListDownload {
            list_key: ListDownload::key(&net.uid, &list_key),
            uid: net.uid.clone(),
            stop: stop.clone(),
            done: 0,
            total,
            active_id: None,
        });
        self.sync_list_download();
        self.toast(format!("Скачиваем {}", tracks_word(total as u64)));
        self.warn_no_plus();
        let api = net.api.clone();
        let dir = music_dir(&self.st.borrow().cfg).join(folder);
        let flac = self.st.borrow().cfg.download_flac;
        let report = move |done: usize, active: Option<String>, mark: Option<(String, i32)>| {
            let _ = slint::invoke_from_event_loop(move || {
                with_session(generation, |c| {
                    let same = {
                        let mut st = c.st.borrow_mut();
                        let same = st.list.download.as_ref().is_some_and(|d| d.matches(&st.uid, st.list.key.as_deref()));
                        if let Some(d) = &mut st.list.download {
                            d.done = done;
                            d.active_id = active.clone();
                        }
                        same
                    };
                    if same {
                        c.sync_list_download();
                        if let Some((id, state)) = mark {
                            c.set_track_dl_state(&id, state);
                        }
                        if let Some(id) = active {
                            c.set_track_dl_state(&id, 2);
                        }
                    }
                })
            });
        };
        std::thread::spawn(move || {
            let (mut ok, mut failed, mut last_pct) = (0usize, 0usize, 0usize);
            for t in &tracks {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if saved_already(&dir, t, naming) {
                    ok += 1;
                    let done = ok + failed;
                    let pct = done * 100 / total;
                    if pct != last_pct {
                        last_pct = pct;
                        report(done, None, Some((t.id.clone(), 1)));
                    }
                    continue;
                }
                report(ok + failed, Some(t.id.clone()), None);
                let mark = match save_track(&api, &dir, t, naming, flac, concat!("yamusic-rs ", env!("CARGO_PKG_VERSION")), &stop) {
                    Ok(_) => {
                        ok += 1;
                        1
                    }
                    Err(_) if stop.load(Ordering::Relaxed) => {
                        report(ok + failed, None, Some((t.id.clone(), 0)));
                        break;
                    }
                    Err(e) => {
                        failed += 1;
                        log(format!("скачивание {}: {e}", t.id));
                        0
                    }
                };
                let done = ok + failed;
                last_pct = done * 100 / total;
                report(done, None, Some((t.id.clone(), mark)));
            }
            net.say(if stop.load(Ordering::Relaxed) {
                format!("Скачивание отменено, скачано {ok} из {total}: {}", dir.display())
            } else if failed == 0 {
                format!("Скачано {ok} из {total}: {}", dir.display())
            } else {
                format!("Скачано {ok} из {total}, не удалось {failed}: {}", dir.display())
            });
            let _ = slint::invoke_from_event_loop(move || {
                with_session(generation, |c| {
                    let (same, active) = {
                        let mut st = c.st.borrow_mut();
                        let same = st.list.download.as_ref().is_some_and(|d| d.matches(&st.uid, st.list.key.as_deref()));
                        let active = st.list.download.take().and_then(|d| d.active_id);
                        (same, active)
                    };
                    if same {
                        if let Some(id) = active {
                            c.set_track_dl_state(&id, 0);
                        }
                    }
                    c.sync_list_download();
                })
            });
        });
    }
}

/// Привязать колбэки входа, аккаунта, настроек и скачивания списка.
pub(super) fn bind(app: &App) {
    app.on_account_action(|id| with_ctx(|c| c.account_action(&id)));
    app.on_setting(|id| with_ctx(|c| c.setting(&id)));
    app.on_login_start(|| with_ctx(|c| c.login_start()));
    app.on_login_open(|| sys::open_url("https://ya.ru/device"));
    app.on_login_copy(|| {
        with_ctx(|c| {
            sys::copy_text(&c.ui().global::<App>().get_login_code());
            c.toast("Код скопирован");
        })
    });
    app.on_list_download(|| {
        with_ctx(|c| {
            let Some(data) = c.list() else { return };
            let Data::List(l) = &*data else { return };
            let (folder, naming) = list_dir(l.album.as_ref().map(|a| a.artists.as_str()), &l.title);
            let Some(key) = c.st.borrow().list.key.clone() else { return };
            c.download_tracks(key, folder, naming, l.tracks.clone());
        })
    });
}

#[cfg(test)]
#[test]
fn rejected_login_keeps_refresh_after_transport_failure() {
    for error in ["сеть: timeout", "ответ OAuth: Bad Gateway"] {
        REFRESH.set(Refresh::failed(error));
        assert!(matches!(REFRESH.get(), Refresh::RetryAt(_)));
        for _ in 0..2 {
            assert!(retry_after_refresh(Some("old"), |_| panic!()));
        }
    }
    REFRESH.set(Refresh::failed("invalid_grant"));
    assert!(!retry_after_refresh(Some("old"), |_| panic!()));
}

#[cfg(test)]
#[test]
fn old_login_failure_waits_for_refresh_and_retries_once() {
    for early in [true, false] {
        REFRESH.set(Refresh::Pending);
        if early {
            assert!(retry_after_refresh(Some("old"), |_| panic!()));
        }
        REFRESH.set(Refresh::Updated);
        let mut retry = None;
        assert!(retry_after_refresh(Some("new"), |cmd| retry = Some(cmd)));
        assert!(matches!(retry, Some(Cmd::Login(t)) if t == "new"));
        assert!(!retry_after_refresh(Some("new"), |_| panic!()));
    }
}

#[cfg(test)]
#[test]
fn login_retry_consumes_the_old_401_and_waits_for_the_new_result() {
    let mut st = state::State::new(Config::default(), false);
    st.cfg.token = Some("new".into());
    st.cfg.refresh_token = Some("refresh".into());
    st.last_refresh_check = Some(Instant::now());
    let failed = Status::Failed("HTTP 401".into());
    for success in [true, false] {
        REFRESH.set(Refresh::Updated);
        let sent = Cell::new(false);
        assert_eq!(auth_action(&mut st, &failed, false, |cmd| {
            assert!(matches!(cmd, Cmd::Login(t) if t == "new"));
            assert!(!sent.replace(true));
        }), AuthAction::Wait);
        assert!(sent.get());
        assert_eq!(auth_action(&mut st, &Status::Connecting, false, |_| panic!()), AuthAction::Wait);
        if success {
            assert_eq!(auth_action(&mut st, &Status::Ready, false, |_| panic!()), AuthAction::Wait);
        } else {
            assert_eq!(auth_action(&mut st, &failed, false, |_| panic!()), AuthAction::Logout);
        }
    }
}

#[cfg(test)]
#[test]
fn net_401_survives_transport_backoff_and_shares_the_player_refresh() {
    let mut st = state::State::new(Config::default(), false);
    st.cfg.refresh_token = Some("refresh".into());
    st.last_refresh_check = Some(Instant::now());
    REFRESH.set(Refresh::Idle);
    assert_eq!(auth_action(&mut st, &Status::Ready, true, |_| panic!()), AuthAction::Refresh);
    REFRESH.set(Refresh::Pending);
    let failed = Status::Failed("HTTP 401".into());
    assert_eq!(auth_action(&mut st, &failed, false, |_| panic!()), AuthAction::Wait);
    REFRESH.set(Refresh::failed("сеть: timeout"));
    assert_eq!(auth_action(&mut st, &Status::Ready, false, |_| panic!()), AuthAction::Wait);
    REFRESH.set(Refresh::RetryAt(Instant::now()));
    assert_eq!(auth_action(&mut st, &Status::Ready, false, |_| panic!()), AuthAction::Refresh);
    st.auth_expired = false;
    REFRESH.set(Refresh::Applying(Instant::now()));
    assert_eq!(auth_action(&mut st, &failed, false, |_| panic!()), AuthAction::Wait);
    assert_eq!(auth_action(&mut st, &Status::Ready, false, |_| panic!()), AuthAction::Wait);
    assert_eq!(auth_action(&mut st, &failed, false, |_| panic!()), AuthAction::Refresh);
}

#[cfg(test)]
#[test]
fn download_cancellation_belongs_to_the_selected_list() {
    let job = ListDownload { uid: "10".into(), list_key: "playlist:10:7".into(), stop: Arc::default(), done: 3, total: 4, active_id: None };
    assert_eq!(job.pct(), 75);
    // У плейлистов разных владельцев могут совпадать и название, и номер.
    assert!(job.stop_for("10", Some("playlist:20:7")).is_none());
    assert!(job.stop_for("10", Some("album:7")).is_none());
    assert!(job.stop_for("10", None).is_none());
    job.stop_for("10", Some("playlist:10:7")).unwrap().store(true, Ordering::Relaxed);
    assert!(job.stop.load(Ordering::Relaxed));

    // У «Мне нравится» ключ страницы одинаков для всех аккаунтов.
    let likes = ListDownload { list_key: ListDownload::key("10", "likes"), ..job };
    assert!(likes.stop_for("10", Some("playlist:10:3")).is_some());
    assert!(likes.stop_for("20", Some("likes")).is_none());
    assert!(likes.stop_for("10", Some("likes")).is_some());
}
