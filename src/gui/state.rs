//! Состояние интерфейса, разложенное по доменам.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use slint::{Image, Rgba8Pixel, SharedPixelBuffer, Timer};
use yamusic_core::api::{target, Album, Card, Pin, Playlist, RadioStation, SearchHistoryEntry, Track};
use yamusic_core::config::Config;
use yamusic_core::data::net_store::{Data, Net};
use yamusic_core::player::trailer::Trailer;

use super::scroll_memory;

/// Активная загрузка списка треков, которую можно отменить.
pub(super) struct ListDownload {
    pub uid: String,
    pub list_key: String,
    pub stop: Arc<AtomicBool>,
    pub done: usize,
    pub total: usize,
    pub active_id: Option<String>,
}

impl ListDownload {
    pub(super) fn matches(&self, uid: &str, list_key: Option<&str>) -> bool {
        let Some(key) = list_key else { return false };
        self.uid == uid && self.list_key == Self::key(uid, key)
    }

    pub(super) fn stop_for(&self, uid: &str, list_key: Option<&str>) -> Option<&AtomicBool> {
        self.matches(uid, list_key).then_some(&self.stop)
    }

    pub(super) fn pct(&self) -> i32 {
        (self.done * 100).checked_div(self.total).map_or(0, |p| p.min(100) as i32)
    }

    pub(super) fn key(uid: &str, key: &str) -> String {
        if key == "likes" { target::playlist(uid, 3) } else { key.to_string() }
    }
}

/// Живое пятно «Моей волны»: что уже отправлено потоку анимации, повторно одно и то же не шлётся.
#[derive(Default)]
pub(super) struct VibeAnim {
    pub handle: Option<crate::vibe::Vibe>,
    pub mounted: bool,
    pub occluded: bool,
    pub visible: Option<bool>,
    pub playing: Option<bool>,
    pub palette: Option<crate::vibe::Palette>,
    /// Трек и был ли он лайкнут: лайк того же трека — вспышка, как у оригинала.
    pub like: Option<(String, bool)>,
    /// Кадры не успевали: до перезапуска остаётся неподвижная картинка.
    pub failed: bool,
    /// Видимая часть холста в пикселях счёта; нули — страница её ещё не сообщила.
    pub crop: [usize; 4],
}

#[derive(Default)]
pub(super) struct NavState {
    pub history: Vec<scroll_memory::Visit>,
    pub forward: Vec<scroll_memory::Visit>,
}

#[derive(Default)]
pub(super) struct WaveUiState {
    pub wheel: Vec<yamusic_core::api::WheelItem>,
    /// Для какой волны загружено колесо; None — ещё не грузили.
    pub wheel_seeds: Option<Vec<String>>,
    /// Настройки «Моей волны», выбранные здесь (seeds `setting…`).
    pub tune_seeds: Vec<String>,
    /// Волны в Коллекции, ключи — `api::wave_key`.
    pub liked: HashSet<String>,
    /// Пункты меню волны, чей запрос ещё идёт: повторный клик по ним ничего не делает.
    pub busy: HashSet<&'static str>,
    /// Настройки «Моей волны» с сервера, выбранный вариант в каждой группе и картинки вариантов.
    pub tune: Vec<(yamusic_core::api::WaveSettingGroup, usize, Vec<Image>)>,
    /// Фото исполнителя для «Моей волны» как пришло; `cutout_gen` растёт с каждой сменой фото.
    pub cutout_raw: Option<SharedPixelBuffer<Rgba8Pixel>>,
    pub cutout_gen: u64,
    /// С какой доли высоты фото растворять его низ — сообщает раскладка страницы волны.
    pub cutout_from: Option<f32>,
    /// Фото растворяется в фоне: следующий расчёт — когда закончится этот.
    pub cutout_busy: bool,
    pub blob_src: Option<SharedPixelBuffer<Rgba8Pixel>>,
    pub blob_retry: Option<Instant>,
    pub vibe_key: Option<(bool, Option<[u8; 3]>)>,
    pub vibe: VibeAnim,
}

#[derive(Default)]
pub(super) struct CollectionState {
    pub pins: Vec<Pin>,
    /// Когда закрепы последний раз сверялись с сервером: их могли поменять в другом клиенте.
    pub pins_checked: Option<Instant>,
    pub playlists: Vec<Playlist>,
    pub albums: Vec<Album>,
    pub shown: Option<Arc<Data>>,
    /// Ширина карточек, под которую взяты обложки, и прежняя: её обложки видны, пока грузятся новые.
    pub card_w: [f32; 2],
    pub pl_tab: usize,
    pub album_tab: usize,
    pub liked_albums: HashSet<String>,
    pub liked_playlists: HashSet<String>,
    pub pending_playlist_likes: HashMap<String, Arc<()>>,
    pub playlist_card_menu: Option<(String, String)>,
    pub visibility: HashMap<String, Visibility>,
}

