//! Now Playing и медиаклавиши macOS. Обложка общая с мини-плеером.

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker};
use objc2_app_kit::{NSEventTrackingRunLoopMode, NSImage};
use objc2_foundation::{
    NSArray, NSData, NSMutableDictionary, NSNumber, NSObject, NSObjectNSThreadPerformAdditions, NSRunLoop,
    NSRunLoopCommonModes, NSSize, NSString, NSTimer,
};
use objc2_media_player::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ptr::NonNull;
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};
use yamusic_core::api::Track;
use yamusic_core::config::log;
use yamusic_core::player::{Player, Repeat};

use super::{audio_route, main_menu, menubar, sys, MediaEvent};

type Callback = Arc<dyn Fn(MediaEvent) + Send + Sync>;

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = Callback]
    struct RemoteTarget;

    impl RemoteTarget {
        #[unsafe(method(handleMediaEvent:))]
        fn handle_event(&self, event: &MPRemoteCommandEvent) {
            let Some(_mtm) = MainThreadMarker::new() else { return };
            let event = unsafe {
                if let Some(event) = event.downcast_ref::<MPChangeRepeatModeCommandEvent>() {
                    MediaEvent::Repeat(match event.repeatType() {
                        MPRepeatType::One => Repeat::One,
                        MPRepeatType::All => Repeat::All,
                        _ => Repeat::Off,
                    })
                } else if let Some(event) = event.downcast_ref::<MPChangeShuffleModeCommandEvent>() {
                    MediaEvent::Shuffle(event.shuffleType() != MPShuffleType::Off)
                } else {
                    return;
                }
            };
            (self.ivars())(event);
        }
    }
);

struct Session {
    player: Player,
    on_event: Callback,
    timer: Retained<NSTimer>,
    commands: Vec<(Retained<MPRemoteCommand>, Retained<AnyObject>)>,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static UPDATE: RefCell<Update> = RefCell::new(Update::default());
}

fn can_skip(track: Option<&Track>) -> bool {
    track.is_some_and(|t| t.is_episode() || t.is_chapter())
}

pub(super) fn install(player: Player, on_event: impl Fn(MediaEvent) + Send + Sync + 'static) {
    let Some(_mtm) = MainThreadMarker::new() else {
        return;
    };
    remove();
    let on_event: Callback = Arc::new(on_event);
    let target: Retained<RemoteTarget> = unsafe {
        msg_send![
            super(RemoteTarget::alloc().set_ivars(on_event.clone())),
            init
        ]
    };
    let commands = unsafe {
        let center = MPRemoteCommandCenter::sharedCommandCenter();
        let backward = center.skipBackwardCommand();
        let forward = center.skipForwardCommand();
        backward.setPreferredIntervals(&NSArray::from_retained_slice(&[NSNumber::new_f64(15.0)]));
        forward.setPreferredIntervals(&NSArray::from_retained_slice(&[NSNumber::new_f64(30.0)]));
        [
            (backward.into_super(), Some(MediaEvent::SeekBy(-15.0))),
            (forward.into_super(), Some(MediaEvent::SeekBy(30.0))),
            (center.playCommand(), Some(MediaEvent::Play)),
            (center.pauseCommand(), Some(MediaEvent::Pause)),
            (center.togglePlayPauseCommand(), Some(MediaEvent::PlayPause)),
            (center.nextTrackCommand(), Some(MediaEvent::Next)),
            (center.previousTrackCommand(), Some(MediaEvent::Prev)),
            (center.changePlaybackPositionCommand().into_super(), None),
            (center.changeRepeatModeCommand().into_super(), None),
            (center.changeShuffleModeCommand().into_super(), None),
        ]
        .into_iter()
        .map(|(command, event)| {
            let on_event = on_event.clone();
            let target = target.clone();
            let player = player.clone();
            let handler = RcBlock::new(move |arg: NonNull<MPRemoteCommandEvent>| {
                if let Some(event) = event {
                    match event {
                        MediaEvent::SeekBy(delta) => {
                            if player.seek_by(delta).is_none() {
                                return MPRemoteCommandHandlerStatus::CommandFailed;
                            }
                        }
                        _ => on_event(event),
                    }
                } else if let Some(event) = arg.as_ref().downcast_ref::<MPChangePlaybackPositionCommandEvent>() {
                    // Связываем перемотку с текущим треком до перехода в главный поток.
                    player.seek(event.positionTime() as f32);
                } else {
                    // Foundation удерживает событие до вызова селектора в главном потоке.
                    target.performSelectorOnMainThread_withObject_waitUntilDone(
                        sel!(handleMediaEvent:),
                        Some(arg.as_ref()),
                        false,
                    );
                }
                MPRemoteCommandHandlerStatus::Success
            });
            let token = command.addTargetWithHandler(&handler);
            command.setEnabled(!matches!(event, Some(MediaEvent::SeekBy(_))));
            (command, token)
        })
        .collect()
    };

    let tick_player = player.clone();
    let tick = move || {
        autoreleasepool(|_| UPDATE.with(|update| update.borrow_mut().tick(&tick_player)));
    };
    tick();
    let handler = RcBlock::new(move |_: NonNull<NSTimer>| {
        if MainThreadMarker::new().is_some() {
            tick();
        }
    });
    let timer = unsafe {
        let timer = NSTimer::timerWithTimeInterval_repeats_block(0.25, true, &handler);
        timer.setTolerance(0.05);
        let run_loop = NSRunLoop::mainRunLoop();
        run_loop.addTimer_forMode(&timer, NSRunLoopCommonModes);
        run_loop.addTimer_forMode(&timer, NSEventTrackingRunLoopMode);
        timer
    };
    SESSION.with(|session| *session.borrow_mut() = Some(Session { player, on_event, timer, commands }));
}

