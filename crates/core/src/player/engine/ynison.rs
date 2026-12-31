//! Синхронизация плеера с Ynison. До запуска звука только читаем состояние.

#[cfg(test)]
mod tests;

use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use crate::api::ynison::{Change, Event, Now, Playback, Playing, Session, Update};
use crate::player::wave_session::resolve_playing;
use crate::player::Msg;

use super::Engine;

const YNISON_EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Ynison {
    pub session: Option<Session>,
    pub seek_due: Option<Instant>,
    pub volume_due: Option<Instant>,
    pub system_volume: Option<f32>,
    pub remote_request: u64,
    /// Перевод между устройствами не прерывает загрузку очереди до подтверждения.
    pub transfer_request: u64,
    pub remote_pending: bool,
    /// Поколение удалённой загрузки и признак локального изменения паузы.
    pub remote_load: Option<(u64, bool)>,
    /// Позиция на случай выхода, пока следующий трек ещё грузится.
    pub last_playback: Option<Playback>,
    published: Option<Instant>,
}

impl Ynison {
    pub fn timeout(&self) -> Duration {
        let now = Instant::now();
        [self.seek_due, self.volume_due].into_iter().flatten()
            .map(|at| at.saturating_duration_since(now)).fold(Duration::from_millis(200), Duration::min)
    }

    fn invalidate_transfer(&mut self) -> u64 {
        self.transfer_request = self.transfer_request.wrapping_add(1);
        self.transfer_request
    }

    pub fn cancel_remote(&mut self) {
        self.remote_request += 1;
        self.invalidate_transfer();
        self.remote_pending = false;
    }

    pub fn reset(&mut self) {
        *self = Self {
            remote_request: self.remote_request + 1,
            transfer_request: self.invalidate_transfer(),
            system_volume: self.system_volume,
            ..Self::default()
        };
    }
}

impl Engine {
    pub(super) fn playback(&self) -> Option<Playback> {
        let current = self.q.current.as_ref()?;
        let pos = if self.loaded {
            self.pos()
        } else {
            self.resume_at.as_ref().filter(|(id, _)| id == &current.id).map_or(0.0, |(_, pos)| *pos)
        };
        Some(Playback {
            duration_ms: current.duration_ms,
            progress_ms: ((pos * 1000.0).round() as u64).min(current.duration_ms),
            paused: self.paused || !self.loaded || self.sink().is_some_and(|s| s.is_paused()),
        })
    }

    pub(super) fn ynison_now(&self) -> Option<Now> {
        self.wave.ynison_now(&self.q, &self.uid, self.playback()?)
    }

    pub(super) fn publish_start(&mut self) {
        if self.ynison.session.is_none() {
            if self.paused || !self.loaded {
                return;
            }
            let Some(api) = &self.api else { return };
            let volume = self.ynison.system_volume.unwrap_or(self.volume);
            self.ynison.session = Some(Session::start(api.token().to_owned(), volume));
        }
        self.publish_queue();
    }

    pub(super) fn publish_queue(&mut self) {
        if !self.loaded {
            // Локальное изменение очереди опубликует play_loaded после загрузки.
            self.ynison.remote_load = None;
            return;
        }
        if self.ynison.remote_pending {
            return;
        }
        let Some(session) = &self.ynison.session else { return };
        if let Some(now) = self.ynison_now() {
            self.ynison.seek_due = None;
            self.ynison.published = Some(Instant::now());
            session.send(Update::Queue(now));
        }
    }

    pub(super) fn publish_status(&mut self) {
        self.ynison.seek_due = None;
        self.ynison.published = Some(Instant::now());
        if let Some((_, changed)) = &mut self.ynison.remote_load {
            *changed = true;
        }
        if self.loaded && !self.ynison.remote_pending {
            if let (Some(session), Some(status)) = (&self.ynison.session, self.playback()) {
                session.send(Update::Status(status));
            }
        }
    }

    pub(super) fn publish_end(&mut self, finished: bool) {
        self.ynison.seek_due = None;
        if let (Some(session), Some(mut status)) = (&self.ynison.session, self.playback()) {
            status.paused = true;
            if finished {
                status.progress_ms = status.duration_ms;
            }
            session.send(Update::Status(status));
        }
    }

    pub(super) fn leave(&mut self, done: Sender<()>) {
        let reply = match self.progress_job(false) {
            Some(job) => {
                let (tx, rx) = mpsc::channel();
                let _ = self.bg.send(Box::new(move || {
                    job();
                    let _ = rx.recv();
                    let _ = done.send(());
                }));
                tx
            }
            None => done,
        };
        let Some(session) = self.ynison.session.take() else {
            let _ = reply.send(());
            return;
        };
        let status = if self.ynison.remote_pending {
            None
        } else if self.loaded {
            self.playback().or(self.ynison.last_playback)
        } else {
            self.ynison.last_playback
        };
        let status = status.map(|p| Playback { paused: true, ..p });
        session.send(Update::Leave(status, reply));
    }