#[derive(Default)]
pub(super) struct ListState {
    pub key: Option<String>,
    pub shown: Option<Arc<Data>>,
    pub view: Vec<usize>,
    pub saved: Option<(HashSet<String>, HashSet<String>)>,
    pub singles: HashMap<String, Arc<AtomicBool>>,
    pub prompt_playlist: Option<(String, String)>,
    /// Только что созданный плейлист: когда откроется, сразу править название.
    pub rename_key: Option<String>,
    /// Аккаунт и ключ списка, для которого можно отменить загрузку.
    pub download: Option<ListDownload>,
}

#[derive(Default)]
pub(super) struct ArtistState {
    pub key: Option<String>,
    pub shown: Option<Arc<Data>>,
    pub tracks: Vec<Track>,
    pub liked: HashSet<String>,
    /// None, пока список не пришёл с сервера.
    pub disliked: Option<HashSet<String>>,
    pub dislike_changes: HashMap<String, bool>,
    pub pending: HashSet<String>,
}

#[derive(Default)]
pub(super) struct SearchState {
    pub shown: Option<Arc<Data>>,
    pub results_key: Option<String>,
    pub results_shown: Option<Arc<Data>>,
    pub results: Vec<Track>,
    pub timer: Option<Timer>,
    pub chart: Vec<Track>,
    pub history: Vec<SearchHistoryEntry>,
}

#[derive(Default)]
pub(super) struct BrowseState {
    /// «Смотреть всё»: ключ страницы, её вкладки и выбранная вкладка.
    pub grid_key: Option<String>,
    pub grid_titles: HashMap<String, String>,
    pub grid: Vec<(String, Vec<Card>)>,
    pub grid_tab: usize,
    /// Лендинг по скелету («Жанры», «Эпохи»): id скелета.
    pub landing_key: Option<String>,
    pub cards: HashMap<String, Vec<Card>>,
}

/// Пока запрос в пути, повторные нажатия меняют только желаемое состояние.
pub(super) struct Visibility {
    pub confirmed: bool,
    pub desired: bool,
    pub saving: bool,
    /// До перечитывания с сервера не показываем старое значение из кэша.
    pub stale: std::sync::Weak<Data>,
}

impl Visibility {
    pub fn toggle(&mut self) -> bool {
        self.desired = !self.desired;
        !std::mem::replace(&mut self.saving, true)
    }

    pub fn finish(&mut self, sent: bool, success: bool) -> bool {
        if success {
            self.confirmed = sent;
        }
        self.saving = self.desired != sent;
        if !self.saving {
            self.desired = self.confirmed;
        }
        self.saving
    }
}

#[derive(Default)]
pub(super) struct MenuState {
    pub playlist_data: Option<Arc<Data>>,
    pub playlist_request: Arc<()>,
    pub track: Option<Track>,
    pub playlists: Vec<Playlist>,
    /// Картинка, у которой открыли меню «Скопировать изображение».
    pub image: Option<slint::Image>,
}

pub(super) struct LyricsState {
    pub for_key: Option<String>,
    pub track: Option<String>,
    pub lines: Vec<yamusic_core::api::SyncLine>,
    /// Текст без меток времени: все строки видны, прокрутка свободная.
    pub is_static: bool,
    pub target: i32,
    pub wheel_timer: Option<Timer>,
    pub mouse_timer: Option<Timer>,
}

impl Default for LyricsState {
    fn default() -> Self {
        Self {
            for_key: None,
            track: None,
            lines: Vec::new(),
            is_static: false,
            target: -1,
            wheel_timer: None,
            mouse_timer: None,
        }
    }
}

#[derive(Default)]
pub(super) struct PlaybackUiState {
    pub queue_ids: Vec<String>,
    pub trailer: Option<Trailer>,
    pub plays_sent: u64,
    /// Последняя ошибка плеера: одно и то же сообщение показываем один раз.
    pub error: Option<String>,
}

/// Станции «Радио» классического интерфейса.
#[derive(Default)]
pub(super) struct RadioState {
    pub stations: Option<Vec<RadioStation>>,
    pub tiles: Vec<RadioStation>,
    pub requested: bool,
    pub shown: bool,
    /// Жанр, чьи поджанры открыты.
    pub genre: Option<String>,
}

#[derive(Default)]
pub(super) struct ClassicState {
    pub radio: RadioState,
    /// Порядок «Альбомов» и «Исполнителей»: `albums` → `title`.
    pub sort: HashMap<String, String>,
}

#[derive(Default)]
pub(super) struct ProfileChanges {
    pub albums: HashSet<String>,
    pub playlists: HashSet<String>,
    pub waves: HashSet<String>,
    pub pins: bool,
    pub less_ai: bool,
    pub privacy: bool,
}

