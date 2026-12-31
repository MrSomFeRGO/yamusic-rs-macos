//! Аудиовыход движка: устройство, громкость, кроссфейд, зависания и восстановление.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rodio::{Sink, Source as _};

use crate::audio::ahead::Ahead;
use crate::audio::decode::Decoded;
use crate::audio::eq::Eq;
use crate::audio::fade::Fade;
use crate::audio::output::Output;
use crate::config::log;
use crate::player::{Loudness, Repeat};

use super::{Engine, End};

/// Имя выхода по умолчанию.
#[cfg(windows)]
fn default_output_name() -> Option<String> {
    use rodio::cpal::traits::HostTrait;
    use rodio::DeviceTrait;
    rodio::cpal::default_host().default_output_device()?.name().ok()
}

/// Многоканальные выходы Windows (виртуальные 7.1 у гарнитур) искажают f32, а i32 играют чисто: cpal#892.
#[cfg(windows)]
fn open_surround() -> Option<Output> {
    use rodio::cpal::traits::HostTrait;
    use rodio::cpal::SampleFormat;
    use rodio::DeviceTrait;
    let dev = rodio::cpal::default_host().default_output_device()?;
    let def = dev.default_output_config().ok()?;
    if def.channels() <= 2 || def.sample_format() == SampleFormat::I32 {
        return None;
    }
    let rate = def.sample_rate();
    let cfg = dev
        .supported_output_configs()
        .ok()?
        .find(|c| {
            c.sample_format() == SampleFormat::I32
                && c.channels() == def.channels()
                && c.min_sample_rate() <= rate
                && rate <= c.max_sample_rate()
        })?
        .with_sample_rate(rate);
    let out = Output::open_with(&dev, cfg).ok()?;
    log(format!("аудиовыход: {} каналов, i32", def.channels()));
    Some(out)
}

/// Только выход по умолчанию: `try_default` при неудаче молча берёт любое другое устройство (#53).
/// Кроме него — выходы сервера звука, карты (`hw:…`) не берём.
fn open_output() -> Result<Output, rodio::StreamError> {
    use rodio::cpal::traits::HostTrait;
    #[cfg(windows)]
    if let Some(out) = open_surround() {
        return Ok(out);
    }
    let host = rodio::cpal::default_host();
    let mut last = None;
    if let Some(dev) = host.default_output_device() {
        match Output::open(&dev) {
            Ok(out) => return Ok(out),
            Err(e) => last = Some(e),
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(out) = open_server_output(&host) {
        return Ok(out);
    }
    Err(last.unwrap_or(rodio::StreamError::NoDevice))
}

/// ALSA-«default» на системе с PipeWire или PulseAudio смотрит на карту, которую сервер звука
/// уже занял, и открыть её нельзя. Тогда звук идёт через сам сервер: плагином pipewire или
/// pulse. Сырые карты (`hw:…`) не берём: это тот самый HDMI, из-за которого звук открывают
/// только по умолчанию (#53).
#[cfg(target_os = "linux")]
fn open_server_output(host: &rodio::cpal::Host) -> Option<Output> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    let mut pulse = None;
    for dev in host.devices().ok()? {
        let Ok(name) = dev.name() else { continue };
        if name != "pipewire" && name != "pulse" {
            continue;
        }
        match Output::open(&dev) {
            Ok(out) => {
                log(format!("аудиовыход: {name}"));
                if name == "pipewire" {
                    return Some(out);
                }
                pulse = Some(out);
            }
            Err(e) => log(format!("аудиовыход {name}: {e}")),
        }
    }
    pulse
}

/// Что сказать, когда звуковой выход не открылся.
#[cfg(target_os = "macos")]
pub(super) const NO_OUTPUT: &str = "Не открылся звуковой выход по умолчанию";
#[cfg(target_os = "linux")]
pub(super) const NO_OUTPUT: &str = "Не открылся ни один звуковой выход. Для PipeWire нужен pipewire-alsa";
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) const NO_OUTPUT: &str = "Не найдено аудиоустройство";

/// Сколько могут стоять часы выхода при воспроизведении.
const STALL_LIMIT: Duration = Duration::from_secs(3);

/// Если выход снова сломался быстрее этого, не переоткрываем его, а ставим паузу до Play.
const BROKEN_AGAIN: Duration = Duration::from_secs(30);

fn music_position(pos: Duration, skipped: u64, rate: u32) -> f32 {
    (pos.as_secs_f64() - skipped as f64 / f64::from(rate)).max(0.0) as f32
}

