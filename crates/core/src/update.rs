//! Проверка обновлений через релизы GitHub, общая для десктопа и Android.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Как часто спрашивать GitHub. У оригинала UPDATE_POLL_INTERVAL_MS — те же 30 минут.
pub const POLL: Duration = Duration::from_secs(30 * 60);

/// До какого времени (секунды Unix) GitHub просил больше не спрашивать (#128).
static RETRY_AT: AtomicU64 = AtomicU64::new(0);

/// Проверка включена в настройках («Проверять обновления»).
pub static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Сведения о приложении для запросов к GitHub Releases.
#[derive(Clone, Copy)]
pub struct AppInfo<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub repository: &'a str,
}

impl<'a> AppInfo<'a> {
    pub fn release_repository(self) -> &'a str {
        if cfg!(target_os = "macos") { "https://github.com/MrSomFeRGO/yamusic-rs-macos" } else { self.repository }
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub notes: String,
    /// Страница релиза на GitHub (или ссылка на APK для Android).
    pub page: String,
    /// Exe на Windows или ZIP на macOS: адрес, размер и SHA-256.
    pub exe: Option<(String, u64, String)>,
}

fn format_bytes(bytes: u64) -> (String, &'static str) {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    let (unit, label) = if bytes < MB { (KB, "КБ") } else { (MB, "МБ") };
    let amount = bytes as f64 / unit as f64;
    (format!("{amount:.1}").replace('.', ","), label)
}

/// Доля скачанного и подпись для плашки обновления. Доля −1 означает неизвестный размер.
pub fn format_progress(downloaded: u64, total: u64) -> (f32, String) {
    if total == 0 {
        let (amount, unit) = format_bytes(downloaded);
        return (-1.0, format!("{amount} {unit}"));
    }
    if downloaded >= total {
        return (1.0, "Проверка и установка…".into());
    }
    let percent = u128::from(downloaded) * 100 / u128::from(total);
    let fraction = ((downloaded as f64 / total as f64) as f32).min(1.0_f32.next_down());
    let (amount, unit) = format_bytes(downloaded);
    let (size, total_unit) = format_bytes(total);
    let amount = if unit == total_unit { amount } else { format!("{amount} {unit}") };
    (fraction, format!("{percent}% · {amount} из {size} {total_unit}"))
}

/// Страница GitHub Release с изменениями в новой версии.
pub fn changes_url(app: AppInfo<'_>, version: &str) -> String {
    let prefix = if cfg!(target_os = "macos") { "macos-v" } else { "v" };
    format!("{}/releases/tag/{prefix}{version}", app.release_repository())
}

/// HTTP-клиент с обязательным для GitHub API заголовком User-Agent.
pub fn http_client(app: AppInfo<'_>) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("{}/{}", app.name, app.version))
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())
}

/// «v1.2.3» / «1.2.3» → (1, 2, 3). Пре-релизы (`/releases/latest` их и так не отдаёт) не нужны.
#[cfg(any(not(target_os = "macos"), test))]
fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let mut it = s.trim().trim_start_matches('v').split(['.', '-']).map(|p| p.parse::<u32>());
    Some((it.next()?.ok()?, it.next()?.ok()?, it.next().unwrap_or(Ok(0)).ok()?))
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_version(s: &str) -> Option<(u32, u32, u32, u32)> {
    let number = |s: &str| {
        if s.bytes().all(|b| b.is_ascii_digit()) { s.parse::<u32>().ok() } else { None }
    };
    let (version, rev) = match s.split_once('-') {
        Some((version, rev)) => (version, number(rev)?),
        None => (s, 0),
    };
    let mut parts = version.splitn(3, '.');
    Some((number(parts.next()?)?, number(parts.next()?)?, number(parts.next()?)?, rev))
}

