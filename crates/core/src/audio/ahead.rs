//! Звук декодируется заранее в своём потоке, а аудиопоток только забирает готовые сэмплы:
//! когда процессор занят, декодер и эквалайзер не успевали внутри колбэка, и звук хрипел (#47).

use rodio::source::SeekError;
use rodio::Source;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::Resampler as _;
use rubato::{Async, FixedAsync, Indexing, SincInterpolationParameters, WindowFunction};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::Duration;

use super::stream::ReadControl;

/// Сэмплов в одной порции.
const CHUNK: usize = 1024;
/// Сколько звука держать готовым. Больше — дольше доходят правки эквалайзера,
/// зато запас переживает сетевые заминки CDN без пустых колбэков вывода.
const AHEAD: Duration = Duration::from_millis(600);

/// Состояние одного источника. У затухающего трека оно остаётся своим.
#[derive(Default)]
pub(crate) struct Playback {
    /// Кадры до последней перемотки и тишина после неё. Часы Sink идут непрерывно.
    pub skipped: AtomicU64,
    applied: AtomicU64,
    control: Arc<ReadControl>,
    requests: Weak<Sender<(u64, Duration)>>,
    /// Номер ожидаемой перемотки, 0 после успеха или FAILED при ошибке.
    seek: AtomicU64,
}

const FAILED: u64 = u64::MAX;

impl Playback {
    pub fn request(&self, pos: Duration) -> Result<(), SeekError> {
        let id = self.control.requested.fetch_add(1, Ordering::AcqRel) + 1;
        self.seek.store(id, Ordering::Release);
        if self.requests.upgrade().is_none_or(|tx| tx.send((id, pos)).is_err()) {
            self.seek.store(FAILED, Ordering::Release);
            return Err(SeekError::Other(Box::new(std::io::Error::other("поток декодирования остановлен"))));
        }
        self.control.wake();
        Ok(())
    }

    pub fn close(&self) {
        if !self.control.closed.swap(true, Ordering::AcqRel) {
            self.control.wake();
        }
    }

    pub fn unapplied(&self) -> bool {
        self.applied.load(Ordering::Acquire) != self.control.requested.load(Ordering::Acquire)
    }

    pub fn seeking(&self) -> bool {
        self.seek.load(Ordering::Acquire) != 0
    }

    pub fn failed(&self) -> bool {
        self.seek.load(Ordering::Acquire) == FAILED
    }
}

pub struct Ahead<S> {
    source: PhantomData<S>,
    pub(crate) playback: Arc<Playback>,
    // Закрытие источника закрывает канал, даже если движок ещё держит Playback.
    _requests: Arc<Sender<(u64, Duration)>>,
    played: u64,
    gen: u64,
    rx: Receiver<(u64, Vec<f32>)>,
    chunk: Vec<f32>,
    at: usize,
    silence_left: u16,
    ended: bool,
    channels: u16,
    rate: u32,
    total: Option<Duration>,
}