// Меню и CoreAudio используют ту же очередь, что и MPRemoteCommandCenter.
pub(super) fn dispatch(event: MediaEvent) {
    let callback = SESSION.with_borrow(|session| session.as_ref().map(|s| s.on_event.clone()));
    if let Some(callback) = callback {
        callback(event);
    }
}

pub(super) fn dock_state() -> (Option<(String, bool)>, bool) {
    SESSION.with(|session| {
        let session = session.borrow();
        let Some(session) = session.as_ref() else { return (None, false) };
        let state = session.player.state();
        let track = state.track.map(|t| {
            let liked = session.player.is_liked(&t.id);
            (t.id, liked)
        });
        let playing = track.is_some() && !state.paused;
        (track, playing)
    })
}

pub(super) fn remove() {
    let Some(_mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(session) = SESSION.with(|session| session.borrow_mut().take()) else {
        return;
    };
    session.timer.invalidate();
    unsafe {
        for (command, target) in session.commands {
            command.removeTarget(Some(&target));
            command.setEnabled(false);
        }
        let center = MPNowPlayingInfoCenter::defaultCenter();
        center.setPlaybackState(MPNowPlayingPlaybackState::Stopped);
        center.setNowPlayingInfo(None);
    }
    sys::set_app_nap_disabled(false);
    UPDATE.with(|update| *update.borrow_mut() = Update::default());
}

#[derive(Default)]
struct Update {
    track: Option<Track>,
    playing: bool,
    paused: bool,
    liked: bool,
    modes: Option<(Repeat, bool)>,
    duration: f32,
    published: Option<(Instant, f32)>,
    sampled: Option<(Instant, f32)>,
    cover_url: Option<String>,
    cover: Option<Cover>,
    cover_failures: usize,
    retry_cover_at: Option<Instant>,
    pending: Option<mpsc::Receiver<Option<Vec<u8>>>>,
    cache: VecDeque<(String, Cover)>,
}

impl Update {
    fn tick(&mut self, player: &Player) {
        let s = player.state();
        let track = s.track.as_ref();
        audio_route::check();
        main_menu::tick(&s);
        menubar::update_volume(s.volume);
        let skip = can_skip(track);
        if skip != can_skip(self.track.as_ref()) {
            unsafe {
                let center = MPRemoteCommandCenter::sharedCommandCenter();
                center.nextTrackCommand().setEnabled(!skip);
                center.previousTrackCommand().setEnabled(!skip);
                center.skipBackwardCommand().setEnabled(skip);
                center.skipForwardCommand().setEnabled(skip);
            }
        }
        let playing = track.is_some() && s.playing;
        let liked = track.is_some_and(|t| player.is_liked(&t.id));
        let duration = if s.duration > 0.0 {
            s.duration
        } else {
            track.map_or(0.0, |t| t.duration_ms as f32 / 1000.0)
        };
        let same_track = match (self.track.as_ref(), track) {
            (Some(old), Some(t)) => {
                old.id == t.id
                    && old.title == t.title
                    && old.version == t.version
                    && old.artists == t.artists
                    && old.album_title == t.album_title
                    && old.cover == t.cover
            }
            (None, None) => true,
            _ => false,
        };
        let cover_changed = self.update_cover(
            track,
            self.track.as_ref().and_then(|t| t.cover.as_deref())
                != track.and_then(|t| t.cover.as_deref()),
        );
        let state_changed = self.playing != playing || self.track.is_some() != track.is_some();
        let now = Instant::now();
        let drift = |(at, position): (Instant, f32)| {
            let expected = if playing {
                position + (now - at).as_secs_f32()
            } else {
                position
            };
            let expected = if duration > 0.0 {
                expected.min(duration)
            } else {
                expected
            };
            (expected - s.position).abs()
        };
        let seeked = self
            .sampled
            .is_some_and(|sample| drift(sample) > if playing { 0.6 } else { 0.01 });
        let drifted = self.published.is_some_and(|sample| drift(sample) > 2.0);
        let metadata_changed = !same_track || self.duration != duration || self.published.is_none();
        if metadata_changed
            || state_changed
            || cover_changed
            || (track.is_some() && (seeked || drifted))
        {
            publish(
                track,
                duration,
                s.position,
                playing,
                self.cover.as_ref().map(|cover| &*cover.artwork),
                state_changed || self.published.is_none(),
            );
            self.published = Some((now, s.position));
        }
        if !same_track || state_changed || self.paused != s.paused || cover_changed || self.liked != liked {
            let title = track.map(title);
            menubar::update(
                track.map(|t| t.id.as_str()),
                title.as_deref(),
                track.map_or("", |t| t.artists.as_str()),
                track.is_some() && !s.paused,
                liked,
                self.cover.as_ref().map(|cover| &*cover.image),
            );
        }
        menubar::update_position(s.position, duration, playing && !s.loading, !same_track);
        if self.playing != playing {
            sys::set_app_nap_disabled(playing);
        }
        if self.modes != Some((s.repeat, s.shuffle)) {
            unsafe {
                let center = MPRemoteCommandCenter::sharedCommandCenter();
                center
                    .changeRepeatModeCommand()
                    .setCurrentRepeatType(match s.repeat {
                        Repeat::Off => MPRepeatType::Off,
                        Repeat::All => MPRepeatType::All,
                        Repeat::One => MPRepeatType::One,
                    });
                center
                    .changeShuffleModeCommand()
                    .setCurrentShuffleType(if s.shuffle {
                        MPShuffleType::Items
                    } else {
                        MPShuffleType::Off
                    });
            }
            self.modes = Some((s.repeat, s.shuffle));
        }
        self.track = s.track;
        self.playing = playing;
        self.paused = s.paused;
        self.liked = liked;
        self.duration = duration;
        self.sampled = Some((now, s.position));
    }

    fn cover_failed(&mut self, now: Instant) {
        // Три повтора после первой попытки, без фонового опроса при долгом отсутствии сети.
        self.retry_cover_at = [2, 8, 30].get(self.cover_failures)
            .map(|&seconds| now + Duration::from_secs(seconds));
        self.cover_failures += 1;
    }

    fn update_cover(&mut self, track: Option<&Track>, changed: bool) -> bool {
        if changed {
            // У каждого запроса свой канал. После смены URL старый результат уже некому принять.
            self.pending = None;
            self.cover = None;
            self.cover_failures = 0;
            self.retry_cover_at = None;
            self.cover_url = track.and_then(|t| t.cover_url(400));
        }
        let Some(url) = self.cover_url.as_ref().filter(|_| self.cover.is_none()) else {
            return changed;
        };
        let now = Instant::now();
        if let Some(rx) = self.pending.take() {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {
                    self.pending = Some(rx);
                    return changed;
                }
                result => {
                    let Some(cover) = result.ok().flatten().as_deref().and_then(Cover::new) else {
                        self.cover_failed(now);
                        return changed;
                    };
                    self.cache.push_front((url.clone(), cover));
                    self.cache.truncate(4);
                }
            }
        }
        if let Some((_, cover)) = self.cache.iter().find(|(cached, _)| cached == url) {
            self.cover = Some(cover.clone());
            return true;
        }
        // Следующий трек альбома может использовать тот же URL после исчерпания повторов.
        if self.retry_cover_at.is_none() && self.track.as_ref().map(|t| &t.id) != track.map(|t| &t.id) {
            self.cover_failures = 0;
        }
        if self.cover_failures == 0 || self.retry_cover_at.is_some_and(|at| now >= at) {
            self.retry_cover_at = None;
            let (tx, rx) = mpsc::channel();
            let download = url.clone();
            match std::thread::Builder::new()
                .name("now-playing-cover".into())
                .spawn(move || {
                    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
                    let bytes = CLIENT.get_or_init(reqwest::blocking::Client::new)
                        .get(download)
                        .timeout(Duration::from_secs(10))
                        .send()
                        .ok()
                        .and_then(|response| response.error_for_status().ok())
                        .and_then(|response| response.bytes().ok());
                    let _ = tx.send(bytes.map(|bytes| bytes.to_vec()));
                }) {
                Ok(_) => self.pending = Some(rx),
                Err(e) => {
                    self.cover_failed(now);
                    log(format!("Now Playing: не запустилась загрузка обложки: {e}"));
                }
            }
        }
        changed
    }
}