pub(super) struct State {
    pub profile_changes: Option<ProfileChanges>,
    pub cfg: Config,
    pub dark: bool,
    pub uid: String,
    pub net: Option<Net>,
    /// В том числе однократный 401 от Net: помним до успешного продления или выхода.
    pub auth_expired: bool,
    pub last_refresh_check: Option<Instant>,
    /// Пока пользователь ничего не включил, плеер показывается пустым — как в официальном приложении.
    pub started: bool,
    pub plus_warned: bool,
    pub likes_private: bool,
    pub track_id: Option<String>,
    pub toast_timer: Option<Timer>,
    /// Включённые серверные эксперименты оригинала (`WebNext…` с группой `on`).
    pub experiments: HashSet<String>,
    pub nav: NavState,
    pub wave: WaveUiState,
    pub collection: CollectionState,
    pub list: ListState,
    pub artist: ArtistState,
    pub search: SearchState,
    pub browse: BrowseState,
    pub menu: MenuState,
    pub lyrics: LyricsState,
    pub playback: PlaybackUiState,
    pub classic: ClassicState,
}

impl State {
    pub(super) fn new(cfg: Config, dark: bool) -> Self {
        Self {
            profile_changes: None,
            cfg,
            dark,
            uid: String::new(),
            net: None,
            auth_expired: false,
            last_refresh_check: None,
            started: false,
            plus_warned: false,
            likes_private: false,
            track_id: None,
            toast_timer: None,
            experiments: HashSet::new(),
            nav: NavState::default(),
            wave: WaveUiState::default(),
            collection: CollectionState::default(),
            list: ListState::default(),
            artist: ArtistState::default(),
            search: SearchState::default(),
            browse: BrowseState::default(),
            menu: MenuState::default(),
            lyrics: LyricsState::default(),
            playback: PlaybackUiState::default(),
            classic: ClassicState::default(),
        }
    }

    pub(super) fn download_stop(&self) -> Option<&AtomicBool> {
        self.list.shown.as_ref()?;
        self.list.download.as_ref()?.stop_for(&self.uid, self.list.key.as_deref())
    }

    /// Полный сброс данных и кэшей текущей сессии при выходе или протухании входа.
    pub(super) fn reset_session(&mut self) {
        self.profile_changes = None;
        self.toast_timer = None;
        self.auth_expired = false;
        self.last_refresh_check = None;
        self.net = None;
        self.started = false;
        self.plus_warned = false;
        self.likes_private = false;
        self.uid.clear();
        self.track_id = None;
        self.experiments.clear();
        self.nav = NavState::default();
        self.collection = CollectionState::default();
        for stop in self.list.singles.values() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(dl) = self.list.download.take() {
            dl.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.list = ListState::default();
        self.artist = ArtistState::default();
        self.search = SearchState::default();
        self.browse = BrowseState::default();
        self.menu = MenuState::default();
        self.lyrics = LyricsState::default();
        self.playback = PlaybackUiState::default();
        self.classic.radio = RadioState::default();
        self.wave.wheel.clear();
        self.wave.wheel_seeds = None;
        self.wave.tune_seeds.clear();
        self.wave.liked.clear();
        self.wave.busy.clear();
        self.wave.tune.clear();
        self.wave.cutout_raw = None;
        self.wave.cutout_gen = self.wave.cutout_gen.wrapping_add(1);
        self.wave.vibe_key = None;
    }
}

#[cfg(test)]
#[test]
fn privacy_writes_are_serial_and_rollback_to_last_success() {
    let mut value = Visibility { confirmed: true, desired: true, saving: false, stale: Default::default() };
    assert!(value.toggle());
    assert!(!value.toggle());
    assert!(value.finish(false, true));
    assert!(value.desired);
    assert!(!value.finish(true, false));
    assert!(!value.desired);
    assert!(value.toggle());
    assert!(!value.toggle());
    assert!(!value.toggle());
    assert!(!value.finish(true, true));
    assert!(value.desired);
}

#[cfg(test)]
#[test]
fn session_reset_cancels_downloads_and_forgets_account_data() {
    let mut st = State::new(Config::default(), false);
    let single = Arc::new(AtomicBool::new(false));
    let batch = Arc::new(AtomicBool::new(false));
    st.list.singles.insert("track".into(), single.clone());
    st.list.download = Some(ListDownload {
        uid: "10".into(), list_key: "likes".into(), stop: batch.clone(), done: 0, total: 1, active_id: None,
    });
    st.list.saved = Some(Default::default());
    st.profile_changes = Some(Default::default());
    st.auth_expired = true;
    st.wave.vibe.occluded = true;
    st.reset_session();
    assert!(single.load(std::sync::atomic::Ordering::Relaxed));
    assert!(batch.load(std::sync::atomic::Ordering::Relaxed));
    assert!(st.list.saved.is_none() && st.profile_changes.is_none());
    assert!(!st.auth_expired);
    assert!(st.wave.vibe.occluded);
}