impl<S: Source<Item = f32> + Send + 'static> Ahead<S> {
    pub fn new(inner: S, output_rate: u32) -> Self {
        Self::with_control(inner, output_rate, Arc::default())
    }

    pub(crate) fn with_control(inner: S, output_rate: u32, control: Arc<ReadControl>) -> Self {
        let (channels, total) = (inner.channels(), inner.total_duration());
        let chunk_len = CHUNK.next_multiple_of(channels.max(1) as usize);
        let per_sec = output_rate as usize * channels.max(1) as usize;
        let (tx, rx) = sync_channel((per_sec * AHEAD.as_millis() as usize / 1000 / chunk_len).max(2));
        let (seek, requests) = channel();
        let seek = Arc::new(seek);
        let playback = Arc::new(Playback { control, requests: Arc::downgrade(&seek), ..Default::default() });
        let state = playback.clone();
        // Очередь rodio делит бесконечный источник на короткие кадры. Пересчитываем
        // частоту до очереди, чтобы микшер не сбрасывал фазу на каждой границе.
        let mut resampler = Resampler::new(inner, output_rate);
        thread::Builder::new()
            .name("decode".into())
            .spawn(move || {
                let mut gen = 0;
                let mut end = false;
                loop {
                    // После конца трека ждём перемотку или закрытие источника.
                    let request = if end { requests.recv().ok() } else { requests.try_recv().ok() };
                    if let Some((id, pos)) = request {
                        if state.seek.load(Ordering::Acquire) != id {
                            continue;
                        }
                        gen = id;
                        state.control.active.store(id, Ordering::Relaxed);
                        let result = resampler.seek(pos);
                        if state.control.closed.load(Ordering::Acquire) {
                            return;
                        }
                        let status = if result.is_ok() { 0 } else { FAILED };
                        if state.seek.compare_exchange(id, status, Ordering::AcqRel, Ordering::Acquire).is_err() {
                            continue;
                        }
                        if let Err(e) = result {
                            crate::config::log(format!("не удалось перемотать трек: {e:?}"));
                            end = true;
                            continue;
                        }
                    } else if end {
                        return;
                    }
                    let chunk = resampler.by_ref().take(chunk_len).collect::<Vec<_>>();
                    end = chunk.is_empty();
                    if state.control.closed.load(Ordering::Acquire) || tx.send((gen, chunk)).is_err() {
                        return;
                    }
                }
            })
            .expect("поток декодирования");
        Ahead {
            source: PhantomData, playback, _requests: seek, played: 0, gen: 0, rx, chunk: Vec::new(), at: 0,
            silence_left: 0, ended: false, channels, rate: output_rate, total,
        }
    }
}

impl<S> Drop for Ahead<S> {
    fn drop(&mut self) {
        self.playback.close();
    }
}

impl<S> Ahead<S> {
    fn refill(&mut self) {
        self.played += (self.at as u64).div_ceil(u64::from(self.channels.max(1)));
        self.at = 0;
        self.chunk.clear();
        loop {
            let next = self.rx.try_recv();
            let id = self.playback.control.requested.load(Ordering::Acquire);
            if self.gen != id {
                self.gen = id;
                self.ended = false;
                self.playback.skipped.fetch_add(self.played, Ordering::Relaxed);
                self.played = 0;
                self.playback.applied.store(id, Ordering::Release);
            }
            match next {
                Ok((gen, _)) if gen != self.gen => continue,
                Ok((_, chunk)) => {
                    self.ended = chunk.is_empty();
                    self.chunk = chunk;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.ended = true,
            }
            return;
        }
    }
}

impl<S> Iterator for Ahead<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.gen != self.playback.control.requested.load(Ordering::Acquire) {
            // При перемотке между каналами завершаем начатый кадр тишиной.
            let channels = self.channels.max(1) as usize;
            self.silence_left += (self.at.next_multiple_of(channels) - self.at) as u16;
            self.refill();
        }
        if self.silence_left > 0 {
            self.silence_left -= 1;
            return Some(0.0);
        }
        if self.at == self.chunk.len() && !self.ended {
            self.refill();
        }
        if let Some(&sample) = self.chunk.get(self.at) {
            self.at += 1;
            return Some(sample);
        }
        if self.ended {
            return None;
        }
        // Даже если порция придёт между левым и правым каналами, завершаем кадр тишины.
        self.silence_left = self.channels.saturating_sub(1);
        self.playback.skipped.fetch_add(1, Ordering::Relaxed);
        Some(0.0)
    }
}

impl<S: Source<Item = f32>> Source for Ahead<S> {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.playback.request(pos)?;
        self.played = 0;
        self.chunk.clear();
        self.at = 0;
        self.silence_left = 0;
        self.playback.skipped.store(0, Ordering::Relaxed);
        self.ended = false;
        // На паузе next() не вызывается, а декодер может ждать места в полной очереди.
        self.refill();
        Ok(())
    }
}

/// Сколько кадров входа отдавать sinc за один вызов. Выход короче или длиннее
/// в зависимости от отношения частот.
const INPUT_CHUNK: usize = 256;

