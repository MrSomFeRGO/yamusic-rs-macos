//! Декодер трека на symphonia: MP3, AAC и FLAC, в том числе внутри MP4.
//!
//! Декодер rodio не открывает MP4 (паника «Seek errors should not occur during
//! initialization»): поток с перемоткой symphonia открывает, только зная длину файла, а rodio
//! её не передаёт. Lossless Яндекс отдаёт и как `flac-mp4`, поэтому свой декодер. Сэмплы
//! идут в f32 как есть: в 16 битах, как у rodio, lossless в 24 бита терял бы младшие биты ещё до
//! эквалайзера.

use rodio::source::SeekError;
use rodio::Source;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use symphonia::core::audio::{Channels, SampleBuffer, SignalSpec};
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use super::stream::{Buf, ReadControl};

/// Сколько битых пакетов подряд пропустить, прежде чем считать трек оборвавшимся (как у rodio).
const MAX_DECODE_RETRIES: usize = 3;

/// Поток трека для symphonia. Пока формат открывается, перемотки «нет»: с ней демультиплексор
/// MP4 обходит все атомы до конца файла и ждёт, пока докачается весь трек (FLAC — 30–40 МБ), а
/// без неё читает заголовок до `mdat` и начинает играть. MP3 и AAC без длины файла открываются
/// так же, как у rodio. После открытия перемотка нужна для seek.
struct Input<R> {
    inner: R,
    seekable: Arc<AtomicBool>,
    control: Arc<ReadControl>,
}

impl<R: Read> Read for Input<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for Input<R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl<R: Read + Seek + Send + Sync> MediaSource for Input<R> {
    fn is_seekable(&self) -> bool {
        self.seekable.load(Ordering::Relaxed)
    }

    fn byte_len(&self) -> Option<u64> {
        if self.is_seekable() { self.control.byte_len() } else { None }
    }
}

pub struct Decoded {
    pub(crate) control: Arc<ReadControl>,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::Decoder>,
    track: u32,
    spec: SignalSpec,
    buffer: SampleBuffer<f32>,
    at: usize,
    total: Option<Duration>,
}

impl Decoded {
    /// Формат определяется по первым байтам, как у rodio.
    pub fn open<R: Read + Seek + Send + Sync + 'static>(inner: R) -> Result<Decoded, String> {
        Self::open_stream(inner, false, Arc::default())
    }

    pub(crate) fn from_buf(buf: &Arc<Buf>, expect_flac: bool) -> Result<Decoded, String> {
        let reader = buf.reader();
        let control = reader.control.clone();
        Self::open_stream(reader, expect_flac, control)
    }

    fn open_stream<R: Read + Seek + Send + Sync + 'static>(inner: R, expect_flac: bool, control: Arc<ReadControl>) -> Result<Decoded, String> {
        let seekable = Arc::new(AtomicBool::new(false));
        let input = Input { inner, seekable: seekable.clone(), control: control.clone() };
        let mss = MediaSourceStream::new(Box::new(input), Default::default());
        let opts = FormatOptions { enable_gapless: true, ..Default::default() };
        let probed = symphonia::default::get_probe()
            .format(&Hint::new(), mss, &opts, &MetadataOptions::default())
            .map_err(|e| format!("формат: {e}"))?;
        seekable.store(true, Ordering::Relaxed);
        let format = probed.format;
        let track = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL).ok_or("нет звуковой дорожки")?;
        if expect_flac && track.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_FLAC {
            return Err("вместо FLAC получен другой кодек".into());
        }
        let total = track.codec_params.time_base.zip(track.codec_params.n_frames).map(|(base, n)| {
            let t = base.calc_time(n);
            Duration::from_secs(t.seconds) + Duration::from_secs_f64(t.frac)
        });
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(|e| format!("кодек: {e}"))?;
        let track = track.id;
        // Заготовка до первого пакета: у SampleBuffer каналов не может быть ноль.
        let spec = SignalSpec::new(44100, Channels::FRONT_LEFT | Channels::FRONT_RIGHT);
        let mut d = Decoded { control, format, decoder, track, spec, buffer: SampleBuffer::new(0, spec), at: 0, total };
        if !d.decode_next().map_err(|e| format!("декодирование: {e}"))? {
            return Err("в треке нет звука".into());
        }
        Ok(d)
    }

    /// Следующий пакет своей дорожки в буфер. `Ok(false)` — конец потока.
    fn decode_next(&mut self) -> Result<bool, Error> {
        let mut errors = 0;
        loop {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
                Err(e) => return Err(e),
            };
            if packet.track_id() != self.track {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    self.spec = *decoded.spec();
                    if self.buffer.capacity() < decoded.capacity() * self.spec.channels.count() {
                        self.buffer = SampleBuffer::new(decoded.capacity() as u64, self.spec);
                    }
                    self.buffer.copy_interleaved_ref(decoded);
                    self.at = 0;
                    return Ok(true);
                }
                Err(Error::DecodeError(_)) if errors < MAX_DECODE_RETRIES => errors += 1,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Iterator for Decoded {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.at >= self.buffer.len() && !self.decode_next().ok()? {
            return None;
        }
        let x = *self.buffer.samples().get(self.at)?;
        self.at += 1;
        Some(x)
    }
}

impl Source for Decoded {
    fn current_frame_len(&self) -> Option<usize> {
        Some(self.buffer.len().saturating_sub(self.at).max(1))
    }

    fn channels(&self) -> u16 {
        self.spec.channels.count().max(1) as u16
    }

    fn sample_rate(&self) -> u32 {
        self.spec.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let time = pos.as_secs_f64().into();
        let seeked = self
            .format
            .seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(self.track) })
            .map_err(|e| SeekError::Other(Box::new(e)))?;
        self.decoder.reset();
        self.buffer.clear();
        self.at = 0;
        // Точно на место, как у rodio: после перехода к ближайшему пакету лишние кадры
        // пропускаются.
        let mut skip = seeked.required_ts.saturating_sub(seeked.actual_ts);
        loop {
            if !self.decode_next().map_err(|e| SeekError::Other(Box::new(e)))? {
                return Err(SeekError::Other(Box::new(std::io::Error::other("нет пакета в позиции перемотки"))));
            }
            let frames = (self.buffer.len() / self.channels() as usize) as u64;
            if frames > skip {
                self.at = skip as usize * self.channels() as usize;
                return Ok(());
            }
            skip -= frames;
        }
    }
}

#[cfg(test)]
#[test]
fn declared_flac_requires_a_flac_audio_track() {
    let mp3 = include_bytes!("../../tests/fixtures/silence.mp3");
    let flac = include_bytes!("../../tests/fixtures/native.flac");
    let mp4 = include_bytes!("../../tests/fixtures/flac24.m4a");
    assert!(Decoded::from_buf(&Buf::from_bytes(mp4), true).is_ok());
    assert!(Decoded::from_buf(&Buf::from_bytes(mp3), false).is_ok());
    assert!(Decoded::from_buf(&Buf::from_bytes(flac), true).is_ok());
    assert!(Decoded::from_buf(&Buf::from_bytes(mp3), true).is_err());
}

#[cfg(test)]
#[test]
fn native_flac_resumes_at_a_nonzero_position() {
    let buf = Buf::from_bytes(include_bytes!("../../tests/fixtures/native.flac"));
    let mut src = Decoded::from_buf(&buf, true).unwrap();
    src.try_seek(Duration::from_millis(125)).unwrap();
    assert!(src.next().is_some());
    while src.decode_next().unwrap() {}
}