// clear() ждёт колбэка, а он может уже не работать. У нового Sink свой счётчик позиции.
pub(super) fn prepare_sink(sink: &mut Sink, create: impl FnOnce() -> Sink) {
    if !sink.empty() || !sink.get_pos().is_zero() {
        *sink = create();
    }
    sink.pause();
}

impl Engine {
    pub(super) fn sink(&self) -> Option<&Sink> {
        self.audio.as_ref().map(|(_, s)| s)
    }

    pub(super) fn track_sink(&mut self) -> Option<&Sink> {
        let gain = self.gain();
        let (out, sink) = self.audio.as_mut()?;
        prepare_sink(sink, || out.sink());
        sink.set_volume(gain);
        Some(sink)
    }

    pub(super) fn ensure_audio(&mut self) -> bool {
        if self.audio.is_none() {
            match open_output() {
                Ok(out) => {
                    let sink = out.sink();
                    self.audio = Some((out, sink));
                    #[cfg(windows)]
                    {
                        self.out_name = default_output_name();
                    }
                }
                Err(e) => log(format!("audio device: {e}")),
            }
        }
        self.audio.is_some()
    }

    pub(super) fn gain(&self) -> f32 {
        let v = self.volume;
        match self.loudness {
            Loudness::Square => v * v,
            Loudness::Decibels if v <= 0.0 => 0.0,
            Loudness::Decibels => 10f32.powf((v - 1.0) * 50.0 / 20.0),
        }
    }

    pub(super) fn apply_volume(&self) {
        let gain = self.gain();
        for s in self.sink().into_iter().chain(&self.fading) {
            s.set_volume(gain);
        }
    }

