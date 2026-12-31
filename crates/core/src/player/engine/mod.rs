//! Движок плеера: главный цикл, команды и сообщения; выход, реакции, очередь и загрузка — в подмодулях.

mod flow;
mod loading;
mod output;
mod progress;
mod reactions;
mod ynison;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rodio::Sink;

use crate::api::{Api, Track};
use crate::audio::ahead::Playback;
use crate::audio::decode::Decoded;
use crate::audio::eq::EqParams;
use crate::audio::fade::FadeOut;
use crate::audio::output::Output;
use crate::audio::stream::Buf;
use crate::config::log;

use super::queue::QueueState;
use super::wave_session::{fetch_resume, Feedback, WaveTracker};
use super::{Audio, Cmd, Job, Likes, Loudness, Msg, Notify, PrefetchKey, Reaction, Repeat, Shared, Source, Status};

use reactions::ReactionWrite;
use ynison::Ynison;

/// Пауза перед повтором входа после сетевой ошибки: 2, 5, 10, 20, 30 с, дальше раз в минуту.
fn account_retry_delay(attempt: u32) -> Duration {
    const STEPS: [u64; 5] = [2, 5, 10, 20, 30];
    Duration::from_secs(STEPS.get(attempt.saturating_sub(1) as usize).copied().unwrap_or(60))
}

enum End {
    Finished,
    Skip,
    Dislike,
    /// Волну запустили заново: пропуск, но очередь уже свежая.
    Restart,
}

pub(super) struct Engine {
    tx: Sender<Msg>,
    bg: Sender<Job>,
    shared: Arc<Mutex<Shared>>,
    likes: Likes,
    // Запоминаем подтверждённые реакции, чтобы запоздалый список с сервера их не заменил.
    reaction_writes: HashMap<String, ReactionWrite>,
    reaction_seq: u64,
    pub(super) dislikes: Likes,
    notify: Notify,
    eq: Arc<EqParams>,
    audio: Option<(Output, Sink)>,
    playback: Arc<Playback>,
    last_pos: f32,
    seek_base: f32,
    fade_out: Arc<FadeOut>,
    fading: Option<Sink>,
    crossfade: Duration,
    fade_in: Duration,
    #[cfg(windows)]
    out_name: Option<String>,
    #[cfg(windows)]
    out_checked: Instant,
    broke_at: Option<Instant>,
    held_pos: Option<f32>,
    stall: (f32, Instant),
    api: Option<Api>,
    uid: String,
    q: QueueState,
    wave: WaveTracker,
    current_buf: Option<Arc<Buf>>,
    resume_at: Option<(String, f32)>,
    /// Места в выпусках, записанные за этот запуск: свежее, чем `streamProgress` в треках.
    progress: HashMap<String, f32>,
    progress_at: Instant,
    ynison: Ynison,
    account_retry: Option<(Instant, u32)>,
    auth_gen: u64,
    gen: u64,
    loaded: bool,
    paused: bool,
    volume: f32,
    loudness: Loudness,
    prefetch: Option<(PrefetchKey, Audio)>,
    prefetching: Option<PrefetchKey>,
    prefetch_request: u64,
    failed_prefetch: Option<PrefetchKey>,
    errors_in_row: u32,
    was_playing: bool,
    handled_seek: u64,
}

impl Engine {
    pub(super) fn new(tx: Sender<Msg>, shared: Arc<Mutex<Shared>>, likes: Likes, notify: Notify, eq: Arc<EqParams>) -> Self {
        // Фидбек и лайки — по порядку в отдельном потоке, чтобы не блокировать плеер.
        let (bg, bg_rx) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("bg".into())
            .spawn(move || {
                for job in bg_rx {
                    job();
                }
            })
            .expect("bg thread");
        Engine {
            tx,
            bg,
            shared,
            likes,
            reaction_writes: HashMap::new(),
            reaction_seq: 0,
            dislikes: Default::default(),
            notify,
            eq,
            audio: None,
            playback: Arc::default(),
            last_pos: 0.0,
            seek_base: 0.0,
            #[cfg(windows)]
            out_name: None,
            #[cfg(windows)]
            out_checked: Instant::now(),
            broke_at: None,
            held_pos: None,
            stall: (0.0, Instant::now()),
            api: None,
            uid: String::new(),
            q: QueueState::default(),
            wave: WaveTracker::default(),
            current_buf: None,
            resume_at: None,
            progress: HashMap::new(),
            progress_at: Instant::now(),
            ynison: Ynison::default(),
            account_retry: None,
            auth_gen: 0,
            gen: 0,
            loaded: false,
            paused: true,
            volume: 0.6,
            loudness: Loudness::Square,
            prefetch: None,
            prefetching: None,
            prefetch_request: 0,
            failed_prefetch: None,
            errors_in_row: 0,
            was_playing: false,
            handled_seek: 0,
            fade_out: Arc::default(),
            fading: None,
            crossfade: Duration::ZERO,
            fade_in: Duration::ZERO,
        }
    }