    pub(super) fn lose_ynison(&mut self) {
        self.ynison.reset();
        if !self.paused {
            self.pause();
        }
    }

    pub(super) fn transfer_device(&mut self, target: Option<String>, done: Box<dyn FnOnce(crate::api::Res<()>) + Send>) {
        let request = self.ynison.invalidate_transfer();
        let Some(api) = self.api.clone() else {
            done(Err("нет входа".into()));
            return;
        };
        if let Some(target_id) = target {
            let now = if self.ynison.session.is_some() {
                self.publish_status();
                None
            } else {
                self.ynison_now().map(|mut n| {
                    n.playback.paused = false;
                    n
                })
            };
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let res = crate::api::ynison::transfer(api.token(), &crate::api::ynison::device_id(), &target_id, now);
                if res.is_ok() {
                    let _ = tx.send(Msg::TransferOut { request });
                }
                done(res);
            });
            return;
        }
        if !self.paused && self.ynison.session.is_some() {
            done(Ok(()));
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let ctl = format!("{}-ctl", crate::api::ynison::device_id());
            let res = crate::api::ynison::playing(api.token(), &ctl).and_then(|p| resolve_playing(&api, p));
            let _ = tx.send(Msg::Claimed { request, res, done });
        });
    }

    pub(super) fn tick_ynison(&mut self) {
        self.poll_ynison();
        let now = Instant::now();
        let due = self.ynison.published.is_some_and(|at| at.elapsed() >= YNISON_EVERY);
        if self.ynison.seek_due.is_some_and(|at| now >= at) || (self.loaded && !self.paused && due) {
            self.publish_status();
        }
        if self.ynison.volume_due.is_some_and(|at| now >= at) {
            self.ynison.volume_due = None;
            if let Some(session) = &self.ynison.session {
                session.send(Update::Volume(self.ynison.system_volume.unwrap_or(self.volume)));
            }
        }
    }

    fn poll_ynison(&mut self) {
        while let Some(event) = self.ynison.session.as_mut().and_then(Session::poll) {
            match event {
                Event::Lost => self.lose_ynison(),
                Event::AuthFailed(e) => self.fail_auth(e),
                Event::Volume(volume) => {
                    self.ynison.volume_due = None;
                    self.volume = volume;
                    self.apply_volume();
                }
                Event::Player(p, change) => self.remote_player(p, change),
            }
            self.sync();
            (self.notify)();
        }
    }

    fn remote_player(&mut self, mut p: Playing, change: Change) {
        self.ynison.invalidate_transfer();
        self.ynison.remote_request += 1;
        self.ynison.seek_due = None;
        self.ynison.published = Some(Instant::now());
        let same = self.q.current.as_ref().is_some_and(|t| Some(t.id.as_str()) == p.track_id());
        // Изменение повтора приходит как полная очередь с прежним статусом.
        // В этом случае не перезагружаем аудио и не перематываем его назад.
        let queue_changed = change != Change::Status;
        let now = (queue_changed && !self.ynison.remote_pending).then(|| self.ynison_now()).flatten();
        let same_queue = now.as_ref().is_some_and(|now| now.same_queue(&p));
        if same_queue {
            self.q.set_repeat(p.repeat);
            if change == Change::Queue {
                return;
            }
        } else if change == Change::Queue && same && self.loaded {
            if let Some(now) = now {
                keep_local_status(&now, &mut p);
            }
        }
        if (queue_changed && !same_queue) || !same || self.ynison.remote_pending {
            let Some(api) = self.api.clone() else { return };
            self.ynison.remote_pending = true;
            if !self.paused {
                self.pause();
            }
            let (tx, request, paused) = (self.tx.clone(), self.ynison.remote_request, p.paused);
            std::thread::spawn(move || {
                let res = resolve_playing(&api, p);
                let _ = tx.send(Msg::Remote { request, paused, res });
            });
            return;
        }
        if let Some((_, changed)) = &mut self.ynison.remote_load {
            *changed = false;
        }
        if p.paused && !self.paused {
            self.pause();
        }
        let position = p.progress_ms as f32 / 1000.0;
        if !self.loaded {
            self.resume_at = p.track_id().map(|id| (id.to_owned(), position));
        } else if (position - self.pos()).abs() > 0.25 {
            self.seek_to(position);
        }
        if !p.paused && self.paused {
            self.play();
        }
    }
}

/// При смене очереди прежний статус может отставать на минуту. Различаем повторы одного трека.
fn keep_local_status(now: &Now, p: &mut Playing) {
    let Some(id) = p.track_id() else { return };
    let local = now.tracks[..now.index].iter().filter(|t| t.id == id).count();
    let remote = p.track_ids[..p.index].iter().filter(|t| t.as_str() == id).count();
    if now.entity_type == p.entity_type && now.entity_id == p.entity_id && local == remote {
        p.progress_ms = now.playback.progress_ms;
        p.paused = now.playback.paused;
    }
}