/// Оконный sinc. При совпадении частот фильтр не строится и сэмплы идут как есть.
///
/// Задержка фильтра в начале отбрасывается, в конце добирается тишиной, чтобы
/// длина совпала с отношением частот. Перемотка сбрасывает состояние фильтра.
struct Resampler<S> {
    source: S,
    sinc: Option<Async<f32>>,
    input_rate: u32,
    output_rate: u32,
    channels: usize,
    /// Кадров выхода, которые sinc задерживает. Столько первых кадров выбрасываем.
    delay: usize,
    input: Vec<f32>,
    scratch: Vec<f32>,
    output: Vec<f32>,
    pending: Vec<f32>,
    pending_at: usize,
    skip: usize,
    frames_in: usize,
    emitted: usize,
    input_done: bool,
    finished: bool,
    silence_pumps: u8,
}

impl<S: Source<Item = f32>> Resampler<S> {
    fn new(source: S, output_rate: u32) -> Self {
        let channels = usize::from(source.channels());
        let input_rate = source.sample_rate();
        let same = input_rate == output_rate || input_rate == 0 || output_rate == 0 || channels == 0;
        let sinc = if same {
            None
        } else {
            // 128 отсчётов и таблица на 128 долей: для обычного 44.1 → 48 кГц этого
            // достаточно. Таблица — десятки килобайт и живёт, только пока играет трек.
            let params = SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris2);
            Some(
                Async::<f32>::new_sinc(
                    f64::from(output_rate) / f64::from(input_rate),
                    1.0,
                    &params,
                    INPUT_CHUNK,
                    channels,
                    FixedAsync::Input,
                )
                .expect("параметры ресемплера корректны"),
            )
        };
        let delay = sinc.as_ref().map(|sinc| sinc.output_delay()).unwrap_or(0);
        Self {
            source,
            sinc,
            input_rate,
            output_rate,
            channels,
            delay,
            input: Vec::new(),
            scratch: Vec::new(),
            output: Vec::new(),
            pending: Vec::new(),
            pending_at: 0,
            skip: delay,
            frames_in: 0,
            emitted: 0,
            input_done: false,
            finished: false,
            silence_pumps: 0,
        }
    }

    fn seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.source.try_seek(pos)?;
        if let Some(sinc) = self.sinc.as_mut() {
            sinc.reset();
        }
        self.input.clear();
        self.pending.clear();
        self.pending_at = 0;
        self.skip = self.delay;
        self.frames_in = 0;
        self.emitted = 0;
        self.input_done = false;
        self.finished = false;
        self.silence_pumps = 0;
        Ok(())
    }

    fn expected_frames(&self) -> usize {
        if self.input_rate == 0 {
            return 0;
        }
        (self.frames_in as u128 * u128::from(self.output_rate)).div_ceil(u128::from(self.input_rate)) as usize
    }

    fn read_frame(&mut self) -> bool {
        let start = self.input.len();
        for _ in 0..self.channels {
            match self.source.next() {
                Some(sample) => self.input.push(sample),
                None => {
                    self.input.truncate(start);
                    return false;
                }
            }
        }
        self.frames_in += 1;
        true
    }

    /// Один вызов sinc. `partial` — кадры входа, если их меньше порции, или 0, чтобы добрать хвост тишиной.
    fn convert(&mut self, frames: usize, partial: Option<usize>) -> bool {
        let channels = self.channels;
        let out_frames = {
            let Some(sinc) = self.sinc.as_ref() else {
                self.finished = true;
                return false;
            };
            sinc.output_frames_next()
        };
        if out_frames == 0 {
            self.finished = true;
            return false;
        }
        let mut input_buf = std::mem::take(&mut self.scratch);
        input_buf.clear();
        input_buf.extend_from_slice(&self.input[..frames * channels]);
        let mut output_buf = std::mem::take(&mut self.output);
        output_buf.resize(out_frames * channels, 0.0);
        let indexing = Indexing { partial_len: partial, ..Indexing::default() };
        let result = {
            let sinc = self.sinc.as_mut().expect("фильтр уже построен");
            let input = InterleavedSlice::new(&input_buf, channels, frames).expect("вход ресемплера");
            let mut output =
                InterleavedSlice::new_mut(&mut output_buf, channels, out_frames).expect("выход ресемплера");
            sinc.process_into_buffer(&input, &mut output, Some(&indexing))
        };
        self.scratch = input_buf;
        self.output = output_buf;
        let (consumed, written) = match result {
            Ok(counts) => counts,
            Err(error) => {
                crate::config::log(format!("ресемплер: {error}"));
                self.finished = true;
                return false;
            }
        };
        let drop_samples = consumed * channels;
        if drop_samples >= self.input.len() {
            self.input.clear();
        } else {
            self.input.drain(..drop_samples);
        }
        self.enqueue(written);
        if written == 0 && consumed == 0 {
            self.finished = true;
            return false;
        }
        true
    }

    fn enqueue(&mut self, written: usize) {
        let channels = self.channels;
        for frame in 0..written {
            if self.skip > 0 {
                self.skip -= 1;
                continue;
            }
            if self.input_done && self.emitted >= self.expected_frames() {
                self.finished = true;
                return;
            }
            let base = frame * channels;
            for channel in 0..channels {
                self.pending.push(self.output[base + channel]);
            }
            self.emitted += 1;
        }
    }

    fn pump(&mut self) -> bool {
        if self.finished {
            return false;
        }
        let need = match self.sinc.as_ref() {
            Some(sinc) => sinc.input_frames_next(),
            None => {
                self.finished = true;
                return false;
            }
        };
        if need == 0 {
            self.finished = true;
            return false;
        }
        while self.input.len() < need * self.channels && !self.input_done {
            if !self.read_frame() {
                self.input_done = true;
            }
        }
        let ready = self.input.len() / self.channels;
        if ready >= need {
            return self.convert(need, None);
        }
        if ready > 0 {
            return self.convert(ready, Some(ready));
        }
        if self.frames_in == 0 || self.emitted >= self.expected_frames() {
            self.finished = true;
            return false;
        }
        self.silence_pumps += 1;
        if self.silence_pumps > 32 {
            self.finished = true;
            return false;
        }
        self.convert(0, Some(0))
    }
}

