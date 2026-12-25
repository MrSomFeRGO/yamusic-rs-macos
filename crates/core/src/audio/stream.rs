//! Трек играет, пока докачивается: декодер читает то, что уже пришло, и ждёт остальное.
//! Байты идут во временный файл: lossless весит 30–40 МБ, а кэш файла держит ядро, не процесс.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

use reqwest::blocking::Response;

/// Сколько раз подряд переподключаться, если байты после этого так и не пошли.
const RETRIES: u32 = 4;
/// Общий срок от первого обрыва до следующих байтов, включая получение новой ссылки.
const MAX_RECONNECT: Duration = Duration::from_secs(60);

struct Segment {
    total: Option<u64>,
    end: Option<u64>,
}

impl Segment {
    fn from_response(resp: &Response, from: u64, known_total: Option<u64>) -> Result<Self, String> {
        let length = resp.content_length();
        if from == 0 && resp.status() == reqwest::StatusCode::OK {
            return Ok(Self { total: length, end: length });
        }
        let invalid = "сервер вернул неверный диапазон байтов";
        if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT { return Err(invalid.into()); }
        let raw = resp.headers().get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()).ok_or(invalid)?;
        let (unit, raw) = raw.split_once(' ').ok_or(invalid)?;
        if !unit.eq_ignore_ascii_case("bytes") { return Err(invalid.into()); }
        let (range, total) = raw.split_once('/').ok_or(invalid)?;
        let (start, last) = range.split_once('-').ok_or(invalid)?;
        let number = |s: &str| s.parse::<u64>().map_err(|_| invalid);
        let end = number(last)?.checked_add(1).ok_or(invalid)?;
        let total = if total == "*" { known_total.ok_or(invalid)? } else { number(total)? };
        if number(start)? != from || end <= from || end > total || length.is_some_and(|n| n != end - from) {
            return Err(invalid.into());
        }
        Ok(Self { total: Some(total), end: Some(end) })
    }
}

#[derive(Default)]
struct State {
    /// Сколько байтов уже в файле.
    have: u64,
    len: Option<u64>,
    done: bool,
    err: Option<String>,
}

pub struct Buf {
    file: File,
    state: Mutex<State>,
    cv: Condvar,
}

impl Buf {
    fn new() -> io::Result<Buf> {
        Ok(Buf { file: temp_file()?, state: Mutex::default(), cv: Condvar::new() })
    }