#[derive(Clone)]
struct Cover {
    image: Retained<NSImage>,
    artwork: Retained<MPMediaItemArtwork>,
}

impl Cover {
    fn new(bytes: &[u8]) -> Option<Self> {
        let data = NSData::with_bytes(bytes);
        let image = NSImage::initWithData(NSImage::alloc(), &data)?;
        // MediaPlayer может запросить изображение из другого потока.
        let remote_image = NSImage::initWithData(NSImage::alloc(), &data)?;
        let size = remote_image.size();
        let artwork = unsafe {
            let handler = RcBlock::new(move |_: NSSize| {
                NonNull::new_unchecked(Retained::autorelease_return(remote_image.clone()))
            });
            MPMediaItemArtwork::initWithBoundsSize_requestHandler(
                MPMediaItemArtwork::alloc(),
                size,
                &handler,
            )
        };
        Some(Self { image, artwork })
    }
}

fn title(track: &Track) -> String {
    if track.version.is_empty() {
        track.title.clone()
    } else {
        format!("{} ({})", track.title, track.version)
    }
}

fn publish(
    track: Option<&Track>,
    duration: f32,
    position: f32,
    playing: bool,
    artwork: Option<&MPMediaItemArtwork>,
    state_changed: bool,
) {
    unsafe {
        let center = MPNowPlayingInfoCenter::defaultCenter();
        let info = track.map(|track| {
            let info = NSMutableDictionary::<NSString, AnyObject>::new();
            let set = |value: &AnyObject, key: &NSString| {
                info.setObject_forKey(value, ProtocolObject::from_ref(key))
            };
            set(&NSString::from_str(&title(track)), MPMediaItemPropertyTitle);
            set(
                &NSString::from_str(&track.artists),
                MPMediaItemPropertyArtist,
            );
            set(
                &NSString::from_str(&track.album_title),
                MPMediaItemPropertyAlbumTitle,
            );
            set(
                &NSNumber::new_f32(duration),
                MPMediaItemPropertyPlaybackDuration,
            );
            set(
                &NSNumber::new_f32(position),
                MPNowPlayingInfoPropertyElapsedPlaybackTime,
            );
            set(
                &NSNumber::new_f64(if playing { 1.0 } else { 0.0 }),
                MPNowPlayingInfoPropertyPlaybackRate,
            );
            if let Some(artwork) = artwork {
                set(artwork, MPMediaItemPropertyArtwork);
            }
            info
        });
        center.setNowPlayingInfo(info.as_deref().map(|info| &**info));
        if state_changed {
            center.setPlaybackState(match (track.is_some(), playing) {
                (false, _) => MPNowPlayingPlaybackState::Stopped,
                (true, false) => MPNowPlayingPlaybackState::Paused,
                (true, true) => MPNowPlayingPlaybackState::Playing,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_is_only_for_episodes_and_chapters() {
        assert!(!can_skip(None));
        for kind in ["music", "fairy-tale", "podcast-episode", "audiobook"] {
            let track = yamusic_core::api::parse_track(&serde_json::json!({"id": 1, "title": "A", "type": kind})).unwrap();
            assert_eq!(can_skip(Some(&track)), matches!(kind, "podcast-episode" | "audiobook"));
        }
    }

    #[test]
    fn cover_retries_are_bounded_and_reset_on_url_change() {
        let mut update = Update::default();
        let now = Instant::now();
        for seconds in [2, 8, 30] {
            update.cover_failed(now);
            assert_eq!(update.retry_cover_at, Some(now + Duration::from_secs(seconds)));
        }
        update.cover_failed(now);
        assert!(update.retry_cover_at.is_none());
        update.update_cover(None, true);
        assert_eq!(update.cover_failures, 0);
        assert!(update.retry_cover_at.is_none());
    }
}