#[cfg(any(target_os = "macos", test))]
fn macos_update<'a>(tag: &'a str, current: &str) -> Option<&'a str> {
    let version = tag.strip_prefix("macos-v")?;
    let latest = parse_macos_version(version)?;
    (latest.3 > 0 && latest > parse_macos_version(current)?).then_some(version)
}

/// Версии подписанного Info.plist должны соответствовать новому релизу из tools/macos.sh.
#[cfg(any(target_os = "macos", test))]
pub fn matches_macos_release(current: &str, release: &str, short: &str, build: &str) -> bool {
    let Some(version @ (x, y, z, rev)) = parse_macos_version(release) else { return false };
    (1..=99).contains(&x) && y <= 99 && z <= 99 && (1..=99).contains(&rev)
        && parse_macos_version(current).is_some_and(|old| version > old)
        && short == format!("{x}.{y}.{z}")
        && release == format!("{short}-{rev}")
        && build == format!("{}.{z}.{rev}", x * 100 + y)
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Отказ из-за лимита запросов: когда спросить снова. Как велит документация GitHub
/// («Exceeding the rate limit»): через `Retry-After` секунд, а при `X-RateLimit-Remaining: 0` —
/// в `X-RateLimit-Reset`, и не раньше чем через минуту. None — отказ по другой причине.
fn retry_at(headers: &reqwest::header::HeaderMap, now: u64) -> Option<u64> {
    let num = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok();
    let at = match num("retry-after") {
        Some(secs) => now.saturating_add(secs),
        None if num("x-ratelimit-remaining") == Some(0) => num("x-ratelimit-reset")?,
        None => return None,
    };
    Some(at.max(now + 60))
}

/// «GitHub ограничил запросы до 15:12» — по местному времени.
fn limited(at: u64) -> String {
    let time = chrono::DateTime::from_timestamp(at as i64, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default();
    format!("GitHub ограничил запросы до {time}")
}

fn install_asset(v: &serde_json::Value, name: &str) -> Option<(String, u64, String)> {
    let a = v.get("assets")?.as_array()?.iter().find(|a| a.get("name").and_then(|n| n.as_str()) == Some(name))?;
    let url = a.get("browser_download_url")?.as_str()?.to_string();
    let size = a.get("size")?.as_u64()?;
    let sha = a.get("digest")?.as_str()?.strip_prefix("sha256:")?.to_ascii_lowercase();
    Some((url, size, sha))
}

/// Когда проверять снова: через полчаса, а после отказа по лимиту — не раньше, чем разрешил GitHub.
pub fn next_check() -> Duration {
    POLL.max(Duration::from_secs(RETRY_AT.load(Ordering::Relaxed).saturating_sub(unix_now())))
}

/// Последний релиз, если он новее запущенной версии.
pub fn check(app: AppInfo<'_>) -> Result<Option<Release>, String> {
    // Пока лимит не сброшен, GitHub всё равно ответит 403: запрос не тратим.
    let at = RETRY_AT.load(Ordering::Relaxed);
    if at > unix_now() {
        return Err(limited(at));
    }
    let repository = app.release_repository();
    let api = repository.replace("https://github.com/", "https://api.github.com/repos/");
    let resp = http_client(app)?.get(format!("{api}/releases/latest")).send().map_err(|e| crate::config::chain(&e))?;
    // 404 — релизов ещё нет.
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        if let Some(at) = retry_at(resp.headers(), unix_now()) {
            RETRY_AT.store(at, Ordering::Relaxed);
            return Err(format!("{} (HTTP {})", limited(at), resp.status().as_u16()));
        }
        return Err(format!("GitHub: HTTP {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
    parse_release(&v, app)
}

fn parse_release(v: &serde_json::Value, app: AppInfo<'_>) -> Result<Option<Release>, String> {
    let tag = v.get("tag_name").and_then(|t| t.as_str()).ok_or("в релизе нет версии")?;
    #[cfg(target_os = "macos")]
    let Some(version) = macos_update(tag, app.version) else { return Ok(None) };
    #[cfg(not(target_os = "macos"))]
    let version = {
        let (Some(latest), Some(current)) = (parse_version(tag), parse_version(app.version)) else {
            return Err(format!("непонятная версия {tag}"));
        };
        if latest <= current {
            return Ok(None);
        }
        tag.trim_start_matches('v')
    };
    let exe = if cfg!(target_os = "macos") {
        install_asset(v, "yamusic-rs-macos-universal.zip")
    } else if cfg!(windows) {
        install_asset(v, &format!("{}.exe", app.name))
    } else {
        None
    };
    let apk_asset = format!("{}-arm64-v8a.apk", app.name);
    let apk = v
        .get("assets")
        .and_then(|a| a.as_array())
        .filter(|_| cfg!(target_os = "android"))
        .and_then(|assets| assets.iter().find(|a| a.get("name").and_then(|n| n.as_str()) == Some(apk_asset.as_str())))
        .and_then(|a| a.get("browser_download_url")?.as_str());
    Ok(Some(Release {
        version: version.to_string(),
        notes: crate::changelog::extract_release_notes(v.get("body").and_then(|b| b.as_str()).unwrap_or_default()),
        // Страницу откроет браузер системы: адрес из ответа берём, только если это https.
        page: apk
            .or_else(|| v.get("html_url").and_then(|u| u.as_str()))
            .and_then(crate::api::client::browser_url)
            .unwrap_or_else(|| app.release_repository().to_string()),
        exe,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress() {
        let mb = 1024 * 1024;
        assert_eq!(format_progress(1024, 0), (-1.0, "1,0 КБ".into()));
        assert_eq!(format_progress(0, 0), (-1.0, "0,0 КБ".into()));
        assert_eq!(format_progress(13 * mb, 26 * mb), (0.5, "50% · 13,0 из 26,0 МБ".into()));
        assert_eq!(format_progress(12 * mb + 3 * mb / 8, 26 * mb + 5 * mb / 16).1, "47% · 12,4 из 26,3 МБ");
        assert_eq!(format_progress(mb / 2, mb), (0.5, "50% · 512,0 КБ из 1,0 МБ".into()));
        assert_eq!(format_progress(1024, 4096), (0.25, "25% · 1,0 из 4,0 КБ".into()));
        assert_eq!(format_progress(mb, mb), (1.0, "Проверка и установка…".into()));
        assert_eq!(format_progress(mb + 1, mb), (1.0, "Проверка и установка…".into()));
        let (fraction, detail) = format_progress(u64::MAX - 1, u64::MAX);
        assert!(fraction < 1.0);
        assert!(detail.starts_with("99% · "));
    }

    #[test]
    fn release_body() {
        let app = AppInfo { name: "yamusic-rs", version: "1.2.1", repository: "https://github.com/SpolzerMod/yamusic-rs" };
        let tag = if cfg!(target_os = "macos") { "macos-v1.2.2-1" } else { "v1.2.2" };
        let mut json = serde_json::json!({"tag_name": tag});
        assert!(parse_release(&json, app).unwrap().unwrap().notes.is_empty());
        json["body"] = serde_json::json!(null);
        assert!(parse_release(&json, app).unwrap().unwrap().notes.is_empty());
        json["body"] = serde_json::json!("## macOS\nИнструкция по установке");
        assert!(parse_release(&json, app).unwrap().unwrap().notes.is_empty());
        json["body"] = serde_json::json!("<!-- yamusic:changelog:start -->\n## [1.2.2-1]\n\n- Исправление\n<!-- yamusic:changelog:end -->\n\n## macOS");
        assert_eq!(parse_release(&json, app).unwrap().unwrap().notes, "## [1.2.2-1]\n\n- Исправление");
    }

    #[test]
    fn macos_asset() {
        let url = "https://github.com/MrSomFeRGO/yamusic-rs-macos/releases/download/macos-v1.2.3-1/yamusic-rs-macos-universal.zip";
        let release = serde_json::json!({"assets": [
            {"name": "yamusic-rs-macos-arm64.zip"},
            {"name": "yamusic-rs-macos-universal.zip", "browser_download_url": url, "size": 42, "digest": "sha256:AB"},
        ]});
        assert_eq!(install_asset(&release, "yamusic-rs-macos-universal.zip"), Some((url.into(), 42, "ab".into())));
        assert_eq!(install_asset(&release, "yamusic-rs-macos-arm64.zip"), None);
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("v0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_version("1.10"), Some((1, 10, 0)));
        assert!(parse_version("v0.10.0") > parse_version("0.9.9"));
        assert_eq!(parse_version("latest"), None);
    }

    #[test]
    fn signed_macos_versions() {
        assert!(matches_macos_release("1.2.1-3", "1.2.1-10", "1.2.1", "102.1.10"));
        assert!(matches_macos_release("1.2.1-10", "1.2.2-1", "1.2.2", "102.2.1"));
        for (release, short, build) in [
            ("1.2.2-1", "1.2.1", "102.1.3"),
            ("1.2.2-1", "1.2.2", "102.2.2"),
            ("1.2.2-1", "1.2.1", "102.2.1"),
            ("1.2.1-3", "1.2.1", "102.1.3"),
            ("1.2.1-2", "1.2.1", "102.1.2"),
            ("1.2.2-0", "1.2.2", "102.2.0"),
            ("1.100.2-1", "1.100.2", "200.2.1"),
            ("1.2.2-01", "1.2.2", "102.2.1"),
            ("invalid", "", ""),
        ] {
            assert!(!matches_macos_release("1.2.1-3", release, short, build), "{release} {short} {build}");
        }
    }

    #[test]
    fn macos_versions() {
        assert_eq!(parse_macos_version("1.2.1"), Some((1, 2, 1, 0)));
        assert_eq!(parse_macos_version("1.2.1-2"), Some((1, 2, 1, 2)));
        for (current, tag, expected) in [
            ("1.2.1", "macos-v1.2.1-1", Some("1.2.1-1")),
            ("1.2.1-1", "macos-v1.2.1-2", Some("1.2.1-2")),
            ("1.2.1-2", "macos-v1.2.1-10", Some("1.2.1-10")),
            ("1.2.1-10", "macos-v1.2.2-1", Some("1.2.2-1")),
            ("1.2.2-1", "macos-v1.2.1-99", None),
            ("1.2.2-1", "macos-v1.2.2-1", None),
            ("1.2.1-1", "v1.2.2", None),
        ] {
            assert_eq!(macos_update(tag, current), expected, "{current} → {tag}");
        }
        for tag in ["macos-v1.2.2", "macos-v1.2.2-0", "macos-v1.2-2", "macos-v1.2.2.1-2", "macos-v1.2.2-+2", "macos-v1.2.2-2-3"] {
            assert_eq!(macos_update(tag, "1.2.1"), None, "{tag}");
        }
    }

    #[test]
    fn rate_limit() {
        let headers = |pairs: &[(&'static str, &str)]| {
            let mut h = reqwest::header::HeaderMap::new();
            for (name, value) in pairs {
                h.insert(*name, value.parse().unwrap());
            }
            h
        };
        assert_eq!(retry_at(&headers(&[("retry-after", "120")]), 1000), Some(1120));
        assert_eq!(retry_at(&headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "4600")]), 1000), Some(4600));
        // Сброс по часам GitHub уже прошёл — всё равно ждём минуту.
        assert_eq!(retry_at(&headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "900")]), 1000), Some(1060));
        // 403 не из-за лимита.
        assert_eq!(retry_at(&headers(&[("x-ratelimit-remaining", "41"), ("x-ratelimit-reset", "4600")]), 1000), None);
        assert_eq!(retry_at(&headers(&[]), 1000), None);
    }
}