    /// Качает ответ в фоне. Если соединение оборвалось, `reopen` открывает файл заново с нужного
    /// байта. Если буфер больше никому не нужен (трек пропустили), загрузка останавливается.
    pub fn download<F>(mut resp: Response, mut reopen: F) -> Result<Arc<Buf>, String>
    where
        F: FnMut(u64) -> Result<Response, String> + Send + 'static,
    {
        let buf = Arc::new(Buf::new().map_err(|e| format!("временный файл: {e}"))?);
        let mut segment = Segment::from_response(&resp, 0, None)?;
        let mut etag = resp.headers().get(reqwest::header::ETAG)
            .filter(|v| v.as_bytes().starts_with(b"\"")).cloned();
        buf.state.lock().unwrap().len = segment.total;
        let b = buf.clone();
        std::thread::spawn(move || {
            let mut chunk = vec![0u8; 64 * 1024];
            let mut failures = 0;
            let mut timer = None;
            loop {
                if Arc::strong_count(&b) == 1 {
                    return;
                }
                let have = b.state.lock().unwrap().have;
                let mut next_segment = false;
                let read = resp.read(&mut chunk).and_then(|n| {
                    if n == 0 && segment.total.is_some_and(|len| have < len) {
                        next_segment = segment.end == Some(have);
                        Err(io::Error::new(io::ErrorKind::UnexpectedEof, "трек получен не полностью"))
                    } else if segment.end.is_some_and(|end| n as u64 > end.saturating_sub(have)) {
                        Err(io::Error::new(io::ErrorKind::InvalidData, "ответ выходит за пределы диапазона"))
                    } else {
                        Ok(n)
                    }
                });
                let res = match read {
                    Ok(n) => write_at(&b.file, &chunk[..n], have).map(|()| n).map_err(|e| format!("временный файл: {e}")),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        crate::config::log(format!("загрузка оборвалась на {have} байте: {}", crate::config::chain(&e)));
                        timer.get_or_insert_with(|| reconnect_timer(&b, have, MAX_RECONNECT));
                        let mut resume = |from| {
                            let next = reopen(from)?;
                            let mut part = Segment::from_response(&next, from, segment.total)?;
                            if segment.total.zip(part.total).is_some_and(|(a, b)| a != b)
                                || etag.as_ref().is_some_and(|tag| next.headers().get(reqwest::header::ETAG) != Some(tag)) {
                                return Err("версия файла изменилась".into());
                            }
                            if etag.is_none() {
                                etag = next.headers().get(reqwest::header::ETAG)
                                    .filter(|v| v.as_bytes().starts_with(b"\"")).cloned();
                            }
                            part.total = part.total.or(segment.total);
                            Ok((next, part))
                        };
                        match reconnect(&b, &mut resume, have, &mut failures, next_segment) {
                            Ok((next, part)) => {
                                let mut st = b.state.lock().unwrap();
                                if st.done { return; }
                                st.len = part.total;
                                drop(st);
                                segment = part;
                                resp = next;
                                continue;
                            }
                            Err(()) => Err(format!("сеть: {e}")),
                        }
                    }
                };
                let mut st = b.state.lock().unwrap();
                if st.done { return; }
                match res {
                    Ok(0) => st.done = true,
                    Ok(n) => {
                        st.have += n as u64;
                        failures = 0;
                        timer = None;
                    }
                    Err(e) => {
                        st.err = Some(e);
                        st.done = true;
                    }
                }
                let done = st.done;
                drop(st);
                b.cv.notify_all();
                if done {
                    return;
                }
            }
        });
        Ok(buf)
    }

    #[cfg(test)]
    pub(crate) fn failed_for_test() -> Arc<Self> {
        let buf = Arc::new(Self::new().unwrap());
        {
            let mut state = buf.state.lock().unwrap();
            state.done = true;
            state.err = Some("загрузка прервалась".into());
        }
        buf
    }

    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: &[u8]) -> Arc<Self> {
        let buf = Arc::new(Buf::new().unwrap());
        write_at(&buf.file, bytes, 0).unwrap();
        {
            let mut state = buf.state.lock().unwrap();
            state.have = bytes.len() as u64;
            state.len = Some(state.have);
            state.done = true;
        }
        buf
    }

    pub fn reader(self: &Arc<Self>) -> Reader {
        Reader { buf: self.clone(), pos: 0, control: Arc::new(ReadControl { buf: Arc::downgrade(self), ..Default::default() }) }
    }

    pub(crate) fn error(&self) -> Option<String> {
        self.state.lock().unwrap().err.clone()
    }

    /// Загрузка закончилась, успешно или нет.
    pub fn done(&self) -> bool {
        self.state.lock().unwrap().done
    }
}

/// `reopen` может блокироваться дольше всего бюджета. Будим читателей даже в этом случае.
/// При поступлении байтов загрузчик закрывает канал и отменяет таймер.
fn reconnect_timer(buf: &Arc<Buf>, from: u64, timeout: Duration) -> mpsc::Sender<()> {
    let buf = Arc::downgrade(buf);
    let (cancel, wait) = mpsc::channel();
    std::thread::spawn(move || {
        if wait.recv_timeout(timeout) != Err(mpsc::RecvTimeoutError::Timeout) { return; }
        let Some(buf) = buf.upgrade() else { return };
        let mut st = buf.state.lock().unwrap();
        if !st.done && st.have == from {
            st.err = Some("сеть: истекло время докачки".into());
            st.done = true;
            buf.cv.notify_all();
        }
    });
    cancel
}

/// Ждёт и переоткрывает загрузку с байта `from`. `Err`, если попытки кончились или трек уже не нужен.
fn reconnect<F>(buf: &Arc<Buf>, reopen: &mut F, from: u64, failures: &mut u32, next_segment: bool) -> Result<(Response, Segment), ()>
where
    F: FnMut(u64) -> Result<(Response, Segment), String>,
{
    while *failures < RETRIES && !buf.done() {
        *failures += 1;
        if !next_segment || *failures > 1 {
            std::thread::sleep(Duration::from_secs(1 << (*failures - 1)));
        }
        if Arc::strong_count(buf) == 1 || buf.done() {
            return Err(());
        }
        match reopen(from) {
            Ok(resp) => return Ok(resp),
            Err(e) => crate::config::log(format!("докачка с {from} байта: {e}")),
        }
    }
    Err(())
}