impl<S: Source<Item = f32>> Iterator for Resampler<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.sinc.is_none() {
            return self.source.next();
        }
        loop {
            if self.pending_at < self.pending.len() {
                let sample = self.pending[self.pending_at];
                self.pending_at += 1;
                if self.pending_at == self.pending.len() {
                    self.pending.clear();
                    self.pending_at = 0;
                }
                return Some(sample);
            }
            if !self.pump() {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    /// Тесты читают быстрее реального времени, поэтому неблокирующий `Ahead::next()` может
    /// отдать тишину раньше, чем фоновый поток успеет декодировать чанк. Обёртка ждёт чанки,
    /// как старый блокирующий `next()`, и проверяет сам звук без гонок с декодером.
    struct Blocking<S>(Ahead<S>);

    impl<S> Iterator for Blocking<S> {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            if self.0.ended {
                return None;
            }
            loop {
                if let Some(&sample) = self.0.chunk.get(self.0.at) {
                    self.0.at += 1;
                    return Some(sample);
                }
                let (gen, chunk) = self.0.rx.recv().ok()?;
                if gen != self.0.gen {
                    continue;
                }
                if chunk.is_empty() {
                    self.0.ended = true;
                    return None;
                }
                self.0.chunk = chunk;
                self.0.at = 0;
            }
        }
    }

    impl<S: Source<Item = f32>> Source for Blocking<S> {
        fn current_frame_len(&self) -> Option<usize> {
            self.0.current_frame_len()
        }

        fn channels(&self) -> u16 {
            self.0.channels()
        }

        fn sample_rate(&self) -> u32 {
            self.0.sample_rate()
        }

        fn total_duration(&self) -> Option<Duration> {
            self.0.total_duration()
        }

        fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
            self.0.try_seek(pos)
        }
    }

    fn stereo_ramp() -> rodio::buffer::SamplesBuffer<f32> {
        let samples: Vec<_> = (0..4096).flat_map(|frame| {
            let value = frame as f32 / 4096.0;
            [value, -value]
        }).collect();
        rodio::buffer::SamplesBuffer::new(2, 44_100, samples)
    }

    #[test]
    fn resampling_preserves_duration_and_continuity_through_the_queue() {
        for rate in [192_000, 48_000, 44_100, 32_000] {
            let (input, mut queue) = rodio::queue::queue(false);
            input.append(Blocking(Ahead::new(stereo_ramp(), rate)));
            // Очередь забирает первый кадр, пока сообщаются параметры источника.
            let first = queue.next().unwrap();
            let second = queue.next().unwrap();
            assert!((first + second).abs() < 1e-4, "каналы разъехались при {rate} Гц");
            if rate == 44_100 {
                assert_eq!(first, 0.0);
                assert_eq!(second, 0.0);
            } else {
                // Рампа начинается с нуля, после среза задержки sinc первые сэмплы рядом с нулём.
                assert!(first.abs() < 1e-2 && second.abs() < 1e-2, "{first} {second} при {rate} Гц");
            }

            let mut output = rodio::source::UniformSourceIterator::<_, f32>::new(queue, 2, rate);
            // Читаем по одному сэмплу, как в микшере: size_hint в rodio 0.20
            // для пустого буфера посреди стереокадра возвращает неверную оценку.
            let played: Vec<_> = std::iter::from_fn(|| output.next()).collect();
            let expected = ((4096 * rate as usize).div_ceil(44_100) - 1) * 2;
            assert_eq!(played.len(), expected, "длительность при {rate} Гц");
            let (frames, rest) = played.as_chunks::<2>();
            assert!(rest.is_empty(), "оборванный кадр при {rate} Гц");
            let slope = 44_100.0 / rate as f32 / 4096.0;
            // У краёв sinc видит тишину за пределами рампы и слегка звенит. Середина должна идти ровно.
            let start = if rate == 44_100 { 0 } else { frames.len() / 10 };
            let end = if rate == 44_100 { frames.len() } else { frames.len() * 9 / 10 };
            for (previous, next) in frames[start..end].windows(2).map(|pair| (&pair[0], &pair[1])) {
                let step = slope * if rate == 44_100 { 1.0 } else { 3.0 } + 1e-4;
                assert!((next[0] - previous[0]).abs() < step, "разрыв при {rate} Гц");
                assert!((next[0] + next[1]).abs() < 1e-5, "каналы при {rate} Гц");
            }
            if rate == 44_100 {
                for (index, frame) in frames.iter().enumerate() {
                    let value = (index + 1) as f32 / 4096.0;
                    assert_eq!(frame[0], value);
                    assert_eq!(frame[1], -value);
                }
            }
        }
    }

    #[test]
    fn resampling_starts_at_the_new_position_after_seek() {
        // Та же частота: фильтр не строится, позиция попадает в тот же сэмпл.
        let mut source = Blocking(Ahead::new(stereo_ramp(), 44_100));
        assert!(source.by_ref().nth(1257).is_some());
        source.try_seek(Duration::from_millis(20)).unwrap();
        let frame = 882.0 / 4096.0;
        assert_eq!(source.next(), Some(frame));
        assert_eq!(source.next(), Some(-frame));
        assert!((source.next().unwrap() - 883.0 / 4096.0).abs() < 1e-6);

        // Полсекунды тишины, потом полсекунды постоянного уровня.
        // Перемотка обязана сбросить фильтр: из «громкой» части назад в тишину.
        let mut samples = Vec::with_capacity(44_100 * 2);
        for frame in 0..44_100 {
            let value = if frame < 22_050 { 0.0 } else { 0.5 };
            samples.extend([value, value]);
        }
        let stepped = rodio::buffer::SamplesBuffer::new(2, 44_100, samples);
        let mut source = Blocking(Ahead::new(stepped, 48_000));
        // Доигрываем до постоянного уровня, затем возвращаемся в тишину.
        assert!(source.by_ref().nth(48_000).is_some());
        source.try_seek(Duration::from_millis(100)).unwrap();
        // Длины фильтра хватает, чтобы хвост прежней позиции затух, а скачок впереди ещё далеко.
        let settled: Vec<f32> = source.by_ref().skip(400).take(2).collect();
        assert!(settled.iter().all(|sample| sample.abs() < 1e-3), "после перемотки в тишину: {settled:?}");
        source.try_seek(Duration::from_millis(600)).unwrap();
        let settled: Vec<f32> = source.by_ref().skip(400).take(2).collect();
        assert!(
            settled.iter().all(|sample| (sample - 0.5).abs() < 1e-2),
            "после перемотки в сигнал: {settled:?}"
        );
    }

    #[test]
    fn sinc_keeps_a_low_tone_and_rejects_one_above_the_new_nyquist() {
        let kept = play_sine(44_100, 48_000, 1000.0, 8_192);
        let (frames, _) = kept.as_chunks::<2>();
        let middle = &frames[frames.len() / 4..frames.len() * 3 / 4];
        let peak = middle.iter().fold(0.0f32, |peak, frame| peak.max(frame[0].abs()));
        let power = middle.iter().map(|frame| frame[0] * frame[0]).sum::<f32>() / middle.len() as f32;
        assert!((peak - 1.0).abs() < 0.02, "амплитуда 1 кГц: {peak}");
        assert!((power - 0.5).abs() < 0.02, "мощность 1 кГц: {power}");

        // 20 кГц не проходит в 32 кГц (Найквист 16 кГц). Линейный пересчёт оставлял бы громкий алиас.
        let rejected = play_sine(44_100, 32_000, 20_000.0, 8_192);
        let (frames, _) = rejected.as_chunks::<2>();
        let middle = &frames[frames.len() / 4..frames.len() * 3 / 4];
        let peak = middle.iter().fold(0.0f32, |peak, frame| peak.max(frame[0].abs()));
        assert!(peak < 0.01, "алиас 20 кГц: {peak}");
    }

    fn play_sine(input_rate: u32, output_rate: u32, freq: f32, frames: usize) -> Vec<f32> {
        let samples: Vec<f32> = (0..frames)
            .flat_map(|frame| {
                let value = (std::f32::consts::TAU * freq * frame as f32 / input_rate as f32).sin();
                [value, -value]
            })
            .collect();
        let source = rodio::buffer::SamplesBuffer::new(2, input_rate, samples);
        Resampler::new(source, output_rate).collect()
    }

    #[test]
    fn resampling_a_finished_track_returns_and_seek_can_replay_it() {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let samples = rodio::buffer::SamplesBuffer::new(1, 48_000, vec![0.5f32; 16]);
            let mut src = rodio::source::UniformSourceIterator::<_, f32>::new(Blocking(Ahead::new(samples, 48_000)), 1, 48_000);
            assert_eq!(src.by_ref().count(), 16);
            assert_eq!(src.next(), None);
            src.try_seek(Duration::ZERO).unwrap();
            tx.send(src.next()).unwrap();
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Some(0.5));
    }

    #[test]
    fn underrun_finishes_the_stereo_frame_before_playing_the_next_chunk() {
        let (release, wait) = mpsc::channel();
        let (ready, queued) = mpsc::channel();
        let samples = rodio::buffer::SamplesBuffer::new(2, 1024, [0.5, -0.5].repeat(CHUNK));
        let mut first = true;
        let delayed = samples.periodic_access(Duration::from_millis(500), move |_| {
            if first {
                first = false;
                wait.recv_timeout(Duration::from_secs(2)).unwrap();
            } else {
                // Декодер начал вторую порцию, первая уже в очереди.
                let _ = ready.send(());
            }
        });
        let mut source = Ahead::new(delayed, 1024);
        assert_eq!(source.next(), Some(0.0));
        release.send(()).unwrap();
        queued.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(source.next(), Some(0.0));
        assert_eq!(source.next(), Some(0.5));
        assert_eq!(source.next(), Some(-0.5));
        assert_eq!(source.playback.skipped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn direct_seek_discards_the_rest_of_the_chunk() {
        let mut source = Ahead::new(stereo_ramp(), 44_100);
        source.chunk = source.rx.recv_timeout(Duration::from_secs(2)).unwrap().1;
        assert!(source.nth(2).unwrap() > 0.0);
        source.playback.request(Duration::from_millis(20)).unwrap();
        assert_eq!(source.next(), Some(0.0));
        assert_eq!(source.playback.skipped.load(Ordering::Relaxed), 2);
        assert_eq!(Blocking(source).next(), Some(882.0 / 4096.0));
    }

    #[test]
    fn direct_seek_excludes_old_frames_and_underruns_from_the_clock() {
        let samples = rodio::buffer::SamplesBuffer::new(1, 1024, vec![0.5_f32; CHUNK * 4]);
        let mut source = Ahead::new(samples, 1024);
        let playback = source.playback.clone();
        let mut frames = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        for second in 0..=2 {
            loop {
                assert!(Instant::now() < deadline);
                frames += 1;
                if source.next() == Some(0.5) {
                    break;
                }
                thread::yield_now();
            }
            assert_eq!(frames - playback.skipped.load(Ordering::Relaxed), 1);
            if second == 2 { break; }
            playback.request(Duration::from_secs(second + 1)).unwrap();
        }
    }

    #[test]
    fn seek_during_a_blocked_read_plays_only_the_latest_request() {
        let (started, reading) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let samples = stereo_ramp().periodic_access(Duration::from_secs(1), move |_| {
            started.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
        });
        let mut source = Ahead::new(samples, 44_100);
        reading.recv_timeout(Duration::from_secs(2)).unwrap();
        source.try_seek(Duration::from_millis(10)).unwrap();
        source.try_seek(Duration::from_millis(20)).unwrap();
        assert!(source.playback.seeking());
        assert_eq!(source.next(), Some(0.0));
        assert_eq!(source.next(), Some(0.0));
        release.send(()).unwrap();
        let mut source = Blocking(source);
        let frame = 882.0 / 4096.0;
        assert_eq!(source.next(), Some(frame));
        assert_eq!(source.next(), Some(-frame));
        assert!(!source.0.playback.seeking());
    }

    #[test]
    fn unsupported_seek_reports_failure_even_while_paused() {
        let mut source = Ahead::new(SlowSource { delay: None, sample: 0.5 }, 48_000);
        source.try_seek(Duration::from_secs(1)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !source.playback.failed() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(source.playback.failed());
    }

    /// Источник, который отдаёт первую порцию с задержкой: воспроизводит сетевой затык.
    struct SlowSource {
        delay: Option<Duration>,
        sample: f32,
    }

    impl Iterator for SlowSource {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            let delay = self.delay.take()?;
            thread::sleep(delay);
            Some(self.sample)
        }
    }

    impl Source for SlowSource {
        fn current_frame_len(&self) -> Option<usize> {
            None
        }

        fn channels(&self) -> u16 {
            1
        }

        fn sample_rate(&self) -> u32 {
            48_000
        }

        fn total_duration(&self) -> Option<Duration> {
            None
        }
    }

    #[test]
    fn empty_queue_returns_silence_without_blocking_the_audio_thread() {
        let mut source = Ahead::new(SlowSource { delay: Some(Duration::from_millis(250)), sample: 0.5 }, 48_000);
        let started = Instant::now();
        assert_eq!(source.next(), Some(0.0));
        assert!(started.elapsed() < Duration::from_millis(100), "next() заблокировал аудиопоток");

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut played = None;
        while played.is_none() && Instant::now() < deadline {
            match source.next() {
                Some(sample) if sample != 0.0 => played = Some(sample),
                Some(_) => thread::sleep(Duration::from_millis(5)),
                None => break,
            }
        }
        assert_eq!(played, Some(0.5));
    }
}