    /// Источник для звука: эквалайзер, декодирование наперёд и затухание для кроссфейда.
    pub(super) fn source(&mut self, src: Decoded, fade_in: Duration) -> impl rodio::Source<Item = f32> + Send + 'static {
        self.fade_out = Arc::default();
        let rate = self.audio.as_ref().map_or_else(|| src.sample_rate(), |(out, _)| out.sample_rate());
        let control = src.control.clone();
        let eq = Eq::new(src, self.eq.clone());
        let ahead = Ahead::with_control(eq, rate, control);
        self.playback = ahead.playback.clone();
        self.stall = (0.0, Instant::now());
        self.last_pos = 0.0;
        self.seek_base = 0.0;
        Fade::new(ahead, fade_in, self.fade_out.clone())
    }

    pub(super) fn crossfade_due(&self) -> bool {
        if self.crossfade.is_zero() || !self.loaded || self.paused || self.fading.is_some() || self.q.repeat == Repeat::One {
            return false;
        }
        if self.playback.seeking() || self.playback.unapplied() {
            return false;
        }
        if self.current_buf.as_ref().is_some_and(|buf| !buf.done() || buf.error().is_some()) {
            return false;
        }
        let next_ready = match (self.q.queue.front(), &self.prefetch) {
            (Some(next), Some((key, (buf, ..)))) => key.matches(&next.id) && buf.error().is_none(),
            _ => false,
        };
        let fade = self.crossfade.as_secs_f32();
        let duration = self.sh().duration;
        next_ready && duration > 3.0 * fade && duration - self.pos() <= fade
    }

    pub(super) fn start_crossfade(&mut self) {
        let Some((out, sink)) = &mut self.audio else { return };
        let old = std::mem::replace(sink, out.sink());
        self.fade_out.start(self.crossfade);
        self.fade_in = self.crossfade;
        // advance() глушит затухающий поток через stop_audio(), поэтому он отдаётся после.
        self.advance(End::Finished);
        self.fading = Some(old);
    }

    pub(super) fn pos(&self) -> f32 {
        let Some((out, sink)) = &self.audio else { return self.held_pos.unwrap_or(0.0) };
        // Пока декодер ждёт данные, возвращаем сохранённую цель перемотки.
        if self.playback.failed() {
            return self.last_pos;
        }
        if self.playback.seeking() || self.playback.unapplied() {
            return self.seek_base;
        }
        self.seek_base + music_position(sink.get_pos(), self.playback.skipped.load(Ordering::Relaxed), out.sample_rate())
    }

    #[cfg(windows)]
    pub(super) fn check_output(&mut self) {
        if self.audio.is_none() || self.out_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.out_checked = Instant::now();
        let now = default_output_name();
        if now == self.out_name {
            return;
        }
        log(format!("аудиовыход: {} → {}", self.out_name.as_deref().unwrap_or("нет"), now.as_deref().unwrap_or("нет")));
        let pos = self.pos();
        self.reopen_output(pos, now.is_some());
    }

    pub(super) fn check_stall(&mut self) {
        // Даже в ожидании сети выход должен читать тишину. Часы Sink при этом идут.
        let Some(sink) = self.sink() else { return };
        let clock = if self.current_buf.as_ref().is_some_and(|b| b.done()) && !self.playback.seeking() {
            self.pos()
        } else {
            sink.get_pos().as_secs_f32()
        };
        if !self.loaded || self.paused || sink.empty() || clock != self.stall.0 {
            self.stall = (clock, Instant::now());
            return;
        }
        if self.stall.1.elapsed() < STALL_LIMIT {
            return;
        }
        let pos = self.pos();
        log(format!("звук встал на {pos:.1} с, выход переоткрывается"));
        self.stall = (clock, Instant::now());
        self.reopen_output(pos, true);
    }

    pub(super) fn check_broken(&mut self) {
        if !self.audio.as_ref().is_some_and(|(out, _)| out.broken()) {
            return;
        }
        let again = self.broke_at.is_some_and(|at| at.elapsed() < BROKEN_AGAIN);
        self.broke_at = Some(Instant::now());
        let pos = self.pos();
        log(if again { "выход сломался снова, пауза до Play" } else { "выход сломался, переоткрывается" });
        self.reopen_output(pos, !again);
    }

    pub(super) fn reopen_output(&mut self, pos: f32, available: bool) {
        self.playback.close();
        self.audio = None;
        self.fading = None;
        self.seek_base = 0.0;
        #[cfg(windows)]
        {
            self.out_name = None;
        }
        if !self.loaded {
            return;
        }
        if !available || !self.restore_at(pos) {
            self.held_pos = Some(pos);
            if !self.paused {
                self.paused = true;
                self.publish_status();
                if let Some(l) = &mut self.wave.listen {
                    l.stop();
                    l.pause = true;
                }
            }
            (self.notify)();
        }
    }

    pub(super) fn restore_at(&mut self, pos: f32) -> bool {
        self.seek_base = 0.0;
        let Some(buf) = self.current_buf.clone() else { return false };
        let Ok(src) = Decoded::from_buf(&buf, false) else { return false };
        if !self.ensure_audio() {
            return false;
        }
        let last_pos = self.last_pos;
        let src = self.source(src, Duration::ZERO);
        if pos > 0.0 {
            self.last_pos = last_pos;
        }
        if pos > 0.0 && self.playback.request(Duration::from_secs_f32(pos)).is_err() {
            self.audio = None;
            return false;
        }
        let paused = self.paused;
        let Some(sink) = self.track_sink() else { return false };
        sink.append(src);
        if !paused {
            sink.play();
        }
        self.seek_base = pos;
        self.held_pos = None;
        true
    }

    pub(super) fn stop_audio(&mut self) {
        if self.fade_in.is_zero() {
            self.playback.close();
        }
        if let Some((out, sink)) = &mut self.audio {
            prepare_sink(sink, || out.sink());
        }
        self.fading = None;
        self.loaded = false;
        self.held_pos = None;
        self.seek_base = 0.0;
    }

    /// Закрыть звуковую карту. Пока поток cpal жив, колбэк пишет нули: на чистом ALSA
    /// устройство занято монопольно, в PipeWire граф остаётся на частоте этого выхода.
    /// Позицию играющего трека запоминаем, чтобы продолжение открыло карту заново.
    pub(super) fn release_output(&mut self) {
        if self.loaded && self.audio.is_some() {
            let seeking = self.playback.seeking();
            let pos = self.pos();
            self.held_pos = Some(pos);
            if !seeking {
                self.last_pos = pos;
            }
        }
        self.playback.close();
        self.seek_base = 0.0;
        self.audio = None;
        self.fading = None;
    }
}

#[cfg(test)]
#[test]
fn position_excludes_underrun_until_seek() {
    let (release, wait) = std::sync::mpsc::channel();
    let samples = rodio::buffer::SamplesBuffer::new(2, 48_000, vec![0.5; 9600]);
    let source = samples.periodic_access(Duration::from_secs(1), move |_| {
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
    });
    let ahead = Ahead::new(source, 48_000);
    let playback = ahead.playback.clone();
    let mut tracked = ahead.track_position();
    assert_eq!(tracked.by_ref().take(960).count(), 960);
    let silence = playback.skipped.load(Ordering::Relaxed);
    assert_eq!(silence, 480);
    assert_eq!(music_position(tracked.get_pos(), silence, 48_000), 0.0);
    assert_eq!(music_position(Duration::from_millis(110), silence, 48_000), 0.1);
    tracked.try_seek(Duration::from_millis(50)).unwrap();
    assert_eq!(music_position(tracked.get_pos(), playback.skipped.load(Ordering::Relaxed), 48_000), 0.05);
    release.send(()).unwrap();
}