/// Файл исчезает сам, когда его закроют, даже если приложение упадёт.
fn temp_file() -> io::Result<File> {
    let dir = crate::config::cache_dir().join("stream");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{:x}-{:x}", std::process::id(), rand_suffix()));
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        const FILE_SHARE_ALL: u32 = 0x7;
        opts.custom_flags(FILE_FLAG_DELETE_ON_CLOSE).share_mode(FILE_SHARE_ALL);
    }
    let file = opts.open(&path)?;
    #[cfg(unix)]
    std::fs::remove_file(&path)?;
    Ok(file)
}

fn rand_suffix() -> u128 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    h.finish() as u128
}

#[cfg(unix)]
fn write_at(f: &File, data: &[u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, data, at)
}

#[cfg(windows)]
fn write_at(f: &File, mut data: &[u8], mut at: u64) -> io::Result<()> {
    while !data.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_write(f, data, at)?;
        data = &data[n..];
        at += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn read_at(f: &File, out: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, out, at)
}

#[cfg(windows)]
fn read_at(f: &File, out: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(f, out, at)
}

/// У каждого читателя своё поколение, даже при повторном открытии того же файла.
#[derive(Default)]
pub(crate) struct ReadControl {
    buf: Weak<Buf>,
    pub closed: AtomicBool,
    pub requested: AtomicU64,
    pub active: AtomicU64,
}

impl ReadControl {
    pub fn wake(&self) {
        if let Some(buf) = self.buf.upgrade() {
            // Не теряем уведомление между проверкой поколения и засыпанием.
            let _guard = buf.state.lock().unwrap();
            buf.cv.notify_all();
        }
    }

    pub fn byte_len(&self) -> Option<u64> {
        let buf = self.buf.upgrade()?;
        let st = buf.state.lock().unwrap();
        st.len.or((st.done && st.err.is_none()).then_some(st.have))
    }
}

pub struct Reader {
    buf: Arc<Buf>,
    pos: u64,
    pub(crate) control: Arc<ReadControl>,
}

impl Reader {
    fn wait_past(&self, pos: u64) -> io::Result<MutexGuard<'_, State>> {
        let mut st = self.buf.state.lock().unwrap();
        // Сроки запросов и число попыток ограничивает загрузчик. Только он ставит err.
        while st.have <= pos && !st.done {
            if self.control.closed.load(Ordering::Acquire)
                || self.control.requested.load(Ordering::Acquire) != self.control.active.load(Ordering::Relaxed)
            {
                return Err(io::Error::other("чтение отменено"));
            }
            st = self.buf.cv.wait(st).unwrap();
        }
        Ok(st)
    }
}