    pub(super) fn run(mut self, rx: Receiver<Msg>) {
        loop {
            match rx.recv_timeout(self.ynison.timeout()) {
                Ok(msg) => {
                    let leave = matches!(msg, Msg::Cmd(Cmd::Leave(_)));
                    self.handle(msg);
                    if leave {
                        break;
                    }
                    self.sync();
                    (self.notify)();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.tick();
        }
    }

    pub(super) fn sh(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap()
    }

    pub(super) fn error(&self, e: impl Into<String>) {
        let e = e.into();
        log(format!("error: {e}"));
        self.sh().error = Some((e, Instant::now()));
        (self.notify)();
    }

    pub(super) fn feedback(&mut self, kind: &'static str, track: Option<&Track>, played: Option<f64>) {
        self.wave.send_feedback(&self.q.source, self.api.clone(), &self.bg, Feedback { kind, track, played, defer: true });
    }

    pub(super) fn end_current(&mut self, fb: Option<&'static str>, defer: bool, reason: &'static str) {
        if self.loaded && self.ynison.session.is_some() {
            if let Some(mut p) = self.playback() {
                if reason == "finish" {
                    p.progress_ms = p.duration_ms;
                }
                self.ynison.last_playback = Some(p);
            }
        }
        self.save_progress(reason == "finish");
        let pos = self.pos();
        let sent = self.play_sent();
        self.wave.end_current(&self.q.source, self.api.clone(), &self.uid, &self.bg, pos, fb, defer, reason, sent);
    }

    fn play_sent(&self) -> impl FnOnce() + Send + 'static {
        let tx = self.tx.clone();
        move || {
            let _ = tx.send(Msg::PlaySent);
        }
    }

    pub(super) fn clear_queue(&mut self) {
        self.wave.clear_queue(self.api.clone(), &self.bg);
        self.q.clear_queue();
        self.prefetch = None;
        self.prefetching = None;
    }

    fn reset(&mut self) {
        self.ynison.reset();
        self.paused = true;
        self.resume_at = None;
        self.broke_at = None;
        self.errors_in_row = 0;
        self.progress.clear();
        self.stop_audio();
        self.release_output();
        self.gen += 1;
        self.wave.reset(self.api.clone(), &self.bg);
        self.q.reset();
        self.prefetch = None;
        self.prefetching = None;
        self.prefetch_request = self.prefetch_request.wrapping_add(1);
        self.current_buf = None;
        let mut s = self.sh();
        s.track = None;
        s.resumed = false;
        s.source = Source::Wave;
        s.loading = false;
        s.playing = false;
        s.paused = true;
        s.position = 0.0;
        s.duration = 0.0;
        s.format.clear();
        s.upcoming.clear();
        s.error = None;
    }

    pub(super) fn fail_auth(&mut self, e: String) {
        log(format!("auth: {e}"));
        self.account_retry = None;
        self.wave.retry_at = None;
        self.ynison.reset();
        if !self.paused {
            self.pause();
        }
        let mut s = self.sh();
        s.loading = false;
        s.status = Status::Failed(e);
    }

    pub(super) fn set_source(&mut self, src: Source) {
        self.wave.remember_source(&src, &self.uid, &self.bg);
        self.q.set_source(src.clone());
        self.sh().source = src;
    }

    /// Состояние движка → Shared для UI.
    pub(super) fn sync(&mut self) {
        let playing = self.loaded && !self.paused && self.sink().map(|s| !s.is_paused()).unwrap_or(false);
        let seeking = self.loaded && self.audio.is_some() && self.playback.seeking();
        let pos = if !self.loaded {
            0.0
        } else if seeking {
            self.last_pos
        } else {
            self.pos()
        };
        if !self.loaded || (self.audio.is_some() && !seeking) {
            self.last_pos = pos;
        }
        let upcoming = self.q.upcoming(30);
        let mut s = self.shared.lock().unwrap();
        s.playing = playing;
        s.paused = self.paused;
        if s.track.is_none() || (s.seek_request == self.handled_seek && !seeking) {
            s.position = pos;
        }
        s.volume = self.volume;
        s.repeat = self.q.repeat;
        s.shuffle = self.q.shuffle;
        s.upcoming = upcoming;
    }

    fn tick(&mut self) {
        if self.loaded && self.sink().is_some_and(Sink::empty) && self.playback.unapplied() {
            // Источник успел закончиться до того, как микшер увидел перемотку.
            if !self.restore_at(self.seek_base) {
                self.reopen_output(self.last_pos, false);
            }
        }
        if self.loaded && self.audio.is_some() && self.playback.failed() {
            self.reopen_output(self.last_pos, false);
            self.error("Не удалось перемотать трек");
        }
        #[cfg(windows)]
        self.check_output();
        self.check_broken();
        self.check_stall();
        self.tick_ynison();
        let playing = self.loaded && !self.paused;
        if playing && self.progress_at.elapsed() >= progress::PROGRESS_EVERY {
            self.save_progress(false);
        }
        if playing {
            let (pos, sent) = (self.pos(), self.play_sent());
            self.wave.report_partial(self.api.clone(), &self.uid, &self.bg, pos, sent);
        }
        if let Some(at) = self.wave.retry_at {
            if Instant::now() >= at {
                self.wave.retry_at = None;
                self.fetch_batch();
            }
        }
        if let (Some((at, n)), Some(api)) = (self.account_retry, self.api.clone()) {
            if Instant::now() >= at {
                self.account_retry = Some((Instant::now() + Duration::from_secs(3600), n));
                self.sh().status = Status::Connecting;
                let (tx, auth_gen) = (self.tx.clone(), self.auth_gen);
                thread::spawn(move || {
                    let _ = tx.send(Msg::Account(auth_gen, api.account()));
                });
            }
        }
        if self.fading.as_ref().is_some_and(|s| s.empty()) {
            self.fading = None;
        }
        if self.crossfade_due() {
            self.start_crossfade();
            self.sync();
            (self.notify)();
            return;
        }
        if self.loaded && !self.paused && self.sink().is_some_and(Sink::empty) && !self.playback.unapplied() {
            self.finish_track();
            self.sync();
            (self.notify)();
            return;
        }
        self.sync();
        if self.loaded && !self.prefetch.as_ref().is_some_and(|(key, _)| self.q.queue.front().is_some_and(|t| key.matches(&t.id))) {
            self.prefetch_next();
        }
        let playing = self.sh().playing;
        if playing != self.was_playing {
            self.was_playing = playing;
            (self.notify)();
        }
    }

    pub(super) fn finish_track(&mut self) {
        if let Some(error) = self.current_buf.as_ref().and_then(|buf| buf.error()) {
            self.stop_audio();
            self.on_load_error(error);
            return;
        }
        self.errors_in_row = 0;
        if self.q.repeat == Repeat::One && self.current_buf.is_some() {
            if let Some(l) = &mut self.wave.listen {
                l.repeated = true;
            }
            self.end_current(None, true, "finish");
            if self.replay() {
                self.publish_status();
                if let Some(t) = self.q.current.clone() {
                    self.wave.begin_listen(&self.q.source, &self.uid, &t, self.loaded && !self.paused, false);
                }
                return;
            }
        }
        self.advance(End::Finished);
    }

    fn replay(&mut self) -> bool {
        let Some(buf) = self.current_buf.clone() else { return false };
        let Ok(src) = Decoded::from_buf(&buf, false) else { return false };
        let src = self.source(src, Duration::ZERO);
        let Some(sink) = self.track_sink() else { return false };
        sink.append(src);
        sink.play();
        true
    }

    pub(super) fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Cmd(c) => self.cmd(c),
            Msg::Remote { request, .. } if request != self.ynison.remote_request || self.ynison.session.is_none() => {}
            Msg::Remote { paused, res, .. } => {
                self.ynison.remote_pending = false;
                if let Ok(Some(r)) = res {
                    self.paused = paused;
                    self.apply_resume(r);
                } else {
                    self.lose_ynison();
                }
            }
            Msg::TransferOut { request } => {
                if request == self.ynison.transfer_request {
                    self.lose_ynison();
                }
            }
            Msg::Claimed { request, res, done } => {
                if request != self.ynison.transfer_request {
                    return done(Err("Перевод воспроизведения отменён".into()));
                }
                match res {
                    Ok(Some(r)) => {
                        self.ynison.cancel_remote();
                        self.paused = false;
                        self.apply_resume(r);
                        self.ynison.remote_load = None;
                    }
                    Ok(None) => {
                        self.ynison.cancel_remote();
                        self.resume();
                    }
                    Err(e) => return done(Err(e)),
                }
                done(Ok(()));
            }
            Msg::Seek { seconds, track_generation, request } => {
                if self.gen == track_generation && self.sh().seek_request == request {
                    self.cmd(Cmd::Seek(seconds));
                }
                self.handled_seek = request;
            }
            Msg::Account(gen, _) if gen != self.auth_gen => {}
            Msg::Account(_, res) => match res {
                Ok(acc) => {
                    self.account_retry = None;
                    self.uid = acc.uid.clone();
                    {
                        let mut s = self.sh();
                        s.status = Status::Ready;
                        s.uid = acc.uid.clone();
                        s.login = acc.login;
                        s.has_plus = acc.has_plus;
                        s.error = None;
                    }
                    self.feedback("radioStarted", None, None);
                    if let Some(api) = self.api.clone() {
                        let tx = self.tx.clone();
                        let (resume_api, resume_tx, gen) = (api.clone(), tx.clone(), self.gen);
                        thread::spawn(move || {
                            let _ = resume_tx.send(Msg::Resume(gen, fetch_resume(&resume_api)));
                        });
                        let uid = acc.uid;
                        thread::spawn(move || {
                            let ids = api.liked_ids(&uid);
                            let _ = tx.send(Msg::Likes(uid.clone(), ids));
                            let ids = api.disliked_ids(&uid);
                            let _ = tx.send(Msg::Dislikes(uid, ids));
                        });
                    }
                }
                Err(e) if e.starts_with("сеть") && self.api.is_some() => {
                    log(format!("account: {e}"));
                    let n = self.account_retry.map_or(0, |(_, n)| n) + 1;
                    self.account_retry = Some((Instant::now() + account_retry_delay(n), n));
                    self.sh().status = if n == 1 { Status::Failed(e) } else { Status::Connecting };
                }
                Err(e) => {
                    log(format!("account: {e}"));
                    self.account_retry = None;
                    self.api = None;
                    self.sh().status = Status::Failed(e);
                }
            },
            Msg::PlaySent => self.sh().plays_sent += 1,
            Msg::Resume(gen, _) if gen != self.gen => {}
            Msg::Resume(_, res) => match res {
                Ok(Some(r)) if self.paused && self.q.current.is_none() => self.apply_resume(r),
                Ok(_) => self.fetch_batch(),
                Err(e) => {
                    log(format!("продолжение: {e}"));
                    self.fetch_batch();
                }
            },
            Msg::Likes(uid, _) if uid != self.uid => {}
            Msg::Likes(_, res) => match res {
                Ok(ids) => self.merge_reactions(ids, Reaction::Like),
                Err(e) => log(format!("likes: {e}")),
            },
            Msg::Dislikes(uid, _) if uid != self.uid => {}
            Msg::Dislikes(_, res) => match res {
                Ok(ids) => self.merge_reactions(ids, Reaction::Dislike),
                Err(e) => log(format!("dislikes: {e}")),
            },
            Msg::ReactionFinished { uid, id, seq, kind, remove, result } => {
                if uid == self.uid {
                    self.finish_reaction(&id, seq, kind, remove, result);
                }
            }
            Msg::Batch { res, replace, gen } => {
                if gen != self.wave.batch_gen {
                    return;
                }
                self.wave.fetching = false;
                match res {
                    Ok(b) => self.on_batch(b, replace),
                    Err(e) if crate::api::is_auth_error(&e) => self.fail_auth(e),
                    Err(e) => {
                        self.error(format!("Не удалось получить треки волны: {e}"));
                        self.wave.retry_at = Some(Instant::now() + Duration::from_secs(5));
                    }
                }
            }
            Msg::Audio { gen, res } => {
                if gen == self.gen {
                    match res {
                        Ok(b) => self.play_loaded(b),
                        Err(e) => self.on_load_error(e),
                    }
                }
            }
            Msg::Prefetch { request, key, res } => {
                if request != self.prefetch_request || self.prefetching.as_ref() != Some(&key) {
                    return;
                }
                self.prefetching = None;
                let id = &key.id;
                let waiting = !self.loaded && self.q.current.as_ref().is_some_and(|t| t.id == *id);
                if !key.matches(id) {
                    if waiting {
                        self.start_download();
                    }
                    return;
                }
                let res = res.and_then(|audio| match audio.0.error() {
                    Some(e) => Err(e),
                    None => Ok(audio),
                });
                match res {
                    Ok(b) if waiting => self.play_loaded(b),
                    Ok(b) => self.prefetch = Some((key, b)),
                    Err(e) => {
                        log(format!("prefetch {id}: {e}"));
                        if waiting {
                            self.start_download();
                        } else {
                            self.failed_prefetch = Some(key);
                        }
                    }
                }
            }
        }
    }

    fn pause(&mut self) {
        self.save_progress(false);
        self.paused = true;
        if let Some(l) = &mut self.wave.listen {
            l.stop();
            l.pause = true;
        }
        self.release_output();
    }

    fn seek_to(&mut self, sec: f32) -> bool {
        if !self.loaded || !sec.is_finite() {
            return false;
        }
        let sec = sec.max(0.0);
        if let Some(l) = &mut self.wave.listen {
            l.seek = true;
        }
        self.fading = None;
        if self.audio.is_some() {
            self.seek_base = sec;
            let _ = self.playback.request(Duration::from_secs_f32(sec));
        } else if self.held_pos.is_some() {
            self.held_pos = Some(sec);
        } else {
            return false;
        }
        true
    }

    pub(super) fn cmd(&mut self, c: Cmd) {
        if matches!(c, Cmd::PlayList { .. } | Cmd::Next | Cmd::Prev | Cmd::Jump(_) | Cmd::Wave(_) | Cmd::TuneWave(_)
            | Cmd::Seek(_) | Cmd::Resume | Cmd::Pause | Cmd::PlayPause | Cmd::Shuffle(_) | Cmd::Enqueue { .. } | Cmd::Repeat(_)
            | Cmd::Dislike(_) | Cmd::AllowExplicit(_)) {
            self.ynison.cancel_remote();
        }
        match c {
            Cmd::Login(token) => {
                self.auth_gen = self.auth_gen.wrapping_add(1);
                self.account_retry = None;
                self.reset();
                self.reaction_writes.clear();
                self.dislikes.lock().unwrap().clear();
                self.sh().disliked = false;
                self.likes.lock().unwrap().clear();
                self.likes_changed();
                let api = Api::new(&token);
                self.api = Some(api.clone());
                {
                    let mut s = self.sh();
                    s.status = Status::Connecting;
                    s.error = None;
                }
                let (tx, auth_gen) = (self.tx.clone(), self.auth_gen);
                thread::spawn(move || {
                    let _ = tx.send(Msg::Account(auth_gen, api.account()));
                });
            }
            Cmd::UpdateToken(token) => {
                if self.uid.is_empty() {
                    self.cmd(Cmd::Login(token));
                    return;
                }
                self.api = Some(Api::new(&token));
                self.errors_in_row = 0;
                // Ответы на запросы со старым токеном не должны менять новую сессию.
                self.ynison.cancel_remote();
                if self.ynison.session.take().is_some() && !self.paused && self.loaded {
                    self.publish_start();
                }
                if matches!(self.sh().status, Status::Failed(_)) {
                    let mut s = self.sh();
                    s.status = Status::Ready;
                    s.error = None;
                }
                if self.q.is_wave() && self.q.current.is_none() {
                    self.wave.batch_gen += 1;
                    self.wave.fetching = false;
                    self.fetch_batch();
                } else if !self.loaded && self.q.current.is_some() {
                    self.gen += 1;
                    self.sh().track_generation = self.gen;
                    self.prefetch_request = self.prefetch_request.wrapping_add(1);
                    self.prefetching = None;
                    self.start_download();
                }
            }
            Cmd::Logout => {
                self.auth_gen = self.auth_gen.wrapping_add(1);
                self.account_retry = None;
                self.reset();
                self.api = None;
                self.uid.clear();
                self.likes.lock().unwrap().clear();
                self.reaction_writes.clear();
                self.dislikes.lock().unwrap().clear();
                self.sh().disliked = false;
                self.likes_changed();
                let mut s = self.sh();
                s.status = Status::LoggedOut;
                s.login.clear();
                s.uid.clear();
                s.has_plus = false;
            }
            Cmd::Resume => self.resume(),
            Cmd::Leave(done) => self.leave(done),
            Cmd::TransferDevice(target, done) => self.transfer_device(target, done),
            Cmd::PlayPause if self.paused => self.resume(),
            Cmd::Pause if self.paused => {}
            Cmd::Pause | Cmd::PlayPause => {
                self.pause();
                self.publish_status();
            }
            Cmd::Next => {
                self.errors_in_row = 0;
                if self.q.current.is_some() {
                    self.advance(End::Skip);
                }
            }
            Cmd::Prev => self.prev(),
            Cmd::Seek(sec) => {
                if self.seek_to(sec) {
                    self.ynison.seek_due = Some(Instant::now() + Duration::from_millis(200));
                }
            }
            #[cfg(any(target_os = "android", test))]
            Cmd::SystemVolume(level, max) => {
                if max <= 0 {
                    return;
                }
                let v = level.clamp(0, max) as f32 / max as f32;
                if self.ynison.system_volume != Some(v) {
                    self.ynison.system_volume = Some(v);
                    self.ynison.volume_due = Some(Instant::now() + Duration::from_millis(250));
                }
            }
            Cmd::Volume(v) => {
                let v = v.clamp(0.0, 1.0);
                if v.is_finite() && v != self.volume {
                    self.volume = v;
                    self.apply_volume();
                    self.ynison.volume_due = Some(Instant::now() + Duration::from_millis(250));
                }
            }
            Cmd::Loudness(l) => {
                self.loudness = l;
                self.apply_volume();
            }
            Cmd::LikeTrack(t, saved) => self.toggle_like(t, saved),
            Cmd::Dislike(done) => {
                let Some(track) = self.q.current.clone() else { return };
                let remove = self.dislikes.lock().unwrap().contains(&track.id);
                self.write_reaction(&track, Reaction::Dislike, remove, done);
                if !remove {
                    self.advance(End::Dislike);
                }
            }
            Cmd::DislikeTrack(track, done) => {
                let remove = self.dislikes.lock().unwrap().contains(&track.id);
                self.write_reaction(&track, Reaction::Dislike, remove, done);
            }
            Cmd::Wave(src) => self.start_wave(src, true),
            Cmd::TuneWave(settings) => {
                self.start_wave(Source::Wave, false);
                self.wave.session.clear();
                self.wave.clone_pending = false;
                self.wave.restore_last = None;
                self.wave.wave_restored = true;
                self.wave.tune = Some(settings);
                self.fetch_batch_with(true);
            }
            Cmd::PlayList { source, tracks, start, after } => {
                if tracks.is_empty() {
                    return;
                }
                if !crate::api::allow_explicit() && tracks.iter().all(|t| t.explicit) {
                    self.error("Здесь только треки 18+. Их можно включить в меню профиля");
                    return;
                }
                self.end_current(Some("skip"), true, "other_track");
                self.clear_queue();
                self.q.push_current_to_history();
                self.q.prepare_play_list(tracks, start, after);
                self.set_source(source);
                self.advance(End::Skip);
            }
            Cmd::Jump(i) => {
                if i >= self.q.queue.len() {
                    return;
                }
                self.end_current(Some("skip"), true, "other_track");
                if self.q.jump(i) {
                    self.stop_audio();
                    self.play_from_queue();
                    self.refresh_wave();
                    self.wave.flush_feedback(self.api.clone(), &self.bg);
                }
            }
            Cmd::Repeat(r) => {
                if r != self.q.repeat {
                    self.q.set_repeat(r);
                    self.publish_queue();
                }
            }
            Cmd::Enqueue { tracks, next } => {
                if tracks.is_empty() {
                    return;
                }
                self.q.enqueue(tracks, next);
                self.publish_queue();
                if next {
                    self.prefetch = None;
                    if self.loaded {
                        self.prefetch_next();
                    }
                }
            }
            Cmd::AllowExplicit(allow) => self.set_allow_explicit(allow),
            Cmd::Crossfade(over) => self.crossfade = over,
            Cmd::Shuffle(on) => {
                if self.q.set_shuffle(on) {
                    self.publish_queue();
                    self.prefetch = None;
                    if self.loaded {
                        self.prefetch_next();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn pause_during_loading_never_resumes() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.paused = false;
    e.sh().loading = true;
    for _ in 0..2 {
        e.cmd(Cmd::Pause);
        e.sync();
        let s = e.sh();
        assert!(s.paused && s.loading && !s.playing);
    }
}