impl Read for Reader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let st = self.wait_past(self.pos)?;
        let have = st.have;
        if self.pos >= have {
            return match &st.err {
                Some(e) => Err(io::Error::other(e.clone())),
                None => Ok(0),
            };
        }
        drop(st);
        let n = out.len().min((have - self.pos) as usize);
        let n = read_at(&self.buf.file, &mut out[..n], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => {
                let len = {
                    let st = self.buf.state.lock().unwrap();
                    st.len
                };
                let len = match len {
                    Some(n) => n,
                    None => self.wait_past(u64::MAX)?.have,
                };
                len.checked_add_signed(d)
            }
        };
        self.pos = pos.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "позиция до начала файла"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(b: &Buf, data: &[u8], done: bool) {
        let mut st = b.state.lock().unwrap();
        write_at(&b.file, data, st.have).unwrap();
        st.have += data.len() as u64;
        st.done = done;
        drop(st);
        b.cv.notify_all();
    }

    #[test]
    fn reconnect_timeout_wakes_reader_without_waiting_for_reopen() {
        let buf = Arc::new(Buf::new().unwrap());
        let _timer = reconnect_timer(&buf, 0, Duration::ZERO);
        assert!(buf.reader().read(&mut [0]).is_err());
        assert!(buf.done() && buf.error().is_some());
    }

    #[test]
    fn resume_appends_only_the_matching_range_and_representation() {
        use std::io::Write;
        use std::net::TcpListener;
        fn segment(range: &str, etag: &str, bytes: &'static str) -> Response {
            let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = server.local_addr().unwrap();
            let tag_header = if etag.is_empty() { String::new() } else { format!("ETag: \"{etag}\"\r\n") };
            let reply = format!("HTTP/1.1 206 Partial Content\r\nContent-Range: Bytes {range}\r\n{tag_header}Content-Length: {}\r\nConnection: close\r\n\r\n{bytes}", bytes.len());
            std::thread::spawn(move || {
                let (mut client, _) = server.accept().unwrap();
                let mut headers = std::io::BufReader::new(&client);
                let mut line = String::new();
                while std::io::BufRead::read_line(&mut headers, &mut line).unwrap() > 0 {
                    if line == "\r\n" { break; }
                    line.clear();
                }
                client.write_all(reply.as_bytes()).unwrap();
            });
            reqwest::blocking::Client::builder().no_proxy().build().unwrap().get(format!("http://{addr}")).send().unwrap()
        }
        let mut late_tag = [("2-3/6", "v1", "cd"), ("4-5/6", "v2", "NO"), ("4-5/*", "v1", "ef")].into_iter();
        let buf = Buf::download(segment("0-1/6", "", "ab"), move |_| {
            let (range, etag, bytes) = late_tag.next().unwrap();
            Ok(segment(range, etag, bytes))
        }).unwrap();
        let mut all = Vec::new();
        buf.reader().read_to_end(&mut all).unwrap();
        assert_eq!(all, b"abcdef");

        let mut replies = [("2-4/6", "v1", "BAD"), ("3-5/7", "v1", "BAD"), ("3-5/6", "v2", "BAD"), ("3-5/6", "v1", "def")].into_iter();
        let buf = Buf::download(segment("0-2/6", "v1", "abc"), move |from| {
            assert_eq!(from, 3);
            let (range, etag, bytes) = replies.next().unwrap();
            Ok(segment(range, etag, bytes))
        }).unwrap();
        let mut all = Vec::new();
        buf.reader().read_to_end(&mut all).unwrap();
        assert_eq!(all, b"abcdef");
    }

    #[test]
    fn seek_and_close_cancel_only_the_waiting_reader() {
        use crate::audio::{ahead::Ahead, decode::Decoded};
        use std::time::Instant;

        let bytes = include_bytes!("../../tests/fixtures/flac24.m4a");
        let buf = Arc::new(Buf::new().unwrap());
        buf.state.lock().unwrap().len = Some(bytes.len() as u64);
        // В файле есть заголовок и первые два пакета. Третий начинается с байта 3177.
        push(&buf, &bytes[..3177], false);
        let src = Decoded::from_buf(&buf, true).unwrap();
        let control = src.control.clone();
        let ahead = Ahead::with_control(src, 48_000, control.clone());
        let wait = |ready: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !ready() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        ahead.playback.request(Duration::from_millis(220)).unwrap();
        wait(&|| control.active.load(Ordering::Acquire) == 1);
        ahead.playback.request(Duration::from_millis(10)).unwrap();
        wait(&|| !ahead.playback.seeking() || ahead.playback.failed());
        assert!(!ahead.playback.failed());
        ahead.playback.request(Duration::from_millis(220)).unwrap();
        wait(&|| control.active.load(Ordering::Acquire) == 3);
        drop(ahead);
        wait(&|| Arc::strong_count(&buf) == 1);
        push(&buf, &bytes[3177..], true);
        assert!(buf.error().is_none());
        let mut all = Vec::new();
        buf.reader().read_to_end(&mut all).unwrap();
        assert_eq!(all, bytes.as_slice());
    }

    #[test]
    fn failed_range_after_mp4_seek_is_not_eof() {
        use crate::audio::decode::Decoded;
        use rodio::Source;
        let bytes = include_bytes!("../../tests/fixtures/flac24.m4a");
        let buf = Buf::from_bytes(&bytes[..3177]);
        let mut src = Decoded::from_buf(&buf, true).unwrap();
        buf.state.lock().unwrap().err = Some("обрыв".into());
        assert!(src.try_seek(Duration::from_millis(220)).is_err());
    }

    #[test]
    fn reader_waits_for_data() {
        let buf = Arc::new(Buf::new().unwrap());
        let mut r = buf.reader();
        let b = buf.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            push(&b, b"abc", false);
            std::thread::sleep(Duration::from_millis(50));
            push(&b, b"de", true);
        });
        let mut all = Vec::new();
        r.read_to_end(&mut all).unwrap();
        t.join().unwrap();
        assert_eq!(all, b"abcde");
        assert_eq!(r.seek(SeekFrom::End(-2)).unwrap(), 3);
        let mut tail = String::new();
        r.read_to_string(&mut tail).unwrap();
        assert_eq!(tail, "de");
    }
}
